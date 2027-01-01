//! 宿主端只用公开入口。两路口之间的横移走廊由独立文档提供。
mod support;
use bevy_app::App;
use bevy_time::{TimePlugin, TimeUpdateStrategy};
use laneflow_bevy::{
    LaneFlowCommittedPoseBatch, LaneFlowPlugin, LaneFlowSession, LaneFlowSessionConfig,
    LaneFlowTargetSpatial,
};
use laneflow_compiler::{
    CompileProfile, IidmVehicleProfileInput, ParticipantClassReference, VehicleProfileInput,
    derive_canonical_stable_id_v1,
    road_editing::borrowed_turn::{
        self as turn, Access, Connection, Heading, Junction, Movement, Rectangle, Road, Shape,
        Trial,
    },
};
use laneflow_format::{
    FormatLimits,
    borrowed_geometry::{Identity, MAX_BYTES},
};
use laneflow_runtime::{
    self as runtime, CommittedNetworkSource, CutoverPreflightLimits, CutoverTransactionLimits,
    PublishedLfcaReference, RoadEditingState, RoadEditingStateModule, RouteHandoffOccurrence,
    RouteHandoffRequest, RouteRegisterInput, TrafficWorld, VehicleSpawnInput, WorldConfig,
    WorldConfigInput, WorldId, WorldInstallInput, WorldPolicySelection,
};
use laneflow_spatial::{FramePlacementToken, SpatialSession};
use laneflow_static_contract::{
    EntityKind, NetworkVehicleDesign, RightOfWayPolicySetId, SEMANTIC_DIFF_FORMAT_VERSION,
    VehicleMinimums, VehicleProfileOrdinal,
};
use laneflow_static_network::{
    AttestationOutcome, AttestationVerdict, BoundaryOwner, SharedNetworkBuildLimits,
    SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    borrowed_network::{self, BorrowedNetwork, GeometryInput, RecompiledNetwork},
    vehicle::{GeometryWorkLimits, HandoffSourceModule},
};
use std::{num::NonZeroU32, sync::Arc, time::Duration};

const KEY: &str = "city://crossing";
const LIMIT: CutoverPreflightLimits = CutoverPreflightLimits::new(1 << 20);
const MODULE: &str = "borrowed-junction";

fn road(corridor: u32, boundary_mm: [i32; 2], heading: Heading) -> Road {
    Road {
        corridor,
        junction: 1,
        boundary_mm,
        heading,
        outside_mm: 36_000,
        internal_mm: 2_000,
        speed_mm_s: 5_000,
        reserve_mm: 1_000,
        fixed: false,
    }
}

fn junction() -> Junction {
    use Heading::*;
    let design = NetworkVehicleDesign {
        minimums: VehicleMinimums {
            front_mm: 3_000,
            rear_mm: 500,
        },
        ..NetworkVehicleDesign::PASSENGER
    };
    let straight = Movement {
        entry: 2,
        exit: 3,
        shape: Shape::Straight,
        vehicle: design.default_vehicle,
        speed_mm_s: 5_000,
    };
    Junction {
        id: 1,
        design,
        connections: vec![],
        roads: vec![
            road(1, [0, -30_000], North),
            road(2, [-30_000, 0], West),
            road(1, [-10_000, -30_000], North),
            road(3, [-10_000, 30_000], North),
        ],
        paths: vec![
            Movement {
                entry: 0,
                exit: 1,
                shape: Shape::Right {
                    radius_mm: 12_000,
                    transition_mm: 4_000,
                    straightening_mm: 0,
                    verified_mm_s: 8_000,
                },
                ..straight
            },
            straight,
        ],
        pavement: Rectangle {
            min: [-100_000; 2],
            max: [100_000; 2],
        },
        obstacles: vec![],
        authored_curves: Default::default(),
        grade_rate: 0.,
        plateau: None,
        corridor_rise_mm: 0,
        accesses: vec![],
        parking: None,
        crossing: None,
        corridor_crossing: None,
        signal: None,
        ordinary_streams: vec![],
        gap_overrides: Default::default(),
        gaps_ms: [1_000, 1_000, 100],
        speed_margin_mm_s: 600,
    }
}

fn link() -> Junction {
    let mut j = junction();
    j.pavement.min = [-300_000; 2];
    j.roads.truncate(2);
    j.roads.push(road(2, [-30_000, 3_500], Heading::West));
    for r in &mut j.roads[1..] {
        r.outside_mm = 80_000;
    }
    let straight = j.paths[1];
    j.paths[1] = Movement {
        exit: 2,
        ..j.paths[0]
    };
    for (i, z) in [0, 3_500].into_iter().enumerate() {
        let entry = j.roads.len();
        j.roads.extend([
            Road {
                junction: 2,
                outside_mm: 80_000,
                ..road(2, [-110_000, z], Heading::West)
            },
            Road {
                junction: 2,
                outside_mm: 80_000,
                ..road(3, [-170_000, z], Heading::West)
            },
        ]);
        j.paths.push(Movement {
            entry,
            exit: entry + 1,
            ..straight
        });
        j.connections.push(Connection { exit: 1 + i, entry });
    }
    j.accesses.push(Access {
        sides: vec![(2, 15_000, 65_000), (1, 15_000, 65_000)],
        trace: Rectangle {
            min: [-95_000, -100],
            max: [-45_000, 3_600],
        },
        parking: false,
    });
    j.corridor_crossing = Some(0);
    j
}

fn facility(progress: u32) -> Junction {
    let mut j = link();
    j.accesses.push(Access {
        sides: vec![(4, 20_000, 50_000)],
        parking: true,
        trace: Rectangle {
            min: [-220_000, -150],
            max: [-190_000, 150],
        },
    });
    let point = |front_mm| turn::ParkingPoint {
        access: 1,
        front_mm,
    };
    j.parking = Some(turn::ParkingPool {
        capacity: 2,
        entries: vec![point(progress)],
        exits: vec![point(48_000)],
    });

    j
}

fn options() -> SharedNetworkBuildOptions<'static> {
    SharedNetworkBuildOptions::new(
        SpatialBuildOption::RetainAvailable,
        SharedNetworkBuildLimits::new(64 << 20, 16 << 20),
    )
}

fn compile(j: &Junction) -> Trial {
    turn::verify(
        std::slice::from_ref(j),
        &CompileProfile::single_network_1m_stable_entities(),
        u64::MAX,
    )
    .unwrap()
}

fn recompile(j: &Junction, state: &RoadEditingState) -> Trial {
    turn::replay_modules(
        j,
        state
            .modules()
            .iter()
            .map(|m| (m.source_document_key(), m.source_bytes())),
        &CompileProfile::single_network_1m_stable_entities(),
        u64::MAX,
    )
    .unwrap()
}

fn geometry(bytes: &[u8]) -> GeometryInput<'_> {
    GeometryInput {
        bytes,
        expected: Identity::of(bytes),
        byte_limit: MAX_BYTES,
    }
}

fn modules(t: &Trial) -> Vec<HandoffSourceModule<'_>> {
    let a = t.objects();
    std::iter::once((turn::DOCUMENT, a.main))
        .chain(a.corridor.map(|bytes| (turn::CORRIDOR, bytes)))
        .map(|(key, source_bytes)| HandoffSourceModule {
            namespace: key,
            document_key: key,
            source_bytes,
        })
        .collect()
}

fn saved(t: &Trial) -> RoadEditingState {
    RoadEditingState::try_new(
        modules(t)
            .iter()
            .map(|m| RoadEditingStateModule::new(m.document_key.into(), m.source_bytes.to_vec()))
            .collect(),
    )
    .unwrap()
}

fn edited(t: &Trial) -> RecompiledNetwork<'_> {
    let bytes = t.geometry_record(MAX_BYTES).unwrap();
    borrowed_network::build_recompiled(
        t.objects().artifacts,
        &modules(t),
        geometry(&bytes),
        FormatLimits::HARD,
        options(),
    )
    .unwrap()
}

fn source(root: &SharedNetworkRevision, key: &str) -> CommittedNetworkSource {
    let origin = root.canonical_origin();
    CommittedNetworkSource::Published {
        reference: PublishedLfcaReference::new(
            key,
            origin.canonical_artifact_digest(),
            origin.canonical_artifact_byte_length(),
            origin.network_revision(),
        )
        .expect("source"),
    }
}

fn setup(root: &Arc<SharedNetworkRevision>) -> WorldInstallInput {
    let policy = RightOfWayPolicySetId::from_untyped(
        derive_canonical_stable_id_v1(EntityKind::RightOfWayPolicySet, MODULE, "rules").unwrap(),
    );
    let mut setup = WorldInstallInput {
        profiles: {
            let compiled = laneflow_compiler::profile_set::compile_profile_set(
                MODULE,
                &[VehicleProfileInput {
                    geometry: support::PASSENGER_CAR_GEOMETRY,
                    vehicle_profile_key: "car",
                    participant_class: ParticipantClassReference::local("motor"),
                    iidm: IidmVehicleProfileInput {
                        length_meters: 4.5,
                        desired_speed_meters_per_second: 13.75,
                        min_gap_meters: 2.0,
                        time_headway_seconds: 1.4,
                        max_acceleration_meters_per_second_squared: 4.5,
                        comfortable_deceleration_meters_per_second_squared: 2.0,
                        emergency_deceleration_meters_per_second_squared: 4.5,
                    },
                }],
                laneflow_format::FormatLimits::HARD,
            )
            .unwrap();
            std::sync::Arc::new(
                laneflow_static_network::CheckedParticipantProfileSet::read(
                    compiled.bytes(),
                    laneflow_format::FormatLimits::HARD,
                )
                .unwrap(),
            )
        },
        revision: Arc::clone(root),
        config: WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 4,
            route_capacity: 2,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: laneflow_runtime::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: source(root, KEY),
        world_id: WorldId::new(1916),
        policy_selection: WorldPolicySelection::Pinned(runtime::PolicyPin { policy }),
    };
    setup.config = setup
        .config
        .with_handoff_driving(runtime::HandoffDrivingConfig {
            curve: runtime::ClearanceSpeedCurve::try_new(vec![
                runtime::ClearanceSpeedPoint {
                    clearance_mm: 0,
                    speed_mm_s: 1_000,
                },
                runtime::ClearanceSpeedPoint {
                    clearance_mm: 100,
                    speed_mm_s: 100_000,
                },
            ])
            .unwrap(),
            max_span_mm: NonZeroU32::new(3000).unwrap(),
            travel_tolerance_mm: NonZeroU32::new(5).unwrap(),
        });
    setup
}

fn editor_setup(t: &Trial, built: &BorrowedNetwork) -> WorldInstallInput {
    let mut input = setup(built.revision());
    input.source = CommittedNetworkSource::Editable {
        state: saved(t),
        diff_base: runtime::EditableDiffBase::try_new(
            t.objects().artifacts[0].to_vec(),
            *input.revision.canonical_origin(),
        )
        .unwrap(),
    };
    input
}

fn spatial(root: &Arc<SharedNetworkRevision>) -> SpatialSession {
    SpatialSession::bind(root.clone()).unwrap().unwrap()
}

fn app_with_world(world: TrafficWorld) -> App {
    let space = spatial(&world.revision());
    let session = LaneFlowSession::new(
        world,
        Some(space),
        LaneFlowSessionConfig::new(NonZeroU32::MIN),
    )
    .unwrap();
    let mut app = App::new();
    app.add_plugins((TimePlugin, LaneFlowPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        100,
    )));
    app.insert_resource(session);
    app.update();
    app
}

fn attest(outcome: AttestationOutcome) {
    assert!(
        matches!(outcome, AttestationOutcome::Concluded(report) if report.verdict==AttestationVerdict::Pass)
    );
}

fn published(t: &Trial) -> BorrowedNetwork {
    let lfca = t.objects().artifacts[0];
    let bytes = t.geometry_record(MAX_BYTES).unwrap();
    borrowed_network::build_published(
        KEY,
        lfca,
        Identity::of(lfca),
        geometry(&bytes),
        FormatLimits::HARD,
        options(),
    )
    .unwrap()
}

#[test]
fn a_checked_signal_plan_does_not_supply_a_runtime_clearance_bound() {
    let mut j = junction();
    let base = compile(&j);
    let clearance = base
        .paths()
        .iter()
        .map(|path| {
            let distance_mm = u32::try_from(path.clear_mm).unwrap() + path.max_length_mm;
            turn::Clearance {
                entry_ms: 500,
                clear_ms: 100 * (15 + distance_mm.div_ceil(450)),
                distance_mm,
                lost_steps: 15,
                progress_mm: 450,
            }
        })
        .collect();
    j.signal = Some(turn::Signal {
        controllers: vec![turn::Controller {
            phases_ms: [20_000, 500, 30_000],
            offset_ms: 0,
        }],
        path_groups: vec![(0, 0), (0, 0)],
        step_ms: 100,
        clearance,
    });
    let t = compile(&j);
    t.verify_timing().unwrap();
    let asset = published(&t);
    let rebuilt = recompile(&j, &saved(&t));
    rebuilt.verify_timing().unwrap();
    let editable = edited(&rebuilt);
    for input in [
        setup(asset.revision()).with_borrowed_network(&asset),
        editor_setup(&rebuilt, &editable.network).with_borrowed_network(&editable.network),
    ] {
        let input = input.unwrap();
        let car = VehicleProfileOrdinal::from_raw(0);
        let id = input.profiles.get(car).unwrap().id();
        let mut world = TrafficWorld::install(input).unwrap();
        let paths = t
            .paths()
            .iter()
            .map(|path| {
                let edges: Vec<_> = path
                    .route_edges()
                    .iter()
                    .map(|&e| world.revision().identity().ordinal(e).unwrap())
                    .collect();
                let r = world
                    .register_route(RouteRegisterInput::new(edges))
                    .unwrap();
                let gate = (0..path.route_edges().len() as u32)
                    .find_map(|i| world.route_gate(r, i))
                    .unwrap();
                (r, gate)
            })
            .collect::<Vec<_>>();
        let before = world.capture_snapshot().unwrap();
        let result = world.verify_clearance_timing();
        assert!(
            matches!(result, Err(runtime::ClearanceError::Missing { gate, profile, .. })
            if profile == id && paths.iter().any(|(_, g)| g.gate() == gate))
        );
        assert_eq!(world.capture_snapshot().unwrap(), before);

        // 实际越过受保护的借道门并清尾，排除无适用窗口或车辆不能入场。
        let (route, gate) = paths[0];
        let vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(car, route, gate.hop(), gate.progress_mm() - 10, 4_000)
                    .with_open_entrance(),
            )
            .unwrap();
        world.step(runtime::TickInput::new(100)).unwrap();
        assert!(world.conflict_reservation(vehicle).is_some());
        assert_eq!(world.verify_clearance_timing(), result);
        for _ in 0..500 {
            if world.vehicle(vehicle).unwrap().status() == runtime::VehicleStatus::Completed {
                break;
            }
            world.step(runtime::TickInput::new(100)).unwrap();
        }
        assert_eq!(
            world.vehicle(vehicle).unwrap().status(),
            runtime::VehicleStatus::Completed
        );
        assert!(world.conflict_reservation(vehicle).is_none());
    }
}

#[test]
fn loaded_turn_is_bound_to_its_asset_and_survives_bevy_restore_with_recompiled_sources() {
    let j = facility(30_000);
    let t = compile(&j);
    let state = saved(&t);
    let lfca = t.objects().artifacts[0];
    let published = published(&t);
    let root = published.revision();
    let input = setup(root);
    let CommittedNetworkSource::Published { reference } = &input.source else {
        unreachable!()
    };
    attest(runtime::attest_published_shared_network_revision(
        root,
        reference,
        lfca,
        FormatLimits::HARD,
        options(),
        None,
    ));
    assert!(matches!(
        TrafficWorld::install(input),
        Err(runtime::InstallError::Clearance(
            runtime::ClearanceError::Source
        ))
    ));
    let mut wrong = setup(root);
    wrong.source = source(root, "city://other");
    assert!(matches!(
        wrong.with_borrowed_network(&published),
        Err(runtime::ClearanceError::Source)
    ));
    assert!(
        editor_setup(&t, &published)
            .with_borrowed_network(&published)
            .is_err()
    );
    let mut world =
        TrafficWorld::install(setup(root).with_borrowed_network(&published).unwrap()).unwrap();
    // A 的出口也是 B 的进口。登记完整路线，经过共用车道后在 B 直行。
    let [a, b] = [0, 2].map(|i| t.paths()[i].route_edges());
    assert_eq!(a.last(), b.first());
    let edges: Vec<_> = a
        .iter()
        .chain(&b[1..])
        .map(|&e| root.identity().ordinal(e).unwrap())
        .collect();
    let route = world
        .register_route(RouteRegisterInput::new(edges))
        .unwrap();
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 35_990, 4_000)
                .with_open_entrance(),
        )
        .unwrap();
    let mut app = app_with_world(world);
    app.update();
    let rebuilt = recompile(&j, &state);
    let editable = edited(&rebuilt);
    let network = &editable.network;
    let fresh = editor_setup(&rebuilt, network)
        .with_borrowed_network(network)
        .unwrap();
    assert!(
        setup(network.revision())
            .with_borrowed_network(network)
            .is_err()
    );
    attest(runtime::attest_editable_shared_network_revision(
        network.revision(),
        &state,
        |s| Ok(recompile(&j, s).objects().artifacts[0].to_vec()),
        FormatLimits::HARD,
        options(),
        None,
    ));
    let mut poses = LaneFlowCommittedPoseBatch::new();
    let mut session = app.world_mut().resource_mut::<LaneFlowSession>();
    assert!(session.world().conflict_reservation(vehicle).is_some());
    session
        .extract_committed_pose_batch(FramePlacementToken::new(1916), &mut poses)
        .unwrap();
    assert_eq!(poses.vehicles(), &[vehicle]);
    let previous = poses.context();
    let old_state = session.world().capture_snapshot().unwrap();
    let missing = editor_setup(&rebuilt, network);
    assert!(
        session
            .same_revision_restore(
                missing.revision,
                missing.source,
                LaneFlowTargetSpatial::Rebind(spatial(network.revision())),
                &LIMIT
            )
            .is_err()
    );
    assert_eq!(session.world().capture_snapshot().unwrap(), old_state);
    assert!(session.consumption_context_is_current(previous));
    let _events = session
        .same_revision_restore(
            fresh.revision,
            fresh.source,
            LaneFlowTargetSpatial::Rebind(spatial(network.revision())),
            &LIMIT,
        )
        .unwrap();
    assert!(!session.consumption_context_is_current(previous));
    assert!(session.world().conflict_reservation(vehicle).is_some());
    for _ in 0..1_000 {
        app.update();
        let mut session = app.world_mut().resource_mut::<LaneFlowSession>();
        assert!(session.last_error().is_none());
        if session.world().vehicle(vehicle).unwrap().status() == runtime::VehicleStatus::Completed {
            assert!(session.world().conflict_reservation(vehicle).is_none());
            return;
        }
        session
            .extract_committed_pose_batch(FramePlacementToken::new(1916), &mut poses)
            .unwrap();
        assert_eq!(poses.vehicles(), &[vehicle]);
    }
    let session = app.world().resource::<LaneFlowSession>();
    panic!(
        "跨来源换根后没有到达终点 {:?}",
        session.world().vehicle(vehicle)
    );
}

fn window(
    w: &TrafficWorld,
    edge: laneflow_static_contract::LaneEdgeOrdinal,
    source_index: u32,
) -> RouteHandoffOccurrence {
    let root = w.revision();
    let relations = root.traffic().relations();
    let lane = relations.lane_edge_authoring_lane(edge).unwrap();
    let owner = BoundaryOwner::Section(relations.authoring_section(lane).unwrap());
    RouteHandoffOccurrence {
        revision: root.network_revision(),
        source_index,
        owner,
        left_index: 0,
        stations_mm: [16_000, 64_000],
    }
}

// A 转入走廊左侧，在连接边横移到右侧，再经 B 的直行机动到停车设施。
fn register_link(w: &mut TrafficWorld, t: &Trial) -> (runtime::RouteHandle, u32) {
    let root = w.revision();
    let id = root.identity();
    let edge = |e| id.ordinal(e).unwrap();
    let mut edges = t.paths()[1]
        .route_edges()
        .iter()
        .copied()
        .map(edge)
        .collect::<Vec<_>>();
    let n = edges.len() as u32 - 1;
    let windows = vec![window(w, *edges.last().unwrap(), n)];
    let b = t.paths()[2].route_edges();
    assert_eq!(b[0], *t.paths()[0].route_edges().last().unwrap());
    edges.extend(b.iter().copied().map(edge));
    let route = w
        .register_route(RouteRegisterInput::new(edges).with_handoffs(windows))
        .unwrap();
    (route, n)
}

#[test]
fn adapter_requires_matching_sources_and_a_cleared_handoff_before_cutover() {
    let a = compile(&facility(30_000));
    let b = compile(&facility(40_000));
    let left = edited(&a);
    let right = edited(&b);
    // 根和差异基线正确，仅把来源文档换成下一版。
    let mut wrong = editor_setup(&a, &left.network);
    let CommittedNetworkSource::Editable { state, .. } = &mut wrong.source else {
        unreachable!()
    };
    *state = saved(&b);
    assert!(matches!(
        wrong.with_borrowed_network(&left.network),
        Err(runtime::ClearanceError::Source)
    ));
    // 原始制品完全相同，另一次构建的依据也不能跨根使用。
    let other = edited(&a);
    assert!(
        editor_setup(&a, &left.network)
            .with_borrowed_network(&other.network)
            .is_err()
    );
    let mut w = TrafficWorld::install(
        editor_setup(&a, &left.network)
            .with_borrowed_network(&left.network)
            .unwrap(),
    )
    .unwrap();
    let (route, n) = register_link(&mut w, &a);
    let car = w
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, n, 23_750, 1_000)
                .with_open_entrance(),
        )
        .unwrap();
    let request = RouteHandoffRequest {
        vehicle: car,
        route,
        revision: w.revision().network_revision(),
        source_index: n,
        station_window_mm: [15_000, 65_000],
        rear_stations_mm: [20_000, 50_000],
        speed_m_s: 1.,
        limits: GeometryWorkLimits::STANDARD,
    };
    let mut app = app_with_world(w);
    app.world_mut()
        .resource_mut::<LaneFlowSession>()
        .set_next_route_handoffs(vec![request]);
    app.update();
    let diff = b.diff_from(&a).unwrap();
    let id = Identity::of(&diff);
    let binding =
        runtime::SemanticDiffOriginBinding::new(SEMANTIC_DIFF_FORMAT_VERSION, id.digest, id.length);
    let change = |session: &mut LaneFlowSession, sources| {
        let target = editor_setup(&b, &right.network)
            .with_borrowed_network(&right.network)
            .unwrap();
        session.cross_revision_cutover_with_sources(
            target.revision,
            target.source,
            &diff,
            binding,
            LaneFlowTargetSpatial::Rebind(spatial(right.network.revision())),
            &LIMIT,
            &CutoverTransactionLimits::default(),
            sources,
        )
    };
    let pair = Some((&left.sources, &right.sources));
    let mut poses = LaneFlowCommittedPoseBatch::new();
    let mut session = app.world_mut().resource_mut::<LaneFlowSession>();
    assert!(session.world().vehicle_route_handoffs(car).next().is_some());
    let original = session.consumption_context();
    let saved = session.world().capture_snapshot().unwrap();
    assert!(change(&mut session, pair).is_err());
    assert_eq!(session.world().capture_snapshot().unwrap(), saved);
    assert!(session.consumption_context_is_current(original));
    session
        .extract_committed_pose_batch(FramePlacementToken::new(1916), &mut poses)
        .unwrap();
    assert_eq!(poses.handoffs().len(), 1);
    for _ in 0..500 {
        if app
            .world()
            .resource::<LaneFlowSession>()
            .world()
            .vehicle_route_handoffs(car)
            .next()
            .is_none()
        {
            break;
        }
        app.update();
    }
    let mut session = app.world_mut().resource_mut::<LaneFlowSession>();
    assert!(session.world().vehicle_route_handoffs(car).next().is_none());
    assert_eq!(
        session.world().route_handoff_windows(route).unwrap().len(),
        1
    );
    for sources in [None, Some((&right.sources, &left.sources))] {
        let saved = session.world().capture_snapshot().unwrap();
        assert!(change(&mut session, sources).is_err());
        assert_eq!(session.world().capture_snapshot().unwrap(), saved);
        assert!(session.consumption_context_is_current(original));
    }
    let _record = change(&mut session, pair).unwrap();
    assert!(!session.consumption_context_is_current(original));
    assert!(Arc::ptr_eq(
        &session.world().revision(),
        right.network.revision()
    ));
    assert_eq!(
        session.world().route_handoff_windows(route).unwrap().len(),
        1
    );
    session
        .extract_committed_pose_batch(FramePlacementToken::new(1916), &mut poses)
        .unwrap();
    assert_eq!(poses.vehicles(), &[car]);
    assert!(poses.handoffs().is_empty());
}
