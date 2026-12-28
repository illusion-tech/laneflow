use super::*;
use crate::{
    convert::{inputs::parse_due_file, topology::convert_static_with_due},
    output::digest::sha256_digest,
    sumo::{parse_sumo_network_xml, parse_tll_static_xml},
};

const LANES: &str = include_str!("../../tests/fixtures/minimal/lane-change.net.xml");
const JUNCTION: &str = include_str!("../../tests/fixtures/minimal/t-junction.net.xml");
const SIGNALS: &str = include_str!("../../tests/fixtures/minimal/t-junction.tll.xml");
const VTYPES: &str = include_str!("../../tests/fixtures/minimal/vtypes.add.xml");
const DUE: &str = r#"<routes>
  <vehicle id="veh_000001" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="A B C"/></vehicle>
  <vehicle id="车辆-1" type="passenger2a" depart="28801" departPos="random" arrivalPos="random"><route edges="A C"/></vehicle>
  <vehicle id="1" type="passenger1" depart="28802" departPos="random" arrivalPos="random"><route edges="A B C"/></vehicle>
</routes>"#;

#[test]
fn middle_failure_preserves_ranks_registers_later_handoffs_and_keeps_delivery_atomic() {
    let network = parse_sumo_network_xml(LANES).unwrap();
    let profiles = VehicleProfiles::explicit_xml(VTYPES).unwrap();
    let vehicles = parse_due_file(DUE, 1).unwrap();
    let population = select_population(&vehicles, false).unwrap();
    let options = TopologyConvertOptions::default();
    let convert = |vehicles: &[_]| {
        convert_static_with_due(
            &network,
            &[],
            &profiles,
            vehicles,
            &options,
            ReportSource::unverified_unknown(),
        )
    };
    let first_error = convert(&vehicles).unwrap_err();
    assert_eq!(
        first_error.check_fault(),
        Some((crate::CheckFault::RouteConnectionMissing, vec!["车辆-1"])),
        "{first_error}"
    );

    let report = audit_population(
        &network,
        &[],
        &profiles,
        &population,
        &options,
        ReportSource::unverified_unknown(),
        RouteAuditHost::default(),
    )
    .unwrap();
    assert_eq!(
        (report.selected, report.expanded, report.registered),
        (3, 2, 2)
    );
    assert!(!report.all_registered());
    let json = serde_json::to_value(report).unwrap();
    let rows = json["rows"].as_array().unwrap();
    for (rank, (id, source_ordinal)) in [("1", 2), ("车辆-1", 1), ("veh_000001", 0)]
        .into_iter()
        .enumerate()
    {
        let row = &rows[rank];
        assert_eq!(row["population_rank"], rank);
        assert_eq!(row["vehicle_id"], id);
        assert_eq!(row["source_file_ordinal"], 1);
        assert_eq!(row["source_vehicle_ordinal"], source_ordinal);
    }
    for rank in [0, 2] {
        assert_eq!(rows[rank]["expansion"]["status"], "expanded");
        assert_eq!(rows[rank]["registration"]["status"], "registered");
    }
    assert_eq!(rows[1]["expansion"]["status"], "failed");
    assert_eq!(rows[1]["expansion"]["reason"], first_error.to_string());
    assert_eq!(rows[1]["registration"]["status"], "not_attempted");

    // 修复道路续行不改变任一来源到达位置；正式交付须绑定完全相同的 LFCA。
    let valid = parse_due_file(&DUE.replace("A C", "A B C"), 1).unwrap();
    let delivered = convert(&valid).unwrap();
    assert_eq!(
        json["network_lfca_sha256"],
        sha256_digest(&delivered.topology.network_lfca)
    );
    let catalog: toml::Table = toml::from_slice(delivered.routes_toml.as_ref().unwrap()).unwrap();
    assert!(
        catalog["routes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["handoffs"].as_array().unwrap().len() == 1)
    );
    let all = audit_population(
        &network,
        &[],
        &profiles,
        &select_population(&valid, false).unwrap(),
        &options,
        ReportSource::unverified_unknown(),
        RouteAuditHost::default(),
    )
    .unwrap();
    assert!(all.all_registered());
    assert_eq!(all.registered, 3);
}

#[test]
fn signal_policy_controls_registration_while_static_expansion_remains_available() {
    use crate::output::emit::{observe, registration_fixture};
    let network = parse_sumo_network_xml(JUNCTION).unwrap();
    let signals = parse_tll_static_xml(SIGNALS).unwrap();
    let profiles = VehicleProfiles::explicit_xml(VTYPES).unwrap();
    let xml = DUE
        .replace("A B C", "west east")
        .replace("A C", "east west");
    let vehicles = parse_due_file(&xml, 0).unwrap();
    let population = select_population(&vehicles, false).unwrap();
    let arrivals = Arrivals::from_population(&network, &population).unwrap();
    let (topology, observed) = observe::capture_source(|| {
        convert_network_packages(
            &network,
            &signals,
            profiles.rows(),
            &TopologyConvertOptions::default(),
            ReportSource::unverified_unknown(),
            &arrivals,
        )
    });
    let (topology, _, cuts) = topology.unwrap();
    let audit = |bytes: &[u8], policy| {
        audit_revision(
            &network,
            &population,
            &arrivals,
            &cuts,
            &checked_revision(bytes).unwrap(),
            &crate::convert::routes::compiled::checked_profiles(
                &checked_revision(bytes).unwrap(),
                &topology.profiles_lfps,
            )
            .unwrap(),
            RouteAuditHost {
                policy,
                fixed_delta_time_ms: 8,
            },
        )
        .unwrap()
    };
    let report = audit(&topology.network_lfca, None);
    assert_eq!(
        (report.selected, report.expanded, report.registered),
        (3, 2, 0)
    );
    assert!(!report.all_registered());
    // 路网需要路权策略而没有给出：审计照常展开路线，报告写明世界装不上的原因。
    let config = WorldConfigInput {
        vehicle_capacity: 0,
        route_capacity: 1,
        route_edge_occurrence_capacity: 1,
        route_conflict_occurrence_capacity: 0,
        fixed_delta_time_ms: 8,
    };
    let refused = world::install(
        &checked_revision(&topology.network_lfca).unwrap(),
        crate::output::emit::test_profiles(&topology.profiles_lfps),
        WorldPolicySelection::NotRequired,
        config,
    )
    .err()
    .expect("a signalized network requires a policy");
    assert_eq!(
        refused.check_fault().map(|(fault, _)| fault),
        Some(crate::CheckFault::AuditPolicyMissing)
    );
    assert_eq!(report.world_install_error, Some(refused.to_string()));
    assert!(
        report
            .rows
            .iter()
            .all(|r| matches!(r.registration, Registration::NotAttempted))
    );
    let (bytes, policy) = registration_fixture::with_signal_policy(&observed).unwrap();
    let bound = audit(&bytes, Some(policy));
    assert_eq!(bound.network_lfca_sha256, sha256_digest(&bytes));
    assert_eq!(
        (bound.selected, bound.expanded, bound.registered),
        (3, 2, 2)
    );
    assert!(bound.world_install_error.is_none());

    // 向同一受控世界实际提交一条只到停止线的路线，然后登记合法末边。
    let revision = checked_revision(&bytes).unwrap();
    let mut world = world::install(
        &revision,
        crate::output::emit::test_profiles(&topology.profiles_lfps),
        WorldPolicySelection::Pinned(PolicyPin { policy }),
        WorldConfigInput {
            vehicle_capacity: 0,
            route_capacity: 1,
            route_edge_occurrence_capacity: 1,
            route_conflict_occurrence_capacity: 0,
            fixed_delta_time_ms: 8,
        },
    )
    .unwrap();
    let mut check = |id| {
        let edge = crate::convert::routes::compiled::edge_ordinal(&revision, id).unwrap();
        register(Some(&mut world), Ok(RouteRegisterInput::new(vec![edge]))).unwrap()
    };
    assert!(
        matches!(check("sumo:west_0"), Registration::Rejected { reason } if reason == format!("{:?}", laneflow_runtime::RouteError::ManeuverMismatch))
    );
    assert!(matches!(check("sumo:east_0"), Registration::Registered));
}
