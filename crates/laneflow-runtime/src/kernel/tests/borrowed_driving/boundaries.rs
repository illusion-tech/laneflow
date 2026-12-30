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
fn straight_queue_beyond_the_intersection_keeps_the_last_millimetre() {
    let mut j = bus_junction();
    j.roads[3].boundary_mm[1] = 1_000;
    let t = compile(&j);
    let p = &t.paths()[1];
    assert!(p.clear_mm > p.exit_mm);
    for d in [-1, 0, 1] {
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let route = register(&mut w, &t)[1];
        // 排队前车车尾须让出通行段、后车整长和最小车距。
        let leader = w
            .spawn_vehicle(at(p, route, p.clear_mm + 4500 + 2000 + 4500 + d, 0))
            .unwrap();
        let h = spawn(&mut w, route, 0, 36_000, 0);
        w.step(TickInput::new(STEP)).unwrap();
        assert_eq!(
            w.conflict_reservation(h).is_some(),
            d >= 0,
            "queue offset={d}"
        );
        if d < 0 {
            assert_eq!(
                w.latest_conflict_decisions()[0].outcome(),
                crate::ConflictDecisionOutcome::NoGrant(
                    crate::ConflictNoGrantReason::DownstreamStorageBoundary
                )
            );
        }
        assert!(w.conflict_reservation(leader).is_none());
        let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
        for _ in 0..400 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            if w.vehicle(h).unwrap().status() == VehicleStatus::Completed {
                break;
            }
        }
        assert_eq!(w.vehicle(h).unwrap().status(), VehicleStatus::Completed);
        assert!(w.conflict_reservation(h).is_none());
        eprintln!("queue exit={} clear={} offset={d}", p.exit_mm, p.clear_mm);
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
fn minimum_rear_at_unwind_equality_requires_the_approach_until_the_exact_exit() {
    let mut j = junction();
    let Shape::Right {
        ref mut straightening_mm,
        ..
    } = j.paths[0].shape
    else {
        unreachable!()
    };
    *straightening_mm = 17_000;
    let check = |j: &Junction| {
        turn::verify(
            std::slice::from_ref(j),
            &CompileProfile::single_network_1m_stable_entities(),
            u64::MAX,
        )
    };
    let Err(turn::Failure::Adjust(needs)) = check(&j) else {
        panic!("expected a short exit")
    };
    assert_eq!(needs.len(), 1);
    let extend = |mm: u32| {
        let mut revised = j.clone();
        revised.roads[1].boundary_mm[0] -= mm as i32;
        revised.roads[1].internal_mm += mm;
        revised.roads[1].outside_mm -= mm;
        revised
    };
    let mm = u32::try_from(needs[0].need_mm).unwrap();
    assert!(matches!(check(&extend(mm-1)),Err(turn::Failure::Adjust(v)) if v[0].need_mm==1));
    let t = compile(&extend(mm));
    let p = &t.paths()[0];
    assert_eq!(p.unwind_mm, p.exit_mm + 500);
    assert!(p.clear_mm < p.exit_mm);
    let mut car = test_profiles::car("short-tail", "motor");
    let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(ref mut shape) = car.geometry
    else {
        unreachable!()
    };
    shape.rear_overhang_m = 0.5;
    let set = test_profiles::compile(MODULE, &[car]);
    for d in [-1, 0, 1] {
        for trimmed in [false, true] {
            let mut w = TrafficWorld::install(input(&t, set.clone(), 1)).unwrap();
            let route = register(&mut w, &t)[0];
            let placement = if trimmed {
                let exit = w
                    .revision()
                    .identity()
                    .ordinal(*p.maneuver_edges().last().unwrap())
                    .unwrap();
                let short = w
                    .register_route(RouteRegisterInput::new(vec![exit]))
                    .unwrap();
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    short,
                    0,
                    (4500 + d) as u32,
                    0,
                )
                .with_open_entrance()
            } else {
                at(p, route, p.exit_mm + 4500 + d, 0)
            };
            let before = w.capture_snapshot().unwrap();
            let result = w.spawn_vehicle(placement);
            if trimmed && d < 0 {
                assert!(matches!(
                    result,
                    Err(crate::SpawnError::VehicleDesign(
                        crate::VehicleDesignError::MissingApproach(_)
                    ))
                ));
                assert_eq!(w.capture_snapshot().unwrap(), before);
                continue;
            }
            let h = result.unwrap();
            assert!(w.conflict_reservation(h).is_none());
            let snap = w.capture_snapshot().unwrap();
            let mut cold = matrix::resume_with(&t, &snap, set.clone());
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
        }
    }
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
fn an_occupied_exit_can_delay_clearance_even_at_the_same_free_speed() {
    let mut j = junction();
    j.roads[3].boundary_mm[1] = 1_000;
    j.roads[3].outside_mm = 250_000;
    j.pavement.max[1] = 300_000;
    let mut signal = matrix::signal();
    signal.phases_ms = [100, 100, 20_000];
    for c in &mut signal.clearance {
        c.entry_ms = 100;
    }
    j.signal = Some(signal);
    let mut car = test_profiles::car("patient", "motor");
    car.iidm.time_headway_seconds = 60.;
    let set = test_profiles::compile(MODULE, &[car]);
    assert!(
        matches!(TrafficWorld::install(input(&compile(&j),set.clone(),1)),
        Err(crate::InstallError::Clearance(crate::ClearanceError::Progress {
            occupied_exit:true, required_mm:400, available_mm,..})) if available_mm<400)
    );
    let plan = j.signal.as_mut().unwrap();
    plan.phases_ms[2] = 250_000;
    plan.clearance[1].progress_mm = 30;
    plan.clearance[1].clear_ms = 250_000;
    let t = compile(&j);
    let p = &t.paths()[1];
    assert!(p.clear_mm > p.exit_mm);
    for queued in [false, true] {
        let mut w = TrafficWorld::install(input(&t, set.clone(), 1)).unwrap();
        let route = register(&mut w, &t)[1];
        if queued {
            // 只隔离跟车时距的影响，按此车型的独立到达边界排队。
            w.spawn_vehicle(at(p, route, p.clear_mm + 4500 + 2002 + 4500, 0))
                .unwrap();
        }
        let h = spawn(&mut w, route, 0, 36_000, 0);
        let mut cold = matrix::resume_with(&t, &w.capture_snapshot().unwrap(), set.clone());
        let mut release = None;
        for tick in 1..=2502 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            let snap = matrix::equal(&w, &cold);
            let held = w.conflict_reservation(h).is_some();
            assert_eq!(
                held,
                front(&t, 1, w.vehicle(h).unwrap()) < p.clear_mm + 4500
            );
            if tick == 1 {
                assert!(held);
            }
            if tick == 202 {
                assert_eq!(held, queued);
                cold = matrix::resume_with(&t, &snap, set.clone());
            }
            if !held && release.is_none() {
                release = Some(tick);
            }
            if release.is_some() && tick >= 202 {
                break;
            }
        }
        assert!(w.conflict_reservation(h).is_none());
        eprintln!(
            "occupied={queued} release={} deadline=2502",
            release.unwrap()
        );
    }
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
    // 重新签发也不能让声明绕过车型，尚未生成的慢车同样要检查。
    let slow_id = fleet.profiles()[0].id();
    let mixed = test_profiles::compile(MODULE, &[test_profiles::car("car", "motor"), slow]);
    let world = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let snapshot = world.capture_snapshot().unwrap();
    let next = input(&t, mixed.clone(), 3);
    assert!(matches!(
        crate::restore_lfrs(
            &crate::encode_lfrs(&snapshot), next.revision, next.profiles, next.source,
            next.config, next.execution, crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12)
        ),
        Err(crate::SnapshotRestoreError::Install(crate::InstallError::Clearance(
            crate::ClearanceError::Progress { profile, required_mm: 400, available_mm: 15, .. }
        ))) if profile == slow_id
    ));
    assert_eq!(world.capture_snapshot().unwrap(), snapshot);
    for set in [fleet.clone(), mixed] {
        assert!(matches!(
            TrafficWorld::install(input(&t, set, 1)),
            Err(crate::InstallError::Clearance(crate::ClearanceError::Progress {
                profile, required_mm: 400, available_mm: 15, ..
            })) if profile == slow_id
        ));
    }
    let mut sluggish = test_profiles::car("sluggish", "motor");
    sluggish.iidm.max_acceleration_meters_per_second_squared = 0.5;
    assert!(matches!(
        TrafficWorld::install(input(&t, test_profiles::compile(MODULE, &[sluggish]), 1)),
        Err(crate::InstallError::Clearance(
            crate::ClearanceError::Progress {
                required_mm: 400,
                available_mm: 127,
                ..
            }
        ))
    ));
    // 同一辆慢车、同一几何，按 15 mm/拍重新编制，两个门都要实际到达清空点。
    let signal = j.signal.as_mut().unwrap();
    signal.phases_ms[2] = 470_000;
    for c in &mut signal.clearance {
        c.clear_ms = 470_000;
        c.progress_mm = 15;
    }
    let mut too_fast = j.clone();
    too_fast.signal.as_mut().unwrap().clearance[1].progress_mm += 1;
    assert!(matches!(
        TrafficWorld::install(input(&compile(&too_fast), fleet.clone(), 1)),
        Err(crate::InstallError::Clearance(
            crate::ClearanceError::Progress {
                required_mm: 16,
                available_mm: 15,
                ..
            }
        ))
    ));
    let t = compile(&j);
    for i in [0, 1] {
        let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
        let route = register(&mut w, &t)[i];
        let h = spawn(&mut w, route, 0, 35_990, 150);
        let mut release = None;
        let mut cold = None;
        for tick in 1..=4_701 {
            w.step(TickInput::new(STEP)).unwrap();
            if let Some(other) = &mut cold {
                TrafficWorld::step(other, TickInput::new(STEP)).unwrap();
                matrix::equal(&w, other);
            }
            let tail = front(&t, i, w.vehicle(h).unwrap()) - 4_500;
            if tick == 450 {
                let snap = w.capture_snapshot().unwrap();
                cold = Some(matrix::resume_with(&t, &snap, fleet.clone()));
            }
            let held = w.conflict_reservation(h).is_some();
            assert_eq!(held, tail < t.paths()[i].clear_mm);
            if !held {
                assert!(w.state.clearance_windows(h).is_none());
                release = Some(tick);
                break;
            }
        }
        let tick = release.unwrap();
        assert!(tick > 450);
        eprintln!("slow path={i} release={tick} bound=4701 deadline=4950");
    }
}
