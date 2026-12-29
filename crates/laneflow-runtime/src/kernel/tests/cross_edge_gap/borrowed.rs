//! 测试标记只在已经通过普通编制、安装和路线匹配的场景中注入。

use super::*;
use crate::{RouteDisplayPreference, SpawnError, VehicleDesignError, VehicleDesignTarget};
use laneflow_static_contract::{BorrowedSteering, ParkingFacilityOrdinal};

const BORROWED: Route = &["entry", "borrowed", "out"];
const ORDINARY: Route = &["entry", "ordinary", "out"];
const PROOF: BorrowedSteering = BorrowedSteering {
    minimum_rear_radius_m: 0.,
    maximum_curvature_rate_per_m2: 0.,
    verified_speed_mm_s: 20_000,
};

fn routes(width_mm: u32) -> Network {
    Network {
        roads: vec![
            ("before", -40., -20.),
            ("entry", -20., 0.),
            ("out", 10., 90.),
            ("after", 90., 120.),
        ],
        links: vec![("before", "entry"), ("out", "after")],
        turns: vec![("borrowed", 0., 10.), ("ordinary", 0., 10.)],
        paths: vec![
            path("borrowed-path", BORROWED, &[]),
            Path {
                width_mm: Some(width_mm),
                ..path("ordinary-path", ORDINARY, &[])
            },
        ],
        streams: Vec::new(),
        gap_ms: (8_000, 500),
        profiles: vec![
            Profile {
                min_gap_m: 0.,
                ..CAR
            },
            Profile {
                width_m: 2.55,
                ..CAR
            },
        ],
        parking: vec![("out", 65.)],
        curves: Vec::new(),
    }
}

fn mark(scene: &mut Bench, route: RouteHandle, turn: usize, proof: BorrowedSteering) {
    let state = &mut scene.world.state;
    let path = state.compiled_route(route).unwrap().maneuvers[turn].path;
    state.binding.set_test_borrowed_steering(path, proof);
}

#[test]
fn showing_an_ordinary_alternative_requires_the_same_occurrence_and_full_actual_binding() {
    let mut scene = bench(routes(2_000), 100, 1, &[]);
    let (input, _) = scene.input_on(BORROWED, 0, 10_000, 0);
    let (plain, _) = scene.input_on(ORDINARY, 0, 10_000, 0);
    let (longer, _) = scene.input_on(&["entry", "ordinary", "out", "after"], 0, 10_000, 0);
    let (prefix, _) = scene.input_on(&["before", "entry", "ordinary", "out"], 0, 10_000, 0);
    mark(&mut scene, input.route(), 0, PROOF);
    let prefer = |raw, at| RouteDisplayPreference::PreferOrdinary {
        profile: VehicleProfileOrdinal::from_raw(raw),
        parking: Some(crate::ReserveParkingTarget::VirtualPool {
            facility: ParkingFacilityOrdinal::from_raw(0),
            entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
            entry_route_occurrence: at,
        }),
        handoffs: &[],
    };
    let before = scene.world.capture_snapshot().unwrap();
    let hide = |replacement: VehicleSpawnInput, entry, preference| {
        scene
            .world
            .can_hide_borrowed_route(input.route(), replacement.route(), entry, preference)
    };
    assert!(!hide(plain, 0, RouteDisplayPreference::default()));
    assert!(hide(plain, 0, prefer(0, 2)));
    assert!(!hide(plain, 0, prefer(1, 2))); // 同类宽车不能通过普通走法。
    assert!(!hide(plain, 0, prefer(0, 1))); // 不能移走停车锚点。
    assert!(!hide(plain, 1, prefer(0, 2)));
    assert!(!hide(longer, 0, prefer(0, 2)));
    assert!(!hide(prefix, 0, prefer(0, 2)));
    assert_eq!(scene.world.capture_snapshot().unwrap(), before);
    scene.world.spawn_vehicle(input).unwrap(); // 隐藏不撤销显式路线。
}

fn prefer_ordinary() -> RouteDisplayPreference<'static> {
    RouteDisplayPreference::PreferOrdinary {
        profile: VehicleProfileOrdinal::from_raw(0),
        parking: None,
        handoffs: &[],
    }
}

#[test]
fn common_first_hop_is_not_the_same_exit_and_red_does_not_remove_an_alternative() {
    const OTHER: Route = &["entry", "borrowed", "other"];
    let mut network = routes(2_550);
    network.roads.push(("other", 10., 90.));
    network.curves.push(("other", Curve::turn(10., 10.)));
    network.paths.push(path("other-path", OTHER, &[0]));
    for path in &mut network.paths {
        path.gates = &[0];
    }
    network.paths[1].red = true;
    let mut scene = bench(network, 100, 1, &[]);
    let (input, _) = scene.input_on(BORROWED, 0, 10_000, 0);
    let (other, _) = scene.input_on(OTHER, 0, 10_000, 0);
    let (plain, _) = scene.input_on(ORDINARY, 0, 10_000, 0);
    mark(&mut scene, input.route(), 0, PROOF);
    assert!(!scene.world.can_hide_borrowed_route(
        input.route(),
        other.route(),
        0,
        prefer_ordinary()
    ));
    assert!(scene.world.can_hide_borrowed_route(
        input.route(),
        plain.route(),
        0,
        prefer_ordinary()
    ));
}

#[test]
fn shortening_the_turn_can_invalidate_clearance_of_an_upstream_gate() {
    // 入口边末端再过 1 m 就是路线终点，普通走法没有内部边。
    // 上游门在入口边 19.9 m 处清空，车长 4.5 m，普通路线少 3.4 m。
    // 用完整圆周把两端相同的另一走法延长，隔离检验静态净空。
    let circle = Curve {
        pivot: 0.,
        origin: [0., 0.],
        heading: 0.,
        arcs: vec![(60., 60. / std::f64::consts::TAU)],
    };
    let mut scene = bench(
        Network {
            roads: vec![
                ("before", -40., -20.),
                ("entry", -20., 0.),
                ("out", 0., 1.),
                ("x", -40., -20.),
                ("y", -20., 20.),
            ],
            links: vec![("before", "entry"), ("entry", "out"), ("x", "y")],
            turns: vec![("ring", 0., 60.)],
            paths: vec![
                path("prior-path", &["before", "entry"], &[0]),
                path("ordinary-path", &["entry", "out"], &[]),
                path("borrowed-path", &["entry", "ring", "out"], &[]),
                path("x-path", &["x", "y"], &[0]),
            ],
            streams: vec![
                stream("prior", "prior-path", "joint", ((1, 1.), (1, 19.9)), &[]),
                stream("x", "x-path", "joint", ((1, 1.), (1, 2.)), &["prior"]),
            ],
            gap_ms: (8000, 500),
            profiles: vec![CAR],
            parking: vec![],
            curves: vec![("ring", circle)],
        },
        100,
        1,
        &[],
    );
    let (original, _) = scene.input_on(&["before", "entry", "ring", "out"], 0, 8_000, 0);
    let (replacement, _) = scene.input_on(&["before", "entry", "out"], 0, 8_000, 0);
    mark(&mut scene, original.route(), 1, PROOF);
    assert!(!scene.world.can_hide_borrowed_route(
        original.route(),
        replacement.route(),
        1,
        prefer_ordinary()
    ));
    assert!(matches!(
        scene.world.spawn_vehicle(replacement),
        Err(SpawnError::ConflictDownstreamClearance(
            crate::ConflictDownstreamClearanceError {
                gate_hop: 0,
                deficit_mm: 3_400,
                ..
            }
        ))
    ));
    scene.world.spawn_vehicle(original).unwrap();
}

#[test]
fn replacing_a_later_occurrence_does_not_change_the_first_pass() {
    const TWICE: Route = &["entry", "borrowed", "out", "entry", "borrowed", "out"];
    const SECOND: Route = &["entry", "borrowed", "out", "entry", "ordinary", "out"];
    let mut network = routes(2_550);
    network
        .roads
        .retain(|(key, _, _)| matches!(*key, "entry" | "out"));
    network.links = vec![("out", "entry")];
    let ring = Curve {
        pivot: -20.,
        origin: [0., 0.],
        heading: 0.,
        arcs: vec![(110., 110. / std::f64::consts::TAU)],
    };
    network.curves = ["entry", "out", "borrowed", "ordinary"]
        .map(|key| (key, ring.clone()))
        .to_vec();
    let mut scene = bench(network, 100, 1, &[]);
    let (both, _) = scene.input_on(TWICE, 0, 10_000, 0);
    let (second, _) = scene.input_on(SECOND, 0, 10_000, 0);
    mark(&mut scene, both.route(), 0, PROOF);
    assert!(!scene.world.can_hide_borrowed_route(
        both.route(),
        second.route(),
        0,
        prefer_ordinary()
    ));
    assert!(scene.world.can_hide_borrowed_route(
        both.route(),
        second.route(),
        3,
        prefer_ordinary()
    ));
    mark(
        &mut scene,
        both.route(),
        0,
        BorrowedSteering {
            minimum_rear_radius_m: 0.1,
            ..PROOF
        },
    );
    for (progress, expected) in [(CAR_MM - 1, 0), (CAR_MM, 3)] {
        let candidate = VehicleSpawnInput::new(both.profile(), both.route(), 2, progress, 0);
        let result = scene.world.state.place_existing_active_vehicle(candidate);
        assert!(
            matches!(result, Err(SpawnError::VehicleDesign(VehicleDesignError::Steering {
            target: VehicleDesignTarget::Path { entry, .. }, ..
        })) if entry == expected),
            "{result:?}"
        );
    }
}

#[test]
fn steering_tracks_a_retained_occurrence_and_rejects_unknown_approaches_atomically() {
    let mut scene = bench(routes(2_550), 100, 1, &[]);
    let (input, _) = scene.input_on(BORROWED, 0, 10_000, 0);
    let (suffix, _) = scene.input_on(&["out"], 0, CAR_MM - 1, 0);
    let proof = BorrowedSteering {
        minimum_rear_radius_m: 0.1,
        ..PROOF
    };
    mark(&mut scene, input.route(), 0, proof);
    let before = scene.world.capture_snapshot().unwrap();
    for (cursor, progress) in [(0, 10_000), (1, 0), (2, CAR_MM - 1)] {
        let candidate = VehicleSpawnInput::new(input.profile(), input.route(), cursor, progress, 0);
        assert!(matches!(
            scene.world.state.place_existing_active_vehicle(candidate),
            Err(SpawnError::VehicleDesign(VehicleDesignError::Steering {
                target: VehicleDesignTarget::Path {
                    entry: 0,
                    exit: 2,
                    ..
                },
                ..
            }))
        ));
    }
    assert!(matches!(
        scene.world.state.place_existing_active_vehicle(suffix),
        Err(SpawnError::VehicleDesign(
            VehicleDesignError::MissingApproach(_)
        ))
    ));
    assert!(matches!(
        scene.world.spawn_parked_vehicle(
            crate::ParkedVehicleSpawnInput::new(input.profile(), input.route(), 0, 0),
            crate::ParkingTarget::VirtualPool(ParkingFacilityOrdinal::from_raw(0)),
        ),
        Err(crate::ParkingError::VehicleDesign(
            VehicleDesignError::Steering { .. }
        ))
    ));
    assert_eq!(scene.world.capture_snapshot().unwrap(), before);
    scene
        .world
        .state
        .place_existing_active_vehicle(VehicleSpawnInput::new(
            input.profile(),
            input.route(),
            2,
            CAR_MM,
            0,
        ))
        .unwrap();
}

#[test]
fn low_initial_speed_cannot_bypass_the_verified_rate_in_other_binding_commands() {
    let mut network = routes(2_550);
    network.parking = vec![("entry", 8.), ("out", 65.)];
    let mut scene = bench(network, 100, 1, &[(ORDINARY, 0, 108_000, 0)]);
    assert!(scene.finishes());
    let finished = scene.cars[0].vehicle;
    scene.place((ORDINARY, 0, 10_000, 0));
    scene.reserve(1, ORDINARY, "out");
    let (input, _) = scene.input_on(BORROWED, 0, 8_000, 0);
    let (plain, _) = scene.input_on(ORDINARY, 0, 8_000, 0);
    let facility = ParkingFacilityOrdinal::from_raw(0);
    let exit = scene
        .world
        .revision()
        .traffic()
        .relations()
        .parking_facility(facility)
        .unwrap()
        .virtual_exits()
        .iter()
        .position(|anchor| anchor.lane_edge() == scene.edge("entry"))
        .unwrap();
    let parked = scene
        .world
        .spawn_parked_vehicle(
            crate::ParkedVehicleSpawnInput::new(plain.profile(), plain.route(), 0, 0),
            crate::ParkingTarget::VirtualPool(facility),
        )
        .unwrap();
    mark(
        &mut scene,
        input.route(),
        0,
        BorrowedSteering {
            minimum_rear_radius_m: 100.,
            maximum_curvature_rate_per_m2: 10.,
            ..PROOF
        },
    );
    let before = scene.world.capture_snapshot().unwrap();
    assert!(matches!(
        scene.world.replace_completed_vehicle(finished, input),
        Err(crate::ReplaceError::VehicleDesign(
            VehicleDesignError::Steering { .. }
        ))
    ));
    let leave = scene.world.leave_parking(
        parked.vehicle,
        crate::LeaveParkingTarget::VirtualPool {
            facility,
            route: input.route(),
            exit_anchor: crate::VirtualExitAnchorSelector::from_raw(exit as u32),
            exit_route_occurrence: 0,
        },
    );
    assert!(
        matches!(
            leave,
            Err(crate::ParkingError::VehicleDesign(
                VehicleDesignError::Steering { .. }
            ))
        ),
        "{leave:?}"
    );
    assert!(matches!(
        scene.rebind_on(1, input.route(), BORROWED, "out"),
        Err(crate::ParkingError::VehicleDesign(
            VehicleDesignError::Steering { .. }
        ))
    ));
    assert!(matches!(
        scene.world.state.restore_unparked_vehicle(
            input,
            0,
            VehicleStatus::Active,
            None,
            None,
            crate::kernel::world::RestoreAdmission {
                conflict_authority: true,
                defer_overlap: true
            },
        ),
        Err(SpawnError::VehicleDesign(
            VehicleDesignError::Steering { .. }
        ))
    ));
    assert_eq!(scene.world.capture_snapshot().unwrap(), before);
}

#[test]
fn speed_is_checked_on_the_entered_road_including_the_ungated_seam() {
    let mut scene = bench(routes(2_550), 100, 1, &[]);
    let (input, _) = scene.input_on(BORROWED, 0, 10_000, 0);
    mark(
        &mut scene,
        input.route(),
        0,
        BorrowedSteering {
            verified_speed_mm_s: 5_000,
            ..PROOF
        },
    );
    let candidate =
        |at, speed| VehicleSpawnInput::new(input.profile(), input.route(), 0, at, speed);
    let before = scene.world.capture_snapshot().unwrap();
    // 进口限速 20 m/s，无门接缝的内部边限速 10 m/s。静态证明中的后轴速度 V
    // 只用于复核转向角速率，不能将它当成整条路线的前杠限速。
    assert!(matches!(
        scene
            .world
            .state
            .place_existing_active_vehicle(candidate(20_000, 10_001)),
        Err(SpawnError::VehicleDesign(
            VehicleDesignError::BorrowedSpeed {
                limit_mm_s: 10_000,
                ..
            }
        ))
    ));
    assert_eq!(scene.world.capture_snapshot().unwrap(), before);
    let exact = scene
        .world
        .state
        .place_existing_active_vehicle(candidate(20_000, 10_000))
        .unwrap();
    scene.world.despawn_vehicle(exact).unwrap();
    scene
        .world
        .state
        .place_existing_active_vehicle(candidate(10_000, 12_000))
        .unwrap();
}

#[test]
fn borrowed_spacing_checks_both_insertion_orders_and_keeps_the_follower_remainder() {
    for first_is_leader in [true, false] {
        for (marked, gap, accepted) in [(false, 0, true), (true, 0, false), (true, 1, true)] {
            let mut scene = bench(routes(2_550), 100, 1, &[]);
            let (tail, _) = scene.input_on(BORROWED, 0, 10_000, 0);
            let (head, _) = scene.input_on(ORDINARY, 0, 10_000 + CAR_MM + gap, 0);
            if marked {
                mark(&mut scene, tail.route(), 0, PROOF);
            }
            let (first, second) = if first_is_leader {
                (head, tail)
            } else {
                (tail, head)
            };
            let h1 = scene
                .world
                .state
                .place_existing_active_vehicle(first)
                .unwrap();
            let before = scene.world.capture_snapshot().unwrap();
            let second = scene.world.state.place_existing_active_vehicle(second);
            if !accepted {
                assert!(matches!(
                    second,
                    Err(SpawnError::VehicleDesign(
                        VehicleDesignError::BorrowedGap { .. }
                    ))
                ));
                assert_eq!(scene.world.capture_snapshot().unwrap(), before);
                continue;
            }
            let h2 = second.unwrap();
            scene.world.state.check_borrowed_gaps().unwrap();
            if marked {
                let mut follower = scene
                    .world
                    .state
                    .vehicle_state(if first_is_leader { h2 } else { h1 })
                    .unwrap();
                follower.carry_um = 1;
                assert!(matches!(
                    scene.world.state.check_borrowed_neighbors(follower, None),
                    Err(VehicleDesignError::BorrowedGap {
                        gap_mm: 1,
                        carry_um: 1,
                        ..
                    })
                ));
            }
        }
    }
}

#[test]
fn a_leader_with_no_approach_does_not_end_the_followers_gap_requirement() {
    for progress in [CAR_MM - 1, CAR_MM] {
        let mut scene = bench(routes(2_550), 100, 1, &[]);
        let (tail, _) = scene.input_on(BORROWED, 0, 30_000 + progress, 0);
        let (head, _) = scene.input_on(&["out"], 0, progress + CAR_MM, 0);
        mark(&mut scene, tail.route(), 0, PROOF);
        scene
            .world
            .state
            .place_existing_active_vehicle(head)
            .unwrap();
        let before = scene.world.capture_snapshot().unwrap();
        let inserted = scene.world.state.place_existing_active_vehicle(tail);
        if progress == CAR_MM {
            inserted.unwrap();
            scene.world.state.check_borrowed_gaps().unwrap();
        } else {
            assert!(matches!(
                inserted,
                Err(SpawnError::VehicleDesign(VehicleDesignError::BorrowedGap {
                    gap_mm: 0,
                    target: VehicleDesignTarget::Path {
                        entry: 0,
                        exit: 2,
                        ..
                    },
                    ..
                }))
            ));
            assert_eq!(scene.world.capture_snapshot().unwrap(), before);
            // 冷恢复暂缓占用检查时，最终的全世界复核也必须找出同一项。
            scene
                .world
                .state
                .restore_unparked_vehicle(
                    tail,
                    0,
                    VehicleStatus::Active,
                    None,
                    None,
                    crate::kernel::world::RestoreAdmission {
                        conflict_authority: true,
                        defer_overlap: true,
                    },
                )
                .unwrap();
            assert!(matches!(
                scene.world.state.check_borrowed_gaps(),
                Err(VehicleDesignError::BorrowedGap { gap_mm: 0, .. })
            ));
            assert!(scene.world.capture_snapshot().is_err());
        }
    }
}

#[test]
fn a_borrowed_platoon_waits_for_the_committed_rear_to_reach_its_own_exit() {
    let cars = [
        (LEFT, 0, STOP_MM, 0),
        (LEFT, 0, STOP_MM - CAR_MM - 3_000, 0),
    ];
    let mut scene = bench(chain(false, 6.5), 100, 1, &cars);
    let route = scene.world.vehicle(scene.cars[0].vehicle).unwrap().route();
    mark(&mut scene, route, 0, PROOF);
    let mut granted = false;
    let mut occupied = false;
    for _ in 0..600 {
        let blocked = scene.holds(0) && scene.front_mm(0) < EXIT_MM + CAR_MM;
        scene.step_gently();
        if blocked {
            for decision in scene.world.latest_conflict_decisions() {
                if decision.vehicle() == scene.cars[1].vehicle {
                    assert_eq!(
                        decision.outcome(),
                        crate::ConflictDecisionOutcome::NoGrant(
                            crate::ConflictNoGrantReason::ConflictOccupied
                        )
                    );
                    occupied = true;
                }
            }
        }
        if scene.holds(1) {
            assert!(!blocked);
            granted = true;
            break;
        }
    }
    assert!(occupied && granted);
    assert!(scene.finishes());
}

#[test]
fn restoring_a_chain_requires_an_earlier_grant_and_the_actual_leaders_exit() {
    let cars = [
        (LEFT, 0, STOP_MM, 0),
        (LEFT, 0, STOP_MM - CAR_MM - 3_000, 0),
    ];
    let mut scene = bench(chain(false, 6.5), 100, 1, &cars);
    scene.until(60_000, |s| s.holds(0) && s.holds(1)).unwrap();
    let head = scene.cars[0].vehicle;
    let leader = scene.world.conflict_reservation(head).unwrap();
    let follower = scene
        .world
        .conflict_reservation(scene.cars[1].vehicle)
        .unwrap();
    assert!(scene.world.state.conflict_platoons_valid().unwrap());
    mark(&mut scene, leader.route(), 0, PROOF);
    assert!(!scene.world.state.conflict_platoons_valid().unwrap());
    let mut state = scene.world.state.vehicle_state(head).unwrap();
    state.route_edge_index = 2;
    let later = follower.acquired_tick();
    for (progress, tick, expected) in [
        (CAR_MM - 1, later, false),
        (CAR_MM, leader.acquired_tick(), false),
        (CAR_MM, later, true),
    ] {
        state.progress_mm = progress;
        assert_eq!(
            scene.world.state.read_view().borrowed_leader_exited(
                follower.passage_range(),
                state,
                leader.passage_range(),
                Some(tick),
            ),
            Some(expected)
        );
    }
}

#[test]
fn ordinary_replacement_requires_every_gate_to_allow_passage_under_the_bound_policy() {
    use laneflow_compiler::GateProhibition;

    let phases = [
        ("red", SignalAspect::Red, 1_000),
        ("go", SignalAspect::Green, 5_000),
        ("amber", SignalAspect::Yellow, 1_000),
    ];
    for (turn, downstream, expected) in [
        (GateProhibition::OnRed, GateProhibition::None, true),
        (GateProhibition::Always, GateProhibition::None, false),
        (GateProhibition::OnRed, GateProhibition::Always, false),
    ] {
        let mut network = routes(2_550);
        network.paths[0].gates = &[0];
        network.paths[1].gates = &[0];
        network.paths[1].red = true;
        network.paths[1].prohibition = turn;
        network.paths.push(Path {
            prohibition: downstream,
            ..path("last-path", &["out", "after"], &[0])
        });
        let profiles = network.profiles.clone();
        let module = module_with_options(
            network,
            ModuleOptions {
                phases: &phases,
                ..ModuleOptions::default()
            },
        );
        let mut scene = Bench::install_profiles(compile_module(module), (), 100, 1, &profiles);
        let (borrowed, _) = scene.input_on(&["entry", "borrowed", "out", "after"], 0, 10_000, 0);
        let (ordinary, _) = scene.input_on(&["entry", "ordinary", "out", "after"], 0, 10_000, 0);
        mark(&mut scene, borrowed.route(), 0, PROOF);
        assert_eq!(
            scene.world.can_hide_borrowed_route(
                borrowed.route(),
                ordinary.route(),
                0,
                prefer_ordinary()
            ),
            expected,
            "普通机动门 {turn:?}，下游门 {downstream:?}"
        );
    }
}

#[test]
fn ordinary_replacement_must_reach_each_handoff_and_the_parking_entry_in_order() {
    use crate::{RouteHandoffOccurrence, RouteHandoffTrial};
    use laneflow_static_network::{
        BoundaryOwner,
        vehicle::{GeometryWorkLimits, HandoffOutcome},
    };

    let mut network = routes(2_550);
    network.roads = vec![("entry", -20., 0.), ("dual", 10., 90.)];
    network.parking = vec![("dual", 70.)];
    network.links.clear();
    network.paths = vec![
        path("borrowed-path", &["entry", "borrowed", "dual"], &[0]),
        path("ordinary-path", &["entry", "ordinary", "dual"], &[0]),
    ];
    let profiles = network.profiles.clone();
    let module = module_with_options(
        network,
        ModuleOptions {
            adjacent_lane: Some(("dual", "side")),
            ..ModuleOptions::default()
        },
    );
    let mut scene = Bench::install_with_handoffs(compile_module(module), (), &profiles);
    let revision = scene.world.revision();
    let relations = revision.traffic().relations();
    let lane = relations
        .lane_edge_authoring_lane(scene.edge("dual"))
        .unwrap();
    let section = relations.authoring_section(lane).unwrap();
    let windows = [2, 3].map(|source_index| RouteHandoffOccurrence {
        revision: revision.network_revision(),
        source_index,
        owner: BoundaryOwner::Section(section),
        left_index: 0,
        stations_mm: [6_000, 74_000],
    });
    let [borrowed, ordinary] = ["borrowed", "ordinary"].map(|turn| {
        RouteRegisterInput::new(["entry", turn, "dual", "side", "dual"].map(|key| scene.edge(key)))
            .with_handoffs(windows.to_vec())
    });
    let bound = scene
        .world
        .bind_route_handoffs(&ordinary, &windows)
        .unwrap();
    let borrowed = scene.world.register_route(borrowed).unwrap();
    let ordinary = scene.world.register_route(ordinary).unwrap();
    mark(&mut scene, borrowed, 0, PROOF);
    let trial = |start| RouteHandoffTrial {
        profile: scene.world.profiles().profile_set().profiles()[0].id(),
        station_window_mm: [0, 80_000],
        rear_stations_mm: [start, start + 30_000],
        speed_m_s: 1.,
        limits: GeometryWorkLimits::STANDARD,
    };
    let hide = |handoffs: &[RouteHandoffTrial], parking| {
        scene.world.can_hide_borrowed_route(
            borrowed,
            ordinary,
            0,
            RouteDisplayPreference::PreferOrdinary {
                profile: VehicleProfileOrdinal::from_raw(0),
                parking,
                handoffs,
            },
        )
    };

    // 倒序时两条轨迹各自可行，但第一条清尾时已越过第二条起点。
    let reversed = [trial(40_000), trial(5_000)];
    for (window, trial) in windows.iter().zip(&reversed) {
        let preview = scene
            .world
            .preview_route_handoff_at(&bound, window.source_index, trial)
            .unwrap();
        assert!(matches!(
            preview.report.outcome,
            HandoffOutcome::Located { .. }
        ));
    }
    assert!(!hide(&reversed, None));
    assert!(!hide(&[trial(5_000), trial(10_000)], None)); // 起点递增仍可能重叠。
    let connected = [trial(5_000), trial(35_000)];
    let spaced = [trial(5_000), trial(40_000)];
    assert!(hide(&connected, None));
    assert!(hide(&spaced, None));
    for (speed_m_s, movable) in [(0.000_99, false), (0.001, true)] {
        let mut slow = [trial(5_000), trial(40_000)];
        slow[1].speed_m_s = speed_m_s;
        assert_eq!(hide(&slow, None), movable);
    }
    // 第二次横移单独求轨迹可以成立，但清尾后的普通路段不足以容纳整车。
    let late = trial(42_000);
    assert!(matches!(
        scene
            .world
            .preview_route_handoff_at(&bound, windows[1].source_index, &late)
            .unwrap()
            .report
            .outcome,
        HandoffOutcome::Located { .. }
    ));
    assert!(!hide(&[trial(5_000), late], None));

    // 同一物理边经过两次。第二次清尾后，前杠须仍能停在 70 m 的入口。
    let park = |entry_route_occurrence| {
        Some(crate::ReserveParkingTarget::VirtualPool {
            facility: ParkingFacilityOrdinal::from_raw(0),
            entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
            entry_route_occurrence,
        })
    };
    assert!(!hide(&connected, park(2)));
    assert!(hide(&connected, park(4)));
    assert!(!hide(&spaced, park(4)));
}

#[test]
fn ordinary_replacement_must_fit_the_handoff_protection() {
    use crate::{RouteHandoffOccurrence, RouteHandoffRequest, RouteHandoffTrial};
    use laneflow_static_network::{BoundaryOwner, vehicle::GeometryWorkLimits};
    // 整段扫过在目标侧的上界为 73,869 mm。余下 6,131 mm 加上出口长度，
    // 至少要能容纳车长 4,500 mm 和最小间距 8,000 mm。
    for (outlet, fits) in [(40., true), (1., false), (6.369, true), (6.368, false)] {
        let circle = Curve {
            pivot: 0.,
            origin: [0., 0.],
            heading: 0.,
            arcs: vec![(60., 60. / std::f64::consts::TAU)],
        };
        let net = Network {
            roads: vec![("dual", -80., 0.), ("out", 0., outlet)],
            links: vec![("dual", "out")],
            turns: vec![("ring", 0., 60.)],
            paths: vec![
                path("ordinary-path", &["dual", "out"], &[]),
                path("borrowed-path", &["dual", "ring", "out"], &[]),
            ],
            streams: vec![],
            gap_ms: (8_000, 500),
            profiles: vec![Profile {
                min_gap_m: 8.,
                ..CAR
            }],
            parking: vec![],
            curves: vec![("ring", circle)],
        };
        let profiles = net.profiles.clone();
        let module = module_with_options(
            net,
            ModuleOptions {
                adjacent_lane: Some(("dual", "side")),
                ..ModuleOptions::default()
            },
        );
        let rev = compile_module(module);
        for use_ordinary in [false, true] {
            let mut scene = Bench::install_with_handoffs(rev.clone(), (), &profiles);
            let r = scene.world.revision();
            let rel = r.traffic().relations();
            let section = rel
                .authoring_section(rel.lane_edge_authoring_lane(scene.edge("dual")).unwrap())
                .unwrap();
            let window = RouteHandoffOccurrence {
                revision: r.network_revision(),
                source_index: 0,
                owner: BoundaryOwner::Section(section),
                left_index: 0,
                stations_mm: [6_000, 74_000],
            };
            let [long, short] = [
                vec!["side", "dual", "ring", "out"],
                vec!["side", "dual", "out"],
            ]
            .map(|path| {
                let edges = path.iter().map(|s| scene.edge(s)).collect::<Vec<_>>();
                scene
                    .world
                    .register_route(RouteRegisterInput::new(edges).with_handoffs(vec![window]))
                    .unwrap()
            });
            mark(&mut scene, long, 0, PROOF);
            let trial = RouteHandoffTrial {
                profile: scene.world.profiles().profile_set().profiles()[0].id(),
                station_window_mm: [0, 80_000],
                rear_stations_mm: [40_000, 70_000],
                speed_m_s: 1.,
                limits: GeometryWorkLimits::STANDARD,
            };
            let profile = VehicleProfileOrdinal::from_raw(0);
            let preference = RouteDisplayPreference::PreferOrdinary {
                profile,
                parking: None,
                handoffs: &[trial],
            };
            let hide = |scene: &Bench| {
                scene
                    .world
                    .can_hide_borrowed_route(long, short, 1, preference)
            };
            assert_eq!(hide(&scene), fits, "outlet={outlet}");
            let route = if use_ordinary { short } else { long };
            let vehicle = scene
                .world
                .spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 43_750, 1_000))
                .unwrap();
            let request = RouteHandoffRequest {
                vehicle,
                route,
                revision: window.revision,
                source_index: 0,
                station_window_mm: trial.station_window_mm,
                rear_stations_mm: trial.rear_stations_mm,
                speed_m_s: trial.speed_m_s,
                limits: trial.limits,
            };
            scene
                .world
                .step_with_route_handoffs(TickInput::new(100), &[request])
                .unwrap();
            assert_eq!(
                scene.world.vehicle_route_handoffs(vehicle).next().is_some(),
                !use_ordinary || fits
            );
            assert_eq!(hide(&scene), fits); // 拍内已有横移保护不改变静态候选。
        }
    }
}
