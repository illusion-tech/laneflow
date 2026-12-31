//! 绑定按门覆盖全部通行段和可进入类别，配时只覆盖静态可达的车型。
use super::*;

#[test]
fn commit_rechecks_signal_gates_against_the_delivered_source() {
    let a = Plan::new(None, 4_000, 4_900, true);
    let b = Plan::new(Some(&a), 5_000, 4_900, true);
    let mut scene = a.scene(4_000);
    scene.place((ORDINARY, 0, 19_000, 10_000));
    for _ in 0..12 {
        scene.step();
    }
    let mut tx = begin(&mut scene, &b, 3_900).unwrap();
    scene.step();
    tx.pump(&mut scene.world).unwrap();
    // 清空时间声明不再进入世界派生表。篡改目标门表仍须在提交边界检出。
    tx.omit_gate_for_test();
    let original = scene.world.capture_snapshot().unwrap();
    assert_eq!(
        tx.commit(&mut scene.world).unwrap_err(),
        crate::CutoverError::ConflictRevalidationFailed
    );
    assert_eq!(scene.world.capture_snapshot().unwrap(), original);
    let valid = begin(&mut scene, &b, 3_800).unwrap();
    let _ = valid.commit(&mut scene.world).unwrap();
    let snap = scene.world.capture_snapshot().unwrap();
    cross_edge_gap::reload(&scene, &snap).unwrap();
}

#[test]
fn two_borrowed_paths_must_be_peers_even_under_the_same_signal() {
    use laneflow_compiler::{DiagnosticPayload, PolicyViolation};
    let phases = [
        ("go", SignalAspect::Green, 5_000),
        ("amber", SignalAspect::Yellow, 1_000),
        ("red", SignalAspect::Red, 4_000),
    ];
    // 两条借道共用灯组和冲突区。互让必有一侧不满足编制器要求的严格优先级。
    for (left, right, priorities) in [
        (false, false, [1, 1]),
        (true, true, [1, 2]),
        (true, true, [2, 1]),
        (true, true, [1, 1]),
        (true, false, [1, 2]),
        (false, true, [2, 1]),
        (false, false, [1, 2]),
    ] {
        let plan = Plan::try_with_phases(None, &phases, 0, left, |n| {
            n.streams[0].priority = Some(priorities[0]);
            let peer = &mut n.streams[1];
            peer.borrowed = true;
            peer.priority = Some(priorities[1]);
            peer.gap_profile = "peer-gap";
            if right {
                peer.yields = &["loan"];
            }
        });
        if left && right {
            let Err(diagnostics) = plan else {
                panic!("互让不应通过编制");
            };
            assert!(diagnostics.diagnostics().iter().any(|d| matches!(
                d.payload(),
                DiagnosticPayload::InvalidPolicy {
                    violation: PolicyViolation::YieldPriority,
                    ..
                }
            )));
            continue;
        }
        // 按优先级单向让行可以通过通用编制，但借道双方仍须同级。
        let installed = TrafficWorld::install(plan.unwrap().certified(3_000));
        if left || right || priorities[0] != priorities[1] {
            assert!(matches!(
                installed,
                Err(InstallError::Clearance(ClearanceError::Policy))
            ));
        } else {
            installed.unwrap();
        }
    }
}

#[test]
fn every_ordinary_gate_class_outranks_the_loan_even_in_other_zones() {
    for (priority, idle) in [(1, None), (0, None), (-5, None), (1, Some(0))] {
        let plan = Plan::build(None, 4_000, 0, true, |n| {
            n.roads.extend([("v-in", -30., 0.), ("v-out", 0., 40.)]);
            n.links.push(("v-in", "v-out"));
            n.paths.push(path("v-path", &["v-in", "v-out"], &[0]));
            n.streams[1].priority = Some(10);
            n.streams.extend([
                Stream {
                    priority: Some(priority),
                    idle_priority: idle,
                    gap_profile: "ordinary-gap",
                    ..stream(
                        "extra",
                        "main-path",
                        "extra",
                        ((1, 6.), (1, 8.)),
                        &["cross"],
                    )
                },
                Stream {
                    priority: Some(20),
                    ..stream("cross", "v-path", "extra", ((1, 0.5), (1, 4.)), &[])
                },
            ]);
            n.gap_ms = (0, 0);
        });
        // 第二个冲突区没有来车，仍然会影响本门的排序。闲置类别没有对应车型。
        if priority <= 0 || idle.is_some() {
            assert!(matches!(
                TrafficWorld::install(plan.certified(3_000)),
                Err(InstallError::Clearance(ClearanceError::Policy))
            ));
            continue;
        }
        for ordinary in [0, 1] {
            let mut scene = plan.scene(3_000);
            for i in 0..2 {
                let route = if i == ordinary { ORDINARY } else { BORROWED };
                let (input, stations) = scene.input_on(route, 0, 30_000, 0);
                let vehicle = scene.world.spawn_vehicle(input).unwrap();
                scene.cars.push(Placed { vehicle, stations });
            }
            for _ in 0..10 {
                scene.step();
                if scene.holds(0) || scene.holds(1) {
                    break;
                }
            }
            assert!(scene.holds(ordinary));
            assert!(!scene.holds(1 - ordinary));
        }
    }
}

#[test]
fn only_an_enterable_gate_needs_a_yellow_window() {
    let phases = [
        ("go", SignalAspect::Green, 5_000),
        ("red", SignalAspect::Red, 4_000),
    ];
    for prohibited in [false, true] {
        let plan = Plan::try_with_phases(None, &phases, 0, true, |n| {
            n.paths[0].red = false;
            if prohibited {
                n.paths[1].prohibition = laneflow_compiler::GateProhibition::Always;
            }
        })
        .unwrap();
        let result = TrafficWorld::install(plan.certified(3_000));
        if prohibited {
            result.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(InstallError::Clearance(ClearanceError::PhaseWindow { gate, phase }))
                    if plan.revision.traffic().relations().maneuver_gate(gate).unwrap().path()
                        == plan.path("main-in")
                        && plan.revision.traffic().relations().phase_duration_ms(phase) == Some(5_000)
            ));
        }
    }
}

#[test]
fn the_speed_margin_includes_vehicles_approaching_a_prohibited_gate() {
    let plan = Plan::build(None, 4_000, 0, true, |network| {
        network.paths[0].prohibition = laneflow_compiler::GateProhibition::Always;
    });
    let mut scene = plan.scene(3_000);
    scene.place((BORROWED, 0, 10_000, 0));
    let path = plan.path("loan-in");
    for (step, expected) in [(100, 400), (125, 500)] {
        assert_eq!(
            crate::kernel::clearance::TurnBinding::speed_margin_mm_s(
                &plan.revision,
                scene.world.profiles(),
                step,
                path,
                STEERING,
            ),
            expected
        );
    }
}

#[test]
fn a_statically_excluded_profile_needs_no_timing_evidence() {
    let plan = Plan::new(None, 4_000, 0, true);
    let scene = plan.scene(3_000);
    let snapshot = crate::encode_lfrs(&scene.world.capture_snapshot().unwrap());
    let old = plan.input().profiles.profiles()[0].id();
    let wide = Profile {
        width_m: 2.1,
        ..CAR
    };
    let profiles = if checked_profiles(&[CAR, CAR]).profiles()[0].id() == old {
        [CAR, wide]
    } else {
        [wide, CAR]
    };
    let mut input = plan.certified(3_000);
    input.profiles = checked_profiles(&profiles);
    crate::restore_lfrs(
        &snapshot,
        scene.world.revision(),
        input.profiles.clone(),
        input.source.clone(),
        scene.world.config(),
        input.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .unwrap()
    .into_world()
    .verify_clearance_timing()
    .unwrap();
    let wide = input
        .profiles
        .profiles()
        .iter()
        .position(|p| p.id() != old)
        .unwrap();
    let mut s = Scene {
        world: TrafficWorld::install(input).unwrap(),
        layout: (),
        cars: Vec::new(),
    };
    for route in [ORDINARY, BORROWED] {
        let (car, _) = s.input_on(route, u32::try_from(wide).unwrap(), 10_000, 0);
        assert!(matches!(
            s.world.spawn_vehicle(car),
            Err(crate::SpawnError::VehicleDesign(
                crate::VehicleDesignError::Outside { .. }
            ))
        ));
    }
}
