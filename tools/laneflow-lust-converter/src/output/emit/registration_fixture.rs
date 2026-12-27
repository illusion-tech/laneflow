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
    with_gate_rules(observation, |key, gate, group| {
        Ok(re::PolicyGateRuleInput::try_new(
            key,
            gate,
            None,
            if group.is_some() {
                GateInterpretation::ProtectedGroup
            } else {
                GateInterpretation::Uncontrolled
            },
            GateProhibition::None,
            vec![],
        )?)
    })
}

/// 按来源相位状态给每道受控门写规则：全为 `G` 时整组保护，全为 `g` 时整组许可，
/// 两者兼有时按相位解释，保护与许可相位分别取 `G` 与 `g` 所在相位。
pub(crate) fn with_source_signal_policy(
    observation: &EmissionObservation,
) -> Result<(Vec<u8>, RightOfWayPolicySetId)> {
    let signals = &observation
        .traffic
        .as_ref()
        .expect("captured LuST network")
        .signals;
    with_gate_rules(observation, |key, gate, group| {
        let Some(group) = group else {
            return Ok(re::PolicyGateRuleInput::try_new(
                key,
                gate,
                None,
                GateInterpretation::Uncontrolled,
                GateProhibition::None,
                vec![],
            )?);
        };
        let controller = signals
            .controllers
            .iter()
            .find(|controller| controller.group_ids.iter().any(|id| id == group))
            .expect("every signal group has a controller");
        let controller_key = id_key(&controller.id);
        let mut sets = [Vec::new(), Vec::new()];
        for phase in &controller.phases {
            let state = phase
                .states
                .iter()
                .find(|state| state.group_id == group)
                .expect("controller phase declares every group");
            let set = match state.source_state {
                'G' => &mut sets[0],
                'g' => &mut sets[1],
                _ => continue,
            };
            let phase_key = token(bare(&phase.id))
                .strip_prefix(with_prefix(&controller_key).as_str())
                .expect("phase prefix checked by the converter")
                .to_owned();
            set.push(re::SignalPhaseReference::imported(
                LUST_NAMESPACE,
                vec![controller_key.clone()],
                phase_key,
            )?);
        }
        let [protected, permissive] = sets;
        let whole = |interpretation| {
            re::PolicyGateRuleInput::try_new(
                key.clone(),
                gate.clone(),
                None,
                interpretation,
                GateProhibition::None,
                vec![],
            )
        };
        Ok(match (protected.is_empty(), permissive.is_empty()) {
            (false, true) => whole(GateInterpretation::ProtectedGroup)?,
            (true, false) => whole(GateInterpretation::PermissiveGroup)?,
            _ => re::PolicyGateRuleInput::try_new_phased(
                key,
                gate,
                None,
                GateProhibition::None,
                protected,
                permissive,
                vec![],
            )?,
        })
    })
}

fn with_gate_rules(
    observation: &EmissionObservation,
    mut rule: impl FnMut(
        String,
        re::ManeuverGateReference,
        Option<&str>,
    ) -> Result<re::PolicyGateRuleInput>,
) -> Result<(Vec<u8>, RightOfWayPolicySetId)> {
    const NAMESPACE: &str = "lust-test-host";
    const DOCUMENT: &str = "test-signal-policy";
    let traffic = observation.traffic.as_ref().expect("captured LuST network");
    let paths = path_keys(traffic)?;
    let limits = CompileProfile::single_network_1m_stable_entities();
    let header = re::RoadEditingModuleHeader::try_new(
        network_vehicle_design(traffic)?,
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
        rules.push(rule(
            id_key(&gate.id),
            re::ManeuverGateReference::imported(LUST_NAMESPACE, owners, "gate")?,
            gate.signal_control.group_id(),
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
