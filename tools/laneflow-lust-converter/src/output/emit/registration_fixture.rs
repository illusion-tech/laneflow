//! 给受控路口的登记测试提供显式宿主策略，所有道路、停止线和门仍取自转换器的原始模块。

use super::{observe::EmissionObservation, *};
use laneflow_compiler::{
    GateInterpretation, GateProhibition, RegulationIdentity, derive_canonical_stable_id_v1,
};
use laneflow_static_contract::{EntityKind, RightOfWayPolicySetId};

/// 仅缩短真实 LFRE 中 0/1 接缝的支撑区间，保留其宽度、规则及 1/2 接缝。
pub(crate) fn withdraw_gap_support(mut bytes: Vec<u8>) -> Result<Vec<u8>> {
    use laneflow_road_editing_wire::generated::lane_flow::road_editing::v1 as wire;
    let root = wire::size_prefixed_root_as_road_editing_source(&bytes).unwrap();
    let mut stops = root
        .road_sections()
        .iter()
        .flat_map(|s| s.lane_gaps())
        .flat_map(|g| g.support())
        .filter(|s| s.local_key() == "sumo026-paved-0-1");
    let high = stops.next().expect("0/1 support").high();
    assert!(stops.next().is_none());
    let slot = bytes.subslice_range(&high.0).unwrap();
    bytes[slot]
        .copy_from_slice(&wire::BoundaryStation::new(wire::BoundaryStationKind::Fixed, 20.).0);
    let mut unit = CompilationUnitBuilder::new(CompileProfile::single_network_1m_stable_entities());
    unit.add_road_editing_module(
        re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, &bytes, None).unwrap(),
    )?;
    emit_lfca(&Compiler::new().compile(unit.build()?)?)
}

pub(crate) fn with_signal_policy(
    observation: &EmissionObservation,
) -> Result<(Vec<u8>, RightOfWayPolicySetId)> {
    const NAMESPACE: &str = "lust-test-host";
    const DOCUMENT: &str = "test-signal-policy";
    let traffic = observation.traffic.as_ref().expect("captured LuST network");
    let paths = path_keys(traffic)?;
    let limits = CompileProfile::single_network_1m_stable_entities();
    let header = re::RoadEditingModuleHeader::try_new(
        NAMESPACE,
        DOCUMENT,
        vec![LUST_NAMESPACE.into()],
        re::RoadEditingProvenance::direct("LuST route registration test")?,
    )?;
    let mut builder = re::RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        &limits,
    )?;
    let mut rules = Vec::new();
    for gate in &traffic.signals.maneuver_gates {
        let keys = &paths[&gate.maneuver_path_id];
        let owners = vec![
            keys.junction_key.clone(),
            keys.movement_key.clone(),
            keys.path_key.clone(),
        ];
        rules.push(re::PolicyGateRuleInput::try_new(
            id_key(&gate.id),
            re::ManeuverGateReference::imported(LUST_NAMESPACE, owners, "gate")?,
            None,
            GateInterpretation::ProtectedGroup,
            GateProhibition::None,
            vec![],
        )?);
    }
    builder.add_declaration(re::RoadEditingDeclaration::RightOfWayPolicySet(
        re::RightOfWayPolicySetInput::try_new(
            DOCUMENT,
            RegulationIdentity::try_new("engineering", "fixture-v1")?
                .with_source("repository:tools/laneflow-lust-converter/tests/fixtures/minimal")?,
            vec![],
            vec![],
            vec![],
            rules,
        )?,
    ))?;
    let policy = re::RoadEditingSourceWriter::new(&limits).write(builder.finish()?)?;
    let mut unit = CompilationUnitBuilder::new(limits);
    for (name, bytes) in [
        (
            DOCUMENT_KEY,
            observation
                .source_module
                .as_deref()
                .expect("captured network source"),
        ),
        (DOCUMENT, policy.as_bytes()),
    ] {
        unit.add_road_editing_module(
            re::RoadEditingModuleInput::try_new(name, bytes, None).unwrap(),
        )?;
    }
    let output = Compiler::new().compile(unit.build()?)?;
    let id = derive_canonical_stable_id_v1(EntityKind::RightOfWayPolicySet, NAMESPACE, DOCUMENT)
        .unwrap();
    Ok((emit_lfca(&output)?, RightOfWayPolicySetId::from_untyped(id)))
}
