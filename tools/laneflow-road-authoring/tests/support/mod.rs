use std::num::NonZeroU64;

use laneflow_compiler::{
    CompileProfile, GeometryAccuracyProfile, GeometryDirectionProfile, PortableEmissionProvenance,
    PortablePublicationProvenance, PortablePublisherKind, road_editing::*,
};
use laneflow_format::FormatLimits;
use laneflow_passability::*;
use laneflow_road_authoring::BuildOptions;
use laneflow_static_contract::RoadCorridorOrdinal;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    vehicle::*,
};

/// 通过真实写入器生成带两端延续的三边道路，中间 40 米可作完整经过。
pub fn source(speed: f64) -> OwnedRoadEditingSourceBuffer {
    source_with(speed, |_| {})
}

pub fn source_with(
    speed: f64,
    extra: impl FnOnce(&mut RoadEditingSourceModuleBuilder<'_>),
) -> OwnedRoadEditingSourceBuffer {
    use RoadEditingDeclaration as D;
    let profile = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        NetworkVehicleDesign::PASSENGER,
        "city",
        "main",
        vec![],
        RoadEditingProvenance::direct("road-authoring").unwrap(),
    )
    .unwrap();
    let mut module = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &profile,
    )
    .unwrap();
    let point = |z| RoadEditingPoint3::try_new(0., 0., z).unwrap();
    module
        .add_declaration(D::CanonicalFrame(
            CanonicalFrameInput::try_new("frame").unwrap(),
        ))
        .unwrap();
    module
        .add_alignment(
            RoadAlignmentInput::try_new(
                "axis",
                CanonicalFrameReference::local("frame").unwrap(),
                RoadEditingCurveProgram::try_new(
                    point(-30.),
                    vec![RoadEditingCurveSegment::line(point(30.))],
                )
                .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let section = RoadSectionReference::owner_scoped(vec!["road".into()], "section").unwrap();
    let lane = AuthoringLaneReference::owner_scoped(vec!["road".into(), "section".into()], "lane")
        .unwrap();
    let edges = ["entry", "middle", "exit"].map(|name| LaneEdgeReference::local(name).unwrap());
    for (i, name) in ["entry", "middle", "exit"].into_iter().enumerate() {
        let next = edges.get(i + 1).cloned().into_iter().collect();
        module
            .add_declaration(D::LaneEdge(
                LaneEdgeInput::try_new(name, speed, next, None).unwrap(),
            ))
            .unwrap();
    }
    for declaration in [
        D::RoadCorridor(
            RoadCorridorInput::try_new(
                "road",
                RoadAlignmentReference::try_new("axis").unwrap(),
                0.,
                RoadEditingStationEnd::AlignmentEnd,
                section.clone(),
                lane.clone(),
                vec![RoadEditingCorridorElement::RoadSection(section.clone())],
            )
            .unwrap()
            .with_cross_section(CrossSectionCoverage::Complete, vec![]),
        ),
        D::RoadSection(
            RoadSectionInput::try_new(
                "section",
                "motorLane",
                vec![lane],
                RoadCorridorReference::local("road").unwrap(),
            )
            .unwrap(),
        ),
        D::AuthoringLane(
            AuthoringLaneInput::try_new(
                "lane",
                edges[0].clone(),
                RoadEditingLaneDirection::Forward,
                LinearWidthProfile::try_new(8., 8.).unwrap(),
                None,
                section,
            )
            .unwrap()
            .with_edge_chain(edges.into(), vec![10., 50.])
            .unwrap()
            .with_wheel_support(Some(true)),
        ),
    ] {
        module.add_declaration(declaration).unwrap();
    }
    extra(&mut module);
    RoadEditingSourceWriter::new(&profile)
        .write(module.finish().unwrap())
        .unwrap()
}

pub fn modules(bytes: &[u8]) -> [RoadEditingModuleInput<'_>; 1] {
    [RoadEditingModuleInput::try_new("main", bytes, None).unwrap()]
}

pub fn options(provenance: &PortableEmissionProvenance) -> BuildOptions<'_> {
    BuildOptions {
        profile: CompileProfile::single_network_10k_stable_entities(),
        provenance,
        format: FormatLimits::HARD,
        network: SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(128 << 20, 64 << 20),
        ),
    }
}

pub fn publisher() -> PortablePublicationProvenance {
    PortablePublicationProvenance::new(PortablePublisherKind::LocalTool, "authoring", None, None)
}

pub fn trial(network: &SharedNetworkRevision) -> Trial<'_> {
    on_road(network, RoadCorridorOrdinal::try_from_usize(0).unwrap())
}

pub fn on_road(network: &SharedNetworkRevision, corridor: RoadCorridorOrdinal) -> Trial<'_> {
    let relations = network.traffic().relations();
    let laneflow_static_network::CorridorElement::RoadSection(section) =
        relations.corridor_elements(corridor).unwrap()[0]
    else {
        panic!("missing section")
    };
    let frame = network.station_mapping().surface_spans(corridor)[0].frame;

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
            station_window_mm: [0, 60_000],
            traversable_lanes: relations.section_lanes(section).unwrap(),
            axles: AxleDimensions {
                wheelbase_m: 6.,
                half_track_m: 0.8,
                reference_height_m: 0.55,
            },
            trace: RearAxleTrace::Corridor(CorridorTrace {
                stations_mm: [10_000, 50_000],
                from_m: [0.; 2],
                to_m: [0.; 2],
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

pub struct Plan<'a> {
    pub trials: Vec<Trial<'a>>,
    pub fleet: Vec<Target>,
    visit: [Visit; 1],
}

impl<'a> Plan<'a> {
    pub fn new(network: &'a SharedNetworkRevision, trials: Vec<Trial<'a>>) -> Self {
        let fleet = trials
            .iter()
            .map(|t| Target {
                model: t.key.model,
                load: t.key.load,
                source: t.source,
            })
            .collect();
        let lane = trials[0].track.traversable_lanes[0];
        let edge = network
            .traffic()
            .relations()
            .authoring_edge_chain(lane)
            .unwrap()[1];
        Self {
            trials,
            fleet,
            visit: [Visit {
                edge,
                travel_mm: [0, 40_000],
                incoming: None,
            }],
        }
    }

    pub fn journeys(&self) -> Vec<Journey<'_>> {
        self.trials
            .iter()
            .map(|t| Journey {
                key: t.key,
                visits: &self.visit,
            })
            .collect()
    }

    pub fn full<'p>(&'p self, journeys: &'p [Journey<'p>]) -> FullNetwork<'p> {
        FullNetwork {
            revision: self.trials[0].track.revision,
            fleet: &self.fleet,
            trials: &self.trials,
            journeys,
            required: &[],
        }
    }
}

pub fn exclusions<'a>(report: &'a Report<'_>) -> Vec<GapExclusion<'a>> {
    report
        .coverage()
        .iter()
        .filter(|row| row.is_gap())
        .map(|row| GapExclusion {
            row,
            rule_version: NonZeroU64::MIN,
            reason: "本次仅验中段，两端只作延续",
        })
        .collect()
}
