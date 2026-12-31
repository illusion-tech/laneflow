#[path = "compile_geometry/curves.rs"]
mod curves;

use std::sync::Arc;

use super::*;
use crate::declaration::{
    AuthoringCurveCubicPointSpans, AuthoringCurveSegmentDeclaration, AuthoringCurveSegmentGeometry,
    AuthoringCurveSegmentPointSpans, AuthoringPoint3F64,
};
use crate::module::size_bytes;
use crate::road_editing::{
    AuthoringLaneInput, AuthoringLaneReference, CanonicalFrameInput, CanonicalFrameReference,
    LaneEdgeInput, LaneEdgeReference, LinearWidthProfile, RoadAlignmentInput,
    RoadAlignmentReference, RoadCorridorInput, RoadCorridorReference, RoadEditingCorridorElement,
    RoadEditingCurveProgram, RoadEditingCurveSegment, RoadEditingDeclaration,
    RoadEditingLaneDirection, RoadEditingModuleHeader, RoadEditingPoint3, RoadEditingProvenance,
    RoadEditingSourceModule, RoadEditingSourceModuleBuilder, RoadEditingStationEnd,
    RoadSectionInput, RoadSectionReference,
};
use crate::{
    CompileProfile, RoadEditingAddressKind, RoadEditingOwner, RoadEditingPropertyStep,
    RoadEditingRelationKind, RoadEditingRelationOccurrence, RoadEditingStructKind,
    RoadEditingSubject, RoadEditingTableKind, RoadEditingUnionKind, SourceSpan,
};
use laneflow_static_contract::EntityKind;

fn point(x: f64, z: f64) -> AuthoringPoint3F64 {
    AuthoringPoint3F64 { x, y: 0.0, z }
}

fn span(column: u32) -> crate::SourceLocation {
    SourceSpan::point(Arc::from("roads/main"), 1, column).into()
}

fn station_row_bytes(rows: u64) -> u64 {
    rows * u64::try_from(core::mem::size_of::<ReferenceStationRow>()).unwrap()
}

fn compilation_budget(
    station_row_byte_limit: u64,
    point_limit: u64,
    scratch_limit: u64,
) -> GeometryCompilationBudget {
    compilation_budget_with_live(station_row_byte_limit, point_limit, scratch_limit, u64::MAX)
}

fn compilation_budget_with_live(
    station_row_byte_limit: u64,
    point_limit: u64,
    scratch_limit: u64,
    live_headroom: u64,
) -> GeometryCompilationBudget {
    GeometryCompilationBudget {
        shared_surface_jets: false,
        station_row_byte_limit,
        point_limit,
        scratch_limit,
        live_headroom,
    }
}

fn lowered_geometry_fixture() -> (Box<[RoadAlignmentDeclaration]>, Vec<TypedAstDeclaration>) {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let module = super::super::writer::tests::module_with_every_declaration(&limits);
    let (alignments, mut declarations) = lowered_module(&limits, module);
    declarations.retain(|declaration| {
        !matches!(
            declaration,
            TypedAstDeclaration::LaneEdge(edge)
                if edge.header.stable_key.as_ref() == "edge-b"
        )
    });
    (alignments, declarations)
}

/// 把一个手工搭建的 source module 走完 write → verify → lower 全链路，
/// 返回与生产路径完全一致的 lowered declarations（含全部保留位置）。
fn lowered_module(
    limits: &CompileProfile,
    module: RoadEditingSourceModule,
) -> (Box<[RoadAlignmentDeclaration]>, Vec<TypedAstDeclaration>) {
    let bytes = super::super::writer::RoadEditingSourceWriter::new(limits)
        .write(module)
        .unwrap();
    let input = super::super::input::RoadEditingModuleInput::try_new(
        "road-editing",
        bytes.as_bytes(),
        None,
    )
    .unwrap();
    let verified = super::super::reader::verify_source(input, limits, 0, 0, 0).unwrap();
    let locations =
        super::super::location::RoadEditingLocationFactory::from_verified_root(verified.root());
    let shared_namespace = Arc::from(verified.root().module_header().authoring_namespace_id());
    let alignments = super::super::lowering::lower_road_alignments(
        verified.root(),
        &locations,
        &shared_namespace,
    );
    let mut declarations = Vec::new();
    super::super::lowering::lower_topology_authoring_declarations(
        verified.root(),
        &locations,
        &shared_namespace,
        &mut declarations,
    )
    .unwrap();
    super::super::lowering::lower_owner_scoped_declarations(
        verified.root(),
        &locations,
        &shared_namespace,
        &mut declarations,
    );
    (alignments.into_boxed_slice(), declarations)
}

/// 自定义 reference/internal 曲线的最小全量 fixture：alignment + corridor + section +
/// lane + edge-a/edge-b，可选带显式曲线的 edge-internal。
fn curve_fixture_module(
    limits: &CompileProfile,
    reference_curve: RoadEditingCurveProgram,
    internal_curve: Option<RoadEditingCurveProgram>,
    corridor_start_meters: f64,
) -> RoadEditingSourceModule {
    let mut builder = RoadEditingSourceModuleBuilder::new(
        RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city",
            "road-editing",
            Vec::new(),
            RoadEditingProvenance::direct("editor save").expect("provenance"),
        )
        .expect("header"),
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        limits,
    )
    .expect("builder");
    builder
        .add_alignment(
            RoadAlignmentInput::try_new(
                "alignment",
                CanonicalFrameReference::local("frame").expect("frame ref"),
                reference_curve,
            )
            .expect("alignment"),
        )
        .expect("add alignment");
    let corridor = RoadCorridorReference::local("corridor").expect("corridor ref");
    let section = RoadSectionReference::owner_scoped(vec!["corridor".into()], "section")
        .expect("section ref");
    let lane =
        AuthoringLaneReference::owner_scoped(vec!["corridor".into(), "section".into()], "lane")
            .expect("lane ref");
    let edge_a = LaneEdgeReference::local("edge-a").expect("edge a");
    let edge_b = LaneEdgeReference::local("edge-b").expect("edge b");
    let mut declarations = vec![
        RoadEditingDeclaration::CanonicalFrame(
            CanonicalFrameInput::try_new("frame").expect("frame"),
        ),
        RoadEditingDeclaration::RoadCorridor(
            RoadCorridorInput::try_new(
                "corridor",
                RoadAlignmentReference::try_new("alignment").expect("alignment ref"),
                corridor_start_meters,
                RoadEditingStationEnd::AlignmentEnd,
                section.clone(),
                lane.clone(),
                vec![RoadEditingCorridorElement::RoadSection(section.clone())],
            )
            .expect("corridor"),
        ),
        RoadEditingDeclaration::RoadSection(
            RoadSectionInput::try_new("section", "motorLane", vec![lane], corridor)
                .expect("section"),
        ),
        RoadEditingDeclaration::AuthoringLane(
            AuthoringLaneInput::try_new(
                "lane",
                edge_a.clone(),
                RoadEditingLaneDirection::Forward,
                LinearWidthProfile::try_new(3.5, 3.5).expect("lane width"),
                None,
                section,
            )
            .expect("lane"),
        ),
        RoadEditingDeclaration::LaneEdge(
            LaneEdgeInput::try_new("edge-a", 10.0, vec![edge_b.clone()], None).expect("edge a"),
        ),
        RoadEditingDeclaration::LaneEdge(
            LaneEdgeInput::try_new("edge-b", 10.0, Vec::new(), None).expect("edge b"),
        ),
    ];
    if let Some(curve) = internal_curve {
        declarations.push(RoadEditingDeclaration::LaneEdge(
            LaneEdgeInput::try_new("edge-internal", 8.0, Vec::new(), Some(curve))
                .expect("internal edge"),
        ));
    }
    for declaration in declarations {
        builder.add_declaration(declaration).expect("declaration");
    }
    builder.finish().expect("module")
}

fn fixture_point(x: f64, z: f64) -> RoadEditingPoint3 {
    RoadEditingPoint3::try_new(x, 0.0, z).expect("point")
}

/// 断言位置是 owner-local 的 CurveSegment ordinal 出现位，且携带闭合路径与 canvas。
fn assert_segment_occurrence_location(
    location: &SourceLocation,
    expected_owner_kind: RoadEditingAddressKind,
    expected_owner_key: &str,
    expected_ordinal: u32,
    expected_steps: &[RoadEditingPropertyStep],
    expected_canvas: Option<&str>,
) {
    let road = location.road_editing().expect("road-editing location");
    let RoadEditingSubject::OwnerLocal {
        owner: RoadEditingOwner::Address(owner),
        relation,
        occurrence: RoadEditingRelationOccurrence::OrderedProductOrdinal(ordinal),
    } = road.subject()
    else {
        panic!("curve location must be an owner-local segment occurrence");
    };
    assert_eq!(*ordinal, expected_ordinal);
    assert_eq!(*relation, RoadEditingRelationKind::CurveSegment);
    assert_eq!(owner.kind(), expected_owner_kind);
    assert_eq!(owner.local_key(road.context()), expected_owner_key);
    assert_eq!(
        road.property_path().expect("closed property path").steps(),
        expected_steps
    );
    assert_eq!(road.canvas_selection(), expected_canvas);
}

const CURVE_GEOMETRY_STEP: RoadEditingPropertyStep = RoadEditingPropertyStep::TableField {
    table: RoadEditingTableKind::CurveSegment,
    field_id: 1,
};
const CURVE_POINT_LEAF_STEP: RoadEditingPropertyStep = RoadEditingPropertyStep::StructMember {
    structure: RoadEditingStructKind::Vec3F64,
    member_id: 0,
};

fn curve_point_steps(
    discriminant: u8,
    table: RoadEditingTableKind,
    field_id: u16,
) -> [RoadEditingPropertyStep; 4] {
    [
        CURVE_GEOMETRY_STEP,
        RoadEditingPropertyStep::UnionVariant {
            union: RoadEditingUnionKind::CurveSegmentGeometry,
            discriminant,
        },
        RoadEditingPropertyStep::TableField { table, field_id },
        CURVE_POINT_LEAF_STEP,
    ]
}

#[test]
fn module_geometry_compilation_replaces_authoring_authorities_atomically() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let usage = compile_authoring_geometry(
        &mut |_| {},
        "city",
        alignments,
        &mut declarations,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        compilation_budget(station_row_bytes(1), 6, u64::MAX),
    )
    .unwrap();
    assert_eq!(usage.output_point_count, 6);
    let retained_source_ranges = declarations
        .iter()
        .map(|declaration| match declaration {
            TypedAstDeclaration::LaneEdge(edge) => match &edge.geometry_authority {
                LaneEdgeGeometryAuthority::Compiled(geometry) => geometry.source_ranges.len(),
                LaneEdgeGeometryAuthority::DirectLength(_)
                | LaneEdgeGeometryAuthority::Authoring { .. } => 0,
            },
            TypedAstDeclaration::FacilityBand(facility) => facility
                .compiled_geometry
                .as_ref()
                .map_or(0, |geometry| geometry.source_ranges.len()),
            _ => 0,
        })
        .sum::<usize>();
    assert_eq!(
        usage.output_source_range_count,
        u64::try_from(retained_source_ranges).unwrap()
    );
    assert!(usage.peak_scratch_bytes > 0);

    let edge_a = declarations
        .iter()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::LaneEdge(edge) if edge.header.stable_key.as_ref() == "edge-a" => {
                Some(edge)
            }
            _ => None,
        })
        .unwrap();
    let LaneEdgeGeometryAuthority::Compiled(geometry) = &edge_a.geometry_authority else {
        panic!("section-derived edge must have compiled geometry");
    };
    assert_eq!(geometry.length.millimetres(), 10_000);
    assert_eq!(geometry.centerline_points.len(), 2);
    assert_eq!(
        geometry
            .canonical_frame
            .as_ref()
            .unwrap()
            .declaration_key()
            .as_ref(),
        "frame"
    );

    let internal = declarations
        .iter()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::LaneEdge(edge)
                if edge.header.stable_key.as_ref() == "edge-internal" =>
            {
                Some(edge)
            }
            _ => None,
        })
        .unwrap();
    let LaneEdgeGeometryAuthority::Compiled(geometry) = &internal.geometry_authority else {
        panic!("junction-internal edge must have compiled geometry");
    };
    assert!(geometry.canonical_frame.is_none());

    let facility = declarations
        .iter()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::FacilityBand(value) => Some(value),
            _ => None,
        })
        .unwrap();
    assert!(facility.authoring_width_profile.is_none());
    assert_eq!(
        facility
            .compiled_geometry
            .as_ref()
            .unwrap()
            .centerline_points
            .len(),
        2
    );
    assert!(declarations.iter().all(|declaration| {
        match declaration {
            TypedAstDeclaration::RoadCorridor(value) => value.authoring_geometry.is_none(),
            TypedAstDeclaration::RoadSection(value) => value
                .lanes
                .iter()
                .all(|lane| lane.authoring_geometry.is_none()),
            _ => true,
        }
    }));
    for declaration in &declarations {
        let mut visited = Vec::new();
        declaration
            .try_visit_source_locations(|source| {
                visited.push(source.clone());
                Ok::<_, ()>(())
            })
            .unwrap();
        let source_ranges = match declaration {
            TypedAstDeclaration::LaneEdge(edge) => {
                let LaneEdgeGeometryAuthority::Compiled(geometry) = &edge.geometry_authority else {
                    continue;
                };
                geometry.source_ranges.as_ref()
            }
            TypedAstDeclaration::FacilityBand(facility) => facility
                .compiled_geometry
                .as_ref()
                .map_or(&[][..], |geometry| geometry.source_ranges.as_ref()),
            _ => continue,
        };
        assert!(
            source_ranges
                .iter()
                .all(|range| visited.contains(&range.source))
        );
    }

    let (alignments, mut rejected) = lowered_geometry_fixture();
    assert!(matches!(
        compile_authoring_geometry(
        &mut |_|{},
            "city",
            alignments,
            &mut rejected,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 5, u64::MAX),
        ),
        Err(GeometryCompilationError::Numeric { error, .. })
            if error.kind() == NumericFreezeKind::GeometryPointLimit
    ));
    assert!(rejected.iter().any(|declaration| matches!(
        declaration,
        TypedAstDeclaration::LaneEdge(edge)
            if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
    )));
}

#[test]
fn corridor_reference_lane_must_belong_to_the_reference_section_and_be_forward() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let section = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::RoadSection(value) => Some(value),
            _ => None,
        })
        .unwrap();
    section.lanes[0]
        .authoring_geometry
        .as_mut()
        .unwrap()
        .direction = AuthoringLaneDirection::Backward;

    assert!(matches!(
        compile_authoring_geometry(
        &mut |_|{},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, u64::MAX),
        ),
        Err(GeometryCompilationError::Numeric { error, .. })
            if error.kind() == NumericFreezeKind::GeometryTopologyMismatch
    ));
}

#[test]
fn corridor_elements_must_retain_the_containing_corridor_owner() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let cross_owner_address = TypedAstEntityAddress::owner_scoped(
        Arc::<[Arc<str>]>::from([Arc::from("other-corridor")]),
        Arc::from("facility"),
    );
    let corridor = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::RoadCorridor(value) => Some(value),
            _ => None,
        })
        .unwrap();
    let facility_reference = corridor
        .elements
        .iter_mut()
        .find_map(|element| match element {
            OwnedCorridorElementReference::FacilityBand(reference) => Some(reference),
            OwnedCorridorElementReference::RoadSection(_) => None,
        })
        .unwrap();
    facility_reference.target_address = cross_owner_address.clone();
    let facility = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::FacilityBand(value) => Some(value),
            _ => None,
        })
        .unwrap();
    facility.header.source_address = cross_owner_address;

    assert!(matches!(
        compile_authoring_geometry(
        &mut |_|{},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, u64::MAX),
        ),
        Err(GeometryCompilationError::Numeric { error, .. })
            if error.kind() == NumericFreezeKind::GeometryTopologyMismatch
    ));
}

#[test]
fn typed_geometry_resolution_is_independent_of_declaration_order() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    declarations.reverse();
    let usage = compile_authoring_geometry(
        &mut |_| {},
        "city",
        alignments,
        &mut declarations,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        compilation_budget(station_row_bytes(1), 6, u64::MAX),
    )
    .unwrap();
    assert_eq!(usage.output_point_count, 6);
    assert!(declarations.iter().all(|declaration| match declaration {
        TypedAstDeclaration::LaneEdge(edge) => !matches!(
            edge.geometry_authority,
            LaneEdgeGeometryAuthority::Authoring { .. }
        ),
        TypedAstDeclaration::FacilityBand(facility) => {
            facility.authoring_width_profile.is_none()
        }
        _ => true,
    }));
}

#[test]
fn typed_geometry_index_keeps_entity_kind_in_the_lookup_key() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let section_address = declarations
        .iter()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::RoadSection(section) => {
                Some(section.header.source_address.clone())
            }
            _ => None,
        })
        .unwrap();
    let corridor = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::RoadCorridor(value) => Some(value),
            _ => None,
        })
        .unwrap();
    let facility_reference = corridor
        .elements
        .iter_mut()
        .find_map(|element| match element {
            OwnedCorridorElementReference::FacilityBand(reference) => Some(reference),
            OwnedCorridorElementReference::RoadSection(_) => None,
        })
        .unwrap();
    facility_reference.target_address = section_address.clone();
    let facility = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::FacilityBand(value) => Some(value),
            _ => None,
        })
        .unwrap();
    facility.header.source_address = section_address;

    let usage = compile_authoring_geometry(
        &mut |_| {},
        "city",
        alignments,
        &mut declarations,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        compilation_budget(station_row_bytes(1), 6, u64::MAX),
    )
    .unwrap();
    assert_eq!(usage.output_point_count, 6);
}

#[test]
fn alignment_corridors_must_form_a_complete_station_partition() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let corridor = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::RoadCorridor(value) => Some(value),
            _ => None,
        })
        .unwrap();
    corridor
        .authoring_geometry
        .as_mut()
        .unwrap()
        .start_station_meters = 1.0;
    assert!(matches!(
        compile_authoring_geometry(
        &mut |_|{},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, u64::MAX),
        ),
        Err(GeometryCompilationError::Numeric { error, .. })
            if error.kind() == NumericFreezeKind::GeometryTopologyMismatch
    ));

    let (alignments, mut declarations) = lowered_geometry_fixture();
    let corridor = declarations
        .iter_mut()
        .find_map(|declaration| match declaration {
            TypedAstDeclaration::RoadCorridor(value) => Some(value),
            _ => None,
        })
        .unwrap();
    corridor.authoring_geometry.as_mut().unwrap().end_station = AuthoringStationEnd::Finite(10.0);
    assert!(matches!(
        compile_authoring_geometry(
        &mut |_|{},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, u64::MAX),
        ),
        Err(GeometryCompilationError::Numeric { error, .. })
            if error.kind() == NumericFreezeKind::GeometryTopologyMismatch
    ));

    fn validate_two_corridors(second_start: f64) -> Result<(), NumericFreezeError> {
        let (alignments, mut declarations) = lowered_geometry_fixture();
        let corridor_index = declarations
            .iter()
            .position(|declaration| matches!(declaration, TypedAstDeclaration::RoadCorridor(_)))
            .unwrap();
        let duplicate = {
            let TypedAstDeclaration::RoadCorridor(template) = &declarations[corridor_index] else {
                unreachable!()
            };
            let geometry = template.authoring_geometry.as_ref().unwrap();
            crate::declaration::RoadCorridorDeclaration {
                design_vehicle: None,
                cross_section: None,
                header: crate::declaration::DeclarationHeader {
                    entity_kind: template.header.entity_kind,
                    source_address: template.header.source_address.clone(),
                    stable_key: Arc::clone(&template.header.stable_key),
                    span: template.header.span.clone(),
                },
                reference_section: template.reference_section.clone(),
                elements: template
                    .elements
                    .iter()
                    .map(|element| match element {
                        OwnedCorridorElementReference::RoadSection(reference) => {
                            OwnedCorridorElementReference::RoadSection(reference.clone())
                        }
                        OwnedCorridorElementReference::FacilityBand(reference) => {
                            OwnedCorridorElementReference::FacilityBand(reference.clone())
                        }
                    })
                    .collect(),
                authoring_geometry: Some(crate::declaration::RoadCorridorAuthoringGeometry {
                    station_mapping_request: None,
                    complete: false,
                    extents: Box::default(),
                    gaps: Box::new([]),
                    road_alignment_key: Arc::clone(&geometry.road_alignment_key),
                    road_alignment_key_span: geometry.road_alignment_key_span.clone(),
                    start_station_meters: second_start,
                    end_station: AuthoringStationEnd::AlignmentEnd,
                    reference_lane: geometry.reference_lane.clone(),
                }),
            }
        };
        let TypedAstDeclaration::RoadCorridor(first) = &mut declarations[corridor_index] else {
            unreachable!()
        };
        first.authoring_geometry.as_mut().unwrap().end_station = AuthoringStationEnd::Finite(5.0);
        declarations.push(TypedAstDeclaration::RoadCorridor(duplicate));

        let input_scratch = alignment_input_scratch_bytes(&alignments).unwrap();
        let mut scratch = GeometryScratchBudget::new(u64::MAX, input_scratch, u64::MAX).unwrap();
        let plans =
            resolve_corridor_plans("city", &alignments, &declarations, &mut scratch).unwrap();
        validate_station_partitions(&plans)
    }

    assert_eq!(validate_two_corridors(5.0), Ok(()));
    assert_eq!(
        validate_two_corridors(6.0),
        Err(NumericFreezeError::from(
            NumericFreezeKind::GeometryTopologyMismatch
        ))
    );
    assert_eq!(
        validate_two_corridors(4.0),
        Err(NumericFreezeError::from(
            NumericFreezeKind::GeometryTopologyMismatch
        ))
    );
}

#[test]
fn every_alignment_must_have_a_complete_corridor_partition() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let mut alignments = alignments.into_vec();
    alignments.push(RoadAlignmentDeclaration {
        road_alignment_key: Arc::from("unused"),
        canonical_frame: alignments[0].canonical_frame.clone(),
        reference_line: AuthoringCurveProgramDeclaration {
            initial_tangent_xz: None,
            start: point(0.0, 0.0),
            start_span: span(10),
            segments: vec![AuthoringCurveSegmentDeclaration {
                smooth_entry: false,
                fixed_end: None,
                geometry: AuthoringCurveSegmentGeometry::CubicBezier {
                    control_1: point(0.0, 0.0),
                    control_2: point(0.0, 0.0),
                    end: point(0.0, 0.0),
                },
                span: span(11),
                point_spans: AuthoringCurveSegmentPointSpans::CubicBezier(Box::new(
                    AuthoringCurveCubicPointSpans {
                        control_1: span(1011),
                        control_2: span(2011),
                        end: span(3011),
                    },
                )),
            }]
            .into_boxed_slice(),
        },
        span: span(9),
    });

    assert!(matches!(
        compile_authoring_geometry(
        &mut |_|{},
            "city",
            alignments.into_boxed_slice(),
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, u64::MAX),
        ),
        Err(GeometryCompilationError::Numeric { error, .. })
            if error.kind() == NumericFreezeKind::GeometryTopologyMismatch
    ));
    assert!(declarations.iter().any(|declaration| matches!(
        declaration,
        TypedAstDeclaration::LaneEdge(edge)
            if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
    )));
}

#[test]
fn geometry_scratch_limit_is_checked_at_the_exact_requested_capacity_boundary() {
    let attempt = |scratch_limit| {
        let (alignments, mut declarations) = lowered_geometry_fixture();
        compile_authoring_geometry(
            &mut |_| {},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, scratch_limit),
        )
    };
    let unlimited = attempt(u64::MAX).unwrap();
    let exact_peak = unlimited.peak_scratch_bytes;
    assert_eq!(attempt(exact_peak), Ok(unlimited));
    assert_eq!(
        attempt(exact_peak - 1),
        Err(GeometryCompilationError::ScratchLimit {
            limit: exact_peak - 1,
            observed: exact_peak,
        })
    );
    let (alignments, mut declarations) = lowered_geometry_fixture();
    assert!(matches!(
        compile_authoring_geometry(
            &mut |_| {},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, exact_peak - 1),
        ),
        Err(GeometryCompilationError::ScratchLimit { .. })
    ));
    assert!(declarations.iter().any(|declaration| matches!(
        declaration,
        TypedAstDeclaration::LaneEdge(edge)
            if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
    )));
}

#[test]
fn alignment_input_backing_counts_toward_stage_scratch() {
    let (alignments, mut declarations) = lowered_geometry_fixture();
    let input_scratch = alignment_input_scratch_bytes(&alignments).unwrap();
    assert!(input_scratch > 0);
    assert_eq!(
        compile_authoring_geometry(
            &mut |_| {},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget(station_row_bytes(1), 6, input_scratch - 1),
        ),
        Err(GeometryCompilationError::ScratchLimit {
            limit: input_scratch - 1,
            observed: input_scratch,
        })
    );
    assert!(declarations.iter().any(|declaration| matches!(
        declaration,
        TypedAstDeclaration::LaneEdge(edge)
            if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
    )));
}

#[test]
fn topology_history_enters_live_peak_before_released_indexes_disappear() {
    let (alignments, declarations) = lowered_geometry_fixture();
    let input_scratch = alignment_input_scratch_bytes(&alignments).unwrap();
    let mut scratch = GeometryScratchBudget::new(u64::MAX, input_scratch, u64::MAX).unwrap();
    let plans = resolve_corridor_plans("city", &alignments, &declarations, &mut scratch).unwrap();
    validate_station_partitions(&plans).unwrap();
    let topology_peak = scratch.dynamic_peak();
    assert!(
        topology_peak > scratch.dynamic_live(),
        "fixture must release topology indexes before numeric geometry starts"
    );
    drop(plans);

    let (alignments, mut rejected) = lowered_geometry_fixture();
    assert_eq!(
        compile_authoring_geometry(
            &mut |_| {},
            "city",
            alignments,
            &mut rejected,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget_with_live(station_row_bytes(1), 6, u64::MAX, topology_peak - 1,),
        ),
        Err(GeometryCompilationError::LiveLimit {
            limit: topology_peak - 1,
            observed: topology_peak,
        })
    );
    assert!(rejected.iter().any(|declaration| matches!(
        declaration,
        TypedAstDeclaration::LaneEdge(edge)
            if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
    )));
}

#[test]
fn dynamic_scratch_reserve_checks_live_before_changing_the_ledger() {
    let mut scratch = GeometryScratchBudget::new(100, 10, 4).unwrap();
    scratch.reserve_bytes(4).unwrap();
    assert_eq!(scratch.dynamic_live(), 4);
    assert_eq!(scratch.dynamic_peak(), 4);

    assert_eq!(
        scratch.reserve_bytes(1),
        Err(GeometryCompilationError::LiveLimit {
            limit: 4,
            observed: 5,
        })
    );
    assert_eq!(
        scratch.dynamic_live(),
        4,
        "a rejected reserve must not claim bytes that were never allocated"
    );
    assert_eq!(scratch.dynamic_peak(), 4);
}

#[test]
fn live_limit_formula_counts_source_ranges_at_the_exact_byte_boundary() {
    let scratch_bytes = 17;
    let point_count = 3;
    let source_range_count = 5;
    let exact = scratch_bytes
        + size_bytes::<CanonicalPoint3F32Input>(point_count)
        + size_bytes::<CompiledGeometrySourceRange>(source_range_count);
    assert_eq!(
        check_live_limit(exact, scratch_bytes, point_count, source_range_count,),
        Ok(exact)
    );
    assert_eq!(
        check_live_limit(exact - 1, scratch_bytes, point_count, source_range_count,),
        Err(GeometryCompilationError::LiveLimit {
            limit: exact - 1,
            observed: exact,
        })
    );
}

#[test]
fn geometry_live_limit_counts_points_source_ranges_and_numeric_scratch_atomically() {
    let attempt = |live_headroom| {
        let (alignments, mut declarations) = lowered_geometry_fixture();
        let result = compile_authoring_geometry(
            &mut |_| {},
            "city",
            alignments,
            &mut declarations,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            compilation_budget_with_live(station_row_bytes(1), 6, u64::MAX, live_headroom),
        );
        (result, declarations)
    };

    let (unlimited, _) = attempt(u64::MAX);
    let unlimited = unlimited.unwrap();
    let exact_peak = unlimited.peak_output_and_scratch_bytes;
    assert!(
        exact_peak
            >= size_bytes::<CanonicalPoint3F32Input>(unlimited.output_point_count).saturating_add(
                size_bytes::<CompiledGeometrySourceRange>(unlimited.output_source_range_count,)
            )
    );
    assert_eq!(attempt(exact_peak).0, Ok(unlimited));

    let (rejected, declarations) = attempt(exact_peak - 1);
    assert!(matches!(
        rejected,
        Err(GeometryCompilationError::LiveLimit {
            limit,
            observed,
        }) if limit == exact_peak - 1 && observed == exact_peak
    ));
    assert!(declarations.iter().any(|declaration| matches!(
        declaration,
        TypedAstDeclaration::LaneEdge(edge)
            if matches!(edge.geometry_authority, LaneEdgeGeometryAuthority::Authoring { .. })
    )));
}
