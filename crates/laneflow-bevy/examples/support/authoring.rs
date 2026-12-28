//! 示例在启动时现编小路网和车型的共用部分：路网逐条加车道，编译、检查后得到可以安装的修订；
//! 车型另编成一份参与者配置集。不写文件，每次结果相同。
// 各示例用其中一部分。
#![allow(dead_code)]

use std::{error::Error, fmt::Debug, sync::Arc};

use bevy_math::Vec2;
use laneflow_compiler::{
    CanonicalFrameInput, CanonicalPoint3F32Input, CompilationUnitBuilder, CompileProfile, Compiler,
    IidmVehicleProfileInput, LaneEdgeGeometryInput, LaneEdgeInput, LaneEdgeReference,
    ParticipantClassInput, ParticipantClassReference, PortableDiffBase, PortableEmissionProvenance,
    RigidTwoAxleGeometryInput, RoadVehicleGeometryInput, SourceModuleHeader,
    SourceModuleHeaderInput, SyntheticModuleBuilder, VehicleProfileInput,
    derive_canonical_stable_id_v1, emit_portable_candidate, profile_set::compile_profile_set,
    road_editing::NetworkVehicleDesign,
};
use laneflow_format::{FormatLimits, check_post_emission_bundle, preflight_object_values};
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, LaneEdgeOrdinal, PortableObjectKind, StableId128, VehicleProfileId,
    VehicleProfileOrdinal,
};
use laneflow_static_network::{CheckedParticipantProfileSet, SharedNetworkRevision};

use super::{bends, scene_loader};

pub(super) const LANE_WIDTH: f32 = 3.5;
pub(super) const VEHICLE_LENGTH: f32 = 4.5;
/// 路网和配置集靠同一个命名空间里的同一个参与者类别对上。
const ROAD_USER: &str = "road-user";
const CAR: &str = "car";

pub(super) fn debug(error: impl Debug) -> String {
    format!("{error:?}")
}

/// 编到一半的路网。
pub(super) struct Draft {
    /// 停车位、路口等由示例直接加进来。
    pub module: SyntheticModuleBuilder,
    limits: CompileProfile,
    lines: Vec<(String, Vec<CanonicalPoint3F32Input>)>,
}

/// 编好的路网：制品、相对上一版的差分，和可以安装的修订。
pub(super) struct Published {
    pub artifact: Vec<u8>,
    pub diff: Vec<u8>,
    pub revision: Arc<SharedNetworkRevision>,
}

impl Draft {
    pub fn new(namespace: &str) -> Result<Self, String> {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let header = SourceModuleHeaderInput {
            vehicle_design: NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: namespace,
            source_document_key: "example.document",
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [0x29; 32],
            frontend_options_digest: [0x31; 32],
            random_seed: None,
            provenance: "repository:laneflow",
        };
        let header = SourceModuleHeader::new(header, &limits).map_err(debug)?;
        let mut module = SyntheticModuleBuilder::new(header, &limits).map_err(debug)?;
        module
            .add_participant_class(ParticipantClassInput {
                participant_class_key: ROAD_USER,
                extends: None,
            })
            .map_err(debug)?;
        Ok(Self {
            module,
            limits,
            lines: Vec::new(),
        })
    }

    /// 加一条车道，长度就是中心线的长度。
    pub fn lane(&mut self, key: &str, line: &[Vec2], successors: &[&str]) -> Result<(), String> {
        let successors: Vec<_> = successors
            .iter()
            .map(|key| LaneEdgeReference::local(key))
            .collect();
        self.module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: key,
                length_meters: f64::from(bends::length(line)),
                speed_limit_meters_per_second: 10.0,
                successors: &successors,
            })
            .map_err(debug)?;
        self.lines.push((key.into(), bends::points(line)));
        Ok(())
    }

    /// 编译并检查。`base` 是上一版的制品，差分相对它算出。
    pub fn publish(mut self, base: Option<&[u8]>) -> Result<Published, Box<dyn Error>> {
        let geometries: Vec<_> = self
            .lines
            .iter()
            .map(|(key, points)| LaneEdgeGeometryInput {
                lane_edge: LaneEdgeReference::local(key),
                centerline_points: points,
            })
            .collect();
        self.module
            .add_canonical_frame(CanonicalFrameInput {
                canonical_frame_key: "frame-main",
                lane_edge_geometries: &geometries,
            })
            .map_err(debug)?;
        let mut unit = CompilationUnitBuilder::new(self.limits);
        unit.add_synthetic_module(self.module.finish().map_err(debug)?)
            .map_err(debug)?;
        let output = Compiler::new()
            .compile(unit.build().map_err(debug)?)
            .map_err(debug)?;
        let limits = FormatLimits::HARD;
        let base = match base {
            None => PortableDiffBase::Genesis,
            Some(base) => PortableDiffBase::Artifact(
                preflight_object_values(base, PortableObjectKind::CanonicalArtifact, limits)
                    .map_err(debug)?,
            ),
        };
        let provenance = PortableEmissionProvenance::try_new("example-v1").map_err(debug)?;
        let candidate =
            emit_portable_candidate(&output, &provenance, limits, base).map_err(debug)?;
        let (artifact, diff) = (
            candidate.canonical_artifact().bytes(),
            candidate.semantic_diff().bytes(),
        );
        check_post_emission_bundle(
            artifact,
            candidate.source_map().bytes(),
            diff,
            candidate.expected_semantic_diff_base(),
            limits,
        )
        .map_err(debug)?;
        Ok(Published {
            artifact: artifact.to_vec(),
            diff: diff.to_vec(),
            revision: scene_loader::shared_revision(artifact)?,
        })
    }
}

pub(super) fn stable(kind: EntityKind, namespace: &str, key: &str) -> Result<StableId128, String> {
    derive_canonical_stable_id_v1(kind, namespace, key).map_err(debug)
}

/// 序号可能随修订变化，车道要按稳定身份在每个修订里各查一次。
pub(super) fn edge(
    revision: &SharedNetworkRevision,
    namespace: &str,
    key: &str,
) -> Result<LaneEdgeOrdinal, String> {
    let id = LaneEdgeId::from_untyped(stable(EntityKind::LaneEdge, namespace, key)?);
    let found = revision.identity().ordinal(id);
    found.ok_or_else(|| format!("车道 {key} 不在修订内"))
}

/// 示例里的车：一种小客车。车型和路网分开编译，安装世界时才放到一起，换修订也不换车型。
pub(super) fn profiles(
    namespace: &str,
) -> Result<Arc<CheckedParticipantProfileSet>, Box<dyn Error>> {
    let car = VehicleProfileInput {
        geometry: RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput {
            wheelbase_m: 2.6,
            track_width_m: 1.6,
            reference_height_m: 0.35,
            rear_overhang_m: 0.75,
            width_m: 1.9,
            bottom_height_m: -0.15,
            top_height_m: 1.15,
            max_steering_angle_rad: 0.6,
            max_steering_rate_rad_s: 0.7,
        }),
        vehicle_profile_key: CAR,
        participant_class: ParticipantClassReference::local(ROAD_USER),
        iidm: IidmVehicleProfileInput {
            length_meters: f64::from(VEHICLE_LENGTH),
            desired_speed_meters_per_second: 8.0,
            min_gap_meters: 2.0,
            time_headway_seconds: 1.4,
            max_acceleration_meters_per_second_squared: 1.8,
            comfortable_deceleration_meters_per_second_squared: 2.0,
            emergency_deceleration_meters_per_second_squared: 4.5,
        },
    };
    let compiled = compile_profile_set(namespace, &[car], FormatLimits::HARD).map_err(debug)?;
    scene_loader::shared_profiles(compiled.bytes())
}

pub(super) fn car(
    profiles: &CheckedParticipantProfileSet,
    namespace: &str,
) -> Result<VehicleProfileOrdinal, String> {
    let id = VehicleProfileId::from_untyped(stable(EntityKind::VehicleProfile, namespace, CAR)?);
    let found = profiles.ordinal(id);
    found.ok_or_else(|| "车型不在配置集内".into())
}
