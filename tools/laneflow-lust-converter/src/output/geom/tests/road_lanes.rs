//! 外部车道的折点倒圆和车道端部方向（#1755）。

use super::*;
use crate::output::model::Centerline;

fn road(points: &[Vec3]) -> Vec<Vec3> {
    let program = repair_curve(points, Corners::Rounded, None, None, None, None)
        .expect("road lane")
        .program;
    let start = program.start();
    let mut emitted = vec![[start.x(), start.y(), start.z()]];
    for segment in program.segments() {
        let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
            panic!("sampled emission must be all-Line");
        };
        emitted.push([end.x(), end.y(), end.z()]);
    }
    emitted
}

fn distance_to_segment(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let chord = sub(b, a);
    let t = (dot(sub(p, a), chord) / dot(chord, chord)).clamp(0.0, 1.0);
    norm(sub(p, add(a, scale(chord, t))))
}

fn distance_to_polyline(p: Vec3, polyline: &[Vec3]) -> f64 {
    polyline
        .windows(2)
        .map(|w| distance_to_segment(p, w[0], w[1]))
        .fold(f64::INFINITY, f64::min)
}

/// 从原点出发、每条弦后左转 `turn_deg` 的折线，再向左平移 `offset` 米。
fn bend(chord: f64, turn_deg: f64, chords: usize, offset: f64) -> Vec<Vec3> {
    let heading = |k: usize| {
        let a = (k as f64 * turn_deg).to_radians();
        [libm::cos(a), libm::sin(a), 0.0]
    };
    let left = |k: usize| {
        let h = heading(k);
        [-h[1], h[0], 0.0]
    };
    let mut axis = vec![[0.0; 3]];
    for k in 0..chords {
        axis.push(add(axis[k], scale(heading(k), chord)));
    }
    // 平移后的折点是相邻两条平移弦的交点：沿角平分线移动 offset / cos(θ/2)。
    let half = (turn_deg * 0.5).to_radians();
    (0..=chords)
        .map(|k| {
            if k == 0 {
                add(axis[0], scale(left(0), offset))
            } else if k == chords {
                add(axis[k], scale(left(k - 1), offset))
            } else {
                let bisector = unit(add(left(k - 1), left(k))).expect("bisector");
                add(axis[k], scale(bisector, offset / libm::cos(half)))
            }
        })
        .collect()
}

#[test]
fn a_corner_is_rounded_next_to_the_vertex_and_both_chords_stay_straight() {
    // 113 m 直线、27.5° 折点、20 m 直线：固定 LuST 来源上外部车道的常见形状。
    let turn = 27.5_f64.to_radians();
    let points = [
        pt(0.0, 0.0),
        pt(113.0, 0.0),
        pt(113.0 + 20.0 * libm::cos(turn), 20.0 * libm::sin(turn)),
    ];
    let emitted = road(&points);
    assert_eq!(emitted.first(), Some(&points[0]));
    assert_eq!(emitted.last(), Some(&points[2]));

    let radius = road_fillet_radius_cap(turn);
    assert!((5.0..5.25).contains(&radius), "{radius}");
    let cutback = radius * libm::tan(turn * 0.5);
    let mut deepest = 0.0_f64;
    for &p in &emitted {
        let lateral = distance_to_polyline(p, &points);
        if norm(sub(p, points[1])) > cutback + 1e-6 {
            assert!(lateral < 1e-9, "{p:?} left its source chord by {lateral} m");
        }
        deepest = deepest.max(lateral);
    }
    // 圆弧最深处离来源折线 r·(1 − cos(θ/2)) ≈ 0.143 m；取样点不一定落在最深处。
    let expected = radius * (1.0 - libm::cos(turn * 0.5));
    assert!(deepest <= expected + 1e-6, "{deepest} m > {expected} m");
    assert!(
        deepest > expected - 0.02,
        "{deepest} m, expected about {expected} m"
    );
}

#[test]
fn a_two_point_road_lane_is_one_straight_line() {
    let points = [pt(-161.0, 40.0), pt(161.0, 40.0)];
    assert_eq!(road(&points), points);
}

#[test]
fn a_turn_within_the_joint_limit_keeps_the_source_vertex() {
    let turn = 1.0_f64.to_radians();
    let points = [
        pt(0.0, 0.0),
        pt(50.0, 0.0),
        pt(50.0 + 50.0 * libm::cos(turn), 50.0 * libm::sin(turn)),
    ];
    assert_eq!(road(&points), points);
}

#[test]
fn a_gentle_turn_is_rounded_as_widely_as_its_chords_and_deviation_allow() {
    let turn = 3.0_f64.to_radians();
    let corner = |chord: f64| {
        [
            pt(0.0, 0.0),
            pt(chord, 0.0),
            pt(chord + chord * libm::cos(turn), chord * libm::sin(turn)),
        ]
    };
    // 相邻弦长 50 m：半径约 102 m，折点处离来源 35 mm，采样成直线段后至多再多出一个矢高。
    // 相邻弦长 1 m：回切 0.45 m 先到上限，半径约 17 m，偏离更小。
    for (chord, cutback, deviation) in [(50.0, 2.674, 0.035), (1.0, 0.45, 0.0059)] {
        let points = corner(chord);
        let emitted = road(&points);
        assert_eq!(emitted.len(), 6, "two chords and three arc pieces");
        for end in [emitted[1], emitted[4]] {
            assert!((norm(sub(end, points[1])) - cutback).abs() < 1e-3);
        }
        for &p in &emitted {
            assert!(distance_to_polyline(p, &points) <= deviation + 1e-4);
        }
        let cut = distance_to_polyline(points[1], &emitted);
        assert!((deviation - 1e-4..=deviation + SAMPLE_MAX_SAGITTA_METERS).contains(&cut));
    }
}

#[test]
fn a_dense_source_arc_keeps_its_own_vertices() {
    // 来源已经是每 0.11 m 转 1.5° 的密集折线：相邻弦放不下圆弧，转角在接头预算内，原样发射。
    // 第二组弦长 0.104 m：比采样弦长下限短，仍是合格的规范弦，不得并入相邻弦。
    for chord in [0.11, 0.104] {
        let points = bend(chord, 1.5, 12, 0.0);
        let emitted = road(&points);
        assert_eq!(emitted.len(), points.len());
        for (emitted, source) in emitted.iter().zip(&points) {
            assert!(
                norm(sub(*emitted, *source)) < 1e-3,
                "{emitted:?} vs {source:?}"
            );
        }
    }
    // 同样的密集折线每点转 2.5°，超出接头预算又放不下圆弧，拒绝发射。
    assert!(
        repair_curve(
            &bend(0.11, 2.5, 12, 0.0),
            Corners::Rounded,
            None,
            None,
            None,
            None
        )
        .is_err()
    );
}

#[test]
fn parallel_road_lanes_keep_their_spacing_through_a_bend() {
    // 同一条路的两条车道绕同一个弯：外侧弦长 11.3 m，内侧因平移缩短到约 10.2 m。
    let outer = road(&bend(11.3, 18.7, 5, 0.0));
    let inner = road(&bend(11.3, 18.7, 5, 3.2));
    let spacing = |from: &[Vec3], to: &[Vec3]| {
        from.iter()
            .map(|&p| distance_to_polyline(p, to))
            .fold(f64::INFINITY, f64::min)
    };
    let closest = spacing(&outer, &inner).min(spacing(&inner, &outer));
    assert!(closest > 3.2 - 0.01, "lanes approach to {closest} m");
}

#[test]
fn short_chords_between_rounded_corners_merge_into_the_next_piece() {
    // 0.9 m 的弦两端各有 8° 折点：两段圆弧之间只剩 0.09 m 直线，不足一条规范弦。
    let points = bend(0.9, 8.0, 4, 0.0);
    let emitted = road(&points);
    assert_eq!(emitted.first(), points.first());
    assert_eq!(emitted.last(), points.last());
    for w in emitted.windows(2) {
        assert!(norm(sub(w[1], w[0])) > 0.1, "degenerate piece {w:?}");
    }
    for &p in &emitted {
        assert!(distance_to_polyline(p, &points) < 0.02);
    }
}

#[test]
fn a_corner_beside_the_lane_end_may_use_the_end_chord() {
    // 17.4° 的折点离车道端点 0.885 m：按端弦的 45% 回切只放得下 7 段，每段转 2.5°。
    let corner = [28.71, 0.0, 0.0];
    let end = add(corner, scale(heading(17.4), 0.885));
    let points = [[0.0; 3], corner, end];
    let emitted = road(&points);
    assert_eq!(emitted.first(), points.first());
    assert_eq!(emitted.last(), points.last());
    // 端点前仍留有一段沿来源端弦的直线。
    let before_end = emitted[emitted.len() - 2];
    assert!(distance_to_segment(before_end, corner, end) < 1e-9);
    assert!(norm(sub(end, before_end)) > 0.1);
    for &p in &emitted {
        assert!(distance_to_polyline(p, &points) < 0.062);
    }

    // 同一条短弦后面还有折点时，它的两头各归一个折点，不放宽。
    let next = add(end, scale(heading(34.8), 20.0));
    assert!(
        repair_curve(
            &[[0.0; 3], corner, end, next],
            Corners::Rounded,
            None,
            None,
            None,
            None
        )
        .is_err()
    );
}

fn edge(id: &str, points: &[Vec3]) -> SpatialEdge {
    SpatialEdge {
        traffic_edge_id: id.into(),
        centerline: Centerline {
            points: points.to_vec(),
        },
        source_end_before_weld: None,
    }
}

fn path(id: &str, entry: &str, internal: &[&str], exit: &str) -> ManeuverPath {
    ManeuverPath {
        id: id.into(),
        movement_id: id.into(),
        entry_edge_id: entry.into(),
        internal_edge_ids: internal.iter().map(|id| (*id).into()).collect(),
        exit_edge_id: exit.into(),
    }
}

fn clamps(edges: &[SpatialEdge], paths: &[ManeuverPath]) -> BoundaryClamps {
    let curves = edges
        .iter()
        .map(|edge| (edge.traffic_edge_id.as_str(), edge))
        .collect();
    boundary_clamps(paths, &curves).expect("clamps")
}

fn heading(degrees: f64) -> Vec3 {
    [
        libm::cos(degrees.to_radians()),
        libm::sin(degrees.to_radians()),
        0.0,
    ]
}

fn same(a: Option<Vec3>, b: Vec3) -> bool {
    a.is_some_and(|a| angle_rad(a, b) < 1e-12)
}

#[test]
fn external_lanes_keep_their_own_end_direction_and_the_junction_lane_follows() {
    // 入口车道沿 0°，路口内车道的首弦偏到 20°、末弦 30°，出口车道沿 50°。
    let turn_start = add(pt(0.0, 0.0), scale(heading(20.0), 3.0));
    let turn_end = add(turn_start, scale(heading(30.0), 3.0));
    let edges = [
        edge("entry", &[pt(-300.0, 0.0), pt(0.0, 0.0)]),
        edge("turn", &[pt(0.0, 0.0), turn_start, turn_end]),
        edge(
            "exit",
            &[turn_end, add(turn_end, scale(heading(50.0), 300.0))],
        ),
    ];
    let clamps = clamps(&edges, &[path("p", "entry", &["turn"], "exit")]);

    for lane in ["entry", "exit"] {
        assert_eq!(clamps.at_start(lane), None, "{lane}");
        assert_eq!(clamps.at_finish(lane), None, "{lane}");
    }
    assert!(same(clamps.at_start("turn"), heading(0.0)));
    assert!(same(clamps.at_finish("turn"), heading(50.0)));
    assert_eq!(
        clamps.source_at_start("turn"),
        Some(&ClampSource::ExternalLane("entry".into()))
    );
    assert_eq!(
        clamps.source_at_finish("turn"),
        Some(&ClampSource::ExternalLane("exit".into()))
    );
}

#[test]
fn every_junction_lane_leaving_one_external_lane_starts_along_it() {
    // 一条入口车道分出直行和右转：两条路口内车道的首弦不同，入口车道不取它们的平均。
    let edges = [
        edge("entry", &[pt(-300.0, 0.0), pt(0.0, 0.0)]),
        edge("through", &[pt(0.0, 0.0), pt(10.0, 0.2)]),
        edge(
            "right",
            &[pt(0.0, 0.0), add(pt(0.0, 0.0), scale(heading(-40.0), 4.0))],
        ),
        edge("ahead", &[pt(10.0, 0.2), pt(300.0, 0.2)]),
        edge(
            "side",
            &[
                add(pt(0.0, 0.0), scale(heading(-40.0), 4.0)),
                add(pt(0.0, 0.0), scale(heading(-40.0), 300.0)),
            ],
        ),
    ];
    let clamps = clamps(
        &edges,
        &[
            path("a", "entry", &["through"], "ahead"),
            path("b", "entry", &["right"], "side"),
        ],
    );
    assert_eq!(clamps.at_finish("entry"), None);
    assert!(same(clamps.at_start("through"), heading(0.0)));
    assert!(same(clamps.at_start("right"), heading(0.0)));
    assert!(same(clamps.at_finish("through"), heading(0.0)));
    assert!(same(clamps.at_finish("right"), heading(-40.0)));
}

#[test]
fn two_junction_lanes_meet_at_the_mean_of_their_end_chords() {
    let middle = add(pt(0.0, 0.0), scale(heading(10.0), 3.0));
    let end = add(middle, scale(heading(30.0), 3.0));
    let edges = [
        edge("entry", &[pt(-300.0, 0.0), pt(0.0, 0.0)]),
        edge("first", &[pt(0.0, 0.0), middle]),
        edge("second", &[middle, end]),
        edge("exit", &[end, add(end, scale(heading(30.0), 300.0))]),
    ];
    let clamps = clamps(&edges, &[path("p", "entry", &["first", "second"], "exit")]);
    assert!(same(clamps.at_finish("first"), heading(20.0)));
    assert!(same(clamps.at_start("second"), heading(20.0)));
    assert_eq!(
        clamps.source_at_start("second"),
        Some(&ClampSource::PairTarget)
    );
}
