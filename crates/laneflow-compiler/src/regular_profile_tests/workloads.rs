//! 常规档的正式工作负载与操作资格回归（#1441）。
//!
//! 全程使用一万稳定实体常规档；政策边界、预算拒绝和失败复用由同目录的包内测试补充。
//! 必过检查按 ADR 0035 §6 分配各组执行的操作；十一组负载与分流密集负载的
//! 全部操作由 `Evidence` 每日执行。
//! 受控请求字节不等于进程内存，不采集墙钟性能。

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use laneflow_compiler as compiler_api;

use laneflow_compiler::{
    CompilationOutput, CompileProfile, Compiler, PortableDiffBase, PortableEmissionProvenance,
    PortablePublicationCandidate, check_portable_candidate, check_portable_policy_diff,
    check_portable_policy_sources, emit_portable_candidate, emit_portable_candidate_to_staging,
};
use laneflow_format::{
    FormatLimits, RegistryCheckedFieldValue, ValueCheckedObjectView, preflight_object_values,
};
use laneflow_static_contract::{
    CanonicalNetworkDimension, CanonicalNetworkUsage, EntityKind, PortableObjectKind, StableId128,
};

mod diverging;
mod workload;
use diverging::{DivergingVariant, FORKS, assemble_diverging_network};
use workload::{
    CANDIDATE_OPERATION_BYTES, REQUIRED_FULL_GROUPS, SHAPES, WorkloadShape, build_mixed_network,
};

struct StagingDirectory(PathBuf);

impl StagingDirectory {
    fn create(group: &str) -> Self {
        // 同一进程内，必过用例与每日用例可能同时执行同一组。
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "laneflow-regular-profile-{}-{}-{group}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn assert_released(&self) {
        assert_eq!(
            fs::read_dir(&self.0).unwrap().count(),
            0,
            "staging released"
        );
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        // 候选先释放文件 backing；这里只移除本测试创建的空目录。
        let _ = fs::remove_dir(&self.0);
    }
}

/// 一次发射的账本峰值，用于核对峰值最大的一组是否在必过检查中执行全部操作。
struct Peak {
    group: &'static str,
    operation: &'static str,
    file_backed: bool,
    bytes: u64,
}

const DIVERGING: &str = "diverging-dense";
/// 分流密集负载的车道边：每个分流点的一条进口和三条分支。
const DIVERGING_EDGES: u32 = FORKS * 4;
/// 车道边之外，另有两个参与者类别和一个坐标系。
const DIVERGING_ENTITIES: u32 = DIVERGING_EDGES + 3;
/// 三条分支两两成对，每对两个方向。
const DIVERGING_ROWS: u32 = FORKS * 6;
const OPERATIONS: [&str; 5] = ["genesis", "self", "changed", "reordered", "disjoint"];

struct Expected {
    name: &'static str,
    shape: WorkloadShape,
    usage: CanonicalNetworkUsage,
    lir_records: u64,
    source_bytes: u64,
    disjoint_source_bytes: u64,
    signal_states: u64,
    lane_geometries: u32,
}

const JOINT: WorkloadShape = WorkloadShape::for_stable_entities(10_000, 32, 65);

macro_rules! workload_tests {
    ($($case:ident => $expected:expr),+ $(,)?) => {
        $(
            mod $case {
                use super::*;

                pub(super) const EXPECTED: Expected = $expected;

                #[test]
                fn publishes_candidates() {
                    check_workload(&EXPECTED, REQUIRED_FULL_GROUPS.contains(&EXPECTED.name));
                }
            }
        )+

        const GROUPS: [&Expected; 11] = [$(&$case::EXPECTED),+];
    };
}

workload_tests! {
    mixed => Expected {
        name: "mixed",
        shape: WorkloadShape::for_stable_entities(10_000, 2, 2),
        usage: CanonicalNetworkUsage::new(10_000, 822, 399, 14_168, 2_682, 0),
        lir_records: 28_904,
        source_bytes: 1_615_872,
        disjoint_source_bytes: 1_709_570,
        signal_states: 1_596,
        lane_geometries: 1_269,
    },
    signal_dense => Expected {
        name: "signal-dense",
        shape: WorkloadShape::for_stable_entities(10_000, 32, 2),
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 3_920, 0),
        lir_records: 90_978,
        source_bytes: 5_323_848,
        disjoint_source_bytes: 5_762_756,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    geometry_dense => Expected {
        name: "geometry-dense",
        shape: WorkloadShape::for_stable_entities(10_000, 2, 65),
        usage: CanonicalNetworkUsage::new(10_000, 822, 399, 14_168, 78_093, 0),
        lir_records: 179_726,
        source_bytes: 2_520_804,
        disjoint_source_bytes: 2_614_502,
        signal_states: 1_596,
        lane_geometries: 1_269,
    },
    joint => Expected {
        name: "joint",
        shape: JOINT,
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 118_263, 0),
        lir_records: 319_664,
        source_bytes: 6_695_964,
        disjoint_source_bytes: 7_134_872,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    partitioned => Expected {
        name: "partitioned",
        shape: WorkloadShape {
            source_partitions: 16,
            ..JOINT
        },
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 118_263, 0),
        lir_records: 319_664,
        source_bytes: 6_971_490,
        disjoint_source_bytes: 7_410_578,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    long_documents => Expected {
        name: "long-documents",
        shape: WorkloadShape {
            long_documents: true,
            ..JOINT
        },
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 118_263, 0),
        lir_records: 319_664,
        source_bytes: 6_697_973,
        disjoint_source_bytes: 7_136_881,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    curved => Expected {
        name: "curved",
        shape: WorkloadShape {
            curved: true,
            ..JOINT
        },
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 128_511, 0),
        lir_records: 335_600,
        source_bytes: 6_705_780,
        disjoint_source_bytes: 7_144_688,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    combined => Expected {
        name: "combined",
        shape: WorkloadShape {
            source_partitions: 16,
            long_documents: true,
            curved: true,
            ..JOINT
        },
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 128_511, 0),
        lir_records: 335_600,
        source_bytes: 6_998_135,
        disjoint_source_bytes: 7_437_223,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    policy => Expected {
        name: "policy",
        shape: SHAPES[8].1,
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 118_263, 0),
        lir_records: 380_733,
        source_bytes: 7_771_560,
        disjoint_source_bytes: 8_231_948,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    sources => Expected {
        name: "sources",
        shape: SHAPES[9].1,
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 118_263, 0),
        lir_records: 319_664,
        source_bytes: 6_811_740,
        disjoint_source_bytes: 7_250_648,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
    all => Expected {
        name: "all",
        shape: SHAPES[10].1,
        usage: CanonicalNetworkUsage::new(10_000, 1_784, 55, 71_773, 128_511, 0),
        lir_records: 396_669,
        source_bytes: 8_311_299,
        disjoint_source_bytes: 8_771_867,
        signal_states: 56_320,
        lane_geometries: 1_888,
    },
}

fn compile_case(expected: &Expected, shape: WorkloadShape) -> CompilationOutput {
    let unit = build_mixed_network(shape, false);
    assert_eq!(unit.module_count(), shape.source_partitions as usize + 2);
    assert_eq!(
        unit.source_document_count(),
        shape.source_partitions as usize + 2
    );
    assert_eq!(
        unit.module_descriptors()
            .map(|module| module.imports().len())
            .sum::<usize>(),
        shape.source_partitions as usize + 1
    );
    let source_bytes: u64 = unit
        .source_document_descriptors()
        .map(|document| u64::from(document.source_record_byte_len()))
        .sum();
    assert_eq!(
        source_bytes,
        if shape.disjoint {
            expected.disjoint_source_bytes
        } else {
            expected.source_bytes
        }
    );
    let output = Compiler::new()
        .compile(unit)
        .unwrap_or_else(|diagnostics| panic!("{}: {diagnostics}", expected.name));
    assert_eq!(output.lir().canonical_network_usage(), expected.usage);
    assert_eq!(output.metrics().lir_record_count(), expected.lir_records);
    assert!(output.metrics().compiler_controlled_peak_bytes() <= CANDIDATE_OPERATION_BYTES);
    println!(
        "regular-profile case={} shape={shape:?} source_bytes={source_bytes} usage={:?} lir_records={} compile_peak={}",
        expected.name,
        expected.usage,
        expected.lir_records,
        output.metrics().compiler_controlled_peak_bytes()
    );
    output
}

fn artifact_view(candidate: &PortablePublicationCandidate) -> ValueCheckedObjectView<'_> {
    preflight_object_values(
        candidate.canonical_artifact().bytes(),
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .unwrap()
}

fn identities(view: ValueCheckedObjectView<'_>) -> BTreeSet<StableId128> {
    view.registry_view()
        .section(1)
        .unwrap()
        .table(0)
        .unwrap()
        .rows()
        .map(|row| match row.field_by_tag(3).unwrap().value().unwrap() {
            RegistryCheckedFieldValue::StableId128(value) => value,
            _ => panic!("identity field type"),
        })
        .collect()
}

fn assert_role_coverage(candidate: &PortablePublicationCandidate, expected: &Expected) {
    let view = artifact_view(candidate).registry_view();
    let phase_ordinal = EntityKind::ALL
        .iter()
        .position(|kind| *kind == EntityKind::SignalPhase)
        .unwrap();
    let states: u64 = view
        .section(2)
        .unwrap()
        .table(phase_ordinal as u32)
        .unwrap()
        .rows()
        .map(|row| match row.field_by_tag(5).unwrap().value().unwrap() {
            RegistryCheckedFieldValue::RecordVector(values) => u64::from(values.len()),
            _ => panic!("signal states field type"),
        })
        .sum();
    assert_eq!(states, expected.signal_states, "role 19");
    let spatial = view.section(4).unwrap();
    assert_eq!(
        spatial.table(1).unwrap().row_count(),
        expected.lane_geometries,
        "role 28"
    );
    assert_eq!(spatial.table(2).unwrap().row_count(), 48, "role 29");
    assert_eq!(spatial.table(3).unwrap().row_count(), 12, "role 32");
}

fn diff_rows(candidate: &PortablePublicationCandidate, section: u32) -> u32 {
    preflight_object_values(
        candidate.semantic_diff().bytes(),
        PortableObjectKind::SemanticDiff,
        FormatLimits::HARD,
    )
    .unwrap()
    .registry_view()
    .section(section)
    .unwrap()
    .table(0)
    .unwrap()
    .row_count()
}

fn assert_same_objects(left: &PortablePublicationCandidate, right: &PortablePublicationCandidate) {
    assert_eq!(
        left.canonical_artifact().bytes(),
        right.canonical_artifact().bytes()
    );
    assert_eq!(left.source_map().bytes(), right.source_map().bytes());
    assert_eq!(left.semantic_diff().bytes(), right.semantic_diff().bytes());
}

fn emit_and_check(
    group: &str,
    operation: &str,
    output: &CompilationOutput,
    base: PortableDiffBase<'_>,
    staging: Option<&Path>,
) -> PortablePublicationCandidate {
    let provenance = PortableEmissionProvenance::try_new("regular-profile-candidate").unwrap();
    let candidate = match staging {
        Some(directory) => emit_portable_candidate_to_staging(
            output,
            &provenance,
            FormatLimits::HARD,
            base,
            directory,
        ),
        None => emit_portable_candidate(output, &provenance, FormatLimits::HARD, base),
    }
    .unwrap();
    let report = candidate.resource_report();
    assert!(report.peak_live_bytes() <= CANDIDATE_OPERATION_BYTES);
    check_portable_policy_sources(
        candidate.canonical_artifact().bytes(),
        output.source_map_input(),
        candidate.source_map().bytes(),
        FormatLimits::HARD,
        CompileProfile::single_network_10k_stable_entities().consumer_policy(),
    )
    .unwrap();
    check_portable_policy_diff(
        base,
        candidate.canonical_artifact().bytes(),
        candidate.semantic_diff().bytes(),
        FormatLimits::HARD,
        CompileProfile::single_network_10k_stable_entities().consumer_policy(),
    )
    .unwrap();
    println!(
        "regular-profile case={} operation={operation} file_backed={} emission_peak={} diff_peak={} lfca_bytes={} lfsm_bytes={} lfsd_bytes={}",
        group,
        staging.is_some(),
        report.peak_live_bytes(),
        report.diff_emission_peak_bytes(),
        candidate.canonical_artifact().byte_length().get(),
        candidate.source_map().byte_length().get(),
        candidate.semantic_diff().byte_length().get()
    );
    candidate
}

/// 对同一目标分别做内存与文件发射，核对两者逐字节相同，并记录各自的账本峰值。
fn emit_both(
    group: &'static str,
    operation: &'static str,
    output: &CompilationOutput,
    base: PortableDiffBase<'_>,
    staging: &StagingDirectory,
    peaks: &mut Vec<Peak>,
) -> [PortablePublicationCandidate; 2] {
    let candidates = [None, Some(staging.0.as_path())].map(|directory| {
        let candidate = emit_and_check(group, operation, output, base, directory);
        peaks.push(Peak {
            group,
            operation,
            file_backed: directory.is_some(),
            bytes: candidate.resource_report().peak_live_bytes(),
        });
        candidate
    });
    assert_same_objects(&candidates[0], &candidates[1]);
    candidates
}

/// 每组都执行编译与 Genesis；`all_operations` 为真时再执行其余四类差异操作。
fn check_workload(expected: &Expected, all_operations: bool) -> Vec<Peak> {
    let staging = StagingDirectory::create(expected.name);
    let mut peaks = Vec::new();
    let output = compile_case(expected, expected.shape);
    let [base, file] = emit_both(
        expected.name,
        "genesis",
        &output,
        PortableDiffBase::Genesis,
        &staging,
        &mut peaks,
    );
    assert_role_coverage(&base, expected);
    check_portable_candidate(file, FormatLimits::HARD).unwrap();
    assert_eq!(identities(artifact_view(&base)).len(), 10_000);
    if all_operations {
        check_workload_diffs(expected, output, &base, &staging, &mut peaks);
    }
    check_portable_candidate(base, FormatLimits::HARD).unwrap();
    staging.assert_released();
    peaks
}

fn check_workload_diffs(
    expected: &Expected,
    output: CompilationOutput,
    base: &PortablePublicationCandidate,
    staging: &StagingDirectory,
    peaks: &mut Vec<Peak>,
) {
    let shape = expected.shape;
    let base_view = artifact_view(base);
    let base_identities = identities(base_view);
    for candidate in emit_both(
        expected.name,
        "self",
        &output,
        PortableDiffBase::Artifact(base_view),
        staging,
        peaks,
    ) {
        assert_role_coverage(&candidate, expected);
        for section in 1..=6 {
            assert_eq!(diff_rows(&candidate, section), 0, "self diff");
        }
        check_portable_candidate(candidate, FormatLimits::HARD).unwrap();
    }
    if expected.name == "mixed" {
        let permuted = Compiler::new()
            .compile(build_mixed_network(shape, true))
            .unwrap();
        assert_eq!(permuted.lir().canonical_network_usage(), expected.usage);
        assert_eq!(
            permuted.metrics().semantic_fingerprint(),
            output.metrics().semantic_fingerprint()
        );
        let candidate = emit_and_check(
            expected.name,
            "source-permuted",
            &permuted,
            PortableDiffBase::Genesis,
            None,
        );
        assert_role_coverage(&candidate, expected);
        assert_eq!(base.network_revision(), candidate.network_revision());
        assert_ne!(
            base.source_collection_digest(),
            candidate.source_collection_digest()
        );
        check_portable_candidate(candidate, FormatLimits::HARD).unwrap();
    }
    drop(output);
    for (operation, variant) in [
        (
            "changed",
            WorkloadShape {
                changed: true,
                ..shape
            },
        ),
        (
            "reordered",
            WorkloadShape {
                reordered: true,
                ..shape
            },
        ),
        (
            "disjoint",
            WorkloadShape {
                disjoint: true,
                ..shape
            },
        ),
    ] {
        let output = compile_case(expected, variant);
        for candidate in emit_both(
            expected.name,
            operation,
            &output,
            PortableDiffBase::Artifact(base_view),
            staging,
            peaks,
        ) {
            assert_role_coverage(&candidate, expected);
            let target_identities = identities(artifact_view(&candidate));
            if variant.disjoint {
                assert!(base_identities.is_disjoint(&target_identities));
                assert_eq!(
                    diff_rows(&candidate, 1),
                    20_000,
                    "all entities removed and added"
                );
            } else {
                assert_eq!(base_identities, target_identities);
                assert_ne!(base.network_revision(), candidate.network_revision());
                if variant.changed {
                    assert_eq!(
                        diff_rows(&candidate, 1),
                        shape.synthetic_tiles,
                        "entry speed modifications"
                    );
                    let changes = preflight_object_values(
                        candidate.semantic_diff().bytes(),
                        PortableObjectKind::SemanticDiff,
                        FormatLimits::HARD,
                    )
                    .unwrap();
                    for row in changes
                        .registry_view()
                        .section(1)
                        .unwrap()
                        .table(0)
                        .unwrap()
                        .rows()
                    {
                        assert!(
                            matches!(
                                row.field_by_tag(1).unwrap().value().unwrap(),
                                RegistryCheckedFieldValue::U8(2)
                            ),
                            "only entity modifications"
                        );
                    }
                    assert!(diff_rows(&candidate, 3) > 0, "geometry changes");
                    assert!(diff_rows(&candidate, 4) > 0, "static rule changes");
                } else {
                    assert_eq!(diff_rows(&candidate, 1), 0, "entity values preserved");
                    assert!(diff_rows(&candidate, 2) > 0, "ordered relation changes");
                    assert_eq!(diff_rows(&candidate, 3), 0, "geometry preserved");
                }
            }
            check_portable_candidate(candidate, FormatLimits::HARD).unwrap();
        }
    }
}

fn compile_diverging(variant: DivergingVariant) -> CompilationOutput {
    let unit = assemble_diverging_network(
        variant,
        CompileProfile::single_network_10k_stable_entities(),
    )
    .build()
    .unwrap();
    let output = Compiler::new()
        .compile(unit)
        .unwrap_or_else(|diagnostics| panic!("{variant:?}: {diagnostics}"));
    let usage = output.lir().canonical_network_usage();
    assert_eq!(
        usage.get(CanonicalNetworkDimension::DivergingBranchCount),
        u64::from(DIVERGING_ROWS)
    );
    assert_eq!(
        usage.get(CanonicalNetworkDimension::StableEntityCount),
        u64::from(DIVERGING_ENTITIES)
    );
    assert!(output.metrics().compiler_controlled_peak_bytes() <= CANDIDATE_OPERATION_BYTES);
    output
}

fn check_diverging_workload() -> Vec<Peak> {
    let staging = StagingDirectory::create(DIVERGING);
    let mut peaks = Vec::new();
    let [base, file] = emit_both(
        DIVERGING,
        "genesis",
        &compile_diverging(DivergingVariant::Base),
        PortableDiffBase::Genesis,
        &staging,
        &mut peaks,
    );
    check_portable_candidate(file, FormatLimits::HARD).unwrap();
    let base_view = artifact_view(&base);
    let base_identities = identities(base_view);
    assert_eq!(base_identities.len(), DIVERGING_ENTITIES as usize);
    for (operation, variant) in OPERATIONS[1..].iter().zip(DivergingVariant::ALL) {
        // 依次为实体、关系、几何、静态规则和其后两节的变更行数。
        let rows = match variant {
            DivergingVariant::Base => [0; 6],
            DivergingVariant::Changed => [DIVERGING_EDGES, 0, DIVERGING_EDGES, 0, 0, 0],
            // 每个分流点有两条连接各删去、新增一次，两条分支的几何随之移动。
            DivergingVariant::Reconnected => [0, FORKS * 4, FORKS * 2, 0, 0, 0],
            // 关系为每个分流点的三条连接，以及两个参与者类别间的继承。
            DivergingVariant::Disjoint => [
                DIVERGING_ENTITIES * 2,
                (FORKS * 3 + 1) * 2,
                DIVERGING_EDGES * 2,
                0,
                0,
                0,
            ],
        };
        for candidate in emit_both(
            DIVERGING,
            operation,
            &compile_diverging(variant),
            PortableDiffBase::Artifact(base_view),
            &staging,
            &mut peaks,
        ) {
            assert_eq!(
                [1, 2, 3, 4, 5, 6].map(|section| diff_rows(&candidate, section)),
                rows,
                "{operation}"
            );
            let target_identities = identities(artifact_view(&candidate));
            if variant == DivergingVariant::Disjoint {
                assert!(base_identities.is_disjoint(&target_identities));
            } else {
                assert_eq!(base_identities, target_identities);
            }
            assert_eq!(
                base.network_revision() == candidate.network_revision(),
                variant == DivergingVariant::Base
            );
            check_portable_candidate(candidate, FormatLimits::HARD).unwrap();
        }
    }
    check_portable_candidate(base, FormatLimits::HARD).unwrap();
    staging.assert_released();
    peaks
}

mod diverging_dense {
    #[test]
    fn publishes_candidates() {
        super::check_diverging_workload();
    }
}

#[test]
fn groups_match_the_registered_shapes() {
    assert_eq!(GROUPS.map(|group| (group.name, group.shape)), SHAPES);
}

/// 负载、登记值、操作资源预算、分配计划或账本的变更可能改变峰值时，也用本测试重新核对。
#[test]
#[ignore = "十一组负载与分流密集负载的完整场景，由 evidence.yml 每日运行（#1956）"]
fn all_groups_run_every_operation_and_peak_owners_run_in_required_checks() {
    // 逐组执行：个别机器上，多组同时写暂存文件会读回错误内容（#794）。
    let mut peaks = check_diverging_workload();
    for expected in GROUPS {
        peaks.extend(check_workload(expected, true));
    }
    let mut uncovered = Vec::new();
    for operation in OPERATIONS {
        for file_backed in [false, true] {
            let mut row: Vec<_> = peaks
                .iter()
                .filter(|peak| peak.operation == operation && peak.file_backed == file_backed)
                .collect();
            assert_eq!(row.len(), GROUPS.len() + 1);
            row.sort_by_key(|peak| std::cmp::Reverse(peak.bytes));
            for peak in &row {
                println!(
                    "regular-profile peak operation={operation} file_backed={file_backed} case={} bytes={}",
                    peak.group, peak.bytes
                );
            }
            let covered = row
                .iter()
                .take_while(|peak| peak.bytes == row[0].bytes)
                .any(|peak| peak.group == DIVERGING || REQUIRED_FULL_GROUPS.contains(&peak.group));
            if !covered {
                uncovered.push((operation, file_backed, row[0].group));
            }
        }
    }
    assert!(
        uncovered.is_empty(),
        "这些操作与发射方式中，峰值最大的一组没有在必过检查中执行全部操作（操作，文件发射，负载组）：{uncovered:?}"
    );
}

#[test]
fn regular_profile_source_metadata_preserves_canonical_usage_and_revision() {
    let ordinary = &joint::EXPECTED;
    let long_documents = &long_documents::EXPECTED;
    let output = compile_case(ordinary, ordinary.shape);
    let longer = compile_case(long_documents, long_documents.shape);
    assert_eq!(
        output.metrics().semantic_fingerprint(),
        longer.metrics().semantic_fingerprint()
    );
    let base = emit_and_check(
        ordinary.name,
        "metadata-base",
        &output,
        PortableDiffBase::Genesis,
        None,
    );
    assert_role_coverage(&base, ordinary);
    let changed = emit_and_check(
        long_documents.name,
        "long-documents",
        &longer,
        PortableDiffBase::Genesis,
        None,
    );
    assert_role_coverage(&changed, long_documents);
    assert_eq!(base.network_revision(), changed.network_revision());
    assert_ne!(
        base.source_collection_digest(),
        changed.source_collection_digest()
    );
    assert!(changed.source_map().byte_length().get() > base.source_map().byte_length().get());
    assert_eq!(
        identities(artifact_view(&base)),
        identities(artifact_view(&changed))
    );

    let sources = &sources::EXPECTED;
    let contributions = compile_case(sources, sources.shape);
    assert_eq!(
        output.metrics().semantic_fingerprint(),
        contributions.metrics().semantic_fingerprint()
    );
    let extra_sources = emit_and_check(
        sources.name,
        "contributing-sources",
        &contributions,
        PortableDiffBase::Genesis,
        None,
    );
    assert_role_coverage(&extra_sources, sources);
    assert_eq!(base.network_revision(), extra_sources.network_revision());
    assert_ne!(
        base.source_collection_digest(),
        extra_sources.source_collection_digest()
    );
    assert!(extra_sources.source_map().byte_length().get() > base.source_map().byte_length().get());
    assert_eq!(
        identities(artifact_view(&base)),
        identities(artifact_view(&extra_sources))
    );

    let provenance = PortableEmissionProvenance::try_new("p".repeat(128)).unwrap();
    let different_provenance = emit_portable_candidate(
        &output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .unwrap();
    assert!(different_provenance.resource_report().peak_live_bytes() <= CANDIDATE_OPERATION_BYTES);
    assert_eq!(
        base.network_revision(),
        different_provenance.network_revision()
    );
    assert_eq!(
        base.source_collection_digest(),
        different_provenance.source_collection_digest()
    );
    assert!(
        different_provenance
            .canonical_artifact()
            .byte_length()
            .get()
            > base.canonical_artifact().byte_length().get()
    );
    assert_role_coverage(&different_provenance, ordinary);
    for candidate in [base, changed, extra_sources, different_provenance] {
        check_portable_candidate(candidate, FormatLimits::HARD).unwrap();
    }
}

#[test]
fn road_editing_document_key_boundary_precedes_profile_admission() {
    use laneflow_compiler::{SourceTextViolation, road_editing::RoadEditingModuleInput};
    let document = "d".repeat(53);
    assert!(RoadEditingModuleInput::try_new(&document, &[], None).is_ok());
    let overlong = "d".repeat(54);
    let error = RoadEditingModuleInput::try_new(&overlong, &[], None).unwrap_err();
    assert_eq!(
        error.violation(),
        SourceTextViolation::TooLong {
            limit: 53,
            observed: 54
        }
    );
}
