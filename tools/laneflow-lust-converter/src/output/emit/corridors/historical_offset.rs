//! 固定来源的横向布局调查。复用生产直线判定，并保留所有机动对端提供的切向。

use super::{Straight, geom};
use crate::{
    convert::topology::{TopologyConvertOptions, convert_network_topology_with_tll_and_profiles},
    output::{
        emit::observe,
        model::{Centerline, LaneEdge, SpatialEdge},
    },
    source::verify::prepare_verified_lust_inputs,
    sumo::{parse_sumo_network_xml, parse_tll_static_xml},
};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn historical_offset_at_original_junctions() {
    let root = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("LUST_SOURCE_DIR"));
    let source = prepare_verified_lust_inputs(&root).unwrap();
    let network = parse_sumo_network_xml(source.net_xml()).unwrap();
    assert_eq!(network.external_lane_count(), 8_622);
    assert!(
        network
            .lanes
            .iter()
            .filter(|lane| !lane.function_internal)
            .all(|lane| lane.width.is_none())
    );
    let signals = parse_tll_static_xml(source.tll_xml()).unwrap();
    let (report, observed) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &network,
            &signals,
            &[],
            &TopologyConvertOptions {
                require_lust_location_anchors: true,
                emit_infeasibility_report: true,
                ..Default::default()
            },
            source.report_source().clone(),
        )
    });
    assert!(report.unwrap().network_lfca.is_empty());
    let curves: Vec<_> = observed
        .edges
        .into_iter()
        .zip(observed.inputs)
        .map(|((id, _), input)| SpatialEdge {
            traffic_edge_id: id,
            centerline: Centerline {
                points: input.points,
            },
            source_end_before_weld: None,
        })
        .collect();
    let curves: HashMap<_, _> = curves
        .iter()
        .map(|edge| (edge.traffic_edge_id.as_str(), edge))
        .collect();
    let mut traffic = observed.traffic.unwrap();
    let ends = geom::boundary_clamps(&traffic.maneuver_paths, &curves).unwrap();
    traffic.maneuver_paths.clear();
    let raw = geom::boundary_clamps(&traffic.maneuver_paths, &curves).unwrap();
    let mut roads = BTreeMap::<&str, Vec<&LaneEdge>>::new();
    for lane in &traffic.lane_graph.edges {
        if let Some(road) = lane.road.as_deref() {
            roads.entry(road).or_default().push(lane);
        }
    }
    let mut pairs = 0;
    let mut two_points = 0;
    let mut nominal = 0;
    let mut offset_only = 0;
    let mut with_ends = 0;
    assert_eq!(
        roads.values().filter(|lanes| lanes.len() > 1).count(),
        1_935
    );
    for (road, mut lanes) in roads {
        lanes.sort_by_key(|lane| lane.index);
        for pair in lanes.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert_eq!(a.index + 1, b.index);
            pairs += 1;
            let pa = &curves[a.id.as_str()].centerline.points;
            let pb = &curves[b.id.as_str()].centerline.points;
            two_points += usize::from(pa.len() == 2 && pb.len() == 2);
            let Some(line) = Straight::from_shape(pa) else {
                continue;
            };
            let fits = |offset, clamps| {
                line.matches(pa, 0.0, clamps, a) && line.matches(pb, offset, clamps, b)
            };
            let half_widths = (a.width + b.width) / 2.0;
            nominal += usize::from(fits(half_widths, &ends));
            let raw_fit = fits(half_widths + 0.10, &raw);
            let end_fit = fits(half_widths + 0.10, &ends);
            offset_only += usize::from(raw_fit);
            with_ends += usize::from(end_fit);
            match (road, a.index) {
                ("--30528#28", 1) => {
                    assert!(raw_fit && !end_fit);
                    let v = ends
                        .junction_at_finish(&a.id)
                        .expect("original exit maneuver");
                    let [x, z] = line.heading;
                    let angle = (x * v[2] - z * v[0])
                        .atan2(x * v[0] + z * v[2])
                        .to_degrees();
                    assert!((2.850..2.851).contains(&angle));
                }
                ("--31056#2", 0) => {
                    assert!(!raw_fit);
                    assert!((5.13..5.14).contains(&((a.length - line.length) * 1000.0)));
                }
                ("--31056#1", 0) => {
                    assert_eq!((pa.len(), pb.len()), (3, 3));
                    assert!(!raw_fit);
                    let first = Straight::from_shape(&pa[..2]).unwrap();
                    let [x, z] = first.heading;
                    let shift = x * (pb[1][0] - pa[1][0]) + z * (pb[1][2] - pa[1][2]);
                    assert!((-0.163..-0.161).contains(&shift));
                }
                _ => {}
            }
        }
    }
    assert_eq!((pairs, two_points), (2_843, 689));
    assert_eq!((nominal, offset_only, with_ends), (0, 128, 0));
}
