//! 真实连接车道上的部分清空与预约冷恢复。
use super::*;

// A 借道后进入连接车道。近区已过，远区的车尾再向前约 1 mm 才能释放。
fn two_cuts() -> Junction {
    let mut j = junction();
    j.pavement.min = [-240_000; 2];
    j.roads[1].outside_mm = 60_000;
    let downstream = |c, p, h| Road {
        junction: 2,
        ..road(c, p, h)
    };
    j.roads.extend([
        Road {
            outside_mm: 60_000,
            ..downstream(2, [-90_000, 0], Heading::West)
        },
        downstream(8, [-150_000, 0], Heading::West),
        downstream(4, [-120_000, -30_000], Heading::North),
        downstream(5, [-120_000, 30_000], Heading::North),
    ]);
    j.connections.push(turn::Connection { exit: 1, entry: 4 });
    j.paths.extend([
        Movement {
            entry: 4,
            exit: 5,
            ..j.paths[1]
        },
        Movement {
            entry: 6,
            exit: 7,
            ..j.paths[1]
        },
    ]);
    j.roads.extend([
        road(6, [-46_000, -30_000], Heading::North),
        road(7, [-46_000, 30_000], Heading::North),
    ]);
    j.paths.push(Movement {
        entry: 8,
        exit: 9,
        ..j.paths[1]
    });
    j
}

fn reject(t: &Trial, broken: &crate::CapturedSnapshot) {
    let x = input(t, profiles(), 3);
    let result = crate::restore_lfrs(
        &crate::encode_lfrs(broken),
        x.revision,
        x.profiles,
        x.source,
        x.config,
        x.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    );
    match result {
        Err(crate::SnapshotRestoreError::InvalidConflictAuthority { .. }) => (),
        Err(e) => panic!("非预约原因 {e:?}"),
        Ok(_) => panic!("不一致的预约恢复成功"),
    }
}

#[test]
fn each_duty_on_the_link_is_required_even_without_a_time_guarantee() {
    let mut j = two_cuts();
    j.signal = Some(turn::Signal {
        path_groups: vec![(0, 0); j.paths.len()],
        clearance: vec![],
        ..matrix::signal()
    });
    let t = compile(&j);
    let p = &t.paths()[0];
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let r = through(&mut w, &t, 0, 2);
    let car = spawn(&mut w, r, 0, 36_000, 1_000);
    let mut cars = vec![Head { car, route: r }];
    for delta in [11_000, 17_500] {
        let car = w
            .spawn_vehicle(boundaries::at(p, r, p.clear_mm + delta, 0))
            .unwrap();
        cars.push(Head { car, route: r });
    }
    w.step(TickInput::new(STEP)).unwrap();
    let saved = w.capture_snapshot().unwrap();
    let mut cold = matrix::resume(&t, &saved);
    for n in 0..2 {
        let mut bad = saved.clone();
        let duties = &mut bad.vehicles[0]
            .conflict_reservation
            .as_mut()
            .unwrap()
            .clearing_duties;
        assert_eq!(duties.len(), 2);
        duties.remove(n);
        let x = input(&t, profiles(), 3);
        assert!(matches!(
            crate::restore_lfrs(
                &crate::encode_lfrs(&bad),
                x.revision,
                x.profiles,
                x.source,
                x.config,
                x.execution,
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12)
            ),
            Err(crate::SnapshotRestoreError::Install(
                crate::InstallError::Clearance(crate::ClearanceError::Protection(_))
            ))
        ));
    }
    let done = drain(&mut w, &mut cold, &cars);
    eprintln!("连接边两项义务分别漏记均拒绝，原组排空 tick={done}");
}

#[test]
fn the_last_part_of_a_crossing_stays_reserved_through_downstream_blockage() {
    use crate::kernel::conflict::ConflictPassageStage::{Cleared, Occupied};
    let t = compile(&two_cuts());
    let p = &t.paths()[0];
    let cut = |other| t.zones().iter().find(|z| z.pair == [0, other]).unwrap().end[0];
    let (early, late) = (cut(1), cut(4));
    assert!(early < p.exit_mm && p.exit_mm < late && late == p.clear_mm);
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let r = through(&mut w, &t, 0, 2);
    let holder = head(&mut w, r, 36_000);
    let cross = t.paths()[4]
        .route_edges()
        .iter()
        .map(|&e| w.revision().identity().ordinal(e).unwrap())
        .collect::<Vec<_>>();
    let other = w.register_route(RouteRegisterInput::new(cross)).unwrap();
    let waiting = head(&mut w, other, 10_000);
    let leader_at = late + 4_500 + 6_500;
    let leader = w.spawn_vehicle(boundaries::at(p, r, leader_at, 0)).unwrap();
    let last = leader_at + 6_500;
    w.spawn_vehicle(boundaries::at(p, r, last, 0)).unwrap();
    let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
    let mut partial = 0;
    let mut release = None;
    let mut grant = None;
    for tick in 1..=1_800 {
        advance(&mut w, &mut cold);
        let v = w.vehicle(holder.car).unwrap();
        let tail = (front(&t, 0, v) - 4_500) * 1000 + i64::from(v.carry_um());
        if tail >= late * 1000 {
            assert!(tick > 400 && partial >= 60);
            assert!(w.conflict_reservation(holder.car).is_none());
            release = Some(tick);
            break;
        }
        assert!(w.conflict_reservation(holder.car).is_some());
        if tail >= early * 1000 && tick <= 400 {
            let c = w.state.conflict_read();
            let addresses = passage(&w, r, 0).map(|p| p.address()).collect::<Vec<_>>();
            assert_eq!(addresses.len(), 2);
            for a in addresses {
                let far = passage(&w, other, 0).any(|x| x.address().zone() == a.zone());
                assert_eq!(
                    c.passage_stage(holder.car, a),
                    Some(if far { Occupied } else { Cleared })
                );
                assert_eq!(c.zone_owner_count(a.zone()), 1);
                if far && tick >= 340 {
                    assert_eq!(
                        outcome(&w, waiting),
                        Outcome::NoGrant(Reason::ConflictOccupied)
                    );
                    assert_eq!(
                        c.evaluate_yield_target(waiting.car, a, w.state.committed.time_ms, 0, 0),
                        Some(Yield::Occupied)
                    );
                    assert_eq!(
                        c.evaluate_yield_target(holder.car, a, w.state.committed.time_ms, 0, 0),
                        Some(Yield::Accepted)
                    );
                    assert!(c.duties().is_empty());
                    let ahead = w.vehicle(leader).unwrap();
                    assert_eq!((front(&t, 0, ahead), ahead.speed_mm_s()), (leader_at, 0));
                    assert_eq!((late * 1000 - tail, v.speed_mm_s()), (1001, 0));
                    partial += 1;
                    if tick == 340 {
                        eprintln!(
                            "部分清空 tick={tick} 门={:?} 区={:?} 占用={:?} 前车={leader:?} 义务=0 剩余={} µm",
                            waiting.car,
                            a.zone(),
                            holder.car,
                            late * 1000 - tail
                        );
                        let saved = w.capture_snapshot().unwrap();
                        cold = matrix::resume(&t, &saved);
                        // 仍保留预约但把车尾放到最后的清空点。
                        let mut all = saved.clone();
                        all.vehicles[0].progress_mm += 2;
                        all.vehicles[0].carry_um = 0;
                        reject(&t, &all);
                        // 占用由车尾和清空点重算。把已经通过的段延长到车尾前方。
                        let mut wrong = saved.clone();
                        let res = wrong.vehicles[0].conflict_reservation.as_mut().unwrap();
                        let [x, y] = res.passages.as_mut_slice() else {
                            unreachable!()
                        };
                        if (x.clearance_route_edge_index, x.clearance_progress_mm)
                            < (y.clearance_route_edge_index, y.clearance_progress_mm)
                        {
                            std::mem::swap(x, y);
                        }
                        y.clearance_route_edge_index = x.clearance_route_edge_index;
                        y.clearance_progress_mm = x.clearance_progress_mm;
                        reject(&t, &wrong);
                    }
                }
            }
        }
        if tick <= 400 {
            for world in [&mut w, &mut cold] {
                let h = *world.state.committed.live_order.last().unwrap();
                let route = world.vehicle(h).unwrap().route();
                world.despawn_vehicle(h).unwrap();
                world
                    .spawn_vehicle(boundaries::at(p, route, last, 0))
                    .unwrap();
            }
        }
    }
    let release = release.unwrap();
    for tick in release + 1..=2_000 {
        advance(&mut w, &mut cold);
        if w.conflict_reservation(waiting.car).is_some() {
            grant.get_or_insert(tick);
        }
        if w.state
            .committed
            .live_order
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert!(grant.unwrap() > release);
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!(
                "下游停止插车 tick=400 同时受阻={partial} 释放={release} 放行={grant:?} 排空={tick}"
            );
            return;
        }
    }
    panic!("解除后未排空");
}
