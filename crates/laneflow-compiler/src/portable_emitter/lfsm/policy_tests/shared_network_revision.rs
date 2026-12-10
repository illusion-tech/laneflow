use super::*;
use laneflow_static_network::{
    BuildError, BuildStructure, PolicyBuildViolation as V, SharedNetworkBuildLimits,
    SharedNetworkBuildOptions, SpatialBuildOption, build_shared_network_revision,
};

const VALID: &[u8] =
    include_bytes!("../../../../tests/fixtures/portable/lfca-world-policies/expected.lfca");
const LIMITS: SharedNetworkBuildLimits =
    SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024);

#[test]
fn shared_network_revision_retains_empty_optional_evidence_description() {
    let mut object = own_object(VALID, PortableObjectKind::CanonicalArtifact);
    let row = &mut object.sections[3].tables[1].rows[0];
    let mut fields = row.fields.to_vec();
    fields.push(field(4, OwnedValue::Utf8("".into())));
    row.fields = fields.into();
    build(&artifact(object), SpatialBuildOption::Omit, LIMITS).unwrap();
}
fn artifact(mut object: OwnedObject) -> Box<[u8]> {
    let revision = network_revision(&bytes(&object), FormatLimits::HARD).unwrap();
    set_lfca_network_revision(&mut object, revision).unwrap();
    bytes(&object)
}
fn build(
    bytes: &[u8],
    spatial: SpatialBuildOption,
    limits: SharedNetworkBuildLimits,
) -> Result<Arc<laneflow_static_network::SharedNetworkRevision>, BuildError> {
    let checked =
        laneflow_format::check_canonical_network_input(bytes, FormatLimits::HARD).unwrap();
    build_shared_network_revision(checked, SharedNetworkBuildOptions::new(spatial, limits))
}
fn rejects(mutate: impl FnOnce(&mut OwnedObject), expected: V) {
    rejects_input(VALID, mutate, expected);
}
fn rejects_input(input: &[u8], mutate: impl FnOnce(&mut OwnedObject), expected: V) {
    let mut object = own_object(input, PortableObjectKind::CanonicalArtifact);
    mutate(&mut object);
    let artifact = artifact(object);
    for spatial in [
        SpatialBuildOption::Omit,
        SpatialBuildOption::RetainAvailable,
    ] {
        match build(&artifact, spatial, LIMITS) {
            Err(BuildError::Policy { violation, .. }) => assert_eq!(violation, expected),
            Err(error) => panic!("unexpected closure error: {error:?}"),
            Ok(_) => panic!("shared network revision must independently reject {expected:?}"),
        }
    }
}

#[test]
fn shared_network_revision_rejects_dangling_successor_after_revision_rebinding() {
    build(VALID, SpatialBuildOption::Omit, LIMITS).unwrap();
    let mut object = own_object(VALID, PortableObjectKind::CanonicalArtifact);
    let lanes = &mut object.sections[2].tables[3];
    let lane_count = u32::try_from(lanes.rows.len()).unwrap();
    assert!(lane_count > 0);
    *value(&mut lanes.rows[0], 5) = OwnedValue::OrdinalVectorU32(vec![lane_count].into());
    // 重编码 chunk 摘要并重算 revision，确保损坏到达 builder，而非被完整性检查挡住。
    let mutated = artifact(object);
    for spatial in [
        SpatialBuildOption::Omit,
        SpatialBuildOption::RetainAvailable,
    ] {
        let error = build(&mutated, spatial, LIMITS)
            .err()
            .expect("dangling successor must not produce a shared network revision");
        assert_eq!(
            error,
            BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::LaneSuccessors,
                ordinal: lane_count,
                limit: lane_count,
            }
        );
    }
}

#[test]
fn shared_network_revision_rejects_entity_identity_mismatch_after_revision_rebinding() {
    build(VALID, SpatialBuildOption::Omit, LIMITS).unwrap();
    let mut object = own_object(VALID, PortableObjectKind::CanonicalArtifact);
    let OwnedValue::StableId128(stable_id) = value(&mut object.sections[2].tables[3].rows[0], 2)
    else {
        panic!("lane stable id");
    };
    stable_id[0] ^= 1;
    let mutated = artifact(object);
    for spatial in [
        SpatialBuildOption::Omit,
        SpatialBuildOption::RetainAvailable,
    ] {
        let error = build(&mutated, spatial, LIMITS)
            .err()
            .expect("identity mismatch must not produce a shared network revision");
        assert_eq!(
            error,
            BuildError::StableIdMismatch {
                entity_kind: EntityKind::LaneEdge,
                ordinal: 0,
            }
        );
    }
}

#[test]
fn shared_network_revision_independently_closes_signal_direction_lamp_and_protected_rules() {
    const SIGNAL: &[u8] =
        include_bytes!("../../../../tests/fixtures/portable/lfca-world-policies/signal.lfca");
    rejects(
        |o| {
            *value(&mut o.sections[3].tables[4].rows[0], 5) = OwnedValue::U8(1);
        },
        V::SignalBinding,
    );
    rejects_input(
        SIGNAL,
        |o| {
            for row in &mut o.sections[2].tables[5].rows {
                *value(row, 7) = OwnedValue::U8(0);
            }
        },
        V::RightTurnRequired,
    );
    // 同一实体在另一份策略中的普通圆灯声明仍然有效，不被更早规则覆盖。
    rejects_input(
        SIGNAL,
        |o| {
            *value(&mut o.sections[3].tables[4].rows[0], 5) = OwnedValue::U8(4);
        },
        V::LampTypeConflict,
    );
    rejects_input(
        SIGNAL,
        |o| {
            for row in &mut o.sections[3].tables[4].rows {
                *value(row, 5) = OwnedValue::U8(1);
                *value(row, 6) = OwnedValue::U8(0);
            }
        },
        V::ProtectedConflict,
    );
}

#[test]
fn shared_network_revision_rejects_ambiguous_nearest_rules() {
    rejects(
        |o| {
            let mut rows = o.sections[3].tables[4].rows.to_vec();
            let mut duplicate = rows[0].clone();
            *value(&mut duplicate, 2) = OwnedValue::Utf8("z-shadow".into());
            rows.insert(2, duplicate);
            o.sections[3].tables[4].rows = rows.into();
        },
        V::AmbiguousRule,
    );
}

#[test]
fn shared_network_revision_never_completes_a_policy_from_another_policy() {
    rejects(
        |o| {
            o.sections[3].tables[4].rows = o.sections[3].tables[4].rows[1..].to_vec().into();
        },
        V::MissingRule,
    );
    rejects(
        |o| {
            o.sections[3].tables[3].rows = o.sections[3].tables[3].rows[1..].to_vec().into();
        },
        V::MissingRule,
    );
}

#[test]
fn shared_network_revision_checks_local_references_evidence_and_target_priority() {
    rejects(
        |o| {
            *value(&mut o.sections[3].tables[4].rows[0], 7) =
                OwnedValue::RecordVector(Box::new([]));
        },
        V::Evidence,
    );
    rejects(
        |o| {
            *value(
                o.sections[3].tables[3]
                    .rows
                    .iter_mut()
                    .find(|r| r.fields.iter().any(|f| f.tag == 7))
                    .unwrap(),
                7,
            ) = OwnedValue::Utf8("unknown".into());
        },
        V::Reference,
    );
    rejects(
        |o| {
            let row = o.sections[3].tables[3].rows.iter_mut().find(|r| matches!(&r.fields.iter().find(|f| f.tag == 6).unwrap().value, OwnedValue::OrdinalVectorU32(v) if !v.is_empty())).unwrap();
            *value(row, 5) = OwnedValue::I32(i32::MAX);
        },
        V::YieldPriority,
    );
    rejects(
        |o| {
            let row = o.sections[3].tables[3].rows.iter_mut().find(|r| matches!(&r.fields.iter().find(|f| f.tag == 6).unwrap().value, OwnedValue::OrdinalVectorU32(v) if !v.is_empty())).unwrap();
            let OwnedValue::U32(owner) = *value(row, 3) else {
                panic!()
            };
            *value(row, 6) = OwnedValue::OrdinalVectorU32(vec![owner].into());
        },
        V::SelfYield,
    );
}

#[test]
fn shared_network_revision_accepts_all_explicit_directions_without_inferring_a_right_turn() {
    for direction in 0..=3 {
        let mut o = own_object(VALID, PortableObjectKind::CanonicalArtifact);
        for row in &mut o.sections[2].tables[5].rows {
            let mut fields = row.fields.to_vec();
            fields.push(field(7, OwnedValue::U8(direction)));
            row.fields = fields.into();
        }
        let bytes = artifact(o);
        build(&bytes, SpatialBuildOption::Omit, LIMITS).unwrap();
    }
}

#[test]
fn shared_network_revision_policy_budgets_fail_atomically_and_exact_retained_limit_retries() {
    let root = build(VALID, SpatialBuildOption::Omit, LIMITS).unwrap();
    let retained = root.retained_logical_bytes();
    assert!(matches!(
        build(
            VALID,
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(retained - 1, LIMITS.max_scratch_bytes())
        ),
        Err(BuildError::BudgetExceeded {
            structure: BuildStructure::RetainedOutput,
            ..
        })
    ));
    assert_eq!(
        build(
            VALID,
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(retained, LIMITS.max_scratch_bytes())
        )
        .unwrap()
        .retained_logical_bytes(),
        retained
    );
    assert!(matches!(
        build(
            VALID,
            SpatialBuildOption::Omit,
            LIMITS.with_max_policy_work(1)
        ),
        Err(BuildError::BudgetExceeded {
            structure: BuildStructure::PolicyWork,
            ..
        })
    ));
    build(VALID, SpatialBuildOption::Omit, LIMITS).unwrap();
}

#[test]
fn shared_network_revision_independently_rejects_access_policy_regulation_mismatch() {
    const FULL: &[u8] =
        include_bytes!("../../../../tests/fixtures/portable/lfca-world-policies/full-spatial.lfca");
    for tag in [3, 4] {
        rejects_input(
            FULL,
            |object| {
                *value(&mut object.sections[2].tables[23].rows[0], tag) =
                    OwnedValue::Utf8("different".into());
            },
            V::RegulationMismatch,
        );
    }
}

#[test]
fn shared_network_revision_independently_checks_phased_gate_rules() {
    let input = crate::compiler::policy_tests::phased::phased_lfca();
    build(&input, SpatialBuildOption::Omit, LIMITS).unwrap();
    let object = own_object(&input, PortableObjectKind::CanonicalArtifact);
    let ordinals =
        |row: &OwnedRow, tag: u16| match &row.fields.iter().find(|f| f.tag == tag).unwrap().value {
            OwnedValue::OrdinalVectorU32(values) => values.to_vec(),
            _ => panic!("phase vector"),
        };
    // 门规则行按键排序：a 在 `phase-1` 受保护，b 在 `phase-3` 受保护，二者在 `phase` 许可。
    let rules = &object.sections[3].tables[4].rows;
    let [phase] = ordinals(&rules[0], 9)[..] else {
        panic!()
    };
    let [a_protected] = ordinals(&rules[0], 8)[..] else {
        panic!()
    };
    let [b_protected] = ordinals(&rules[1], 8)[..] else {
        panic!()
    };
    // 相位向量按 SignalPhase 稳定身份的字节序排列。
    let phase_kind = OwnedValue::U16(laneflow_static_contract::EntityKind::SignalPhase.code());
    let stable_of = |ordinal: u32| {
        object.sections[1].tables[0]
            .rows
            .iter()
            .find(|row| {
                row.fields[0].value == phase_kind && row.fields[1].value == OwnedValue::U32(ordinal)
            })
            .map(|row| match row.fields[2].value {
                OwnedValue::StableId128(id) => id,
                _ => panic!("stable id"),
            })
            .unwrap()
    };
    let set = |row: &mut OwnedRow, tag: u16, mut values: Vec<u32>| {
        values.sort_unstable_by_key(|ordinal| stable_of(*ordinal));
        *value(row, tag) = OwnedValue::OrdinalVectorU32(values.into());
    };
    // 只有一组、或代码 6 以外携带相位，在格式层的受检读回即拒绝。
    let format_rejects = |mutate: &dyn Fn(&mut OwnedRow)| {
        let mut object = own_object(&input, PortableObjectKind::CanonicalArtifact);
        mutate(&mut object.sections[3].tables[4].rows[0]);
        assert!(matches!(
            laneflow_format::check_canonical_network_input(&*bytes(&object), FormatLimits::HARD),
            Err(laneflow_format::CanonicalNetworkInputError::Format(
                laneflow_format::FormatError::BindingMismatch { .. }
            ))
        ));
    };
    format_rejects(&|row| row.fields = row.fields.iter().filter(|f| f.tag != 8).cloned().collect());
    format_rejects(&|row| *value(row, 5) = OwnedValue::U8(1));
    // 两组相交；引用组 a 的红灯相位 `phase-3`。
    for permissive in [vec![phase, a_protected], vec![phase, b_protected]] {
        rejects_input(
            &input,
            |o| set(&mut o.sections[3].tables[4].rows[0], 9, permissive),
            V::PhaseCoverage,
        );
    }
    // 同一相位重复引用破坏严格递增。
    rejects_input(
        &input,
        |o| {
            *value(&mut o.sections[3].tables[4].rows[0], 9) =
                OwnedValue::OrdinalVectorU32(vec![phase, phase].into())
        },
        V::Reference,
    );
    // 把某组红灯相位改成黄灯，其前一相位该组为红灯：黄灯前无绿灯可沿用。
    rejects_input(
        &input,
        |o| {
            let phases = &mut o.sections[2].tables[12].rows;
            let row = phases
                .iter_mut()
                .find(|row| {
                    let OwnedValue::RecordVector(states) = &row.fields[4].value else {
                        panic!("phase states")
                    };
                    let mut aspects = states
                        .iter()
                        .map(|state| state.fields[1].value.clone())
                        .collect::<Vec<_>>();
                    aspects.sort_by_key(|aspect| format!("{aspect:?}"));
                    aspects == [OwnedValue::U8(0), OwnedValue::U8(1)]
                })
                .expect("yellow phase");
            let OwnedValue::RecordVector(states) = &mut row.fields[4].value else {
                panic!("phase states")
            };
            for state in states.iter_mut() {
                if state.fields[1].value == OwnedValue::U8(0) {
                    state.fields[1].value = OwnedValue::U8(1);
                }
            }
        },
        V::YellowPredecessor,
    );
    // 把某组黄灯相位改成绿灯而两组不变：第三个绿灯相位未被覆盖。
    rejects_input(
        &input,
        |o| {
            let phases = &mut o.sections[2].tables[12].rows;
            let row = phases
                .iter_mut()
                .find(|row| {
                    let OwnedValue::RecordVector(states) = &row.fields[4].value else {
                        panic!("phase states")
                    };
                    states
                        .iter()
                        .any(|state| state.fields[1].value == OwnedValue::U8(1))
                })
                .expect("yellow phase");
            let OwnedValue::RecordVector(states) = &mut row.fields[4].value else {
                panic!("phase states")
            };
            for state in states.iter_mut() {
                if state.fields[1].value == OwnedValue::U8(1) {
                    state.fields[1].value = OwnedValue::U8(2);
                }
            }
        },
        V::PhaseCoverage,
    );
    // 两道门都在 `phase` 受保护。
    rejects_input(
        &input,
        |o| {
            let rows = &mut o.sections[3].tables[4].rows;
            for (row, permissive) in rows.iter_mut().zip([a_protected, b_protected]) {
                set(row, 8, vec![phase]);
                set(row, 9, vec![permissive]);
            }
        },
        V::ProtectedConflict,
    );
}

#[test]
fn shared_network_revision_charges_every_phase_state_visit() {
    // 最小可接受的策略工作预算：收紧一单位即以预算超限拒绝。
    let minimum = |input: &[u8]| {
        let accepts = |work: u64| match build(
            input,
            SpatialBuildOption::Omit,
            LIMITS.with_max_policy_work(work),
        ) {
            Ok(_) => true,
            Err(BuildError::BudgetExceeded {
                structure: BuildStructure::PolicyWork,
                ..
            }) => false,
            Err(error) => panic!("unexpected build error: {error:?}"),
        };
        let (mut low, mut high) = (0, LIMITS.max_policy_work());
        assert!(accepts(high));
        while low + 1 < high {
            let middle = low + (high - low) / 2;
            if accepts(middle) {
                high = middle;
            } else {
                low = middle;
            }
        }
        assert!(!accepts(high - 1));
        high
    };
    let [w8, w16, w32] = [8, 16, 32].map(|yellows| {
        minimum(&crate::compiler::policy_tests::phased::yellow_chain_lfca(
            yellows,
        ))
    });
    // 灯态每相位查找一次，黄灯等级由线性扫描导出：所需预算随黄灯数等差增长。
    assert!(w16 > w8);
    assert_eq!(w32 - w16, 2 * (w16 - w8));
}
