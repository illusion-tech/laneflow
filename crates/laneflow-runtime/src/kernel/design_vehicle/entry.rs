//! 共用进口的上游制动前视。只补充整数停车界，不替换求解器的实际前车。
use super::following::LocalGap;
use super::{CompiledRoute, Unresolved, VehicleDesignError, target};
use crate::VehicleState;
use crate::kernel::diverging::Body;
use crate::kernel::phase::StepReadView;
use crate::kernel::tick::follower_safe_room_um;
use crate::kernel::vehicle_store::MotionRead;
use laneflow_motion_kernel::stop_distance_um;
use laneflow_static_contract::{MAX_SPEED_MM_S, MAX_VEHICLE_LENGTH_MM};
use laneflow_static_network::VehicleProfileView;

/// 查询上界不参与车辆限速。即使已经达到最高车速，也要在截顶后保留量化余量。
fn step_cost_um(speed: u32, accel: f32, emergency: f32, dt: u64) -> u64 {
    let gain = (f64::from(accel) * dt as f64).ceil() as u32;
    let peak = speed.saturating_add(gain).min(MAX_SPEED_MM_S) + 1;
    stop_distance_um(peak, emergency).saturating_add(u64::from(peak) * dt + 1)
}

impl StepReadView<'_> {
    /// 共用进口是否进入前视窗，门线是否也已进入。实车跟车与补查被遮挡的车
    /// 使用同一组入口，只有能到门线时才须检查零长度占用。
    pub(super) fn entry_window(
        self,
        body: Body<'_>,
        edges: &[laneflow_static_contract::LaneEdgeOrdinal],
        window: u32,
    ) -> Result<(bool, bool), VehicleDesignError> {
        let moves = self.binding.revision.traffic().maneuvers();
        let mut affected = false;
        let mut gate = false;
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
                let end = body.route.mileage_mm((body.cursor + offset + 1) as u32, 0);
                gate |= end.is_some_and(|s| s - body.front_mm <= i64::from(window));
            }
        }
        Ok((affected, gate))
    }

    /// 车尾还没到进口起点时，以当前真实接触为锚。不得把另一来路、未执行的
    /// 横移或下次绕回同一进口的借道机动当作眼前的前车。
    pub(super) fn upstream_entry_gap(
        self,
        a: Body<'_>,
        b: Body<'_>,
        gap_mm: i64,
    ) -> Result<Option<LocalGap>, VehicleDesignError> {
        let next = b
            .route
            .maneuvers
            .partition_point(|m| (m.entry_route_edge_index as usize) < b.cursor);
        for lead in &b.route.maneuvers[next..] {
            let index = lead.entry_route_edge_index;
            let i = index as usize;
            if b.route.ordinary_leg_start(i) > b.cursor {
                break;
            }
            if self.binding.borrowed_steering(lead.path).is_none() {
                continue;
            }
            let start = b.route.mileage_mm(index, 0).ok_or(Unresolved)?;
            if b.front_mm - i64::from(b.length_mm) >= start {
                continue;
            }
            let Some(at) = a
                .route
                .first_edge_occurrence_at_or_after(b.route.edges[i], a.cursor as u32)
            else {
                continue;
            };
            let j = at as usize;
            if a.route.ordinary_leg_start(j) > a.cursor
                || j - a.cursor < i - b.cursor
                || a.route.edges[j - (i - b.cursor)..=j] != b.route.edges[b.cursor..=i]
            {
                continue;
            }
            let to_entry_mm = a.route.mileage_mm(at, 0).ok_or(Unresolved)? - a.front_mm;
            let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
            // 裁掉的来路不算占用。两条路线从接触处量到本次进口的距离必须相同。
            if gap_mm > to_entry_mm
                || gap_mm + a.leader_covered_mm(b, lengths).ok_or(Unresolved)?
                    != to_entry_mm + (b.front_mm - start)
            {
                continue;
            }
            return Ok(Some(LocalGap {
                target: target(&self.binding.revision, lead).ok_or(Unresolved)?,
                gap_mm,
                to_entry_mm,
            }));
        }
        Ok(None)
    }

    /// 已有最近前车的可行停车界时不会到这里。否则，较近的普通车可能遮住
    /// 仍须保护的借道前车。按 §4.3 在局部占用中逐对择一，再取各对的最小界。
    pub(in crate::kernel) fn entry_hold_room(
        self,
        state: impl MotionRead,
        route: &CompiledRoute,
        profile: VehicleProfileView,
        nearest: Option<i64>,
    ) -> Result<Option<u64>, VehicleDesignError> {
        let pos = state.position();
        let body = Body::new(
            route,
            pos.route_edge_index,
            pos.progress_mm,
            state.length_mm(),
        )
        .ok_or(Unresolved)?;
        let dt = self.binding.config.fixed_delta_time_ms();
        let cost = step_cost_um(
            state.speed_mm_s(),
            profile.max_accel(),
            profile.emergency_decel(),
            dt,
        );
        let window = (cost
            .saturating_add(1_000 + u64::from(pos.carry_um))
            .div_ceil(1_000)
            + u64::from(profile.min_gap_mm()))
        .min(u64::from(u32::MAX)) as u32;
        let edges = body.edges_within(i64::from(window) + 1);
        let (affected, gate) = self.entry_window(body, edges, window)?;
        if !affected {
            return Ok(None);
        }
        let before = |distance| follower_safe_room_um(distance, 0, pos.carry_um);
        let mut room = match self
            .borrowed_motion_scope(state, route, window)
            .ok_or(Unresolved)?
        {
            super::motion::MotionRange::Approaching(distance) if nearest.is_some() => {
                Some(before(distance))
            }
            _ => None,
        };
        let mut inspect = |v: VehicleState| -> Result<(), VehicleDesignError> {
            if v.handle == state.handle() {
                return Ok(());
            }
            let leader = self.body_of(&v).ok_or(Unresolved)?;
            let pair = if let Some(on_entry) = self.shared_entry_gap(body, leader)? {
                on_entry
            } else if let Some(gap) = self.longitudinal_gap(body, leader)
                && let Some(upstream) = self.upstream_entry_gap(body, leader, gap)?
            {
                upstream
            } else {
                return Ok(());
            };
            let behind = follower_safe_room_um(pair.gap_mm, profile.min_gap_mm(), pos.carry_um);
            let bound = behind.max(before(pair.to_entry_mm));
            if bound < cost {
                room = Some(room.map_or(bound, |r| r.min(bound)));
            }
            Ok(())
        };
        for (offset, &edge) in edges.iter().enumerate() {
            let lo = if offset == 0 { body.progress_mm } else { 0 };
            let hi = lo
                .saturating_add(window)
                .saturating_add(MAX_VEHICLE_LENGTH_MM);
            let mut result = Ok(());
            self.derived
                .occupancy
                .for_each_record_in_hi_window(edge, lo, hi, |handle, _| {
                    if result.is_ok() {
                        result = self
                            .vehicle_state(handle)
                            .ok_or(Unresolved)
                            .and_then(&mut inspect);
                    }
                });
            result?;
        }
        if let Some(new) = self.new_vehicle {
            inspect(*new.state)?;
        }
        if gate {
            for held in self.conflict_read().committed_reservations() {
                inspect(self.vehicle_state(held.owner()).ok_or(Unresolved)?)?;
            }
        }
        Ok(room)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speed_cap_cannot_consume_the_rounding_margin() {
        // 最高车速匀速行驶 632 ms，单精度行程比整数乘积大 4 µm 以上。
        let speed = MAX_SPEED_MM_S;
        let travel = (f64::from((speed as f32 / 1_000.) * 0.632_f32) * 1_000_000.).ceil() as u64;
        assert!(travel > u64::from(speed) * 632 + 1);
        assert!(step_cost_um(speed, 1.8, 4.5, 632) >= travel + stop_distance_um(speed, 4.5));
    }
}
