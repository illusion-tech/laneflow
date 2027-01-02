//! 复核本拍实际行程，包括整毫米提交、余数、越过的短边和候选终速。
//! 必须在提交前使用拍初占用。前车本拍驶离或交接不能增加后车的停车空间。

use super::{CompiledRoute, Scope, Unresolved, VehicleDesignError};
use crate::kernel::diverging::Body;
use crate::kernel::motion_updates::MotionUpdates;
use crate::kernel::phase::StepReadView;
use crate::kernel::tick::{follower_safe_room_um, leader_query_horizon};
use crate::kernel::vehicle_store::MotionRead;
use crate::{StepError, VehicleHandle, VehicleState, VehicleStatus};
use laneflow_motion_kernel::stop_distance_um;
use laneflow_static_contract::MAX_SPEED_MM_S;
use laneflow_static_network::VehicleProfileView;

/// 目标侧的精确前杠和从其整毫米位置量取的前车间距。
#[derive(Clone, Copy)]
pub(in crate::kernel) struct HandoffLeader {
    pub(in crate::kernel) projected: VehicleState,
    pub(in crate::kernel) gap_mm: i64,
    speed_mm_s: u32,
}

impl HandoffLeader {
    /// 普通提案和硬截断还会扣一次真实余数，只把差额向不利方向舍入。
    pub(in crate::kernel) fn proposal(self, actual_carry_um: u16) -> (i64, u32) {
        (
            self.gap_mm
                .saturating_sub(i64::from(self.projected.carry_um > actual_carry_um)),
            self.speed_mm_s,
        )
    }
}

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
        let edges = body.edges_within(i64::from(horizon_mm) + 1);
        let (entry, near_gate) = self.entry_window(body, edges, horizon_mm)?;
        let exit = route.maneuvers.iter().any(|m| {
            // 前车可能已经横跨接缝，车尾落在前视窗内，出口本身还在窗外。
            m.exit_route_edge_index as usize >= body.cursor
                && (m.entry_route_edge_index as usize) < body.cursor + edges.len()
                && self.binding.borrowed_steering(m.path).is_none()
        });
        if !entry && !exit {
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
            inspect(self.motion_leader_state(n.vehicle)?)?;
        }
        if near_gate {
            for held in self.conflict_read().committed_reservations() {
                inspect(self.vehicle_state(held.owner()).ok_or(Unresolved)?)?;
            }
        }
        Ok(best)
    }

    fn motion_leader_state(
        self,
        handle: VehicleHandle,
    ) -> Result<VehicleState, VehicleDesignError> {
        self.new_vehicle
            .filter(|new| new.state.handle == handle)
            .map(|new| *new.state)
            .or_else(|| self.vehicle_state(handle))
            .ok_or(Unresolved)
    }

    /// 借道走廊两侧端面齐平、等长且未分段。自申请至清尾，始终在本次
    /// 目标出现的纵向坐标上查队尾。查询用的前杠不改变真实游标和占用。
    pub(in crate::kernel) fn borrowed_handoff_leader(
        self,
        vehicle: VehicleState,
        route: &CompiledRoute,
        record: &crate::kernel::handoff::execution::ActiveRouteHandoff,
        terminal: (u32, u32),
        horizon_mm: u32,
    ) -> Result<Option<HandoffLeader>, VehicleDesignError> {
        let Some(projected) = Self::borrowed_target_position(vehicle, record, terminal)? else {
            return Ok(None);
        };
        Ok(self
            .target_motion_leader(projected, route, horizon_mm)?
            .map(|(gap_mm, speed_mm_s)| HandoffLeader {
                projected,
                gap_mm,
                speed_mm_s,
            }))
    }

    /// 按后轴行程保持的查询起点每拍至多前进 z。只有整毫米提交的真实
    /// 前杠超过该界时，才要按更长的位移重新核对拍初目标侧停车空间。
    pub(in crate::kernel) fn handoff_target_advance_fits(
        self,
        route: &CompiledRoute,
        record: &crate::kernel::handoff::execution::ActiveRouteHandoff,
        terminal: (u32, u32),
        before: VehicleState,
        after: VehicleState,
        travel_um: u64,
    ) -> Result<bool, VehicleDesignError> {
        let Some(projected) = Self::borrowed_target_position(before, record, terminal)? else {
            return Ok(true);
        };
        let advanced_mm = if after.route_edge_index <= projected.route_edge_index {
            u64::from(after.progress_mm.saturating_sub(projected.progress_mm))
        } else {
            front_advance_mm(route, projected, after)
                .ok_or(Unresolved)?
                .unsigned_abs()
        };
        let advance = advanced_mm
            .checked_mul(1000)
            .and_then(|v| v.checked_add(u64::from(after.carry_um)))
            .ok_or(Unresolved)?
            .saturating_sub(u64::from(projected.carry_um));
        if advance <= travel_um {
            return Ok(true);
        }
        let profile = self
            .binding
            .profiles
            .get(before.profile)
            .ok_or(Unresolved)?;
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.;
        let horizon =
            leader_query_horizon(before.speed_mm_s, profile, delta_s).ok_or(Unresolved)?;
        let extra = u32::try_from((advance - travel_um).div_ceil(1000)).map_err(|_| Unresolved)?;
        let leader = self.target_motion_leader(
            projected,
            route,
            horizon.bumper_gap_mm.saturating_add(extra),
        )?;
        Ok(leader.is_none_or(|(gap, _)| {
            fits(gap, projected.carry_um, advance, after.speed_mm_s, profile)
        }))
    }

    pub(super) fn borrowed_target_position(
        vehicle: VehicleState,
        record: &crate::kernel::handoff::execution::ActiveRouteHandoff,
        terminal: (u32, u32),
    ) -> Result<Option<VehicleState>, VehicleDesignError> {
        let target = record.source_index.checked_add(1).ok_or(Unresolved)?;
        if terminal.0 != target
            || ![record.source_index, target].contains(&vehicle.route_edge_index)
        {
            return Ok(None);
        }
        // 车身回正时，前杠单拍推进量可能大于后轴行程。以终点前杠为基准，
        // 按纵向跨度减后轴累计三维行程算余程。核对提交状态时保留微米余数。
        let span = record.rear_stations_mm[0].abs_diff(record.rear_stations_mm[1]);
        let remaining = span
            .checked_mul(1_000)
            .ok_or(Unresolved)?
            .saturating_sub(record.rear_travel_um);
        let front = (u64::from(terminal.1) * 1_000)
            .saturating_sub(remaining)
            .max(u64::from(vehicle.progress_mm) * 1_000 + u64::from(vehicle.carry_um));
        Ok(Some(VehicleState {
            route_edge_index: target,
            progress_mm: (front / 1_000) as u32,
            carry_um: (front % 1_000) as u16,
            ..vehicle
        }))
    }

    fn target_motion_leader(
        self,
        projected: VehicleState,
        route: &CompiledRoute,
        horizon_mm: u32,
    ) -> Result<Option<(i64, u32)>, VehicleDesignError> {
        let shared = self
            .shared_motion_leader(&projected, route, horizon_mm)?
            .map(|(gap, speed, _)| (gap, speed));
        if !self
            .borrowed_motion_scope(&projected, route, horizon_mm)
            .ok_or(Unresolved)?
            .near()
        {
            return Ok(shared);
        }
        let target = self.body_of(&projected).ok_or(Unresolved)?;
        let Some(lead) = self.nearest_leader(projected.handle, target, horizon_mm) else {
            return Ok(shared);
        };
        let speed = self.motion_leader_state(lead.vehicle)?.speed_mm_s;
        let ordinary = (lead.gap_mm, speed);
        Ok(Some(shared.map_or(ordinary, |other| ordinary.min(other))))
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
            let advance = front_advance_mm(route, before, after).ok_or(invalid)?;
            // 到线可能只清掉余数。不能把这部分算成倒退后多出的可用间隙。
            let travel = advance
                .unsigned_abs()
                .checked_mul(1_000)
                .and_then(|mm| mm.checked_add(u64::from(after.carry_um)))
                .ok_or(invalid)?
                .saturating_sub(u64::from(before.carry_um));
            // 前视只负责提前制动。未到进口且拍末仍能停在进口前时，普通前驱允许静止相切。
            if let MotionRange::Approaching(distance) = scope
                && advance < distance
                && stop_distance_um(after.speed_mm_s, profile.emergency_decel())
                    <= follower_safe_room_um(distance - advance, 0, after.carry_um)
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

/// 借道走廊的横移边对等长、端面齐平，前杠进度共用原点。路线里程却把
/// 这两边串接起来。只扣除本拍实际跨过的横移接缝，保留普通短边和清尾余程。
fn front_advance_mm(
    route: &CompiledRoute,
    before: VehicleState,
    after: VehicleState,
) -> Option<i64> {
    let first = before.route_edge_index;
    let last = after.route_edge_index;
    if before.route != after.route || first > last {
        return None;
    }
    let mut mm = route
        .mileage_mm(last, after.progress_mm)?
        .checked_sub(route.mileage_mm(first, before.progress_mm)?)?;
    if first != last {
        let windows = route.handoff_windows();
        let start = windows.partition_point(|&(i, _)| i < first);
        for &(i, _) in &windows[start..] {
            if i >= last {
                break;
            }
            let shift = route.mileage_mm(i + 1, 0)? - route.mileage_mm(i, 0)?;
            mm = mm.checked_sub(shift)?;
        }
    }
    (mm >= 0).then_some(mm)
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
