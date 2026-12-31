use super::*;
use crate::{
    LeaveParkingTarget, ParkingTarget, RebindParkingTarget, ReserveParkingTarget,
    VirtualEntryAnchorSelector, VirtualExitAnchorSelector,
};
use laneflow_static_contract::ParkingFacilityOrdinal;

pub(super) fn with_pool() -> Junction {
    add_pool(matrix::shared(true))
}

fn add_pool(mut j: Junction) -> Junction {
    j.accesses.push(turn::Access {
        parking: true,
        sides: vec![(0, 15_000, 22_000)],
        trace: Rectangle {
            min: [-200, -52_000],
            max: [200, -45_000],
        },
    });
    let point = |front_mm| turn::ParkingPoint {
        access: 0,
        front_mm,
    };
    j.parking = Some(turn::ParkingPool {
        capacity: 1,
        entries: vec![point(18_000), point(12_000)],
        exits: vec![point(12_000)],
    });
    j
}

#[test]
fn parking_rebind_and_reentry_use_the_final_approach() {
    let mut j = with_pool();
    j.accesses[0].sides[0].2 -= 1;
    let limits = CompileProfile::single_network_1m_stable_entities();
    assert!(matches!(
        turn::verify(&[j], &limits, u64::MAX),
        Err(turn::Failure::Missing(_))
    ));
    reenter(&compile(&with_pool()), None);
}

#[test]
fn parking_on_the_split_approach_preserves_both_directions() {
    let mut j = add_pool(shared_entry::opposing());
    // 从直行重绑到借道，二者都有 30 m 和 6 m 两段进口。对向车沿相反顺序驶出。
    j.paths.swap(1, 2);
    j.paths.swap(0, 1);
    let t = compile(&j);
    for p in &t.paths()[..2] {
        assert_eq!(&p.stations_mm[..3], &[-36_000, -6_000, 0]);
    }
    let p = &t.paths()[2];
    assert_eq!(
        &p.stations_mm[p.stations_mm.len() - 3..],
        &[p.exit_mm, p.exit_mm + 30_000, p.exit_mm + 36_000]
    );
    let limits = CompileProfile::single_network_1m_stable_entities();
    for entry in [false, true] {
        let mut bad = j.clone();
        let pool = bad.parking.as_mut().unwrap();
        let point = if entry {
            &mut pool.entries[0]
        } else {
            &mut pool.exits[0]
        };
        // 在门线上设锚点，不能把已证明的上游轨迹挪到被借区。
        point.front_mm = 0;
        assert!(matches!(
            turn::verify(std::slice::from_ref(&bad), &limits, u64::MAX),
            Err(turn::Failure::Missing("停车锚点后轴包络或平面站位"))
        ));
        assert!(turn::replay(&bad, t.objects(), &limits, u64::MAX).is_err());
    }
    reenter(&t, Some(2));
}

fn reenter(t: &Trial, opposite: Option<usize>) {
    let mut w = TrafficWorld::install(input(t, profiles(), 1)).unwrap();
    let routes = register(&mut w, t);
    let car = spawn(&mut w, routes[0], 0, 9_000, 0);
    let facility = ParkingFacilityOrdinal::from_raw(0);
    let target = ParkingTarget::VirtualPool(facility);
    let entry = |progress| {
        let root = w.revision();
        let slots = root
            .traffic()
            .relations()
            .parking_facility(facility)
            .unwrap();
        VirtualEntryAnchorSelector::from_raw(
            slots
                .virtual_entries()
                .iter()
                .position(|a| a.progress_mm() == progress)
                .unwrap() as u32,
        )
    };
    let far = entry(24_000);
    let near = entry(18_000);
    w.reserve_parking(
        car,
        ReserveParkingTarget::VirtualPool {
            facility,
            entry_anchor: far,
            entry_route_occurrence: 0,
        },
    )
    .unwrap();
    let rebind = |occurrence| RebindParkingTarget::VirtualPool {
        facility,
        new_route: routes[1],
        new_current_route_occurrence: 0,
        new_entry_anchor: near,
        new_entry_route_occurrence: occurrence,
    };
    let before = w.capture_snapshot().unwrap();
    assert!(w.rebind_parking_route(car, rebind(1)).is_err());
    assert_eq!(w.capture_snapshot().unwrap(), before);
    w.rebind_parking_route(car, rebind(0)).unwrap();
    let mut cold = matrix::resume(t, &w.capture_snapshot().unwrap());
    for _ in 0..200 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if w.parking_arrived(car, target) {
            break;
        }
    }
    assert!(w.parking_arrived(car, target));
    w.park_vehicle(car, target).unwrap();
    let parked = w.capture_snapshot().unwrap();
    let mut cold = matrix::resume(t, &parked);
    let depart = |route| LeaveParkingTarget::VirtualPool {
        facility,
        route,
        exit_anchor: VirtualExitAnchorSelector::from_raw(0),
        exit_route_occurrence: 0,
    };
    let mut blocked = matrix::resume(t, &parked);
    let _other = spawn(&mut blocked, routes[0], 0, 24_000, 0);
    let before = blocked.capture_snapshot().unwrap();
    let mut restored = matrix::resume(t, &before);
    for world in [&mut blocked, &mut restored] {
        let cursor = world.event_cursor();
        assert!(world.leave_parking(car, depart(routes[1])).is_err());
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert_eq!(world.event_cursor(), cursor);
    }
    for world in [&mut w, &mut cold] {
        world.leave_parking(car, depart(routes[1])).unwrap();
        assert_eq!(world.vehicle(car).unwrap().progress_mm(), 24_000);
    }
    let other = opposite.map(|i| {
        let h = spawn(&mut w, routes[i], 0, 28_000, 3_000);
        spawn(&mut cold, routes[i], 0, 28_000, 3_000);
        (
            i,
            h,
            [1, i].map(|p| sweep::Track::read(&w.revision(), &t.paths()[p], sweep::SMALL)),
        )
    });
    let position = |w: &TrafficWorld, i, h| {
        let v = w.vehicle(h).unwrap();
        front(t, i, v) * 1_000 + i64::from(v.carry_um())
    };
    let mut crossed = false;
    let mut peer_crossed = false;
    for tick in 1..=600 {
        let old = other.as_ref().and_then(|(i, h, _)| {
            [car, *h]
                .into_iter()
                .all(|a| w.vehicle(a).unwrap().status() == VehicleStatus::Active)
                .then(|| [position(&w, 1, car), position(&w, *i, *h)])
        });
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let snapshot = matrix::equal(&w, &cold);
        let peer_done = if let Some((i, h, tracks)) = &other {
            if let Some([a, b]) = old {
                assert!(sweep::separated(
                    &tracks[0].sweep(sweep::SMALL, a, position(&w, 1, car)),
                    &tracks[1].sweep(sweep::SMALL, b, position(&w, *i, *h))
                ));
            }
            let held = w.conflict_reservation(*h).is_some();
            assert_eq!(
                held,
                expects_reservation(&t.paths()[*i], w.vehicle(*h).unwrap(), 0, 4_500)
            );
            if held && !peer_crossed {
                cold = matrix::resume(t, &snapshot);
            }
            peer_crossed |= held;
            assert!(!held || w.conflict_reservation(car).is_none());
            w.vehicle(*h).unwrap().status() == VehicleStatus::Completed
        } else {
            true
        };
        assert_eq!(
            w.conflict_reservation(car).is_some(),
            expects_reservation(&t.paths()[1], w.vehicle(car).unwrap(), 0, 4_500)
        );
        crossed |= w.conflict_reservation(car).is_some();
        if peer_done && w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            assert!(crossed && w.conflict_reservation(car).is_none());
            assert_eq!(peer_crossed, opposite.is_some());
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!("停车重绑 对向={opposite:?} 重新入流后排空 {tick} 拍");
            return;
        }
    }
    panic!("reentered vehicle did not finish")
}
