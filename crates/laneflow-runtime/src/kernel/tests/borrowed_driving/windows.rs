//! 已清尾且仍登记的窗口按实际来源、路线出现和边界核对。
use super::*;
use crate::{CutoverError, RouteHandoffOccurrence, RouteHandoffRequest};
use laneflow_static_network::{BoundaryOwner, vehicle::GeometryWorkLimits};
use revisions::{handoff_input, prepare_sources, vehicles};
use turn::{Access, Connection};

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

pub(super) fn facility(progress: u32, branch: bool) -> Junction {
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
    if branch {
        // 仅给 B 增加一条平行直行，改变规范表中的序号。
        let extra = |c, x| Road {
            junction: 2,
            ..road(c, [x, 25_000], Heading::West)
        };
        j.roads.extend([extra(4, -110_000), extra(5, -170_000)]);
        j.paths.push(Movement {
            entry: 7,
            exit: 8,
            ..j.paths[2]
        });
    }
    j
}

fn setup(t: &Trial, workers: u32) -> WorldInstallInput {
    handoff_input(input(t, vehicles(), workers))
}

pub(super) fn window(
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
fn register_link(w: &mut TrafficWorld, t: &Trial, twice: bool) -> (RouteHandle, u32) {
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
    let mut windows = vec![window(w, *edges.last().unwrap(), n)];
    let b = t.paths()[2].route_edges();
    assert_eq!(b[0], *t.paths()[0].route_edges().last().unwrap());
    edges.extend(b.iter().copied().map(edge));
    if twice {
        windows.push(window(w, *edges.last().unwrap(), edges.len() as u32 - 1));
        edges.push(edge(*t.paths()[3].route_edges().last().unwrap()));
    }
    let route = w
        .register_route(RouteRegisterInput::new(edges).with_handoffs(windows))
        .unwrap();
    (route, n)
}

fn start(w: &mut TrafficWorld, route: RouteHandle, n: u32) -> VehicleHandle {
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
    w.step_with_route_handoffs(TickInput::new(STEP), &[request])
        .unwrap();
    assert!(w.vehicle_route_handoffs(car).next().is_some());
    car
}

fn apply(w: &mut TrafficWorld, from: &Trial, to: &Trial, swap: bool) -> Result<(), CutoverError> {
    let base = rebuild_with_sources(from, from.objects()).unwrap();
    let next = rebuild_with_sources(to, to.objects()).unwrap();
    let diff = to.diff_from(from).unwrap();
    let sources = if swap {
        (&next.sources, &base.sources)
    } else {
        (&base.sources, &next.sources)
    };
    let tx = prepare_sources(w, setup(to, 1), &diff, Some(sources))?;
    tx.commit(w).map(drop)
}

fn reject(w: &mut TrafficWorld, a: &Trial, b: &Trial, swap: bool, reason: CutoverError) {
    let saved = w.capture_snapshot().unwrap();
    let before = w.world_binding();
    let cursor = w.event_cursor();
    let actual = apply(w, a, b, swap);
    assert_eq!(actual, Err(reason));
    assert_eq!(w.capture_snapshot().unwrap(), saved);
    assert_eq!(before, w.world_binding());
    assert_eq!(cursor, w.event_cursor());
}

fn reach(t: &Trial, progress: u32) {
    let mut w = TrafficWorld::install(setup(t, 1)).unwrap();
    let (r, n) = register_link(&mut w, t, false);
    let car = start(&mut w, r, n);
    let facility = laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0);
    let end = t.paths()[2].route_edges();
    let index = n + end.len() as u32;
    let root = w.revision();
    let parking = root
        .traffic()
        .relations()
        .parking_facility(facility)
        .unwrap();
    assert_eq!(parking.virtual_entries()[0].progress_mm(), progress);
    for _ in 0..500 {
        if w.vehicle_route_handoffs(car).next().is_none() {
            break;
        }
        w.step(TickInput::new(STEP)).unwrap();
    }
    assert!(w.vehicle_route_handoffs(car).next().is_none());
    w.reserve_parking(
        car,
        crate::ReserveParkingTarget::VirtualPool {
            facility,
            entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
            entry_route_occurrence: index,
        },
    )
    .unwrap();
    for tick in 1..=1_500 {
        w.step(TickInput::new(STEP)).unwrap();
        if w.parking_arrived(car, crate::ParkingTarget::VirtualPool(facility)) {
            w.park_vehicle(car, crate::ParkingTarget::VirtualPool(facility))
                .unwrap();
            eprintln!("横移后到达 B 停车入口 {progress} mm tick={tick}");
            return;
        }
    }
    panic!("未到达下游停车设施");
}

#[test]
fn both_documents_and_each_artifact_must_match_the_same_root() {
    let a = compile(&facility(30_000, false));
    let b = compile(&facility(40_000, false));
    let x = a.objects();
    let y = b.objects();
    assert_eq!(x.corridor.unwrap(), y.corridor.unwrap());
    assert_ne!(x.main, y.main);
    for mut wrong in [
        turn::TrialObjects {
            corridor: None,
            ..x
        },
        turn::TrialObjects { main: y.main, ..x },
    ] {
        assert!(rebuild_with_sources(&a, wrong).is_err());
        wrong.corridor = Some(x.main);
        assert!(rebuild_with_sources(&a, wrong).is_err());
    }
    for n in 0..3 {
        let mut mixed = x;
        mixed.artifacts[n] = y.artifacts[n];
        assert!(rebuild_with_sources(&a, mixed).is_err());
    }
    for (t, progress) in [(&a, 30_000), (&b, 40_000)] {
        reach(t, progress);
    }
}

#[test]
fn a_registered_window_survives_two_revisions_cold_restore_and_another_crossing() {
    let a = compile(&facility(30_000, false));
    let b = compile(&facility(40_000, false));
    let c = compile(&facility(40_000, true));
    assert_eq!(a.objects().corridor.unwrap(), c.objects().corridor.unwrap());
    let mut w = TrafficWorld::install(setup(&a, 1)).unwrap();
    let (r, n) = register_link(&mut w, &a, false);
    let car = start(&mut w, r, n);
    reject(&mut w, &a, &b, false, CutoverError::ActiveHandoff);
    let mut seen = false;
    for _ in 0..500 {
        w.step(TickInput::new(STEP)).unwrap();
        let Some(active) = w.vehicle_route_handoffs(car).next() else {
            break;
        };
        if active.front_handed_off && !seen {
            reject(&mut w, &a, &b, false, CutoverError::ActiveHandoff);
            seen = true;
        }
    }
    assert!(seen && w.vehicle_route_handoffs(car).next().is_none());
    assert_eq!(w.vehicle(car).unwrap().route_edge_index(), n + 1);
    reject(&mut w, &a, &b, true, CutoverError::RouteRevalidationFailed);
    let saved = w.capture_snapshot().unwrap();
    let original = &saved.routes()[0];
    for (from, to, changed) in [(&a, &b, false), (&b, &c, true)] {
        let prev = w.route_handoff_windows(r).unwrap()[0].1.window();
        let ids = prev
            .edges
            .map(|e| w.revision().identity().stable_id(e).unwrap());
        let root = w.revision();
        let before = original
            .edges()
            .iter()
            .map(|&id| {
                root.identity()
                    .ordinal(laneflow_static_contract::LaneEdgeId::from_untyped(id))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        apply(&mut w, from, to, false).unwrap();
        let [(idx, rebound)] = w.route_handoff_windows(r).unwrap() else {
            panic!("窗口数量改变");
        };
        assert_eq!(*idx, n);
        assert_eq!(rebound.revision(), w.revision().network_revision());
        assert_eq!(
            rebound
                .window()
                .edges
                .map(|e| w.revision().identity().stable_id(e).unwrap()),
            ids
        );
        let snapshot = w.capture_snapshot().unwrap();
        assert_eq!(&snapshot.routes()[0], original);
        let after = original
            .edges()
            .iter()
            .map(|&id| {
                w.revision()
                    .identity()
                    .ordinal(laneflow_static_contract::LaneEdgeId::from_untyped(id))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        eprintln!("窗口迁移 前={before:?} 后={after:?}");
        assert_eq!(before != after, changed);
        let mut cold = matrix::resume_input(&snapshot, setup(to, 3));
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
    }
    let mut cold = matrix::resume_input(&w.capture_snapshot().unwrap(), setup(&c, 3));
    let other = cold.state.committed.live_order[0];
    let route = cold.vehicle(other).unwrap().route();
    for _ in 0..1_000 {
        for v in [&mut w, &mut cold] {
            v.step(TickInput::new(STEP)).unwrap();
        }
        matrix::equal(&w, &cold);
        if w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            break;
        }
    }
    assert_eq!(w.vehicle(car).unwrap().status(), VehicleStatus::Completed);
    let again = start(&mut w, r, n);
    let replay = start(&mut cold, route, n);
    matrix::equal(&w, &cold);
    let mut handed = false;
    for tick in 1..=1_500 {
        for v in [&mut w, &mut cold] {
            v.step(TickInput::new(STEP)).unwrap();
        }
        matrix::equal(&w, &cold);
        handed |= w.vehicle_route_handoffs(again).any(|h| h.front_handed_off);
        if w.vehicle(again).unwrap().status() == VehicleStatus::Completed {
            assert!(handed && w.vehicle_route_handoffs(again).next().is_none());
            assert_eq!(
                cold.vehicle(replay).unwrap().status(),
                VehicleStatus::Completed
            );
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!("两次接管和冷恢复后再次实际使用窗口，完成 tick={tick}");
            return;
        }
    }
    panic!("再次横移未完成");
}

#[test]
fn the_corridor_document_and_both_ends_of_the_window_remain_binding() {
    let a = compile(&facility(30_000, false));
    let mut w = TrafficWorld::install(setup(&a, 1)).unwrap();
    register_link(&mut w, &a, false);
    for boundary in [false, true] {
        let mut j = facility(40_000, false);
        if boundary {
            for side in &mut j.accesses[0].sides {
                side.2 = 60_000;
            }
        } else {
            // 只改走廊资料中的外包，不改两条边、跨越许可或登记站位。
            j.accesses[0].trace.max[1] += 1;
        }
        let b = compile(&j);
        assert_ne!(a.objects().corridor.unwrap(), b.objects().corridor.unwrap());
        if !boundary {
            assert_eq!(a.paths(), b.paths());
        }
        reject(&mut w, &a, &b, false, CutoverError::RouteRevalidationFailed);
        let mut wrong = b.objects();
        wrong.corridor = a.objects().corridor;
        assert!(rebuild_with_sources(&b, wrong).is_err());
    }
}

fn second(high: i32) -> Junction {
    let mut j = link();
    j.accesses.push(Access {
        sides: vec![(6, 15_000, high), (4, 15_000, high)],
        trace: Rectangle {
            min: [-240_000, -100],
            max: [-185_000, 3_600],
        },
        parking: false,
    });
    j.crossing = Some(1);
    j
}

#[test]
fn matching_the_first_window_cannot_mask_a_different_second_one() {
    let a = compile(&second(70_000));
    let b = compile(&second(60_000));
    assert_eq!(a.objects().corridor.unwrap(), b.objects().corridor.unwrap());
    let mut w = TrafficWorld::install(setup(&a, 1)).unwrap();
    let (r, _) = register_link(&mut w, &a, true);
    assert_eq!(w.route_handoff_windows(r).unwrap().len(), 2);
    reject(&mut w, &a, &b, false, CutoverError::RouteRevalidationFailed);
    w.remove_route(r).unwrap();
    register_link(&mut w, &a, false);
    apply(&mut w, &a, &b, false).unwrap();
}
