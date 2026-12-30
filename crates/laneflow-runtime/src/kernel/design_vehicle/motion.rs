//! 复核本拍实际行程，包括整毫米提交、余数、越过的短边和候选终速。
//! 必须在提交前使用拍初占用。前车本拍驶离或交接不能增加后车的停车空间。

use super::{CompiledRoute, Scope, Unresolved, VehicleDesignError};
use crate::kernel::diverging::Body;
use crate::kernel::motion_updates::MotionUpdates;
use crate::kernel::phase::StepReadView;
use crate::kernel::tick::{follower_safe_room_um, leader_query_horizon};
use crate::kernel::vehicle_store::MotionRead;
use crate::{StepError, VehicleState, VehicleStatus};
use laneflow_motion_kernel::stop_distance_um;
use laneflow_static_contract::MAX_SPEED_MM_S;
use laneflow_static_network::VehicleProfileView;

#[derive(Clone, Copy)]
pub(in crate::kernel) enum MotionRange {
    Outside,
    Approaching(i64),
    Entered,
}

impl MotionRange {
    pub(in crate::kernel) fn near(self) -> bool {
        !matches!(self, Self::Outside)
    }
}

impl StepReadView<'_> {
    /// 前视窗含最大加速一拍的行程、紧急停车距离、余数和舍入余量。
    /// 即使本拍穿过整个进口边，也须自拍初按同一净距约束求解。
    pub(in crate::kernel) fn borrowed_motion_scope(
        self,
        state: impl MotionRead,
        route: &CompiledRoute,
        horizon_mm: u32,
    ) -> Option<MotionRange> {
        let position = state.position();
        let held = self
            .conflict_read()
            .reservation(state.handle())
            .map(|r| r.maneuver_occurrence_index());
        let scope = Scope::active(
            route,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            position.route_edge_index,
            position.progress_mm,
            position.carry_um,
            state.length_mm(),
            held,
        )
        .ok()?;
        for (n, m) in route.maneuvers.iter().enumerate() {
            if self.binding.borrowed_steering(m.path).is_none() {
                continue;
            }
            if m.entry_route_edge_index > scope.entered {
                let start = route.mileage_mm(m.entry_route_edge_index, 0)?;
                let front = route.mileage_mm(position.route_edge_index, position.progress_mm)?;
                if start - front <= i64::from(horizon_mm) {
                    return Some(MotionRange::Approaching(start - front));
                }
                break;
            }
            if scope.in_borrowed_range(n, m) {
                return Some(MotionRange::Entered);
            }
        }
        Some(MotionRange::Outside)
    }

    /// 进口上查最近实车。车尾恰到门线时进口占用长度为零，还要查未释放的预约。
    /// 保留准入试算中尚未落槽的新前车。更近的普通车仍按自己的间距判定。
    pub(in crate::kernel) fn shared_motion_leader(
        self,
        state: impl MotionRead,
        route: &CompiledRoute,
        horizon_mm: u32,
    ) -> Result<Option<(i64, u32, MotionRange)>, VehicleDesignError> {
        let pos = state.position();
        let body = Body::new(
            route,
            pos.route_edge_index,
            pos.progress_mm,
            state.length_mm(),
        )
        .ok_or(Unresolved)?;
        // 出口只需查询真实纵向占用。进口还需覆盖车尾恰在门线上的预约。
        let moves = self.binding.revision.traffic().maneuvers();
        let edges = body.edges_within(i64::from(horizon_mm) + 1);
        let mut affected = route.maneuvers.iter().any(|m| {
            // 前车可能已经横跨接缝，车尾落在前视窗内，出口本身还在窗外。
            m.exit_route_edge_index as usize >= body.cursor
                && (m.entry_route_edge_index as usize) < body.cursor + edges.len()
                && self.binding.borrowed_steering(m.path).is_none()
        });
        let mut near_gate = false;
        for (offset, &edge) in edges.iter().enumerate() {
            if moves
                .transition_candidates(edge)
                .ok_or(Unresolved)?
                .iter()
                .any(|m| {
                    m.transition_index() == 0
                        && self.binding.borrowed_steering(m.maneuver_path()).is_some()
                })
            {
                affected = true;
                let end = route.mileage_mm((body.cursor + offset + 1) as u32, 0);
                near_gate |= end.is_some_and(|s| s - body.front_mm <= i64::from(horizon_mm));
            }
        }
        if !affected {
            return Ok(None);
        }
        let nearest = self.nearest_leader(state.handle(), body, horizon_mm);
        let mut best: Option<(i64, u32, MotionRange)> = None;
        let mut inspect = |v: VehicleState| -> Result<(), VehicleDesignError> {
            if v.handle == state.handle() {
                return Ok(());
            }
            let leader = self.body_of(&v).ok_or(Unresolved)?;
            let gap = self.longitudinal_gap(body, leader);
            if let Some(shared) = self.shared_gap(body, leader, gap)?
                && shared.gap_mm <= i64::from(horizon_mm)
                && nearest.is_none_or(|n| n.gap_mm >= shared.gap_mm)
            {
                let range = if shared.to_entry_mm > 0 {
                    MotionRange::Approaching(shared.to_entry_mm)
                } else {
                    MotionRange::Entered
                };
                if best.is_none_or(|(g, s, _)| (shared.gap_mm, v.speed_mm_s) < (g, s)) {
                    best = Some((shared.gap_mm, v.speed_mm_s, range));
                }
            }
            Ok(())
        };
        if let Some(n) = nearest {
            let v = self
                .new_vehicle
                .filter(|new| new.state.handle == n.vehicle)
                .map(|new| *new.state)
                .or_else(|| self.vehicle_state(n.vehicle))
                .ok_or(Unresolved)?;
            inspect(v)?;
        }
        if near_gate {
            for held in self.conflict_read().committed_reservations() {
                inspect(self.vehicle_state(held.owner()).ok_or(Unresolved)?)?;
            }
        }
        Ok(best)
    }

    pub(in crate::kernel) fn validate_borrowed_motion(
        self,
        updates: &MotionUpdates,
        delta_s: f32,
    ) -> Result<(), StepError> {
        for (_, after) in updates.iter(&self.committed.vehicles) {
            let invalid = StepError::BorrowedMotion(after.handle);
            let before = self.vehicle_state(after.handle).ok_or(invalid)?;
            if before.status != VehicleStatus::Active {
                continue;
            }
            let route = self.compiled_route(before.route).ok_or(invalid)?;
            let profile = self.binding.profiles.get(before.profile).ok_or(invalid)?;
            let horizon =
                leader_query_horizon(before.speed_mm_s, profile, delta_s).ok_or(invalid)?;
            let range = self
                .borrowed_motion_scope(&before, route, horizon.bumper_gap_mm)
                .ok_or(invalid)?;
            let shared = self
                .shared_motion_leader(&before, route, horizon.bumper_gap_mm)
                .map_err(|_| invalid)?;
            let scope = match (range, shared) {
                (MotionRange::Outside, None) => continue,
                (_, Some((_, _, MotionRange::Entered))) => MotionRange::Entered,
                (MotionRange::Outside, Some((_, _, r))) => r,
                (MotionRange::Approaching(d), Some((_, _, MotionRange::Approaching(e)))) => {
                    MotionRange::Approaching(d.min(e))
                }
                _ => range,
            };
            let start = route
                .mileage_mm(before.route_edge_index, before.progress_mm)
                .ok_or(invalid)?;
            let end = route
                .mileage_mm(after.route_edge_index, after.progress_mm)
                .ok_or(invalid)?;
            if before.route != after.route || end < start {
                return Err(invalid);
            }
            // 到线可能只清掉余数。不能把这部分算成倒退后多出的可用间隙。
            let travel = (end - start)
                .unsigned_abs()
                .checked_mul(1_000)
                .and_then(|mm| mm.checked_add(u64::from(after.carry_um)))
                .ok_or(invalid)?
                .saturating_sub(u64::from(before.carry_um));
            // 前视只负责提前制动。未到进口且拍末仍能停在进口前时，普通前驱允许静止相切。
            if let MotionRange::Approaching(distance) = scope
                && end - start < distance
                && stop_distance_um(after.speed_mm_s, profile.emergency_decel())
                    <= follower_safe_room_um(distance - (end - start), 0, after.carry_um)
            {
                continue;
            }
            if let Some((gap, _, _)) = shared
                && !fits(gap, before.carry_um, travel, after.speed_mm_s, profile)
            {
                return Err(invalid);
            }
            if !range.near() {
                continue;
            }
            let body = self.body_of(&before).ok_or(invalid)?;
            if let Some(leader) = self.nearest_leader(before.handle, body, horizon.bumper_gap_mm)
                && !fits(
                    leader.gap_mm,
                    before.carry_um,
                    travel,
                    after.speed_mm_s,
                    profile,
                )
            {
                return Err(invalid);
            }
            if !self
                .speed_covered(route, before, after, travel, profile)
                .ok_or(invalid)?
            {
                return Err(invalid);
            }
        }
        Ok(())
    }

    fn speed_covered(
        self,
        route: &CompiledRoute,
        before: VehicleState,
        after: VehicleState,
        travel_um: u64,
        profile: VehicleProfileView,
    ) -> Option<bool> {
        let traffic = self.binding.revision.traffic();
        let first = before.route_edge_index as usize;
        let last = after.route_edge_index as usize;
        let dt = self.binding.config.fixed_delta_time_ms();
        let rate = profile.emergency_decel().max(profile.max_accel());
        let margin = (f64::from(rate) * dt as f64).ceil() as u32;
        let peak = before.speed_mm_s.max(after.speed_mm_s);
        let limits = traffic.lane_speed_limits_millimetres_per_second();
        for (index, edge) in route.edges.get(first..=last)?.iter().enumerate() {
            // 停在无门接缝的上游表示与下游零点等价。没有行驶上游的这一段。
            if index == 0
                && first != last
                && before.progress_mm == traffic.lane_lengths_millimetres()[edge.index()]
            {
                continue;
            }
            let cap = limits[edge.index()]
                .saturating_add(margin)
                .min(MAX_SPEED_MM_S);
            if peak > cap || travel_um > u64::from(cap).checked_mul(dt)? {
                return Some(false);
            }
        }
        Some(true)
    }
}

fn fits(
    gap_mm: i64,
    carry_um: u16,
    travel_um: u64,
    end_speed: u32,
    profile: VehicleProfileView,
) -> bool {
    if gap_mm < 1 + i64::from(carry_um != 0) {
        return false;
    }
    let room = follower_safe_room_um(gap_mm, profile.min_gap_mm(), carry_um);
    room.checked_sub(travel_um).is_some_and(|remaining| {
        stop_distance_um(end_speed, profile.emergency_decel()) <= remaining
    })
}
