use super::{
    DUE, NET, StaticConversionArtifacts, build_manifest_toml, checked_revision,
    convert_with_signals, install_world, read_route_catalog,
};
use crate::{
    convert::routes::compiled::edge_ordinal,
    output::emit::{observe, registration_fixture},
};
use laneflow_runtime::{PolicyPin, RouteError, RouteRegisterInput, WorldPolicySelection};

const JUNCTION: &str = include_str!("../../../tests/fixtures/minimal/t-junction.net.xml");
const SIGNALS: &str = include_str!("../../../tests/fixtures/minimal/t-junction.tll.xml");

mod arrival;
mod phased;

fn assert_registration(
    data: &StaticConversionArtifacts,
    source: &observe::EmissionObservation,
    controlled_lane: &str,
) {
    // 信号门的世界安装要求宿主钉定策略。用同一份道路来源与夹具策略联合编译并重配清单，
    // 路线目录保持转换器交付的原始字节，在安装的修订上重新解析所有序号和窗口。
    let (lfca, policy) = registration_fixture::with_signal_policy(source).unwrap();
    let mut host = data.clone();
    host.topology.network_lfca = lfca;
    let manifest = build_manifest_toml(&host, false).unwrap();
    let revision = checked_revision(&host.topology.network_lfca).unwrap();
    // T 路口的信号相位持续 31 s 和 4 s，两者都是 8 ms 的整数倍。
    let mut world = install_world(
        &revision,
        crate::output::emit::test_profiles(&host.topology.profiles_lfps),
        WorldPolicySelection::Pinned(PolicyPin { policy }),
        8,
    );
    let stop = edge_ordinal(&revision, controlled_lane).unwrap();
    assert_eq!(
        world.register_route(RouteRegisterInput::new(vec![stop])),
        Err(RouteError::ManeuverMismatch)
    );
    let mut routes = read_route_catalog(
        &revision,
        &host.topology.profiles_lfps,
        &manifest,
        host.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    world
        .register_route(routes.remove("sumo:route-0").unwrap())
        .unwrap();
}

#[test]
fn selected_arrivals_require_the_fixed_source_rule() {
    let valid = DUE
        .replace("commuter", "end-at-west")
        .replace("A B C", "west");
    for invalid in [
        "",
        "arrivalPos=\"max\"",
        "arrivalPos=\"random\" arrivalLane=\"0\"",
    ] {
        let due = valid.replace("arrivalPos=\"random\"", invalid);
        let mixed = DUE
            .replace("A B C", "west east")
            .replace("</routes>", due.strip_prefix("<routes>").unwrap());
        let error = convert_with_signals(JUNCTION, SIGNALS, &mixed).unwrap_err();
        assert_eq!(
            error.model_fault(),
            Some((crate::ModelFault::VehicleArrival, vec!["end-at-west"])),
            "{error}"
        );
    }
}

#[test]
fn catalog_accepts_the_complete_maneuver_and_rejects_its_stop_line_as_a_destination() {
    let (data, source) = observe::capture_source(|| {
        convert_with_signals(JUNCTION, SIGNALS, &DUE.replace("A B C", "west east"))
    });
    let mut data = data.unwrap();
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let manifest = build_manifest_toml(&data, false).unwrap();
    let routes = data.routes_toml.as_ref().unwrap();
    let good =
        read_route_catalog(&revision, &data.topology.profiles_lfps, &manifest, routes).unwrap();
    let full = &good["sumo:route-0"];
    let edges = [
        "sumo:west_0",
        "sumo::J_0_0",
        "sumo:arrival.656173745f30.15050",
    ]
    .map(|id| edge_ordinal(&revision, id).unwrap());
    assert_eq!(full.edges(), edges);
    assert!(full.handoffs().is_empty());
    assert_registration(&data, &source, "sumo:west_0");

    // 重配摘要和长度，确保拒绝来自路线本身。
    let mut doc: toml::Table = toml::from_slice(routes).unwrap();
    doc["routes"][0]["edge_ids"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    doc["records"][0]["road_edge_ids"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    data.routes_toml = Some(toml::to_string(&doc).unwrap().into_bytes());
    let paired = build_manifest_toml(&data, false).unwrap();
    let error = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &paired,
        data.routes_toml.as_ref().unwrap(),
    )
    .unwrap_err();
    assert_eq!(
        error.check_fault(),
        Some((
            crate::CheckFault::RouteTerminalInvalid,
            vec!["commuter", "sumo:route-0"]
        )),
        "{error}"
    );
}

#[test]
fn last_road_can_end_before_its_own_signal_without_crossing() {
    // A 只能进入 B_0。把 B 通往 C 的直行机动接到 B_0，并在该车道末端设置信号。
    let light = r#"<tlLogic id="J2" type="static" programID="1" offset="0"><phase duration="30" state="G"/><phase duration="30" state="r"/></tlLogic>"#;
    let signals = format!("<additional>{light}</additional>");
    let net = NET
        .replace(
            "6936.88,5730.72 6976.88,5730.72",
            "6936.88,5727.52 6976.88,5727.52",
        )
        .replace(
            "6931.88,5730.72 6936.88,5730.72",
            "6931.88,5727.52 6936.88,5727.52",
        )
        .replace(
            r#"id="J2" type="priority""#,
            r#"id="J2" type="traffic_light""#,
        )
        .replace(
            r#"fromLane="1" toLane="0" via=":J2_0_0""#,
            r#"fromLane="0" toLane="0" via=":J2_0_0" tl="J2" linkIndex="0""#,
        )
        .replace("</net>", &format!("{light}</net>"));
    for (roads, expected) in [
        (
            "A B",
            &["sumo:A_0", "sumo::J1_0_0", "sumo:arrival.425f30.17878"][..],
        ),
        ("B", &["sumo:arrival.425f30.17878"][..]),
    ] {
        let (data, source) = observe::capture_source(|| {
            convert_with_signals(&net, &signals, &DUE.replace("A B C", roads))
        });
        let data = data.unwrap();
        let revision = checked_revision(&data.topology.network_lfca).unwrap();
        let manifest = build_manifest_toml(&data, false).unwrap();
        let routes = read_route_catalog(
            &revision,
            &data.topology.profiles_lfps,
            &manifest,
            data.routes_toml.as_ref().unwrap(),
        )
        .unwrap();
        let input = &routes["sumo:route-0"];
        let edges: Vec<_> = expected
            .iter()
            .map(|id| edge_ordinal(&revision, id).unwrap())
            .collect();
        assert_eq!(input.edges(), edges);
        assert!(input.handoffs().is_empty());
        assert_registration(&data, &source, "sumo:B_0");
    }
    let blocked = net.replace(r#"id="B_0" index"#, r#"id="B_0" changeLeft="bus" index"#);
    assert!(convert_with_signals(&blocked, &signals, &DUE.replace("A B C", "A B")).is_ok());
}
