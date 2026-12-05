use super::*;

fn lane<'a>(source: &'a [Point], published: &'a [Point]) -> Lane<'a> {
    Lane {
        source,
        published,
        width_m: 1.0,
    }
}

fn p(x: f64, z: f64) -> Point {
    [x, 0., z]
}

#[test]
fn both_directions_use_their_new_positions_and_widths() {
    let a = [p(-4., 0.), p(4., 0.)];
    let b = [p(4., 1.5), p(-4., 1.5)];
    let x = [a[0], p(0., 0.3), a[1]];
    let y = [b[0], p(0., 1.2), b[1]];
    let one = pair(lane(&a, &x), lane(&b, &b), &mut 1000).unwrap();
    assert!(one.source_clearance_m > 0.49 && one.published_clearance_m > 0.19);
    assert!(one.meetings.is_empty());
    assert!(pair(lane(&a, &a), lane(&b, &y), &mut 1000).is_ok());
    assert!(pair(lane(&a, &x), lane(&b, &y), &mut 1000).is_err());
    assert_eq!(
        pair(lane(&a, &x), lane(&b, &b), &mut 1),
        Err(Rejection::Budget)
    );
}

#[test]
fn crossing_does_not_license_another_nearby_overlap() {
    let a = [p(-10., 0.), p(10., 0.)];
    let b = [p(0., -4.), p(0., 4.)];
    let original = pair(lane(&a, &a), lane(&b, &b), &mut 1000).unwrap();
    assert_eq!(original.meetings.len(), 1);
    assert_eq!(original.meetings[0].kind, MeetingKind::Crossing);
    assert_eq!(original.meetings[0].source, [0.5; 2]);
    // 交会次数不变。第一例在远处再次接近，第二例直接扩张同一片接触域。
    let separate = [b[0], b[1], p(8., 0.7)];
    let attached = [b[0], p(0., 0.6), p(8., 0.7), b[1]];
    // 即使真实交点仍唯一，接触域从一个变成两个或从两个并成一个都要拒绝。
    for changed in [lane(&b, &separate), lane(&separate, &b)] {
        assert!(pair(lane(&a, &a), changed, &mut 5000).is_err());
        assert!(retained_domain([lane(&a, &a), changed], &mut 5000).is_err());
    }
    assert_eq!(
        pair(lane(&a, &a), lane(&b, &attached), &mut 5000),
        Err(Rejection::NewOverlap)
    );
}

#[test]
fn original_fit_can_stretch_only_the_same_connected_contact() {
    let a = [p(-8., 0.), p(8., 0.)];
    let b = [p(-6., 2.), p(0., 0.4), p(6., 2.)];
    let mut moved = [b[0], p(0., 0.2), b[2]];
    let one = lane(&a, &a);
    assert!(pair(one, lane(&b, &moved), &mut 10_000).is_err());
    let (check, domain) = retained_domain([one, lane(&b, &moved)], &mut 10_000).unwrap();
    assert!(check.meetings.is_empty());
    assert!(domain.published[0][0] < domain.source[0][0]);
    assert!(domain.common_gap_upper_m.unwrap() < 0.);
    // 无交点接触位置完全改变、消失、新增交叉或第二处接触时拒绝。
    for middle in [p(5., 0.8), p(0., 1.2), p(0., -0.1)] {
        moved[1] = middle;
        assert!(retained_domain([one, lane(&b, &moved)], &mut 10_000).is_err());
    }
    let separate = [b[0], b[1], p(3., 1.2), p(5., 0.4), b[2]];
    assert!(retained_domain([one, lane(&b, &separate)], &mut 10_000).is_err());
    let cross = [p(0., -6.), p(0., 6.)];
    let angled = [cross[0], p(0.1, 1.4), cross[1]];
    assert_eq!(
        pair(one, lane(&cross, &angled), &mut 10_000),
        Err(Rejection::NewOverlap)
    );
    let (check, domain) = retained_domain([one, lane(&cross, &angled)], &mut 10_000).unwrap();
    assert_eq!(check.meetings[0].kind, MeetingKind::Crossing);
    assert!(domain.common_gap_upper_m.is_none());
}

#[test]
fn matching_endpoints_witness_contact_despite_a_distant_bend() {
    let a = [p(-5., 0.), p(0., 0.)];
    let b = [p(0.6, 0.1), p(7., 1.)];
    let changed = [b[0], p(3., 3.), b[1]];
    let (_, domain) = retained_domain([lane(&a, &a), lane(&b, &changed)], &mut 10_000).unwrap();
    assert!(domain.common_gap_upper_m.unwrap() < -0.39);
}

#[test]
fn encounter_order_matters_on_both_lanes() {
    let a = [p(-12., 0.), p(12., 0.)];
    let b = [
        p(-9., -4.),
        p(-9., 4.),
        p(0., 4.),
        p(0., -4.),
        p(9., -4.),
        p(9., 4.),
    ];
    let other = b.map(|[x, y, z]| [-x, y, z]);
    let fixed = pair(lane(&a, &a), lane(&b, &b), &mut 10_000).unwrap();
    assert_eq!(fixed.meetings.len(), 3);
    assert_eq!(
        pair(lane(&a, &a), lane(&b, &other), &mut 10_000),
        Err(Rejection::ChangedMeetings)
    );
}

#[test]
fn directed_join_with_different_chord_counts_keeps_its_local_extent() {
    let a = [p(-10., 0.), p(0., 0.)];
    let b = [a[1], p(10., 0.)];
    let x = [a[0], p(-0.5, 0.01), a[1]];
    let result = pair(lane(&a, &x), lane(&b, &b), &mut 5000).unwrap();
    assert_eq!(result.meetings[0].kind, MeetingKind::Join);
    assert_eq!(result.meetings[0].published, [1., 0.]);
    assert_eq!(result.meetings[0].published_error, [0.; 2]);
    let merge = [p(-4., 3.), a[1]];
    let result = pair(lane(&a, &a), lane(&merge, &merge), &mut 5000).unwrap();
    assert_eq!(result.meetings[0].kind, MeetingKind::Merge);
    let split = [a[0], p(-4., 3.)];
    assert_eq!(
        pair(lane(&a, &a), lane(&merge, &split), &mut 5000),
        Err(Rejection::ChangedMeetings)
    );
    assert!(pair(lane(&a, &a), lane(&a, &a), &mut 5000).is_err());
}

#[test]
fn self_proximity_distinguishes_a_local_arc_from_returning_arms() {
    let a = [p(0., 0.), p(0.3, 0.), p(0.6, 0.01), p(1., 0.03)];
    same_lane(lane(&a, &a), &mut 100).unwrap();
    let hairpin = [p(0., 0.), p(5., 0.), p(5., 0.6), p(0., 0.6)];
    assert_eq!(
        same_lane(lane(&a, &hairpin), &mut 100),
        Err(Rejection::Unproven)
    );
    let mut raised = hairpin;
    raised[3][1] = 3.;
    assert_eq!(
        same_lane(lane(&a, &raised), &mut 100),
        Err(Rejection::InvalidGeometry)
    );
}

#[test]
fn a_radial_join_preserves_whole_lane_coverage_on_both_sides() {
    let incoming = [p(4090., 0.), p(4096., 0.)];
    let source = [incoming[1], p(4096. + 3.19998, 0.)];
    let published = source.map(|point| point.map(|x| f64::from(x as f32)));
    assert_eq!(published[1][0] - published[0][0], 3.2001953125);
    let fixed = Lane {
        width_m: 3.2,
        ..lane(&incoming, &incoming)
    };
    for (old, new) in [(&source, &published), (&published, &source)] {
        let changed = Lane {
            width_m: 3.2,
            ..lane(old, new)
        };
        for (a, b) in [(fixed, changed), (changed, fixed)] {
            assert_eq!(pair(a, b, &mut 5000), Err(Rejection::ChangedCoverage));
        }
    }
}

#[test]
fn radial_coverage_at_the_radius_is_unproven_on_either_geometry() {
    let incoming = [p(4090., 0.), p(4096., 0.)];
    let source = [incoming[1], p(4099.20, 0.)];
    let published = source.map(|point| point.map(|x| f64::from(x as f32)));
    assert!(source[1][0] - source[0][0] < 3.2);
    assert_eq!(published[1][0] - published[0][0], 3.2001953125);
    let fixed = Lane {
        width_m: 3.2,
        ..lane(&incoming, &incoming)
    };
    for (old, new) in [(&source, &published), (&published, &source)] {
        let changed = Lane {
            width_m: 3.2,
            ..lane(old, new)
        };
        for (a, b) in [(fixed, changed), (changed, fixed)] {
            assert_eq!(pair(a, b, &mut 5000), Err(Rejection::Unproven));
        }
    }
}

#[test]
fn curved_join_stays_radial_past_the_heading_cone() {
    let a = [p(-4., 0.), p(0., 0.)];
    let b = [a[1], p(0.25, 0.), p(0.5, 0.75), p(3., 4.)];
    let c = [a[1], p(0.3, 0.), b[2], b[3]];
    for (one, two) in [(lane(&a, &a), lane(&b, &c)), (lane(&b, &c), lane(&a, &a))] {
        let result = pair(one, two, &mut 5_000).unwrap();
        assert_eq!(result.meetings[0].kind, MeetingKind::Join);
    }

    // 每弦径向距离仍递增，但第二弦摆到了来路一侧，接触范围增大。
    let over = [a[1], p(0.05, 0.25), p(-0.4, 0.45), b[3]];
    assert_eq!(
        pair(lane(&a, &a), lane(&b, &over), &mut 5_000),
        Err(Rejection::NewOverlap)
    );
}

#[test]
fn self_proximity_checks_both_far_ends_of_a_wide_turn() {
    let arc = [p(0., 0.), p(0.2, 0.), p(0.6, 0.6), p(0.5, 0.9)];
    same_lane(lane(&arc, &arc), &mut 100).unwrap();
    let mut returning = arc;
    returning[3] = p(0.1, 1.4);
    assert_eq!(
        same_lane(lane(&arc, &returning), &mut 100),
        Err(Rejection::Unproven)
    );
    returning.reverse();
    assert_eq!(
        same_lane(lane(&returning, &arc), &mut 100),
        Err(Rejection::Unproven)
    );
}

#[test]
fn short_connector_requires_continuity_and_contained_terminal_contact() {
    let a = [p(-4., 0.), p(0., 0.)];
    let b = [p(0.3, 0.), p(4., 0.)];
    let m = [a[1], b[0]];
    let curved = [m[0], p(0.15, 0.01), m[1]];
    let lanes = [lane(&a, &a), lane(&m, &curved), lane(&b, &b)];
    assert_eq!(
        pair(lanes[0], lanes[2], &mut 5_000),
        Err(Rejection::Unproven)
    );
    assert!(through(lanes, &mut 5_000).unwrap().meetings.is_empty());
    assert_eq!(through(lanes, &mut 0), Err(Rejection::Budget));

    let mut wider = lanes;
    wider[1].width_m += 0.01;
    assert_eq!(through(wider, &mut 5_000), Err(Rejection::Unproven));
    let gap = [p(0.01, 0.), m[1]];
    let folded = [m[0], p(0.5, 0.), m[1]];
    for invalid in [&gap[..], &folded[..]] {
        assert!(through([lanes[0], lane(&m, invalid), lanes[2]], &mut 5_000).is_err());
    }
    let closer = [p(0.2, 0.), b[1]];
    assert_eq!(
        through(
            [lanes[0], lane(&m, &[a[1], closer[0]]), lane(&b, &closer)],
            &mut 5_000
        ),
        Err(Rejection::NewOverlap)
    );
}

#[test]
fn fixed_crossings_supply_order_anchors_without_qualifying_road_width() {
    let a = [p(-10., 0.), p(10., 0.)];
    let b = [p(0., -4.), p(0., 4.)];
    let shifted = [p(0.2, -4.), p(0.2, 4.)];
    let (x, y) = (lane(&a, &a), lane(&b, &shifted));
    let events = fixed_events(x, y, &mut 1000).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].source, [0.5, 0.5]);
    assert!(events[0].published[0] > 0.5);
    assert_eq!(pair(x, y, &mut 1000), Err(Rejection::NewOverlap));
    let adjacent = [p(-10., 0.5), p(10., 0.5)];
    assert!(
        fixed_events(x, lane(&adjacent, &adjacent), &mut 1000)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fixed_events(x, lane(&b, &adjacent), &mut 1000),
        Err(Rejection::ChangedMeetings)
    );
    assert_eq!(fixed_events(x, x, &mut 1000), Err(Rejection::Unproven));
}
