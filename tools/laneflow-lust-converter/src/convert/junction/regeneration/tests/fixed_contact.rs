use super::*;

use crate::{
    convert::{
        arrival::{Arrivals, DestinationRoad},
        routes::compiled::{checked_revision_with_spatial, edge_ordinal},
        topology::{TopologyConvertOptions, convert_network_packages},
    },
    output::geom::ReportSource,
};
use laneflow_static_contract::EntityKind;
use laneflow_static_network::SpatialBuildOption;

#[test]
fn resumes_shapes_at_the_same_ports_when_fixed_lane_contact_rejects_first_choices() {
    let xml = r#"<net version="0.27">
        <location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>
        <edge id="A" from="X" to="J">
            <lane id="A_0" index="0" speed="3" length="20" shape="6776.88,5727.52 6796.88,5727.52"/>
        </edge>
        <edge id="B" from="J" to="Y">
            <lane id="B_0" index="0" speed="3" length="20" shape="6816.88,5731.52 6836.88,5731.52"/>
        </edge>
        <edge id="D" from="P" to="Q">
            <lane id="D_0" index="0" speed="3" length="1" shape="6802.88,5730.92 6803.88,5730.92"/>
        </edge>
        <edge id=":J_0" function="internal">
            <lane id=":J_0_0" index="0" speed="3" length="21.66"
                shape="6796.88,5727.52 6812.88,5727.52 6816.88,5731.52"/>
        </edge>
        <junction id="X" type="dead_end" incLanes="" intLanes=""/>
        <junction id="Y" type="dead_end" incLanes="B_0" intLanes=""/>
        <junction id="P" type="dead_end" incLanes="" intLanes=""/>
        <junction id="Q" type="dead_end" incLanes="D_0" intLanes=""/>
        <junction id="J" type="priority" incLanes="A_0" intLanes=":J_0_0"
                  shape="6789,5719 6822,5719 6822,5740 6789,5740">
            <request index="0" response="0" foes="0" cont="0"/>
        </junction>
        <connection from="A" to="B" fromLane="0" toLane="0" via=":J_0_0"/>
        <connection from=":J_0" to="B" fromLane="0" toLane="0"/>
    </net>"#;
    let network = parse_sumo_network_xml(xml).unwrap();
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    // 到达限制入口必须使用原末点。两处出口站位的首条合格扫掠曲线都与 D 新增接触。
    let arrivals = Arrivals {
        roads: BTreeMap::from([(
            "A".into(),
            DestinationRoad {
                reference_lane: "A_0".into(),
                length_mm: 20_000,
                vehicles_at: BTreeMap::from([(19_500, vec!["early".into()])]),
            },
        )]),
        positions: vec![19_500],
    };
    for direction_profile in [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ] {
        let options = TopologyConvertOptions {
            regenerate_junction_geometry: true,
            direction_profile,
            ..Default::default()
        };
        let (artifact, _, cuts) = convert_network_packages(
            &network,
            &[],
            profiles.rows(),
            &options,
            ReportSource::unverified_unknown(),
            &arrivals,
        )
        .expect("same attachments with a shape that clears the fixed lane");
        let revision = checked_revision_with_spatial(
            &artifact.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let counts = revision.traffic().entity_counts();
        assert_eq!(counts.count(EntityKind::VehicleProfile), 6);
        assert_eq!(counts.count(EntityKind::ManeuverPath), 1);
        assert_eq!(artifact.junction_regeneration.len(), 1);
        let [arrival] = cuts.lane("sumo:A_0") else {
            panic!("expected one source arrival fragment");
        };
        assert!(arrival.is_arrival);
        assert_eq!(arrival.position_mm, 19_500);
        let poses = revision.spatial().unwrap().lane_pose().unwrap();
        let exit = edge_ordinal(&revision, "sumo:B_0").unwrap();
        assert_eq!(poses.lane_geometry(exit).unwrap().points()[0].x, 10.5);
    }
}
