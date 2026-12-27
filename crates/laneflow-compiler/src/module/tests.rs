use std::sync::Arc;

use crate::declaration::TypedAstDeclaration;
use crate::*;
use laneflow_static_contract::{EntityKind, FieldTag};

use super::*;
use crate::{DiagnosticCode, DiagnosticPayload, LaneEdgeReference, SourceModuleHeaderInput};

fn header(namespace: &str, document: &str) -> SourceModuleHeader {
    let limits = CompileProfile::single_network_10k_stable_entities();
    header_with_limits(namespace, document, &limits)
}

fn header_with_limits(
    namespace: &str,
    document: &str,
    limits: &CompileProfile,
) -> SourceModuleHeader {
    SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: crate::road_editing::NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: namespace,
            source_document_key: document,
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [0x11; 32],
            frontend_options_digest: [0x22; 32],
            random_seed: Some(42),
            provenance: "repository:laneflow",
        },
        limits,
    )
    .unwrap()
}

fn module(namespace: &str, imports: &[&str]) -> SyntheticModule {
    module_with_document(namespace, namespace, imports)
}

fn module_with_document(namespace: &str, document: &str, imports: &[&str]) -> SyntheticModule {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = SyntheticModuleBuilder::new(header(namespace, document), &limits).unwrap();
    for import in imports {
        builder.add_import(import).unwrap();
    }
    builder.finish().unwrap()
}

fn signal_module_with_document(namespace: &str, document: &str) -> SyntheticModule {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = SyntheticModuleBuilder::new(header(namespace, document), &limits).unwrap();
    builder
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "entry",
            length_meters: 10.0,
            speed_limit_meters_per_second: 10.0,
            successors: &[LaneEdgeReference::local("middle")],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "middle",
            length_meters: 8.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[LaneEdgeReference::local("exit")],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "exit",
            length_meters: 12.0,
            speed_limit_meters_per_second: 10.0,
            successors: &[],
        })
        .unwrap()
        .add_junction(JunctionInput {
            junction_key: "junction-main",
        })
        .unwrap()
        .add_movement(MovementInput {
            turn_direction: None,
            movement_key: "movement-through",
            junction: JunctionReference::local("junction-main"),
            directed_entry_approach_key: "approach-westbound",
            directed_exit_approach_key: "approach-eastbound",
        })
        .unwrap()
        .add_maneuver_path(ManeuverPathInput {
            maneuver_path_key: "path-main",
            movement: MovementReference::local("movement-through"),
            entry_edge: LaneEdgeReference::local("entry"),
            internal_edges: &[LaneEdgeReference::local("middle")],
            exit_edge: LaneEdgeReference::local("exit"),
        })
        .unwrap()
        .add_stop_line(StopLineInput {
            stop_line_key: "stop-entry",
            lane_edge: LaneEdgeReference::local("entry"),
        })
        .unwrap()
        .add_stop_line(StopLineInput {
            stop_line_key: "stop-middle",
            lane_edge: LaneEdgeReference::local("middle"),
        })
        .unwrap()
        .add_signal_group(SignalGroupInput {
            signal_group_key: "group-main",
        })
        .unwrap()
        .add_signal_group(SignalGroupInput {
            signal_group_key: "group-release",
        })
        .unwrap()
        .add_maneuver_gate(ManeuverGateInput {
            maneuver_gate_key: "gate-entry",
            maneuver_path: ManeuverPathReference::local("path-main"),
            transition_index: 0,
            stop_line: StopLineReference::local("stop-entry"),
            signal_control: SignalControlInput::Group(SignalGroupReference::local("group-main")),
        })
        .unwrap()
        .add_maneuver_gate(ManeuverGateInput {
            maneuver_gate_key: "gate-release",
            maneuver_path: ManeuverPathReference::local("path-main"),
            transition_index: 1,
            stop_line: StopLineReference::local("stop-middle"),
            signal_control: SignalControlInput::Group(SignalGroupReference::local("group-release")),
        })
        .unwrap()
        .add_signal_controller(SignalControllerInput {
            signal_controller_key: "controller-main",
            offset_ms: 0,
            signal_groups: &[
                SignalGroupReference::local("group-release"),
                SignalGroupReference::local("group-main"),
            ],
            phases: &[SignalPhaseInput {
                signal_phase_key: "phase-main",
                duration_ms: 30_000,
                states: &[
                    SignalGroupStateInput {
                        signal_group: SignalGroupReference::local("group-main"),
                        aspect: SignalAspect::Green,
                    },
                    SignalGroupStateInput {
                        signal_group: SignalGroupReference::local("group-release"),
                        aspect: SignalAspect::Red,
                    },
                ],
            }],
        })
        .unwrap()
        .add_waiting_zone(WaitingZoneInput {
            waiting_zone_key: "waiting-main",
            maneuver_path: ManeuverPathReference::local("path-main"),
            entry_gate: ManeuverGateReference::local("gate-entry"),
            release_gate: ManeuverGateReference::local("gate-release"),
            max_occupancy: 2,
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "cross-a",
            length_meters: 14.0,
            speed_limit_meters_per_second: 9.0,
            successors: &[LaneEdgeReference::local("cross-b")],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "cross-b",
            length_meters: 16.0,
            speed_limit_meters_per_second: 9.0,
            successors: &[],
        })
        .unwrap()
        .add_facility_band(FacilityBandInput {
            facility_band_key: "sidewalk-left",
            kind_id: "sidewalk",
        })
        .unwrap()
        .add_lane_group(LaneGroupInput {
            lane_group_key: "through",
            road_section: RoadSectionReference::local("carriageway"),
        })
        .unwrap()
        .add_road_section(RoadSectionInput {
            road_section_key: "carriageway",
            kind_id: "motorLane",
            lanes: &[AuthoringLaneInput {
                authoring_lane_key: "lane-main",
                edge_chain: &[
                    LaneEdgeReference::local("cross-a"),
                    LaneEdgeReference::local("cross-b"),
                ],
                lane_group: Some(LaneGroupReference::local("through")),
            }],
        })
        .unwrap()
        .add_road_corridor(RoadCorridorInput {
            road_corridor_key: "main-road",
            reference_section: RoadSectionReference::local("carriageway"),
            elements: &[
                CorridorElementReference::facility_band(FacilityBandReference::local(
                    "sidewalk-left",
                )),
                CorridorElementReference::road_section(RoadSectionReference::local("carriageway")),
            ],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "parking-entry",
            length_meters: 20.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "parking-exit",
            length_meters: 20.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[],
        })
        .unwrap()
        .add_parking_facility(ParkingFacilityInput {
            parking_facility_key: "parking-main",
            virtual_capacity: 0,
            virtual_entries: &[],
            virtual_exits: &[],
        })
        .unwrap()
        .add_parking_space(ParkingSpaceInput {
            parking_space_key: "space-main",
            parking_facility: Some(ParkingFacilityReference::local("parking-main")),
            entry: ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("parking-entry"),
                progress_meters: 4.0,
            },
            exit: ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("parking-exit"),
                progress_meters: 6.0,
            },
            geometry: ParkingSpaceGeometryInput {
                lateral_offset_meters: -3.0,
                heading_offset_radians: 0.25,
                length_meters: 5.5,
                width_meters: 2.6,
            },
        })
        .unwrap();
    builder.finish().unwrap()
}

fn expect_diagnostics<T>(result: Result<T, DiagnosticBundle>) -> DiagnosticBundle {
    match result {
        Ok(_) => panic!("expected structured diagnostics"),
        Err(bundle) => bundle,
    }
}

fn add_lane_edge_at<'a>(
    builder: &'a mut SyntheticModuleBuilder,
    input: LaneEdgeInput<'_>,
    line: u32,
) -> Result<&'a mut SyntheticModuleBuilder, DiagnosticBundle> {
    builder.add_lane_edge_at(input, SourceSpan::point(Arc::from("source.test"), line, 1))
}

#[test]
fn document_digest_and_length_are_bound_to_the_module() {
    let module = module("city/a", &["city/base"]);
    assert_eq!(
        module.descriptor().source_language(),
        SourceLanguage::SyntheticDsl
    );
    assert_eq!(module.descriptor().frontend_version(), 8);
    let document = module.source_documents().next().unwrap();
    assert_eq!(
        u64::from(document.source_record_byte_len()),
        module.admitted.resource_counts.source_bytes
    );
    assert_ne!(
        module.descriptor().source_document_set_digest(),
        document.source_document_digest()
    );
    assert_eq!(
        module.descriptor().imports().collect::<Vec<_>>(),
        ["city/base"]
    );
}

#[test]
fn synthetic_vehicle_geometry_suffix_matches_its_source_length_preflight() {
    let mut builder = SyntheticModuleBuilder::new(
        header("city/a", "source.test"),
        &CompileProfile::single_network_10k_stable_entities(),
    )
    .unwrap();
    builder
        .add_vehicle_profile(VehicleProfileInput {
            vehicle_profile_key: "sedan",
            participant_class: ParticipantClassReference::local("car"),
            iidm: IidmVehicleProfileInput {
                length_meters: 4.15,
                desired_speed_meters_per_second: 13.,
                min_gap_meters: 2.,
                time_headway_seconds: 1.2,
                max_acceleration_meters_per_second_squared: 2.,
                comfortable_deceleration_meters_per_second_squared: 3.,
                emergency_deceleration_meters_per_second_squared: 7.,
            },
            geometry: RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput {
                wheelbase_m: 2.60,
                track_width_m: 1.601,
                reference_height_m: 0.55,
                rear_overhang_m: 0.,
                width_m: 1.90,
                bottom_height_m: -0.3,
                top_height_m: 1.5,
                max_steering_angle_rad: 0.6,
                max_steering_rate_rad_s: 0.5,
            }),
        })
        .unwrap();
    let module = builder.finish().unwrap();
    let declaration = &module.admitted.declarations[0];
    let mut bytes = Vec::new();
    synthetic_record::put_declaration(&mut bytes, declaration);
    assert_eq!(
        synthetic_record::encoded_declaration_len(declaration),
        Some(bytes.len() as u64)
    );
    let mut suffix = vec![1];
    for word in [
        2600_i32,
        1601,
        550,
        0,
        1900,
        -300,
        1500,
        0x3f19_9999,
        0x3f00_0000,
    ] {
        suffix.extend_from_slice(&word.to_le_bytes());
    }
    assert_eq!(bytes[bytes.len() - 37..], suffix);
}

#[test]
fn empty_module_source_record_has_a_position_independent_known_vector() {
    let source_document_key = Arc::from("source.known-vector");
    let fixed_header = SourceModuleHeader {
        vehicle_design: crate::road_editing::NetworkVehicleDesign::PASSENGER,
        authoring_namespace_id: Arc::from("city/known-vector"),
        source_document_key: Arc::clone(&source_document_key),
        generator_build_id: Arc::from("git:0123456789abcdef"),
        parameters_and_inputs_digest: [0x11; 32],
        frontend_options_digest: [0x22; 32],
        random_seed: Some(42),
        provenance: Arc::from("repository:laneflow"),
        declaration_span: SourceSpan::point(source_document_key, 7, 11),
    };
    let module = SyntheticModuleBuilder::new(
        fixed_header,
        &CompileProfile::single_network_10k_stable_entities(),
    )
    .unwrap()
    .finish()
    .unwrap();

    let document = module.source_documents().next().unwrap();
    assert_eq!(document.source_record_byte_len(), 226);
    assert_eq!(
        *document.source_document_digest(),
        [
            0x6f, 0x09, 0xc7, 0x02, 0xf4, 0xe6, 0x96, 0x6a, 0x4e, 0xa9, 0x00, 0xbf, 0x59, 0x4f,
            0xc7, 0xc8, 0xab, 0xdf, 0x8e, 0x2a, 0xa0, 0x04, 0x71, 0xd1, 0x24, 0xb5, 0xba, 0xd1,
            0x06, 0x7f, 0x5d, 0xf1
        ]
    );
    assert_eq!(
        *module.descriptor().source_document_set_digest(),
        [
            0x01, 0x59, 0xc3, 0x39, 0xa5, 0x37, 0x2e, 0x69, 0xf2, 0x66, 0xa3, 0xba, 0xde, 0x0c,
            0x18, 0xcb, 0x74, 0x92, 0xe1, 0x0f, 0x10, 0xc4, 0xe2, 0xcc, 0x96, 0x41, 0x4a, 0x0f,
            0xd0, 0x4a, 0x49, 0xeb
        ]
    );
}

#[test]
fn lane_edge_accepts_terminal_and_self_loop_topology() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
    builder
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "terminal",
            length_meters: 10.0,
            speed_limit_meters_per_second: 13.0,
            successors: &[],
        })
        .unwrap();
    add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "loop",
            length_meters: 20.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[LaneEdgeReference::local("loop")],
        },
        20,
    )
    .unwrap();

    let module = builder.finish().unwrap();
    assert_eq!(module.admitted.resource_counts.declaration_count, 2);
    let TypedAstDeclaration::LaneEdge(terminal) = &module.admitted.declarations[0] else {
        panic!("expected LaneEdge declaration")
    };
    assert!(terminal.successors.is_empty());
    assert_eq!(terminal.header.span.source_document_key(), "source.test");
    let TypedAstDeclaration::LaneEdge(loop_edge) = &module.admitted.declarations[1] else {
        panic!("expected LaneEdge declaration")
    };
    assert_eq!(loop_edge.successors.len(), 1);
    assert_eq!(loop_edge.successors[0].declaration_key().as_ref(), "loop");
}

#[test]
fn million_profile_rejects_identity_key_above_53_before_admission() {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let at_bound = "a".repeat(53);
    let over_bound = "a".repeat(54);
    let mut builder = SyntheticModuleBuilder::new(
        header_with_limits("city/a", "source.test", &limits),
        &limits,
    )
    .unwrap();
    builder
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: &at_bound,
            length_meters: 10.0,
            speed_limit_meters_per_second: 13.0,
            successors: &[],
        })
        .unwrap();

    let failure = expect_diagnostics(builder.add_lane_edge(LaneEdgeInput {
        lane_edge_key: &over_bound,
        length_meters: 10.0,
        speed_limit_meters_per_second: 13.0,
        successors: &[],
    }));
    assert!(matches!(
        failure.diagnostics()[0].payload(),
        DiagnosticPayload::InvalidDeclarationKey {
            entity_kind: EntityKind::LaneEdge,
            violation: SourceTextViolation::TooLong {
                limit: 53,
                observed: 54,
            },
        }
    ));
    assert_eq!(
        builder
            .finish()
            .unwrap()
            .admitted
            .resource_counts
            .declaration_count,
        1
    );
}

#[test]
fn lane_edge_rejects_non_finite_and_non_positive_scalars_without_mutation() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    for (length, speed, expected_code) in [
        (f64::NAN, 1.0, DiagnosticCode::InvalidLaneEdgeLength),
        (f64::INFINITY, 1.0, DiagnosticCode::InvalidLaneEdgeLength),
        (0.0, 1.0, DiagnosticCode::InvalidLaneEdgeLength),
        (0.099_4, 1.0, DiagnosticCode::InvalidLaneEdgeLength),
        (
            1.0,
            f64::NEG_INFINITY,
            DiagnosticCode::InvalidLaneEdgeSpeedLimit,
        ),
        (1.0, 0.0, DiagnosticCode::InvalidLaneEdgeSpeedLimit),
    ] {
        let mut builder =
            SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
        let failure = expect_diagnostics(add_lane_edge_at(
            &mut builder,
            LaneEdgeInput {
                lane_edge_key: "edge-a",
                length_meters: length,
                speed_limit_meters_per_second: speed,
                successors: &[],
            },
            10,
        ));
        assert_eq!(failure.diagnostics()[0].code(), expected_code);
        let module = builder.finish().unwrap();
        assert_eq!(module.admitted.resource_counts.declaration_count, 0);
    }
}

#[test]
fn lane_edge_admits_length_that_quantizes_to_minimum_millimetres() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
    add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 0.099_6,
            speed_limit_meters_per_second: 1.0,
            successors: &[],
        },
        10,
    )
    .unwrap();
    let module = builder.finish().unwrap();
    assert_eq!(module.admitted.resource_counts.declaration_count, 1);
}

#[test]
fn lane_edge_requires_explicit_import_and_valid_reference_tokens() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
    let missing_import = expect_diagnostics(add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 1.0,
            speed_limit_meters_per_second: 1.0,
            successors: &[LaneEdgeReference::imported("city/base", "edge-b")],
        },
        10,
    ));
    assert_eq!(
        missing_import.diagnostics()[0].code(),
        DiagnosticCode::UnimportedReferenceModule
    );

    let invalid_namespace = expect_diagnostics(add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 1.0,
            speed_limit_meters_per_second: 1.0,
            successors: &[LaneEdgeReference::imported("city base", "edge-b")],
        },
        11,
    ));
    assert_eq!(
        invalid_namespace.diagnostics()[0].code(),
        DiagnosticCode::InvalidReferenceNamespace
    );

    let invalid_key = expect_diagnostics(add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 1.0,
            speed_limit_meters_per_second: 1.0,
            successors: &[LaneEdgeReference::local("edge b")],
        },
        12,
    ));
    assert_eq!(
        invalid_key.diagnostics()[0].code(),
        DiagnosticCode::InvalidReferenceKey
    );

    builder.add_import("city/base").unwrap();
    add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 1.0,
            speed_limit_meters_per_second: 1.0,
            successors: &[LaneEdgeReference::imported("city/base", "edge-b")],
        },
        13,
    )
    .unwrap();
}

#[test]
fn duplicate_lane_edge_and_successor_fail_without_mutating_prior_state() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
    let duplicate_successor = expect_diagnostics(add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 1.0,
            speed_limit_meters_per_second: 1.0,
            successors: &[
                LaneEdgeReference::local("edge-b"),
                LaneEdgeReference::imported("city/a", "edge-b"),
            ],
        },
        10,
    ));
    assert_eq!(
        duplicate_successor.diagnostics()[0].code(),
        DiagnosticCode::DuplicateLaneEdgeSuccessor
    );

    add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 1.0,
            speed_limit_meters_per_second: 1.0,
            successors: &[],
        },
        20,
    )
    .unwrap();
    let duplicate_declaration = expect_diagnostics(add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 2.0,
            speed_limit_meters_per_second: 2.0,
            successors: &[],
        },
        30,
    ));
    assert_eq!(
        duplicate_declaration.diagnostics()[0].code(),
        DiagnosticCode::DuplicateDeclaration
    );
    assert_eq!(
        duplicate_declaration.diagnostics()[0]
            .related_locations()
            .len(),
        1
    );

    let module = builder.finish().unwrap();
    assert_eq!(module.admitted.resource_counts.declaration_count, 1);
    let TypedAstDeclaration::LaneEdge(edge) = &module.admitted.declarations[0] else {
        panic!("expected LaneEdge declaration")
    };
    assert_eq!(
        edge.geometry_authority
            .direct_length()
            .unwrap()
            .millimetres(),
        1_000,
    );
}

#[test]
fn lane_edge_successor_order_is_not_source_identity() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let left_successors = [
        LaneEdgeReference::local("edge-c"),
        LaneEdgeReference::local("edge-b"),
    ];
    let right_successors = [
        LaneEdgeReference::local("edge-b"),
        LaneEdgeReference::local("edge-c"),
    ];
    let build = |successors: &[LaneEdgeReference<'_>]| {
        let mut builder =
            SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
        add_lane_edge_at(
            &mut builder,
            LaneEdgeInput {
                lane_edge_key: "edge-a",
                length_meters: 12.5,
                speed_limit_meters_per_second: 13.75,
                successors,
            },
            10,
        )
        .unwrap();
        builder.finish().unwrap()
    };

    let left = build(&left_successors);
    let right = build(&right_successors);
    assert_eq!(
        left.source_documents()
            .next()
            .unwrap()
            .source_document_digest(),
        right
            .source_documents()
            .next()
            .unwrap()
            .source_document_digest()
    );
}

#[test]
fn lane_edge_successor_set_and_sources_follow_target_typed_ordinal() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/successor-order", "source-primary"), &limits)
            .unwrap();
    builder
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "root",
            length_meters: 10.0,
            speed_limit_meters_per_second: 10.0,
            successors: &[
                LaneEdgeReference::local("z"),
                LaneEdgeReference::local("aa"),
            ],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "z",
            length_meters: 20.0,
            speed_limit_meters_per_second: 10.0,
            successors: &[],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "aa",
            length_meters: 30.0,
            speed_limit_meters_per_second: 10.0,
            successors: &[],
        })
        .unwrap();
    let mut module = TestOfficialModule::from_synthetic_with_documents(
        builder.finish().unwrap(),
        &[
            ("source-aa", b"aa".as_slice()),
            ("source-z", b"z".as_slice()),
        ],
    );
    // Synthetic admission has already normalized the reference spelling order to `aa, z`.
    // Distinct documents prove that the source rows follow the later typed-ordinal permutation.
    module.move_first_lane_edge_successor_spans_to(&["source-aa", "source-z"]);
    let mut unit =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    unit.add_test_official_module(module).unwrap();
    let output = Compiler::new().compile(unit.build().unwrap()).unwrap();
    let edge_key = |edge: crate::CanonicalLaneEdgeView<'_>| {
        edge.identity_fields()
            .find(|field| field.tag() == FieldTag::LaneEdgeKey)
            .map(|field| String::from_utf8(field.value_bytes().to_vec()).unwrap())
            .unwrap()
    };
    let root = output
        .lir()
        .lane_edges()
        .find(|edge| edge_key(*edge) == "root")
        .unwrap();

    assert_eq!(
        root.successors()
            .iter()
            .map(|ordinal| edge_key(output.lir().lane_edge(*ordinal).unwrap()))
            .collect::<Vec<_>>(),
        ["z", "aa"]
    );
    assert_eq!(
        output
            .source_map_input()
            .lane_edge_successor_sources()
            .filter(|source| source.owner_ordinal() == root.ordinal())
            .map(|source| (
                source.local_index(),
                source.primary_source().source_document_key().to_owned(),
            ))
            .collect::<Vec<_>>(),
        [(0, "source-z".to_owned()), (1, "source-aa".to_owned())]
    );
}

#[test]
fn lane_edge_source_record_has_a_known_vector() {
    let source_document_key = Arc::from("source.lane-edge-vector");
    let fixed_header = SourceModuleHeader {
        vehicle_design: crate::road_editing::NetworkVehicleDesign::PASSENGER,
        authoring_namespace_id: Arc::from("city/lane-edge-vector"),
        source_document_key: Arc::clone(&source_document_key),
        generator_build_id: Arc::from("git:0123456789abcdef"),
        parameters_and_inputs_digest: [0x11; 32],
        frontend_options_digest: [0x22; 32],
        random_seed: Some(42),
        provenance: Arc::from("repository:laneflow"),
        declaration_span: SourceSpan::point(Arc::clone(&source_document_key), 7, 11),
    };
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = SyntheticModuleBuilder::new(fixed_header, &limits).unwrap();
    builder
        .add_lane_edge_at(
            LaneEdgeInput {
                lane_edge_key: "edge-a",
                length_meters: 12.5,
                speed_limit_meters_per_second: 13.75,
                successors: &[
                    LaneEdgeReference::local("edge-c"),
                    LaneEdgeReference::local("edge-b"),
                ],
            },
            SourceSpan::point(source_document_key, 13, 17),
        )
        .unwrap();
    let module = builder.finish().unwrap();

    let document = module.source_documents().next().unwrap();
    assert_eq!(document.source_record_byte_len(), 393);
    assert_eq!(
        *document.source_document_digest(),
        [
            0x45, 0x2b, 0x44, 0xbe, 0x3e, 0xa4, 0x50, 0x29, 0xe7, 0xe6, 0xfb, 0x48, 0xdd, 0x36,
            0xb1, 0xcb, 0xa6, 0x0a, 0x7c, 0xe7, 0x27, 0x7c, 0x9c, 0x45, 0x78, 0x79, 0xf1, 0xc8,
            0x84, 0x90, 0xe5, 0xae
        ]
    );
}

#[test]
fn lane_edge_counters_follow_the_calibrated_record_formula() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
    builder.add_import("city/base").unwrap();
    add_lane_edge_at(
        &mut builder,
        LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 12.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[
                LaneEdgeReference::local("edge-b"),
                LaneEdgeReference::imported("city/base", "edge-c"),
            ],
        },
        10,
    )
    .unwrap();
    let module = builder.finish().unwrap();

    let counts = &module.admitted.resource_counts;
    assert_eq!(counts.declaration_count, 1);
    assert_eq!(counts.reference_count, 2);
    assert_eq!(counts.relation_occurrence_count, 2);
    assert_eq!(counts.identity_field_occurrence_count, 2);
    assert_eq!(counts.symbol_count, 1);
    assert_eq!(counts.typed_ast_record_count, 9);
    assert_eq!(counts.string_item_count, 7);
    assert_eq!(
        u64::from(
            module
                .source_documents()
                .next()
                .unwrap()
                .source_record_byte_len()
        ),
        counts.source_bytes
    );
}

#[test]
fn facility_kind_validation_matches_the_accepted_seed_and_extension_prefixes() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder =
        SyntheticModuleBuilder::new(header("city/a", "source.test"), &limits).unwrap();
    for (key, kind_id) in [
        ("band-sidewalk", "sidewalk"),
        ("band-median", "median"),
        ("band-planting", "plantingStrip"),
        ("band-facility", "facilityStrip"),
        ("band-shoulder", "shoulder"),
        ("band-custom", "x-platform"),
    ] {
        builder
            .add_facility_band(FacilityBandInput {
                facility_band_key: key,
                kind_id,
            })
            .unwrap();
    }

    for invalid in ["x-", "x-lane-"] {
        let diagnostics = expect_diagnostics(builder.add_facility_band(FacilityBandInput {
            facility_band_key: "invalid-band",
            kind_id: invalid,
        }));
        assert_eq!(
            diagnostics.diagnostics()[0].code(),
            DiagnosticCode::InvalidFacilityKind
        );
    }

    let module = builder.finish().unwrap();
    assert_eq!(module.admitted.resource_counts.declaration_count, 6);
}

#[test]
fn duplicate_and_self_imports_fail_with_source_context() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = SyntheticModuleBuilder::new(header("city/a", "source.a"), &limits).unwrap();
    builder.add_import("city/base").unwrap();
    let duplicate = expect_diagnostics(builder.add_import("city/base"));
    assert_eq!(
        duplicate.diagnostics()[0].code(),
        DiagnosticCode::DuplicateImport
    );
    assert!(duplicate.diagnostics()[0].primary_span().is_some());
    assert_eq!(duplicate.diagnostics()[0].related_locations().len(), 1);

    let self_import = expect_diagnostics(builder.add_import("city/a"));
    assert_eq!(
        self_import.diagnostics()[0].code(),
        DiagnosticCode::ImportCycle
    );
}

#[test]
fn import_limit_failure_does_not_mutate_the_module() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = SyntheticModuleBuilder::new(header("city/a", "source.a"), &limits).unwrap();
    let import_limit = limits
        .source_limits()
        .get(crate::SourceProcessingDimension::ImportEdgeCount);
    for index in 0..import_limit {
        builder
            .add_import(&format!("city/import/{index:04}"))
            .unwrap();
    }

    let failure = expect_diagnostics(builder.add_import("city/import/overflow"));
    assert!(matches!(
        failure.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::ImportEdgeCount,
            limit,
            observed,
        } if *limit == import_limit && *observed == import_limit + 1
    ));
    let module = builder.finish().unwrap();
    assert_eq!(
        u64::try_from(module.descriptor().imports().len()).unwrap(),
        import_limit
    );
}

#[test]
fn source_record_encoder_fails_before_over_limit_allocation() {
    let header = header("city/a", "source.a");
    let expected_len = encoded_source_record_len(&header, &[], &[]).unwrap();
    let failure = expect_diagnostics(encode_source_record(&header, &[], &[], expected_len - 1));
    assert!(matches!(
        failure.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::SourceBytesPerModule,
            limit,
            observed,
        } if *limit == expected_len - 1 && *observed == expected_len
    ));
}

#[test]
fn compilation_unit_rejects_unknown_imports_and_duplicate_namespaces() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = CompilationUnitBuilder::new(limits.clone());
    builder
        .add_synthetic_module(module("city/a", &["city/missing"]))
        .unwrap();
    let unknown = expect_diagnostics(builder.build());
    assert!(matches!(
        unknown.diagnostics()[0].payload(),
        DiagnosticPayload::UnknownImport { namespace } if namespace.as_ref() == "city/missing"
    ));

    let mut builder = CompilationUnitBuilder::new(limits);
    builder.add_synthetic_module(module("city/a", &[])).unwrap();
    let duplicate = expect_diagnostics(builder.add_synthetic_module(module("city/a", &[])));
    assert_eq!(
        duplicate.diagnostics()[0].code(),
        DiagnosticCode::DuplicateModuleNamespace
    );
    assert_eq!(duplicate.diagnostics()[0].related_locations().len(), 1);
}

#[test]
fn compilation_unit_rejects_duplicate_source_document_keys_atomically() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    builder
        .add_synthetic_module(module_with_document("city/a", "shared.document", &[]))
        .unwrap();
    let duplicate = expect_diagnostics(builder.add_synthetic_module(module_with_document(
        "city/b",
        "shared.document",
        &[],
    )));
    assert!(matches!(
        duplicate.diagnostics()[0].payload(),
        DiagnosticPayload::DuplicateSourceDocumentKey {
            source_document_key
        } if source_document_key.as_ref() == "shared.document"
    ));
    assert_eq!(duplicate.diagnostics()[0].related_locations().len(), 1);

    // 重复文档失败发生在任何累计计数变更之前；修正文档键后，同一 namespace 可直接
    // 重试。这里同时防止未来把文档唯一性检查移到非原子的 build 阶段。
    builder
        .add_synthetic_module(module_with_document("city/b", "city-b.document", &[]))
        .unwrap();
    let unit = builder.build().unwrap();
    assert_eq!(unit.module_descriptors().len(), 2);
}

#[test]
fn compilation_unit_uses_dependency_first_canonical_order() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    builder
        .add_synthetic_module(module("city/z", &["city/a"]))
        .unwrap();
    builder.add_synthetic_module(module("city/b", &[])).unwrap();
    builder.add_synthetic_module(module("city/a", &[])).unwrap();
    let unit = builder.build().unwrap();
    assert_eq!(
        unit.module_descriptors()
            .map(SourceModuleDescriptor::authoring_namespace_id)
            .collect::<Vec<_>>(),
        ["city/a", "city/b", "city/z"]
    );
}

#[test]
fn compilation_unit_reports_canonical_cycle() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    builder
        .add_synthetic_module(module("city/c", &["city/a"]))
        .unwrap();
    builder
        .add_synthetic_module(module("city/a", &["city/b"]))
        .unwrap();
    builder
        .add_synthetic_module(module("city/b", &["city/c"]))
        .unwrap();
    let bundle = expect_diagnostics(builder.build());
    assert!(matches!(
        bundle.diagnostics()[0].payload(),
        DiagnosticPayload::ImportCycle { namespaces }
            if namespaces.iter().map(AsRef::as_ref).collect::<Vec<&str>>()
                == ["city/a", "city/b", "city/c"]
    ));
}

#[test]
fn compilation_unit_reports_every_disjoint_cycle_in_canonical_order() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    for module in [
        module("city/d", &["city/c"]),
        module("city/a", &["city/b"]),
        module("city/c", &["city/d"]),
        module("city/b", &["city/a"]),
    ] {
        builder.add_synthetic_module(module).unwrap();
    }

    let bundle = expect_diagnostics(builder.build());
    assert_eq!(bundle.diagnostics().len(), 2);
    let cycles: Vec<_> = bundle
        .diagnostics()
        .iter()
        .map(|diagnostic| match diagnostic.payload() {
            DiagnosticPayload::ImportCycle { namespaces } => {
                namespaces.iter().map(AsRef::as_ref).collect::<Vec<&str>>()
            }
            other => panic!("expected import cycle, got {other:?}"),
        })
        .collect();
    assert_eq!(cycles, [["city/a", "city/b"], ["city/c", "city/d"]]);
    assert!(
        bundle
            .diagnostics()
            .iter()
            .all(|diagnostic| diagnostic.primary_span().is_some())
    );
}

#[test]
fn common_admission_rejects_duplicate_keys_inside_one_official_module_atomically() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    let duplicate = TestOfficialModule::from_synthetic_with_documents(
        module_with_document("city/a", "source/shared", &[]),
        &[("source/shared", b"duplicate")],
    );
    let diagnostics = expect_diagnostics(builder.add_test_official_module(duplicate));
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::DuplicateSourceDocumentKey { source_document_key }
            if source_document_key.as_ref() == "source/shared"
    ));

    builder
        .add_synthetic_module(module_with_document("city/a", "source/shared", &[]))
        .unwrap();
    assert_eq!(builder.build().unwrap().source_document_count(), 1);
}

#[test]
fn common_admission_enforces_canonical_document_order_before_index_commit() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        TestOfficialModule::from_synthetic_with_unsorted_documents(
            module_with_document("city/a", "source/a", &[]),
            &[("source/a", b"duplicate"), ("source/b", b"b")],
        )
    }));
    let panic = match unwind {
        Ok(_) => panic!("unsorted official documents must violate admission invariant"),
        Err(panic) => panic,
    };
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_default();
    assert!(message.contains("canonically sort source documents"));

    builder
        .add_synthetic_module(module_with_document("city/a", "source/a", &[]))
        .unwrap();
    assert_eq!(builder.build().unwrap().source_document_count(), 1);
}

#[test]
fn common_admission_enforces_every_owned_cumulative_resource_dimension_atomically() {
    let dimensions = [
        CompileLimitDimension::ModuleCount,
        CompileLimitDimension::SourceDocumentCount,
        CompileLimitDimension::ImportEdgeCount,
        CompileLimitDimension::SourceBytesTotal,
        CompileLimitDimension::DeclarationCount,
        CompileLimitDimension::StableEntityCount,
        CompileLimitDimension::TypedAstRecordCount,
        CompileLimitDimension::ReferenceCount,
        CompileLimitDimension::RelationOccurrenceCount,
        CompileLimitDimension::IdentityFieldOccurrenceCount,
        CompileLimitDimension::SymbolCount,
        CompileLimitDimension::StringItemCount,
        CompileLimitDimension::TotalStringBytes,
        CompileLimitDimension::ManeuverGateCount,
        CompileLimitDimension::WaitingZoneCount,
        CompileLimitDimension::GeometryPointCount,
        CompileLimitDimension::CompilerControlledLiveBytes,
    ];

    for dimension in dimensions {
        let limits = CompileProfile::single_network_10k_stable_entities()
            .with_test_admission_limit(dimension, 0);
        let mut builder = CompilationUnitBuilder::new(limits);
        let diagnostics = match dimension {
            CompileLimitDimension::ImportEdgeCount => {
                let frontend_limits = CompileProfile::single_network_10k_stable_entities();
                let mut module_builder =
                    SyntheticModuleBuilder::new(header("city/a", "source/a"), &frontend_limits)
                        .unwrap();
                module_builder.add_import("city/target").unwrap();
                expect_diagnostics(builder.add_synthetic_module(module_builder.finish().unwrap()))
            }
            CompileLimitDimension::DeclarationCount
            | CompileLimitDimension::StableEntityCount
            | CompileLimitDimension::TypedAstRecordCount
            | CompileLimitDimension::ReferenceCount
            | CompileLimitDimension::RelationOccurrenceCount
            | CompileLimitDimension::IdentityFieldOccurrenceCount
            | CompileLimitDimension::SymbolCount
            | CompileLimitDimension::StringItemCount
            | CompileLimitDimension::TotalStringBytes
            | CompileLimitDimension::ManeuverGateCount
            | CompileLimitDimension::WaitingZoneCount
            | CompileLimitDimension::GeometryPointCount => {
                let mut module = TestOfficialModule::from_synthetic_with_documents(
                    module_with_document("city/a", "source/a", &[]),
                    &[],
                );
                module.force_resource_count(dimension, 1);
                expect_diagnostics(builder.add_test_official_module(module))
            }
            _ => expect_diagnostics(builder.add_synthetic_module(module_with_document(
                "city/a",
                "source/a",
                &[],
            ))),
        };
        assert!(matches!(
            diagnostics.diagnostics()[0].payload(),
            DiagnosticPayload::CompileLimitExceeded {
                dimension: actual_dimension,
                limit: 0,
                observed,
            } if *actual_dimension == dimension && *observed > 0
        ));
        assert!(
            builder.modules.is_empty(),
            "failed dimension: {dimension:?}"
        );
        assert!(builder.module_index.is_empty());
        assert!(builder.source_document_index_is_empty());
        assert_eq!(builder.totals, Default::default());
    }
}

#[test]
fn admission_sizing_accounts_for_builder_indexes_wrappers_and_result_modules() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = CompilationUnitBuilder::new(limits.clone());
    builder
        .add_synthetic_module(module_with_document("city/a", "source/a", &[]))
        .unwrap();

    // builder 的存续由准入账本记录：模块载荷、按倍增预留的模块表与两份索引。
    let slots = usize::try_from(builder.totals.module_slot_capacity).unwrap();
    let document_slots = usize::try_from(builder.totals.source_document_slot_capacity).unwrap();
    assert_eq!(slots, 4);
    assert_eq!(document_slots, 4);
    let document_index = Plan::ZERO
        .hash_table::<Arc<str>, SourceDocumentBindingForTest>(document_slots)
        .bytes()
        .unwrap();
    let builder_live = Plan::of(builder.totals.module_payload_live_bytes)
        .array::<AdmittedOfficialModule>(slots)
        .hash_table::<Arc<str>, usize>(slots)
        .bytes()
        .unwrap()
        .saturating_add(document_index);
    assert_eq!(
        builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes),
        builder_live
    );
    assert_eq!(builder.modules.capacity(), 4);
    assert!(builder.build_peak_live_bytes() > builder_live);

    let payload = builder.totals.module_payload_live_bytes;
    let unit = builder.build().unwrap();
    assert_eq!(
        unit.controlled_live_bytes,
        payload
            .saturating_add(document_index)
            .saturating_add(size_bytes::<TypedAstModule>(1))
    );
}

#[test]
fn module_vector_growth_is_explicitly_budgeted_before_commit() {
    let fixture = || {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let mut builder = CompilationUnitBuilder::new(limits);
        for index in 0..4 {
            builder
                .add_synthetic_module(module_with_document(
                    &format!("city/{index}"),
                    &format!("source/{index}"),
                    &[],
                ))
                .unwrap();
        }
        (builder, module_with_document("city/4", "source/4", &[]))
    };

    let (mut builder, fifth) = fixture();
    assert_eq!(builder.modules.capacity(), 4);
    assert_eq!(builder.totals.module_slot_capacity, 4);
    let live_before_growth =
        builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes);
    let candidate_retained = fifth.admitted.resource_counts.controlled_live_bytes;
    let candidate_peak = fifth.admitted.resource_counts.admission_peak_live_bytes;
    assert_eq!(candidate_peak, candidate_retained);
    let next_totals = builder
        .totals
        .candidate_after(1, 0, &fifth.admitted.resource_counts);
    assert_eq!(next_totals.module_slot_capacity, 8);
    // 扩容后的模块表与两份索引在本次准入调用内与候选载荷一起授予，旧存储在提交后释放。
    let growth = admission_plan(
        builder.totals,
        next_totals,
        candidate_retained,
        candidate_peak,
    );
    let expected_peak = live_before_growth.saturating_add(growth.bytes().unwrap());
    assert_eq!(
        growth,
        Plan::of(candidate_retained)
            .array::<AdmittedOfficialModule>(8)
            .hash_table::<Arc<str>, usize>(8)
            .hash_table::<Arc<str>, SourceDocumentBindingForTest>(8)
    );
    assert!(expected_peak > live_before_growth.saturating_add(candidate_peak));
    assert!(expected_peak > builder.totals.admission_peak_live_bytes);
    builder.set_test_limits(
        CompileProfile::single_network_10k_stable_entities().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            u32::try_from(expected_peak).unwrap(),
        ),
    );
    builder.add_synthetic_module(fifth).unwrap();

    assert_eq!(builder.modules.capacity(), 8);
    assert_eq!(builder.totals.module_slot_capacity, 8);
    assert_eq!(
        builder.totals.admission_peak_live_bytes, expected_peak,
        "frontend scratch and later module-vector growth are distinct lifetimes"
    );
    // 旧模块表与索引在提交后释放：存续只剩扩容后的存储与全部载荷。
    assert!(
        builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes)
            < expected_peak
    );

    let (mut rejected, fifth) = fixture();
    let old_totals = rejected.totals;
    rejected.set_test_limits(
        CompileProfile::single_network_10k_stable_entities().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            u32::try_from(expected_peak - 1).unwrap(),
        ),
    );
    let diagnostics = match rejected.add_synthetic_module(fifth) {
        Ok(_) => panic!("module-vector growth must fail at one byte below its exact peak"),
        Err(diagnostics) => diagnostics,
    };
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::CompilerControlledLiveBytes,
            limit,
            observed,
        } if *limit == expected_peak - 1 && *observed == expected_peak
    ));
    assert_eq!(rejected.modules.len(), 4);
    assert_eq!(rejected.modules.capacity(), 4);
    assert_eq!(rejected.totals, old_totals);
    rejected.set_test_limits(CompileProfile::single_network_10k_stable_entities());
    rejected
        .add_synthetic_module(module_with_document("city/4", "source/4", &[]))
        .unwrap();
    assert_eq!(rejected.modules.len(), 5);
    assert_eq!(rejected.modules.capacity(), 8);
}

#[test]
fn geometry_source_range_audit_count_commits_and_rolls_back_with_the_module() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    let mut first = module_with_document("city/a", "source/a", &[]);
    first.admitted.resource_counts.geometry_source_range_count = 3;
    builder.add_synthetic_module(first).unwrap();
    assert_eq!(builder.totals.geometry_source_range_count, 3);

    let mut second = module_with_document("city/b", "source/b", &[]);
    second.admitted.resource_counts.geometry_source_range_count = 5;
    builder.add_synthetic_module(second).unwrap();
    assert_eq!(builder.totals.geometry_source_range_count, 8);

    let old_totals = builder.totals;
    let mut duplicate = module_with_document("city/a", "source/c", &[]);
    duplicate
        .admitted
        .resource_counts
        .geometry_source_range_count = 7;
    assert!(builder.add_synthetic_module(duplicate).is_err());
    assert_eq!(builder.totals, old_totals);
}

#[test]
fn build_checks_admission_scratch_and_peak_boundaries_before_freezing() {
    fn build_peak_for_one_module() -> u64 {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_synthetic_module(module_with_document("city/a", "source/a", &[]))
            .unwrap();
        builder.build_peak_live_bytes()
    }

    fn build_with_limit(
        dimension: CompileLimitDimension,
        limit: u32,
    ) -> Result<CompilationUnit, DiagnosticBundle> {
        let limits = CompileProfile::single_network_10k_stable_entities()
            .with_test_admission_limit(dimension, limit);
        let mut builder = CompilationUnitBuilder::new(limits);
        builder
            .add_synthetic_module(module_with_document("city/a", "source/a", &[]))
            .unwrap();
        builder.build()
    }

    let dimension = CompileLimitDimension::CompilerControlledLiveBytes;
    let observed = build_peak_for_one_module();
    let boundary = u32::try_from(observed).unwrap();
    let diagnostics = expect_diagnostics(build_with_limit(dimension, boundary - 1));
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: actual_dimension,
            limit,
            observed: actual_observed,
        } if *actual_dimension == dimension
            && *limit == u64::from(boundary - 1)
            && *actual_observed == observed
    ));

    let unit = build_with_limit(dimension, boundary).unwrap();
    assert_eq!(unit.module_count(), 1);
}

#[test]
fn default_profile_can_freeze_its_maximum_module_count() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = CompilationUnitBuilder::new(limits.clone());
    for index in 0..limits
        .source_limits()
        .get(crate::SourceProcessingDimension::ModuleCount)
    {
        let namespace = format!("city/{index:03}");
        let document = format!("source/{index:03}");
        builder
            .add_synthetic_module(module_with_document(&namespace, &document, &[]))
            .unwrap();
    }
    assert!(
        builder.build_peak_live_bytes()
            <= limits
                .operation_budget()
                .get(crate::OperationResourceDimension::CompilerControlledLiveBytes)
    );

    let unit = builder.build().unwrap();
    assert_eq!(
        u64::try_from(unit.module_count()).unwrap(),
        limits
            .source_limits()
            .get(crate::SourceProcessingDimension::ModuleCount)
    );
}

#[test]
fn build_limit_diagnostic_uses_canonical_module_context() {
    fn add_modules(builder: &mut CompilationUnitBuilder, namespaces: [&str; 2]) {
        for namespace in namespaces {
            let document = format!("source/{namespace}");
            builder
                .add_synthetic_module(module_with_document(namespace, &document, &[]))
                .unwrap();
        }
    }

    let default_limits = CompileProfile::single_network_10k_stable_entities();
    let mut sizing_builder = CompilationUnitBuilder::new(default_limits.clone());
    add_modules(&mut sizing_builder, ["city/z", "city/a"]);
    let failing_limit = u32::try_from(sizing_builder.build_peak_live_bytes()).unwrap() - 1;

    for namespaces in [["city/z", "city/a"], ["city/a", "city/z"]] {
        let limits = CompileProfile::single_network_10k_stable_entities()
            .with_test_admission_limit(
                CompileLimitDimension::CompilerControlledLiveBytes,
                failing_limit,
            );
        let mut builder = CompilationUnitBuilder::new(limits);
        add_modules(&mut builder, namespaces);
        let diagnostics = expect_diagnostics(builder.build());
        assert_eq!(diagnostics.diagnostics()[0].stable_key(), Some("city/a"));
    }
}

#[test]
fn source_document_count_accepts_boundary_and_rejects_boundary_plus_one_atomically() {
    fn document_inputs(count: usize) -> (Vec<String>, Vec<Vec<u8>>) {
        let keys = (0..count)
            .map(|index| format!("extra/{index:04}"))
            .collect::<Vec<_>>();
        let records = (0..count)
            .map(|index| vec![u8::try_from(index % 251).unwrap()])
            .collect::<Vec<_>>();
        (keys, records)
    }

    let (boundary_keys, boundary_records) = document_inputs(17);
    let boundary_inputs = boundary_keys
        .iter()
        .zip(&boundary_records)
        .map(|(key, record)| (key.as_str(), record.as_slice()))
        .collect::<Vec<_>>();
    let mut boundary_builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    boundary_builder
        .add_test_official_module(TestOfficialModule::from_synthetic_with_documents(
            module_with_document("city/boundary", "primary", &[]),
            &boundary_inputs,
        ))
        .unwrap();
    let boundary_unit = boundary_builder.build().unwrap();
    assert_eq!(boundary_unit.source_document_count(), 18);
    let mut compiler = crate::Compiler::new();
    let boundary_output = compiler.compile(boundary_unit).unwrap();
    assert_eq!(
        boundary_output.source_map_input().source_documents().len(),
        18
    );

    let (over_keys, over_records) = document_inputs(18);
    let over_inputs = over_keys
        .iter()
        .zip(&over_records)
        .map(|(key, record)| (key.as_str(), record.as_slice()))
        .collect::<Vec<_>>();
    let mut over_builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    let diagnostics = expect_diagnostics(over_builder.add_test_official_module(
        TestOfficialModule::from_synthetic_with_documents(
            module_with_document("city/over", "primary", &[]),
            &over_inputs,
        ),
    ));
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::SourceDocumentCount,
            limit: 18,
            observed: 19,
        }
    ));
    over_builder
        .add_synthetic_module(module_with_document("city/over", "primary", &[]))
        .unwrap();
    assert_eq!(over_builder.build().unwrap().source_document_count(), 1);
}

#[test]
fn document_set_digest_and_frozen_document_order_ignore_input_order() {
    let left = TestOfficialModule::from_synthetic_with_documents(
        module_with_document("city/a", "source/m", &[]),
        &[("source/z", b"z"), ("source/a", b"a")],
    );
    let right = TestOfficialModule::from_synthetic_with_documents(
        module_with_document("city/a", "source/m", &[]),
        &[("source/a", b"a"), ("source/z", b"z")],
    );
    assert_eq!(
        left.admitted.descriptor.source_document_set_digest(),
        right.admitted.descriptor.source_document_set_digest()
    );
    assert_eq!(
        left.admitted
            .source_documents
            .iter()
            .map(SourceDocumentDescriptor::source_document_key)
            .collect::<Vec<_>>(),
        ["source/a", "source/m", "source/z"]
    );
}

#[test]
fn source_document_index_and_flat_descriptors_are_in_peak_live_accounting() {
    fn compile_with_extra_documents(documents: &[(&str, &[u8])]) -> u64 {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let module = TestOfficialModule::from_synthetic_with_documents(
            module_with_document("city/a", "source/primary", &[]),
            documents,
        );
        let mut builder = CompilationUnitBuilder::new(limits);
        builder.add_test_official_module(module).unwrap();
        crate::Compiler::new()
            .compile(builder.build().unwrap())
            .unwrap()
            .source_map_input()
            .peak_controlled_live_bytes()
    }

    let one_document_peak = compile_with_extra_documents(&[]);
    let extra_documents = [
        ("source/secondary", b"secondary".as_slice()),
        ("source/tertiary", b"tertiary".as_slice()),
    ];
    let three_document_peak = compile_with_extra_documents(&extra_documents);
    let extra_key_bytes = extra_documents.iter().fold(0_u64, |total, (key, _)| {
        total.saturating_add(u64::try_from(key.len()).unwrap_or(u64::MAX))
    });
    let descriptor_bytes = size_bytes::<SourceDocumentDescriptor>(2);
    // 来源文档索引按倍增预留：一份与三份文档都占四个槽位，索引本身不增长。
    let expected_growth = extra_key_bytes
        .saturating_add(descriptor_bytes)
        .saturating_add(descriptor_bytes);
    assert_eq!(
        three_document_peak.saturating_sub(one_document_peak),
        expected_growth
    );
}

#[test]
fn three_document_module_retains_distinct_entity_relation_and_cold_origins() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut synthetic =
        SyntheticModuleBuilder::new(header("city/a", "source/primary"), &limits).unwrap();
    synthetic
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 12.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[LaneEdgeReference::local("edge-b")],
        })
        .unwrap()
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge-b",
            length_meters: 8.0,
            speed_limit_meters_per_second: 6.0,
            successors: &[],
        })
        .unwrap();
    SOURCE_DOCUMENT_DIGEST_CALL_COUNT.with(|count| count.set(0));
    let mut test_module = {
        let secondary_record = b"secondary record".to_vec();
        let tertiary_record = b"tertiary record".to_vec();
        let secondary_origin = String::from("memory://secondary");
        let tertiary_origin = String::from("memory://tertiary");
        TestOfficialModule::from_synthetic_with_document_records(
            synthetic.finish().unwrap(),
            &[
                TestSourceDocument {
                    source_document_key: "source/secondary",
                    source_record: &secondary_record,
                    display_source: Some(&secondary_origin),
                },
                TestSourceDocument {
                    source_document_key: "source/tertiary",
                    source_record: &tertiary_record,
                    display_source: Some(&tertiary_origin),
                },
            ],
        )
    };
    SOURCE_DOCUMENT_DIGEST_CALL_COUNT.with(|count| assert_eq!(count.get(), 3));
    test_module.move_module_declaration_span_to("source/secondary");
    test_module.move_first_lane_edge_span_to("source/secondary");
    test_module.move_first_lane_edge_successor_span_to("source/tertiary");

    let mut unit_builder = CompilationUnitBuilder::new(limits);
    unit_builder.add_test_official_module(test_module).unwrap();
    let mut compiler = crate::Compiler::new();
    let output = compiler.compile(unit_builder.build().unwrap()).unwrap();
    assert_eq!(
        output
            .source_map_input()
            .source_module_sources()
            .map(|source| (
                source.descriptor().authoring_namespace_id(),
                source.primary_source().source_document_key(),
                source.primary_source().text_range().unwrap().0.line(),
                source.primary_source().text_range().unwrap().0.column(),
            ))
            .collect::<Vec<_>>(),
        [("city/a", "source/secondary", 37, 5)]
    );
    assert_eq!(
        output
            .source_map_input()
            .source_documents()
            .map(|document| document.source_document_key())
            .collect::<Vec<_>>(),
        ["source/primary", "source/secondary", "source/tertiary"]
    );
    assert_eq!(
        output
            .source_map_input()
            .lane_edge_sources()
            .filter(|source| {
                source.primary_source().source_document_key() == "source/secondary"
            })
            .count(),
        1
    );
    assert_eq!(
        output
            .source_map_input()
            .lane_edge_successor_sources()
            .next()
            .unwrap()
            .primary_source()
            .source_document_key(),
        "source/tertiary"
    );
    assert_eq!(
        output
            .source_map_input()
            .source_documents()
            .map(|document| (
                document.source_document_key(),
                document.origin().display_source()
            ))
            .collect::<Vec<_>>(),
        [
            ("source/primary", None),
            ("source/secondary", Some("memory://secondary")),
            ("source/tertiary", Some("memory://tertiary")),
        ]
    );
}

#[test]
fn signal_relations_keep_their_own_multi_document_locations() {
    use crate::identity::{IdentityFieldInput, encode_canonical_identity};
    use laneflow_static_contract::{EntityKind, FieldTag};

    let limits = CompileProfile::single_network_10k_stable_entities();
    let max_identity_field_bytes = limits
        .source_limits()
        .get(crate::SourceProcessingDimension::SingleStringBytes);
    let mut module = TestOfficialModule::from_synthetic_with_documents(
        signal_module_with_document("city/signal", "source/primary"),
        &[
            ("source/controller-groups", b"controller groups"),
            ("source/phase-states", b"phase states"),
            ("source/gate-signals", b"gate signals"),
        ],
    );
    module.move_signal_relation_spans_to(
        "source/controller-groups",
        "source/phase-states",
        "source/gate-signals",
    );

    let mut builder = CompilationUnitBuilder::new(limits);
    builder.add_test_official_module(module).unwrap();
    let output = crate::Compiler::new()
        .compile(builder.build().unwrap())
        .unwrap();

    let sources = output
        .source_map_input()
        .signal_relation_sources()
        .map(|source| {
            let primary = source.primary_source();
            (
                source.role(),
                source.local_index(),
                primary.source_document_key().to_owned(),
                primary.text_range().unwrap().0.line(),
                primary.text_range().unwrap().0.column(),
            )
        })
        .collect::<Vec<_>>();
    let controller_groups = sources
        .iter()
        .filter(|source| source.0 == SourceRelationRole::SignalControllerGroup)
        .collect::<Vec<_>>();
    let phase_states = sources
        .iter()
        .filter(|source| source.0 == SourceRelationRole::SignalPhaseState)
        .collect::<Vec<_>>();
    let lir = output.lir();
    let controller = lir.signal_controllers().next().unwrap();
    let group_key = |ordinal| {
        let group = lir.signal_group(ordinal).unwrap();
        let field = group
            .identity_fields()
            .find(|field| field.tag() == FieldTag::SignalGroupKey)
            .unwrap();
        std::str::from_utf8(field.value_bytes()).unwrap().to_owned()
    };
    let controller_group_keys = controller
        .signal_groups()
        .iter()
        .copied()
        .map(group_key)
        .collect::<Vec<_>>();
    let phase_group_keys = lir
        .signal_phases()
        .next()
        .unwrap()
        .states()
        .map(|state| group_key(state.signal_group()))
        .collect::<Vec<_>>();

    // 此 fixture 必须真正覆盖两种顺序不一致的反例：HIR 用 StableId 消除来源顺序，LIR
    // 则按完整 Identity v1 原像排序。
    let stable_id = |key: &str| {
        encode_canonical_identity(
            EntityKind::SignalGroup,
            &[
                IdentityFieldInput::new(FieldTag::AuthoringNamespaceId, b"city/signal"),
                IdentityFieldInput::new(FieldTag::SignalGroupKey, key.as_bytes()),
            ],
            max_identity_field_bytes,
        )
        .unwrap()
        .stable_id()
    };
    let mut hir_stage_group_keys = ["group-main", "group-release"];
    hir_stage_group_keys.sort_unstable_by_key(|key| stable_id(key));
    assert_ne!(
        hir_stage_group_keys,
        [
            controller_group_keys[0].as_str(),
            controller_group_keys[1].as_str()
        ],
        "fixture must keep HIR StableId order distinct from LIR identity order"
    );

    assert_eq!(controller_groups.len(), 2);
    assert_eq!(phase_states.len(), 2);
    assert_eq!(controller_group_keys, ["group-main", "group-release"]);
    assert_eq!(phase_group_keys, controller_group_keys);
    for ((controller_group, phase_state), group_key) in controller_groups
        .iter()
        .zip(&phase_states)
        .zip(&controller_group_keys)
    {
        assert_eq!(controller_group.1, phase_state.1);
        assert_eq!(controller_group.2, "source/controller-groups");
        assert_eq!(phase_state.2, "source/phase-states");
        let relation_offset = u32::from(group_key == "group-release");
        assert_eq!(controller_group.3, 51 + relation_offset);
        assert_eq!(phase_state.3, 61 + relation_offset);
        assert_eq!(controller_group.4, 3);
        assert_eq!(phase_state.4, 5);
    }

    let mut gate_signal_lines = sources
        .iter()
        .filter(|source| source.0 == SourceRelationRole::ManeuverGateSignalGroup)
        .map(|source| {
            assert_eq!(source.1, 0);
            assert_eq!(source.2, "source/gate-signals");
            assert_eq!(source.4, 7);
            source.3
        })
        .collect::<Vec<_>>();
    gate_signal_lines.sort_unstable();
    assert_eq!(gate_signal_lines, [71, 72]);
}

#[test]
fn every_authored_owner_relation_keeps_its_multi_document_location() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut module = TestOfficialModule::from_synthetic_with_documents(
        signal_module_with_document("city/authored-relations", "source/primary"),
        &[("source/authored-relations", b"authored relations")],
    );
    module.move_authored_relation_spans_to("source/authored-relations");

    let mut builder = CompilationUnitBuilder::new(limits);
    builder.add_test_official_module(module).unwrap();
    let output = crate::Compiler::new()
        .compile(builder.build().unwrap())
        .unwrap();
    let source_map = output.source_map_input();
    let mut documents = std::collections::BTreeMap::<SourceRelationRole, Vec<String>>::new();
    for source in source_map.cross_section_relation_sources() {
        documents
            .entry(source.role())
            .or_default()
            .push(source.primary_source().source_document_key().to_owned());
    }
    for source in source_map.junction_relation_sources() {
        documents
            .entry(source.role())
            .or_default()
            .push(source.primary_source().source_document_key().to_owned());
    }
    for source in source_map.signal_relation_sources() {
        documents
            .entry(source.role())
            .or_default()
            .push(source.primary_source().source_document_key().to_owned());
    }
    for source in source_map.parking_relation_sources() {
        documents
            .entry(source.role())
            .or_default()
            .push(source.primary_source().source_document_key().to_owned());
    }

    for (role, expected_count) in [
        (SourceRelationRole::RoadCorridorElement, 2),
        (SourceRelationRole::RoadSectionLane, 1),
        (SourceRelationRole::LaneGroupMember, 1),
        (SourceRelationRole::JunctionMovement, 1),
        (SourceRelationRole::MovementManeuverPath, 1),
        (SourceRelationRole::ManeuverPathGate, 2),
        (SourceRelationRole::ManeuverPathWaitingZone, 1),
        (SourceRelationRole::StopLineManeuverGate, 2),
        (SourceRelationRole::SignalControllerGroup, 2),
        (SourceRelationRole::SignalPhaseState, 2),
        (SourceRelationRole::ManeuverGateSignalGroup, 2),
        (SourceRelationRole::ParkingSpaceFacility, 1),
        (SourceRelationRole::ParkingSpaceEntry, 1),
        (SourceRelationRole::ParkingSpaceExit, 1),
    ] {
        let actual = documents
            .get(&role)
            .unwrap_or_else(|| panic!("missing authored relation source records for {role:?}"));
        assert_eq!(actual.len(), expected_count, "relation count for {role:?}");
        assert!(
            actual
                .iter()
                .all(|document| document == "source/authored-relations"),
            "relation source document for {role:?}: {actual:?}",
        );
    }
}

#[test]
fn source_map_rejects_a_span_bound_to_another_modules_document() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut synthetic = SyntheticModuleBuilder::new(header("city/a", "source/a"), &limits).unwrap();
    synthetic
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 12.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[],
        })
        .unwrap();
    let mut test_module =
        TestOfficialModule::from_synthetic_with_documents(synthetic.finish().unwrap(), &[]);
    test_module.move_first_lane_edge_span_to("source/b");

    let mut unit_builder = CompilationUnitBuilder::new(limits);
    unit_builder.add_test_official_module(test_module).unwrap();
    unit_builder
        .add_synthetic_module(module_with_document("city/b", "source/b", &[]))
        .unwrap();
    let diagnostics =
        expect_diagnostics(crate::Compiler::new().compile(unit_builder.build().unwrap()));
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::SourceDocumentOwnershipMismatch {
            source_document_key,
            expected_authoring_namespace_id,
            actual_authoring_namespace_id: Some(actual),
        } if source_document_key.as_ref() == "source/b"
            && expected_authoring_namespace_id.as_ref() == "city/a"
            && actual.as_ref() == "city/b"
    ));
}

#[test]
fn source_map_rejects_an_unregistered_span_document_without_panicking() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut synthetic = SyntheticModuleBuilder::new(header("city/a", "source/a"), &limits).unwrap();
    synthetic
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 12.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[],
        })
        .unwrap();
    let mut test_module =
        TestOfficialModule::from_synthetic_with_documents(synthetic.finish().unwrap(), &[]);
    test_module.move_first_lane_edge_span_to("source/missing");

    let mut unit_builder = CompilationUnitBuilder::new(limits);
    unit_builder.add_test_official_module(test_module).unwrap();
    let diagnostics =
        expect_diagnostics(crate::Compiler::new().compile(unit_builder.build().unwrap()));
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::SourceDocumentOwnershipMismatch {
            source_document_key,
            expected_authoring_namespace_id,
            actual_authoring_namespace_id: None,
        } if source_document_key.as_ref() == "source/missing"
            && expected_authoring_namespace_id.as_ref() == "city/a"
    ));
}

#[test]
fn hir_rejects_cross_module_source_spans_before_semantic_diagnostics() {
    #[derive(Clone, Copy)]
    enum CorruptedSpan {
        Module,
        Declaration,
        Reference,
    }

    for corrupted_span in [
        CorruptedSpan::Module,
        CorruptedSpan::Declaration,
        CorruptedSpan::Reference,
    ] {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let mut synthetic =
            SyntheticModuleBuilder::new(header("city/a", "source/a"), &limits).unwrap();
        synthetic
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "edge-a",
                length_meters: 12.0,
                speed_limit_meters_per_second: 8.0,
                successors: &[LaneEdgeReference::local("missing-edge")],
            })
            .unwrap();
        let mut test_module =
            TestOfficialModule::from_synthetic_with_documents(synthetic.finish().unwrap(), &[]);
        match corrupted_span {
            CorruptedSpan::Module => test_module.move_module_declaration_span_to("source/b"),
            CorruptedSpan::Declaration => test_module.move_first_lane_edge_span_to("source/b"),
            CorruptedSpan::Reference => {
                test_module.move_first_lane_edge_successor_span_to("source/b");
            }
        }

        let mut unit_builder = CompilationUnitBuilder::new(limits);
        unit_builder.add_test_official_module(test_module).unwrap();
        unit_builder
            .add_synthetic_module(module_with_document("city/b", "source/b", &[]))
            .unwrap();
        let diagnostics =
            expect_diagnostics(crate::Compiler::new().compile(unit_builder.build().unwrap()));

        assert_eq!(diagnostics.diagnostics().len(), 1);
        assert!(matches!(
            diagnostics.diagnostics()[0].payload(),
            DiagnosticPayload::SourceDocumentOwnershipMismatch {
                source_document_key,
                expected_authoring_namespace_id,
                actual_authoring_namespace_id: Some(actual),
            } if source_document_key.as_ref() == "source/b"
                && expected_authoring_namespace_id.as_ref() == "city/a"
                && actual.as_ref() == "city/b"
        ));
    }
}

#[test]
fn hir_rejects_unregistered_relation_span_before_semantic_diagnostics() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut synthetic = SyntheticModuleBuilder::new(header("city/a", "source/a"), &limits).unwrap();
    synthetic
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge-a",
            length_meters: 12.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[LaneEdgeReference::local("missing-edge")],
        })
        .unwrap();
    let mut test_module =
        TestOfficialModule::from_synthetic_with_documents(synthetic.finish().unwrap(), &[]);
    test_module.move_first_lane_edge_successor_span_to("source/missing");

    let mut unit_builder = CompilationUnitBuilder::new(limits);
    unit_builder.add_test_official_module(test_module).unwrap();
    let diagnostics =
        expect_diagnostics(crate::Compiler::new().compile(unit_builder.build().unwrap()));

    assert_eq!(diagnostics.diagnostics().len(), 1);
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::SourceDocumentOwnershipMismatch {
            source_document_key,
            expected_authoring_namespace_id,
            actual_authoring_namespace_id: None,
        } if source_document_key.as_ref() == "source/missing"
            && expected_authoring_namespace_id.as_ref() == "city/a"
    ));
}

#[test]
fn hir_rejects_unregistered_parking_virtual_anchor_span_before_unknown_target() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut synthetic = SyntheticModuleBuilder::new(header("city/a", "source/a"), &limits).unwrap();
    synthetic
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge-exit",
            length_meters: 12.0,
            speed_limit_meters_per_second: 8.0,
            successors: &[],
        })
        .unwrap()
        .add_parking_facility(ParkingFacilityInput {
            parking_facility_key: "facility-main",
            virtual_capacity: 1,
            virtual_entries: &[ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("missing-edge"),
                progress_meters: 2.0,
            }],
            virtual_exits: &[ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("edge-exit"),
                progress_meters: 4.0,
            }],
        })
        .unwrap();
    let mut test_module =
        TestOfficialModule::from_synthetic_with_documents(synthetic.finish().unwrap(), &[]);
    test_module.move_first_parking_virtual_anchor_span_to("source/missing");

    let mut unit_builder = CompilationUnitBuilder::new(limits);
    unit_builder.add_test_official_module(test_module).unwrap();
    let diagnostics =
        expect_diagnostics(crate::Compiler::new().compile(unit_builder.build().unwrap()));

    assert_eq!(diagnostics.diagnostics().len(), 1);
    assert!(matches!(
        diagnostics.diagnostics()[0].payload(),
        DiagnosticPayload::SourceDocumentOwnershipMismatch {
            source_document_key,
            expected_authoring_namespace_id,
            actual_authoring_namespace_id: None,
        } if source_document_key.as_ref() == "source/missing"
            && expected_authoring_namespace_id.as_ref() == "city/a"
    ));
}

#[test]
#[ignore = "measurement-only admission benchmark; run explicitly with --release --nocapture"]
fn benchmark_common_admission_only_reports_median_mad_and_memory() {
    use std::hint::black_box;
    use std::time::Instant;

    const MODULE_COUNT: usize = 100;
    const SAMPLE_COUNT: usize = 7;

    fn fixture() -> Vec<TestOfficialModule> {
        (0..MODULE_COUNT)
            .map(|index| {
                let namespace = format!("bench/module-{index:03}");
                let primary = format!("bench/{index:03}/primary");
                let secondary = format!("bench/{index:03}/secondary");
                let tertiary = format!("bench/{index:03}/tertiary");
                let secondary_origin = format!("memory://bench/{index:03}/secondary");
                let tertiary_origin = format!("memory://bench/{index:03}/tertiary");
                TestOfficialModule::from_synthetic_with_document_records(
                    module_with_document(&namespace, &primary, &[]),
                    &[
                        TestSourceDocument {
                            source_document_key: &secondary,
                            source_record: b"secondary",
                            display_source: Some(&secondary_origin),
                        },
                        TestSourceDocument {
                            source_document_key: &tertiary,
                            source_record: b"tertiary",
                            display_source: Some(&tertiary_origin),
                        },
                    ],
                )
            })
            .collect()
    }

    fn run_once(modules: Vec<TestOfficialModule>) -> (u128, u64, u64, u64) {
        let origin_bytes = modules
            .iter()
            .flat_map(|module| module.admitted.source_documents.iter())
            .filter_map(|document| document.origin.display_source.as_ref())
            .fold(0_u64, |total, origin| {
                total.saturating_add(u64::try_from(origin.len()).unwrap_or(u64::MAX))
            });
        let start = Instant::now();
        let limits = CompileProfile::single_network_10k_stable_entities();
        let diagnostic_limit = limits
            .source_limits()
            .get(crate::SourceProcessingDimension::DiagnosticCount);
        let _ = (diagnostic_limit, origin_bytes);
        let mut builder = CompilationUnitBuilder::new(limits);
        for module in modules {
            builder.add_test_official_module(module).unwrap();
        }
        let builder_live =
            builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes);
        let unit = builder.build().unwrap();
        let elapsed = start.elapsed().as_nanos();
        let result_live_bytes = black_box(unit.controlled_live_bytes);
        let peak = unit.admission_peak_live_bytes;
        black_box(unit);
        (elapsed, builder_live, result_live_bytes, peak)
    }

    let _warmup = run_once(fixture());
    let mut samples = Vec::with_capacity(SAMPLE_COUNT);
    let mut measured = (0_u64, 0_u64, 0_u64);
    for _ in 0..SAMPLE_COUNT {
        let (elapsed, builder_live, result_live, peak) = run_once(fixture());
        samples.push(elapsed);
        measured = (builder_live, result_live, peak);
    }
    samples.sort_unstable();
    let median_ns = samples[SAMPLE_COUNT / 2];
    let mut deviations = samples
        .iter()
        .map(|sample| sample.abs_diff(median_ns))
        .collect::<Vec<_>>();
    deviations.sort_unstable();
    let mad_ns = deviations[SAMPLE_COUNT / 2];
    println!(
        "admission-only modules={MODULE_COUNT} documents={} warmups=1 samples={SAMPLE_COUNT} median_ns={median_ns} mad_ns={mad_ns} builder_live_bytes={} result_live_bytes={} admission_peak_live_bytes={}",
        MODULE_COUNT * 3,
        measured.0,
        measured.1,
        measured.2,
    );
}

#[test]
fn failed_admission_keeps_ledger_state_and_builder_can_continue() {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    builder
        .add_synthetic_module(module_with_document("city/a", "source/a", &[]))
        .unwrap();
    let live_after_first =
        builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes);
    let totals_after_first = builder.totals;

    // 失败的准入调用不改变准入账本：候选授予随候选释放，已准入模块的授予不提前归还。
    let retained_failure = expect_diagnostics(builder.add_synthetic_module(module_with_document(
        "city/a",
        "source/b",
        &[],
    )));
    assert_eq!(
        builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes),
        live_after_first
    );
    assert_eq!(builder.totals, totals_after_first);

    builder
        .add_synthetic_module(module_with_document("city/b", "source/b", &[]))
        .unwrap();
    assert!(
        builder.already_admitted(CompileLimitDimension::CompilerControlledLiveBytes)
            > live_after_first
    );
    let unit = builder.build().unwrap();
    assert_eq!(unit.module_count(), 2);
    assert!(matches!(
        retained_failure.diagnostics()[0].payload(),
        DiagnosticPayload::DuplicateModuleNamespace { .. }
    ));
}
