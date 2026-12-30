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

#[test]
fn the_footprint_cannot_cross_an_intervening_lane() {
    let mut j = junction();
    j.roads.push(road(1, [-5_000, -30_000], Heading::North));
    j.roads.push(road(5, [-5_000, 30_000], Heading::North));
    j.paths.push(Movement {
        entry: 4,
        exit: 5,
        ..j.paths[1]
    });
    solve(&j).unwrap();
    j.accesses.push(lateral_window());
    assert!(matches!(solve(&j), Err(Failure::Topology(4))));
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
