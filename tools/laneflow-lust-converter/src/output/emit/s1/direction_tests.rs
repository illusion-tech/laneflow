use super::*;
use crate::convert::profiles::VehicleProfiles;
use crate::convert::topology::{
    TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
};
use crate::sumo::{parse_sumo_network_xml, parse_tll_static_xml};

#[test]
fn same_controlled_maneuver_with_a_three_and_a_half_degree_join_requires_compact() {
    let network = parse_sumo_network_xml(include_str!(
        "../../../../tests/fixtures/minimal/t-junction.net.xml"
    ))
    .unwrap();
    let signals = parse_tll_static_xml(include_str!(
        "../../../../tests/fixtures/minimal/t-junction.tll.xml"
    ))
    .unwrap();
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let (result, observed) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &network,
            &signals,
            profiles.rows(),
            &TopologyConvertOptions::default(),
            geom::ReportSource::unverified_unknown(),
        )
    });
    result.unwrap();
    let traffic = observed.traffic.unwrap();
    let inner = "sumo::J_0_0";
    let path = traffic
        .maneuver_paths
        .iter()
        .find(|p| p.internal_edge_ids.iter().any(|id| id == inner))
        .unwrap();
    let part = clip(&traffic, path);
    let mut programs = observed
        .edges
        .into_iter()
        .filter_map(|(id, outcome)| match outcome {
            observe::EdgeEmission::Emitted(program) => Some((id, program)),
            observe::EdgeEmission::Failed { .. } => None,
        })
        .collect::<BTreeMap<_, _>>();
    let straight = program_points(&programs[inner]);
    let [x, y, z] = straight[0];
    let end = *straight.last().unwrap();
    assert_eq!([y, z], [end[1], end[2]]);
    let mid = (x + end[0]) / 2.;
    // 保持两端及端向，中央两段各偏 1.75°，在接缝处相差 3.5°。
    let end_points = [
        [mid - 0.5, y, z],
        [mid, y, z + 0.5 * 1.75_f64.to_radians().tan()],
        [mid + 0.5, y, z],
        end,
    ];
    let point = |[x, y, z]: [f64; 3]| re::RoadEditingPoint3::try_new(x, y, z).unwrap();
    programs.insert(
        inner.into(),
        re::RoadEditingCurveProgram::try_new(
            point(straight[0]),
            end_points
                .into_iter()
                .map(|p| re::RoadEditingCurveSegment::line(point(p)))
                .collect(),
        )
        .unwrap(),
    );
    let run = |direction| {
        compile_part_with_source(
            &traffic,
            path,
            &part,
            &programs,
            direction,
            None,
            |_, _, _| {},
        )
    };
    let strict = run(GeometryDirectionProfile::Balanced2Deg);
    assert!(
        strict["diagnostics"]
            .to_string()
            .contains("DirectionDiscontinuity"),
        "{strict}"
    );
    let compact = run(GeometryDirectionProfile::Compact5Deg);
    assert_eq!(compact["status"], "accepted", "{compact}");
    assert!(!compact["maneuver_gates"].as_array().unwrap().is_empty());
}
