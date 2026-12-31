//! 用同一世界的完整横断面查询四轮，不从车道图折线求高。
use super::*;
use laneflow_static_network::vehicle::{
    AxleDimensions, RearAxleLine, RearAxleTrace, SteeringLimits, TRACK_WORK_LIMIT, TrackOutcome,
    TrackQuery,
};

pub(super) fn check(t: &Trial, root: &SharedNetworkRevision, road: &Pavement) {
    let map = root.station_mapping();
    let relations = root.traffic().relations();
    for (i, body) in [BUS, SMALL].into_iter().enumerate() {
        let edges = t.paths()[i].route_edges();
        for (entry, id) in [(true, edges[0]), (false, *edges.last().unwrap())] {
            let edge = root.identity().ordinal(id).unwrap();
            let lane = relations.lane_edge_authoring_lane(edge).unwrap();
            let section = relations.authoring_section(lane).unwrap();
            let corridor = relations.section_corridor(section).unwrap();
            let span = &map.surface_spans(corridor)[0];
            let width = map.lane_footprint(lane).unwrap();
            assert!(width.supports_wheel && width.error_mm <= 1);
            assert_eq!(width.ends_mm, [[1_750, -1_750]; 2]);
            let length = map.corridor_domain(corridor).unwrap().length_mm();
            let (start, heading) = map.surface_frame_at(corridor, span.frame, 0).unwrap();
            let west = !entry && i == 0;
            let direction = if west { [-1., 0.] } else { [0., 1.] };
            assert_eq!(heading, direction);
            let point = |d: f64| [start[0] + d * heading[0], start[2] + d * heading[1]];
            let query = |d, length_mm| {
                let q = TrackQuery {
                    revision: root.network_revision(),
                    corridor,
                    frame: span.frame,
                    station_window_mm: [0, length],
                    traversable_lanes: &[lane],
                    axles: AxleDimensions {
                        wheelbase_m: body.wheelbase,
                        half_track_m: body.track / 2.,
                        reference_height_m: 0.35,
                    },
                    trace: RearAxleTrace::Line(RearAxleLine {
                        start_xz_m: point(d),
                        heading_xz: heading,
                        length_mm,
                    }),
                };
                let limits = SteeringLimits {
                    max_angle_rad: 0.6,
                    max_rate_rad_s: 0.7,
                    speed_m_s: 5.,
                };
                root.wheel_tracks(&q, limits, TRACK_WORK_LIMIT)
            };
            // 四轮分别落在同一条外接带的不同站位，覆盖两根弦的交点。
            let covered = |d, mm| {
                let report = query(d, mm);
                let TrackOutcome::Covered(p) = report.outcome else {
                    panic!("path={i} entry={entry} d={d} {report:?}")
                };
                assert_eq!(report.covered_prefix_mm, mm);
                p
            };
            let full = covered(8., 18_000);
            for d in [8., 16., 18., 22., 26.] {
                let [x, z] = point(d);
                let p = pose_on(body, [x, z], direction, 0., |x, z| road.height(x, z));
                let rear = [x, p.rear_y + 0.35, z];
                for b in [full, covered(d, 0)] {
                    for (bounds, exact) in [
                        (b.rear_m, rear),
                        (b.forward, p.forward),
                        (b.left, cross(p.normal, p.forward)),
                        (b.up, p.normal),
                    ] {
                        for ([lo, hi], value) in bounds.into_iter().zip(exact) {
                            assert!((lo..=hi).contains(&value), "{value} outside {lo}..{hi}");
                        }
                    }
                }
            }
            // 同一根车轴移入路口后，单独一条外接走廊已经不能证明四轮覆盖。
            let d = if entry { 35. } else { -1. };
            let report = query(d, 0);
            assert!(
                matches!(report.outcome, TrackOutcome::Unproven { .. }),
                "{report:?}"
            );
        }
    }
}
