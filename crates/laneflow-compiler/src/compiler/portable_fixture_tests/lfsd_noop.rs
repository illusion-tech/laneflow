use super::*;

const EXPECTED_LFSD: &[u8] =
    include_bytes!("../../../tests/fixtures/portable/lfsd-noop/expected.lfsd");

fn candidate() -> crate::PortablePublicationCandidate {
    let output = full_spatial_portable_fixture_output();
    let provenance = full_spatial_portable_fixture_provenance();
    let base = laneflow_format::preflight_object_values(
        FULL_SPATIAL_EXPECTED_LFCA,
        laneflow_static_contract::PortableObjectKind::CanonicalArtifact,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    crate::emit_portable_candidate(
        &output,
        &provenance,
        laneflow_format::FormatLimits::HARD,
        crate::PortableDiffBase::Artifact(base),
    )
    .unwrap()
}

#[test]
fn portable_full_spatial_noop_diff_matches_frozen_exact_bytes() {
    let candidate = candidate();
    laneflow_artifact_inspect::assert_portable_object_matches!(
        candidate.canonical_artifact().bytes(),
        FULL_SPATIAL_EXPECTED_LFCA,
        "lfca-full-spatial/expected.lfca（format-derived --write 重生成）"
    );
    laneflow_artifact_inspect::assert_portable_object_matches!(
        candidate.source_map().bytes(),
        FULL_SPATIAL_EXPECTED_LFSM,
        "lfca-full-spatial/expected.lfsm（format-derived --write 重生成）"
    );
    laneflow_artifact_inspect::assert_portable_object_matches!(
        candidate.semantic_diff().bytes(),
        EXPECTED_LFSD,
        "lfsd-noop/expected.lfsd（format-derived --write 重生成）"
    );
    assert_eq!(candidate.network_revision(), full_spatial_frozen_revision());

    let diff = laneflow_format::preflight_object_values(
        EXPECTED_LFSD,
        laneflow_static_contract::PortableObjectKind::SemanticDiff,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap()
    .registry_view();
    let binding = diff.section(0).unwrap().table(0).unwrap().row(0).unwrap();
    assert!(matches!(
        binding.field_by_tag(1).unwrap().value().unwrap(),
        laneflow_format::RegistryCheckedFieldValue::U8(1)
    ));
    for tag in [2, 6] {
        assert!(matches!(
            binding.field_by_tag(tag).unwrap().value().unwrap(),
            laneflow_format::RegistryCheckedFieldValue::U16(2)
        ));
    }
    for tag in [3, 7] {
        assert_eq!(
            binding.field_by_tag(tag).unwrap().value_bytes(),
            full_spatial_frozen_revision().as_digest().as_bytes()
        );
    }
    let artifact_digest = candidate.canonical_artifact().digest();
    for tag in [4, 8] {
        assert_eq!(
            binding.field_by_tag(tag).unwrap().value_bytes(),
            artifact_digest.as_bytes()
        );
    }
    for tag in [5, 9] {
        assert!(matches!(
            binding.field_by_tag(tag).unwrap().value().unwrap(),
            laneflow_format::RegistryCheckedFieldValue::U64(length)
                if length == u64::try_from(FULL_SPATIAL_EXPECTED_LFCA.len()).unwrap()
        ));
    }
    for section_ordinal in 1..8 {
        assert_eq!(
            diff.section(section_ordinal)
                .unwrap()
                .table(0)
                .unwrap()
                .row_count(),
            0
        );
    }
}

#[test]
fn regenerate_format_derived_noop_when_requested() {
    if std::env::var_os("DUMP_PORTABLE").is_none() {
        return;
    }
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/portable/lfsd-noop");
    std::fs::create_dir_all(&dir).unwrap();
    let candidate = candidate();
    std::fs::write(dir.join("expected.lfsd"), candidate.semantic_diff().bytes()).unwrap();
}
