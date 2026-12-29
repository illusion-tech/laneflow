use std::sync::Arc;

use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, GateInterpretation, GateProhibition,
    IidmVehicleProfileInput, JunctionInput, JunctionReference, LaneEdgeInput, LaneEdgeReference,
    ManeuverGateInput, ManeuverPathInput, ManeuverPathReference, MovementInput, MovementReference,
    OwnerQualifiedReference, ParticipantClassInput, ParticipantClassReference, PolicyGateRuleInput,
    PolicyInputSource, PortableDiffBase, PortableEmissionProvenance, PortablePublicationCandidate,
    RegulationIdentity, RightOfWayPolicySetInput, SignalControlInput, SignalControllerInput,
    SignalGroupInput, SignalGroupReference, SignalGroupStateInput, SignalPhaseInput,
    SourceModuleHeader, SourceModuleHeaderInput, StopLineInput, StopLineReference,
    SyntheticModuleBuilder, VehicleProfileInput, derive_canonical_stable_id_v1,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_post_emission_bundle};
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, LaneEdgeOrdinal, SignalAspect, VehicleProfileOrdinal,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};

use super::placement::{can_slow_to_before, can_stop_before};
use crate::{
    CommittedNetworkSource, ExecutionConfig, PublishedLfcaReference, ReplaceError, RouteHandle,
    RouteRegisterInput, SpawnError, TrafficWorld, VehicleSpawnInput, VehicleStatus, WorldConfig,
    WorldConfigInput, WorldId, WorldInstallInput,
};

pub(crate) fn profile() -> IidmVehicleProfileInput {
    IidmVehicleProfileInput {
        length_meters: 4.5,
        desired_speed_meters_per_second: 15.0,
        min_gap_meters: 2.0,
        time_headway_seconds: 1.5,
        max_acceleration_meters_per_second_squared: 1.5,
        comfortable_deceleration_meters_per_second_squared: 2.0,
        emergency_deceleration_meters_per_second_squared: 4.0,
    }
}

pub(crate) fn revision(
    namespace: &str,
    configure: impl FnOnce(&mut SyntheticModuleBuilder),
) -> Arc<SharedNetworkRevision> {
    shared_revision(&candidate(namespace, PortableDiffBase::Genesis, configure))
}

/// 相对 `base` 的发布候选；跨修订切换用它取得语义差异。
pub(crate) fn candidate(
    namespace: &str,
    base: PortableDiffBase<'_>,
    configure: impl FnOnce(&mut SyntheticModuleBuilder),
) -> PortablePublicationCandidate {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let header = SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: namespace,
            source_document_key: "placement.document",
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [0x74; 32],
            frontend_options_digest: [0x2; 32],
            random_seed: Some(742),
            provenance: "repository:laneflow",
        },
        &limits,
    )
    .expect("header");
    let mut module = SyntheticModuleBuilder::new(header, &limits).expect("module");
    module
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road-user",
            extends: None,
        })
        .expect("class");
    configure(&mut module);
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_synthetic_module(module.finish().expect("module"))
        .expect("unit module");
    let output = Compiler::new()
        .compile(unit.build().expect("unit"))
        .expect("compile");
    let provenance =
        PortableEmissionProvenance::try_new("laneflow-placement-admission-v1").expect("provenance");
    emit_portable_candidate(&output, &provenance, FormatLimits::HARD, base).expect("candidate")
}

pub(crate) fn shared_revision(
    candidate: &PortablePublicationCandidate,
) -> Arc<SharedNetworkRevision> {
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

fn install(revision: Arc<SharedNetworkRevision>) -> TrafficWorld {
    install_dt(revision, 100)
}

pub(crate) fn install_dt(revision: Arc<SharedNetworkRevision>, delta_ms: u64) -> TrafficWorld {
    install_with(revision, delta_ms, 8)
}

pub(crate) fn install_with(
    revision: Arc<SharedNetworkRevision>,
    delta_ms: u64,
    vehicle_capacity: u32,
) -> TrafficWorld {
    install_with_profiles(revision, delta_ms, vehicle_capacity, profile(), &[])
}
fn install_extra(
    extra: &[VehicleProfileInput<'_>],
    revision: Arc<SharedNetworkRevision>,
) -> TrafficWorld {
    install_with_profiles(revision, 100, 8, profile(), extra)
}
fn placement_profiles(
    revision: &SharedNetworkRevision,
    iidm: IidmVehicleProfileInput,
    extra: &[VehicleProfileInput<'_>],
) -> laneflow_synth_generator::test_profiles::Profiles {
    let ns = [
        "runtime/placement-plain",
        "runtime/placement-recycle",
        "runtime/placement-incremental",
        "runtime/placement-wide",
        "city/vehicle-design",
        "city/vehicle-tail",
        "city/vehicle-turn",
        "runtime-fixture-policy",
        "runtime/held-ring",
        "runtime/handoff-entrants",
    ]
    .into_iter()
    .find(|ns| laneflow_synth_generator::test_profiles::has(revision, ns, "road-user"))
    .expect("placement class");
    let mut rows = vec![VehicleProfileInput {
        iidm,
        ..laneflow_synth_generator::test_profiles::car("car", "road-user")
    }];
    rows.extend_from_slice(extra);
    let mut keys = rows
        .iter()
        .map(|r| r.vehicle_profile_key)
        .collect::<Vec<_>>();
    keys.sort_by_key(|key| {
        laneflow_compiler::derive_canonical_stable_id_v1(EntityKind::VehicleProfile, ns, key)
            .unwrap()
    });
    for (row, key) in rows.iter_mut().zip(keys) {
        row.vehicle_profile_key = key;
    }
    laneflow_synth_generator::test_profiles::compile(ns, &rows)
}
pub(crate) fn install_with_profiles(
    revision: Arc<SharedNetworkRevision>,
    delta_ms: u64,
    vehicle_capacity: u32,
    iidm: IidmVehicleProfileInput,
    extra: &[VehicleProfileInput<'_>],
) -> TrafficWorld {
    let profiles = placement_profiles(&revision, iidm, extra);
    let origin = *revision.canonical_origin();
    TrafficWorld::install(WorldInstallInput {
        profiles,
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: delta_ms,
        })
        .expect("有效的交通配置"),
        execution: ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://placement-admission",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("source"),
        },
        world_id: WorldId::new(742),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .expect("install")
}

pub(crate) fn register_named(
    world: &mut TrafficWorld,
    namespace: &str,
    keys: &[&str],
) -> RouteHandle {
    let edges: Vec<_> = keys
        .iter()
        .map(|key| {
            let stable = derive_canonical_stable_id_v1(EntityKind::LaneEdge, namespace, key)
                .expect("edge id");
            world
                .revision()
                .identity()
                .ordinal(LaneEdgeId::from_untyped(stable))
                .expect(key)
        })
        .collect();
    world
        .register_route(RouteRegisterInput::new(edges))
        .expect("route")
}

fn register_edges(world: &mut TrafficWorld, edges: &[u32]) -> RouteHandle {
    world
        .register_route(RouteRegisterInput::new(
            edges
                .iter()
                .copied()
                .map(LaneEdgeOrdinal::from_raw)
                .collect::<Vec<_>>(),
        ))
        .expect("route")
}

pub(crate) fn spawn(
    world: &mut TrafficWorld,
    route: RouteHandle,
    edge: u32,
    progress_mm: u32,
    speed_mm_s: u32,
) -> Result<crate::VehicleHandle, SpawnError> {
    world.spawn_vehicle(
        VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            route,
            edge,
            progress_mm,
            speed_mm_s,
        )
        .with_open_entrance(),
    )
}

pub(crate) fn add_edge(
    module: &mut SyntheticModuleBuilder,
    key: &str,
    length_m: f64,
    limit_m_s: f64,
    next: Option<&str>,
) {
    let next_ref;
    let successors: &[LaneEdgeReference] = if let Some(next) = next {
        next_ref = LaneEdgeReference::local(next);
        std::slice::from_ref(&next_ref)
    } else {
        &[]
    };
    module
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: key,
            length_meters: length_m,
            speed_limit_meters_per_second: limit_m_s,
            successors,
        })
        .expect(key);
}

pub(crate) fn add_signal_corridor(module: &mut SyntheticModuleBuilder, aspect: SignalAspect) {
    add_edge(module, "entry", 10.0, 10.0, Some("middle"));
    add_edge(module, "middle", 8.0, 10.0, Some("exit"));
    add_edge(module, "exit", 12.0, 10.0, None);
    let states = [SignalGroupStateInput {
        signal_group: SignalGroupReference::local("group-entry"),
        aspect,
    }];
    let groups = [SignalGroupReference::local("group-entry")];
    module
        .add_junction(JunctionInput {
            junction_key: "junction-main",
        })
        .expect("junction")
        .add_movement(MovementInput {
            turn_direction: None,
            movement_key: "movement-through",
            junction: JunctionReference::local("junction-main"),
            directed_entry_approach_key: "approach-westbound",
            directed_exit_approach_key: "approach-eastbound",
        })
        .expect("movement")
        .add_maneuver_path(ManeuverPathInput {
            maneuver_path_key: "path-main",
            movement: MovementReference::local("movement-through"),
            entry_edge: LaneEdgeReference::local("entry"),
            internal_edges: &[LaneEdgeReference::local("middle")],
            exit_edge: LaneEdgeReference::local("exit"),
        })
        .expect("path")
        .add_stop_line(StopLineInput {
            stop_line_key: "stop-entry",
            lane_edge: LaneEdgeReference::local("entry"),
        })
        .expect("stop")
        .add_signal_group(SignalGroupInput {
            signal_group_key: "group-entry",
        })
        .expect("group")
        .add_maneuver_gate(ManeuverGateInput {
            maneuver_gate_key: "gate-entry",
            maneuver_path: ManeuverPathReference::local("path-main"),
            transition_index: 0,
            stop_line: StopLineReference::local("stop-entry"),
            signal_control: SignalControlInput::Group(SignalGroupReference::local("group-entry")),
        })
        .expect("gate")
        .add_signal_controller(SignalControllerInput {
            signal_controller_key: "controller-main",
            offset_ms: 0,
            signal_groups: &groups,
            phases: &[SignalPhaseInput {
                signal_phase_key: "phase-shown",
                duration_ms: 10_000,
                states: &states,
            }],
        })
        .expect("controller");
    crate::test_policy::add_gate_policy(
        module,
        "fixture-policy",
        &[("gate-entry", GateInterpretation::ProtectedGroup)],
    );
}

#[test]
fn stopping_distance_matches_the_shared_red_light_bound() {
    assert!(!can_stop_before(10_000, 4.0, 2_000));
    assert!(can_stop_before(3_000, 4.0, 2_000));
    assert!(can_stop_before(0, 4.0, 0));
    assert!(!can_slow_to_before(15_000, 5_000, 4.0, 1_000));
    assert!(can_slow_to_before(15_000, 5_000, 4.0, 50_000));
}

#[test]
fn short_approach_accepts_a_speed_that_rest_could_not_reach() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "approach", 13.0, 15.0, None);
    });
    let mut world = install(revision);
    let route = register_edges(&mut world, &[0]);
    spawn(&mut world, route, 0, 11_000, 10_000).expect("域内加速距离不够不是拒绝理由");
    assert_eq!(world.live_vehicles().len(), 1);
}

#[test]
fn red_gate_rejects_only_when_emergency_braking_cannot_stop() {
    let red = revision("runtime-fixture-policy", |module| {
        add_signal_corridor(module, SignalAspect::Red);
    });
    let mut world = install(Arc::clone(&red));
    let route = register_named(
        &mut world,
        "runtime-fixture-policy",
        &["entry", "middle", "exit"],
    );
    let cursor = world.command_cursor();
    assert_eq!(
        spawn(&mut world, route, 0, 8_000, 10_000).unwrap_err(),
        SpawnError::StopConstraintUnsatisfiable
    );
    assert_eq!(world.command_cursor(), cursor);
    assert!(world.live_vehicles().is_empty());
    spawn(&mut world, route, 0, 8_000, 3_000).expect("紧急制动停得住就接受");

    let mut green = install(revision("runtime-fixture-policy", |module| {
        add_signal_corridor(module, SignalAspect::Green);
    }));
    let route = register_named(
        &mut green,
        "runtime-fixture-policy",
        &["entry", "middle", "exit"],
    );
    spawn(&mut green, route, 0, 8_000, 10_000).expect("绿灯不因短进口拒绝");
}

fn add_later_closed_gate(module: &mut SyntheticModuleBuilder) {
    add_edge(module, "before", 30.0, 15.0, Some("approach"));
    add_edge(module, "approach", 1.0, 15.0, Some("exit"));
    add_edge(module, "exit", 20.0, 15.0, None);
    module
        .add_junction(JunctionInput {
            junction_key: "junction-later",
        })
        .expect("junction")
        .add_movement(MovementInput {
            turn_direction: None,
            movement_key: "movement-later",
            junction: JunctionReference::local("junction-later"),
            directed_entry_approach_key: "approach-westbound",
            directed_exit_approach_key: "approach-eastbound",
        })
        .expect("movement")
        .add_maneuver_path(ManeuverPathInput {
            maneuver_path_key: "path-later",
            movement: MovementReference::local("movement-later"),
            entry_edge: LaneEdgeReference::local("approach"),
            internal_edges: &[],
            exit_edge: LaneEdgeReference::local("exit"),
        })
        .expect("path")
        .add_stop_line(StopLineInput {
            stop_line_key: "stop-approach",
            lane_edge: LaneEdgeReference::local("approach"),
        })
        .expect("stop")
        .add_maneuver_gate(ManeuverGateInput {
            maneuver_gate_key: "gate-later",
            maneuver_path: ManeuverPathReference::local("path-later"),
            transition_index: 0,
            stop_line: StopLineReference::local("stop-approach"),
            signal_control: SignalControlInput::None,
        })
        .expect("gate");
    let span = module.policy_source_span();
    let source = PolicyInputSource {
        primary: &span,
        contributing: &[],
    };
    let rules = [PolicyGateRuleInput {
        rule_key: "gate-later",
        gate: OwnerQualifiedReference {
            target: laneflow_compiler::ManeuverGateReference::local("gate-later"),
            owner_keys: &[],
        },
        participant_classes: None,
        interpretation: GateInterpretation::Uncontrolled,
        prohibition: GateProhibition::Always,
        evidence_keys: &[],
        source,
        protected_phases: None,
        permissive_phases: None,
    }];
    module
        .add_right_of_way_policy_set(RightOfWayPolicySetInput {
            policy_set_key: "fixture-policy",
            regulation: RegulationIdentity {
                jurisdiction: "engineering",
                version: "fixture-1",
                source: Some("repository:runtime-fixture-1"),
            },
            evidence: &[],
            gap_profiles: &[],
            stream_rules: &[],
            gate_rules: &rules,
            source,
        })
        .expect("policy");
}

#[test]
fn later_closed_gate_admits_a_stoppable_spawn_and_rejects_the_unstoppable() {
    let revision = revision("runtime-fixture-policy", add_later_closed_gate);
    let mut world = install_dt(Arc::clone(&revision), 1_000);
    let route = register_named(
        &mut world,
        "runtime-fixture-policy",
        &["before", "approach", "exit"],
    );
    // 刹停距离 8 m 放不进 7.5 m 时仍拒绝。
    assert_eq!(
        spawn(&mut world, route, 0, 23_500, 8_000).unwrap_err(),
        SpawnError::StopConstraintUnsatisfiable,
        "紧急刹停距离放不下的拒绝门仍拒绝"
    );
    // #1272：8 m/s 距拒绝门 8.2 m，紧急刹停距离 8 m 放得下；首拍按停止目标
    // 减速（紧急域根 ≈4.1 m/s），不再一拍清零，准入成功。
    spawn(&mut world, route, 0, 22_800, 8_000).expect("够得到的拒绝门前紧急刹停距离仍放得下");
    let mut farther = install_dt(revision, 1_000);
    let route = register_named(
        &mut farther,
        "runtime-fixture-policy",
        &["before", "approach", "exit"],
    );
    spawn(&mut farther, route, 0, 10_000, 8_000).expect("21 米外的门这一拍够不着");
}

#[test]
fn downstream_lower_limit_rejects_a_speed_that_cannot_fall() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "fast", 50.0, 15.0, Some("slow"));
        add_edge(module, "slow", 20.0, 5.0, None);
    });
    let mut world = install(revision);
    let route = register_edges(&mut world, &[0, 1]);
    spawn(&mut world, route, 0, 4_500, 15_000).expect("50 米够从 15 m/s 降到 5 m/s");
    assert_eq!(
        spawn(&mut world, route, 0, 49_000, 15_000).unwrap_err(),
        SpawnError::DownstreamSpeedUnsatisfiable
    );
}

#[test]
fn a_looser_intermediate_limit_does_not_hide_a_later_drop() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "fast", 5.0, 10.0, Some("middle"));
        add_edge(module, "middle", 1.0, 8.0, Some("slow"));
        add_edge(module, "slow", 20.0, 3.0, None);
    });
    let mut world = install(revision);
    let route = register_named(
        &mut world,
        "runtime/placement-plain",
        &["fast", "middle", "slow"],
    );
    assert_eq!(
        spawn(&mut world, route, 0, 4_500, 7_000).unwrap_err(),
        SpawnError::DownstreamSpeedUnsatisfiable,
        "7 m/s 低于中间的 8 m/s，但仍须降到 1 米外的 3 m/s"
    );
}

/// 删除路线后同一世代里由另一条路线复用同一槽位，路线数和槽位表长度都不变；
/// 复核目标的「边 → 路线」索引必须换成新路线经过的边。
#[test]
fn recycled_route_slot_rebuilds_the_edge_route_index() {
    let revision = revision("runtime/placement-recycle", |module| {
        add_edge(module, "first", 40.0, 15.0, None);
        add_edge(module, "second", 40.0, 15.0, None);
    });
    let mut world = install(revision);
    let first = register_named(&mut world, "runtime/placement-recycle", &["first"]);
    let first_edge = world.route_edges(first).expect("first route")[0];
    let routes_through = |world: &mut TrafficWorld, edge: LaneEdgeOrdinal| -> Vec<u32> {
        assert!(world.state.ensure_edge_routes());
        let index = world
            .state
            .derived
            .spawn_contenders
            .recheck_index()
            .expect("index");
        let edge = edge.index();
        index.edge_routes[index.edge_offsets[edge] as usize..index.edge_offsets[edge + 1] as usize]
            .to_vec()
    };
    assert_eq!(routes_through(&mut world, first_edge), [first.index()]);
    let signature = (
        world.state.committed.live_route_count,
        world.state.committed.routes.len(),
    );
    world.remove_route(first).expect("remove");
    let second = register_named(&mut world, "runtime/placement-recycle", &["second"]);
    assert_eq!(second.index(), first.index(), "the freed slot is reused");
    assert_eq!(
        (
            world.state.committed.live_route_count,
            world.state.committed.routes.len(),
        ),
        signature,
        "the count signature alone cannot see the recycled slot"
    );
    let second_edge = world.route_edges(second).expect("second route")[0];
    assert!(routes_through(&mut world, first_edge).is_empty());
    assert_eq!(routes_through(&mut world, second_edge), [second.index()]);
}

#[test]
fn registering_and_spawning_without_contenders_skips_the_edge_route_index() {
    const ROUTES: u32 = 8;
    let revision = revision("runtime/placement-incremental", |module| {
        for index in 0..ROUTES {
            add_edge(module, &format!("lane-{index}"), 40.0, 15.0, None);
        }
    });
    let mut world = install_sized(revision, 16, 16);
    crate::kernel::placement::reset_edge_route_rebuilds();
    for index in 0..ROUTES {
        let key = format!("lane-{index}");
        let route = register_named(&mut world, "runtime/placement-incremental", &[&key]);
        spawn(&mut world, route, 0, 20_000, 0).expect("free lane");
        let index = world
            .state
            .derived
            .spawn_contenders
            .recheck_index()
            .expect("the contender list was rebuilt");
        assert!(index.linked && index.linked_count == 0);
    }
    assert_eq!(
        crate::kernel::placement::edge_route_rebuilds(),
        0,
        "no contender can be a body target, so no registration rebuilds the index"
    );
}

#[test]
fn edge_route_index_beyond_u32_offsets_falls_back_to_the_scan() {
    let revision = revision("runtime/placement-wide", |module| {
        add_edge(module, "first", 40.0, 15.0, Some("second"));
        add_edge(module, "second", 40.0, 15.0, None);
    });
    let mut world = install(revision);
    register_named(&mut world, "runtime/placement-wide", &["first", "second"]);
    crate::kernel::placement::set_edge_route_limit(2);
    assert!(world.state.ensure_edge_routes(), "two occurrences fit");
    register_named(&mut world, "runtime/placement-wide", &["second"]);
    let fits = world.state.ensure_edge_routes();
    crate::kernel::placement::set_edge_route_limit(u64::from(u32::MAX));
    assert!(!fits, "three occurrences exceed the injected offset width");
    let index = world
        .state
        .derived
        .spawn_contenders
        .recheck_index()
        .expect("index");
    assert_eq!(index.edges_built_for, None);
}

#[test]
fn warm_boundary_queries_do_not_rescan_when_unrelated_edges_grow() {
    fn visits_after_warmup(extra_edges: u32) -> (u64, u64) {
        let revision = revision("runtime/placement-plain", |module| {
            add_edge(module, "gate", 40.0, 15.0, None);
            for index in 0..extra_edges {
                add_edge(module, &format!("other-{index}"), 10.0, 15.0, None);
            }
        });
        let mut world = install(revision);
        let route = register_named(&mut world, "runtime/placement-plain", &["gate"]);
        let entering =
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 2_000, 0)
                .with_open_entrance();
        crate::kernel::occupancy::reset_maneuver_upstream_edge_visits();
        world
            .spawn_vehicle(entering)
            .expect("bound entrance on a predecessor-less edge");
        let cold = crate::kernel::occupancy::maneuver_upstream_edge_visits();
        crate::kernel::occupancy::reset_maneuver_upstream_edge_visits();
        assert_eq!(
            world.spawn_vehicle(entering),
            Err(SpawnError::Overlap),
            "the same entrance is queried again"
        );
        (
            cold,
            crate::kernel::occupancy::maneuver_upstream_edge_visits(),
        )
    }

    let (small_cold, small_warm) = visits_after_warmup(0);
    let (large_cold, large_warm) = visits_after_warmup(24);
    assert!(
        large_cold > small_cold,
        "the cold build must see the extra edges, small={small_cold} large={large_cold}"
    );
    assert_eq!(small_warm, 0);
    assert_eq!(large_warm, small_warm);
}

#[test]
fn leader_and_follower_use_emergency_braking_not_comfort_gap() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut world = install(Arc::clone(&revision));
    let route = register_edges(&mut world, &[0]);
    let stopped = spawn(&mut world, route, 0, 20_000, 0).expect("静止车");
    spawn(&mut world, route, 0, 25_000, 0).expect("不重叠但小于期望间距仍然接受");
    assert!(world.vehicle(stopped).is_some());

    let mut moving = install(Arc::clone(&revision));
    let route = register_edges(&mut moving, &[0]);
    let leader = spawn(&mut moving, route, 0, 16_500, 0).expect("静止前车");
    assert_eq!(
        spawn(&mut moving, route, 0, 10_000, 10_000).unwrap_err(),
        SpawnError::UnsafeLeader { leader }
    );
    let mut declared = install(Arc::clone(&revision));
    let route = register_edges(&mut declared, &[0]);
    let leader = spawn(&mut declared, route, 0, 16_500, 0).expect("静止前车");
    let fast = VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000, 10_000)
        .with_open_entrance()
        .with_departure(crate::VehicleDepartureState::new(0, 10_000, 10_000));
    assert_eq!(
        declared.spawn_vehicle(fast).unwrap_err(),
        SpawnError::UnsafeLeader { leader }
    );

    let mut ahead = install(revision);
    let route = register_edges(&mut ahead, &[0]);
    let follower = spawn(&mut ahead, route, 0, 20_000, 20_000).expect("移动后车");
    let before = ahead.command_cursor();
    assert_eq!(
        spawn(&mut ahead, route, 0, 26_500, 0).unwrap_err(),
        SpawnError::UnsafeFollower { follower }
    );
    assert_eq!(ahead.command_cursor(), before);
    assert_eq!(ahead.live_vehicles(), &[follower]);
}

#[test]
fn restore_keeps_a_state_fresh_spawn_rejects() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut fresh = install(Arc::clone(&revision));
    let route = register_edges(&mut fresh, &[0]);
    let follower = spawn(&mut fresh, route, 0, 20_000, 20_000).expect("移动后车");
    let blocked = VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 26_500, 0)
        .with_open_entrance();
    assert_eq!(
        fresh.spawn_vehicle(blocked).unwrap_err(),
        SpawnError::UnsafeFollower { follower }
    );

    let mut restored = install(revision);
    let route = register_edges(&mut restored, &[0]);
    spawn(&mut restored, route, 0, 20_000, 20_000).expect("移动后车");
    let blocked = VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 26_500, 0)
        .with_open_entrance();
    restored
        .state
        .restore_unparked_vehicle(
            blocked,
            0,
            VehicleStatus::Active,
            None,
            None,
            Default::default(),
        )
        .expect("恢复不套用新鲜出生的运动安全");
    assert_eq!(restored.live_vehicles().len(), 2);
}

#[test]
fn occupancy_insert_matches_live_order_when_a_completed_vehicle_remains() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut world = install(revision);
    let route = register_edges(&mut world, &[0]);
    let completed = spawn(&mut world, route, 0, 10_000, 0).expect("先放进去的车");
    let index = usize::try_from(completed.index()).expect("index");
    world
        .state
        .committed
        .vehicles
        .slot_mut(index)
        .state
        .as_mut()
        .expect("vehicle")
        .status = VehicleStatus::Completed;
    world.state.rebuild_active_order();
    world.state.derived.spawn_overlap.mark_stale();
    world
        .state
        .rebuild_occupancy_index()
        .expect("完成车退出占用");
    let moving = spawn(&mut world, route, 0, 80_000, 0).expect("后面的车");
    let before = crate::kernel::occupancy::occupancy_fingerprint(&world.state.derived.occupancy);
    assert!(
        before
            .iter()
            .any(|row| row.0 == moving.index() && row.4 == 1),
        "完成车占着 live 序号，后车的占用序号是 1，实际 {before:?}"
    );
    world
        .state
        .rebuild_occupancy_index()
        .expect("按 live 顺序重建");
    assert_eq!(
        crate::kernel::occupancy::occupancy_fingerprint(&world.state.derived.occupancy),
        before
    );
}

#[test]
fn replace_uses_the_same_follower_admission() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut world = install(revision);
    let route = register_edges(&mut world, &[0]);
    let follower = spawn(&mut world, route, 0, 20_000, 20_000).expect("移动后车");
    let parked_aside = spawn(&mut world, route, 0, 100_000, 0).expect("待替换的车");
    let index = usize::try_from(parked_aside.index()).expect("index");
    world
        .state
        .committed
        .vehicles
        .slot_mut(index)
        .state
        .as_mut()
        .expect("vehicle")
        .status = VehicleStatus::Completed;
    world.state.rebuild_active_order();
    world.state.derived.spawn_overlap.mark_stale();
    world
        .state
        .rebuild_occupancy_index()
        .expect("完成后的车退出占用索引");
    let blocked = VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 26_500, 0)
        .with_open_entrance();
    assert_eq!(
        world
            .replace_completed_vehicle(parked_aside, blocked)
            .unwrap_err(),
        ReplaceError::UnsafeFollower { follower }
    );
    assert_eq!(world.live_vehicles().len(), 2);
    assert_eq!(
        world.vehicle(follower).map(|state| state.status()),
        Some(VehicleStatus::Active)
    );
}

fn install_sized(revision: Arc<SharedNetworkRevision>, vehicles: u32, routes: u32) -> TrafficWorld {
    let profiles = placement_profiles(&revision, profile(), &[]);
    let origin = *revision.canonical_origin();
    TrafficWorld::install(WorldInstallInput {
        profiles,
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: vehicles,
            route_capacity: routes,
            route_edge_occurrence_capacity: 4_096,
            route_conflict_occurrence_capacity: 256,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://placement-admission",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("source"),
        },
        world_id: WorldId::new(742),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .expect("install")
}

fn same_speed_gap(leader_progress: u32, follower_progress: u32) -> i64 {
    i64::from(leader_progress) - 4_500 - i64::from(follower_progress)
}

#[test]
fn same_speed_at_min_gap_is_not_accepted_then_hard_stopped() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    for (leader_at, follower_at) in [(16_500, 10_000), (16_400, 10_000)] {
        assert!(
            same_speed_gap(leader_at, follower_at) <= 2_000,
            "fixture gap must be at or under min_gap"
        );
        let mut behind = install(Arc::clone(&revision));
        let route = register_edges(&mut behind, &[0]);
        let leader = spawn(&mut behind, route, 0, leader_at, 10_000).expect("前车");
        assert_eq!(
            spawn(&mut behind, route, 0, follower_at, 10_000).unwrap_err(),
            SpawnError::UnsafeLeader { leader }
        );

        let mut ahead = install(Arc::clone(&revision));
        let route = register_edges(&mut ahead, &[0]);
        let follower = spawn(&mut ahead, route, 0, follower_at, 10_000).expect("后车");
        assert_eq!(
            spawn(&mut ahead, route, 0, leader_at, 10_000).unwrap_err(),
            SpawnError::UnsafeFollower { follower }
        );
    }
}

#[test]
fn accepted_same_speed_gap_survives_one_tick_without_a_hard_stop() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut behind = install(Arc::clone(&revision));
    let route = register_edges(&mut behind, &[0]);
    spawn(&mut behind, route, 0, 26_500, 10_000).expect("前车");
    let follower = spawn(&mut behind, route, 0, 10_000, 10_000).expect("净距足够的后车");
    behind.step(crate::TickInput::new(100)).expect("step");
    let moved = behind.vehicle(follower).expect("follower");
    assert!(
        moved.speed_mm_s() >= 9_600,
        "第一拍速度 {} 不能被硬投影打到紧急制动以下",
        moved.speed_mm_s()
    );
    let travel = moved.progress_mm() - 10_000;
    assert!(
        (900..1_500).contains(&travel),
        "第一拍位移 {travel} mm 应接近巡航，而不是被硬房间截成 0"
    );

    let mut ahead = install(revision);
    let route = register_edges(&mut ahead, &[0]);
    let follower = spawn(&mut ahead, route, 0, 10_000, 10_000).expect("后车");
    spawn(&mut ahead, route, 0, 26_500, 10_000).expect("前方新车");
    ahead.step(crate::TickInput::new(100)).expect("step");
    let moved = ahead.vehicle(follower).expect("follower");
    assert!(moved.speed_mm_s() >= 9_600, "speed {}", moved.speed_mm_s());
    let travel = moved.progress_mm() - 10_000;
    assert!((900..1_500).contains(&travel), "后车第一拍位移 {travel} mm");
}

#[test]
fn leader_emergency_does_not_donate_solver_room() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut world = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "soft",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                emergency_deceleration_meters_per_second_squared: 2.5,
                ..profile()
            },
        }],
        Arc::clone(&revision),
    );
    let soft = world
        .profiles()
        .get(VehicleProfileOrdinal::from_raw(1))
        .expect("soft profile ordinal");
    assert!((soft.emergency_decel() - 2.5).abs() < 0.01);
    let route = register_edges(&mut world, &[0]);
    let leader = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(1), route, 0, 16_500, 10_000)
                .with_open_entrance(),
        )
        .expect("制动很弱的前车");
    assert_eq!(
        spawn(&mut world, route, 0, 10_000, 10_000).unwrap_err(),
        SpawnError::UnsafeLeader { leader },
        "前车几乎停不住，也不能因此给后车腾出求解器并不传播的空间"
    );

    let mut ahead = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "soft",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                emergency_deceleration_meters_per_second_squared: 2.5,
                ..profile()
            },
        }],
        revision,
    );
    let route = register_edges(&mut ahead, &[0]);
    let follower = spawn(&mut ahead, route, 0, 10_000, 10_000).expect("后车");
    assert_eq!(
        ahead
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(1),
                    route,
                    0,
                    16_500,
                    10_000,
                )
                .with_open_entrance()
            )
            .unwrap_err(),
        SpawnError::UnsafeFollower { follower }
    );
}

#[test]
fn follower_emergency_uses_its_own_brakes() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 200.0, 25.0, None);
    });
    let mut firm_world = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "firm",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                emergency_deceleration_meters_per_second_squared: 12.0,
                ..profile()
            },
        }],
        Arc::clone(&revision),
    );
    let route = register_edges(&mut firm_world, &[0]);
    spawn(&mut firm_world, route, 0, 16_545, 1_000).expect("前车");
    firm_world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(1), route, 0, 10_000, 1_000)
                .with_open_entrance(),
        )
        .expect("更强的紧急制动放得进这 45 mm 空隙");

    let mut soft_world = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "firm",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                emergency_deceleration_meters_per_second_squared: 12.0,
                ..profile()
            },
        }],
        revision,
    );
    let route = register_edges(&mut soft_world, &[0]);
    let leader = spawn(&mut soft_world, route, 0, 16_545, 1_000).expect("前车");
    assert_eq!(
        spawn(&mut soft_world, route, 0, 10_000, 1_000).unwrap_err(),
        SpawnError::UnsafeLeader { leader },
        "同一空隙用后车自己的 4 m/s²，本拍硬截断超出它的紧急制动"
    );
}

#[test]
fn follower_on_previous_edge_uses_its_own_gap() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "entry", 20.0, 25.0, Some("exit"));
        add_edge(module, "exit", 20.0, 25.0, None);
    });
    let mut world = install(revision);
    let route = register_named(&mut world, "runtime/placement-plain", &["entry", "exit"]);
    let follower = spawn(&mut world, route, 0, 15_000, 10_000).expect("上一边的后车");
    assert_eq!(
        spawn(&mut world, route, 1, 1_500, 10_000).unwrap_err(),
        SpawnError::UnsafeFollower { follower }
    );
}

#[test]
fn repeated_edge_keeps_the_farther_rear_window() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "a", 2.5, 15.0, Some("b"));
        add_edge(module, "b", 2.5, 15.0, Some("a"));
    });
    let mut world = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(
                laneflow_compiler::RigidTwoAxleGeometryInput {
                    wheelbase_m: 0.06,
                    track_width_m: 0.04,
                    reference_height_m: 0.02,
                    rear_overhang_m: 0.015,
                    width_m: 0.05,
                    bottom_height_m: -0.01,
                    top_height_m: 0.027,
                    max_steering_angle_rad: 0.6,
                    max_steering_rate_rad_s: 0.7,
                },
            ),
            vehicle_profile_key: "short",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                length_meters: 0.3,
                ..profile()
            },
        }],
        Arc::clone(&revision),
    );
    let route = register_named(&mut world, "runtime/placement-plain", &["a", "b", "a"]);
    let follower = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(1), route, 0, 900, 10_000)
                .with_open_entrance(),
        )
        .expect("靠后那段车尾后面的短车");
    assert_eq!(
        spawn(&mut world, route, 2, 500, 0).unwrap_err(),
        SpawnError::UnsafeFollower { follower },
        "环线上同一条边的两段车身都要留下，不能只留更靠近起点的那段"
    );
}

#[test]
fn cyclic_revisit_still_sees_the_follower_on_the_earlier_pass() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "a", 12.0, 15.0, Some("b"));
        add_edge(module, "b", 2.0, 15.0, Some("a"));
    });
    let mut world = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(
                laneflow_compiler::RigidTwoAxleGeometryInput {
                    wheelbase_m: 0.06,
                    track_width_m: 0.04,
                    reference_height_m: 0.02,
                    rear_overhang_m: 0.015,
                    width_m: 0.05,
                    bottom_height_m: -0.01,
                    top_height_m: 0.027,
                    max_steering_angle_rad: 0.6,
                    max_steering_rate_rad_s: 0.7,
                },
            ),
            vehicle_profile_key: "short",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                length_meters: 0.3,
                ..profile()
            },
        }],
        Arc::clone(&revision),
    );
    let route = register_named(&mut world, "runtime/placement-plain", &["a", "b", "a"]);
    let follower = spawn(&mut world, route, 0, 11_500, 10_000).expect("第一圈靠近边末的后车");
    assert_eq!(
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(1), route, 2, 500, 0,)
                    .with_open_entrance()
            )
            .unwrap_err(),
        SpawnError::UnsafeFollower { follower },
        "绕回同一条物理边时，边末的后车仍在制动距离里"
    );
}

#[test]
fn follower_behind_a_spanning_rear_is_not_hidden_by_the_front_edge() {
    let revision = revision("runtime/placement-plain", |module| {
        let long = laneflow_compiler::road_editing::vehicle_road_design(
            30.0,
            laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
        )
        .unwrap()
        .default_vehicle;
        let next = [LaneEdgeReference::local("exit")];
        for (key, length, successors) in [("entry", 100.0, &next[..]), ("exit", 50.0, &[][..])] {
            module
                .add_lane_edge_with_design(
                    LaneEdgeInput {
                        lane_edge_key: key,
                        length_meters: length,
                        speed_limit_meters_per_second: 10.0,
                        successors,
                    },
                    Some(long),
                )
                .unwrap();
        }
    });
    let mut world = install_extra(
        &[VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "long",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                length_meters: 30.0,
                ..profile()
            },
        }],
        revision,
    );
    let route = register_named(&mut world, "runtime/placement-plain", &["entry", "exit"]);
    let follower = spawn(&mut world, route, 0, 69_000, 10_000).expect("后杠后的近车");
    assert_eq!(
        world
            .spawn_vehicle(VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(1),
                route,
                1,
                1_000,
                10_000,
            ).with_open_entrance())
            .unwrap_err(),
        SpawnError::UnsafeFollower { follower },
        "30 m 车身跨进下一条边时，后杠仍在上一条边中部，紧跟的后车必须被看见"
    );
}

#[test]
fn maneuver_transition_reaches_the_upstream_follower_search() {
    let revision = revision("runtime-fixture-policy", |module| {
        add_signal_corridor(module, SignalAspect::Green);
    });
    let mut world = install(Arc::clone(&revision));
    let route = register_named(
        &mut world,
        "runtime-fixture-policy",
        &["entry", "middle", "exit"],
    );
    let (entry, middle) = {
        let edges = world.route_edges(route).expect("corridor edges");
        (edges[0], edges[1])
    };
    {
        let revision = world.revision();
        let traffic = revision.traffic();
        world
            .state
            .workspace
            .occupancy_scratch
            .ensure_maneuver_upstream(traffic)
            .expect("maneuver reverse");
        let upstream = world
            .state
            .workspace
            .occupancy_scratch
            .maneuver_upstream(middle);
        assert!(
            upstream.contains(&entry.raw()),
            "机动 transition 的反向表必须含入口边，路口内部边没有车道后继时只靠这张表"
        );
    }
    let follower = spawn(&mut world, route, 0, 5_000, 10_000).expect("入口上的后车");
    assert_eq!(
        spawn(&mut world, route, 1, 1_500, 8_000).unwrap_err(),
        SpawnError::UnsafeFollower { follower }
    );
}

#[test]
fn shorter_upstream_path_is_not_hidden_by_an_earlier_long_path() {
    let revision = revision("runtime/placement-plain", |module| {
        let long_and_join = [
            LaneEdgeReference::local("long"),
            LaneEdgeReference::local("join"),
        ];
        let join_only = [LaneEdgeReference::local("join")];
        module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "stem",
                length_meters: 100.0,
                speed_limit_meters_per_second: 10.0,
                successors: &long_and_join,
            })
            .expect("stem")
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "long",
                length_meters: 16.0,
                speed_limit_meters_per_second: 10.0,
                successors: &join_only,
            })
            .expect("long")
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "join",
                length_meters: 20.0,
                speed_limit_meters_per_second: 10.0,
                successors: &[],
            })
            .expect("join");
    });
    let mut world = install(revision);
    let follower_route = register_named(&mut world, "runtime/placement-plain", &["stem", "join"]);
    let follower = spawn(&mut world, follower_route, 0, 99_000, 10_000).expect("短路近处的后车");
    let join = register_named(&mut world, "runtime/placement-plain", &["join"]);
    assert_eq!(
        spawn(&mut world, join, 0, 5_000, 10_000).unwrap_err(),
        SpawnError::UnsafeFollower { follower },
        "绕 16 m 的长路先走到时，不能挡住 1.5 m 外的直接后车"
    );
}

#[test]
fn near_red_light_admits_a_stoppable_spawn_and_rejects_the_unstoppable() {
    let revision = revision("runtime-fixture-policy", |module| {
        add_signal_corridor(module, SignalAspect::Red);
    });
    let mut world = install(Arc::clone(&revision));
    let route = register_named(
        &mut world,
        "runtime-fixture-policy",
        &["entry", "middle", "exit"],
    );
    // #1272：0.5 m/s 距停止线 32 mm，紧急刹停距离 31.25 mm 放得下；首拍按
    // 停止目标减速（紧急域根 ≈0.1 m/s），不再被红灯打成急停，准入成功。
    spawn(&mut world, route, 0, 9_968, 500).expect("停止线前紧急刹停距离放得下");

    // 刹停距离 31.25 mm 放不进 30 mm 时仍拒绝。
    let mut closer = install(Arc::clone(&revision));
    let closer_route = register_named(
        &mut closer,
        "runtime-fixture-policy",
        &["entry", "middle", "exit"],
    );
    let cursor = closer.command_cursor();
    assert_eq!(
        spawn(&mut closer, closer_route, 0, 9_970, 500).unwrap_err(),
        SpawnError::StopConstraintUnsatisfiable,
        "连续刹停距离放不下的红灯仍拒绝"
    );
    assert_eq!(closer.command_cursor(), cursor);
    assert!(closer.live_vehicles().is_empty());

    // 替换路径的不可停拒绝用独立世界（避免与成功案例的车身重叠）。
    let mut replacing = install(Arc::clone(&revision));
    let route = register_named(
        &mut replacing,
        "runtime-fixture-policy",
        &["entry", "middle", "exit"],
    );
    let parked = spawn(&mut replacing, route, 0, 4_500, 0).expect("待替换的车");
    let index = usize::try_from(parked.index()).expect("index");
    replacing
        .state
        .committed
        .vehicles
        .slot_mut(index)
        .state
        .as_mut()
        .expect("vehicle")
        .status = VehicleStatus::Completed;
    replacing.state.rebuild_active_order();
    replacing.state.derived.spawn_overlap.mark_stale();
    replacing
        .state
        .rebuild_occupancy_index()
        .expect("完成后的车退出占用索引");
    assert_eq!(
        replacing
            .replace_completed_vehicle(
                parked,
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 9_970, 500)
                    .with_open_entrance(),
            )
            .unwrap_err(),
        ReplaceError::StopConstraintUnsatisfiable
    );
}

#[test]
fn first_tick_route_end_clamp_beyond_emergency_braking_is_rejected() {
    let revision = revision("runtime/placement-plain", |module| {
        add_edge(module, "road", 20.0, 15.0, None);
    });
    let mut world = install(revision);
    let route = register_edges(&mut world, &[0]);
    assert_eq!(
        spawn(&mut world, route, 0, 19_600, 10_000).unwrap_err(),
        SpawnError::StopConstraintUnsatisfiable,
        "路终只剩 400 mm 时，第一拍会被截成超出紧急制动的急停"
    );
}

#[test]
fn diverge_follower_on_the_other_branch_is_not_a_direct_follower() {
    let revision = revision("runtime/placement-plain", |module| {
        module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "stem",
                length_meters: 30.0,
                speed_limit_meters_per_second: 25.0,
                successors: &[
                    LaneEdgeReference::local("left"),
                    LaneEdgeReference::local("right"),
                ],
            })
            .expect("stem");
        add_edge(module, "left", 20.0, 25.0, None);
        add_edge(module, "right", 20.0, 25.0, None);
    });
    let mut world = install(revision);
    let right = register_named(&mut world, "runtime/placement-plain", &["stem", "right"]);
    let left = register_named(&mut world, "runtime/placement-plain", &["stem", "left"]);
    spawn(&mut world, right, 0, 10_000, 10_000).expect("走右支的后车");
    spawn(&mut world, left, 1, 5_000, 10_000).expect("左支上的车不是它的直接前车");
}

#[test]
fn unrelated_roads_do_not_rebuild_or_scan_every_vehicle() {
    const ROADS: u32 = 24;
    let revision = revision("runtime/placement-plain", |module| {
        for index in 0..ROADS {
            add_edge(module, &format!("road-{index}"), 50.0, 25.0, None);
        }
    });
    let mut world = install_sized(revision, ROADS + 4, ROADS + 4);
    let mut keys = Vec::new();
    for index in 0..ROADS {
        keys.push(format!("road-{index}"));
    }
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    crate::kernel::occupancy::reset_occupancy_rebuild_events();
    crate::kernel::placement::reset_follower_candidates();
    let started = std::time::Instant::now();
    for index in 0..ROADS {
        let route = register_named(
            &mut world,
            "runtime/placement-plain",
            &[key_refs[index as usize]],
        );
        spawn(&mut world, route, 0, 10_000, 0).expect("disjoint spawn");
    }
    let elapsed = started.elapsed();
    assert_eq!(
        crate::kernel::occupancy::occupancy_rebuild_events(),
        1,
        "连续成功摆放不能逐车全量重建占用索引"
    );
    assert_eq!(
        crate::kernel::placement::follower_candidates(),
        0,
        "互不连接的道路不能把其他路上的车算进后车候选"
    );
    assert!(
        elapsed.as_millis() < 2_000,
        "24 条互不相关道路的摆放耗时 {} ms",
        elapsed.as_millis()
    );
    let patched = world.state.derived.occupancy.record_keys();
    world.state.rebuild_occupancy_index().expect("对照重建");
    assert_eq!(
        patched,
        world.state.derived.occupancy.record_keys(),
        "增量索引必须和全量重建一致"
    );
}

fn design_road(width: u32) -> laneflow_static_contract::DesignVehicle {
    laneflow_static_contract::DesignVehicle {
        width_mm: width,
        ..laneflow_static_contract::NetworkVehicleDesign::PASSENGER.default_vehicle
    }
}

#[test]
fn binding_reports_the_first_narrow_occurrence_and_allows_exact_equality() {
    for width in [1900, 1899] {
        let ns = "city/vehicle-design";
        let revision = revision(ns, |module| {
            add_edge(module, "wide", 20., 10., Some("road"));
            module
                .add_lane_edge_with_design(
                    LaneEdgeInput {
                        lane_edge_key: "road",
                        length_meters: 20.,
                        speed_limit_meters_per_second: 10.,
                        successors: &[],
                    },
                    Some(design_road(width)),
                )
                .unwrap();
        });
        let mut world = install(revision);
        let route = register_named(&mut world, ns, &["wide", "road"]);
        let result = spawn(&mut world, route, 0, 5000, 0);
        if width == 1900 {
            result.expect("equality is permitted");
            continue;
        }
        let Err(SpawnError::VehicleDesign(crate::VehicleDesignError::Outside {
            target: crate::VehicleDesignTarget::Edge { index: 1, edge },
            violation,
        })) = result
        else {
            panic!("unexpected admission {result:?}")
        };
        assert_eq!(
            *edge.as_untyped(),
            derive_canonical_stable_id_v1(EntityKind::LaneEdge, ns, "road").unwrap()
        );
        assert_eq!(
            violation,
            crate::DimensionError {
                field: crate::DimensionField::Width,
                limit: crate::DimensionLimit::Maximum,
                actual_mm: 1900,
                bound_mm: 1899
            }
        );
        assert_eq!(spawn(&mut world, route, 0, 5000, 0), result);
    }
}

#[test]
fn rear_on_previous_edge_is_checked_until_the_exact_clearance_point() {
    let ns = "city/vehicle-tail";
    let revision = revision(ns, |module| {
        module
            .add_lane_edge_with_design(
                LaneEdgeInput {
                    lane_edge_key: "narrow",
                    length_meters: 20.,
                    speed_limit_meters_per_second: 10.,
                    successors: &[LaneEdgeReference::local("road")],
                },
                Some(design_road(1899)),
            )
            .unwrap();
        add_edge(module, "road", 20., 10., None);
    });
    let mut world = install(revision);
    let route = register_named(&mut world, ns, &["narrow", "road"]);
    assert!(matches!(
        spawn(&mut world, route, 1, 4499, 0),
        Err(SpawnError::VehicleDesign(
            crate::VehicleDesignError::Outside {
                target: crate::VehicleDesignTarget::Edge { index: 0, .. },
                ..
            }
        ))
    ));
    spawn(&mut world, route, 1, 4500, 0).expect("tail is exactly at the next edge");
}

#[test]
fn direct_turn_is_checked_until_its_rear_exits_even_without_an_internal_edge() {
    use laneflow_static_network::vehicle_fit::{Target, VehicleFitReport};

    let ns = "city/vehicle-turn";
    let revision = revision(ns, |module| {
        add_edge(module, "entry", 20., 10., Some("exit"));
        add_edge(module, "exit", 20., 10., None);
        module
            .add_junction(JunctionInput {
                junction_key: "junction",
            })
            .unwrap()
            .add_movement(MovementInput {
                turn_direction: None,
                movement_key: "cross",
                junction: JunctionReference::local("junction"),
                directed_entry_approach_key: "west",
                directed_exit_approach_key: "east",
            })
            .unwrap()
            .add_maneuver_path_with_design(
                ManeuverPathInput {
                    maneuver_path_key: "turn",
                    movement: MovementReference::local("cross"),
                    entry_edge: LaneEdgeReference::local("entry"),
                    internal_edges: &[],
                    exit_edge: LaneEdgeReference::local("exit"),
                },
                Some(design_road(1899)),
            )
            .unwrap();
    });
    let mut world = install(Arc::clone(&revision));
    let report = VehicleFitReport::new(world.profiles().profile_set(), &revision);
    let failures: Vec<_> = report
        .rows()
        .filter(|row| row.violations().next().is_some())
        .collect();
    let [turn] = failures.as_slice() else {
        panic!("expected a single failing target");
    };
    let Target::ManeuverPath {
        path: expected,
        edges_fit: true,
    } = turn.target
    else {
        panic!("only the turn should exceed the width limit");
    };
    let first = turn.violations().next().unwrap();
    let route = register_named(&mut world, ns, &["entry", "exit"]);
    for (index, progress) in [(0, 5000), (0, 20000), (1, 0), (1, 4499)] {
        assert!(matches!(
            spawn(&mut world, route, index, progress, 0),
            Err(SpawnError::VehicleDesign(
                crate::VehicleDesignError::Outside {
                    target: crate::VehicleDesignTarget::Path {
                        entry: 0,
                        exit: 1,
                        path,
                    },
                    violation,
                }
            )) if path == expected && violation == first
        ));
    }
    spawn(&mut world, route, 1, 4500, 0).expect("no outstanding conflict");
}
