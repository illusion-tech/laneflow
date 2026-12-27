use std::mem::size_of;
use std::sync::Arc;
use std::time::Instant;

use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, IidmVehicleProfileInput, JunctionInput,
    JunctionReference, LaneEdgeInput, LaneEdgeReference, ManeuverGateInput, ManeuverGateReference,
    ManeuverPathInput, ManeuverPathReference, MovementInput, MovementReference,
    ParticipantClassInput, ParticipantClassReference, PortableDiffBase, PortableEmissionProvenance,
    SignalControlInput, SourceModuleHeader, SourceModuleHeaderInput, StopLineInput,
    StopLineReference, SyntheticModuleBuilder, VehicleProfileInput, WaitingZoneInput,
    derive_canonical_stable_id_v1, emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_canonical_network_input, check_post_emission_bundle};
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, ManeuverPathOrdinal, VehicleProfileOrdinal,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    build_shared_network_revision,
};

use super::*;
use crate::admin::migration_journal::{
    JournalRecord, VEHICLE_DELTA_BYTES, VehicleDelta, waiting_zone_delta_stream,
};
use crate::kernel::tick::{
    MotionPathCounts, drop_motion_slot_at, fail_motion_arrival_reserve, fail_motion_slot_reserve,
    force_motion_dispatch, inject_motion_nonfinite, last_motion_dispatch_stats, motion_cache_use,
    motion_diagnostic_counts, motion_path_counts,
};
use crate::{
    CommittedNetworkSource, CutoverPreflightLimits, LfcaOriginBinding, MigrationPolicyKind,
    NetworkRevisionCutoverDescriptor, PublishedLfcaReference, RouteRegisterInput,
    SnapshotRestoreError, SnapshotRestoreLimits, TickInput, TrafficWorld, VehicleSpawnInput,
    WorldConfig, deterministic_state_digest, encode_lfrs, restore_lfrs,
};

#[path = "waiting/semantics.rs"]
mod semantics;

#[path = "waiting/dispatch.rs"]
mod dispatch;

#[path = "waiting/conflict_dispatch.rs"]
mod conflict_dispatch;

#[test]
fn non_entry_outputs_discover_once_and_generate_only_present_anchors() {
    let mut world = multi_gate_world(2);
    let mut saw_non_entry = false;
    let mut saw_waiting_without_non_entry = false;
    let mut saw_events_without_non_entry = false;
    let mut previous_non_entry = false;
    let mut saw_non_entry_to_empty = false;
    for _ in 0..64 {
        NON_ENTRY_GENERATION_VISITS.set(0);
        NON_ENTRY_DISCOVERY_VISITS.set(0);
        NON_ENTRY_SEQUENCE_VISITS.set(0);
        let active = world.state.derived.active_order.len();
        world.step(TickInput::new(100)).unwrap();
        let decisions = world.latest_waiting_decisions();
        let has_non_entry = decisions.iter().any(|decision| decision.zone().is_none());
        assert_eq!(
            NON_ENTRY_GENERATION_VISITS.get(),
            decisions
                .iter()
                .filter(|decision| decision.zone().is_none())
                .count()
        );
        assert_eq!(
            NON_ENTRY_DISCOVERY_VISITS.get(),
            super::super::resource_rows::LAST_RESOURCE_ROW_COUNT.get()
        );
        assert!(NON_ENTRY_DISCOVERY_VISITS.get() <= active);
        assert_eq!(NON_ENTRY_SEQUENCE_VISITS.get(), 0);
        assert!(world.state.workspace.waiting_non_entry_anchors.is_empty());
        assert!(decisions.windows(2).all(|pair| {
            (pair[0].vehicle_update_sequence(), pair[0].anchor().hop())
                <= (pair[1].vehicle_update_sequence(), pair[1].anchor().hop())
        }));
        saw_non_entry |= has_non_entry;
        saw_waiting_without_non_entry |= !has_non_entry && !decisions.is_empty();
        saw_events_without_non_entry |=
            !has_non_entry && !world.latest_transition_events().is_empty();
        saw_non_entry_to_empty |= previous_non_entry && decisions.is_empty();
        previous_non_entry = has_non_entry;
    }
    assert!(saw_non_entry);
    assert!(saw_waiting_without_non_entry);
    assert!(saw_events_without_non_entry);
    assert!(saw_non_entry_to_empty);
}

#[test]
fn zero_non_entry_count_keeps_transition_validation() {
    use crate::kernel::conflict_tick::ConflictPassageTransition;
    use laneflow_static_contract::{ConflictZoneOrdinal, ParticipantStreamOrdinal};

    let mut world = multi_gate_world(1);
    world
        .state
        .workspace
        .conflict_passage_transitions
        .push(ConflictPassageTransition {
            vehicle: world.live_vehicles()[0],
            occurrence_index: 0,
            address: crate::ConflictPassageAddress::new(
                ConflictZoneOrdinal::from_raw(0),
                ParticipantStreamOrdinal::from_raw(0),
                0,
            ),
            enter: true,
            clear: false,
        });
    // 没有车辆更新，却残留通行段转移：必须到达后续事件访问器并报告不变量错误。
    assert_eq!(
        world.state.finalize_waiting_outputs(&[], 1),
        Err(crate::StepError::ConflictInvariantViolation)
    );
    assert!(world.latest_waiting_decisions().is_empty());
    assert!(world.latest_transition_events().is_empty());
}

#[test]
fn non_entry_scratch_failure_preserves_published_batch_and_same_tick_retry() {
    let mut reference = multi_gate_world(8);
    let mut first_output_tick = 0;
    for tick in 1..=64 {
        reference.step(TickInput::new(100)).unwrap();
        if reference
            .latest_waiting_decisions()
            .iter()
            .any(|d| d.zone().is_none())
        {
            first_output_tick = tick;
            break;
        }
    }
    assert!(first_output_tick > 1);
    assert!(
        reference
            .state
            .workspace
            .waiting_non_entry_anchors
            .capacity()
            >= 8
    );
    let retained = reference.state.retained_memory().world_owned_bytes();
    let anchors = std::mem::take(&mut reference.state.workspace.waiting_non_entry_anchors);
    assert_eq!(
        retained - reference.state.retained_memory().world_owned_bytes(),
        crate::kernel::state::vec_bytes(&anchors)
    );
    reference.state.workspace.waiting_non_entry_anchors = anchors;
    let mut failures = 0;
    for fail_after in 0..16 {
        let mut world = multi_gate_world(8);
        for _ in 1..first_output_tick {
            world.step(TickInput::new(100)).unwrap();
        }
        let before = world.capture_snapshot().unwrap();
        let decisions = world.latest_waiting_decisions().to_vec();
        let events = world.latest_transition_events().to_vec();
        let guard = fail_waiting_reservation_after(fail_after);
        let result = world.step(TickInput::new(100));
        drop(guard);
        if result.is_ok() {
            break;
        }
        assert_eq!(result, Err(crate::StepError::WaitingScratchAllocFailed));
        failures += 1;
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert_eq!(world.latest_waiting_decisions(), decisions);
        assert_eq!(world.latest_transition_events(), events);
        assert!(world.state.workspace.waiting_non_entry_anchors.is_empty());
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(
            world.capture_snapshot().unwrap(),
            reference.capture_snapshot().unwrap()
        );
        assert_eq!(
            world.latest_waiting_decisions(),
            reference.latest_waiting_decisions()
        );
        assert_eq!(
            world.latest_transition_events(),
            reference.latest_transition_events()
        );
    }
    assert!(failures >= 2, "anchor growth and decision reservation");
    eprintln!(
        "non-entry scratch payload={} capacity={} retained={} motion_entry={}",
        size_of::<NonEntryGateAnchor>(),
        reference
            .state
            .workspace
            .waiting_non_entry_anchors
            .capacity(),
        crate::kernel::state::vec_bytes(&reference.state.workspace.waiting_non_entry_anchors),
        size_of::<crate::kernel::tick::MotionCacheEntry>()
    );
}

#[test]
fn waiting_plan_invariant_precedes_non_entry_scratch_failure() {
    let mut world = multi_gate_world(1);
    world.state.prepare_waiting_step(0.1).unwrap();
    world.state.workspace.waiting_plans[0].vehicle = VehicleHandle::new(u32::MAX, 0);
    let _guard = fail_waiting_reservation_after(0);
    assert_eq!(
        world.state.finalize_waiting_outputs(&[], 1),
        Err(crate::StepError::WaitingInvariantViolation)
    );
}

#[test]
fn warmed_non_entry_outputs_need_no_waiting_scratch_growth() {
    let mut world = multi_gate_world(8);
    let inputs = world
        .live_vehicles()
        .iter()
        .map(|vehicle| {
            let state = world.state.vehicle_state(*vehicle).unwrap();
            VehicleSpawnInput::new(
                state.profile,
                state.route,
                state.route_edge_index,
                state.progress_mm,
                state.speed_mm_s,
            )
            .with_open_entrance()
        })
        .collect::<Vec<_>>();
    for _ in 0..64 {
        world.step(TickInput::new(100)).unwrap();
    }
    let capacity = world.state.workspace.waiting_non_entry_anchors.capacity();
    assert!(capacity >= 8);
    for vehicle in world.live_vehicles().to_vec() {
        world.despawn_vehicle(vehicle).unwrap();
    }
    for input in inputs {
        world.spawn_vehicle(input).unwrap();
    }
    let _guard = fail_waiting_reservation_after(0);
    let mut outputs = 0;
    for _ in 0..64 {
        world.step(TickInput::new(100)).unwrap();
        outputs += world
            .latest_waiting_decisions()
            .iter()
            .filter(|d| d.zone().is_none())
            .count();
    }
    assert!(outputs >= 8);
    assert_eq!(
        world.state.workspace.waiting_non_entry_anchors.capacity(),
        capacity
    );
}

#[test]
fn combined_scheduler_preserves_same_zone_physical_order() {
    let revision = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::MergingApproaches);
    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 2,
            route_capacity: 2,
            route_edge_occurrence_capacity: 64,
            route_conflict_occurrence_capacity: 64,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://round2-order",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .unwrap(),
        },
        world_id: crate::WorldId::new(82),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .unwrap();
    let mut vehicles = Vec::new();
    for (prefix, progress) in [("idle-0-right", 19_300), ("idle-0-left", 19_500)] {
        let edges = [prefix, "idle-0-entry", "idle-0-storage", "idle-0-exit"].map(|key| {
            let stable =
                derive_canonical_stable_id_v1(EntityKind::LaneEdge, "city/waiting-scale", key)
                    .unwrap();
            revision
                .identity()
                .ordinal(LaneEdgeId::from_untyped(stable))
                .unwrap()
        });
        let route = world
            .register_route(RouteRegisterInput::new(edges.to_vec()))
            .unwrap();
        vehicles.push(
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        0,
                        progress,
                        10_000,
                    )
                    .with_open_entrance(),
                )
                .unwrap(),
        );
    }
    world.state.rebuild_occupancy_index().unwrap();
    world.state.prepare_waiting_step(0.1).unwrap();
    assert_eq!(world.state.workspace.waiting_plans.len(), 2);
    assert!(
        world
            .state
            .workspace
            .waiting_plans
            .iter()
            .all(|plan| plan.decision == WaitingDecisionOutcome::Granted)
    );
    assert_eq!(world.state.workspace.waiting_plans[0].vehicle, vehicles[1]);
    world.state.prepare_conflict_step(0.1, 1, None).unwrap();
    assert_eq!(world.state.workspace.conflict_candidates.len(), 2);
    assert_eq!(
        world.state.workspace.conflict_grants[0].vehicle, vehicles[1],
        "combined reducer reordered the physical front behind its follower"
    );
}

#[test]
fn held_waiting_entry_at_post_gate_zero_is_not_a_new_resource_barrier() {
    let mut world = multi_gate_world(1);
    world.step(TickInput::new(100)).unwrap();
    let vehicle = world.state.committed.live_order[0];
    let mut vehicle_slot = world
        .state
        .committed
        .vehicles
        .slot_mut(vehicle.index() as usize);
    let state = vehicle_slot.state.as_mut().unwrap();
    assert!(state.waiting_membership.is_some());
    state.progress_mm = 0;
    state.carry_um = 0;
    drop(vehicle_slot);
    // 已持 membership 的合法边界等价游标；下一拍不得重复申请已越过的 entry。
    world.step(TickInput::new(100)).unwrap();
    assert!(world.vehicle(vehicle).unwrap().progress_mm() > 0);
    assert!(
        world
            .vehicle(vehicle)
            .unwrap()
            .waiting_membership()
            .is_some()
    );
}

const FULL_SPATIAL: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
);

fn waiting_world() -> (
    TrafficWorld,
    RouteHandle,
    crate::kernel::tables::WaitingOccurrence,
) {
    waiting_world_at_delta(100)
}

fn waiting_world_at_delta(
    delta_time_ms: u64,
) -> (
    TrafficWorld,
    RouteHandle,
    crate::kernel::tables::WaitingOccurrence,
) {
    let input =
        check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).expect("checked fixture");
    let revision = build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("revision");
    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 16,
            route_capacity: 8,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: delta_time_ms,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://waiting-runtime",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("source"),
        },
        world_id: crate::WorldId::new(82),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .expect("install");
    let edges = world
        .traffic()
        .maneuvers()
        .maneuver_path(ManeuverPathOrdinal::from_raw(0))
        .expect("main path")
        .edges()
        .to_vec();
    let route = world
        .register_route(RouteRegisterInput::new(edges))
        .expect("route");
    let occurrence = world
        .state
        .compiled_route(route)
        .and_then(|compiled| compiled.waiting.first().copied())
        .expect("Waiting occurrence");
    (world, route, occurrence)
}

#[test]
#[ignore = "manual release comparison of simultaneous independent Gate requests"]
fn multi_gate_comparison_evidence() {
    for count in [64, 256, 1_024] {
        let mut world = multi_gate_world(count);
        let mut samples = Vec::with_capacity(21);
        for sample in 0..24 {
            if sample != 0 {
                for handle in world.state.committed.live_order.clone() {
                    let route = world.vehicle(handle).unwrap().route();
                    let edge = world.route_edges(route).unwrap()[0];
                    let boundary = world.traffic().lane_lengths_millimetres()[edge.index()];
                    world.despawn_vehicle(handle).unwrap();
                    world
                        .spawn_vehicle(
                            VehicleSpawnInput::new(
                                VehicleProfileOrdinal::from_raw(0),
                                route,
                                0,
                                boundary - 1,
                                10_000,
                            )
                            .with_open_entrance(),
                        )
                        .unwrap();
                }
            }
            let started = Instant::now();
            world.step(TickInput::new(100)).unwrap();
            let elapsed = started.elapsed().as_nanos();
            if sample >= 3 {
                samples.push(elapsed);
            }
            assert_eq!(world.state.derived.waiting_member_rows.len(), count);
            assert_eq!(world.latest_waiting_decisions().len(), count);
            assert!(
                world
                    .latest_waiting_decisions()
                    .iter()
                    .all(|decision| decision.outcome() == WaitingDecisionOutcome::Granted)
            );
        }
        samples.sort_unstable();
        eprintln!(
            "multi-gate-comparison candidates={count} tick_p50_ns={} tick_p95_ns={} waiting_retained_bytes={} conflict_retained_bytes={}",
            samples[10],
            samples[19],
            waiting_retained_bytes(&world),
            world.state.conflict_retained_logical_bytes()
        );
    }
}

fn waiting_scale_revision() -> Arc<laneflow_static_network::SharedNetworkRevision> {
    waiting_scale_revision_with(8.0, 1)
}

pub(crate) fn multi_gate_world(count: usize) -> TrafficWorld {
    multi_gate_world_with_id(count, 82)
}

/// 与 [`multi_gate_world`] 相同构造，但使用指定世界身份。故障注入按世界
/// 身份隔离（#792）：**启用注入的测试世界必须使用独占身份**（708_xxx
/// 保留区间，见 `conflict_tick` 测试的常量表）；同测试内需要快照对拍的
/// 多个世界共享同一身份。普通测试使用默认身份即可。
pub(crate) fn multi_gate_world_with_id(count: usize, world_id: u64) -> TrafficWorld {
    multi_gate_world_partial(count, count, world_id).0
}

/// 注册全部 `count` 条路径的路线，但只在其中 `spawned` 条上放车辆；
/// 供增长/收缩工作集测试在两次 step 之间继续在同一路线上生成车辆。
/// 机制测量探针复用同一构造并自行补员，保持稳态活动车队。
pub(crate) fn multi_gate_world_partial(
    count: usize,
    spawned: usize,
    world_id: u64,
) -> (TrafficWorld, Vec<RouteHandle>) {
    assert!(spawned <= count, "spawned vehicles fit path count");
    let revision = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::IdleZones(count));
    install_multi_gate(&revision, count, spawned, world_id)
}

/// 从既有修订安装 multi-gate 世界并注册全部路线、生成 `spawned` 辆车；
/// 同一制品可构建两个等价根对象供同修订切换测试使用。
fn install_multi_gate(
    revision: &Arc<laneflow_static_network::SharedNetworkRevision>,
    count: usize,
    spawned: usize,
    world_id: u64,
) -> (TrafficWorld, Vec<RouteHandle>) {
    assert!(spawned <= count, "spawned vehicles fit path count");
    let origin = *revision.canonical_origin();
    let count_u32 = u32::try_from(count).unwrap();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: count_u32,
            route_capacity: count_u32,
            route_edge_occurrence_capacity: u64::from(count_u32) * 3,
            route_conflict_occurrence_capacity: 1,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://multi-gate",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .unwrap(),
        },
        world_id: crate::WorldId::new(world_id),
        policy_selection: crate::test_policy::selection(revision),
    })
    .unwrap();
    let mut routes = Vec::new();
    for raw in 0..revision.traffic().maneuvers().maneuver_path_count() {
        let edges = revision
            .traffic()
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(raw))
            .unwrap()
            .edges()
            .to_vec();
        if edges.len() != 3 {
            continue;
        }
        routes.push(
            world
                .register_route(RouteRegisterInput::new(edges))
                .unwrap(),
        );
    }
    assert_eq!(routes.len(), count);
    for route in routes.iter().take(spawned) {
        spawn_idle_zone_vehicle(&mut world, *route);
    }
    assert_eq!(world.state.committed.live_order.len(), spawned);
    (world, routes)
}

/// 在一条尚未使用的 idle-zone 路线上按 fixture 标准位置（首边末端前一毫米）
/// 生成车辆；与 `multi_gate_world` 的初始车队同形。
fn spawn_idle_zone_vehicle(world: &mut TrafficWorld, route: RouteHandle) -> VehicleHandle {
    let edges = world.route_edges(route).unwrap();
    let boundary = world.traffic().lane_lengths_millimetres()[edges[0].index()];
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                0,
                boundary - 1,
                10_000,
            )
            .with_open_entrance(),
        )
        .unwrap()
}

#[test]
fn simultaneous_gate_requests_use_linear_transition_links() {
    use crate::kernel::conflict::{conflict_work_counts, reset_conflict_work_counts};
    for count in [64, 256, 1_024] {
        let mut world = multi_gate_world(count);
        reset_conflict_work_counts();
        let started = Instant::now();
        world.step(TickInput::new(100)).unwrap();
        let elapsed = started.elapsed();
        let work = conflict_work_counts();
        assert_eq!(work.candidates, count);
        assert_eq!(work.vehicle_grant_lookups, count);
        assert_eq!(work.grant_update_lookups, 2 * count);
        assert_eq!(work.wait_for_nodes, 2 * count);
        assert_eq!(work.wait_for_edges, count);
        assert!(work.wait_for_visits <= 2 * count);
        assert_eq!(work.owner_record_moves, count);
        assert_eq!(world.state.derived.waiting_member_rows.len(), count);
        assert!(
            world
                .latest_waiting_decisions()
                .iter()
                .all(|decision| decision.outcome() == WaitingDecisionOutcome::Granted)
        );
        assert!(world.state.conflict_state_valid());
        assert!(world.state.waiting_state_valid());
        eprintln!(
            "multi-gate candidates={count} tick_ns={} vehicle_grant_lookups={} grant_update_lookups={} waiting_retained={}",
            elapsed.as_nanos(),
            work.vehicle_grant_lookups,
            work.grant_update_lookups,
            waiting_retained_bytes(&world)
        );
    }
}

fn waiting_scale_revision_with(
    storage_length_meters: f64,
    max_occupancy: u32,
) -> Arc<laneflow_static_network::SharedNetworkRevision> {
    waiting_scale_revision_with_layout(
        storage_length_meters,
        max_occupancy,
        ScaleLayout::SingleZone,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScaleLayout {
    NoWaiting,
    NoWaitingEarlyEntry,
    NoWaitingEarlyExit,
    SingleZone,
    AdditionalGate,
    SecondZone,
    IdleZones(usize),
    MergingApproaches,
}

fn waiting_scale_revision_with_layout(
    storage_length_meters: f64,
    max_occupancy: u32,
    layout: ScaleLayout,
) -> Arc<laneflow_static_network::SharedNetworkRevision> {
    let candidate = waiting_scale_candidate_with_layout(
        storage_length_meters,
        max_occupancy,
        layout,
        PortableDiffBase::Genesis,
    );
    waiting_scale_shared(&candidate)
}

fn waiting_scale_candidate_with_layout(
    storage_length_meters: f64,
    max_occupancy: u32,
    layout: ScaleLayout,
    base: PortableDiffBase<'_>,
) -> laneflow_compiler::PortablePublicationCandidate {
    const NS: &str = "city/waiting-scale";
    const STEM_COUNT: usize = 64;
    // 多 WaitingZone fixture 的显式策略也参与后发射预算，使用已有规模档。
    let limits = CompileProfile::single_network_1m_stable_entities();
    let header = SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: NS,
            source_document_key: "waiting-scale.document",
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [0x31; 32],
            frontend_options_digest: [0x42; 32],
            random_seed: Some(282),
            provenance: "repository:laneflow",
        },
        &limits,
    )
    .expect("source header");
    let mut module = SyntheticModuleBuilder::new(header, &limits).expect("module");
    module
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road-user",
            extends: None,
        })
        .expect("class")
        .add_vehicle_profile(VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "car",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                length_meters: 4.5,
                desired_speed_meters_per_second: 13.75,
                min_gap_meters: 2.0,
                time_headway_seconds: 1.4,
                max_acceleration_meters_per_second_squared: 1.8,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 4.5,
            },
        })
        .expect("profile");
    let stems = (0..STEM_COUNT)
        .map(|index| format!("stem-{index:02}"))
        .collect::<Vec<_>>();
    for (index, key) in stems.iter().enumerate() {
        let successor = stems.get(index + 1).map_or("entry", String::as_str);
        module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: key,
                length_meters: 10_000.0,
                speed_limit_meters_per_second: 13.75,
                successors: &[LaneEdgeReference::local(successor)],
            })
            .expect("stem");
    }
    let internal_edges = [
        LaneEdgeReference::local("entry"),
        LaneEdgeReference::local("storage"),
        LaneEdgeReference::local("after-release"),
    ];
    let internal_range = match layout {
        ScaleLayout::NoWaitingEarlyEntry => 0..3,
        ScaleLayout::NoWaitingEarlyExit => 1..2,
        _ => 1..3,
    };
    module
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "entry",
            length_meters: 10_000.0,
            speed_limit_meters_per_second: 13.75,
            successors: &[LaneEdgeReference::local("storage")],
        })
        .expect("entry")
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "storage",
            length_meters: storage_length_meters,
            speed_limit_meters_per_second: 13.75,
            successors: &[LaneEdgeReference::local("after-release")],
        })
        .expect("storage")
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "after-release",
            length_meters: 12.0,
            speed_limit_meters_per_second: 13.75,
            successors: &[LaneEdgeReference::local("exit")],
        })
        .expect("after release")
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "exit",
            length_meters: 12.0,
            speed_limit_meters_per_second: 13.75,
            successors: &[LaneEdgeReference::local("entry")],
        })
        .expect("exit")
        .add_junction(JunctionInput {
            junction_key: "junction",
        })
        .expect("junction")
        .add_movement(MovementInput {
            turn_direction: None,
            movement_key: "movement",
            junction: JunctionReference::local("junction"),
            directed_entry_approach_key: "approach-in",
            directed_exit_approach_key: "approach-out",
        })
        .expect("movement")
        .add_maneuver_path(ManeuverPathInput {
            maneuver_path_key: "path",
            movement: MovementReference::local("movement"),
            entry_edge: LaneEdgeReference::local(if layout == ScaleLayout::NoWaitingEarlyEntry {
                "stem-63"
            } else {
                "entry"
            }),
            internal_edges: &internal_edges[internal_range],
            exit_edge: LaneEdgeReference::local(if layout == ScaleLayout::NoWaitingEarlyExit {
                "after-release"
            } else {
                "exit"
            }),
        })
        .expect("path")
        .add_stop_line(StopLineInput {
            stop_line_key: "stop-entry",
            lane_edge: LaneEdgeReference::local("entry"),
        })
        .expect("entry stop")
        .add_stop_line(StopLineInput {
            stop_line_key: "stop-release",
            lane_edge: LaneEdgeReference::local("storage"),
        })
        .expect("release stop")
        .add_maneuver_gate(ManeuverGateInput {
            maneuver_gate_key: "gate-entry",
            maneuver_path: ManeuverPathReference::local("path"),
            transition_index: u32::from(layout == ScaleLayout::NoWaitingEarlyEntry),
            stop_line: StopLineReference::local("stop-entry"),
            signal_control: SignalControlInput::None,
        })
        .expect("entry gate")
        .add_maneuver_gate(ManeuverGateInput {
            maneuver_gate_key: "gate-release",
            maneuver_path: ManeuverPathReference::local("path"),
            transition_index: 1 + u32::from(layout == ScaleLayout::NoWaitingEarlyEntry),
            stop_line: StopLineReference::local("stop-release"),
            signal_control: SignalControlInput::None,
        })
        .expect("release gate");
    if !matches!(
        layout,
        ScaleLayout::NoWaiting | ScaleLayout::NoWaitingEarlyEntry | ScaleLayout::NoWaitingEarlyExit
    ) {
        module
            .add_waiting_zone(WaitingZoneInput {
                waiting_zone_key: "waiting",
                maneuver_path: ManeuverPathReference::local("path"),
                entry_gate: ManeuverGateReference::local("gate-entry"),
                release_gate: ManeuverGateReference::local("gate-release"),
                max_occupancy,
            })
            .expect("WaitingZone");
    }
    // 两个修订均保留相同 Gate；target 仅新增共享边界后的 Waiting 区间。
    if matches!(
        layout,
        ScaleLayout::AdditionalGate | ScaleLayout::SecondZone
    ) {
        module
            .add_stop_line(StopLineInput {
                stop_line_key: "stop-exit",
                lane_edge: LaneEdgeReference::local("after-release"),
            })
            .expect("exit stop")
            .add_maneuver_gate(ManeuverGateInput {
                maneuver_gate_key: "gate-exit",
                maneuver_path: ManeuverPathReference::local("path"),
                transition_index: 2,
                stop_line: StopLineReference::local("stop-exit"),
                signal_control: SignalControlInput::None,
            })
            .expect("exit gate");
    }
    if layout == ScaleLayout::SecondZone {
        module
            .add_waiting_zone(WaitingZoneInput {
                waiting_zone_key: "waiting-added",
                maneuver_path: ManeuverPathReference::local("path"),
                entry_gate: ManeuverGateReference::local("gate-release"),
                release_gate: ManeuverGateReference::local("gate-exit"),
                max_occupancy,
            })
            .expect("target-only WaitingZone");
    }
    if let ScaleLayout::IdleZones(count) = layout {
        for index in 0..count {
            add_idle_waiting_path(&mut module, index, false);
        }
    }
    if layout == ScaleLayout::MergingApproaches {
        add_idle_waiting_path(&mut module, 0, true);
    }
    module
        .add_parking_facility(laneflow_compiler::ParkingFacilityInput {
            parking_facility_key: "parking-after-exit",
            virtual_capacity: 2,
            virtual_entries: &[laneflow_compiler::ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("exit"),
                progress_meters: 8.0,
            }],
            virtual_exits: &[laneflow_compiler::ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("exit"),
                progress_meters: 10.0,
            }],
        })
        .expect("parking after maneuver");
    let mut policy_gates = vec!["gate-entry".to_owned(), "gate-release".to_owned()];
    if matches!(
        layout,
        ScaleLayout::AdditionalGate | ScaleLayout::SecondZone
    ) {
        policy_gates.push("gate-exit".to_owned());
    }
    if let ScaleLayout::IdleZones(count) = layout {
        for index in 0..count {
            policy_gates.push(format!("idle-{index}-entry-gate"));
            policy_gates.push(format!("idle-{index}-release-gate"));
        }
    }
    if layout == ScaleLayout::MergingApproaches {
        policy_gates.push("idle-0-entry-gate".to_owned());
        policy_gates.push("idle-0-release-gate".to_owned());
    }
    let policy_rules: Vec<_> = policy_gates
        .iter()
        .map(|key| {
            (
                key.as_str(),
                laneflow_compiler::GateInterpretation::Uncontrolled,
            )
        })
        .collect();
    crate::test_policy::add_gate_policy(&mut module, "waiting-policy", &policy_rules);
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_synthetic_module(module.finish().expect("finished module"))
        .expect("unit module");
    let output = Compiler::new()
        .compile(unit.build().expect("unit"))
        .expect("compiled");
    let provenance =
        PortableEmissionProvenance::try_new("laneflow-waiting-scale-v1").expect("provenance");
    emit_portable_candidate(&output, &provenance, FormatLimits::HARD, base)
        .expect("portable candidate")
}

fn waiting_scale_shared(
    candidate: &laneflow_compiler::PortablePublicationCandidate,
) -> Arc<laneflow_static_network::SharedNetworkRevision> {
    let checked = check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .expect("checked bundle");
    build_shared_network_revision(
        checked.canonical_network_input(),
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("revision")
}

fn add_idle_waiting_path(module: &mut SyntheticModuleBuilder, index: usize, merging: bool) {
    let [
        entry,
        storage,
        exit,
        junction,
        movement,
        path,
        entry_stop,
        release_stop,
        entry_gate,
        release_gate,
        zone,
    ] = [
        "entry",
        "storage",
        "exit",
        "junction",
        "movement",
        "path",
        "entry-stop",
        "release-stop",
        "entry-gate",
        "release-gate",
        "zone",
    ]
    .map(|suffix| format!("idle-{index}-{suffix}"));
    if merging {
        for prefix in [format!("idle-{index}-left"), format!("idle-{index}-right")] {
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: &prefix,
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 13.75,
                    successors: &[LaneEdgeReference::local(&entry)],
                })
                .unwrap();
        }
    }
    for (edge, successor) in [(&entry, &storage), (&storage, &exit), (&exit, &entry)] {
        module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: edge,
                length_meters: if merging && edge == &entry { 0.1 } else { 20.0 },
                speed_limit_meters_per_second: 13.75,
                successors: &[LaneEdgeReference::local(successor)],
            })
            .expect("idle lane");
    }
    module
        .add_junction(JunctionInput {
            junction_key: &junction,
        })
        .expect("idle junction")
        .add_movement(MovementInput {
            turn_direction: None,
            movement_key: &movement,
            junction: JunctionReference::local(&junction),
            directed_entry_approach_key: "in",
            directed_exit_approach_key: "out",
        })
        .expect("idle movement")
        .add_maneuver_path(ManeuverPathInput {
            maneuver_path_key: &path,
            movement: MovementReference::local(&movement),
            entry_edge: LaneEdgeReference::local(&entry),
            internal_edges: &[LaneEdgeReference::local(&storage)],
            exit_edge: LaneEdgeReference::local(&exit),
        })
        .expect("idle path");
    for (gate, stop, edge, transition_index) in [
        (&entry_gate, &entry_stop, &entry, 0),
        (&release_gate, &release_stop, &storage, 1),
    ] {
        module
            .add_stop_line(StopLineInput {
                stop_line_key: stop,
                lane_edge: LaneEdgeReference::local(edge),
            })
            .expect("idle stop")
            .add_maneuver_gate(ManeuverGateInput {
                maneuver_gate_key: gate,
                maneuver_path: ManeuverPathReference::local(&path),
                transition_index,
                stop_line: StopLineReference::local(stop),
                signal_control: SignalControlInput::None,
            })
            .expect("idle gate");
    }
    module
        .add_waiting_zone(WaitingZoneInput {
            waiting_zone_key: &zone,
            maneuver_path: ManeuverPathReference::local(&path),
            entry_gate: ManeuverGateReference::local(&entry_gate),
            release_gate: ManeuverGateReference::local(&release_gate),
            max_occupancy: 2,
        })
        .expect("idle zone");
}

fn waiting_scale_world(
    revision: Arc<laneflow_static_network::SharedNetworkRevision>,
    vehicle_count: u32,
) -> (TrafficWorld, WaitingZoneOrdinal) {
    waiting_scale_world_at_delta(revision, vehicle_count, 4)
}

/// 测试 fixture：构造首对 Waiting cutover 修订与语义 diff。
pub(crate) fn first_waiting_cutover_pair() -> (
    Arc<laneflow_static_network::SharedNetworkRevision>,
    Arc<laneflow_static_network::SharedNetworkRevision>,
    Vec<u8>,
) {
    first_waiting_cutover_pair_with_layout(ScaleLayout::NoWaiting)
}

/// 测试 fixture：构造入口/出口平移后身份变化的 cutover 修订对。
pub(crate) fn first_waiting_changed_identity_cutover_pair(
    shift_entry: bool,
) -> (
    Arc<laneflow_static_network::SharedNetworkRevision>,
    Arc<laneflow_static_network::SharedNetworkRevision>,
    Vec<u8>,
) {
    first_waiting_cutover_pair_with_layout(if shift_entry {
        ScaleLayout::NoWaitingEarlyEntry
    } else {
        ScaleLayout::NoWaitingEarlyExit
    })
}

fn first_waiting_cutover_pair_with_layout(
    layout: ScaleLayout,
) -> (
    Arc<laneflow_static_network::SharedNetworkRevision>,
    Arc<laneflow_static_network::SharedNetworkRevision>,
    Vec<u8>,
) {
    let base = waiting_scale_candidate_with_layout(8.0, 1, layout, PortableDiffBase::Genesis);
    let values = laneflow_format::preflight_object_values(
        base.canonical_artifact().bytes(),
        laneflow_static_contract::PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .expect("base values");
    let target = waiting_scale_candidate_with_layout(
        8.0,
        1,
        ScaleLayout::SingleZone,
        PortableDiffBase::Artifact(values),
    );
    (
        waiting_scale_shared(&base),
        waiting_scale_shared(&target),
        target.semantic_diff().bytes().to_vec(),
    )
}

fn waiting_scale_world_at_delta(
    revision: Arc<laneflow_static_network::SharedNetworkRevision>,
    vehicle_count: u32,
    delta_time_ms: u64,
) -> (TrafficWorld, WaitingZoneOrdinal) {
    waiting_scale_world_with_route_capacity(revision, vehicle_count, delta_time_ms, 1_024)
}

fn waiting_scale_world_with_route_capacity(
    revision: Arc<laneflow_static_network::SharedNetworkRevision>,
    vehicle_count: u32,
    delta_time_ms: u64,
    route_edge_capacity: u64,
) -> (TrafficWorld, WaitingZoneOrdinal) {
    const NS: &str = "city/waiting-scale";
    const STEM_COUNT: usize = 64;
    const EDGE_LENGTH_MM: u64 = 10_000_000;
    const SPACING_MM: u64 = 6_500;
    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: vehicle_count,
            route_capacity: 2,
            route_edge_occurrence_capacity: route_edge_capacity,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: delta_time_ms,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://waiting-scale",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("source"),
        },
        world_id: crate::WorldId::new(u64::from(vehicle_count)),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .expect("install");
    let mut keys = (0..STEM_COUNT)
        .map(|index| format!("stem-{index:02}"))
        .collect::<Vec<_>>();
    keys.extend([
        "entry".into(),
        "storage".into(),
        "after-release".into(),
        "exit".into(),
    ]);
    let edges = keys
        .iter()
        .map(|key| {
            let stable =
                derive_canonical_stable_id_v1(EntityKind::LaneEdge, NS, key).expect("stable edge");
            revision
                .identity()
                .ordinal(LaneEdgeId::from_untyped(stable))
                .expect("edge ordinal")
        })
        .collect::<Vec<_>>();
    let route = world
        .register_route(RouteRegisterInput::new(edges))
        .expect("route");
    let profile = VehicleProfileOrdinal::from_raw(0);
    let profile_view = world
        .traffic()
        .relations()
        .vehicle_profile(profile)
        .expect("profile");
    let profile_class = profile_view.class();
    let profile_length_mm = profile_view.length_mm();
    let entry_boundary_mm = u64::try_from(STEM_COUNT + 1).expect("count") * EDGE_LENGTH_MM;
    for update_sequence in 0..vehicle_count {
        let distance = 1_u64 + u64::from(update_sequence) * SPACING_MM;
        let absolute = entry_boundary_mm
            .checked_sub(distance)
            .expect("corridor room");
        let route_edge_index = u32::try_from(absolute / EDGE_LENGTH_MM).expect("route occurrence");
        let progress_mm = u32::try_from(absolute % EDGE_LENGTH_MM).expect("progress");
        let handle = VehicleHandle::new(update_sequence, 0);
        let traversal = world
            .state
            .validate_waiting_bootstrap(route, route_edge_index as usize, profile_length_mm)
            .expect("bootstrap");
        world
            .state
            .committed
            .vehicles
            .push(crate::kernel::tables::VehicleSlot {
                generation: 0,
                state: Some(crate::VehicleState {
                    handle,
                    profile,
                    class: profile_class,
                    route,
                    route_edge_index,
                    progress_mm,
                    carry_um: 0,
                    speed_mm_s: if update_sequence == 0 { 10_000 } else { 0 },
                    length_mm: profile_length_mm,
                    status: crate::VehicleStatus::Active,
                    maneuver_traversal: traversal,
                    waiting_membership: None,
                }),
            });
        world.state.committed.live_order.push(handle);
        world.state.derived.active_order.push(handle);
    }
    world.state.committed.routes[route.index() as usize].live_vehicles = vehicle_count;
    world.state.rebuild_occupancy_index().expect("occupancy");
    let zone = world
        .state
        .compiled_route(route)
        .and_then(|compiled| compiled.waiting.first())
        .map(|occurrence| occurrence.zone)
        .expect("Waiting occurrence");
    (world, zone)
}

fn waiting_retained_bytes(world: &TrafficWorld) -> u64 {
    let bytes = world.state.committed.waiting_zones.len() * size_of::<WaitingZoneState>()
        + world.state.derived.waiting_queue_ends.len() * size_of::<WaitingQueueEnds>()
        + world.state.derived.waiting_links.len() * size_of::<WaitingQueueLink>()
        + world.state.derived.waiting_member_rows.capacity() * size_of::<WaitingZoneMember>()
        + world.state.workspace.waiting_claims.capacity() * size_of::<WaitingAdmissionClaim>()
        + world.state.workspace.waiting_plans.capacity() * size_of::<WaitingVehiclePlan>()
        + world.state.workspace.waiting_plan_by_vehicle.len()
            * size_of::<Option<std::num::NonZeroU32>>()
        + world.state.workspace.next_state_by_vehicle.len() * size_of::<u32>()
        + world.state.workspace.waiting_staged_decisions.capacity() * size_of::<WaitingDecision>()
        + world.state.workspace.waiting_non_entry_anchors.capacity()
            * size_of::<NonEntryGateAnchor>()
        + world.state.workspace.staged_transition_events.capacity()
            * size_of::<TrafficTransitionEvent>()
        + world.state.workspace.waiting_next_counters.len() * size_of::<u64>()
        + world.state.workspace.waiting_staged_occupancy.len() * size_of::<u32>()
        + world.state.workspace.waiting_staged_storage_mm.len() * size_of::<u64>()
        + world.state.committed.latest_waiting_decisions.capacity() * size_of::<WaitingDecision>()
        + world.state.committed.latest_transition_events.capacity()
            * size_of::<TrafficTransitionEvent>();
    u64::try_from(bytes).expect("retained bytes")
}

fn waiting_prepare_samples(world: &mut TrafficWorld) -> (u128, u128) {
    let mut samples = Vec::with_capacity(21);
    for sample in 0..24 {
        let started = Instant::now();
        world
            .state
            .prepare_waiting_step(0.004)
            .expect("Waiting prepare");
        let elapsed = started.elapsed().as_nanos();
        if sample >= 3 {
            samples.push(elapsed);
        }
    }
    samples.sort_unstable();
    (samples[10], samples[19])
}

fn step_waiting_counts(world: &mut TrafficWorld) -> WaitingWorkCounts {
    WAITING_WORK_COUNTS.with(|counts| counts.set(WaitingWorkCounts::default()));
    world
        .step(TickInput::new(
            world.state.binding.config.fixed_delta_time_ms(),
        ))
        .expect("step");
    WAITING_WORK_COUNTS.with(core::cell::Cell::get)
}

fn exec_config(workers: u32) -> crate::ExecutionConfig {
    crate::ExecutionConfig::new(std::num::NonZeroU32::new(workers).unwrap())
}

fn install_execution(world: &mut TrafficWorld, workers: u32) {
    world.execution =
        crate::kernel::execution::WorldExecution::start_private(exec_config(workers), &world.state);
}

/// 公开输出等价：已提交快照与其确定性摘要逐字节一致，最新决策/事件一致。
/// 私有暂存容量与容器地址不在等价范围内（#705 §1）。
fn assert_public_outputs_match(left: &TrafficWorld, right: &TrafficWorld) {
    let left_snapshot = left.capture_snapshot().unwrap();
    let right_snapshot = right.capture_snapshot().unwrap();
    assert_eq!(left_snapshot, right_snapshot);
    assert_eq!(
        deterministic_state_digest(&left_snapshot).unwrap(),
        deterministic_state_digest(&right_snapshot).unwrap()
    );
    assert_eq!(
        left.latest_waiting_decisions(),
        right.latest_waiting_decisions()
    );
    assert_eq!(
        left.latest_transition_events(),
        right.latest_transition_events()
    );
    assert_eq!(
        left.latest_conflict_decisions(),
        right.latest_conflict_decisions()
    );
}

/// 逐 tick 公开对拍记录：digest、Waiting/Conflict 决策、统一事件、
/// 结局（含停车到达观察）。
fn motion_tick_record(world: &TrafficWorld, outcome: &crate::StepOutcome) -> String {
    let snapshot = world.capture_snapshot().unwrap();
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        crate::deterministic_state_digest(&snapshot).unwrap(),
        world.latest_waiting_decisions(),
        world.latest_conflict_decisions(),
        world.latest_transition_events(),
        (outcome.tick_index(), outcome.time_ms()),
        outcome.parking_arrivals(),
    )
}

/// 两辆车位的停车到达场景：A 在车位入口前 1 m（本拍首次到达、已预约），
/// B 在 12 m（active 序在后）。返回未步进的世界。
fn parking_arrival_world(workers: u32, world_id: u64) -> TrafficWorld {
    let (mut world, route, space, entry_progress) = parking_route_world(workers, world_id);
    let a = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                0,
                entry_progress - 1,
                10_000,
            )
            .with_open_entrance(),
        )
        .unwrap();
    world
        .reserve_parking(
            a,
            crate::ReserveParkingTarget::ExplicitSpace {
                space,
                entry_route_occurrence: 0,
            },
        )
        .unwrap();
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 12_000, 10_000)
                .with_open_entrance(),
        )
        .unwrap();
    world
}

const PARKING_ONLY: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/oracle-base.lfca"
);

/// 停车 fixture + 一条「入口边（含泊位）→出口边」路线；返回世界、路线、泊位
/// 序号与泊位入口在入口边上的进度。worker 数在安装时指定。
fn parking_route_world(
    workers: u32,
    world_id: u64,
) -> (
    TrafficWorld,
    RouteHandle,
    laneflow_static_contract::ParkingSpaceOrdinal,
    u32,
) {
    let input = check_canonical_network_input(PARKING_ONLY, FormatLimits::HARD).expect("checked");
    let revision = build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("revision");
    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 12,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: exec_config(workers),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://dispatch-confirm-parking",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .unwrap(),
        },
        world_id: crate::WorldId::new(world_id),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .unwrap();
    let space = laneflow_static_contract::ParkingSpaceOrdinal::from_raw(0);
    let (entry_edge, entry_progress) = world
        .traffic()
        .relations()
        .parking_space(space)
        .expect("parking space")
        .entry();
    let exit_edge = world
        .traffic()
        .successors(entry_edge)
        .and_then(|successors| successors.first())
        .copied()
        .expect("successor");
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry_edge, exit_edge]))
        .unwrap();
    (world, route, space, entry_progress)
}
