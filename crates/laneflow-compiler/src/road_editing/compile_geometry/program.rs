use super::budget::{GeometryCompilationError, GeometryScratchBudget};
use super::curves::OffsetCurveInput;
use super::{MAX_SOURCE_JOIN_GAP_METERS, ReferenceStationRow};
use crate::declaration::{
    AuthoringCurveProgramDeclaration, AuthoringCurveSegmentDeclaration,
    AuthoringCurveSegmentGeometry, AuthoringPoint3F64, CanonicalPoint3F32Input,
    CompiledGeometrySourceRange, CurvePointRole,
};
use crate::road_editing::geometry::{
    ApproximationInterval, ApproximationPoint, ApproximationPointSink, ApproximationVertex,
    CurveSegment, NumericFreezeError, NumericFreezeKind, OffsetInterval, Point3, SegmentEvaluator,
    StationInterval, approximate_interval, canonical_point_distance, direction_accepts,
    point_distance, quantize_point,
};
use crate::{GeometryAccuracyProfile, GeometryDirectionProfile};

pub(super) fn walk_offset_program<'a>(
    input: OffsetCurveInput<'a>,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    sink: &mut impl CanonicalPointSink,
) -> Result<(), NumericFreezeError> {
    let OffsetCurveInput {
        program,
        reference,
        corridor_start_meters,
        corridor_end_meters,
        width_domain,
        offset_start_meters,
        offset_end_meters,
    } = input;
    let station_rows: &[ReferenceStationRow] = &reference.station_rows;
    let mut row_index = 0_usize;
    let mut start = point3(program.start, CurvePointRole::Start)?;
    let mut emitted_endpoint = None;
    for (segment_index, source) in program.segments.iter().enumerate() {
        let segment_ordinal = u32::try_from(segment_index)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?;
        let mut walk_segment = |start: Point3,
                                row_index: &mut usize,
                                emitted_endpoint: &mut Option<(u32, SegmentEvaluator<'a>, f64)>|
         -> Result<Point3, NumericFreezeError> {
            let (segment, end) = source_segment(start, source)?;
            let mut began_source_segment = false;
            while let Some(row) = station_rows.get(*row_index) {
                if row.segment_ordinal != segment_ordinal {
                    break;
                }
                let station_start = row.cumulative_start_meters.max(corridor_start_meters);
                let station_end = row.cumulative_end_meters.min(corridor_end_meters);
                let evaluator = SegmentEvaluator::Offset {
                    segment,
                    station: StationInterval {
                        station_error_meters: row.station_error_meters,
                        parameter_start: row.parameter_start,
                        parameter_end: row.parameter_end,
                        cumulative_start_meters: row.cumulative_start_meters,
                        cumulative_end_meters: row.cumulative_end_meters,
                    },
                    offset: OffsetInterval {
                        end_station_error_meters: station_rows
                            .last()
                            .filter(|last| last.cumulative_end_meters == width_domain[1])
                            .map_or(0.0, |last| last.station_error_meters),
                        station_start_meters: width_domain[0],
                        station_end_meters: width_domain[1],
                        offset_start_meters,
                        offset_end_meters,
                    },
                };
                if sink.last_point().is_none()
                    && station_start == corridor_start_meters
                    && station_start == station_end
                {
                    if !began_source_segment {
                        sink.begin_source_segment(segment_ordinal, &source.span)?;
                        began_source_segment = true;
                    }
                    let parameter = parameter_in_station_row(row, corridor_start_meters)?;
                    sink.push(ApproximationVertex {
                        parameter,
                        point: quantize_point(evaluator.evaluate(parameter)?.point)?,
                    })?;
                    *emitted_endpoint = Some((segment_ordinal, evaluator, parameter));
                }
                if station_start < station_end {
                    if !began_source_segment {
                        sink.begin_source_segment(segment_ordinal, &source.span)?;
                        began_source_segment = true;
                    }
                    let parameter_start = parameter_in_station_row(row, station_start)?;
                    let parameter_end = parameter_in_station_row(row, station_end)?;
                    let source_boundary =
                        emitted_endpoint.is_some_and(|(ordinal, _, _)| ordinal != segment_ordinal);
                    let welded_start =
                        if let Some((previous_ordinal, previous_evaluator, previous_parameter)) =
                            *emitted_endpoint
                        {
                            let previous = sink.last_point().ok_or(NumericFreezeError::from(
                                NumericFreezeKind::DegenerateCanonicalSegment,
                            ))?;
                            let actual =
                                quantize_point(evaluator.evaluate(parameter_start)?.point)?;
                            if source_boundary {
                                // join 的共享点在 source 中唯一属于前一段的 end 字段。
                                let at_join = |error: NumericFreezeError| {
                                    error
                                        .at_segment(previous_ordinal)
                                        .at_point_role(CurvePointRole::End)
                                };
                                if canonical_point_distance(previous, actual)
                                    > MAX_SOURCE_JOIN_GAP_METERS
                                {
                                    return Err(at_join(NumericFreezeError::from(
                                        NumericFreezeKind::SourceJoinGapExceeded,
                                    )));
                                }
                                let previous_first =
                                    previous_evaluator.evaluate(previous_parameter)?.first;
                                let current_first = evaluator.evaluate(parameter_start)?.first;
                                if !direction_accepts(
                                    previous_first,
                                    current_first,
                                    direction.full_angle_cosine_squared(),
                                )? {
                                    return Err(at_join(NumericFreezeError::from(
                                        NumericFreezeKind::DirectionDiscontinuity,
                                    )));
                                }
                            }
                            Some(previous)
                        } else {
                            None
                        };
                    approximate_interval(
                        evaluator,
                        ApproximationInterval {
                            parameter_start,
                            parameter_end,
                            welded_start,
                            emit_start: sink.last_point().is_none(),
                        },
                        accuracy,
                        direction,
                        sink,
                    )?;
                    *emitted_endpoint = Some((segment_ordinal, evaluator, parameter_end));
                }
                *row_index += 1;
            }
            Ok(end)
        };
        let end = walk_segment(start, &mut row_index, &mut emitted_endpoint)
            .map_err(|error| error.at_segment(segment_ordinal))?;
        start = end;
    }
    if sink.last_point().is_none() {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    Ok(())
}

pub(super) fn walk_reference_program<'a>(
    program: &'a AuthoringCurveProgramDeclaration,
    accuracy: GeometryAccuracyProfile,
    direction: GeometryDirectionProfile,
    station_only: bool,
    sink: &mut impl ReferenceProgramSink<'a>,
) -> Result<(), NumericFreezeError> {
    let mut start = point3(program.start, CurvePointRole::Start)?;
    let mut welded_start = None;
    for (segment_index, source) in program.segments.iter().enumerate() {
        let segment_ordinal = u32::try_from(segment_index)
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?;
        let mut walk_segment =
            |start: Point3| -> Result<(Point3, ApproximationPoint), NumericFreezeError> {
                let (segment, end) = source_segment(start, source)?;
                sink.begin_segment(segment_ordinal, segment, &source.span)?;
                if station_only && matches!(segment, CurveSegment::Native(_)) {
                    if segment_index == 0 {
                        sink.push(ApproximationVertex {
                            parameter: 0.0,
                            point: quantize_point(start)?,
                        })?;
                    }
                    let point = quantize_point(end)?;
                    sink.push(ApproximationVertex {
                        parameter: 1.0,
                        point,
                    })?;
                    return Ok((end, point));
                }
                let welded = approximate_interval(
                    SegmentEvaluator::Reference(segment),
                    ApproximationInterval {
                        parameter_start: 0.0,
                        parameter_end: 1.0,
                        welded_start,
                        emit_start: segment_index == 0,
                    },
                    accuracy,
                    direction,
                    sink,
                )?;
                Ok((end, welded))
            };
        let (end, welded) =
            walk_segment(start).map_err(|error| error.at_segment(segment_ordinal))?;
        start = end;
        welded_start = Some(welded);
    }
    Ok(())
}

pub(super) fn parameter_in_station_row(
    row: &ReferenceStationRow,
    station_meters: f64,
) -> Result<f64, NumericFreezeError> {
    if !station_meters.is_finite()
        || station_meters < row.cumulative_start_meters
        || station_meters > row.cumulative_end_meters
    {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    let station_delta = station_meters - row.cumulative_start_meters;
    let row_length = row.cumulative_end_meters - row.cumulative_start_meters;
    let station_fraction = station_delta / row_length;
    let parameter_delta = row.parameter_end - row.parameter_start;
    let parameter_scaled = parameter_delta * station_fraction;
    let parameter = row.parameter_start + parameter_scaled;
    if !parameter.is_finite() || parameter < row.parameter_start || parameter > row.parameter_end {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange,
        ));
    }
    Ok(parameter)
}

pub(super) fn prepare_program(
    program: &mut AuthoringCurveProgramDeclaration,
    scratch: &mut GeometryScratchBudget,
) -> Result<(), GeometryCompilationError> {
    use crate::road_editing::native_curve::{
        Block, HorizontalHeading, Law, NativeCurve, Scalar, Vector, exact_point, norm, unit,
    };
    if !program.segments.iter().any(|s| {
        s.smooth_entry || matches!(s.geometry, AuthoringCurveSegmentGeometry::Native { .. })
    }) {
        return Ok(());
    }
    fn vector(p: AuthoringPoint3F64) -> Vector {
        [p.x, p.y, p.z].map(Scalar::exact)
    }
    fn minus(a: Vector, b: Vector) -> Vector {
        std::array::from_fn(|i| a[i] - b[i])
    }
    fn curvature(d: Vector, second: Vector) -> Scalar {
        let h = (d[0].square() + d[2].square()).sqrt();
        (d[2] * second[0] - d[0] * second[2]) / (h * h * h)
    }
    let zero = Scalar::exact(0.0);
    let mut start = exact_point(point3(program.start, CurvePointRole::Start)?);
    let mut previous = program
        .initial_tangent_xz
        .map(|[x, z]| ([Scalar::exact(x), zero, Scalar::exact(z)], zero));
    let mut previous_heading = None;
    for segment in &mut program.segments {
        let located =
            |e| GeometryCompilationError::from(e).with_numeric_source(segment.span.clone());
        let (entry, exit, end, exit_heading) = match &mut segment.geometry {
            AuthoringCurveSegmentGeometry::Native { input, prepared } => {
                let law = Law::from_input(*input);
                let count = law.walk(|_, _| Ok(())).map_err(located)?;
                scratch.reserve::<Block>(count)?;
                scratch.reserve::<NativeCurve>(1)?;
                let heading = match previous_heading {
                    Some(heading) => heading,
                    None => {
                        let (d, _) = previous.ok_or_else(|| {
                            located(NumericFreezeKind::HorizontalDerivativeZero.into())
                        })?;
                        HorizontalHeading::from_derivative(d).map_err(located)?
                    }
                };
                let work_bytes = crate::road_editing::native_curve::preparation_stack_bytes();
                scratch.reserve_bytes(work_bytes)?;
                let curve = NativeCurve::new(law, start, heading, count).map_err(located)?;
                scratch.release_bytes(work_bytes);
                let (end, next_heading) = curve.frame_at(1.0).map_err(located)?;
                *prepared = Some(Box::new(curve));
                (
                    (heading.with_grade(law.grade), law.k0),
                    (next_heading.with_grade(law.grade), law.k1),
                    end,
                    Some(next_heading),
                )
            }
            AuthoringCurveSegmentGeometry::Line { end } => {
                let end = vector(*end);
                let d = minus(end, start);
                ((d, zero), (d, zero), end, None)
            }
            AuthoringCurveSegmentGeometry::CubicBezier {
                control_1,
                control_2,
                end,
            } => {
                let a = minus(vector(*control_1), start);
                let b = minus(vector(*control_2), vector(*control_1));
                let end = vector(*end);
                let c = minus(end, vector(*control_2));
                let derivative = |v: Vector| v.map(|x| x * Scalar::exact(3.0));
                let second = |v: Vector| v.map(|x| x * Scalar::exact(6.0));
                let d0 = derivative(a);
                let d1 = derivative(c);
                (
                    (d0, curvature(d0, second(minus(b, a)))),
                    (d1, curvature(d1, second(minus(c, b)))),
                    end,
                    None,
                )
            }
        };
        if let Some(fixed) = segment.fixed_end {
            let fixed = vector(fixed);
            let distance = norm(minus(end, fixed));
            if !distance.hi.is_finite() || distance.hi > 0.005 {
                return Err(GeometryCompilationError::Constraint(Box::new((
                    crate::RoadEditingNumericViolation::FixedEndConflict {
                        derived: end.map(|x| x.value.to_bits()),
                        fixed: fixed.map(|x| x.value.to_bits()),
                        distance: [distance.lo.to_bits(), distance.hi.to_bits()],
                    },
                    segment.span.curve_segment_field(4),
                ))));
            }
        }
        if segment.smooth_entry {
            let (d, k) = previous
                .ok_or_else(|| located(NumericFreezeKind::GeometryTopologyMismatch.into()))?;
            // Native neighbors share the exact horizontal unit vector T. In the
            // orthonormal (T, up) basis their derivatives have components (1, grade).
            let [left, right] = if previous_heading.is_some() && exit_heading.is_some() {
                [d, entry.0].map(|v| [Scalar::exact(1.0), v[1], zero])
            } else {
                [d, entry.0]
            };
            let tangent_ok = unit(left)
                .ok()
                .zip(unit(right).ok())
                .is_some_and(|(a, b)| norm(minus(a, b)).hi <= 1e-9);
            if !tangent_ok || (k - entry.1).abs_max() > 1e-12 {
                return Err(GeometryCompilationError::Constraint(Box::new((
                    crate::RoadEditingNumericViolation::SmoothEntryConflict {
                        directions: [d, entry.0]
                            .map(|d| unit(d).ok().map(|v| v.map(|x| x.value.to_bits()))),
                        curvatures: [k, entry.1]
                            .map(|x| x.finite().ok().map(|v| v.value.to_bits())),
                    },
                    segment.span.curve_segment_field(3),
                ))));
            }
        }
        previous = Some(exit);
        previous_heading = exit_heading;
        start = end;
    }
    Ok(())
}

pub(super) fn source_segment(
    start: Point3,
    source: &AuthoringCurveSegmentDeclaration,
) -> Result<(CurveSegment<'_>, Point3), NumericFreezeError> {
    match source.geometry {
        AuthoringCurveSegmentGeometry::Native { ref prepared, .. } => {
            let curve = prepared
                .as_deref()
                .ok_or(NumericFreezeKind::GeometryTopologyMismatch)?;
            Ok((CurveSegment::Native(curve), curve.sample(1.0)?.point))
        }
        AuthoringCurveSegmentGeometry::Line { end } => {
            let end = point3(end, CurvePointRole::End)?;
            Ok((CurveSegment::Line { start, end }, end))
        }
        AuthoringCurveSegmentGeometry::CubicBezier {
            control_1,
            control_2,
            end,
        } => {
            let control_1 = point3(control_1, CurvePointRole::Control1)?;
            let control_2 = point3(control_2, CurvePointRole::Control2)?;
            let end = point3(end, CurvePointRole::End)?;
            Ok((
                CurveSegment::CubicBezier {
                    start,
                    control_1,
                    control_2,
                    end,
                },
                end,
            ))
        }
    }
}

pub(super) trait ReferenceProgramSink<'a>: ApproximationPointSink {
    fn begin_segment(
        &mut self,
        segment_ordinal: u32,
        segment: CurveSegment<'a>,
        source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError>;
}

pub(super) fn point3(
    value: AuthoringPoint3F64,
    role: CurvePointRole,
) -> Result<Point3, NumericFreezeError> {
    Point3::try_new(value.x, value.y, value.z).map_err(|error| error.at_point_role(role))
}

pub(super) struct CountingSink {
    pub(super) mapping_length: Option<f64>,
    pub(super) count: u64,
    pub(super) limit: u64,
    pub(super) limit_error: NumericFreezeError,
    pub(super) last_point: Option<ApproximationPoint>,
    pub(super) active_source: Option<(u32, u64)>,
    pub(super) source_range_count: usize,
}

impl CountingSink {
    pub(super) fn begin_source(&mut self, segment_ordinal: u32) -> Result<(), NumericFreezeError> {
        if self
            .active_source
            .is_some_and(|(active_ordinal, _)| active_ordinal == segment_ordinal)
        {
            return Ok(());
        }
        let point_start = if self.active_source.is_some() && self.count != 0 {
            self.count - 1
        } else {
            self.count
        };
        self.finish_active_source(point_start)?;
        self.active_source = Some((segment_ordinal, point_start));
        Ok(())
    }

    pub(super) fn finish_active_source(
        &mut self,
        point_end_exclusive: u64,
    ) -> Result<(), NumericFreezeError> {
        let Some((_, point_start)) = self.active_source.take() else {
            return Ok(());
        };
        if point_start < point_end_exclusive {
            self.source_range_count =
                self.source_range_count
                    .checked_add(1)
                    .ok_or(NumericFreezeError::from(
                        NumericFreezeKind::GeometryPointLimit,
                    ))?;
        }
        Ok(())
    }

    pub(super) fn finish_source_range_count(&mut self) -> Result<usize, NumericFreezeError> {
        self.finish_active_source(self.count)?;
        Ok(self.source_range_count)
    }
}

impl ApproximationPointSink for CountingSink {
    fn mapping_length(&self) -> Option<f64> {
        self.mapping_length
    }
    fn push(&mut self, vertex: ApproximationVertex) -> Result<(), NumericFreezeError> {
        if self.count == self.limit {
            return Err(self.limit_error);
        }
        self.count += 1;
        self.last_point = Some(vertex.point);
        Ok(())
    }
}

pub(super) trait CanonicalPointSink: ApproximationPointSink {
    fn last_point(&self) -> Option<ApproximationPoint>;

    fn begin_source_segment(
        &mut self,
        segment_ordinal: u32,
        source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError>;
}

impl CanonicalPointSink for CountingSink {
    fn last_point(&self) -> Option<ApproximationPoint> {
        self.last_point
    }

    fn begin_source_segment(
        &mut self,
        segment_ordinal: u32,
        _source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError> {
        self.begin_source(segment_ordinal)
    }
}

impl<'a> ReferenceProgramSink<'a> for CountingSink {
    fn begin_segment(
        &mut self,
        segment_ordinal: u32,
        _segment: CurveSegment<'a>,
        _source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError> {
        self.begin_source(segment_ordinal)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ActiveStationSegment<'a> {
    pub(super) ordinal: u32,
    pub(super) evaluator: CurveSegment<'a>,
    pub(super) previous_parameter: f64,
    pub(super) previous_point: Point3,
}

pub(super) struct StationRowSink<'a> {
    pub(super) rows: Vec<ReferenceStationRow>,
    pub(super) active_segment: Option<ActiveStationSegment<'a>>,
    pub(super) cumulative_meters: f64,
    pub(super) station_error_meters: f64,
    pub(super) seen_first_point: bool,
    pub(super) expected_rows: usize,
}

impl ApproximationPointSink for StationRowSink<'_> {
    fn push(&mut self, vertex: ApproximationVertex) -> Result<(), NumericFreezeError> {
        let active = self
            .active_segment
            .as_mut()
            .expect("reference program begins a segment before emitting its points");
        if vertex.parameter != active.previous_parameter {
            if self.rows.len() == self.expected_rows {
                return Err(NumericFreezeError::from(
                    NumericFreezeKind::ApproximationNotConverged,
                ));
            }
            let current_point = active.evaluator.evaluate(vertex.parameter)?.point;
            let chord_length = match active.evaluator {
                CurveSegment::Native(curve) => {
                    curve.law.road_length().finite()?.value
                        * (vertex.parameter - active.previous_parameter)
                }
                _ => point_distance(active.previous_point, current_point)?,
            };
            if chord_length == 0.0 {
                return Err(NumericFreezeError::from(
                    NumericFreezeKind::DegenerateCanonicalSegment,
                ));
            }
            let cumulative_end = self.cumulative_meters + chord_length;
            if !cumulative_end.is_finite() {
                return Err(NumericFreezeError::from(NumericFreezeKind::NonFinite));
            }
            if cumulative_end <= self.cumulative_meters {
                return Err(NumericFreezeError::from(
                    NumericFreezeKind::DegenerateCanonicalSegment,
                ));
            }
            use crate::road_editing::native_curve::Scalar;
            let s = Scalar::exact;
            // 旧段的来源站位按原有 binary64 弦累计定义；有原生段后继续传递累计不确定量。
            if self.station_error_meters != 0.0
                || matches!(active.evaluator, CurveSegment::Native(_))
            {
                let distance = match active.evaluator {
                    CurveSegment::Native(curve) => {
                        curve.law.road_length()
                            * (s(vertex.parameter) - s(active.previous_parameter))
                    }
                    _ => s(chord_length),
                };
                let bounded = s(self.cumulative_meters).widen(self.station_error_meters) + distance;
                self.station_error_meters = self
                    .station_error_meters
                    .max((bounded - s(cumulative_end)).finite()?.abs_max());
            }
            self.rows.push(ReferenceStationRow {
                station_error_meters: self.station_error_meters,
                segment_ordinal: active.ordinal,
                parameter_start: active.previous_parameter,
                parameter_end: vertex.parameter,
                cumulative_start_meters: self.cumulative_meters,
                cumulative_end_meters: cumulative_end,
            });
            self.cumulative_meters = cumulative_end;
            active.previous_parameter = vertex.parameter;
            active.previous_point = current_point;
        } else if self.seen_first_point {
            return Err(NumericFreezeError::from(
                NumericFreezeKind::DegenerateCanonicalSegment,
            ));
        }
        self.seen_first_point = true;
        Ok(())
    }
}

impl<'a> ReferenceProgramSink<'a> for StationRowSink<'a> {
    fn begin_segment(
        &mut self,
        segment_ordinal: u32,
        segment: CurveSegment<'a>,
        _source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError> {
        self.active_segment = Some(ActiveStationSegment {
            ordinal: segment_ordinal,
            evaluator: segment,
            previous_parameter: 0.0,
            previous_point: segment.evaluate(0.0)?.point,
        });
        Ok(())
    }
}

pub(super) struct ChordTarget<'a> {
    pub(super) publish: bool,
    pub(super) kind: laneflow_static_contract::EntityKind,
    pub(super) key: &'a str,
    pub(super) owners: &'a [std::sync::Arc<str>],
    pub(super) backward: bool,
    pub(super) observe: &'a mut crate::road_editing::native_bounds::Observer<'a>,
}
#[cfg(test)]
impl<'a> ChordTarget<'a> {
    pub(super) fn silent(
        observe: &'a mut crate::road_editing::native_bounds::Observer<'a>,
    ) -> Self {
        Self {
            kind: laneflow_static_contract::EntityKind::LaneEdge,
            publish: false,
            key: "",
            owners: &[],
            backward: false,
            observe,
        }
    }
}
pub(super) struct ExactPointSink<'a> {
    pub(super) mapping_length: Option<f64>,
    pub(super) chords: Option<Vec<crate::road_editing::station_proof::Chord>>,
    pub(super) target: ChordTarget<'a>,
    pub(super) points: Vec<CanonicalPoint3F32Input>,
    pub(super) expected_points: usize,
    pub(super) active_source: Option<ActivePointSource>,
    pub(super) source_ranges: Vec<CompiledGeometrySourceRange>,
    pub(super) expected_source_ranges: usize,
}

pub(super) struct ActivePointSource {
    pub(super) segment_ordinal: u32,
    pub(super) point_start: usize,
    pub(super) source: crate::SourceLocation,
}

impl ExactPointSink<'_> {
    pub(super) fn begin_source(
        &mut self,
        segment_ordinal: u32,
        source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError> {
        if self
            .active_source
            .as_ref()
            .is_some_and(|active| active.segment_ordinal == segment_ordinal)
        {
            return Ok(());
        }
        let point_start = if self.active_source.is_some() && !self.points.is_empty() {
            self.points.len() - 1
        } else {
            self.points.len()
        };
        self.finish_active_source(point_start)?;
        self.active_source = Some(ActivePointSource {
            segment_ordinal,
            point_start,
            source: source.clone(),
        });
        Ok(())
    }

    pub(super) fn finish_active_source(
        &mut self,
        point_end_exclusive: usize,
    ) -> Result<(), NumericFreezeError> {
        let Some(active) = self.active_source.take() else {
            return Ok(());
        };
        if active.point_start < point_end_exclusive {
            self.source_ranges.push(CompiledGeometrySourceRange {
                point_start: u32::try_from(active.point_start)
                    .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?,
                point_end_exclusive: u32::try_from(point_end_exclusive)
                    .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?,
                source_segment_ordinal: active.segment_ordinal,
                source: active.source,
            });
        }
        Ok(())
    }

    pub(super) fn finish_source_ranges(
        &mut self,
    ) -> Result<Box<[CompiledGeometrySourceRange]>, NumericFreezeError> {
        self.finish_active_source(self.points.len())?;
        if self.source_ranges.len() != self.expected_source_ranges {
            return Err(NumericFreezeError::from(
                NumericFreezeKind::ApproximationNotConverged,
            ));
        }
        Ok(core::mem::take(&mut self.source_ranges).into_boxed_slice())
    }

    pub(super) fn reverse_source_ranges(&mut self) -> Result<(), NumericFreezeError> {
        self.finish_active_source(self.points.len())?;
        let point_count = u32::try_from(self.points.len())
            .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?;
        for range in &mut self.source_ranges {
            let new_start = point_count.checked_sub(range.point_end_exclusive).ok_or(
                NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit),
            )?;
            let new_end_exclusive =
                point_count
                    .checked_sub(range.point_start)
                    .ok_or(NumericFreezeError::from(
                        NumericFreezeKind::GeometryPointLimit,
                    ))?;
            range.point_start = new_start;
            range.point_end_exclusive = new_end_exclusive;
        }
        self.source_ranges.reverse();
        Ok(())
    }
}

impl ApproximationPointSink for ExactPointSink<'_> {
    fn mapping_length(&self) -> Option<f64> {
        self.mapping_length
    }
    fn mapping_chord(
        &mut self,
        chord: crate::road_editing::station_proof::Chord,
    ) -> Result<(), NumericFreezeError> {
        let chords = self.chords.as_mut().expect("only collecting mapped edges");
        if chords.len() >= self.expected_points - 1 {
            return Err(NumericFreezeKind::StationMappingNotProven.into());
        }
        chords.push(chord);
        Ok(())
    }
    fn native_chord(
        &mut self,
        parameters: [f64; 2],
        points: [ApproximationPoint; 2],
        bounds: crate::road_editing::NativeChordBounds,
    ) {
        let active = self
            .active_source
            .as_ref()
            .expect("source begins before its first chord");
        (self.target.observe)(crate::road_editing::NativeChord {
            target_kind: self.target.kind,
            target_key: self.target.key,
            target_owners: self.target.owners,
            backward: self.target.backward,
            source: &active.source,
            segment_ordinal: active.segment_ordinal,
            parameters,
            endpoints: points.map(|p| [p.x, p.y, p.z]),
            bounds,
        });
    }
    fn push(&mut self, vertex: ApproximationVertex) -> Result<(), NumericFreezeError> {
        if self.points.len() == self.expected_points {
            return Err(NumericFreezeError::from(
                NumericFreezeKind::ApproximationNotConverged,
            ));
        }
        self.points.push(vertex.point);
        Ok(())
    }
}

impl CanonicalPointSink for ExactPointSink<'_> {
    fn last_point(&self) -> Option<ApproximationPoint> {
        self.points.last().copied()
    }

    fn begin_source_segment(
        &mut self,
        segment_ordinal: u32,
        source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError> {
        self.begin_source(segment_ordinal, source)
    }
}

impl<'a> ReferenceProgramSink<'a> for ExactPointSink<'_> {
    fn begin_segment(
        &mut self,
        segment_ordinal: u32,
        _segment: CurveSegment<'a>,
        source: &crate::SourceLocation,
    ) -> Result<(), NumericFreezeError> {
        self.begin_source(segment_ordinal, source)
    }
}
