use super::*;

#[test]
fn borrowed_gap_profile_keeps_the_two_equality_rules() {
    use crate::kernel::conflict::{
        ApproachEstimate, ConflictGapOutcome, ConflictLagReference, check_gap,
    };
    let t = compile(&junction());
    let w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let [gap] = w.state.binding.policy_binding.gaps() else {
        panic!("expected one borrowed gap profile")
    };
    let lead = gap.required_lead_ms();
    let lag = gap.required_lag_ms();
    assert_eq!((lead, lag), (1_200, 1_100));
    for (elapsed, arrival, result) in [
        (lag - 1, lead + 1, ConflictGapOutcome::LagGap),
        (lag, lead, ConflictGapOutcome::LeadGap),
        (lag, lead + 1, ConflictGapOutcome::Accepted),
    ] {
        assert_eq!(
            check_gap(
                700 + elapsed,
                ConflictLagReference::ActualClear(700),
                lag,
                ApproachEstimate::Finite(arrival),
                lead
            ),
            Some(result)
        );
    }
}

#[test]
fn each_final_passage_excludes_its_last_possible_contact_and_clears_at_equality() {
    let t = compile(&bus_junction());
    let zone = &t.zones()[0];
    let fleet = fleet();
    let bus = fleet
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    for i in [0, 1] {
        let profile = [bus, 1 - bus][i];
        let length = [9_900, 4_500][i];
        let path = &t.paths()[i];
        assert_eq!(path.clear_mm, zone.end[i]);
        assert!(zone.last[i] < zone.end[i]);
        for tail in [zone.last[i], zone.end[i] - 1, zone.end[i], zone.end[i] + 1] {
            let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
            let route = register(&mut w, &t)[i];
            let before = w.capture_snapshot().unwrap();
            let head = tail + length;
            let n = path.stations_mm.partition_point(|&s| s <= head) - 1;
            let admitted = w.spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(profile),
                    route,
                    n as u32,
                    (head - path.stations_mm[n]) as u32,
                    0,
                )
                .with_open_entrance(),
            );
            if tail < zone.end[i] {
                assert_eq!(admitted, Err(crate::SpawnError::ConflictAuthorityRequired));
                assert_eq!(before, w.capture_snapshot().unwrap());
            } else {
                let h = admitted.unwrap();
                assert!(w.conflict_reservation(h).is_none());
                assert_eq!(front(&t, i, w.vehicle(h).unwrap()), head);
            }
        }
    }
}

#[test]
fn cold_install_must_not_downgrade_a_real_turn_to_ordinary() {
    let t = compile(&junction());
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let route = register(&mut w, &t)[0];
    let h = spawn(&mut w, route, 0, 35_000, 3_000);
    for _ in 0..20 {
        w.step(TickInput::new(STEP)).unwrap();
    }
    assert!(w.conflict_reservation(h).is_some());
    let snapshot = w.capture_snapshot().unwrap();
    let mut other = junction();
    other.gaps_ms[0] += 100;
    let stale = input(&compile(&other), profiles(), 1).source;
    for missing in [true, false] {
        let mut setup = input(&t, profiles(), 3);
        let origin = setup.revision.canonical_origin();
        setup.source = if missing {
            CommittedNetworkSource::Published {
                reference: PublishedLfcaReference::new(
                    "fixture://borrowed-right",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .unwrap(),
            }
        } else {
            stale.clone()
        };
        assert!(
            crate::restore_lfrs(
                &crate::encode_lfrs(&snapshot),
                setup.revision.clone(),
                setup.profiles.clone(),
                setup.source.clone(),
                setup.config,
                execution(3),
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12)
            )
            .is_err()
        );
        assert!(TrafficWorld::install(setup).is_err());
        assert_eq!(w.capture_snapshot().unwrap(), snapshot);
    }
    matrix::resume(&t, &snapshot);
}

pub(super) fn at(
    path: &turn::PathProof,
    route: RouteHandle,
    front: i64,
    speed: u32,
) -> VehicleSpawnInput {
    let n = path.stations_mm.partition_point(|&s| s <= front) - 1;
    VehicleSpawnInput::new(
        VehicleProfileOrdinal::from_raw(0),
        route,
        n as u32,
        u32::try_from(front - path.stations_mm[n]).unwrap(),
        speed,
    )
    .with_open_entrance()
}

#[test]
fn clearance_before_the_exit_keeps_the_stopping_margin() {
    let mut j = junction();
    j.roads[1].boundary_mm[0] -= 18_000;
    let t = compile(&j);
    let p = &t.paths()[0];
    let rear = p.clear_mm;
    assert!(rear + 4_504 < p.exit_mm, "C={rear}, E={}", p.exit_mm);
    let mut car = test_profiles::car("car", "motor");
    car.iidm.min_gap_meters = 0.;
    car.iidm.emergency_deceleration_meters_per_second_squared = 6.;
    let profiles = test_profiles::compile(MODULE, &[car]);
    let end_speed = 173 - 6 * 16;
    assert_eq!(end_speed, 77);
    assert_eq!((173 + end_speed) * 16 / 2, 2_000);
    for gap in [2, 3, 4] {
        let mut w = TrafficWorld::install(input_step(&t, profiles.clone(), 1, 16)).unwrap();
        let route = register(&mut w, &t)[0];
        let leader = w
            .spawn_vehicle(at(p, route, rear + 9_000 + gap, 0))
            .unwrap();
        assert!(w.conflict_reservation(leader).is_none());
        let before = w.capture_snapshot().unwrap();
        let next = w.spawn_vehicle(at(p, route, rear + 4_500, 173));
        if gap < 4 {
            assert_eq!(next, Err(crate::SpawnError::UnsafeLeader { leader }));
            assert_eq!(before, w.capture_snapshot().unwrap());
        } else {
            let tail = next.unwrap();
            let mut residual = false;
            for _ in 0..24 {
                let rear = front(&t, 0, w.vehicle(leader).unwrap()) - 4_500;
                w.step(TickInput::new(16)).unwrap();
                let follower = w.vehicle(tail).unwrap();
                residual |= follower.carry_um() != 0;
                let left = (rear - front(&t, 0, follower)) * 1_000 - i64::from(follower.carry_um());
                assert!(
                    left >= 1_000
                        + laneflow_motion_kernel::stop_distance_um(follower.speed_mm_s(), 6.)
                            as i64
                );
            }
            assert!(residual);
        }
    }
}

#[test]
fn yellow_is_retested_and_all_red_never_issues_a_grant() {
    let mut j = junction();
    j.signal = Some(matrix::signal());
    let t = compile(&j);
    for path in [0, 1] {
        for tick in [200, 249, 250] {
            let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
            let routes = register(&mut w, &t);
            for _ in 0..tick {
                w.step(TickInput::new(STEP)).unwrap();
            }
            // 新鲜摆放不能凭无法紧急停车而取得黄灯许可。
            let before = w.capture_snapshot().unwrap();
            assert_eq!(
                w.spawn_vehicle(at(&t.paths()[path], routes[path], -100, 3_000)),
                Err(crate::SpawnError::StopConstraintUnsatisfiable)
            );
            assert_eq!(before, w.capture_snapshot().unwrap());
            let car = spawn(&mut w, routes[path], 0, 35_900, 0);
            for _ in tick..450 {
                w.step(TickInput::new(STEP)).unwrap();
                assert!(front(&t, path, w.vehicle(car).unwrap()) <= 0);
                assert!(w.conflict_reservation(car).is_none());
            }
            for _ in 0..12 {
                w.step(TickInput::new(STEP)).unwrap();
            }
            assert!(w.conflict_reservation(car).is_some());
        }
        for yellow in [100, 5000] {
            let signal = j.signal.as_mut().unwrap();
            signal.phases_ms[1] = yellow;
            for c in &mut signal.clearance {
                c.entry_ms = yellow;
            }
            let t = compile(&j);
            let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
            let route = register(&mut w, &t)[path];
            for _ in 0..197 {
                w.step(TickInput::new(STEP)).unwrap();
            }
            let car = spawn(&mut w, route, 0, 35_000, 3_000);
            for _ in 197..200 {
                w.step(TickInput::new(STEP)).unwrap();
                assert!(w.conflict_reservation(car).is_none());
            }
            let v = w.vehicle(car).unwrap();
            let mm = -front(&t, path, v);
            assert!(
                mm >= 0
                    && laneflow_motion_kernel::stop_distance_um(v.speed_mm_s(), 4.5)
                        > mm as u64 * 1_000
            );
            w.step(TickInput::new(STEP)).unwrap();
            assert!(w.conflict_reservation(car).is_some());
            let window = w.state.clearance_windows(car).unwrap();
            assert_eq!(window.original.deadline_ms, 40_000 + u64::from(yellow));
        }
    }
}

#[test]
fn partial_clearance_does_not_release_the_other_zone() {
    let mut j = junction();
    j.roads.extend([
        road(4, [-20_000, -30_000], Heading::North),
        road(5, [-20_000, 30_000], Heading::North),
    ]);
    j.paths.push(Movement {
        entry: 4,
        exit: 5,
        ..j.paths[1]
    });
    let t = compile(&j);
    assert_eq!(t.zones().len(), 2);
    let mut cut = [0, 1].map(|i| t.zones()[i].end[0]);
    cut.sort();
    assert!(cut[1] > cut[0] + 500);
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let paths = register(&mut w, &t);
    let car = spawn(&mut w, paths[0], 0, 35_000, 4_000);
    let mut checked = false;
    for _ in 0..300 {
        w.step(TickInput::new(STEP)).unwrap();
        let tail = front(&t, 0, w.vehicle(car).unwrap()) - 4_500;
        if tail >= cut[1] {
            assert!(checked && w.conflict_reservation(car).is_none());
            return;
        }
        if tail >= cut[0] {
            assert!(w.conflict_reservation(car).is_some());
            if !checked {
                let snapshot = w.capture_snapshot().unwrap();
                let mut cold = matrix::resume(&t, &snapshot);
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &cold);
                checked = true;
            }
        }
    }
    panic!("missing second release");
}

#[test]
fn fast_outlet_and_a_whole_intermediate_edge_in_one_step() {
    let mut j = junction();
    j.roads[1].internal_mm = 500;
    j.roads[1].speed_mm_s = 6_000;
    j.speed_margin_mm_s = 1_200;
    let original = compile(&j);
    let end = &original.paths()[0];
    let Shape::Right {
        straightening_mm, ..
    } = &mut j.paths[0].shape
    else {
        unreachable!()
    };
    *straightening_mm = (end.exit_mm - end.unwind_mm) as u32;
    let t = compile(&j);
    let path = &t.paths()[0];
    assert_eq!(path.exit_mm, path.unwind_mm);
    let setup = input_step(&t, profiles(), 1, 200);
    let mut w = TrafficWorld::install(setup).unwrap();
    let route = register(&mut w, &t)[0];
    let h = spawn(&mut w, route, 0, 34_000, 5_000);
    let mut straddled = false;
    let mut skipped = false;
    let exit = path.stations_mm.binary_search(&path.exit_mm).unwrap();
    assert_eq!(path.exit_mm - path.stations_mm[exit - 1], 500);
    for _ in 0..250 {
        let old = w.vehicle(h).unwrap();
        w.step(TickInput::new(200)).unwrap();
        let v = w.vehicle(h).unwrap();
        let pos = front(&t, 0, v);
        skipped |=
            (old.route_edge_index() as usize) < exit - 1 && v.route_edge_index() as usize >= exit;
        if pos >= path.exit_mm && pos - 3_750 < path.unwind_mm {
            straddled = true;
            assert!(v.speed_mm_s() <= 6_000);
            let travel = (pos - front(&t, 0, old)) * 1000 + i64::from(v.carry_um())
                - i64::from(old.carry_um());
            assert!(travel < 8_000 * 200);
        }
        if v.status() == VehicleStatus::Completed {
            break;
        }
    }
    assert!(
        skipped && straddled,
        "skipped={skipped}, straddled={straddled}"
    );
    j.roads[1].speed_mm_s = 8_000;
    assert!(matches!(
        turn::verify(
            &[j],
            &CompileProfile::single_network_1m_stable_entities(),
            u64::MAX
        ),
        Err(turn::Failure::Speed(0, _, 8_000))
    ));
}

#[test]
fn an_author_progress_claim_cannot_prove_a_slow_profile_clears_in_time() {
    let mut j = junction();
    j.signal = Some(matrix::signal());
    let t = compile(&j);
    let mut slow = test_profiles::car("slow", "motor");
    slow.iidm.desired_speed_meters_per_second = 0.15;
    let fleet = test_profiles::compile(MODULE, &[slow]);
    let mut changed = input(&t, profiles(), 1);
    changed.profiles = fleet.clone();
    assert!(matches!(
        TrafficWorld::install(changed),
        Err(crate::InstallError::Clearance(
            crate::ClearanceError::Missing { .. }
        ))
    ));
    // 故意在隔离夹具里为慢车套用不成立的声明。生产入口不能从声明签发这种依据。
    let mut w = TrafficWorld::install(input(&t, fleet, 1)).unwrap();
    let route = register(&mut w, &t)[0];
    let h = spawn(&mut w, route, 0, 35_990, 150);
    for _ in 0..449 {
        w.step(TickInput::new(STEP)).unwrap();
    }
    let snapshot = w.capture_snapshot().unwrap();
    let cursor = w.event_cursor();
    let binding = w.world_binding();
    let held = w.conflict_reservation(h).unwrap();
    assert_eq!(
        w.step(TickInput::new(STEP)).unwrap_err(),
        crate::StepError::ClearanceDeadline(h)
    );
    assert_eq!(w.event_cursor(), cursor);
    assert_eq!(w.world_binding(), binding);
    assert_eq!(w.conflict_reservation(h), Some(held));
    assert_eq!(w.capture_snapshot().unwrap(), snapshot);
}
