//! 第二次经过 A 后在 B 直行。只有无关的来路可从停车路线中裁去。
use super::*;
use laneflow_static_contract::ParkingFacilityOrdinal;

fn layout(late: bool, all_red: u32, shift: u32) -> Junction {
    let mut j = circuit();
    j.roads[1].boundary_mm[0] -= shift as i32;
    for i in [1, 4] {
        j.roads[i].outside_mm -= shift;
    }
    j.roads.push(Road {
        junction: 2,
        outside_mm: 80_000,
        ..road(20, [-150_000, 0], Heading::West)
    });
    j.paths.push(Movement {
        entry: 4,
        exit: 16,
        ..j.paths[1]
    });
    j.accesses.push(turn::Access {
        sides: vec![(16, 20_000, 50_000)],
        parking: true,
        trace: Rectangle {
            min: [-200_000, -150],
            max: [-170_000, 150],
        },
    });
    let point = |front_mm| turn::ParkingPoint {
        access: 0,
        front_mm,
    };
    j.parking = Some(turn::ParkingPool {
        capacity: 2,
        entries: vec![point(30_000)],
        exits: vec![point(48_000)],
    });
    if late {
        j.roads.extend([
            road(21, [-46_000, -30_000], Heading::North),
            road(22, [-46_000, 30_000], Heading::North),
        ]);
        j.paths.push(Movement {
            entry: 17,
            exit: 18,
            ..j.paths[1]
        });
    }
    j.signal = Some(turn::Signal {
        controllers: vec![turn::Controller {
            phases_ms: [20_000, 5_000, all_red],
            offset_ms: 0,
        }],
        path_groups: (0..j.paths.len())
            .map(|i| (0, u8::from(matches!(i, 2 | 6 | 8))))
            .collect(),
        clearance: vec![],
        ..matrix::signal()
    });
    j
}

fn itinerary(t: &Trial) -> Route {
    let mut r = Route::trace(t);
    let end = &t.paths()[8];
    let n = end.stations_mm.iter().position(|&s| s == 0).unwrap();
    let start = r.edges.len() - n;
    assert_eq!(&r.edges[start..], &end.route_edges()[..n]);
    let gate = r.stations[start] - end.stations_mm[0];
    r.edges.extend_from_slice(&end.route_edges()[n..]);
    r.stations.extend(
        end.stations_mm[n..end.route_edges().len()]
            .iter()
            .map(|s| gate + s),
    );
    r
}

fn switch(
    w: &mut TrafficWorld,
    before: &Trial,
    after: &Trial,
) -> crate::CutoverTransaction<'static> {
    revisions::prepare_input(
        w,
        input(after, profiles(), 1),
        &after.diff_from(before).unwrap(),
    )
    .unwrap()
}

fn tick(w: &mut TrafficWorld, cold: &mut TrafficWorld) {
    for v in [&mut *w, &mut *cold] {
        v.step(TickInput::new(STEP)).unwrap();
    }
    matrix::equal(w, cold);
}

fn restore_error(t: &Trial, saved: &crate::CapturedSnapshot) -> crate::SnapshotRestoreError {
    let x = input(t, profiles(), 3);
    match crate::restore_lfrs(
        &crate::encode_lfrs(saved),
        x.revision,
        x.profiles,
        x.source,
        x.config,
        x.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    ) {
        Err(e) => e,
        Ok(_) => panic!("错圈的记录被接受"),
    }
}

fn at(
    w: &mut TrafficWorld,
    route: RouteHandle,
    index: usize,
    progress: u32,
    speed: u32,
) -> VehicleHandle {
    w.spawn_vehicle(VehicleSpawnInput::new(
        VehicleProfileOrdinal::from_raw(0),
        route,
        index as u32,
        progress,
        speed,
    ))
    .unwrap()
}

fn reserve(w: &mut TrafficWorld, car: VehicleHandle, end: usize) {
    w.reserve_parking(
        car,
        crate::ReserveParkingTarget::VirtualPool {
            facility: ParkingFacilityOrdinal::from_raw(0),
            entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
            entry_route_occurrence: end as u32,
        },
    )
    .unwrap();
}

#[test]
fn catch_up_releases_the_old_visit_and_keeps_only_the_current_deadline() {
    let [a, b, c] = [20_000, 19_000, 19_500].map(|red| compile(&layout(true, red, 0)));
    let r = itinerary(&a);
    let mut w = TrafficWorld::install(input(&a, profiles(), 1)).unwrap();
    let route = w.register_route(r.input(&w)).unwrap();
    let h = spawn(&mut w, route, 0, 58_000, 3_000);
    let mut cold = matrix::resume(&a, &w.capture_snapshot().unwrap());
    let mut tx = None;
    let mut first = None;
    let mut freed = None;
    for step in 1..=2_000 {
        tick(&mut w, &mut cold);
        let claim = w.conflict_reservation(h);
        let visit = claim.map(|c| c.maneuver_occurrence_index());
        if visit == Some(0) && first.is_none() {
            assert_eq!(w.state.clearance_windows(h).unwrap().deadline(), 45_000);
            first = Some(w.capture_snapshot().unwrap());
            tx = Some(switch(&mut w, &a, &b));
        }
        let head = r.head(w.vehicle(h).unwrap());
        let expected = r.gates.iter().enumerate().position(|(i, &(_, gate))| {
            head > gate && head - 4_500 < gate + a.paths()[VISITS[i]].clear_mm
        });
        assert_eq!(visit.map(|i| i as usize), expected);
        if first.is_some() && visit.is_none() && freed.is_none() {
            assert!(w.state.clearance_windows(h).is_none());
            freed = Some(step);
        }
        if let Some(active) = &mut tx
            && (step % 200 == 0 || freed == Some(step) || visit == Some(4))
        {
            active.pump(&mut w).unwrap();
        }
        if visit == Some(4) {
            assert!(freed.unwrap() < step);
            let held = claim.unwrap();
            assert_eq!(held.acquired_tick(), step);
            assert_eq!(held.admission_gate_hop() as usize, r.gates[4].0);
            let now = w.capture_snapshot().unwrap();
            let here = now.vehicles[0].conflict_reservation.as_ref().unwrap();
            let prior = first.as_ref().unwrap().vehicles[0]
                .conflict_reservation
                .as_ref()
                .unwrap();
            assert_eq!(here.admission_gate, prior.admission_gate);
            assert_ne!(
                here.maneuver_entry_route_edge_index,
                prior.maneuver_entry_route_edge_index
            );
            let mut wrong = now.clone();
            let bad = wrong.vehicles[0].conflict_reservation.as_mut().unwrap();
            bad.maneuver_occurrence_index = prior.maneuver_occurrence_index;
            bad.maneuver_entry_route_edge_index = prior.maneuver_entry_route_edge_index;
            bad.passages.clone_from(&prior.passages);
            assert!(matches!(
                restore_error(&a, &wrong),
                crate::SnapshotRestoreError::InvalidConflictAuthority { .. }
            ));
            let mut stale = now.clone();
            stale.vehicles[0]
                .conflict_reservation
                .as_mut()
                .unwrap()
                .set_clearance_windows(prior.clearance_windows())
                .unwrap();
            assert!(matches!(
                restore_error(&a, &stale),
                crate::SnapshotRestoreError::InvalidConflictAuthority { .. }
            ));
            let reference = switch(&mut cold, &a, &b);
            let events = tx.take().unwrap().commit(&mut w).unwrap();
            assert_eq!(events, reference.commit(&mut cold).unwrap());
            matrix::equal_state(&w, &cold);
            let current = w.state.clearance_windows(h).unwrap();
            assert_eq!(current.original.deadline_ms, 225_000);
            assert_eq!(current.deadline(), 220_000);
            cold = matrix::resume(&b, &w.capture_snapshot().unwrap());
            tick(&mut w, &mut cold);
            let mut next = switch(&mut w, &b, &c);
            tick(&mut w, &mut cold);
            next.pump(&mut w).unwrap();
            let _events = next.commit(&mut w).unwrap();
            assert_eq!(w.state.clearance_windows(h).unwrap(), current);
            assert_eq!(w.conflict_reservation(h).unwrap().acquired_tick(), step);
            cold = matrix::resume(&c, &w.capture_snapshot().unwrap());
            let mut last = switch(&mut w, &c, &a);
            for end in step + 3..step + 250 {
                tick(&mut w, &mut cold);
                let tail = r.head(w.vehicle(h).unwrap()) - r.gates[4].1 - 4_500;
                assert_eq!(
                    w.conflict_reservation(h).is_some(),
                    tail < c.paths()[0].clear_mm
                );
                if tail >= c.paths()[0].clear_mm {
                    last.pump(&mut w).unwrap();
                    let _events = last.commit(&mut w).unwrap();
                    assert!(w.state.clearance_windows(h).is_none());
                    assert!(w.conflict_reservation(h).is_none());
                    eprintln!(
                        "追赶 首次释放={} 再次越门={step} 期限=225000→220000→220000 再次释放={end}",
                        freed.unwrap()
                    );
                    finish(w, &a);
                    return;
                }
            }
            panic!("第二次未释放");
        }
    }
    panic!("第二次未授权");
}

fn finish(mut w: TrafficWorld, t: &Trial) {
    let mut cold = matrix::resume(t, &w.capture_snapshot().unwrap());
    for _ in 0..4_000 {
        tick(&mut w, &mut cold);
        if w.state
            .committed
            .live_order
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!("接管排空 tick={}", w.tick_index());
            return;
        }
    }
    panic!("接管后未排空 {:?}", w.latest_conflict_decisions());
}

fn park_and_leave(w: &mut TrafficWorld, t: &Trial, car: VehicleHandle, end: usize) {
    let facility = ParkingFacilityOrdinal::from_raw(0);
    let target = crate::ParkingTarget::VirtualPool(facility);
    let mut cold = matrix::resume(t, &w.capture_snapshot().unwrap());
    for _ in 0..1_000 {
        tick(w, &mut cold);
        if w.parking_arrived(car, target) {
            for v in [&mut *w, &mut cold] {
                let h = v.state.committed.live_order[0];
                let route = v.vehicle(h).unwrap().route();
                v.park_vehicle(h, target).unwrap();
                v.leave_parking(
                    h,
                    crate::LeaveParkingTarget::VirtualPool {
                        facility,
                        route,
                        exit_anchor: crate::VirtualExitAnchorSelector::from_raw(0),
                        exit_route_occurrence: end as u32,
                    },
                )
                .unwrap();
            }
            matrix::equal_state(w, &cold);
            return;
        }
    }
    panic!("未停入 B 的停车设施");
}

#[test]
fn trimming_only_the_spent_lap_preserves_body_or_late_passage() {
    for late in [false, true] {
        let a = compile(&layout(late, 20_000, 0));
        let b = compile(&layout(late, 19_000, 0));
        let r = itinerary(&a);
        let p = &a.paths()[0];
        let mut w = TrafficWorld::install(input(&a, profiles(), 1)).unwrap();
        let (i, gate) = r.gates[4];
        let exit = i + p.maneuver_edges().len() - 1;
        let end = r.edges.len() - 1;
        let edges = r.input(&w);
        let route = w.register_route(r.input(&w)).unwrap();
        let suffix = |n| RouteRegisterInput::new(edges.edges()[n..].to_vec());
        let short = w.register_route(suffix(i)).unwrap();
        let lost = w.register_route(suffix(exit)).unwrap();
        let h = at(&mut w, route, i, 60_000, 1_000);
        reserve(&mut w, h, end);
        let mut cold = matrix::resume(&a, &w.capture_snapshot().unwrap());
        let mut checked_interior = false;
        for _ in 0..200 {
            tick(&mut w, &mut cold);
            let current = w.vehicle(h).unwrap();
            if current.route_edge_index() as usize == i + 2 && !checked_interior {
                let held = w.conflict_reservation(h).unwrap();
                assert_eq!(held.admission_gate_hop() as usize, i);
                assert_eq!(held.maneuver_occurrence_index(), 4);
                assert!(matches!(
                    w.state
                        .preserve_active_paths(current, &w.state, current, Some(0)),
                    Err(crate::VehicleDesignError::ChangedOccurrence(_))
                ));
                checked_interior = true;
            }
            if r.head(w.vehicle(h).unwrap()) >= gate + p.exit_mm + if late { 6_000 } else { 2_000 }
            {
                break;
            }
        }
        assert!(checked_interior);
        let v = w.vehicle(h).unwrap();
        let tail = r.head(v) - gate - 4_500;
        assert_eq!(v.route_edge_index() as usize, exit);
        assert_eq!(tail < p.exit_mm, !late);
        assert_eq!(tail < p.clear_mm, late);
        assert_eq!(w.conflict_reservation(h).is_some(), late);
        let cmd = |new_route, trim: usize| crate::RebindParkingTarget::VirtualPool {
            facility: ParkingFacilityOrdinal::from_raw(0),
            new_route,
            new_current_route_occurrence: (exit - trim) as u32,
            new_entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
            new_entry_route_occurrence: (end - trim) as u32,
        };
        let saved = w.capture_snapshot().unwrap();
        let cursor = w.event_cursor();
        let error = w.rebind_parking_route(h, cmd(lost, exit)).unwrap_err();
        assert!(matches!(
            (late, &error),
            (false, crate::ParkingError::RebindBodyFootprintMismatch)
                | (
                    true,
                    crate::ParkingError::VehicleDesign(
                        crate::VehicleDesignError::ChangedOccurrence(_)
                    )
                )
        ));
        assert!(matches!(
            w.state.preserve_active_paths(v, &w.state, v, Some(0)),
            Err(crate::VehicleDesignError::ChangedOccurrence(_))
        ));
        eprintln!(
            "裁前缀 late={late} tail={tail} E={} C={} 错误={error:?}",
            p.exit_mm, p.clear_mm
        );
        assert_eq!(w.capture_snapshot().unwrap(), saved);
        assert_eq!(w.event_cursor(), cursor);
        w.rebind_parking_route(h, cmd(short, i)).unwrap();
        let v = w.vehicle(h).unwrap();
        assert_eq!(v.route_edge_index() as usize, exit - i);
        let after = w.capture_snapshot().unwrap();
        if late {
            let from = saved.vehicles[0].conflict_reservation.as_ref().unwrap();
            let to = after.vehicles[0].conflict_reservation.as_ref().unwrap();
            assert_eq!(
                (from.maneuver_occurrence_index, to.maneuver_occurrence_index),
                (4, 0)
            );
            assert_eq!(from.maneuver_entry_route_edge_index, i as u32);
            assert_eq!(to.maneuver_entry_route_edge_index, 0);
            assert_eq!(from.admission_gate, to.admission_gate);
            assert_eq!(from.downstream_end, to.downstream_end);
            assert_eq!(from.acquired_tick, to.acquired_tick);
            assert_eq!(from.clearance_windows(), to.clearance_windows());
            assert_eq!((from.passages.len(), to.passages.len()), (2, 2));
            for (x, y) in from.passages.iter().zip(&to.passages) {
                assert_eq!(x.passage, y.passage);
                assert_eq!(
                    x.entry_route_edge_index - i as u32,
                    y.entry_route_edge_index
                );
                assert_eq!(
                    x.clearance_route_edge_index - i as u32,
                    y.clearance_route_edge_index
                );
                assert_eq!(x.entry_progress_mm, y.entry_progress_mm);
                assert_eq!(x.clearance_progress_mm, y.clearance_progress_mm);
            }
        }
        let mut cold = matrix::resume(&a, &after);
        tick(&mut w, &mut cold);
        let tx = switch(&mut w, &a, &b);
        let _events = tx.commit(&mut w).unwrap();
        assert_eq!(
            w.conflict_reservation(h)
                .map(|c| c.maneuver_occurrence_index()),
            late.then_some(0)
        );
        park_and_leave(&mut w, &b, h, end - i);
        finish(w, &b);
    }
}

#[test]
fn a_real_duty_cannot_move_to_the_same_lane_one_lap_later() {
    let a = compile(&layout(true, 20_000, 0));
    let b = compile(&layout(true, 19_000, 0));
    let r = itinerary(&a);
    let mut w = TrafficWorld::install(input(&a, profiles(), 1)).unwrap();
    let lap = r.gates[4].0;
    let short = w.register_route(r.input(&w)).unwrap();
    let mut edges = r.input(&w).edges().to_vec();
    edges.splice(..0, edges[..lap].to_vec());
    let long = w
        .register_route(RouteRegisterInput::new(edges.clone()))
        .unwrap();
    let holder = at(&mut w, short, lap, 60_000, 1_000);
    let goal = r.gates[4].1 + a.paths()[0].clear_mm + 8_000;
    let index = r.stations.partition_point(|&s| s <= goal) - 1;
    let lead = at(&mut w, long, index, (goal - r.stations[index]) as u32, 0);
    w.step(TickInput::new(STEP)).unwrap();
    let saved = w.capture_snapshot().unwrap();
    let mut bad = saved.clone();
    let held = bad.vehicles[0].conflict_reservation.as_mut().unwrap();
    assert_eq!(held.maneuver_occurrence_index, 4);
    assert_eq!(held.clearing_duties.len(), 1, "{held:?}");
    let d = &mut held.clearing_duties[0];
    let at = w.vehicle(lead).unwrap().route_edge_index() as usize + d.occurrence_offset as usize;
    assert_eq!(edges[at], edges[at + lap]);
    d.occurrence_offset += lap as u32;
    assert!(matches!(
        restore_error(&a, &bad),
        crate::SnapshotRestoreError::InvalidConflictPlatoon
    ));
    eprintln!("错圈义务 当前={at} 下圈={} 同一物理边", at + lap);
    // 负义务车前面的整圈可以裁去，所需位置仍然相对该车记录。
    let mut trimmed = matrix::resume(&a, &saved);
    let old = trimmed.state.committed.live_order[1];
    let route = trimmed
        .vehicle(trimmed.state.committed.live_order[0])
        .unwrap()
        .route();
    reserve(&mut trimmed, old, edges.len() - 1);
    trimmed
        .rebind_parking_route(
            old,
            crate::RebindParkingTarget::VirtualPool {
                facility: ParkingFacilityOrdinal::from_raw(0),
                new_route: route,
                new_current_route_occurrence: (index - lap) as u32,
                new_entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
                new_entry_route_occurrence: (r.edges.len() - 1) as u32,
            },
        )
        .unwrap();
    let rebound = trimmed.capture_snapshot().unwrap();
    assert_eq!(
        saved.vehicles[0].conflict_reservation,
        rebound.vehicles[0].conflict_reservation
    );
    let _restored = matrix::resume(&a, &rebound);
    let mut cold = matrix::resume(&a, &saved);
    let tx = switch(&mut w, &a, &b);
    tick(&mut w, &mut cold);
    let _events = tx.commit(&mut w).unwrap();
    assert_eq!(w.state.conflict_read().duties().len(), 1);
    assert_eq!(
        w.conflict_reservation(holder)
            .unwrap()
            .maneuver_occurrence_index(),
        4
    );
    finish(w, &b);
}

#[test]
fn moving_the_second_exit_one_millimetre_cannot_preserve_the_chain() {
    let a = compile(&layout(true, 20_000, 0));
    let b = compile(&layout(true, 20_000, 1));
    let r = itinerary(&a);
    let gate = r.gates[4].0;
    let mut w = TrafficWorld::install(input(&a, profiles(), 1)).unwrap();
    let route = w.register_route(r.input(&w)).unwrap();
    let lead = at(&mut w, route, gate, 60_000, 1_000);
    let rear = at(&mut w, route, gate, 52_500, 0);
    let mut cold = matrix::resume(&a, &w.capture_snapshot().unwrap());
    for _ in 0..200 {
        tick(&mut w, &mut cold);
        if w.conflict_reservation(rear).is_some() {
            break;
        }
    }
    let leader = w.conflict_reservation(lead).unwrap();
    let follower = w.conflict_reservation(rear).unwrap();
    assert!(leader.acquired_tick() < follower.acquired_tick());
    assert_eq!(leader.maneuver_occurrence_index(), 4);
    assert_eq!(follower.maneuver_occurrence_index(), 4);
    assert!(w.state.conflict_platoons_valid().unwrap());
    let mut exact = w.capture_snapshot().unwrap();
    exact.vehicles[0].progress_mm = 4_500;
    exact.vehicles[0].carry_um = 0;
    w = matrix::resume(&a, &exact);
    let lead = w.state.committed.live_order[0];
    let rear = w.state.committed.live_order[1];
    let leader = w.conflict_reservation(lead).unwrap();
    let follower = w.conflict_reservation(rear).unwrap();
    let snapshot = w.capture_snapshot().unwrap();
    let mut early = snapshot.clone();
    early.vehicles[0].progress_mm -= 1;
    assert!(matches!(
        restore_error(&a, &early),
        crate::SnapshotRestoreError::InvalidConflictPlatoon
    ));
    let binding = w.world_binding();
    let cursor = w.event_cursor();
    let decisions = w.latest_conflict_decisions().to_vec();
    let events = w.latest_transition_events().to_vec();
    let waits = w.latest_waiting_decisions().to_vec();
    let deadlines = w.latest_clearance_events().to_vec();
    let diff = b.diff_from(&a).unwrap();
    let error = revisions::prepare_input(&mut w, input(&b, profiles(), 1), &diff)
        .err()
        .unwrap();
    assert_eq!(error, crate::CutoverError::ConflictRevalidationFailed);
    eprintln!("出口后移 error={error:?}");
    assert_eq!(snapshot, w.capture_snapshot().unwrap());
    assert_eq!(binding, w.world_binding());
    assert_eq!(cursor, w.event_cursor());
    assert_eq!(decisions, w.latest_conflict_decisions());
    assert_eq!(events, w.latest_transition_events());
    assert_eq!(waits, w.latest_waiting_decisions());
    assert_eq!(deadlines, w.latest_clearance_events());

    // 另外单测跟入复核。两份制品把同一站位分别放在出口上和出口前 1 mm。
    let exit = a.paths()[0].exit_mm;
    assert_eq!(b.paths()[0].exit_mm, exit + 1);
    let mut state = w.vehicle(lead).unwrap();
    let tail = r.head(state) - r.gates[4].1 - 4_500;
    assert_eq!(tail, exit);
    assert_eq!(tail + 1, b.paths()[0].exit_mm);
    assert_eq!(
        state.route_edge_index() as usize,
        gate + a.paths()[0].maneuver_edges().len() - 1
    );
    for (delta, eligible) in [(-1, false), (0, true), (1, true)] {
        state.progress_mm = (4_500 + delta) as u32;
        state.carry_um = 0;
        assert_eq!(r.head(state) - r.gates[4].1 - 4_500, exit + delta);
        assert_eq!(
            w.state.read_view().borrowed_leader_exited(
                follower.passage_range(),
                state,
                leader.passage_range(),
                Some(follower.acquired_tick())
            ),
            Some(eligible)
        );
    }
    finish(w, &a);
}
