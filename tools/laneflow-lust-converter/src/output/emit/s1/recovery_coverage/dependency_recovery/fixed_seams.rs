//! #1664 固定来源回归。用全网原程序和路径身份分别验证目标机动与所有使用方。
use super::single_edge_design_reuse::{
    polyline_as_controls, reference_emitted_polyline, review_handle,
};
use super::*;
use crate::convert::profiles::{convert_vehicle_profiles, select_passenger_vtypes};
use crate::convert::topology::{
    TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
};
use crate::source::verify::prepare_verified_lust_inputs;
use crate::sumo::{parse_sumo_network_xml, parse_tll_static_xml, parse_vtypes_xml};

fn pinned_observation() -> observe::EmissionObservation {
    let root = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("pinned LuST source"));
    let files = prepare_verified_lust_inputs(&root).unwrap();
    let network = parse_sumo_network_xml(files.net_xml()).unwrap();
    let signals = parse_tll_static_xml(files.tll_xml()).unwrap();
    let types = parse_vtypes_xml(files.vtypes_xml()).unwrap();
    let profiles = convert_vehicle_profiles(&select_passenger_vtypes(&types).unwrap()).unwrap();
    let options = TopologyConvertOptions {
        require_lust_location_anchors: true,
        emit_infeasibility_report: true,
        ..Default::default()
    };
    let (run, observation) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &network,
            &signals,
            &profiles,
            &options,
            files.report_source().clone(),
        )
    });
    assert_eq!(run.unwrap().infeasibility_report.unwrap().total(), 7_510);
    observation
}

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn pinned_stop_line_partition_includes_every_departing_maneuver() {
    let observation = pinned_observation();
    let programs = observation
        .edges
        .into_iter()
        .filter_map(|(id, emission)| match emission {
            observe::EdgeEmission::Emitted(program) => Some((id, program)),
            observe::EdgeEmission::Failed { .. } => None,
        })
        .collect();
    let traffic = observation.traffic.unwrap();
    let all = traffic
        .maneuver_paths
        .iter()
        .map(|p| p.id.clone())
        .collect();
    let groups = components::inventory(&traffic, &programs, &all);
    assert_eq!((all.len(), groups.len()), (14_098, 11_642));
    let straight = "sumo:-13968:--31056#2_0-to---31056#1_0::-13968_8_0";
    let group = groups
        .iter()
        .find(|g| g.paths.iter().any(|p| p == straight))
        .unwrap();
    assert_eq!(
        (
            group.paths.len(),
            group.edges.len(),
            group.missing_edges.len(),
            group.controllers.len()
        ),
        (14, 32, 8, 1)
    );
    let part = clip_paths(&traffic, HashSet::from([straight]));
    assert_eq!(
        part.maneuver_paths
            .iter()
            .map(|p| p.id.as_str())
            .collect::<BTreeSet<_>>(),
        group.paths.iter().map(String::as_str).collect()
    );
    assert_eq!(part.signals.controllers.len(), 1);
}

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn pinned_short_internal_turns_use_the_same_source_fit_bound() {
    let observation = pinned_observation();
    // 设计页公布的向外舍入界，单位为米。
    let mut targets = BTreeMap::from([
        ("sumo::-25490_4_0", (0.0825, 0.0664)),
        ("sumo::-19726_2_0", (0.1637, 0.0681)),
    ]);
    for ((id, emission), input) in observation.edges.into_iter().zip(observation.inputs) {
        let Some((lower_floor, reference_ceiling)) = targets.remove(id.as_str()) else {
            continue;
        };
        assert!(matches!(emission, observe::EdgeEmission::Failed { .. }));
        let reference = reference_emitted_polyline(&input, 3 * input.points.len());
        let limits = sampler::reshape::quality::fit_with_handle(
            &polyline_as_controls(&reference),
            &input.points,
            &mut review_handle(),
        )
        .unwrap();
        let canonical_source = input
            .points
            .iter()
            .map(|p| p.map(|v| f64::from(v as f32)))
            .collect::<Vec<_>>();
        let raw_fit = sampler::reshape::quality::fit_with_handle(
            &polyline_as_controls(&canonical_source),
            &input.points,
            &mut review_handle(),
        )
        .unwrap();
        assert!(raw_fit.within(limits), "{id}: source polyline fit");
        assert!(
            !sampler::short_turn::emits(&input.points),
            "{id}: source turns"
        );
        let clamps = input.clamps.map(Option::unwrap);
        let bound = sampler::short_turn::reverse_bound(
            &input.points,
            clamps[0],
            limits.curve_to_source_estimate_m,
        )
        .expect("fixed planar turn inside the source strip");
        let trials = sampler::short_turn::arc_trials(&input.points, clamps, limits);
        println!(
            "{id} source_height_m={:.6} reverse_lower_m={:.6} reference_m={:.6}/{:.6} trials={trials:?}",
            bound.source_height_m,
            bound.reverse_lower_m,
            limits.curve_to_source_estimate_m,
            limits.source_to_curve_estimate_m
        );
        assert!(
            bound.reverse_lower_m > lower_floor
                && limits.source_to_curve_estimate_m < reference_ceiling
                && lower_floor > reference_ceiling,
            "{id}: {bound:?}, {limits:?}"
        );
        assert!(trials.emitted > 0, "{id}: {trials:?}");
        assert_eq!(trials.joint, 0, "{id}: {trials:?}");
    }
    assert!(
        targets.is_empty(),
        "missing fixed source edges: {targets:?}"
    );
}

/// 这三处路口内车道与外部车道的接缝，原先两侧方向相差 2.4° 至 2.7°，被编译器拒绝。
/// 路口内车道的端向取所接外部车道的端弦方向后，发射的程序直接通过编译。
#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn pinned_internal_seams_compile_with_their_emitted_programs() {
    let observation = pinned_observation();
    let mut traffic = observation.traffic.unwrap();
    let fixtures = small_observation().traffic.unwrap().vehicle_profiles;
    assert_eq!(traffic.vehicle_profiles.len(), 6);
    for p in &mut traffic.vehicle_profiles {
        assert!(p.geometry.is_none());
        p.geometry = fixtures.iter().find(|v| v.id == p.id).unwrap().geometry;
    }
    let mut programs = BTreeMap::new();
    for (id, emission) in observation.edges {
        if let observe::EdgeEmission::Emitted(program) = emission {
            programs.insert(id, program);
        }
    }
    // 每行：路口内车道、所接外部车道、外部车道是否在下游。
    let lengths_mm = [
        ("sumo::-19726_1_0", "sumo:--32668#0_0", false),
        ("sumo::-25490_3_0", "sumo:-32668#0_0", false),
        ("sumo::-8018_0_1", "sumo:-32770#1_1", true),
    ]
    .map(|(inner, external, downstream)| {
        let pair = if downstream {
            [inner, external]
        } else {
            [external, inner]
        };
        let target = traffic
            .maneuver_paths
            .iter()
            .find(|p| path_edges(p).windows(2).any(|w| w == pair))
            .unwrap();
        let compiled = compile_path(&traffic, target, &programs);
        assert_eq!(compiled["status"], "accepted", "{inner}: {compiled}");
        let lane = compiled["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["edge"] == inner)
            .unwrap();
        lane["length_mm"].as_u64().unwrap()
    });
    // 三条路口内车道的编制长度。
    assert_eq!(lengths_mm, [5_403, 5_207, 9_997]);
}
