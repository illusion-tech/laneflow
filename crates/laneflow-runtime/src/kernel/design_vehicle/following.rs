//! 借道的跟入条件使用拍初已提交的出现位置，不预支本拍拟取得或拟释放的预约。

use super::{Unresolved, VehicleDesignError, VehicleDesignTarget, target};
use crate::kernel::diverging::{self, Body, Standing};
use crate::kernel::phase::StepReadView;
use crate::kernel::state::WorldState;
use crate::kernel::tables::{for_each_occupancy_interval, occupancy_front_gap};
use crate::kernel::tick::{follower_feasible, follower_safe_room_um};
use crate::{ConflictPassageRange, VehicleState, VehicleStatus};

/// 以共同边为原点沿后车路线量取。两车的路线可以有不同的起点。
pub(super) struct LocalGap {
    pub(super) target: VehicleDesignTarget,
    pub(super) gap_mm: i64,
    pub(super) to_entry_mm: i64,
}

impl StepReadView<'_> {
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
    fn shared_entry_gap(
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
        if let Some(shared) = read.shared_gap(a, b, ordinary)? {
            let profile = self
                .binding
                .profiles
                .get(follower.profile)
                .ok_or(Unresolved)?;
            if shared.to_entry_mm <= 0
                || !follower_feasible(
                    follower.speed_mm_s,
                    profile.emergency_decel(),
                    follower_safe_room_um(shared.to_entry_mm, 0, follower.carry_um),
                )
            {
                self.require_gap(follower, shared.target, leader, shared.gap_mm)?;
            }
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
            let target = self.borrowed_follower(other, retained)?;
            self.check_borrowed_pair(other, target, candidate)?;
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
            let target = self.borrowed_follower(follower, held)?;
            for &other in self.live_vehicles() {
                if other == handle {
                    continue;
                }
                let leader = self.vehicle_state(other).ok_or(Unresolved)?;
                if leader.status == VehicleStatus::Active {
                    self.check_borrowed_pair(follower, target, leader)?;
                }
            }
        }
        Ok(())
    }
}
