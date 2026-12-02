//! 给受控路口的登记测试提供显式宿主策略，所有道路、停止线和门仍取自转换器的原始模块。

use super::{observe::EmissionObservation, *};
use laneflow_compiler::{
    GateInterpretation, GateProhibition, RegulationIdentity, derive_canonical_stable_id_v1,
};
use laneflow_static_contract::{EntityKind, RightOfWayPolicySetId};

/// 清空真实 LFRE 的支撑向量，保留同一车道、间隔宽度和跨越规则，重新经过发布检查。
pub(crate) fn withdraw_gap_support(mut bytes: Vec<u8>) -> Result<Vec<u8>> {
    use laneflow_road_editing_wire::generated::lane_flow::road_editing::v1 as wire;
    let root = wire::size_prefixed_root_as_road_editing_source(&bytes).unwrap();
    let gaps = root
        .road_sections()
        .iter()
        .flat_map(|s| s.lane_gaps())
        .chain(root.road_corridors().iter().flat_map(|c| c.lane_gaps()));
    let lengths: Vec<_> = gaps
        .filter(|g| !g.support().is_empty())
        .map(|g| {
            // 标准 FlatBuffers 向量在元素字节之前紧邻一个小端 u32 长度。
            let data = bytes.subslice_range(g.support().bytes()).unwrap();
            data.start - 4..data.start
        })
        .collect();
    assert_eq!(lengths.len(), 2);
    for length in lengths {
        bytes[length].copy_from_slice(&0u32.to_le_bytes());
    }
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
