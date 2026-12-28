use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use laneflow_compiler::{CanonicalIdentityViolation, derive_canonical_stable_id_v1};
use laneflow_runtime::{RouteError, RouteHandle, RouteRegisterInput, TrafficWorld};
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, LaneEdgeOrdinal, NetworkRevisionId, VehicleProfileId,
    VehicleProfileOrdinal,
};
use laneflow_static_network::SharedNetworkRevision;

use super::{
    AUTHORING_NAMESPACE, CatalogError, JunctionCatalog, PORTAL_IDS, SpawnSlotCatalogEntry,
    VEHICLE_PROFILE_KEY, validate,
};

/// prepare 阶段把 catalog 0.1 字符串绑到本共享路网修订的类型化序号。
#[derive(Clone, Debug, PartialEq)]
pub struct BoundJunctionCatalog {
    /// 绑定所用共享路网修订的身份；`install_routes` 据此校验世界修订一致。
    pub network_revision: NetworkRevisionId,
    /// 解析车型序号所用配置集。
    pub profile_set_id: laneflow_static_contract::ParticipantProfileSetId,
    /// catalog 策略选择解析出的世界路权策略选择。
    pub policy_selection: laneflow_runtime::WorldPolicySelection,
    /// 按 route_id 索引的路线边序号序列。
    pub routes: BTreeMap<String, Box<[LaneEdgeOrdinal]>>,
    /// spawn slot 边键到边序号的映射。
    pub edges: BTreeMap<String, LaneEdgeOrdinal>,
    /// 车型编制键到车型序号的映射。
    pub profiles: BTreeMap<String, VehicleProfileOrdinal>,
    /// 已绑定 spawn slot，按 portal、lane_index、progress_mm、slot_id 排序。
    pub spawn_slots: Vec<BoundSpawnSlot>,
    /// `catalog.routes` 顺序的边序号序列与出口 portal 下标。
    pub route_exits: Vec<BoundRouteExit>,
    /// 按 portal、lane index 展开的热路径入口车道。
    pub portal_lanes: Vec<BoundPortalLane>,
    /// 每个 portal 在 `portal_lanes` 中的下标。
    pub portal_lane_indices: [Vec<usize>; 4],
    /// catalog 中置 `focus` 的路线在 `route_exits` 中的下标。
    pub focus_route_indices: Vec<usize>,
}

/// catalog route 绑到本修订边序号序列与出口 portal。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundRouteExit {
    /// 路线按序展开的边序号序列。
    pub edges: Box<[LaneEdgeOrdinal]>,
    /// 出口 portal 在 `PORTAL_IDS` 中的下标。
    pub exit_portal_index: u8,
}

/// portal lane 的加权 RouteChoice；`route_index` 指向 `route_exits`。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoundRouteChoice {
    /// 本选项路线在 `route_exits` 中的下标。
    pub route_index: usize,
    /// 本选项的正整数原始权重。
    pub weight: u64,
}

/// 已绑定的 portal lane：共享 entry slot 与加权路线。
#[derive(Clone, Debug, PartialEq)]
pub struct BoundPortalLane {
    /// 所属 portal 在 `PORTAL_IDS` 中的下标。
    pub portal_index: u8,
    /// 所属 portal 内从 0 起的 lane index。
    pub lane_index: usize,
    /// 共享入口 slot 在 `spawn_slots` 中的下标。
    pub entry_slot_index: usize,
    /// 按 catalog 顺序排列的加权路线选项。
    pub choices: Vec<BoundRouteChoice>,
    /// 全部选项权重之和；cumulative selection 的归一总量。
    pub total_positive_weight: u64,
}

/// 已绑定到类型化序号的物理 spawn slot。
#[derive(Clone, Debug, PartialEq)]
pub struct BoundSpawnSlot {
    /// catalog 中的稳定 slot ID。
    pub slot_id: String,
    /// 所属入口 portal 的 catalog ID。
    pub portal_id: String,
    /// 所属 portal 在 `PORTAL_IDS` 中的下标。
    pub portal_index: u8,
    /// 所属 portal 内的 lane index。
    pub lane_index: usize,
    /// 对应 portal lane 在 `portal_lanes` 中的下标。
    pub portal_lane_index: usize,
    /// slot 所在边的序号。
    pub edge: LaneEdgeOrdinal,
    /// 前保险杠 edge-local 进度，单位毫米。
    pub progress_mm: u32,
    /// 该 portal lane 的第一条 catalog 路线；spawn 用 `install_routes` 对应句柄。
    pub route_index: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// `bind` 与 `BoundJunctionCatalog::install_routes` 失败。
pub enum BindError {
    /// catalog 0.1 静态校验失败，包装 `validate` 的全部 [`CatalogError`]（`bind` 首步）。
    Catalog(CatalogError),
    /// catalog 声明策略不必要，但共享路网修订含机动门、冲突区或参与者流，必须显式固定路权策略（`bind`）。
    PolicyRequired,
    /// catalog Pinned 的路权策略集身份未登记在本共享路网修订的 Identity v1 中（`bind`）。
    UnknownPolicy(laneflow_static_contract::RightOfWayPolicySetId),
    /// 目标世界的策略选择与 bind 产生的策略选择不一致（`install_routes`）。
    WorldPolicyMismatch,
    /// 配置集与解析序号时不一致。
    ProfileSetMismatch,
    /// 路线/槽位边键或 profile 键派生规范 StableId 失败，违反 Identity v1 或编译限制（`bind`）。
    Identity(CanonicalIdentityViolation),
    /// route_id 不在已绑定路线表：`install_routes` 的世界修订与本 bind 不一致（裸字符串
    /// 载荷）；`bind` 内选项/路线表回查的构造点位于 validate 之后，属防御路径。
    UnknownRoute(String),
    /// catalog laneEdgeKey（路线或 slot）派生的 StableId 未登记在本修订；slot 边表与
    /// 边长回查的构造点在解析之后，属防御路径（`bind`）。
    UnknownEdge(String),
    /// profile 编制键 standard-car 派生的 StableId 未登记在配置集（`bind`）。
    UnknownProfile(String),
    /// slot 所在边不是其 portal lane 某条路线选项的首边，无法作为该路线的生成入口（`bind`）。
    SlotEdgeNotEntry {
        /// 涉事 spawn slot 的 ID。
        slot_id: String,
        /// 入口首边与 slot 所在边不符的路线 ID。
        route_id: String,
    },
    /// slot progress 非有限或为负（validate 已拦截，防御性），或四舍五入到毫米后
    /// 越出绑定边的 [0, 边长]（`bind`）。
    InvalidProgress {
        /// 进度非法的 spawn slot ID。
        slot_id: String,
    },
    /// 两个 slot 的米制 f64 值互异但取整后落在同一边同一毫米位置（`bind`；
    /// validate 按 f64 bit 去重后，在此补充毫米级去重检查）。
    DuplicateSlotPosition {
        /// 取整到毫米后与他 slot 同边同位重合的 spawn slot ID。
        slot_id: String,
    },
    /// 焦点路线的边序中没有任何带门机动路径出现两次以上，成环重复过门的观测合同不成立（`bind`）。
    FocusRouteNotRepeating {
        /// 不满足成环重复过门合同的焦点路线 ID。
        route_id: String,
    },
    /// 世界路线容量预检不足或 `register_route` 失败；失败时已尝试撤回本次句柄（`install_routes`）。
    RouteRegister(RouteError),
}

impl fmt::Display for BindError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PolicyRequired => {
                write!(formatter, "this network requires an explicit policy pin")
            }
            Self::UnknownPolicy(id) => write!(formatter, "policy {id} is absent from this network"),
            Self::ProfileSetMismatch => formatter.write_str("配置集与目录绑定不一致"),
            Self::WorldPolicyMismatch => {
                write!(formatter, "world policy differs from catalog selection")
            }
            Self::Catalog(error) => write!(formatter, "{error}"),
            Self::Identity(error) => {
                write!(formatter, "catalog identity is not Identity v1: {error:?}")
            }
            Self::UnknownRoute(id) => {
                write!(
                    formatter,
                    "catalog route_id {id:?} is not in this network revision"
                )
            }
            Self::UnknownEdge(id) => {
                write!(
                    formatter,
                    "catalog edge_id {id:?} is not in this network revision"
                )
            }
            Self::UnknownProfile(id) => {
                write!(
                    formatter,
                    "vehicle profile {id:?} is not in this profile set"
                )
            }
            Self::SlotEdgeNotEntry { slot_id, route_id } => write!(
                formatter,
                "slot {slot_id:?} edge is not the entry edge of route {route_id:?}"
            ),
            Self::InvalidProgress { slot_id } => {
                write!(
                    formatter,
                    "slot {slot_id:?} progress is outside the bound edge"
                )
            }
            Self::DuplicateSlotPosition { slot_id } => {
                write!(
                    formatter,
                    "slot {slot_id:?} collides with another slot at millimetre resolution"
                )
            }
            Self::FocusRouteNotRepeating { route_id } => {
                write!(
                    formatter,
                    "focus route {route_id:?} does not repeat any gated maneuver path"
                )
            }
            Self::RouteRegister(error) => write!(formatter, "register_route failed: {error}"),
        }
    }
}

impl std::error::Error for BindError {}

impl From<CatalogError> for BindError {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

/// 用 Identity v1 把 catalog 字符串绑到已安装共享路网修订的类型化序号。
///
/// 热路径不得再查这些字符串。调用方随后 `install_routes` 再 `spawn_vehicle`。
///
/// # Errors
///
/// 世界没有显式策略选择（[`BindError::PolicyRequired`]）、策略身份未在共享
/// 路网修订登记（[`BindError::UnknownPolicy`]）、catalog 校验失败（含引用未声明
/// 路线，包装为 [`BindError::Catalog`]）、稳定身份解析失败（`Identity` /
/// `UnknownEdge` / `UnknownProfile`）、slot 绑定入口边或进度非法
/// （`SlotEdgeNotEntry` / `InvalidProgress`）、focus 路线不满足重复约束
/// （`FocusRouteNotRepeating`）或 slot 位置重复（`DuplicateSlotPosition`）时
/// 返回相应 [`BindError`]；失败不产生部分绑定。
pub fn bind(
    catalog: &JunctionCatalog,
    revision: &SharedNetworkRevision,
    profile_set: &laneflow_static_network::CheckedParticipantProfileSet,
) -> Result<BoundJunctionCatalog, BindError> {
    validate(catalog)?;
    if catalog.profile_set_id != format!("{:x}", profile_set.id().as_digest()) {
        return Err(BindError::ProfileSetMismatch);
    }
    let policy_selection = catalog.policy_selection.resolve()?;
    match policy_selection {
        laneflow_runtime::WorldPolicySelection::NotRequired => {
            if [
                EntityKind::ManeuverGate,
                EntityKind::ConflictZone,
                EntityKind::ParticipantStream,
            ]
            .iter()
            .any(|kind| revision.traffic().entity_counts().count(*kind) != 0)
            {
                return Err(BindError::PolicyRequired);
            }
        }
        laneflow_runtime::WorldPolicySelection::Pinned(pin) => {
            if revision.identity().ordinal(pin.policy).is_none() {
                return Err(BindError::UnknownPolicy(pin.policy));
            }
        }
    }
    let mut routes = BTreeMap::new();
    for route in &catalog.routes {
        let mut edges = Vec::with_capacity(route.edge_ids.len());
        for edge_id in &route.edge_ids {
            edges.push(resolve_edge(revision, edge_id)?);
        }
        routes.insert(route.route_id.clone(), edges.into_boxed_slice());
    }
    for portal in &catalog.portals {
        for lane in &portal.lanes {
            for choice in &lane.route_choices {
                if !routes.contains_key(&choice.route_id) {
                    return Err(BindError::UnknownRoute(choice.route_id.clone()));
                }
            }
        }
    }

    let mut edges = BTreeMap::new();
    for slot in &catalog.spawn_slots {
        if edges.contains_key(&slot.edge_id) {
            continue;
        }
        let ordinal = resolve_edge(revision, &slot.edge_id)?;
        edges.insert(slot.edge_id.clone(), ordinal);
    }

    let mut profiles = BTreeMap::new();
    let ordinal = resolve_profile(profile_set, VEHICLE_PROFILE_KEY)?;
    profiles.insert(VEHICLE_PROFILE_KEY.to_owned(), ordinal);

    let mut spawn_slots = catalog
        .spawn_slots
        .iter()
        .map(|slot| bind_slot(catalog, slot, revision, &routes, &edges))
        .collect::<Result<Vec<_>, _>>()?;
    // catalog 校验按 f64 米制 bit 去重；绑定四舍五入到毫米后两个不同米值可能
    // 落在同一运行位置，这里按 (edge, progress_mm) 再去重一次。
    let mut bound_positions = HashSet::new();
    for slot in &spawn_slots {
        if !bound_positions.insert((slot.edge, slot.progress_mm)) {
            return Err(BindError::DuplicateSlotPosition {
                slot_id: slot.slot_id.clone(),
            });
        }
    }
    spawn_slots.sort_by(|left, right| {
        portal_rank(&left.portal_id)
            .cmp(&portal_rank(&right.portal_id))
            .then(left.lane_index.cmp(&right.lane_index))
            .then(left.progress_mm.cmp(&right.progress_mm))
            .then(left.slot_id.cmp(&right.slot_id))
    });

    let mut slot_index_by_id = HashMap::new();
    for (index, slot) in spawn_slots.iter().enumerate() {
        slot_index_by_id.insert(slot.slot_id.as_str(), index);
    }
    let mut route_index_by_id = HashMap::new();
    let mut route_exits = Vec::with_capacity(catalog.routes.len());
    let mut focus_route_indices = Vec::new();
    for route in &catalog.routes {
        let edges = routes
            .get(&route.route_id)
            .ok_or_else(|| BindError::UnknownRoute(route.route_id.clone()))?
            .clone();
        let exit_portal_index =
            u8::try_from(portal_rank(&route.exit_portal_id)).expect("portal count fits u8");
        if route.focus {
            focus_route_indices.push(route_exits.len());
        }
        route_index_by_id.insert(route.route_id.as_str(), route_exits.len());
        route_exits.push(BoundRouteExit {
            edges,
            exit_portal_index,
        });
    }
    // 焦点路线的合同是成环重复过门：绑定期验证每条焦点路线的边序里
    // 至少一条带门机动路径出现两次以上，否则下游观测场景拿不到重复
    // Gate occurrence。
    let path_count = revision
        .traffic()
        .entity_counts()
        .count(EntityKind::ManeuverPath);
    for &focus_index in &focus_route_indices {
        let route_edges = &route_exits[focus_index].edges;
        let repeats_gated_path = (0..path_count).any(|raw| {
            let Some(path) = revision
                .traffic()
                .maneuvers()
                .maneuver_path(laneflow_static_contract::ManeuverPathOrdinal::from_raw(raw))
            else {
                return false;
            };
            !path.maneuver_gates().is_empty()
                && route_edges
                    .windows(path.edges().len())
                    .filter(|window| *window == path.edges())
                    .count()
                    >= 2
        });
        if !repeats_gated_path {
            return Err(BindError::FocusRouteNotRepeating {
                route_id: catalog.routes[focus_index].route_id.clone(),
            });
        }
    }
    let mut portal_lanes = Vec::new();
    let mut portal_lane_indices = [(); PORTAL_IDS.len()].map(|_| Vec::new());
    for (portal_index, portal) in catalog.portals.iter().enumerate() {
        for lane in &portal.lanes {
            let entry_slot_index = *slot_index_by_id
                .get(lane.entry_spawn_slot_id.as_str())
                .expect("validate checked entry slot");
            let mut choices = Vec::with_capacity(lane.route_choices.len());
            let mut total_positive_weight = 0_u64;
            for choice in &lane.route_choices {
                let route_index = *route_index_by_id
                    .get(choice.route_id.as_str())
                    .ok_or_else(|| BindError::UnknownRoute(choice.route_id.clone()))?;
                choices.push(BoundRouteChoice {
                    route_index,
                    weight: choice.weight,
                });
                total_positive_weight += choice.weight;
            }
            let lane_slot = portal_lanes.len();
            portal_lane_indices[portal_index].push(lane_slot);
            portal_lanes.push(BoundPortalLane {
                portal_index: u8::try_from(portal_index).expect("portal count fits u8"),
                lane_index: lane.lane_index,
                entry_slot_index,
                choices,
                total_positive_weight,
            });
        }
    }
    drop(slot_index_by_id);
    drop(route_index_by_id);
    for slot in &mut spawn_slots {
        slot.portal_lane_index = portal_lanes
            .iter()
            .position(|lane| {
                lane.portal_index == slot.portal_index && lane.lane_index == slot.lane_index
            })
            .expect("validate checked portal lane");
        let lane = &portal_lanes[slot.portal_lane_index];
        slot.route_index = lane
            .choices
            .first()
            .expect("portal lane has route choices")
            .route_index;
    }

    Ok(BoundJunctionCatalog {
        policy_selection,
        network_revision: revision.network_revision(),
        profile_set_id: profile_set.id(),
        routes,
        edges,
        profiles,
        spawn_slots,
        route_exits,
        portal_lanes,
        portal_lane_indices,
        focus_route_indices,
    })
}

impl BoundJunctionCatalog {
    /// 对本世界每条 catalog 路线恰好 `register_route` 一次。失败时尝试撤回本次注册
    /// 的句柄。
    ///
    /// # Errors
    ///
    /// 世界策略选择与 catalog 绑定不一致（[`BindError::WorldPolicyMismatch`]）、
    /// 世界修订与 bind 不一致（裸 [`BindError::UnknownRoute`]）或
    /// `register_route` 失败（含容量预检，包装为 [`BindError::RouteRegister`]）
    /// 时返回；失败时尝试撤回本次已注册的句柄——命令游标耗尽时撤回同样失败，
    /// 已注册路线可能残留在世界中。
    pub fn install_routes(&self, world: &mut TrafficWorld) -> Result<Vec<RouteHandle>, BindError> {
        if world.profile_set_id() != self.profile_set_id {
            return Err(BindError::ProfileSetMismatch);
        }
        if world.policy_selection() != self.policy_selection {
            return Err(BindError::WorldPolicyMismatch);
        }
        if world.revision().network_revision() != self.network_revision {
            return Err(BindError::UnknownRoute(
                "TrafficWorld 修订与 catalog bind 不一致".to_owned(),
            ));
        }
        let needed = u32::try_from(self.route_exits.len()).expect("route count fits u32");
        if world.config().route_capacity() < needed {
            return Err(BindError::RouteRegister(RouteError::CapacityExceeded));
        }
        let mut handles = Vec::with_capacity(self.route_exits.len());
        for exit in &self.route_exits {
            match world.register_route(RouteRegisterInput::new(exit.edges.to_vec())) {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    for handle in handles.iter().rev().copied() {
                        let _ = world.remove_route(handle);
                    }
                    return Err(BindError::RouteRegister(error));
                }
            }
        }
        Ok(handles)
    }
}

fn bind_slot(
    catalog: &JunctionCatalog,
    slot: &SpawnSlotCatalogEntry,
    revision: &SharedNetworkRevision,
    routes: &BTreeMap<String, Box<[LaneEdgeOrdinal]>>,
    edges: &BTreeMap<String, LaneEdgeOrdinal>,
) -> Result<BoundSpawnSlot, BindError> {
    let edge = *edges
        .get(&slot.edge_id)
        .ok_or_else(|| BindError::UnknownEdge(slot.edge_id.clone()))?;
    let portal = catalog
        .portals
        .iter()
        .find(|portal| portal.id == slot.portal_id)
        .expect("validate checked portal");
    let lane = portal
        .lanes
        .iter()
        .find(|lane| lane.lane_index == slot.lane_index)
        .expect("validate checked portal lane");
    for choice in &lane.route_choices {
        let route_edges = routes
            .get(&choice.route_id)
            .ok_or_else(|| BindError::UnknownRoute(choice.route_id.clone()))?;
        if route_edges.first().copied() != Some(edge) {
            return Err(BindError::SlotEdgeNotEntry {
                slot_id: slot.slot_id.clone(),
                route_id: choice.route_id.clone(),
            });
        }
    }
    let length = *revision
        .traffic()
        .lane_lengths_millimetres()
        .get(edge.index())
        .ok_or_else(|| BindError::UnknownEdge(slot.edge_id.clone()))?;
    if !slot.progress.is_finite() || slot.progress < 0.0 {
        return Err(BindError::InvalidProgress {
            slot_id: slot.slot_id.clone(),
        });
    }
    let progress_mm = (slot.progress * 1_000.0).round_ties_even();
    if progress_mm < 0.0 || progress_mm > f64::from(length) {
        return Err(BindError::InvalidProgress {
            slot_id: slot.slot_id.clone(),
        });
    }
    let progress_mm = progress_mm as u32;
    Ok(BoundSpawnSlot {
        slot_id: slot.slot_id.clone(),
        portal_id: slot.portal_id.clone(),
        portal_index: u8::try_from(portal_rank(&slot.portal_id)).expect("portal count fits u8"),
        lane_index: slot.lane_index,
        portal_lane_index: 0,
        edge,
        progress_mm,
        route_index: 0,
    })
}

fn portal_rank(portal_id: &str) -> usize {
    PORTAL_IDS
        .iter()
        .position(|id| *id == portal_id)
        .expect("validate checked portal")
}

fn resolve_edge(revision: &SharedNetworkRevision, key: &str) -> Result<LaneEdgeOrdinal, BindError> {
    let stable = derive_canonical_stable_id_v1(EntityKind::LaneEdge, AUTHORING_NAMESPACE, key)
        .map_err(BindError::Identity)?;
    revision
        .identity()
        .ordinal(LaneEdgeId::from_untyped(stable))
        .ok_or_else(|| BindError::UnknownEdge(key.to_owned()))
}

fn resolve_profile(
    profile_set: &laneflow_static_network::CheckedParticipantProfileSet,
    key: &str,
) -> Result<VehicleProfileOrdinal, BindError> {
    let stable =
        derive_canonical_stable_id_v1(EntityKind::VehicleProfile, AUTHORING_NAMESPACE, key)
            .map_err(BindError::Identity)?;
    profile_set
        .ordinal(VehicleProfileId::from_untyped(stable))
        .ok_or_else(|| BindError::UnknownProfile(key.to_owned()))
}
