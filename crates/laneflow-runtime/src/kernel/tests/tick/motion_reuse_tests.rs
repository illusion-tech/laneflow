use super::*;
use crate::kernel::waiting::WaitingStopConstraint;

/// 测试里的资源停止点按「已知阻塞」语义参与速度归约（位置屏障通道
/// 属于运行期未授权入口，由 conflict_stop_at 的占用事实分类）。
fn stop_barrier(stop: WaitingStopConstraint) -> ResourceBarrier {
    ResourceBarrier {
        constraint: stop,
        stop: Some(stop),
    }
}

#[test]
fn near_stop_reuses_hard_stops_and_submillimetre_motion_but_not_crossings() {
    let (mut world, follower, leader) =
        crate::kernel::occupancy::tests::zero_progress_merge_fixture();
    let state = VehicleState {
        speed_mm_s: 0,
        carry_um: 0,
        ..world.vehicle(follower).unwrap()
    };
    // 合流前车把 follower 挡在距真实 hop 边界 2 mm 处，远小于跟车窗。
    let stop = WaitingStopConstraint {
        hop: 0,
        distance: BoundedDistance::Finite(2),
    };
    let profile = world
        .traffic()
        .relations()
        .vehicle_profile(state.profile)
        .unwrap();
    let horizon = leader_query_horizon(0, profile, 0.016).unwrap();
    let view = world.state.read_view();
    let preview = view
        .preview_active_vehicle_with_waiting_stop(state, 0.016, None, None)
        .unwrap();
    assert_eq!(preview.next.apply(state), state);
    assert!(matches!(preview.bounds, MotionBounds::HardStopped));
    assert!(horizon.bumper_gap_mm > 2);
    assert_eq!(
        preview
            .reuse(None, Some(stop_barrier(stop)))
            .map(|motion| motion.apply(state)),
        view.advance_active_vehicle_with_waiting_stop(state, 0.016, None, Some(stop_barrier(stop)))
    );
    assert_eq!(
        preview
            .reuse(Some(stop), None)
            .map(|motion| motion.apply(state)),
        view.advance_active_vehicle_with_waiting_stop(state, 0.016, Some(stop), None)
    );

    world.despawn_vehicle(leader).unwrap();
    world.state.ensure_current_occupancy().unwrap();
    let state = VehicleState {
        carry_um: 1,
        ..state
    };
    let view = world.state.read_view();
    let preview = view
        .preview_active_vehicle_with_waiting_stop(state, 0.001, None, None)
        .unwrap();
    let next = preview.next.apply(state);
    assert_eq!(next.route_edge_index, state.route_edge_index);
    assert_eq!(next.progress_mm, state.progress_mm);
    assert!(next.carry_um > 0);
    assert_ne!(next, state);
    // 整数位置相同仍有亚毫米运动；实际位移证明保留余量和非零速度。
    assert!(matches!(
        preview.bounds,
        MotionBounds::Travel { proposed_mm: 0, .. }
    ));
    assert_eq!(
        preview
            .reuse(None, Some(stop_barrier(stop)))
            .map(|motion| motion.apply(state)),
        Some(next)
    );
    assert_eq!(
        Some(next),
        view.advance_active_vehicle_with_waiting_stop(state, 0.001, None, Some(stop_barrier(stop)))
    );

    let crossing = view
        .preview_active_vehicle_with_waiting_stop(state, 0.1, None, None)
        .unwrap();
    let stopped = view
        .advance_active_vehicle_with_waiting_stop(state, 0.1, None, Some(stop_barrier(stop)))
        .unwrap();
    assert_ne!(crossing.next.apply(state), stopped);
    assert!(crossing.reuse(None, Some(stop_barrier(stop))).is_none());
}

#[test]
fn reused_motion_matches_full_calculation_across_integer_and_carry_boundaries() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    world.state.rebuild_occupancy_index().unwrap();
    let base = world.vehicle(world.state.derived.active_order[0]).unwrap();
    let view = world.state.read_view();
    let compiled = view.compiled_route(base.route).unwrap();
    let lengths = world.traffic().lane_lengths_millimetres();
    let limits = world.traffic().lane_speed_limits_millimetres_per_second();
    let mut reused = 0;
    let mut hard_stopped_reused = 0;
    let mut constrained_fallbacks = 0;
    for cursor in 0..compiled.edges.len() {
        let edge = compiled.edges[cursor];
        let length = lengths[edge.index()];
        let limit = limits[edge.index()];
        for progress in [0, 1, length / 2, length - 1, length] {
            for speed in [0, 1, limit / 2, limit] {
                for carry in [0, 1, 999] {
                    let state = VehicleState {
                        route_edge_index: cursor as u32,
                        progress_mm: progress,
                        speed_mm_s: speed,
                        carry_um: carry,
                        ..base
                    };
                    let stops: Vec<_> = (cursor..compiled.edges.len() - 1)
                        .map(|hop| WaitingStopConstraint {
                            hop: hop as u32,
                            distance: distance_to_occurrence_start(
                                &compiled.occurrence_segments,
                                &compiled.occurrence_offsets,
                                &compiled.segment_totals,
                                cursor,
                                progress,
                                hop + 1,
                            )
                            .unwrap(),
                        })
                        .collect();
                    let barriers: Vec<_> = stops.iter().map(|stop| stop_barrier(*stop)).collect();
                    for (delta_s, waiting_stop) in
                        [0.001, 0.016, 0.033, 0.1].into_iter().flat_map(|delta_s| {
                            [None, stops.first().copied()].map(|stop| (delta_s, stop))
                        })
                    {
                        let preview = view
                            .preview_active_vehicle_with_waiting_stop(
                                state,
                                delta_s,
                                waiting_stop,
                                None,
                            )
                            .unwrap();
                        let next = preview.next.apply(state);
                        for conflict_stop in
                            std::iter::once(None).chain(barriers.iter().copied().map(Some))
                        {
                            let expected = view
                                .advance_active_vehicle_with_waiting_stop(
                                    state,
                                    delta_s,
                                    waiting_stop,
                                    conflict_stop,
                                )
                                .unwrap();
                            if let Some(actual) = preview
                                .reuse(waiting_stop, conflict_stop)
                                .map(|motion| motion.apply(state))
                            {
                                assert_eq!(
                                    actual, expected,
                                    "state={state:?}, delta_s={delta_s}, stop={conflict_stop:?}"
                                );
                                reused += 1;
                                hard_stopped_reused += usize::from(matches!(
                                    preview.bounds,
                                    MotionBounds::HardStopped
                                ));
                            } else if expected != next {
                                constrained_fallbacks += 1;
                            }
                        }
                        for changed in std::iter::once(None).chain(stops.iter().copied().map(Some))
                        {
                            if changed == waiting_stop {
                                continue;
                            }
                            for conflict in
                                std::iter::once(None).chain(barriers.iter().copied().map(Some))
                            {
                                let actual = preview
                                    .reuse(changed, conflict)
                                    .map(|motion| motion.apply(state));
                                if waiting_stop.is_some() {
                                    assert!(actual.is_none());
                                } else if let Some(actual) = actual {
                                    assert_eq!(
                                        Some(actual),
                                        view.advance_active_vehicle_with_waiting_stop(
                                            state, delta_s, changed, conflict
                                        )
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(reused > 100);
    assert!(hard_stopped_reused > 0);
    assert!(
        constrained_fallbacks > 0,
        "near barriers must exercise an actual change in motion"
    );
}

#[test]
fn projected_target_beyond_the_ordinary_cursor_retains_speed_and_travel_at_completion() {
    let (world, _, handle) = crate::kernel::occupancy::tests::zero_progress_merge_fixture();
    let mut state = world.vehicle(handle).unwrap();
    state.progress_mm = 11_980;
    state.carry_um = 234;
    let view = world.state.read_view();
    let mut basis = None;
    let dt = 0.016;
    view.preview_active_vehicle_with_basis_output(state, dt, None, None, None, Some(&mut basis))
        .unwrap();
    let mut basis = basis.unwrap();
    // 普通游标还差 20 mm 到边末，已选路径的前杠离真正停止点还有 2 m。
    basis.inputs.route_end = BoundedDistance::Finite(2_000);
    let traffic = view.binding.revision.traffic();
    let compiled = view.compiled_route(state.route).unwrap();
    let edges = &compiled.edges;
    let lengths = traffic.lane_lengths_millimetres();
    let limits = traffic.lane_speed_limits_millimetres_per_second();
    let endpoint = edges[state.route_edge_index as usize].index();
    let position = MotionPosition::from(&state);
    let first = (lengths[endpoint], limits[endpoint]);
    let projected = |selected| {
        speed_limit_path_envelope_from(first, edges, lengths, limits, position, dt, selected)
            .unwrap()
    };
    assert_eq!(projected(false), basis.inputs.envelope_m);
    basis.inputs.envelope_m = projected(true);
    assert!(basis.inputs.envelope_m > 0.15);
    let mut budget = (0, 0);
    let ordinary = view
        .calculate_active_vehicle_motion(
            state,
            dt,
            MotionStops::default(),
            MotionQuery::default(),
            Some(basis),
            MotionOutputs {
                before_route_walk: Some(&mut budget),
                ..MotionOutputs::default()
            },
        )
        .unwrap();
    assert_eq!(ordinary.status, VehicleStatus::Completed);
    assert_eq!(ordinary.speed_mm_s, 0);
    assert!(budget.0 > 0);
    assert!((60_000..=66_000).contains(&budget.1));
    // 前边仅余 20 mm，再续行到 1 m/s 的末边，两种行驶方式都受低速边约束。
    let mut lower_limits = limits.to_vec();
    lower_limits[endpoint] = 1_000;
    let prior = edges[0].index();
    let before_cut = MotionPosition {
        route_edge_index: 0,
        progress_mm: lengths[prior] - 20,
        carry_um: 0,
    };
    for selected in [false, true] {
        let room = speed_limit_path_envelope_from(
            (lengths[prior], limits[prior]),
            edges,
            lengths,
            &lower_limits,
            before_cut,
            dt,
            selected,
        )
        .unwrap();
        assert_eq!(round_mm(f64::from(room)), Some(34));
    }
}

#[test]
fn motion_bounds_preserve_integer_exhaustion_float_clamps_and_hop_barriers() {
    let world = crate::kernel::waiting::tests::multi_gate_world(1);
    let next = world.vehicle(world.state.derived.active_order[0]).unwrap();
    for (meters, proposed_mm, distance) in [
        (0.000_999_6, 1, 1), // round_um 已把亚毫米结果进位；等于新边界会清余量。
        (0.001_1, 0, 1),     // 整数提案不能代替 SI clamp 的证明。
        (si_meters(u32::MAX), u64::from(u32::MAX) + 1, u32::MAX),
    ] {
        let preview = MotionPreview {
            next: next.into(),
            waiting_stop: None,
            conflict_stop: None,
            bounds: MotionBounds::Travel {
                meters,
                proposed_mm,
                committed_mm: 0,
                exhausted: false,
                window_mm: 0,
            },
        };
        let stop = WaitingStopConstraint {
            hop: next.route_edge_index + 1,
            distance: BoundedDistance::Finite(distance),
        };
        assert!(preview.reuse(None, Some(stop_barrier(stop))).is_none());
        assert!(preview.reuse(Some(stop), None).is_none());
    }
    let preview = MotionPreview {
        next: next.into(),
        waiting_stop: None,
        conflict_stop: None,
        bounds: MotionBounds::Travel {
            meters: 0.000_1,
            proposed_mm: 0,
            committed_mm: 0,
            exhausted: false,
            window_mm: 0,
        },
    };
    let stop = WaitingStopConstraint {
        hop: next.route_edge_index,
        distance: BoundedDistance::Finite(1),
    };
    assert_eq!(
        preview.reuse(None, Some(stop_barrier(stop))),
        Some(next.into())
    );
    assert!(
        MotionPreview {
            next: super::super::vehicle_store::MotionValue {
                route_edge_index: stop.hop + 1,
                ..next.into()
            },
            ..preview
        }
        .reuse(None, Some(stop_barrier(stop)))
        .is_none()
    );
    assert!(
        MotionPreview {
            bounds: MotionBounds::Unknown,
            ..preview
        }
        .reuse(None, Some(stop_barrier(stop)))
        .is_none()
    );
}
