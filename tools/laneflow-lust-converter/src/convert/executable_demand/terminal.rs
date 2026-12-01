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
        WorldPolicySelection::Pinned(PolicyPin { policy }),
        8,
    );
    let stop = edge_ordinal(&revision, controlled_lane).unwrap();
    assert_eq!(
        world.register_route(RouteRegisterInput::new(vec![stop])),
        Err(RouteError::ManeuverMismatch)
    );
    let mut routes =
        read_route_catalog(&revision, &manifest, host.routes_toml.as_ref().unwrap()).unwrap();
    world
        .register_route(routes.remove("sumo:route-0").unwrap())
        .unwrap();
}

#[test]
fn demand_cannot_end_on_the_only_lane_with_a_stop_line() {
    let due = DUE
        .replace("commuter", "end-at-west")
        .replace("A B C", "west");
    let valid = DUE.replace("A B C", "west east");
    let mixed = valid.replace("</routes>", due.strip_prefix("<routes>").unwrap());
    for input in [&due, &mixed] {
        let err = convert_with_signals(JUNCTION, SIGNALS, input)
            .map(drop)
            .expect_err("west_0 is a controlled entrance, so the entire delivery must fail")
            .to_string();
        assert!(
            err.contains("end-at-west") && err.contains("road occurrence 0"),
            "{err}"
        );
        assert!(
            err.contains("\"west\"") && err.contains("stop line"),
            "{err}"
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
    let good = read_route_catalog(&revision, &manifest, routes).unwrap();
    let full = &good["sumo:route-0"];
    let edges = ["sumo:west_0", "sumo::J_0_0", "sumo:east_0"]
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
    let err = read_route_catalog(&revision, &paired, data.routes_toml.as_ref().unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("sumo:route-0") && err.contains("sumo:west_0") && err.contains("stop line"),
        "{err}"
    );
}

#[test]
fn last_road_uses_a_reachable_terminal_lane() {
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
    let due = DUE.replace("A B C", "A B");
    for (roads, expected, handoffs) in [
        (
            "A B",
            &["sumo:A_0", "sumo::J1_0_0", "sumo:B_0", "sumo:B_1"][..],
            &[2][..],
        ),
        ("B", &["sumo:B_1"][..], &[][..]),
    ] {
        let (data, source) = observe::capture_source(|| {
            convert_with_signals(&net, &signals, &DUE.replace("A B C", roads))
        });
        let data = data.unwrap();
        let revision = checked_revision(&data.topology.network_lfca).unwrap();
        let manifest = build_manifest_toml(&data, false).unwrap();
        let routes =
            read_route_catalog(&revision, &manifest, data.routes_toml.as_ref().unwrap()).unwrap();
        let input = &routes["sumo:route-0"];
        let edges: Vec<_> = expected
            .iter()
            .map(|id| edge_ordinal(&revision, id).unwrap())
            .collect();
        assert_eq!(input.edges(), edges);
        assert_eq!(
            input
                .handoffs()
                .iter()
                .map(|w| w.source_index)
                .collect::<Vec<_>>(),
            handoffs
        );
        assert_registration(&data, &source, "sumo:B_0");
    }
    let blocked = net.replace(r#"id="B_0" index"#, r#"id="B_0" changeLeft="bus" index"#);
    let err = convert_with_signals(&blocked, &signals, &due)
        .map(drop)
        .expect_err("B_1 cannot be reached when crossing is forbidden")
        .to_string();
    assert!(
        err.contains("road occurrence 1") && err.contains("stop line"),
        "{err}"
    );
}
