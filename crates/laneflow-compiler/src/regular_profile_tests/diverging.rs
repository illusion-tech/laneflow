//! 分流邻接关系行数的容量资格：一万个稳定实体内，每个分流点有三条分支的登记负载。

use super::candidate_limits;
use super::workload::CANDIDATE_OPERATION_BYTES;
use crate::test_support::CAR_GEOMETRY;
use crate::{
    CanonicalFrameInput, CanonicalPoint3F32Input, CompilationOutput, CompilationUnitBuilder,
    CompileLimitDimension, Compiler, IidmVehicleProfileInput, LaneEdgeGeometryInput, LaneEdgeInput,
    LaneEdgeReference, ParticipantClassInput, ParticipantClassReference, PortableDiffBase,
    PortableEmissionProvenance, PortablePublicationCandidate, SourceModuleHeader,
    SourceModuleHeaderInput, SyntheticModuleBuilder, VehicleProfileInput, check_portable_candidate,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, preflight_object_values};
use laneflow_static_contract::{CanonicalNetworkDimension, PortableObjectKind};

const FORKS: u64 = 2_499;
/// 三条分支两两成对，每对两个方向。
const ROWS: u64 = FORKS * 6;
/// 每个分流点四条边，另有参与者类别、车型与坐标系各一个。
const STABLE_ENTITIES: u64 = FORKS * 4 + 3;

fn compile(namespace: &str, limits: &crate::CompileProfile) -> CompilationOutput {
    let header = SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: crate::road_editing::NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: namespace,
            source_document_key: &format!("{namespace}.document"),
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [0x11; 32],
            frontend_options_digest: [0x22; 32],
            random_seed: None,
            provenance: "repository:laneflow",
        },
        limits,
    )
    .unwrap();
    let mut module = SyntheticModuleBuilder::new(header, limits).unwrap();
    module
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road",
            extends: None,
        })
        .unwrap()
        .add_vehicle_profile(VehicleProfileInput {
            geometry: CAR_GEOMETRY,
            vehicle_profile_key: "car",
            participant_class: ParticipantClassReference::local("road"),
            iidm: IidmVehicleProfileInput {
                length_meters: 4.5,
                desired_speed_meters_per_second: 13.75,
                min_gap_meters: 2.0,
                time_headway_seconds: 1.4,
                max_acceleration_meters_per_second_squared: 1.8,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 4.5,
            },
        })
        .unwrap();
    let mut edges = Vec::new();
    for fork in 0..FORKS {
        // 排成网格，坐标不超出单个坐标系的范围。
        let (x, z) = ((fork % 50) as f32 * 60.0, (fork / 50) as f32 * 40.0);
        let entry = format!("fork-{fork}");
        let branches = [("left", 10.0), ("through", 0.0), ("right", -10.0)]
            .map(|(name, offset)| (format!("{entry}-{name}"), offset));
        let successors = branches
            .each_ref()
            .map(|(key, _)| LaneEdgeReference::local(key));
        module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: &entry,
                length_meters: 20.0,
                speed_limit_meters_per_second: 10.0,
                successors: &successors,
            })
            .unwrap();
        for (key, offset) in &branches {
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: key,
                    length_meters: f64::from(400.0 + offset * offset).sqrt(),
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .unwrap();
        }
        let point = |x, z| CanonicalPoint3F32Input { x, y: 0.0, z };
        edges.push((entry, [point(x, z), point(x + 20.0, z)]));
        for (key, offset) in branches {
            edges.push((key, [point(x + 20.0, z), point(x + 40.0, z + offset)]));
        }
    }
    let geometries: Vec<_> = edges
        .iter()
        .map(|(key, points)| LaneEdgeGeometryInput {
            lane_edge: LaneEdgeReference::local(key),
            centerline_points: points,
        })
        .collect();
    module
        .add_canonical_frame(CanonicalFrameInput {
            canonical_frame_key: "frame",
            lane_edge_geometries: &geometries,
        })
        .unwrap();
    let mut unit = CompilationUnitBuilder::new(limits.clone());
    unit.add_synthetic_module(module.finish().unwrap()).unwrap();
    Compiler::new()
        .compile(unit.build().unwrap())
        .unwrap_or_else(|diagnostics| panic!("{diagnostics}"))
}

fn emit(output: &CompilationOutput, base: PortableDiffBase<'_>) -> PortablePublicationCandidate {
    let candidate = emit_portable_candidate(
        output,
        &PortableEmissionProvenance::try_new("diverging-dense").unwrap(),
        FormatLimits::HARD,
        base,
    )
    .unwrap();
    assert!(candidate.resource_report().peak_live_bytes() <= CANDIDATE_OPERATION_BYTES);
    candidate
}

#[test]
fn diverging_dense_network_reaches_the_row_capacity_within_the_regular_profile() {
    let limits = candidate_limits();
    assert_eq!(
        limits.value(CompileLimitDimension::DivergingBranchCount),
        ROWS
    );
    let output = compile("city/diverging-dense", &limits);
    let usage = output.lir().canonical_network_usage();
    assert_eq!(
        usage.get(CanonicalNetworkDimension::DivergingBranchCount),
        ROWS
    );
    assert_eq!(
        usage.get(CanonicalNetworkDimension::StableEntityCount),
        STABLE_ENTITIES
    );
    assert!(output.metrics().compiler_controlled_peak_bytes() <= CANDIDATE_OPERATION_BYTES);
    let genesis = emit(&output, PortableDiffBase::Genesis);
    let view = preflight_object_values(
        genesis.canonical_artifact().bytes(),
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .unwrap();
    // 以自身为基线，以及两侧身份完全不相交。
    check_portable_candidate(
        emit(&output, PortableDiffBase::Artifact(view)),
        FormatLimits::HARD,
    )
    .unwrap();
    let disjoint = compile("city/diverging-dense-disjoint", &limits);
    check_portable_candidate(
        emit(&disjoint, PortableDiffBase::Artifact(view)),
        FormatLimits::HARD,
    )
    .unwrap();
}
