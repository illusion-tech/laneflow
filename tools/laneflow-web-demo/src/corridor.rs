//! 走廊场景的装载、推进与输出。不含浏览器接口，原生程序与浏览器运行同一份代码。

use std::num::NonZeroU32;
use std::sync::Arc;

use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::{
    CommittedNetworkSource, ExecutionConfig, PublishedLfcaReference, TickInput, TrafficWorld,
    VehicleHandle, WorldConfig, WorldConfigInput, WorldId, WorldInstallInput,
};
use laneflow_scenario::signalized_corridor::{
    CorridorCatalog, CorridorPopulationConfig, CorridorPopulationController,
    CorridorPopulationError, CorridorPopulationPrepare, CorridorReplaceAttemptOutcome,
    CorridorVehicleShare, bind_with_profiles,
};
use laneflow_spatial::{
    CanonicalPoseBatch, FramePlacementToken, PoseInput, PoseRecordId, SpatialSession,
};
use laneflow_static_contract::{
    LaneEdgeOrdinal, SignalAspect, SignalGroupOrdinal, VehicleProfileOrdinal, hypot_rte_f32,
};
use laneflow_static_network::{
    CheckedParticipantProfileSet, SharedNetworkBuildLimits, SharedNetworkBuildOptions,
    SharedNetworkRevision, SpatialBuildOption, build_shared_network_revision,
};
use thiserror::Error;

use crate::vehicles::{self, MODELS};

const LFCA: &[u8] = include_bytes!("../../../examples/data/v0.2-signalized-corridor.lfca");
const CATALOG: &str = include_str!("../../../examples/data/v0.2-signalized-corridor.catalog.toml");

/// 固定步长（毫秒）。
pub const TICK_MS: u64 = 16;
/// 绘制路面用的车道宽度（米）。制品不含展示宽度，与场景的生成配置一致由测试核对。
const LANE_WIDTH_M: f32 = 3.5;
/// [`Frame::vehicle_states`] 中每辆车的数值个数。
pub const STATE_STRIDE: usize = 5;
/// [`Scene::stop_lines`] 中每条停止线的数值个数。
pub const STOP_LINE_STRIDE: usize = 4;

/// 内部完整性摘要（ADR 0033）的域分隔前缀；改变原像的内容或顺序时提升版本。
const TRAJECTORY_DOMAIN: &[u8] = b"laneflow.web-demo.corridor-trajectory.v2\0";

/// 演示创建或推进失败。
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DemoError {
    /// 初始人口无法建立，包括车辆数超出场景允许的范围。
    #[error(transparent)]
    Population(#[from] CorridorPopulationError),
    /// 内嵌场景无法装载。
    #[error("走廊场景装载失败：{0}")]
    Scene(String),
    /// 某一拍的车辆补充、推进或位姿提取失败。
    #[error("第 {tick} 拍之后推进失败：{detail}")]
    Advance {
        /// 失败前最后一个已提交的拍。
        tick: u64,
        /// 原因。
        detail: String,
    },
    /// 路上没有这个编号的车辆。
    #[error("路上没有编号为 {0} 的车辆")]
    UnknownVehicle(u32),
    /// 先前的推进已经失败，本实例不再推进。
    #[error("演示已在先前的错误后停止，须重新创建")]
    Halted,
}

/// 不随时间变化的场景几何。平面坐标取规范坐标的 `x` 与 `z`，单位为米；走廊的高度恒为 0。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    /// 全部车道折线的点，依次为 `x, z`。
    pub lane_points: Vec<f32>,
    /// 每条折线在 `lane_points` 中的起点下标（按点计），末尾另有总点数。
    pub lane_starts: Vec<u32>,
    /// 停止线，每条依次为 `x, z, 方向 x, 方向 z`；顺序与 [`Frame::signals`] 相同。
    pub stop_lines: Vec<f32>,
    /// 绘制路面用的车道宽度（米）。
    pub lane_width_m: f32,
    /// 各款车的名称，与首页车辆模型的名称相同。
    pub model_names: Vec<&'static str>,
    /// 各款车的车身长度（米）；顺序与 `model_names` 相同。
    pub model_lengths_m: Vec<f32>,
}

/// 一个已提交拍的输出。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    /// 路上每辆车的编号。车辆驶出后补充的新车使用新编号，页面据此不在两辆车之间插值。
    pub vehicle_ids: Vec<u32>,
    /// 每辆车的车型，是 [`Scene::model_names`] 的下标；顺序与 `vehicle_ids` 相同。
    pub vehicle_models: Vec<u8>,
    /// 每辆车依次为前杠中心 `x, z`、朝向 `x, z` 与速度（米每秒）；顺序与 `vehicle_ids` 相同。
    pub vehicle_states: Vec<f32>,
    /// 每条停止线的灯色：0 红、1 黄、2 绿。
    pub signals: Vec<u8>,
}

/// 一次走廊演示。
pub struct CorridorDemo {
    world: TrafficWorld,
    population: CorridorPopulationController,
    spatial: SpatialSession,
    scene: Scene,
    signal_groups: Vec<SignalGroupOrdinal>,
    /// 各款车在配置集中的序号；顺序与 [`Scene::model_names`] 相同。
    models: Vec<VehicleProfileOrdinal>,
    /// 按人口槽位记录当前车辆与它的编号。
    vehicles: Vec<(VehicleHandle, u32)>,
    next_vehicle_id: u32,
    pose_inputs: Vec<PoseInput>,
    poses: CanonicalPoseBatch,
    frame: Frame,
    trajectory: blake3::Hasher,
    halted: bool,
}

impl CorridorDemo {
    /// 装载走廊并放入 `vehicles` 辆车。相同的参数得到相同的过程。
    ///
    /// # Errors
    ///
    /// 车辆数超出场景允许的范围，或初始车辆放不进走廊时返回 [`DemoError::Population`]；
    /// 内嵌场景无法装载时返回 [`DemoError::Scene`]；首帧位姿提取失败时返回
    /// [`DemoError::Advance`]。
    pub fn new(vehicles: usize, seed: u64) -> Result<Self, DemoError> {
        let config = CorridorPopulationConfig::try_new(vehicles, seed)?;
        let revision = shared_revision()?;
        let compiled = vehicles::compile().map_err(scene_error)?;
        let profiles = Arc::new(
            CheckedParticipantProfileSet::read(compiled.bytes(), FormatLimits::HARD)
                .map_err(scene_error)?,
        );
        // 路网与路线沿用检入的走廊，车型换成首页的五款车。
        let mut catalog: CorridorCatalog = toml::from_str(CATALOG).map_err(scene_error)?;
        catalog.profile_set_id = format!("{:x}", profiles.id().as_digest());
        let names = MODELS.map(|model| model.name);
        let bound =
            bind_with_profiles(&catalog, &revision, &profiles, &names).map_err(scene_error)?;
        let policy_selection = bound.policy_selection;
        let route_capacity = u32::try_from(bound.routes.len()).map_err(scene_error)?;
        let models = names.map(|name| bound.profiles[name]).to_vec();
        let shares: Vec<_> = models
            .iter()
            .zip(&MODELS)
            .map(|(&profile, model)| CorridorVehicleShare {
                profile,
                weight: model.percent,
            })
            .collect();
        let (mut scene, signal_groups) = scene(&revision)?;
        scene.model_names = names.to_vec();
        scene.model_lengths_m = MODELS.iter().map(|model| model.length as f32).collect();

        let mut prepared =
            CorridorPopulationPrepare::prepare_mixed(config, bound, &revision, &profiles, &shares)?;
        let origin = revision.canonical_origin();
        let reference = PublishedLfcaReference::new(
            "scenario://web-demo-corridor",
            origin.canonical_artifact_digest(),
            origin.canonical_artifact_byte_length(),
            origin.network_revision(),
        )
        .map_err(|error| scene_error(format!("{error:?}")))?;
        let mut world = TrafficWorld::install(WorldInstallInput {
            profiles,
            revision: Arc::clone(&revision),
            config: WorldConfig::try_new(WorldConfigInput {
                vehicle_capacity: u32::try_from(vehicles).map_err(scene_error)?,
                route_capacity,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: TICK_MS,
            })
            .map_err(scene_error)?,
            // 浏览器里只有一个执行线程。
            execution: ExecutionConfig::new(NonZeroU32::MIN),
            source: CommittedNetworkSource::Published { reference },
            world_id: WorldId::new(0),
            policy_selection,
        })
        .map_err(scene_error)?;
        let (handles, routes) = prepared.spawn_initial_vehicles(&mut world)?;
        let population = prepared.bind(&mut world, &handles, &routes)?;
        let spatial = SpatialSession::bind(world.revision())
            .map_err(|error| scene_error(format!("{error:?}")))?
            .ok_or_else(|| scene_error("路网不含空间几何"))?;

        let vehicles: Vec<_> = handles.into_iter().zip(0..).collect();
        let next_vehicle_id = u32::try_from(vehicles.len()).map_err(scene_error)?;
        let mut demo = Self {
            world,
            population,
            spatial,
            trajectory: trajectory_hasher(&scene, seed, next_vehicle_id),
            scene,
            signal_groups,
            models,
            vehicles,
            next_vehicle_id,
            pose_inputs: Vec::new(),
            poses: CanonicalPoseBatch::new(),
            frame: Frame::default(),
            halted: false,
        };
        demo.present().map_err(|detail| demo.failure(detail))?;
        Ok(demo)
    }

    /// 推进 `ticks` 个整拍，每一拍都提取位姿并计入摘要。
    ///
    /// # Errors
    ///
    /// 任一拍失败时返回 [`DemoError::Advance`]，此后本实例不再推进，继续调用返回
    /// [`DemoError::Halted`]。
    pub fn advance(&mut self, ticks: u32) -> Result<(), DemoError> {
        if self.halted {
            return Err(DemoError::Halted);
        }
        for _ in 0..ticks {
            if let Err(detail) = self.step() {
                self.halted = true;
                return Err(self.failure(detail));
            }
        }
        Ok(())
    }

    /// 移走编号为 `id` 的行驶中车辆，此后也不为它补充新车。从下一拍起，输出中不再有这辆车，
    /// 其余车辆按空出的道路行驶。
    ///
    /// # Errors
    ///
    /// 路上没有这辆车时返回 [`DemoError::UnknownVehicle`]，状态不变；移除失败时返回
    /// [`DemoError::Advance`]，此后本实例不再推进。
    pub fn remove_vehicle(&mut self, id: u32) -> Result<(), DemoError> {
        if self.halted {
            return Err(DemoError::Halted);
        }
        if !self.frame.vehicle_ids.contains(&id) {
            return Err(DemoError::UnknownVehicle(id));
        }
        let Some(&(vehicle, _)) = self.vehicles.iter().find(|(_, number)| *number == id) else {
            return Err(DemoError::UnknownVehicle(id));
        };
        if let Err(detail) = self.withdraw(vehicle) {
            self.halted = true;
            return Err(self.failure(detail));
        }
        Ok(())
    }

    fn withdraw(&mut self, vehicle: VehicleHandle) -> Result<(), String> {
        self.world
            .despawn_vehicle(vehicle)
            .map_err(|error| error.to_string())?;
        let slot = self
            .population
            .withdraw(vehicle)
            .map_err(|error| error.to_string())?;
        self.vehicles.remove(slot);
        Ok(())
    }

    /// 场景几何。
    #[must_use]
    pub const fn scene(&self) -> &Scene {
        &self.scene
    }

    /// 最近一个已提交拍的输出。
    #[must_use]
    pub const fn frame(&self) -> &Frame {
        &self.frame
    }

    /// 已提交的拍数。
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.world.tick_index()
    }

    /// 从创建到当前拍全部输出的摘要，64 位十六进制文本。
    #[must_use]
    pub fn trajectory_digest(&self) -> String {
        self.trajectory.finalize().to_hex().to_string()
    }

    fn step(&mut self) -> Result<(), String> {
        let revision = self.world.revision().network_revision();
        let policy = self.world.policy_selection();
        let world = &mut self.world;
        let report = self
            .population
            .apply_pending(revision, policy, world.profile_set_id(), |old, input| {
                CorridorReplaceAttemptOutcome::from_replace(
                    world.replace_completed_vehicle(old, input),
                )
            })
            .map_err(|error| error.to_string())?;
        if report.replaced > 0 {
            self.number_replacements()?;
        }
        self.world
            .step(TickInput::new(TICK_MS))
            .map_err(|error| error.to_string())?;
        self.population
            .consume_world(&self.world)
            .map_err(|error| error.to_string())?;
        self.present()
    }

    /// 按槽位顺序给新补充的车辆编号。
    fn number_replacements(&mut self) -> Result<(), String> {
        for (slot, (vehicle, id)) in self.vehicles.iter_mut().enumerate() {
            let current = self
                .population
                .logical_vehicle(slot)
                .ok_or_else(|| format!("人口槽位 {slot} 缺失"))?;
            if *vehicle != current {
                *vehicle = current;
                *id = self.next_vehicle_id;
                self.next_vehicle_id = self.next_vehicle_id.checked_add(1).ok_or("车辆编号用尽")?;
            }
        }
        Ok(())
    }

    /// 由已提交的世界状态生成输出，并把它计入摘要。
    fn present(&mut self) -> Result<(), String> {
        self.pose_inputs.clear();
        self.frame.vehicle_ids.clear();
        self.frame.vehicle_models.clear();
        self.frame.vehicle_states.clear();
        self.frame.signals.clear();

        let mut speeds_mm_s = Vec::with_capacity(self.vehicles.len());
        for &(vehicle, id) in &self.vehicles {
            // 已驶出、等待补充的车辆没有位姿。
            let Some(source) = self
                .world
                .committed_pose_source(vehicle)
                .map_err(|error| format!("{error:?}"))?
            else {
                continue;
            };
            let view = self.world.vehicle(vehicle).ok_or("车辆不在世界中")?;
            self.pose_inputs
                .push(PoseInput::from_source(PoseRecordId::new(id), source));
            speeds_mm_s.push(view.speed_mm_s());
            let model = self
                .models
                .iter()
                .position(|profile| *profile == view.profile())
                .and_then(|index| u8::try_from(index).ok())
                .ok_or("车辆的车型不在演示的车型表中")?;
            self.frame.vehicle_models.push(model);
        }
        self.spatial
            .extract_pose_batch(
                FramePlacementToken::new(0),
                &self.pose_inputs,
                &mut self.poses,
            )
            .map_err(|error| format!("{error:?}"))?;
        for (record, speed_mm_s) in self.poses.records().iter().zip(speeds_mm_s) {
            let (position, forward) = (record.pose().position(), record.pose().tangent());
            self.frame.vehicle_ids.push(record.record().raw());
            self.frame.vehicle_states.extend([
                position.x(),
                position.z(),
                forward.x(),
                forward.z(),
                speed_mm_s as f32 / 1_000.0,
            ]);
        }

        let committed = self.world.committed_signal_groups();
        for group in &self.signal_groups {
            let (_, aspect) = committed
                .as_slice()
                .iter()
                .find(|(candidate, _)| candidate == group)
                .ok_or("信号组没有已提交的灯色")?;
            self.frame.signals.push(match aspect {
                SignalAspect::Red => 0,
                SignalAspect::Yellow => 1,
                SignalAspect::Green => 2,
                _ => return Err("未知的灯色".to_owned()),
            });
        }

        self.trajectory
            .update(&self.world.tick_index().to_le_bytes());
        hash_u32s(&mut self.trajectory, &self.frame.vehicle_ids);
        hash_bytes(&mut self.trajectory, &self.frame.vehicle_models);
        hash_f32s(&mut self.trajectory, &self.frame.vehicle_states);
        hash_bytes(&mut self.trajectory, &self.frame.signals);
        Ok(())
    }

    fn failure(&self, detail: String) -> DemoError {
        DemoError::Advance {
            tick: self.world.tick_index(),
            detail,
        }
    }
}

fn scene_error(error: impl ToString) -> DemoError {
    DemoError::Scene(error.to_string())
}

fn shared_revision() -> Result<Arc<SharedNetworkRevision>, DemoError> {
    let input = check_canonical_network_input(LFCA, FormatLimits::HARD)
        .map_err(|error| scene_error(format!("{error:?}")))?;
    build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .map_err(|error| scene_error(format!("{error:?}")))
}

/// 读出车道折线与停止线，并给出每条停止线所属的信号组。
fn scene(revision: &SharedNetworkRevision) -> Result<(Scene, Vec<SignalGroupOrdinal>), DemoError> {
    let pose = revision
        .spatial()
        .and_then(|spatial| spatial.lane_pose())
        .ok_or_else(|| scene_error("路网不含车道几何"))?;
    let relations = revision.traffic().relations();
    let mut scene = Scene {
        lane_width_m: LANE_WIDTH_M,
        ..Scene::default()
    };
    let mut signal_groups = Vec::new();
    for index in 0..pose.lane_edge_count() {
        let edge = LaneEdgeOrdinal::from_raw(index);
        let points = pose
            .lane_geometry(edge)
            .ok_or_else(|| scene_error("缺少车道几何"))?
            .points();
        scene.lane_starts.push(point_count(&scene)?);
        scene
            .lane_points
            .extend(points.iter().flat_map(|point| [point.x, point.z]));

        let Some(stop_line) = relations.stop_line_for_edge(edge) else {
            continue;
        };
        let mut groups = relations
            .stop_line(stop_line)
            .ok_or_else(|| scene_error("缺少停止线"))?
            .gates()
            .iter()
            .map(|gate| relations.maneuver_gate(*gate)?.signal_group());
        let group = groups
            .next()
            .flatten()
            .ok_or_else(|| scene_error("停止线没有信号组"))?;
        if groups.any(|other| other != Some(group)) {
            return Err(scene_error("同一停止线分属多个信号组"));
        }
        let [.., before, end] = points else {
            return Err(scene_error("车道折线少于两个点"));
        };
        let (dx, dz) = (end.x - before.x, end.z - before.z);
        let length = hypot_rte_f32(dx, dz);
        scene
            .stop_lines
            .extend([end.x, end.z, dx / length, dz / length]);
        signal_groups.push(group);
    }
    scene.lane_starts.push(point_count(&scene)?);
    Ok((scene, signal_groups))
}

fn point_count(scene: &Scene) -> Result<u32, DemoError> {
    u32::try_from(scene.lane_points.len() / 2).map_err(scene_error)
}

/// 摘要的开头：域分隔前缀、种子、车辆数、步长、场景几何与车型表。此后每一拍依次写入拍号、
/// 车辆编号、车型、车辆状态与灯色。整数与浮点数的位模式都按小端写入，每个数组前写元素个数。
///
/// 页面能读到的每一项输出都在其中；新增输出时须一并写入，并提升 [`TRAJECTORY_DOMAIN`] 的版本。
fn trajectory_hasher(scene: &Scene, seed: u64, vehicles: u32) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hasher.update(TRAJECTORY_DOMAIN);
    hasher.update(&seed.to_le_bytes());
    hasher.update(&vehicles.to_le_bytes());
    hasher.update(&TICK_MS.to_le_bytes());
    hash_f32s(&mut hasher, &scene.lane_points);
    hash_u32s(&mut hasher, &scene.lane_starts);
    hash_f32s(&mut hasher, &scene.stop_lines);
    hash_f32s(&mut hasher, &[scene.lane_width_m]);
    hash_len(&mut hasher, scene.model_names.len());
    for name in &scene.model_names {
        hash_bytes(&mut hasher, name.as_bytes());
    }
    hash_f32s(&mut hasher, &scene.model_lengths_m);
    hasher
}

fn hash_len(hasher: &mut blake3::Hasher, len: usize) {
    // 数组长度受车辆数与路网规模约束，远小于 u64 上限；固定宽度使 32 位与 64 位平台一致。
    hasher.update(&(len as u64).to_le_bytes());
}

fn hash_bytes(hasher: &mut blake3::Hasher, values: &[u8]) {
    hash_len(hasher, values.len());
    hasher.update(values);
}

fn hash_u32s(hasher: &mut blake3::Hasher, values: &[u32]) {
    hash_len(hasher, values.len());
    for value in values {
        hasher.update(&value.to_le_bytes());
    }
}

fn hash_f32s(hasher: &mut blake3::Hasher, values: &[f32]) {
    hash_len(hasher, values.len());
    for value in values {
        hasher.update(&value.to_bits().to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORING: &str = include_str!("../../../examples/config/v0.10-signalized-corridor.toml");

    #[test]
    fn lane_width_matches_the_authoring_configuration() {
        let authoring: toml::Value = toml::from_str(AUTHORING).unwrap();
        assert_eq!(
            authoring["geometry"]["lane_width_meters"].as_float(),
            Some(f64::from(LANE_WIDTH_M))
        );
    }

    #[test]
    fn dropping_the_vertical_axis_loses_nothing_on_the_corridor() {
        let revision = shared_revision().unwrap();
        let pose = revision.spatial().unwrap().lane_pose().unwrap();
        for index in 0..pose.lane_edge_count() {
            let lane = pose
                .lane_geometry(LaneEdgeOrdinal::from_raw(index))
                .unwrap();
            assert!(lane.points().iter().all(|point| point.y == 0.0));
        }
    }
}
