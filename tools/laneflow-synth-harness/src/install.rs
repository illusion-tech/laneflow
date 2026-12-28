use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::*;
use laneflow_static_contract::*;
use laneflow_static_network::*;
use laneflow_synth_generator::{Bundle, InitialState};

use crate::{Error, failure};

pub(crate) struct Sample {
    pub world: TrafficWorld,
    pub state: InitialState,
    pub handles: Vec<VehicleHandle>,
    pub routes: Vec<RouteHandle>,
    pub groups: Vec<Option<SignalGroupOrdinal>>,
    pub gates: Vec<Option<ManeuverGateOrdinal>>,
    /// L1 横移路线下标；首个下标用于区分 W、L 两种观测。
    pub lane_change_route: Option<usize>,
    pub lane_change_routes: Vec<usize>,
    /// (拍号，逻辑槽位，横移阶段，路线下标)；进入、交接、清空为 10、11、12。
    pub lane_change_journal: Vec<(u64, u16, u32, u32)>,
    pub lane_change_last_kind: Vec<u32>,
    /// 逐路线位置前缀和（毫米，含起点 0 与终点）：L 族边长非均匀，位置编码
    /// 由真实边长累计（W 族恒为 `EDGE_MM` 网格，不使用本表）。
    pub route_offsets: Vec<Vec<u64>>,
    pub initial: Vec<VehicleState>,
    pub previous: Vec<VehicleState>,
    pub bindings: Vec<Option<ParkingBinding>>,
    pub crossed: Vec<bool>,
    pub transitions: u64,
    /// 减速诊断：最大观测减速度、超 profile 计数及其具名例外归因（#1487）。
    pub deceleration: crate::decel::Counters,
    /// 车型最大加速度（毫米/秒²）：由配置集车型 视图派生，运动学语义
    /// 检查按车型上界判定（W 族 1.4、L 族 1.5，#1218）。
    pub max_accel_mm_s2: u32,
    /// 车型紧急减速度上限（毫米/秒²）：同一共享 profile 视图派生，减速
    /// 诊断按安装 profile 判超（W 族 6、L 族 9，#1243 T5）——不按场景族
    /// 硬编码第二套阈值，合法紧急制动不误计 `above_profile`。
    pub emergency_decel_mm_s2: u64,
    /// 车型舒适减速度（毫米/秒²）：同一共享 profile 视图派生，用于重算差带余数清除
    /// 的保持档位（#1869）。
    pub comfort_decel_mm_s2: u64,
    pub cursor: u64,
    pub trace_bytes: Vec<u8>,
    /// 共享验证会话（W1/W2 正式 run 接线；`None` 为 L 族专项或测试直装，
    /// 观测在有会话时记录规则触发、违反与见证，无会话时行为不变）。
    pub session: Option<laneflow_traffic_verification::session::Session>,
    /// 冻结输入身份（检查点/恢复对账用；空串表示未接线）。
    pub input_identity: String,
}

/// 配置集车型 视图派生的运动学判据：加减速度以毫米/秒² 计。
pub(crate) struct ProfileLimits {
    pub profile: VehicleProfileOrdinal,
    pub max_accel_mm_s2: u32,
    pub comfort_decel_mm_s2: u64,
    pub emergency_decel_mm_s2: u64,
}

pub(crate) fn checked_profiles(
    bundle: &Bundle,
) -> Result<std::sync::Arc<CheckedParticipantProfileSet>, Error> {
    let profiles =
        CheckedParticipantProfileSet::read(&bundle.files()["profiles.lfps"], FormatLimits::HARD)
            .map_err(|e| failure("LFPS", e))?;
    if bundle.manifest().profile_set_id != format!("{:x}", profiles.id().as_digest()) {
        return Err(Error::Invalid("清单与配置集标识不符".into()));
    }
    Ok(std::sync::Arc::new(profiles))
}

pub(crate) fn policy_selection(state: &InitialState) -> Result<WorldPolicySelection, Error> {
    Ok(WorldPolicySelection::Pinned(PolicyPin {
        policy: state
            .policy_id
            .parse()
            .map_err(|e| failure("policy id", e))?,
    }))
}

/// 由配置集车型视图派生运动学判据（#1243 T5）。安装与恢复两侧共用同一事实源。
pub(crate) fn profile_limits(
    profiles: &laneflow_static_network::CheckedParticipantProfileSet,
    state: &InitialState,
) -> Result<ProfileLimits, Error> {
    let profile = profiles
        .ordinal(
            state
                .vehicle_profile_id
                .parse::<VehicleProfileId>()
                .map_err(|e| failure("profile id", e))?,
        )
        .ok_or_else(|| failure("profile", "missing"))?;
    let view = profiles
        .get(profile)
        .ok_or_else(|| failure("profile view", "missing"))?;
    let max_accel_mm_s2 = (f64::from(view.max_accel()) * 1_000.0).round().max(0.0) as u32;
    let decel_mm_s2 = |value: f32| (f64::from(value) * 1_000.0).round().max(0.0) as u64;
    Ok(ProfileLimits {
        profile,
        max_accel_mm_s2,
        comfort_decel_mm_s2: decel_mm_s2(view.comfort_decel()),
        emergency_decel_mm_s2: decel_mm_s2(view.emergency_decel()),
    })
}

/// W 参考域校验（lf-synth-execution-2 §1）：独立信号许可参考判定的适用
/// 条件一次性核对，安装与恢复两侧共用——W 路线为 entry→exit 两边且 entry
/// 边长 5 130 m、每条信号路线唯一 Gate（安装循环已钉住）、门政策在全部
/// 参与者类别下解析为 `ProtectedGroup` 且无独立禁止、受检 profile 的紧急
/// 减速度原始值恰为 6.0 m/s²（派生整数 6 000）。四舍五入结果等于 6000
/// 不等于原始值精确——两者同时核对。差带余数清除的重算另要求舒适减速度
/// 原始值恰为 2.0 m/s²（#1869）。换道族无信号门，不适用本判定。
/// 生成器演进后条件不再成立时在此失败，参考判定不得静默套用旧假设。
pub(crate) fn validate_w_signal_reference_domain(
    revision: &SharedNetworkRevision,
    profiles: &laneflow_static_network::CheckedParticipantProfileSet,
    state: &InitialState,
    route_offsets: &[Vec<u64>],
    emergency_decel_mm_s2: u64,
) -> Result<(), Error> {
    if state.identity.lane_change().is_some() {
        return Ok(());
    }
    let identity = revision.identity();
    let relations = revision.traffic().relations();
    let profile = profiles
        .ordinal(
            state
                .vehicle_profile_id
                .parse::<VehicleProfileId>()
                .map_err(|e| failure("profile id", e))?,
        )
        .ok_or_else(|| failure("profile", "missing"))?;
    let profile_view = profiles
        .get(profile)
        .ok_or_else(|| failure("profile view", "missing"))?;
    crate::require(
        profile_view.emergency_decel() == 6.0 && emergency_decel_mm_s2 == 6_000,
        || "参考许可要求受检 profile 紧急减速度恰为 6.0 m/s²（6000）".into(),
    )?;
    crate::require(profile_view.comfort_decel() == 2.0, || {
        "差带余数重算要求受检 profile 舒适减速度恰为 2.0 m/s²".into()
    })?;
    let policy = identity
        .ordinal(
            state
                .policy_id
                .parse::<RightOfWayPolicySetId>()
                .map_err(|e| failure("policy id", e))?,
        )
        .ok_or_else(|| failure("policy", "missing"))?;
    let policy_view = revision
        .policy()
        .policy(policy)
        .ok_or_else(|| failure("policy view", "missing"))?;
    for (route_rank, route) in state.routes.iter().enumerate() {
        let Some(group_id) = &route.signal_group_id else {
            continue;
        };
        crate::require(
            route.edge_ids.len() == 2 && route_offsets[route_rank][1] == 5_130_000,
            || format!("W 信号路线须为 entry→exit 且 entry 边长 5 130 m：route={route_rank}"),
        )?;
        let group = identity
            .ordinal(
                group_id
                    .parse::<SignalGroupId>()
                    .map_err(|e| failure("group id", e))?,
            )
            .ok_or_else(|| failure("group", "missing"))?;
        let gate = relations
            .signal_group(group)
            .ok_or_else(|| failure("group relations", "missing"))?
            .gates()[0];
        let classes = policy_view.gate_classes(gate);
        crate::require(
            !classes.is_empty()
                && classes.iter().all(|class| {
                    class.interpretation() == GateInterpretation::ProtectedGroup
                        && class.prohibition() == GateProhibition::None
                }),
            || format!("W 信号门政策须为 ProtectedGroup 且无独立禁止：route={route_rank}"),
        )?;
    }
    Ok(())
}

/// W 车身分离快路径的域绑定（设计 §5.2）：受检一维走廊要求每条路线的
/// 两条边恰为 `EDGE_MM` 网格（`position` 的“边序 × 网格 + 进度”坐标
/// 忠实反映物理空间）、路线内两边不别名、不同路线不共享物理边（不同
/// `rank / 25` 走廊不共享需互检的物理车身空间）。任一前提不成立即拒绝
/// 快路径，不仅凭 `rank / 25` 推断空间隔离；安装与恢复均执行。
pub(crate) fn validate_w_corridor_binding(
    state: &InitialState,
    route_offsets: &[Vec<u64>],
) -> Result<(), Error> {
    if state.identity.lane_change().is_some() {
        return Ok(());
    }
    let mut seen_edges = std::collections::HashSet::new();
    for (route_rank, route) in state.routes.iter().enumerate() {
        crate::require(
            route.edge_ids.len() == 2
                && route_offsets[route_rank].len() == 3
                && route_offsets[route_rank][1] == 5_130_000
                && route_offsets[route_rank][2] == 2 * 5_130_000,
            || format!("W 走廊须为两条 5 130 m 边的一维网格：route={route_rank}"),
        )?;
        crate::require(route.edge_ids[0] != route.edge_ids[1], || {
            format!("W 走廊两条边不得别名：route={route_rank}")
        })?;
        for id in &route.edge_ids {
            crate::require(seen_edges.insert(id.as_str()), || {
                format!("W 走廊不得与其他路线共享物理边：route={route_rank} edge={id}")
            })?;
        }
    }
    Ok(())
}

impl Sample {
    pub(crate) fn step(&mut self, input: TickInput) -> Result<StepOutcome, Error> {
        let tick = self.world.tick_index().saturating_add(1);
        let result = if self.lane_change_route.is_some() {
            let requests =
                crate::handoff::requests(&self.world, &self.state, &self.handles, &self.routes)
                    .map_err(Error::Invalid)?;
            self.world.step_with_route_handoffs(input, &requests)
        } else {
            self.world.step(input)
        };
        result.map_err(|error| failure(&format!("step {tick}"), error))
    }

    pub fn new(bundle: &Bundle, execution: ExecutionConfig) -> Result<Self, Error> {
        let input = check_canonical_network_input(
            bundle.files()["network.lfca"].as_slice(),
            FormatLimits::HARD,
        )
        .map_err(|e| failure("LFCA", e))?;
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(2 * 1_024 * 1_024 * 1_024, 2 * 1_024 * 1_024 * 1_024),
            ),
        )
        .map_err(|e| failure("shared revision", e))?;
        let profiles = checked_profiles(bundle)?;
        let state: InitialState = serde_json::from_slice(&bundle.files()["state.json"])?;
        let identity = revision.identity();
        let ProfileLimits {
            profile,
            max_accel_mm_s2,
            comfort_decel_mm_s2,
            emergency_decel_mm_s2,
        } = profile_limits(&profiles, &state)?;
        let origin = *revision.canonical_origin();
        let source = PublishedLfcaReference::new(
            "fixture://lf-synth-harness",
            origin.canonical_artifact_digest(),
            origin.canonical_artifact_byte_length(),
            origin.network_revision(),
        )
        .map_err(|e| failure("source", e))?;
        let lane_change_routes: Vec<usize> = state
            .routes
            .iter()
            .enumerate()
            .filter(|(_, route)| route.handoff.is_some())
            .map(|(index, _)| index)
            .collect();
        let lane_change_route = lane_change_routes.first().copied();
        let config = world_config(&state)?;
        let mut world = TrafficWorld::install(laneflow_runtime::WorldInstallInput {
            profiles: profiles.clone(),
            revision: revision.clone(),
            config,
            execution,
            source: CommittedNetworkSource::Published { reference: source },
            world_id: laneflow_runtime::WorldId::new(0),
            policy_selection: policy_selection(&state)?,
        })
        .map_err(|e| failure("install", e))?;
        let mut routes = Vec::new();
        let mut groups = Vec::new();
        let mut gates = Vec::new();
        for route in &state.routes {
            let (group, gate) = match &route.signal_group_id {
                Some(group_id) => {
                    let group = identity
                        .ordinal(
                            group_id
                                .parse::<SignalGroupId>()
                                .map_err(|e| failure("group id", e))?,
                        )
                        .ok_or_else(|| failure("group", "missing"))?;
                    let group_view = revision
                        .traffic()
                        .relations()
                        .signal_group(group)
                        .ok_or_else(|| failure("group relations", "missing"))?;
                    crate::require(group_view.gates().len() == 1, || {
                        "每条路线必须有唯一信号 Gate".into()
                    })?;
                    (Some(group), Some(group_view.gates()[0]))
                }
                // L 族无信号准入路线（换道簇/背景）：无信号组与 Gate。
                None => (None, None),
            };
            gates.push(gate);
            routes.push(crate::handoff::register_route(&mut world, route).map_err(Error::Invalid)?);
            groups.push(group);
        }
        let mut handles = Vec::new();
        for vehicle in &state.vehicles {
            let route = routes[vehicle.route_rank as usize];
            let on_lane_change_route = lane_change_routes.contains(&(vehicle.route_rank as usize));
            let handle = if vehicle.status == "active" {
                let spawn = VehicleSpawnInput::new(
                    profile,
                    route,
                    vehicle.edge_occurrence,
                    vehicle.progress_mm,
                    vehicle.speed_mm_per_s,
                );
                world
                    .spawn_vehicle(if on_lane_change_route {
                        // 两侧换道者沿各自源车道的开放入口装载。
                        spawn.with_open_entrance()
                    } else {
                        spawn
                    })
                    .map_err(|e| failure("spawn", e))?
            } else {
                let space = identity
                    .ordinal(
                        vehicle
                            .parking_space_id
                            .as_deref()
                            .ok_or_else(|| failure("parking id", "missing"))?
                            .parse::<ParkingSpaceId>()
                            .map_err(|e| failure("parking id", e))?,
                    )
                    .ok_or_else(|| failure("parking space", "missing"))?;
                world
                    .spawn_parked_vehicle(
                        ParkedVehicleSpawnInput::new(
                            profile,
                            route,
                            vehicle.edge_occurrence,
                            vehicle.progress_mm,
                        ),
                        ParkingTarget::ExplicitSpace(space),
                    )
                    .map_err(|e| failure("parked spawn", e))?
                    .vehicle
            };
            let actual = world
                .vehicle(handle)
                .ok_or_else(|| failure("spawn state", "missing"))?;
            crate::require(
                actual.profile() == profile
                    && actual.route() == route
                    && actual.route_edge_index() == vehicle.edge_occurrence
                    && actual.progress_mm() == vehicle.progress_mm
                    && actual.speed_mm_s() == vehicle.speed_mm_per_s
                    && actual.carry_um() == 0
                    && actual.status()
                        == if vehicle.status == "active" {
                            VehicleStatus::Active
                        } else {
                            VehicleStatus::Parked
                        },
                || format!("初始状态与目录不符 rank={}", vehicle.logical_rank),
            )?;
            handles.push(handle);
        }
        let initial: Vec<_> = handles.iter().map(|&h| world.vehicle(h).unwrap()).collect();
        let bindings = handles.iter().map(|&h| world.parking_binding(h)).collect();
        let cursor = world.command_cursor();
        let route_offsets = route_position_offsets(&state, &revision)?;
        validate_w_signal_reference_domain(
            &revision,
            &profiles,
            &state,
            &route_offsets,
            emergency_decel_mm_s2,
        )?;
        validate_w_corridor_binding(&state, &route_offsets)?;
        let lane_change_slots = state
            .identity
            .lane_change()
            .map_or(0, |params| params.clusters * params.changers_per_cluster)
            as usize;
        Ok(Self {
            world,
            state,
            handles,
            routes,
            groups,
            gates,
            lane_change_route,
            lane_change_routes,
            lane_change_journal: Vec::new(),
            lane_change_last_kind: vec![0; lane_change_slots],
            route_offsets,
            previous: initial.clone(),
            crossed: vec![false; initial.len()],
            trace_bytes: Vec::with_capacity(initial.len() * 32),
            initial,
            bindings,
            transitions: 0,
            deceleration: crate::decel::Counters::default(),
            max_accel_mm_s2,
            emergency_decel_mm_s2,
            comfort_decel_mm_s2,
            cursor,
            session: None,
            input_identity: String::new(),
        })
    }
}

/// 按人口与路线出现数为安装和恢复设置相同容量，L1 路线另含下游路口。
pub(crate) fn world_config(state: &InitialState) -> Result<WorldConfig, Error> {
    let mut input = WorldConfigInput {
        vehicle_capacity: state.identity.scale,
        route_capacity: state.routes.len() as u32,
        route_edge_occurrence_capacity: state.routes.len() as u64 * 2,
        route_conflict_occurrence_capacity: 0,
        fixed_delta_time_ms: u64::from(state.identity.fixed_delta_ms),
    };
    let cluster_routes = state
        .routes
        .iter()
        .filter(|route| route.handoff.is_some())
        .count() as u64;
    if cluster_routes > 0 {
        input.vehicle_capacity = state.vehicles.len() as u32;
        input.route_edge_occurrence_capacity = state
            .routes
            .iter()
            .map(|route| route.edge_ids.len() as u64)
            .sum();
        // 每条动态路线经过同一簇的下游路口。
        input.route_conflict_occurrence_capacity = cluster_routes.saturating_mul(2).max(16);
    }
    let config = WorldConfig::try_new(input).map_err(|error| failure("world config", error))?;
    crate::handoff::configure_world(state, config).map_err(Error::Invalid)
}

/// 逐路线真实边长前缀和（毫米）：位置编码不假设边长均匀（#1218 L 族）。
pub(crate) fn route_position_offsets(
    state: &InitialState,
    revision: &SharedNetworkRevision,
) -> Result<Vec<Vec<u64>>, Error> {
    let lengths = revision.traffic().lane_lengths_millimetres();
    let mut offsets = Vec::with_capacity(state.routes.len());
    for route in &state.routes {
        let mut row = Vec::with_capacity(route.edge_ids.len() + 1);
        let mut accumulated = 0_u64;
        row.push(0);
        for id in &route.edge_ids {
            let id = id
                .parse::<LaneEdgeId>()
                .map_err(|e| failure("edge id", e))?;
            let ordinal = revision
                .identity()
                .ordinal(id)
                .ok_or_else(|| failure("edge", "missing"))?;
            accumulated += u64::from(lengths[ordinal.raw() as usize]);
            row.push(accumulated);
        }
        offsets.push(row);
    }
    Ok(offsets)
}
