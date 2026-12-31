//! 从道路输入重编，用同一份 LFCA 构建世界。试验不补写门、通行段或冲突区。
use super::*;
use crate::BorrowedTurnEvidence;
use laneflow_compiler::road_editing::borrowed_turn as turn;
use laneflow_format::borrowed_geometry::{Identity as FileIdentity, MAX_BYTES};
use laneflow_static_contract::{NetworkVehicleDesign, VehicleMinimums};
use laneflow_static_network::{borrowed_network, borrowed_turn_fixtures as fixtures};
use laneflow_synth_generator::test_profiles;
use std::num::NonZeroU32;
use turn::{Heading, Junction, Movement, Rectangle, Road, Shape, Trial};

#[path = "borrowed_driving/boundaries.rs"]
mod boundaries;
#[path = "borrowed_driving/commands.rs"]
mod commands;
#[path = "borrowed_driving/connected.rs"]
mod connected;
#[path = "borrowed_driving/delivery.rs"]
mod delivery;
#[path = "borrowed_driving/demand.rs"]
mod demand;
#[path = "borrowed_driving/envelope.rs"]
mod envelope;
#[path = "borrowed_driving/matrix.rs"]
mod matrix;
#[path = "borrowed_driving/parking.rs"]
mod parking;
#[path = "borrowed_driving/revisions.rs"]
mod revisions;
#[path = "borrowed_driving/shared_entry.rs"]
mod shared_entry;
#[path = "borrowed_driving/shared_exit.rs"]
mod shared_exit;
#[path = "borrowed_driving/steering.rs"]
mod steering;
#[path = "borrowed_driving/support.rs"]
mod support;
#[path = "borrowed_driving/sweep.rs"]
mod sweep;
#[path = "borrowed_driving/waiting.rs"]
mod waiting;
#[path = "borrowed_driving/windows.rs"]
mod windows;

#[test]
fn zero_minimum_gap_does_not_cancel_the_borrowed_stopping_margin() {
    let t = compile(&junction());
    let mut car = test_profiles::car("car", "motor");
    car.iidm.min_gap_meters = 0.;
    car.iidm.emergency_deceleration_meters_per_second_squared = 6.;
    let profiles = test_profiles::compile(MODULE, &[car]);
    assert_eq!(laneflow_motion_kernel::stop_distance_um(173, 6.), 2_495);
    for (path, gap, speed, allow) in [
        (1, 0, 0, true),
        (0, 0, 0, false),
        (0, 1, 0, true),
        (0, 2, 173, false),
        (0, 3, 173, false),
        (0, 4, 173, true),
    ] {
        let setup = input_step(&t, profiles.clone(), 1, 16);
        let mut w = TrafficWorld::install(setup).unwrap();
        let route = register(&mut w, &t)[path];
        let leader = spawn(&mut w, route, 0, 14_500 + gap, 0);
        let before = w.capture_snapshot().unwrap();
        let next =
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000, speed)
                .with_open_entrance();
        let result = w.spawn_vehicle(next);
        if !allow {
            assert_eq!(result, Err(crate::SpawnError::UnsafeLeader { leader }));
            assert_eq!(w.capture_snapshot().unwrap(), before);
            continue;
        }
        let tail = result.unwrap();
        for _ in 0..64 {
            let limit = w.vehicle(leader).unwrap().progress_mm() - 4_500;
            w.step(TickInput::new(16)).unwrap();
            let follower = w.vehicle(tail).unwrap();
            let room =
                i64::from(limit - follower.progress_mm()) * 1_000 - i64::from(follower.carry_um());
            if path == 0 {
                assert!(
                    room >= 1_000
                        + laneflow_motion_kernel::stop_distance_um(follower.speed_mm_s(), 6.)
                            as i64
                );
            }
        }
    }
}

const MODULE: &str = "borrowed-junction";
const STEP: u64 = 100;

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

fn compile(j: &Junction) -> Trial {
    let profile = CompileProfile::single_network_1m_stable_entities();
    let trial = turn::verify(std::slice::from_ref(j), &profile, u64::MAX).unwrap();
    turn::replay(j, trial.objects(), &profile, trial.counts().work).unwrap()
}

fn rebuild(trial: &Trial) -> (Arc<SharedNetworkRevision>, fixtures::FixtureProof) {
    let built = published(trial);
    (built.revision().clone(), built.proof().clone().into())
}

fn published(trial: &Trial) -> borrowed_network::BorrowedNetwork {
    let network = trial.objects().artifacts[0];
    let data = trial.geometry_record(MAX_BYTES).unwrap();
    let expected = FileIdentity::of(network);
    let record = FileIdentity::of(&data);
    borrowed_network::build_published(
        "fixture://borrowed-right",
        network,
        expected,
        borrowed_network::GeometryInput {
            bytes: &data,
            expected: record,
            byte_limit: MAX_BYTES,
        },
        laneflow_format::FormatLimits::HARD,
        build_options(),
    )
    .unwrap()
}

fn build_options() -> SharedNetworkBuildOptions<'static> {
    SharedNetworkBuildOptions::new(
        SpatialBuildOption::RetainAvailable,
        SharedNetworkBuildLimits::new(64 << 20, 16 << 20),
    )
}

fn rebuild_with_sources<'a>(
    trial: &Trial,
    objects: turn::TrialObjects<'a>,
) -> Result<borrowed_network::RecompiledNetwork<'a>, laneflow_static_network::BorrowedProofError> {
    use laneflow_static_network::vehicle::HandoffSourceModule;
    let module = |key, source_bytes| HandoffSourceModule {
        namespace: key,
        document_key: key,
        source_bytes,
    };
    let mut sources = vec![module(turn::DOCUMENT, objects.main)];
    if let Some(bytes) = objects.corridor {
        sources.push(module(turn::CORRIDOR, bytes));
    }
    let data = trial.geometry_record(MAX_BYTES).unwrap();
    borrowed_network::build_recompiled(
        objects.artifacts,
        &sources,
        borrowed_network::GeometryInput {
            bytes: &data,
            expected: FileIdentity::of(&data),
            byte_limit: MAX_BYTES,
        },
        laneflow_format::FormatLimits::HARD,
        build_options(),
    )
}

fn profiles() -> test_profiles::Profiles {
    test_profiles::compile(MODULE, &[test_profiles::car("car", "motor")])
}

fn fleet() -> test_profiles::Profiles {
    fleet_at_speed(None)
}

fn fleet_at_speed(speed: Option<f64>) -> test_profiles::Profiles {
    let mut bus = test_profiles::car("bus", "motor");
    if let Some(speed) = speed {
        bus.iidm.desired_speed_meters_per_second = speed;
    }
    bus.iidm.length_meters = sweep::BUS.front + sweep::BUS.rear;
    let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(ref mut shape) = bus.geometry
    else {
        unreachable!()
    };
    shape.width_m = sweep::BUS.width;
    shape.wheelbase_m = sweep::BUS.wheelbase;
    shape.track_width_m = sweep::BUS.track;
    shape.rear_overhang_m = sweep::BUS.rear;
    test_profiles::compile(MODULE, &[test_profiles::car("car", "motor"), bus])
}

fn bus_junction() -> Junction {
    let mut j = junction();
    j.design.minimums.rear_mm = 400;
    j.pavement = Rectangle {
        min: [-150_000; 2],
        max: [150_000; 2],
    };
    j.design.default_vehicle = laneflow_static_contract::DesignVehicle {
        width_mm: 2_550,
        front_mm: 9_500,
        rear_mm: 1_500,
        length_mm: 10_000,
    };
    j.roads[0].boundary_mm = [0, -55_000];
    j.roads[1].boundary_mm = [-55_000, 0];
    j.roads[2].boundary_mm = [-22_000, -55_000];
    j.roads[3].boundary_mm = [-22_000, 55_000];
    j.paths[0].vehicle = j.design.default_vehicle;
    j.paths[0].shape = Shape::Right {
        radius_mm: 24_000,
        transition_mm: 10_000,
        straightening_mm: 0,
        verified_mm_s: 8_000,
    };
    j
}

fn slow_bus_crossing() -> Junction {
    let mut j = bus_junction();
    j.roads[3].boundary_mm[1] = 1_000;
    j.roads[2].speed_mm_s = 10_000;
    j.paths[1].speed_mm_s = 10_000;
    j.roads[3].speed_mm_s = 10_000;
    j
}

#[test]
fn slow_long_turn_clears_before_a_fast_straight_vehicle_can_enter() {
    let mut j = slow_bus_crossing();
    let base = compile(&j);
    let mut plan = matrix::signal();
    plan.controllers[0].phases_ms = [20_000, 5_000, 700_000];
    for (c, p) in plan.clearance.iter_mut().zip(base.paths()) {
        c.distance_mm = p.clear_mm as u32 + p.max_length_mm;
        c.progress_mm = 15;
        c.clear_ms = 700_000;
    }
    j.signal = Some(plan);
    let timed = compile(&j);
    let set = fleet_at_speed(Some(0.15));
    let bus = set
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9900)
        .unwrap() as u32;
    for (t, signal) in [(&base, false), (&timed, true)] {
        assert_eq!(t.zones().len(), 1);
        assert!(t.paths()[1].clear_mm > t.paths()[1].exit_mm);
        let mut w = TrafficWorld::install(input(t, set.clone(), 1)).unwrap();
        let routes = register(&mut w, t);
        let cars = [
            spawn(&mut w, routes[0], bus, 35_990, 150),
            spawn(&mut w, routes[1], 1 - bus, 14_000, 10_000),
        ];
        let bodies = [sweep::BUS, sweep::SMALL];
        let tracks = [0, 1].map(|i| sweep::Track::read(&w.revision(), &t.paths()[i], bodies[i]));
        let position = |w: &TrafficWorld, i: usize| {
            let v = w.vehicle(cars[i]).unwrap();
            front(t, i, v) * 1_000 + i64::from(v.carry_um())
        };
        let mut other = matrix::resume_with(t, &w.capture_snapshot().unwrap(), set.clone());
        let (mut release, mut entry) = (None, None);
        let mut previous = w.capture_snapshot().unwrap();
        for tick in 1..=12_000 {
            let old = [0, 1].map(|i| position(&w, i));
            let active = cars.map(|h| w.vehicle(h).unwrap().status() == VehicleStatus::Active);
            for world in [&mut w, &mut other] {
                world.step(TickInput::new(STEP)).unwrap();
            }
            let current = matrix::equal(&w, &other);
            let now = [0, 1].map(|i| position(&w, i));
            if active == [true, true] {
                let swept = [0, 1].map(|i| tracks[i].sweep(bodies[i], old[i], now[i]));
                assert!(sweep::separated(&swept[0], &swept[1]), "tick {tick}");
            }
            let held = cars.map(|h| w.conflict_reservation(h).is_some());
            assert_eq!(held[0], now[0] < (t.paths()[0].clear_mm + 9900) * 1000);
            assert_eq!(
                held[1],
                expects_reservation(&t.paths()[1], w.vehicle(cars[1]).unwrap(), 0, 4_500)
            );
            if held[0] {
                assert!(now[1] <= 0 && !held[1]);
                if signal {
                    assert_eq!(
                        w.state
                            .clearance_windows(cars[0])
                            .unwrap()
                            .original
                            .deadline_ms,
                        725_000
                    );
                }
            } else if release.is_none() {
                assert!(tick < 7250);
                release = Some(tick);
                let mut last = matrix::resume_with(t, &previous, set.clone());
                last.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &last);
                other = matrix::resume_with(t, &current, set.clone());
            }
            if held[1] && entry.is_none() {
                assert!(tick > release.unwrap());
                if signal {
                    assert!(tick > 7250);
                }
                entry = Some(tick);
            }
            if [1, 450, 2167, 2210, 3000].contains(&tick) {
                other = matrix::resume_with(t, &current, set.clone());
            }
            if cars
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
            {
                assert!(entry.is_some() && held == [false; 2]);
                assert!(w.state.conflict_read().duties().is_empty());
                eprintln!(
                    "B1 signal={signal} release={} straight={} drained={tick}",
                    release.unwrap(),
                    entry.unwrap()
                );
                break;
            }
            previous = current;
        }
        assert!(
            cars.iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        );
    }
}

#[test]
fn long_front_short_rear_passes_with_an_independent_straight_vehicle() {
    let t = compile(&bus_junction());
    let fleet = fleet();
    let bus = fleet
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let mut w = TrafficWorld::install(input(&t, fleet, 1)).unwrap();
    let paths = register(&mut w, &t);
    let cars = [
        spawn(&mut w, paths[0], bus, 35_000, 3_000),
        spawn(&mut w, paths[1], 1 - bus, 8_000, 3_000),
    ];
    let shapes = [sweep::BUS, sweep::SMALL];
    let tracks = [0, 1].map(|i| sweep::Track::read(&w.revision(), &t.paths()[i], shapes[i]));
    let position = |w: &TrafficWorld, i: usize| {
        let state = w.vehicle(cars[i]).unwrap();
        front(&t, i, state) * 1_000 + i64::from(state.carry_um())
    };
    assert_eq!(t.zones().len(), 1);
    let mut control = TrafficWorld::install(input(&t, self::fleet(), 1)).unwrap();
    let straight = register(&mut control, &t)[1];
    let alone = spawn(&mut control, straight, 1 - bus, 8_000, 3_000);
    let mut delay = 0;
    let mut waited = false;
    let mut released = false;
    let zone = &t.zones()[0];
    for tick in 1..=1_000 {
        let a = [0, 1].map(|i| position(&w, i));
        let active = cars.map(|h| w.vehicle(h).unwrap().status() == VehicleStatus::Active);
        w.step(TickInput::new(STEP)).unwrap();
        control.step(TickInput::new(STEP)).unwrap();
        if control.vehicle(alone).unwrap().status() == VehicleStatus::Completed
            && w.vehicle(cars[1]).unwrap().status() != VehicleStatus::Completed
        {
            delay += 1;
        }
        let b = [0, 1].map(|i| position(&w, i));
        if active == [true, true] {
            let sweeps = [0, 1].map(|i| tracks[i].sweep(shapes[i], a[i], b[i]));
            assert!(sweep::separated(&sweeps[0], &sweeps[1]), "tick {tick}");
        }
        let tail = b[0].div_euclid(1_000) - 9_900;
        let held = w.conflict_reservation(cars[0]).is_some();
        assert_eq!(held, b[0] >= 1_000 && tail < zone.end[0]);
        if held {
            assert!(b[1] <= 0);
            waited |= w.vehicle(cars[1]).unwrap().speed_mm_s() == 0;
        }
        if tail >= zone.end[0] {
            released = true;
        }
        if b[1] > 0 {
            assert!(released);
        }
        if cars
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert!(waited && released);
            assert!(delay > 0);
            println!(
                "single conflict: final contact {:?}, clear {:?}, ordinary delay {delay} ticks",
                zone.last, zone.end
            );
            return;
        }
    }
    panic!("did not drain");
}

fn execution(workers: u32) -> ExecutionConfig {
    ExecutionConfig::new(NonZeroU32::new(workers).unwrap())
}

fn input(trial: &Trial, profiles: test_profiles::Profiles, workers: u32) -> WorldInstallInput {
    input_step(trial, profiles, workers, STEP)
}

fn input_step(
    trial: &Trial,
    profiles: test_profiles::Profiles,
    workers: u32,
    step_ms: u64,
) -> WorldInstallInput {
    trial_input(trial, profiles, workers, step_ms, None)
}

/// 先要求仿真可安装，再单独检查时间保证。不能用安装失败冒充专项验证失败。
fn audited(setup: WorldInstallInput) -> Result<TrafficWorld, crate::ClearanceError> {
    let world = TrafficWorld::install(setup).unwrap();
    world.verify_clearance_timing()?;
    Ok(world)
}

fn published_input(
    revision: Arc<SharedNetworkRevision>,
    profiles: test_profiles::Profiles,
    workers: u32,
    step_ms: u64,
) -> WorldInstallInput {
    let origin = *revision.canonical_origin();
    let policy = RightOfWayPolicySetId::from_untyped(
        derive_canonical_stable_id_v1(EntityKind::RightOfWayPolicySet, MODULE, "rules").unwrap(),
    );
    WorldInstallInput {
        revision,
        profiles,
        config: config(step_ms),
        execution: execution(workers),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://borrowed-right",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .unwrap(),
        },
        world_id: WorldId::new(1_916),
        policy_selection: WorldPolicySelection::Pinned(PolicyPin { policy }),
    }
}

fn trial_input(
    trial: &Trial,
    profiles: test_profiles::Profiles,
    workers: u32,
    step_ms: u64,
    lengths: Option<[u32; 2]>,
) -> WorldInstallInput {
    let built = published(trial);
    let mut input = published_input(built.revision().clone(), profiles, workers, step_ms)
        .with_borrowed_network(&built)
        .unwrap();
    if trial.signal().is_none() && lengths.is_none() {
        return input;
    }
    let geometry = built.proof().clone().into();
    let mut evidence = BorrowedTurnEvidence::with_geometry(&input, geometry, |gate| {
        // 用最终机动序列反查作者的行号，不能把规范序号当作输入行号。
        let signal = trial.signal().unwrap();
        assert_eq!(u64::from(signal.step_ms), step_ms);
        let paths = input.revision.traffic().maneuvers();
        let path = (0..paths.maneuver_path_count())
            .map(laneflow_static_contract::ManeuverPathOrdinal::from_raw)
            .filter_map(|p| paths.maneuver_path(p))
            .find(|p| p.maneuver_gates() == [gate])
            .unwrap();
        let ids = path
            .edges()
            .iter()
            .map(|&e| input.revision.identity().stable_id(e).unwrap())
            .collect::<Vec<_>>();
        let c = *signal.clearance.get(trial.occurrence(&ids).unwrap())?;
        Some((
            u64::from(c.clear_ms),
            crate::kernel::clearance::Progress {
                distance_mm: c.distance_mm,
                lost_steps: c.lost_steps,
                progress_mm: c.progress_mm,
            },
        ))
    });
    evidence.set_leader_lengths(lengths);
    input.source = input.source.with_borrowed_turn_evidence(Arc::new(evidence));
    input
}

fn register(world: &mut TrafficWorld, trial: &Trial) -> Vec<RouteHandle> {
    trial
        .paths()
        .iter()
        .map(|p| {
            let edges = p
                .route_edges()
                .iter()
                .map(|&id| world.revision().identity().ordinal(id).unwrap())
                .collect::<Vec<_>>();
            world
                .register_route(RouteRegisterInput::new(edges))
                .unwrap()
        })
        .collect()
}

fn spawn(
    world: &mut TrafficWorld,
    route: RouteHandle,
    profile: u32,
    at: u32,
    speed: u32,
) -> VehicleHandle {
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(profile),
                route,
                0,
                at,
                speed,
            )
            .with_open_entrance(),
        )
        .unwrap()
}

fn front(trial: &Trial, path: usize, state: VehicleState) -> i64 {
    trial.paths()[path].stations_mm[state.route_edge_index() as usize]
        + i64::from(state.progress_mm())
}

// 从门前驶入、路线未裁剪的单门机动。入口边末和已驶入下一边 0 mm
// 的几何位置相同，须先按边的出现下标判断是否过门。清尾取等释放。
fn expects_reservation(
    path: &turn::PathProof,
    state: VehicleState,
    first: usize,
    length: i64,
) -> bool {
    let edge = state.route_edge_index() as usize - first;
    let start = path.stations_mm[edge];
    assert_eq!(length, i64::from(state.length_mm));
    start >= 0 && start + i64::from(state.progress_mm()) - length < path.clear_mm
}

#[test]
fn final_artifact_drives_both_streams_to_release() {
    let trial = compile(&junction());
    let mut world = TrafficWorld::install(input(&trial, profiles(), 1)).unwrap();
    let paths = register(&mut world, &trial);
    let cars = [0, 1].map(|i| spawn(&mut world, paths[i], 0, 34_000, 4_000));
    let mut seen = [false; 2];
    for tick in 1..=1_000 {
        world.step(TickInput::new(STEP)).unwrap();
        let mut done = true;
        for (n, &h) in cars.iter().enumerate() {
            let state = world.vehicle(h).unwrap();
            let pos = front(&trial, n, state);
            let held = world.conflict_reservation(h).is_some();
            assert_eq!(
                held,
                expects_reservation(&trial.paths()[n], state, 0, 4_500),
                "tick {tick}, path {n}, {pos}"
            );
            seen[n] |= held;
            done &= state.status() == VehicleStatus::Completed;
        }
        assert!(
            !(world.conflict_reservation(cars[0]).is_some()
                && world.conflict_reservation(cars[1]).is_some())
        );
        if done {
            assert_eq!(seen, [true; 2]);
            return;
        }
    }
    panic!("did not drain");
}
