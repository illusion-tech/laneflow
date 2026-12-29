use super::*;

use crate::declaration::{
    CompiledFacilityBandGeometry, EdgeLength, OwnedEntityReference, TypedAstDeclaration,
};
use crate::road_editing as editing;
use crate::{
    AccessRuleInput, AccessRuleTargetInput, AuthoringLaneInput, CanonicalFrameInput,
    CanonicalPoint3F32Input, CompilationUnit, CompilationUnitBuilder, CompileProfile,
    CorridorElementReference, FacilityBandInput, FacilityBandReference, GeometryAccuracyProfile,
    GeometryDirectionProfile, IidmVehicleProfileInput, JunctionInput, JunctionReference,
    LaneEdgeGeometryInput, LaneEdgeInput, LaneEdgeReference, LaneGroupInput, LaneGroupReference,
    ManeuverGateInput, ManeuverGateReference, ManeuverPathInput, ManeuverPathReference,
    MovementInput, MovementReference, ParkingFacilityInput, ParkingFacilityReference,
    ParkingLaneAnchorInput, ParkingSpaceGeometryInput, ParkingSpaceInput, ParticipantClassInput,
    ParticipantClassReference, RegulationIdentity, RoadCorridorInput, RoadSectionInput,
    RoadSectionReference, SignalControlInput, SignalControllerInput, SignalGroupInput,
    SignalGroupReference, SignalGroupStateInput, SignalPhaseInput, SourceModuleHeader,
    SourceModuleHeaderInput, StopLineInput, StopLineReference, SyntheticModule,
    SyntheticModuleBuilder, VehicleProfileInput, WaitingZoneInput,
};
use laneflow_static_contract::{CanonicalFrameKind, EntityKind, ParticipantStreamOrdinal};
use std::sync::Arc;

fn unit(modules: impl IntoIterator<Item = SyntheticModule>) -> CompilationUnit {
    let mut builder = CompilationUnitBuilder::new(fixture_profile());
    for module in modules {
        builder.add_synthetic_module(module).unwrap();
    }
    builder.build().unwrap()
}

fn portable_fixture_builder(namespace: &str, document: &str) -> SyntheticModuleBuilder {
    let limits = fixture_profile();
    let header = SourceModuleHeader::new(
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
        &limits,
    )
    .unwrap();
    SyntheticModuleBuilder::new(header, &limits).unwrap()
}

fn add_signal_control(builder: &mut SyntheticModuleBuilder) {
    let groups = [
        SignalGroupReference::local("group-entry"),
        SignalGroupReference::local("group-release"),
    ];
    let go_states = [
        SignalGroupStateInput {
            signal_group: SignalGroupReference::local("group-entry"),
            aspect: SignalAspect::Green,
        },
        SignalGroupStateInput {
            signal_group: SignalGroupReference::local("group-release"),
            aspect: SignalAspect::Red,
        },
    ];
    let clear_states = [
        SignalGroupStateInput {
            signal_group: SignalGroupReference::local("group-entry"),
            aspect: SignalAspect::Yellow,
        },
        SignalGroupStateInput {
            signal_group: SignalGroupReference::local("group-release"),
            aspect: SignalAspect::Green,
        },
    ];
    builder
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
            signal_group_key: "group-entry",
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
            signal_control: SignalControlInput::Group(SignalGroupReference::local("group-entry")),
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
            offset_ms: 1_000,
            signal_groups: &groups,
            phases: &[
                SignalPhaseInput {
                    signal_phase_key: "phase-go",
                    duration_ms: 30_000,
                    states: &go_states,
                },
                SignalPhaseInput {
                    signal_phase_key: "phase-clear",
                    duration_ms: 5_000,
                    states: &clear_states,
                },
            ],
        })
        .unwrap();
}

fn portable_fixture_full_spatial_module() -> SyntheticModule {
    let entry_points = [
        CanonicalPoint3F32Input {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        CanonicalPoint3F32Input {
            x: 10.0,
            y: 0.0,
            z: 0.0,
        },
    ];
    let middle_points = [
        CanonicalPoint3F32Input {
            x: 10.0,
            y: 0.0,
            z: 0.0,
        },
        CanonicalPoint3F32Input {
            x: 18.0,
            y: 0.0,
            z: 0.0,
        },
    ];
    let exit_points = [
        CanonicalPoint3F32Input {
            x: 18.0,
            y: 0.0,
            z: 0.0,
        },
        CanonicalPoint3F32Input {
            x: 30.0,
            y: 0.0,
            z: 0.0,
        },
    ];
    let geometries = [
        LaneEdgeGeometryInput {
            lane_edge: LaneEdgeReference::local("entry"),
            centerline_points: &entry_points,
        },
        LaneEdgeGeometryInput {
            lane_edge: LaneEdgeReference::local("middle"),
            centerline_points: &middle_points,
        },
        LaneEdgeGeometryInput {
            lane_edge: LaneEdgeReference::local("exit"),
            centerline_points: &exit_points,
        },
    ];
    let corridor_elements = [
        CorridorElementReference::facility_band(FacilityBandReference::local("spatial-band")),
        CorridorElementReference::road_section(RoadSectionReference::local("spatial-section")),
    ];
    let mut builder = portable_fixture_builder(
        "city/portable-full-spatial",
        "portable-full-spatial.document",
    );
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
        .add_facility_band(FacilityBandInput {
            facility_band_key: "spatial-band",
            kind_id: "sidewalk",
        })
        .unwrap()
        .add_lane_group(LaneGroupInput {
            lane_group_key: "through",
            road_section: RoadSectionReference::local("spatial-section"),
        })
        .unwrap()
        .add_road_section(RoadSectionInput {
            road_section_key: "spatial-section",
            kind_id: "motorLane",
            lanes: &[AuthoringLaneInput {
                authoring_lane_key: "spatial-lane",
                edge_chain: &[
                    LaneEdgeReference::local("entry"),
                    LaneEdgeReference::local("middle"),
                    LaneEdgeReference::local("exit"),
                ],
                lane_group: Some(LaneGroupReference::local("through")),
            }],
        })
        .unwrap()
        .add_road_corridor(RoadCorridorInput {
            road_corridor_key: "spatial-corridor",
            reference_section: RoadSectionReference::local("spatial-section"),
            elements: &corridor_elements,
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
        .unwrap();
    add_signal_control(&mut builder);
    builder
        .add_waiting_zone(WaitingZoneInput {
            waiting_zone_key: "waiting-main",
            maneuver_path: ManeuverPathReference::local("path-main"),
            entry_gate: ManeuverGateReference::local("gate-entry"),
            release_gate: ManeuverGateReference::local("gate-release"),
            max_occupancy: 3,
        })
        .unwrap()
        .add_parking_facility(ParkingFacilityInput {
            parking_facility_key: "area-main",
            virtual_capacity: 0,
            virtual_entries: &[],
            virtual_exits: &[],
        })
        .unwrap()
        .add_parking_space(ParkingSpaceInput {
            parking_space_key: "space-main",
            parking_facility: Some(ParkingFacilityReference::local("area-main")),
            entry: ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("entry"),
                progress_meters: 4.0,
            },
            exit: ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("exit"),
                progress_meters: 6.0,
            },
            geometry: ParkingSpaceGeometryInput {
                lateral_offset_meters: -3.0,
                heading_offset_radians: 0.25,
                length_meters: 5.5,
                width_meters: 2.6,
            },
        })
        .unwrap()
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road-user",
            extends: None,
        })
        .unwrap()
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "passenger-car",
            extends: Some(ParticipantClassReference::local("road-user")),
        })
        .unwrap()
        .add_access_rule(AccessRuleInput {
            access_rule_key: "allow-passenger-cars",
            target: AccessRuleTargetInput::LaneEdge(LaneEdgeReference::local("entry")),
            effect: AccessEffect::Allow,
            participant_classes: &[ParticipantClassReference::local("passenger-car")],
            regulation: Some(RegulationIdentity {
                jurisdiction: "CN-test",
                version: "2026-01",
                source: Some("portable fixture"),
            }),
            priority: -7,
        })
        .unwrap()
        .add_canonical_frame(CanonicalFrameInput {
            canonical_frame_key: "frame-main",
            lane_edge_geometries: &geometries,
        })
        .unwrap();
    builder.finish().unwrap()
}

fn portable_fixture_full_spatial_conflict_source(
    limits: &CompileProfile,
) -> editing::OwnedRoadEditingSourceBuffer {
    editing::RoadEditingSourceWriter::new(limits)
        .write(policy_topology_builder(limits).finish().unwrap())
        .unwrap()
}

pub(crate) fn policy_topology_builder(
    limits: &CompileProfile,
) -> editing::RoadEditingSourceModuleBuilder<'_> {
    policy_topology_variant(limits, None, None)
}

pub(crate) fn policy_topology_variant(
    limits: &CompileProfile,
    direction: Option<crate::ManeuverDirection>,
    aspects: Option<[SignalAspect; 2]>,
) -> editing::RoadEditingSourceModuleBuilder<'_> {
    policy_topology_phases(
        limits,
        direction,
        aspects.as_ref().map(std::slice::from_ref),
        None,
    )
}

/// 两组信号共用一个控制器；`phases` 依次给出每个 1 s 相位里组 a、b 的灯色。
/// 首个相位键为 `phase`，其后为 `phase-1`、`phase-2`……；`order` 给出控制器中的
/// 相位顺序（按上述序号），缺省为声明顺序。
pub(crate) fn policy_topology_phases<'a>(
    limits: &'a CompileProfile,
    direction: Option<crate::ManeuverDirection>,
    phases: Option<&[[SignalAspect; 2]]>,
    order: Option<&[usize]>,
) -> editing::RoadEditingSourceModuleBuilder<'a> {
    proof_topology(limits, direction, phases, order, ProofCase::default())
}

#[derive(Default)]
struct ProofCase {
    trace_designs: Option<TraceDesigns>,
    proof: Option<editing::PassageProof>,
    tool: bool,
    wider: bool,
    short_width: bool,
    longer_exit: bool,
    unprotected_x: Option<f64>,
    parallel_c: Option<editing::DesignVehicle>,
    tool_path_width: Option<u32>,
    move_gate: bool,
    earlier_clear: bool,
    gate_clearance: Option<u32>,
}

fn proof_topology<'a>(
    limits: &'a CompileProfile,
    direction: Option<crate::ManeuverDirection>,
    phases: Option<&[[SignalAspect; 2]]>,
    order: Option<&[usize]>,
    case: ProofCase,
) -> editing::RoadEditingSourceModuleBuilder<'a> {
    let aspects = phases.map(|phases| phases[0]);
    const DOCUMENT_KEY: &str = "portable-full-spatial-conflict.document";
    const JUNCTION: &str = "conflict-junction";
    const ZONE: &str = "conflict-zone";
    const FRAME: &str = "conflict-frame";
    const ENTRY_A: &str = "conflict-entry-a";
    const INTERNAL_A: &str = "conflict-internal-a";
    const EXIT_A: &str = "conflict-exit-a";
    const ENTRY_B: &str = "conflict-entry-b";
    const INTERNAL_B: &str = "conflict-internal-b";
    const EXIT_B: &str = "conflict-exit-b";
    const ENTRY_C: &str = "independent-entry";
    const INTERNAL_C: &str = "independent-internal";
    const EXIT_C: &str = "independent-exit";

    let header = editing::RoadEditingModuleHeader::try_new(
        match case.trace_designs {
            Some(_) => TRACE_NETWORK,
            None => editing::NetworkVehicleDesign::PASSENGER,
        },
        "city/portable-full-spatial-conflict",
        DOCUMENT_KEY,
        Vec::new(),
        editing::RoadEditingProvenance::direct("LFCA full-spatial conflict fixture").unwrap(),
    )
    .unwrap();
    let header = match case.proof {
        Some(proof) => header.with_passage_proof(proof),
        None => header,
    };
    let mut builder = editing::RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        limits,
    )
    .unwrap();
    let edge = |key: &str| editing::LaneEdgeReference::local(key).unwrap();
    let curve = |start_x: f64, end_x: f64, cross: bool| {
        let point = |s| {
            if cross && case.parallel_c.is_some() {
                editing::RoadEditingPoint3::try_new(s, 0.0, 1.90).unwrap()
            } else if cross {
                editing::RoadEditingPoint3::try_new(case.unprotected_x.unwrap(), 0.0, s - 14.0)
                    .unwrap()
            } else {
                editing::RoadEditingPoint3::try_new(s, 0.0, 0.0).unwrap()
            }
        };
        editing::RoadEditingCurveProgram::try_new(
            point(start_x),
            vec![editing::RoadEditingCurveSegment::line(point(end_x))],
        )
        .unwrap()
    };
    let junction = editing::JunctionReference::local(JUNCTION).unwrap();
    let zone =
        editing::ConflictZoneReference::owner_scoped(vec![JUNCTION.to_owned()], ZONE).unwrap();

    builder
        .add_declaration(editing::RoadEditingDeclaration::CanonicalFrame(
            editing::CanonicalFrameInput::try_new(FRAME).unwrap(),
        ))
        .unwrap();
    for (suffix, edge_key, start_x, end_x) in [
        ("entry-a", ENTRY_A, 0.0, 10.0),
        ("exit-a", EXIT_A, 18.0, 30.0),
        ("entry-b", ENTRY_B, 0.0, 10.0),
        (
            "exit-b",
            EXIT_B,
            18.0,
            if case.longer_exit { 31.0 } else { 30.0 },
        ),
        ("entry-c", ENTRY_C, 0.0, 10.0),
        ("exit-c", EXIT_C, 18.0, 30.0),
    ] {
        let cross = matches!(edge_key, ENTRY_C | EXIT_C);
        if cross && case.unprotected_x.is_none() {
            continue;
        }
        let alignment_key = format!("conflict-alignment-{suffix}");
        let corridor_key = format!("conflict-corridor-{suffix}");
        let section_key = format!("conflict-section-{suffix}");
        let lane_key = format!("conflict-lane-{suffix}");
        let declare = |input: editing::RoadCorridorInput| {
            if let Some(trace) = case.trace_designs
                && matches!(edge_key, ENTRY_A | EXIT_A)
            {
                input.with_design_vehicle(trace.entry_a)
            } else {
                input
            }
        };
        let override_section = |input: editing::RoadSectionInput| {
            if let Some(trace) = case.trace_designs
                && edge_key == EXIT_A
            {
                input.with_design_vehicle(trace.exit_a)
            } else {
                input
            }
        };
        let corridor = editing::RoadCorridorReference::local(&corridor_key).unwrap();
        let section =
            editing::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], &section_key)
                .unwrap();
        let lane = editing::AuthoringLaneReference::owner_scoped(
            vec![corridor_key.clone(), section_key.clone()],
            &lane_key,
        )
        .unwrap();
        builder
            .add_alignment(
                editing::RoadAlignmentInput::try_new(
                    &alignment_key,
                    editing::CanonicalFrameReference::local(FRAME).unwrap(),
                    curve(start_x, end_x, cross),
                )
                .unwrap(),
            )
            .unwrap()
            .add_declaration(editing::RoadEditingDeclaration::RoadCorridor(declare(
                editing::RoadCorridorInput::try_new(
                    &corridor_key,
                    editing::RoadAlignmentReference::try_new(&alignment_key).unwrap(),
                    0.0,
                    editing::RoadEditingStationEnd::AlignmentEnd,
                    section.clone(),
                    lane.clone(),
                    vec![editing::RoadEditingCorridorElement::RoadSection(
                        section.clone(),
                    )],
                )
                .unwrap(),
            )))
            .unwrap()
            .add_declaration(editing::RoadEditingDeclaration::RoadSection(
                override_section(
                    editing::RoadSectionInput::try_new(
                        &section_key,
                        "motorLane",
                        vec![lane.clone()],
                        corridor,
                    )
                    .unwrap(),
                ),
            ))
            .unwrap()
            .add_declaration(editing::RoadEditingDeclaration::AuthoringLane(
                editing::AuthoringLaneInput::try_new(
                    &lane_key,
                    edge(edge_key),
                    editing::RoadEditingLaneDirection::Forward,
                    editing::LinearWidthProfile::try_new(3.5, 3.5).unwrap(),
                    None,
                    section,
                )
                .unwrap(),
            ))
            .unwrap();
    }
    let mut boundary = vec![edge(ENTRY_A), edge(EXIT_A), edge(ENTRY_B), edge(EXIT_B)];
    let mut interior = vec![edge(INTERNAL_A), edge(INTERNAL_B)];
    let mut paths = vec![
        ("a", ENTRY_A, INTERNAL_A, EXIT_A),
        ("b", ENTRY_B, INTERNAL_B, EXIT_B),
    ];
    let mut lanes = vec![
        (ENTRY_A, None),
        (INTERNAL_A, Some(curve(10.0, 18.0, false))),
        (EXIT_A, None),
        (ENTRY_B, None),
        (INTERNAL_B, Some(curve(10.0, 18.0, false))),
        (EXIT_B, None),
    ];
    if case.trace_designs.is_some() {
        paths[1].2 = INTERNAL_A;
        interior.pop();
        lanes.retain(|(key, _)| *key != INTERNAL_B);
    }
    if case.unprotected_x.is_some() {
        boundary.extend([edge(ENTRY_C), edge(EXIT_C)]);
        interior.push(edge(INTERNAL_C));
        paths.push(("c", ENTRY_C, INTERNAL_C, EXIT_C));
        lanes.extend([
            (ENTRY_C, None),
            (INTERNAL_C, Some(curve(10.0, 18.0, true))),
            (EXIT_C, None),
        ]);
    }
    for (edge_key, explicit_geometry) in lanes {
        builder
            .add_declaration(editing::RoadEditingDeclaration::LaneEdge(
                editing::LaneEdgeInput::try_new(edge_key, 10.0, Vec::new(), explicit_geometry)
                    .unwrap(),
            ))
            .unwrap();
    }
    builder
        .add_declaration(editing::RoadEditingDeclaration::Junction(
            editing::JunctionInput::try_new(JUNCTION, boundary, interior).unwrap(),
        ))
        .unwrap()
        .add_declaration(editing::RoadEditingDeclaration::ConflictZone(
            editing::ConflictZoneInput::try_new(ZONE, junction.clone()).unwrap(),
        ))
        .unwrap();
    for (suffix, entry, internal, exit) in paths {
        let movement_key = format!("conflict-movement-{suffix}");
        let stream_key = format!("conflict-stream-{suffix}");
        let stop_key = if case.move_gate && suffix == "b" {
            "rebound-stop-b".into()
        } else {
            format!("conflict-stop-{suffix}")
        };
        let movement =
            editing::MovementReference::owner_scoped(vec![JUNCTION.to_owned()], &movement_key)
                .unwrap();
        let path = editing::ManeuverPathReference::owner_scoped(
            vec![JUNCTION.to_owned(), movement_key.clone()],
            "path",
        )
        .unwrap();
        if case.gate_clearance.is_some() && suffix == "a" {
            let key = "next-stop";
            builder
                .add_declaration(editing::RoadEditingDeclaration::StopLine(
                    editing::StopLineInput::try_new(key, edge(internal)).unwrap(),
                ))
                .unwrap()
                .add_declaration(editing::RoadEditingDeclaration::ManeuverGate(
                    editing::ManeuverGateInput::try_new(
                        "next",
                        path.clone(),
                        1,
                        editing::StopLineReference::local(key).unwrap(),
                        editing::RoadEditingSignalControl::None,
                    )
                    .unwrap(),
                ))
                .unwrap();
        }
        let admission_gate = editing::ManeuverGateReference::owner_scoped(
            vec![JUNCTION.to_owned(), movement_key.clone(), "path".to_owned()],
            "admission",
        )
        .unwrap();
        let mut movement_input = editing::MovementInput::try_new(
            &movement_key,
            junction.clone(),
            format!("approach-{suffix}-entry"),
            format!("approach-{suffix}-exit"),
        )
        .unwrap();
        if let Some(direction) = direction {
            movement_input = movement_input.with_turn_direction(direction);
        }
        builder
            .add_declaration(editing::RoadEditingDeclaration::Movement(movement_input))
            .unwrap()
            .add_declaration(editing::RoadEditingDeclaration::ManeuverPath({
                let path = editing::ManeuverPathInput::try_new(
                    "path",
                    movement,
                    edge(entry),
                    vec![edge(internal)],
                    edge(exit),
                )
                .unwrap();
                match suffix {
                    "b" => match case.trace_designs {
                        Some(trace) => path.with_design_vehicle(trace.path_b),
                        None => path,
                    },
                    "c" => match case.parallel_c {
                        Some(design) => path.with_design_vehicle(design),
                        None => path,
                    },
                    "a" if case.tool_path_width.is_some() => {
                        path.with_design_vehicle(editing::DesignVehicle {
                            width_mm: case.tool_path_width.unwrap(),
                            ..editing::NetworkVehicleDesign::PASSENGER.default_vehicle
                        })
                    }
                    _ => path,
                }
            }))
            .unwrap()
            .add_declaration(editing::RoadEditingDeclaration::StopLine(
                editing::StopLineInput::try_new(&stop_key, edge(entry)).unwrap(),
            ))
            .unwrap()
            .add_declaration(editing::RoadEditingDeclaration::ManeuverGate(
                editing::ManeuverGateInput::try_new(
                    "admission",
                    path.clone(),
                    0,
                    editing::StopLineReference::local(&stop_key).unwrap(),
                    if aspects.is_some() {
                        editing::RoadEditingSignalControl::SignalGroup(
                            editing::SignalGroupReference::local(format!("group-{suffix}"))
                                .unwrap(),
                        )
                    } else {
                        editing::RoadEditingSignalControl::None
                    },
                )
                .unwrap(),
            ))
            .unwrap();
        if suffix == "c" {
            // 初始时 C 距离已有冲突区很远，尚且没有须保护的接触。
            continue;
        }
        builder
            .add_declaration(editing::RoadEditingDeclaration::ParticipantStream(
                editing::ParticipantStreamInput::try_new(
                    stream_key,
                    junction.clone(),
                    path,
                    vec![editing::ConflictPassageInput::new(
                        {
                            let mut coverage =
                                editing::NetworkVehicleDesign::PASSENGER.author_coverage();
                            if case.tool {
                                coverage.origin = editing::PassageOrigin::Tool;
                            }
                            if case.short_width && suffix == "b" {
                                coverage.width_mm -= 1;
                            }
                            if case.wider && suffix == "b" {
                                coverage.width_mm += 1;
                            }
                            coverage
                        },
                        zone.clone(),
                        editing::PathAnchorInput::gate(admission_gate),
                        if let Some(mm) = case.gate_clearance
                            && suffix == "a"
                        {
                            editing::PathAnchorInput::interior(1, f64::from(mm) / 1000.).unwrap()
                        } else if case.earlier_clear && suffix == "b" {
                            editing::PathAnchorInput::interior(1, 4.0).unwrap()
                        } else {
                            editing::PathAnchorInput::edge_boundary(2)
                        },
                    )],
                )
                .unwrap(),
            ))
            .unwrap();
    }
    builder
        .add_conflict_zone_region(
            editing::ConflictZoneRegionInput::try_new(
                zone,
                editing::CanonicalFrameReference::local(FRAME).unwrap(),
                -1.0,
                1.0,
                vec![
                    editing::RoadEditingPoint2::try_new(9.0, -2.0).unwrap(),
                    editing::RoadEditingPoint2::try_new(19.0, -2.0).unwrap(),
                    editing::RoadEditingPoint2::try_new(19.0, 2.0).unwrap(),
                    editing::RoadEditingPoint2::try_new(9.0, 2.0).unwrap(),
                ],
            )
            .unwrap(),
        )
        .unwrap();

    if let Some(phases) = phases {
        let mut groups = Vec::new();
        for suffix in ["a", "b"] {
            let key = format!("group-{suffix}");
            builder
                .add_declaration(editing::RoadEditingDeclaration::SignalGroup(
                    editing::SignalGroupInput::try_new(&key).unwrap(),
                ))
                .unwrap();
            groups.push(editing::SignalGroupReference::local(key).unwrap());
        }
        let phase_key = |index: usize| {
            if index == 0 {
                "phase".to_owned()
            } else {
                format!("phase-{index}")
            }
        };
        builder
            .add_declaration(editing::RoadEditingDeclaration::SignalController(
                editing::SignalControllerInput::try_new(
                    "controller",
                    0,
                    groups.clone(),
                    order
                        .map_or_else(|| (0..phases.len()).collect(), <[usize]>::to_vec)
                        .into_iter()
                        .map(|index| {
                            editing::SignalPhaseReference::owner_scoped(
                                vec!["controller".into()],
                                phase_key(index),
                            )
                            .unwrap()
                        })
                        .collect(),
                )
                .unwrap(),
            ))
            .unwrap();
        for (index, aspects) in phases.iter().enumerate() {
            let states = groups
                .iter()
                .zip(aspects)
                .map(|(group, aspect)| {
                    editing::RoadEditingSignalPhaseState::try_new(group.clone(), *aspect).unwrap()
                })
                .collect();
            builder
                .add_declaration(editing::RoadEditingDeclaration::SignalPhase(
                    editing::SignalPhaseInput::try_new(
                        phase_key(index),
                        1000,
                        states,
                        editing::SignalControllerReference::local("controller").unwrap(),
                    )
                    .unwrap(),
                ))
                .unwrap();
        }
    }

    builder
}

pub(crate) fn full_spatial_portable_fixture_unit() -> CompilationUnit {
    full_spatial_portable_fixture_unit_with_policy(false)
}

fn full_spatial_portable_fixture_unit_with_policy(with_policy: bool) -> CompilationUnit {
    let limits = fixture_profile();
    let conflict_source = portable_fixture_full_spatial_conflict_source(&limits);
    let mut builder = CompilationUnitBuilder::new(limits);
    builder
        .add_synthetic_module(portable_fixture_full_spatial_module())
        .unwrap()
        .add_road_editing_module(
            editing::RoadEditingModuleInput::try_new(
                "portable-full-spatial-conflict.document",
                conflict_source.as_bytes(),
                None,
            )
            .unwrap(),
        )
        .unwrap();
    if with_policy {
        builder
            .add_synthetic_module(runtime_fixture_policy())
            .unwrap();
    }
    let mut fixture = builder.build().unwrap();
    let module = fixture
        .modules
        .iter_mut()
        .find(|module| module.descriptor().authoring_namespace_id() == "city/portable-full-spatial")
        .expect("fixture contains its spatial module");
    let namespace: Arc<str> = module.descriptor().authoring_namespace_id().into();
    for declaration in &mut module.declarations {
        let TypedAstDeclaration::FacilityBand(band) = declaration else {
            continue;
        };
        band.compiled_geometry = Some(CompiledFacilityBandGeometry {
            station: None,
            length: EdgeLength::try_new(10.0).unwrap(),
            canonical_frame: OwnedEntityReference::<CanonicalFrameKind>::new(
                Arc::clone(&namespace),
                Arc::from("frame-main"),
                band.header.span.clone(),
            ),
            centerline_points: [
                CanonicalPoint3F32Input {
                    x: 0.0,
                    y: -2.0,
                    z: 0.0,
                },
                CanonicalPoint3F32Input {
                    x: 10.0,
                    y: -2.0,
                    z: 0.0,
                },
            ]
            .into(),
            source_ranges: Box::new([]),
        });
    }
    fixture
}

pub(crate) fn full_spatial_portable_fixture_output() -> CompilationOutput {
    Compiler::new()
        .compile(full_spatial_portable_fixture_unit())
        .unwrap()
}

fn full_spatial_portable_fixture_provenance() -> crate::PortableEmissionProvenance {
    crate::PortableEmissionProvenance::try_new("laneflow-fixture-298-full-spatial-v1").unwrap()
}

pub(crate) fn format_derived_fixture_directory(group: &str) -> std::path::PathBuf {
    let root = std::env::var_os("LANEFLOW_FORMAT_DERIVED_OUTPUT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/portable")
        });
    root.join(group)
}

pub(crate) fn full_spatial_portable_fixture_candidate() -> crate::PortablePublicationCandidate {
    let output = full_spatial_portable_fixture_output();
    let provenance = full_spatial_portable_fixture_provenance();
    crate::emit_portable_candidate(
        &output,
        &provenance,
        laneflow_format::FormatLimits::HARD,
        crate::PortableDiffBase::Genesis,
    )
    .unwrap()
}

pub(crate) fn full_spatial_portable_artifact_base_fixture_candidate()
-> crate::PortablePublicationCandidate {
    let output = full_spatial_portable_fixture_output();
    let provenance = full_spatial_portable_fixture_provenance();
    let genesis = full_spatial_portable_fixture_candidate();
    let base = laneflow_format::preflight_object_values(
        genesis.canonical_artifact().bytes(),
        laneflow_static_contract::PortableObjectKind::CanonicalArtifact,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    crate::emit_portable_candidate(
        &output,
        &provenance,
        laneflow_format::FormatLimits::HARD,
        crate::PortableDiffBase::Artifact(base),
    )
    .unwrap()
}

const FULL_SPATIAL_EXPECTED_LFCA: &[u8] =
    include_bytes!("../../tests/fixtures/portable/lfca-full-spatial/expected.lfca");
const FULL_SPATIAL_EXPECTED_LFSM: &[u8] =
    include_bytes!("../../tests/fixtures/portable/lfca-full-spatial/expected.lfsm");
const FULL_SPATIAL_EXPECTED_LFSD: &[u8] =
    include_bytes!("../../tests/fixtures/portable/lfca-full-spatial/expected.lfsd");
fn full_spatial_frozen_revision() -> laneflow_static_contract::NetworkRevisionId {
    let checked = laneflow_format::preflight_object_values(
        FULL_SPATIAL_EXPECTED_LFCA,
        laneflow_static_contract::PortableObjectKind::CanonicalArtifact,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    let revision = checked
        .registry_view()
        .section(7)
        .unwrap()
        .table(0)
        .unwrap()
        .row(0)
        .unwrap()
        .field_by_tag(1)
        .unwrap()
        .value_bytes();
    network_revision(revision.try_into().unwrap())
}

#[test]
fn dump_portable_full_spatial_when_requested() {
    if std::env::var_os("LANEFLOW_DUMP_FORMAT_DERIVED").is_none() {
        return;
    }
    let candidate = full_spatial_portable_fixture_candidate();
    let dir = format_derived_fixture_directory("lfca-full-spatial");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("expected.lfca"),
        candidate.canonical_artifact().bytes(),
    )
    .unwrap();
    std::fs::write(dir.join("expected.lfsm"), candidate.source_map().bytes()).unwrap();
    std::fs::write(dir.join("expected.lfsd"), candidate.semantic_diff().bytes()).unwrap();
}

#[test]
fn portable_full_spatial_candidate_matches_frozen_exact_bytes() {
    let candidate = full_spatial_portable_fixture_candidate();
    assert_full_spatial_lfca(
        candidate.canonical_artifact().bytes(),
        FULL_SPATIAL_EXPECTED_LFCA,
    );
    assert_full_spatial_lfsm(candidate.source_map().bytes(), FULL_SPATIAL_EXPECTED_LFSM);
    assert_full_spatial_lfsd(
        candidate.semantic_diff().bytes(),
        FULL_SPATIAL_EXPECTED_LFSD,
    );
    assert_eq!(candidate.network_revision(), full_spatial_frozen_revision());

    let artifact = laneflow_format::preflight_object_values(
        FULL_SPATIAL_EXPECTED_LFCA,
        laneflow_static_contract::PortableObjectKind::CanonicalArtifact,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap()
    .registry_view();
    let entity_tables = artifact.section(2).unwrap();
    assert_eq!(entity_tables.table_count(), 23);
    assert!((0..22).all(|ordinal| entity_tables.table(ordinal).unwrap().row_count() > 0));
    assert_eq!(entity_tables.table(19).unwrap().row_count(), 1);
    assert_eq!(entity_tables.table(21).unwrap().row_count(), 2);
    assert_eq!(entity_tables.table(22).unwrap().row_count(), 0);
    let relation_tables = artifact.section(3).unwrap();
    assert_eq!(relation_tables.table_count(), 6);
    assert!(relation_tables.table(0).unwrap().row_count() > 0);
    assert!((1..6).all(|ordinal| relation_tables.table(ordinal).unwrap().row_count() == 0));
    let spatial_tables = artifact.section(4).unwrap();
    assert!(spatial_tables.table(1).unwrap().row_count() > 0);
    assert!(spatial_tables.table(2).unwrap().row_count() > 0);
    assert_eq!(spatial_tables.table(3).unwrap().row_count(), 1);

    let semantic_diff = laneflow_format::preflight_object_values(
        FULL_SPATIAL_EXPECTED_LFSD,
        laneflow_static_contract::PortableObjectKind::SemanticDiff,
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap()
    .registry_view();
    let geometry_changes = semantic_diff.section(3).unwrap().table(0).unwrap();
    assert!((0..geometry_changes.row_count()).any(|ordinal| {
        matches!(
            geometry_changes
                .row(ordinal)
                .unwrap()
                .field_by_tag(2)
                .unwrap()
                .value()
                .unwrap(),
            laneflow_format::RegistryCheckedFieldValue::U16(kind)
                if kind == EntityKind::ConflictZone.code()
        )
    }));
}

// 后续向量放在子模块中，使本文件的语义输入构造保持原位稳定。
mod ci_evidence;
mod lfca_variants;
mod lfsd_change_set;
mod lfsd_migration;
mod lfsd_noop;
mod portable_matrix_tests;
mod portable_security_tests;

fn sha256_digest(bytes: [u8; 32]) -> laneflow_static_contract::Sha256Digest {
    laneflow_static_contract::Sha256Digest::from_bytes(bytes)
}

fn network_revision(bytes: [u8; 32]) -> laneflow_static_contract::NetworkRevisionId {
    laneflow_static_contract::NetworkRevisionId::from_digest(sha256_digest(bytes))
}

fn exact_byte_length(value: u64) -> laneflow_static_contract::ExactByteLength {
    laneflow_static_contract::ExactByteLength::new(value)
}

pub(crate) fn refresh_portable_chunk_digest_containing(
    bytes: &mut [u8],
    kind: laneflow_static_contract::PortableObjectKind,
    absolute_offset: usize,
) {
    use laneflow_static_contract::{
        CHUNKED_SECTION_PREAMBLE_BYTE_LENGTH, OBJECT_PREAMBLE_BYTE_LENGTH,
        SECTION_DIRECTORY_ENTRY_BYTE_LENGTH, TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH,
    };
    use sha2::Digest as _;

    for section_ordinal in 0..kind.section_count() {
        let section_entry = usize::from(OBJECT_PREAMBLE_BYTE_LENGTH)
            + usize::try_from(section_ordinal).unwrap()
                * usize::try_from(SECTION_DIRECTORY_ENTRY_BYTE_LENGTH).unwrap();
        let section_start = usize::try_from(u64::from_le_bytes(
            bytes[section_entry + 8..section_entry + 16]
                .try_into()
                .unwrap(),
        ))
        .unwrap();
        let section_length = usize::try_from(u64::from_le_bytes(
            bytes[section_entry + 16..section_entry + 24]
                .try_into()
                .unwrap(),
        ))
        .unwrap();
        if absolute_offset < section_start || absolute_offset >= section_start + section_length {
            continue;
        }

        let chunk_count =
            u32::from_le_bytes(bytes[section_start..section_start + 4].try_into().unwrap());
        for chunk_ordinal in 0..chunk_count {
            let chunk_entry = section_start
                + usize::try_from(CHUNKED_SECTION_PREAMBLE_BYTE_LENGTH).unwrap()
                + usize::try_from(chunk_ordinal).unwrap()
                    * usize::try_from(TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH).unwrap();
            let chunk_offset = usize::try_from(u64::from_le_bytes(
                bytes[chunk_entry + 24..chunk_entry + 32]
                    .try_into()
                    .unwrap(),
            ))
            .unwrap();
            let chunk_length = usize::try_from(u64::from_le_bytes(
                bytes[chunk_entry + 32..chunk_entry + 40]
                    .try_into()
                    .unwrap(),
            ))
            .unwrap();
            let chunk_start = section_start + chunk_offset;
            let chunk_end = chunk_start + chunk_length;
            if (chunk_start..chunk_end).contains(&absolute_offset) {
                let digest = sha2::Sha256::digest(&bytes[chunk_start..chunk_end]);
                bytes[chunk_entry + 40..chunk_entry + 72].copy_from_slice(&digest);
                return;
            }
        }
    }
    panic!("offset {absolute_offset} is not inside a physical table chunk");
}

#[test]
fn conflict_reverse_closure_scratch_is_exact_bounded_and_not_retained() {
    let mut unit = full_spatial_portable_fixture_unit();
    let hir = crate::hir::build_hir(&unit).expect("full-spatial HIR");
    let mut mir = crate::mir::lower_to_mir(&unit, &hir).expect("full-spatial MIR");
    let plan = crate::lir::LirFreezePlan::analyze(&mir);

    assert_eq!(plan.conflict.zones, 1);
    assert_eq!(plan.conflict.streams, 2);
    assert_eq!(plan.conflict.passages, 2);
    assert_eq!(plan.conflict.zone_streams, 2);
    assert_eq!(plan.conflict.max_zone_streams, 2);

    let zone_ranges = mir
        .conflict_zones
        .iter()
        .map(|zone| zone.participant_streams)
        .collect::<Vec<_>>();
    let zone_streams = core::mem::take(&mut mir.conflict_zone_streams);
    for zone in &mut mir.conflict_zones {
        zone.participant_streams = crate::arena::TableRange::empty();
    }
    let without_reverse_closure = crate::lir::LirFreezePlan::analyze(&mir);
    let expected_reverse_membership_bytes = u64::try_from(
        core::mem::size_of::<laneflow_static_contract::ParticipantStreamOrdinal>() * 4,
    )
    .expect("small fixed test size");
    assert_eq!(
        plan.stage_scratch_bytes - without_reverse_closure.stage_scratch_bytes,
        expected_reverse_membership_bytes
    );
    assert_eq!(
        plan.stage_bytes - without_reverse_closure.stage_bytes,
        expected_reverse_membership_bytes
    );
    assert_eq!(
        plan.output_owned_bytes,
        without_reverse_closure.output_owned_bytes
    );

    let conflict_zones = core::mem::take(&mut mir.conflict_zones);
    let without_conflict_zones = crate::lir::LirFreezePlan::analyze(&mir);
    let expected_zone_scratch_bytes = u64::try_from(
        core::mem::size_of::<crate::ledger::BoundedVec<ParticipantStreamOrdinal>>()
            + core::mem::size_of::<Option<usize>>(),
    )
    .expect("small fixed test size");
    assert_eq!(
        without_reverse_closure.stage_scratch_bytes - without_conflict_zones.stage_scratch_bytes,
        expected_zone_scratch_bytes
    );
    mir.conflict_zones = conflict_zones;
    mir.conflict_zone_streams = zone_streams;
    for (zone, range) in mir.conflict_zones.iter_mut().zip(zone_ranges) {
        zone.participant_streams = range;
    }

    // 暂存计入存续总量：计划存续刚好够，差一单位即 fail closed。
    // 编译单元与 MIR 的存续由账本计入，本遍计划峰值叠加其上。
    let planned_live = unit.controlled_live_bytes + mir.controlled_live_bytes + plan.stage_bytes;
    let exact_live = u32::try_from(planned_live).expect("fixture live fits u32");
    unit.limits = fixture_profile().with_test_lir_limits(u32::MAX, exact_live);
    let frozen = crate::lir::freeze_lir(&unit, &mir)
        .expect("exact LIR live boundary")
        .lir;
    assert_eq!(frozen.controlled_live_bytes, plan.output_owned_bytes);
    let retained_without_scratch = plan.stage_bytes - plan.stage_scratch_bytes;
    assert_eq!(retained_without_scratch, plan.retained_bytes);

    unit.limits = fixture_profile().with_test_lir_limits(u32::MAX, exact_live - 1);
    let failure = match crate::lir::freeze_lir(&unit, &mir) {
        Ok(_) => panic!("one byte below LIR live budget must fail closed"),
        Err(diagnostics) => diagnostics,
    };
    assert!(failure.diagnostics().iter().any(|diagnostic| matches!(
        diagnostic.payload(),
        crate::DiagnosticPayload::CompileLimitExceeded {
            dimension: crate::CompileLimitDimension::CompilerControlledLiveBytes,
            limit,
            observed,
        } if *limit == planned_live - 1
            && *observed == planned_live
    )));
}

fn runtime_fixture_policy() -> SyntheticModule {
    use crate::{
        EntityReference, GateInterpretation, GateProhibition, OwnerQualifiedReference,
        PolicyGateRuleInput, PolicyInputSource, PolicyStreamRuleInput, RightOfWayPolicySetInput,
    };
    const SPATIAL: &str = "city/portable-full-spatial";
    const CONFLICT: &str = "city/portable-full-spatial-conflict";
    let mut builder =
        portable_fixture_builder("runtime-fixture-policy", "runtime-fixture-policy.document");
    builder
        .add_import(SPATIAL)
        .unwrap()
        .add_import(CONFLICT)
        .unwrap();
    let span = builder.policy_source_span();
    let source = PolicyInputSource {
        primary: &span,
        contributing: &[],
    };
    let gates: Vec<_> = [
        (
            "entry",
            SPATIAL,
            "gate-entry",
            &[][..],
            GateInterpretation::ProtectedGroup,
        ),
        (
            "release",
            SPATIAL,
            "gate-release",
            &[][..],
            GateInterpretation::ProtectedGroup,
        ),
        (
            "a",
            CONFLICT,
            "admission",
            &["conflict-junction", "conflict-movement-a", "path"][..],
            GateInterpretation::Uncontrolled,
        ),
        (
            "b",
            CONFLICT,
            "admission",
            &["conflict-junction", "conflict-movement-b", "path"][..],
            GateInterpretation::Uncontrolled,
        ),
    ]
    .iter()
    .map(
        |(key, namespace, gate, owners, interpretation)| PolicyGateRuleInput {
            rule_key: key,
            gate: OwnerQualifiedReference {
                target: EntityReference::imported(namespace, gate),
                owner_keys: owners,
            },
            participant_classes: None,
            interpretation: *interpretation,
            prohibition: GateProhibition::None,
            evidence_keys: &[],
            source,
            protected_phases: None,
            permissive_phases: None,
        },
    )
    .collect();
    let streams: Vec<_> = ["conflict-stream-a", "conflict-stream-b"]
        .iter()
        .map(|key| PolicyStreamRuleInput {
            rule_key: key,
            stream: OwnerQualifiedReference {
                target: EntityReference::imported(CONFLICT, key),
                owner_keys: &["conflict-junction"],
            },
            participant_classes: None,
            priority: 0,
            yield_to_streams: &[],
            gap_profile_key: None,
            evidence_keys: &[],
            source,
        })
        .collect();
    builder
        .add_right_of_way_policy_set(RightOfWayPolicySetInput {
            policy_set_key: "fixture-policy",
            regulation: RegulationIdentity {
                jurisdiction: "CN-test",
                version: "2026-01",
                source: Some("repository:runtime-fixture-1"),
            },
            evidence: &[],
            gap_profiles: &[],
            stream_rules: &streams,
            gate_rules: &gates,
            source,
        })
        .unwrap();
    builder.finish().unwrap()
}

fn full_spatial_profiles() -> crate::profile_set::CompiledProfileSet {
    crate::profile_set::compile_profile_set(
        "city/portable-full-spatial",
        &[VehicleProfileInput {
            vehicle_profile_key: "standard-car",
            participant_class: ParticipantClassReference::local("passenger-car"),
            geometry: crate::test_support::CAR_GEOMETRY,
            iidm: IidmVehicleProfileInput {
                length_meters: 4.5,
                desired_speed_meters_per_second: 13.75,
                min_gap_meters: 2.0,
                time_headway_seconds: 1.4,
                max_acceleration_meters_per_second_squared: 1.8,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 4.5,
            },
        }],
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap()
}

#[test]
fn runtime_full_spatial_policy_fixture_is_reproducible() {
    let output = Compiler::new()
        .compile(full_spatial_portable_fixture_unit_with_policy(true))
        .unwrap();
    let candidate = crate::emit_portable_candidate(
        &output,
        &crate::PortableEmissionProvenance::try_new("runtime-full-spatial-policy-1").unwrap(),
        laneflow_format::FormatLimits::HARD,
        crate::PortableDiffBase::Genesis,
    )
    .unwrap();
    let bytes = candidate.canonical_artifact().bytes();
    let path = format_derived_fixture_directory("lfca-world-policies").join("full-spatial.lfca");
    let profiles = full_spatial_profiles();
    if std::env::var_os("LANEFLOW_DUMP_FORMAT_DERIVED").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        std::fs::write(path.with_extension("lfps"), profiles.bytes()).unwrap();
        std::fs::write(path.with_extension("lfsm"), candidate.source_map().bytes()).unwrap();
        std::fs::write(
            path.with_extension("lfsd"),
            candidate.semantic_diff().bytes(),
        )
        .unwrap();
    } else {
        assert_eq!(
            profiles.bytes(),
            std::fs::read(path.with_extension("lfps")).unwrap()
        );
        laneflow_artifact_inspect::assert_portable_object_matches!(
            bytes,
            &std::fs::read(&path).unwrap(),
            "lfca-world-policies/full-spatial.lfca（format-derived --write 重生成）"
        );
        laneflow_artifact_inspect::assert_portable_object_matches!(
            candidate.source_map().bytes(),
            &std::fs::read(path.with_extension("lfsm")).unwrap(),
            "lfca-world-policies/full-spatial.lfsm（format-derived --write 重生成）"
        );
        laneflow_artifact_inspect::assert_portable_object_matches!(
            candidate.semantic_diff().bytes(),
            &std::fs::read(path.with_extension("lfsd")).unwrap(),
            "lfca-world-policies/full-spatial.lfsd（format-derived --write 重生成）"
        );
    }
}

#[track_caller]
fn assert_full_spatial_lfca(actual: &[u8], expected: &[u8]) {
    laneflow_artifact_inspect::assert_portable_object_matches!(
        actual,
        expected,
        "lfca-full-spatial/expected.lfca（format-derived --write 重生成）"
    );
}

#[track_caller]
fn assert_full_spatial_lfsm(actual: &[u8], expected: &[u8]) {
    laneflow_artifact_inspect::assert_portable_object_matches!(
        actual,
        expected,
        "lfca-full-spatial/expected.lfsm（format-derived --write 重生成）"
    );
}

#[track_caller]
fn assert_full_spatial_lfsd(actual: &[u8], expected: &[u8]) {
    laneflow_artifact_inspect::assert_portable_object_matches!(
        actual,
        expected,
        "lfca-full-spatial/expected.lfsd（format-derived --write 重生成）"
    );
}

#[test]
fn artifact_inspect_diff_locates_source_location_start_line_drift() {
    // #1421/#1424 回归：SyntheticModuleBuilder 的 #[track_caller] 声明把 Rust
    // 调用点行列记入来源位置。两份对象经正式编码路径生成且均通过预检，仅
    // add_lane_edge 的调用行不同；diff 必须定位到
    // SourceModules.SourceLocation[…].startLine，且 expected/旧 → actual/新
    // 方向正确。不更新任何检入 fixture。
    fn module_with_edge_at_upper_line() -> SyntheticModule {
        let mut builder = portable_fixture_builder("city/drift-e2e", "drift-e2e.document");
        builder
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "root",
                length_meters: 1.0,
                speed_limit_meters_per_second: 1.0,
                successors: &[],
            })
            .unwrap();
        builder.finish().unwrap()
    }
    fn module_with_edge_at_lower_line() -> SyntheticModule {
        // 与上者逐项同构；多出的注释行使 add_lane_edge 调用行下移，来源位置
        // 随之平移且区间关系保持合法。
        //
        //
        let mut builder = portable_fixture_builder("city/drift-e2e", "drift-e2e.document");
        builder
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: "root",
                length_meters: 1.0,
                speed_limit_meters_per_second: 1.0,
                successors: &[],
            })
            .unwrap();
        builder.finish().unwrap()
    }
    let emit_candidate = |module: SyntheticModule| {
        let output = Compiler::new().compile(unit([module])).unwrap();
        crate::emit_portable_candidate(
            &output,
            &crate::PortableEmissionProvenance::try_new("drift-e2e").unwrap(),
            laneflow_format::FormatLimits::HARD,
            crate::PortableDiffBase::Genesis,
        )
        .unwrap()
    };
    let old = emit_candidate(module_with_edge_at_upper_line());
    let new = emit_candidate(module_with_edge_at_lower_line());
    // 来源位置平移会同时渗入声明派生摘要与 LFSM 来源表；两份对象均通过预检。
    assert_ne!(old.source_map().bytes(), new.source_map().bytes());

    let report = laneflow_artifact_inspect::diff::diff_bytes(
        old.source_map().bytes(),
        new.source_map().bytes(),
        &laneflow_artifact_inspect::session::DisplayPolicy::default(),
        &laneflow_artifact_inspect::session::SessionConfig::hardened(),
    );
    assert!(!report.equal());
    let start_line_diff = report
        .fields
        .iter()
        .find(|diff| diff.path.field_name == "startLine")
        .expect("来源行号漂移必须定位到 SourceLocation.startLine");
    let (
        laneflow_artifact_inspect::diff::FieldSide::Present {
            value: old_value, ..
        },
        laneflow_artifact_inspect::diff::FieldSide::Present {
            value: new_value, ..
        },
    ) = (&start_line_diff.expected, &start_line_diff.actual)
    else {
        panic!("startLine 差异应为两侧存在：{start_line_diff:?}");
    };
    let (
        laneflow_artifact_inspect::value::ValueDisplay::U32(old_line),
        laneflow_artifact_inspect::value::ValueDisplay::U32(new_line),
    ) = (old_value, new_value)
    else {
        panic!("startLine 差异应为 U32 值：{start_line_diff:?}");
    };
    assert!(
        new_line > old_line,
        "方向必须 expected/旧 → actual/新：{old_line} → {new_line}"
    );
    assert_eq!(start_line_diff.path.table.name, "SourceLocation");
    assert_eq!(start_line_diff.path.section.name, "SourceModules");
}

#[test]
fn artifact_inspect_renders_every_frozen_portable_fixture_kind() {
    for (label, bytes) in [
        ("LFCA", FULL_SPATIAL_EXPECTED_LFCA),
        ("LFSM", FULL_SPATIAL_EXPECTED_LFSM),
        ("LFSD", FULL_SPATIAL_EXPECTED_LFSD),
    ] {
        let options = laneflow_artifact_inspect::inspect::InspectOptions::default();
        let policy = laneflow_artifact_inspect::session::DisplayPolicy::default();
        let report = laneflow_artifact_inspect::inspect::inspect(
            bytes,
            &options,
            &policy,
            &laneflow_artifact_inspect::session::SessionConfig::hardened(),
        )
        .unwrap_or_else(|error| panic!("{label} 检入 fixture 应通过检视：{error:?}"));
        let text = laneflow_artifact_inspect::render::render_inspect(&report, &options, &policy);
        assert!(text.contains(label), "{label} 摘要缺失：\n{text}");
        assert!(
            text.contains("check: 单对象结构与直接值域检查 PASS"),
            "{label} 检查行缺失：\n{text}"
        );
    }
}

// 保持固定向量的调用位置不随配置档构造器长度变化。
fn fixture_profile() -> CompileProfile {
    CompileProfile::single_network_10k_stable_entities()
}

mod capacity_unit;
pub(crate) use capacity_unit::all_capacity_dimensions_fixture_unit;

fn compile_proof_case(
    case: ProofCase,
) -> Result<crate::CompilationOutput, crate::DiagnosticBundle> {
    let limits = fixture_profile();
    let source = editing::RoadEditingSourceWriter::new(&limits)
        .write(proof_topology(&limits, None, None, None, case).finish()?)?;
    let mut builder = CompilationUnitBuilder::new(limits);
    builder.add_road_editing_module(
        editing::RoadEditingModuleInput::try_new(
            "portable-full-spatial-conflict.document",
            source.as_bytes(),
            None,
        )
        .unwrap(),
    )?;
    Compiler::new().compile(builder.build()?)
}

const TRACE_NETWORK: editing::NetworkVehicleDesign = editing::NetworkVehicleDesign {
    minimums: editing::VehicleMinimums {
        front_mm: 3_000,
        rear_mm: 500,
    },
    ..editing::NetworkVehicleDesign::PASSENGER
};

#[derive(Clone, Copy)]
struct TraceDesigns {
    entry_a: editing::DesignVehicle,
    exit_a: editing::DesignVehicle,
    path_b: editing::DesignVehicle,
}

struct DesignReadback {
    corridor: u32,
    section: u32,
    explicit: u32,
    a_first: bool,
    path_a: Vec<u32>,
    shared: Vec<u32>,
    path_length: u32,
    shared_length: u32,
}

fn read_design_trace(trace: TraceDesigns) -> DesignReadback {
    use laneflow_format::{
        FormatLimits, RegistryCheckedFieldValue, RegistryCheckedRowView, preflight_object_values,
    };
    use laneflow_static_contract::{EntityKind, PortableObjectKind};
    let output = compile_proof_case(ProofCase {
        trace_designs: Some(trace),
        ..Default::default()
    })
    .unwrap();
    let candidate = crate::emit_portable_candidate(
        &output,
        &crate::PortableEmissionProvenance::try_new("design-sources").unwrap(),
        FormatLimits::HARD,
        crate::PortableDiffBase::Genesis,
    )
    .unwrap();
    let bytes = candidate.source_map().bytes();
    let view = preflight_object_values(bytes, PortableObjectKind::SourceMap, FormatLimits::HARD)
        .unwrap()
        .registry_view();
    let modules = view.section(1).unwrap().table(0).unwrap();
    let locations = view.section(1).unwrap().table(2).unwrap();
    let stable = view.section(2).unwrap().table(0).unwrap();
    let number = |row: RegistryCheckedRowView<'_>, tag| {
        u32::from_le_bytes(
            row.field_by_tag(tag)
                .unwrap()
                .value_bytes()
                .try_into()
                .unwrap(),
        )
    };
    let record = |kind: EntityKind, key: &str| {
        stable
            .rows()
            .find(|row| {
                if row.field_by_tag(1).unwrap().value_bytes() != kind.code().to_le_bytes() {
                    return false;
                }
                let primary = locations.row(number(*row, 4)).unwrap();
                let tag = if kind == EntityKind::ManeuverPath {
                    13
                } else {
                    15
                };
                primary.field_by_tag(tag).unwrap().value_bytes() == key.as_bytes()
            })
            .unwrap_or_else(|| panic!("missing {kind:?} {key}"))
    };
    let sources = |row: RegistryCheckedRowView<'_>| {
        let RegistryCheckedFieldValue::OrdinalVectorU32(list) =
            row.field_by_tag(6).unwrap().value().unwrap()
        else {
            panic!("design locations")
        };
        (0..list.len())
            .map(|i| list.get(i).unwrap())
            .collect::<Vec<_>>()
    };
    let default = number(modules.row(0).unwrap(), 13);
    let corridor = number(
        record(EntityKind::RoadCorridor, "conflict-corridor-entry-a"),
        4,
    );
    let section = number(
        record(EntityKind::RoadSection, "conflict-section-exit-a"),
        4,
    );
    let a = record(EntityKind::ManeuverPath, "conflict-movement-a");
    let b = record(EntityKind::ManeuverPath, "conflict-movement-b");
    let explicit = number(b, 4);
    assert_eq!(
        sources(record(EntityKind::LaneEdge, "conflict-entry-b")),
        [default; 4]
    );
    let entry = record(EntityKind::LaneEdge, "conflict-entry-a");
    let exit = record(EntityKind::LaneEdge, "conflict-exit-a");
    assert_eq!(sources(entry), [corridor; 4]);
    assert_eq!(sources(exit), [section; 4]);
    assert_eq!(sources(b), [explicit; 4]);
    let shared = record(EntityKind::LaneEdge, "conflict-internal-a");
    let entities = preflight_object_values(
        candidate.canonical_artifact().bytes(),
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .unwrap()
    .registry_view()
    .section(2)
    .unwrap();
    let edge_length = |source| {
        number(
            entities.table(3).unwrap().row(number(source, 3)).unwrap(),
            9,
        )
    };
    let path_length = |source| {
        number(
            entities.table(6).unwrap().row(number(source, 3)).unwrap(),
            10,
        )
    };
    assert_eq!(edge_length(entry), trace.entry_a.length_mm);
    assert_eq!(edge_length(exit), trace.exit_a.length_mm);
    assert_eq!(path_length(b), trace.path_b.length_mm);
    // 最后一项也必须是有效位置，包括联合推导时追加的后悬来源。
    let mut invalid = bytes.to_vec();
    let list = shared.field_by_tag(6).unwrap().value_bytes();
    let start = list.as_ptr() as usize - bytes.as_ptr() as usize + list.len() - 4;
    invalid[start..start + 4].copy_from_slice(&locations.row_count().to_le_bytes());
    refresh_portable_chunk_digest_containing(&mut invalid, PortableObjectKind::SourceMap, start);
    laneflow_format::preflight_object_registry(
        &invalid,
        PortableObjectKind::SourceMap,
        FormatLimits::HARD,
    )
    .unwrap();
    assert!(
        preflight_object_values(&invalid, PortableObjectKind::SourceMap, FormatLimits::HARD)
            .is_err()
    );
    DesignReadback {
        corridor,
        section,
        explicit,
        a_first: number(a, 3) < number(b, 3),
        path_a: sources(a),
        shared: sources(shared),
        path_length: path_length(a),
        shared_length: edge_length(shared),
    }
}

#[test]
fn emitted_design_locations_trace_inherited_minima_and_shared_internal_maxima() {
    let default = editing::NetworkVehicleDesign::PASSENGER.default_vehicle;
    let trace = read_design_trace(TraceDesigns {
        entry_a: editing::DesignVehicle {
            width_mm: 1_900,
            ..default
        },
        exit_a: editing::DesignVehicle {
            front_mm: 3_800,
            ..default
        },
        path_b: editing::DesignVehicle {
            width_mm: 1_800,
            front_mm: 3_950,
            length_mm: 4_900,
            ..default
        },
    });
    let (entry, exit, b) = (trace.corridor, trace.section, trace.explicit);
    assert_eq!(trace.path_a, [entry, exit, entry, entry]);
    let rear = if trace.a_first { entry } else { b };
    assert_eq!(trace.shared, [entry, b, rear, entry]);
}

fn joint_length_designs() -> TraceDesigns {
    TraceDesigns {
        entry_a: editing::DesignVehicle {
            width_mm: 1_900,
            front_mm: 4_000,
            rear_mm: 1_500,
            length_mm: 5_500,
        },
        exit_a: editing::DesignVehicle {
            width_mm: 1_900,
            front_mm: 4_500,
            rear_mm: 1_000,
            length_mm: 5_500,
        },
        path_b: editing::DesignVehicle {
            width_mm: 1_800,
            front_mm: 3_950,
            rear_mm: 1_500,
            length_mm: 4_900,
        },
    }
}

#[test]
fn emitted_design_locations_keep_both_length_sources_from_the_winning_path() {
    let mut designs = joint_length_designs();
    let trace = read_design_trace(designs);
    let (entry, exit, b) = (trace.corridor, trace.section, trace.explicit);
    assert_eq!((trace.path_length, trace.shared_length), (5_000, 5_000));
    assert_eq!(trace.path_a, [entry, entry, exit, entry, exit]);
    // 共享边的后悬由 B 决定，但总长仍须使用 A 的前伸和后悬。
    assert_eq!(trace.shared, [entry, entry, b, entry, exit]);

    std::mem::swap(&mut designs.entry_a, &mut designs.exit_a);
    let trace = read_design_trace(designs);
    let (entry, exit, b) = (trace.corridor, trace.section, trace.explicit);
    assert_eq!(trace.path_a, [entry, exit, entry, exit, entry]);
    assert_eq!(trace.shared, [entry, exit, b, exit, entry]);
}

#[test]
fn emitted_design_locations_prefer_matching_endpoint_lengths() {
    let mut designs = joint_length_designs();
    // 分量和恰等于出口总长时采用该直接声明。两端再并列时取进口。
    designs.exit_a.length_mm = 5_000;
    let trace = read_design_trace(designs);
    let (entry, exit) = (trace.corridor, trace.section);
    assert_eq!(trace.path_a, [entry, entry, exit, exit]);
    assert_eq!(trace.shared, [entry, entry, trace.explicit, exit]);
    designs.entry_a.length_mm = 5_000;
    let trace = read_design_trace(designs);
    let (entry, exit) = (trace.corridor, trace.section);
    assert_eq!(trace.path_a, [entry, entry, exit, entry]);
    assert_eq!(trace.shared, [entry, entry, trace.explicit, entry]);
}

#[test]
fn emitted_design_locations_select_a_whole_length_source_on_shared_edges() {
    let mut designs = joint_length_designs();
    designs.path_b.length_mm = 5_000;
    let trace = read_design_trace(designs);
    let (entry, exit, b) = (trace.corridor, trace.section, trace.explicit);
    assert_eq!((trace.path_length, trace.shared_length), (5_000, 5_000));
    if trace.a_first {
        assert_eq!(trace.shared, [entry, entry, b, entry, exit]);
    } else {
        assert_eq!(trace.shared, [entry, entry, b, b]);
    }

    // A 仍是联合推导，但比 B 短 1 mm。共享边须只指向 B 的直接声明。
    designs.exit_a.rear_mm -= 1;
    designs.exit_a.length_mm -= 1;
    let trace = read_design_trace(designs);
    let (entry, exit, b) = (trace.corridor, trace.section, trace.explicit);
    assert_eq!((trace.path_length, trace.shared_length), (4_999, 5_000));
    assert_eq!(trace.path_a, [entry, entry, exit, entry, exit]);
    assert_eq!(trace.shared, [entry, entry, b, b]);
}

#[test]
fn conflict_gate_clearance_accepts_equality_and_reports_a_one_millimetre_shortfall() {
    let case = |mm| ProofCase {
        gate_clearance: Some(mm),
        ..Default::default()
    };
    compile_proof_case(case(3000)).unwrap();
    let Err(error) = compile_proof_case(case(3001)) else {
        panic!("insufficient clearance")
    };
    assert!(format!("{error:?}").contains("missing=1 mm"), "{error:?}");
}

#[test]
fn omitted_pair_is_bound_to_the_rectangles_actually_proved() {
    let limits = fixture_profile();
    let c = editing::DesignVehicle {
        width_mm: 1600,
        ..editing::NetworkVehicleDesign::PASSENGER.default_vehicle
    };
    let case = |proof, design, a_width| ProofCase {
        unprotected_x: Some(50.0),
        parallel_c: Some(design),
        tool_path_width: Some(a_width),
        tool: true,
        proof: Some(proof),
        ..Default::default()
    };
    let pending = editing::PassageProof::pending("test-tool-v1", 1).unwrap();
    let mut source = editing::RoadEditingSourceWriter::new(&limits)
        .write(
            proof_topology(&limits, None, None, None, case(pending, c, 1900))
                .finish()
                .unwrap(),
        )
        .unwrap();
    let binding = source
        .bind_verified_passages("portable-full-spatial-conflict.document", &limits)
        .unwrap();
    let proof = editing::PassageProof::try_new("test-tool-v1", 1, binding).unwrap();
    // A 的工具记录已覆盖 2 m，仍在范围内的放宽、收紧和仅改总长均可复用。
    for width in [1800, 1900, 2000] {
        compile_proof_case(case(proof.clone(), c, width)).unwrap();
    }
    compile_proof_case(case(
        proof.clone(),
        editing::DesignVehicle {
            length_mm: 4999,
            ..c
        },
        1900,
    ))
    .unwrap();
    // C 与 A 平行，相距 1.9 m。半宽之和由 1.8 增至 2 m 时，不能复用原分离结论。
    for changed in [
        editing::DesignVehicle {
            width_mm: 2000,
            ..c
        },
        editing::DesignVehicle {
            front_mm: 3999,
            ..c
        },
        editing::DesignVehicle { rear_mm: 1499, ..c },
    ] {
        let Err(error) = compile_proof_case(case(proof.clone(), changed, 2000)) else {
            panic!("unprotected path changed but retained the old proof");
        };
        assert!(
            format!("{error:?}").contains("moduleHeader.passageProof"),
            "{error:?}"
        );
    }
}

#[test]
fn short_passage_identifies_path_zone_and_bound() {
    let Err(error) = compile_proof_case(ProofCase {
        short_width: true,
        ..Default::default()
    }) else {
        panic!("undersized passage accepted");
    };
    let diagnostic = &error.diagnostics()[0];
    let crate::DiagnosticPayload::InvalidRoadEditingInput {
        violation:
            crate::RoadEditingInputViolation::InsufficientPassageCoverage {
                path,
                zone,
                violation,
            },
        ..
    } = diagnostic.payload()
    else {
        panic!("{diagnostic:?}")
    };
    assert_eq!(diagnostic.stable_key(), Some("conflict-stream-b"));
    let expected = compile_proof_case(ProofCase {
        tool_path_width: Some(1900),
        ..Default::default()
    })
    .unwrap();
    let lir = expected.lir().unit();
    let b = lir
        .maneuver_paths
        .iter()
        .find(|p| p.design_vehicle.width_mm == 2000)
        .unwrap();
    assert_eq!(*path, b.stable_id);
    assert_eq!(*zone, lir.conflict_zones[0].stable_id);
    assert_eq!(
        violation.field,
        laneflow_static_contract::DimensionField::Width
    );
    assert_eq!((violation.actual_mm, violation.bound_mm), (2000, 1999));
}

#[test]
fn passage_proof_replays_from_lfre_and_rejects_stale_bindings() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    const REPLAY: &str = "LANEFLOW_TEST_REPLAY_PASSAGES";
    if std::env::var_os(REPLAY).is_some() {
        // 子进程只接收 LFRE，用相同的编译参数重建所有表和证明。
        let mut bytes = Vec::new();
        std::io::stdin().lock().read_to_end(&mut bytes).unwrap();
        let mut builder = CompilationUnitBuilder::new(fixture_profile());
        builder
            .add_road_editing_module(
                editing::RoadEditingModuleInput::try_new(
                    "portable-full-spatial-conflict.document",
                    &bytes,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        let output = Compiler::new().compile(builder.build().unwrap()).unwrap();
        let binding = output.lir().passage_proof_binding("test-tool-v1", 1);
        println!("replayed binding {binding:?}");
        return;
    }
    let compile = compile_proof_case;
    let pending = || ProofCase {
        unprotected_x: Some(50.0),
        tool: true,
        proof: Some(editing::PassageProof::pending("test-tool-v1", 1).unwrap()),
        ..Default::default()
    };
    assert!(compile(pending()).is_err());
    let limits = fixture_profile();
    let mut buffer = editing::RoadEditingSourceWriter::new(&limits)
        .write(
            proof_topology(&limits, None, None, None, pending())
                .finish()
                .unwrap(),
        )
        .unwrap();
    let binding = buffer
        .bind_verified_passages("portable-full-spatial-conflict.document", &limits)
        .unwrap();
    assert!(
        buffer
            .bind_verified_passages("portable-full-spatial-conflict.document", &limits)
            .is_err()
    );
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "compiler::portable_fixture_tests::passage_proof_replays_from_lfre_and_rejects_stale_bindings", "--nocapture"])
        .env(REPLAY, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(buffer.as_bytes())
        .unwrap();
    let replay = child.wait_with_output().unwrap();
    let report = String::from_utf8_lossy(&replay.stdout);
    assert!(
        replay.status.success() && report.contains(&format!("replayed binding {binding:?}")),
        "{report}"
    );
    let proof = editing::PassageProof::try_new("test-tool-v1", 1, binding).unwrap();
    let valid = || ProofCase {
        unprotected_x: Some(50.0),
        tool: true,
        proof: Some(proof.clone()),
        ..Default::default()
    };
    assert!(
        compile(ProofCase {
            tool: true,
            ..Default::default()
        })
        .is_err()
    );
    assert_eq!(
        compile(valid())
            .unwrap()
            .lir()
            .passage_proof_binding("test-tool-v1", 1),
        binding
    );
    for changed in [
        ProofCase {
            proof: Some(editing::PassageProof::try_new("test-tool-v1", 2, binding).unwrap()),
            ..valid()
        },
        // 仅平移未登记通行段的 C，使其垂直穿过 A 与 B，旧记录不能沿用。
        ProofCase {
            unprotected_x: Some(14.0),
            ..valid()
        },
        ProofCase {
            longer_exit: true,
            ..valid()
        },
        ProofCase {
            wider: true,
            ..valid()
        },
        ProofCase {
            move_gate: true,
            ..valid()
        },
        ProofCase {
            earlier_clear: true,
            ..valid()
        },
    ] {
        let Err(diagnostics) = compile(changed) else {
            panic!("stale proof accepted")
        };
        assert!(
            format!("{diagnostics:?}").contains("moduleHeader.passageProof"),
            "{diagnostics:?}"
        );
    }
}

mod vehicle_fit;
