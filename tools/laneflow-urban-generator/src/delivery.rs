use std::alloc::System;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::verified_write;

use laneflow_compiler::{
    CompilationOutput, CompileProfile, PortableDiffBase, PortableEmissionError,
    PortableEmissionProvenance, PortablePublicationCandidate, check_portable_candidate,
    emit_portable_candidate_to_staging,
};
use laneflow_format::{
    FormatErrorClass, FormatLimits, RegistryCheckedFieldValue, ValueCheckedObjectView,
};
use laneflow_static_contract::{
    EntityKind, PortableFieldType, PortableObjectKind, portable_object_schema,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    build_shared_network_revision,
};
use serde::Serialize;
use stats_alloc::{Stats, StatsAlloc};

use crate::{
    Error, Result, Scale, UrbanConfig, catalog, compile_source, generate_source, source, validation,
};

#[derive(Debug, Serialize)]
pub struct TableCount {
    pub section: String,
    pub table: String,
    pub rows: u32,
    pub chunks: u32,
    pub max_chunk_rows: u32,
    pub max_chunk_bytes: u64,
    pub nested_rows: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize)]
pub struct FileDigest {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub manifest_version: u32,
    pub generator: String,
    pub scale: String,
    pub cells: usize,
    pub tiles: u32,
    pub tile_columns: u32,
    pub nominal_individuals: u32,
    pub fixed_step_ms: u64,
    pub compile_limits: String,
    pub format_limits: String,
    pub shared_build_limits: BTreeMap<String, u64>,
    pub network_revision: String,
    pub files: BTreeMap<String, FileDigest>,
    pub source_declarations: BTreeMap<String, u64>,
    pub source_references: BTreeMap<String, u64>,
    pub source_import_edges: Vec<String>,
    pub lir_counts: BTreeMap<String, u64>,
    pub lfca_tables: Vec<TableCount>,
    pub lfsm_tables: Vec<TableCount>,
    pub lir_logical_records: u64,
    pub compiler_output_logical_bytes: u64,
    pub compiler_controlled_peak_bytes: u64,
    pub shared_headless_retained_bytes: u64,
    pub shared_spatial_retained_bytes: u64,
    pub resolved_policy_gate_rows: u64,
    pub resolved_policy_stream_rows: u64,
    pub hir_mir_counts: String,
    pub lane_length_mm: u64,
    pub road_alignment_length_mm: u64,
    pub bounds_min_meters: [f32; 3],
    pub bounds_max_meters: [f32; 3],
    pub installed_entities: BTreeMap<String, u32>,
    pub route_categories: BTreeMap<String, u64>,
    pub route_edge_occurrences: u64,
    pub route_conflict_occurrences: u64,
    pub appearance_catalog: String,
    pub parking_capacity_by_tile: BTreeMap<String, u64>,
    pub checks: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Measurements {
    phases: BTreeMap<String, PhaseMeasurement>,
    /// 写出读回失配后的重新写出次数（#1036）；`emit` 阶段计时含全部尝试。
    emission_rewrites: u32,
    memory_note: String,
}

#[derive(Serialize)]
struct PhaseMeasurement {
    elapsed_ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    allocation_calls: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allocated_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested_live_delta_bytes: Option<i128>,
}

struct Recorder<'a> {
    allocator: Option<&'a StatsAlloc<System>>,
    start: Instant,
    heap_start: Option<Stats>,
    phases: BTreeMap<String, PhaseMeasurement>,
}

impl<'a> Recorder<'a> {
    fn new(allocator: Option<&'a StatsAlloc<System>>) -> Self {
        Self {
            allocator,
            start: Instant::now(),
            heap_start: allocator.map(StatsAlloc::stats),
            phases: BTreeMap::new(),
        }
    }
    fn begin(&mut self) {
        self.start = Instant::now();
        self.heap_start = self.allocator.map(StatsAlloc::stats);
    }
    fn finish(&mut self, name: &str) {
        let elapsed_ms = self.start.elapsed().as_millis();
        let stats = self
            .allocator
            .zip(self.heap_start)
            .map(|(a, b)| a.stats() - b);
        if self.allocator.is_some() {
            eprintln!("{name}: {elapsed_ms} ms");
        }
        self.phases.insert(
            name.into(),
            PhaseMeasurement {
                elapsed_ms,
                allocation_calls: stats.map(|s| s.allocations),
                allocated_bytes: stats.map(|s| s.bytes_allocated),
                requested_live_delta_bytes: stats
                    .map(|s| s.bytes_allocated as i128 - s.bytes_deallocated as i128),
            },
        );
    }
}

/// Writes a fresh local result directory. Failed attempts retain their source inputs for diagnosis.
/// Timings are kept outside the byte-compared canonical manifest.
pub fn generate(
    config: &UrbanConfig,
    scale: Scale,
    directory: &Path,
    allocator: Option<&StatsAlloc<System>>,
) -> Result<Manifest> {
    if directory.try_exists()? {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
    }
    let mut recorder = Recorder::new(allocator);
    let profile = CompileProfile::single_network_1m_stable_entities();
    let generated = generate_source(config, scale, profile)?;
    recorder.finish("source");
    fs::create_dir(directory)?;
    let mut files = BTreeMap::new();
    write(
        directory,
        "config.toml",
        toml::to_string_pretty(config)?.as_bytes(),
        &mut files,
    )?;
    write(
        directory,
        "common.lfre",
        generated.common.as_bytes(),
        &mut files,
    )?;
    write(
        directory,
        "topology.lfre",
        generated.topology.as_bytes(),
        &mut files,
    )?;
    recorder.begin();
    let output = compile_source(&generated)?;
    recorder.finish("compile");
    let compile_profile_id = output.compile_profile_id();
    let metrics = output.metrics();
    let lir_counts = lir_counts(&output);
    let provenance = PortableEmissionProvenance::try_new(source::BUILD_ID)
        .map_err(|e| validation("provenance", e))?;
    recorder.begin();
    let ((_staging, candidate), emission_rewrites) =
        with_emission_rewrites(|| emit_to_fresh_staging(&output, &provenance))?;
    recorder.finish("emit");
    // 后发射检查不再需要编译结果；先释放以免抬高该阶段峰值，故此阶段失配不重写（#1036）。
    drop(output);
    recorder.begin();
    let checked = check_portable_candidate(candidate, FormatLimits::HARD)
        .map_err(|e| validation("post-emission", e))?;
    recorder.finish("post-emission");
    write(
        directory,
        "network.lfca",
        checked.canonical_artifact_view().bytes(),
        &mut files,
    )?;
    write(
        directory,
        "source-map.lfsm",
        checked.source_map_view().bytes(),
        &mut files,
    )?;
    write(
        directory,
        "genesis.lfsd",
        checked.semantic_diff_view().bytes(),
        &mut files,
    )?;
    let lfca_tables = table_counts(
        checked.canonical_artifact_view(),
        PortableObjectKind::CanonicalArtifact,
    );
    let lfsm_tables = table_counts(checked.source_map_view(), PortableObjectKind::SourceMap);
    let canonical_input = checked.canonical_network_input();
    let limits =
        SharedNetworkBuildLimits::new(2 * 1_024 * 1_024 * 1_024, 2 * 1_024 * 1_024 * 1_024);
    recorder.begin();
    let headless = build_shared_network_revision(
        canonical_input.clone(),
        SharedNetworkBuildOptions::new(SpatialBuildOption::Omit, limits),
    )
    .map_err(|e| validation("headless build", e))?;
    let headless_bytes = headless.retained_logical_bytes();
    recorder.finish("headless-build");
    recorder.begin();
    let revision = build_shared_network_revision(
        canonical_input,
        SharedNetworkBuildOptions::new(SpatialBuildOption::RetainAvailable, limits),
    )
    .map_err(|e| validation("spatial build", e))?;
    recorder.finish("spatial-build");
    let lfps = &generated.profiles;
    write(directory, "profiles.lfps", lfps.bytes(), &mut files)?;
    let profiles = std::sync::Arc::new(
        laneflow_static_network::CheckedParticipantProfileSet::read(
            lfps.bytes(),
            FormatLimits::HARD,
        )
        .map_err(|e| validation("LFPS", e))?,
    );
    let catalog = catalog::build(&generated, config, &revision, &profiles)?;
    recorder.begin();
    let headless_world = catalog::install(headless, profiles.clone(), &catalog, scale)?;
    recorder.finish("headless-install");
    drop(headless_world);
    recorder.begin();
    let mut world = catalog::install(revision.clone(), profiles, &catalog, scale)?;
    recorder.finish("spatial-install");
    recorder.begin();
    catalog::validate(&generated, &catalog, &mut world)?;
    recorder.finish("routes-and-topology");
    let mut route_categories = BTreeMap::new();
    for route in &catalog.routes {
        *route_categories.entry(route.category.clone()).or_default() += 1;
    }
    let pose = revision
        .spatial()
        .and_then(|s| s.lane_pose())
        .ok_or_else(|| validation("spatial", "missing geometry"))?;
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for raw in 0..revision.traffic().lane_edge_count() {
        let geometry = pose
            .lane_geometry(laneflow_static_contract::LaneEdgeOrdinal::from_raw(raw))
            .expect("compiled lane geometry");
        for p in geometry.points() {
            for (i, v) in [p.x, p.y, p.z].into_iter().enumerate() {
                min[i] = min[i].min(v);
                max[i] = max[i].max(v);
            }
        }
    }
    let spatial = revision.spatial().expect("retained spatial root");
    for raw in 0..revision.identity().entity_count(EntityKind::ConflictZone) {
        let region = spatial
            .conflict_zone_region(laneflow_static_contract::ConflictZoneOrdinal::from_raw(raw))
            .expect("declared conflict region");
        let (low, high) = region.height_range();
        for p in region.ring_xz() {
            for (i, v) in [p.x, low, p.z].into_iter().enumerate() {
                min[i] = min[i].min(v);
            }
            for (i, v) in [p.x, high, p.z].into_iter().enumerate() {
                max[i] = max[i].max(v);
            }
        }
    }
    // Extract real explicit-bay poses through Spatial, then include each rectangle's corners.
    let mut session = laneflow_spatial::SpatialSession::bind(revision.clone())
        .map_err(|e| validation("Spatial bind", e))?
        .ok_or_else(|| validation("Spatial bind", "missing spatial root"))?;
    let inputs: Vec<_> = (0..revision.identity().entity_count(EntityKind::ParkingSpace))
        .map(|raw| {
            laneflow_spatial::PoseInput::parking(
                laneflow_spatial::PoseRecordId::new(raw),
                laneflow_static_contract::ParkingSpaceOrdinal::from_raw(raw),
            )
        })
        .collect();
    let mut poses = laneflow_spatial::CanonicalPoseBatch::new();
    session
        .extract_pose_batch(
            laneflow_spatial::FramePlacementToken::new(542),
            &inputs,
            &mut poses,
        )
        .map_err(|e| validation("parking geometry", e))?;
    for record in poses.records() {
        let pose = record.pose();
        let p = pose.position();
        let t = pose.tangent();
        let (_, _, length, width) = revision
            .traffic()
            .relations()
            .parking_space_geometry(laneflow_static_contract::ParkingSpaceOrdinal::from_raw(
                record.record().raw(),
            ))
            .expect("compiled bay");
        for along in [-1.0, 1.0] {
            for lateral in [-1.0, 1.0] {
                let a = along * length as f32 / 2_000.0;
                let b = lateral * width as f32 / 2_000.0;
                for (i, v) in [
                    p.x() + a * t.x() - b * t.z(),
                    p.y(),
                    p.z() + a * t.z() + b * t.x(),
                ]
                .into_iter()
                .enumerate()
                {
                    min[i] = min[i].min(v);
                    max[i] = max[i].max(v);
                }
            }
        }
    }
    if min.into_iter().any(|v| v < -16_384.0) || max.into_iter().any(|v| v > 16_384.0) {
        return Err(validation("frame bounds", (min, max)));
    }
    let installed_entities = EntityKind::ALL
        .into_iter()
        .map(|kind| {
            (
                kind.slug().to_owned(),
                revision.identity().entity_count(kind),
            )
        })
        .collect();
    let mut checks = BTreeMap::new();
    for name in [
        "compile",
        "post-emission",
        "shared-headless",
        "shared-spatial",
        "empty-world-headless",
        "empty-world-spatial",
        "single-weak-component",
        "directed-successors",
        "geometry-continuity",
        "route-registration",
        "parking-route-coverage",
        "explicit-parking-spatial-geometry",
    ] {
        checks.insert(name.into(), "pass".into());
    }
    checks.insert(
        "active-individual-runtime".into(),
        "not run; owned by #544".into(),
    );
    write(
        directory,
        "routes.toml",
        toml::to_string_pretty(&catalog)?.as_bytes(),
        &mut files,
    )?;
    let manifest = Manifest {
        manifest_version: 2,
        generator: source::BUILD_ID.into(),
        scale: scale.name().into(),
        cells: generated.layout.cells.len(),
        tiles: scale.tile_count(),
        tile_columns: generated.layout.tile_columns,
        nominal_individuals: scale.nominal_individual_count(),
        fixed_step_ms: scale.fixed_step_ms(),
        compile_limits: compile_profile_id.into(),
        format_limits: "FormatLimits::HARD".into(),
        shared_build_limits: BTreeMap::from([
            ("max_retained_bytes".into(), limits.max_retained_bytes()),
            ("max_scratch_bytes".into(), limits.max_scratch_bytes()),
            ("max_policy_work".into(), limits.max_policy_work()),
        ]),
        network_revision: catalog.network_revision,
        files,
        source_declarations: generated.declarations,
        source_references: generated.references,
        source_import_edges: vec![format!(
            "{} -> {}",
            source::NAMESPACE,
            source::COMMON_NAMESPACE
        )],
        lir_counts,
        lfca_tables,
        lfsm_tables,
        lir_logical_records: metrics.lir_record_count(),
        compiler_output_logical_bytes: metrics.output_logical_bytes(),
        compiler_controlled_peak_bytes: metrics.compiler_controlled_peak_bytes(),
        shared_headless_retained_bytes: headless_bytes,
        shared_spatial_retained_bytes: revision.retained_logical_bytes(),
        resolved_policy_gate_rows: (0..revision.identity().entity_count(EntityKind::ManeuverGate))
            .map(|raw| {
                revision
                    .policy()
                    .policy(laneflow_static_contract::RightOfWayPolicySetOrdinal::from_raw(0))
                    .expect("the declared policy")
                    .gate_classes(laneflow_static_contract::ManeuverGateOrdinal::from_raw(raw))
                    .len() as u64
            })
            .sum(),
        resolved_policy_stream_rows: (0..revision
            .identity()
            .entity_count(EntityKind::ParticipantStream))
            .map(|raw| {
                revision
                    .policy()
                    .policy(laneflow_static_contract::RightOfWayPolicySetOrdinal::from_raw(0))
                    .expect("the declared policy")
                    .stream_classes(
                        laneflow_static_contract::ParticipantStreamOrdinal::from_raw(raw),
                    )
                    .len() as u64
            })
            .sum(),
        hir_mir_counts: "unmeasured: private IR; accepted under the unchanged compiler profile"
            .into(),
        lane_length_mm: revision
            .traffic()
            .lane_lengths_millimetres()
            .iter()
            .map(|&n| u64::from(n))
            .sum(),
        road_alignment_length_mm: generated
            .edges
            .values()
            .filter(|e| is_reference_arm(&e.key))
            .map(|e| {
                (libm::hypot(e.end[0] - e.start[0], e.end[1] - e.start[1]) * 1_000.0).round() as u64
            })
            .sum(),
        bounds_min_meters: min,
        bounds_max_meters: max,
        installed_entities,
        route_categories,
        route_edge_occurrences: world.config().route_edge_occurrence_capacity(),
        route_conflict_occurrences: world.config().route_conflict_occurrence_capacity(),
        appearance_catalog: "host-owned; no appearance definitions emitted".into(),
        parking_capacity_by_tile: catalog.parking_capacity_by_tile,
        checks,
    };
    let manifest_bytes = toml::to_string_pretty(&manifest)?;
    verified_write::write_verified(
        &directory.join("manifest.toml"),
        manifest_bytes.as_bytes(),
        &verified_write::SourceRegistration::of(manifest_bytes.as_bytes()),
        verified_write::WritePolicy::DEFAULT,
    )
    .map_err(|error| Error::Validation {
        stage: "write-readback",
        detail: format!("manifest.toml: {error}"),
    })?;
    let measurements_bytes = toml::to_string_pretty(&Measurements {phases:recorder.phases, emission_rewrites,
        memory_note:"Optional instrumented allocator reports requested live byte deltas and total allocated bytes per phase, not heap peak or OS working set. Compiler controlled peak and shared static network logical bytes are reported separately in manifest.".into()})?;
    verified_write::write_verified(
        &directory.join("measurements.toml"),
        measurements_bytes.as_bytes(),
        &verified_write::SourceRegistration::of(measurements_bytes.as_bytes()),
        verified_write::WritePolicy::DEFAULT,
    )
    .map_err(|error| Error::Validation {
        stage: "write-readback",
        detail: format!("measurements.toml: {error}"),
    })?;
    Ok(manifest)
}

/// 写出尝试上限（首次 + 2 次重新写出，#1036）。
const MAX_EMISSION_ATTEMPTS: u32 = 3;

/// 单次写出尝试的失败，按能否用在手的编译结果重新写出分类。
#[derive(Debug)]
enum EmissionFailure {
    /// 读回完整性失配：暂存 backing 不可信，换新暂存目录重新写出可能恢复。
    Readback(Error),
    /// 其余失败与输入或实现确定性相关，重写不会改变结果。
    Other(Error),
}

/// 在新暂存目录中写出；返回的暂存目录须与候选及其后的检查结果同寿命（backing 在其中）。
fn emit_to_fresh_staging(
    output: &CompilationOutput,
    provenance: &PortableEmissionProvenance,
) -> std::result::Result<(tempfile::TempDir, PortablePublicationCandidate), EmissionFailure> {
    let staging = tempfile::tempdir().map_err(|e| EmissionFailure::Other(e.into()))?;
    let candidate = emit_portable_candidate_to_staging(
        output,
        provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
        staging.path(),
    )
    .map_err(|e| {
        let error = validation("file-backed emission", e);
        if readback_emission(e) {
            EmissionFailure::Readback(error)
        } else {
            EmissionFailure::Other(error)
        }
    })?;
    Ok((staging, candidate))
}

/// 本机实测与读回完整性直接相关的写出失败（#1036 G2 封闭清单）。
fn readback_emission(error: PortableEmissionError) -> bool {
    match error {
        PortableEmissionError::Format(format) => format.class() == FormatErrorClass::DigestMismatch,
        PortableEmissionError::StagedBackingChanged | PortableEmissionError::ObjectSource(_) => {
            true
        }
        _ => false,
    }
}

/// 有界重新写出：读回失配换新暂存目录再试，至多 [`MAX_EMISSION_ATTEMPTS`] 次；耗尽或遇到
/// 不可重写的失败时按原错误返回。成功时返回结果与重新写出次数。重写成功只说明本次已恢复，
/// 不作为偶发失败的放行依据（`validation-matrix.md` §8）。
fn with_emission_rewrites<T>(
    mut attempt: impl FnMut() -> std::result::Result<T, EmissionFailure>,
) -> Result<(T, u32)> {
    let mut rewrites = 0;
    loop {
        match attempt() {
            Ok(value) => return Ok((value, rewrites)),
            Err(EmissionFailure::Other(error)) => return Err(error),
            Err(EmissionFailure::Readback(error)) => {
                let attempt = rewrites + 1;
                let exhausted = attempt >= MAX_EMISSION_ATTEMPTS;
                eprintln!(
                    "[digest-probe] site=emission-retry attempt={attempt} {} action={}",
                    probe_fields(&error),
                    if exhausted { "fail-closed" } else { "retry" }
                );
                if exhausted {
                    return Err(error);
                }
                rewrites += 1;
            }
        }
    }
}

fn probe_fields(error: &Error) -> String {
    match error {
        Error::Validation { stage, detail } => format!("stage={stage} detail={detail}"),
        other => format!("detail={other}"),
    }
}

/// 每条外部走廊只计 0 号车道，使参考线长度不随同向车道数重复。
fn is_reference_arm(key: &str) -> bool {
    let mut parts = key.split('.');
    let (_tile, _cell, _direction, role, lane, rest) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    );
    rest.is_none() && matches!(role, Some("in") | Some("out")) && lane == Some("l0")
}

fn write(
    directory: &Path,
    name: &str,
    bytes: &[u8],
    files: &mut BTreeMap<String, FileDigest>,
) -> Result<()> {
    let path = directory.join(name);
    // 写前冻结登记摘要；写后读回校验、有界重写、耗尽删残件（#954）。
    verified_write::write_verified(
        &path,
        bytes,
        &verified_write::SourceRegistration::of(bytes),
        verified_write::WritePolicy::DEFAULT,
    )
    .map_err(|error| Error::Validation {
        stage: "write-readback",
        detail: format!("{name}: {error}"),
    })?;
    files.insert(
        name.into(),
        FileDigest {
            bytes: bytes.len() as u64,
            sha256: source::digest(bytes),
        },
    );
    Ok(())
}

fn lir_counts(output: &CompilationOutput) -> BTreeMap<String, u64> {
    let lir = output.lir();
    let mut counts = BTreeMap::new();
    macro_rules! count { ($($method:ident),* $(,)?) => { $(counts.insert(stringify!($method).into(),lir.$method().len() as u64);)* }; }
    count!(
        lane_edges,
        road_corridors,
        road_sections,
        authoring_lanes,
        lane_groups,
        facility_bands,
        junctions,
        movements,
        maneuver_paths,
        stop_lines,
        maneuver_gates,
        waiting_zones,
        signal_groups,
        signal_controllers,
        signal_phases,
        parking_facilities,
        parking_spaces,
        participant_classes,
        canonical_frames,
        access_rules,
        junction_internal_edges
    );
    counts.insert(
        "lane_successors".into(),
        lir.lane_edges().map(|e| e.successors().len() as u64).sum(),
    );
    counts.insert(
        "path_edge_occurrences".into(),
        lir.maneuver_paths().map(|p| p.edges().len() as u64).sum(),
    );
    counts
}

fn table_counts(view: ValueCheckedObjectView<'_>, kind: PortableObjectKind) -> Vec<TableCount> {
    let mut output = Vec::new();
    for (section, schema) in view
        .registry_view()
        .sections()
        .zip(portable_object_schema(kind).sections)
    {
        for (table, definition) in section.tables().zip(schema.tables) {
            let mut max_chunk_rows = 0;
            let mut max_chunk_bytes = 0;
            for i in 0..table.chunk_count() {
                max_chunk_rows =
                    max_chunk_rows.max(table.chunk_row_count(i).expect("checked chunk"));
                max_chunk_bytes =
                    max_chunk_bytes.max(table.chunk_exact_byte_length(i).expect("checked chunk"));
            }
            let mut nested_rows = BTreeMap::new();
            for field in definition.row.fields {
                if field.field_type == PortableFieldType::RecordVector {
                    let count = table
                        .rows()
                        .map(|row| {
                            let Some(value) = row.field_by_tag(field.tag) else {
                                return 0;
                            };
                            match value.value().expect("checked field") {
                                RegistryCheckedFieldValue::RecordVector(values) => {
                                    u64::from(values.len())
                                }
                                _ => 0,
                            }
                        })
                        .sum();
                    nested_rows.insert(field.name.into(), count);
                }
            }
            output.push(TableCount {
                section: schema.name.into(),
                table: definition.name.into(),
                rows: table.row_count(),
                chunks: table.chunk_count(),
                max_chunk_rows,
                max_chunk_bytes,
                nested_rows,
            });
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use laneflow_format::{FormatError, FormatStructure};

    const DIGEST_MISMATCH: FormatError = FormatError::DigestMismatch {
        structure: FormatStructure::ChunkDirectoryEntry,
    };

    fn readback_failure() -> EmissionFailure {
        EmissionFailure::Readback(validation(
            "file-backed emission",
            PortableEmissionError::Format(DIGEST_MISMATCH),
        ))
    }

    #[test]
    fn readback_mismatch_is_rewritten_until_success() {
        let mut attempts = 0;
        let (value, rewrites) = with_emission_rewrites(|| {
            attempts += 1;
            if attempts == 1 {
                Err(readback_failure())
            } else {
                Ok(attempts)
            }
        })
        .expect("recover by rewrite");
        assert_eq!((value, rewrites), (2, 1));
    }

    #[test]
    fn exhausted_rewrites_return_the_original_error() {
        let mut attempts = 0;
        let error = with_emission_rewrites(|| -> std::result::Result<(), _> {
            attempts += 1;
            Err(readback_failure())
        })
        .expect_err("exhaustion fails");
        assert_eq!(attempts, MAX_EMISSION_ATTEMPTS);
        assert_eq!(
            error.to_string(),
            "file-backed emission: Format(DigestMismatch { structure: ChunkDirectoryEntry })"
        );
        assert_eq!(
            probe_fields(&error),
            "stage=file-backed emission detail=Format(DigestMismatch { structure: ChunkDirectoryEntry })"
        );
    }

    #[test]
    fn deterministic_failures_are_not_rewritten() {
        let mut attempts = 0;
        let error = with_emission_rewrites(|| -> std::result::Result<(), _> {
            attempts += 1;
            Err(EmissionFailure::Other(validation(
                "file-backed emission",
                PortableEmissionError::InternalBindingMismatch,
            )))
        })
        .expect_err("fails at once");
        assert_eq!(attempts, 1);
        assert_eq!(
            error.to_string(),
            "file-backed emission: InternalBindingMismatch"
        );
    }

    #[test]
    fn only_readback_integrity_errors_are_rewritable() {
        assert!(readback_emission(PortableEmissionError::Format(
            DIGEST_MISMATCH
        )));
        assert!(readback_emission(
            PortableEmissionError::StagedBackingChanged
        ));
        assert!(!readback_emission(PortableEmissionError::Format(
            FormatError::BindingMismatch {
                structure: FormatStructure::ChunkDirectoryEntry,
            }
        )));
        assert!(!readback_emission(
            PortableEmissionError::InternalBindingMismatch
        ));
    }

    #[test]
    fn rewriting_from_the_same_compilation_reproduces_identical_bytes() {
        let config =
            UrbanConfig::parse(include_str!("../../../examples/config/cn-urban.toml")).unwrap();
        let output = compile_source(
            &generate_source(
                &config,
                Scale::Fixture,
                CompileProfile::single_network_1m_stable_entities(),
            )
            .unwrap(),
        )
        .unwrap();
        let provenance = PortableEmissionProvenance::try_new(source::BUILD_ID).unwrap();
        let checked = || {
            let (staging, candidate) =
                emit_to_fresh_staging(&output, &provenance).expect("emission");
            let checked = check_portable_candidate(candidate, FormatLimits::HARD).unwrap();
            (staging, checked)
        };
        let (_first_staging, first) = checked();
        let (_second_staging, second) = checked();
        assert_eq!(
            first.canonical_artifact_view().bytes(),
            second.canonical_artifact_view().bytes()
        );
        assert_eq!(
            first.source_map_view().bytes(),
            second.source_map_view().bytes()
        );
        assert_eq!(
            first.semantic_diff_view().bytes(),
            second.semantic_diff_view().bytes()
        );
    }
}
