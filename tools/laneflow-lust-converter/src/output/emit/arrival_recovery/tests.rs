use crate::convert::{
    arrival::{arrival_key, station_mm},
    profiles::VehicleProfiles,
    topology::{TopologyConvertOptions, convert_static_from_inputs},
};
use crate::output::geom::ReportSource;

#[test]
fn arrival_qualification_includes_the_other_strict_merge_maneuver() {
    use crate::config::SourceShapeRecovery;
    use crate::convert::{arrival::cut_key, routes::compiled};
    use crate::output::report::RecoveryMeasurement;
    use laneflow_compiler::GeometryDirectionProfile::Compact5Deg;

    // C_0 要恢复到达切点，原生超差的 C_1 只给资格图引入第一条合流机动。
    // 普通严格内边的最终检查必须补齐另一条合流机动及其使用方。
    let xml = include_str!("../../../../tests/fixtures/minimal/arrival-native-merge.net.xml");
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let due = r#"<routes><vehicle id="h66789c1:1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="C"/></vehicle></routes>"#;
    let result = convert_static_from_inputs(
        xml,
        "<additional/>",
        &profiles,
        [due, "<routes/>", "<routes/>"],
        &TopologyConvertOptions {
            direction_profile: Compact5Deg,
            source_shape_recovery: SourceShapeRecovery::Within50Cm,
            ..Default::default()
        },
        ReportSource::unverified_unknown(),
    )
    .unwrap()
    .topology;
    assert!(matches!(
        result.geometry_recovery["sumo:C_0"].measurement,
        RecoveryMeasurement::Arrival { .. }
    ));
    let sibling = result.geometry_recovery["sumo:C_1"]
        .shape_readback
        .as_ref()
        .unwrap();
    assert!(sibling.native_rejection.is_some());
    for lane in ["sumo::K_0_0", "sumo::K_1_0"] {
        assert!(matches!(
            &result.geometry_recovery[lane].measurement,
            RecoveryMeasurement::Curve(obs) if obs.source_deviation.is_none()
        ));
    }
    let revision = compiled::checked_revision(&result.network_lfca).unwrap();
    for lane in ["C_0", "C_1"] {
        assert!(compiled::edge_ordinal(&revision, &cut_key(lane, 13_895)).is_some());
    }
}

#[test]
fn compact_preserves_sibling_arrivals_and_rejects_a_partially_shared_road() {
    use crate::convert::{arrival::cut_key, routes::compiled};
    use laneflow_compiler::GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};

    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let run = |direction_profile, sibling_x: u32| {
        let xml = format!(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>
            <edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="120" shape="7983.332782155,9636.914939965 8004.526911286,9518.801397599"/></edge>
            <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="5" shape="8004.526911286,9518.801397599 8005.41,9513.88"/></edge>
            <edge id="C" from="J" to="Z">
                <lane id="C_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8010.87,9486.63"/>
                <lane id="C_1" index="1" width="3" speed="3" length="28" shape="8020,9514 8020,9486"/>
                <lane id="C_2" index="2" width="3" speed="3" length="28" shape="{sibling_x},9514 {sibling_x},9486"/>
            </edge>
            <junction id="X" type="dead_end" incLanes="" intLanes=""/>
            <junction id="J" type="priority" incLanes="A_0" intLanes=":J_0_0"/>
            <junction id="Z" type="dead_end" incLanes="C_0 C_1 C_2" intLanes=""/>
            <connection from="A" to="C" fromLane="0" toLane="0" via=":J_0_0"/>
            <connection from=":J_0" to="C" fromLane="0" toLane="0"/>
        </net>"#
        );
        let due = r#"<routes><vehicle id="h66789c1:1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="C"/></vehicle></routes>"#;
        convert_static_from_inputs(
            &xml,
            "<additional/>",
            &profiles,
            [due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                direction_profile,
                ..Default::default()
            },
            ReportSource::unverified_unknown(),
        )
    };
    let result = run(Compact5Deg, 8024).unwrap().topology;
    assert_eq!(result.geometry_recovery.len(), 1);
    assert!(result.geometry_recovery.contains_key("sumo:C_0"));
    let revision = compiled::checked_revision(&result.network_lfca).unwrap();
    for lane in ["C_0", "C_1", "C_2"] {
        assert!(compiled::edge_ordinal(&revision, &cut_key(lane, 13_895)).is_some());
    }
    // C_0 的形状不变。3 m 间距使 C_1 和 C_2 共用走廊，整路必须拒绝。
    for (profile, x) in [(Balanced2Deg, 8024), (Compact5Deg, 8023)] {
        let message = run(profile, x).unwrap_err().to_string();
        assert!(
            message.contains("DegenerateSegment") || message.contains("ApproximationNotConverged"),
            "{message}"
        );
    }
}

#[test]
fn paired_midpoints_require_exactly_two_independent_lanes_and_compact_profile() {
    use crate::convert::{arrival::cut_key, routes::compiled};
    use laneflow_compiler::GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let run = |direction_profile, extra_lane: bool| {
        let mut xml = String::from(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>"#,
        );
        let mut lanes = String::new();
        for i in 0..2 {
            let shift = i * 10;
            xml.push_str(&format!(r#"
                <edge id="A{i}" from="X{i}" to="J"><lane id="A{i}_0" index="0" speed="3" length="120" shape="{}.332782155,9636.914939965 {}.526911286,9518.801397599"/></edge>
                <edge id=":J_{i}" function="internal"><lane id=":J_{i}_0" index="0" speed="3" length="5" shape="{}.526911286,9518.801397599 {}.41,9513.88"/></edge>
                <junction id="X{i}" type="dead_end" incLanes="" intLanes=""/>
                <connection from="A{i}" to="C" fromLane="0" toLane="{i}" via=":J_{i}_0"/>
                <connection from=":J_{i}" to="C" fromLane="0" toLane="{i}"/>
            "#,7983+shift,8004+shift,8004+shift,8005+shift));
            lanes.push_str(&format!(r#"<lane id="C_{i}" index="{i}" speed="3" length="27.79" shape="{}.41,9513.88 {}.87,9486.63"/>"#,8005+shift,8010+shift));
        }
        let third = if extra_lane {
            lanes.push_str(
                r#"<lane id="C_2" index="2" speed="3" length="28" shape="8040,9514 8040,9486"/>"#,
            );
            " C_2"
        } else {
            ""
        };
        xml.push_str(&format!(
            r#"<edge id="C" from="J" to="Z">{lanes}</edge>
            <junction id="J" type="priority" incLanes="A0_0 A1_0" intLanes=":J_0_0 :J_1_0"/>
            <junction id="Z" type="dead_end" incLanes="C_0 C_1{third}" intLanes=""/></net>"#
        ));
        let due = r#"<routes><vehicle id="h66789c1:1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="C"/></vehicle></routes>"#;
        convert_static_from_inputs(
            &xml,
            "<additional/>",
            &profiles,
            [due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                direction_profile,
                ..Default::default()
            },
            ReportSource::unverified_unknown(),
        )
    };
    let result = run(Compact5Deg, false).unwrap().topology;
    let revision = compiled::checked_revision(&result.network_lfca).unwrap();
    for i in 0..2 {
        let raw = format!("C_{i}");
        let super::RecoveryMeasurement::Arrival { arrival_knot } =
            &result.geometry_recovery[&format!("sumo:{raw}")].measurement
        else {
            panic!("missing arrival evidence")
        };
        assert_eq!(arrival_knot.paired_lane, Some(format!("sumo:C_{}", 1 - i)));
        assert!(compiled::edge_ordinal(&revision, &cut_key(&raw, 13_895)).is_some());
    }
    for (profile, extra) in [(Balanced2Deg, false), (Compact5Deg, true)] {
        let error = run(profile, extra).unwrap_err().to_string();
        assert!(
            error.contains("DegenerateSegment") || error.contains("ApproximationNotConverged"),
            "{error}"
        );
    }
}

#[test]
fn independent_cut_repairs_accumulate_and_joint_controller_repairs_require_a_witness() {
    // 两条独立道路各有同一方向约束，相同中点切分分别可修。加入同一控制器后，
    // 每条道路的资格都须验证另一条的受控机动，单条提案不能恢复该控制器。
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let second = (0..10000)
        .map(|i| format!("arrival-{i}"))
        .find(|id| station_mm(arrival_key(id), 27_790) == Some(13_895))
        .unwrap();
    let run = |controlled: bool, roads: &[(&str, &str)]| {
        let mut xml = String::from(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>"#,
        );
        let mut due = String::from("<routes>");
        for (i, (entry, exit)) in [("A", "C"), ("B", "E")].into_iter().enumerate() {
            let gate = if controlled {
                format!(r#"tl="J" linkIndex="{i}""#)
            } else {
                String::new()
            };
            xml.push_str(&format!(r#"
                <edge id="{entry}" from="X{i}" to="J"><lane id="{entry}_0" index="0" speed="3" length="120" shape="7983.332782155,9636.914939965 8004.526911286,9518.801397599"/></edge>
                <edge id=":J_{i}" function="internal"><lane id=":J_{i}_0" index="0" speed="3" length="5" shape="8004.526911286,9518.801397599 8005.41,9513.88"/></edge>
                <edge id="{exit}" from="J" to="Z{i}"><lane id="{exit}_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8010.87,9486.63"/></edge>
                <junction id="X{i}" type="dead_end" incLanes="" intLanes=""/><junction id="Z{i}" type="dead_end" incLanes="{exit}_0" intLanes=""/>
                <connection from="{entry}" to="{exit}" fromLane="0" toLane="0" via=":J_{i}_0" {gate}/>
                <connection from=":J_{i}" to="{exit}" fromLane="0" toLane="0"/>
            "#));
        }
        let signal = if controlled {
            r#"<tlLogic id="J" type="static" programID="1" offset="0"><phase duration="30" state="GG"/><phase duration="30" state="rr"/></tlLogic>"#
        } else {
            ""
        };
        let kind = if controlled {
            "traffic_light"
        } else {
            "priority"
        };
        xml.push_str(&format!(r#"<junction id="J" type="{kind}" incLanes="A_0 B_0" intLanes=":J_0_0 :J_1_0"/>{signal}</net>"#));
        for (i, (id, road)) in roads.iter().enumerate() {
            due.push_str(&format!(r#"<vehicle id="{id}" type="passenger1" depart="{}" departPos="random" arrivalPos="random"><route edges="{road}"/></vehicle>"#,28800+i));
        }
        due.push_str("</routes>");
        convert_static_from_inputs(
            &xml,
            &format!("<additional>{signal}</additional>"),
            &profiles,
            [&due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions::default(),
            ReportSource::unverified_unknown(),
        )
    };
    let a = ("h66789c1:1", "C");
    let b = (second.as_str(), "E");
    for demand in [a, b] {
        let result = run(true, &[demand]).unwrap();
        assert_eq!(result.topology.geometry_recovery.len(), 1);
    }
    let both = run(false, &[a, b]).unwrap();
    assert_eq!(both.topology.geometry_recovery.len(), 2);
    let message = run(true, &[a, b]).unwrap_err().to_string();
    assert!(
        message.contains("ApproximationNotConverged") || message.contains("DegenerateSegment"),
        "{message}"
    );
}
