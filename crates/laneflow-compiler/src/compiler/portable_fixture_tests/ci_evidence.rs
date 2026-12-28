use std::{
    collections::hash_map::RandomState,
    fs::{self, OpenOptions},
    hash::{BuildHasher, Hasher},
    io::Write,
    path::Path,
};

use laneflow_format::{FormatLimits, check_post_emission_bundle};

use crate::{
    PortableObjectCandidate, PortablePublicationCandidate, PortablePublicationProvenance,
    PortablePublisherKind,
};

use super::{
    full_spatial_portable_fixture_candidate, lfca_variants::min_headless_portable_fixture_candidate,
};

const EVIDENCE_DIRECTORY_ENV: &str = "LANEFLOW_PORTABLE_EVIDENCE_DIR";
const ALLOCATION_PERTURBATION_ENV: &str = "LANEFLOW_PORTABLE_ALLOCATION_PERTURBATION_BYTES";
const WORKLOADS: [PortableExactByteWorkload; 2] = [
    PortableExactByteWorkload {
        id: "min-headless",
        build: min_headless_portable_fixture_candidate,
    },
    PortableExactByteWorkload {
        id: "full-spatial",
        build: full_spatial_portable_fixture_candidate,
    },
];

#[derive(Clone, Copy)]
struct PortableExactByteWorkload {
    id: &'static str,
    build: fn() -> PortablePublicationCandidate,
}

/// 只由跨平台 CI 显式调用；普通测试不会写出证据文件。
#[test]
#[ignore = "exports production portable exact-byte evidence for cross-platform CI"]
fn portable_exact_bytes_ci_evidence() {
    let output_directory = std::env::var_os(EVIDENCE_DIRECTORY_ENV)
        .map(std::path::PathBuf::from)
        .expect("cross-platform CI must provide a fresh evidence directory");
    fs::create_dir(&output_directory).expect("evidence directory must not already exist");

    let perturbation_bytes = std::env::var(ALLOCATION_PERTURBATION_ENV)
        .expect("cross-platform CI must select an allocation perturbation")
        .parse::<usize>()
        .expect("allocation perturbation must be a usize");
    assert!((4_096..=1_048_576).contains(&perturbation_bytes));
    let allocation_perturbation = vec![0xa5_u8; perturbation_bytes].into_boxed_slice();

    let objects_directory = output_directory.join("objects");
    fs::create_dir(&objects_directory).expect("objects evidence directory must be new");
    for workload in WORKLOADS {
        export_workload(&objects_directory, workload);
    }

    // LFPS 与路网发布描述符独立。每个进程重新编制，核对检入向量，并随 objects 目录跨平台逐字节比较。
    let profiles = super::full_spatial_profiles();
    assert_eq!(profiles.bytes(), super::full_spatial_profiles().bytes());
    assert_eq!(
        profiles.bytes(),
        include_bytes!("../../../tests/fixtures/portable/lfca-world-policies/full-spatial.lfps")
    );
    write_new(
        &objects_directory.join("full-spatial/actual.lfps"),
        profiles.bytes(),
    );

    let random_state = RandomState::new();
    let mut hash_canary = random_state.build_hasher();
    hash_canary.write(b"laneflow-portable-exact-bytes-ci-v1");
    let process_canary = format!(
        "hash-sample={:016x}\nallocation-perturbation-bytes={perturbation_bytes}\nallocation-canary={:p}\n",
        hash_canary.finish(),
        allocation_perturbation.as_ptr(),
    );
    write_new(
        &output_directory.join("process-canary.txt"),
        process_canary.as_bytes(),
    );
}

fn export_workload(output_directory: &Path, workload: PortableExactByteWorkload) {
    let workload_directory = output_directory.join(workload.id);
    fs::create_dir(&workload_directory).expect("workload evidence directory must be new");

    // 两次完整编译各自创建新的标准库 HashMap random state。相同进程内先证明 exact bytes
    // 不依赖这些随机查找表，再由 workflow 在两个独立进程和两个 OS 之间比较实际文件。
    let first = (workload.build)();
    let repeated = (workload.build)();
    assert_same_candidate(&first, &repeated);
    let first_lfcp = build_lfcp(&first);
    let repeated_lfcp = build_lfcp(&repeated);
    assert_same_object(&first_lfcp, &repeated_lfcp);

    write_new(
        &workload_directory.join("actual.lfca"),
        first.canonical_artifact().bytes(),
    );
    write_new(
        &workload_directory.join("actual.lfsm"),
        first.source_map().bytes(),
    );
    write_new(
        &workload_directory.join("actual.lfsd"),
        first.semantic_diff().bytes(),
    );
    write_new(&workload_directory.join("actual.lfcp"), first_lfcp.bytes());

    let bindings = format!(
        "workload={}\nsupported-worker-count=1\nnetwork-revision={}\nLFCA length={} {}\nLFSM length={} {}\nLFSD length={} {}\nLFCP length={} {}\n",
        workload.id,
        hex_lower(first.network_revision().into_digest().into_bytes()),
        first.canonical_artifact().byte_length().get(),
        first.canonical_artifact().object_key(),
        first.source_map().byte_length().get(),
        first.source_map().object_key(),
        first.semantic_diff().byte_length().get(),
        first.semantic_diff().object_key(),
        first_lfcp.byte_length().get(),
        first_lfcp.object_key(),
    );
    write_new(
        &workload_directory.join("bindings.txt"),
        bindings.as_bytes(),
    );
}

fn build_lfcp(candidate: &PortablePublicationCandidate) -> PortableObjectCandidate {
    let checked = check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .unwrap();
    let provenance = PortablePublicationProvenance::new(
        PortablePublisherKind::ReleaseService,
        "laneflow-publisher-fixture-v2",
        Some("controlled-build".into()),
        Some("2026-08-18T00:00:00Z".into()),
    );
    crate::portable_publication::build_lfcp(&checked, &provenance, FormatLimits::HARD).unwrap()
}

fn assert_same_candidate(
    first: &PortablePublicationCandidate,
    repeated: &PortablePublicationCandidate,
) {
    assert_eq!(first.network_revision(), repeated.network_revision());
    for (left, right) in [
        (first.canonical_artifact(), repeated.canonical_artifact()),
        (first.source_map(), repeated.source_map()),
        (first.semantic_diff(), repeated.semantic_diff()),
    ] {
        assert_same_object(left, right);
    }
}

fn assert_same_object(first: &PortableObjectCandidate, repeated: &PortableObjectCandidate) {
    assert_eq!(first.bytes(), repeated.bytes());
    assert_eq!(first.digest(), repeated.digest());
    assert_eq!(first.byte_length(), repeated.byte_length());
    assert_eq!(first.object_key(), repeated.object_key());
}

fn write_new(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap_or_else(|error| panic!("failed to create {}: {error}", path.display()));
    file.write_all(bytes)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
    file.flush()
        .unwrap_or_else(|error| panic!("failed to flush {}: {error}", path.display()));
}

fn hex_lower(bytes: [u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(64);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}
