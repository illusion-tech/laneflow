use super::*;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    build_shared_network_revision,
};

#[test]
fn missing_rule_for_a_declared_class_without_profiles_is_rejected() {
    let output = compile_editing_custom(None, None, |builder, policy| {
        builder
            .add_declaration(re::RoadEditingDeclaration::ParticipantClass(
                re::ParticipantClassInput::try_new("unused").unwrap(),
            ))
            .unwrap();
        for gate in &mut policy.gates {
            gate.classes = Some(
                vec![re::ParticipantClassReference::local("vehicle").unwrap()].into_boxed_slice(),
            );
        }
    });
    violation(output, PolicyViolation::MissingRule);
}

#[test]
fn policy_covers_every_declared_class_including_an_ancestor_without_profiles() {
    use laneflow_static_contract::{
        EntityKind, ManeuverGateOrdinal, ParticipantClassOrdinal, ParticipantStreamOrdinal,
        RightOfWayPolicySetOrdinal,
    };

    let mut retained = None;
    for profile_count in [1, 100] {
        let unit = unit_editing_custom(None, None, |builder, _| {
            builder
                .add_declaration(re::RoadEditingDeclaration::ParticipantClass(
                    re::ParticipantClassInput::try_new("ancestor").unwrap(),
                ))
                .unwrap();
            builder
                .add_declaration(re::RoadEditingDeclaration::ParticipantClass(
                    re::ParticipantClassInput::try_new("child")
                        .unwrap()
                        .with_extends(re::ParticipantClassReference::local("ancestor").unwrap()),
                ))
                .unwrap();
        })
        .unwrap();
        let output = Compiler::new().compile(unit).unwrap();
        let candidate = emit_portable_candidate(
            &output,
            &PortableEmissionProvenance::try_new("class-sharing").unwrap(),
            laneflow_format::FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .unwrap();
        let checked = laneflow_format::check_canonical_network_input(
            candidate.canonical_artifact().bytes(),
            laneflow_format::FormatLimits::HARD,
        )
        .unwrap();
        let root = build_shared_network_revision(
            checked,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        let keys = (0..profile_count)
            .map(|i| format!("variant-{i}"))
            .collect::<Vec<_>>();
        let rows = keys
            .iter()
            .map(|key| VehicleProfileInput {
                vehicle_profile_key: key,
                participant_class: ParticipantClassReference::local("vehicle"),
                iidm: profile(),
                geometry: crate::test_support::CAR_GEOMETRY,
            })
            .collect::<Vec<_>>();
        let data = crate::profile_set::compile_profile_set(
            "policy",
            &rows,
            laneflow_format::FormatLimits::HARD,
        )
        .unwrap();
        let profiles = laneflow_static_network::CheckedParticipantProfileSet::read(
            data.bytes(),
            laneflow_format::FormatLimits::HARD,
        )
        .unwrap();
        let binding = laneflow_static_network::ResolvedVehicleProfiles::bind(
            &root,
            std::sync::Arc::new(profiles),
        )
        .unwrap();
        assert_eq!(binding.classes().len(), profile_count);
        let policy = root
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let count = root.identity().entity_count(EntityKind::ParticipantClass);
        assert!(count >= 3);
        for g in 0..root.identity().entity_count(EntityKind::ManeuverGate) {
            let gate = ManeuverGateOrdinal::from_raw(g);
            let cells = policy.gate_classes(gate);
            assert_eq!(cells.len(), count as usize);
            for (i, cell) in cells.iter().enumerate() {
                let class = ParticipantClassOrdinal::from_raw(i as u32);
                assert_eq!(cell.class(), class);
                assert!(std::ptr::eq(cell, policy.gate(gate, class).unwrap()));
            }
        }
        for s in 0..root.identity().entity_count(EntityKind::ParticipantStream) {
            let stream = ParticipantStreamOrdinal::from_raw(s);
            let cells = policy.stream_classes(stream);
            assert_eq!(cells.len(), count as usize);
            for (i, cell) in cells.iter().enumerate() {
                let class = ParticipantClassOrdinal::from_raw(i as u32);
                assert_eq!(cell.class(), class);
                assert!(std::ptr::eq(cell, policy.stream(stream, class).unwrap()));
            }
        }
        let bytes = root.policy().retained_logical_bytes();
        assert_eq!(*retained.get_or_insert(bytes), bytes);
    }
}

#[test]
fn shared_owner_index_preserves_access_holes_classes_and_distinct_policies() {
    use laneflow_static_contract::{
        EntityKind, ManeuverGateOrdinal, ParticipantClassOrdinal, ParticipantStreamOrdinal,
        RightOfWayPolicySetOrdinal,
    };

    // 两次分别去掉一个 owner，覆盖前部/尾部空缺；保留 owner 有两个实际类别。
    for denied in ["a", "b"] {
        let mut unit = unit_editing_custom(None, None, |builder, policy| {
            builder
                .add_declaration(re::RoadEditingDeclaration::ParticipantClass(
                    re::ParticipantClassInput::try_new("other-class").unwrap(),
                ))
                .unwrap();
            builder
                .add_declaration(re::RoadEditingDeclaration::AccessRule(
                    re::AccessRuleInput::try_new(
                        "deny-path",
                        re::RoadEditingAccessTarget::ManeuverPath(
                            re::ManeuverPathReference::imported(
                                TOPOLOGY,
                                vec![JUNCTION.into(), format!("conflict-movement-{denied}")],
                                "path",
                            )
                            .unwrap(),
                        ),
                        AccessEffect::Deny,
                        ["vehicle", "other-class"]
                            .into_iter()
                            .map(|key| re::ParticipantClassReference::local(key).unwrap())
                            .collect::<Vec<_>>(),
                        0,
                    )
                    .unwrap(),
                ))
                .unwrap();
            let mut other = policy.clone();
            other.key = "other-policy".into();
            for rule in &mut other.streams {
                rule.priority += 10;
            }
            for rule in &mut other.gates {
                rule.prohibition = GateProhibition::Always;
            }
            builder
                .add_declaration(re::RoadEditingDeclaration::RightOfWayPolicySet(other))
                .unwrap();
        })
        .unwrap();
        unit.limits = CompileProfile::single_network_1m_stable_entities();
        let output = Compiler::new().compile(unit).unwrap();
        let candidate = emit_portable_candidate(
            &output,
            &PortableEmissionProvenance::try_new("shared-owner-holes").unwrap(),
            laneflow_format::FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .unwrap();
        let checked = laneflow_format::check_canonical_network_input(
            candidate.canonical_artifact().bytes(),
            laneflow_format::FormatLimits::HARD,
        )
        .unwrap();
        let root = build_shared_network_revision(
            checked,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        assert_eq!(
            root.identity()
                .entity_count(EntityKind::RightOfWayPolicySet),
            2
        );
        let first = root
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let second = root
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(1))
            .unwrap();
        let missing = ParticipantClassOrdinal::from_raw(u32::MAX);
        let mut gate_lengths = Vec::new();
        let mut stream_lengths = Vec::new();
        for g in 0..root.identity().entity_count(EntityKind::ManeuverGate) {
            let gate = ManeuverGateOrdinal::from_raw(g);
            let a = first.gate_classes(gate);
            let b = second.gate_classes(gate);
            gate_lengths.push(a.len());
            assert_eq!(a.len(), b.len());
            for (a, b) in a.iter().zip(b) {
                assert_eq!(a.class(), b.class());
                assert_ne!(a.prohibition(), b.prohibition());
                assert!(core::ptr::eq(first.gate(gate, a.class()).unwrap(), a));
                assert!(core::ptr::eq(second.gate(gate, b.class()).unwrap(), b));
                assert_eq!(
                    first.gate_attribution(gate, a.class()).unwrap().policy,
                    first.id()
                );
                assert_eq!(
                    second.gate_attribution(gate, b.class()).unwrap().policy,
                    second.id()
                );
            }
            assert!(first.gate(gate, missing).is_none());
        }
        for s in 0..root.identity().entity_count(EntityKind::ParticipantStream) {
            let stream = ParticipantStreamOrdinal::from_raw(s);
            let a = first.stream_classes(stream);
            let b = second.stream_classes(stream);
            stream_lengths.push(a.len());
            assert_eq!(a.len(), b.len());
            for (a, b) in a.iter().zip(b) {
                assert_eq!(a.class(), b.class());
                assert_ne!(a.priority(), b.priority());
                assert!(core::ptr::eq(first.stream(stream, a.class()).unwrap(), a));
                assert!(core::ptr::eq(second.stream(stream, b.class()).unwrap(), b));
                assert_eq!(
                    first.stream_attribution(stream, a.class()).unwrap().policy,
                    first.id()
                );
                assert_eq!(
                    second.stream_attribution(stream, b.class()).unwrap().policy,
                    second.id()
                );
            }
            assert!(first.stream(stream, missing).is_none());
        }
        gate_lengths.sort_unstable();
        stream_lengths.sort_unstable();
        assert_eq!(gate_lengths, [0, 2]);
        assert_eq!(stream_lengths, [0, 2]);
        assert!(
            first
                .gate_classes(ManeuverGateOrdinal::from_raw(u32::MAX))
                .is_empty()
        );
        assert!(
            second
                .stream_classes(ParticipantStreamOrdinal::from_raw(u32::MAX))
                .is_empty()
        );
    }
}

fn output(permuted: bool, signals: bool, overflow: bool) -> CompilationOutput {
    let mut unit = unit_editing_custom(
        signals.then_some(ManeuverDirection::Right),
        signals.then_some([SignalAspect::Green; 2]),
        |builder, policy| {
            if signals {
                for gate in &mut policy.gates {
                    gate.interpretation = GateInterpretation::CnCircularRightTurn;
                }
            }
            let mut other = policy.clone();
            other.key = "alternative".into();
            other.gaps[0].minimum_lead_gap_ms = if overflow { 9_007_199_254_740_991 } else { 100 };
            other.gaps[0].minimum_lag_gap_ms = 200;
            other.gaps[0].clearance_buffer_ms = 10;
            let a = other
                .streams
                .iter()
                .find(|r| r.key.as_ref() == "a")
                .unwrap()
                .stream
                .clone();
            for r in &mut other.streams {
                if r.key.as_ref() == "a" {
                    r.priority = 20;
                    r.yield_to = Box::new([]);
                    r.gap = None;
                } else {
                    r.priority = 10;
                    r.yield_to = vec![a.clone()].into_boxed_slice();
                    r.gap = Some("gap".into());
                }
            }
            other.gates[0].prohibition = GateProhibition::Always;
            if permuted {
                // 保持语义而交换两份策略的加入先后，以及各自局部声明顺序。
                core::mem::swap(policy, &mut other);
                policy.gates.reverse();
                policy.streams.reverse();
                other.gates.reverse();
                other.streams.reverse();
            }
            builder
                .add_declaration(re::RoadEditingDeclaration::RightOfWayPolicySet(other))
                .unwrap();
        },
    )
    .unwrap();
    unit.limits = CompileProfile::single_network_1m_stable_entities();
    Compiler::new().compile(unit).unwrap()
}

#[test]
fn shared_policy_fixture_closes_and_is_declaration_order_invariant() {
    let mut expected = None;
    for permuted in [false, true] {
        let output = output(permuted, false, false);
        let candidate = emit_portable_candidate(
            &output,
            &PortableEmissionProvenance::try_new("w3-shared-policy").unwrap(),
            laneflow_format::FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .unwrap();
        let bytes = candidate.canonical_artifact().bytes();
        if let Some(expected) = &expected {
            assert_eq!(&candidate.network_revision(), expected);
        } else {
            expected = Some(candidate.network_revision());
        }
        let checked = laneflow_format::check_canonical_network_input(
            bytes,
            laneflow_format::FormatLimits::HARD,
        )
        .unwrap();
        let root = build_shared_network_revision(
            checked,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        // 正式编译的多策略范围必须各自返回原行与归因，不能按全局 owner 下标串表。
        use laneflow_static_contract::{
            EntityKind, ManeuverGateOrdinal, ParticipantClassOrdinal, ParticipantStreamOrdinal,
            RightOfWayPolicySetOrdinal,
        };
        assert_eq!(
            root.identity()
                .entity_count(EntityKind::RightOfWayPolicySet),
            2
        );
        let missing = ParticipantClassOrdinal::from_raw(u32::MAX);
        for p in 0..2 {
            let policy = root
                .policy()
                .policy(RightOfWayPolicySetOrdinal::from_raw(p))
                .unwrap();
            for g in 0..root.identity().entity_count(EntityKind::ManeuverGate) {
                let gate = ManeuverGateOrdinal::from_raw(g);
                for cell in policy.gate_classes(gate) {
                    assert!(core::ptr::eq(
                        policy.gate(gate, cell.class()).unwrap(),
                        cell
                    ));
                    assert_eq!(
                        policy.gate_attribution(gate, cell.class()).unwrap().policy,
                        policy.id()
                    );
                }
                assert!(policy.gate(gate, missing).is_none());
            }
            for s in 0..root.identity().entity_count(EntityKind::ParticipantStream) {
                let stream = ParticipantStreamOrdinal::from_raw(s);
                for cell in policy.stream_classes(stream) {
                    assert!(core::ptr::eq(
                        policy.stream(stream, cell.class()).unwrap(),
                        cell
                    ));
                    assert_eq!(
                        policy
                            .stream_attribution(stream, cell.class())
                            .unwrap()
                            .policy,
                        policy.id()
                    );
                }
                assert!(policy.stream(stream, missing).is_none());
            }
        }
        if !permuted && std::env::var_os("LANEFLOW_DUMP_FORMAT_DERIVED").is_some() {
            let dir = crate::compiler::portable_fixture_tests::format_derived_fixture_directory(
                "lfca-world-policies",
            );
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("expected.lfca"), bytes).unwrap();
        } else if !permuted {
            laneflow_artifact_inspect::assert_portable_object_matches!(
                bytes,
                include_bytes!(
                    "../../../tests/fixtures/portable/lfca-world-policies/expected.lfca"
                ),
                "lfca-world-policies/expected.lfca（format-derived --write 重生成）"
            );
        }
    }
}

#[test]
fn world_policy_boundary_fixtures_are_reproducible() {
    for (name, signals, overflow) in [("signal", true, false), ("overflow", false, true)] {
        let candidate = emit_portable_candidate(
            &output(false, signals, overflow),
            &PortableEmissionProvenance::try_new("w3-shared-policy").unwrap(),
            laneflow_format::FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .unwrap();
        let dir = crate::compiler::portable_fixture_tests::format_derived_fixture_directory(
            "lfca-world-policies",
        );
        if std::env::var_os("LANEFLOW_DUMP_FORMAT_DERIVED").is_some() {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("{name}.lfca")),
                candidate.canonical_artifact().bytes(),
            )
            .unwrap();
        } else {
            let expected: &[u8] = if signals {
                include_bytes!("../../../tests/fixtures/portable/lfca-world-policies/signal.lfca")
            } else {
                include_bytes!("../../../tests/fixtures/portable/lfca-world-policies/overflow.lfca")
            };
            laneflow_artifact_inspect::assert_portable_object_matches!(
                candidate.canonical_artifact().bytes(),
                expected,
                &format!("lfca-world-policies/{name}.lfca（format-derived --write 重生成）")
            );
        }
    }
}
