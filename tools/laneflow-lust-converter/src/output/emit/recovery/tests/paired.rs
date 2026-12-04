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
    let expanded = run(&TopologyConvertOptions {
        source_shape_recovery: crate::config::SourceShapeRecovery::Within50Cm,
        ..compact
    })
    .unwrap();
    assert_eq!(
        expanded.topology.geometry_recovery,
        data.topology.geometry_recovery
    );
}
