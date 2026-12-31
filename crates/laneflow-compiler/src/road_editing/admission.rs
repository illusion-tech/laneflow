//! size-prefixed RoadEditingSource 到共同官方模块接入的唯一原子事务。

use std::sync::Arc;

mod structure;
use structure::StructureSizing;

use laneflow_road_editing_wire::generated::lane_flow::road_editing::v1 as wire;
use sha2::{Digest, Sha256};

use super::RoadEditingModuleInput;
use super::compile_geometry::{
    GeometryCompilationBudget, GeometryCompilationError, compile_authoring_geometry,
};
use super::geometry::NumericFreezeKind;
use super::location::RoadEditingLocationFactory;
use super::lowering::{
    lower_aggregate_declarations, lower_conflict_zone_regions, lower_independent_declarations,
    lower_owner_scoped_declarations, lower_policy_declarations, lower_road_alignments,
    lower_topology_authoring_declarations,
};
use super::preflight::RoadEditingPreflightCounts;
use super::reader::VerifiedRoadEditingSource;
#[cfg(test)]
use super::reader::verify_source;
use crate::declaration::{
    AuthoringCurveCubicPointSpans, AuthoringCurveSegmentDeclaration,
    AuthoringCurveSegmentPointSpans, CanonicalPoint3F32Input, CompiledGeometrySourceRange,
    RoadAlignmentDeclaration, TypedAstDeclaration,
};
use crate::geometry_profile::GeometryCompilationProfiles;
use crate::module::{
    AdmittedOfficialModule, ImportRecord, ModuleResourceCounts, SOURCE_DOCUMENT_SET_DIGEST_VERSION,
    SourceDocumentDescriptor, SourceDocumentOrigin, SourceLanguage, SourceModuleDescriptor,
    TypedAstModule, freeze_source_documents, size_bytes, source_document_digest,
};
use crate::{
    CompilationUnitBuilder, CompileLimitDimension, CompileProfile, Diagnostic, DiagnosticBundle,
    GeometryAccuracyProfile, GeometryDirectionProfile, RoadEditingNumericViolation,
    RoadEditingPropertyStep, RoadEditingRelationKind, RoadEditingRelationOccurrence,
    RoadEditingSourceViolation, RoadEditingTableKind,
};

use laneflow_static_contract::ROAD_EDITING_FRONTEND_VERSION;
const ROAD_EDITING_GEOMETRY_SEMANTICS_VERSION: u8 = 6;
const ROAD_EDITING_FRONTEND_OPTIONS_DOMAIN: &[u8] = b"laneflow.road-editing.frontend-options.v1\0";
const ARC_ALLOCATION_HEADER_BYTES: u64 = (core::mem::size_of::<usize>() as u64).saturating_mul(2);
// v1 闭合属性路径表小于 512 项、每项最多四步。固定部分和输入相关的唯一
// string/canvas slots 分开，为 context 分配前的失败关闭预收费提供上界。
const LOCATION_CONTEXT_FIXED_UPPER_BOUND_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy)]
struct GeometryScratchAllowance {
    /// 几何阶段开始前已在候选存续上界中预收费的 alignment 输入 backing。
    stage_base: u64,
    live_headroom: u64,
    live_bytes_before_scratch: u64,
}

#[derive(Clone, Copy)]
struct RoadEditingAdmissionSizing {
    structure: StructureSizing,
    import_count: u64,
    // 暂存不再是限额（ADR 0035）；保留计算供测试核对，资源账本第二步并入报告。
    #[cfg_attr(not(test), allow(dead_code))]
    frontend_scratch_upper_bound: u64,
    frontend_dynamic_live_upper_bound: u64,
    alignment_input_scratch_bytes: u64,
    import_sort_bytes: u64,
}

impl RoadEditingAdmissionSizing {
    fn from_root(root: wire::RoadEditingSource<'_>, counts: RoadEditingPreflightCounts) -> Self {
        // Lowering 直接追加到最终 declarations；额外工作集只剩一次存续的 root 或
        // owner-local 排序 view。按实际 wire view 类型和具体集合最大长度精确推导，避免
        // 用全模块引用总数制造不必要的提前拒绝。
        let lowering = lowering_sort_scratch_bytes(root);
        let structure = StructureSizing::from_root(root, counts);
        let import_count = u64::try_from(root.module_header().imports().len()).unwrap_or(u64::MAX);
        let alignment_input_scratch_bytes = alignment_input_scratch_bytes_from_root(root);
        let import_sort = size_bytes::<&str>(import_count);
        let frontend_dynamic_live_upper_bound = lowering.max(import_sort);
        Self {
            structure,
            import_count,
            // alignment 临时树从本阶段第一次 lowering 一直存续到几何编译结束；它与
            // 每个后续 lowering sort view 共存，但已在 geometry live 的候选 base 中预收费。
            frontend_scratch_upper_bound: alignment_input_scratch_bytes
                .saturating_add(lowering)
                .max(import_sort),
            frontend_dynamic_live_upper_bound,
            alignment_input_scratch_bytes,
            import_sort_bytes: import_sort,
        }
    }
}

fn alignment_input_scratch_bytes_from_root(root: wire::RoadEditingSource<'_>) -> u64 {
    let alignments = root.road_alignments();
    let mut segment_count = 0_u64;
    let mut cubic_count = 0_u64;
    for alignment in alignments.iter() {
        let segments = alignment.reference_line().segments();
        segment_count =
            segment_count.saturating_add(u64::try_from(segments.len()).unwrap_or(u64::MAX));
        cubic_count = cubic_count.saturating_add(
            segments
                .iter()
                .filter(|segment| {
                    segment.geometry_type() == wire::CurveSegmentGeometry::CubicBezierSegment
                })
                .count()
                .try_into()
                .unwrap_or(u64::MAX),
        );
    }
    size_bytes::<RoadAlignmentDeclaration>(u64::try_from(alignments.len()).unwrap_or(u64::MAX))
        .saturating_add(size_bytes::<AuthoringCurveSegmentDeclaration>(
            segment_count,
        ))
        // 每个 cubic 段的 point_spans 是 Box<AuthoringCurveCubicPointSpans>，指针已含在
        // AuthoringCurveSegmentDeclaration 尺寸内，此处补记 pointee。
        .saturating_add(size_bytes::<AuthoringCurveCubicPointSpans>(cubic_count))
}

fn alignment_input_scratch_bytes_from_lowered(alignments: &[RoadAlignmentDeclaration]) -> u64 {
    let mut segment_count = 0_u64;
    let mut cubic_count = 0_u64;
    for alignment in alignments {
        segment_count = segment_count.saturating_add(
            u64::try_from(alignment.reference_line.segments.len()).unwrap_or(u64::MAX),
        );
        cubic_count = cubic_count.saturating_add(
            alignment
                .reference_line
                .segments
                .iter()
                .filter(|segment| {
                    matches!(
                        segment.point_spans,
                        AuthoringCurveSegmentPointSpans::CubicBezier(_)
                    )
                })
                .count()
                .try_into()
                .unwrap_or(u64::MAX),
        );
    }
    size_bytes::<RoadAlignmentDeclaration>(u64::try_from(alignments.len()).unwrap_or(u64::MAX))
        .saturating_add(size_bytes::<AuthoringCurveSegmentDeclaration>(
            segment_count,
        ))
        .saturating_add(size_bytes::<AuthoringCurveCubicPointSpans>(cubic_count))
}

fn lowering_sort_scratch_bytes(root: wire::RoadEditingSource<'_>) -> u64 {
    let mut maximum = 0_u64;
    macro_rules! charge_root {
        ($values:expr, $value:ty) => {
            maximum = maximum.max(size_bytes::<$value>(
                u64::try_from($values.len()).unwrap_or(u64::MAX),
            ));
        };
    }

    charge_root!(root.road_alignments(), wire::RoadAlignment<'_>);
    charge_root!(root.road_corridors(), wire::RoadCorridor<'_>);
    charge_root!(root.movements(), wire::Movement<'_>);
    charge_root!(root.maneuver_paths(), wire::ManeuverPath<'_>);
    charge_root!(root.maneuver_gates(), wire::ManeuverGate<'_>);
    charge_root!(root.waiting_zones(), wire::WaitingZone<'_>);
    charge_root!(root.stop_lines(), wire::StopLine<'_>);
    charge_root!(root.signal_groups(), wire::SignalGroup<'_>);
    charge_root!(root.parking_facilities(), wire::ParkingFacility<'_>);
    charge_root!(root.parking_spaces(), wire::ParkingSpace<'_>);
    charge_root!(root.lane_groups(), wire::LaneGroup<'_>);
    charge_root!(root.facility_bands(), wire::FacilityBand<'_>);
    charge_root!(root.participant_classes(), wire::ParticipantClass<'_>);
    charge_root!(root.canonical_frames(), wire::CanonicalFrame<'_>);
    charge_root!(root.conflict_zones(), wire::ConflictZone<'_>);
    charge_root!(root.participant_streams(), wire::ParticipantStream<'_>);
    charge_root!(root.conflict_zone_regions(), wire::ConflictZoneRegion<'_>);
    for policy in root.right_of_way_policy_sets() {
        charge_root!(policy.evidence(), wire::PolicyEvidence<'_>);
        charge_root!(policy.gap_profiles(), wire::PolicyGapProfile<'_>);
        charge_root!(policy.stream_rules(), wire::PolicyStreamRule<'_>);
        charge_root!(policy.gate_rules(), wire::PolicyGateRule<'_>);
    }

    // authoring lanes 保持规范排序以供随后每个 section 做 binary search，因此两个
    // root sort view 在 section lowering 全程共存。
    maximum = maximum.max(
        size_bytes::<wire::AuthoringLane<'_>>(
            u64::try_from(root.authoring_lanes().len()).unwrap_or(u64::MAX),
        )
        .saturating_add(size_bytes::<wire::RoadSection<'_>>(
            u64::try_from(root.road_sections().len()).unwrap_or(u64::MAX),
        )),
    );
    let lane_edge_nested = root
        .lane_edges()
        .iter()
        .map(|value| {
            size_bytes::<&str>(u64::try_from(value.successors().len()).unwrap_or(u64::MAX))
        })
        .max()
        .unwrap_or(0);
    maximum = maximum.max(
        size_bytes::<wire::LaneEdge<'_>>(
            u64::try_from(root.lane_edges().len()).unwrap_or(u64::MAX),
        )
        .saturating_add(lane_edge_nested),
    );

    let junction_nested = root
        .junctions()
        .iter()
        .map(|value| {
            size_bytes::<&str>(u64::try_from(value.approach_edges().len()).unwrap_or(u64::MAX)).max(
                size_bytes::<&str>(u64::try_from(value.internal_edges().len()).unwrap_or(u64::MAX)),
            )
        })
        .max()
        .unwrap_or(0);
    maximum = maximum.max(
        size_bytes::<wire::Junction<'_>>(u64::try_from(root.junctions().len()).unwrap_or(u64::MAX))
            .saturating_add(junction_nested),
    );

    let maximum_phase_states = root
        .signal_phases()
        .iter()
        .map(|phase| {
            size_bytes::<wire::SignalPhaseState<'_>>(
                u64::try_from(phase.states().len()).unwrap_or(u64::MAX),
            )
        })
        .max()
        .unwrap_or(0);
    let maximum_controller_groups = root
        .signal_controllers()
        .iter()
        .map(|controller| {
            size_bytes::<&str>(u64::try_from(controller.signal_groups().len()).unwrap_or(u64::MAX))
        })
        .max()
        .unwrap_or(0);
    // controller_order 与 phase_order 在整个 signal lowering 期间同时存续；处理一个
    // controller/phase 时，还会临时保留其 group/state 规范排序 view。
    let signal_order =
        size_bytes::<usize>(u64::try_from(root.signal_controllers().len()).unwrap_or(u64::MAX))
            .saturating_add(size_bytes::<usize>(
                u64::try_from(root.signal_phases().len()).unwrap_or(u64::MAX),
            ));
    maximum = maximum
        .max(signal_order.saturating_add(maximum_controller_groups.max(maximum_phase_states)));

    let access_rule_nested = root
        .access_rules()
        .iter()
        .map(|value| {
            size_bytes::<&str>(u64::try_from(value.participant_classes().len()).unwrap_or(u64::MAX))
        })
        .max()
        .unwrap_or(0);
    maximum = maximum.max(
        size_bytes::<wire::AccessRule<'_>>(
            u64::try_from(root.access_rules().len()).unwrap_or(u64::MAX),
        )
        .saturating_add(access_rule_nested),
    );
    maximum
}

impl CompilationUnitBuilder {
    /// 原子验证并加入一份 size-prefixed `LFRE` 道路编辑来源。
    ///
    /// 成功后 builder 只保留拥有的描述符、Typed AST、已编译规范点表与共享来源位置
    /// context；不会保留 `input` 的 wire bytes 或 FlatBuffers view。任一失败都发生在共同
    /// admission 提交之前，因此同一 builder 可以立即重试。
    ///
    /// # Errors
    ///
    /// 当 framing/verifier/版本/语义/数值冻结失败，或候选累计资源、namespace、文档键
    /// 违反共同准入约束时返回结构化诊断。
    pub fn add_road_editing_module(
        &mut self,
        input: RoadEditingModuleInput<'_>,
    ) -> Result<&mut Self, DiagnosticBundle> {
        self.add_road_editing_module_with_native_chords(input, |_| {})
    }

    /// 加入来源模块并逐弦提供编译候选的原生曲线证明。消费方在整个调用成功后采用证据。
    ///
    /// # Errors
    ///
    /// 与普通来源准入共享校验、数值及资源诊断。
    pub fn add_road_editing_module_with_native_chords(
        &mut self,
        input: RoadEditingModuleInput<'_>,
        mut observe: impl FnMut(super::NativeChord<'_>),
    ) -> Result<&mut Self, DiagnosticBundle> {
        let limits = self.road_editing_limits().clone();
        let verified = super::reader::verify_with_prior_extents(
            input,
            &limits,
            self.road_editing_source_bytes_already_admitted(),
            self.road_editing_typed_ast_records_already_admitted(),
            self.admitted_boundary_extents(),
            self.admission_ledger(),
        )?;
        precheck_accumulated_counts(self, &limits, &verified)?;
        let remaining_geometry_points = self.road_editing_remaining_geometry_points();
        let scratch_allowance = geometry_scratch_allowance(self, &limits, &verified);
        let admitted = lower_verified_source(
            &mut observe,
            verified,
            &limits,
            remaining_geometry_points,
            scratch_allowance,
        )?;
        self.admit_official_module(admitted)
    }
}

fn precheck_accumulated_counts(
    builder: &CompilationUnitBuilder,
    limits: &CompileProfile,
    verified: &VerifiedRoadEditingSource<'_>,
) -> Result<(), DiagnosticBundle> {
    let counts = verified.preflight_counts();
    let display_source = verified.input().display_source();
    let display_items = u64::from(display_source.is_some());
    let display_bytes =
        display_source.map_or(0, |value| u64::try_from(value.len()).unwrap_or(u64::MAX));
    let single_string_limit = limits
        .source_limits()
        .get(crate::SourceProcessingDimension::SingleStringBytes);
    if display_bytes > single_string_limit {
        return Err(accumulated_limit_error(
            CompileLimitDimension::SingleStringBytes,
            single_string_limit,
            display_bytes,
            verified,
        ));
    }
    let import_count =
        u64::try_from(verified.root().module_header().imports().len()).unwrap_or(u64::MAX);
    let sizing = RoadEditingAdmissionSizing::from_root(verified.root(), counts);

    if let Some(violation) = [
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::ModuleCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::ModuleCount)
                .saturating_add(1),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::ImportEdgeCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::ImportEdgeCount)
                .saturating_add(import_count),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::DeclarationCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::DeclarationCount)
                .saturating_add(counts.declaration_count()),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::TypedAstRecordCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::TypedAstRecordCount)
                .saturating_add(counts.typed_ast_record_count()),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::ReferenceCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::ReferenceCount)
                .saturating_add(counts.reference_count()),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::RelationOccurrenceCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::RelationOccurrenceCount)
                .saturating_add(counts.relation_occurrence_count()),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::IdentityFieldOccurrenceCount,
            builder
                .admitted_source_usage(
                    crate::SourceProcessingDimension::IdentityFieldOccurrenceCount,
                )
                .saturating_add(counts.identity_field_occurrence_count()),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::SymbolCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::SymbolCount)
                .saturating_add(counts.symbol_count()),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::StringItemCount,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::StringItemCount)
                .saturating_add(counts.string_item_count().saturating_add(display_items)),
        ),
        limits.source_limits().exceeded(
            crate::SourceProcessingDimension::TotalStringBytes,
            builder
                .admitted_source_usage(crate::SourceProcessingDimension::TotalStringBytes)
                .saturating_add(counts.total_string_bytes().saturating_add(display_bytes)),
        ),
        limits.early_canonical_exceeded(
            laneflow_static_contract::CanonicalNetworkDimension::ManeuverGateCount,
            builder
                .admitted_canonical_lower_bound()
                .get(laneflow_static_contract::CanonicalNetworkDimension::ManeuverGateCount)
                .saturating_add(counts.maneuver_gate_count()),
        ),
        limits.early_canonical_exceeded(
            laneflow_static_contract::CanonicalNetworkDimension::WaitingZoneCount,
            builder
                .admitted_canonical_lower_bound()
                .get(laneflow_static_contract::CanonicalNetworkDimension::WaitingZoneCount)
                .saturating_add(counts.waiting_zone_count()),
        ),
        limits.early_canonical_exceeded(
            laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount,
            builder
                .admitted_canonical_lower_bound()
                .get(laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount)
                .saturating_add(counts.conflict_region_point_count()),
        ),
    ]
    .into_iter()
    .flatten()
    .next()
    {
        let crate::limits::ResourceLimitExceeded {
            dimension,
            limit,
            observed,
        } = violation;

        return Err(accumulated_limit_error(
            dimension, limit, observed, verified,
        ));
    }
    let source_document_limit = limits
        .source_limits()
        .get(crate::SourceProcessingDimension::SourceDocumentCount);
    let observed_documents = builder
        .admitted_source_usage(crate::SourceProcessingDimension::SourceDocumentCount)
        .saturating_add(1);
    if observed_documents > source_document_limit {
        return Err(accumulated_limit_error(
            CompileLimitDimension::SourceDocumentCount,
            source_document_limit,
            observed_documents,
            verified,
        ));
    }

    // 前端暂存上界中的 alignment 输入已计入候选存续上界，lowering 与导入排序视图计入
    // 动态存续上界；暂存不再单独设限，统一按宿主预算核对。
    let candidate_live_upper =
        preallocation_live_upper_bound(counts, display_items, display_bytes, &sizing);
    let observed_live = builder
        .admitted_controlled_live_bytes()
        .saturating_add(candidate_live_upper)
        .saturating_add(sizing.frontend_dynamic_live_upper_bound);
    let live_limit = limits
        .operation_budget()
        .get(crate::OperationResourceDimension::CompilerControlledLiveBytes);
    if observed_live > live_limit {
        return Err(accumulated_limit_error(
            CompileLimitDimension::CompilerControlledLiveBytes,
            live_limit,
            observed_live,
            verified,
        ));
    }
    Ok(())
}

fn geometry_scratch_allowance(
    builder: &CompilationUnitBuilder,
    limits: &CompileProfile,
    verified: &VerifiedRoadEditingSource<'_>,
) -> GeometryScratchAllowance {
    let display_source = verified.input().display_source();
    let display_items = u64::from(display_source.is_some());
    let display_bytes =
        display_source.map_or(0, |value| u64::try_from(value.len()).unwrap_or(u64::MAX));
    let sizing =
        RoadEditingAdmissionSizing::from_root(verified.root(), verified.preflight_counts());
    let candidate_live_upper = preallocation_live_upper_bound(
        verified.preflight_counts(),
        display_items,
        display_bytes,
        &sizing,
    );
    let live_bytes_before_scratch = builder
        .admitted_controlled_live_bytes()
        .saturating_add(candidate_live_upper);
    let live_headroom = limits
        .operation_budget()
        .get(crate::OperationResourceDimension::CompilerControlledLiveBytes)
        .saturating_sub(live_bytes_before_scratch);
    GeometryScratchAllowance {
        stage_base: sizing.alignment_input_scratch_bytes,
        live_headroom,
        live_bytes_before_scratch,
    }
}

fn accumulated_limit_error(
    dimension: CompileLimitDimension,
    limit: u64,
    observed: u64,
    verified: &VerifiedRoadEditingSource<'_>,
) -> DiagnosticBundle {
    let header = verified.root().module_header();
    DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
        dimension,
        limit,
        observed,
        Some(RoadEditingLocationFactory::verified_module_header(
            header.authoring_namespace_id(),
            header.source_document_key(),
        )),
        Some(header.authoring_namespace_id().into()),
    ))
}

fn lower_verified_source(
    observe: &mut super::native_bounds::Observer<'_>,
    verified: VerifiedRoadEditingSource<'_>,
    limits: &CompileProfile,
    remaining_geometry_points: u64,
    geometry_scratch_allowance: GeometryScratchAllowance,
) -> Result<AdmittedOfficialModule, DiagnosticBundle> {
    let root = verified.root();
    let counts = verified.preflight_counts();
    let admission_sizing = RoadEditingAdmissionSizing::from_root(root, counts);
    let locations = RoadEditingLocationFactory::from_verified_root(root);
    let profiles = geometry_profiles(root);
    let shared_namespace: Arc<str> = Arc::from(root.module_header().authoring_namespace_id());

    let alignments = lower_road_alignments(root, &locations, &shared_namespace).into_boxed_slice();
    let conflict_zone_regions =
        lower_conflict_zone_regions(root, &locations, &shared_namespace).into_boxed_slice();
    debug_assert_eq!(
        alignment_input_scratch_bytes_from_lowered(&alignments),
        admission_sizing.alignment_input_scratch_bytes,
        "wire-derived alignment scratch sizing must match the lowered temporary tree"
    );
    let top_level_declaration_count = usize::try_from(counts.declaration_count())
        .unwrap_or(usize::MAX)
        .saturating_sub(root.authoring_lanes().len())
        .saturating_sub(root.signal_phases().len());
    let mut declarations = Vec::<TypedAstDeclaration>::with_capacity(top_level_declaration_count);
    lower_independent_declarations(root, &locations, &shared_namespace, &mut declarations);
    lower_owner_scoped_declarations(root, &locations, &shared_namespace, &mut declarations);
    lower_topology_authoring_declarations(root, &locations, &shared_namespace, &mut declarations)?;
    lower_aggregate_declarations(root, &locations, &shared_namespace, &mut declarations);
    lower_policy_declarations(root, &locations, &shared_namespace, &mut declarations)?;
    debug_assert_eq!(declarations.len(), top_level_declaration_count);
    #[cfg(debug_assertions)]
    structure::assert_matches_lowered(
        admission_sizing.structure,
        &declarations,
        &alignments,
        &conflict_zone_regions,
    );

    let namespace = root.module_header().authoring_namespace_id();
    let geometry_usage = compile_authoring_geometry(
        observe,
        namespace,
        alignments,
        &mut declarations,
        profiles.accuracy,
        profiles.direction,
        GeometryCompilationBudget {
            #[cfg(test)]
            shared_surface_jets: limits.shared_surface_jets,
            station_row_byte_limit: geometry_scratch_allowance.live_headroom,
            point_limit: remaining_geometry_points
                .saturating_sub(counts.conflict_region_point_count()),
            // 暂存不单独设限：几何暂存只受预收费 base 加存续余量约束。
            scratch_limit: geometry_scratch_allowance
                .stage_base
                .saturating_add(geometry_scratch_allowance.live_headroom),
            live_headroom: geometry_scratch_allowance.live_headroom,
        },
    )
    .map_err(|error| {
        geometry_compilation_diagnostic(
            error,
            &verified,
            &locations,
            limits,
            geometry_scratch_allowance,
        )
    })?;
    debug_assert!(
        geometry_usage.peak_scratch_bytes
            <= geometry_scratch_allowance
                .stage_base
                .saturating_add(geometry_scratch_allowance.live_headroom)
    );
    let geometry_point_count = geometry_usage
        .output_point_count
        .saturating_add(counts.conflict_region_point_count());
    let geometry_source_range_count = geometry_usage.output_source_range_count;
    let geometry_output_bytes =
        size_bytes::<CanonicalPoint3F32Input>(geometry_usage.output_point_count)
            .saturating_add(size_bytes::<CompiledGeometrySourceRange>(
                geometry_source_range_count,
            ))
            .saturating_add(geometry_usage.station_bytes);
    let post_geometry_import_peak =
        geometry_output_bytes.saturating_add(admission_sizing.import_sort_bytes);
    if post_geometry_import_peak > geometry_scratch_allowance.live_headroom {
        return Err(geometry_compilation_diagnostic(
            GeometryCompilationError::LiveLimit {
                limit: geometry_scratch_allowance.live_headroom,
                observed: post_geometry_import_peak,
            },
            &verified,
            &locations,
            limits,
            geometry_scratch_allowance,
        ));
    }

    let header = root.module_header();
    let namespace = shared_namespace;
    let source_document_key: Arc<str> = Arc::from(header.source_document_key());
    let mut canonical_import_names: Vec<_> = header.imports().iter().collect();
    canonical_import_names.sort_unstable_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
    let imports = canonical_import_names
        .into_iter()
        .enumerate()
        .map(|(index, value)| ImportRecord {
            namespace: Arc::from(value),
            span: locations.module_owner_local(
                RoadEditingRelationKind::Import,
                RoadEditingRelationOccurrence::CanonicalSetOrdinal(
                    u32::try_from(index).expect("compile limits bound import ordinals"),
                ),
                &[RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ModuleHeader,
                    field_id: 2,
                }],
            ),
        })
        .collect::<Vec<_>>();
    let descriptor_imports = imports
        .iter()
        .map(|record| Arc::clone(&record.namespace))
        .collect::<Vec<_>>()
        .into_boxed_slice();

    let input = verified.input();
    let source_record_byte_len = u32::try_from(input.source_bytes().len())
        .expect("SourceBytesPerModule is represented by u32");
    let source_document = SourceDocumentDescriptor {
        source_document_key,
        source_document_digest: source_document_digest(input.source_bytes()),
        source_record_byte_len,
        authoring_namespace_id: Arc::clone(&namespace),
        origin: SourceDocumentOrigin::road_editing(input.display_source().map(Arc::from)),
    };
    let (source_documents, source_document_set_digest) =
        freeze_source_documents(&namespace, source_document, Vec::new());
    let provenance = header.provenance();
    let descriptor = SourceModuleDescriptor {
        authoring_namespace_id: namespace,
        source_language: SourceLanguage::RoadEditingSource,
        source_document_set_digest,
        source_document_set_digest_version: SOURCE_DOCUMENT_SET_DIGEST_VERSION,
        frontend_version: ROAD_EDITING_FRONTEND_VERSION,
        frontend_options_digest: frontend_options_digest(
            provenance.frontend_options_digest().0,
            profiles,
        ),
        generator_build_id: Arc::from(provenance.generator_build_id()),
        parameters_and_inputs_digest: provenance.parameters_and_inputs_digest().0,
        random_seed: provenance.random_seed().map(|value| value.value()),
        provenance: Arc::from(provenance.description()),
        imports: descriptor_imports,
    };

    let display_string_items = u64::from(input.display_source().is_some());
    let display_string_bytes = input
        .display_source()
        .map_or(0, |value| u64::try_from(value.len()).unwrap_or(u64::MAX));
    let controlled_live_bytes = controlled_live_bytes(
        counts,
        geometry_usage.output_point_count,
        geometry_source_range_count,
        locations.controlled_live_bytes(),
        display_string_items,
        display_string_bytes,
        &admission_sizing,
    )
    .saturating_add(geometry_usage.station_bytes);
    let import_count = u64::try_from(imports.len()).unwrap_or(u64::MAX);
    debug_assert_eq!(
        import_count,
        u64::try_from(header.imports().len()).unwrap_or(u64::MAX)
    );
    let preallocation_live_bytes = preallocation_live_upper_bound(
        counts,
        display_string_items,
        display_string_bytes,
        &admission_sizing,
    );
    let admission_peak_live_bytes = preallocation_live_bytes
        .saturating_add(
            admission_sizing
                .frontend_dynamic_live_upper_bound
                .max(geometry_usage.peak_output_and_scratch_bytes),
        )
        .max(preallocation_live_bytes.saturating_add(post_geometry_import_peak))
        .max(controlled_live_bytes)
        .max(counts.preflight_peak_scratch_bytes());
    debug_assert!(
        controlled_live_bytes <= preallocation_live_bytes.saturating_add(geometry_output_bytes),
        "retained RoadEditingSource payload exceeded its preallocation upper bound"
    );
    let typed_ast = TypedAstModule {
        passage_proof: root.module_header().passage_proof().map(|proof| {
            (
                crate::lir::passage_tool_key(proof.tool_version(), proof.rule_version()),
                proof.binding().0,
            )
        }),
        vehicle_design: super::design_vehicle::network(root.module_header()),
        descriptor,
        declaration_span: locations.module_header(),
        source_documents,
        imports: imports.into_boxed_slice(),
        geometry_profiles: Some(profiles),
        road_alignments: Box::default(),
        conflict_zone_regions,
        declarations: declarations.into_boxed_slice(),
    };
    Ok(AdmittedOfficialModule::new(
        typed_ast,
        ModuleResourceCounts {
            source_bytes: u64::from(source_record_byte_len),
            declaration_count: counts.declaration_count(),
            stable_entity_count: counts.declaration_count(),
            typed_ast_record_count: verified.typed_ast_record_count(),
            reference_count: counts.reference_count(),
            relation_occurrence_count: counts.relation_occurrence_count(),
            identity_field_occurrence_count: counts.identity_field_occurrence_count(),
            symbol_count: counts.symbol_count(),
            string_item_count: counts
                .string_item_count()
                .saturating_add(display_string_items),
            string_bytes: counts
                .total_string_bytes()
                .saturating_add(display_string_bytes),
            maneuver_gate_count: counts.maneuver_gate_count(),
            waiting_zone_count: counts.waiting_zone_count(),
            geometry_point_count,
            boundary_extent_count: counts.boundary_extent_count(),
            geometry_source_range_count,
            controlled_live_bytes,
            admission_peak_live_bytes,
        },
    ))
}

fn geometry_profiles(root: wire::RoadEditingSource<'_>) -> GeometryCompilationProfiles {
    let accuracy = match root.geometry_accuracy_profile() {
        wire::GeometryAccuracyProfile::Fine2Cm => GeometryAccuracyProfile::Fine2Cm,
        wire::GeometryAccuracyProfile::Balanced5Cm => GeometryAccuracyProfile::Balanced5Cm,
        wire::GeometryAccuracyProfile::Compact10Cm => GeometryAccuracyProfile::Compact10Cm,
        _ => unreachable!("semantic preflight accepts only closed accuracy profiles"),
    };
    let direction = match root.geometry_direction_profile() {
        wire::GeometryDirectionProfile::Smooth1Deg => GeometryDirectionProfile::Smooth1Deg,
        wire::GeometryDirectionProfile::Balanced2Deg => GeometryDirectionProfile::Balanced2Deg,
        wire::GeometryDirectionProfile::Compact5Deg => GeometryDirectionProfile::Compact5Deg,
        _ => unreachable!("semantic preflight accepts only closed direction profiles"),
    };
    GeometryCompilationProfiles {
        accuracy,
        direction,
    }
}

fn frontend_options_digest(
    generator_options_digest: [u8; 32],
    profiles: GeometryCompilationProfiles,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(ROAD_EDITING_FRONTEND_OPTIONS_DOMAIN);
    hasher.update([ROAD_EDITING_GEOMETRY_SEMANTICS_VERSION]);
    hasher.update([profiles.accuracy as u8, profiles.direction as u8]);
    hasher.update(generator_options_digest);
    hasher.finalize().into()
}

fn controlled_live_bytes(
    counts: RoadEditingPreflightCounts,
    geometry_point_count: u64,
    geometry_source_range_count: u64,
    location_context_bytes: u64,
    display_string_items: u64,
    display_string_bytes: u64,
    sizing: &RoadEditingAdmissionSizing,
) -> u64 {
    let string_items = counts
        .string_item_count()
        .saturating_add(display_string_items);
    retained_structure_upper_bound(counts, sizing.structure)
        // Typed AST/descriptor 与来源地址 backing 最多各拥有一份同一语义字符串。
        .saturating_add(
            counts
                .total_string_bytes()
                .saturating_add(display_string_bytes)
                .saturating_mul(2),
        )
        .saturating_add(string_items.saturating_mul(ARC_ALLOCATION_HEADER_BYTES.saturating_mul(2)))
        // local/self-qualified reference 共享 verified document identity 的 namespace Arc；
        // 只有 imported reference 仍为 owned target namespace 分配一份 Arc。
        .saturating_add(
            counts
                .external_namespace_reference_count()
                .saturating_mul(ARC_ALLOCATION_HEADER_BYTES.saturating_add(53)),
        )
        .saturating_add(size_bytes::<CanonicalPoint3F32Input>(geometry_point_count))
        .saturating_add(size_bytes::<CompiledGeometrySourceRange>(
            geometry_source_range_count,
        ))
        .saturating_add(location_context_bytes)
        .saturating_add(size_bytes::<SourceDocumentDescriptor>(1))
        .saturating_add(size_bytes::<ImportRecord>(sizing.import_count))
        .saturating_add(size_bytes::<Arc<str>>(sizing.import_count))
}

fn preallocation_live_upper_bound(
    counts: RoadEditingPreflightCounts,
    display_string_items: u64,
    display_string_bytes: u64,
    sizing: &RoadEditingAdmissionSizing,
) -> u64 {
    let string_items = counts
        .string_item_count()
        .saturating_add(display_string_items);
    let string_bytes = counts
        .total_string_bytes()
        .saturating_add(display_string_bytes);
    retained_structure_upper_bound(counts, sizing.structure)
        // alignment 临时树和显式 edge 曲线在几何编译期间与 retained 候选共存。
        .saturating_add(sizing.structure.authoring_curve_bytes)
        // Typed AST/descriptor payload 与 context 唯一 token payload 各一份。
        .saturating_add(string_bytes.saturating_mul(2))
        // Typed AST Arc allocation，加 context Arc slot 与 allocation。
        .saturating_add(
            string_items.saturating_mul(
                ARC_ALLOCATION_HEADER_BYTES
                    .saturating_mul(2)
                    .saturating_add(
                        u64::try_from(core::mem::size_of::<Arc<str>>()).unwrap_or(u64::MAX),
                    ),
            ),
        )
        .saturating_add(
            counts
                .external_namespace_reference_count()
                .saturating_mul(ARC_ALLOCATION_HEADER_BYTES.saturating_add(53)),
        )
        .saturating_add(LOCATION_CONTEXT_FIXED_UPPER_BOUND_BYTES)
        .saturating_add(size_bytes::<SourceDocumentDescriptor>(1))
        .saturating_add(size_bytes::<ImportRecord>(sizing.import_count))
        .saturating_add(size_bytes::<Arc<str>>(sizing.import_count))
}

fn retained_structure_upper_bound(
    counts: RoadEditingPreflightCounts,
    structure: StructureSizing,
) -> u64 {
    let owner_slice_allocations = counts
        .declaration_count()
        .saturating_add(counts.reference_count())
        .saturating_mul(ARC_ALLOCATION_HEADER_BYTES);
    structure
        .retained_bytes
        // 共享 owner 地址 backing 继续使用 occurrence 上界；字符串本体在调用方计量。
        .saturating_add(owner_slice_allocations)
        .saturating_add(size_bytes::<Arc<str>>(counts.string_item_count()))
}

fn geometry_compilation_diagnostic(
    error: GeometryCompilationError,
    verified: &VerifiedRoadEditingSource<'_>,
    locations: &RoadEditingLocationFactory,
    limits: &CompileProfile,
    scratch_allowance: GeometryScratchAllowance,
) -> DiagnosticBundle {
    if let GeometryCompilationError::ScratchLimit {
        limit: error_limit,
        observed,
    } = error
    {
        debug_assert_eq!(
            error_limit,
            scratch_allowance
                .stage_base
                .saturating_add(scratch_allowance.live_headroom)
        );
        return DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
            CompileLimitDimension::CompilerControlledLiveBytes,
            limits
                .operation_budget()
                .get(crate::OperationResourceDimension::CompilerControlledLiveBytes),
            scratch_allowance
                .live_bytes_before_scratch
                .saturating_add(observed.saturating_sub(scratch_allowance.stage_base)),
            Some(locations.module_header()),
            Some(
                verified
                    .root()
                    .module_header()
                    .authoring_namespace_id()
                    .into(),
            ),
        ));
    }
    if let GeometryCompilationError::LiveLimit {
        limit: error_limit,
        observed,
    } = error
    {
        debug_assert_eq!(error_limit, scratch_allowance.live_headroom);
        return DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
            CompileLimitDimension::CompilerControlledLiveBytes,
            limits
                .operation_budget()
                .get(crate::OperationResourceDimension::CompilerControlledLiveBytes),
            scratch_allowance
                .live_bytes_before_scratch
                .saturating_add(observed),
            Some(locations.module_header()),
            Some(
                verified
                    .root()
                    .module_header()
                    .authoring_namespace_id()
                    .into(),
            ),
        ));
    }
    if let GeometryCompilationError::StationCollision(sources) = error {
        let (first, second) = *sources;
        let key = verified.input().expected_source_document_key();
        return DiagnosticBundle::single(
            Diagnostic::invalid_road_editing_source_at(
                RoadEditingSourceViolation::NumericFreeze(
                    RoadEditingNumericViolation::IndistinguishableStations,
                ),
                Some("authoringLane.interiorCutStationsMeters"),
                key,
                Some(key),
                Some(second),
            )
            .with_related_location(first),
        );
    }
    if let GeometryCompilationError::Constraint(detail) = error {
        let (violation, location) = *detail;
        let key = verified.input().expected_source_document_key();
        return DiagnosticBundle::single(Diagnostic::invalid_road_editing_source_at(
            RoadEditingSourceViolation::NumericFreeze(violation),
            Some("roadEditingSource.authoringGeometry"),
            key,
            Some(key),
            Some(location),
        ));
    }
    let GeometryCompilationError::Numeric { error, source } = error else {
        unreachable!("resource limits were handled above")
    };
    let primary_location = source.unwrap_or_else(|| locations.module_header());
    if error.kind() == NumericFreezeKind::GeometryPointLimit {
        let limit = limits
            .canonical_capacity()
            .get(laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount);
        return DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
            CompileLimitDimension::GeometryPointCount,
            limit,
            limit.saturating_add(1),
            Some(primary_location),
            Some(
                verified
                    .root()
                    .module_header()
                    .authoring_namespace_id()
                    .into(),
            ),
        ));
    }
    if error.kind() == NumericFreezeKind::StationRowLimit {
        let limit = limits
            .operation_budget()
            .get(crate::OperationResourceDimension::CompilerControlledLiveBytes);
        return DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
            CompileLimitDimension::CompilerControlledLiveBytes,
            limit,
            scratch_allowance
                .live_bytes_before_scratch
                .saturating_add(scratch_allowance.live_headroom)
                .saturating_add(1),
            Some(locations.module_header()),
            Some(
                verified
                    .root()
                    .module_header()
                    .authoring_namespace_id()
                    .into(),
            ),
        ));
    }
    let violation = match error.kind() {
        NumericFreezeKind::NonFinite => RoadEditingNumericViolation::NonFinite,
        NumericFreezeKind::DivisionByZero => RoadEditingNumericViolation::DivisionByZero,
        NumericFreezeKind::SquareRootDomain => RoadEditingNumericViolation::SquareRootDomain,
        NumericFreezeKind::HorizontalDerivativeZero => {
            RoadEditingNumericViolation::HorizontalDerivativeZero
        }
        NumericFreezeKind::HorizontalDerivativeNotProvenNonZero => {
            RoadEditingNumericViolation::HorizontalDerivativeNotProvenNonZero
        }
        NumericFreezeKind::CoordinateOutOfRange => {
            RoadEditingNumericViolation::CoordinateOutOfRange
        }
        NumericFreezeKind::ApproximationNotConverged => {
            RoadEditingNumericViolation::ApproximationNotConverged
        }
        NumericFreezeKind::StationOutOfRange => RoadEditingNumericViolation::StationOutOfRange,
        NumericFreezeKind::StationMappingNotProven => {
            RoadEditingNumericViolation::StationMappingNotProven
        }
        NumericFreezeKind::GeometryTopologyMismatch => {
            RoadEditingNumericViolation::GeometryTopologyMismatch
        }
        NumericFreezeKind::SourceJoinGapExceeded => {
            RoadEditingNumericViolation::SourceJoinGapExceeded
        }
        NumericFreezeKind::DegenerateCanonicalSegment => {
            RoadEditingNumericViolation::DegenerateCanonicalSegment
        }
        NumericFreezeKind::DirectionDiscontinuity => {
            RoadEditingNumericViolation::DirectionDiscontinuity
        }
        NumericFreezeKind::LaneEdgeLengthOutOfRange => {
            RoadEditingNumericViolation::LaneEdgeLengthOutOfRange
        }
        NumericFreezeKind::GeometryPointLimit | NumericFreezeKind::StationRowLimit => {
            unreachable!("handled above")
        }
    };
    let input = verified.input();
    DiagnosticBundle::single(Diagnostic::invalid_road_editing_source_at(
        RoadEditingSourceViolation::NumericFreeze(violation),
        Some("roadEditingSource.authoringGeometry"),
        input.expected_source_document_key(),
        Some(input.expected_source_document_key()),
        Some(primary_location),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Compiler;
    use crate::road_editing::{
        AuthoringLaneInput, AuthoringLaneReference, CanonicalFrameInput, CanonicalFrameReference,
        FacilityBandInput, FacilityBandReference, JunctionInput, JunctionReference, LaneEdgeInput,
        LaneEdgeReference, LinearWidthProfile, ManeuverPathInput, MovementInput, MovementReference,
        ParkingFacilityInput, ParkingLaneAnchor, ParkingSpaceGeometry, ParkingSpaceInput,
        RoadAlignmentInput, RoadAlignmentReference, RoadCorridorInput, RoadCorridorReference,
        RoadEditingCorridorElement, RoadEditingCurveProgram, RoadEditingCurveSegment,
        RoadEditingDeclaration, RoadEditingLaneDirection, RoadEditingModuleHeader,
        RoadEditingPoint3, RoadEditingProvenance, RoadEditingSignalPhaseState,
        RoadEditingSourceModuleBuilder, RoadEditingSourceWriter, RoadEditingStationEnd,
        RoadSectionInput, RoadSectionReference, SignalControllerInput, SignalControllerReference,
        SignalGroupInput, SignalGroupReference, SignalPhaseInput, SignalPhaseReference,
    };
    use crate::{
        DiagnosticCode, RoadEditingAddressKind, RoadEditingDocumentIdentity, RoadEditingOwner,
        RoadEditingSubject, SignalAspect, SourceLocation,
    };
    use laneflow_static_contract::EntityKind;

    fn source_buffer(
        limits: &CompileProfile,
        namespace: &str,
        document_key: &str,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        source_buffer_with_profiles(
            limits,
            namespace,
            document_key,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
        )
    }

    fn source_buffer_with_profiles(
        limits: &CompileProfile,
        namespace: &str,
        document_key: &str,
        accuracy: GeometryAccuracyProfile,
        direction: GeometryDirectionProfile,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            namespace,
            document_key,
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder =
            RoadEditingSourceModuleBuilder::new(header, accuracy, direction, limits).unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame").unwrap(),
            ))
            .unwrap();
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn nested_sort_buffer(limits: &CompileProfile) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "roads/nested-sort",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame").unwrap(),
            ))
            .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new(
                    "edge-a",
                    10.0,
                    vec![LaneEdgeReference::local("edge-b").unwrap()],
                    None,
                )
                .unwrap(),
            ))
            .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("edge-b", 10.0, Vec::new(), None).unwrap(),
            ))
            .unwrap();
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn parking_virtual_anchor_buffer(
        limits: &CompileProfile,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "roads/parking-virtual",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame").unwrap(),
            ))
            .unwrap();
        let start = RoadEditingPoint3::try_new(0.0, 0.0, 0.0).unwrap();
        let end = RoadEditingPoint3::try_new(10.0, 0.0, 0.0).unwrap();
        let curve = || {
            RoadEditingCurveProgram::try_new(start, vec![RoadEditingCurveSegment::line(end)])
                .unwrap()
        };
        builder
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("edge-a", 10.0, Vec::new(), Some(curve())).unwrap(),
            ))
            .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("edge-b", 10.0, Vec::new(), Some(curve())).unwrap(),
            ))
            .unwrap();
        let anchor = |edge: &str, progress_meters| {
            ParkingLaneAnchor::try_new(LaneEdgeReference::local(edge).unwrap(), progress_meters)
                .unwrap()
        };
        builder
            .add_declaration(RoadEditingDeclaration::ParkingFacility(
                ParkingFacilityInput::try_new("parking-virtual")
                    .unwrap()
                    .with_virtual_capacity(
                        2,
                        vec![anchor("edge-a", 1.0), anchor("edge-b", 2.0)],
                        vec![anchor("edge-b", 3.0)],
                    ),
            ))
            .unwrap();
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn parking_space_anchor_buffer(
        limits: &CompileProfile,
        entry_progress_meters: f64,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let edge = LaneEdgeReference::local("edge").unwrap();
        complete_geometry_buffer_with_alignment_reference(
            limits,
            Vec::new(),
            "alignment",
            vec![RoadEditingDeclaration::ParkingSpace(
                ParkingSpaceInput::try_new(
                    "space",
                    ParkingLaneAnchor::try_new(edge.clone(), entry_progress_meters).unwrap(),
                    ParkingLaneAnchor::try_new(edge, 5.0).unwrap(),
                    ParkingSpaceGeometry::try_new(-3.0, 0.25, 5.5, 2.6).unwrap(),
                )
                .unwrap(),
            )],
        )
    }

    fn parking_virtual_anchor_overflow_buffer(
        limits: &CompileProfile,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let edge = LaneEdgeReference::local("edge").unwrap();
        let anchor =
            |progress_meters| ParkingLaneAnchor::try_new(edge.clone(), progress_meters).unwrap();
        complete_geometry_buffer_with_alignment_reference(
            limits,
            Vec::new(),
            "alignment",
            vec![RoadEditingDeclaration::ParkingFacility(
                ParkingFacilityInput::try_new("parking-virtual")
                    .unwrap()
                    .with_virtual_capacity(2, vec![anchor(10.0), anchor(2.0)], vec![anchor(3.0)]),
            )],
        )
    }

    fn signal_sort_buffer(limits: &CompileProfile) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "roads/signal-sort",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        let group = SignalGroupReference::local("group").unwrap();
        let controller = SignalControllerReference::local("controller").unwrap();
        let mut phase_references = Vec::new();
        let mut phases = Vec::new();
        for ordinal in 0..8 {
            let key = format!("phase-{ordinal}");
            phase_references.push(
                SignalPhaseReference::owner_scoped(vec!["controller".into()], key.clone()).unwrap(),
            );
            phases.push(
                SignalPhaseInput::try_new(
                    key,
                    1_000,
                    vec![
                        RoadEditingSignalPhaseState::try_new(group.clone(), SignalAspect::Green)
                            .unwrap(),
                    ],
                    controller.clone(),
                )
                .unwrap(),
            );
        }
        builder
            .add_declaration(RoadEditingDeclaration::SignalGroup(
                SignalGroupInput::try_new("group").unwrap(),
            ))
            .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::SignalController(
                SignalControllerInput::try_new("controller", 0, vec![group], phase_references)
                    .unwrap(),
            ))
            .unwrap();
        for phase in phases {
            builder
                .add_declaration(RoadEditingDeclaration::SignalPhase(phase))
                .unwrap();
        }
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn signal_duration_buffer(
        limits: &CompileProfile,
        document_key: &str,
        offset_milliseconds: u64,
        phase_durations: &[(&str, u64)],
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            document_key,
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        let group = SignalGroupReference::local("group").unwrap();
        let controller = SignalControllerReference::local("controller").unwrap();
        let mut phase_references = Vec::new();
        let mut phases = Vec::new();
        for (key, duration_milliseconds) in phase_durations {
            phase_references.push(
                SignalPhaseReference::owner_scoped(vec!["controller".into()], (*key).to_owned())
                    .unwrap(),
            );
            phases.push(
                SignalPhaseInput::try_new(
                    *key,
                    *duration_milliseconds,
                    vec![
                        RoadEditingSignalPhaseState::try_new(group.clone(), SignalAspect::Green)
                            .unwrap(),
                    ],
                    controller.clone(),
                )
                .unwrap(),
            );
        }
        builder
            .add_declaration(RoadEditingDeclaration::SignalGroup(
                SignalGroupInput::try_new("group").unwrap(),
            ))
            .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::SignalController(
                SignalControllerInput::try_new(
                    "controller",
                    offset_milliseconds,
                    vec![group],
                    phase_references,
                )
                .unwrap(),
            ))
            .unwrap();
        for phase in phases {
            builder
                .add_declaration(RoadEditingDeclaration::SignalPhase(phase))
                .unwrap();
        }
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn degenerate_geometry_buffer(
        limits: &CompileProfile,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "roads/main",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame").unwrap(),
            ))
            .unwrap();
        let point = RoadEditingPoint3::try_new(0.0, 0.0, 0.0).unwrap();
        let curve =
            RoadEditingCurveProgram::try_new(point, vec![RoadEditingCurveSegment::line(point)])
                .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("edge", 10.0, Vec::new(), Some(curve)).unwrap(),
            ))
            .unwrap();
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn complete_geometry_buffer(
        limits: &CompileProfile,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        complete_geometry_buffer_with_imports(limits, Vec::new())
    }

    fn complete_geometry_buffer_with_imports(
        limits: &CompileProfile,
        imports: Vec<String>,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        complete_geometry_buffer_with_alignment_reference(limits, imports, "alignment", Vec::new())
    }

    fn complete_geometry_buffer_with_alignment_reference(
        limits: &CompileProfile,
        imports: Vec<String>,
        corridor_alignment_key: &str,
        extra_declarations: Vec<RoadEditingDeclaration>,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "road-editing",
            imports,
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        let corridor = RoadCorridorReference::local("corridor").unwrap();
        let section =
            RoadSectionReference::owner_scoped(vec!["corridor".into()], "section").unwrap();
        let lane =
            AuthoringLaneReference::owner_scoped(vec!["corridor".into(), "section".into()], "lane")
                .unwrap();
        let facility =
            FacilityBandReference::owner_scoped(vec!["corridor".into()], "facility").unwrap();
        let edge = LaneEdgeReference::local("edge").unwrap();
        let curve = RoadEditingCurveProgram::try_new(
            RoadEditingPoint3::try_new(0.0, 0.0, 0.0).unwrap(),
            vec![RoadEditingCurveSegment::line(
                RoadEditingPoint3::try_new(10.0, 0.0, 0.0).unwrap(),
            )],
        )
        .unwrap();
        builder
            .add_alignment(
                RoadAlignmentInput::try_new(
                    "alignment",
                    CanonicalFrameReference::local("frame").unwrap(),
                    curve,
                )
                .unwrap(),
            )
            .unwrap();
        for declaration in [
            RoadEditingDeclaration::CanonicalFrame(CanonicalFrameInput::try_new("frame").unwrap()),
            RoadEditingDeclaration::RoadCorridor(
                RoadCorridorInput::try_new(
                    "corridor",
                    RoadAlignmentReference::try_new(corridor_alignment_key).unwrap(),
                    0.0,
                    RoadEditingStationEnd::AlignmentEnd,
                    section.clone(),
                    lane.clone(),
                    vec![
                        RoadEditingCorridorElement::RoadSection(section.clone()),
                        RoadEditingCorridorElement::FacilityBand(facility),
                    ],
                )
                .unwrap(),
            ),
            RoadEditingDeclaration::RoadSection(
                RoadSectionInput::try_new(
                    "section",
                    "motorLane",
                    vec![lane.clone()],
                    corridor.clone(),
                )
                .unwrap(),
            ),
            RoadEditingDeclaration::AuthoringLane(
                AuthoringLaneInput::try_new(
                    "lane",
                    edge.clone(),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(3.5, 3.5).unwrap(),
                    None,
                    section,
                )
                .unwrap(),
            ),
            RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("edge", 10.0, Vec::new(), None).unwrap(),
            ),
            RoadEditingDeclaration::FacilityBand(
                FacilityBandInput::try_new(
                    "facility",
                    "median",
                    LinearWidthProfile::try_new(1.0, 1.0).unwrap(),
                    corridor,
                )
                .unwrap(),
            ),
        ] {
            builder.add_declaration(declaration).unwrap();
        }
        for declaration in extra_declarations {
            builder.add_declaration(declaration).unwrap();
        }
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    fn direct_maneuver_buffer(
        limits: &CompileProfile,
    ) -> super::super::OwnedRoadEditingSourceBuffer {
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "road-editing/direct-maneuver",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            limits,
        )
        .unwrap();
        let entry = LaneEdgeReference::local("entry").unwrap();
        let exit = LaneEdgeReference::local("exit").unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame").unwrap(),
            ))
            .unwrap();
        for (ordinal, (edge, successor)) in
            [(entry.clone(), Some(exit.clone())), (exit.clone(), None)]
                .into_iter()
                .enumerate()
        {
            let suffix = if ordinal == 0 { "entry" } else { "exit" };
            let corridor_key = format!("corridor-{suffix}");
            let alignment_key = format!("alignment-{suffix}");
            let section =
                RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section").unwrap();
            let lane = AuthoringLaneReference::owner_scoped(
                vec![corridor_key.clone(), "section".into()],
                "lane",
            )
            .unwrap();
            let start_x = (ordinal as f64) * 10.0;
            let curve = RoadEditingCurveProgram::try_new(
                RoadEditingPoint3::try_new(start_x, 0.0, 0.0).unwrap(),
                vec![RoadEditingCurveSegment::line(
                    RoadEditingPoint3::try_new(start_x + 10.0, 0.0, 0.0).unwrap(),
                )],
            )
            .unwrap();
            builder
                .add_alignment(
                    RoadAlignmentInput::try_new(
                        alignment_key.clone(),
                        CanonicalFrameReference::local("frame").unwrap(),
                        curve,
                    )
                    .unwrap(),
                )
                .unwrap();
            for declaration in [
                RoadEditingDeclaration::RoadCorridor(
                    RoadCorridorInput::try_new(
                        corridor_key.clone(),
                        RoadAlignmentReference::try_new(alignment_key).unwrap(),
                        0.0,
                        RoadEditingStationEnd::AlignmentEnd,
                        section.clone(),
                        lane.clone(),
                        vec![RoadEditingCorridorElement::RoadSection(section.clone())],
                    )
                    .unwrap(),
                ),
                RoadEditingDeclaration::RoadSection(
                    RoadSectionInput::try_new(
                        "section",
                        "motorLane",
                        vec![lane],
                        RoadCorridorReference::local(corridor_key).unwrap(),
                    )
                    .unwrap(),
                ),
                RoadEditingDeclaration::AuthoringLane(
                    AuthoringLaneInput::try_new(
                        "lane",
                        edge.clone(),
                        RoadEditingLaneDirection::Forward,
                        LinearWidthProfile::try_new(3.5, 3.5).unwrap(),
                        None,
                        section,
                    )
                    .unwrap(),
                ),
                RoadEditingDeclaration::LaneEdge(
                    LaneEdgeInput::try_new(suffix, 10.0, successor.into_iter().collect(), None)
                        .unwrap(),
                ),
            ] {
                builder.add_declaration(declaration).unwrap();
            }
        }
        for declaration in [
            RoadEditingDeclaration::Junction(
                JunctionInput::try_new("junction", vec![entry.clone(), exit.clone()], Vec::new())
                    .unwrap(),
            ),
            RoadEditingDeclaration::Movement(
                MovementInput::try_new(
                    "movement",
                    JunctionReference::local("junction").unwrap(),
                    "entry",
                    "exit",
                )
                .unwrap(),
            ),
            RoadEditingDeclaration::ManeuverPath(
                ManeuverPathInput::try_new(
                    "path",
                    MovementReference::owner_scoped(vec!["junction".into()], "movement").unwrap(),
                    entry,
                    Vec::new(),
                    exit,
                )
                .unwrap(),
            ),
        ] {
            builder.add_declaration(declaration).unwrap();
        }
        RoadEditingSourceWriter::new(limits)
            .write(builder.finish().unwrap())
            .unwrap()
    }

    #[test]
    fn admission_owns_results_without_retaining_wire_bytes() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = source_buffer(&limits, "city", "roads/main");
        let expected_digest = source_document_digest(buffer.as_bytes());
        let mut builder = CompilationUnitBuilder::new(limits);
        let input =
            RoadEditingModuleInput::try_new("roads/main", buffer.as_bytes(), Some("save slot 7"))
                .unwrap();
        builder.add_road_editing_module(input).unwrap();
        drop(buffer);

        let unit = builder.build().unwrap();
        assert_eq!(unit.module_count(), 1);
        let descriptor = unit.module_descriptors().next().unwrap();
        assert_eq!(
            descriptor.source_language(),
            SourceLanguage::RoadEditingSource
        );
        assert_eq!(descriptor.authoring_namespace_id(), "city");
        let document = unit.source_document_descriptors().next().unwrap();
        assert_eq!(document.source_document_digest(), &expected_digest);
        assert_eq!(document.origin().display_source(), Some("save slot 7"));
    }

    #[test]
    fn descriptor_frontend_digest_binds_both_geometry_profile_codes() {
        let generator_digest = [0x5a; 32];
        let balanced = GeometryCompilationProfiles {
            accuracy: GeometryAccuracyProfile::Balanced5Cm,
            direction: GeometryDirectionProfile::Balanced2Deg,
        };
        let fine = GeometryCompilationProfiles {
            accuracy: GeometryAccuracyProfile::Fine2Cm,
            ..balanced
        };
        let smooth = GeometryCompilationProfiles {
            direction: GeometryDirectionProfile::Smooth1Deg,
            ..balanced
        };

        assert_ne!(
            frontend_options_digest(generator_digest, balanced),
            frontend_options_digest(generator_digest, fine)
        );
        assert_ne!(
            frontend_options_digest(generator_digest, balanced),
            frontend_options_digest(generator_digest, smooth)
        );
        assert_eq!(
            frontend_options_digest(generator_digest, balanced),
            frontend_options_digest(generator_digest, balanced)
        );

        let descriptor_digest = |accuracy, direction| {
            let limits = CompileProfile::single_network_10k_stable_entities();
            let buffer =
                source_buffer_with_profiles(&limits, "city", "roads/profiles", accuracy, direction);
            let mut builder = CompilationUnitBuilder::new(limits);
            builder
                .add_road_editing_module(
                    RoadEditingModuleInput::try_new("roads/profiles", buffer.as_bytes(), None)
                        .unwrap(),
                )
                .unwrap();
            *builder
                .build()
                .unwrap()
                .module_descriptors()
                .next()
                .unwrap()
                .frontend_options_digest()
        };
        assert_ne!(
            descriptor_digest(balanced.accuracy, balanced.direction),
            descriptor_digest(fine.accuracy, fine.direction)
        );
        assert_ne!(
            descriptor_digest(balanced.accuracy, balanced.direction),
            descriptor_digest(smooth.accuracy, smooth.direction)
        );
    }

    #[test]
    fn authoring_control_points_do_not_consume_the_canonical_precheck_budget() {
        let normal_limits = CompileProfile::single_network_10k_stable_entities();
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "roads/curves",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").unwrap(),
        )
        .unwrap();
        let mut source = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            &normal_limits,
        )
        .unwrap();
        source
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame").unwrap(),
            ))
            .unwrap();
        let point = |x| RoadEditingPoint3::try_new(x, 0.0, 0.0).unwrap();
        let curve = RoadEditingCurveProgram::try_new(
            point(0.0),
            vec![
                RoadEditingCurveSegment::cubic_bezier(point(3.0), point(7.0), point(10.0)),
                RoadEditingCurveSegment::cubic_bezier(point(13.0), point(17.0), point(20.0)),
            ],
        )
        .unwrap();
        source
            .add_alignment(
                RoadAlignmentInput::try_new(
                    "alignment",
                    CanonicalFrameReference::local("frame").unwrap(),
                    curve,
                )
                .unwrap(),
            )
            .unwrap();
        let buffer = RoadEditingSourceWriter::new(&normal_limits)
            .write(source.finish().unwrap())
            .unwrap();
        let limits =
            normal_limits.with_test_admission_limit(CompileLimitDimension::GeometryPointCount, 1);
        let mut builder = CompilationUnitBuilder::new(limits.clone());

        let input =
            RoadEditingModuleInput::try_new("roads/curves", buffer.as_bytes(), None).unwrap();
        let verified = verify_source(input, &limits, 0, 0, 0).unwrap();
        precheck_accumulated_counts(&builder, &limits, &verified)
            .expect("authoring control points must not consume the canonical output budget");
        assert!(
            builder.add_road_editing_module(input).is_err(),
            "an alignment without a corridor must still fail the topology closure"
        );
        assert_eq!(
            builder
                .admitted_canonical_lower_bound()
                .get(laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount),
            0
        );
        assert_eq!(
            builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    #[test]
    fn display_source_obeys_the_single_string_limit_before_retention() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = source_buffer(&limits, "city", "roads/display-source");
        let exact = "x".repeat(
            usize::try_from(
                limits
                    .source_limits()
                    .get(crate::SourceProcessingDimension::SingleStringBytes),
            )
            .unwrap(),
        );
        CompilationUnitBuilder::new(limits.clone())
            .add_road_editing_module(
                RoadEditingModuleInput::try_new(
                    "roads/display-source",
                    buffer.as_bytes(),
                    Some(&exact),
                )
                .unwrap(),
            )
            .expect("the inclusive display-source boundary must pass");

        let over_limit = format!("{exact}x");
        let mut rejected = CompilationUnitBuilder::new(limits);
        assert!(
            rejected
                .add_road_editing_module(
                    RoadEditingModuleInput::try_new(
                        "roads/display-source",
                        buffer.as_bytes(),
                        Some(&over_limit),
                    )
                    .unwrap(),
                )
                .is_err(),
            "boundary plus one must fail before display-source retention"
        );
        assert_eq!(
            rejected.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    #[test]
    fn small_module_does_not_reserve_the_global_remaining_point_capacity() {
        let normal_limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = source_buffer(&normal_limits, "city", "roads/main");
        let limits = normal_limits
            .with_test_admission_limit(CompileLimitDimension::CompilerControlledLiveBytes, 150_000);
        let mut builder = CompilationUnitBuilder::new(limits);

        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/main", buffer.as_bytes(), None).unwrap(),
            )
            .expect("small module must be charged for actual output rather than global headroom");
    }

    #[test]
    fn controlled_live_bytes_counts_geometry_source_range_backing_exactly() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer(&limits);
        let verified = verify_source(
            RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            &limits,
            0,
            0,
            0,
        )
        .unwrap();
        let counts =
            super::super::preflight::preflight_source(verified.root(), &limits, "road-editing", 0)
                .unwrap();
        let sizing = RoadEditingAdmissionSizing::from_root(verified.root(), counts);
        let without_ranges = controlled_live_bytes(counts, 6, 0, 0, 0, 0, &sizing);
        let range_count = 3;
        let with_ranges = controlled_live_bytes(counts, 6, range_count, 0, 0, 0, &sizing);

        assert_eq!(
            with_ranges - without_ranges,
            size_bytes::<CompiledGeometrySourceRange>(range_count)
        );
    }

    #[test]
    fn complete_geometry_controlled_live_boundary_includes_source_ranges() {
        let broad_limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer(&broad_limits);
        let mut broad_builder = CompilationUnitBuilder::new(broad_limits.clone());
        broad_builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            )
            .unwrap();
        let exact_live = broad_builder.build().unwrap().admission_peak_live_bytes;

        let exact_limits = broad_limits.clone().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            u32::try_from(exact_live).unwrap(),
        );
        CompilationUnitBuilder::new(exact_limits)
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            )
            .expect("the exact retained live boundary must pass");

        let rejected_limits = broad_limits.with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            u32::try_from(exact_live - 1).unwrap(),
        );
        let mut rejected_builder = CompilationUnitBuilder::new(rejected_limits);
        assert!(
            rejected_builder
                .add_road_editing_module(
                    RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None)
                        .unwrap(),
                )
                .is_err()
        );
        assert_eq!(
            rejected_builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    #[test]
    fn geometry_outputs_and_import_sort_share_one_live_boundary() {
        let broad = CompileProfile::single_network_1m_stable_entities();
        // 保持导入排序大于几何临时工作集，验证同一峰值的叠加边界。
        let imports = (0..1_032).map(|index| format!("dependency-{index:04}"));
        let buffer = complete_geometry_buffer_with_imports(&broad, imports.collect());
        let input =
            || RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap();
        let verified = verify_source(input(), &broad, 0, 0, 0).unwrap();
        let display_items = 0;
        let display_bytes = 0;
        let sizing =
            RoadEditingAdmissionSizing::from_root(verified.root(), verified.preflight_counts());
        let base = preallocation_live_upper_bound(
            verified.preflight_counts(),
            display_items,
            display_bytes,
            &sizing,
        );
        assert!(sizing.import_sort_bytes > 0);

        let admitted = lower_verified_source(
            &mut |_| {},
            verified,
            &broad,
            broad
                .canonical_capacity()
                .get(laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount),
            GeometryScratchAllowance {
                stage_base: sizing.alignment_input_scratch_bytes,
                live_headroom: u64::MAX,
                live_bytes_before_scratch: base,
            },
        )
        .unwrap();
        let (point_count, source_range_count) = admitted.typed_ast().declarations.iter().fold(
            (0_u64, 0_u64),
            |(points, ranges), declaration| match declaration {
                TypedAstDeclaration::LaneEdge(edge) => match &edge.geometry_authority {
                    crate::declaration::LaneEdgeGeometryAuthority::Compiled(geometry) => (
                        points.saturating_add(
                            u64::try_from(geometry.centerline_points.len()).unwrap(),
                        ),
                        ranges.saturating_add(u64::try_from(geometry.source_ranges.len()).unwrap()),
                    ),
                    _ => (points, ranges),
                },
                TypedAstDeclaration::FacilityBand(facility) => facility
                    .compiled_geometry
                    .as_ref()
                    .map_or((points, ranges), |geometry| {
                        (
                            points.saturating_add(
                                u64::try_from(geometry.centerline_points.len()).unwrap(),
                            ),
                            ranges.saturating_add(
                                u64::try_from(geometry.source_ranges.len()).unwrap(),
                            ),
                        )
                    }),
                _ => (points, ranges),
            },
        );
        let output_bytes =
            size_bytes::<CanonicalPoint3F32Input>(point_count).saturating_add(size_bytes::<
                CompiledGeometrySourceRange,
            >(
                source_range_count
            ));
        let exact_headroom = output_bytes.saturating_add(sizing.import_sort_bytes);
        assert!(output_bytes > 0, "fixture must retain compiled geometry");
        assert_eq!(
            admitted.typed_ast().imports.len(),
            usize::try_from(sizing.import_count).unwrap()
        );

        let verified = verify_source(input(), &broad, 0, 0, 0).unwrap();
        lower_verified_source(
            &mut |_| {},
            verified,
            &broad,
            broad
                .canonical_capacity()
                .get(laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount),
            GeometryScratchAllowance {
                stage_base: sizing.alignment_input_scratch_bytes,
                live_headroom: exact_headroom,
                live_bytes_before_scratch: base,
            },
        )
        .expect("the exact geometry-output plus import-sort boundary must pass");

        let verified = verify_source(input(), &broad, 0, 0, 0).unwrap();
        let rejected = lower_verified_source(
            &mut |_| {},
            verified,
            &broad,
            broad
                .canonical_capacity()
                .get(laneflow_static_contract::CanonicalNetworkDimension::GeometryPointCount),
            GeometryScratchAllowance {
                stage_base: sizing.alignment_input_scratch_bytes,
                live_headroom: exact_headroom - 1,
                live_bytes_before_scratch: base,
            },
        );
        assert!(
            rejected.is_err(),
            "boundary minus one must fail before import sort allocation"
        );
    }

    /// 预检核对的精确存续：既有 builder 存续 + 候选预分配上界 + 前端动态存续上界。
    fn exact_precheck_live(
        builder: &CompilationUnitBuilder,
        verified: &VerifiedRoadEditingSource<'_>,
    ) -> u32 {
        let display_source = verified.input().display_source();
        let display_items = u64::from(display_source.is_some());
        let display_bytes =
            display_source.map_or(0, |value| u64::try_from(value.len()).unwrap_or(u64::MAX));
        let sizing =
            RoadEditingAdmissionSizing::from_root(verified.root(), verified.preflight_counts());
        let live = builder
            .admitted_controlled_live_bytes()
            .saturating_add(preallocation_live_upper_bound(
                verified.preflight_counts(),
                display_items,
                display_bytes,
                &sizing,
            ))
            .saturating_add(sizing.frontend_dynamic_live_upper_bound);
        u32::try_from(live).expect("small fixture live bytes")
    }

    #[test]
    fn lowering_scratch_counts_root_and_nested_sort_views_together() {
        let broad = CompileProfile::single_network_10k_stable_entities();
        let buffer = nested_sort_buffer(&broad);
        let verified = verify_source(
            RoadEditingModuleInput::try_new("roads/nested-sort", buffer.as_bytes(), None).unwrap(),
            &broad,
            0,
            0,
            0,
        )
        .unwrap();
        let expected = size_bytes::<wire::LaneEdge<'_>>(2).saturating_add(size_bytes::<&str>(1));
        assert_eq!(
            lowering_sort_scratch_bytes(verified.root()),
            expected,
            "the lane-edge root sort stays live while one successor set is sorted"
        );

        // 暂存计入存续：精确存续边界通过，差一单位在提交候选前失败。
        let exact_live =
            exact_precheck_live(&CompilationUnitBuilder::new(broad.clone()), &verified);
        let limits = broad.clone().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            exact_live,
        );
        precheck_accumulated_counts(
            &CompilationUnitBuilder::new(limits.clone()),
            &limits,
            &verified,
        )
        .expect("the exact root-plus-nested scratch boundary must pass");

        let limits = broad.with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            exact_live - 1,
        );
        let builder = CompilationUnitBuilder::new(limits.clone());
        assert!(
            precheck_accumulated_counts(&builder, &limits, &verified).is_err(),
            "boundary minus one must fail before candidate commit"
        );
        assert_eq!(
            builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    #[test]
    fn lowering_scratch_counts_both_signal_orders_and_nested_view() {
        let broad = CompileProfile::single_network_10k_stable_entities();
        let buffer = signal_sort_buffer(&broad);
        let verified = verify_source(
            RoadEditingModuleInput::try_new("roads/signal-sort", buffer.as_bytes(), None).unwrap(),
            &broad,
            0,
            0,
            0,
        )
        .unwrap();
        let root = verified.root();
        let nested = size_bytes::<&str>(1).max(size_bytes::<wire::SignalPhaseState<'_>>(1));
        let expected = size_bytes::<usize>(1)
            .saturating_add(size_bytes::<usize>(8))
            .saturating_add(nested);
        assert_eq!(
            lowering_sort_scratch_bytes(root),
            expected,
            "signal lowering retains controller and phase order tables beside one nested view"
        );

        // 暂存计入存续：精确存续边界通过，差一单位在提交候选前失败。
        let exact_live =
            exact_precheck_live(&CompilationUnitBuilder::new(broad.clone()), &verified);
        let limits = broad.clone().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            exact_live,
        );
        precheck_accumulated_counts(
            &CompilationUnitBuilder::new(limits.clone()),
            &limits,
            &verified,
        )
        .expect("the exact signal order-plus-nested scratch boundary must pass");

        let limits = broad.with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            exact_live - 1,
        );
        let builder = CompilationUnitBuilder::new(limits.clone());
        assert!(
            precheck_accumulated_counts(&builder, &limits, &verified).is_err(),
            "boundary minus one must fail before signal lowering"
        );
        assert_eq!(
            builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    #[test]
    fn lowering_scratch_counts_authoring_lane_and_section_views_together() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer(&limits);
        let verified = verify_source(
            RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            &limits,
            0,
            0,
            0,
        )
        .unwrap();
        let root = verified.root();
        let expected = size_bytes::<wire::AuthoringLane<'_>>(
            u64::try_from(root.authoring_lanes().len()).unwrap(),
        )
        .saturating_add(size_bytes::<wire::RoadSection<'_>>(
            u64::try_from(root.road_sections().len()).unwrap(),
        ));

        assert_eq!(
            lowering_sort_scratch_bytes(root),
            expected,
            "section lowering retains the authoring-lane sort view"
        );
    }

    #[test]
    fn alignment_backing_and_later_lowering_views_are_gated_before_lowering() {
        let broad = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer(&broad);
        let verified = verify_source(
            RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            &broad,
            0,
            0,
            0,
        )
        .unwrap();
        let root = verified.root();
        let sizing = RoadEditingAdmissionSizing::from_root(root, verified.preflight_counts());
        let expected = alignment_input_scratch_bytes_from_root(root)
            .saturating_add(lowering_sort_scratch_bytes(root));
        assert_eq!(sizing.frontend_scratch_upper_bound, expected);
        assert!(sizing.alignment_input_scratch_bytes > 0);

        // 暂存计入存续：精确存续边界通过，差一单位在分配 alignment 树前失败。
        let exact_live =
            exact_precheck_live(&CompilationUnitBuilder::new(broad.clone()), &verified);
        let exact = broad.clone().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            exact_live,
        );
        precheck_accumulated_counts(
            &CompilationUnitBuilder::new(exact.clone()),
            &exact,
            &verified,
        )
        .expect("the exact alignment-plus-lowering boundary must pass before lowering");

        let rejected = broad.with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            exact_live - 1,
        );
        let builder = CompilationUnitBuilder::new(rejected.clone());
        assert!(
            precheck_accumulated_counts(&builder, &rejected, &verified).is_err(),
            "boundary minus one must fail before the alignment tree is allocated"
        );
        assert_eq!(
            builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    #[test]
    fn preflight_index_budget_failures_leave_builder_reusable() {
        let broad = CompileProfile::single_network_10k_stable_entities();
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "roads/main",
            Vec::new(),
            RoadEditingProvenance::direct("index budget").unwrap(),
        )
        .unwrap();
        let mut source = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            &broad,
        )
        .unwrap();
        for index in 0..2_048 {
            source
                .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                    CanonicalFrameInput::try_new(format!("frame-{index:08}")).unwrap(),
                ))
                .unwrap();
        }
        let large = RoadEditingSourceWriter::new(&broad)
            .write(source.finish().unwrap())
            .unwrap();
        let small = source_buffer(&broad, "city", "roads/main");
        // 上限恰好容纳小模块的准入峰值；大模块的预检索引在分配前超出。
        let mut probe = CompilationUnitBuilder::new(broad.clone());
        probe
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/main", small.as_bytes(), None).unwrap(),
            )
            .unwrap();
        let small_peak = u32::try_from(probe.build().unwrap().admission_peak_live_bytes).unwrap();
        let limits = broad.with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            small_peak,
        );
        let mut builder = CompilationUnitBuilder::new(limits);
        for _ in 0..32 {
            let input =
                RoadEditingModuleInput::try_new("roads/main", large.as_bytes(), None).unwrap();
            let error = match builder.add_road_editing_module(input) {
                Ok(_) => panic!("root key index exceeds scratch budget"),
                Err(error) => error,
            };
            assert!(matches!(
                error.diagnostics()[0].payload(),
                crate::DiagnosticPayload::CompileLimitExceeded {
                    dimension: CompileLimitDimension::CompilerControlledLiveBytes,
                    limit,
                    ..
                } if *limit == u64::from(small_peak)
            ));
            for dimension in [
                CompileLimitDimension::ModuleCount,
                CompileLimitDimension::SourceBytesTotal,
                CompileLimitDimension::TypedAstRecordCount,
                CompileLimitDimension::DeclarationCount,
            ] {
                assert_eq!(builder.already_admitted(dimension), 0);
            }
        }
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/main", small.as_bytes(), None).unwrap(),
            )
            .expect("the same namespace and document can be retried after failed preflight");
        assert_eq!(
            builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            1
        );
    }

    #[test]
    fn malformed_candidate_does_not_pollute_builder_and_retry_succeeds() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let mut builder = CompilationUnitBuilder::new(limits.clone());
        let malformed = [0_u8; 12];
        let input = RoadEditingModuleInput::try_new("bad", &malformed, None).unwrap();
        let Err(error) = builder.add_road_editing_module(input) else {
            panic!("malformed framing must fail");
        };
        let Some(SourceLocation::RoadEditing(location)) = error.diagnostics()[0].primary_location()
        else {
            panic!("wire failure must retain an input road-editing location");
        };
        assert!(matches!(
            location.document_identity(),
            RoadEditingDocumentIdentity::Input(_)
        ));

        let buffer = source_buffer(&limits, "city", "roads/main");
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/main", buffer.as_bytes(), None).unwrap(),
            )
            .unwrap();
        assert_eq!(builder.build().unwrap().module_count(), 1);
    }

    #[test]
    fn numeric_freeze_failure_is_structured_and_builder_remains_reusable() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let invalid = degenerate_geometry_buffer(&limits);
        let mut builder = CompilationUnitBuilder::new(limits.clone());
        let Err(error) = builder.add_road_editing_module(
            RoadEditingModuleInput::try_new("roads/main", invalid.as_bytes(), None).unwrap(),
        ) else {
            panic!("zero-length line must fail numeric freeze");
        };
        assert!(
            matches!(
                error.diagnostics()[0].payload(),
                crate::DiagnosticPayload::InvalidRoadEditingSource {
                    violation: RoadEditingSourceViolation::NumericFreeze(
                        RoadEditingNumericViolation::ApproximationNotConverged
                    ),
                    ..
                }
            ),
            "unexpected diagnostic: {:?}",
            error.diagnostics()[0].payload()
        );
        let Some(SourceLocation::RoadEditing(location)) = error.diagnostics()[0].primary_location()
        else {
            panic!("numeric failure must retain an exact road-editing location");
        };
        let RoadEditingSubject::OwnerLocal {
            owner: RoadEditingOwner::Address(owner),
            relation,
            occurrence: RoadEditingRelationOccurrence::OrderedProductOrdinal(0),
        } = location.subject()
        else {
            panic!("numeric failure must point at the degenerate source segment");
        };
        assert_eq!(*relation, RoadEditingRelationKind::CurveSegment);
        assert_eq!(
            owner.kind(),
            RoadEditingAddressKind::Declaration(EntityKind::LaneEdge)
        );
        assert_eq!(owner.local_key(location.context()), "edge");
        assert_eq!(
            location
                .property_path()
                .expect("segment location must carry a closed property path")
                .steps(),
            [RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::CurveSegment,
                field_id: 1,
            }]
        );
        let Some(SourceLocation::RoadEditing(location)) = error.diagnostics()[0].primary_location()
        else {
            panic!("numeric failure must retain a verified road-editing location");
        };
        assert!(matches!(
            location.document_identity(),
            RoadEditingDocumentIdentity::Verified(_)
        ));

        let valid = source_buffer(&limits, "city", "roads/main");
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/main", valid.as_bytes(), None).unwrap(),
            )
            .unwrap();
        assert_eq!(builder.build().unwrap().module_count(), 1);
    }

    #[test]
    fn accumulated_source_limit_failure_keeps_the_first_module() {
        let broad = CompileProfile::single_network_10k_stable_entities();
        let first = source_buffer(&broad, "city/a", "roads/a");
        let second = source_buffer(&broad, "city/b", "roads/b");
        let total_limit = u32::try_from(first.as_bytes().len() + second.as_bytes().len() - 1)
            .expect("small fixture");
        let limits = broad.with_test_source_byte_limits(10_000, total_limit);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/a", first.as_bytes(), None).unwrap(),
            )
            .unwrap();
        assert!(
            builder
                .add_road_editing_module(
                    RoadEditingModuleInput::try_new("roads/b", second.as_bytes(), None).unwrap(),
                )
                .is_err(),
            "second source must exceed accumulated bytes"
        );

        let unit = builder.build().unwrap();
        assert_eq!(unit.module_count(), 1);
        assert_eq!(
            unit.module_descriptors()
                .next()
                .unwrap()
                .authoring_namespace_id(),
            "city/a"
        );
    }

    #[test]
    fn common_admission_failure_does_not_commit_candidate_indexes() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let first = source_buffer(&limits, "city", "roads/a");
        let duplicate = source_buffer(&limits, "city", "roads/b");
        let retry = source_buffer(&limits, "city/other", "roads/b");
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/a", first.as_bytes(), None).unwrap(),
            )
            .unwrap();
        assert!(
            builder
                .add_road_editing_module(
                    RoadEditingModuleInput::try_new("roads/b", duplicate.as_bytes(), None).unwrap(),
                )
                .is_err(),
            "duplicate namespace must fail in common admission"
        );
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/b", retry.as_bytes(), None).unwrap(),
            )
            .unwrap();

        let unit = builder.build().unwrap();
        assert_eq!(unit.module_count(), 2);
        assert_eq!(unit.source_document_count(), 2);
    }

    #[test]
    fn road_editing_add_order_does_not_change_canonical_module_order() {
        fn order(reverse: bool) -> Vec<String> {
            let limits = CompileProfile::single_network_10k_stable_entities();
            let first = source_buffer(&limits, "city/a", "roads/a");
            let second = source_buffer(&limits, "city/b", "roads/b");
            let inputs = if reverse {
                [
                    ("roads/b", second.as_bytes()),
                    ("roads/a", first.as_bytes()),
                ]
            } else {
                [
                    ("roads/a", first.as_bytes()),
                    ("roads/b", second.as_bytes()),
                ]
            };
            let mut builder = CompilationUnitBuilder::new(limits);
            for (document_key, bytes) in inputs {
                builder
                    .add_road_editing_module(
                        RoadEditingModuleInput::try_new(document_key, bytes, None).unwrap(),
                    )
                    .unwrap();
            }
            builder
                .build()
                .unwrap()
                .module_descriptors()
                .map(|descriptor| descriptor.authoring_namespace_id().to_owned())
                .collect()
        }

        assert_eq!(order(false), order(true));
        assert_eq!(order(false), ["city/a", "city/b"]);
    }

    #[test]
    fn parking_facility_virtual_anchors_resolve_locations_through_admission() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = parking_virtual_anchor_buffer(&limits);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/parking-virtual", buffer.as_bytes(), None)
                    .unwrap(),
            )
            .expect("virtual anchors must lower without a closed property path panic");
        let unit = builder.build().unwrap();
        let facility = unit.modules[0]
            .declarations
            .iter()
            .find_map(|declaration| match declaration {
                TypedAstDeclaration::ParkingFacility(value) => Some(value),
                _ => None,
            })
            .expect("parking facility declaration");
        assert_eq!(facility.virtual_capacity, 2);
        assert_eq!(facility.virtual_entries.len(), 2);
        assert_eq!(facility.virtual_exits.len(), 1);

        let assert_anchor_locations =
            |anchors: &[crate::declaration::ParkingLaneAnchorDeclaration],
             relation: RoadEditingRelationKind,
             field_id: u16| {
                let mut ordinals = Vec::with_capacity(anchors.len());
                for anchor in anchors {
                    let SourceLocation::RoadEditing(location) = &anchor.lane_edge.span else {
                        panic!(
                            "virtual anchor lane-edge reference must carry a road-editing location"
                        );
                    };
                    let RoadEditingSubject::OwnerLocal {
                        owner: RoadEditingOwner::Address(owner),
                        relation: actual_relation,
                        occurrence: RoadEditingRelationOccurrence::CanonicalSetOrdinal(ordinal),
                    } = location.subject()
                    else {
                        panic!("virtual anchor must be an owner-local canonical-set occurrence");
                    };
                    assert_eq!(*actual_relation, relation);
                    assert_eq!(
                        owner.kind(),
                        RoadEditingAddressKind::Declaration(EntityKind::ParkingFacility)
                    );
                    assert_eq!(owner.local_key(location.context()), "parking-virtual");
                    assert_eq!(
                        location
                            .property_path()
                            .expect("virtual anchor property path")
                            .steps(),
                        [
                            RoadEditingPropertyStep::TableField {
                                table: RoadEditingTableKind::ParkingFacility,
                                field_id,
                            },
                            RoadEditingPropertyStep::TableField {
                                table: RoadEditingTableKind::ParkingLaneAnchor,
                                field_id: 0,
                            },
                        ]
                        .as_slice()
                    );
                    ordinals.push(*ordinal);
                }
                ordinals.sort_unstable();
                let expected = (0..u32::try_from(anchors.len()).unwrap()).collect::<Vec<_>>();
                assert_eq!(ordinals, expected);
            };
        assert_anchor_locations(
            &facility.virtual_entries,
            RoadEditingRelationKind::ParkingFacilityVirtualEntry,
            3,
        );
        assert_anchor_locations(
            &facility.virtual_exits,
            RoadEditingRelationKind::ParkingFacilityVirtualExit,
            4,
        );

        let mut entry_progress = facility
            .virtual_entries
            .iter()
            .map(|anchor| anchor.progress_mm)
            .collect::<Vec<_>>();
        entry_progress.sort_unstable();
        assert_eq!(entry_progress, [1_000, 2_000]);
        assert_eq!(
            facility
                .virtual_exits
                .iter()
                .map(|anchor| anchor.progress_mm)
                .collect::<Vec<_>>(),
            [3_000]
        );
    }

    #[test]
    fn complete_authoring_fixture_reaches_the_common_compiler_pipeline() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer(&limits);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            )
            .unwrap();
        let unit = builder.build().unwrap();

        let output = Compiler::new().compile(unit).unwrap();
        assert_eq!(output.lir().lane_edges().count(), 1);
        assert_eq!(output.lir().facility_bands().count(), 1);
        assert_eq!(
            output
                .lir()
                .facility_bands()
                .filter(|band| band.spatial_geometry().is_some())
                .count(),
            1
        );
    }

    #[test]
    fn direct_maneuver_without_internal_edges_reaches_the_common_compiler_pipeline() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = direct_maneuver_buffer(&limits);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new(
                    "road-editing/direct-maneuver",
                    buffer.as_bytes(),
                    None,
                )
                .unwrap(),
            )
            .unwrap();

        let output = Compiler::new().compile(builder.build().unwrap()).unwrap();
        let path = output.lir().maneuver_paths().next().unwrap();
        assert_eq!(path.edges().len(), 2);
        assert!(path.internal_edges().is_empty());
        assert_eq!(output.lir().junction_internal_edges().len(), 0);
    }

    #[test]
    fn geometry_scratch_limit_fails_before_candidate_commit() {
        let broad = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer(&broad);
        let limits =
            broad.with_test_admission_limit(CompileLimitDimension::CompilerControlledLiveBytes, 1);
        let mut builder = CompilationUnitBuilder::new(limits);
        let Err(error) = builder.add_road_editing_module(
            RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
        ) else {
            panic!("geometry scratch limit must reject the candidate");
        };
        assert!(matches!(
            error.diagnostics()[0].payload(),
            crate::DiagnosticPayload::CompileLimitExceeded {
                dimension: CompileLimitDimension::CompilerControlledLiveBytes,
                limit: 1,
                observed,
            } if *observed > 1
        ));
        assert_eq!(
            builder.admitted_source_usage(crate::SourceProcessingDimension::ModuleCount),
            0
        );
    }

    fn assert_declaration_leaf_location(
        diagnostic: &Diagnostic,
        entity: EntityKind,
        expected_owner_local_keys: &[&str],
        expected_local_key: &str,
        expected_steps: &[RoadEditingPropertyStep],
    ) {
        let Some(SourceLocation::RoadEditing(location)) = diagnostic.primary_location() else {
            panic!("diagnostic must carry a road-editing primary location");
        };
        let RoadEditingSubject::Declaration { address } = location.subject() else {
            panic!("leaf location must address the owning declaration");
        };
        assert_eq!(address.kind(), RoadEditingAddressKind::Declaration(entity));
        assert_eq!(
            address
                .owner_local_keys(location.context())
                .collect::<Vec<_>>(),
            expected_owner_local_keys
        );
        assert_eq!(address.local_key(location.context()), expected_local_key);
        assert_eq!(
            location
                .property_path()
                .expect("leaf location must carry a closed property path")
                .steps(),
            expected_steps
        );
    }

    #[test]
    fn signal_cycle_duration_overflow_points_at_overflowing_phase_duration_leaf() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = signal_duration_buffer(
            &limits,
            "roads/signal-cycle-overflow",
            0,
            &[
                ("phase-a-long", 9_007_199_254_740_991),
                ("phase-b-overflow", 1),
            ],
        );
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new(
                    "roads/signal-cycle-overflow",
                    buffer.as_bytes(),
                    None,
                )
                .unwrap(),
            )
            .unwrap();

        let Err(diagnostics) = Compiler::new().compile(builder.build().unwrap()) else {
            panic!("cycle duration overflow must fail the compile");
        };
        let diagnostic = diagnostics
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.code() == DiagnosticCode::SignalCycleDurationOverflow)
            .expect("cycle overflow diagnostic");
        assert_declaration_leaf_location(
            diagnostic,
            EntityKind::SignalPhase,
            &["controller"],
            "phase-b-overflow",
            &[RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::SignalPhase,
                field_id: 1,
            }],
        );
    }

    #[test]
    fn invalid_signal_controller_offset_points_at_offset_leaf() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer =
            signal_duration_buffer(&limits, "roads/signal-offset", 100, &[("phase-a", 100)]);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("roads/signal-offset", buffer.as_bytes(), None)
                    .unwrap(),
            )
            .unwrap();

        let Err(diagnostics) = Compiler::new().compile(builder.build().unwrap()) else {
            panic!("offset equal to the cycle duration must fail the compile");
        };
        let diagnostic = diagnostics
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.code() == DiagnosticCode::InvalidSignalControllerOffset)
            .expect("controller offset diagnostic");
        assert_declaration_leaf_location(
            diagnostic,
            EntityKind::SignalController,
            &[],
            "controller",
            &[RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::SignalController,
                field_id: 1,
            }],
        );
    }

    #[test]
    fn invalid_parking_anchor_progress_points_at_space_anchor_leaf() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        // 写入端与 preflight 只按全局上限放行 10.0m；10m 边的 HIR 可用闭区间是
        // [1mm, 9999mm]，端点净距拒绝恰好落在远端的 entry 锚点。
        let buffer = parking_space_anchor_buffer(&limits, 10.0);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            )
            .unwrap();

        let Err(diagnostics) = Compiler::new().compile(builder.build().unwrap()) else {
            panic!("anchor progress past the emitted edge length must fail the compile");
        };
        let mut matching = diagnostics
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.code() == DiagnosticCode::InvalidParkingAnchorProgress);
        let diagnostic = matching.next().expect("parking anchor progress diagnostic");
        assert_eq!(
            matching.count(),
            0,
            "only the entry anchor may be diagnosed"
        );
        assert_declaration_leaf_location(
            diagnostic,
            EntityKind::ParkingSpace,
            &[],
            "space",
            &[
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParkingSpace,
                    field_id: 2,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParkingLaneAnchor,
                    field_id: 1,
                },
            ],
        );
    }

    #[test]
    fn invalid_parking_anchor_progress_points_at_facility_virtual_anchor_leaf() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = parking_virtual_anchor_overflow_buffer(&limits);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
            )
            .unwrap();

        let Err(diagnostics) = Compiler::new().compile(builder.build().unwrap()) else {
            panic!("virtual anchor progress past the emitted edge length must fail the compile");
        };
        let mut matching = diagnostics
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.code() == DiagnosticCode::InvalidParkingAnchorProgress);
        let diagnostic = matching.next().expect("parking anchor progress diagnostic");
        assert_eq!(
            matching.count(),
            0,
            "only the out-of-range virtual entry may be diagnosed"
        );
        let Some(SourceLocation::RoadEditing(location)) = diagnostic.primary_location() else {
            panic!("diagnostic must carry a road-editing primary location");
        };
        let RoadEditingSubject::OwnerLocal {
            owner: RoadEditingOwner::Address(owner),
            relation,
            occurrence: RoadEditingRelationOccurrence::CanonicalSetOrdinal(_),
        } = location.subject()
        else {
            panic!("virtual anchor leaf must be an owner-local canonical-set occurrence");
        };
        assert_eq!(
            *relation,
            RoadEditingRelationKind::ParkingFacilityVirtualEntry
        );
        assert_eq!(
            owner.kind(),
            RoadEditingAddressKind::Declaration(EntityKind::ParkingFacility)
        );
        assert_eq!(owner.local_key(location.context()), "parking-virtual");
        assert_eq!(
            location
                .property_path()
                .expect("leaf location must carry a closed property path")
                .steps(),
            [
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParkingFacility,
                    field_id: 3,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParkingLaneAnchor,
                    field_id: 1,
                },
            ]
            .as_slice()
        );
    }

    #[test]
    fn corridor_alignment_mismatch_points_at_alignment_reference_leaf() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let buffer = complete_geometry_buffer_with_alignment_reference(
            &limits,
            Vec::new(),
            "missing-alignment",
            Vec::new(),
        );
        let mut builder = CompilationUnitBuilder::new(limits);
        let Err(diagnostics) = builder.add_road_editing_module(
            RoadEditingModuleInput::try_new("road-editing", buffer.as_bytes(), None).unwrap(),
        ) else {
            panic!("an unresolvable corridor alignment must fail admission");
        };
        let diagnostic = diagnostics
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.code() == DiagnosticCode::InvalidRoadEditingSource)
            .expect("numeric freeze diagnostic");
        assert!(matches!(
            diagnostic.payload(),
            crate::DiagnosticPayload::InvalidRoadEditingSource {
                violation: RoadEditingSourceViolation::NumericFreeze(
                    RoadEditingNumericViolation::GeometryTopologyMismatch
                ),
                ..
            }
        ));
        assert_declaration_leaf_location(
            diagnostic,
            EntityKind::RoadCorridor,
            &[],
            "corridor",
            &[RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::RoadCorridor,
                field_id: 1,
            }],
        );
    }
}
