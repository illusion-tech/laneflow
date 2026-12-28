use super::*;
use crate::{
    ParticipantClassReference as Class, RigidTwoAxleGeometryInput, RoadVehicleGeometryInput,
};
use laneflow_format::{FormatLimitConfig, RegistryCheckedRowView};
use laneflow_static_contract::{ExactByteLength, ParticipantClassId, VehicleProfileOrdinal};
use laneflow_static_network::{
    CheckedParticipantProfileSet, ProfileSetCheckError, ProfileSetExpectation,
};
use sha2::{Digest, Sha256};

const LIMITS: FormatLimits = FormatLimits::HARD;
const NS: &str = "fleet";
const TEXT: &str = r#"
authoring_namespace_id = "fleet"
[[vehicle_profiles]]
vehicle_profile_key = "car"
participant_class_namespace = "roads"
participant_class_key = "motor"
configuration = 1
length_meters = 4.5
desired_speed_meters_per_second = 20.0
min_gap_meters = 2.0
time_headway_seconds = 1.5
max_acceleration_meters_per_second_squared = 2.0
comfortable_deceleration_meters_per_second_squared = 3.0
emergency_deceleration_meters_per_second_squared = 6.0
wheelbase_m = 2.6
track_width_m = 1.5
reference_height_m = 0.3
rear_overhang_m = 0.9
width_m = 1.8
bottom_height_m = -0.2
top_height_m = 1.2
max_steering_angle_rad = 0.5
max_steering_rate_rad_s = 1.0
"#;

fn car(key: &str) -> VehicleProfileInput<'_> {
    VehicleProfileInput {
        vehicle_profile_key: key,
        participant_class: Class::imported("roads", "motor"),
        iidm: IidmVehicleProfileInput {
            length_meters: 4.5,
            desired_speed_meters_per_second: 20.,
            min_gap_meters: 2.,
            time_headway_seconds: 1.5,
            max_acceleration_meters_per_second_squared: 2.,
            comfortable_deceleration_meters_per_second_squared: 3.,
            emergency_deceleration_meters_per_second_squared: 6.,
        },
        geometry: RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput {
            wheelbase_m: 2.6,
            track_width_m: 1.5,
            reference_height_m: 0.3,
            rear_overhang_m: 0.9,
            width_m: 1.8,
            bottom_height_m: -0.2,
            top_height_m: 1.2,
            max_steering_angle_rad: 0.5,
            max_steering_rate_rad_s: 1.,
        }),
    }
}

fn compile(input: &[VehicleProfileInput<'_>]) -> CompiledProfileSet {
    compile_profile_set(NS, input, LIMITS).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn fixed_vectors_and_text_use_the_same_encoding() {
    let artifact = compile(&[car("car")]);
    assert_eq!(
        compile_profile_set_toml(TEXT, LIMITS).unwrap().bytes(),
        artifact.bytes()
    );
    let profiles = CheckedParticipantProfileSet::read(artifact.bytes(), LIMITS).unwrap();
    let p = profiles.get(VehicleProfileOrdinal::from_raw(0)).unwrap();
    assert_eq!(profiles.id(), artifact.id());
    assert_eq!(profiles.ordinal(p.id()).unwrap().raw(), 0);
    assert_eq!(p.length_mm(), 4500);
    assert_eq!(p.geometry().bottom_height_mm, -200);
    assert_eq!(
        p.class_id(),
        ParticipantClassId::from_untyped(
            derive_canonical_stable_id_v1(EntityKind::ParticipantClass, "roads", "motor").unwrap()
        )
    );
    assert_eq!(artifact.bytes().len(), 768);
    let checked = check_profile_set_input(artifact.bytes(), LIMITS).unwrap();
    assert_eq!(checked.byte_length().get(), 768);
    assert_eq!(checked.vehicles().row(0).unwrap().bytes().len(), 392);
    assert_eq!(
        hex(artifact.object_digest().as_bytes()),
        "42f326d491987ed1599d6f8461ec7047455ee02b123193d483722df48e64a9e7"
    );
    assert_eq!(
        hex(artifact.id().as_digest().as_bytes()),
        "88d17c01dbf173b13df9483710b586061b0bc06317cd06960362d55a0b6431e7"
    );
    assert_eq!(
        hex(p.content_digest().as_bytes()),
        "0f4d489a47477c5593e66f2d4be815421beeb8eaf3f83328b22ce02b85841187"
    );
    assert_eq!(
        hex(&p.id().into_untyped().into_bytes()),
        "5330c3bee6261b22169f0ce1a5f03a0d"
    );
    assert_eq!(
        hex(&p.class_id().into_untyped().into_bytes()),
        "76805b1a36adbf97b89d46d89f1aca0e"
    );
}

#[test]
fn empty_table_still_requires_a_namespace() {
    let artifact = compile(&[]);
    let read = CheckedParticipantProfileSet::read(artifact.bytes(), LIMITS).unwrap();
    assert!(read.profiles().is_empty());
    assert!(read.get(VehicleProfileOrdinal::from_raw(0)).is_none());
    let text = "authoring_namespace_id = 'fleet'\nvehicle_profiles = []";
    assert_eq!(
        compile_profile_set_toml(text, LIMITS).unwrap().bytes(),
        artifact.bytes()
    );
    assert!(compile_profile_set_toml("vehicle_profiles = []", LIMITS).is_err());
    assert!(compile_profile_set("", &[], LIMITS).is_err());
    assert_eq!(artifact.bytes().len(), 288);
    assert_eq!(
        hex(artifact.object_digest().as_bytes()),
        "90623dcc5bf6cc22e7e3e3c06906fa6832e49a323d03dcb55c68a3a91c06fc84"
    );
    assert_eq!(
        hex(artifact.id().as_digest().as_bytes()),
        "31c53cccb05685ec3284b1fce40f9dad2d3d0f6d8b95f15744272dece8f518d9"
    );
}

#[test]
fn same_id_can_move_but_editing_the_class_or_shape_changes_the_content() {
    let a = car("car");
    let b = car("van");
    let pair = compile(&[a, b]);
    let reordered = compile(&[b, a]);
    assert_eq!(pair.bytes(), reordered.bytes());
    let read = |artifact: CompiledProfileSet| {
        CheckedParticipantProfileSet::read(artifact.bytes(), LIMITS).unwrap()
    };
    let pair = read(pair);
    let second = &pair.profiles()[1];
    let mut source = [a, b]
        .into_iter()
        .find(|v| read(compile(&[*v])).profiles()[0].id() == second.id())
        .unwrap();
    let single = read(compile(&[source]));
    assert_ne!(pair.id(), single.id());
    assert_eq!(&single.profiles()[0], second);
    assert_eq!(single.ordinal(second.id()).unwrap().raw(), 0);
    assert_eq!(pair.ordinal(second.id()).unwrap().raw(), 1);
    assert!(single.ordinal(pair.profiles()[0].id()).is_none());
    source.participant_class = Class::local("motor");
    let changed = read(compile(&[source]));
    assert_eq!(changed.profiles()[0].id(), second.id());
    assert_ne!(
        changed.profiles()[0].content_digest(),
        second.content_digest()
    );
    source.iidm.length_meters += 0.1;
    let longer = read(compile(&[source]));
    assert_eq!(longer.profiles()[0].id(), second.id());
    assert_ne!(longer.id(), changed.id());
    assert_ne!(
        longer.profiles()[0].content_digest(),
        changed.profiles()[0].content_digest()
    );
}

#[test]
fn invalid_sources_fail_before_delivery() {
    let mut input = car("a");
    assert!(matches!(
        compile_profile_set(NS, &[input, input], LIMITS),
        Err(ProfileSetError::Duplicate(_))
    ));
    assert!(compile_profile_set(NS, &[car("bad key")], LIMITS).is_err());
    input.iidm.time_headway_seconds = f64::NAN;
    assert!(matches!(
        compile_profile_set(NS, &[input], LIMITS),
        Err(ProfileSetError::Iidm(0, _))
    ));
    let mut input = car("b");
    input.iidm.emergency_deceleration_meters_per_second_squared = 1.;
    assert!(matches!(
        compile_profile_set(NS, &[input], LIMITS),
        Err(ProfileSetError::Iidm(0, IidmError::DecelerationOrder))
    ));
    for invalid in [
        TEXT.replace("configuration = 1", "configuration = 2"),
        TEXT.replace("wheelbase_m = 2.6", "wheelbase_m = 4.4"),
        TEXT.replace("width_m = 1.8", "width_m = 0.0"),
        TEXT.replace("width_m = 1.8", "other = 1.8"),
        TEXT.replace("width_m = 1.8", ""),
    ] {
        assert!(compile_profile_set_toml(&invalid, LIMITS).is_err());
    }
}

#[test]
fn oversized_row_buffers_report_capacity_without_allocating() {
    assert!(matches!(
        row_buffer::<[Field<'static>; 12]>(usize::MAX),
        Err(ProfileSetError::Capacity)
    ));
}

#[test]
fn both_directions_honor_caller_limits() {
    let input = [car("car"), car("van")];
    let artifact = compile(&input);
    for config in [
        FormatLimitConfig {
            max_object_bytes: artifact.bytes().len() as u64 - 1,
            ..Default::default()
        },
        FormatLimitConfig {
            max_identity_ascii_bytes: 4,
            ..Default::default()
        },
        FormatLimitConfig {
            max_rows_per_chunk: 1,
            ..Default::default()
        },
    ] {
        let limits = FormatLimits::try_new(config).unwrap();
        assert!(compile_profile_set(NS, &input, limits).is_err());
        assert!(CheckedParticipantProfileSet::read(artifact.bytes(), limits).is_err());
    }
}

#[test]
fn attestation_uses_independent_expectations() {
    let artifact = compile(&[car("car"), car("van")]);
    let read = CheckedParticipantProfileSet::read(artifact.bytes(), LIMITS).unwrap();
    let expected = ProfileSetExpectation {
        length: ExactByteLength::new(artifact.bytes().len() as u64),
        digest: artifact.object_digest(),
        id: artifact.id(),
    };
    let attest = |e| read.attest(artifact.bytes(), e, LIMITS);
    let other = attest(expected).unwrap();
    assert_eq!(other.profiles(), read.profiles());
    assert!(!std::ptr::eq(other.profiles(), read.profiles()));
    assert!(matches!(
        attest(ProfileSetExpectation {
            length: ExactByteLength::new(1),
            ..expected
        }),
        Err(ProfileSetCheckError::SourceLength(..))
    ));
    assert!(matches!(
        attest(ProfileSetExpectation {
            digest: Sha256Digest::ZERO,
            ..expected
        }),
        Err(ProfileSetCheckError::SourceDigest(..))
    ));
    assert!(matches!(
        attest(ProfileSetExpectation {
            id: compile(&[]).id(),
            ..expected
        }),
        Err(ProfileSetCheckError::SourceId(..))
    ));
}

const KIND: PortableObjectKind = PortableObjectKind::ParticipantProfileSet;

fn location(bytes: &[u8], part: &[u8]) -> usize {
    part.as_ptr() as usize - bytes.as_ptr() as usize
}

fn header(bytes: &[u8]) -> RegistryCheckedRowView<'_> {
    laneflow_format::preflight_object_registry(bytes, KIND, LIMITS)
        .unwrap()
        .section(0)
        .unwrap()
        .table(0)
        .unwrap()
        .row(0)
        .unwrap()
}

fn refresh_chunk(bytes: &mut [u8], offset: usize) {
    crate::compiler::portable_fixture_tests::refresh_portable_chunk_digest_containing(
        bytes, KIND, offset,
    );
}

// 只给变异后的结构刷新封装与语义标识，确保非法行本身足以触发拒绝。
fn rehash(bytes: &mut [u8], offset: usize) {
    refresh_chunk(bytes, offset);
    let index = location(bytes, header(bytes).field_by_tag(3).unwrap().value_bytes());
    let table = laneflow_format::preflight_object_registry(bytes, KIND, LIMITS)
        .unwrap()
        .section(1)
        .unwrap()
        .table(0)
        .unwrap();
    let mut hash = Sha256::new()
        .chain_update(b"laneflow.participant-profile-set.v1\0")
        .chain_update([1, 0, 1, 0, 4, 0])
        .chain_update(table.row_count().to_le_bytes());
    for row in table.rows() {
        hash.update(row.bytes());
    }
    bytes[index..index + 32].copy_from_slice(&hash.finalize());
    refresh_chunk(bytes, index);
}

#[test]
fn independent_header_versions_and_corrupt_or_resealed_payloads_are_rejected() {
    let artifact = compile(&[car("car")]);
    let original = artifact.bytes();
    let reject = |bytes: &[u8]| assert!(check_profile_set_input(bytes, LIMITS).is_err());
    for offset in [4, 6, 7, 8] {
        let mut bytes = original.to_vec();
        bytes[offset] ^= 2;
        reject(&bytes);
    }
    for tag in 1..=3 {
        let offset = location(
            original,
            header(original).field_by_tag(tag).unwrap().value_bytes(),
        );
        let mut bytes = original.to_vec();
        bytes[offset] ^= 1;
        refresh_chunk(&mut bytes, offset);
        reject(&bytes);
    }
    let row = check_profile_set_input(original, LIMITS)
        .unwrap()
        .vehicles()
        .row(0)
        .unwrap();
    for tag in [1, 2, 4, 5, 7, 10, 11, 12] {
        let field = row.field_by_tag(tag).unwrap();
        let offset = location(original, field.value_bytes());
        let mut bytes = original.to_vec();
        match tag {
            1 | 2 | 12 => bytes[offset] ^= 1,
            4 | 5 => bytes[offset..offset + 4].fill(0),
            7 | 10 => bytes[offset..offset + 4].copy_from_slice(&0.25_f32.to_le_bytes()),
            11 => {
                let laneflow_format::RegistryCheckedFieldValue::RecordVector(v) =
                    field.value().unwrap()
                else {
                    panic!()
                };
                let rear = v
                    .rows()
                    .next()
                    .unwrap()
                    .field_by_tag(4)
                    .unwrap()
                    .value_bytes();
                let start = location(original, rear);
                bytes[start..start + 4].copy_from_slice(&4500_u32.to_le_bytes());
            }
            _ => unreachable!(),
        }
        reject(&bytes);
        refresh_chunk(&mut bytes, offset);
        reject(&bytes);
        rehash(&mut bytes, offset);
        // 正的时距为合法修改，只有对应的配置集标识改变后才能读回。
        if tag == 7 {
            assert_ne!(
                check_profile_set_input(&bytes, LIMITS).unwrap().id(),
                artifact.id()
            );
        } else {
            reject(&bytes);
        }
    }
    reject(&original[..original.len() - 1]);
}

#[test]
fn a_valid_set_hash_cannot_bless_duplicate_or_unsorted_rows() {
    let artifact = compile(&[car("van"), car("car")]);
    let original = artifact.bytes();
    let table = check_profile_set_input(original, LIMITS)
        .unwrap()
        .vehicles();
    let first = table.row(0).unwrap().bytes();
    let second = table.row(1).unwrap().bytes();
    let start = location(original, first);
    assert_eq!(first.len(), second.len());
    for duplicate in [true, false] {
        let mut bytes = original.to_vec();
        bytes[start..start + first.len()].copy_from_slice(second);
        if !duplicate {
            let next = location(original, second);
            bytes[next..next + second.len()].copy_from_slice(first);
        }
        rehash(&mut bytes, start);
        assert!(matches!(
            check_profile_set_input(&bytes, LIMITS),
            Err(FormatError::BindingMismatch { .. })
        ));
    }
}

fn check_geometry_diagnostic(
    original: &[u8],
    row: RegistryCheckedRowView<'_>,
    ordinal: u32,
    value: f32,
) {
    let laneflow_format::RegistryCheckedFieldValue::RecordVector(geometry) =
        row.field_by_tag(11).unwrap().value().unwrap()
    else {
        panic!("geometry record")
    };
    let angle = geometry
        .rows()
        .next()
        .unwrap()
        .field_by_tag(8)
        .unwrap()
        .value_bytes();
    let start = location(original, angle);
    let mut bytes = original.to_vec();
    bytes[start..start + 4].copy_from_slice(&value.to_le_bytes());
    refresh_chunk(&mut bytes, start);
    assert_eq!(
        check_profile_set_input(&bytes, LIMITS).unwrap_err(),
        FormatError::VehicleGeometry {
            profile: Some(ordinal),
            field: Some(8),
            class: laneflow_format::FormatErrorClass::NonCanonicalValue,
        }
    );
}

#[test]
fn invalid_steering_reports_profile_for_structural_and_semantic_errors() {
    let artifact = compile(&[car("first"), car("second")]);
    let checked = check_profile_set_input(artifact.bytes(), LIMITS).unwrap();
    for ordinal in [0, 1] {
        let row = checked.vehicles().row(ordinal).unwrap();
        for value in [-0.0, f32::INFINITY, f32::NAN, -0.25] {
            check_geometry_diagnostic(artifact.bytes(), row, ordinal, value);
        }
    }
}

#[test]
fn logical_digest_survives_reblocking_and_order_spans_physical_chunks() {
    // 单表超过 16 MiB，实际经过两块，所有键均等长便于在边界处替换整行。
    let keys: Vec<_> = (0..45_000).map(|i| format!("v{i:05}")).collect();
    let input: Vec<_> = keys.iter().map(|key| car(key)).collect();
    // 总行数超过单块预算，两个实际分块各自都在预算内。
    let limits = FormatLimits::try_new(FormatLimitConfig {
        max_rows_per_chunk: 44_999,
        ..Default::default()
    })
    .unwrap();
    let mut bytes = compile_profile_set(NS, &input, limits).unwrap().bytes;
    let checked = check_profile_set_input(&bytes, limits).unwrap();
    let table = checked.vehicles();
    assert_eq!(table.chunk_count(), 2);
    let boundary = table.chunk_first_logical_row(1).unwrap();
    assert!(boundary > 1 && boundary < table.row_count());
    check_geometry_diagnostic(&bytes, table.row(boundary).unwrap(), boundary, -0.0);
    // 独立实现按不同的行分组计算前像，绝不能把每块的表头或行数写入摘要。
    let mut hash = Sha256::new()
        .chain_update(b"laneflow.participant-profile-set.v1\0")
        .chain_update([1, 0, 1, 0, 4, 0])
        .chain_update(45_000_u32.to_le_bytes());
    let mut block = Vec::new();
    for (index, row) in table.rows().enumerate() {
        block.extend_from_slice(row.bytes());
        if index % 137 == 136 {
            hash.update(&block);
            block.clear();
        }
    }
    hash.update(&block);
    assert_eq!(hash.finalize()[..], checked.id().as_digest().as_bytes()[..]);
    let previous = table.row(boundary - 1).unwrap().bytes();
    let first = table.row(boundary).unwrap().bytes();
    let offset = location(&bytes, first);
    let start = location(&bytes, previous);
    let end = start + previous.len();
    bytes.copy_within(start..end, offset);
    rehash(&mut bytes, offset);
    assert!(matches!(
        check_profile_set_input(&bytes, LIMITS),
        Err(FormatError::BindingMismatch { .. })
    ));
}
