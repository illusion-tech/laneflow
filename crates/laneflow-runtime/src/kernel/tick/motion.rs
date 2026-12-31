#[cfg(feature = "motion-trace")]
use super::kinematics::trace_motion;
use super::kinematics::{
    MotionCursorRow, MotionReach, StopAttribution, apply_travel_mm, committed_speed_limit,
    motion_preview_window_mm, quantize_mm, quantize_um, scalar_hold, select_movement_stop,
    si_comfort_travel, speed_limit_path_envelope_from, stop_is_nearer_or_equal,
};
#[cfg(test)]
use super::*;
use super::{
    MotionBasis, MotionBounds, MotionCacheEntry, MotionInputs, MotionPreview, ResourceBarrier,
    ResourceStopOverlay, ResourceStopSurface, leader_query_horizon,
};
use crate::kernel::occupancy::LeaderQueryHorizon;
use crate::kernel::tables::{
    CompiledRoute, distance_to_occurrence_progress, distance_to_occurrence_start,
    remaining_to_route_end,
};
use crate::{ParkingBinding, ParkingReservation, StepError, VehicleState, VehicleStatus};
use laneflow_static_network::{BoundedDistance, VehicleProfileView};

/// 运动输入查询的可选条件：停车绑定、前车查询范围与前车间距覆盖。
#[derive(Clone, Copy, Default)]
pub(super) struct MotionQuery {
    pub(super) parking_binding: Option<ParkingBinding>,
    pub(super) horizon: Option<LeaderQueryHorizon>,
    pub(super) leader_gap_override: Option<Option<(i64, u32)>>,
}

/// 本拍运动的停止约束：等待停止、冲突停止，以及是否只保留跟车约束。
#[derive(Clone, Copy, Default)]
pub(super) struct MotionStops {
    pub(super) waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
    pub(super) conflict_stop: Option<ResourceBarrier>,
    pub(super) leader_constraint_only: bool,
}

/// 运动求值可选回写的位置：位移界、求值基础与路线行走前的预算。
#[derive(Default)]
pub(super) struct MotionOutputs<'o> {
    pub(super) bounds: Option<&'o mut MotionBounds>,
    pub(super) basis: Option<&'o mut Option<MotionBasis>>,
    pub(super) before_route_walk: Option<&'o mut (u32, u64)>,
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 同一侧只使用该侧的余数。最近车停车界可行时也覆盖更远前车，
    /// 否则仍按共用进口的逐对规则查找被遮挡的义务。
    fn side_hold_room(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: &CompiledRoute,
        profile: VehicleProfileView,
        gap_mm: Option<i64>,
    ) -> Option<Option<u64>> {
        if let Some(gap) = gap_mm {
            let room =
                super::follower_safe_room_um(gap, profile.min_gap_mm(), state.position().carry_um);
            if super::follower_feasible(state.speed_mm_s(), profile.emergency_decel(), room) {
                return Some(Some(room));
            }
        }
        self.entry_hold_room(state, compiled, profile, gap_mm).ok()
    }

    pub(super) fn prepare_motion_inputs(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: &CompiledRoute,
        profile: VehicleProfileView,
        delta_s: f32,
        query: MotionQuery,
    ) -> Option<MotionInputs> {
        self.prepare_motion_inputs_at(state, compiled, profile, delta_s, query, None)
    }

    /// 同 [`Self::prepare_motion_inputs`]；`cursor_row` 是本车所在（路线, 游标）的
    /// 物理行缓存，键已核对，结果与不给时相同。
    pub(super) fn prepare_motion_inputs_at(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: &CompiledRoute,
        profile: VehicleProfileView,
        delta_s: f32,
        query: MotionQuery,
        cursor_row: Option<&MotionCursorRow>,
    ) -> Option<MotionInputs> {
        let MotionQuery {
            parking_binding,
            horizon,
            leader_gap_override,
        } = query;
        let position = state.position();
        let cursor_row =
            cursor_row.filter(|row| row.matches(state.route(), position.route_edge_index));
        #[cfg(test)]
        note_columnar_work(0, 1);
        let edges = compiled.edges.as_slice();
        let cursor = usize::try_from(position.route_edge_index).ok()?;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let speed_limits = self
            .binding
            .revision
            .traffic()
            .lane_speed_limits_millimetres_per_second();
        let hop = match cursor_row {
            Some(row) => row.hop,
            None => crate::kernel::tables::route_hop(compiled, cursor, lengths, speed_limits)?,
        };
        let current_limit = hop.limit_mm_s?;
        let desired_mm_s = profile.desired_speed_mm_s().min(current_limit);
        let horizon = match horizon {
            Some(horizon) => horizon,
            None => leader_query_horizon(state.speed_mm_s(), profile, delta_s)?,
        };
        let leader = match leader_gap_override {
            Some(leader) => leader,
            None => self.with_branch_leader(
                state.handle(),
                (compiled, position, state.length_mm()),
                horizon.bumper_gap_mm,
                self.derived.occupancy.leader_observation(
                    state.handle(),
                    edges,
                    cursor,
                    position.progress_mm,
                    lengths,
                    horizon,
                ),
            ),
        };
        let selected_handoff = self.selected_handoff(state.handle());
        let selected = match selected_handoff {
            Some((record, plan)) => Some(
                crate::kernel::handoff::selected_motion_distances(
                    self,
                    compiled,
                    record,
                    plan,
                    parking_binding,
                    horizon.bumper_gap_mm,
                )
                .ok()?,
            ),
            None => None,
        };
        let target = selected.as_ref().and_then(|d| d.borrowed_leader);
        let (leader, retain_gap, actual_gap) = if self.binding.has_borrowed_turns() {
            let shared = self
                .shared_motion_leader(state, compiled, horizon.bumper_gap_mm)
                .ok()?;
            let shared = shared.map(|(gap, speed, _)| (gap, speed));
            let actual_gap = leader.into_iter().chain(shared).min().map(|(gap, _)| gap);
            let protected = shared
                .into_iter()
                .chain(target.map(|t| t.proposal(position.carry_um)))
                .min();
            let hold = protected
                .is_some_and(|(distance, _)| leader.is_none_or(|(gap, _)| distance <= gap));
            let leader = leader.into_iter().chain(protected).min();
            (
                leader,
                hold || (leader.is_some()
                    && self
                        .borrowed_motion_scope(state, compiled, horizon.bumper_gap_mm)?
                        .near()),
                actual_gap,
            )
        } else {
            (leader, false, None)
        };
        let leader_gap = leader.map(|(gap, _)| gap);
        let leader_speed_mm_s = leader.map_or(0, |(_, speed)| speed);
        let (route_end, parking, parking_brake, reservation_distance) = match selected {
            Some(distances) => (
                distances.route_end,
                distances.parking,
                distances.parking_brake,
                distances.protection,
            ),
            None => (
                remaining_to_route_end(hop.remaining_to_end?, position.progress_mm),
                self.parking_stop_distance(
                    compiled,
                    state.route(),
                    (cursor, position.progress_mm),
                    parking_binding,
                )?,
                None,
                crate::kernel::handoff::execution::reservation_distance(
                    self.handoff_reservations(),
                    compiled,
                    Some(state.handle()),
                    cursor,
                    position.progress_mm,
                ),
            ),
        };
        let reach = MotionReach::from_tick(state.speed_mm_s(), profile.max_accel(), delta_s);
        // #1272：停止目标速度归约的查询范围是制动前视窗（距离比较前毫米向上
        // 取整），本拍位移上界只保留给位置截断类裁剪（hard_room 许可读取）。
        let window = MotionReach::from_braking_window(
            state.speed_mm_s(),
            profile.desired_speed_mm_s(),
            profile.max_accel(),
            profile.comfort_decel(),
            delta_s,
        )
        .or(reach);
        // 窗外没有受控门时与逐门解释同为 None，不再读受控链。
        let signal_stop = if window.is_some_and(|window| {
            hop.signal_from_start.is_none_or(|distance| {
                window.class_is_unreachable(Some(distance), position.progress_mm)
            })
        }) {
            None
        } else {
            self.signal_stop_distance(compiled, state, cursor, window)
        };
        let parking_stop = parking.map(|(_, distance)| distance);
        let selected_stop = select_movement_stop(signal_stop, parking_stop, route_end);
        let mut movement_stop = (!matches!(selected_stop.attribution, StopAttribution::RouteEnd))
            .then_some(selected_stop.distance);
        // 信号链看不到没有信号组的拒绝门。窗内查询硬房间；位置截断仍按本拍
        // reach（apply_travel 的真实跨门检查不变）。
        let gate_unreachable =
            cursor_row.is_some_and(|row| row.gate_stop_unreachable(position.progress_mm, window));
        let gate_stop = (!gate_unreachable)
            .then(|| {
                self.restrictive_gate_stop_from(
                    compiled,
                    state,
                    cursor,
                    window,
                    hop.gate_first as usize,
                )
            })
            .flatten();
        // 普通纵向运动到横移源边末端必须停车。跨过该出现的唯一途径是获准的横移。
        let handoff_stop = compiled
            .next_handoff_hop(position.route_edge_index)
            .and_then(|hop| {
                crate::kernel::tables::distance_to_occurrence_start(
                    &compiled.occurrence_segments,
                    &compiled.occurrence_offsets,
                    &compiled.segment_totals,
                    cursor,
                    position.progress_mm,
                    hop as usize + 1,
                )
            });
        let handoff_traffic_stop = reservation_distance
            .map(|distance| BoundedDistance::Finite(distance.saturating_sub(profile.min_gap_mm())));
        for gate_stop in [gate_stop, handoff_stop, handoff_traffic_stop]
            .into_iter()
            .flatten()
        {
            movement_stop = match movement_stop {
                Some(current) if !stop_is_nearer_or_equal(gate_stop, current) => Some(current),
                Some(_) | None => Some(gate_stop),
            };
        }
        #[cfg(feature = "motion-trace")]
        crate::kernel::motion_trace::record(state.handle(), |tick| {
            crate::kernel::motion_trace::TraceEvent::Stops {
                tick,
                vehicle: state.handle(),
                window_mm: window.map(|window| window.millimeters),
                signal_skipped: signal_stop.is_none()
                    && window.is_some_and(|window| {
                        hop.signal_from_start.is_none_or(|distance| {
                            window.class_is_unreachable(Some(distance), position.progress_mm)
                        })
                    }),
                signal: signal_stop.map(Into::into),
                gate: gate_stop.map(Into::into),
                movement: movement_stop.map(Into::into),
            }
        });
        let edge_length_mm = hop.length_mm?;
        let envelope_m = speed_limit_path_envelope_from(
            (edge_length_mm, current_limit),
            edges,
            lengths,
            speed_limits,
            position,
            delta_s,
            selected_handoff.is_some(),
        )?;
        let edge_remaining_mm = edge_length_mm.saturating_sub(position.progress_mm);
        // 到不了本边尽头时，许可读数不会收紧这一次 hard_room。真正跨边仍在 apply_travel_mm 里检查。
        let permitted_for_hard_room = reach.is_some_and(|reach| reach.excludes(edge_remaining_mm))
            || {
                #[cfg(test)]
                note_barrier_query(|counts| counts.hard_room_permissions += 1);
                let compiled = self.compiled_route(state.route())?;
                // F1：拍初到当前 hop 边末（该门停止线）的距离。
                self.hop_gate_permitted_with_dilemma(
                    compiled,
                    cursor,
                    state.profile(),
                    state.speed_mm_s(),
                    Some(edge_remaining_mm),
                )
            };
        let speed_drop_first = hop.speed_drop_first as usize;
        let mut inputs = MotionInputs {
            speed_mm_s: state.speed_mm_s(),
            desired_mm_s,
            current_limit_mm_s: current_limit,
            speed_drop_first,
            min_gap_mm: profile.min_gap_mm(),
            time_headway: profile.time_headway(),
            max_accel: profile.max_accel(),
            comfort_decel: profile.comfort_decel(),
            emergency_decel: profile.emergency_decel(),
            leader_gap,
            retain_gap,
            follower_room_um: laneflow_motion_kernel::NO_FOLLOWER_ROOM,
            leader_speed_mm_s,
            carry_um: position.carry_um,
            route_end,
            movement_stop,
            parking_brake,
            parking,
            edge_length_mm,
            permitted_for_hard_room,
            envelope_m,
            proposal: None,
        };
        let room = if leader_gap_override.is_none() && self.binding.has_borrowed_turns() {
            let actual = self.side_hold_room(state, compiled, profile, actual_gap)?;
            if let Some(t) = target {
                let projected =
                    self.side_hold_room(&t.projected, compiled, profile, Some(t.gap_mm))?;
                actual.into_iter().chain(projected).min()
            } else {
                actual
            }
        } else {
            // 摆放预检保持原硬截断判据，不能因向零取整而误留 1 µm。
            inputs
                .safe_room_um()
                .filter(|&r| super::follower_feasible(inputs.speed_mm_s, inputs.emergency_decel, r))
        };
        inputs.follower_room_um = room.unwrap_or(laneflow_motion_kernel::NO_FOLLOWER_ROOM);
        if let Some(distance) = reservation_distance {
            inputs.preserve_handoff_clearance(
                distance,
                selected_handoff.is_some(),
                self.binding.config.fixed_delta_time_ms(),
                delta_s,
            )?;
        }
        Some(inputs)
    }

    pub(super) fn calculate_active_vehicle_motion(
        self,
        mut state: VehicleState,
        delta_s: f32,
        stops: MotionStops,
        query: MotionQuery,
        basis_override: Option<MotionBasis>,
        outputs: MotionOutputs<'_>,
    ) -> Option<VehicleState> {
        let MotionStops {
            waiting_stop,
            conflict_stop,
            leader_constraint_only,
        } = stops;
        let parking_binding = query.parking_binding;
        let MotionOutputs {
            bounds: motion_bounds,
            basis: basis_output,
            before_route_walk,
        } = outputs;
        #[cfg(test)]
        MOTION_CALCULATIONS.set(MOTION_CALCULATIONS.get() + 1);
        let compiled = self.compiled_route(state.route)?;
        let mut inputs =
            match basis_override.filter(|basis| basis.matches(&state, delta_s, parking_binding)) {
                Some(basis) => basis.inputs,
                None => self.prepare_motion_inputs(
                    &state,
                    compiled,
                    self.binding.profiles.get(state.profile)?,
                    delta_s,
                    query,
                )?,
            };
        let edges = compiled.edges.as_slice();
        let cursor = state.route_edge_index as usize;
        let speed_limits = self
            .binding
            .revision
            .traffic()
            .lane_speed_limits_millimetres_per_second();
        let limits = inputs.limits(
            state.progress_mm,
            waiting_stop,
            conflict_stop,
            leader_constraint_only,
        );
        let parking = inputs.parking;
        let proposal = inputs.raw_proposal(delta_s)?;
        inputs.proposal = Some(proposal);
        #[cfg(feature = "motion-trace")]
        trace_motion(
            state.handle,
            crate::kernel::motion_trace::MotionPath::Scalar,
            crate::kernel::motion_trace::TraceStart {
                route_edge_index: state.route_edge_index,
                progress_mm: state.progress_mm,
                speed_mm_s: state.speed_mm_s,
                carry_um: state.carry_um,
            },
            &inputs,
            limits.stop,
            limits.hard_room_mm,
            delta_s,
        );
        if let Some(output) = basis_output {
            *output = Some(MotionBasis {
                vehicle: state.handle,
                route: state.route,
                profile: state.profile,
                cursor: state.route_edge_index,
                progress_mm: state.progress_mm,
                delta_bits: delta_s.to_bits(),
                parking_binding,
                inputs,
            });
        }
        let (mut travel_m, next_speed_m, limit_hold) = si_comfort_travel(
            &inputs,
            limits.stop,
            compiled,
            cursor,
            state.progress_mm,
            delta_s,
        )?;
        #[cfg(feature = "motion-trace")]
        crate::kernel::motion_trace::record(state.handle, |tick| {
            crate::kernel::motion_trace::TraceEvent::SpeedDrop {
                tick,
                vehicle: state.handle,
                path: crate::kernel::motion_trace::MotionPath::Scalar,
                speed_m_s: next_speed_m,
            }
        });
        if travel_m < 0.0 {
            travel_m = 0.0;
        }
        if !travel_m.is_finite() || !next_speed_m.is_finite() {
            return None;
        }

        let hard_room = limits.hard_room_mm;
        let follower_room = inputs.follower_room_um;
        let safe_quantize = follower_room != laneflow_motion_kernel::NO_FOLLOWER_ROOM;
        let exhausted_speed = |regular: Option<u32>, arrives: bool| {
            // 整数几何 §5.1：保持义务下的到线零速，优先于其余正常行。
            if arrives {
                return 0;
            }
            limits
                .exhausted_speed_cap(&inputs, delta_s)
                .min(regular.unwrap_or(u32::MAX))
        };
        if hard_room == 0 {
            if let Some(bounds) = motion_bounds {
                *bounds = MotionBounds::HardStopped;
            }
            state.speed_mm_s = exhausted_speed(quantize_mm(safe_quantize, next_speed_m), false)
                .min(inputs.current_limit_mm_s);
            if let Some(budget) = before_route_walk {
                *budget = (state.speed_mm_s, 0);
            }
            state.carry_um = 0;
            let arrived = parking
                .is_some_and(|(reservation, _)| self.parking_arrived_for(state, reservation));
            if matches!(inputs.route_end, BoundedDistance::Finite(0)) && !arrived {
                state.status = VehicleStatus::Completed;
            }
            return Some(state);
        }

        let regular_um = quantize_um(safe_quantize, travel_m)?;
        let regular_speed = quantize_mm(safe_quantize, next_speed_m);
        // 整数几何 §5.1：候选终速取耗尽与终态清零之前的量化值。
        let held = regular_speed.and_then(|speed| {
            scalar_hold(
                &inputs,
                limits.stop,
                follower_room,
                delta_s,
                speed,
                regular_um,
                limit_hold,
            )
        });
        let (carry_um, travel_um, commit_speed, arrives) = match held {
            Some(commit) => (
                commit.carry_um,
                commit.travel_um,
                Some(commit.speed_mm_s),
                commit.arrives,
            ),
            None => (state.carry_um, regular_um, regular_speed, false),
        };
        #[cfg(feature = "motion-trace")]
        if let Some(commit) = held {
            crate::kernel::motion_trace::record(state.handle, |tick| {
                crate::kernel::motion_trace::TraceEvent::Hold {
                    tick,
                    vehicle: state.handle,
                    path: crate::kernel::motion_trace::MotionPath::Scalar,
                    commit,
                }
            });
        }
        let um = u64::from(carry_um).saturating_add(travel_um);
        let travel_mm_for_bounds = u32::try_from((um / 1_000).min(u64::from(hard_room))).ok()?;
        let exhausted_for_bounds = travel_mm_for_bounds == hard_room;
        if let Some(bounds) = motion_bounds {
            *bounds = MotionBounds::Travel {
                meters: travel_m,
                proposed_mm: um / 1_000,
                committed_mm: travel_mm_for_bounds,
                exhausted: exhausted_for_bounds,
                window_mm: motion_preview_window_mm(&inputs, delta_s),
            };
        }
        let travel_mm = travel_mm_for_bounds;
        let exhausted = exhausted_for_bounds;
        let initial_carry_um = state.carry_um;
        let initial_index = usize::try_from(state.route_edge_index).ok()?;
        if exhausted {
            state.carry_um = 0;
        } else {
            state.carry_um = u16::try_from(um % 1_000).ok()?;
        }
        if let Some(budget) = before_route_walk {
            let speed = if exhausted {
                exhausted_speed(commit_speed, arrives)
            } else {
                commit_speed?
            };
            let travel_um = (u64::from(travel_mm) * 1000 + u64::from(state.carry_um))
                .saturating_sub(u64::from(initial_carry_um));
            *budget = (speed.min(inputs.current_limit_mm_s), travel_um);
        }
        self.apply_route_travel_mm(
            &mut state,
            compiled,
            travel_mm,
            0,
            waiting_stop,
            conflict_stop,
        )?;
        let committed_index = usize::try_from(state.route_edge_index).ok()?;
        let committed_limit =
            committed_speed_limit(edges, speed_limits, initial_index, committed_index)?;
        let remaining = remaining_to_route_end(
            *compiled.remaining_to_end.get(committed_index)?,
            state.progress_mm,
        );
        let at_route_end = matches!(remaining, BoundedDistance::Finite(0));
        if exhausted || at_route_end {
            state.speed_mm_s = if at_route_end {
                0
            } else {
                exhausted_speed(commit_speed, arrives).min(committed_limit)
            };
            state.carry_um = 0;
            let arrived = parking
                .is_some_and(|(reservation, _)| self.parking_arrived_for(state, reservation));
            if at_route_end && !arrived {
                state.status = VehicleStatus::Completed;
            }
            return Some(state);
        }
        let speed_mm_s = commit_speed?.min(committed_limit);
        state.speed_mm_s = speed_mm_s;
        Some(state)
    }

    /// 从给定游标续行；横移在本拍已走的距离上界也计入黄灯困境判断。
    pub(in crate::kernel) fn apply_route_travel_mm(
        self,
        state: &mut VehicleState,
        compiled: &CompiledRoute,
        travel_mm: u32,
        prior_mm: u32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
    ) -> Option<()> {
        let start = *state;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        apply_travel_mm(state, &compiled.edges, lengths, travel_mm, |index| {
            let distance = distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                start.route_edge_index as usize,
                start.progress_mm,
                index + 1,
            );
            let distance = match distance {
                Some(BoundedDistance::Finite(mm)) => prior_mm.checked_add(mm),
                _ => None,
            };
            self.hop_gate_permitted_with_dilemma(
                compiled,
                index,
                start.profile,
                start.speed_mm_s,
                distance,
            ) && waiting_stop.is_none_or(|waiting| waiting.hop as usize != index)
                && conflict_stop.is_none_or(|barrier| barrier.constraint.hop as usize != index)
        })
    }

    /// 按同一拍初 binding 计算停车入口距离；外层 `None` 表示绑定不一致的失败关闭。
    pub(crate) fn parking_stop_distance(
        self,
        compiled: &CompiledRoute,
        route: crate::RouteHandle,
        front: (usize, u32),
        parking_binding: Option<ParkingBinding>,
    ) -> Option<Option<(ParkingReservation, BoundedDistance)>> {
        let Some(ParkingBinding::Reserved(reservation)) = parking_binding else {
            return Some(None);
        };
        if reservation.route() != route {
            return None;
        }
        let (edge, progress_mm) = self.reservation_anchor(reservation)?;
        let entry_index = usize::try_from(reservation.entry_route_occurrence()).ok()?;
        if compiled.edges.get(entry_index).copied()? != edge {
            return None;
        }
        let distance = distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            front.0,
            front.1,
            entry_index,
            progress_mm,
        )?;
        Some(Some((reservation, distance)))
    }

    /// 测试专用：读本拍占用索引上的前保险杠间隙。不是生产热路径。
    ///
    /// 使用与 `advance_active_vehicle` 相同的公式窗。公式非有限时 panic，
    /// 不得把失败关闭写成「本拍无前车」。调用前必须已 `rebuild_occupancy_index`。
    #[cfg(test)]
    pub(crate) fn leader_bumper_gap(
        self,
        follower: &VehicleState,
        edges: &[LaneEdgeOrdinal],
        lengths: &[u32],
    ) -> Option<i64> {
        let cursor = usize::try_from(follower.route_edge_index).ok()?;
        let horizon = self.leader_query_horizon_for(follower);
        let ordinary = self.derived.occupancy.leader_observation(
            follower.handle,
            edges,
            cursor,
            follower.progress_mm,
            lengths,
            horizon,
        );
        self.with_branch_leader(
            follower.handle,
            (
                self.compiled_route(follower.route)?,
                follower.into(),
                follower.length_mm,
            ),
            horizon.bumper_gap_mm,
            ordinary,
        )
        .map(|(gap, _)| gap)
    }

    /// 测试专用：计算该跟车车辆本拍的跟车前视查询窗。
    #[cfg(test)]
    pub(crate) fn leader_query_horizon_for(self, follower: &VehicleState) -> LeaderQueryHorizon {
        let profile = self
            .binding
            .profiles
            .get(follower.profile)
            .expect("test follower profile");
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        leader_query_horizon(follower.speed_mm_s, profile, delta_s)
            .expect("finite leader query horizon")
    }

    /// `cfg(test)` 全扫描再按 `bumper_gap_horizon` 过滤，不是生产热路径。
    #[cfg(test)]
    pub(crate) fn leader_bumper_gap_scan(
        self,
        follower: &VehicleState,
        edges: &[LaneEdgeOrdinal],
        lengths: &[u32],
    ) -> Option<i64> {
        let cursor = usize::try_from(follower.route_edge_index).ok()?;
        let accept = i64::from(self.leader_query_horizon_for(follower).bumper_gap_mm);
        let body = self.body_of(follower)?;
        let mut best: Option<i64> = None;
        for handle in self.committed.live_order.iter().copied() {
            if handle == follower.handle {
                continue;
            }
            let Some(leader) = self.vehicle_state(handle) else {
                continue;
            };
            if leader.status != VehicleStatus::Active {
                continue;
            }
            let Some(leader_edges) = self.route_edges(leader.route) else {
                continue;
            };
            let Ok(leader_index) = usize::try_from(leader.route_edge_index) else {
                continue;
            };
            let ordinary = occupancy_front_gap(
                lengths,
                edges,
                cursor,
                follower.progress_mm,
                leader_edges,
                leader_index,
                leader.progress_mm,
                leader.length_mm,
            );
            let branch = self.body_of(&leader).and_then(|leader| {
                crate::kernel::diverging::link(self.binding.revision.traffic(), body, leader)
            });
            let Some(gap) = ordinary
                .into_iter()
                .chain(branch.map(|link| link.gap_mm))
                .min()
            else {
                continue;
            };
            if gap > accept {
                continue;
            }
            best = Some(best.map_or(gap, |current| current.min(gap)));
        }
        best
    }

    /// 下一受控门是拓扑链。绿灯则沿链继续，直到当前限制的门；不要在注册时冻红灯列。
    ///
    /// 停车距离读 hop 上已物化的 `distance_from_hop_start`，不靠两条「到路终」后缀相减。
    /// 路终越界时近处有界门距仍是 `Finite`。
    ///
    /// `reach` 有值且下一扇门已被证明严格远于本拍上界时，不再解释该门和更远的门。
    /// `None` 保持逐门解释。
    pub(crate) fn signal_stop_distance(
        self,
        compiled: &CompiledRoute,
        state: impl crate::kernel::vehicle_store::MotionRead,
        cursor: usize,
        reach: Option<MotionReach>,
    ) -> Option<BoundedDistance> {
        let position = state.position();
        let mut hop = cursor;
        let mut from_cursor_start = BoundedDistance::Finite(0);
        let mut accumulated = false;
        while hop < compiled.next_controlled.len() {
            let next = compiled.next_controlled[hop]?;
            from_cursor_start = if accumulated {
                from_cursor_start.add_bounded(next.distance_from_hop_start)
            } else {
                next.distance_from_hop_start
            };
            accumulated = true;
            if reach.is_some_and(|reach| {
                reach.class_is_unreachable(Some(from_cursor_start), position.progress_mm)
            }) {
                #[cfg(feature = "motion-trace")]
                crate::kernel::motion_trace::record(state.handle(), |tick| {
                    crate::kernel::motion_trace::TraceEvent::GateBeyondWindow {
                        tick,
                        vehicle: state.handle(),
                        hop: next.hop,
                    }
                });
                return None;
            }
            #[cfg(test)]
            note_barrier_query(|counts| counts.signal_gates += 1);
            let stop_distance = from_cursor_start.saturating_sub(position.progress_mm);
            let dilemma_exempt = matches!(stop_distance, BoundedDistance::Finite(mm)
            if self.gate_yellow_dilemma_exempt(
                next.gate,
                state.profile(),
                state.speed_mm_s(),
                mm,
            ));
            let restrictive = self.gate_is_restrictive(next.gate, state.profile());
            #[cfg(feature = "motion-trace")]
            crate::kernel::motion_trace::record(state.handle(), |tick| {
                crate::kernel::motion_trace::TraceEvent::Gate {
                    tick,
                    vehicle: state.handle(),
                    hop: next.hop,
                    distance: stop_distance.into(),
                    restrictive,
                    dilemma_exempt,
                }
            });
            if restrictive && !dilemma_exempt {
                return Some(stop_distance);
            }
            let next_hop = usize::try_from(next.hop).ok()?.checked_add(1)?;
            if next_hop <= hop {
                return None;
            }
            hop = next_hop;
        }
        None
    }
}

/// P5 逐车独立计算的固定大小结果（#706 增量 B）：最终下一状态 + 停车到达
/// 观察候选。`arrival` 只表示按原语判定应生成到达观察，不代表已完成输出
/// 预留或发布；真实 `try_reserve` 与追加由协调器在该车原逻辑位置执行
///（首错交错顺序：该车全部可失败计算先于其到达 reserve）。
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct VehicleMotionOutcome {
    pub(crate) next: VehicleState,
    pub(crate) arrival: Option<ParkingArrivalObservation>,
}

/// P5 任务视图：拍初基线只读投影 + 本拍已冻结的协调器暂存（P4 裁决的
/// waiting/conflict 运动计划与 P2 motion_cache）。逐车原语只读这些输入、
/// 写独占结果槽位；grant 生命周期不出协调器（视图不含可写引用）。
#[derive(Clone, Copy)]
pub(super) struct MotionTaskView<'a> {
    pub(super) read: crate::kernel::phase::StepReadView<'a>,
    pub(super) waiting_plans: &'a [crate::kernel::waiting::WaitingVehiclePlan],
    pub(super) waiting_plan_by_vehicle: &'a [Option<std::num::NonZeroU32>],
    pub(super) conflict_motion_by_vehicle:
        &'a [Option<crate::kernel::conflict_tick::ConflictMotionPlan>],
    pub(super) conflict_grants: &'a [crate::kernel::conflict_tick::PreparedConflictGrant],
    pub(super) conflict_next_eligibility: &'a [Option<crate::ConflictEligibilityState>],
    pub(super) conflict_staged: &'a crate::kernel::conflict::ConflictWorkspace,
    pub(super) motion_cache: &'a [MotionCacheEntry],
    pub(super) motion_previews: &'a [MotionPreview],
    pub(super) motion_bases: &'a [MotionBasis],
}

/// 逐车查询只会因等待计划与路线不一致而失败。用局部错误隔离公开诊断的布局，
/// 在调用方按原检查顺序转换为本拍错误。
#[derive(Debug)]
pub(super) struct WaitingStopError;

impl From<WaitingStopError> for StepError {
    fn from(_: WaitingStopError) -> Self {
        Self::WaitingInvariantViolation
    }
}

impl MotionTaskView<'_> {
    /// 读取本拍已冻结的等待计划。停止约束和失败条件与 StepWorkspace::waiting_stop_for 一致。
    pub(super) fn waiting_stop_for(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: Option<&CompiledRoute>,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, WaitingStopError> {
        let Some(plan) = self
            .waiting_plan_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .and_then(|index| self.waiting_plans.get(index.get() as usize - 1).copied())
            .filter(|plan| plan.vehicle == state.handle())
        else {
            return Ok(None);
        };
        let Some(stop_hop) = plan.stop_hop else {
            return Ok(None);
        };
        let compiled = compiled.ok_or(WaitingStopError)?;
        let position = state.position();
        let stop_index = usize::try_from(stop_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(WaitingStopError)?;
        let distance = crate::kernel::tables::distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            position.route_edge_index as usize,
            position.progress_mm,
            stop_index,
        )
        .ok_or(WaitingStopError)?;
        Ok(Some(crate::kernel::waiting::WaitingStopConstraint {
            distance,
            hop: stop_hop,
        }))
    }

    /// 不带物理行缓存的 [`Self::conflict_stop_at`]。
    #[cfg(test)]
    pub(super) fn conflict_stop_for(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        compiled: &CompiledRoute,
        profile: Option<VehicleProfileView>,
    ) -> Result<Option<ResourceBarrier>, StepError> {
        self.conflict_stop_at(state, delta_s, compiled, profile, None)
            .map_err(Into::into)
    }

    /// conflict_stop_for 的冻结暂存视图版：P4 裁决 motion plan + 拍初
    /// reservation（committed 合并层）+ 静态编译路线；错误变体逐行一致。
    /// 扫描本体在 [`crate::kernel::phase::StepReadView::resource_stop_at`]
    /// 共用只读原语（#1272 R6-1），这里只叠加 P4 的 grant/no-grant。
    pub(super) fn conflict_stop_at(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        compiled: &CompiledRoute,
        profile: Option<VehicleProfileView>,
        cursor_row: Option<&MotionCursorRow>,
    ) -> Result<Option<ResourceBarrier>, crate::kernel::conflict_tick::ConflictInvariant> {
        let grant_hop = self
            .conflict_motion_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .filter(|plan| plan.outcome == crate::ConflictDecisionOutcome::Granted)
            .map(|plan| plan.gate_hop);
        // R4-4 复审修：P4 本拍已明确拒绝的门（NoGrant——LeadGap/Occupied/
        // WaitingCycle 等）合入 P5 停止目标（合同：P4 确定的动态停止在 P5
        // 合并并重新归约）；Deferred/NotEvaluated 不是拒绝事实。
        let conflict_denied_hop = self
            .conflict_motion_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .filter(|plan| matches!(plan.outcome, crate::ConflictDecisionOutcome::NoGrant(_)))
            .map(|plan| plan.gate_hop);
        let waiting_denied_hop = self
            .waiting_plan_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .and_then(|index| self.waiting_plans.get(index.get() as usize - 1))
            .filter(|plan| {
                matches!(
                    plan.decision,
                    crate::kernel::waiting::WaitingDecisionOutcome::NoGrant(_)
                )
            })
            .map(|plan| plan.entry_hop);
        self.read.resource_stop_at(
            state,
            delta_s,
            compiled,
            profile,
            cursor_row,
            ResourceStopSurface {
                overlay: ResourceStopOverlay {
                    grant_hop,
                    conflict_denied_hop,
                    waiting_denied_hop,
                    exclude_stop_hop: None,
                },
                conflict_read: crate::kernel::conflict::ConflictRead::new(
                    &self.read.committed.conflict,
                    &self.read.derived.conflict,
                    self.conflict_staged,
                ),
                staged: crate::kernel::conflict_tick::StagedPassages {
                    motion: self.conflict_motion_by_vehicle,
                    grants: self.conflict_grants,
                },
            },
        )
    }

    /// P5 逐车运动原语：Parking binding 校验 → reservation/arrived_before 判定
    /// → waiting/conflict stop → MotionPreview 复用证明或重算 → next state 与
    /// 停车到达检查。逐车检查次序与错误变体保持串行原义（checkpoint-map
    /// §4 #5-14）；读取拍初 C(T)、P2 motion_cache 与已冻结的 P4 裁决暂存，
    /// 不写入任何共享状态。融合与分发路径调用同一原语；到达观察仅为候选，
    /// 真实预留由协调器在该车原逻辑位置执行。
    #[cfg(test)]
    pub(super) fn vehicle_motion_outcome(
        self,
        state: &VehicleState,
        active_index: usize,
        delta_s: f32,
    ) -> Result<VehicleMotionOutcome, StepError> {
        #[cfg(test)]
        if motion_injection::nonfinite_injected(self.read.binding.world_id, active_index) {
            return Err(StepError::NonFiniteMotion);
        }
        let handle = state.handle;
        let parking_binding = self.read.committed.parking.binding(handle);
        if !self
            .read
            .parking_state_valid_with_binding(handle, state, parking_binding)
        {
            return Err(StepError::ParkingInvariantViolation);
        }
        let reservation = match parking_binding {
            Some(ParkingBinding::Reserved(reservation)) => Some(reservation),
            Some(ParkingBinding::Occupied(_)) => {
                return Err(StepError::ParkingInvariantViolation);
            }
            None => None,
        };
        let arrived_before = reservation
            .is_some_and(|reservation| self.read.parking_arrived_for(*state, reservation));
        let compiled = self.read.compiled_route(state.route);
        let waiting_stop = self.waiting_stop_for(state, compiled)?;
        let compiled = compiled.ok_or(StepError::ConflictInvariantViolation)?;
        let profile = self.read.binding.profiles.get(state.profile);
        let conflict_stop = self.conflict_stop_for(state, delta_s, compiled, profile)?;
        let cached = self
            .motion_cache
            .get(active_index)
            .filter(|entry| entry.vehicle == handle);
        let reused = cached
            .and_then(|entry| entry.preview(self.motion_previews))
            .and_then(|preview| preview.reuse(waiting_stop, conflict_stop))
            .map(|motion| motion.apply(*state));
        #[cfg(test)]
        let cache_served = reused.is_some();
        let next = reused
            .or_else(|| {
                self.read.advance_active_vehicle_with_basis(
                    *state,
                    delta_s,
                    MotionStops {
                        waiting_stop,
                        conflict_stop,
                        ..MotionStops::default()
                    },
                    MotionQuery {
                        parking_binding,
                        horizon: cached.and_then(|entry| entry.horizon),
                        ..MotionQuery::default()
                    },
                    cached
                        .and_then(|entry| entry.basis_index)
                        .and_then(|index| self.motion_bases.get(index.get() as usize - 1))
                        .copied(),
                )
            })
            .ok_or(StepError::NonFiniteMotion)?;
        // 复用/重算分类口径不变：成功求值后、到达检查前记账（与提取前同位）。
        #[cfg(test)]
        note_motion_cache_use(cache_served);
        let arrival = if let Some(reservation) = reservation {
            if next.status != VehicleStatus::Active {
                return Err(StepError::ParkingInvariantViolation);
            }
            (!arrived_before && self.read.parking_arrived_for(next, reservation)).then(|| {
                ParkingArrivalObservation {
                    vehicle: handle,
                    target: reservation.target(),
                }
            })
        } else {
            None
        };
        Ok(VehicleMotionOutcome { next, arrival })
    }
}
