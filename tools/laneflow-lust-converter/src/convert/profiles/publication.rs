use super::*;
use crate::{
    convert::{
        routes::compiled::checked_revision,
        topology::{TopologyConvertOptions, convert_static_from_inputs},
    },
    output::{
        emit::LUST_NAMESPACE, geom::ReportSource, pipeline::build_manifest_toml,
        report::build_static_report,
    },
    sumo::parse_sumo_network_xml,
};
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_static_contract::{EntityKind, VehicleProfileId};
use laneflow_static_network::SharedNetworkRevision;

const NET: &str = include_str!("../../../tests/fixtures/minimal/t-junction.net.xml");
const SIGNAL: &str = include_str!("../../../tests/fixtures/minimal/t-junction.tll.xml");
const FIXTURE: &str = include_str!("../../../tests/fixtures/minimal/vtypes.add.xml");
const EXPECTED_DERIVATION: &str = "lust-v2-passenger-geometry-v1";

fn check_geometry(revision: &SharedNetworkRevision, lfps: &[u8]) {
    let resolved = crate::convert::routes::compiled::checked_profiles(revision, lfps).unwrap();
    // 独立对照 G1 表的毫米值。角限取不超过输入的最大 f32。
    for (id, length, axles, body, heights, limits) in [
        (
            "passenger1",
            5_000,
            [2_892, 1_580],
            [1_141, 2_090],
            [320, -220, 1_170],
            [0.538, 0.40],
        ),
        (
            "passenger2a",
            4_500,
            [2_733, 1_531],
            [898, 1_988],
            [320, -220, 1_160],
            [0.548, 0.40],
        ),
        (
            "passenger2b",
            4_500,
            [2_733, 1_531],
            [898, 1_988],
            [320, -220, 1_160],
            [0.548, 0.40],
        ),
        (
            "passenger3",
            6_000,
            [3_477, 1_580],
            [1_360, 2_090],
            [320, -220, 1_170],
            [0.538, 0.40],
        ),
        (
            "passenger4",
            5_500,
            [3_282, 1_743],
            [1_200, 2_474],
            [360, -260, 2_180],
            [0.536, 0.30],
        ),
        (
            "passenger5",
            7_000,
            [3_916, 1_743],
            [2_015, 2_474],
            [360, -260, 2_420],
            [0.537, 0.30],
        ),
    ] {
        let stable =
            derive_canonical_stable_id_v1(EntityKind::VehicleProfile, LUST_NAMESPACE, id).unwrap();
        let ordinal = resolved
            .profile_set()
            .ordinal(VehicleProfileId::from_untyped(stable))
            .unwrap();
        let profile = resolved.get(ordinal).unwrap();
        let g = profile.geometry();
        assert_eq!(profile.length_mm(), length, "{id}");
        assert_eq!([g.wheelbase_mm, g.track_width_mm], axles, "{id}");
        assert_eq!([g.rear_overhang_mm, g.width_mm], body, "{id}");
        assert_eq!(
            [g.reference_height_mm, g.bottom_height_mm, g.top_height_mm],
            heights,
            "{id}"
        );
        for (actual, expected) in [g.max_steering_angle_rad, g.max_steering_rate_rad_s]
            .into_iter()
            .zip(limits)
        {
            assert!(
                f64::from(actual) <= expected && expected < f64::from(actual.next_up()),
                "{id}"
            );
        }
    }
}

fn check_delivery(
    profiles: &VehicleProfiles,
    delivery: Delivery,
    expected_derivation: Option<&str>,
) {
    let diagnostic = delivery == Delivery::Diagnostic;
    let due: String = LUST_PASSENGER_VTYPE_IDS.iter().map(|id| {
        format!(r#"<vehicle id="trip-{id}" type="{id}" depart="28800" departPos="random" arrivalPos="random">
                      <route edges="west east"/>
                   </vehicle>"#)
    }).collect();
    let due = format!("<routes>{due}</routes>");
    let artifacts = convert_static_from_inputs(
        NET,
        SIGNAL,
        profiles,
        [&due, "<routes/>", "<routes/>"],
        &TopologyConvertOptions {
            emit_infeasibility_report: diagnostic,
            ..Default::default()
        },
        ReportSource::unverified_unknown(),
    )
    .unwrap();
    let manifest = build_manifest_toml(&artifacts, diagnostic).unwrap();
    let report = build_static_report(
        &artifacts,
        &parse_sumo_network_xml(NET).unwrap(),
        &manifest,
        0,
        false,
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
    assert_eq!(report["formatVersion"], "0.3");
    let marker = report["normalization"].get("vehicleGeometryDerivationId");
    assert_eq!(
        marker.map(|value| value.as_str().unwrap()),
        expected_derivation
    );
    if diagnostic {
        assert!(report["digests"].get("profilesLfps").is_none());
        assert!(
            artifacts.routes_toml.is_none()
                && artifacts.topology.network_lfca.is_empty()
                && artifacts.topology.profiles_lfps.is_empty()
        );
        return;
    }
    let revision = checked_revision(&artifacts.topology.network_lfca).unwrap();
    let bytes = artifacts.routes_toml.as_deref().unwrap();
    let catalog = crate::read_route_catalog(
        &revision,
        &artifacts.topology.profiles_lfps,
        &manifest,
        bytes,
    )
    .unwrap();
    let table: toml::Table = toml::from_slice(bytes).unwrap();
    let profiles = crate::output::emit::test_profiles(&artifacts.topology.profiles_lfps);
    assert_eq!(
        table["profile_set_id"].as_str().unwrap(),
        format!("{:x}", profiles.id().as_digest())
    );
    let records = table["records"].as_array().unwrap();
    assert_eq!(records.len(), 6);
    for row in records {
        let id = row["vehicle_id"]
            .as_str()
            .unwrap()
            .strip_prefix("trip-")
            .unwrap();
        assert_eq!(
            row["vehicle_profile_id"].as_str().unwrap(),
            format!("sumo:{id}")
        );
        let route = &catalog[row["route_id"].as_str().unwrap()];
        assert!(route.edges().len() >= 3);
    }
    if expected_derivation.is_some() {
        check_geometry(&revision, &artifacts.topology.profiles_lfps);
    }
}

#[test]
fn controlled_publication_distinguishes_engineered_and_explicit_profiles() {
    let explicit = VehicleProfiles::explicit_xml(FIXTURE).unwrap();
    check_delivery(&explicit, Delivery::Executable, None);
    let mut source = select_passenger_vtypes(&parse_vtypes_xml(FIXTURE).unwrap()).unwrap();
    for vtype in &mut source {
        vtype.geometry_parameters.clear();
    }
    check_delivery(
        &VehicleProfiles::engineered_fixture().unwrap(),
        Delivery::Executable,
        Some(EXPECTED_DERIVATION),
    );
    check_delivery(
        &VehicleProfiles::declared(&source).unwrap(),
        Delivery::Diagnostic,
        None,
    );
}

#[test]
#[ignore = "需要固定 LUST_SOURCE_DIR 的六款来源车型"]
fn pinned_passenger_material_round_trips_in_a_controlled_junction() {
    let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").unwrap());
    let verified = crate::verify_source(&root).unwrap();
    let executable = VehicleProfiles::read_verified(&verified, Delivery::Executable).unwrap();
    check_delivery(&executable, Delivery::Executable, Some(EXPECTED_DERIVATION));
    // 常规测试用树内 fixture 派生的车型代替固定来源，两者须逐项相同。
    let fixture = VehicleProfiles::engineered_fixture().unwrap();
    assert_eq!(
        format!("{:?}", executable.rows()),
        format!("{:?}", fixture.rows())
    );
    check_delivery(
        &VehicleProfiles::read_verified(&verified, Delivery::Diagnostic).unwrap(),
        Delivery::Diagnostic,
        None,
    );
    crate::source::recheck_source_revision(verified.source_dir()).unwrap();
}
