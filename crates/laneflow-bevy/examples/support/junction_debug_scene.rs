//! `junction_debug` 示例与无窗口 smoke 共用的复杂路口场景装配（#285 阶段二）。
//!
//! 从检入的目录 0.2、LFCA 和 LFPS 建立 Session，按 Identity v1 绑定 → 安装世界 →
//! 注册全部 catalog 路线 → 固定四车 spawn 计划。无 PRNG，两次装配逐状态一致。

use std::{error::Error, num::NonZeroU32};

use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::{
    RouteHandle, VehicleHandle, VehicleSpawnInput, WorldConfig, WorldConfigInput,
};
use laneflow_scenario::complex_junction::{JunctionCatalog, VEHICLE_PROFILE_KEY, bind};

#[path = "scene_loader.rs"]
mod scene_loader;

pub const JUNCTION_LFCA: &[u8] =
    include_bytes!("../../../../examples/data/v0.1-complex-junction.lfca");
pub const JUNCTION_CATALOG: &str =
    include_str!("../../../../examples/data/v0.1-complex-junction.catalog.toml");

/// 固定 dt（毫秒），与场景合同 `examples/config/v0.1-complex-junction.toml` 的
/// `fixed_delta_ms` 一致。
const FIXED_DELTA_MS: u64 = 16;

/// 车道宽（米），与场景合同的 `lane_width_meters` 一致。
pub const LANE_WIDTH: f32 = 3.5;

const MAX_CATCH_UP_STEPS: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");

/// 四车 spawn 计划的角色：直行车、进待转区的保护左转车、先 NoGrant 后找间隙的
/// 许可左转车、环路重复过门车。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VehicleRole {
    Through,
    WaitingLeft,
    PermissiveLeft,
    Circuit,
}

impl VehicleRole {
    /// 日志里的角色标签。
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Through => "through",
            Self::WaitingLeft => "waiting-left",
            Self::PermissiveLeft => "permissive-left",
            Self::Circuit => "circuit",
        }
    }
}

/// 一辆车 spawn 计划条目：角色 + catalog route/slot 身份。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpawnPlanEntry {
    pub role: VehicleRole,
    pub route_id: &'static str,
    pub slot_id: &'static str,
}

/// 确定性 spawn 计划（无 PRNG）：进度与车型全部取自 catalog spawn slot 与
/// catalog 唯一车型 profile。槽位取门户存储边末段；WN 两车从汇合准入门上游出发，让四辆车在
/// 一个信号周期内到达机动门与冲突区，调试 overlay 与 smoke 不必空转整圈环路。
/// 直行车取东→西 `route-e-through`：它是许可左转冲突区合同里的对向直行流，
/// 与许可左转车在观察窗内相遇，先 NoGrant 后通过才成立。
pub const SPAWN_PLAN: [SpawnPlanEntry; 4] = [
    SpawnPlanEntry {
        role: VehicleRole::Through,
        route_id: "route-e-through",
        slot_id: "slot-loop-ne-i0-048",
    },
    SpawnPlanEntry {
        role: VehicleRole::WaitingLeft,
        route_id: "route-w-left-waiting",
        slot_id: "slot-loop-sw-i0-048",
    },
    SpawnPlanEntry {
        role: VehicleRole::PermissiveLeft,
        route_id: "route-n-permissive-left",
        slot_id: "slot-loop-wn-i0-043",
    },
    SpawnPlanEntry {
        role: VehicleRole::Circuit,
        route_id: "route-n-left-circuit",
        slot_id: "slot-loop-wn-i1-044",
    },
];

/// 已装配世界里的一辆 spawn 车：宿主侧表现绑定所需的全部身份。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpawnedVehicle {
    pub role: VehicleRole,
    pub vehicle: VehicleHandle,
    pub route: RouteHandle,
    pub route_id: &'static str,
    pub slot_id: &'static str,
}

/// 装配完成的复杂路口调试场景。
pub struct JunctionDebugScene {
    pub session: LaneFlowSession,
    pub spawned: Box<[SpawnedVehicle]>,
    /// 车长（米）；四辆车同一车型。
    pub vehicle_length: f32,
}

/// 从检入制品装配 Session 并执行固定 spawn 计划。
pub fn build() -> Result<JunctionDebugScene, Box<dyn Error>> {
    let catalog: JunctionCatalog = toml::from_str(JUNCTION_CATALOG)?;
    let revision = scene_loader::shared_revision(JUNCTION_LFCA)?;
    let profiles = scene_loader::shared_profiles(include_bytes!(
        "../../../../examples/data/v0.1-complex-junction.lfps"
    ))?;
    let bound = bind(&catalog, &revision, &profiles).map_err(|error| error.to_string())?;
    let mut world = scene_loader::install_world(
        &revision,
        profiles.clone(),
        "scenario://complex-junction",
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 16,
            route_capacity: 16,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: FIXED_DELTA_MS,
        })?,
        bound.policy_selection,
    )?;
    let profile = *bound
        .profiles
        .get(VEHICLE_PROFILE_KEY)
        .ok_or("missing standard-car profile")?;
    let vehicle_length =
        profiles.get(profile).ok_or("配置集中缺少车型")?.length_mm() as f32 / 1_000.0;
    let routes = bound
        .install_routes(&mut world)
        .map_err(|error| error.to_string())?;
    let mut spawned = Vec::with_capacity(SPAWN_PLAN.len());
    for entry in &SPAWN_PLAN {
        let route_index = catalog
            .routes
            .iter()
            .position(|route| route.route_id == entry.route_id)
            .ok_or("spawn plan route missing from catalog")?;
        let route = *routes
            .get(route_index)
            .ok_or("catalog route must be registered")?;
        let slot = bound
            .spawn_slots
            .iter()
            .find(|slot| slot.slot_id == entry.slot_id)
            .ok_or("spawn plan slot missing from bound catalog")?;
        let vehicle = world.spawn_vehicle(
            VehicleSpawnInput::new(profile, route, 0, slot.progress_mm, 0).with_open_entrance(),
        )?;
        spawned.push(SpawnedVehicle {
            role: entry.role,
            vehicle,
            route,
            route_id: entry.route_id,
            slot_id: entry.slot_id,
        });
    }
    let session = scene_loader::paired_session(world, MAX_CATCH_UP_STEPS)?;
    Ok(JunctionDebugScene {
        session,
        spawned: spawned.into_boxed_slice(),
        vehicle_length,
    })
}

/// 全部编制边名（catalog 路线 edge_ids，含路口外部道路/内部道路/环路）到共享静态路网序号的映射。
///
/// `bind` 的序号表只覆盖 spawn slot 引用的边；路口外部道路边与内部边经
/// `catalog.routes` 的 edge_ids 顺序与 `bound.routes` 边序号逐一对齐取得。
pub fn edge_ordinals(
    revision: &laneflow_static_network::SharedNetworkRevision,
) -> std::collections::BTreeMap<String, laneflow_static_contract::LaneEdgeOrdinal> {
    let catalog: JunctionCatalog = toml::from_str(JUNCTION_CATALOG).expect("checked-in catalog");
    let profiles = scene_loader::shared_profiles(include_bytes!(
        "../../../../examples/data/v0.1-complex-junction.lfps"
    ))
    .expect("checked-in profiles");
    let bound = bind(&catalog, revision, &profiles).expect("checked-in catalog binds");
    let mut ordinals = std::collections::BTreeMap::new();
    for route in &catalog.routes {
        let bound_edges = bound
            .routes
            .get(&route.route_id)
            .unwrap_or_else(|| panic!("route {} bound", route.route_id));
        for (name, ordinal) in route.edge_ids.iter().zip(bound_edges.iter()) {
            ordinals.entry(name.clone()).or_insert(*ordinal);
        }
    }
    ordinals
}
