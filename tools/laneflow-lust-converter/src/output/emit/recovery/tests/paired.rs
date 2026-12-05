use super::*;
use crate::convert::routes::compiled::{checked_revision_with_spatial, edge_ordinal};
use crate::convert::topology::convert_static_from_inputs;

// 将真实转弯的两条内边平移到局部坐标。入口复现原边界方向，出口沿末弦延伸。
const NET: &str = r#"<net>
<location netOffset="0,0" convBoundary="-50,-50,50,50"/>
<edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="30" shape="2.75,29.87 0,0"/></edge>
<edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="5.23" shape="0,0 0.34,-2.77 1.51,-4.79 1.60,-4.84"/></edge>
<edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" speed="3" length="5.10" shape="1.60,-4.84 3.49,-6.05 6.30,-6.57"/></edge>
<edge id="B" from="J" to="Z"><lane id="B_0" index="0" speed="3" length="30" shape="6.30,-6.57 35.80,-12.03"/></edge>
<junction id="X" type="dead_end" incLanes="" intLanes=""/>
<junction id="J" type="priority" incLanes="A_0" intLanes=":J_1_0">
  <request index="0" response="0" foes="0" cont="1"/>
</junction>
<junction id="Z" type="dead_end" incLanes="B_0" intLanes=""/>
<connection from="A" to="B" fromLane="0" toLane="0" via=":J_0_0"/>
<connection from=":J_0" to="B" fromLane="0" toLane="0" via=":J_1_0"/>
<connection from=":J_1" to="B" fromLane="0" toLane="0"/>
</net>"#;

#[test]
fn strict_compact_recovers_adjacent_internal_edges_as_one_turn() {
    const DUE: &str = r#"<routes><vehicle id="turn" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="A B"/></vehicle></routes>"#;
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let run = |options: &TopologyConvertOptions| {
        convert_static_from_inputs(
            NET,
            "<additional/>",
            &profiles,
            [DUE, "<routes/>", "<routes/>"],
            options,
            geom::ReportSource::unverified_unknown(),
        )
    };
    let default = run(&TopologyConvertOptions::default())
        .unwrap_err()
        .to_string();
    assert!(default.contains("sumo::J_"), "{default}");
    let compact = TopologyConvertOptions {
        direction_profile: GeometryDirectionProfile::Compact5Deg,
        ..Default::default()
    };
    let data = run(&compact).unwrap();
    let revision = checked_revision_with_spatial(
        &data.topology.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    let poses = revision.spatial().unwrap().lane_pose().unwrap();
    let keys = ["sumo::J_0_0", "sumo::J_1_0"];
    let reports = keys.map(|id| {
        data.topology.geometry_recovery[id]
            .shape_readback
            .as_ref()
            .unwrap()
            .paired
            .as_ref()
            .unwrap()
    });
    assert_eq!(reports[0], reports[1]);
    assert_eq!(reports[0].edges, keys);
    let [a, b] = keys.map(|id| {
        let ordinal = edge_ordinal(&revision, id).unwrap();
        poses
            .lane_geometry(ordinal)
            .unwrap()
            .points()
            .iter()
            .map(|p| [p.x, p.y, p.z].map(f64::from))
            .collect::<Vec<_>>()
    });
    let [before, join] = *a.last_chunk::<2>().unwrap();
    assert_eq!(a[0], [0.; 3]);
    assert_eq!(*b.last().unwrap(), [6.30_f32, 0., -6.57].map(f64::from));
    assert_eq!(join, [1.60_f32, 0., -4.84].map(f64::from));
    assert_eq!(join, b[0]);
    let incoming = (join[2] - before[2]).atan2(join[0] - before[0]);
    let outgoing = (b[1][2] - join[2]).atan2(b[1][0] - join[0]);
    let original = ((-0.05_f64).atan2(0.09) + (-1.21_f64).atan2(1.89)) * 0.5;
    for heading in [incoming, outgoing] {
        assert!((heading - original).abs().to_degrees() <= 5.);
    }
    let turn = (outgoing - incoming).abs().to_degrees();
    assert!(turn <= 5. && (turn - reports[0].join_degrees).abs() < 1e-5);

    // 启用来源放宽仍应先选中满足原双向拟合的共同方向。
    let (expanded, reviews) = geom::recovery::observe_reviews(|| {
        run(&TopologyConvertOptions {
            source_shape_recovery: crate::config::SourceShapeRecovery::Within50Cm,
            ..compact
        })
    });
    let expanded = expanded.unwrap();
    assert_eq!(reviews.shape, 0, "{reviews:?}");
    assert_eq!(
        expanded.topology.geometry_recovery,
        data.topology.geometry_recovery
    );
}

// B 的外部弯道需要放宽来源偏差，J 的两条相连内边仍能满足原双向拟合。
const MIXED: &str = r#"<net>
<location netOffset="-285448.66,-5492398.13" convBoundary="0,0,13613.76,11455.04"/>
<edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="13.89" length="48.33" shape="5023.27,6687.83 4975.12,6683.57"/></edge>
<edge id="B" from="J" to="K"><lane id="B_0" index="0" speed="13.89" length="41.64" shape="4970.60,6684.32 4968.30,6685.64 4952.88,6684.40 4948.43,6681.83 4948.91,6676.55 4953.64,6674.08 4961.37,6674.58"/></edge>
<edge id="C" from="K" to="J"><lane id="C_0" index="0" speed="13.89" length="11.87" shape="4961.37,6674.58 4969.36,6675.60 4971.87,6678.48"/></edge>
<edge id="D" from="J" to="X"><lane id="D_0" index="0" speed="13.89" length="48.33" shape="4975.41,6680.28 5023.56,6684.54"/></edge>
<edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="13.89" length="4.71" shape="4975.12,6683.57 4973.73,6683.54 4972.75,6683.54 4971.82,6683.69 4970.60,6684.32"/></edge>
<edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" speed="13.89" length="4.15" shape="4971.87,6678.48 4972.69,6679.37 4973.39,6679.88 4974.21,6680.14 4975.41,6680.28"/></edge>
<edge id=":J_2" function="internal"><lane id=":J_2_0" index="0" speed="13.89" length="3.70" shape="4971.87,6678.48 4972.90,6680.12 4973.04,6681.64 4972.93,6681.84"/></edge>
<edge id=":J_3" function="internal"><lane id=":J_3_0" index="0" speed="13.89" length="3.47" shape="4972.93,6681.84 4972.27,6683.04 4970.60,6684.32"/></edge>
<junction id="X" type="dead_end" incLanes="D_0" intLanes=""/>
<junction id="K" type="priority" incLanes="B_0" intLanes=""/>
<junction id="J" type="priority" incLanes="A_0 C_0" intLanes=":J_0_0 :J_1_0 :J_3_0">
  <request index="0" response="000" foes="100" cont="0"/>
  <request index="1" response="000" foes="000" cont="0"/>
  <request index="2" response="001" foes="001" cont="1"/>
</junction>
<connection from="B" to="C" fromLane="0" toLane="0"/>
<connection from="A" to="B" fromLane="0" toLane="0" via=":J_0_0"/>
<connection from="C" to="D" fromLane="0" toLane="0" via=":J_1_0"/>
<connection from="C" to="B" fromLane="0" toLane="0" via=":J_2_0"/>
<connection from=":J_0" to="B" fromLane="0" toLane="0"/>
<connection from=":J_1" to="D" fromLane="0" toLane="0"/>
<connection from=":J_2" to="B" fromLane="0" toLane="0" via=":J_3_0"/>
<connection from=":J_3" to="B" fromLane="0" toLane="0"/>
</net>"#;

#[test]
fn mixed_approach_can_use_an_original_fit_internal_pair() {
    use crate::config::SourceShapeRecovery;
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let net = parse_sumo_network_xml(MIXED).unwrap();
    let run = |source_shape_recovery| {
        convert_network_topology_with_tll_and_profiles(
            &net,
            &[],
            profiles.rows(),
            &TopologyConvertOptions {
                direction_profile: GeometryDirectionProfile::Compact5Deg,
                source_shape_recovery,
                ..Default::default()
            },
            geom::ReportSource::unverified_unknown(),
        )
    };
    let original = run(SourceShapeRecovery::default()).unwrap_err().to_string();
    assert!(original.contains("sumo:B_0"), "{original}");
    let ((result, sampling), reviews) = geom::recovery::observe_reviews(|| {
        geom::recovery::external::observe_sampling(|| run(SourceShapeRecovery::Within50Cm))
    });
    let charged: Vec<_> = sampling
        .iter()
        .filter_map(|(lane, units)| (lane == "sumo:B_0").then_some(*units))
        .collect();
    assert_eq!(charged.len(), 1, "B_0 sampling budgets: {charged:?}");
    assert!(
        (1..=4_000_000).contains(&charged[0]),
        "B_0 sampling units: {}",
        charged[0]
    );
    let lane = [[-1831.76, 0., 956.05], [-1836.28, 0., 956.8]];
    let charged = reviews
        .independent
        .iter()
        .filter(|ends| **ends == lane)
        .count();
    // 这条内边会用完独立复核名额。切换到 500 mm 时仍共用同一份预算。
    assert_eq!(charged, 8, "J_0_0 reviews: {reviews:?}");
    assert!(reviews.shape > 0, "{reviews:?}");
    let result = result.unwrap();
    let reports = result.geometry_recovery;
    let outer = reports["sumo:B_0"].shape_readback.as_ref().unwrap();
    assert!(outer.paired.is_none() && (0.05..=0.50).contains(&outer.deviation.upper_m));
    let keys = ["sumo::J_2_0", "sumo::J_3_0"];
    let pair = keys.map(|key| {
        reports[key]
            .shape_readback
            .as_ref()
            .unwrap()
            .paired
            .as_ref()
            .unwrap()
    });
    assert_eq!(pair[0], pair[1]);
    assert_eq!(pair[0].edges, keys);
    assert!(pair[0].join_degrees <= 5.);
    assert!(reports["sumo::J_1_0"].shape_readback.is_none());
}
