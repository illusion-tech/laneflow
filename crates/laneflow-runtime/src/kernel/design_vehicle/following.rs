//! 借道的跟入条件使用拍初已提交的出现位置，不预支本拍拟取得或拟释放的预约。

use super::{Unresolved, VehicleDesignError, VehicleDesignTarget, target};
use crate::kernel::diverging::{self, Body, Standing};
use crate::kernel::phase::StepReadView;
use crate::kernel::state::WorldState;
use crate::kernel::tables::{for_each_occupancy_interval, occupancy_front_gap};
use crate::kernel::tick::{follower_feasible, follower_safe_room_um};
use crate::{ConflictPassageRange, VehicleState, VehicleStatus};

#[cfg(test)]
thread_local! {
    // 后车筛选之后访问的在册行数、实际检查的有序车对数。
    static GAP_WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
pub(crate) fn take_gap_work() -> (usize, usize) {
    GAP_WORK.take()
}

/// 以共同边为原点沿后车路线量取。两车的路线可以有不同的起点。
pub(super) struct LocalGap {
    pub(super) target: VehicleDesignTarget,
    pub(super) gap_mm: i64,
    pub(super) to_entry_mm: i64,
}

impl StepReadView<'_> {
    fn needs_shared_gap(
        self,
        follower: &VehicleState,
        to_entry_mm: i64,
    ) -> Result<bool, VehicleDesignError> {
        let profile = self
            .binding
            .profiles
            .get(follower.profile)
            .ok_or(Unresolved)?;
        Ok(to_entry_mm <= 0
            || !follower_feasible(
                follower.speed_mm_s,
                profile.emergency_decel(),
                follower_safe_room_um(to_entry_mm, 0, follower.carry_um),
            ))
    }

    /// 无自身借道约束时，只有共用进口或出口仍可能要求净距。只用已编译的
    /// 路线和车头位置，不依赖候选世界的占用索引，也不由前车的来路筛选。
    fn may_share_gap(self, follower: &VehicleState) -> Result<bool, VehicleDesignError> {
        let a = self.body_of(follower).ok_or(Unresolved)?;
        let reaches = |index| {
            let entry = a.route.mileage_mm(index, 0).ok_or(Unresolved)?;
            self.needs_shared_gap(follower, entry - a.front_mm)
        };
        let moves = self.binding.revision.traffic().maneuvers();
        let cursor = follower.route_edge_index;
        for path in self.binding.borrowed_paths() {
            let edges = moves.maneuver_path(path).ok_or(Unresolved)?.edges();
            // 与 shared_entry_gap 一致，前车尾恰在门线上也算。后车的路线
            // 可以只到进口，不要求它自己登记了穿过这道门的机动。
            let entry = *edges.first().ok_or(Unresolved)?;
            if let Some(at) = a.route.first_edge_occurrence_at_or_after(entry, cursor)
                && reaches(at)?
            {
                return Ok(true);
            }
            let exit = *edges.last().ok_or(Unresolved)?;
            let Some(first) = a.route.first_edge_occurrence_at_or_after(exit, cursor) else {
                continue;
            };
            // 回环中首次出现可能已经整车清尾，后续汇入仍要按各自的进口判断。
            for m in &a.route.maneuvers {
                let at = m.exit_route_edge_index;
                if at >= first
                    && a.route.edges[at as usize] == exit
                    && (at > cursor || a.progress_mm < a.length_mm)
                    && reaches(m.entry_route_edge_index)?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn longitudinal_gap(self, a: Body<'_>, b: Body<'_>) -> Option<i64> {
        occupancy_front_gap(
            self.binding.revision.traffic().lane_lengths_millimetres(),
            &a.route.edges,
            a.cursor,
            a.progress_mm,
            &b.route.edges,
            b.cursor,
            b.progress_mm,
            b.length_mm,
        )
    }

    /// 按后车本次出现定位出口，不依赖前车来路或预约。前车横跨接缝时，
    /// 同路后车量到实际车尾，另一来路上的后车量到汇入点。
    fn shared_exit_gap(
        self,
        a: Body<'_>,
        b: Body<'_>,
        gap_mm: i64,
    ) -> Result<Option<LocalGap>, VehicleDesignError> {
        let contact = a.front_mm + gap_mm;
        let moves = self.binding.revision.traffic().maneuvers();
        for m in &a.route.maneuvers {
            let index = m.exit_route_edge_index;
            if (index as usize) < a.cursor {
                continue;
            }
            let exit = a.route.mileage_mm(index, 0).ok_or(Unresolved)?;
            if contact + i64::from(b.length_mm) <= exit {
                break;
            }
            let edge = a.route.edges[index as usize];
            let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
            if a.front_mm - i64::from(a.length_mm) >= exit
                || contact - exit >= i64::from(lengths[edge.index()])
                || self.binding.borrowed_steering(m.path).is_some()
            {
                continue;
            }
            if contact < exit {
                // 共用边后的分支可能不再汇入，不能从车长推断出口已经被占用。
                let mut on_exit = false;
                for_each_occupancy_interval(
                    lengths,
                    &b.route.edges,
                    b.cursor,
                    b.progress_mm,
                    b.length_mm,
                    |part, _, _| on_exit |= part == edge,
                )
                .ok_or(Unresolved)?;
                if !on_exit {
                    continue;
                }
            }
            for path in self.binding.borrowed_paths() {
                if moves.maneuver_path(path).ok_or(Unresolved)?.edges().last() == Some(&edge) {
                    let start = a
                        .route
                        .mileage_mm(m.entry_route_edge_index, 0)
                        .ok_or(Unresolved)?;
                    return Ok(Some(LocalGap {
                        target: target(&self.binding.revision, m).ok_or(Unresolved)?,
                        gap_mm,
                        to_entry_mm: start - a.front_mm,
                    }));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn shared_gap(
        self,
        a: Body<'_>,
        b: Body<'_>,
        ordinary: Option<i64>,
    ) -> Result<Option<LocalGap>, VehicleDesignError> {
        let entry = self.shared_entry_gap(a, b)?;
        if let Some(gap) = ordinary
            && entry.as_ref().is_none_or(|g| g.gap_mm > gap)
            && let Some(exit) = self.shared_exit_gap(a, b, gap)?
        {
            return Ok(Some(exit));
        }
        Ok(entry)
    }

    /// 车尾恰到门时，正长占用可能已经转到不同分支。
    pub(super) fn shared_entry_gap(
        self,
        a: Body<'_>,
        b: Body<'_>,
    ) -> Result<Option<LocalGap>, VehicleDesignError> {
        let tail = b.front_mm - i64::from(b.length_mm);
        for lead in &b.route.maneuvers {
            let index = lead.entry_route_edge_index;
            if index as usize > b.cursor {
                break;
            }
            let start = b.route.mileage_mm(index, 0).ok_or(Unresolved)?;
            if tail < start || tail > b.route.mileage_mm(index + 1, 0).ok_or(Unresolved)? {
                continue;
            }
            let edge = b.route.edges[index as usize];
            let Some(offset) = a.route.edges[a.cursor..].iter().position(|&e| e == edge) else {
                continue;
            };
            let at = (a.cursor + offset) as u32;
            let distance = a.route.mileage_mm(at, 0).ok_or(Unresolved)? - a.front_mm;
            let gap_mm = distance + (tail - start);
            if gap_mm < 0 {
                continue;
            }
            let borrowed = if self.binding.borrowed_steering(lead.path).is_some() {
                lead
            } else if let Some(m) = a.route.maneuvers.iter().find(|m| {
                m.entry_route_edge_index == at && self.binding.borrowed_steering(m.path).is_some()
            }) {
                m
            } else {
                continue;
            };
            return Ok(Some(LocalGap {
                target: target(&self.binding.revision, borrowed).ok_or(Unresolved)?,
                gap_mm,
                to_entry_mm: distance,
            }));
        }
        Ok(None)
    }

    /// `acquired` 仅在复核已经形成的链时给出；同拍取得的两份借道预约不能成链。
    pub(in crate::kernel) fn borrowed_leader_exited(
        self,
        follower: ConflictPassageRange,
        leader: VehicleState,
        prior: ConflictPassageRange,
        acquired: Option<u64>,
    ) -> Option<bool> {
        if !self.binding.has_borrowed_turns() {
            return Some(true);
        }
        let following = self
            .compiled_route(follower.route())?
            .maneuvers
            .get(follower.maneuver_occurrence_index() as usize)?;
        if self.binding.borrowed_steering(following.path).is_none() {
            return Some(true);
        }
        let Some(held) = self.conflict_read().reservation(leader.handle) else {
            return Some(false);
        };
        if held.passage_range() != prior
            || acquired.is_some_and(|tick| held.acquired_tick() >= tick)
        {
            return Some(false);
        }
        self.borrowed_tail_at_exit(following.path, leader, prior)
    }

    pub(in crate::kernel) fn borrowed_tail_at_exit(
        self,
        path: laneflow_static_contract::ManeuverPathOrdinal,
        leader: VehicleState,
        prior: ConflictPassageRange,
    ) -> Option<bool> {
        if prior.route() != leader.route {
            return Some(false);
        }
        let route = self.compiled_route(leader.route)?;
        let leading = route
            .maneuvers
            .get(prior.maneuver_occurrence_index() as usize)?;
        let front = route.mileage_mm(leader.route_edge_index, leader.progress_mm)?;
        let exit = route.mileage_mm(leading.exit_route_edge_index, 0)?;
        // 车长和出口位置均为整数毫米，车头余数小于一毫米，不会改变此比较。
        Some(leading.path == path && front - i64::from(leader.length_mm) >= exit)
    }
}

impl WorldState {
    /// 按后车的出现定位。若已经无法在进口前停车，提前检查越过进口后可能接替的前车。
    fn borrowed_follower(
        &self,
        state: VehicleState,
        held: Option<u32>,
    ) -> Result<Option<VehicleDesignTarget>, VehicleDesignError> {
        let (route, scope) = self.active_path_scope(state, held)?;
        let profile = self.binding.profiles.get(state.profile).ok_or(Unresolved)?;
        for (index, m) in route.maneuvers.iter().enumerate() {
            if self.binding.borrowed_steering(m.path).is_none() {
                continue;
            }
            if m.entry_route_edge_index > scope.entered {
                let front = route
                    .mileage_mm(state.route_edge_index, state.progress_mm)
                    .ok_or(Unresolved)?;
                let entry = route
                    .mileage_mm(m.entry_route_edge_index, 0)
                    .ok_or(Unresolved)?;
                let room = follower_safe_room_um(entry - front, 0, state.carry_um);
                if follower_feasible(state.speed_mm_s, profile.emergency_decel(), room) {
                    break;
                }
            } else if !scope.in_borrowed_range(index, m) {
                continue;
            }
            return Ok(Some(target(&self.binding.revision, m).ok_or(Unresolved)?));
        }
        Ok(None)
    }

    fn check_borrowed_pair(
        &self,
        follower: VehicleState,
        own: Option<VehicleDesignTarget>,
        leader: VehicleState,
    ) -> Result<(), VehicleDesignError> {
        let read = self.read_view();
        let traffic = self.binding.revision.traffic();
        let a = read.body_of(&follower).ok_or(Unresolved)?;
        let b = read.body_of(&leader).ok_or(Unresolved)?;
        let ordinary = read.longitudinal_gap(a, b);
        if let Some(shared) = read.shared_gap(a, b, ordinary)?
            && read.needs_shared_gap(&follower, shared.to_entry_mm)?
        {
            self.require_gap(follower, shared.target, leader, shared.gap_mm)?;
        }
        if let Some(gap) = ordinary
            && let Some(upstream) = read.upstream_entry_gap(a, b, gap)?
            && read.needs_shared_gap(&follower, upstream.to_entry_mm)?
        {
            self.require_gap(follower, upstream.target, leader, gap)?;
        }
        let Some(target) = own else {
            return Ok(());
        };
        let branch = diverging::stands(traffic, a, b).map(|standing| match standing {
            Standing::Leads(link) => link.gap_mm,
            Standing::Level => 0,
        });
        let Some(gap_mm) = ordinary.into_iter().chain(branch).min() else {
            return Ok(());
        };
        self.require_gap(follower, target, leader, gap_mm)
    }

    fn require_gap(
        &self,
        follower: VehicleState,
        target: VehicleDesignTarget,
        leader: VehicleState,
        gap_mm: i64,
    ) -> Result<(), VehicleDesignError> {
        let read = self.read_view();
        // 1000g − c ≥ 1000。跟车停车界已扣 1 mm，此处只拒绝被截成零的相切状态。
        if gap_mm < 1 + i64::from(follower.carry_um != 0)
            || !read.stops_behind(&follower, gap_mm).ok_or(Unresolved)?
        {
            return Err(VehicleDesignError::BorrowedGap {
                target,
                leader: leader.handle,
                follower: follower.handle,
                gap_mm,
                carry_um: follower.carry_um,
            });
        }
        Ok(())
    }

    /// 横移授权后，目标车道仍可出现新队尾。投放和冷恢复都用与运动提案相同
    /// 的查询起点核对停车界。只有真实游标参与占用和前车位置计算。
    fn following_positions(
        &self,
        vehicle: VehicleState,
    ) -> Result<impl Iterator<Item = VehicleState>, VehicleDesignError> {
        let read = self.read_view();
        let projected = if let Some((record, plan)) = read.selected_handoff(vehicle.handle) {
            let route = read.compiled_route(vehicle.route).ok_or(Unresolved)?;
            let path = record
                .selected_path(read, route, vehicle, plan)
                .ok_or(Unresolved)?;
            StepReadView::borrowed_target_position(vehicle, record, path.terminal_front)?.filter(
                |p| {
                    p.route_edge_index != vehicle.route_edge_index
                        || p.progress_mm != vehicle.progress_mm
                        || p.carry_um != vehicle.carry_um
                },
            )
        } else {
            None
        };
        Ok(std::iter::once(vehicle).chain(projected))
    }

    /// 插入、离场和重绑时，候选既可能是后车，也可能成为原路线上的新前车。
    pub(in crate::kernel) fn check_borrowed_neighbors(
        &self,
        candidate: VehicleState,
        held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        if !self.binding.has_borrowed_turns() {
            return Ok(());
        }
        let own = self.borrowed_follower(candidate, held)?;
        for &handle in self.live_vehicles() {
            if handle == candidate.handle {
                continue;
            }
            let other = self.vehicle_state(handle).ok_or(Unresolved)?;
            if other.status != VehicleStatus::Active {
                continue;
            }
            self.check_borrowed_pair(candidate, own, other)?;
            let retained = self
                .conflict_reservation(handle)
                .map(|r| r.maneuver_occurrence_index());
            for position in self.following_positions(other)? {
                let target = self.borrowed_follower(position, retained)?;
                self.check_borrowed_pair(position, target, candidate)?;
            }
        }
        Ok(())
    }

    /// 捕获、恢复与切换从已提交位置复算。不能假定占用索引已经随候选世界重建。
    pub(crate) fn check_borrowed_gaps(&self) -> Result<(), VehicleDesignError> {
        if !self.binding.has_borrowed_turns() {
            return Ok(());
        }
        for &handle in self.live_vehicles() {
            let follower = self.vehicle_state(handle).ok_or(Unresolved)?;
            if follower.status != VehicleStatus::Active {
                continue;
            }
            let held = self
                .conflict_reservation(handle)
                .map(|r| r.maneuver_occurrence_index());
            for position in self.following_positions(follower)? {
                self.check_leaders_for(position, held)?;
            }
        }
        Ok(())
    }

    fn check_leaders_for(
        &self,
        follower: VehicleState,
        held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        let target = self.borrowed_follower(follower, held)?;
        if target.is_none() && !self.read_view().may_share_gap(&follower)? {
            return Ok(());
        }
        for &other in self.live_vehicles() {
            #[cfg(test)]
            GAP_WORK.set((GAP_WORK.get().0 + 1, GAP_WORK.get().1));
            if other == follower.handle {
                continue;
            }
            let leader = self.vehicle_state(other).ok_or(Unresolved)?;
            if leader.status == VehicleStatus::Active {
                #[cfg(test)]
                GAP_WORK.set((GAP_WORK.get().0, GAP_WORK.get().1 + 1));
                self.check_borrowed_pair(follower, target, leader)?;
            }
        }
        Ok(())
    }
}
