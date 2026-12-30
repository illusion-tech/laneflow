//! 同一局部框架内的错位窗口、共用直线和多出口重划。
use super::*;

fn lateral_window() -> Access {
    Access {
        sides: vec![(0, 14_000, 15_000), (2, 14_000, 15_000)],
        trace: Rectangle {
            min: [-10_100, -45_000],
            max: [100, -44_000],
        },
        parking: false,
    }
}

#[test]
fn the_emitted_inbound_crossing_keeps_both_lanes_and_reversed_stations() {
    let mut j = junction();
    for road in &mut j.roads[2..] {
        road.boundary_mm[0] = -3_500;
    }
    j.roads[0].outside_mm = 36_000;
    j.roads[2].outside_mm = 36_000;
    let mut a = lateral_window();
    a.trace.min[0] = -3_600;
    j.accesses.push(a);
    j.crossing = Some(0);
    let trial = solve(&j).unwrap();
    let mut budget = Budget {
        limit: u64::MAX,
        counts: Counts::default(),
    };
    let surface = curve::Surface::new(&j).unwrap();
    let layout = source::Layout::build(&j, surface, &mut budget).unwrap();
    let (_, native) = readback::compile(
        &layout,
        &layout.profile(profile()),
        &trial.source,
        &mut budget,
    )
    .unwrap();
    for side in &mut j.accesses[0].sides {
        side.2 -= 1;
    }
    assert!(matches!(
        readback::read(
            &j,
            &layout,
            trial.objects().artifacts[0],
            &native,
            Some(&trial.proof),
            &mut budget
        ),
        Err(Failure::Stale)
    ));
    j.crossing = None;
    assert!(matches!(
        readback::read(
            &j,
            &layout,
            trial.objects().artifacts[0],
            &native,
            Some(&trial.proof),
            &mut budget
        ),
        Err(Failure::Stale)
    ));
}

#[test]
fn unrelated_corridors_cannot_share_a_lateral_window() {
    let mut j = junction();
    j.accesses.push(lateral_window());
    solve(&j).unwrap();
    j.roads[2].corridor = 12;
    assert!(matches!(solve(&j), Err(Failure::Topology(2))));
}

#[test]
fn staggered_gates_check_both_extents_after_mapping_the_whole_trace() {
    let mut j = junction();
    j.roads[2].boundary_mm[1] -= 6_000;
    j.roads[0].outside_mm += 6_000;
    j.roads[2].outside_mm += 6_000;
    let mut access = lateral_window();
    access.sides[0] = (0, 20_000, 21_000);
    access.trace.min[1] -= 6_000;
    access.trace.max[1] -= 6_000;
    j.accesses.push(access);
    let result = solve(&j).unwrap();
    assert_eq!(&result.paths()[0].stations_mm[..3], &[-26_000, -6_000, 0]);
    // 锚点及其最近、最远站位不动。只有轨迹中部的整车包络超出上游 1 mm。
    j.accesses[0].trace.min[1] -= 1;
    assert!(matches!(solve(&j), Err(Failure::Space(0, 1))));
}

fn third_lane(x: i32) -> Junction {
    let mut j = junction();
    j.roads.push(road(1, [x, -30_000], Heading::North));
    j.roads.push(road(5, [x, 30_000], Heading::North));
    j.paths.push(Movement {
        entry: 4,
        exit: 5,
        ..j.paths[1]
    });
    j.accesses.push(lateral_window());
    j
}

#[test]
fn the_whole_lateral_envelope_must_clear_every_third_lane() {
    assert!(matches!(
        solve(&third_lane(-5_000)),
        Err(Failure::Topology(4))
    ));
    for x in [8_000, -18_000] {
        let mut j = third_lane(x);
        let valid = solve(&j).unwrap();
        let trace = &mut j.accesses[0].trace;
        trace.min[0] = trace.min[0].min(x - 1_000);
        trace.max[0] = trace.max[0].max(x + 1_000);
        assert!(matches!(solve(&j), Err(Failure::Topology(4))));
        assert!(matches!(
            replay(&j, valid.objects(), &profile(), u64::MAX),
            Err(Failure::Topology(4))
        ));
    }
    // 外包半径 5 m，第三条车道半宽 1.75 m。恰好相切也没有分离证明。
    let mut j = third_lane(8_000);
    j.accesses[0].trace.max[0] = 1_249;
    solve(&j).unwrap();
    j.accesses[0].trace.max[0] += 1;
    assert!(matches!(solve(&j), Err(Failure::Topology(4))));
    // 第三条车道只延伸到窗口之外时，横向范围相交仍可以编制。内部延伸也计入。
    j.roads[4].boundary_mm[1] = -52_001;
    solve(&j).unwrap();
    j.roads[4].boundary_mm[1] += 1;
    assert!(matches!(solve(&j), Err(Failure::Topology(4))));
}

#[test]
fn window_end_and_trace_shortages_both_allow_a_corrected_round() {
    let mut good = junction();
    good.accesses.push(lateral_window());
    let expected = solve(&good).unwrap();
    for change in [false, true] {
        let mut short = good.clone();
        if change {
            short.roads[0].outside_mm -= 1;
        } else {
            short.accesses[0].trace.min[1] -= 1;
        }
        assert!(matches!(solve(&short), Err(Failure::Space(0, 1))));
        let fixed = verify(&[short, good.clone()], &profile(), u64::MAX).unwrap();
        assert_eq!(fixed.counts().iterations, 2);
        assert_eq!(fixed.objects(), expected.objects());
    }
}

#[test]
fn short_runout_uses_the_source_length_even_on_a_flat_road() {
    let mut j = junction();
    j.roads[0].boundary_mm = [-700_066, -52_000];
    j.roads[1].boundary_mm = [-748_194, 0];
    j.roads[1].internal_mm = 16_000;
    j.roads[2].boundary_mm = [-710_066, -52_000];
    j.roads[3].boundary_mm = [-710_066, 30_000];
    j.pavement.min = [-1_000_000, -400_000];
    j.roads[0].speed_mm_s = 20_000;
    j.roads[1].speed_mm_s = 20_000;
    j.paths[0].speed_mm_s = 20_000;
    let shape = |verified_mm_s| Shape::Right {
        radius_mm: 30_000,
        transition_mm: 4_000,
        straightening_mm: 200,
        verified_mm_s,
    };
    j.paths[0].shape = shape(20_203);
    let failed = solve(&j);
    assert!(matches!(failed, Err(Failure::Speed(0, need, 20_203)) if need >= 20_212));
    j.paths[0].shape = shape(20_212);
    let trial = solve(&j).unwrap();
    let p = &trial.paths()[0];
    // 过渡段转角 a=1/15。按 sin、cos 的交错级数对 a·u² 积分，独立上界弯道位移。
    let a = 1.0_f64 / 15.;
    let a2 = a * a;
    let a3 = a2 * a;
    let a4 = a2 * a2;
    let displacement = 30_000. * (1. - a - a2 / 2. + a3 / 6. + a4 / 24.)
        + 4_000. * (1. + a / 3. - a2 / 10. - a3 / 42. + a4 / 216. + a4 * a / 1_320.);
    let runout = p.stations_mm[3] as f64 - p.correspondence.last().unwrap().progress_mm[1];
    assert!(32_128. - displacement > 106.077 && runout < 106.019);
    assert!(p.unwind_mm > p.stations_mm[3]);
    // 后轴仍在末段时，前杠已进入下一条内部边。该边也必须继承这个比值。
    assert!(f64::from(p.ratio_ppm[3]) >= 1e6 * 106.077 / 106.019);
    replay(&j, trial.objects(), &profile(), trial.counts().work).unwrap();
    j.paths[0].shape = shape(20_203);
    assert!(matches!(
        replay(&j, trial.objects(), &profile(), u64::MAX),
        Err(Failure::Speed(0, 20_212, 20_203))
    ));
}

#[test]
fn slope_factor_covers_a_shortened_internal_straight() {
    let mut j = junction();
    for r in &mut j.roads {
        r.boundary_mm[0] -= 950_000;
    }
    j.roads[1].boundary_mm[0] = -980_001;
    j.roads[1].internal_mm = 101;
    j.pavement.min[0] = -1_005_000;
    j.grade_rate = 1e-4;
    let trial = solve(&j).unwrap();
    let slope = j.grade_rate * 979.95;
    let local = (1. + slope * slope).sqrt();
    assert!(f64::from(trial.paths()[0].ratio_ppm[3]) >= local * 1e6);
}

#[test]
fn speed_error_reports_the_tightest_bound_across_the_whole_turn() {
    let mut j = junction();
    for r in &mut j.roads {
        r.boundary_mm[0] -= 950_000;
    }
    j.roads[1].internal_mm = 4_009;
    j.roads[1].outside_mm = 5_009;
    j.roads[1].reserve_mm = 0;
    j.pavement.min[0] = -990_000;
    j.grade_rate = 1e-5;
    j.speed_margin_mm_s = 0;
    j.paths[0].shape = Shape::Right {
        radius_mm: 12_000,
        transition_mm: 4_000,
        straightening_mm: 16_446,
        verified_mm_s: 21_001,
    };
    let trial = solve(&j).unwrap();
    let p = &trial.paths()[0];
    assert_eq!(p.unwind_mm, p.exit_mm + 500);
    // 出口本身需要 21_002，上一条内部边继承了弯道的更大行程比。
    assert_eq!(
        (21_000 * u64::from(p.ratio_ppm[4])).div_ceil(1_000_000),
        21_002
    );
    j.roads[1].speed_mm_s = 21_000;
    assert!(matches!(solve(&j), Err(Failure::Speed(0, 21_012, 21_001))));
}

#[test]
fn an_exit_inherits_the_rear_axle_ratio_on_a_short_straight() {
    let mut j = junction();
    // 平移到同一局部框架的另一端。107 mm 的共用直线读回后略长于规范进度。
    for r in &mut j.roads {
        r.boundary_mm[0] -= 580_000;
    }
    j.pavement.min[0] -= 580_000;
    j.roads[1].boundary_mm[0] = -610_004;
    j.roads[1].internal_mm = 107;
    if let Shape::Right {
        straightening_mm, ..
    } = &mut j.paths[0].shape
    {
        *straightening_mm = 16_000;
    }
    let trial = solve(&j).unwrap();
    let p = &trial.paths()[0];
    assert!(p.unwind_mm >= p.exit_mm);
    let rear = p
        .stations_mm
        .iter()
        .position(|&s| s == p.exit_mm - 107)
        .unwrap();
    let front = rear + 1;
    assert!(p.ratio_ppm[rear] > 1_000_500);
    assert!(p.ratio_ppm[front] >= p.ratio_ppm[rear], "{:?}", p.ratio_ppm);
    assert_eq!(p.ratio_ppm[front], 1_000_521);
}

#[test]
fn one_round_reports_both_turns_that_still_need_an_exit_extension() {
    let mut j = junction();
    j.roads[2] = road(4, [-30_000, -10_000], Heading::East);
    j.roads[3] = road(5, [-8_000, 30_000], Heading::North);
    if let Shape::Right {
        straightening_mm, ..
    } = &mut j.paths[0].shape
    {
        *straightening_mm = 32_000;
    }
    j.paths[1].shape = j.paths[0].shape;
    j.roads[3].fixed = true;
    let Err(Failure::Adjust(needs)) = solve(&j) else {
        panic!("两侧出口都须延伸")
    };
    let roads = needs
        .iter()
        .map(|d| (d.road, d.pair, d.fixed))
        .collect::<Vec<_>>();
    assert_eq!(roads, [(1, [0, 0], false), (3, [1, 1], true)]);
    assert!(needs.iter().all(|d| d.need_mm > 0));
}

#[test]
fn touching_approaches_cannot_be_protected_by_a_later_gate() {
    let mut j = junction();
    for r in &mut j.roads[2..] {
        r.boundary_mm[0] = 2_000;
    }
    // 两车各宽 2 m。门前的闭边界相切，门后的通行段无法保护它。
    let Err(Failure::Adjust(needs)) = solve(&j) else {
        panic!("门前相切")
    };
    for road in [0, 2] {
        assert!(
            needs
                .iter()
                .any(|d| d.road == road && d.pair == [0, 1] && d.bound_mm <= 0)
        );
    }
    // 多 1 mm 可排除门前相切，转弯车尾的外摆仍须双方保护。
    for r in &mut j.roads[2..] {
        r.boundary_mm[0] += 1;
    }
    let trial = solve(&j).unwrap();
    let pair = trial.pairs().iter().find(|p| p.pair == [0, 1]).unwrap();
    assert!(pair.contacts.is_some());
    for (coverage, m) in pair.coverage.iter().zip(&j.paths) {
        assert_eq!(coverage.origin, PassageOrigin::Tool);
        assert_eq!(coverage.front_mm, [3_000, 4_000]);
        assert_eq!(coverage.rear_mm, [500, 1_500]);
        assert!(coverage.front_mm[1] + coverage.rear_mm[1] > m.vehicle.length_mm);
    }
}

#[test]
fn an_inner_corner_can_be_separated_on_the_lateral_axis() {
    let mut j = junction();
    j.obstacles.push(Rectangle {
        min: [-6_500; 2],
        max: [-6_000; 2],
    });
    let trial = solve(&j).unwrap();
    replay(&j, trial.objects(), &profile(), trial.counts().work).unwrap();
    // 移到圆弧经过的位置，外包仍然相交，不能放行。
    j.obstacles[0] = Rectangle {
        min: [-3_700; 2],
        max: [-3_500; 2],
    };
    let Err(e @ Failure::Intrusion(0, ..)) = solve(&j) else {
        panic!("缺少净空诊断")
    };
    assert!(e.to_string().contains("外包"));
}

#[test]
fn approach_tail_and_departure_front_can_swing_beyond_the_tangents() {
    for obstacle in [
        Rectangle {
            min: [1_010, -13_550],
            max: [1_020, -13_450],
        },
        Rectangle {
            min: [-16_050, 1_060],
            max: [-15_950, 1_070],
        },
    ] {
        let mut j = junction();
        j.obstacles.push(obstacle);
        assert!(matches!(solve(&j), Err(Failure::Intrusion(0, _, mm)) if mm > 0));
    }
}

#[test]
fn same_path_handoff_is_bound_to_the_first_release_for_all_three_orders() {
    let before = junction();
    let mut equal = junction();
    equal.roads[2] = road(1, [6_000, -30_000], Heading::North);
    equal.roads.pop();
    equal.paths[1] = Movement {
        entry: 2,
        ..equal.paths[0]
    };
    let mut after = junction();
    for road in &mut after.roads[2..] {
        road.boundary_mm[0] = -30_000;
    }
    use std::cmp::Ordering::*;
    for (j, order) in [(before, Less), (equal, Equal), (after, Greater)] {
        let trial = solve(&j).unwrap();
        let p = &trial.paths()[0];
        assert_eq!(p.clear_mm.cmp(&p.exit_mm), order);
        let same = trial.pairs().iter().find(|p| p.pair == [0, 0]).unwrap();
        let [first, last] = same.contacts.unwrap();
        assert!(same.following && first.into_iter().all(|s| s > 0));
        assert!(last.into_iter().all(|s| s < p.clear_mm.min(p.exit_mm)));
        let cleared = p.clear_mm + i64::from(p.max_length_mm);
        for head in [-1, 0, cleared] {
            trial.check_unreserved(0, head, p.max_length_mm).unwrap();
        }
        for head in [1, cleared - 1] {
            assert!(matches!(trial.check_unreserved(0, head, p.max_length_mm),
                Err(Failure::Unreserved(0, c)) if c == p.clear_mm));
        }
    }
}
