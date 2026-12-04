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
    assert!(pair(lane(&a, &a), lane(&b, &separate), &mut 5000).is_err());
    assert_eq!(
        pair(lane(&a, &a), lane(&b, &attached), &mut 5000),
        Err(Rejection::NewOverlap)
    );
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
