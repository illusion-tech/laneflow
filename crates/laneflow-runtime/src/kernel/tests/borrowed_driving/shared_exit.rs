//! 出口按后车本次出现交接，前车不需要保留到来路径。
use super::*;

pub(super) fn merge() -> Junction {
    let mut j = junction();
    j.roads.pop();
    j.roads[2] = road(3, [30_000, 0], Heading::West);
    j.paths[1].exit = 1;
    j
}

pub(super) fn alternatives() -> Junction {
    let mut j = junction();
    j.roads.truncate(2);
    j.paths[1] = Movement {
        shape: Shape::OrdinaryRight {
            radius_mm: 16_000,
            transition_mm: 4_000,
        },
        ..j.paths[0]
    };
    j
}

#[test]
fn merge_from_different_entries_preserves_priority_and_exclusion() {
    for (paths, starts) in [
        ([0, 1], [32_000; 2]),
        ([1, 0], [32_000; 2]),
        ([0, 1], [34_000, 6_000]),
    ] {
        matrix::drive(merge(), paths, starts);
    }
}

#[test]
fn ordinary_alternative_keeps_its_own_curve_and_role() {
    use crate::RouteDisplayPreference::{PreferOrdinary, ShowAll};
    let preference = PreferOrdinary {
        profile: VehicleProfileOrdinal::from_raw(0),
        parking: None,
        handoffs: &[],
    };
    for (j, hide) in [(merge(), false), (alternatives(), true)] {
        let t = compile(&j);
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let r = register(&mut w, &t);
        assert!(t.paths()[0].steering.is_some());
        assert!(t.paths()[1].steering.is_none());
        if hide {
            assert_ne!(t.paths()[0].exit_mm, t.paths()[1].exit_mm);
            assert!(!t.paths()[1].correspondence.is_empty());
        }
        eprintln!("merge same_entry={hide} zones={:?}", t.zones());
        let saved = w.capture_snapshot().unwrap();
        assert_eq!(w.can_hide_borrowed_route(r[0], r[1], 0, preference), hide);
        assert!(!w.can_hide_borrowed_route(r[0], r[1], 0, ShowAll));
        assert!(!w.can_hide_borrowed_route(r[0], r[1], 1, preference));
        assert!(!w.can_hide_borrowed_route(r[1], r[0], 0, preference));
        assert_eq!(w.capture_snapshot().unwrap(), saved);
    }
    for paths in [[0, 1], [1, 0]] {
        matrix::drive(alternatives(), paths, [32_000, 20_000]);
    }
}

// 实际越门并走到目标位置，保留原预约、释放、事件与游标。另造低速恢复样本，
// 不伪造预约或移动出口。每份样本都通过 LFRS 和全新的共享修订读回。
fn at_exit(t: &Trial, offset: i64) -> crate::CapturedSnapshot {
    let mut w = TrafficWorld::install(input(t, shared_entry::zero_gap(), 1)).unwrap();
    let p = &t.paths()[1];
    let r = register(&mut w, t)[1];
    let head = p.exit_mm + 4_500 + offset;
    let start = -(-head).rem_euclid(500);
    let car = w.spawn_vehicle(boundaries::at(p, r, start, 5_000)).unwrap();
    for _ in 0..(head - start) / 500 {
        w.step(TickInput::new(STEP)).unwrap();
    }
    let v = w.vehicle(car).unwrap();
    assert_eq!((front(t, 1, v), v.carry_um()), (head, 0));
    assert_eq!(
        w.conflict_reservation(car).is_some(),
        head - 4_500 < p.clear_mm
    );
    let mut snapshot = w.capture_snapshot().unwrap();
    snapshot.vehicles[0].speed_mm_s = 0;
    snapshot
}

pub(super) fn lead(w: &mut TrafficWorld, t: &Trial, from: usize, head: i64) -> VehicleSpawnInput {
    if from < 2 {
        let p = &t.paths()[from];
        return boundaries::at(p, register(w, t)[from], p.exit_mm + head, 0);
    }
    let edge = *t.paths()[1].maneuver_edges().last().unwrap();
    let exit = w.revision().identity().ordinal(edge).unwrap();
    let r = w
        .register_route(RouteRegisterInput::new(vec![exit]))
        .unwrap();
    VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), r, 0, head as u32, 0)
        .with_open_entrance()
}

#[test]
fn exit_spacing_tracks_the_follower_rear_not_the_leader_history() {
    let t = compile(&merge());
    for offset in [-1, 0, 1] {
        let start = at_exit(&t, offset);
        for from in 0..3 {
            for gap in [0, 1, 2, 3, 4] {
                let mut w = matrix::resume_with(&t, &start, shared_entry::zero_gap());
                let follower = w.state.committed.live_order[0];
                let car = lead(&mut w, &t, from, 9_000 + offset + gap);
                let before = w.capture_snapshot().unwrap();
                let result = w.spawn_vehicle(car);
                // 差 1 mm 清空时，除了局部跟车，还要为尚未释放的预约留出
                // 最后 1 mm 和静止起步的 2 mm。不能靠前车下拍前进补足。
                if offset < 0 && gap < 3 {
                    assert_eq!(result, Err(crate::SpawnError::UnsafeFollower { follower }));
                    assert_eq!(w.capture_snapshot().unwrap(), before);
                    continue;
                }
                let leader = result.unwrap_or_else(|err| panic!("{offset} {from} {gap}: {err:?}"));
                if from == 2 {
                    // 前车只剩出口边。普通后车差 1 mm 清尾时仍要看到它。
                    shared_entry::assert_gap_work(&w, if offset < 0 { (2, 1) } else { (0, 0) });
                }
                let saved = w.capture_snapshot().unwrap();
                let mut cold = matrix::resume_with(&t, &saved, shared_entry::zero_gap());
                if offset < 0 && gap == 3 {
                    let mut bad = saved.clone();
                    bad.vehicles
                        .iter_mut()
                        .find(|v| v.progress_mm == 4499)
                        .unwrap()
                        .speed_mm_s = 173;
                    let x = input(&t, shared_entry::zero_gap(), 3);
                    let failed = crate::restore_lfrs(
                        &crate::encode_lfrs(&bad),
                        x.revision,
                        x.profiles,
                        x.source,
                        x.config,
                        x.execution,
                        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
                    );
                    assert!(matches!(
                        failed,
                        Err(crate::SnapshotRestoreError::Vehicle {
                            error: crate::SpawnError::VehicleDesign(
                                crate::VehicleDesignError::BorrowedGap {
                                    gap_mm: 3,
                                    carry_um: 0,
                                    ..
                                }
                            ),
                            ..
                        })
                    ));
                }
                for _ in 0..12 {
                    let tail = i64::from(w.vehicle(leader).unwrap().progress_mm()) - 4_500;
                    let old = w.vehicle(follower).unwrap().progress_mm();
                    w.step(TickInput::new(STEP)).unwrap();
                    cold.step(TickInput::new(STEP)).unwrap();
                    matrix::equal(&w, &cold);
                    if old < 4_500 {
                        let v = w.vehicle(follower).unwrap();
                        let left =
                            (tail - i64::from(v.progress_mm())) * 1_000 - i64::from(v.carry_um());
                        assert!(
                            left >= 1_000
                                + laneflow_motion_kernel::stop_distance_um(v.speed_mm_s(), 6.)
                                    as i64
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn the_local_gap_and_clearance_space_are_separate_requirements() {
    let t = compile(&merge());
    for offset in [-1, 0, 1] {
        let start = at_exit(&t, offset);
        for (speed, carry, required) in [(0, 0, 1), (0, 1, 2), (173, 0, 4), (173, 999, 5)] {
            let mut sample = start.clone();
            sample.vehicles[0].speed_mm_s = speed;
            sample.vehicles[0].carry_um = carry;
            let mut w = matrix::resume_with(&t, &sample, shared_entry::zero_gap());
            let car = lead(&mut w, &t, 2, 9_000 + offset + 20);
            let h = w.spawn_vehicle(car).unwrap();
            let mut candidate = w.vehicle(h).unwrap();
            // 单独调用放入、替换共同的净距检查。车身近端取不同测试位置，
            // 不在世界里提交会堵住预约的车辆。
            for gap in 0..=5 {
                candidate.progress_mm = (9_000 + offset + gap) as u32;
                let checked = w.state.check_borrowed_neighbors(candidate, None);
                if offset < 0 && gap < required {
                    assert!(
                        matches!(checked, Err(crate::VehicleDesignError::BorrowedGap {
                        gap_mm, carry_um, ..
                    }) if gap_mm == gap && carry_um == carry)
                    );
                } else {
                    checked.unwrap();
                }
            }
        }
    }
}

#[test]
fn sharing_a_future_exit_leaves_the_ordinary_approach_unchanged() {
    let t = compile(&merge());
    let mut w = TrafficWorld::install(input(&t, shared_entry::zero_gap(), 1)).unwrap();
    let r = register(&mut w, &t)[1];
    for head in [-1_000, -5_500] {
        w.spawn_vehicle(boundaries::at(&t.paths()[1], r, head, 0))
            .unwrap();
    }
    let mut cold =
        matrix::resume_with(&t, &w.capture_snapshot().unwrap(), shared_entry::zero_gap());
    for _ in 0..12 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
    }
    let separate = compile(&junction());
    let start = at_exit(&separate, -1);
    let mut w = matrix::resume_with(&separate, &start, shared_entry::zero_gap());
    let car = lead(&mut w, &separate, 1, 8_999);
    w.spawn_vehicle(car).unwrap();
    w.capture_snapshot().unwrap();
}

#[test]
fn cutover_rechecks_the_margin_before_and_after_a_merge() {
    let mut j = merge();
    let a = compile(&j);
    j.gaps_ms[0] += 100;
    let b = compile(&j);
    let diff = b.diff_from(&a).unwrap();
    for offset in [-20, -1, 0, 1] {
        let start = at_exit(&a, offset);
        let mut w = matrix::resume_with(&a, &start, shared_entry::zero_gap());
        let car = lead(
            &mut w,
            &a,
            2,
            9_000 + offset.max(0) + if offset < 0 { 2 } else { 0 },
        );
        w.spawn_vehicle(car).unwrap();
        let mut tx =
            revisions::prepare_input(&mut w, input(&b, shared_entry::zero_gap(), 3), &diff)
                .unwrap();
        w.step(TickInput::new(STEP)).unwrap();
        tx.pump(&mut w).unwrap();
        let _events = tx.commit(&mut w).unwrap();
        let mut cold =
            matrix::resume_with(&b, &w.capture_snapshot().unwrap(), shared_entry::zero_gap());
        for _ in 0..300 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            if w.state
                .committed
                .live_order
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
            {
                break;
            }
        }
        assert!(
            w.state
                .committed
                .live_order
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        );
        assert!(w.state.conflict_read().committed_reservations().is_empty());
        assert!(w.state.conflict_read().duties().is_empty());
    }
}

#[test]
fn ordinary_candidate_must_fit_the_actual_bus_as_well_as_the_car() {
    let mut j = bus_junction();
    j.roads.truncate(2);
    j.paths[1].entry = 0;
    j.paths[1].exit = 1;
    j.paths[1].shape = Shape::OrdinaryRight {
        radius_mm: 28_000,
        transition_mm: 10_000,
    };
    let t = compile(&j);
    let fleet = fleet();
    let bus = fleet
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let mut w = TrafficWorld::install(input(&t, fleet, 1)).unwrap();
    let r = register(&mut w, &t);
    for (profile, hide) in [(1 - bus, true), (bus, false)] {
        let choice = crate::RouteDisplayPreference::PreferOrdinary {
            profile: VehicleProfileOrdinal::from_raw(profile),
            parking: None,
            handoffs: &[],
        };
        assert_eq!(w.can_hide_borrowed_route(r[0], r[1], 0, choice), hide);
    }
    let car = spawn(&mut w, r[0], bus, 24_000, 0);
    assert_eq!(w.vehicle(car).unwrap().length_mm(), 9_900);
    for _ in 0..600 {
        w.step(TickInput::new(STEP)).unwrap();
        if w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            return;
        }
    }
    panic!("explicit bus route did not drain");
}

#[test]
fn ordinary_alternative_requires_the_entire_target_handoff_protection() {
    use crate::{RouteHandoffOccurrence, RouteHandoffRequest, RouteHandoffTrial};
    use laneflow_static_network::{BoundaryOwner, vehicle::GeometryWorkLimits};
    for (length, fits, approaching) in [
        (80_000, true, None),
        (60_369, true, None),
        (60_368, false, None),
        (60_369, true, Some(0)),
        (60_369, true, Some(1)),
        (60_368, false, Some(0)),
    ] {
        let mut j = alternatives();
        j.pavement.min[0] = -130_000;
        j.roads.push(road(2, [-30_000, 3_500], Heading::West));
        j.paths.push(Movement {
            exit: 2,
            ..j.paths[0]
        });
        for r in &mut j.roads[1..] {
            r.outside_mm = length;
        }
        j.accesses.push(turn::Access {
            sides: vec![(2, 15_000, 55_000), (1, 15_000, 55_000)],
            trace: Rectangle {
                min: [-85_000, -100],
                max: [-45_000, 3_600],
            },
            parking: false,
        });
        j.crossing = Some(0);
        if approaching.is_some() {
            // 三条机动、同一进口、两条共用出口，保留真实横移许可。时间声明缺席。
            let mut plan = matrix::signal();
            plan.path_groups.push((0, 0));
            plan.controllers[0].phases_ms = [3000, 1000, 100];
            plan.clearance.clear();
            j.signal = Some(plan);
        }
        let t = compile(&j);
        let setup = revisions::handoff_input(input(&t, profiles(), 1));
        let mut w = TrafficWorld::install(setup).unwrap();
        let root = w.revision();
        let relations = root.traffic().relations();
        let ordinal = |id| root.identity().ordinal(id).unwrap();
        let source = ordinal(*t.paths()[0].route_edges().last().unwrap());
        let target = ordinal(*t.paths()[2].route_edges().last().unwrap());
        let source_index = t.paths()[0].route_edges().len() as u32 - 1;
        let lane = relations.lane_edge_authoring_lane(source).unwrap();
        let section = relations.authoring_section(lane).unwrap();
        let window = RouteHandoffOccurrence {
            revision: root.network_revision(),
            source_index,
            owner: BoundaryOwner::Section(section),
            left_index: 0,
            stations_mm: [16_000, 54_500],
        };
        let routes = [0, 1].map(|i| {
            let mut edges = t.paths()[i]
                .route_edges()
                .iter()
                .copied()
                .map(ordinal)
                .collect::<Vec<_>>();
            assert_eq!(edges[source_index as usize], source);
            edges.push(target);
            w.register_route(RouteRegisterInput::new(edges).with_handoffs(vec![window]))
                .unwrap()
        });
        let trial = RouteHandoffTrial {
            profile: w.profiles().profile_set().profiles()[0].id(),
            station_window_mm: [15_000, 55_000],
            rear_stations_mm: [20_000, 50_000],
            speed_m_s: 1.,
            limits: GeometryWorkLimits::STANDARD,
        };
        let profile = VehicleProfileOrdinal::from_raw(0);
        let prefer = |trials: &[RouteHandoffTrial]| {
            w.can_hide_borrowed_route(
                routes[0],
                routes[1],
                0,
                crate::RouteDisplayPreference::PreferOrdinary {
                    profile,
                    parking: None,
                    handoffs: trials,
                },
            )
        };
        assert!(!prefer(&[]));
        let hide = prefer(std::slice::from_ref(&trial));
        let route = routes[1];
        let vehicle = w
            .spawn_vehicle(
                VehicleSpawnInput::new(profile, route, source_index, 23_750, 1_000)
                    .with_open_entrance(),
            )
            .unwrap();
        let request = RouteHandoffRequest {
            vehicle,
            route,
            revision: window.revision,
            source_index,
            station_window_mm: trial.station_window_mm,
            rear_stations_mm: trial.rear_stations_mm,
            speed_m_s: trial.speed_m_s,
            limits: trial.limits,
        };
        let incoming = approaching.map(|i| {
            let route = register(&mut w, &t)[i];
            spawn(&mut w, route, 0, 36_000, 0)
        });
        w.step_with_route_handoffs(TickInput::new(STEP), &[request])
            .unwrap();
        let active = w.vehicle_route_handoffs(vehicle).next().is_some();
        eprintln!("swept length={length} hide={hide} active={active}");
        assert_eq!((hide, active), (fits, fits));
        let Some(car) = incoming else { continue };
        let i = approaching.unwrap();
        assert!(w.conflict_reservation(car).is_some());
        let resume = |w: &TrafficWorld| {
            matrix::resume_input(
                &w.capture_snapshot().unwrap(),
                revisions::handoff_input(input(&t, profiles(), 3)),
            )
        };
        let mut cold = resume(&w);
        let (mut overdue, mut released, mut front_moved) = (false, false, false);
        for tick in 2..=1000 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            let lateral = w.vehicle_route_handoffs(vehicle).next();
            if !front_moved && lateral.as_ref().is_some_and(|h| h.front_handed_off) {
                front_moved = true;
                cold = resume(&w);
            }
            if tick == 34 && fits {
                // 独立细分使剩余外包多出 86 毫米，完整扫过仍能证明下游恰好放得下。
                let held = &w.state.committed.handoffs[0].protections;
                assert!(
                    held.iter()
                        .any(|p| p.role == 2 && p.edge == target && p.end_mm == 53_956)
                );
                assert!(held.iter().any(|p| p.role == 4
                    && p.edge == target
                    && p.start_mm == 53_869
                    && p.end_mm == length));
                cold = resume(&w);
            }
            if tick == 41 {
                assert_eq!(lateral.is_some(), fits);
                assert_eq!(w.clearance_overrun(car).unwrap().deadline_ms, 4100);
                assert!(w.conflict_reservation(car).is_some());
                cold = resume(&w);
            }
            for event in w.latest_clearance_events() {
                assert_eq!(event.observation.vehicle, car);
                match event.kind {
                    crate::ClearanceEventKind::Overdue => {
                        assert_eq!(tick, 41);
                        assert!(!overdue);
                        overdue = true;
                    }
                    crate::ClearanceEventKind::ClearedLate => {
                        assert!(overdue && !released);
                        assert!(
                            front(&t, i, w.vehicle(car).unwrap()) >= t.paths()[i].clear_mm + 4500
                        );
                        assert!(w.conflict_reservation(car).is_none());
                        eprintln!(
                            "shared handoff length={length} stream={i} active={active} release={tick}"
                        );
                        released = true;
                    }
                }
            }
            if !fits && tick == 600 {
                // 无法换道的前车必须停在源边，清空路口并不保证这条队列能自行消散。
                let lead = w.vehicle(vehicle).unwrap();
                let follower = w.vehicle(car).unwrap();
                assert!(released && !front_moved && lateral.is_none());
                assert_eq!(lead.route_edge_index(), source_index);
                assert_eq!(lead.status(), VehicleStatus::Active);
                assert_eq!(follower.status(), VehicleStatus::Active);
                assert_eq!((lead.speed_mm_s(), follower.speed_mm_s()), (0, 0));
                assert!(lead.progress_mm() <= length);
                assert!(follower.progress_mm() + 4_500 + 2_000 <= lead.progress_mm());
                assert!(w.state.conflict_read().committed_reservations().is_empty());
                assert!(w.state.conflict_read().duties().is_empty());
                eprintln!(
                    "shared blocked length={length} lead={} follower={} removal={tick}",
                    lead.progress_mm(),
                    follower.progress_mm()
                );
                w.despawn_vehicle(vehicle).unwrap();
                cold.despawn_vehicle(vehicle).unwrap();
                matrix::equal(&w, &cold);
                cold = resume(&w);
            }
            if released
                && w.vehicle(car).unwrap().status() == VehicleStatus::Completed
                && if fits {
                    w.vehicle(vehicle).unwrap().status() == VehicleStatus::Completed
                } else {
                    w.vehicle(vehicle).is_none()
                }
            {
                assert!(w.vehicle_route_handoffs(vehicle).next().is_none());
                eprintln!("shared drained length={length} stream={i} active={active} tick={tick}");
                assert_eq!(front_moved, fits);
                assert!(w.state.conflict_read().committed_reservations().is_empty());
                assert!(w.state.conflict_read().duties().is_empty());
                break;
            }
            assert!(tick < 1000);
        }
    }
}

#[test]
fn ordinary_leader_straddling_the_seam_is_measured_from_its_near_end() {
    let t = compile(&merge());
    let p = &t.paths()[1];
    for delta in [-1, 1] {
        let start = at_exit(&t, delta - 4_500);
        let mut w = matrix::resume_with(&t, &start, shared_entry::zero_gap());
        let r = register(&mut w, &t)[1];
        let h = w.spawn_vehicle(boundaries::at(p, r, -10_000, 0)).unwrap();
        for gap in [0, 1] {
            let mut candidate = w.vehicle(h).unwrap();
            let at = p.exit_mm + delta - 4_500 - gap;
            let n = p.stations_mm.partition_point(|&s| s <= at) - 1;
            candidate.route_edge_index = n as u32;
            candidate.progress_mm = (at - p.stations_mm[n]) as u32;
            let checked = w.state.check_borrowed_neighbors(candidate, None);
            if delta > 0 && gap == 0 {
                assert!(matches!(
                    checked,
                    Err(crate::VehicleDesignError::BorrowedGap { gap_mm: 0, .. })
                ));
            } else {
                checked.unwrap();
            }
        }
    }
}
