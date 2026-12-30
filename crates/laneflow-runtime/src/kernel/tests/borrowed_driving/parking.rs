use super::*;
use crate::{
    LeaveParkingTarget, ParkingTarget, RebindParkingTarget, ReserveParkingTarget,
    VirtualEntryAnchorSelector, VirtualExitAnchorSelector,
};
use laneflow_static_contract::ParkingFacilityOrdinal;

pub(super) fn with_pool() -> Junction {
    let mut j = matrix::shared(true);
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
    let t = compile(&with_pool());
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let routes = register(&mut w, &t);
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
    let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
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
    let mut cold = matrix::resume(&t, &parked);
    let depart = |route| LeaveParkingTarget::VirtualPool {
        facility,
        route,
        exit_anchor: VirtualExitAnchorSelector::from_raw(0),
        exit_route_occurrence: 0,
    };
    let mut blocked = matrix::resume(&t, &parked);
    let _other = spawn(&mut blocked, routes[0], 0, 24_000, 0);
    let before = blocked.capture_snapshot().unwrap();
    let mut restored = matrix::resume(&t, &before);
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
    let mut crossed = false;
    for _ in 0..400 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        crossed |= w.conflict_reservation(car).is_some();
        if w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            assert!(crossed && w.conflict_reservation(car).is_none());
            return;
        }
    }
    panic!("reentered vehicle did not finish")
}
