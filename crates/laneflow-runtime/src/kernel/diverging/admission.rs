//! 跟车设计 §6.6 与联合设计 §6.6：放入车辆、停车路线重绑和修订切换时对旁支关系的检查。

use laneflow_static_contract::LaneEdgeOrdinal;

use super::{Body, BranchPair, RouteDiverge, Standing, comparable, link, relate, stands};
use crate::kernel::conflict::ConflictReservation;
use crate::kernel::conflict_tick::StackMember;
use crate::kernel::phase::StepReadView;
use crate::kernel::tables::{CompiledRoute, occupancy_front_gap};
use crate::kernel::tick::{follower_feasible, follower_safe_room_um, leader_query_horizon};
use crate::{DownstreamRoutePoint, VehicleHandle, VehicleState, VehicleStatus};

/// 若干辆不能接受的车中，更新次序最小的一辆。
#[derive(Clone, Copy, Default)]
pub(crate) struct FirstRefused(Option<(u32, VehicleHandle)>);

impl FirstRefused {
    pub(crate) fn note(&mut self, update_sequence: u32, vehicle: VehicleHandle) {
        if self.0.is_none_or(|(first, _)| update_sequence < first) {
            self.0 = Some((update_sequence, vehicle));
        }
    }

    pub(crate) fn vehicle(self) -> Option<VehicleHandle> {
        self.0.map(|(_, vehicle)| vehicle)
    }
}

impl<'a> StepReadView<'a> {
    /// 车尾还在某条分支的让开位置之前时，路线是否写明了从哪里驶入这条分支。
    pub(crate) fn branch_origin_known(self, body: Body<'_>) -> bool {
        let traffic = self.binding.revision.traffic();
        let route = body.route;
        // 横移到当前车道的车辆，来路就是横移的源边。
        if route.ordinary_leg_start(body.cursor) != 0 {
            return true;
        }
        let Some(&first) = route.edges.first() else {
            return true;
        };
        let end = route
            .next_handoff_hop(0)
            .map_or(route.edges.len() - 1, |source| source as usize);
        let lengths = traffic.lane_lengths_millimetres();
        traffic
            .diverging_branches()
            .branches_led_through(first)
            .all(|relation| {
                let branch = relation.leader_branch();
                let at = branch.iter().take_while(|edge| **edge != first).count();
                let start_mm: i64 = branch[..at]
                    .iter()
                    .map(|edge| i64::from(lengths[edge.index()]))
                    .sum();
                !comparable(&branch[at..], &route.edges[..=end])
                    || start_mm + body.rear_mm() >= i64::from(relation.clearance_millimetres())
            })
    }

    /// 投影间隙不为负，并且后车从当前速度以紧急减速度能停在保留的最小间隙之前。
    pub(crate) fn stops_behind(self, follower: &VehicleState, gap_mm: i64) -> Option<bool> {
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(follower.profile)?;
        let room_um = follower_safe_room_um(gap_mm, profile.min_gap_mm(), follower.carry_um);
        Some(
            gap_mm >= 0
                && follower_feasible(follower.speed_mm_s, profile.emergency_decel(), room_um),
        )
    }

    /// 间隙不小于这个值时，车辆一定能停在前车之后。
    fn stopping_window_mm(self, state: &VehicleState) -> Option<i64> {
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)?;
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        leader_query_horizon(state.speed_mm_s, profile, delta_s)
            .map(|horizon| i64::from(horizon.bumper_gap_mm))
    }

    /// 新车与已经驶入各条分支的车辆能否互为前后车。共用边上游的后车由调用方另查。
    pub(crate) fn check_branch_records(
        self,
        state: &VehicleState,
        followers: &mut FirstRefused,
    ) -> Option<FirstRefused> {
        let traffic = self.binding.revision.traffic();
        let body = self.body_of(state)?;
        let mut leaders = FirstRefused::default();
        let mut valid = Some(());
        self.visit_branch_records(
            state.handle,
            body,
            self.stopping_window_mm(state)?,
            |near| {
                valid = valid.and_then(|()| {
                    let BranchPair {
                        point,
                        record,
                        other,
                    } = near;
                    if let Some(standing) = relate(traffic, (body, point.1), (other, record.point))
                        && !self.accepts(state, standing)?
                    {
                        leaders.note(record.update_sequence, record.vehicle);
                    }
                    let other_point = other.route.diverges.point(record.point);
                    // 新车还没有驶过分流点时，不会是旁支前车。
                    if (point.1.hop as usize) < body.cursor
                        && let Some(standing) =
                            relate(traffic, (other, other_point), (body, point.0))
                        && !self.accepts(&self.vehicle_state(record.vehicle)?, standing)?
                    {
                        followers.note(record.update_sequence, record.vehicle);
                    }
                    Some(())
                });
            },
        );
        valid.map(|()| leaders)
    }

    /// 后车 `follower` 按这一先后能否停在前车之后；离分流点等距的两车必然重叠。
    fn accepts(self, follower: &VehicleState, standing: Standing) -> Option<bool> {
        match standing {
            Standing::Leads(link) => self.stops_behind(follower, link.gap_mm),
            Standing::Level => Some(false),
        }
    }

    /// `follower` 能否停在旁支前车 `leader` 之后；没有这一关系时为真。
    pub(crate) fn stops_behind_branch(
        self,
        follower: &VehicleState,
        leader: Body<'_>,
    ) -> Option<bool> {
        let traffic = self.binding.revision.traffic();
        match link(traffic, self.body_of(follower)?, leader) {
            Some(link) => self.stops_behind(follower, link.gap_mm),
            None => Some(true),
        }
    }

    /// `holders` 和为它们腾让的车辆中，因 `new` 停在当前位置而到不了所需位置的各辆。同一辆车可以给出多次。
    ///
    /// 只计 `new` 这一项限制：它们自己的前车由授权时的空间条件保证。
    pub(crate) fn passages_blocked_by<'r>(
        self,
        new: &VehicleState,
        holders: impl IntoIterator<Item = &'r ConflictReservation>,
        mut visit: impl FnMut(VehicleHandle),
    ) -> Option<()> {
        let new_body = self.body_of(new)?;
        for held in holders {
            for member in self.clearing_members(held) {
                let member = member?;
                if !self.passes_beyond(member, new_body)? {
                    visit(member.state.handle);
                }
            }
        }
        Some(())
    }

    /// `ahead` 停在当前位置时，`member` 能否独立到达所需位置，并在其后留出它须留出的间距；只计这一项
    /// 限制（[准入] §3.3）。
    ///
    /// 按单车取得的预约只须能到达。叠放间距不小于停稳判定的上限，留出它时一定能到达。
    fn passes_beyond(self, member: StackMember, ahead: Body<'_>) -> Option<bool> {
        let StackMember {
            state,
            required,
            gap_mm,
            stacked,
            ..
        } = member;
        let traffic = self.binding.revision.traffic();
        let body = self.body_of(&state)?;
        let target_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?;
        let reach = self.reach_of(&state, body, target_mm)?;
        let clears = |rear_mm: i64| {
            if stacked {
                rear_mm - target_mm >= i64::from(gap_mm)
            } else {
                reach.arrives_behind(target_mm, rear_mm)
            }
        };
        // 更远处的车尾没有影响，不必再往前找。
        let last = body
            .route
            .cursor_before(target_mm + reach.window_mm.max(i64::from(gap_mm)) + 1)
            .max(body.cursor);
        let ordinary = occupancy_front_gap(
            traffic.lane_lengths_millimetres(),
            &body.route.edges[..=last],
            body.cursor,
            body.progress_mm,
            &ahead.route.edges,
            ahead.cursor,
            ahead.progress_mm,
            ahead.length_mm,
        );
        if ordinary.is_some_and(|gap_mm| !clears(body.front_mm + gap_mm)) {
            return Some(false);
        }
        Some(link(traffic, body, ahead).is_none_or(|link| {
            // 到达之前就对新车让开时，只须能到达让开的位置。
            if body.front_mm + link.follower_release_mm < target_mm {
                reach.arrives_past(target_mm, body, link)
            } else {
                clears(body.front_mm + link.gap_mm)
            }
        }))
    }

    /// 停车路线重绑须保留的路段：从车头到 `required`，再加上车尾停在那里就会妨碍 `state` 到达的一段；
    /// 按叠放取得时改为加上叠放间距，它不小于前者（联合设计 §6.11）。
    pub(crate) fn kept_path_mm(
        self,
        state: &VehicleState,
        required: DownstreamRoutePoint,
        stacked: bool,
    ) -> Option<i64> {
        let body = self.body_of(state)?;
        let target_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?;
        let clear_mm = if stacked {
            // 车尾恰在叠放间距之外时已不妨碍。
            i64::from(self.stack_gap_mm(state)?) - 1
        } else {
            self.reach_of(state, body, target_mm)?.rest_gap_mm()
        };
        Some(target_mm - body.front_mm + clear_mm)
    }

    /// 停车路线重绑：`old` 与 `new` 是同一车身在新旧路线上的位置。已经驶过的分流点和前方
    /// `ahead_mm` 以内的分流点上，与其他分支的关系是否都不变。None 只核对已经驶过的点。
    pub(crate) fn branch_relations_kept(
        self,
        old: Body<'_>,
        new: Body<'_>,
        ahead_mm: Option<i64>,
    ) -> bool {
        let covered = |one: Body<'_>, two: Body<'_>| {
            one.open_points()
                .chain(one.points_ahead().take_while(|(_, point)| {
                    ahead_mm.is_some_and(|mm| point.point_mm as i64 - one.front_mm <= mm)
                }))
                .all(|(_, point)| self.same_relations(one, point, two))
        };
        covered(old, new) && covered(new, old)
    }

    /// 两条路线在同一处分流点上相容的行是否相同；对某条分支已经让开的，与它的关系可以不同。
    fn same_relations(self, one: Body<'_>, point: &RouteDiverge, two: Body<'_>) -> bool {
        let table = self.binding.revision.traffic().diverging_branches();
        let rear_mm = one.rear_mm() - point.point_mm as i64;
        let same_point = two.point_at(point.edge, one.front_mm - point.point_mm as i64);
        let has = |row: usize, as_leader: bool| {
            let bit = |route: &CompiledRoute, point: &RouteDiverge| {
                route.diverges.rows(point, as_leader)[row / 64] >> (row % 64) & 1 == 1
            };
            (
                bit(one.route, point),
                same_point.is_some_and(|point| bit(two.route, point)),
            )
        };
        let released_from = |other: &[LaneEdgeOrdinal]| {
            table
                .branches(point.edge)
                .enumerate()
                .all(|(row, relation)| {
                    !comparable(relation.follower_branch(), other)
                        || has(row, true) == (false, false)
                        || rear_mm >= i64::from(relation.clearance_millimetres())
                })
        };
        table
            .branches(point.edge)
            .enumerate()
            .all(|(row, relation)| {
                [
                    (true, relation.follower_branch()),
                    (false, relation.leader_branch()),
                ]
                .into_iter()
                .all(|(as_leader, other)| {
                    let (before, after) = has(row, as_leader);
                    before == after || released_from(other)
                })
            })
    }

    /// `state` 与 `before` 是同一辆车改变前后的状态，`source` 是改变之前的世界。它作为后车的旁支关系
    /// 中，是否有新出现或改变、而它不能接受的。
    pub(crate) fn refuses_changed_branch(
        self,
        state: &VehicleState,
        source: StepReadView<'_>,
        before: &VehicleState,
    ) -> Option<bool> {
        let traffic = self.binding.revision.traffic();
        let body = self.body_of(state)?;
        let source_body = source.body_of(before)?;
        let mut refused = Some(false);
        self.visit_branch_records(
            state.handle,
            body,
            self.stopping_window_mm(state)?,
            |near| {
                if refused != Some(false) {
                    return;
                }
                let Some(standing) = stands(traffic, body, near.other) else {
                    return;
                };
                refused = self.accepts(state, standing).and_then(|accepted| {
                    if accepted {
                        return Some(false);
                    }
                    let other = source.body_of(&source.vehicle_state(near.record.vehicle)?)?;
                    let previous = stands(source.binding.revision.traffic(), source_body, other);
                    // 没有改变的关系不重新检查，与快照恢复相同。
                    Some(!previous.is_some_and(|previous| previous.same_as(standing)))
                });
            },
        );
        refused
    }

    /// 修订切换：`self` 是目标修订，`source` 是切换之前。返回第一辆不能接受的车。
    ///
    /// 每辆车都检查来路，旁支关系只检查新出现或改变的。外层为空表示引用不一致。
    pub(crate) fn refused_after_cutover(
        self,
        source: StepReadView<'_>,
    ) -> Option<Option<VehicleHandle>> {
        if self
            .binding
            .revision
            .traffic()
            .diverging_branches()
            .row_count()
            == 0
        {
            return Some(None);
        }
        for &handle in &self.committed.live_order {
            let state = self.vehicle_state(handle)?;
            if state.status != VehicleStatus::Active {
                continue;
            }
            if !self.branch_origin_known(self.body_of(&state)?)
                || self.refuses_changed_branch(&state, source, &source.vehicle_state(handle)?)?
            {
                return Some(Some(handle));
            }
        }
        Some(None)
    }

    /// 修订切换：`self` 是目标修订，`source` 是切换之前，两边的车辆状态和预约相同。是否有车辆在切换以后才妨碍
    /// 预约持有者或为它腾让的车辆（联合设计 §6.11）。
    ///
    /// 两边的占用索引都须是当前的：判断能否略过旁支前车时，要查它前方的车辆。`None` 表示引用不一致。
    pub(crate) fn newly_obstructed(self, source: StepReadView<'_>) -> Option<bool> {
        let [ledger, before] = [self.conflict_read(), source.conflict_read()];
        for held in ledger.committed_reservations() {
            let owner = held.owner();
            let duties = ledger.duties_to(owner);
            let member = |read: StepReadView<'_>, held: &ConflictReservation| {
                read.holder_member(owner, held.passage_range(), held.downstream_target())
            };
            let holder = (
                member(self, held)?,
                member(source, &before.reservation(owner)?)?,
            );
            let obliged = duties.iter().zip(before.duties_to(owner));
            let obliged = obliged.map(|(after, before)| {
                Some((self.obliged_member(after)?, source.obliged_member(before)?))
            });
            for pair in core::iter::once(Some(holder)).chain(obliged) {
                let (after, before) = pair?;
                let mut obstructed = Some(false);
                self.visit_vehicles_ahead(after, |vehicle| {
                    // 仍为同一预约腾让的车辆还会前进，由“到位间距”核对。
                    if obstructed != Some(false)
                        || duties.iter().any(|duty| duty.vehicle == vehicle)
                    {
                        return;
                    }
                    obstructed = self
                        .obstructs(after, vehicle)
                        .and_then(|after| Some(after && !source.obstructs(before, vehicle)?));
                })?;
                if obstructed? {
                    return Some(true);
                }
            }
        }
        Some(false)
    }

    /// 车尾可能在 `member` 所需位置之后的间距以内的各辆车，包括旁支前车。同一辆车可以给出多次。
    fn visit_vehicles_ahead(
        self,
        member: StackMember,
        mut visit: impl FnMut(VehicleHandle),
    ) -> Option<()> {
        let StackMember {
            state,
            required,
            gap_mm,
            ..
        } = member;
        let body = self.body_of(&state)?;
        let clear_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?
            + i64::from(gap_mm);
        for edge in &body.route.edges[body.cursor..=body.route.cursor_before(clear_mm)] {
            for vehicle in self.derived.occupancy.edge_vehicles(edge.index()) {
                if vehicle != state.handle {
                    visit(vehicle);
                }
            }
        }
        self.visit_branch_leaders(state.handle, body, clear_mm - body.front_mm - 1, |leader| {
            visit(leader.vehicle);
        });
        Some(())
    }

    /// `vehicle` 是否在 `member` 前方，并且从所需位置到它的车尾不足 `member` 须留出的间距。
    ///
    /// 车尾按车身实际占用的路段计。可以略过的旁支前车除外（联合设计 §6.6）。
    fn obstructs(self, member: StackMember, vehicle: VehicleHandle) -> Option<bool> {
        let StackMember {
            state,
            required,
            gap_mm,
            ..
        } = member;
        let traffic = self.binding.revision.traffic();
        let body = self.body_of(&state)?;
        let other = self.body_of(&self.vehicle_state(vehicle)?)?;
        let required_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?;
        let short = |ahead_mm: i64| body.front_mm + ahead_mm - required_mm < i64::from(gap_mm);
        let ordinary = occupancy_front_gap(
            traffic.lane_lengths_millimetres(),
            &body.route.edges,
            body.cursor,
            body.progress_mm,
            &other.route.edges,
            other.cursor,
            other.progress_mm,
            other.length_mm,
        );
        if ordinary.is_some_and(short) {
            return Some(true);
        }
        match link(traffic, body, other).filter(|link| short(link.gap_mm)) {
            Some(link) => Some(!self.may_pass(&state, body, required_mm, vehicle, link)?),
            None => Some(false),
        }
    }
}
