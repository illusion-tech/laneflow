use super::*;
use laneflow_road_editing_wire::runtime;

fn wire_strings(values: &[&str]) -> Vec<u8> {
    let mut builder = runtime::FlatBufferBuilder::new();
    let offsets: Vec<_> = values
        .iter()
        .map(|value| builder.create_string(value))
        .collect();
    let vector = builder.create_vector(&offsets);
    builder.finish(vector, None);
    builder.finished_data().to_vec()
}

#[test]
fn sorted_duplicates_match_pairwise_spelling_and_namespace_rules() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let scratch = scratch::unlimited(&limits);
    let alphabet = ["a", "city::a", "other::a", "b", "", "::a", "a::b::c"];
    for size in 0..=4_u32 {
        for mut seed in 0..alphabet.len().pow(size) {
            let values: Vec<_> = (0..size)
                .map(|_| {
                    let value = alphabet[seed % alphabet.len()];
                    seed /= alphabet.len();
                    value
                })
                .collect();
            let mut duplicate_string = false;
            let mut duplicate_reference = false;
            for (index, left) in values.iter().enumerate() {
                for right in &values[index + 1..] {
                    duplicate_string |= left == right;
                    let left_parts = left.split_once("::").unwrap_or(("city", left));
                    let right_parts = right.split_once("::").unwrap_or(("city", right));
                    duplicate_reference |= left_parts == right_parts;
                }
            }
            let bytes = wire_strings(&values);
            let wire = runtime::root::<StringVector<'_>>(&bytes).unwrap();
            let spelling = ensure_unique_strings(wire, "keys", "source", &scratch);
            let references = ensure_unique_references(wire, "city", "keys", "source", &scratch);
            assert_eq!(spelling.is_err(), duplicate_string, "{values:?}");
            assert_eq!(references.is_err(), duplicate_reference, "{values:?}");
            for error in [spelling.err(), references.err()].into_iter().flatten() {
                assert_eq!(
                    format!("{error:?}"),
                    format!(
                        "{:?}",
                        semantic_error("keys", RoadEditingInputViolation::DuplicateValue, "source",)
                    )
                );
            }
        }
    }
}

#[test]
fn duplicate_witness_keeps_the_first_source_index() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let scratch = scratch::unlimited(&limits);
    for mut seed in 0..1_024 {
        let values: Vec<_> = (0..5)
            .map(|_| {
                let value = seed % 4;
                seed /= 4;
                value
            })
            .collect();
        let expected = values
            .iter()
            .enumerate()
            .find_map(|(index, left)| values[index + 1..].contains(left).then_some(index));
        assert_eq!(
            first_duplicate_index(values.iter(), |value| *value, &scratch).unwrap(),
            expected
        );
        let expected = values
            .iter()
            .enumerate()
            .find_map(|(index, right)| values[..index].contains(right).then_some(index));
        assert_eq!(
            first_repeated_index(values.iter(), |value| *value, &scratch).unwrap(),
            expected
        );
    }
}

#[test]
fn repeated_index_comparisons_do_not_grow_quadratically() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let scratch = scratch::unlimited(&limits);
    for size in [1_024_usize, 4_096, 16_384] {
        // 奇数乘法置换覆盖整个二次幂集合，避免只测已排序输入。
        let keys: Vec<_> = (0..size)
            .map(|index| format!("zone-{:08}", index * 4_051 % size))
            .collect();
        let comparisons = std::cell::Cell::new(0);
        let repeated = first_repeated_index(
            keys.iter(),
            |value| benchmark::CountedKey {
                value,
                comparisons: &comparisons,
            },
            &scratch,
        )
        .unwrap();
        assert_eq!(repeated, None);
        // 上限在最小一档折合每键 40 次；逐对比较每键约需 size / 2 次，即 512 次。
        let limit = 4 * size as u64 * u64::from(size.ilog2());
        assert!(
            comparisons.get() <= limit,
            "{size} keys took {} comparisons, limit {limit}",
            comparisons.get()
        );
    }
}

#[test]
fn live_budget_precedes_duplicate_only_when_the_index_cannot_fit() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let bytes = wire_strings(&["a", "a"]);
    let wire = runtime::root::<StringVector<'_>>(&bytes).unwrap();
    let plan = Plan::ZERO.array::<&str>(2);
    // 计划容纳不下索引时，预算诊断先于任何字段检查。
    let short = Ledger::with_budget(plan.bytes().unwrap() - 1);
    let error = match admit_preflight_pass(&short, plan) {
        Ok(_) => panic!("index plan exceeds the live budget"),
        Err(error) => error,
    };
    assert!(matches!(
        error.diagnostics()[0].payload(),
        crate::DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::CompilerControlledLiveBytes,
            ..
        }
    ));
    let exact = Ledger::with_budget(plan.bytes().unwrap());
    let pass = admit_preflight_pass(&exact, plan).unwrap();
    let scratch = PreflightScratch::new(&limits, &pass);
    let error = ensure_unique_strings(wire, "keys", "source", &scratch).unwrap_err();
    assert!(matches!(
        error.diagnostics()[0].payload(),
        crate::DiagnosticPayload::InvalidRoadEditingSource {
            violation: RoadEditingSourceViolation::InvalidSemanticValue(
                RoadEditingInputViolation::DuplicateValue
            ),
            ..
        }
    ));
}

#[test]
fn preflight_peak_has_an_exact_boundary_and_does_not_include_external_source_bytes() {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let buffer = benchmark::corridor_source(4, &limits);
    let input = super::super::RoadEditingModuleInput::try_new(
        "preflight-benchmark",
        buffer.as_bytes(),
        None,
    )
    .unwrap();
    let verified = super::super::reader::verify_source(input, &limits, 0, 0, 0).unwrap();
    let peak = verified.preflight_counts().preflight_peak_scratch_bytes();
    assert!(peak > 0 && peak < buffer.as_bytes().len() as u64);
    let exact = limits.clone().with_test_admission_limit(
        CompileLimitDimension::CompilerControlledLiveBytes,
        peak as u32,
    );
    let exact_result = super::super::reader::verify_source(input, &exact, 0, 0, 0).unwrap();
    assert_eq!(verified.preflight_counts(), exact_result.preflight_counts());
    let short = exact.with_test_admission_limit(
        CompileLimitDimension::CompilerControlledLiveBytes,
        (peak - 1) as u32,
    );
    assert!(super::super::reader::verify_source(input, &short, 0, 0, 0).is_err());
    let live = limits.with_test_admission_limit(
        CompileLimitDimension::CompilerControlledLiveBytes,
        (peak + 100) as u32,
    );
    assert!(super::super::reader::verify_source(input, &live, 0, 0, 100).is_ok());
    assert!(super::super::reader::verify_source(input, &live, 0, 0, 101).is_err());
}
