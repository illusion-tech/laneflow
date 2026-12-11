use super::*;
use crate::config::SourceShapeRecovery;
use crate::output::report::RecoveryMeasurement;

// 合流点位于规范坐标 (-1024, -1024)。该处量化后，初选在合流前横穿。
const MERGE: &str = r#"<net>
<location netOffset="0,0" convBoundary="-50,-50,2098,2098"/>
<edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="10" shape="-12.989,-4.066 -4.27,0.83"/></edge>
<edge id="C" from="Y" to="J"><lane id="C_0" index="0" speed="3" length="10" shape="-2.240,17.839 -3.43,7.91"/></edge>
<edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="4.80" shape="-4.27,0.83 -3.07,1.30 -1.96,1.32 -0.93,0.88 0,0"/></edge>
<edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" speed="3" length="8.94" shape="-3.43,7.91 -3.32,5.33 -2.77,3.60 -1.69,2.05 0,0"/></edge>
<edge id="B" from="J" to="Z"><lane id="B_0" index="0" speed="3" length="10" shape="0,0 6.263,-7.796"/></edge>
<junction id="X" type="dead_end" incLanes="" intLanes=""/>
<junction id="Y" type="dead_end" incLanes="" intLanes=""/>
<junction id="J" type="priority" incLanes="A_0 C_0" intLanes=":J_0_0 :J_1_0">
  <request index="0" response="10" foes="10" cont="0"/>
  <request index="1" response="00" foes="01" cont="0"/>
</junction>
<junction id="Z" type="dead_end" incLanes="B_0" intLanes=""/>
<connection from="A" to="B" fromLane="0" toLane="0" via=":J_0_0"/>
<connection from=":J_0" to="B" fromLane="0" toLane="0"/>
<connection from="C" to="B" fromLane="0" toLane="0" via=":J_1_0"/>
<connection from=":J_1" to="B" fromLane="0" toLane="0"/>
</net>"#;

fn compact(xml: &str, source_shape_recovery: SourceShapeRecovery) -> Result<TopologyArtifacts> {
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))?;
    let net = parse_sumo_network_xml(xml)?;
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
}

#[test]
fn compact_reselects_a_strict_merge_without_a_relaxed_candidate() {
    let first = compact(MERGE, SourceShapeRecovery::default()).unwrap();
    let optional = compact(MERGE, SourceShapeRecovery::Within50Cm).unwrap();
    assert_eq!(first.geometry_recovery, optional.geometry_recovery);
    for table in [&first.geometry_recovery, &optional.geometry_recovery] {
        let mut selected = 0;
        for (id, e) in table {
            let RecoveryMeasurement::Curve(obs) = &e.measurement else {
                unreachable!()
            };
            assert!(obs.source_deviation.is_none());
            if obs.strict_branch {
                selected += 1;
                let report = e.shape_readback.as_ref().unwrap();
                let other = if id == "sumo::J_0_0" {
                    "sumo::J_1_0"
                } else {
                    "sumo::J_0_0"
                };
                assert!(report.paired.is_none());
                assert_eq!(report.neighbors[other].meetings.len(), 1);
            }
        }
        assert!(selected > 0, "{:?}", table.keys());
    }
}

fn bent_exit() -> String {
    MERGE.replace(
        r#"length="10" shape="0,0 6.263,-7.796""#,
        r#"length="60" shape="0,0 18.789,-23.388 44.1214,-38.9538""#,
    )
}

#[test]
fn over_limit_exit_and_strict_merge_are_verified_in_the_same_revision() {
    let result = compact(&bent_exit(), SourceShapeRecovery::Within50Cm).unwrap();
    let table = &result.geometry_recovery;
    let exit = table["sumo:B_0"].shape_readback.as_ref().unwrap();
    assert!(exit.native_rejection.as_ref().unwrap().lower_m > 0.5);
    assert!(exit.deviation.upper_m <= 0.05);
    let ids = ["sumo::J_0_0", "sumo::J_1_0"];
    let mut changed = false;
    for (i, id) in ids.into_iter().enumerate() {
        assert_eq!(exit.neighbors[id].meetings.len(), 1);
        if let Some(edge) = table.get(id)
            && let RecoveryMeasurement::Curve(obs) = &edge.measurement
            && obs.strict_branch
        {
            changed = true;
            let report = edge.shape_readback.as_ref().unwrap();
            assert_eq!(report.neighbors[ids[1 - i]].meetings.len(), 1);
        }
    }
    assert!(changed);
}

#[test]
fn a_native_trial_cannot_publish_when_all_strict_merge_options_fail() {
    let xml = bent_exit().replace("-0.93,0.88", "-0.93,0.91");
    let error = compact(&xml, SourceShapeRecovery::Within50Cm)
        .expect_err("the exit alone cannot certify the merge")
        .to_string();
    assert!(error.contains("strict branch recovery"), "{error}");
    assert!(error.contains("retained_pool_rejected"), "{error}");
}

#[test]
fn compact_publication_checks_merges_without_any_recovered_edge() {
    // 两条笔直的内边在原点汇入出口。出口向上偏转时，
    // 钳制后的两条原生曲线在到达接点前又相交了一次。
    let (_, junctions) = MERGE.split_once("<junction").unwrap();
    let xml = format!(
        r#"<net>
<location netOffset="0,0" convBoundary="-50,-50,2098,2098"/>
<edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="10" shape="-20,0 -10,0"/></edge>
<edge id="C" from="Y" to="J"><lane id="C_0" index="0" speed="3" length="10.05" shape="-20,2 -10,1"/></edge>
<edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="10" shape="-10,0 0,0"/></edge>
<edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" speed="3" length="10.05" shape="-10,1 0,0"/></edge>
<edge id="B" from="J" to="Z"><lane id="B_0" index="0" speed="3" length="10" shape="0,0 10,2"/></edge>
<junction{junctions}"#
    );
    let net = parse_sumo_network_xml(&xml).unwrap();
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let baseline = convert_network_topology_with_tll_and_profiles(
        &net,
        &[],
        profiles.rows(),
        &TopologyConvertOptions::default(),
        geom::ReportSource::unverified_unknown(),
    )
    .unwrap();
    assert!(baseline.geometry_recovery.is_empty());
    for mode in [SourceShapeRecovery::Strict, SourceShapeRecovery::Within50Cm] {
        let error = compact(&xml, mode)
            .expect_err("changed native merge")
            .to_string();
        assert!(error.contains("no alternative strict program"), "{error}");
        let straight = xml.replace("0,0 10,2", "0,0 10,0");
        assert!(
            compact(&straight, mode)
                .unwrap()
                .geometry_recovery
                .is_empty()
        );
    }
}
