use std::num::NonZeroU64;
use std::sync::Arc;

use laneflow_compiler::road_editing::*;
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_post_emission_bundle};
use laneflow_passability::*;
use laneflow_static_contract::RoadCorridorOrdinal;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision, vehicle::*,
};

/// 一条全宽可支承车道。曲线经来源写入、编译、发射、成套检查，再从该制品建网。
pub fn road(curvature: f64, grade: f64, spatial: SpatialBuildOption) -> Arc<SharedNetworkRevision> {
    road_with_cuts(curvature, grade, spatial, &[], false)
}

pub fn road_with_cuts(
    curvature: f64,
    grade: f64,
    spatial: SpatialBuildOption,
    cuts: &[f64],
    reverse: bool,
) -> Arc<SharedNetworkRevision> {
    // y = curvature * z² / 2000 + grade * z。在前后端各保留至少 20 米延续。
    let p = |z: f64, y: f64| RoadEditingPoint3::try_new(0., curvature * y + grade * z, z).unwrap();
    let curve = RoadEditingCurveProgram::try_new(
        p(-30., 0.45),
        vec![RoadEditingCurveSegment::cubic_bezier(
            p(-10., -0.15),
            p(10., -0.15),
            p(30., 0.45),
        )],
    )
    .unwrap();
    curve_road(curve, spatial, cuts, reverse, false)
}

pub fn curve_road(
    curve: RoadEditingCurveProgram,
    spatial: SpatialBuildOption,
    cuts: &[f64],
    reverse: bool,
    two_lanes: bool,
) -> Arc<SharedNetworkRevision> {
    let profile = CompileProfile::single_network_1m_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        NetworkVehicleDesign::PASSENGER,
        "city",
        "native",
        vec![],
        RoadEditingProvenance::direct("passability").unwrap(),
    )
    .unwrap();
    let mut module = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &profile,
    )
    .unwrap();
    module
        .add_declaration(RoadEditingDeclaration::CanonicalFrame(
            CanonicalFrameInput::try_new("frame").unwrap(),
        ))
        .unwrap();
    module
        .add_alignment(
            RoadAlignmentInput::try_new(
                "road",
                CanonicalFrameReference::local("frame").unwrap(),
                curve,
            )
            .unwrap(),
        )
        .unwrap();
    let section = RoadSectionReference::owner_scoped(vec!["part".into()], "section").unwrap();
    let lane =
        AuthoringLaneReference::owner_scoped(vec!["part".into(), "section".into()], "through")
            .unwrap();
    let mut lanes = vec![lane.clone()];
    let width = if two_lanes { 3.5 } else { 8. };
    if two_lanes {
        let beside =
            AuthoringLaneReference::owner_scoped(vec!["part".into(), "section".into()], "beside")
                .unwrap();
        lanes.push(beside);
        module
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("adjacent", 10., vec![], None).unwrap(),
            ))
            .unwrap();
        module
            .add_declaration(RoadEditingDeclaration::AuthoringLane(
                AuthoringLaneInput::try_new(
                    "beside",
                    LaneEdgeReference::local("adjacent").unwrap(),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(width, width).unwrap(),
                    None,
                    section.clone(),
                )
                .unwrap()
                .with_wheel_support(Some(true)),
            ))
            .unwrap();
    }
    let mut elements = vec![RoadEditingCorridorElement::RoadSection(section.clone())];
    let mut reference_section = section.clone();
    let reference = if reverse {
        reference_section =
            RoadSectionReference::owner_scoped(vec!["part".into()], "other").unwrap();
        elements.push(RoadEditingCorridorElement::RoadSection(
            reference_section.clone(),
        ));
        let forward =
            AuthoringLaneReference::owner_scoped(vec!["part".into(), "other".into()], "forward")
                .unwrap();
        module
            .add_declaration(RoadEditingDeclaration::RoadSection(
                RoadSectionInput::try_new(
                    "other",
                    "motorLane",
                    vec![forward.clone()],
                    RoadCorridorReference::local("part").unwrap(),
                )
                .unwrap(),
            ))
            .unwrap();
        module
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new("reference", 10., vec![], None).unwrap(),
            ))
            .unwrap();
        module
            .add_declaration(RoadEditingDeclaration::AuthoringLane(
                AuthoringLaneInput::try_new(
                    "forward",
                    LaneEdgeReference::local("reference").unwrap(),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(8., 8.).unwrap(),
                    None,
                    reference_section.clone(),
                )
                .unwrap()
                .with_wheel_support(Some(true)),
            ))
            .unwrap();
        forward
    } else {
        lane.clone()
    };
    let corridor = RoadCorridorInput::try_new(
        "part",
        RoadAlignmentReference::try_new("road").unwrap(),
        0.,
        RoadEditingStationEnd::AlignmentEnd,
        reference_section,
        reference,
        elements,
    )
    .unwrap()
    .with_cross_section(CrossSectionCoverage::Complete, vec![]);
    let mut edges = Vec::new();
    for i in 0..=cuts.len() {
        let name = format!("edge-{i}");
        let next = if i < cuts.len() {
            vec![LaneEdgeReference::local(format!("edge-{}", i + 1)).unwrap()]
        } else {
            vec![]
        };
        module
            .add_declaration(RoadEditingDeclaration::LaneEdge(
                LaneEdgeInput::try_new(&name, 10., next, None).unwrap(),
            ))
            .unwrap();
        edges.push(LaneEdgeReference::local(name).unwrap());
    }
    for declaration in [
        RoadEditingDeclaration::RoadCorridor(corridor),
        RoadEditingDeclaration::RoadSection(
            RoadSectionInput::try_new(
                "section",
                "motorLane",
                lanes,
                RoadCorridorReference::local("part").unwrap(),
            )
            .unwrap(),
        ),
        RoadEditingDeclaration::AuthoringLane(
            AuthoringLaneInput::try_new(
                "through",
                edges[0].clone(),
                if reverse {
                    RoadEditingLaneDirection::Backward
                } else {
                    RoadEditingLaneDirection::Forward
                },
                LinearWidthProfile::try_new(width, width).unwrap(),
                None,
                section,
            )
            .unwrap()
            .with_edge_chain(
                edges,
                if reverse {
                    cuts.iter().copied().rev().collect()
                } else {
                    cuts.to_vec()
                },
            )
            .unwrap()
            .with_wheel_support(Some(true)),
        ),
    ] {
        module.add_declaration(declaration).unwrap();
    }
    let source = RoadEditingSourceWriter::new(&profile)
        .write(module.finish().unwrap())
        .unwrap();
    let mut unit = CompilationUnitBuilder::new(profile);
    unit.add_road_editing_module(
        RoadEditingModuleInput::try_new("native", source.as_bytes(), None).unwrap(),
    )
    .unwrap();
    build(unit, spatial)
}

pub fn build(
    unit: CompilationUnitBuilder,
    spatial: SpatialBuildOption,
) -> Arc<SharedNetworkRevision> {
    let compiled = Compiler::new().compile(unit.build().unwrap()).unwrap();
    let product = emit_portable_candidate(
        &compiled,
        &PortableEmissionProvenance::try_new("passability").unwrap(),
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .unwrap();
    let checked = check_post_emission_bundle(
        product.canonical_artifact().bytes(),
        product.source_map().bytes(),
        product.semantic_diff().bytes(),
        product.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .unwrap();
    build_shared_network_revision(
        checked.canonical_network_input(),
        SharedNetworkBuildOptions::new(
            spatial,
            SharedNetworkBuildLimits::new(512 << 20, 128 << 20),
        ),
    )
    .unwrap()
}

pub fn trial(network: &SharedNetworkRevision) -> Trial<'_> {
    on_corridor(network, RoadCorridorOrdinal::try_from_usize(0).unwrap())
}

pub fn on_corridor(network: &SharedNetworkRevision, corridor: RoadCorridorOrdinal) -> Trial<'_> {
    let relations = network.traffic().relations();
    let laneflow_static_network::CorridorElement::RoadSection(section) =
        relations.corridor_elements(corridor).unwrap()[0]
    else {
        panic!("missing section")
    };
    let frame = network.station_mapping().surface_spans(corridor)[0].frame;
    let end = network
        .station_mapping()
        .corridor_domain(corridor)
        .unwrap()
        .length_mm();
    let revision = network.network_revision();
    Trial {
        basis: VehicleBasis::Declared,
        key: Key {
            journey: 1,
            model: 1,
            load: 1,
        },
        source: NonZeroU64::MIN,
        track: TrackQuery {
            revision,
            corridor,
            frame,
            station_window_mm: [0, end],
            traversable_lanes: relations.section_lanes(section).unwrap(),
            axles: AxleDimensions {
                wheelbase_m: 6.,
                half_track_m: 0.8,
                reference_height_m: 0.55,
            },
            trace: RearAxleTrace::Line(RearAxleLine {
                start_xz_m: [0., -3.],
                heading_xz: [0., 1.],
                length_mm: 0,
            }),
        },
        steering: SteeringLimits {
            max_angle_rad: 0.6,
            max_rate_rad_s: 0.2,
            speed_m_s: 10.,
        },
        body: BodyEnvelope {
            rear_overhang_m: 0.75,
            front_from_rear_m: 6.8,
            half_width_m: 1.1,
            heights_m: [-0.55, 1.5],
        },
        wheels: [Travel {
            zero_m: [0.55; 2],
            compression_m: 0.1,
            droop_m: 0.1,
        }; 4],
        coupling: Coupling::IndependentAxles {
            front_m: 0.05,
            rear_m: 0.05,
        },
        underside_m: [[-0.35; 2]; 3],
        surroundings: Some(ClearVolume {
            source: NonZeroU64::MIN,
            revision,
            frame,
            interior_m: [[-50., 50.]; 3],
        }),
        strategy: Strategy::FixedReference,
        limits: Limits::MAX,
    }
}

pub fn active() -> ActiveBody<'static> {
    ActiveBody {
        source: NonZeroU64::MIN,
        model: 1,
        load: 1,
        speed_m_s: [0., 15.],
        domain: [[0., 0.01], [0.; 2], [0.; 2]],
        rates: [0.01, 0., 0.],
        entry: [[0., 0.01], [0.; 2], [0.; 2]],
        exit: [[0., 0.01], [0.; 2], [0.; 2]],
        modes: Modes::Single,
        protected: Some(BodyEnvelope {
            rear_overhang_m: 0.9,
            front_from_rear_m: 7.,
            half_width_m: 1.2,
            heights_m: [-0.7, 1.7],
        }),
    }
}
