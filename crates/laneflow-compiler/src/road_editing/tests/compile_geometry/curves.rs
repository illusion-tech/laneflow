use super::*;

/// 构造宽度定义域与走廊区间相同的横向偏移曲线输入。
fn offset_input<'a>(
    program: &'a AuthoringCurveProgramDeclaration,
    reference: &'a CompiledAlignmentReference,
    corridor: [f64; 2],
    offset: [f64; 2],
) -> OffsetCurveInput<'a> {
    OffsetCurveInput {
        program,
        reference,
        corridor_start_meters: corridor[0],
        corridor_end_meters: corridor[1],
        width_domain: corridor,
        offset_start_meters: offset[0],
        offset_end_meters: offset[1],
    }
}

#[test]
fn curve_program_retains_closed_start_segment_and_point_source_paths() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let reference = RoadEditingCurveProgram::try_new(
        fixture_point(0.0, 0.0),
        vec![
            RoadEditingCurveSegment::line(fixture_point(10.0, 0.0))
                .with_canvas_selection("canvas/ref-0")
                .expect("segment canvas"),
            RoadEditingCurveSegment::cubic_bezier(
                fixture_point(20.0, 0.0),
                fixture_point(30.0, 10.0),
                fixture_point(40.0, 10.0),
            )
            .with_canvas_selection("canvas/ref-1")
            .expect("segment canvas"),
        ],
    )
    .expect("reference curve");
    let internal = RoadEditingCurveProgram::try_new(
        fixture_point(0.0, 0.0),
        vec![
            RoadEditingCurveSegment::line(fixture_point(8.0, 0.0))
                .with_canvas_selection("canvas/internal-0")
                .expect("segment canvas"),
        ],
    )
    .expect("internal curve");
    let module = curve_fixture_module(&limits, reference, Some(internal), 0.0);
    let (alignments, declarations) = lowered_module(&limits, module);
    let program = &alignments[0].reference_line;

    let start = program
        .start_span
        .road_editing()
        .expect("road-editing location");
    let RoadEditingSubject::RoadAlignment { address } = start.subject() else {
        panic!("curve start must stay on the owning alignment");
    };
    assert_eq!(address.local_key(start.context()), "alignment");
    assert_eq!(
        start.property_path().expect("start path").steps(),
        [
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::RoadAlignment,
                field_id: 2,
            },
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::CurveProgram,
                field_id: 0,
            },
            CURVE_POINT_LEAF_STEP,
        ]
    );

    assert_segment_occurrence_location(
        &program.segments[0].span,
        RoadEditingAddressKind::RoadAlignment,
        "alignment",
        0,
        &[CURVE_GEOMETRY_STEP],
        Some("canvas/ref-0"),
    );
    assert_segment_occurrence_location(
        &program.segments[1].span,
        RoadEditingAddressKind::RoadAlignment,
        "alignment",
        1,
        &[CURVE_GEOMETRY_STEP],
        Some("canvas/ref-1"),
    );
    let AuthoringCurveSegmentPointSpans::Line { end: line_end } = &program.segments[0].point_spans
    else {
        panic!("line segment point spans");
    };
    assert_segment_occurrence_location(
        line_end,
        RoadEditingAddressKind::RoadAlignment,
        "alignment",
        0,
        &curve_point_steps(1, RoadEditingTableKind::LineSegment, 0),
        Some("canvas/ref-0"),
    );
    let AuthoringCurveSegmentPointSpans::CubicBezier(spans) = &program.segments[1].point_spans
    else {
        panic!("cubic segment point spans");
    };
    for (point_span, field_id) in [
        (&spans.control_1, 0),
        (&spans.control_2, 1),
        (&spans.end, 2),
    ] {
        assert_segment_occurrence_location(
            point_span,
            RoadEditingAddressKind::RoadAlignment,
            "alignment",
            1,
            &curve_point_steps(2, RoadEditingTableKind::CubicBezierSegment, field_id),
            Some("canvas/ref-1"),
        );
    }

    // 显式边曲线：起点落在 LaneEdge declaration 上，point 级路径根仍是 LaneEdge.3。
    let internal_edge = declarations
        .iter()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::LaneEdge(edge)
                if edge.header.stable_key.as_ref() == "edge-internal" =>
            {
                Some(edge)
            }
            _ => None,
        })
        .expect("internal edge");
    let LaneEdgeGeometryAuthority::Authoring {
        explicit_curve: Some(internal_program),
    } = &internal_edge.geometry_authority
    else {
        panic!("internal edge keeps authoring geometry before compile");
    };
    let internal_start = internal_program
        .start_span
        .road_editing()
        .expect("road-editing location");
    let RoadEditingSubject::Declaration { address } = internal_start.subject() else {
        panic!("explicit curve start must stay on the owning lane edge");
    };
    assert_eq!(
        address.kind(),
        RoadEditingAddressKind::Declaration(EntityKind::LaneEdge)
    );
    assert_eq!(address.local_key(internal_start.context()), "edge-internal");
    assert_eq!(
        internal_start.property_path().expect("start path").steps(),
        [
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::LaneEdge,
                field_id: 3,
            },
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::CurveProgram,
                field_id: 0,
            },
            CURVE_POINT_LEAF_STEP,
        ]
    );
    let AuthoringCurveSegmentPointSpans::Line { end: internal_end } =
        &internal_program.segments[0].point_spans
    else {
        panic!("line segment point spans");
    };
    assert_segment_occurrence_location(
        internal_end,
        RoadEditingAddressKind::Declaration(EntityKind::LaneEdge),
        "edge-internal",
        0,
        &curve_point_steps(1, RoadEditingTableKind::LineSegment, 0),
        Some("canvas/internal-0"),
    );

    // try_visit_source_locations 覆盖：alignment 级 2 个位置（自身 span + frame 引用）
    // 之外，曲线贡献的恰好是 1 个 start + 每段 1 个 segment span + 每点 1 个 point span。
    let mut visited = Vec::new();
    alignments[0]
        .try_visit_source_locations(|location| {
            visited.push(location.clone());
            Ok::<_, ()>(())
        })
        .unwrap();
    let mut expected = vec![&program.start_span];
    for segment in program.segments.iter() {
        expected.push(&segment.span);
        match &segment.point_spans {
            AuthoringCurveSegmentPointSpans::Native => {}
            AuthoringCurveSegmentPointSpans::Line { end } => expected.push(end),
            AuthoringCurveSegmentPointSpans::CubicBezier(spans) => {
                expected.push(&spans.control_1);
                expected.push(&spans.control_2);
                expected.push(&spans.end);
            }
        }
    }
    for location in &expected {
        assert!(
            visited.contains(*location),
            "try_visit_source_locations must cover every retained curve location"
        );
    }
    assert_eq!(visited.len(), 2 + expected.len());
}

#[test]
fn degenerate_reference_segment_freeze_points_at_the_segment_span() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let reference = RoadEditingCurveProgram::try_new(
        fixture_point(0.0, 0.0),
        vec![
            RoadEditingCurveSegment::line(fixture_point(10.0, 0.0))
                .with_canvas_selection("canvas/ref-0")
                .expect("segment canvas"),
            RoadEditingCurveSegment::line(fixture_point(10.0, 0.0))
                .with_canvas_selection("canvas/ref-1")
                .expect("segment canvas"),
        ],
    )
    .expect("reference curve");
    let module = curve_fixture_module(&limits, reference, None, 0.0);
    let (alignments, mut declarations) = lowered_module(&limits, module);
    let expected_span = alignments[0].reference_line.segments[1].span.clone();

    let Err(GeometryCompilationError::Numeric { error, source }) = compile_authoring_geometry(
        &mut |_| {},
        "city",
        alignments,
        &mut declarations,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        compilation_budget(station_row_bytes(1_000), 10_000, u64::MAX),
    ) else {
        panic!("degenerate segment must fail the horizontal regularity proof");
    };
    assert_eq!(error.kind(), NumericFreezeKind::HorizontalDerivativeZero);
    assert_eq!(error.site().segment_ordinal, Some(1));
    assert_eq!(error.site().point_role, None);
    assert_eq!(source.as_ref(), Some(&expected_span));
    assert_segment_occurrence_location(
        source.as_ref().expect("segment span"),
        RoadEditingAddressKind::RoadAlignment,
        "alignment",
        1,
        &[CURVE_GEOMETRY_STEP],
        Some("canvas/ref-1"),
    );
}

#[test]
fn explicit_curve_direction_break_points_at_the_following_segment_span() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let reference = RoadEditingCurveProgram::try_new(
        fixture_point(0.0, 0.0),
        vec![RoadEditingCurveSegment::line(fixture_point(20.0, 0.0))],
    )
    .expect("reference curve");
    let internal = RoadEditingCurveProgram::try_new(
        fixture_point(0.0, 0.0),
        vec![
            RoadEditingCurveSegment::line(fixture_point(10.0, 0.0))
                .with_canvas_selection("canvas/internal-0")
                .expect("segment canvas"),
            RoadEditingCurveSegment::line(fixture_point(0.0, 0.0))
                .with_canvas_selection("canvas/internal-1")
                .expect("segment canvas"),
        ],
    )
    .expect("internal curve");
    let module = curve_fixture_module(&limits, reference, Some(internal), 0.0);
    let (alignments, mut declarations) = lowered_module(&limits, module);
    let expected_span = declarations
        .iter()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::LaneEdge(edge)
                if edge.header.stable_key.as_ref() == "edge-internal" =>
            {
                match &edge.geometry_authority {
                    LaneEdgeGeometryAuthority::Authoring {
                        explicit_curve: Some(curve),
                    } => Some(curve.segments[1].span.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
        .expect("internal edge curve");

    let Err(GeometryCompilationError::Numeric { error, source }) = compile_authoring_geometry(
        &mut |_| {},
        "city",
        alignments,
        &mut declarations,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        compilation_budget(station_row_bytes(1_000), 10_000, u64::MAX),
    ) else {
        panic!("reversed segment must fail the canonical direction check");
    };
    assert_eq!(error.kind(), NumericFreezeKind::DirectionDiscontinuity);
    assert_eq!(error.site().segment_ordinal, Some(1));
    assert_eq!(error.site().point_role, None);
    assert_eq!(source.as_ref(), Some(&expected_span));
    assert_segment_occurrence_location(
        source.as_ref().expect("segment span"),
        RoadEditingAddressKind::Declaration(EntityKind::LaneEdge),
        "edge-internal",
        1,
        &[CURVE_GEOMETRY_STEP],
        Some("canvas/internal-1"),
    );
}

#[test]
fn corridor_join_direction_freeze_points_at_the_preceding_segment_end() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    // 90° 折点：join 的共享点在 source 中唯一属于前一段的 end 字段。
    let reference = RoadEditingCurveProgram::try_new(
        fixture_point(0.0, 0.0),
        vec![
            RoadEditingCurveSegment::line(fixture_point(10.0, 0.0))
                .with_canvas_selection("canvas/ref-0")
                .expect("segment canvas"),
            RoadEditingCurveSegment::line(fixture_point(10.0, 10.0))
                .with_canvas_selection("canvas/ref-1")
                .expect("segment canvas"),
        ],
    )
    .expect("reference curve");
    let module = curve_fixture_module(&limits, reference, None, 0.0);
    let (alignments, mut declarations) = lowered_module(&limits, module);
    let expected_span = alignments[0].reference_line.segments[0]
        .point_spans
        .role(CurvePointRole::End)
        .expect("end point span")
        .clone();

    let Err(GeometryCompilationError::Numeric { error, source }) = compile_authoring_geometry(
        &mut |_| {},
        "city",
        alignments,
        &mut declarations,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        compilation_budget(station_row_bytes(1_000), 10_000, u64::MAX),
    ) else {
        panic!("kinked join must fail the boundary direction check");
    };
    assert_eq!(error.kind(), NumericFreezeKind::DirectionDiscontinuity);
    assert_eq!(error.site().segment_ordinal, Some(0));
    assert_eq!(error.site().point_role, Some(CurvePointRole::End));
    assert_eq!(source.as_ref(), Some(&expected_span));
    assert_segment_occurrence_location(
        source.as_ref().expect("point span"),
        RoadEditingAddressKind::RoadAlignment,
        "alignment",
        0,
        &curve_point_steps(1, RoadEditingTableKind::LineSegment, 0),
        Some("canvas/ref-0"),
    );
}

#[test]
fn explicit_line_uses_two_pass_exact_allocation_and_frozen_length() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![AuthoringCurveSegmentDeclaration {
            smooth_entry: false,
            fixed_end: None,
            geometry: AuthoringCurveSegmentGeometry::Line {
                end: point(3.0, 4.0),
            },
            span: span(2),
            point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
        }]
        .into_boxed_slice(),
    };
    let compiled = compile_explicit_curve(
        &program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        2,
    )
    .unwrap();
    assert_eq!(compiled.points.len(), 2);
    assert_eq!(compiled.length.millimetres(), 5_000);
    assert!(closed_traffic_lane_edge_length(compiled.length).is_ok());
    assert!(matches!(
        closed_traffic_lane_edge_length(
            EdgeLength::try_from_authoring_metres(10_001.0).expect("authoring length")
        ),
        Err(error) if error.kind() == NumericFreezeKind::LaneEdgeLengthOutOfRange
    ));
    assert!(closed_traffic_lane_edge_length(EdgeLength::try_new(10_000.0).unwrap()).is_ok());
    assert_eq!(compiled.points[1].x, 3.0);
    assert_eq!(compiled.points[1].z, 4.0);
    assert_eq!(compiled.source_ranges.len(), 1);
    assert_eq!(compiled.source_ranges[0].point_start, 0);
    assert_eq!(compiled.source_ranges[0].point_end_exclusive, 2);
    assert_eq!(compiled.source_ranges[0].source_segment_ordinal, 0);
    assert_eq!(compiled.source_ranges[0].source, span(2));
    let reference = compile_alignment_reference(&program, station_row_bytes(1)).unwrap();
    assert_eq!(reference.station_rows.len(), 1);
    assert_eq!(
        reference.station_rows[0],
        ReferenceStationRow {
            station_error_meters: 0.0,
            segment_ordinal: 0,
            parameter_start: 0.0,
            parameter_end: 1.0,
            cumulative_start_meters: 0.0,
            cumulative_end_meters: 5.0,
        }
    );
}

#[test]
fn station_rows_require_strict_cumulative_progress() {
    let start = Point3::try_new(0.0, 0.0, 0.0).expect("start");
    let end = Point3::try_new(1.0, 0.0, 0.0).expect("end");
    let segment = CurveSegment::Line { start, end };
    let mut sink = StationRowSink {
        rows: Vec::with_capacity(1),
        active_segment: Some(ActiveStationSegment {
            ordinal: 0,
            evaluator: segment,
            previous_parameter: 0.0,
            previous_point: start,
        }),
        cumulative_meters: 1.0e20,
        station_error_meters: 0.0,
        seen_first_point: true,
        expected_rows: 1,
    };

    assert_eq!(
        sink.push(ApproximationVertex {
            parameter: 1.0,
            point: CanonicalPoint3F32Input {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
        }),
        Err(NumericFreezeError::from(
            NumericFreezeKind::DegenerateCanonicalSegment
        ))
    );
    assert!(sink.rows.is_empty());
}

#[test]
fn companion_cubic_freezes_exact_point_count_before_allocation() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![AuthoringCurveSegmentDeclaration {
            smooth_entry: false,
            fixed_end: None,
            geometry: AuthoringCurveSegmentGeometry::CubicBezier {
                control_1: point(20.0, 20.0),
                control_2: point(20.0, 0.0),
                end: point(189.5, 0.0),
            },
            span: span(2),
            point_spans: AuthoringCurveSegmentPointSpans::CubicBezier(Box::new(
                AuthoringCurveCubicPointSpans {
                    control_1: span(1002),
                    control_2: span(2002),
                    end: span(3002),
                },
            )),
        }]
        .into_boxed_slice(),
    };
    let compiled = compile_explicit_curve(
        &program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        154,
    )
    .unwrap();
    assert_eq!(compiled.points.len(), 154);
    assert!(compiled.length.observation_metres() > 189.5);
    let reference = compile_alignment_reference(&program, station_row_bytes(153)).unwrap();
    assert_eq!(reference.station_rows.len(), 153);
    assert_eq!(reference.horizontal_regularity_visits.as_ref(), [3]);
    assert_eq!(reference.station_rows.last().unwrap().parameter_end, 1.0);
    let compact = compile_explicit_curve(
        &program,
        GeometryAccuracyProfile::Compact10Cm,
        GeometryDirectionProfile::Compact5Deg,
        153,
    )
    .unwrap();
    assert!(compact.points.len() < compiled.points.len());
    assert_eq!(
        compile_explicit_curve(
            &program,
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
            153,
        )
        .err(),
        Some(NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit).at_segment(0))
    );
    assert_eq!(
        compile_alignment_reference(&program, station_row_bytes(152)).err(),
        Some(NumericFreezeError::from(NumericFreezeKind::StationRowLimit).at_segment(0))
    );
}

#[test]
fn adjacent_segments_reuse_the_retained_canonical_endpoint() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(3.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(6.0, 0.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };

    let compiled = compile_explicit_curve(
        &program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .expect("adjacent segments share one retained endpoint");

    assert_eq!(compiled.points.len(), 3);
    assert_eq!(compiled.points[0].x, 0.0);
    assert_eq!(compiled.points[1].x, 3.0);
    assert_eq!(compiled.points[2].x, 6.0);
    assert_eq!(compiled.length.millimetres(), 6_000);
}

#[test]
fn adjacent_segments_reuse_the_endpoint_bits_emitted_by_the_evaluator() {
    let source_endpoint = 1.000_000_048_045_901_5e-10;
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(16_384.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(source_endpoint, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(-1.0, 0.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };

    let compiled = compile_explicit_curve(
        &program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .expect("the second segment must weld to the endpoint actually emitted by the first");

    assert_eq!(compiled.points.len(), 3);
    assert_eq!(compiled.points[1].x.to_bits(), 0x2edc_0000);
    assert_ne!(
        compiled.points[1].x.to_bits(),
        (source_endpoint as f32).to_bits()
    );
}

#[test]
fn horizontal_regularity_fails_before_station_subdivision_limits() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![AuthoringCurveSegmentDeclaration {
            smooth_entry: false,
            fixed_end: None,
            geometry: AuthoringCurveSegmentGeometry::CubicBezier {
                control_1: point(0.0, 0.0),
                control_2: point(0.0, 0.0),
                end: point(0.0, 0.0),
            },
            span: span(2),
            point_spans: AuthoringCurveSegmentPointSpans::CubicBezier(Box::new(
                AuthoringCurveCubicPointSpans {
                    control_1: span(1002),
                    control_2: span(2002),
                    end: span(3002),
                },
            )),
        }]
        .into_boxed_slice(),
    };

    assert_eq!(
        compile_alignment_reference(&program, 0).err(),
        Some(NumericFreezeError::from(NumericFreezeKind::HorizontalDerivativeZero).at_segment(0))
    );
}

#[test]
fn source_segment_boundary_belongs_to_the_preceding_station_interval() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(1.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(2.0, 0.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };
    let reference = compile_alignment_reference(&program, station_row_bytes(2)).unwrap();
    assert_eq!(reference.station_rows.len(), 2);
    assert_eq!(reference.station_rows[0].segment_ordinal, 0);
    assert_eq!(reference.station_rows[0].parameter_end, 1.0);
    assert_eq!(reference.station_rows[0].cumulative_end_meters, 1.0);
    assert_eq!(reference.station_rows[1].segment_ordinal, 1);
    assert_eq!(reference.station_rows[1].parameter_start, 0.0);
    assert_eq!(reference.station_rows[1].cumulative_start_meters, 1.0);
    assert_eq!(
        locate_reference_station(&reference.station_rows, 1.0).unwrap(),
        ReferenceStationPosition {
            row_index: 0,
            segment_ordinal: 0,
            parameter: 1.0,
        }
    );
    assert_eq!(
        locate_reference_station(&reference.station_rows, 1.5).unwrap(),
        ReferenceStationPosition {
            row_index: 1,
            segment_ordinal: 1,
            parameter: 0.5,
        }
    );
    assert_eq!(
        locate_reference_station(&reference.station_rows, 2.1),
        Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange
        ))
    );
}

#[test]
fn generated_point_ranges_assign_shared_boundaries_to_the_following_segment() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(1.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(2.0, 0.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };
    let sizing = measure_explicit_curve(
        &program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .unwrap();
    assert_eq!(
        sizing,
        CurveSizing {
            point_count: 3,
            source_range_count: 2,
        }
    );
    let compiled = compile_explicit_curve_exact(
        ChordTarget::silent(&mut |_| {}),
        &program,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        sizing,
    )
    .unwrap();

    assert_eq!(compiled.source_ranges.len(), 2);
    assert_eq!(compiled.source_ranges[0].point_start, 0);
    assert_eq!(compiled.source_ranges[0].point_end_exclusive, 1);
    assert_eq!(compiled.source_ranges[0].source_segment_ordinal, 0);
    assert_eq!(compiled.source_ranges[0].source, span(2));
    assert_eq!(compiled.source_ranges[1].point_start, 1);
    assert_eq!(compiled.source_ranges[1].point_end_exclusive, 3);
    assert_eq!(compiled.source_ranges[1].source_segment_ordinal, 1);
    assert_eq!(compiled.source_ranges[1].source, span(3));
    let mut next_point = 0;
    for range in &compiled.source_ranges {
        assert_eq!(range.point_start, next_point);
        assert!(range.point_start < range.point_end_exclusive);
        next_point = range.point_end_exclusive;
    }
    assert_eq!(usize::try_from(next_point).unwrap(), compiled.points.len());

    let reference = compile_alignment_reference(&program, station_row_bytes(2)).unwrap();
    let backward = compile_offset_curve(
        offset_input(&program, &reference, [0.0, 2.0], [0.0, 0.0]),
        AuthoringLaneDirection::Backward,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .unwrap();
    assert_eq!(backward.source_ranges.len(), 2);
    assert_eq!(backward.source_ranges[0].point_start, 0);
    assert_eq!(backward.source_ranges[0].point_end_exclusive, 2);
    assert_eq!(backward.source_ranges[0].source_segment_ordinal, 1);
    assert_eq!(backward.source_ranges[0].source, span(3));
    assert_eq!(backward.source_ranges[1].point_start, 2);
    assert_eq!(backward.source_ranges[1].point_end_exclusive, 3);
    assert_eq!(backward.source_ranges[1].source_segment_ordinal, 0);
    assert_eq!(backward.source_ranges[1].source, span(2));
    let mut next_point = 0;
    for range in &backward.source_ranges {
        assert_eq!(range.point_start, next_point);
        assert!(range.point_start < range.point_end_exclusive);
        next_point = range.point_end_exclusive;
    }
    assert_eq!(usize::try_from(next_point).unwrap(), backward.points.len());
}

#[test]
fn clipped_offset_does_not_assign_the_final_point_to_an_unvisited_source_segment() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(1.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(2.0, 0.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(3.0, 0.0),
                },
                span: span(4),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1004) },
            },
        ]
        .into_boxed_slice(),
    };
    let reference = compile_alignment_reference(&program, station_row_bytes(3)).unwrap();
    let sizing = measure_offset_curve(
        false,
        offset_input(&program, &reference, [0.0, 1.5], [0.0, 0.0]),
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .unwrap();
    assert_eq!(
        sizing,
        CurveSizing {
            point_count: 3,
            source_range_count: 2,
        }
    );
    let compiled = compile_offset_curve(
        offset_input(&program, &reference, [0.0, 1.5], [0.0, 0.0]),
        AuthoringLaneDirection::Forward,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .unwrap();

    assert_eq!(compiled.points.len(), 3);
    assert_eq!(compiled.source_ranges.len(), 2);
    assert_eq!(compiled.source_ranges[0].source_segment_ordinal, 0);
    assert_eq!(compiled.source_ranges[0].source, span(2));
    assert_eq!(compiled.source_ranges[1].point_end_exclusive, 3);
    assert_eq!(compiled.source_ranges[1].source_segment_ordinal, 1);
    assert_eq!(compiled.source_ranges[1].source, span(3));
    assert!(
        compiled
            .source_ranges
            .iter()
            .all(|range| range.source_segment_ordinal != 2 && range.source != span(4))
    );
}

#[test]
fn corridor_start_at_source_boundary_keeps_the_first_point_in_a_source_range() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(1.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(2.0, 0.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };
    let reference = compile_alignment_reference(&program, station_row_bytes(2)).unwrap();

    let compiled = compile_offset_curve(
        offset_input(&program, &reference, [1.0, 2.0], [0.0, 0.0]),
        AuthoringLaneDirection::Forward,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        2,
    )
    .unwrap();

    assert_eq!(compiled.source_ranges[0].point_start, 0);
    assert_eq!(
        compiled.source_ranges.last().unwrap().point_end_exclusive,
        u32::try_from(compiled.points.len()).unwrap()
    );
}

#[test]
fn offset_curve_clips_station_interval_and_reverses_backward_lane() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![AuthoringCurveSegmentDeclaration {
            smooth_entry: false,
            fixed_end: None,
            geometry: AuthoringCurveSegmentGeometry::Line {
                end: point(10.0, 0.0),
            },
            span: span(2),
            point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
        }]
        .into_boxed_slice(),
    };
    let reference = compile_alignment_reference(&program, station_row_bytes(1)).unwrap();
    let forward = compile_offset_curve(
        offset_input(&program, &reference, [2.0, 8.0], [2.0, 4.0]),
        AuthoringLaneDirection::Forward,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        2,
    )
    .unwrap();
    assert_eq!(forward.points.len(), 2);
    assert_eq!(forward.points[0].x, 2.0);
    assert_eq!(forward.points[0].z, -2.0);
    assert_eq!(forward.points[1].x, 8.0);
    assert_eq!(forward.points[1].z, -4.0);
    assert_eq!(
        forward.length.millimetres(),
        laneflow_static_contract::millimetres_from_si(40.0_f64.sqrt()).unwrap()
    );

    let backward = compile_offset_curve(
        offset_input(&program, &reference, [2.0, 8.0], [2.0, 4.0]),
        AuthoringLaneDirection::Backward,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        2,
    )
    .unwrap();
    assert_eq!(
        backward.points,
        forward.points.iter().rev().copied().collect()
    );
    assert_eq!(backward.length.millimetres(), forward.length.millimetres());
}

#[test]
fn offset_source_join_welds_only_within_the_five_millimeter_gate() {
    fn joined_program(second_end_z: f64) -> AuthoringCurveProgramDeclaration {
        AuthoringCurveProgramDeclaration {
            initial_tangent_xz: None,
            start: point(0.0, 0.0),
            start_span: span(1),
            segments: vec![
                AuthoringCurveSegmentDeclaration {
                    smooth_entry: false,
                    fixed_end: None,
                    geometry: AuthoringCurveSegmentGeometry::Line {
                        end: point(10.0, 0.0),
                    },
                    span: span(2),
                    point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
                },
                AuthoringCurveSegmentDeclaration {
                    smooth_entry: false,
                    fixed_end: None,
                    geometry: AuthoringCurveSegmentGeometry::Line {
                        end: point(20.0, second_end_z),
                    },
                    span: span(3),
                    point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
                },
            ]
            .into_boxed_slice(),
        }
    }

    let accepted = joined_program(0.001);
    let reference = compile_alignment_reference(&accepted, station_row_bytes(2)).unwrap();
    let station_end = reference.station_rows.last().unwrap().cumulative_end_meters;
    let offset = compile_offset_curve(
        offset_input(&accepted, &reference, [0.0, station_end], [1.0, 1.0]),
        AuthoringLaneDirection::Forward,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        3,
    )
    .unwrap();
    assert_eq!(offset.points.len(), 3);
    assert_eq!(offset.points[1].x, 10.0);
    assert_eq!(offset.points[1].z, -1.0);

    let rejected = joined_program(0.1);
    let reference = compile_alignment_reference(&rejected, station_row_bytes(2)).unwrap();
    let station_end = reference.station_rows.last().unwrap().cumulative_end_meters;
    assert_eq!(
        compile_offset_curve(
            offset_input(&rejected, &reference, [0.0, station_end], [1.0, 1.0]),
            AuthoringLaneDirection::Forward,
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
            3
        )
        .err(),
        Some(
            NumericFreezeError::from(NumericFreezeKind::SourceJoinGapExceeded)
                .at_segment(0)
                .at_point_role(CurvePointRole::End)
        )
    );
}

#[test]
fn corridor_start_at_source_boundary_keeps_the_preceding_offset_owner() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(10.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(10.0, 10.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };
    let reference = compile_alignment_reference(&program, station_row_bytes(2)).unwrap();

    assert_eq!(
        compile_offset_curve(
            offset_input(&program, &reference, [10.0, 20.0], [1.0, 1.0]),
            AuthoringLaneDirection::Forward,
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
            3
        )
        .err(),
        Some(
            NumericFreezeError::from(NumericFreezeKind::SourceJoinGapExceeded)
                .at_segment(0)
                .at_point_role(CurvePointRole::End)
        )
    );
}

#[test]
fn corridor_start_at_source_boundary_checks_the_preceding_tangent() {
    let program = AuthoringCurveProgramDeclaration {
        initial_tangent_xz: None,
        start: point(0.0, 0.0),
        start_span: span(1),
        segments: vec![
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(10.0, 0.0),
                },
                span: span(2),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1002) },
            },
            AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::Line {
                    end: point(10.0, 10.0),
                },
                span: span(3),
                point_spans: AuthoringCurveSegmentPointSpans::Line { end: span(1003) },
            },
        ]
        .into_boxed_slice(),
    };
    let reference = compile_alignment_reference(&program, station_row_bytes(2)).unwrap();

    assert_eq!(
        compile_offset_curve(
            offset_input(&program, &reference, [10.0, 20.0], [0.0, 0.0]),
            AuthoringLaneDirection::Forward,
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
            3
        )
        .err(),
        Some(
            NumericFreezeError::from(NumericFreezeKind::DirectionDiscontinuity)
                .at_segment(0)
                .at_point_role(CurvePointRole::End)
        )
    );
}

#[test]
fn member_offsets_sum_widths_from_the_reference_outward() {
    let profiles = [
        AuthoringWidthProfile {
            start_width_meters: 2.0,
            end_width_meters: 4.0,
        },
        AuthoringWidthProfile {
            start_width_meters: 4.0,
            end_width_meters: 6.0,
        },
        AuthoringWidthProfile {
            start_width_meters: 6.0,
            end_width_meters: 8.0,
        },
        AuthoringWidthProfile {
            start_width_meters: 2.0,
            end_width_meters: 2.0,
        },
    ];
    assert_eq!(
        derive_member_offset_endpoints(&profiles, 1, |_, _| {})
            .unwrap()
            .as_ref(),
        [
            MemberOffsetEndpoints {
                start_meters: 3.0,
                end_meters: 5.0,
            },
            MemberOffsetEndpoints {
                start_meters: 0.0,
                end_meters: 0.0,
            },
            MemberOffsetEndpoints {
                start_meters: -5.0,
                end_meters: -7.0,
            },
            MemberOffsetEndpoints {
                start_meters: -9.0,
                end_meters: -12.0,
            },
        ]
    );
    assert_eq!(
        derive_member_offset_endpoints(&profiles, profiles.len(), |_, _| {}),
        Err(NumericFreezeError::from(
            NumericFreezeKind::StationOutOfRange
        ))
    );
}

#[test]
fn member_offsets_add_each_intermediate_width_once() {
    let reference_half = f64::from_bits(0x3ff6_13fd_14e5_b137);
    let intermediate = f64::from_bits(0x4005_f2f1_b98a_74a2);
    let outer = f64::from_bits(0x4009_0f04_8499_edb0);
    let profiles = |values: [f64; 3]| {
        values.map(|width| AuthoringWidthProfile {
            start_width_meters: width,
            end_width_meters: width,
        })
    };

    let left = derive_member_offset_endpoints(
        &profiles([outer, intermediate, 2.0 * reference_half]),
        2,
        |_, _| {},
    )
    .unwrap();
    let expected_left = (reference_half + intermediate) + 0.5 * outer;
    let split_left = ((reference_half + 0.5 * intermediate) + 0.5 * intermediate) + 0.5 * outer;
    assert_ne!(expected_left.to_bits(), split_left.to_bits());
    assert_eq!(left[0].start_meters.to_bits(), expected_left.to_bits());

    let right = derive_member_offset_endpoints(
        &profiles([2.0 * reference_half, intermediate, outer]),
        0,
        |_, _| {},
    )
    .unwrap();
    let expected_right = (-reference_half - intermediate) - 0.5 * outer;
    let split_right = ((-reference_half - 0.5 * intermediate) - 0.5 * intermediate) - 0.5 * outer;
    assert_ne!(expected_right.to_bits(), split_right.to_bits());
    assert_eq!(right[2].start_meters.to_bits(), expected_right.to_bits());
}

#[test]
fn zero_width_right_offset_is_canonical_positive_zero() {
    let profiles = [
        AuthoringWidthProfile {
            start_width_meters: 0.0,
            end_width_meters: 1.0,
        },
        AuthoringWidthProfile {
            start_width_meters: 0.0,
            end_width_meters: 1.0,
        },
    ];

    let offsets = derive_member_offset_endpoints(&profiles, 0, |_, _| {}).unwrap();
    assert_eq!(offsets[1].start_meters.to_bits(), 0.0_f64.to_bits());
}
