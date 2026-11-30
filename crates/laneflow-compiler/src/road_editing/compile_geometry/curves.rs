use super::budget::CurveSizing;
use super::program::{
    ChordTarget, CountingSink, ExactPointSink, StationRowSink, point3, source_segment,
    walk_offset_program, walk_reference_program,
};
use super::{
    AlignmentReferenceSizing, CompiledAlignmentReference, CompiledCurve, ReferenceStationRow,
};
use crate::declaration::{
    AuthoringCurveProgramDeclaration, AuthoringLaneDirection, AuthoringWidthProfile,
    CompiledGeometrySourceRange, CurvePointRole, EdgeLength,
};
use crate::road_editing::geometry::{
    NumericFreezeError, NumericFreezeKind, validate_canonical_polyline,
};
use crate::{GeometryAccuracyProfile, GeometryDirectionProfile};
use laneflow_static_contract::{MAX_LANE_EDGE_LENGTH_MM, MIN_LANE_EDGE_LENGTH_MM};

/// 成员车道相对参考线的起止横向偏移（米）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::road_editing) struct MemberOffsetEndpoints {
    pub(in crate::road_editing) start_meters: f64,
    pub(in crate::road_editing) end_meters: f64,
}

pub(super) fn canonicalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

/// 由宽度剖面推导各成员车道的起止横向偏移；宽度非法或参考序号越界时失败。
pub(in crate::road_editing) fn derive_member_offset_endpoints(
    width_profiles: &[AuthoringWidthProfile],
    reference_ordinal: usize,
    mut record_boundary: impl FnMut(usize, [f64; 2]),
) -> Result<Box<[MemberOffsetEndpoints]>, NumericFreezeError> {
    if width_profiles.is_empty() || reference_ordinal >= width_profiles.len() {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    for profile in width_profiles {
        if !profile.start_width_meters.is_finite()
            || !profile.end_width_meters.is_finite()
            || profile.start_width_meters < 0.0
            || profile.end_width_meters < 0.0
        {
            return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
        }
    }
    let mut offsets = vec![
        MemberOffsetEndpoints {
            start_meters: 0.0,
            end_meters: 0.0,
        };
        width_profiles.len()
    ];
    let reference = width_profiles[reference_ordinal];
    let mut left_start = canonicalize_zero(0.5 * reference.start_width_meters);
    let mut left_end = canonicalize_zero(0.5 * reference.end_width_meters);
    if !left_start.is_finite() || !left_end.is_finite() {
        return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
    }
    record_boundary(reference_ordinal, [left_start, left_end]);
    for ordinal in (0..reference_ordinal).rev() {
        let width = width_profiles[ordinal];
        let target_start = canonicalize_zero(left_start + 0.5 * width.start_width_meters);
        let target_end = canonicalize_zero(left_end + 0.5 * width.end_width_meters);
        if !target_start.is_finite() || !target_end.is_finite() {
            return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
        }
        offsets[ordinal] = MemberOffsetEndpoints {
            start_meters: target_start,
            end_meters: target_end,
        };
        left_start = canonicalize_zero(left_start + width.start_width_meters);
        left_end = canonicalize_zero(left_end + width.end_width_meters);
        if !left_start.is_finite() || !left_end.is_finite() {
            return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
        }
        record_boundary(ordinal, [left_start, left_end]);
    }

    let mut right_start = canonicalize_zero(-(0.5 * reference.start_width_meters));
    let mut right_end = canonicalize_zero(-(0.5 * reference.end_width_meters));
    if !right_start.is_finite() || !right_end.is_finite() {
        return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
    }
    record_boundary(reference_ordinal + 1, [right_start, right_end]);
    for ordinal in (reference_ordinal + 1)..width_profiles.len() {
        let width = width_profiles[ordinal];
        let target_start = canonicalize_zero(right_start - 0.5 * width.start_width_meters);
        let target_end = canonicalize_zero(right_end - 0.5 * width.end_width_meters);
        if !target_start.is_finite() || !target_end.is_finite() {
            return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
        }
        offsets[ordinal] = MemberOffsetEndpoints {
            start_meters: target_start,
            end_meters: target_end,
        };
        right_start = canonicalize_zero(right_start - width.start_width_meters);
        right_end = canonicalize_zero(right_end - width.end_width_meters);
        if !right_start.is_finite() || !right_end.is_finite() {
            return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
        }
        record_boundary(ordinal + 1, [right_start, right_end]);
    }
    Ok(offsets.into_boxed_slice())
}

/// 先测量后精确编译一条显式曲线程序（测试专用）。
#[cfg(test)]
pub(in crate::road_editing) fn compile_explicit_curve(
    program: &AuthoringCurveProgramDeclaration,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    remaining_point_limit: u64,
) -> Result<CompiledCurve, NumericFreezeError> {
    let sizing = measure_explicit_curve(program, accuracy, direction, remaining_point_limit)?;
    compile_explicit_curve_exact(
        ChordTarget::silent(&mut |_| {}),
        program,
        accuracy,
        direction,
        sizing,
    )
}

pub(super) fn measure_explicit_curve(
    program: &AuthoringCurveProgramDeclaration,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    remaining_point_limit: u64,
) -> Result<CurveSizing, NumericFreezeError> {
    let mut output_counter = CountingSink {
        mapping_length: None,
        count: 0,
        limit: remaining_point_limit,
        limit_error: NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit),
        last_point: None,
        active_source: None,
        source_range_count: 0,
    };
    walk_reference_program(program, accuracy, direction, false, &mut output_counter)?;
    let source_range_count = output_counter.finish_source_range_count()?;
    Ok(CurveSizing {
        point_count: usize::try_from(output_counter.count)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?,
        source_range_count,
    })
}

pub(super) fn compile_explicit_curve_exact(
    target: ChordTarget<'_>,
    program: &AuthoringCurveProgramDeclaration,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    sizing: CurveSizing,
) -> Result<CompiledCurve, NumericFreezeError> {
    let mut point_collector = ExactPointSink {
        mapping_length: None,
        chords: None,
        target,
        points: Vec::with_capacity(sizing.point_count),
        expected_points: sizing.point_count,
        active_source: None,
        source_ranges: Vec::with_capacity(sizing.source_range_count),
        expected_source_ranges: sizing.source_range_count,
    };
    walk_reference_program(program, accuracy, direction, false, &mut point_collector)?;
    if point_collector.points.len() != point_collector.expected_points {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::ApproximationNotConverged,
        ));
    }
    let source_ranges = point_collector.finish_source_ranges()?;
    let length =
        validate_canonical_polyline(&point_collector.points, direction, |point_ordinal| {
            source_segment_ordinal_of_point(&source_ranges, point_ordinal)
        })?;
    let length = EdgeLength::try_from_authoring_metres(length)
        .map_err(|_| NumericFreezeError::from(NumericFreezeKind::DegenerateCanonicalSegment))?;
    Ok(CompiledCurve {
        length,
        station: None,
        points: point_collector.points.into_boxed_slice(),
        source_ranges,
    })
}

/// 规范点 ordinal → source segment ordinal；共享边界点按 range 约定属于后一段。
pub(super) fn source_segment_ordinal_of_point(
    source_ranges: &[CompiledGeometrySourceRange],
    point_ordinal: u32,
) -> Option<u32> {
    source_ranges
        .iter()
        .find(|range| {
            point_ordinal >= range.point_start && point_ordinal < range.point_end_exclusive
        })
        .map(|range| range.source_segment_ordinal)
}

pub(super) fn closed_traffic_lane_edge_length(
    length: EdgeLength,
) -> Result<EdgeLength, NumericFreezeError> {
    let millimetres = length.millimetres();
    if !(MIN_LANE_EDGE_LENGTH_MM..=MAX_LANE_EDGE_LENGTH_MM).contains(&millimetres) {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::LaneEdgeLengthOutOfRange,
        ));
    }
    Ok(length)
}

/// 编译对齐参考的站区间表与水平正则性记录（测试专用）。
#[cfg(test)]
pub(in crate::road_editing) fn compile_alignment_reference(
    program: &AuthoringCurveProgramDeclaration,
    station_row_byte_limit: u64,
) -> Result<CompiledAlignmentReference, NumericFreezeError> {
    let station_vertex_limit = station_vertex_limit_from_bytes(station_row_byte_limit)?;
    let sizing = measure_alignment_reference(
        program,
        station_vertex_limit,
        NumericFreezeError::from(NumericFreezeKind::StationRowLimit),
    )?;
    compile_measured_alignment_reference(program, sizing)
}

pub(super) fn station_vertex_limit_from_bytes(
    station_row_byte_limit: u64,
) -> Result<u64, NumericFreezeError> {
    let station_row_size = u64::try_from(core::mem::size_of::<ReferenceStationRow>())
        .map_err(|_| NumericFreezeError::from(NumericFreezeKind::StationRowLimit))?;
    station_row_byte_limit
        .checked_div(station_row_size)
        .and_then(|row_limit| row_limit.checked_add(1))
        .ok_or(NumericFreezeError::from(NumericFreezeKind::StationRowLimit))
}

pub(super) fn measure_alignment_reference(
    program: &AuthoringCurveProgramDeclaration,
    transient_vertex_limit: u64,
    limit_error: NumericFreezeError,
) -> Result<AlignmentReferenceSizing, NumericFreezeError> {
    let mut visits = Vec::with_capacity(program.segments.len());
    let mut start = point3(program.start, CurvePointRole::Start)?;
    for (segment_index, source) in program.segments.iter().enumerate() {
        let segment_ordinal = u32::try_from(segment_index)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?;
        let (segment, end) =
            source_segment(start, source).map_err(|error| error.at_segment(segment_ordinal))?;
        visits.push(
            segment
                .prove_horizontal_regularity()
                .map_err(|error| error.at_segment(segment_ordinal))?,
        );
        start = end;
    }
    let mut station_counter = CountingSink {
        mapping_length: None,
        count: 0,
        limit: transient_vertex_limit,
        limit_error,
        last_point: None,
        active_source: None,
        source_range_count: 0,
    };
    walk_reference_program(
        program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        true,
        &mut station_counter,
    )?;
    let expected_station_rows =
        usize::try_from(station_counter.count.saturating_sub(1)).map_err(|_| limit_error)?;
    Ok(AlignmentReferenceSizing {
        station_rows: expected_station_rows,
        horizontal_regularity_visits: visits.into_boxed_slice(),
    })
}

pub(super) fn compile_measured_alignment_reference(
    program: &AuthoringCurveProgramDeclaration,
    sizing: AlignmentReferenceSizing,
) -> Result<CompiledAlignmentReference, NumericFreezeError> {
    let mut station_collector = StationRowSink {
        rows: Vec::with_capacity(sizing.station_rows),
        active_segment: None,
        cumulative_meters: 0.0,
        station_error_meters: 0.0,
        seen_first_point: false,
        expected_rows: sizing.station_rows,
    };
    walk_reference_program(
        program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        true,
        &mut station_collector,
    )?;
    if station_collector.rows.len() != station_collector.expected_rows
        || sizing.horizontal_regularity_visits.len() != program.segments.len()
    {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::ApproximationNotConverged,
        ));
    }
    Ok(CompiledAlignmentReference {
        station_rows: station_collector.rows.into_boxed_slice(),
        horizontal_regularity_visits: sizing.horizontal_regularity_visits,
    })
}

/// 按起止偏移沿对齐参考编译一条横向偏移曲线（测试专用）。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(in crate::road_editing) fn compile_offset_curve(
    program: &AuthoringCurveProgramDeclaration,
    reference: &CompiledAlignmentReference,
    corridor_start_meters: f64,
    corridor_end_meters: f64,
    offset_start_meters: f64,
    offset_end_meters: f64,
    lane_direction: AuthoringLaneDirection,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    remaining_point_limit: u64,
) -> Result<CompiledCurve, NumericFreezeError> {
    let sizing = measure_offset_curve(
        false,
        program,
        reference,
        corridor_start_meters,
        corridor_end_meters,
        [corridor_start_meters, corridor_end_meters],
        offset_start_meters,
        offset_end_meters,
        accuracy,
        direction,
        remaining_point_limit,
    )?;
    compile_offset_curve_exact(
        ChordTarget::silent(&mut |_| {}),
        program,
        reference,
        corridor_start_meters,
        corridor_end_meters,
        [corridor_start_meters, corridor_end_meters],
        offset_start_meters,
        offset_end_meters,
        lane_direction,
        accuracy,
        direction,
        sizing,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn measure_offset_curve(
    publish: bool,
    program: &AuthoringCurveProgramDeclaration,
    reference: &CompiledAlignmentReference,
    corridor_start_meters: f64,
    corridor_end_meters: f64,
    width_domain: [f64; 2],
    offset_start_meters: f64,
    offset_end_meters: f64,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    remaining_point_limit: u64,
) -> Result<CurveSizing, NumericFreezeError> {
    validate_offset_domain(
        program,
        reference,
        corridor_start_meters,
        corridor_end_meters,
    )?;
    let mut counter = CountingSink {
        mapping_length: publish.then_some(corridor_end_meters - corridor_start_meters),
        count: 0,
        limit: remaining_point_limit,
        limit_error: NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit),
        last_point: None,
        active_source: None,
        source_range_count: 0,
    };
    walk_offset_program(
        program,
        &reference.station_rows,
        corridor_start_meters,
        corridor_end_meters,
        width_domain,
        offset_start_meters,
        offset_end_meters,
        accuracy,
        direction,
        &mut counter,
    )?;
    let source_range_count = counter.finish_source_range_count()?;
    Ok(CurveSizing {
        point_count: usize::try_from(counter.count)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?,
        source_range_count,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_offset_curve_exact(
    target: ChordTarget<'_>,
    program: &AuthoringCurveProgramDeclaration,
    reference: &CompiledAlignmentReference,
    corridor_start_meters: f64,
    corridor_end_meters: f64,
    width_domain: [f64; 2],
    offset_start_meters: f64,
    offset_end_meters: f64,
    lane_direction: AuthoringLaneDirection,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    sizing: CurveSizing,
) -> Result<CompiledCurve, NumericFreezeError> {
    let mut collector = ExactPointSink {
        mapping_length: target
            .publish
            .then_some(corridor_end_meters - corridor_start_meters),
        chords: target
            .publish
            .then(|| Vec::with_capacity(sizing.point_count - 1)),
        target,
        points: Vec::with_capacity(sizing.point_count),
        expected_points: sizing.point_count,
        active_source: None,
        source_ranges: Vec::with_capacity(sizing.source_range_count),
        expected_source_ranges: sizing.source_range_count,
    };
    walk_offset_program(
        program,
        &reference.station_rows,
        corridor_start_meters,
        corridor_end_meters,
        width_domain,
        offset_start_meters,
        offset_end_meters,
        accuracy,
        direction,
        &mut collector,
    )?;
    if collector.points.len() != collector.expected_points {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::ApproximationNotConverged,
        ));
    }
    if lane_direction == AuthoringLaneDirection::Backward {
        collector.points.reverse();
        collector.reverse_source_ranges()?;
    }
    let source_ranges = collector.finish_source_ranges()?;
    let length = validate_canonical_polyline(&collector.points, direction, |point_ordinal| {
        source_segment_ordinal_of_point(&source_ranges, point_ordinal)
    })?;
    let length = EdgeLength::try_from_authoring_metres(length)
        .map_err(|_| NumericFreezeError::from(NumericFreezeKind::DegenerateCanonicalSegment))?;
    let station = collector
        .chords
        .map(|chords| {
            super::station_proof::finish(
                chords,
                &collector.points,
                width_domain,
                [corridor_start_meters, corridor_end_meters],
                lane_direction == AuthoringLaneDirection::Backward,
            )
        })
        .transpose()?;
    Ok(CompiledCurve {
        station,
        length,
        points: collector.points.into_boxed_slice(),
        source_ranges,
    })
}

pub(super) fn validate_offset_domain(
    program: &AuthoringCurveProgramDeclaration,
    reference: &CompiledAlignmentReference,
    corridor_start_meters: f64,
    corridor_end_meters: f64,
) -> Result<(), NumericFreezeError> {
    if reference.horizontal_regularity_visits.len() != program.segments.len() {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    let station_rows = &reference.station_rows;
    let Some(last_row) = station_rows.last() else {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    };
    if !corridor_start_meters.is_finite()
        || !corridor_end_meters.is_finite()
        || corridor_start_meters < 0.0
        || corridor_start_meters >= corridor_end_meters
        || corridor_end_meters > last_row.cumulative_end_meters
    {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    let mut row_index = 0_usize;
    let mut start = point3(program.start, CurvePointRole::Start)?;
    for (segment_index, source) in program.segments.iter().enumerate() {
        let (_segment, end) = source_segment(start, source)?;
        let segment_ordinal = u32::try_from(segment_index)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?;
        while let Some(row) = station_rows.get(row_index) {
            if row.segment_ordinal < segment_ordinal {
                return Err(NumericFreezeError::from(
                    NumericFreezeKind::StationOutOfRange,
                ));
            }
            if row.segment_ordinal != segment_ordinal {
                break;
            }
            row_index += 1;
        }
        start = end;
    }
    if row_index != station_rows.len() {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    Ok(())
}
