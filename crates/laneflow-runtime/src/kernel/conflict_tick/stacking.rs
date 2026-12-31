//! 联合设计 §6.11：叠放序列，以及候选获准所需的空间。
//!
//! 序列每次从拍初已提交状态求出。正式授权、拍初预览和新生成准入都用这里的结论。候选获准并过门以后，
//! 序列中还须前进的车辆作为腾让义务随预约保存，此后只读记录，不再从车辆位置推导。

use laneflow_static_network::BoundedDistance;

use super::task_view::DownstreamEvalError;
use super::{StagedPassages, covered, gate_boundary};
use crate::kernel::conflict::{
    ClearingDuty, ConflictAcquireError, ConflictRead, ConflictReservation, downstream_claim_target,
    leader_window_offset_mm,
};
use crate::kernel::diverging::Body;
use crate::kernel::phase::StepReadView;
use crate::kernel::tables::CompiledRoute;
use crate::kernel::world::ReservationDownstreamClaimPlan;
use crate::{
    ConflictPassageRange, DownstreamRoutePoint, ParkingBinding, VehicleHandle, VehicleState,
};

use super::ConflictInvariant;

/// 限时驶离条件：不属于跟入链的成员按拍初速度须在这么久之内驶到所需位置。
const LEAVE_WITHIN_S: i64 = 3;

/// 候选跟入时，决定跟入链成员及其通行段的授权。
#[derive(Clone, Copy)]
pub(in crate::kernel) struct Platoon<'a> {
    pub(super) conflict: ConflictRead<'a>,
    pub(super) staged: StagedPassages<'a>,
}

impl Platoon<'_> {
    /// 跟入链的车辆数；各冲突区的持有者不同或没有持有者时为空。
    fn owners(
        self,
        occurrences: &[crate::kernel::tables::ConflictPassageOccurrence],
    ) -> Option<u64> {
        let owners = self.conflict.zone_owner_count(occurrences.first()?.zone);
        (owners != 0
            && occurrences
                .iter()
                .all(|row| self.conflict.zone_owner_count(row.zone) == owners))
        .then_some(owners)
    }

    fn range_of(self, vehicle: VehicleHandle) -> Option<ConflictPassageRange> {
        self.conflict
            .reservation(vehicle)
            .map(|held| held.passage_range())
            .or_else(|| self.staged.range_for(vehicle))
    }
}

/// 候选或叠放序列中的一辆车，须驶到 `required` 并在其后留出 `gap_mm`。
#[derive(Clone, Copy)]
pub(in crate::kernel) struct StackMember {
    pub(in crate::kernel) state: VehicleState,
    /// 车头须驶到的位置，以它自己的路线表示。
    pub(in crate::kernel) required: DownstreamRoutePoint,
    pub(in crate::kernel) gap_mm: u32,
    /// 是否按叠放取得，此时 `gap_mm` 是叠放间距，否则是本门的单车间距。
    pub(in crate::kernel) stacked: bool,
    /// 是否属于跟入链。
    pub(super) chained: bool,
}

impl StackMember {
    /// `stacked` 时 `gap_mm` 是叠放间距，否则是本门的单车间距。
    pub(in crate::kernel) const fn new(
        state: VehicleState,
        required: DownstreamRoutePoint,
        gap_mm: u32,
        stacked: bool,
    ) -> Self {
        Self {
            state,
            required,
            gap_mm,
            stacked,
            chained: false,
        }
    }

    /// 车头是否已到达所需位置。
    pub(in crate::kernel) fn arrived(&self) -> bool {
        self.required.reached_by((&self.state).into())
    }
}

/// `members` 中候选以外的各辆对候选的腾让义务；`members` 从候选开始，由后向前。
///
/// 第一辆已到位的成员和它更前方的成员没有义务。
pub(super) fn duties_owed(members: &[StackMember]) -> impl Iterator<Item = ClearingDuty> + '_ {
    let ahead = members.split_first();
    ahead.into_iter().flat_map(|(candidate, ahead)| {
        ahead
            .iter()
            .take_while(|member| !member.arrived())
            .map(|member| ClearingDuty {
                beneficiary: candidate.state.handle,
                vehicle: member.state.handle,
                required: member.required,
            })
    })
}

/// 求值途中最前的一辆车。
struct Foremost<'a> {
    state: VehicleState,
    body: Body<'a>,
    /// 车头在候选路线上的里程。
    front_mm: i64,
    required: DownstreamRoutePoint,
    /// 所需位置在它自己路线上的里程。
    required_mm: i64,
    chained: bool,
}

impl Foremost<'_> {
    fn member(&self, gap_mm: u32, stacked: bool) -> StackMember {
        StackMember {
            chained: self.chained,
            ..StackMember::new(self.state, self.required, gap_mm, stacked)
        }
    }
}

/// 最前一辆车的前方。
enum Ahead {
    /// 前车都让出了空间，或者可以略过。
    Clear,
    /// 前车没有让出空间，须计入序列；给出它的车尾到最前一辆车头的距离。
    Occupied(VehicleHandle, i64),
    /// 前车没有让出空间，也不能计入。
    Blocked,
}

/// 从 `cursor` 边上的 `start_mm` 沿 `route` 往前，车头在 `front_mm` 的车辆是否已经遇到过一次。
///
/// 只有循环路线会这样。前方各车此时已围成一圈，再计入同一辆车也腾不出空间。
fn met_before(route: &CompiledRoute, cursor: u32, start_mm: i64, front_mm: i64) -> Option<bool> {
    let here = u32::try_from(route.cursor_before(front_mm)).ok()?;
    let edge = route.edges[here as usize];
    let progress_mm = front_mm - route.mileage_mm(here, 0)?;
    let mut earlier = cursor;
    while let Some(hop) = route
        .first_edge_occurrence_at_or_after(edge, earlier)
        .filter(|hop| *hop < here)
    {
        if route.mileage_mm(hop, 0)? + progress_mm > start_mm {
            return Some(true);
        }
        earlier = hop + 1;
    }
    Some(false)
}

impl<'a> StepReadView<'a> {
    /// `candidate` 在 `range` 的 Gate 获准所需的声明计划；空间条件或限时驶离条件不成立时为空。
    ///
    /// `platoon` 为空时没有跟入链。候选和序列的每一辆依次交给 `visit`，由后向前；空间条件随后
    /// 仍可能不成立。
    pub(in crate::kernel) fn stacked_storage<E: From<ConflictInvariant>>(
        self,
        candidate: VehicleState,
        range: ConflictPassageRange,
        platoon: Option<Platoon<'_>>,
        mut visit: impl FnMut(StackMember) -> Result<(), E>,
    ) -> Result<Option<ReservationDownstreamClaimPlan>, E> {
        let gate = range.admission_gate_hop();
        let Some(single) = self.single_storage(candidate, range)? else {
            return Ok(None);
        };
        let route = self
            .compiled_route(range.route())
            .ok_or(ConflictInvariant)?;
        let occurrences = covered(route, gate).ok_or(ConflictInvariant)?;
        let owners = match platoon.map(|platoon| platoon.owners(occurrences)) {
            None => 0,
            Some(Some(owners)) => owners,
            Some(None) => return Ok(None),
        };
        let body = self.body_of(&candidate).ok_or(ConflictInvariant)?;
        let start_mm = body.front_mm;
        let mut target = single.target();
        let mut target_mm = route
            .mileage_mm(target.route_edge_index(), target.progress_mm())
            .ok_or(ConflictInvariant)?;
        let mut last = Foremost {
            state: candidate,
            body,
            front_mm: body.front_mm,
            required: target,
            required_mm: target_mm,
            chained: false,
        };
        let mut gap_mm = single.gap_mm();
        let mut stops = None;
        let mut count = 0;
        loop {
            let chained = count < owners;
            let ahead = if chained {
                self.nearest_leader(last.state.handle, last.body, u32::MAX)
                    .filter(|leader| {
                        leader.branch.is_none()
                            && platoon.is_some_and(|platoon| {
                                platoon
                                    .conflict
                                    .holds_ordinary_occurrences(leader.vehicle, occurrences)
                            })
                    })
                    .map_or(Ahead::Blocked, |leader| {
                        Ahead::Occupied(leader.vehicle, leader.gap_mm)
                    })
            } else {
                self.ahead_of(&last.state, last.body, last.required_mm, gap_mm)
                    .ok_or(ConflictInvariant)?
            };
            let (vehicle, clear_mm) = match ahead {
                Ahead::Clear => break,
                Ahead::Blocked => return Ok(None),
                Ahead::Occupied(vehicle, clear_mm) => (vehicle, clear_mm),
            };
            let state = self.state_or_new(vehicle).ok_or(ConflictInvariant)?;
            if state.handle == candidate.handle {
                return Ok(None);
            }
            let body = self.body_of(&state).ok_or(ConflictInvariant)?;
            let length_mm = body.covered_mm().ok_or(ConflictInvariant)?;
            // 横移到当前车道、车尾还在路段起点之前的车辆，不能只算到起点。
            if length_mm < i64::from(state.length_mm)
                && body.route.ordinary_leg_start(body.cursor) != 0
            {
                return Ok(None);
            }
            let front_mm = last.front_mm + clear_mm + length_mm;
            if met_before(route, candidate.route_edge_index, start_mm, front_mm)
                .ok_or(ConflictInvariant)?
            {
                return Ok(None);
            }
            gap_mm = self.stack_gap_mm(&last.state).ok_or(ConflictInvariant)?;
            let Some(added_mm) = gap_mm.checked_add(state.length_mm) else {
                return Ok(None);
            };
            target_mm += i64::from(added_mm);
            let remaining_mm = target_mm - front_mm;
            if !chained
                && i64::from(state.speed_mm_s) * LEAVE_WITHIN_S < remaining_mm
                && *match &mut stops {
                    Some(stops) => stops,
                    None => stops.insert(self.stops_at_gate(candidate, gate)?),
                }
            {
                return Ok(None);
            }
            target = match downstream_claim_target(
                &route.edges,
                self.binding.revision.traffic().lane_lengths_millimetres(),
                target,
                added_mm,
            ) {
                Ok(target) => target,
                Err(ConflictAcquireError::NoGrant(_)) => return Ok(None),
                Err(_) => return Err(ConflictInvariant.into()),
            };
            let Ok(plan) = self.extend_downstream_claim_plan(single, gate, target) else {
                return Ok(None);
            };
            // 与候选同在一处的成员，所需位置之后的间距在候选的声明以内。
            let aligned = |last: &Foremost<'_>| {
                last.state.route == candidate.route && last.front_mm == last.body.front_mm
            };
            let member = last.member(gap_mm, true);
            if !aligned(&last) && !self.claims_cover_gap(plan, member)? {
                return Ok(None);
            }
            visit(member)?;
            let required_mm = body.front_mm + remaining_mm;
            let rear_mm = (front_mm - length_mm, body.front_mm - length_mm);
            if !self
                .same_edges(
                    (route, rear_mm.0),
                    (body.route, rear_mm.1),
                    target_mm - rear_mm.0,
                )
                .ok_or(ConflictInvariant)?
            {
                return Ok(None);
            }
            let Some(required) = self.point_at(body.route, required_mm) else {
                return Ok(None);
            };
            // 本拍的授予只对跟入链成员有效；其他成员只看已提交的预约。
            let held = if chained {
                let Some(held) = platoon.and_then(|platoon| platoon.range_of(vehicle)) else {
                    return Ok(None);
                };
                if !self
                    .borrowed_leader_exited(range, state, held, None)
                    .ok_or(ConflictInvariant)?
                {
                    return Ok(None);
                }
                Some(held)
            } else {
                self.conflict_read()
                    .reservation(vehicle)
                    .map(|held| held.passage_range())
            }
            .map(|held| held.admission_gate_hop());
            if remaining_mm > 0
                && !self
                    .own_bounds_allow(&state, held, required)
                    .ok_or(ConflictInvariant)?
            {
                return Ok(None);
            }
            last = Foremost {
                state,
                body,
                front_mm,
                required,
                required_mm,
                chained,
            };
            gap_mm = self.stack_gap_mm(&state).ok_or(ConflictInvariant)?;
            count += 1;
        }
        let member = last.member(gap_mm, count != 0);
        let plan = if count == 0 {
            single
        } else {
            let Ok(plan) = self.extend_downstream_claim_plan(single, gate, target) else {
                return Ok(None);
            };
            // 最前一辆的间距和此后的路线可以与候选不同，它的间距段须由候选的声明覆盖。
            if !self.claims_cover_gap(plan, member)? {
                return Ok(None);
            }
            plan
        };
        visit(member)?;
        Ok(Some(plan))
    }

    /// 预约持有者清空时须到达的位置，以及其后须留出的间距。`end` 是授权终点。
    pub(in crate::kernel) fn holder_member(
        self,
        owner: VehicleHandle,
        range: ConflictPassageRange,
        end: DownstreamRoutePoint,
    ) -> Option<StackMember> {
        let state = self.vehicle_state(owner)?;
        let [_, single] = self.reservation_clearance(range, state.length_mm).ok()?;
        // 终点在单车授权之后的，是按叠放取得的。
        let stacked = single != end;
        let gap_mm = if stacked {
            self.stack_gap_mm(&state)?
        } else {
            self.single_gap_mm(&state, range, single)?
        };
        Some(StackMember::new(state, single, gap_mm, stacked))
    }

    /// 负有腾让义务的车辆，以及它须到达的位置和其后的叠放间距。
    pub(in crate::kernel) fn obliged_member(self, duty: &ClearingDuty) -> Option<StackMember> {
        let state = self.vehicle_state(duty.vehicle)?;
        let gap_mm = self.stack_gap_mm(&state)?;
        Some(StackMember::new(state, duty.required, gap_mm, true))
    }

    /// 已提交的预约中还没有清空的持有者，以及为它们腾让的车辆。
    pub(in crate::kernel) fn clearing_members(
        self,
        held: &ConflictReservation,
    ) -> impl Iterator<Item = Option<StackMember>> + 'a {
        let holder =
            self.holder_member(held.owner(), held.passage_range(), held.downstream_target());
        let obliged = self.conflict_read().duties_to(held.owner()).iter();
        core::iter::once(holder)
            .chain(obliged.map(move |duty| self.obliged_member(duty)))
            .filter(|member| !matches!(member, Some(member) if member.arrived()))
    }

    /// 单车授权的声明计划。所需位置越过候选自己的硬边界或路线终点时为空，不看前车。
    pub(super) fn single_storage(
        self,
        candidate: VehicleState,
        range: ConflictPassageRange,
    ) -> Result<Option<ReservationDownstreamClaimPlan>, ConflictInvariant> {
        let plan = match self.reservation_downstream_claim_plan(range, candidate) {
            Ok(plan) => plan,
            Err(ConflictAcquireError::NoGrant(_)) => return Ok(None),
            Err(_) => return Err(ConflictInvariant),
        };
        match self.committed_downstream_bounds_allow(
            candidate,
            range.admission_gate_hop(),
            plan.target(),
        ) {
            Ok(()) => Ok(Some(plan)),
            Err(DownstreamEvalError::NoGrant) => Ok(None),
            Err(DownstreamEvalError::Invariant) => Err(ConflictInvariant),
        }
    }

    /// `state` 到路线里程 `required_mm` 及其后 `gap_mm` 以内的前车。`None` 表示车辆、路线或车型不一致。
    fn ahead_of(
        self,
        state: &VehicleState,
        body: Body<'a>,
        required_mm: i64,
        gap_mm: u32,
    ) -> Option<Ahead> {
        let within_mm = required_mm - body.front_mm + leader_window_offset_mm(gap_mm);
        if within_mm < 0 {
            return Some(Ahead::Clear);
        }
        // 超出有限毫米窗口的空间无法证明，按没有让出处理，与所需位置本身超出窗口时相同。
        let Ok(window_mm) = u32::try_from(within_mm) else {
            return Some(Ahead::Blocked);
        };
        let ordinary = self.nearest_ordinary_leader(state.handle, body, window_mm);
        // 更远的旁支前车也在这辆前车的前方，轮到它时再看。
        let nearer_mm = ordinary.map_or(within_mm, |leader| leader.gap_mm);
        if !self.branch_leaders_passable(state, body, required_mm, nearer_mm)? {
            return Some(Ahead::Blocked);
        }
        Some(ordinary.map_or(Ahead::Clear, |leader| {
            Ahead::Occupied(leader.vehicle, leader.gap_mm)
        }))
    }

    /// 前车是否都让出了到 `required` 为止的路段和其后的 `gap_mm`，可以略过的旁支前车除外。
    #[cfg(test)]
    pub(in crate::kernel) fn leaders_leave_room(
        self,
        state: &VehicleState,
        required: DownstreamRoutePoint,
        gap_mm: u32,
    ) -> Option<bool> {
        let body = self.body_of(state)?;
        let required_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?;
        let ahead = self.ahead_of(state, body, required_mm, gap_mm)?;
        Some(matches!(ahead, Ahead::Clear))
    }

    /// 已提交的车辆，或者准入预检中的新车。
    fn state_or_new(self, vehicle: VehicleHandle) -> Option<VehicleState> {
        match self.new_vehicle {
            Some(new) if new.state.handle == vehicle => Some(*new.state),
            _ => self.vehicle_state(vehicle),
        }
    }

    /// 车辆自身的硬边界都不早于 `required`：尚未获准的 Gate、登记横移的源边末端和预约的停车入口。
    ///
    /// `held_gate` 是它已经获准的 Gate。拍初还没有越过的其他 Gate 都是边界，不看本拍是否获准。
    pub(in crate::kernel) fn own_bounds_allow(
        self,
        state: &VehicleState,
        held_gate: Option<u32>,
        required: DownstreamRoutePoint,
    ) -> Option<bool> {
        Some(self.road_allows(state, held_gate, required)? && self.stop_allows(state, required)?)
    }

    /// 车辆预约的停车入口不早于 `required`；没有预约时总是成立。
    fn stop_allows(self, state: &VehicleState, required: DownstreamRoutePoint) -> Option<bool> {
        let Some(ParkingBinding::Reserved(stop)) = self.committed.parking.binding(state.handle)
        else {
            return Some(true);
        };
        let (_, progress_mm) = self.reservation_anchor(stop)?;
        let stop = DownstreamRoutePoint::new(stop.entry_route_occurrence(), progress_mm, 0)?;
        Some(required <= stop)
    }

    /// 尚未获准的 Gate 和登记横移的源边末端不早于 `required`，见 [`Self::own_bounds_allow`]。
    pub(in crate::kernel) fn road_allows(
        self,
        state: &VehicleState,
        held_gate: Option<u32>,
        required: DownstreamRoutePoint,
    ) -> Option<bool> {
        let route = self.compiled_route(state.route)?;
        let cursor = state.route_edge_index;
        // 车头恰在边的起点时，上一道 Gate 若须授权而没有获准，就还没有越过。
        let at_line = state.progress_mm == 0 && state.carry_um == 0;
        let first = cursor.saturating_sub(u32::from(at_line));
        let next = route.gate_hops.partition_point(|hop| *hop < first);
        let gate = route.gate_hops[next..].iter().copied().find(|&hop| {
            Some(hop) != held_gate
                && (hop >= cursor || covered(route, hop).is_some_and(|rows| !rows.is_empty()))
        });
        // 车头交接后游标已在目标边上，不再受这次横移限制。
        if let Some(hop) = gate.into_iter().chain(route.next_handoff_hop(cursor)).min()
            && required > gate_boundary(hop).ok()?
        {
            return Some(false);
        }
        Some(true)
    }

    /// `plan` 的声明是否覆盖 `member` 所需位置之后的间距段（联合设计 §6.11）。
    fn claims_cover_gap(
        self,
        plan: ReservationDownstreamClaimPlan,
        member: StackMember,
    ) -> Result<bool, ConflictInvariant> {
        let mut covered = true;
        self.compiled_route(member.state.route)
            .ok_or(ConflictInvariant)?
            .visit_gap_span(
                self.binding.revision.traffic(),
                member.required,
                member.gap_mm,
                |span| {
                    let mut held = false;
                    covered &= self
                        .visit_downstream_claims(plan, |claim| {
                            held |= claim.covers(plan.gap_mm(), span);
                        })
                        .is_ok()
                        && held;
                },
            );
        Ok(covered)
    }

    /// 两条路线各从给定里程起，`length_mm` 以内经过的边和位置都相同。
    pub(in crate::kernel) fn same_edges(
        self,
        (one, one_mm): (&CompiledRoute, i64),
        (two, two_mm): (&CompiledRoute, i64),
        length_mm: i64,
    ) -> Option<bool> {
        if length_mm <= 0 || (core::ptr::eq(one, two) && one_mm == two_mm) {
            return Some(true);
        }
        let start = |route: &CompiledRoute, mm: i64| {
            let cursor = route.cursor_before(mm + 1);
            let edge_mm = route.mileage_mm(u32::try_from(cursor).ok()?, 0)?;
            Some((cursor, mm - edge_mm))
        };
        let (mut left, offset_mm) = start(one, one_mm)?;
        let (mut right, other_mm) = start(two, two_mm)?;
        if offset_mm != other_mm {
            return Some(false);
        }
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let mut passed_mm = -offset_mm;
        while passed_mm < length_mm {
            let (Some(edge), Some(other)) = (one.edges.get(left), two.edges.get(right)) else {
                return Some(false);
            };
            if edge != other {
                return Some(false);
            }
            passed_mm += i64::from(*lengths.get(edge.index())?);
            left += 1;
            right += 1;
        }
        Some(true)
    }

    /// 路线里程 `mileage_mm` 处的规范位置；越过路线终点时为空。
    pub(in crate::kernel) fn point_at(
        self,
        route: &CompiledRoute,
        mileage_mm: i64,
    ) -> Option<DownstreamRoutePoint> {
        let cursor = route.cursor_before(mileage_mm);
        let index = u32::try_from(cursor).ok()?;
        let progress_mm = u32::try_from(mileage_mm - route.mileage_mm(index, 0)?).ok()?;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let length_mm = *lengths.get(route.edges[cursor].index())?;
        if progress_mm > length_mm {
            return None;
        }
        // 边末写作下一条边的起点，只有路线终点除外。
        if progress_mm == length_mm && cursor + 1 < route.edges.len() {
            return DownstreamRoutePoint::new(index + 1, 0, 0);
        }
        DownstreamRoutePoint::new(index, progress_mm, 0)
    }

    /// 车头到 `hop` 处 Gate 的距离。
    pub(super) fn distance_to_gate(
        self,
        state: VehicleState,
        hop: u32,
    ) -> Result<BoundedDistance, ConflictInvariant> {
        let route = self.compiled_route(state.route).ok_or(ConflictInvariant)?;
        crate::kernel::tables::distance_to_occurrence_start(
            &route.occurrence_segments,
            &route.occurrence_offsets,
            &route.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            hop as usize + 1,
        )
        .ok_or(ConflictInvariant)
    }

    /// 车辆按拍初速度以紧急减速度还能停在 `hop` 处的 Gate 前。
    ///
    /// 整数几何 §5.1 的连续可停判据，与黄灯豁免相同；离散位移余数由运动提交处理。
    pub(super) fn stops_at_gate(
        self,
        state: VehicleState,
        hop: u32,
    ) -> Result<bool, ConflictInvariant> {
        let BoundedDistance::Finite(gate_mm) = self.distance_to_gate(state, hop)? else {
            return Ok(true);
        };
        let profile = self
            .binding
            .profiles
            .get(state.profile)
            .ok_or(ConflictInvariant)?;
        Ok(
            laneflow_motion_kernel::stop_distance_um(state.speed_mm_s, profile.emergency_decel())
                <= u64::from(gate_mm) * 1_000,
        )
    }
}
