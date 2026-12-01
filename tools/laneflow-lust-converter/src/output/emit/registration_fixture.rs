//! 给受控路口的登记测试提供显式宿主策略，所有道路、停止线和门仍取自转换器的原始模块。

use super::{observe::EmissionObservation, *};
use laneflow_compiler::{
    GateInterpretation, GateProhibition, RegulationIdentity, derive_canonical_stable_id_v1,
};
use laneflow_static_contract::{EntityKind, RightOfWayPolicySetId};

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
