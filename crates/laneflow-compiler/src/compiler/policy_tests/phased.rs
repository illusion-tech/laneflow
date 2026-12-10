//! 按相位解释（`PhasedGroup`）的门合规规则：两组相位的准入、覆盖与黄灯沿用，
//! 以及逐相位的受保护一致性。

use super::*;
use SignalAspect::{Green as G, Red as R, Yellow as Y};
use laneflow_static_contract::SignalPhaseKind;

/// 组 a 在 `phase`、`phase-1` 绿灯，`phase-2` 黄灯；组 b 在 `phase`、`phase-3` 绿灯，
/// `phase-4` 黄灯。两组只在 `phase` 同时绿灯。
const BASE: [[SignalAspect; 2]; 5] = [[G, G], [G, R], [Y, R], [R, G], [R, Y]];

type Mutate =
    Box<dyn FnOnce(&mut Vec<PolicyStreamRuleInput<'_>>, &mut Vec<PolicyGateRuleInput<'_>>)>;

fn topology(
    limits: &CompileProfile,
    phases: &[[SignalAspect; 2]],
    order: Option<&[usize]>,
) -> re::OwnedRoadEditingSourceBuffer {
    re::RoadEditingSourceWriter::new(limits)
        .write(
            super::super::portable_fixture_tests::policy_topology_phases(
                limits,
                None,
                Some(phases),
                order,
            )
            .finish()
            .unwrap(),
        )
        .unwrap()
}

fn unit(
    phases: &[[SignalAspect; 2]],
    policy: impl FnOnce(&CompileProfile, &mut CompilationUnitBuilder) -> Result<(), DiagnosticBundle>,
) -> Result<CompilationOutput, DiagnosticBundle> {
    ordered_unit(phases, None, policy)
}

fn ordered_unit(
    phases: &[[SignalAspect; 2]],
    order: Option<&[usize]>,
    policy: impl FnOnce(&CompileProfile, &mut CompilationUnitBuilder) -> Result<(), DiagnosticBundle>,
) -> Result<CompilationOutput, DiagnosticBundle> {
    limited_unit(
        CompileProfile::single_network_10k_stable_entities(),
        phases,
        order,
        policy,
    )
}

fn limited_unit(
    limits: CompileProfile,
    phases: &[[SignalAspect; 2]],
    order: Option<&[usize]>,
    policy: impl FnOnce(&CompileProfile, &mut CompilationUnitBuilder) -> Result<(), DiagnosticBundle>,
) -> Result<CompilationOutput, DiagnosticBundle> {
    let topology = topology(&limits, phases, order);
    let mut unit = CompilationUnitBuilder::new(limits.clone());
    unit.add_road_editing_module(
        re::RoadEditingModuleInput::try_new(
            "portable-full-spatial-conflict.document",
            topology.as_bytes(),
            None,
        )
        .unwrap(),
    )?;
    policy(&limits, &mut unit)?;
    Compiler::new().compile(unit.build()?)
}

fn synthetic(
    phases: &[[SignalAspect; 2]],
    mutate: Mutate,
) -> Result<CompilationOutput, DiagnosticBundle> {
    unit(phases, |limits, unit| {
        unit.add_synthetic_module(synthetic_policy(limits, mutate)?)?;
        Ok(())
    })
}

fn phase_refs(
    keys: &[&'static str],
) -> &'static [OwnerQualifiedReference<'static, SignalPhaseKind>] {
    Box::leak(
        keys.iter()
            .map(|key| reference(key, &["controller"]))
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    )
}

/// 门 a、b 依次取给定的解释与两组相位；`None` 表示不携带该组。
#[allow(clippy::type_complexity)]
fn gates(
    rules: [(
        GateInterpretation,
        Option<&'static [&'static str]>,
        Option<&'static [&'static str]>,
    ); 2],
) -> Mutate {
    Box::new(move |_, gates| {
        for (gate, (interpretation, protected, permissive)) in gates.iter_mut().zip(rules) {
            gate.interpretation = interpretation;
            gate.protected_phases = protected.map(phase_refs);
            gate.permissive_phases = permissive.map(phase_refs);
        }
    })
}

const P: GateInterpretation = GateInterpretation::PhasedGroup;

/// a 在 `phase-1`、b 在 `phase-3` 受保护，二者在 `phase` 许可。
fn disjoint() -> Mutate {
    gates([
        (P, Some(&["phase-1"]), Some(&["phase"])),
        (P, Some(&["phase-3"]), Some(&["phase"])),
    ])
}

/// 共享静态路网读回检查用的合法 LFCA：门 a 在 `phase-1`、门 b 在 `phase-3` 受保护。
pub(crate) fn phased_lfca() -> Box<[u8]> {
    let output = synthetic(&BASE, disjoint()).unwrap();
    emit(&output, PortableDiffBase::Genesis)
        .canonical_artifact()
        .bytes()
        .into()
}

/// 组 a 在 `phase`、`phase-2` 绿灯，其后接 `yellows` 个连续黄灯相位；组 b 在 `phase`、
/// `phase-1` 绿灯，黄灯相位中为红灯。
fn yellow_chain(yellows: usize) -> Vec<[SignalAspect; 2]> {
    let mut phases = vec![[G, G], [R, G], [G, R]];
    phases.resize(3 + yellows, [Y, R]);
    phases
}

/// a 在 `phase-2`、b 在 `phase-1` 受保护，二者在 `phase` 许可。
fn yellow_chain_rules() -> Mutate {
    gates([
        (P, Some(&["phase-2"]), Some(&["phase"])),
        (P, Some(&["phase-1"]), Some(&["phase"])),
    ])
}

fn yellow_chain_output(
    yellows: usize,
    limits: CompileProfile,
) -> Result<CompilationOutput, DiagnosticBundle> {
    let mutate = yellow_chain_rules();
    limited_unit(limits, &yellow_chain(yellows), None, |limits, unit| {
        unit.add_synthetic_module(synthetic_policy(limits, mutate)?)?;
        Ok(())
    })
}

/// 黄灯链程序的合法 LFCA，供共享静态路网核对读回的工作预算。
pub(crate) fn yellow_chain_lfca(yellows: usize) -> Box<[u8]> {
    let output = yellow_chain_output(
        yellows,
        CompileProfile::single_network_10k_stable_entities(),
    )
    .unwrap();
    emit(&output, PortableDiffBase::Genesis)
        .canonical_artifact()
        .bytes()
        .into()
}

#[test]
fn phase_validation_work_is_linear_in_yellow_runs_and_fully_charged() {
    let work = |yellows| {
        yellow_chain_output(
            yellows,
            CompileProfile::single_network_10k_stable_entities(),
        )
        .unwrap()
        .metrics()
        .policy_validation_work_units()
    };
    let [w8, w16, w32] = [8, 16, 32].map(work);
    // 黄灯前驱由线性扫描导出，每次灯态访问都计费：工作量随黄灯数等差增长。
    assert!(w16 > w8);
    assert_eq!(w32 - w16, 2 * (w16 - w8));
    // 预算收紧一单位即拒绝，恰好等于实际工作量时接受。
    let limited = |units: u64| {
        CompileProfile::single_network_10k_stable_entities()
            .with_test_policy_work_limit(u32::try_from(units).unwrap())
    };
    let Err(error) = yellow_chain_output(32, limited(w32 - 1)) else {
        panic!("预算收紧后必须拒绝");
    };
    assert!(matches!(
        error.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::PolicyValidationWorkUnits,
            ..
        }
    ));
    yellow_chain_output(32, limited(w32)).unwrap();
}

#[test]
fn phased_gates_are_protected_only_in_their_protected_phases() {
    let accepted = synthetic(&BASE, disjoint()).unwrap();
    let candidate = emit(&accepted, PortableDiffBase::Genesis);
    laneflow_format::check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    // 整组保护在两组同时绿灯的 `phase` 冲突；按相位解释只在受保护相位计为保护。
    violation(
        synthetic(
            &BASE,
            gates([(GateInterpretation::ProtectedGroup, None, None); 2]),
        ),
        PolicyViolation::ProtectedConflict,
    );
    violation(
        synthetic(
            &BASE,
            gates([
                (P, Some(&["phase"]), Some(&["phase-1"])),
                (P, Some(&["phase"]), Some(&["phase-3"])),
            ]),
        ),
        PolicyViolation::ProtectedConflict,
    );
    // 整组保护的门在其组全部绿灯相位受保护，与按相位受保护的门在 `phase` 相遇。
    violation(
        synthetic(
            &BASE,
            gates([
                (GateInterpretation::ProtectedGroup, None, None),
                (P, Some(&["phase"]), Some(&["phase-3"])),
            ]),
        ),
        PolicyViolation::ProtectedConflict,
    );
    synthetic(
        &BASE,
        gates([
            (GateInterpretation::ProtectedGroup, None, None),
            (P, Some(&["phase-3"]), Some(&["phase"])),
        ]),
    )
    .unwrap();
}

#[test]
fn phase_sets_follow_the_interpretation_and_hold_unique_references() {
    for rules in [
        [
            (P, None, Some(&["phase"][..])),
            (P, Some(&["phase-3"][..]), Some(&["phase"][..])),
        ],
        [
            (P, Some(&["phase-1"][..]), None),
            (P, Some(&["phase-3"][..]), Some(&["phase"][..])),
        ],
        [
            (P, Some(&[][..]), Some(&["phase"][..])),
            (P, Some(&["phase-3"][..]), Some(&["phase"][..])),
        ],
        [
            (
                GateInterpretation::PermissiveGroup,
                Some(&["phase"][..]),
                None,
            ),
            (GateInterpretation::PermissiveGroup, None, None),
        ],
        [
            (
                GateInterpretation::PermissiveGroup,
                None,
                Some(&["phase"][..]),
            ),
            (GateInterpretation::PermissiveGroup, None, None),
        ],
    ] {
        violation(synthetic(&BASE, gates(rules)), PolicyViolation::PhaseSets);
    }
    violation(
        synthetic(
            &BASE,
            gates([
                (P, Some(&["phase-1", "phase-1"]), Some(&["phase"])),
                (P, Some(&["phase-3"]), Some(&["phase"])),
            ]),
        ),
        PolicyViolation::DuplicateReference,
    );
}

#[test]
fn phase_sets_partition_exactly_the_green_phases_of_the_group() {
    let b = (P, Some(&["phase-3"][..]), Some(&["phase"][..]));
    for a in [
        // 两组相交。
        (P, Some(&["phase-1"][..]), Some(&["phase", "phase-1"][..])),
        // 组 a 在 `phase-3` 为红灯。
        (P, Some(&["phase-1"][..]), Some(&["phase", "phase-3"][..])),
        // 组 a 在 `phase-2` 为黄灯；黄灯沿用前一绿灯，不得直接引用。
        (P, Some(&["phase-1", "phase-2"][..]), Some(&["phase"][..])),
        // 并集缺少 `phase`。
        (P, Some(&["phase-1"][..]), Some(&["phase-1"][..])),
    ] {
        violation(
            synthetic(&BASE, gates([a, b])),
            PolicyViolation::PhaseCoverage,
        );
    }
    // 组 a 在 `phase`、`phase-1`、`phase-2` 三个相位绿灯。
    let three = [[G, G], [G, R], [G, R], [R, G]];
    let b = (P, Some(&["phase-3"][..]), Some(&["phase"][..]));
    violation(
        synthetic(
            &three,
            gates([(P, Some(&["phase-1"]), Some(&["phase"])), b]),
        ),
        PolicyViolation::PhaseCoverage,
    );
    synthetic(
        &three,
        gates([(P, Some(&["phase-1", "phase-2"]), Some(&["phase"])), b]),
    )
    .unwrap();
}

#[test]
fn yellow_after_red_has_no_protection_to_inherit() {
    // 组 a 的 `phase-3` 黄灯向前先遇到 `phase-2` 红灯。
    let program = [[G, G], [G, R], [R, G], [Y, R]];
    violation(
        synthetic(
            &program,
            gates([
                (P, Some(&["phase-1"]), Some(&["phase"])),
                (P, Some(&["phase-2"]), Some(&["phase"])),
            ]),
        ),
        PolicyViolation::YellowPredecessor,
    );
    // 只有按相位解释需要沿用等级；整组许可不受该相位程序限制。
    synthetic(
        &program,
        gates([(GateInterpretation::PermissiveGroup, None, None); 2]),
    )
    .unwrap();
    // 连续黄灯一并跳过，追溯到 `phase-1` 的绿灯。
    synthetic(
        &[[G, G], [G, R], [Y, R], [Y, R], [R, G]],
        gates([
            (P, Some(&["phase-1"]), Some(&["phase"])),
            (P, Some(&["phase-4"]), Some(&["phase"])),
        ]),
    )
    .unwrap();
}

#[test]
fn road_editing_phased_rules_match_synthetic_semantics() {
    let gate = |suffix: &str| {
        re::ManeuverGateReference::imported(
            TOPOLOGY,
            vec![
                JUNCTION.into(),
                format!("conflict-movement-{suffix}"),
                "path".into(),
            ],
            "admission",
        )
        .unwrap()
    };
    let phases = |keys: &[&str]| {
        keys.iter()
            .map(|key| {
                re::SignalPhaseReference::imported(TOPOLOGY, vec!["controller".into()], *key)
            })
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert!(
        re::PolicyGateRuleInput::try_new(
            "a",
            gate("a"),
            None,
            GateInterpretation::PhasedGroup,
            GateProhibition::None,
            vec!["basis".into()],
        )
        .is_err(),
        "按相位解释只能经携带两组相位的构造进入"
    );
    for (protected, permissive) in [(vec![], phases(&["phase"])), (phases(&["phase-1"]), vec![])] {
        assert!(
            re::PolicyGateRuleInput::try_new_phased(
                "a",
                gate("a"),
                None,
                GateProhibition::None,
                protected,
                permissive,
                vec!["basis".into()],
            )
            .is_err()
        );
    }
    let editing = unit(&BASE, |limits, unit| {
        let policy = editing_policy_custom(limits, |_, policy| {
            policy.gates = [("a", "phase-1"), ("b", "phase-3")]
                .into_iter()
                .map(|(suffix, protected)| {
                    re::PolicyGateRuleInput::try_new_phased(
                        suffix,
                        gate(suffix),
                        None,
                        GateProhibition::None,
                        phases(&[protected]),
                        phases(&["phase"]),
                        vec!["basis".into()],
                    )
                    .unwrap()
                })
                .collect();
        });
        unit.add_road_editing_module(
            re::RoadEditingModuleInput::try_new(DOCUMENT, policy.as_bytes(), None).unwrap(),
        )?;
        Ok(())
    })
    .unwrap();
    let synthetic = synthetic(&BASE, disjoint()).unwrap();
    assert_eq!(
        editing.lir().unit().semantic_digest,
        synthetic.lir().unit().semantic_digest
    );
    // LFRE 来源的两组相位落在 LFSM 字段路径 (0,44,6)、(0,44,7)，发射后受检读回。
    let candidate = emit(&editing, PortableDiffBase::Genesis);
    laneflow_format::check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
}

fn emit(
    output: &CompilationOutput,
    base: PortableDiffBase<'_>,
) -> crate::PortablePublicationCandidate {
    emit_portable_candidate(
        output,
        &PortableEmissionProvenance::try_new("phased-gates").unwrap(),
        laneflow_format::FormatLimits::HARD,
        base,
    )
    .unwrap()
}

/// 以 `base` 的 LFCA 为差异基准发射 `target`，返回门合规规则成员变更的操作码。
fn gate_rule_changes(base: &CompilationOutput, target: &CompilationOutput) -> Vec<u8> {
    let base = emit(base, PortableDiffBase::Genesis);
    let checked = laneflow_format::preflight_object_values(
        base.canonical_artifact().bytes(),
        laneflow_static_contract::PortableObjectKind::CanonicalArtifact,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    let candidate = emit(target, PortableDiffBase::Artifact(checked));
    let diff = laneflow_format::preflight_object_values(
        candidate.semantic_diff().bytes(),
        laneflow_static_contract::PortableObjectKind::SemanticDiff,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    let changes = diff.registry_view().section(6).unwrap().table(0).unwrap();
    (0..changes.row_count())
        .map(|row| changes.row(row).unwrap())
        .filter(|row| row.field_by_tag(3).unwrap().value_bytes() == [3])
        .map(|row| row.field_by_tag(1).unwrap().value_bytes()[0])
        .collect()
}

#[test]
fn semantic_diff_modifies_only_the_repartitioned_gate_rule() {
    // 组 a 在 `phase`、`phase-1`、`phase-2` 三个相位绿灯，只调整其划分。
    let three = [[G, G], [G, R], [G, R], [R, G]];
    let b = (P, Some(&["phase-3"][..]), Some(&["phase"][..]));
    let base = synthetic(
        &three,
        gates([(P, Some(&["phase-1"]), Some(&["phase", "phase-2"])), b]),
    )
    .unwrap();
    let target = synthetic(
        &three,
        gates([(P, Some(&["phase-1", "phase-2"]), Some(&["phase"])), b]),
    )
    .unwrap();
    assert_eq!(gate_rule_changes(&base, &target), [2]);
    assert_eq!(gate_rule_changes(&base, &base), []);
}

#[test]
fn reordering_controller_phases_keeps_the_phase_set_projection() {
    let program = [[G, G], [G, R], [R, G]];
    let rules = || {
        gates([
            (P, Some(&["phase-1"]), Some(&["phase"])),
            (P, Some(&["phase-2"]), Some(&["phase"])),
        ])
    };
    let compile = |order: Option<&[usize]>| {
        let mutate = rules();
        ordered_unit(&program, order, |limits, unit| {
            unit.add_synthetic_module(synthetic_policy(limits, mutate)?)?;
            Ok(())
        })
        .unwrap()
    };
    let declared = compile(None);
    let reordered = compile(Some(&[0, 2, 1]));
    assert_ne!(
        declared.lir().unit().semantic_digest,
        reordered.lir().unit().semantic_digest,
        "控制器相位顺序属于信号程序"
    );
    assert_eq!(gate_rule_changes(&declared, &reordered), []);
}
