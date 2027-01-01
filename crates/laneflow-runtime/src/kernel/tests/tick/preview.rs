use super::*;

use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_static_contract::{LaneEdgeOrdinal, ParticipantClassOrdinal, VehicleProfileOrdinal};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    build_shared_network_revision,
};

use crate::{RouteHandle, RouteRegisterInput, VehicleHandle, VehicleSpawnInput, WorldConfig};
fn install_fixture(
    revision: std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
    config: crate::WorldConfig,
) -> Result<crate::TrafficWorld, crate::InstallError> {
    let origin = *revision.canonical_origin();
    crate::TrafficWorld::install(crate::WorldInstallInput {
        profiles: laneflow_synth_generator::test_profiles::portable(&revision),
        revision: std::sync::Arc::clone(&revision),
        config,
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: crate::CommittedNetworkSource::Published {
            reference: crate::PublishedLfcaReference::new(
                "fixture://in-process",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("non-empty fixture key"),
        },
        world_id: crate::WorldId::new(0),
        policy_selection: crate::test_policy::selection(&revision),
    })
}

fn preview_route(world: &mut TrafficWorld) -> RouteHandle {
    let traffic = world.traffic();
    let mut edges = Vec::new();
    let count = traffic.lane_edge_count();
    for raw in 0..count {
        let edge = LaneEdgeOrdinal::from_raw(raw);
        if traffic.relations().lane_edge_junction(edge).is_some() {
            continue;
        }
        if traffic.relations().stop_line_for_edge(edge).is_some() {
            continue;
        }
        edges.push(edge);
        if let Some(succ) = traffic
            .successors(edge)
            .and_then(|items| items.first().copied())
            && traffic.relations().stop_line_for_edge(succ).is_none()
        {
            edges.push(succ);
        }
        break;
    }
    world
        .register_route(RouteRegisterInput::new(edges))
        .expect("preview route")
}

const FULL_SPATIAL: &[u8] = include_bytes!(
    "../../../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
);

#[test]
fn stop_window_covers_actual_proposals_and_rejects_unprovable_inputs() {
    for speed_mm_s in [0, 1, 66_789, 100_000, u32::MAX] {
        for desired_mm_s in [0, 1, 66_789, 100_000] {
            for max_accel in [0.5, 2.0, 50.0] {
                for comfort in [0.5, 2.0, 20.0] {
                    for delta_s in [0.004, 0.033, 1.0] {
                        let speed = si_speed(speed_mm_s);
                        let desired = si_speed(desired_mm_s);
                        let upper =
                            stop_window_upper(speed, desired, max_accel, comfort, delta_s).unwrap();
                        for leader_m in [None, Some(0.0), Some(0.001), Some(100.0)] {
                            let (_, next) = laneflow_motion_kernel::raw_proposal(
                                &laneflow_motion_kernel::ProposalInput {
                                    speed_m_s: speed,
                                    desired_m_s: desired,
                                    leader_m,
                                    leader_speed_m_s: 0.0,
                                    min_gap_m: 2.0,
                                    time_headway: 1.6,
                                    max_accel,
                                    comfort_decel: comfort,
                                    emergency_decel: 50.0,
                                    delta_s,
                                },
                            )
                            .unwrap();
                            let actual = delta_s * (speed + next) + next * next / comfort;
                            assert!(actual <= upper, "full braking window covered");
                        }
                    }
                }
            }
        }
    }
    for (max_accel, comfort, delta_s) in [
        (f32::NAN, 2.0, 0.033),
        (2.0, 0.0, 0.033),
        (2.0, 2.0, f32::INFINITY),
        (2.0, 2.0, 0.0),
    ] {
        assert!(stop_window_upper(1.0, 10.0, max_accel, comfort, delta_s).is_none());
    }
}

/// 列式路径据此决定是否逐处归约：窗外的下降对任何可达提案都不得改变终速，也不得
/// 产生提交约束，否则标量预览与列式结果会不同。
#[test]
fn speed_drops_outside_the_window_never_constrain_reachable_proposals() {
    let mut outside = 0;
    for speed_mm_s in [0, 1, 700, 13_377, 66_789, 100_000] {
        for desired_mm_s in [0, 1, 700, 13_750, 100_000] {
            for (max_accel, comfort) in [(0.5, 0.5), (1.5, 2.0), (50.0, 20.0), (2.0, 50.0)] {
                for delta_s in [0.004, 0.033, 1.0] {
                    let inputs = MotionInputs {
                        desired_mm_s,
                        max_accel,
                        comfort_decel: comfort,
                        emergency_decel: 50.0,
                        ..protection_motion_inputs(speed_mm_s, 0)
                    };
                    let first = (0..32).rev().map(|bit| 1_u32 << bit).fold(0, |low, bit| {
                        let inside = speed_drop_within_window(&inputs, low + bit, delta_s);
                        if inside { low + bit } else { low }
                    }) + 1;
                    assert!(!speed_drop_within_window(&inputs, first, delta_s));
                    let speed = si_speed(speed_mm_s);
                    let peak = (speed + max_accel * delta_s).min(si_speed(desired_mm_s));
                    for proposal in [0.0, speed, peak, (speed - 50.0 * delta_s).max(0.0)] {
                        let state = laneflow_motion_kernel::LimitState {
                            speed_mm_s,
                            carry_um: 999,
                            comfort_decel: comfort,
                            emergency_decel: 50.0,
                            delta_s,
                        };
                        let (mut next, mut hold) = (proposal, Default::default());
                        assert!(!laneflow_motion_kernel::reduce_for_limit(
                            &state, first, 0, &mut next, &mut hold,
                        ));
                        assert_eq!(
                            (next, hold),
                            (proposal, laneflow_motion_kernel::LimitHold::None)
                        );
                        outside += 1;
                    }
                }
            }
        }
    }
    assert_eq!(outside, 6 * 5 * 4 * 3 * 4);
}

fn protection_motion_inputs(speed: u32, room_mm: u32) -> MotionInputs {
    MotionInputs {
        speed_mm_s: speed,
        desired_mm_s: speed,
        current_limit_mm_s: speed,
        speed_drop_first: 0,
        min_gap_mm: 2_000,
        time_headway: 1.,
        max_accel: 1.,
        comfort_decel: 2.,
        emergency_decel: 4.,
        leader_gap: None,
        retain_gap: false,
        follower_room_um: laneflow_motion_kernel::NO_FOLLOWER_ROOM,
        leader_speed_mm_s: 0,
        carry_um: 0,
        route_end: BoundedDistance::Finite(100_000),
        parking_brake: None,
        movement_stop: Some(BoundedDistance::Finite(room_mm)),
        parking: None,
        edge_length_mm: 100_000,
        permitted_for_hard_room: true,
        envelope_m: 1.,
        proposal: None,
    }
}

#[test]
fn selected_path_reserves_whole_millimetres_for_both_motion_and_next_tick_braking() {
    for (distance, expected_speed) in [(2_551, 1_000), (2_552, 1_001)] {
        let mut inputs = protection_motion_inputs(1_001, distance - 2_000);
        inputs
            .preserve_handoff_clearance(distance, true, 100, 0.1)
            .unwrap();
        let (_, speed) = inputs.raw_proposal(0.1).unwrap();
        // 维持 1,001 mm/s 本拍需 100.1 mm，下一拍需 2,450.701 mm。
        // 保住两项整数界的最小距离为 101 + 2,451 mm。
        assert_eq!(quantize_mm(false, speed).unwrap(), expected_speed);
    }
}

#[test]
fn a_protection_with_less_than_half_a_ticks_travel_uses_the_ordinary_stop() {
    let mut inputs = protection_motion_inputs(1_000, 40);
    // 100 ms 内全拍梯形减到零也需要 50 mm；当前位置距扣除最小间距的硬边界仅 40 mm。
    inputs
        .preserve_handoff_clearance(2_040, false, 100, 0.1)
        .unwrap();
    let limits = inputs.limits(0, None, None, false);
    assert_eq!(limits.hard_room_mm, 40);
    assert_eq!(limits.exhausted_speed_cap(&inputs, 0.1), 600);
}

#[test]
fn distant_speed_drop_preserves_candidate_but_near_drop_is_reduced() {
    let mut route = CompiledRoute {
        edges: vec![LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)],
        handoff_windows: Box::default(),
        maneuvers: Vec::new(),
        hop_gate: vec![None, None],
        gate_hops: Vec::new(),
        remaining_to_end: vec![
            BoundedDistance::Finite(75_266),
            BoundedDistance::Finite(1_000),
        ],
        occurrence_segments: Box::new([0, 0]),
        occurrence_offsets: Box::new([0, 74_266]),
        segment_totals: Box::new([75_266]),
        edge_occurrence_index: Box::default(),
        next_controlled: vec![None, None],
        speed_limit_drop: vec![crate::kernel::tables::SpeedLimitDrop {
            from_route_edge_index: 0,
            to_edge: LaneEdgeOrdinal::from_raw(1),
            target_mm_s: 42_074,
        }],
        waiting: Vec::new(),
        conflicts: Vec::new(),
        conflict_gate_ranges: Vec::new(),
        final_conflict_clearance: None,
        nearest_motion_barriers: Vec::new(),
        waiting_maneuver_bits: Box::default(),
        hops: Vec::new(),
        diverges: Default::default(),
    };
    let candidate = 66.89_f32;
    let inputs = MotionInputs {
        speed_mm_s: 65_761,
        desired_mm_s: 100_000,
        current_limit_mm_s: 100_000,
        speed_drop_first: 0,
        min_gap_mm: 2_000,
        time_headway: 1.6,
        max_accel: 35.0,
        comfort_decel: 18.758,
        emergency_decel: 20.0,
        leader_gap: None,
        retain_gap: false,
        follower_room_um: laneflow_motion_kernel::NO_FOLLOWER_ROOM,
        leader_speed_mm_s: 0,
        carry_um: 0,
        route_end: BoundedDistance::Finite(75_266),
        parking_brake: None,
        movement_stop: None,
        parking: None,
        edge_length_mm: 74_266,
        permitted_for_hard_room: true,
        envelope_m: 100.0,
        proposal: None,
    };
    assert!(columnar_motion::speed_drop_may_constrain(
        &route, &inputs, 0, 0, 0.033
    ));
    let state = laneflow_motion_kernel::LimitState {
        speed_mm_s: 65_761,
        carry_um: 0,
        comfort_decel: 18.758,
        emergency_decel: 20.0,
        delta_s: 0.033,
    };
    let reduce = |route: &CompiledRoute| {
        constrain_upcoming_speed_limits(
            &state,
            candidate,
            SpeedDropCursor {
                compiled: route,
                cursor: 0,
                progress_mm: 0,
                first: 0,
            },
        )
        .unwrap()
    };
    // 舒适档判据下的最高整数速度；候选再高 1 mm/s 就会超出剩余距离。写回的 f32 经就近
    // 舍入或向零取整都还原为同一整数。
    let (next, hold) = reduce(&route);
    assert_eq!(hold, laneflow_motion_kernel::LimitHold::Held);
    for toward_zero in [false, true] {
        assert_eq!(quantize_mm(toward_zero, next), Some(66_889));
    }

    // 同一处下降位于制动前视窗外时不改变候选，也不产生提交约束。
    route.occurrence_offsets[1] = 300_000;
    route.segment_totals[0] = 301_000;
    route.remaining_to_end[0] = BoundedDistance::Finite(301_000);
    assert!(!columnar_motion::speed_drop_may_constrain(
        &route, &inputs, 0, 0, 0.033
    ));
    assert_eq!(
        reduce(&route),
        (candidate, laneflow_motion_kernel::LimitHold::None)
    );
    route.occurrence_offsets = Box::default();
    assert!(
        columnar_motion::speed_drop_may_constrain(&route, &inputs, 0, 0, 0.033),
        "missing distance keeps full path"
    );
}

#[test]
fn preview_follower_constraints() {
    let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
    let revision = build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .unwrap();
    let mut world = install_fixture(
        revision,
        WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
    )
    .unwrap();
    let route = preview_route(&mut world);
    let profile = world
        .profiles()
        .get(VehicleProfileOrdinal::from_raw(0))
        .unwrap();
    let edge_len =
        world.traffic().lane_lengths_millimetres()[world.route_edges(route).unwrap()[0].index()];
    let follower_at = 4_500;
    let leader_at =
        (follower_at + profile.length_mm() + profile.min_gap_mm() + 2_000).min(edge_len);
    assert!(
        leader_at >= follower_at + profile.length_mm(),
        "preview edge is {edge_len} mm"
    );
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, leader_at, 0)
                .with_open_entrance(),
        )
        .unwrap();
    let follower = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, follower_at, 0)
                .with_open_entrance(),
        )
        .unwrap();
    world
        .state
        .rebuild_occupancy_index()
        .expect("occupancy rebuild");
    let state = world.state.vehicle_state(follower).unwrap();
    let next = world.state.advance_active_vehicle(state, 0.1_f32).unwrap();
    assert!(
        next.progress_mm > state.progress_mm || next.carry_um > state.carry_um,
        "follower should start moving, {} -> {}",
        state.progress_mm,
        next.progress_mm
    );
}

fn install_preview_world() -> TrafficWorld {
    let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
    let revision = build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .unwrap();
    install_fixture(
        revision,
        WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
    )
    .unwrap()
}

#[test]
fn failed_signal_boundary_publication_preserves_committed_world_and_retries() {
    let mut world = install_preview_world();
    assert!(!world.state.committed.signal_aspects.is_empty());
    assert_eq!(
        world.state.workspace.next_signal_aspects.len(),
        world.state.committed.signal_aspects.len()
    );
    let boundary = (1..6_000)
        .find(|tick| {
            world.state.committed.time_ms = (tick - 1) * 100;
            world.state.refresh_signals();
            crate::kernel::world::fill_signal_aspects(
                &world.state.binding.revision,
                tick * 100,
                &mut world.state.workspace.next_signal_aspects,
            );
            world.state.committed.signal_aspects != world.state.workspace.next_signal_aspects
        })
        .expect("fixture crosses an ordinary signal phase");
    world.state.committed.tick_index = boundary - 1;
    let before = world.capture_snapshot().unwrap();
    let signals = world.state.committed.signal_aspects.clone();
    let next_signals = world.state.workspace.next_signal_aspects.clone();
    STEP_FAILPOINT.with(|failpoint| failpoint.set(Some(StepFailpoint::AfterTransitions)));
    assert_eq!(
        world.step(TickInput::new(100)),
        Err(StepError::ParkingObservationAllocFailed)
    );
    assert_eq!(world.capture_snapshot().unwrap(), before);
    assert_eq!(world.state.committed.signal_aspects, signals);
    assert_eq!(world.state.workspace.next_signal_aspects, next_signals);
    world.step(TickInput::new(100)).unwrap();
    assert_eq!(world.state.committed.signal_aspects, next_signals);
    assert_eq!(world.time_ms(), boundary * 100);
    assert!(world.state.conflict_state_valid());
}

#[test]
fn successful_ticks_reuse_preallocated_scratch() {
    let mut world = install_preview_world();
    let route = preview_route(&mut world);
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                .with_open_entrance(),
        )
        .unwrap();
    world.step(TickInput::new(100)).unwrap();
    let next_cap = world.state.workspace.next_states.capacity();
    let live_cap = world.state.committed.live_order.capacity();
    let vehicle_cap = world.state.committed.vehicles.capacity();
    let occupancy_records = world.state.derived.occupancy.records_capacity();
    let occupancy_scratch = world.state.workspace.occupancy_scratch.capacity();
    let occupancy_offsets = world.state.derived.occupancy.offsets_capacity();
    let occupancy_suffix = world.state.derived.occupancy.suffix_capacity();
    for _ in 0..16 {
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(world.state.workspace.next_states.capacity(), next_cap);
        assert_eq!(world.state.committed.live_order.capacity(), live_cap);
        assert_eq!(world.state.committed.vehicles.capacity(), vehicle_cap);
        assert_eq!(
            world.state.derived.occupancy.records_capacity(),
            occupancy_records
        );
        assert_eq!(
            world.state.workspace.occupancy_scratch.capacity(),
            occupancy_scratch
        );
        assert_eq!(
            world.state.derived.occupancy.offsets_capacity(),
            occupancy_offsets
        );
        assert_eq!(
            world.state.derived.occupancy.suffix_capacity(),
            occupancy_suffix
        );
    }
}

#[test]
fn step_error_is_copy_without_diagnostic_allocation() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<StepError>();
    assert!(
        std::mem::size_of::<StepError>() <= 32,
        "StepError must stay a small Copy code, size={}",
        std::mem::size_of::<StepError>()
    );
}

#[test]
fn overflow_step_leaves_committed_time_unchanged() {
    let mut world = install_preview_world();
    world.state.committed.tick_index = u64::MAX;
    let time = world.state.committed.time_ms;
    assert_eq!(world.step(TickInput::new(100)), Err(StepError::Overflow));
    assert_eq!(world.state.committed.tick_index, u64::MAX);
    assert_eq!(world.state.committed.time_ms, time);
}

#[test]
fn non_finite_motion_after_staging_does_not_commit_earlier_vehicles() {
    let mut world = install_preview_world();
    let route = preview_route(&mut world);
    let profile = world
        .profiles()
        .get(VehicleProfileOrdinal::from_raw(0))
        .unwrap();
    let edge_len =
        world.traffic().lane_lengths_millimetres()[world.route_edges(route).unwrap()[0].index()];
    let follower_at = 4_500;
    let leader_at =
        (follower_at + profile.length_mm() + profile.min_gap_mm() + 2_000).min(edge_len);
    assert!(
        leader_at >= follower_at + profile.length_mm(),
        "preview edge is {edge_len} mm"
    );
    let first = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, leader_at, 0)
                .with_open_entrance(),
        )
        .unwrap();
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, follower_at, 0)
                .with_open_entrance(),
        )
        .unwrap();
    let before_progress = world.state.vehicle_state(first).unwrap().progress_mm;
    let before_tick = world.state.committed.tick_index;
    assert_eq!(
        world.step(TickInput::new(50)),
        Err(StepError::DeltaMismatch {
            expected_delta_time_ms: 100,
            actual_delta_time_ms: 50,
        })
    );
    assert_eq!(world.state.committed.tick_index, before_tick);
    assert_eq!(
        world.state.vehicle_state(first).unwrap().progress_mm,
        before_progress
    );
    assert_eq!(world.state.committed.time_ms, 0);
}

fn travel_state(route_edge_index: u32, progress_mm: u32) -> VehicleState {
    VehicleState {
        handle: VehicleHandle::new(0, 0),
        profile: VehicleProfileOrdinal::from_raw(0),
        class: ParticipantClassOrdinal::from_raw(0),
        route: RouteHandle::new(0, 0),
        route_edge_index,
        progress_mm,
        carry_um: 0,
        speed_mm_s: 0,
        length_mm: 4_500,
        status: VehicleStatus::Active,
        maneuver_traversal: None,
        waiting_membership: None,
    }
}

#[test]
fn apply_travel_hops_when_remaining_equals_leftover_and_hop_is_permitted() {
    let edges = [LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)];
    let lengths = [1_000, 2_000];
    let mut state = travel_state(0, 500);
    apply_travel_mm(&mut state, &edges, &lengths, 500, |index| {
        index + 1 < edges.len()
    })
    .unwrap();
    assert_eq!(state.route_edge_index, 1);
    assert_eq!(state.progress_mm, 0);
}

#[test]
fn apply_travel_stays_at_length_when_remaining_equals_leftover_and_hop_is_denied() {
    let edges = [LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)];
    let lengths = [1_000, 2_000];
    let mut state = travel_state(0, 500);
    apply_travel_mm(&mut state, &edges, &lengths, 500, |_| false).unwrap();
    assert_eq!(state.route_edge_index, 0);
    assert_eq!(state.progress_mm, 1_000);
}

#[test]
fn hard_stop_clears_carry_um() {
    let mut world = install_preview_world();
    let route = preview_route(&mut world);
    let profile = world
        .profiles()
        .get(VehicleProfileOrdinal::from_raw(0))
        .unwrap();
    let edge_len =
        world.traffic().lane_lengths_millimetres()[world.route_edges(route).unwrap()[0].index()];
    let follower_at = 4_500;
    let leader_at = (follower_at + profile.length_mm() + profile.min_gap_mm()).min(edge_len);
    assert!(leader_at >= follower_at + profile.length_mm());
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, leader_at, 0)
                .with_open_entrance(),
        )
        .unwrap();
    let follower = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, follower_at, 0)
                .with_open_entrance(),
        )
        .unwrap();
    world
        .state
        .rebuild_occupancy_index()
        .expect("occupancy rebuild");
    let mut state = world.state.vehicle_state(follower).unwrap();
    state.carry_um = 777;
    let next = world.state.advance_active_vehicle(state, 0.1_f32).unwrap();
    assert_eq!(next.carry_um, 0);
    assert_eq!(next.speed_mm_s, 0);
    assert_eq!(next.progress_mm, 4_500);
    assert_eq!(next.status, VehicleStatus::Active);
}

#[test]
fn crawl_retains_sub_millimetre_carry() {
    let mut world = install_preview_world();
    let route = preview_route(&mut world);
    let follower = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                .with_open_entrance(),
        )
        .unwrap();
    world
        .state
        .rebuild_occupancy_index()
        .expect("occupancy rebuild");
    let state = world.state.vehicle_state(follower).unwrap();
    let next = world
        .state
        .advance_active_vehicle(state, 0.004_f32)
        .unwrap();
    assert_eq!(next.progress_mm, state.progress_mm);
    assert!(next.carry_um > state.carry_um);
    assert!(next.speed_mm_s > 0);
    assert_eq!(next.status, VehicleStatus::Active);
}

#[test]
fn movement_stop_retains_exact_tie_attribution() {
    let at = BoundedDistance::Finite(4_000);
    assert_eq!(
        select_movement_stop(Some(at), Some(at), BoundedDistance::Finite(5_000)),
        SelectedStop {
            distance: at,
            attribution: StopAttribution::SignalStop,
        }
    );
    assert_eq!(
        select_movement_stop(None, Some(at), at),
        SelectedStop {
            distance: at,
            attribution: StopAttribution::ParkingStop,
        }
    );
    assert_eq!(
        select_movement_stop(Some(at), Some(at), at),
        SelectedStop {
            distance: at,
            attribution: StopAttribution::SignalStop,
        }
    );
    assert_eq!(
        select_movement_stop(
            Some(BoundedDistance::Finite(6_000)),
            Some(BoundedDistance::Finite(3_000)),
            BoundedDistance::Finite(4_000),
        ),
        SelectedStop {
            distance: BoundedDistance::Finite(3_000),
            attribution: StopAttribution::ParkingStop,
        }
    );
    assert_eq!(
        select_movement_stop(
            Some(BoundedDistance::Finite(6_000)),
            Some(BoundedDistance::Finite(5_000)),
            BoundedDistance::Finite(4_000),
        ),
        SelectedStop {
            distance: BoundedDistance::Finite(4_000),
            attribution: StopAttribution::RouteEnd,
        }
    );
}

/// vehicle-following §10.2 整数停车界：扣除保留的 min_gap、1 mm 归零容差与微米
/// 余数；间隙不超过 min_gap + 1 mm 时为零。
#[test]
fn follower_safe_room_deducts_min_gap_tolerance_and_carry() {
    assert_eq!(follower_safe_room_um(2_002, 2_000, 0), 1_000);
    assert_eq!(follower_safe_room_um(2_002, 2_000, 640), 360);
    assert_eq!(follower_safe_room_um(2_001, 2_000, 0), 0);
    assert_eq!(follower_safe_room_um(1_500, 2_000, 0), 0);
    assert_eq!(follower_safe_room_um(-5, 2_000, 0), 0);
    assert_eq!(follower_safe_room_um(12_000, 2_000, 999), 9_998_001);
}

/// 跟车可行按实际停车距离 `v²/(2b)` 判定（拍内停稳不按整拍梯形）；复审例：
/// 0.5 m/s、6 m/s²、间隙 2023 mm 时停车距离 20.833 mm ≤ 22 mm，可行；
/// 44 mm/s、0.5 m/s²、间隙 2002 mm 时 1.936 mm > 1 mm，不可行。
#[test]
fn follower_feasibility_uses_actual_stopping_distance() {
    assert!(follower_feasible(
        500,
        6.0,
        follower_safe_room_um(2_023, 2_000, 0)
    ));
    assert!(!follower_feasible(
        44,
        0.5,
        follower_safe_room_um(2_002, 2_000, 0)
    ));
    assert!(follower_feasible(0, 6.0, 0));
    assert!(!follower_feasible(1, 6.0, 0));
    assert!(follower_feasible(100, 4.0, 1_250));
    assert!(!follower_feasible(100, 4.0, 1_249));
    assert!(!follower_feasible(1_000, 0.0, u64::MAX));
}

#[test]
fn iidm_committed_speed_rounds_f32_si() {
    let (_, next) = iidm_step(&laneflow_motion_kernel::ProposalInput {
        speed_m_s: si_speed(9_639),
        desired_m_s: si_speed(12_516),
        leader_m: Some(5_560.0_f32 / 1_000.0),
        leader_speed_m_s: si_speed(9_639),
        min_gap_m: 2.0,
        time_headway: 1.4,
        max_accel: 1.8,
        comfort_decel: 2.0,
        emergency_decel: 4.5,
        delta_s: 8.0_f32 / 1_000.0,
    })
    .unwrap();
    // IDM 加速度约 -13.3 m/s²，按 §9 夹到 -b = -2.0：9.639 - 2.0 × 0.008。
    assert_eq!(round_mm(f64::from(next)), Some(9_623));
}

#[test]
fn signal_chain_skips_gates_beyond_the_reach() {
    use laneflow_static_contract::{ManeuverPathOrdinal, SignalAspect};

    use crate::kernel::tables::NextControlled;

    let mut world = install_preview_world();
    let edges = world
        .traffic()
        .maneuvers()
        .maneuver_path(ManeuverPathOrdinal::from_raw(0))
        .expect("fixture path")
        .edges()
        .to_vec();
    let route = world
        .register_route(RouteRegisterInput::new(edges))
        .expect("route");
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                .with_open_entrance(),
        )
        .expect("spawn");
    let mut state = world.state.vehicle_state(vehicle).expect("state");
    state.progress_mm = 0;
    state.speed_mm_s = 0;
    state.carry_um = 0;
    let profile = world.profiles().get(state.profile).expect("profile");
    let gates = world
        .state
        .read_view()
        .compiled_route(route)
        .expect("compiled")
        .hop_gate
        .clone();
    let gate = gates
        .into_iter()
        .flatten()
        .find(|gate| {
            world
                .traffic()
                .relations()
                .maneuver_gate(*gate)
                .and_then(|view| view.signal_group())
                .is_some()
        })
        .expect("signal gate");
    let slot = usize::try_from(route.index()).expect("slot");
    let write_chain = |world: &mut crate::TrafficWorld, first_mm: u32| {
        let compiled = world.state.committed.routes[slot]
            .compiled
            .as_mut()
            .expect("compiled");
        compiled.next_controlled = vec![
            Some(NextControlled {
                hop: 0,
                gate,
                distance_from_hop_start: BoundedDistance::Finite(first_mm),
            }),
            Some(NextControlled {
                hop: 1,
                gate,
                distance_from_hop_start: BoundedDistance::Finite(20_000),
            }),
        ];
    };
    write_chain(&mut world, 20);
    let reach = MotionReach::from_tick(0, profile.max_accel(), 0.033).expect("reach");
    assert!(!reach.excludes(20));
    assert!(reach.excludes(20_020));

    let query = |world: &crate::TrafficWorld, reach: Option<MotionReach>| {
        reset_barrier_query_counts();
        let view = world.state.read_view();
        let compiled = view.compiled_route(route).expect("compiled");
        let stop = view.signal_stop_distance(compiled, &state, 0, reach);
        (stop, barrier_query_counts().signal_gates)
    };

    world
        .state
        .committed
        .signal_aspects
        .fill(SignalAspect::Green);
    let (green, green_reads) = query(&world, Some(reach));
    assert_eq!(
        green, None,
        "near green does not stop, far gate is not read"
    );
    assert_eq!(green_reads, 1);

    world.state.committed.signal_aspects.fill(SignalAspect::Red);
    let (red, red_reads) = query(&world, Some(reach));
    assert_eq!(red, Some(BoundedDistance::Finite(20)));
    assert_eq!(red_reads, 1);

    write_chain(&mut world, 20_000);
    let (far_red, far_reads) = query(&world, Some(reach));
    assert_eq!(far_red, None);
    assert_eq!(far_reads, 0);
    let (exact, exact_reads) = query(&world, None);
    assert_eq!(exact, Some(BoundedDistance::Finite(20_000)));
    assert_eq!(exact_reads, 1);
}
