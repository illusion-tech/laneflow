use std::io::Cursor;

use laneflow_format::{
    FormatError, FormatLimitConfig, FormatLimits, LimitDimension, preflight_object_framing,
    preflight_object_values,
};
use laneflow_static_contract::PortableObjectKind;
use sha2::{Digest, Sha256};

use super::*;

#[test]
fn one_millimetre_gap_is_rejected_before_revision_and_bundle_checks() {
    use laneflow_format::{
        CanonicalNetworkInputError, PostEmissionCheckError, RegistryCheckedFieldValue,
        check_canonical_network_input, check_post_emission_bundle,
    };
    use laneflow_static_contract::{DimensionError, DimensionField, DimensionLimit};
    let kind = PortableObjectKind::CanonicalArtifact;
    let limits = FormatLimits::HARD;
    let original = FULL_SPATIAL_EXPECTED_LFCA;
    let entity = preflight_object_values(original, kind, limits)
        .unwrap()
        .registry_view()
        .section(2)
        .unwrap();
    let stream = entity.table(21).unwrap().row(0).unwrap();
    let RegistryCheckedFieldValue::RecordVector(records) =
        stream.field_by_tag(5).unwrap().value().unwrap()
    else {
        panic!("missing conflict passages")
    };
    let passage = records.rows().next().unwrap();
    let path = u32::from_le_bytes(
        stream
            .field_by_tag(4)
            .unwrap()
            .value_bytes()
            .try_into()
            .unwrap(),
    );
    let zone = u32::from_le_bytes(
        passage
            .field_by_tag(1)
            .unwrap()
            .value_bytes()
            .try_into()
            .unwrap(),
    );
    let candidate = full_spatial_portable_fixture_candidate();
    for (tag, delta, dimension) in [
        (8, -1, DimensionField::Width),
        (9, 1, DimensionField::Front),
        (10, -1, DimensionField::Front),
        (11, 1, DimensionField::Rear),
        (12, -1, DimensionField::Rear),
    ] {
        let field = passage.field_by_tag(tag).unwrap().value_bytes();
        let range = original.subslice_range(field).unwrap();
        let original_mm = u32::from_le_bytes(field.try_into().unwrap());
        let value = original_mm.checked_add_signed(delta).unwrap();
        let mut bytes = original.to_vec();
        bytes[range].copy_from_slice(&value.to_le_bytes());
        refresh_portable_chunk_digest_containing(&mut bytes, kind, range.start);
        // 提高下限时核对声明值不超过全网下限。降低上限时核对路径上限不超过声明值。
        let (actual, bound) = if delta > 0 {
            (value, original_mm)
        } else {
            (original_mm, value)
        };
        let error = FormatError::InsufficientPassageCoverage {
            path,
            zone,
            violation: DimensionError {
                field: dimension,
                limit: DimensionLimit::Maximum,
                actual_mm: actual.into(),
                bound_mm: bound.into(),
            },
        };
        // 不接受后续摘要失配作为替代证据。
        assert_eq!(
            preflight_object_values(&bytes, kind, limits).err(),
            Some(error),
            "tag {tag}"
        );
        let input = check_canonical_network_input(bytes.as_slice(), limits);
        assert!(matches!(input, Err(CanonicalNetworkInputError::Format(e)) if e == error));
        let bundle = check_post_emission_bundle(
            bytes.as_slice(),
            candidate.source_map().bytes(),
            candidate.semantic_diff().bytes(),
            candidate.expected_semantic_diff_base(),
            limits,
        );
        assert!(matches!(bundle, Err(PostEmissionCheckError::Format(e)) if e == error));
    }
}

fn assert_each_section_bit_change_breaks_digest(
    bytes: &[u8],
    expected_digest: [u8; 32],
    kind: PortableObjectKind,
) {
    let framing = preflight_object_framing(bytes, kind, FormatLimits::HARD).unwrap();
    let actual_digest: [u8; 32] = Sha256::digest(bytes).into();
    assert_eq!(actual_digest, expected_digest);
    for ordinal in 0..framing.section_count() {
        let section = framing.section(ordinal).unwrap();
        assert!(!section.bytes().is_empty());
        let offset = bytes
            .subslice_range(section.bytes())
            .expect("section belongs to object bytes")
            .start;
        let mut corrupted = bytes.to_vec();
        corrupted[offset] ^= 1;
        let corrupted_digest: [u8; 32] = Sha256::digest(&corrupted).into();
        assert_ne!(
            corrupted_digest,
            expected_digest,
            "{kind:?} section {} first-bit corruption preserved the object digest",
            ordinal + 1
        );
    }
}

#[test]
fn every_candidate_section_single_bit_corruption_breaks_its_digest_binding() {
    let candidate = full_spatial_portable_fixture_candidate();
    assert_each_section_bit_change_breaks_digest(
        FULL_SPATIAL_EXPECTED_LFCA,
        candidate.canonical_artifact().digest().into_bytes(),
        PortableObjectKind::CanonicalArtifact,
    );
    assert_each_section_bit_change_breaks_digest(
        FULL_SPATIAL_EXPECTED_LFSM,
        candidate.source_map().digest().into_bytes(),
        PortableObjectKind::SourceMap,
    );
    assert_each_section_bit_change_breaks_digest(
        FULL_SPATIAL_EXPECTED_LFSD,
        candidate.semantic_diff().digest().into_bytes(),
        PortableObjectKind::SemanticDiff,
    );
}

#[test]
fn valid_object_above_caller_transport_limit_rejects_before_read() {
    preflight_object_values(
        FULL_SPATIAL_EXPECTED_LFCA,
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .unwrap();
    let mut config = FormatLimitConfig::HARD;
    config.max_object_bytes = FULL_SPATIAL_EXPECTED_LFCA.len() as u64 - 1;
    let limits = FormatLimits::try_new(config).unwrap();
    let mut reader = Cursor::new(FULL_SPATIAL_EXPECTED_LFCA);
    assert_eq!(
        crate::read_portable_object_known_length(
            &mut reader,
            FULL_SPATIAL_EXPECTED_LFCA.len() as u64,
            limits,
        ),
        Err(crate::PortableReadError::LimitExceeded {
            actual: FULL_SPATIAL_EXPECTED_LFCA.len() as u64,
            limit: FULL_SPATIAL_EXPECTED_LFCA.len() as u64 - 1,
        })
    );
    assert_eq!(reader.position(), 0);
}

#[test]
fn value_preflight_honors_a_reduced_identity_ascii_limit() {
    let mut config = FormatLimitConfig::HARD;
    config.max_identity_ascii_bytes = 1;
    let error = preflight_object_values(
        FULL_SPATIAL_EXPECTED_LFCA,
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::try_new(config).unwrap(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        FormatError::LimitExceeded {
            dimension: LimitDimension::IdentityAsciiBytes,
            actual,
            limit: 1,
        } if actual > 1
    ));
}
