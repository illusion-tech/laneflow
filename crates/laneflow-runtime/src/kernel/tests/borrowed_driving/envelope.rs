//! 在同一次读回上联合核对错位来路、手工转弯、整车尺寸与车辆生命周期。
use super::*;
use laneflow_compiler::road_editing::{
    RoadEditingCurveProgram, RoadEditingCurveSegment as Segment, RoadEditingPoint3,
};
use sweep::{Body, Track};

fn approach() -> Junction {
    let mut j = junction();
    j.roads[2] = road(3, [-10_000, 30_000], Heading::South);
    j.roads[3] = road(1, [-10_000, -36_000], Heading::South);
    j.design.default_vehicle.width_mm = 2_001;
    for path in &mut j.paths {
        path.vehicle = j.design.default_vehicle;
    }
    j
}

fn authored() -> Junction {
    // 作者直接给出两端直线、4 m 缓和曲线和半径 12 m 的圆弧。对照自动求解。
    let p = |x, z| RoadEditingPoint3::try_new(x, 0., z).unwrap();
    let segments = vec![
        Segment::line(p(0., -14.053_650_049_772_372)),
        Segment::clothoid(4., 0., -1. / 12., 0.)
            .unwrap()
            .with_smooth_entry(true),
        Segment::circular_arc(6. * std::f64::consts::PI - 4., -12., 0.)
            .unwrap()
            .with_smooth_entry(true),
        Segment::clothoid(4., -1. / 12., 0., 0.)
            .unwrap()
            .with_smooth_entry(true),
        Segment::line(p(-28., 0.)).with_smooth_entry(true),
    ];
    let mut j = approach();
    j.authored_curves.insert(
        0,
        RoadEditingCurveProgram::try_new(p(0., -28.), segments).unwrap(),
    );
    j
}

fn vehicle([width, front, rear]: [u32; 3]) -> laneflow_compiler::VehicleProfileInput<'static> {
    let mut row = test_profiles::car("turn", "motor");
    row.iidm.length_meters = f64::from(front + rear) / 1_000.;
    let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(ref mut shape) = row.geometry
    else {
        unreachable!()
    };
    shape.width_m = f64::from(width) / 1_000.;
    shape.rear_overhang_m = f64::from(rear) / 1_000.;
    row
}

fn restore_error(
    t: &Trial,
    saved: &crate::CapturedSnapshot,
    set: test_profiles::Profiles,
) -> crate::SnapshotRestoreError {
    let x = input(t, set, 3);
    crate::restore_lfrs(
        &crate::encode_lfrs(saved),
        x.revision,
        x.profiles,
        x.source,
        x.config,
        x.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .expect_err("profile cannot replace the recorded vehicle")
}

#[test]
fn manual_and_automatic_turns_drive_the_same_staggered_corridor() {
    let automatic = compile(&approach());
    let j = authored();
    let manual = compile(&j);
    assert_eq!(manual.paths(), automatic.paths());
    assert_eq!(manual.zones(), automatic.zones());
    assert_eq!(manual.pairs(), automatic.pairs());
    assert!(matches!(
        turn::replay(
            &j,
            automatic.objects(),
            &CompileProfile::single_network_1m_stable_entities(),
            u64::MAX
        ),
        Err(turn::Failure::Stale)
    ));
    let inbound = &manual.paths()[0].stations_mm;
    let departing = &manual.paths()[1];
    assert_eq!(&inbound[..3], &[-36_000, -6_000, 0]);
    assert_eq!(
        &departing.stations_mm[departing.stations_mm.len() - 3..],
        &[
            departing.exit_mm,
            departing.exit_mm + 30_000,
            departing.exit_mm + 36_000
        ]
    );
    for [front, rear] in [
        [3_000, 500],
        [3_000, 1_500],
        [4_000, 500],
        [4_000, 1_000],
        [3_500, 1_500],
    ] {
        let a = drive(&automatic, front, rear);
        let b = drive(&manual, front, rear);
        assert_eq!(a, b);
        eprintln!(
            "错位对向 手工与自动 车宽 2001 mm 前伸 {front} mm 后悬 {rear} mm 逐拍相同 排空 {} 拍",
            a.len()
        );
    }
}

fn drive(t: &Trial, front_mm: u32, rear_mm: u32) -> Vec<[(i64, u32, bool); 2]> {
    let set = |width| {
        test_profiles::compile(
            MODULE,
            &[
                vehicle([width, front_mm, rear_mm]),
                test_profiles::car("straight", "motor"),
            ],
        )
    };
    let fleet = set(2_001);
    let id = fleet
        .profiles()
        .iter()
        .find(|p| p.geometry().width_mm == 2_001)
        .unwrap()
        .id();
    let index = fleet.ordinal(id).unwrap().raw();
    let mut w = TrafficWorld::install(input(t, fleet.clone(), 1)).unwrap();
    let routes = register(&mut w, t);
    let cars = [
        spawn(&mut w, routes[0], index, 28_000, 5_000),
        spawn(&mut w, routes[1], 1 - index, 28_000, 5_000),
    ];
    let bodies = [
        Body {
            front: f64::from(front_mm) / 1_000.,
            rear: f64::from(rear_mm) / 1_000.,
            width: 2.001,
            ..sweep::SMALL
        },
        sweep::SMALL,
    ];
    let tracks = [0, 1].map(|i| Track::read(&w.revision(), &t.paths()[i], bodies[i]));
    let position = |w: &TrafficWorld, i: usize| {
        let v = w.vehicle(cars[i]).unwrap();
        front(t, i, v) * 1_000 + i64::from(v.carry_um())
    };
    let mut cold = matrix::resume_with(t, &w.capture_snapshot().unwrap(), fleet.clone());
    let mut trace = vec![];
    let mut zero_crossing = false;
    let mut crossed = [false; 2];
    let mut split = [false; 2];
    let mut last = [false; 2];
    for _ in 0..600 {
        let old = [0, 1].map(|i| position(&w, i));
        let active = cars.map(|h| w.vehicle(h).unwrap().status() == VehicleStatus::Active);
        for world in [&mut w, &mut cold] {
            world.step(TickInput::new(STEP)).unwrap();
        }
        let saved = matrix::equal(&w, &cold);
        let now = [0, 1].map(|i| position(&w, i));
        let held = cars.map(|h| w.conflict_reservation(h).is_some());
        assert_ne!(held, [true; 2]);
        if active == [true; 2] {
            let swept = [0, 1].map(|i| tracks[i].sweep(bodies[i], old[i], now[i]));
            assert!(sweep::separated(&swept[0], &swept[1]));
        }
        let mut row = [(0, 0, false); 2];
        for i in 0..2 {
            let length = [front_mm + rear_mm, 4_500][i];
            let v = w.vehicle(cars[i]).unwrap();
            let path = &t.paths()[i];
            assert_eq!(held[i], expects_reservation(path, v, 0, i64::from(length)));
            zero_crossing |= now[i] == 0 && held[i];
            assert!(v.speed_mm_s() <= 5_000);
            row[i] = (now[i], v.speed_mm_s(), held[i]);
            crossed[i] |= held[i];
            let seam = [-6_000, t.paths()[1].exit_mm + 30_000][i];
            split[i] |= old[i] < seam * 1_000 && now[i] >= seam * 1_000;
        }
        if held[0] && !last[0] {
            let changed = set(2_000);
            assert_eq!(changed.ordinal(id).unwrap().raw(), index);
            assert_eq!(
                restore_error(t, &saved, changed),
                crate::SnapshotRestoreError::ChangedUsedProfile(id)
            );
            assert_eq!(saved, w.capture_snapshot().unwrap());
        }
        if held != last {
            cold = matrix::resume_with(t, &saved, fleet.clone());
        }
        last = held;
        trace.push(row);
        if cars
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert!(zero_crossing);
            assert_eq!((crossed, split), ([true; 2], [true; 2]));
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            return trace;
        }
    }
    panic!("staggered traffic did not drain")
}

#[test]
fn each_dimension_failure_matches_on_ordinary_and_borrowed_replacement() {
    use crate::DimensionField::{Front, Length, Rear, Width};
    use crate::DimensionLimit::{Maximum, Minimum};
    let t = compile(&authored());
    for (dimensions, field, limit, bound_mm) in [
        ([2_002, 4_000, 1_000], Width, Maximum, 2_001),
        ([2_001, 2_999, 500], Front, Minimum, 3_000),
        ([2_001, 4_001, 500], Front, Maximum, 4_000),
        ([2_001, 3_000, 499], Rear, Minimum, 500),
        ([2_001, 3_000, 1_501], Rear, Maximum, 1_500),
        ([2_001, 4_000, 1_001], Length, Maximum, 5_000),
    ] {
        let bad = vehicle(dimensions);
        let fleet = test_profiles::compile(MODULE, &[bad, test_profiles::car("straight", "motor")]);
        let id = fleet
            .profiles()
            .iter()
            .find(|p| p.geometry().width_mm == dimensions[0])
            .unwrap()
            .id();
        let index = fleet.ordinal(id).unwrap();
        let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
        let routes = register(&mut w, &t);
        let done = spawn(&mut w, routes[1], 1 - index.raw(), 30_000, 4_000);
        for _ in 0..500 {
            w.step(TickInput::new(STEP)).unwrap();
            if w.vehicle(done).unwrap().status() == VehicleStatus::Completed {
                break;
            }
        }
        assert_eq!(w.vehicle(done).unwrap().status(), VehicleStatus::Completed);
        let saved = w.capture_snapshot().unwrap();
        let mut cold = matrix::resume_with(&t, &saved, fleet);
        let mut handles = vec![];
        for world in [&mut w, &mut cold] {
            let done = world.state.committed.live_order[0];
            let cursor = world.event_cursor();
            let before = world.capture_snapshot().unwrap();
            for &route in &routes {
                let attempt =
                    VehicleSpawnInput::new(index, route, 0, 8_000, 0).with_open_entrance();
                let Err(crate::SpawnError::VehicleDesign(error)) = world.spawn_vehicle(attempt)
                else {
                    panic!("accepted {dimensions:?}")
                };
                let crate::VehicleDesignError::Outside { violation, .. } = error else {
                    panic!("{error:?}")
                };
                assert_eq!(
                    (violation.field, violation.limit, violation.bound_mm),
                    (field, limit, bound_mm)
                );
                assert_eq!(violation.actual_mm.abs_diff(bound_mm), 1);
                assert_eq!(
                    world.replace_completed_vehicle(done, attempt),
                    Err(crate::ReplaceError::VehicleDesign(error))
                );
                assert_eq!(before, world.capture_snapshot().unwrap());
                assert_eq!(cursor, world.event_cursor());
            }
            // 车头只越门 1 mm，尚未到达保护区，也不能把已完成的车直接换进去。
            let p = &t.paths()[0];
            let edge = p.stations_mm.iter().position(|&s| s == 0).unwrap() as u32;
            assert!(t.zones()[0].first[0] > 1);
            let legal = VehicleProfileOrdinal::from_raw(1 - index.raw());
            let inside = VehicleSpawnInput::new(legal, routes[0], edge, 1, 0).with_open_entrance();
            assert_eq!(
                world.spawn_vehicle(inside),
                Err(crate::SpawnError::ConflictAuthorityRequired)
            );
            assert_eq!(
                world.replace_completed_vehicle(done, inside),
                Err(crate::ReplaceError::ConflictAuthorityRequired)
            );
            assert_eq!(before, world.capture_snapshot().unwrap());
            assert_eq!(cursor, world.event_cursor());
            let before_gate =
                VehicleSpawnInput::new(legal, routes[0], edge - 1, 5_999, 0).with_open_entrance();
            handles.push(
                world
                    .replace_completed_vehicle(done, before_gate)
                    .unwrap()
                    .new,
            );
        }
        let mut held = false;
        for _ in 0..500 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            held |= w.conflict_reservation(handles[0]).is_some();
            if w.vehicle(handles[0]).unwrap().status() == VehicleStatus::Completed {
                break;
            }
        }
        assert!(held);
        assert_eq!(
            w.vehicle(handles[0]).unwrap().status(),
            VehicleStatus::Completed
        );
        assert!(w.state.conflict_read().committed_reservations().is_empty());
        assert!(w.state.conflict_read().duties().is_empty());
        eprintln!(
            "尺寸 {field:?} {limit:?} {bound_mm} mm 越界 1 mm 普通及借道生成、替换拒绝 正确替换排空"
        );
    }
}
