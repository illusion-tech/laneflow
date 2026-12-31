//! RoadEditingSource authoring curve 到共同规范几何的有界两遍编译。

use crate::declaration::{
    AuthoringCurveSegmentGeometry, AuthoringLaneDirection, AuthoringStationEnd,
    AuthoringWidthProfile, CanonicalPoint3F32Input, CompiledFacilityBandGeometry,
    CompiledGeometrySourceRange, CompiledLaneEdgeGeometry, CurvePointRole, EdgeLength,
    FacilityBandDeclaration, LaneEdgeGeometryAuthority, OwnedCorridorElementReference,
    RoadAlignmentDeclaration, RoadSectionDeclaration, TypedAstDeclaration, TypedAstEntityAddress,
};
use crate::{GeometryAccuracyProfile, GeometryDirectionProfile, SourceLocation};

use super::geometry::{
    CurveSegment, NumericFreezeError, NumericFreezeKind, Point3, numeric_stack_scratch_bytes,
    quantize_point,
};
use super::station_proof::WidthBoundary;

mod budget;
mod cross_section;
mod curves;
mod program;

use self::budget::{
    alignment_input_scratch_bytes, charge_points, charge_source_ranges, remaining_points,
};
use self::curves::{
    OffsetCurveInput, closed_traffic_lane_edge_length, compile_explicit_curve_exact,
    compile_measured_alignment_reference, compile_offset_curve_exact, measure_alignment_reference,
    measure_explicit_curve, measure_offset_curve, station_vertex_limit_from_bytes,
};
use self::program::{ChordTarget, prepare_program};

#[cfg(test)]
use self::{budget::*, program::*};
#[cfg(test)]
use super::geometry::{ApproximationPointSink, ApproximationVertex};
#[cfg(test)]
use crate::declaration::AuthoringCurveProgramDeclaration;

pub(super) use self::budget::{
    GeometryCompilationBudget, GeometryCompilationError, GeometryCompilationUsage,
};
use self::budget::{GeometryScratchBudget, capacity_bytes, check_live_limit};
pub(super) use self::curves::{MemberOffsetEndpoints, derive_member_offset_endpoints};
#[cfg(test)]
pub(super) use self::curves::{
    compile_alignment_reference, compile_explicit_curve, compile_offset_curve,
};
use self::program::{point3, source_segment};
const MAX_SOURCE_JOIN_GAP_METERS: f32 = 0.005;

/// 参考线一站区间行：记录某源 segment 参数区间及其累计里程范围。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ReferenceStationRow {
    pub(super) station_error_meters: f64,
    pub(super) segment_ordinal: u32,
    pub(super) parameter_start: f64,
    pub(super) parameter_end: f64,
    pub(super) cumulative_start_meters: f64,
    pub(super) cumulative_end_meters: f64,
}

/// 站点定位结果：命中行号、源 segment 序号与段内参数。
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ReferenceStationPosition {
    pub(super) row_index: u32,
    pub(super) segment_ordinal: u32,
    pub(super) parameter: f64,
}

/// 按累计里程在站区间表中定位参考站点，越界时返回数值冻结错误。
#[cfg(test)]
pub(super) fn locate_reference_station(
    rows: &[ReferenceStationRow],
    station_meters: f64,
) -> Result<ReferenceStationPosition, NumericFreezeError> {
    if !station_meters.is_finite() || station_meters < 0.0 || rows.is_empty() {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    let row_index = rows.partition_point(|row| row.cumulative_end_meters < station_meters);
    let Some(row) = rows.get(row_index) else {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    };
    let parameter = parameter_in_station_row(row, station_meters)?;
    Ok(ReferenceStationPosition {
        row_index: u32::try_from(row_index)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?,
        segment_ordinal: row.segment_ordinal,
        parameter,
    })
}

/// 已编译完成的曲线：长度、规范点列与逐段来源范围。
pub(super) struct CompiledCurve {
    station: Option<std::sync::Arc<crate::declaration::StationEdgeProof>>,
    pub(super) length: EdgeLength,
    pub(super) points: Box<[CanonicalPoint3F32Input]>,
    pub(super) source_ranges: Box<[CompiledGeometrySourceRange]>,
}

/// 已编译的对齐参考：站区间表与各 segment 的水平正则性证明访问记录。
pub(super) struct CompiledAlignmentReference {
    pub(super) station_rows: Box<[ReferenceStationRow]>,
    pub(super) horizontal_regularity_visits: Box<[u32]>,
}

#[derive(Debug, Eq, PartialEq)]
struct AlignmentReferenceSizing {
    station_rows: usize,
    horizontal_regularity_visits: Box<[u32]>,
}

struct CompiledAlignmentEntry<'a> {
    #[cfg(test)]
    shared_surface_jets: bool,
    declaration: &'a RoadAlignmentDeclaration,
    reference: CompiledAlignmentReference,
}

enum CorridorMemberTarget<'a> {
    Lane(&'a crate::declaration::AuthoringLaneDeclaration),
    FacilityBand(&'a FacilityBandDeclaration),
}

struct CorridorMember<'a> {
    width_profile: AuthoringWidthProfile,
    target: CorridorMemberTarget<'a>,
}

enum ResolvedCorridorElement<'a> {
    RoadSection(&'a RoadSectionDeclaration),
    FacilityBand(&'a FacilityBandDeclaration),
}

struct GeometryDeclarationIndex<'a> {
    sections: Box<[&'a RoadSectionDeclaration]>,
    facility_bands: Box<[&'a FacilityBandDeclaration]>,
}

impl<'a> GeometryDeclarationIndex<'a> {
    fn new(
        declarations: &'a [TypedAstDeclaration],
        scratch: &mut GeometryScratchBudget,
    ) -> Result<Self, GeometryCompilationError> {
        let section_count = declarations
            .iter()
            .filter(|value| matches!(value, TypedAstDeclaration::RoadSection(_)))
            .count();
        let facility_count = declarations
            .iter()
            .filter(|value| matches!(value, TypedAstDeclaration::FacilityBand(_)))
            .count();
        scratch.reserve::<&RoadSectionDeclaration>(section_count)?;
        scratch.reserve::<&FacilityBandDeclaration>(facility_count)?;
        let mut sections = Vec::with_capacity(section_count);
        let mut facility_bands = Vec::with_capacity(facility_count);
        for declaration in declarations {
            match declaration {
                TypedAstDeclaration::RoadSection(value) => sections.push(value),
                TypedAstDeclaration::FacilityBand(value) => facility_bands.push(value),
                _ => {}
            }
        }
        sections.sort_unstable_by(|left, right| {
            left.header.source_address.cmp(&right.header.source_address)
        });
        facility_bands.sort_unstable_by(|left, right| {
            left.header.source_address.cmp(&right.header.source_address)
        });
        if sections
            .windows(2)
            .any(|pair| pair[0].header.source_address == pair[1].header.source_address)
            || facility_bands
                .windows(2)
                .any(|pair| pair[0].header.source_address == pair[1].header.source_address)
        {
            return Err(
                NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into(),
            );
        }
        Ok(Self {
            sections: sections.into_boxed_slice(),
            facility_bands: facility_bands.into_boxed_slice(),
        })
    }

    fn section(&self, address: &TypedAstEntityAddress) -> Option<&'a RoadSectionDeclaration> {
        self.sections
            .binary_search_by(|value| value.header.source_address.cmp(address))
            .ok()
            .map(|index| self.sections[index])
    }

    fn facility_band(
        &self,
        address: &TypedAstEntityAddress,
    ) -> Option<&'a FacilityBandDeclaration> {
        self.facility_bands
            .binary_search_by(|value| value.header.source_address.cmp(address))
            .ok()
            .map(|index| self.facility_bands[index])
    }
}

struct ResolvedCorridorPlan<'a> {
    corridor: &'a crate::declaration::RoadCorridorDeclaration,
    alignment: &'a RoadAlignmentDeclaration,
    elements: Box<[ResolvedCorridorElement<'a>]>,
    member_count: usize,
    reference_ordinal: usize,
}

struct PendingLaneGeometry {
    target: TypedAstEntityAddress,
    value: Option<CompiledLaneEdgeGeometry>,
}

struct PendingFacilityGeometry {
    target: TypedAstEntityAddress,
    value: Option<CompiledFacilityBandGeometry>,
}

/// 将全部道路对齐的编辑曲线编译为共同规范几何，并把结果写回对应声明。
#[allow(
    clippy::too_many_lines,
    reason = "几何编译在一个函数内完成全部声明的原子写回，#1613 拆分时保留为长函数例外"
)]
pub(super) fn compile_authoring_geometry(
    observe: &mut super::native_bounds::Observer<'_>,
    authoring_namespace_id: &str,
    mut alignments: Box<[RoadAlignmentDeclaration]>,
    declarations: &mut [TypedAstDeclaration],
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    budget: GeometryCompilationBudget,
) -> Result<GeometryCompilationUsage, GeometryCompilationError> {
    let GeometryCompilationBudget {
        #[cfg(test)]
        shared_surface_jets,
        station_row_byte_limit,
        point_limit: geometry_point_limit,
        scratch_limit: geometry_scratch_byte_limit,
        live_headroom,
    } = budget;
    // alignment records及其 segment backing 在整个几何阶段存续，属于 StageScratch；
    // 它们同时已包含在 admission 的候选 retained 上界中，因此 live gate 只叠加
    // `dynamic_*`，避免在 CompilerControlledLiveBytes 中重复收费。
    let alignment_input_scratch_bytes = alignment_input_scratch_bytes(&alignments).ok_or(
        GeometryCompilationError::ScratchLimit {
            limit: geometry_scratch_byte_limit,
            observed: u64::MAX,
        },
    )?;
    let mut scratch = GeometryScratchBudget::new(
        geometry_scratch_byte_limit,
        alignment_input_scratch_bytes,
        live_headroom,
    )?;
    for alignment in &mut alignments {
        prepare_program(&mut alignment.reference_line, &mut scratch)?;
    }
    for declaration in declarations.iter_mut() {
        if let TypedAstDeclaration::LaneEdge(edge) = declaration
            && let LaneEdgeGeometryAuthority::Authoring {
                explicit_curve: Some(program),
            } = &mut edge.geometry_authority
        {
            prepare_program(program, &mut scratch)?;
        }
    }
    let native_cache_bytes = scratch.dynamic_live();
    let plans = resolve_corridor_plans(
        authoring_namespace_id,
        &alignments,
        declarations,
        &mut scratch,
    )?;
    validate_station_partitions(&plans)?;
    // resolve 会先同时保留 typed index/alignment index/plan，随后释放前两者；live
    // 证据必须保留已经发生的历史峰值，不能只从后续当前工作集开始计量。
    let mut peak_output_and_scratch_bytes =
        check_live_limit(live_headroom, scratch.dynamic_peak(), 0, 0)?;
    let mut referenced_alignment_count = 0_usize;
    let mut regularity_visit_count = 0_usize;
    for (index, plan) in plans.iter().enumerate() {
        if index != 0
            && plans[index - 1].alignment.road_alignment_key == plan.alignment.road_alignment_key
        {
            continue;
        }
        referenced_alignment_count = referenced_alignment_count.checked_add(1).ok_or(
            GeometryCompilationError::ScratchLimit {
                limit: geometry_scratch_byte_limit,
                observed: u64::MAX,
            },
        )?;
        regularity_visit_count = regularity_visit_count
            .checked_add(plan.alignment.reference_line.segments.len())
            .ok_or(GeometryCompilationError::ScratchLimit {
                limit: geometry_scratch_byte_limit,
                observed: u64::MAX,
            })?;
    }
    let expected_lane_outputs = declarations
        .iter()
        .filter(|declaration| {
            matches!(
                declaration,
                TypedAstDeclaration::LaneEdge(edge)
                    if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
            )
        })
        .count();
    let expected_facility_outputs = declarations
        .iter()
        .filter(|declaration| {
            matches!(
                declaration,
                TypedAstDeclaration::FacilityBand(facility)
                    if facility.authoring_width_profile.is_some()
            )
        })
        .count();
    scratch.reserve::<CompiledAlignmentEntry<'_>>(referenced_alignment_count)?;
    scratch.reserve::<u32>(regularity_visit_count)?;
    scratch.reserve::<PendingLaneGeometry>(expected_lane_outputs)?;
    scratch.reserve::<PendingFacilityGeometry>(expected_facility_outputs)?;
    peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
        live_headroom,
        scratch.dynamic_live(),
        0,
        0,
    )?);
    let mut compiled_alignments = Vec::with_capacity(referenced_alignment_count);
    let mut lane_outputs = Vec::with_capacity(expected_lane_outputs);
    let mut facility_outputs = Vec::with_capacity(expected_facility_outputs);
    let cross_count = plans.iter().filter(|p| cross_section::needed(p)).count();
    type PendingSection = (
        TypedAstEntityAddress,
        std::sync::Arc<super::boundary::PublishedCrossSection>,
    );
    scratch.reserve::<PendingSection>(cross_count)?;
    let mut cross_outputs = Vec::with_capacity(cross_count);
    let mut station_row_count = 0_usize;
    let numeric_scratch_bytes = numeric_stack_scratch_bytes();
    let station_vertex_limit = station_vertex_limit_from_bytes(station_row_byte_limit)?;
    for plan in &plans {
        if compiled_alignments
            .last()
            .is_some_and(|entry: &CompiledAlignmentEntry<'_>| {
                entry.declaration.road_alignment_key == plan.alignment.road_alignment_key
            })
        {
            continue;
        }
        let scratch_vertex_limit = scratch
            .remaining_capacity::<ReferenceStationRow>()
            .saturating_add(1);
        let (transient_vertex_limit, limit_error) = if station_vertex_limit <= scratch_vertex_limit
        {
            (
                station_vertex_limit,
                NumericFreezeError::from(NumericFreezeKind::StationRowLimit),
            )
        } else {
            (
                scratch_vertex_limit,
                NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit),
            )
        };
        scratch.reserve_bytes(numeric_scratch_bytes)?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
            live_headroom,
            scratch.dynamic_live(),
            0,
            0,
        )?);
        let sizing_result = measure_alignment_reference(
            &plan.alignment.reference_line,
            transient_vertex_limit,
            limit_error,
        );
        scratch.release_bytes(numeric_scratch_bytes);
        let sizing = match sizing_result {
            Err(error) if error.kind() == NumericFreezeKind::GeometryPointLimit => {
                return Err(GeometryCompilationError::ScratchLimit {
                    limit: geometry_scratch_byte_limit,
                    observed: geometry_scratch_byte_limit.saturating_add(1),
                });
            }
            Err(error) => {
                return Err(
                    GeometryCompilationError::from(error).with_curve_numeric_source(
                        &plan.alignment.reference_line,
                        plan.alignment.span.clone(),
                    ),
                );
            }
            Ok(value) => value,
        };
        scratch.reserve::<ReferenceStationRow>(sizing.station_rows)?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
            live_headroom,
            scratch.dynamic_live(),
            0,
            0,
        )?);
        station_row_count = station_row_count.checked_add(sizing.station_rows).ok_or(
            GeometryCompilationError::ScratchLimit {
                limit: geometry_scratch_byte_limit,
                observed: u64::MAX,
            },
        )?;
        scratch.reserve_bytes(numeric_scratch_bytes)?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
            live_headroom,
            scratch.dynamic_live(),
            0,
            0,
        )?);
        let reference_result =
            compile_measured_alignment_reference(&plan.alignment.reference_line, sizing);
        scratch.release_bytes(numeric_scratch_bytes);
        let reference = reference_result
            .map_err(GeometryCompilationError::from)
            .map_err(|error| {
                error.with_curve_numeric_source(
                    &plan.alignment.reference_line,
                    plan.alignment.span.clone(),
                )
            })?;
        compiled_alignments.push(CompiledAlignmentEntry {
            #[cfg(test)]
            shared_surface_jets,
            declaration: plan.alignment,
            reference,
        });
    }

    let mut used_points = 0_u64;
    let mut used_source_ranges = 0_u64;

    for declaration in declarations.iter() {
        let TypedAstDeclaration::LaneEdge(edge) = declaration else {
            continue;
        };
        let LaneEdgeGeometryAuthority::Authoring {
            explicit_curve: Some(curve),
        } = &edge.geometry_authority
        else {
            continue;
        };
        scratch.reserve_bytes(numeric_scratch_bytes)?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
            live_headroom,
            scratch.dynamic_live(),
            used_points,
            used_source_ranges,
        )?);
        let expected_result = measure_explicit_curve(
            curve,
            accuracy,
            direction,
            remaining_points(geometry_point_limit, used_points)?,
        );
        scratch.release_bytes(numeric_scratch_bytes);
        let sizing = expected_result
            .map_err(GeometryCompilationError::from)
            .map_err(|error| error.with_curve_numeric_source(curve, edge.header.span.clone()))?;
        let next_used_points =
            charge_points(geometry_point_limit, used_points, sizing.point_count)?;
        let next_used_source_ranges =
            charge_source_ranges(live_headroom, used_source_ranges, sizing.source_range_count)?;
        scratch.reserve_bytes(numeric_scratch_bytes)?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
            live_headroom,
            scratch.dynamic_live(),
            next_used_points,
            next_used_source_ranges,
        )?);
        let compiled_result = compile_explicit_curve_exact(
            ChordTarget {
                publish: false,
                kind: laneflow_static_contract::EntityKind::LaneEdge,
                key: edge.header.source_address.local_key(),
                owners: edge.header.source_address.owner_local_keys(),
                backward: false,
                observe,
            },
            curve,
            accuracy,
            direction,
            sizing,
        );
        scratch.release_bytes(numeric_scratch_bytes);
        let compiled = compiled_result
            .map_err(GeometryCompilationError::from)
            .map_err(|error| error.with_curve_numeric_source(curve, edge.header.span.clone()))?;
        used_points = next_used_points;
        used_source_ranges = next_used_source_ranges;
        if lane_outputs.len() == expected_lane_outputs {
            return Err(
                NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into(),
            );
        }
        lane_outputs.push(PendingLaneGeometry {
            target: edge.header.source_address.clone(),
            value: Some(CompiledLaneEdgeGeometry {
                station: None,
                length: closed_traffic_lane_edge_length(compiled.length)
                    .map_err(GeometryCompilationError::from)
                    .map_err(|error| error.with_numeric_source(edge.header.span.clone()))?,
                canonical_frame: None,
                centerline_points: compiled.points,
                source_ranges: compiled.source_ranges,
            }),
        });
    }

    for plan in &plans {
        let authoring = plan
            .corridor
            .authoring_geometry
            .as_ref()
            .expect("resolved corridor plans retain authoring geometry");
        let alignment = compiled_alignments
            .binary_search_by(|entry| {
                entry
                    .declaration
                    .road_alignment_key
                    .as_bytes()
                    .cmp(plan.alignment.road_alignment_key.as_bytes())
            })
            .ok()
            .map(|index| &compiled_alignments[index])
            .ok_or(NumericFreezeError::from(
                NumericFreezeKind::GeometryTopologyMismatch,
            ))?;
        let station_end = match authoring.end_station {
            AuthoringStationEnd::Finite(value) => value,
            AuthoringStationEnd::AlignmentEnd => {
                alignment
                    .reference
                    .station_rows
                    .last()
                    .ok_or(NumericFreezeError::from(
                        NumericFreezeKind::StationOutOfRange,
                    ))?
                    .cumulative_end_meters
            }
        };

        let gaps = cross_section::gaps::collect(plan, &mut scratch)?;
        let width_count = plan.member_count + gaps.len();
        scratch.reserve::<CorridorMember<'_>>(plan.member_count)?;
        scratch.reserve::<AuthoringWidthProfile>(width_count)?;
        scratch.reserve::<MemberOffsetEndpoints>(width_count)?;
        let boundary_count = if cross_section::needed(plan) {
            width_count + 1
        } else {
            0
        };
        scratch.reserve::<WidthBoundary>(boundary_count)?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
            live_headroom,
            scratch.dynamic_live(),
            used_points,
            used_source_ranges,
        )?);
        let mut members = Vec::with_capacity(plan.member_count);
        expand_corridor_members(&mut members, &plan.elements);
        debug_assert_eq!(members.len(), plan.member_count);
        let cut_check_peak = validate_cut_stations(
            &members,
            [authoring.start_station_meters, station_end],
            plan,
            &mut scratch,
            used_points,
            used_source_ranges,
        )?;
        peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(cut_check_peak);
        let mut width_profiles = Vec::with_capacity(width_count);
        let mut gap_iter = gaps.iter().peekable();
        for (index, member) in members.iter().enumerate() {
            width_profiles.push(member.width_profile);
            if let Some(g) = gap_iter.next_if(|g| g.left == index) {
                width_profiles.push(g.gap.width);
            }
        }
        let width_rounding_error = if authoring.station_mapping_request.is_some() {
            super::station_proof::width_rounding_error(&width_profiles)
        } else {
            0.0
        };
        let mut boundaries = vec![WidthBoundary::default(); boundary_count];
        let offsets = derive_member_offset_endpoints(
            &width_profiles,
            cross_section::gaps::slot(&gaps, plan.reference_ordinal),
            |i, meters| {
                if let Some(boundary) = boundaries.get_mut(i) {
                    *boundary = WidthBoundary::new(meters);
                }
            },
        )?;

        if !boundaries.is_empty() {
            let proof = cross_section::compile(
                plan,
                alignment,
                &boundaries,
                &gaps,
                [authoring.start_station_meters, station_end],
                width_rounding_error,
                &mut scratch,
            )?;
            cross_outputs.push((
                plan.corridor.header.source_address.clone(),
                std::sync::Arc::new(proof),
            ));
            peak_output_and_scratch_bytes = peak_output_and_scratch_bytes.max(check_live_limit(
                live_headroom,
                scratch.dynamic_live(),
                used_points,
                used_source_ranges,
            )?);
        }
        for (member_index, member) in members.iter().enumerate() {
            let ordinal = cross_section::gaps::slot(&gaps, member_index);
            let offset = &offsets[ordinal];
            let corridor_domain = [authoring.start_station_meters, station_end];
            let count = match member.target {
                CorridorMemberTarget::Lane(lane) => lane.edge_chain.len(),
                CorridorMemberTarget::FacilityBand(_) => 1,
            };
            for index in 0..count {
                let (kind, target, lane_direction, edge_domain, source) = match member.target {
                    CorridorMemberTarget::FacilityBand(band) => (
                        laneflow_static_contract::EntityKind::FacilityBand,
                        &band.header.source_address,
                        AuthoringLaneDirection::Forward,
                        corridor_domain,
                        &band.header.span,
                    ),
                    CorridorMemberTarget::Lane(lane) => {
                        let geometry = lane
                            .authoring_geometry
                            .as_ref()
                            .expect("resolved lane geometry");
                        let forward = geometry.direction == AuthoringLaneDirection::Forward;
                        let [entry, exit] = if forward {
                            corridor_domain
                        } else {
                            [station_end, authoring.start_station_meters]
                        };
                        let cuts = &geometry.interior_cuts;
                        let start = index.checked_sub(1).map_or(entry, |i| cuts[i].0);
                        let end = cuts.get(index).map_or(exit, |cut| cut.0);
                        (
                            laneflow_static_contract::EntityKind::LaneEdge,
                            &lane.edge_chain[index].target_address,
                            geometry.direction,
                            if forward { [start, end] } else { [end, start] },
                            &lane.edge_chain[index].span,
                        )
                    }
                };
                scratch.reserve_bytes(numeric_scratch_bytes)?;
                peak_output_and_scratch_bytes =
                    peak_output_and_scratch_bytes.max(check_live_limit(
                        live_headroom,
                        scratch.dynamic_live(),
                        used_points,
                        used_source_ranges,
                    )?);
                let offset_input = OffsetCurveInput {
                    program: &alignment.declaration.reference_line,
                    reference: &alignment.reference,
                    corridor_start_meters: edge_domain[0],
                    corridor_end_meters: edge_domain[1],
                    width_domain: corridor_domain,
                    offset_start_meters: offset.start_meters,
                    offset_end_meters: offset.end_meters,
                };
                let sizing_result = measure_offset_curve(
                    authoring.station_mapping_request.is_some()
                        && kind == laneflow_static_contract::EntityKind::LaneEdge,
                    offset_input,
                    accuracy,
                    direction,
                    remaining_points(geometry_point_limit, used_points)?,
                );
                scratch.release_bytes(numeric_scratch_bytes);
                let sizing = sizing_result
                    .map_err(GeometryCompilationError::from)
                    .map_err(|error| {
                        error.with_curve_numeric_source(
                            &alignment.declaration.reference_line,
                            source.clone(),
                        )
                    })?;
                let next_used_points =
                    charge_points(geometry_point_limit, used_points, sizing.point_count)?;
                let next_used_source_ranges = charge_source_ranges(
                    live_headroom,
                    used_source_ranges,
                    sizing.source_range_count,
                )?;
                scratch.reserve_bytes(numeric_scratch_bytes)?;
                peak_output_and_scratch_bytes =
                    peak_output_and_scratch_bytes.max(check_live_limit(
                        live_headroom,
                        scratch.dynamic_live(),
                        next_used_points,
                        next_used_source_ranges,
                    )?);
                let mapped = authoring.station_mapping_request.is_some()
                    && kind == laneflow_static_contract::EntityKind::LaneEdge;
                let count = sizing.point_count.saturating_sub(1);
                let work_bytes = if mapped {
                    if count > 4096 {
                        return Err(GeometryCompilationError::Constraint(Box::new((
                            crate::RoadEditingNumericViolation::StationMappingNotProven,
                            source.clone(),
                        ))));
                    }
                    let output_bytes = (count as u64)
                        .saturating_mul(size_of::<crate::declaration::StationChordProof>() as u64)
                        .saturating_add(
                            (size_of::<crate::declaration::StationEdgeProof>()
                                + 2 * size_of::<usize>()) as u64,
                        );
                    scratch.station_bytes = scratch.station_bytes.saturating_add(output_bytes);
                    (count as u64).saturating_mul(size_of::<super::station_proof::Chord>() as u64)
                } else {
                    0
                };
                scratch.reserve_bytes(work_bytes)?;
                peak_output_and_scratch_bytes =
                    peak_output_and_scratch_bytes.max(check_live_limit(
                        live_headroom,
                        scratch.dynamic_live(),
                        next_used_points,
                        next_used_source_ranges,
                    )?);
                let compiled_result = compile_offset_curve_exact(
                    ChordTarget {
                        publish: mapped,
                        kind,
                        key: target.local_key(),
                        owners: target.owner_local_keys(),
                        backward: lane_direction == AuthoringLaneDirection::Backward,
                        observe,
                    },
                    offset_input,
                    lane_direction,
                    accuracy,
                    direction,
                    sizing,
                );
                scratch.release_bytes(work_bytes);
                scratch.release_bytes(numeric_scratch_bytes);
                let compiled = compiled_result
                    .map_err(GeometryCompilationError::from)
                    .map_err(|error| {
                        error.with_curve_numeric_source(
                            &alignment.declaration.reference_line,
                            source.clone(),
                        )
                    })?;
                used_points = next_used_points;
                used_source_ranges = next_used_source_ranges;
                match &member.target {
                    CorridorMemberTarget::Lane(_) => {
                        if lane_outputs.len() == expected_lane_outputs {
                            return Err(NumericFreezeError::from(
                                NumericFreezeKind::GeometryTopologyMismatch,
                            )
                            .into());
                        }
                        lane_outputs.push(PendingLaneGeometry {
                            target: (*target).clone(),
                            value: Some(CompiledLaneEdgeGeometry {
                                station: compiled.station,
                                length: closed_traffic_lane_edge_length(compiled.length)
                                    .map_err(GeometryCompilationError::from)
                                    .map_err(|error| error.with_numeric_source(source.clone()))?,
                                canonical_frame: Some(
                                    alignment.declaration.canonical_frame.clone(),
                                ),
                                centerline_points: compiled.points,
                                source_ranges: compiled.source_ranges,
                            }),
                        });
                    }
                    CorridorMemberTarget::FacilityBand(_) => {
                        if facility_outputs.len() == expected_facility_outputs {
                            return Err(NumericFreezeError::from(
                                NumericFreezeKind::GeometryTopologyMismatch,
                            )
                            .into());
                        }
                        facility_outputs.push(PendingFacilityGeometry {
                            target: target.clone(),
                            value: Some(CompiledFacilityBandGeometry {
                                station: if authoring.station_mapping_request.is_some() {
                                    Some(super::station_proof::band(
                                        crate::RoadEditingTableKind::FacilityBand,
                                        [boundaries[ordinal], boundaries[ordinal + 1]],
                                        member.width_profile,
                                        corridor_domain,
                                        width_rounding_error,
                                        alignment
                                            .reference
                                            .station_rows
                                            .last()
                                            .unwrap()
                                            .station_error_meters,
                                        source,
                                    )?)
                                } else {
                                    None
                                },
                                length: compiled.length,
                                canonical_frame: alignment.declaration.canonical_frame.clone(),
                                centerline_points: compiled.points,
                                source_ranges: compiled.source_ranges,
                            }),
                        });
                    }
                }
            }
        }
        scratch.release::<cross_section::gaps::Positioned>(gaps.len());
        drop(gaps);
        drop(offsets);
        drop(boundaries);
        scratch.release::<WidthBoundary>(boundary_count);
        drop(width_profiles);
        drop(members);
        scratch.release::<MemberOffsetEndpoints>(width_count);
        scratch.release::<AuthoringWidthProfile>(width_count);
        scratch.release::<CorridorMember<'_>>(plan.member_count);
    }

    lane_outputs.sort_unstable_by(|left, right| left.target.cmp(&right.target));
    facility_outputs.sort_unstable_by(|left, right| left.target.cmp(&right.target));
    if lane_outputs
        .windows(2)
        .any(|pair| pair[0].target == pair[1].target)
        || facility_outputs
            .windows(2)
            .any(|pair| pair[0].target == pair[1].target)
    {
        return Err(NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into());
    }

    if expected_lane_outputs != lane_outputs.len()
        || expected_facility_outputs != facility_outputs.len()
        || declarations.iter().any(|declaration| match declaration {
            TypedAstDeclaration::LaneEdge(edge)
                if matches!(
                    edge.geometry_authority,
                    LaneEdgeGeometryAuthority::Authoring { .. }
                ) =>
            {
                lane_outputs
                    .binary_search_by(|output| output.target.cmp(&edge.header.source_address))
                    .is_err()
            }
            TypedAstDeclaration::FacilityBand(facility)
                if facility.authoring_width_profile.is_some() =>
            {
                facility_outputs
                    .binary_search_by(|output| output.target.cmp(&facility.header.source_address))
                    .is_err()
            }
            _ => false,
        })
    {
        return Err(NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into());
    }

    let plan_count = plans.len();
    let resolved_element_count = plans
        .iter()
        .try_fold(0_usize, |total, plan| {
            total.checked_add(plan.elements.len())
        })
        .ok_or(GeometryCompilationError::ScratchLimit {
            limit: geometry_scratch_byte_limit,
            observed: u64::MAX,
        })?;
    cross_outputs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    drop(plans);
    scratch.release::<ResolvedCorridorElement<'_>>(resolved_element_count);
    scratch.release::<ResolvedCorridorPlan<'_>>(plan_count);
    drop(compiled_alignments);
    scratch.release::<ReferenceStationRow>(station_row_count);
    scratch.release::<u32>(regularity_visit_count);
    scratch.release::<CompiledAlignmentEntry<'_>>(referenced_alignment_count);

    for declaration in declarations.iter_mut() {
        match declaration {
            TypedAstDeclaration::LaneEdge(edge) => {
                if matches!(
                    edge.geometry_authority,
                    LaneEdgeGeometryAuthority::Authoring { .. }
                ) {
                    let index = lane_outputs
                        .binary_search_by(|output| output.target.cmp(&edge.header.source_address))
                        .expect("geometry targets were prevalidated before atomic replacement");
                    let geometry = lane_outputs[index]
                        .value
                        .take()
                        .expect("each prevalidated geometry target is consumed once");
                    edge.geometry_authority = LaneEdgeGeometryAuthority::Compiled(geometry);
                }
            }
            TypedAstDeclaration::RoadCorridor(corridor) => {
                corridor.cross_section = cross_outputs
                    .binary_search_by(|(address, _)| address.cmp(&corridor.header.source_address))
                    .ok()
                    .map(|i| cross_outputs[i].1.clone());
                corridor.authoring_geometry = None;
            }
            TypedAstDeclaration::RoadSection(section) => {
                section.extents = Box::new([]);
                for lane in &mut section.lanes {
                    lane.authoring_geometry = None;
                }
            }
            TypedAstDeclaration::FacilityBand(facility)
                if facility.authoring_width_profile.is_some() =>
            {
                let index = facility_outputs
                    .binary_search_by(|output| output.target.cmp(&facility.header.source_address))
                    .expect("geometry targets were prevalidated before atomic replacement");
                facility.compiled_geometry = facility_outputs[index].value.take();
                facility.authoring_width_profile = None;
            }
            _ => {}
        }
    }
    debug_assert!(lane_outputs.iter().all(|output| output.value.is_none()));
    debug_assert!(facility_outputs.iter().all(|output| output.value.is_none()));
    drop(cross_outputs);
    scratch.release::<PendingSection>(cross_count);
    drop(lane_outputs);
    drop(facility_outputs);
    scratch.release::<PendingLaneGeometry>(expected_lane_outputs);
    scratch.release::<PendingFacilityGeometry>(expected_facility_outputs);
    drop(alignments);
    scratch.release_bytes(native_cache_bytes);
    debug_assert_eq!(scratch.live, alignment_input_scratch_bytes);
    Ok(GeometryCompilationUsage {
        station_bytes: scratch.station_bytes,
        output_point_count: used_points,
        output_source_range_count: used_source_ranges,
        peak_scratch_bytes: scratch.peak,
        peak_output_and_scratch_bytes,
    })
}

fn validate_cut_stations(
    members: &[CorridorMember<'_>],
    domain: [f64; 2],
    plan: &ResolvedCorridorPlan<'_>,
    scratch: &mut GeometryScratchBudget,
    used_points: u64,
    source_ranges: u64,
) -> Result<u64, GeometryCompilationError> {
    let cuts = || {
        members
            .iter()
            .filter_map(|member| match member.target {
                CorridorMemberTarget::Lane(lane) => lane.authoring_geometry.as_ref(),
                CorridorMemberTarget::FacilityBand(_) => None,
            })
            .flat_map(|geometry| geometry.interior_cuts.iter())
    };
    let corridor = &plan.corridor.header.span;
    let g = plan.corridor.authoring_geometry.as_ref().expect("resolved");
    let ends = || {
        g.extents
            .iter()
            .chain(plan.elements.iter().flat_map(|e| match e {
                ResolvedCorridorElement::RoadSection(s) => s.extents.iter(),
                _ => [].iter(),
            }))
            .flat_map(|e| {
                e.ends.iter().enumerate().filter_map(move |(i, s)| match s {
                    super::BoundaryStation::Fixed(s) => Some((*s, e.station_source(i))),
                    _ => None,
                })
            })
            .chain(
                g.gaps
                    .iter()
                    .chain(plan.elements.iter().flat_map(|e| match e {
                        ResolvedCorridorElement::RoadSection(s) => s.gaps.iter(),
                        _ => [].iter(),
                    }))
                    .flat_map(|g| g.support.iter())
                    .flat_map(|s| {
                        s.ends
                            .iter()
                            .enumerate()
                            .filter_map(move |(i, end)| match end {
                                super::BoundaryStation::Fixed(v) => Some((*v, s.station_source(i))),
                                _ => None,
                            })
                    }),
            )
    };
    let count = cuts().count() + ends().count();
    if count == 0 {
        return Ok(0);
    }
    let capacity = count
        .checked_add(2)
        .ok_or(GeometryCompilationError::ScratchLimit {
            limit: scratch.limit,
            observed: u64::MAX,
        })?;
    type Witness = (u64, f64, SourceLocation);
    scratch.reserve::<Witness>(capacity)?;
    let peak = check_live_limit(
        scratch.live_headroom,
        scratch.dynamic_live(),
        used_points,
        source_ranges,
    )?;
    let mut witnesses = Vec::with_capacity(capacity);
    let encode = |station, source: &SourceLocation| {
        super::cut_stations::local_millimetres(domain[0], station).ok_or_else(|| {
            GeometryCompilationError::from(NumericFreezeError::from(
                NumericFreezeKind::StationOutOfRange,
            ))
            .with_numeric_source(source.clone())
        })
    };
    witnesses.push((0, domain[0], corridor.clone()));
    witnesses.push((encode(domain[1], corridor)?, domain[1], corridor.clone()));
    for (station, source) in cuts() {
        if !(domain[0] < *station && *station < domain[1]) {
            return Err(GeometryCompilationError::from(NumericFreezeError::from(
                NumericFreezeKind::StationOutOfRange,
            ))
            .with_numeric_source(source.clone()));
        }
        witnesses.push((encode(*station, source)?, *station, source.clone()));
    }
    for (station, source) in ends() {
        if !(domain[0]..=domain[1]).contains(&station) {
            return Err(cross_section::not_proven(&source));
        }
        witnesses.push((encode(station, &source)?, station, source));
    }
    witnesses.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    for pair in witnesses.windows(2) {
        if pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1 {
            return Err(GeometryCompilationError::StationCollision(Box::new((
                pair[0].2.clone(),
                pair[1].2.clone(),
            ))));
        }
    }
    drop(witnesses);
    scratch.release::<Witness>(capacity);
    Ok(peak)
}

fn resolve_corridor_plans<'a>(
    authoring_namespace_id: &str,
    alignments: &'a [RoadAlignmentDeclaration],
    declarations: &'a [TypedAstDeclaration],
    scratch: &mut GeometryScratchBudget,
) -> Result<Vec<ResolvedCorridorPlan<'a>>, GeometryCompilationError> {
    let index = GeometryDeclarationIndex::new(declarations, scratch)?;
    scratch.reserve::<&RoadAlignmentDeclaration>(alignments.len())?;
    let mut alignment_index: Vec<_> = Vec::with_capacity(alignments.len());
    alignment_index.extend(alignments);
    alignment_index.sort_unstable_by(|left, right| {
        left.road_alignment_key
            .as_bytes()
            .cmp(right.road_alignment_key.as_bytes())
    });
    if alignment_index
        .windows(2)
        .any(|pair| pair[0].road_alignment_key == pair[1].road_alignment_key)
    {
        return Err(NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into());
    }

    let corridor_count = declarations
        .iter()
        .filter(|value| {
            matches!(
                value,
                TypedAstDeclaration::RoadCorridor(corridor)
                    if corridor.authoring_geometry.is_some()
            )
        })
        .count();
    scratch.reserve::<ResolvedCorridorPlan<'_>>(corridor_count)?;
    let mut plans = Vec::with_capacity(corridor_count);
    for declaration in declarations {
        let TypedAstDeclaration::RoadCorridor(corridor) = declaration else {
            continue;
        };
        let Some(authoring) = &corridor.authoring_geometry else {
            continue;
        };
        let alignment = alignment_index
            .binary_search_by(|value| {
                value
                    .road_alignment_key
                    .as_bytes()
                    .cmp(authoring.road_alignment_key.as_bytes())
            })
            .ok()
            .map(|ordinal| alignment_index[ordinal])
            .ok_or_else(|| GeometryCompilationError::Numeric {
                error: NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch),
                source: Some(authoring.road_alignment_key_span.clone()),
            })?;
        let corridor_key = corridor.header.source_address.local_key().as_ref();
        if corridor.reference_section.module_namespace.as_ref() != authoring_namespace_id
            || authoring.reference_lane.module_namespace.as_ref() != authoring_namespace_id
            || !address_has_owners(&corridor.reference_section.target_address, &[corridor_key])
        {
            return Err(
                NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into(),
            );
        }
        let reference_section = index
            .section(&corridor.reference_section.target_address)
            .ok_or(NumericFreezeError::from(
                NumericFreezeKind::GeometryTopologyMismatch,
            ))?;
        let reference_section_key = reference_section.header.source_address.local_key().as_ref();
        if !address_has_owners(
            &authoring.reference_lane.target_address,
            &[corridor_key, reference_section_key],
        ) {
            return Err(
                NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into(),
            );
        }

        scratch.reserve::<ResolvedCorridorElement<'_>>(corridor.elements.len())?;
        let mut elements = Vec::with_capacity(corridor.elements.len());
        let mut member_count = 0_usize;
        let mut reference_ordinal = None;
        let mut saw_reference_section = false;
        for element in &corridor.elements {
            match element {
                OwnedCorridorElementReference::RoadSection(reference) => {
                    if reference.module_namespace.as_ref() != authoring_namespace_id
                        || !address_has_owners(&reference.target_address, &[corridor_key])
                    {
                        return Err(NumericFreezeError::from(
                            NumericFreezeKind::GeometryTopologyMismatch,
                        )
                        .into());
                    }
                    let section = index.section(&reference.target_address).ok_or(
                        NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch),
                    )?;
                    let section_key = section.header.source_address.local_key().as_ref();
                    if !address_has_owners(&section.header.source_address, &[corridor_key]) {
                        return Err(NumericFreezeError::from(
                            NumericFreezeKind::GeometryTopologyMismatch,
                        )
                        .into());
                    }
                    let is_reference_section =
                        section.header.source_address == reference_section.header.source_address;
                    if is_reference_section && saw_reference_section {
                        return Err(NumericFreezeError::from(
                            NumericFreezeKind::GeometryTopologyMismatch,
                        )
                        .into());
                    }
                    let section_member_start = member_count;
                    for (lane_ordinal, lane) in section.lanes.iter().enumerate() {
                        if !address_has_owners(
                            &lane.header.source_address,
                            &[corridor_key, section_key],
                        ) {
                            return Err(NumericFreezeError::from(
                                NumericFreezeKind::GeometryTopologyMismatch,
                            )
                            .into());
                        }
                        let geometry =
                            lane.authoring_geometry
                                .as_ref()
                                .ok_or(NumericFreezeError::from(
                                    NumericFreezeKind::GeometryTopologyMismatch,
                                ))?;
                        if lane.edge_chain.is_empty()
                            || geometry.interior_cuts.len() != lane.edge_chain.len() - 1
                            || lane.edge_chain.iter().any(|edge| {
                                edge.module_namespace.as_ref() != authoring_namespace_id
                            })
                        {
                            return Err(NumericFreezeError::from(
                                NumericFreezeKind::GeometryTopologyMismatch,
                            )
                            .into());
                        }
                        if is_reference_section
                            && lane.header.source_address == authoring.reference_lane.target_address
                        {
                            if geometry.direction != AuthoringLaneDirection::Forward
                                || reference_ordinal.is_some()
                            {
                                return Err(NumericFreezeError::from(
                                    NumericFreezeKind::GeometryTopologyMismatch,
                                )
                                .into());
                            }
                            reference_ordinal = section_member_start.checked_add(lane_ordinal);
                            if reference_ordinal.is_none() {
                                return Err(GeometryCompilationError::ScratchLimit {
                                    limit: scratch.limit,
                                    observed: u64::MAX,
                                });
                            }
                        }
                    }
                    member_count = member_count.checked_add(section.lanes.len()).ok_or(
                        GeometryCompilationError::ScratchLimit {
                            limit: scratch.limit,
                            observed: u64::MAX,
                        },
                    )?;
                    if is_reference_section {
                        saw_reference_section = true;
                    }
                    elements.push(ResolvedCorridorElement::RoadSection(section));
                }
                OwnedCorridorElementReference::FacilityBand(reference) => {
                    if reference.module_namespace.as_ref() != authoring_namespace_id
                        || !address_has_owners(&reference.target_address, &[corridor_key])
                    {
                        return Err(NumericFreezeError::from(
                            NumericFreezeKind::GeometryTopologyMismatch,
                        )
                        .into());
                    }
                    let facility = index.facility_band(&reference.target_address).ok_or(
                        NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch),
                    )?;
                    if !address_has_owners(&facility.header.source_address, &[corridor_key])
                        || facility.authoring_width_profile.is_none()
                    {
                        return Err(NumericFreezeError::from(
                            NumericFreezeKind::GeometryTopologyMismatch,
                        )
                        .into());
                    }
                    member_count = member_count.checked_add(1).ok_or(
                        GeometryCompilationError::ScratchLimit {
                            limit: scratch.limit,
                            observed: u64::MAX,
                        },
                    )?;
                    elements.push(ResolvedCorridorElement::FacilityBand(facility));
                }
            }
        }
        if !saw_reference_section || reference_ordinal.is_none() {
            return Err(
                NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch).into(),
            );
        }
        plans.push(ResolvedCorridorPlan {
            corridor,
            alignment,
            elements: elements.into_boxed_slice(),
            member_count,
            reference_ordinal: reference_ordinal.expect("reference lane was validated"),
        });
    }
    plans.sort_unstable_by(|left, right| {
        left.alignment
            .road_alignment_key
            .as_bytes()
            .cmp(right.alignment.road_alignment_key.as_bytes())
            .then_with(|| {
                left.corridor
                    .authoring_geometry
                    .as_ref()
                    .expect("resolved plan")
                    .start_station_meters
                    .total_cmp(
                        &right
                            .corridor
                            .authoring_geometry
                            .as_ref()
                            .expect("resolved plan")
                            .start_station_meters,
                    )
            })
            .then_with(|| {
                left.corridor
                    .header
                    .source_address
                    .cmp(&right.corridor.header.source_address)
            })
    });
    let referenced_alignment_count = plans
        .iter()
        .enumerate()
        .filter(|(index, plan)| {
            *index == 0
                || plans[*index - 1].alignment.road_alignment_key
                    != plan.alignment.road_alignment_key
        })
        .count();
    if referenced_alignment_count != alignments.len() {
        // 定位到按键序第一个未被任何 corridor 引用的 alignment 声明；plan 引用的
        // alignment 都来自 alignment_index，因此计数不等时必然存在未引用项。
        let source = alignment_index
            .iter()
            .find(|alignment| {
                plans
                    .binary_search_by(|plan| {
                        plan.alignment
                            .road_alignment_key
                            .as_bytes()
                            .cmp(alignment.road_alignment_key.as_bytes())
                    })
                    .is_err()
            })
            .map(|alignment| alignment.span.clone());
        return Err(GeometryCompilationError::Numeric {
            error: NumericFreezeError::from(NumericFreezeKind::GeometryTopologyMismatch),
            source,
        });
    }
    let section_count = index.sections.len();
    let facility_count = index.facility_bands.len();
    drop(index);
    scratch.release::<&RoadSectionDeclaration>(section_count);
    scratch.release::<&FacilityBandDeclaration>(facility_count);
    drop(alignment_index);
    scratch.release::<&RoadAlignmentDeclaration>(alignments.len());
    Ok(plans)
}

fn validate_station_partitions(
    plans: &[ResolvedCorridorPlan<'_>],
) -> Result<(), NumericFreezeError> {
    let mut group_start = 0;
    while group_start < plans.len() {
        let alignment_key = &plans[group_start].alignment.road_alignment_key;
        let mut group_end = group_start + 1;
        while group_end < plans.len()
            && plans[group_end].alignment.road_alignment_key == *alignment_key
        {
            group_end += 1;
        }
        let group = &plans[group_start..group_end];
        let first = group[0]
            .corridor
            .authoring_geometry
            .as_ref()
            .expect("resolved plan");
        if first.start_station_meters.to_bits() != 0.0_f64.to_bits() {
            return Err(NumericFreezeError::from(
                NumericFreezeKind::GeometryTopologyMismatch,
            ));
        }
        for (index, plan) in group.iter().enumerate() {
            let authoring = plan
                .corridor
                .authoring_geometry
                .as_ref()
                .expect("resolved plan");
            let is_last = index + 1 == group.len();
            match authoring.end_station {
                AuthoringStationEnd::Finite(end) if !is_last => {
                    let next = group[index + 1]
                        .corridor
                        .authoring_geometry
                        .as_ref()
                        .expect("resolved plan");
                    if end.to_bits() != next.start_station_meters.to_bits() {
                        return Err(NumericFreezeError::from(
                            NumericFreezeKind::GeometryTopologyMismatch,
                        ));
                    }
                }
                AuthoringStationEnd::AlignmentEnd if is_last => {}
                _ => {
                    return Err(NumericFreezeError::from(
                        NumericFreezeKind::GeometryTopologyMismatch,
                    ));
                }
            }
        }
        group_start = group_end;
    }
    Ok(())
}

fn address_has_owners(address: &TypedAstEntityAddress, expected: &[&str]) -> bool {
    address.owner_local_keys().len() == expected.len()
        && address
            .owner_local_keys()
            .iter()
            .zip(expected)
            .all(|(actual, expected)| actual.as_ref() == *expected)
}

fn expand_corridor_members<'a>(
    members: &mut Vec<CorridorMember<'a>>,
    elements: &'a [ResolvedCorridorElement<'a>],
) {
    for element in elements {
        match element {
            ResolvedCorridorElement::RoadSection(section) => {
                append_resolved_section_members(members, section);
            }
            ResolvedCorridorElement::FacilityBand(facility) => {
                members.push(CorridorMember {
                    width_profile: facility
                        .authoring_width_profile
                        .expect("resolved facility retains its authoring width"),
                    target: CorridorMemberTarget::FacilityBand(facility),
                });
            }
        }
    }
}

fn append_resolved_section_members<'a>(
    members: &mut Vec<CorridorMember<'a>>,
    section: &'a RoadSectionDeclaration,
) {
    for lane in &section.lanes {
        let geometry = lane
            .authoring_geometry
            .as_ref()
            .expect("resolved lane retains its authoring geometry");
        members.push(CorridorMember {
            width_profile: geometry.width_profile,
            target: CorridorMemberTarget::Lane(lane),
        });
    }
}

#[cfg(test)]
#[path = "tests/compile_geometry.rs"]
mod tests;
