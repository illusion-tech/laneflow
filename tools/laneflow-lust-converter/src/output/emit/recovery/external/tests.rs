use super::*;
use crate::convert::profiles::VehicleProfiles;
use crate::convert::routes::compiled::checked_revision;
use crate::convert::topology::{
    StaticConversionArtifacts, TopologyConvertOptions, convert_static_from_inputs,
};
use crate::output::model::{Centerline, SignalControl, StopLine};

const NET: &str = include_str!("../../../../../tests/fixtures/minimal/t-junction.net.xml");
const TLL: &str = include_str!("../../../../../tests/fixtures/minimal/t-junction.tll.xml");

fn compile(net: &str, signals: &str) -> StaticConversionArtifacts {
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    convert_static_from_inputs(
        net,
        signals,
        &profiles,
        ["<routes/>"; 3],
        &TopologyConvertOptions::default(),
        geom::ReportSource::unverified_unknown(),
    )
    .unwrap()
}

fn compile_source(bytes: &[u8]) -> CompilationOutput {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(
        re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, bytes, None).unwrap(),
    )
    .unwrap();
    Compiler::new().compile(unit.build().unwrap()).unwrap()
}

fn emit_with_gates(
    traffic: &TrafficPackage,
    observation: &observe::EmissionObservation,
) -> Result<TopologyArtifacts> {
    let spatial = SpatialPackage {
        format_version: "0.1",
        frame_id: LUST_FRAME_ID.into(),
        edges: observation
            .edges
            .iter()
            .zip(&observation.inputs)
            .map(|((id, _), input)| SpatialEdge {
                traffic_edge_id: id.clone(),
                centerline: Centerline {
                    points: input.points.clone(),
                },
                source_end_before_weld: observation.welded_source_ends.get(id).copied(),
            })
            .collect(),
    };
    let internal = traffic
        .maneuver_paths
        .iter()
        .flat_map(|p| p.internal_edge_ids.iter().cloned())
        .collect();
    compile_network_lfca(traffic, &spatial, &internal)
}

#[test]
fn valid_lfca_with_changed_signal_semantics_fails_the_original_source_check() {
    let (original, observation) = observe::capture_source(|| compile(NET, TLL));
    let output = compile_source(&observation.source_module.unwrap());
    let check = |lfca: &[u8]| check_published_bindings(&output, &checked_revision(lfca).unwrap());
    check(&original.topology.network_lfca).unwrap();
    let color = |xml: &str| xml.replace(r#"state="Gr""#, r#"state="rr""#);
    let wrong = compile(&color(NET), &color(TLL));
    assert!(
        check(&wrong.topology.network_lfca)
            .unwrap_err()
            .to_string()
            .contains("phase states")
    );
    let swapped = NET
        .replace(r#"linkIndex="0""#, r#"linkIndex="second""#)
        .replace(r#"linkIndex="1""#, r#"linkIndex="0""#)
        .replace(r#"linkIndex="second""#, r#"linkIndex="1""#);
    let wrong = compile(&swapped, TLL);
    assert!(check(&wrong.topology.network_lfca).is_err());
}

#[test]
fn published_bindings_reject_an_extra_path_when_both_networks_have_no_gates() {
    const ROADS: &str = r#"<net>
        <location netOffset="0,0" convBoundary="0,0,40,20"/>
        <edge id="A" from="W" to="J"><lane id="A_0" index="0" speed="10" length="20" shape="0,0 20,0"/></edge>
        <edge id="B" from="J" to="E"><lane id="B_0" index="0" speed="10" length="20" shape="20,0 40,0"/></edge>
        <junction id="J" type="priority" intLanes=""/>
    </net>"#;
    let (original, observed) = observe::capture_source(|| compile(ROADS, "<additional/>"));
    let output = compile_source(observed.source_module.as_deref().unwrap());
    check_published_bindings(
        &output,
        &checked_revision(&original.topology.network_lfca).unwrap(),
    )
    .unwrap();
    let connected = ROADS.replace(
        "</net>",
        r#"<connection from="A" fromLane="0" to="B" toLane="0"/></net>"#,
    );
    let extra = compile(&connected, "<additional/>");
    assert_eq!(original.topology.counts.maneuver_paths, 0);
    assert_eq!(extra.topology.counts.maneuver_paths, 1);
    assert_eq!(original.topology.counts.maneuver_gates, 0);
    assert_eq!(extra.topology.counts.maneuver_gates, 0);
    let revision = checked_revision(&extra.topology.network_lfca).unwrap();
    assert!(
        check_published_bindings(&output, &revision)
            .unwrap_err()
            .to_string()
            .contains("path count")
    );
}

#[test]
fn each_gate_keeps_its_source_group_or_explicit_none() {
    let (controlled, source) = observe::capture_source(|| compile(NET, TLL));
    let controlled_lir = compile_source(source.source_module.as_deref().unwrap());
    let mut expected = source.traffic.clone().unwrap();
    let keys = path_keys(&expected).unwrap();
    let cuts = LaneCuts::default();
    let [first, second] = &mut expected.signals.maneuver_gates[..] else {
        panic!("two gates");
    };
    assert_ne!(
        first.signal_control.group_id(),
        second.signal_control.group_id()
    );
    std::mem::swap(&mut first.signal_control, &mut second.signal_control);
    assert!(
        check_bindings(&controlled_lir, &expected, &keys, &cuts)
            .unwrap_err()
            .to_string()
            .contains("signal binding")
    );
    let swapped = emit_with_gates(&expected, &source).unwrap();
    let swapped = checked_revision(&swapped.network_lfca).unwrap();
    assert!(
        check_published_bindings(&controlled_lir, &swapped)
            .unwrap_err()
            .to_string()
            .contains("maneuver gate")
    );

    let mixed_net = NET.replace(r#" tl="J" linkIndex="1""#, "");
    let (mixed, source) = observe::capture_source(|| compile(&mixed_net, TLL));
    let mixed_lir = compile_source(source.source_module.as_deref().unwrap());
    let mut expected = source.traffic.clone().unwrap();
    let keys = path_keys(&expected).unwrap();
    let [uncontrolled, controlled_gate] = {
        let gates = &expected.signals.maneuver_gates;
        assert_eq!(gates.len(), 2);
        let i = gates
            .iter()
            .position(|g| g.signal_control.group_id().is_none())
            .unwrap();
        assert!(gates[1 - i].signal_control.group_id().is_some());
        [i, 1 - i]
    };
    check_bindings(&mixed_lir, &expected, &keys, &cuts).unwrap();
    let mixed_revision = checked_revision(&mixed.topology.network_lfca).unwrap();
    check_published_bindings(&mixed_lir, &mixed_revision).unwrap();
    // 两个制品各自通过正式转换。互换任一侧的已发布灯控状态必须失败。
    let controlled_revision = checked_revision(&controlled.topology.network_lfca).unwrap();
    for (lir, revision) in [
        (&controlled_lir, &mixed_revision),
        (&mixed_lir, &controlled_revision),
    ] {
        assert!(
            check_published_bindings(lir, revision)
                .unwrap_err()
                .to_string()
                .contains("maneuver gate")
        );
    }
    let group = expected.signals.maneuver_gates[controlled_gate]
        .signal_control
        .clone();
    expected.signals.maneuver_gates[uncontrolled].signal_control = group.clone();
    assert!(
        check_bindings(&mixed_lir, &expected, &keys, &cuts)
            .unwrap_err()
            .to_string()
            .contains("signal binding")
    );
    expected.signals.maneuver_gates[uncontrolled].signal_control = SignalControl::None;
    expected.signals.maneuver_gates[controlled_gate].signal_control = SignalControl::None;
    assert!(
        check_bindings(&mixed_lir, &expected, &keys, &cuts)
            .unwrap_err()
            .to_string()
            .contains("signal binding")
    );
    expected.signals.maneuver_gates[controlled_gate].signal_control = group;
    expected.signals.maneuver_gates.remove(uncontrolled);
    assert!(
        check_bindings(&mixed_lir, &expected, &keys, &cuts)
            .unwrap_err()
            .to_string()
            .contains("control anchor or path count")
    );
    assert!(
        emit_with_gates(&expected, &source)
            .unwrap_err()
            .to_string()
            .contains("LF-COMP-MISSING-MANEUVER-GATE-COVERAGE")
    );
}

fn add_internal_gate(traffic: &mut TrafficPackage) {
    let path = traffic
        .maneuver_paths
        .iter()
        .find(|path| path.exit_edge_id == "sumo:east_0")
        .expect("through maneuver");
    let stop_line_id = "sumo:stop:inside".to_owned();
    traffic.signals.stop_lines.push(StopLine {
        id: stop_line_id.clone(),
        edge_id: path.internal_edge_ids[0].clone(),
        location: "edgeEnd",
    });
    traffic.signals.maneuver_gates.push(ManeuverGate {
        id: "sumo:gate:inside".to_owned(),
        maneuver_path_id: path.id.clone(),
        transition_index: 1,
        stop_line_id,
        signal_control: SignalControl::None,
    });
}

#[test]
fn distinct_transitions_keep_both_gate_bindings_in_published_lfca() {
    let (_, base) = observe::capture_source(|| compile(NET, TLL));
    let base_lir = compile_source(base.source_module.as_deref().unwrap());
    let mut traffic = base.traffic.clone().unwrap();
    add_internal_gate(&mut traffic);

    let (published, authored) =
        observe::capture_source(|| emit_with_gates(&traffic, &base).unwrap());
    assert_eq!(published.counts.maneuver_gates, 3);
    assert_eq!(published.counts.stop_lines, 2);
    let output = compile_source(authored.source_module.as_deref().unwrap());
    let lir = output.lir();
    let inside = lir
        .maneuver_gates()
        .find(|gate| gate.transition_index() == 1)
        .expect("internal gate");
    let path = lir.maneuver_path(inside.maneuver_path()).unwrap();
    let entry = path
        .maneuver_gates()
        .iter()
        .filter_map(|&ordinal| lir.maneuver_gate(ordinal))
        .find(|gate| gate.transition_index() == 0)
        .expect("entry gate");
    assert_eq!(path.maneuver_gates().len(), 2);
    assert_eq!(
        identity(entry.identity_fields(), FieldTag::GateKey).unwrap(),
        "gate"
    );
    assert_eq!(
        identity(inside.identity_fields(), FieldTag::GateKey).unwrap(),
        "gate-1"
    );
    assert!(
        base_lir
            .lir()
            .maneuver_gates()
            .any(|gate| gate.stable_id() == entry.stable_id())
    );
    assert!(signal_group(entry.signal_control()).unwrap().is_some());
    assert!(signal_group(inside.signal_control()).unwrap().is_none());

    let revision = checked_revision(&published.network_lfca).unwrap();
    check_published_bindings(&output, &revision).unwrap();
    traffic.signals.maneuver_gates.reverse();
    let reordered = emit_with_gates(&traffic, &base).unwrap();
    assert_eq!(published.network_lfca, reordered.network_lfca);

    let internal_gate = traffic
        .signals
        .maneuver_gates
        .iter()
        .position(|gate| gate.transition_index == 1)
        .unwrap();
    let source_path = &traffic.signals.maneuver_gates[internal_gate].maneuver_path_id;
    let group = traffic
        .signals
        .maneuver_gates
        .iter()
        .find(|gate| &gate.maneuver_path_id == source_path && gate.transition_index == 0)
        .unwrap()
        .signal_control
        .clone();
    traffic.signals.maneuver_gates[internal_gate].signal_control = group;
    let keys = path_keys(&traffic).unwrap();
    assert!(
        check_bindings(&output, &traffic, &keys, &LaneCuts::default())
            .unwrap_err()
            .to_string()
            .contains("signal binding")
    );
    let changed = emit_with_gates(&traffic, &base).unwrap();
    let changed = checked_revision(&changed.network_lfca).unwrap();
    assert!(
        check_published_bindings(&output, &changed)
            .unwrap_err()
            .to_string()
            .contains("maneuver gate")
    );
}

#[test]
fn duplicate_gate_on_one_transition_is_rejected() {
    let (_, base) = observe::capture_source(|| compile(NET, TLL));
    let mut traffic = base.traffic.clone().unwrap();
    add_internal_gate(&mut traffic);
    let mut duplicate = traffic.signals.maneuver_gates.last().unwrap().clone();
    duplicate.id = "sumo:gate:duplicate".to_owned();
    traffic.signals.maneuver_gates.push(duplicate);
    let error = emit_with_gates(&traffic, &base).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("more than one gate at transition 1"),
        "{error}"
    );
}
