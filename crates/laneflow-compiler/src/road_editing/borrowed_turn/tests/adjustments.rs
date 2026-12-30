//! 多轮校验必须区分来源错误和可量出的边界不足。
use super::*;

#[test]
fn a_short_connector_cannot_hide_invalid_topology_in_an_earlier_round() {
    let good = junction();
    let mut bad = good.clone();
    bad.roads[0].boundary_mm[1] = -11_000;
    bad.roads[0].junction = 888;
    assert!(matches!(
        verify(&[bad, good.clone()], &profile(), u64::MAX),
        Err(Failure::Topology(0))
    ));
    let mut bad = good.clone();
    bad.roads[0].boundary_mm[1] = -11_000;
    bad.roads[1].corridor = bad.roads[0].corridor;
    assert!(matches!(
        verify(&[bad, good], &profile(), u64::MAX),
        Err(Failure::Topology(_))
    ));
}

#[test]
fn shared_entry_reports_one_controlling_connector_in_either_order() {
    let mut j = junction();
    j.roads[2] = road(2, [-30_000, -3_000], Heading::West);
    j.roads.pop();
    j.paths[1] = Movement {
        exit: 2,
        ..j.paths[0]
    };
    j.roads[0].boundary_mm[1] = -11_000;
    j.roads[0].fixed = true;
    for controller in [1, 0] {
        let Err(Failure::Adjust(s)) = solve(&j) else {
            panic!("应报告共用进口不足")
        };
        assert_eq!(s.len(), 1);
        assert_eq!(
            (s[0].road, s[0].pair, s[0].need_mm),
            (0, [controller; 2], 8_154)
        );
        assert!(s[0].fixed);
        j.paths.reverse();
    }
}

#[test]
fn applying_the_reported_extension_clears_the_spatial_chord_limit() {
    for road in [0, 1] {
        let mut j = junction();
        let axis = 1 - road;
        j.roads[road].boundary_mm[axis] = -16_064;
        let Err(Failure::Adjust(needs)) = solve(&j) else {
            panic!("首尾直线必须满足空间弦长下限")
        };
        assert_eq!((needs[0].road, needs[0].need_mm), (road, 90));
        let mut near = j.clone();
        near.roads[road].boundary_mm[axis] -= 89;
        assert!(matches!(solve(&near), Err(Failure::Adjust(ref s)) if s[0].need_mm == 1));
        let mut corrected = near.clone();
        corrected.roads[road].boundary_mm[axis] -= 1;
        // 连接线已能编译，仍可能需要为成对保护再次调整。
        let trial = verify(&[j, near, corrected, junction()], &profile(), u64::MAX).unwrap();
        assert_eq!(trial.counts().iterations, 4);
        assert!(trial.counts().pairs > 4);
    }
}

fn two_turns(extra: u32) -> Junction {
    let mut j = junction();
    j.roads[2] = road(4, [-30_000, -10_000], Heading::East);
    j.roads[3] = road(5, [-8_000, 30_000], Heading::North);
    j.paths[1].shape = j.paths[0].shape;
    for (path, extra) in j.paths.iter_mut().zip([16_000, extra]) {
        let Shape::Right {
            straightening_mm, ..
        } = &mut path.shape
        else {
            unreachable!()
        };
        *straightening_mm = extra;
    }
    j
}

#[test]
fn an_early_speed_failure_does_not_hide_a_later_exit_deficit() {
    let mut j = two_turns(32_000);
    j.roads[1].speed_mm_s = 8_000;
    let Err(Failure::Adjust(needs)) = solve(&j) else {
        panic!("应先报告出口 3 的延伸量")
    };
    assert!(needs.iter().any(|d| d.road == 3 && d.need_mm == 5_554));
    j.paths[1] = two_turns(0).paths[1];
    assert!(matches!(solve(&j), Err(Failure::Speed(0, _, 8_000))));
}

#[test]
fn a_short_exit_is_measurable_and_recoverable() {
    let good = two_turns(0);
    let mut short = good.clone();
    short.roads[1].outside_mm = 3_000;
    // 回正终点比出口远 54 mm，再留 4 m 前伸量。
    assert!(matches!(solve(&short), Err(Failure::Space(1, 1_054))));
    let expected = solve(&good).unwrap();
    let retried = verify(&[short.clone(), good.clone()], &profile(), u64::MAX).unwrap();
    assert_eq!(retried.objects(), expected.objects());
    short.paths[1] = two_turns(32_000).paths[1];
    assert!(matches!(solve(&short), Err(Failure::Adjust(ref d)) if d.iter().any(|s| s.road == 3)));
    let retried = verify(&[short, good], &profile(), u64::MAX).unwrap();
    assert_eq!(retried.counts().iterations, 2);
    assert_eq!(retried.objects(), expected.objects());
}

#[test]
fn tiny_corridor_cuts_can_be_corrected_by_the_author() {
    for offset in [1, 50, 99, 100] {
        let mut j = junction();
        j.roads[2].boundary_mm[1] -= offset;
        let Err(Failure::ShortSection {
            road,
            cut_by,
            stations_mm,
            need_mm,
        }) = solve(&j)
        else {
            panic!("应定位退化切段，错位 {offset} 毫米")
        };
        assert!(cut_by.contains(&road));
        assert!(cut_by.contains(&0) && cut_by.contains(&2));
        assert_eq!(stations_mm[0].abs_diff(stations_mm[1]), offset as u64);
        assert_eq!(need_mm, 101 - offset as u64);
        let result = verify(&[j, junction()], &profile(), u64::MAX).unwrap();
        assert_eq!(result.counts().iterations, 2);
    }
    // 相同的 100 mm，−30.1 m 到 −30 m 量化后略长于 0.1 m。仅切分普通进口，
    // 对齐两条道路的远端，避免在 −50 m 附近再切出量化后过短的一段。
    let mut j = junction();
    j.roads[0].boundary_mm[1] -= 100;
    j.roads[0].outside_mm -= 100;
    let trial = solve(&j).unwrap();
    assert_eq!(&trial.paths()[1].stations_mm[..3], &[-20_000, -100, 0]);
}

#[test]
fn a_staggered_gate_must_fit_the_full_design_vehicle_after_the_last_cut() {
    let mut j = junction();
    let v = &mut j.design.default_vehicle;
    v.front_mm = 9_000;
    v.rear_mm = 3_500;
    v.length_mm = 12_500;
    v.width_mm = 2_500;
    j.paths[0].vehicle = *v;
    for (offset, need) in [(8_000, 4_500), (12_499, 1)] {
        j.roads[2].boundary_mm[1] = -30_000 - offset;
        assert!(matches!(solve(&j), Err(Failure::ShortSection {
            road: 0, cut_by: [2, 0], stations_mm: [a, -30_000], need_mm
        }) if a == -30_000 - i64::from(offset) && need_mm == need));
    }
    j.roads[2].boundary_mm[1] = -42_500;
    solve(&j).unwrap();
}
