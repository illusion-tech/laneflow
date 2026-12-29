use std::sync::Arc;

#[cfg(test)]
use std::cell::Cell;

use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, ManeuverGateOrdinal, ManeuverPathOrdinal, ParkingSpaceOrdinal,
    ParticipantClassOrdinal, SignalAspect, SignalControllerOrdinal, SignalGroupOrdinal,
};
use laneflow_static_network::{SharedNetworkRevision, VehicleProfileView};

use crate::admin::migration_journal::VehicleDelta;
use crate::kernel::conflict::ConflictAcquireError;
use crate::kernel::occupancy::OccupancyIndex;
use crate::kernel::parking::ParkingRuntimeState;
use crate::kernel::tables::{
    CompiledRoute, ConflictCapabilityError, ConflictCapabilityOptions, RouteSlot, VehicleSlot,
    check_conflict_authority_with_options, check_conflict_capability_with_options,
    check_conflict_downstream_clearance, compile_route, occupancy_front_gap, route_access_denied,
};
use crate::kernel::waiting::{WaitingQueueLink, WaitingZoneState};
use crate::{
    CommittedNetworkSource, CommittedPoseSourceError, CommittedSignalGroupBatch, InstallError,
    ObservationStateSequence, ParkingBinding, ParkingFacilityCounts, ParkingPoolCounts,
    ParkingSpaceState, ParkingTarget, PoseSource, ReplaceError, RouteError, RouteHandle,
    RouteRegisterInput, SpawnError, StepError, StepOutcome, TickInput, TrafficWorld, VehicleHandle,
    VehicleReplaceBlock, VehicleReplaceRecord, VehicleSpawnInput, VehicleState, VehicleStatus,
    WorldConfig,
};

/// 只在世界安装边界选择一次整组数值入口；普通构建不读取诊断环境变量。
fn install_motion_kernel() -> laneflow_motion_kernel::Kernel {
    #[cfg(feature = "motion-kernel-evidence")]
    if let Ok(requested) = std::env::var("LANEFLOW_MOTION_BACKEND") {
        use laneflow_motion_kernel::{Backend, Kernel};
        let backend = match requested.as_str() {
            "auto" => return Kernel::detect(),
            "scalar" => Backend::Scalar,
            "avx2" => Backend::Avx2,
            "avx512" => Backend::Avx512,
            _ => panic!("invalid LANEFLOW_MOTION_BACKEND: {requested}"),
        };
        return Kernel::for_backend(backend).expect("requested motion backend is unsupported");
    }
    laneflow_motion_kernel::Kernel::detect()
}

#[cfg(test)]
thread_local! {
    static OVERLAP_BLOCKER_INSPECTIONS: Cell<usize> = const { Cell::new(0) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: OVERLAP_BLOCKER_INSPECTIONS);

/// 测试专用：重置生成重叠阻塞检查计数。
#[cfg(test)]
pub(super) fn reset_overlap_blocker_inspections() {
    OVERLAP_BLOCKER_INSPECTIONS.set(0);
}

/// 测试专用：读取生成重叠阻塞检查的累计次数。
#[cfg(test)]
pub(super) fn overlap_blocker_inspections() -> usize {
    OVERLAP_BLOCKER_INSPECTIONS.get()
}

/// 测试专用：记录一次生成重叠阻塞检查。
#[cfg(test)]
pub(super) fn count_overlap_blocker_inspection() {
    OVERLAP_BLOCKER_INSPECTIONS.set(OVERLAP_BLOCKER_INSPECTIONS.get() + 1);
}

#[cfg(test)]
thread_local! {
    static COMMAND_OCCUPANCY_YIELDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 测试专用：取出命令在占用索引重建点让出的次数并清零。
#[cfg(test)]
pub(crate) fn take_command_occupancy_yields() -> u64 {
    COMMAND_OCCUPANCY_YIELDS.replace(0)
}

/// 宿主指定的世界身份。同一宿主进程内一个身份只属于一个逻辑世界，快照恢复沿用该值。
///
/// 安装输入要求显式的身份，整数通过 [`Self::new`] 构造。
///
/// ```compile_fail,E0308
/// use laneflow_runtime::WorldInstallInput;
/// fn retag(mut input: WorldInstallInput) { input.world_id = 42_u64; }
/// ```
///
/// ```compile_fail,E0277
/// use laneflow_runtime::WorldId;
/// let id: WorldId = 42_u64.into();
/// ```
///
/// 世界世代由 Runtime 签发，不能用作宿主世界身份。
///
/// ```compile_fail,E0308
/// use laneflow_runtime::{WorldGeneration, WorldInstallInput};
/// fn retag(mut input: WorldInstallInput) { input.world_id = WorldGeneration::INITIAL; }
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct WorldId(u64);

impl WorldId {
    /// 从宿主分配的值构造身份，接受完整的 `u64` 值域。
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 取得宿主值，供存储、编码或外部接口使用。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for WorldId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

/// 活动世界世代。安装时从 [`Self::INITIAL`] 开始，每次成功换绑活动聚合时递增。
///
/// 字段保持私有：调用方应从 [`TrafficWorld::world_generation`] 取得当前值，
/// 再把它绑定到切换、观测或 Routing 会话，而不是自行猜测世代。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WorldGeneration(u64);

/// 机动路径出现记录的定位锚点：精确出现记录下标或入口路线边下标。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ManeuverOccurrenceAnchor {
    OccurrenceIndex(u32),
    EntryRouteEdgeIndex(u32),
}

/// 已解析的机动路径锚点：出现记录下标、出/入口路线边下标与门所在 hop。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedManeuverAnchor {
    pub(crate) occurrence_index: u32,
    pub(crate) entry_route_edge_index: u32,
    pub(crate) exit_route_edge_index: u32,
    pub(crate) gate_hop: u32,
}

/// 由 reservation 级证明派生的下游资源声明计划：绑定路线与声明目标。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReservationDownstreamClaimPlan {
    route: RouteHandle,
    plan: crate::kernel::conflict::DownstreamClaimPlan,
    min_gap_mm: u32,
    stack_gap_mm: u32,
    /// 是否按叠放取得，即终点在单车授权之后。
    stacked: bool,
    /// 间距段并入声明的边数。
    gap_edges: usize,
}

/// 一次授权的终点。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AuthorizedEnd {
    pub(crate) target: crate::DownstreamRoutePoint,
    /// 其后须留出的间距。
    pub(crate) gap_mm: u32,
    /// 是否按叠放取得。
    pub(crate) stacked: bool,
}

impl ReservationDownstreamClaimPlan {
    pub(crate) const fn end(self) -> AuthorizedEnd {
        AuthorizedEnd {
            target: self.target(),
            gap_mm: self.gap_mm(),
            stacked: self.stacked,
        }
    }

    /// 派生物理区间所需的原始容量。
    #[must_use]
    pub(crate) const fn raw_interval_capacity(self) -> usize {
        self.plan.raw_interval_capacity() + self.gap_edges
    }

    pub(crate) const fn stacked(self) -> bool {
        self.stacked
    }

    /// 本车须在授权终点之后留出的间距：按叠放取得时是叠放间距，否则是最小间距。
    pub(crate) const fn gap_mm(self) -> u32 {
        if self.stacked {
            self.stack_gap_mm
        } else {
            self.min_gap_mm
        }
    }

    /// 下游声明必须覆盖到的路线目标点。
    pub(crate) const fn target(self) -> crate::DownstreamRoutePoint {
        self.plan.target()
    }
}

impl WorldGeneration {
    /// 新安装世界的初始世代。
    pub const INITIAL: Self = Self(0);

    /// 用于日志、诊断与同进程绑定的精确 `u64` 值。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// 以 checked arithmetic 派生下一世代；`u64` 耗尽时返回 `None`。
    pub(crate) const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// 测试专用：从原始 `u64` 构造世代值。
    #[cfg(test)]
    pub(crate) const fn from_raw_for_test(value: u64) -> Self {
        Self(value)
    }
}

/// 路线某 hop 处机动门的只读定位（#285 复杂路口观测 G1 §2）。
///
/// 这是位置观察，不是通行许可、停止原因或下一步预测；当前 pose 仍通过
/// Session 的封闭提取入口获得，Gate 几何只能用于静态调试标记。`route` 与
/// `hop` 一起标识本世界中的路线出现位置；`gate` 是当前共享静态路网内的静态
/// 序号。它们不得跨世界、世代或修订直接复用；跨独立运行的比较使用调用方
/// 路线身份、hop 和从相应修订解析的静态稳定身份，不比较 raw handle 字面值。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteGateObservation {
    route: RouteHandle,
    hop: u32,
    gate: ManeuverGateOrdinal,
    edge: LaneEdgeOrdinal,
    progress_mm: u32,
}

impl RouteGateObservation {
    /// 定位所属的本世界路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }

    /// 路线出现位置的 hop 下标；Gate 位于该 hop 的 from-edge 末端。
    #[must_use]
    pub const fn hop(self) -> u32 {
        self.hop
    }

    /// 当前共享静态路网内的静态机动门序号。
    #[must_use]
    pub const fn gate(self) -> ManeuverGateOrdinal {
        self.gate
    }

    /// 该 hop 的 from-edge。
    #[must_use]
    pub const fn edge(self) -> LaneEdgeOrdinal {
        self.edge
    }

    /// Gate 在 from-edge 上的整数毫米进度（即该边的共享静态路网全长）。
    #[must_use]
    pub const fn progress_mm(self) -> u32 {
        self.progress_mm
    }
}

struct UnparkedVehicleAuthority {
    class: ParticipantClassOrdinal,
    length_mm: u32,
    maneuver_traversal: Option<crate::ManeuverTraversalState>,
    waiting_membership: Option<crate::WaitingMembership>,
}

/// 换道记录依赖完整的车辆映射。私有恢复世界在得到双侧占用后统一核验车身重叠。
#[derive(Clone, Copy, Default)]
pub(crate) struct RestoreAdmission {
    pub(crate) conflict_authority: bool,
    pub(crate) defer_overlap: bool,
}

/// 预检并行段数上限；栈上布尔数组，不分配。
const PREFLIGHT_MAX_PARTS: usize = 256;

impl crate::kernel::state::WorldState {
    /// 构造覆盖 committed、derived 与 workspace 三段的 Conflict 只读视图。
    pub(crate) fn conflict_read(&self) -> crate::kernel::conflict::ConflictRead<'_> {
        crate::kernel::conflict::ConflictRead::new(
            &self.committed.conflict,
            &self.derived.conflict,
            &self.workspace.conflict,
        )
    }

    /// 安装与恢复共用交通准入；不校验执行能力，也不创建辅助线程。
    ///
    /// 仅供私有准备过程使用。调用方必须在最终交通状态合法后验证执行配置，
    /// 才能向宿主返回；fresh restore 还须先完成路线、车辆与资源重建。
    pub(crate) fn prepare_traffic_state(
        revision: Arc<SharedNetworkRevision>,
        profiles: Arc<laneflow_static_network::CheckedParticipantProfileSet>,
        config: WorldConfig,
        source: CommittedNetworkSource,
        world_id: WorldId,
        policy_selection: crate::WorldPolicySelection,
    ) -> Result<Self, InstallError> {
        let installed = revision.canonical_origin().network_revision();
        if source.network_revision() != installed {
            return Err(InstallError::SourceRevisionMismatch {
                source_revision: source.network_revision(),
                installed_revision: installed,
            });
        }
        if !source.diff_base_corresponds_to(*revision.canonical_origin()) {
            return Err(InstallError::EditableDiffBaseMismatch);
        }
        let expected_profiles = profiles;
        let profiles = laneflow_static_network::ResolvedVehicleProfiles::bind(
            &revision,
            Arc::clone(&expected_profiles),
        )?;
        let dt = config.fixed_delta_time_ms();
        validate_signal_programs(revision.as_ref(), dt)?;
        let policy_binding =
            crate::kernel::policy::WorldPolicyBinding::install(&revision, policy_selection, dt)?;
        let turns = crate::kernel::clearance::TurnBinding::bind(
            &revision,
            &source,
            &profiles,
            &policy_binding,
            dt,
        )?;
        let group_count = usize::try_from(
            revision
                .traffic()
                .entity_counts()
                .count(EntityKind::SignalGroup),
        )
        .expect("signal group count fits usize");
        let space_count = usize::try_from(
            revision
                .traffic()
                .entity_counts()
                .count(EntityKind::ParkingSpace),
        )
        .expect("parking space count fits usize");
        let facility_count = usize::try_from(
            revision
                .traffic()
                .entity_counts()
                .count(EntityKind::ParkingFacility),
        )
        .expect("parking facility count fits usize");
        let waiting_zone_count = usize::try_from(
            revision
                .traffic()
                .entity_counts()
                .count(EntityKind::WaitingZone),
        )
        .expect("waiting zone count fits usize");
        let vehicle_capacity = usize::try_from(config.vehicle_capacity()).unwrap_or(0);
        let route_capacity = usize::try_from(config.route_capacity()).unwrap_or(0);
        let conflict_arbiter =
            crate::kernel::conflict::ConflictArbiter::install(&revision, vehicle_capacity)
                .map_err(map_conflict_install_error)?;
        let world_generation = WorldGeneration::INITIAL;
        let (conflict, conflict_indexes, conflict_workspace) = conflict_arbiter.into_parts();
        let conflict_eligibility = Vec::with_capacity(vehicle_capacity);
        let conflict_candidates = Vec::with_capacity(vehicle_capacity);
        let conflict_candidate_order = Vec::with_capacity(vehicle_capacity);
        let conflict_schedule = crate::kernel::conflict_tick::ConflictSchedule::default();
        let conflict_candidate_cells = Vec::new();
        let conflict_candidate_downstream = Vec::new();
        let conflict_cell_work = Vec::new();
        let conflict_downstream_work = Vec::new();
        let conflict_grants = Vec::with_capacity(vehicle_capacity);
        let conflict_motion_by_vehicle = vec![None; vehicle_capacity].into_boxed_slice();
        let conflict_next_eligibility = vec![None; vehicle_capacity].into_boxed_slice();
        let conflict_passage_transitions = Vec::new();
        let conflict_changed_owners = Vec::with_capacity(vehicle_capacity);
        let waiting_dependencies =
            crate::kernel::waiting_dependencies::WaitingDependencies::default();
        let conflict_staged_decisions = Vec::with_capacity(vehicle_capacity);
        let latest_conflict_decisions = Vec::with_capacity(vehicle_capacity);
        let tick_index = 0;
        let time_ms = 0;
        let command_cursor = 0;
        let event_cursor = 0;
        let observation_state_sequence = ObservationStateSequence::INITIAL;
        let signal_aspects = vec![SignalAspect::Red; group_count].into_boxed_slice();
        let next_signal_aspects = vec![SignalAspect::Red; group_count].into_boxed_slice();
        let routes = Vec::with_capacity(route_capacity);
        let free_routes = Vec::with_capacity(route_capacity);
        let live_route_count = 0;
        let live_route_edge_occurrence_count = 0;
        let live_route_conflict_occurrence_count = 0;
        let vehicles = crate::kernel::vehicle_store::VehicleStore::with_capacity(vehicle_capacity);
        let free_vehicles = Vec::with_capacity(vehicle_capacity);
        let live_order = Vec::with_capacity(vehicle_capacity);
        let active_order = Vec::with_capacity(vehicle_capacity);
        let parking = ParkingRuntimeState::new(space_count, facility_count, vehicle_capacity);
        let waiting_zones =
            vec![WaitingZoneState::default(); waiting_zone_count].into_boxed_slice();
        let waiting_queue_ends =
            vec![crate::kernel::waiting::WaitingQueueEnds::default(); waiting_zone_count]
                .into_boxed_slice();
        let waiting_links = vec![WaitingQueueLink::default(); vehicle_capacity].into_boxed_slice();
        let waiting_occupied_storage_mm = vec![0_u64; waiting_zone_count].into_boxed_slice();
        let waiting_member_rows = Vec::with_capacity(vehicle_capacity);
        let waiting_claims = Vec::with_capacity(vehicle_capacity);
        let waiting_plans = Vec::with_capacity(vehicle_capacity);
        let waiting_plan_by_vehicle = vec![None; vehicle_capacity].into_boxed_slice();
        let next_state_by_vehicle = vec![0; vehicle_capacity].into_boxed_slice();
        let waiting_staged_decisions = Vec::new();
        let staged_transition_events = Vec::new();
        let waiting_next_counters = vec![0; waiting_zone_count].into_boxed_slice();
        let waiting_staged_occupancy = vec![0; waiting_zone_count].into_boxed_slice();
        let waiting_staged_storage_mm = vec![0; waiting_zone_count].into_boxed_slice();
        let latest_waiting_decisions = Vec::new();
        let latest_transition_events = Vec::new();
        let next_states = Vec::with_capacity(vehicle_capacity);
        let motion_next = super::motion_updates::MotionUpdates::with_capacity(vehicle_capacity);
        let (occupancy, occupancy_scratch) = OccupancyIndex::with_capacity(0, 0);
        let admin = crate::admin::state::AdministrativeState::new(dt, &expected_profiles);
        let mut stack_gaps_mm = Vec::with_capacity(profiles.classes().len());
        let profile_bounds = super::profile_bounds::ProfileSearchBounds::from_profiles(
            revision.traffic(),
            config,
            profiles.vehicles(),
            &mut stack_gaps_mm,
        );
        let mut world = Self {
            binding: crate::kernel::state::WorldBindingState {
                turns,
                profiles,
                revision,
                source,
                world_id,
                world_generation,
                config,
                policy_binding,
                stack_gaps_mm: stack_gaps_mm.into_boxed_slice(),
                profile_bounds,
            },
            committed: crate::kernel::state::CommittedWorldState {
                handoffs: Vec::new(),
                conflict,
                conflict_eligibility: conflict_eligibility.into(),
                latest_conflict_decisions,
                tick_index,
                time_ms,
                command_cursor,
                event_cursor,
                observation_state_sequence,
                signal_aspects,
                routes,
                free_routes,
                live_route_count,
                live_route_edge_occurrence_count,
                live_route_conflict_occurrence_count,
                vehicles,
                free_vehicles,
                live_order,
                parking,
                waiting_zones,
                latest_waiting_decisions,
                latest_transition_events,
            },
            derived: crate::kernel::state::DerivedIndexes {
                handoff_plans: Vec::new(),
                conflict: conflict_indexes,
                active_order,
                live_order_index: Default::default(),
                waiting_queue_ends,
                waiting_links,
                waiting_occupied_storage_mm,
                waiting_member_rows,
                occupancy,
                spawn_overlap: Default::default(),
                spawn_contenders: Default::default(),
            },
            workspace: crate::kernel::state::TickWorkspace {
                conflict: conflict_workspace,
                conflict_candidates,
                conflict_candidate_order,
                conflict_schedule,
                conflict_candidate_cells,
                conflict_candidate_downstream,
                conflict_cell_work,
                conflict_downstream_work,
                conflict_grants,
                conflict_motion_by_vehicle,
                conflict_next_eligibility,
                conflict_table_writes: Default::default(),
                committed_check: Default::default(),
                conflict_passage_transitions,
                conflict_changed_owners,
                waiting_dependencies,
                conflict_staged_decisions,
                next_signal_aspects,
                waiting_claims,
                waiting_plans,
                waiting_plan_by_vehicle,
                next_state_by_vehicle,
                waiting_staged_decisions,
                waiting_non_entry_anchors: Vec::new(),
                staged_transition_events,
                waiting_next_counters,
                waiting_staged_occupancy,
                waiting_staged_storage_mm,
                occupancy_scratch,
                command_occupancy: crate::kernel::occupancy::CommandOccupancy::Rebuild,
                motion_cache: Vec::new(),
                motion_cache_spare: Vec::new(),
                motion_bases: Vec::new(),
                motion_cursor_rows: Vec::new(),
                motion_cursor_identity: None,
                motion_previews: Vec::new(),
                waiting_preview_bases: Vec::new(),
                waiting_preview_payloads: Vec::new(),
                next_states,
                motion_next,
                handoff_buffers: Default::default(),
                motion_kernel: install_motion_kernel(),
                waiting_preview_inputs: Vec::new(),
                waiting_preview_slots: Vec::new(),
                conflict_inputs: Vec::new(),
                conflict_slots: Vec::new(),
                frontier_maintenance: crate::kernel::entry_frontier::FrontierMaintenance::default(),
            },
            admin,
        };
        world
            .binding
            .check_profiles(&world.binding.revision, expected_profiles, dt)?;
        world.refresh_signals();
        Ok(world)
    }

    /// 已提交路网来源（#302 活动聚合的来源指名）。
    #[must_use]
    pub const fn committed_source(&self) -> &CommittedNetworkSource {
        &self.binding.source
    }

    /// 宿主指定的世界身份（切换描述符 `worldBinding` 的比对对象）。
    #[must_use]
    pub const fn world_id(&self) -> WorldId {
        self.binding.world_id
    }

    /// 安装时由宿主选定的世界策略选择。
    #[must_use]
    pub const fn policy_selection(&self) -> crate::WorldPolicySelection {
        self.binding.policy_binding.selection()
    }

    /// 当前世界唯一所选策略，借用同一个共享路网修订。
    #[must_use]
    pub fn policy(&self) -> Option<laneflow_static_network::PolicyView<'_>> {
        self.read_view().policy()
    }

    /// 当前世界策略的间隙接受参数派生表。
    #[must_use]
    pub fn policy_gap_profiles(&self) -> &[crate::DerivedPolicyGap] {
        self.binding.policy_binding.gaps()
    }

    /// 把当前修订内的 passage 地址派生为可持久化的稳定 locator。
    #[must_use]
    pub fn conflict_passage_locator(
        &self,
        address: crate::ConflictPassageAddress,
    ) -> Option<crate::ConflictPassageLocator> {
        self.read_view().conflict_passage_locator(address)
    }

    /// 返回已注册路线中的 exact conflict occurrence locator。
    ///
    /// 该只读派生不授予通行权；循环路线中的重复 passage 由 occurrence 下标区分，
    /// 其 `stable_locator` 仍只包含跨修订所需的两个稳定 ID。
    #[must_use]
    pub fn conflict_passage_occurrence_locator(
        &self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
    ) -> Option<crate::ConflictPassageOccurrenceLocator> {
        self.read_view()
            .conflict_passage_occurrence_locator(route, conflict_occurrence_index)
    }

    /// 当前共享静态路网中的静态 conflict passage cell 数；动态路线及其重复 occurrence 不复制 cell。
    #[must_use]
    pub fn conflict_passage_cell_count(&self) -> usize {
        self.conflict_read().cell_count()
    }

    /// 返回该车辆当前由 Conflict arbiter 单独持有的 committed reservation。
    #[must_use]
    pub fn conflict_reservation(
        &self,
        vehicle: VehicleHandle,
    ) -> Option<crate::ConflictReservation> {
        self.read_view().conflict_reservation(vehicle)
    }

    /// 校验已提交 Conflict 状态（资格、reservation 与裁决持有者）内部一致。
    pub(crate) fn conflict_state_valid(&self) -> bool {
        self.conflict_state_valid_with(None)
    }

    /// 固定步进预检：车位与资源裁决权均只读，多线程时在同一次完整 join 中校验。
    pub(crate) fn conflict_state_valid_with(
        &self,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> bool {
        if !self.committed.conflict_eligibility.is_empty()
            && self.committed.conflict_eligibility.len()
                != usize::try_from(self.binding.config.vehicle_capacity()).unwrap_or(usize::MAX)
        {
            return false;
        }
        let count = self.committed.vehicles.len();
        let owner_valid = |owner: VehicleHandle| self.vehicle_state(owner).is_some();
        let delta_ms = self.binding.config.fixed_delta_time_ms();
        let tail_valid = || {
            !self
                .committed
                .conflict_eligibility
                .get(self.committed.vehicles.len()..)
                .is_some_and(|tail| tail.iter().any(Option::is_some))
        };
        let authority_valid = || {
            tail_valid()
                && self
                    .conflict_read()
                    .authority_owners_valid(owner_valid, delta_ms)
        };
        match execution.filter(|resources| resources.coordinator_parallel()) {
            Some(resources) => {
                // 资源裁决权检查不等待全部车位段结束，也不再单独唤醒一次私有池。
                // 第一块校验汇总计数与 staged 行，其余按种类切段：逐车、committed
                // owner、committed cell 行、cell 表。cell 表段返回段内 reservation
                // 数，合计须等于 committed cell 行数。
                let read = self.conflict_read();
                let (cells, owners, committed_cells) = read.authority_row_counts();
                let wanted = resources
                    .dispatch_threads()
                    .saturating_mul(4)
                    .min(PREFLIGHT_MAX_PARTS);
                let lengths = [count, owners, committed_cells, cells];
                let kind_parts = lengths.map(|length| wanted.min(length));
                let spans =
                    [0, 1, 2, 3].map(|kind| lengths[kind].div_ceil(kind_parts[kind].max(1)).max(1));
                let total = 1 + kind_parts.iter().sum::<usize>();
                let mut parts = [Some(0_usize); 4 * PREFLIGHT_MAX_PARTS + 1];
                resources.for_each_part(&mut parts[..total], 1, |part, valid| {
                    if part == 0 {
                        valid[0] =
                            (tail_valid() && read.authority_head_valid(owner_valid)).then_some(0);
                        return;
                    }
                    let mut index = part - 1;
                    let mut kind = 0;
                    while index >= kind_parts[kind] {
                        index -= kind_parts[kind];
                        kind += 1;
                    }
                    let start = (index * spans[kind]).min(lengths[kind]);
                    let range = start..(start + spans[kind]).min(lengths[kind]);
                    valid[0] = match kind {
                        0 => range
                            .into_iter()
                            .all(|index| self.conflict_slot_valid(index))
                            .then_some(0),
                        1 => read
                            .authority_owner_rows_valid(range, owner_valid)
                            .then_some(0),
                        2 => read
                            .authority_committed_cell_rows_valid(range, delta_ms)
                            .then_some(0),
                        _ => read.authority_cells_valid(range, owner_valid),
                    };
                });
                parts[..total]
                    .iter()
                    .try_fold(0_usize, |sum, part| part.map(|reserved| sum + reserved))
                    == Some(committed_cells)
            }
            None => (0..count).all(|index| self.conflict_slot_valid(index)) && authority_valid(),
        }
    }

    /// 账本预检：只核对记下的车位（越界车位已不再登记，跳过）；多线程时分段并行。
    pub(crate) fn conflict_slots_valid(
        &self,
        slots: &[u32],
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> bool {
        if !self.committed.conflict_eligibility.is_empty()
            && self.committed.conflict_eligibility.len()
                != usize::try_from(self.binding.config.vehicle_capacity()).unwrap_or(usize::MAX)
        {
            return false;
        }
        let count = self.committed.vehicles.len();
        let slot_valid = |slot: &u32| {
            let slot = *slot as usize;
            slot >= count || self.conflict_slot_valid(slot)
        };
        match execution.filter(|resources| resources.coordinator_parallel()) {
            Some(resources) => {
                let parts = resources
                    .dispatch_threads()
                    .saturating_mul(4)
                    .min(PREFLIGHT_MAX_PARTS)
                    .min(slots.len())
                    .max(1);
                let span = slots.len().div_ceil(parts).max(1);
                let mut valid = [true; PREFLIGHT_MAX_PARTS];
                resources.for_each_part(&mut valid[..parts], 1, |part, out| {
                    let start = (part * span).min(slots.len());
                    let end = (start + span).min(slots.len());
                    out[0] = slots[start..end].iter().all(slot_valid);
                });
                valid[..parts].iter().all(|valid| *valid)
            }
            None => slots.iter().all(slot_valid),
        }
    }

    /// 单个车位的 Conflict 资格、reservation 与通行区间一致性；只读，可并行调用。
    fn conflict_slot_valid(&self, index: usize) -> bool {
        let eligibility = self
            .committed
            .conflict_eligibility
            .get(index)
            .copied()
            .flatten();
        // 常见情形：活动车辆既无资格也不在 Clearing 相位。此时完整校验只剩
        // “不持有任何裁决权”（持有 reservation 必然持有裁决权），无需组装运动列。
        if eligibility.is_none()
            && let Some((handle, maneuver)) = self.committed.vehicles.active_owner_maneuver(index)
            && !maneuver.is_some_and(|traversal| {
                matches!(
                    traversal.phase,
                    crate::ManeuverTraversalPhase::Clearing { .. }
                )
            })
        {
            return !self.conflict_read().has_authority(handle);
        }
        let slot = self.committed.vehicles.slot(index);
        let state = slot.state.as_ref();
        match (state, eligibility) {
            (None, None) => {}
            (None, Some(_)) => return false,
            (Some(state), eligibility) => {
                if !self.conflict_read().state_valid(state) {
                    return false;
                }
                if let Some(eligibility) = eligibility
                    && !self.conflict_eligibility_authority_valid(state, eligibility)
                {
                    return false;
                }
                if let Some(reservation) = self.conflict_reservation(state.handle) {
                    let range = reservation.passage_range();
                    let Some(compiled) = self.compiled_route(state.route) else {
                        return false;
                    };
                    let Some(gate_range) = compiled
                        .conflict_gate_ranges
                        .get(range.admission_gate_hop() as usize)
                    else {
                        return false;
                    };
                    if gate_range.start != range.first_conflict_occurrence_index()
                        || gate_range.len != range.passage_count()
                        || reservation.acquired_tick() > self.committed.tick_index
                    {
                        return false;
                    }
                    let Some(gate_edge) = compiled
                        .edges
                        .get(range.admission_gate_hop() as usize)
                        .copied()
                    else {
                        return false;
                    };
                    let Some(gate_progress_mm) = self
                        .binding
                        .revision
                        .traffic()
                        .lane_lengths_millimetres()
                        .get(gate_edge.index())
                        .copied()
                    else {
                        return false;
                    };
                    let Some(gate_crossed_side) = crate::DownstreamRoutePoint::new(
                        range.admission_gate_hop(),
                        gate_progress_mm,
                        0,
                    ) else {
                        return false;
                    };
                    let Some(front) = crate::DownstreamRoutePoint::new(
                        state.route_edge_index,
                        state.progress_mm,
                        state.carry_um,
                    ) else {
                        return false;
                    };
                    if front < gate_crossed_side {
                        return false;
                    }
                    let Some(end) = range
                        .first_conflict_occurrence_index()
                        .checked_add(range.passage_count())
                    else {
                        return false;
                    };
                    for occurrence_index in range.first_conflict_occurrence_index()..end {
                        let Some(locator) =
                            self.conflict_passage_occurrence_locator(state.route, occurrence_index)
                        else {
                            return false;
                        };
                        if locator.maneuver_occurrence_index() != range.maneuver_occurrence_index()
                            || locator.admission_gate_hop() != range.admission_gate_hop()
                            || !self
                                .conflict_read()
                                .reservation_has_cell(state.handle, locator.address())
                        {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// 全空时清空 Conflict 资格表，恢复紧凑表示。
    pub(crate) fn normalize_conflict_eligibility(&mut self) {
        self.committed_mut().normalize_conflict_eligibility()
    }

    /// 清除指定车辆的 Conflict 资格并规范化资格表。
    pub(crate) fn clear_conflict_eligibility(&mut self, vehicle: VehicleHandle) {
        self.committed
            .conflict_eligibility
            .clear_slot(vehicle.index() as usize);
        self.normalize_conflict_eligibility();
    }

    /// 判断车辆当前是否持有任何 Conflict 裁决权（reservation、资格或既有占有）。
    pub(crate) fn vehicle_has_conflict_authority(&self, vehicle: VehicleHandle) -> bool {
        self.conflict_reservation(vehicle).is_some()
            || self
                .committed
                .conflict_eligibility
                .get(vehicle.index() as usize)
                .is_some_and(Option::is_some)
            || self.conflict_read().has_authority(vehicle)
    }

    /// eligibility 的唯一 committed authority predicate。
    ///
    /// snapshot restore、cross-revision migration/expected projection 与 aggregate
    /// 校验都必须复用本入口，避免“身份/位置成立但当前 Gate policy 已拒绝”的
    /// 半份资格进入已发布世界。
    pub(crate) fn conflict_eligibility_authority_valid(
        &self,
        state: &VehicleState,
        eligibility: crate::ConflictEligibilityState,
    ) -> bool {
        self.conflict_eligibility_valid_with_signals(
            state,
            eligibility,
            self.read_view().committed_signals(),
        )
    }

    /// 同一资格谓词同时用于已发布状态与拍后暂存，信号时刻由调用方显式选择。
    pub(crate) fn conflict_eligibility_valid_with_signals(
        &self,
        state: &VehicleState,
        eligibility: crate::ConflictEligibilityState,
        signals: crate::kernel::tick::gate_policy::SignalFrame<'_>,
    ) -> bool {
        self.read_view()
            .conflict_eligibility_valid_with_signals(state, eligibility, signals)
    }

    /// 按 exact occurrence 或跨修订稳定的 entry route occurrence 解析 maneuver/Gate。
    pub(crate) fn resolve_maneuver_anchor(
        &self,
        route: RouteHandle,
        anchor: ManeuverOccurrenceAnchor,
        expected_path: ManeuverPathOrdinal,
        expected_gate: ManeuverGateOrdinal,
    ) -> Option<ResolvedManeuverAnchor> {
        let compiled = self.compiled_route(route)?;
        let (occurrence_index, maneuver) = match anchor {
            ManeuverOccurrenceAnchor::OccurrenceIndex(index) => {
                let maneuver = compiled.maneuvers.get(index as usize)?;
                (index, maneuver)
            }
            ManeuverOccurrenceAnchor::EntryRouteEdgeIndex(entry) => {
                let mut matches = compiled
                    .maneuvers
                    .iter()
                    .enumerate()
                    .filter(|(_, maneuver)| {
                        maneuver.path == expected_path && maneuver.entry_route_edge_index == entry
                    });
                let (index, maneuver) = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                (u32::try_from(index).ok()?, maneuver)
            }
        };
        if maneuver.path != expected_path {
            return None;
        }
        let gate_hop =
            (maneuver.entry_route_edge_index..maneuver.exit_route_edge_index).find(|hop| {
                compiled.hop_gate.get(*hop as usize).copied().flatten() == Some(expected_gate)
            })?;
        Some(ResolvedManeuverAnchor {
            occurrence_index,
            entry_route_edge_index: maneuver.entry_route_edge_index,
            exit_route_edge_index: maneuver.exit_route_edge_index,
            gate_hop,
        })
    }

    /// 从车辆保留的授权终点重建计划，并验证单车下界，以及下一未授权 Gate 与登记横移的源边末端上界。
    pub(crate) fn reservation_downstream_claim_plan_to(
        &self,
        range: crate::ConflictPassageRange,
        vehicle: VehicleState,
        target: crate::DownstreamRoutePoint,
    ) -> Result<ReservationDownstreamClaimPlan, ConflictAcquireError> {
        let read = self.read_view();
        let single = read.reservation_downstream_claim_plan(range, vehicle)?;
        read.extend_downstream_claim_plan(single, range.admission_gate_hop(), target)
    }

    /// 使用调用方已经按资源轴预留的 scratch 填充 downstream 物理资源并集。
    pub(crate) fn derive_reservation_downstream_claims_from_plan(
        &self,
        plan: ReservationDownstreamClaimPlan,
        output: &mut Vec<crate::DownstreamInterval>,
    ) -> Result<(), ConflictAcquireError> {
        self.read_view()
            .derive_reservation_downstream_claims_from_plan(plan, output)
    }

    /// 从 reservation 级 exact route/Gate/passage 证明重建 downstream 物理资源并集。
    ///
    /// committed claim 只保留热路径需要的物理区间；snapshot/restore/cutover
    /// 必须调用本入口证明这些区间仍是当前修订与整车长度的唯一推导结果。
    #[cfg(test)]
    pub(crate) fn derive_reservation_downstream_claims(
        &self,
        range: crate::ConflictPassageRange,
        vehicle: VehicleState,
        output: &mut Vec<crate::DownstreamInterval>,
    ) -> Result<crate::DownstreamRoutePoint, ConflictAcquireError> {
        let plan = self
            .read_view()
            .reservation_downstream_claim_plan(range, vehicle)?;
        output.clear();
        output
            .try_reserve_exact(plan.raw_interval_capacity())
            .map_err(|_| ConflictAcquireError::ScratchAllocFailed)?;
        self.derive_reservation_downstream_claims_from_plan(plan, output)?;
        Ok(plan.target())
    }

    /// 策略派生的求值前沿证明时长（毫秒）；无间隙接受参数时为 `None`。
    #[must_use]
    pub const fn frontier_proof_horizon_ms(&self) -> Option<u64> {
        self.read_view().frontier_proof_horizon_ms()
    }

    /// 当前活动世界世代。成功切换后递增；失败或放弃保持不变。
    #[must_use]
    pub const fn world_generation(&self) -> WorldGeneration {
        self.binding.world_generation
    }

    /// 共享路网修订。
    #[must_use]
    pub fn revision(&self) -> Arc<SharedNetworkRevision> {
        Arc::clone(&self.binding.revision)
    }

    /// 共享 Traffic component。
    #[must_use]
    pub fn traffic(&self) -> &laneflow_static_network::SharedTrafficNetwork {
        self.binding.revision.traffic()
    }

    /// 已提交 `tick_index`。`install` 后为 0；成功 `step` 与 `StepOutcome` 一致；失败不变。
    #[must_use]
    pub const fn tick_index(&self) -> u64 {
        self.committed.tick_index
    }

    /// 已提交 `time_ms`。`install` 后为 0；成功 `step` 与 `StepOutcome` 一致；失败不变。
    #[must_use]
    pub const fn time_ms(&self) -> u64 {
        self.committed.time_ms
    }

    /// 已应用输入命令计数（快照合同 §3 双游标之一）。
    ///
    /// 生命周期命令（路线、车辆、parking lifecycle 与原子 replace/despawn）成功返回即
    /// 计数；合法 parking `NoChange` 同样计数，失败命令不计数。`step`
    /// 与切换事务不是输入命令，不推进本游标。安装后为零。
    #[must_use]
    pub const fn command_cursor(&self) -> u64 {
        self.committed.command_cursor
    }

    /// 测试专用：把命令游标拨到指定值，用来覆盖耗尽后的注册回滚。
    #[cfg(any(test, feature = "placement-fixtures"))]
    pub fn set_command_cursor_for_test(&mut self, cursor: u64) {
        self.committed.command_cursor = cursor;
    }

    /// 已提交切换事件游标（快照合同 §3 双游标之一；#513 C 部分 起
    /// 随事件批次通道成为真实轴）。安装后为零；每次成功切换（含放弃后
    /// 重试成功）恰递增一个事件批次。
    #[must_use]
    pub const fn event_cursor(&self) -> u64 {
        self.committed.event_cursor
    }

    /// 安装时冻结的 world 配置。
    #[must_use]
    pub const fn config(&self) -> WorldConfig {
        self.binding.config
    }

    /// 注册本世界路线。失败不留下半条路线。
    ///
    /// 在 compiled 槽位物化分段 `u32` 前缀、后缀距离、受控 hop 链和限速下降转换；
    /// 不上 `u64`，不存当前红灯。句柄不含 world 身份，只在本 `TrafficWorld` 内有效。
    ///
    /// # Errors
    ///
    /// 边序列为空、序号越出共享静态路网、相邻边不连通或机动转移无法唯一匹配（
    /// `ManeuverMismatch` / `AmbiguousManeuver`）、等待区本地存储跨度无法表示
    /// （`WaitingStorageSpanUnbounded`）、命令游标耗尽（
    /// `RouteError::CommandCursorExhausted`）、路线/边出现记录/冲突出现记录容量不足
    /// 或编译缓冲预留失败时返回相应 [`RouteError`]；失败不留下半条路线。
    pub fn register_route(&mut self, input: RouteRegisterInput) -> Result<RouteHandle, RouteError> {
        self.register_route_occurrences(input.edges(), input.handoffs())
    }

    /// 所有路线入口共用的规范注册路径。容量预检发生在 compiled O(n) 分配前。
    pub(crate) fn register_route_edges(
        &mut self,
        edges: &[laneflow_static_contract::LaneEdgeOrdinal],
    ) -> Result<RouteHandle, RouteError> {
        self.register_route_occurrences(edges, &[])
    }

    pub(crate) fn register_route_occurrences(
        &mut self,
        edges: &[LaneEdgeOrdinal],
        handoffs: &[crate::RouteHandoffOccurrence],
    ) -> Result<RouteHandle, RouteError> {
        let next_occurrence_count = self.preflight_route_registration(edges.len())?;
        let next_command_cursor = self
            .committed
            .command_cursor
            .checked_add(1)
            .expect("route preflight guarantees command cursor room");
        let revision = self.binding.revision.as_ref();
        let current = self.committed.live_route_conflict_occurrence_count;
        let capacity = self.binding.config.route_conflict_occurrence_capacity();
        let compiled = if handoffs.is_empty() {
            compile_route(revision, edges, current, capacity)?
        } else {
            if self.binding.config.handoff_driving().is_none() {
                return Err(RouteError::HandoffDisabled);
            }
            CompiledRoute::compile_handoffs(revision, edges, handoffs, current, capacity)?
        };
        let added_conflict_occurrences =
            u64::try_from(compiled.conflicts.len()).expect("conflict occurrence count fits u64");
        let next_conflict_occurrence_count = self
            .committed
            .live_route_conflict_occurrence_count
            .checked_add(added_conflict_occurrences)
            .expect("route conflict capacity preflight guarantees room");
        let slot_index = self
            .committed
            .free_routes
            .pop()
            .unwrap_or(self.committed.routes.len());
        let generation = self
            .committed
            .routes
            .get(slot_index)
            .map_or(0, |slot| slot.generation);
        let handle = RouteHandle::new(
            u32::try_from(slot_index).expect("route index fits u32"),
            generation,
        );
        let slot = RouteSlot {
            generation,
            compiled: Some(compiled),
            live_vehicles: 0,
        };
        if slot_index == self.committed.routes.len() {
            self.committed.routes.push(slot);
        } else {
            self.committed.routes[slot_index] = slot;
        }
        self.derived.spawn_contenders.invalidate_edge_routes();
        self.committed.live_route_count = self
            .committed
            .live_route_count
            .checked_add(1)
            .expect("route count preflight guarantees room");
        self.committed.live_route_edge_occurrence_count = next_occurrence_count;
        self.committed.live_route_conflict_occurrence_count = next_conflict_occurrence_count;
        self.committed.command_cursor = next_command_cursor;
        if let Some(journal) = self.admin.migration_journal.as_mut() {
            journal.record_route_registered(next_command_cursor, handle, edges, handoffs);
        }
        Ok(handle)
    }

    /// 所有路线入口共享的 O(1) 容量预检。调用方可在稳定标识解析前提早失败，
    /// 但提交入口仍须再次调用本函数，避免形成旁路裁决权。
    pub(crate) fn preflight_route_registration(
        &self,
        edge_count: usize,
    ) -> Result<u64, RouteError> {
        if edge_count == 0 {
            return Err(RouteError::EmptySequence);
        }
        if self.committed.live_route_count >= self.binding.config.route_capacity() {
            return Err(RouteError::CapacityExceeded);
        }
        let added_occurrences =
            u64::try_from(edge_count).map_err(|_| RouteError::EdgeOccurrenceCapacityExceeded)?;
        let next_occurrence_count = self
            .committed
            .live_route_edge_occurrence_count
            .checked_add(added_occurrences)
            .ok_or(RouteError::EdgeOccurrenceCapacityExceeded)?;
        if next_occurrence_count > self.binding.config.route_edge_occurrence_capacity() {
            return Err(RouteError::EdgeOccurrenceCapacityExceeded);
        }
        self.committed
            .command_cursor
            .checked_add(1)
            .ok_or(RouteError::CommandCursorExhausted)?;
        Ok(next_occurrence_count)
    }

    /// 只移除本世界已注册路线。
    ///
    /// # Errors
    ///
    /// 句柄失效（[`RouteError::StaleHandle`]）、仍有车辆使用该路线（
    /// [`RouteError::InUse`]）或命令游标耗尽时返回相应 [`RouteError`]。
    pub fn remove_route(&mut self, route: RouteHandle) -> Result<(), RouteError> {
        let index = usize::try_from(route.index()).expect("route index fits usize");
        let Some(slot) = self.committed.routes.get(index) else {
            return Err(RouteError::StaleHandle);
        };
        if slot.generation != route.generation() || slot.compiled.is_none() {
            return Err(RouteError::StaleHandle);
        }
        if slot.live_vehicles > 0 {
            let vehicle = self
                .committed
                .live_order
                .iter()
                .copied()
                .find(|vehicle| {
                    self.vehicle_state(*vehicle)
                        .is_some_and(|state| state.route == route)
                })
                .expect("live_vehicles > 0 必须能找到引用车辆");
            return Err(RouteError::InUse { vehicle, route });
        }
        let removed_occurrences = u64::try_from(
            slot.compiled
                .as_ref()
                .expect("live route has compiled state")
                .edges
                .len(),
        )
        .expect("route edge count fits u64");
        let removed_conflict_occurrences = u64::try_from(
            slot.compiled
                .as_ref()
                .expect("live route has compiled state")
                .conflicts
                .len(),
        )
        .expect("route conflict occurrence count fits u64");
        let next_route_count = self
            .committed
            .live_route_count
            .checked_sub(1)
            .expect("live route count covers every compiled route");
        let next_occurrence_count = self
            .committed
            .live_route_edge_occurrence_count
            .checked_sub(removed_occurrences)
            .expect("route occurrence count covers every compiled route");
        let next_conflict_occurrence_count = self
            .committed
            .live_route_conflict_occurrence_count
            .checked_sub(removed_conflict_occurrences)
            .expect("route conflict occurrence count covers every compiled route");
        let next_command_cursor = self
            .committed
            .command_cursor
            .checked_add(1)
            .ok_or(RouteError::CommandCursorExhausted)?;

        // 所有可失败预检完成后才取可变槽位并一次提交。
        let slot = self
            .committed
            .routes
            .get_mut(index)
            .expect("immutable preflight proved route slot exists");
        slot.compiled = None;
        // 空槽可能在同一世代里被另一条路线复用，路线数等签名不一定变化。
        self.derived.spawn_contenders.invalidate_edge_routes();
        self.committed.live_route_count = next_route_count;
        self.committed.live_route_edge_occurrence_count = next_occurrence_count;
        self.committed.live_route_conflict_occurrence_count = next_conflict_occurrence_count;
        let mut recyclable = false;
        if let Some(next_generation) = slot.generation.checked_add(1) {
            slot.generation = next_generation;
            self.committed.free_routes.push(index);
            recyclable = true;
        }
        self.committed.command_cursor = next_command_cursor;
        if let Some(journal) = self.admin.migration_journal.as_mut() {
            journal.record_route_removed(
                next_command_cursor,
                route.index(),
                recyclable,
                self.committed.routes[index].generation,
            );
        }
        Ok(())
    }

    /// 生成一辆车。失败不留半辆车。
    ///
    /// # Errors
    ///
    /// 车辆输入校验失败（profile/路线/进度/初速/容量/准入/开放入口/范围内车身/车身重叠/裁决权不可
    /// 重建/冲突门下游空净空不足/等待区存储跨度不足/当前停车约束/前方降速/前车或后车安全/占用索引
    /// 分配）、观测状态序号或命令游标耗尽时返回相应 [`SpawnError`]；失败不留半辆车，
    /// 也不推进命令游标。
    pub fn spawn_vehicle(&mut self, input: VehicleSpawnInput) -> Result<VehicleHandle, SpawnError> {
        self.commit_spawned_active(input, true)
    }

    /// 按生成的提交路径放入一辆已经处于该状态的活动车，不检查新鲜运动安全。
    ///
    /// 引用、重叠和通行权仍然检查。供存档式回归保留“已经停不住”的运行时场面。
    /// 新的出行需求走 [`Self::spawn_vehicle`]。
    #[cfg(any(test, feature = "placement-fixtures"))]
    pub(crate) fn place_existing_active_vehicle(
        &mut self,
        input: VehicleSpawnInput,
    ) -> Result<VehicleHandle, SpawnError> {
        self.commit_spawned_active(input, false)
    }

    fn commit_spawned_active(
        &mut self,
        input: VehicleSpawnInput,
        admit_motion: bool,
    ) -> Result<VehicleHandle, SpawnError> {
        let (class, length_mm, traversal) = self.validate_unparked_vehicle(
            input,
            0,
            VehicleStatus::Active,
            None,
            RestoreAdmission::default(),
            admit_motion,
        )?;
        let update_sequence = u32::try_from(self.committed.live_order.len())
            .map_err(|_| SpawnError::OccupancyAllocFailed)?;
        if admit_motion {
            self.fresh_motion_admission(input, length_mm, update_sequence)
                .map_err(super::placement::FreshAdmissionFailure::into_spawn)?;
        }
        let previous_sequence = self.committed.observation_state_sequence;
        let occupancy_patch = self
            .reserve_spawn_occupancy(input, length_mm, update_sequence)
            .map_err(|_| SpawnError::OccupancyAllocFailed)?;
        let next_observation_state_sequence = self
            .committed
            .observation_state_sequence
            .checked_next()
            .ok_or(SpawnError::ObservationStateSequenceExhausted)?;
        let next_command_cursor = self
            .committed
            .command_cursor
            .checked_add(1)
            .ok_or(SpawnError::CommandCursorExhausted)?;

        let authority = UnparkedVehicleAuthority {
            class,
            length_mm,
            maneuver_traversal: traversal,
            waiting_membership: None,
        };
        self.committed
            .vehicles
            .try_prepare_pools(0, usize::from(traversal.is_some()))
            .map_err(|_| SpawnError::VehicleStorageAllocFailed)?;
        let (handle, state) =
            self.commit_unparked_vehicle(input, 0, VehicleStatus::Active, authority);
        self.committed.observation_state_sequence = next_observation_state_sequence;
        self.committed.command_cursor = next_command_cursor;
        self.workspace.committed_check.note_command(
            self.binding.world_generation,
            previous_sequence,
            next_observation_state_sequence,
            handle.index() as usize,
        );
        self.apply_spawn_occupancy(handle, previous_sequence, occupancy_patch);
        self.note_inserted_vehicle(handle, previous_sequence, update_sequence);
        if self.admin.migration_journal.is_some() {
            let compiled = self.compiled_route(state.route);
            if let Some(delta) = VehicleDelta::from_state(&state, compiled) {
                if let Some(journal) = self.admin.migration_journal.as_mut() {
                    journal.record_vehicle_spawned(next_command_cursor, delta);
                }
            } else if let Some(journal) = self.admin.migration_journal.as_mut() {
                journal.refuse_invalid_vehicle(state.handle().index());
            }
        }
        self.workspace
            .frontier_maintenance
            .note_active_source(handle);
        Ok(handle)
    }

    /// 快照恢复专用：以最终 `Active` / `Completed` 状态一次提交，
    /// 不经过临时 `Active` 状态，也不生成已被快照游标覆盖的恢复命令。
    pub(crate) fn restore_unparked_vehicle(
        &mut self,
        input: VehicleSpawnInput,
        carry_um: u16,
        status: VehicleStatus,
        maneuver_traversal: Option<crate::ManeuverTraversalState>,
        waiting_membership: Option<crate::WaitingMembership>,
        admission: RestoreAdmission,
    ) -> Result<VehicleHandle, SpawnError> {
        debug_assert!(matches!(
            status,
            VehicleStatus::Active | VehicleStatus::Completed
        ));
        let (class, length_mm, traversal) = self.validate_unparked_vehicle(
            input,
            carry_um,
            status,
            Some(maneuver_traversal),
            admission,
            false,
        )?;
        let authority = UnparkedVehicleAuthority {
            class,
            length_mm,
            maneuver_traversal: traversal,
            waiting_membership,
        };
        self.committed
            .vehicles
            .try_prepare_pools(
                usize::from(status != VehicleStatus::Active),
                usize::from(
                    status == VehicleStatus::Active
                        && (traversal.is_some() || waiting_membership.is_some()),
                ),
            )
            .map_err(|_| SpawnError::VehicleStorageAllocFailed)?;
        let (handle, _) = self.commit_unparked_vehicle(input, carry_um, status, authority);
        Ok(handle)
    }

    fn validate_unparked_vehicle(
        &mut self,
        input: VehicleSpawnInput,
        carry_um: u16,
        status: VehicleStatus,
        restored_traversal: Option<Option<crate::ManeuverTraversalState>>,
        admission: RestoreAdmission,
        check_departure: bool,
    ) -> Result<
        (
            ParticipantClassOrdinal,
            u32,
            Option<crate::ManeuverTraversalState>,
        ),
        SpawnError,
    > {
        let declared = check_departure && input.departure().is_some();
        if !declared {
            let live = u32::try_from(self.committed.live_order.len())
                .expect("live vehicle count fits u32");
            if live >= self.binding.config.vehicle_capacity() {
                return Err(SpawnError::CapacityExceeded);
            }
        }
        let profile = self
            .binding
            .profiles
            .get(input.profile())
            .ok_or(SpawnError::UnknownProfile)?;
        let class = profile.class();
        let vehicle_length = profile.length_mm();
        let cursor = usize::try_from(input.route_edge_index()).expect("route index fits usize");
        let route = self
            .compiled_route(input.route())
            .ok_or(SpawnError::UnknownRoute)?;
        let edge = *route
            .edges
            .get(cursor)
            .ok_or(SpawnError::RouteIndexOutOfRange)?;
        let length_mm = self.binding.revision.traffic().lane_lengths_millimetres()[edge.index()];
        if input.progress_mm() > length_mm || (input.progress_mm() == length_mm && carry_um != 0) {
            return Err(SpawnError::InvalidProgress);
        }
        if self.binding.exceeds_binding_speed(
            route,
            input.route_edge_index(),
            input.progress_mm(),
            input.initial_speed_mm_s(),
            vehicle_length,
            status,
        ) {
            return Err(SpawnError::SpeedExceedsLimit);
        }
        // 后缀准入、等待区起步与未通过冲突门的空下游净空不随当前交通变化。
        // 有出发声明时先报告它们，容量、重叠和当前冲突裁决权仍留在出发检查之后。
        if self.route_suffix_denied(input.route(), class, cursor) {
            return Err(SpawnError::AccessDenied);
        }
        self.check_route_design(
            input.route(),
            profile,
            input.route_edge_index(),
            input.progress_mm(),
            carry_um,
            input.initial_speed_mm_s(),
            status,
            restored_traversal
                .flatten()
                .map(|m| m.maneuver_occurrence_index()),
        )?;
        let traversal = if status == VehicleStatus::Active {
            if let Some(traversal) = restored_traversal {
                traversal
            } else {
                self.validate_waiting_bootstrap(input.route(), cursor, vehicle_length)
                    .map_err(|error| match error {
                        crate::kernel::waiting::WaitingBindingError::VehicleTooLong => {
                            SpawnError::WaitingVehicleTooLong
                        }
                        crate::kernel::waiting::WaitingBindingError::StatefulManeuverInterior => {
                            SpawnError::WaitingStatefulManeuverInterior
                        }
                        crate::kernel::waiting::WaitingBindingError::InvalidRoute
                        | crate::kernel::waiting::WaitingBindingError::AuthorityMismatch
                        | crate::kernel::waiting::WaitingBindingError::ParkingConflict => {
                            SpawnError::InvalidProgress
                        }
                    })?
            }
        } else {
            None
        };
        if status == VehicleStatus::Active {
            match self.check_active_conflict_downstream_clearance(
                input.route(),
                cursor,
                input.progress_mm(),
                carry_um,
                profile,
            ) {
                Ok(()) => {}
                Err(ConflictCapabilityError::InvalidCursor) => {
                    return Err(SpawnError::InvalidProgress);
                }
                Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                    return Err(SpawnError::ConflictDownstreamClearance(error));
                }
                Err(ConflictCapabilityError::AuthorityRequired) => {
                    unreachable!("downstream-only check does not return AuthorityRequired");
                }
            }
        }
        if check_departure {
            self.admit_entrance_body(input, vehicle_length)?;
        }
        if declared {
            self.admit_declared_departure(input)?;
            let live = u32::try_from(self.committed.live_order.len())
                .expect("live vehicle count fits u32");
            if live >= self.binding.config.vehicle_capacity() {
                return Err(SpawnError::CapacityExceeded);
            }
        }
        if status == VehicleStatus::Active {
            if !admission.defer_overlap
                && (self.yield_overlap_refresh()
                    || self
                        .placement_overlap_blocker(
                            input.route(),
                            cursor,
                            input.progress_mm(),
                            vehicle_length,
                        )
                        .map_err(|_| SpawnError::OccupancyAllocFailed)?
                        .is_some())
            {
                return Err(SpawnError::Overlap);
            }
            match self.check_active_conflict_authority_with_options(
                input.route(),
                cursor,
                input.progress_mm(),
                carry_um,
                vehicle_length,
                ConflictCapabilityOptions {
                    authorized_hop: None,
                    defer_authority_required: admission.conflict_authority,
                },
            ) {
                Ok(()) => {}
                Err(ConflictCapabilityError::InvalidCursor) => {
                    return Err(SpawnError::InvalidProgress);
                }
                Err(ConflictCapabilityError::AuthorityRequired) => {
                    return Err(SpawnError::ConflictAuthorityRequired);
                }
                Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                    return Err(SpawnError::ConflictDownstreamClearance(error));
                }
            }
            if self.binding.has_borrowed_turns() && !admission.defer_overlap {
                let mut candidate =
                    super::placement::preview_vehicle(input, profile, vehicle_length);
                candidate.carry_um = carry_um;
                self.check_borrowed_neighbors(
                    candidate,
                    traversal.map(|m| m.maneuver_occurrence_index()),
                )?;
            }
        }
        Ok((class, vehicle_length, traversal))
    }

    fn commit_unparked_vehicle(
        &mut self,
        input: VehicleSpawnInput,
        carry_um: u16,
        status: VehicleStatus,
        authority: UnparkedVehicleAuthority,
    ) -> (VehicleHandle, VehicleState) {
        let slot_index = self
            .committed
            .free_vehicles
            .pop()
            .unwrap_or(self.committed.vehicles.len());
        let generation = self
            .committed
            .vehicles
            .get(slot_index)
            .map_or(0, |slot| slot.generation);
        let handle = VehicleHandle::new(
            u32::try_from(slot_index).expect("vehicle index fits u32"),
            generation,
        );
        let state = VehicleState {
            handle,
            profile: input.profile(),
            class: authority.class,
            route: input.route(),
            route_edge_index: input.route_edge_index(),
            progress_mm: input.progress_mm(),
            carry_um,
            speed_mm_s: input.initial_speed_mm_s(),
            length_mm: authority.length_mm,
            status,
            maneuver_traversal: authority.maneuver_traversal,
            waiting_membership: authority.waiting_membership,
        };
        self.committed.conflict_eligibility.clear_slot(slot_index);
        let slot = VehicleSlot {
            generation,
            state: Some(state),
        };
        if slot_index == self.committed.vehicles.len() {
            self.committed.vehicles.push(slot);
        } else {
            *self.committed.vehicles.slot_mut(slot_index) = slot;
        }
        let route_index = usize::try_from(input.route().index()).expect("route index fits usize");
        self.committed.routes[route_index].live_vehicles += 1;
        self.committed.live_order.push(handle);
        if status == VehicleStatus::Active {
            self.derived.active_order.push(handle);
            self.register_overlap_vehicle(state);
        }
        (handle, state)
    }

    /// 把 live 的 Completed 车辆原子替换为新的 Active 车辆。
    ///
    /// 入口占用、当前停车约束、前车或后车不安全都可以稍后用同一输入再试。降不到前方限速时，同一初速再试仍会失败，须降低初速或更换输入。输入本身非法
    /// 仍是致命错误。任一失败都保持已提交世界不变。成功后旧句柄立即 stale；公开契约
    /// 不保证同一 slot index。
    ///
    /// # Errors
    ///
    /// 句柄失效或车辆未 `Completed`、停车占用未释放、冲突/等待不变量破坏、输入
    /// 校验失败（profile/路线/进度/初速/准入/开放入口/范围内车身，含新候选的等待区存储、冲突裁决权、
    /// 冲突门下游空净空不足、当前停车约束、前方降速、前车或后车安全：`WaitingVehicleTooLong` /
    /// `WaitingStatefulManeuverInterior` / `ConflictAuthorityRequired` /
    /// `ConflictDownstreamClearance` / `StopConstraintUnsatisfiable` /
    /// `DownstreamSpeedUnsatisfiable` / `UnsafeLeader` / `UnsafeFollower` /
    /// `BranchOriginMissing` / `EntranceBody`）、观测状态序号或命令游标耗尽（
    /// `ObservationStateSequenceExhausted` / `CommandCursorExhausted`）或入口占用
    /// 被占时返回相应 [`ReplaceError`]。[`ReplaceError::Blocked`]、当前停车约束、前车或后车不安全可稍后用同一输入再试。`DownstreamSpeedUnsatisfiable` 须降低初速或更换输入。`EntranceBody` 须修正入口或把范围内车尾写进路线，`BranchOriginMissing` 须向前补足路线，等下一拍都不能通过。输入错误为致命错误；任一失败保持已提交世界不变。
    pub fn replace_completed_vehicle(
        &mut self,
        old: VehicleHandle,
        input: VehicleSpawnInput,
    ) -> Result<VehicleReplaceRecord, ReplaceError> {
        self.replace_completed_vehicle_with_admission(old, input, true)
    }

    /// 替换成一个已经在路上的状态，不检查新鲜运动安全，也不检查开放入口。
    ///
    /// 与 [`Self::place_existing_active_vehicle`] 同一类测试场面。
    #[cfg(feature = "placement-fixtures")]
    pub(crate) fn replace_existing_completed_vehicle(
        &mut self,
        old: VehicleHandle,
        input: VehicleSpawnInput,
    ) -> Result<VehicleReplaceRecord, ReplaceError> {
        self.replace_completed_vehicle_with_admission(old, input, false)
    }

    fn replace_completed_vehicle_with_admission(
        &mut self,
        old: VehicleHandle,
        input: VehicleSpawnInput,
        admit_motion: bool,
    ) -> Result<VehicleReplaceRecord, ReplaceError> {
        let old_state = self.vehicle_state(old).ok_or(ReplaceError::StaleHandle)?;
        if old_state.status != VehicleStatus::Completed {
            return Err(ReplaceError::NotCompleted);
        }
        if self.committed.parking.binding(old).is_some() {
            return Err(ReplaceError::ParkingOccupied);
        }
        if self.conflict_reservation(old).is_some() || self.conflict_read().has_authority(old) {
            return Err(ReplaceError::ConflictInvariantViolation);
        }
        if old_state.maneuver_traversal.is_some() || old_state.waiting_membership.is_some() {
            return Err(ReplaceError::WaitingInvariantViolation);
        }
        let Some(order_index) = self.live_rank(old) else {
            return Err(ReplaceError::StaleHandle);
        };

        let profile = self
            .binding
            .profiles
            .get(input.profile())
            .ok_or(ReplaceError::UnknownProfile)?;
        let class = profile.class();
        let vehicle_length = profile.length_mm();
        let cursor = usize::try_from(input.route_edge_index()).expect("route index fits usize");
        let route = self
            .compiled_route(input.route())
            .ok_or(ReplaceError::UnknownRoute)?;
        let edge = *route
            .edges
            .get(cursor)
            .ok_or(ReplaceError::RouteIndexOutOfRange)?;
        let length_mm = self.binding.revision.traffic().lane_lengths_millimetres()[edge.index()];
        if input.progress_mm() > length_mm {
            return Err(ReplaceError::InvalidProgress);
        }
        if self.binding.exceeds_binding_speed(
            route,
            input.route_edge_index(),
            input.progress_mm(),
            input.initial_speed_mm_s(),
            vehicle_length,
            VehicleStatus::Active,
        ) {
            return Err(ReplaceError::SpeedExceedsLimit);
        }
        // 与生成相同：永久的路线约束先于出发检查，重叠和当前规范留在后面。
        if self.route_suffix_denied(input.route(), class, cursor) {
            return Err(ReplaceError::AccessDenied);
        }
        self.check_route_design(
            input.route(),
            profile,
            input.route_edge_index(),
            input.progress_mm(),
            0,
            input.initial_speed_mm_s(),
            VehicleStatus::Active,
            None,
        )?;
        let traversal = self
            .validate_waiting_bootstrap(input.route(), cursor, vehicle_length)
            .map_err(|error| match error {
                crate::kernel::waiting::WaitingBindingError::VehicleTooLong => {
                    ReplaceError::WaitingVehicleTooLong
                }
                crate::kernel::waiting::WaitingBindingError::StatefulManeuverInterior => {
                    ReplaceError::WaitingStatefulManeuverInterior
                }
                crate::kernel::waiting::WaitingBindingError::InvalidRoute
                | crate::kernel::waiting::WaitingBindingError::AuthorityMismatch
                | crate::kernel::waiting::WaitingBindingError::ParkingConflict => {
                    ReplaceError::InvalidProgress
                }
            })?;
        match self.check_active_conflict_downstream_clearance(
            input.route(),
            cursor,
            input.progress_mm(),
            0,
            profile,
        ) {
            Ok(()) => {}
            Err(ConflictCapabilityError::InvalidCursor) => {
                return Err(ReplaceError::InvalidProgress);
            }
            Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                return Err(ReplaceError::ConflictDownstreamClearance(error));
            }
            Err(ConflictCapabilityError::AuthorityRequired) => {
                unreachable!("downstream-only check does not return AuthorityRequired");
            }
        }
        if admit_motion {
            self.admit_entrance_body(input, vehicle_length)
                .map_err(super::entrance::entrance_replace_error)?;
            self.admit_declared_departure(input)
                .map_err(super::departure::departure_replace_error)?;
        }
        if self.yield_overlap_refresh() {
            // 让出的结果不会返回给调用方。
            return Err(ReplaceError::OccupancyAllocFailed);
        }
        if let Some(blocker) = self
            .placement_overlap_blocker(input.route(), cursor, input.progress_mm(), vehicle_length)
            .map_err(|_| ReplaceError::OccupancyAllocFailed)?
        {
            let (blocker_ahead, bumper_gap) = self.overlap_relation(
                input.route(),
                cursor,
                input.progress_mm(),
                vehicle_length,
                blocker,
            );
            return Err(ReplaceError::Blocked(VehicleReplaceBlock {
                old,
                blocker,
                blocker_ahead,
                bumper_gap,
            }));
        }
        match self.check_active_conflict_authority_with_options(
            input.route(),
            cursor,
            input.progress_mm(),
            0,
            vehicle_length,
            ConflictCapabilityOptions::default(),
        ) {
            Ok(()) => {}
            Err(ConflictCapabilityError::InvalidCursor) => {
                return Err(ReplaceError::InvalidProgress);
            }
            Err(ConflictCapabilityError::AuthorityRequired) => {
                return Err(ReplaceError::ConflictAuthorityRequired);
            }
            Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                return Err(ReplaceError::ConflictDownstreamClearance(error));
            }
        }
        if self.binding.has_borrowed_turns() {
            let candidate = super::placement::preview_vehicle(input, profile, vehicle_length);
            self.check_borrowed_neighbors(candidate, None)?;
        }
        let update_sequence =
            u32::try_from(order_index).map_err(|_| ReplaceError::OccupancyAllocFailed)?;
        if admit_motion {
            self.fresh_motion_admission(input, vehicle_length, update_sequence)
                .map_err(super::placement::FreshAdmissionFailure::into_replace)?;
        }
        let occupancy_patch = self
            .reserve_spawn_occupancy(input, vehicle_length, update_sequence)
            .map_err(|_| ReplaceError::OccupancyAllocFailed)?;
        let previous_sequence = self.committed.observation_state_sequence;
        let next_observation_state_sequence = previous_sequence
            .checked_next()
            .ok_or(ReplaceError::ObservationStateSequenceExhausted)?;
        let next_command_cursor = self
            .committed
            .command_cursor
            .checked_add(1)
            .ok_or(ReplaceError::CommandCursorExhausted)?;

        let old_route = old_state.route;
        let old_index = usize::try_from(old.index()).expect("vehicle index fits usize");
        let reusable_generation = self
            .committed
            .vehicles
            .slot(old_index)
            .generation
            .checked_add(1);
        self.committed
            .vehicles
            .try_prepare_pools(0, usize::from(traversal.is_some()))
            .map_err(|_| ReplaceError::VehicleStorageAllocFailed)?;
        let slot_index = reusable_generation.map_or_else(
            || {
                self.committed
                    .free_vehicles
                    .pop()
                    .unwrap_or(self.committed.vehicles.len())
            },
            |_| old_index,
        );
        let generation = reusable_generation.unwrap_or_else(|| {
            self.committed
                .vehicles
                .get(slot_index)
                .map_or(0, |slot| slot.generation)
        });
        let new = VehicleHandle::new(
            u32::try_from(slot_index).expect("vehicle index fits u32"),
            generation,
        );
        let state = VehicleState {
            handle: new,
            profile: input.profile(),
            class,
            route: input.route(),
            route_edge_index: input.route_edge_index(),
            progress_mm: input.progress_mm(),
            carry_um: 0,
            speed_mm_s: input.initial_speed_mm_s(),
            length_mm: vehicle_length,
            status: VehicleStatus::Active,
            maneuver_traversal: traversal,
            waiting_membership: None,
        };
        self.committed.conflict_eligibility.clear_slot(slot_index);

        if reusable_generation.is_some() {
            *self.committed.vehicles.slot_mut(old_index) = VehicleSlot {
                generation,
                state: Some(state),
            };
        } else {
            self.committed.vehicles.slot_mut(old_index).state = None;
            let slot = VehicleSlot {
                generation,
                state: Some(state),
            };
            if slot_index == self.committed.vehicles.len() {
                self.committed.vehicles.push(slot);
            } else {
                *self.committed.vehicles.slot_mut(slot_index) = slot;
            }
        }
        self.release_route_ref(old_route);
        let route_index = usize::try_from(input.route().index()).expect("route index fits usize");
        self.committed.routes[route_index].live_vehicles += 1;
        self.committed.live_order[order_index] = new;
        self.derived.live_order_index.retarget(new, order_index);
        // 同一 live 序号，在驶表里的位置不变。只改了完成状态、还留着旧句柄时原地替换；
        // 步进提交已经移出时再按序号插入。不要整表重建。
        if !self.replace_active_handle(old, new) {
            let insert_at = self.prepare_active_insertion(new);
            self.insert_active_vehicle(new, insert_at);
        }
        self.register_overlap_vehicle(state);
        self.committed.observation_state_sequence = next_observation_state_sequence;
        self.committed.command_cursor = next_command_cursor;
        let generation = self.binding.world_generation;
        let check = &mut self.workspace.committed_check;
        check.note_command(
            generation,
            previous_sequence,
            next_observation_state_sequence,
            old.index() as usize,
        );
        check.note_command(
            generation,
            next_observation_state_sequence,
            next_observation_state_sequence,
            new.index() as usize,
        );
        self.apply_spawn_occupancy(new, previous_sequence, occupancy_patch);
        self.note_inserted_vehicle(new, previous_sequence, update_sequence);
        let new_state = self
            .vehicle_state(new)
            .expect("freshly committed replacement vehicle");
        if self.admin.migration_journal.is_some() {
            let compiled = self.compiled_route(new_state.route);
            if let Some(new_delta) = VehicleDelta::from_state(&new_state, compiled) {
                if let Some(journal) = self.admin.migration_journal.as_mut() {
                    journal.record_vehicle_replaced(
                        next_command_cursor,
                        old,
                        u32::try_from(order_index).expect("live order index fits u32"),
                        new_delta,
                    );
                }
            } else if let Some(journal) = self.admin.migration_journal.as_mut() {
                journal.refuse_invalid_vehicle(new_state.handle().index());
            }
        }
        self.workspace.frontier_maintenance.note_active_source(new);
        Ok(VehicleReplaceRecord { old, new })
    }

    /// 固定步进。`delta_time_ms` 必须等于 `WorldConfig.fixed_delta_time_ms`；
    /// `tick_index`/`time_ms` 用 checked 加法。运动、跟车与信号遵守只读 snapshot(T)；
    /// 成功后再提交 T+D 的 pose、时间与 `committed_signal_groups`。相位边界落在
    /// `[T, T+D)` 时该拍仍用 snapshot(T) 灯色。失败不推进时间，已提交查询与失败前一致。
    /// 生命周期命令只在两次 `step` 之间调用。
    ///
    /// # Errors
    ///
    /// `delta_time_ms` 与 world 固定步长不一致、`tick_index`/`time_ms` checked
    /// 加法溢出、观测状态序号或等待区 admission 序号耗尽、运动产生非有限值、
    /// 占用容量或预留失败、或内部不变量遍历失败时返回相应 [`StepError`]；失败
    /// 不推进时间，已提交查询与失败前一致。
    pub fn step(
        &mut self,
        input: TickInput,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<StepOutcome, StepError> {
        self.step_vehicles(input, execution)
    }

    /// 稳定顺序（live 顺序）的已提交 pose 源惰性迭代器。
    ///
    /// 迭代器借用世界：持有期间借用检查禁止步进、提交生命周期命令或切换根。
    /// 创建迭代器只执行入口检查、不扫描来源；成员判定随消费逐项进行。
    /// 不承诺 `ExactSizeIterator`：Completed 与 virtual Parked 车辆不产生来源。
    /// 调用方显式 `collect` 出的值可以活过借用期，但不因此获得跨切换重放资格。
    pub fn committed_pose_sources(&self) -> impl Iterator<Item = (VehicleHandle, PoseSource)> + '_ {
        self.committed
            .live_order
            .iter()
            .copied()
            .filter_map(|handle| {
                let state = self.vehicle_state(handle)?;
                let source = self.pose_source_for_state(handle, &state)?;
                Some((handle, source))
            })
    }

    /// 单辆已提交车辆的 pose 来源判定；全量与单句柄入口共用的私有裁决原语。
    /// 返回 `None` 表示该车辆当前不产生 pose 来源（Completed、virtual Parked 或
    /// 已提交状态不可解析），不是句柄失效。来源成员资格只依赖已提交状态，
    /// 不读取并行执行的工作区或候选结果。
    pub(crate) fn pose_source_for_state(
        &self,
        handle: VehicleHandle,
        state: &VehicleState,
    ) -> Option<PoseSource> {
        match state.status {
            VehicleStatus::Completed => None,
            VehicleStatus::Parked => match self.committed.parking.binding(handle) {
                Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(space))) => {
                    Some(PoseSource::Parking { space })
                }
                _ => None,
            },
            VehicleStatus::Active => {
                let edges = self.route_edges(state.route)?;
                let edge = *edges.get(usize::try_from(state.route_edge_index).ok()?)?;
                Some(PoseSource::Lane {
                    edge,
                    progress_mm: state.progress_mm,
                })
            }
        }
    }

    /// 按代际感知句柄读取单辆车的已提交 pose 来源；与全量入口共用同一判定原语。
    ///
    /// # Errors
    ///
    /// 句柄不指向当前世界的有效已提交车辆（槽位不存在、已移除或代际失效）时返回
    /// [`CommittedPoseSourceError::UnknownVehicle`]；句柄有效但当前不产生 pose
    /// （Completed、virtual Parked）返回 `Ok(None)`。
    pub fn committed_pose_source(
        &self,
        vehicle: VehicleHandle,
    ) -> Result<Option<PoseSource>, CommittedPoseSourceError> {
        let state = self
            .vehicle_state(vehicle)
            .ok_or(CommittedPoseSourceError::UnknownVehicle { handle: vehicle })?;
        Ok(self.pose_source_for_state(vehicle, &state))
    }

    /// 按停车位序号读占用者。
    #[must_use]
    pub fn committed_parking_occupant(&self, space: ParkingSpaceOrdinal) -> Option<VehicleHandle> {
        match self.committed.parking.explicit_state(space)? {
            ParkingSpaceState::Occupied(vehicle) => Some(vehicle),
            ParkingSpaceState::Vacant | ParkingSpaceState::Reserved(_) => None,
        }
    }

    /// 车辆的只读 tagged parking binding。
    #[must_use]
    pub fn parking_binding(&self, vehicle: VehicleHandle) -> Option<ParkingBinding> {
        self.vehicle_state(vehicle)?;
        self.committed.parking.binding(vehicle)
    }

    /// 显式泊位的排他资源状态。
    #[must_use]
    pub fn parking_space_state(&self, space: ParkingSpaceOrdinal) -> Option<ParkingSpaceState> {
        self.binding
            .revision
            .traffic()
            .relations()
            .parking_space(space)?;
        self.committed.parking.explicit_state(space)
    }

    /// 设施显式池、虚拟池和总量的守恒查询。
    #[must_use]
    pub fn parking_facility_counts(
        &self,
        facility: laneflow_static_contract::ParkingFacilityOrdinal,
    ) -> Option<ParkingFacilityCounts> {
        let view = self
            .binding
            .revision
            .traffic()
            .relations()
            .parking_facility(facility)?;
        let mut explicit_reserved = 0_u64;
        let mut explicit_occupied = 0_u64;
        for &space in view.spaces() {
            match self.committed.parking.explicit_state(space)? {
                ParkingSpaceState::Vacant => {}
                ParkingSpaceState::Reserved(_) => explicit_reserved += 1,
                ParkingSpaceState::Occupied(_) => explicit_occupied += 1,
            }
        }
        let virtual_state = self.committed.parking.virtual_state(facility)?;
        let explicit = ParkingPoolCounts::checked(
            u64::try_from(view.spaces().len()).ok()?,
            explicit_reserved,
            explicit_occupied,
        )?;
        let virtual_pool = ParkingPoolCounts::checked(
            u64::from(view.virtual_capacity()),
            u64::from(virtual_state.reserved_count),
            u64::from(virtual_state.occupied_count),
        )?;
        let total = ParkingPoolCounts::checked(
            explicit.capacity.checked_add(virtual_pool.capacity)?,
            explicit.reserved.checked_add(virtual_pool.reserved)?,
            explicit.occupied.checked_add(virtual_pool.occupied)?,
        )?;
        Some(ParkingFacilityCounts {
            explicit,
            virtual_pool,
            total,
        })
    }

    /// 稳定按组序号的当前 aspect。
    #[must_use]
    pub fn committed_signal_groups(&self) -> CommittedSignalGroupBatch {
        let items = self
            .committed
            .signal_aspects
            .iter()
            .enumerate()
            .map(|(index, aspect)| {
                (
                    SignalGroupOrdinal::from_raw(
                        u32::try_from(index).expect("signal group index fits u32"),
                    ),
                    *aspect,
                )
            })
            .collect();
        CommittedSignalGroupBatch { items }
    }

    /// 已提交车辆快照。`Completed` 仍可读；stale 句柄返回 `None`。
    #[must_use]
    pub fn vehicle(&self, handle: VehicleHandle) -> Option<VehicleState> {
        self.vehicle_state(handle)
    }

    /// WaitingZone 的已提交计数；未知 zone 返回 `None`。
    #[must_use]
    pub fn waiting_zone(
        &self,
        zone: laneflow_static_contract::WaitingZoneOrdinal,
    ) -> Option<crate::WaitingZoneSnapshot> {
        let state = *self.committed.waiting_zones.get(zone.index())?;
        let max_occupancy = self
            .binding
            .revision
            .traffic()
            .relations()
            .waiting_zone(zone)?
            .max_occupancy();
        Some(crate::WaitingZoneSnapshot {
            zone,
            occupancy: state.occupancy,
            max_occupancy,
            next_admission_sequence: state.next_admission_sequence,
        })
    }

    /// 按 `(zone ordinal, admission sequence)` 排列的全部 Waiting member。
    #[must_use]
    pub fn waiting_zone_members(&self) -> &[crate::WaitingZoneMember] {
        &self.derived.waiting_member_rows
    }

    /// 刚完成 successful tick 的 Waiting admission decision batch。
    /// 跨修订成功切换后置空；需要历史记录的调用方必须在切换前消费。
    /// 同修订切换、生命周期命令和失败操作保留原批次。
    #[must_use]
    pub fn latest_waiting_decisions(&self) -> &[crate::WaitingDecision] {
        &self.committed.latest_waiting_decisions
    }

    /// 刚完成 successful tick 的 Waiting transition event batch。
    /// 跨修订成功切换后置空；需要历史记录的调用方必须在切换前消费。
    /// 同修订切换、生命周期命令和失败操作保留原批次。
    #[must_use]
    pub fn latest_transition_events(&self) -> &[crate::TrafficTransitionEvent] {
        &self.committed.latest_transition_events
    }

    /// 稳定更新顺序，含 Active / Parked / Completed。
    #[must_use]
    pub fn live_vehicles(&self) -> &[VehicleHandle] {
        &self.committed.live_order
    }

    /// 按代际感知句柄读取已提交车辆状态；句柄失效返回 `None`。
    #[inline(always)]
    pub(crate) fn vehicle_state(&self, handle: VehicleHandle) -> Option<VehicleState> {
        self.read_view().vehicle_state(handle)
    }

    /// 本世界已注册路线的边序列。句柄无效时返回 `None`。
    #[must_use]
    pub fn route_edges(
        &self,
        route: RouteHandle,
    ) -> Option<&[laneflow_static_contract::LaneEdgeOrdinal]> {
        self.read_view().route_edges(route)
    }

    /// 本世界当前有效路线句柄，按槽位下标。
    pub fn live_routes(&self) -> impl Iterator<Item = RouteHandle> + '_ {
        self.committed
            .routes
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                slot.compiled.as_ref().map(|_| {
                    RouteHandle::new(
                        u32::try_from(index).expect("route index fits u32"),
                        slot.generation,
                    )
                })
            })
    }

    /// 本世界已注册路线在 `hop` 处的机动门只读定位（#285 复杂路口观测 G1 §2）。
    ///
    /// 只查询本世界已注册 `CompiledRoute.hop_gate`、相应边与共享静态路网整数毫米
    /// 边长；Gate 在该 hop 的 from-edge 末端，不在调用方重跑 route
    /// normalization。stale route、越界 hop 或该 hop 没有 Gate 时返回
    /// `None`，不就近选择另一道 Gate。读取为 O(1)、无堆分配，不改变世界或
    /// 摘要；同一静态 Gate 的重复经过按各自 hop 分别返回，不折叠。
    #[must_use]
    pub fn route_gate(&self, route: RouteHandle, hop: u32) -> Option<RouteGateObservation> {
        let compiled = self.compiled_route(route)?;
        let hop_index = hop as usize;
        let gate = (*compiled.hop_gate.get(hop_index)?)?;
        let edge = *compiled.edges.get(hop_index)?;
        let progress_mm = *self
            .traffic()
            .lane_lengths_millimetres()
            .get(edge.index())?;
        Some(RouteGateObservation {
            route,
            hop,
            gate,
            edge,
            progress_mm,
        })
    }

    /// 按路线句柄读取已编译路线；句柄失效返回 `None`。
    pub(crate) fn compiled_route(&self, route: RouteHandle) -> Option<&CompiledRoute> {
        self.read_view().compiled_route(route)
    }

    /// 仅校验剩余路线上未通过冲突门的静态空下游净空与有限距离。
    pub(crate) fn check_active_conflict_downstream_clearance(
        &self,
        route: RouteHandle,
        cursor: usize,
        progress_mm: u32,
        carry_um: u16,
        profile: VehicleProfileView,
    ) -> Result<(), ConflictCapabilityError> {
        let compiled = self
            .compiled_route(route)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        check_conflict_downstream_clearance(
            compiled,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            cursor,
            progress_mm,
            carry_um,
            profile,
        )
    }

    /// 仅校验已越过但未清空冲突门的既有 Conflict authority。
    pub(crate) fn check_active_conflict_authority_with_options(
        &self,
        route: RouteHandle,
        cursor: usize,
        progress_mm: u32,
        carry_um: u16,
        vehicle_length_mm: u32,
        options: ConflictCapabilityOptions,
    ) -> Result<(), ConflictCapabilityError> {
        let compiled = self
            .compiled_route(route)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        check_conflict_authority_with_options(
            compiled,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            cursor,
            progress_mm,
            carry_um,
            vehicle_length_mm,
            options,
        )
    }

    /// 带可选既有授权跳的 Conflict 能力与空下游净空校验。
    pub(crate) fn check_active_conflict_capability_with_options(
        &self,
        route: RouteHandle,
        cursor: usize,
        progress_mm: u32,
        carry_um: u16,
        profile: VehicleProfileView,
        options: ConflictCapabilityOptions,
    ) -> Result<(), ConflictCapabilityError> {
        let compiled = self
            .compiled_route(route)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        check_conflict_capability_with_options(
            compiled,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            cursor,
            progress_mm,
            carry_um,
            profile,
            options,
        )
    }

    /// 判断路线自游标起的后缀对该参与者类别是否存在准入拒绝。
    pub(crate) fn route_suffix_denied(
        &self,
        route: RouteHandle,
        class: laneflow_static_contract::ParticipantClassOrdinal,
        cursor: usize,
    ) -> bool {
        let Some(edges) = self.route_edges(route) else {
            return true;
        };
        let Some(compiled) = self.compiled_route(route) else {
            return true;
        };
        route_access_denied(
            self.binding.revision.traffic(),
            class,
            edges,
            cursor,
            compiled
                .maneuvers
                .iter()
                .map(|occurrence| (occurrence.path, occurrence.exit_route_edge_index)),
        )
    }

    fn overlap_relation(
        &self,
        route: RouteHandle,
        cursor: usize,
        progress: u32,
        length: u32,
        blocker: VehicleHandle,
    ) -> (bool, i64) {
        let Some(spawn_edges) = self.route_edges(route) else {
            return (true, 0);
        };
        let Some(leader) = self.vehicle_state(blocker) else {
            return (true, 0);
        };
        let Some(blocker_edges) = self.route_edges(leader.route) else {
            return (true, 0);
        };
        let Ok(blocker_index) = usize::try_from(leader.route_edge_index) else {
            return (true, 0);
        };
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        if let Some(gap) = occupancy_front_gap(
            lengths,
            spawn_edges,
            cursor,
            progress,
            blocker_edges,
            blocker_index,
            leader.progress_mm,
            leader.length_mm,
        ) {
            return (true, gap);
        }
        if let Some(gap) = occupancy_front_gap(
            lengths,
            blocker_edges,
            blocker_index,
            leader.progress_mm,
            spawn_edges,
            cursor,
            progress,
            length,
        ) {
            return (false, gap);
        }
        (true, 0)
    }

    /// 释放一次路线引用计数；句柄失效或路线已移除时忽略。
    pub(crate) fn release_route_ref(&mut self, route: RouteHandle) {
        let Ok(index) = usize::try_from(route.index()) else {
            return;
        };
        let Some(slot) = self.committed.routes.get_mut(index) else {
            return;
        };
        if slot.generation != route.generation() || slot.compiled.is_none() {
            return;
        }
        slot.live_vehicles = slot.live_vehicles.saturating_sub(1);
    }

    pub(crate) fn live_rank(&mut self, vehicle: VehicleHandle) -> Option<usize> {
        let live_len = self.committed.live_order.len();
        if !self.derived.live_order_index.is_current(live_len) {
            return self
                .committed
                .live_order
                .iter()
                .position(|handle| *handle == vehicle);
        }
        match self.derived.live_order_index.rank(
            &self.committed.live_order,
            self.committed.vehicles.len(),
            vehicle,
        ) {
            Ok(rank) => rank.map(|rank| rank as usize),
            Err(()) => self
                .committed
                .live_order
                .iter()
                .position(|handle| *handle == vehicle),
        }
    }

    /// 按稳定更新顺序重建 Active 车辆派生顺序表。
    pub(crate) fn rebuild_active_order(&mut self) {
        self.derived.live_order_index.invalidate();
        #[cfg(test)]
        super::parking_command_research::note(|counts| {
            counts.active_builds += 1;
            counts.live_visits += self.committed.live_order.len();
        });
        let vehicles = &self.committed.vehicles;
        self.derived.active_order.clear();
        for handle in self.committed.live_order.iter().copied() {
            let index = usize::try_from(handle.index()).expect("vehicle index fits usize");
            if vehicles.get(index).is_some_and(|slot| {
                slot.generation == handle.generation()
                    && slot
                        .state
                        .as_ref()
                        .is_some_and(|state| state.status == VehicleStatus::Active)
            }) {
                self.derived.active_order.push(handle);
                #[cfg(test)]
                super::parking_command_research::note(|counts| counts.active_writes += 1);
            }
        }
    }

    /// 按当前已提交时刻重算全部信号组指示。
    pub(crate) fn refresh_signals(&mut self) {
        fill_signal_aspects(
            self.binding.revision.as_ref(),
            self.committed.time_ms,
            &mut self.committed.signal_aspects,
        );
    }
}

impl TrafficWorld {
    /// 世界安装时绑定的配置集标识，可用于核对计划和回放。
    ///
    /// # Panics
    /// 世界因执行 panic 失效时拒绝查询。
    #[must_use]
    pub fn profile_set_id(&self) -> laneflow_static_contract::ParticipantProfileSetId {
        self.profiles().profile_set().id()
    }

    /// 世界绑定的车型与类别对应表。切换路网修订后应重新获取。
    ///
    /// # Panics
    /// 世界因执行 panic 失效时拒绝查询。
    #[must_use]
    pub fn profiles(&self) -> &laneflow_static_network::ResolvedVehicleProfiles {
        self.execution.assert_usable();
        &self.state.binding.profiles
    }

    /// 安装完整共享路网修订并指名已提交来源（#302 活动聚合）。失败不留下
    /// 可观察的半个 world。
    ///
    /// 来源的 `NetworkRevisionId` 必须与共享路网修订 origin 精确相等；发布来源的
    /// digest / length 差异（同修订重发布）按合同只承担来源审计，不构成拒绝条件。
    /// 编辑来源的差异基线必须与 origin 的 LFCA digest / length 逐字节对应。
    ///
    /// # Errors
    ///
    /// 来源修订号与共享路网修订 origin 不一致、编辑来源差异基线不对应
    /// （[`InstallError::EditableDiffBaseMismatch`]）、
    /// 信号程序与受检步长不兼容、共享静态路网
    /// 需要显式路权策略而未固定/策略未知/策略派生溢出或分配失败（
    /// `PolicyRequired` / `UnknownPolicy` / `PolicyGapOverflow` /
    /// `PolicyCapacityOverflow` / `PolicyAllocationFailed`），或冲突仲裁器容量、
    /// 分配与网络不变量安装失败时返回相应 [`InstallError`]；失败不留下可观察的
    /// 半个 world。交通准备完成后，执行配置超出当前后端能力返回
    /// [`InstallError::ExecutionInit`]，不静默降级；必需计划准备失败返回
    /// [`InstallError::ExecutionPlan`]。执行资源只在计划完成后创建。
    pub fn install(input: crate::WorldInstallInput) -> Result<Self, InstallError> {
        let state = crate::kernel::state::WorldState::prepare_traffic_state(
            input.revision,
            input.profiles,
            input.config,
            input.source,
            input.world_id,
            input.policy_selection,
        )?;
        let execution = crate::kernel::execution::WorldExecution::prepare(input.execution, &state)
            .map_err(|error| match error {
                crate::kernel::execution::ExecutionPreparationError::Init(error) => {
                    InstallError::ExecutionInit(error)
                }
                crate::kernel::execution::ExecutionPreparationError::Plan(error) => {
                    InstallError::ExecutionPlan(error)
                }
            })?;
        Ok(Self { state, execution })
    }

    /// 已提交路网来源（#302 活动聚合的来源指名）。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn committed_source(&self) -> &CommittedNetworkSource {
        self.execution.assert_usable();
        self.state.committed_source()
    }

    /// 宿主指定的世界身份（切换描述符 `worldBinding` 的比对对象）。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn world_id(&self) -> WorldId {
        self.execution.assert_usable();
        self.state.world_id()
    }

    /// 安装时由宿主选定的世界策略选择。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn policy_selection(&self) -> crate::WorldPolicySelection {
        self.execution.assert_usable();
        self.state.policy_selection()
    }

    /// 当前世界唯一所选策略，借用同一个共享路网修订。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn policy(&self) -> Option<laneflow_static_network::PolicyView<'_>> {
        self.execution.assert_usable();
        self.state.policy()
    }

    /// 当前世界策略的间隙接受参数派生表。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn policy_gap_profiles(&self) -> &[crate::DerivedPolicyGap] {
        self.execution.assert_usable();
        self.state.policy_gap_profiles()
    }

    /// 把当前修订内的 passage 地址派生为可持久化的稳定 locator。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn conflict_passage_locator(
        &self,
        address: crate::ConflictPassageAddress,
    ) -> Option<crate::ConflictPassageLocator> {
        self.execution.assert_usable();
        self.state.conflict_passage_locator(address)
    }

    /// 返回已注册路线中的 exact conflict occurrence locator。
    ///
    /// 该只读派生不授予通行权；循环路线中的重复 passage 由 occurrence 下标区分，
    /// 其 `stable_locator` 仍只包含跨修订所需的两个稳定 ID。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn conflict_passage_occurrence_locator(
        &self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
    ) -> Option<crate::ConflictPassageOccurrenceLocator> {
        self.execution.assert_usable();
        self.state
            .conflict_passage_occurrence_locator(route, conflict_occurrence_index)
    }

    /// 当前共享静态路网中的静态 conflict passage cell 数；动态路线及其重复 occurrence 不复制 cell。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn conflict_passage_cell_count(&self) -> usize {
        self.execution.assert_usable();
        self.state.conflict_passage_cell_count()
    }

    /// 返回该车辆当前由 Conflict arbiter 单独持有的 committed reservation。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn conflict_reservation(
        &self,
        vehicle: VehicleHandle,
    ) -> Option<crate::ConflictReservation> {
        self.execution.assert_usable();
        self.state.conflict_reservation(vehicle)
    }

    /// 策略派生的求值前沿证明时长（毫秒）；无间隙接受参数时为 `None`。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn frontier_proof_horizon_ms(&self) -> Option<u64> {
        self.execution.assert_usable();
        self.state.frontier_proof_horizon_ms()
    }

    /// 当前活动世界世代。成功切换后递增；失败或放弃保持不变。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn world_generation(&self) -> WorldGeneration {
        self.execution.assert_usable();
        self.state.world_generation()
    }

    /// 共享路网修订。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn revision(&self) -> Arc<SharedNetworkRevision> {
        self.execution.assert_usable();
        self.state.revision()
    }

    /// 共享 Traffic component。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn traffic(&self) -> &laneflow_static_network::SharedTrafficNetwork {
        self.execution.assert_usable();
        self.state.traffic()
    }

    /// 已提交 `tick_index`。`install` 后为 0；成功 `step` 与 `StepOutcome` 一致；失败不变。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn tick_index(&self) -> u64 {
        self.execution.assert_usable();
        self.state.tick_index()
    }

    /// 已提交 `time_ms`。`install` 后为 0；成功 `step` 与 `StepOutcome` 一致；失败不变。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn time_ms(&self) -> u64 {
        self.execution.assert_usable();
        self.state.time_ms()
    }

    /// 已应用输入命令计数（快照合同 §3 双游标之一）。
    ///
    /// 生命周期命令（路线、车辆、parking lifecycle 与原子 replace/despawn）成功返回即
    /// 计数；合法 parking `NoChange` 同样计数，失败命令不计数。`step`
    /// 与切换事务不是输入命令，不推进本游标。安装后为零。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn command_cursor(&self) -> u64 {
        self.execution.assert_usable();
        self.state.command_cursor()
    }

    /// 测试专用：把命令游标拨到指定值，用来覆盖耗尽后的注册回滚。
    #[cfg(any(test, feature = "placement-fixtures"))]
    pub fn set_command_cursor_for_test(&mut self, cursor: u64) {
        self.execution.assert_usable();
        self.state.set_command_cursor_for_test(cursor);
    }

    /// 已提交切换事件游标（快照合同 §3 双游标之一；#513 C 部分 起
    /// 随事件批次通道成为真实轴）。安装后为零；每次成功切换（含放弃后
    /// 重试成功）恰递增一个事件批次。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn event_cursor(&self) -> u64 {
        self.execution.assert_usable();
        self.state.event_cursor()
    }

    /// 安装时冻结的 world 配置。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn config(&self) -> WorldConfig {
        self.execution.assert_usable();
        self.state.config()
    }

    /// 安装或 fresh restore 时由宿主显式提供的执行配置；路网切换保持此值。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub const fn execution_config(&self) -> crate::ExecutionConfig {
        self.execution.assert_usable();
        self.execution.config()
    }

    /// 注册本世界路线。失败不留下半条路线。
    ///
    /// 在 compiled 槽位物化分段 `u32` 前缀、后缀距离、受控 hop 链和限速下降转换；
    /// 不上 `u64`，不存当前红灯。句柄不含 world 身份，只在本 `TrafficWorld` 内有效。
    ///
    /// # Errors
    ///
    /// 边序列为空、序号越出共享静态路网、相邻边不连通或机动转移无法唯一匹配（
    /// `ManeuverMismatch` / `AmbiguousManeuver`）、等待区本地存储跨度无法表示
    /// （`WaitingStorageSpanUnbounded`）、命令游标耗尽（
    /// `RouteError::CommandCursorExhausted`）、路线/边出现记录/冲突出现记录容量不足
    /// 或编译缓冲预留失败时返回相应 [`RouteError`]；失败不留下半条路线。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn register_route(&mut self, input: RouteRegisterInput) -> Result<RouteHandle, RouteError> {
        self.execution.assert_usable();
        self.state.register_route(input)
    }

    /// 只移除本世界已注册路线。
    ///
    /// # Errors
    ///
    /// 句柄失效（[`RouteError::StaleHandle`]）、仍有车辆使用该路线（
    /// [`RouteError::InUse`]）或命令游标耗尽时返回相应 [`RouteError`]。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn remove_route(&mut self, route: RouteHandle) -> Result<(), RouteError> {
        self.execution.assert_usable();
        self.state.remove_route(route)
    }

    /// 生成一辆车。失败不留半辆车。
    ///
    /// # Errors
    ///
    /// 车辆输入校验失败（profile/路线/进度/初速/容量/准入/开放入口/范围内车身/车身重叠/裁决权不可
    /// 重建/冲突门下游空净空不足/等待区存储跨度不足/当前停车约束/前方降速/前车或后车安全/占用索引
    /// 分配）、观测状态序号或命令游标耗尽时返回相应 [`SpawnError`]；失败不留半辆车，
    /// 也不推进命令游标。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    /// 占用索引过期且执行资源可并行时，命令会在执行作用域里重建索引；这次执行 panic
    /// 会先结算全部已分发任务，再向宿主传播，世界随之失效。
    pub fn spawn_vehicle(&mut self, input: VehicleSpawnInput) -> Result<VehicleHandle, SpawnError> {
        self.command_with_parallel_occupancy(|state| state.spawn_vehicle(input))
    }

    /// 生命周期命令走到重叠检查或占用索引重建点、相应索引已过期时让出：在执行作用域里
    /// 借执行资源备好两份索引，再从头执行这条命令（`traffic-runtime-vehicle-placement.md`
    /// 第 8、9 节）。让出前命令没有提交任何东西。占用索引并行重建失败时两份索引都保持
    /// 原状，重新执行的命令在原位置串行重建并照常报错。资源不能并行时直接执行。
    pub(crate) fn command_with_parallel_occupancy<R>(
        &mut self,
        mut command: impl FnMut(&mut crate::kernel::state::WorldState) -> R,
    ) -> R {
        use crate::kernel::occupancy::CommandOccupancy;
        self.execution.assert_usable();
        if !self.execution.coordinator_parallel() {
            return command(&mut self.state);
        }
        self.state.workspace.command_occupancy = CommandOccupancy::Yield;
        let first = command(&mut self.state);
        let yielded = std::mem::take(&mut self.state.workspace.command_occupancy)
            == CommandOccupancy::Yielded;
        if !yielded {
            return first;
        }
        #[cfg(test)]
        COMMAND_OCCUPANCY_YIELDS.set(COMMAND_OCCUPANCY_YIELDS.get() + 1);
        // 失败时索引保持原状，留给下面的命令在原位置重建并报告。
        self.execution.run(&mut self.state, |state, resources| {
            state.rebuild_command_indexes(resources);
        });
        command(&mut self.state)
    }

    /// 放入一辆已经处于该活动状态的车，不检查新生成的运动安全。
    ///
    /// 仅 `placement-fixtures` 测试特性提供。引用、车身重叠和通行权仍与生成相同。
    /// 这不是宿主的需求入口。新车走 [`Self::spawn_vehicle`]。
    ///
    /// # Errors
    ///
    /// 与 [`Self::spawn_vehicle`] 相同，但不返回当前停车约束、前方降速、前车或后车
    /// 不安全。失败不留半辆车，也不推进命令游标。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[cfg(feature = "placement-fixtures")]
    pub fn place_existing_active_vehicle(
        &mut self,
        input: VehicleSpawnInput,
    ) -> Result<VehicleHandle, SpawnError> {
        self.execution.assert_usable();
        self.state.place_existing_active_vehicle(input)
    }

    /// 把接近名单留成空的，并标成推进世代之前的当前观测序号。
    ///
    /// 只给测试把「观测序号没变、世界世代变了」从真实切换里拆出来。名单看起来仍
    /// 对得上旧世代，但里面没有车。世代耗尽时返回 `false`，已提交世界不变。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[cfg(feature = "placement-fixtures")]
    #[doc(hidden)]
    pub fn detach_contender_cache_generation_for_test(&mut self) -> bool {
        self.execution.assert_usable();
        self.state.detach_contender_cache_generation_for_test()
    }

    /// 丢掉接近名单并按当前车辆重算。给测试对照增量更新和整份重算。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic。
    #[cfg(feature = "placement-fixtures")]
    #[doc(hidden)]
    pub fn force_rebuild_contenders_for_test(&mut self) {
        self.execution.assert_usable();
        self.state.force_rebuild_contenders_for_test();
    }

    /// 当前接近名单的名次和排队记录，按区、车、序号排列。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic。
    #[cfg(feature = "placement-fixtures")]
    #[doc(hidden)]
    pub fn contender_fingerprint_for_test(&mut self) -> Vec<(u32, u32, u32, u32)> {
        self.execution.assert_usable();
        self.state.contender_fingerprint_for_test()
    }

    /// 当前接近名单里有车的格点，按格点下标排列，含留下的两名车与估计。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic。
    #[cfg(feature = "placement-fixtures")]
    #[doc(hidden)]
    pub fn contender_cells_for_test(&self) -> Vec<String> {
        self.execution.assert_usable();
        self.state.contender_cells_for_test()
    }

    /// 把 live 的 Completed 车辆原子替换为新的 Active 车辆。
    ///
    /// 入口占用、当前停车约束、前车或后车不安全都可以稍后用同一输入再试。降不到前方限速时，同一初速再试仍会失败，须降低初速或更换输入。输入本身非法
    /// 仍是致命错误。任一失败都保持已提交世界不变。成功后旧句柄立即 stale；公开契约
    /// 不保证同一 slot index。
    ///
    /// # Errors
    ///
    /// 句柄失效或车辆未 `Completed`、停车占用未释放、冲突/等待不变量破坏、输入
    /// 校验失败（profile/路线/进度/初速/准入/开放入口/范围内车身，含新候选的等待区存储、冲突裁决权、
    /// 冲突门下游空净空不足、当前停车约束、前方降速、前车或后车安全：`WaitingVehicleTooLong` /
    /// `WaitingStatefulManeuverInterior` / `ConflictAuthorityRequired` /
    /// `ConflictDownstreamClearance` / `StopConstraintUnsatisfiable` /
    /// `DownstreamSpeedUnsatisfiable` / `UnsafeLeader` / `UnsafeFollower` /
    /// `BranchOriginMissing` / `EntranceBody`）、观测状态序号或命令游标耗尽（
    /// `ObservationStateSequenceExhausted` / `CommandCursorExhausted`）或入口占用
    /// 被占时返回相应 [`ReplaceError`]。[`ReplaceError::Blocked`]、当前停车约束、前车或后车不安全可稍后用同一输入再试。`DownstreamSpeedUnsatisfiable` 须降低初速或更换输入。`EntranceBody` 须修正入口或把范围内车尾写进路线，`BranchOriginMissing` 须向前补足路线，等下一拍都不能通过。输入错误为致命错误；任一失败保持已提交世界不变。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    /// 占用索引过期且执行资源可并行时，命令会在执行作用域里重建索引；这次执行 panic
    /// 会先结算全部已分发任务，再向宿主传播，世界随之失效。
    pub fn replace_completed_vehicle(
        &mut self,
        old: VehicleHandle,
        input: VehicleSpawnInput,
    ) -> Result<VehicleReplaceRecord, ReplaceError> {
        self.command_with_parallel_occupancy(|state| state.replace_completed_vehicle(old, input))
    }

    /// 把已完成的车换成一个已经在路上的状态，不检查新鲜运动安全，也不检查开放入口。
    ///
    /// 仅 `placement-fixtures` 测试特性提供。不是宿主的需求入口。
    ///
    /// # Errors
    ///
    /// 与 [`Self::replace_completed_vehicle`] 相同，但不返回 `EntranceBody`、当前停车约束、前方降速、
    /// 前车或后车不安全。开放入口和出发速度上界都不在这条测试入口上检查。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[cfg(feature = "placement-fixtures")]
    pub fn replace_existing_completed_vehicle(
        &mut self,
        old: VehicleHandle,
        input: VehicleSpawnInput,
    ) -> Result<VehicleReplaceRecord, ReplaceError> {
        self.execution.assert_usable();
        self.state.replace_existing_completed_vehicle(old, input)
    }

    /// 固定步进。`delta_time_ms` 必须等于 `WorldConfig.fixed_delta_time_ms`；
    /// `tick_index`/`time_ms` 用 checked 加法。运动、跟车与信号遵守只读 snapshot(T)；
    /// 成功后再提交 T+D 的 pose、时间与 `committed_signal_groups`。相位边界落在
    /// `[T, T+D)` 时该拍仍用 snapshot(T) 灯色。失败不推进时间，已提交查询与失败前一致。
    /// 生命周期命令只在两次 `step` 之间调用。
    ///
    /// # Errors
    ///
    /// `delta_time_ms` 与 world 固定步长不一致、`tick_index`/`time_ms` checked
    /// 加法溢出、观测状态序号或等待区 admission 序号耗尽、运动产生非有限值、
    /// 占用容量或预留失败、或内部不变量遍历失败时返回相应 [`StepError`]；失败
    /// 不推进时间，已提交查询与失败前一致。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    /// 本次执行 panic 会先结算全部已分发任务，再向宿主传播。
    pub fn step(&mut self, input: TickInput) -> Result<StepOutcome, StepError> {
        self.execution.assert_usable();
        self.execution.run(&mut self.state, |state, resources| {
            #[cfg(feature = "execution-evidence")]
            let _step = crate::kernel::execution_evidence::step();
            state.step(input, Some(resources))
        })
    }

    /// 取走自上次调用以来本世界执行作用域内累计的调度证据。
    ///
    /// 只在证据构建（`execution-evidence` feature）中存在。计时含插桩开销，
    /// 不作为性能认证。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[cfg(feature = "execution-evidence")]
    pub fn take_execution_evidence(&mut self) -> crate::ExecutionEvidence {
        self.execution.assert_usable();
        self.execution.take_evidence()
    }

    /// 当前资源账快照；遍历全部自有存储，开销与世界规模成正比。
    ///
    /// 只在证据构建（`execution-evidence` feature）中存在。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[cfg(feature = "execution-evidence")]
    pub fn resource_evidence(&self) -> crate::ResourceEvidence {
        self.execution.assert_usable();
        self.execution.resource_evidence(&self.state)
    }

    /// 稳定顺序（live 顺序）的已提交 pose 源惰性迭代器。
    ///
    /// 迭代器生命周期绑定本世界：持有期间借用检查禁止步进、提交生命周期命令
    /// 或切换根。创建迭代器先执行执行失效检查、不扫描来源；不承诺
    /// `ExactSizeIterator`。调用方显式 `collect` 的快照可以活过借用期，但不
    /// 因此获得跨切换重放资格。
    ///
    /// ```compile_fail
    /// use laneflow_runtime::{TickInput, TrafficWorld};
    ///
    /// fn step_while_iterating(world: &mut TrafficWorld, input: TickInput) {
    ///     let mut sources = world.committed_pose_sources();
    ///     world.step(input).unwrap();
    ///     // 迭代器仍被使用，借用未结束：上一行不能编译。
    ///     std::hint::black_box(sources.next());
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn committed_pose_sources(&self) -> impl Iterator<Item = (VehicleHandle, PoseSource)> + '_ {
        self.execution.assert_usable();
        self.state.committed_pose_sources()
    }

    /// 按代际感知句柄读取单辆车的已提交 pose 来源；与全量入口共用同一判定原语。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    ///
    /// # Errors
    ///
    /// 句柄不指向当前世界的有效已提交车辆（槽位不存在、已移除或代际失效）时返回
    /// [`CommittedPoseSourceError::UnknownVehicle`]；句柄有效但当前不产生 pose
    /// （Completed、virtual Parked）返回 `Ok(None)`。
    pub fn committed_pose_source(
        &self,
        vehicle: VehicleHandle,
    ) -> Result<Option<PoseSource>, CommittedPoseSourceError> {
        self.execution.assert_usable();
        self.state.committed_pose_source(vehicle)
    }

    /// 按停车位序号读占用者。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn committed_parking_occupant(&self, space: ParkingSpaceOrdinal) -> Option<VehicleHandle> {
        self.execution.assert_usable();
        self.state.committed_parking_occupant(space)
    }

    /// 车辆的只读 tagged parking binding。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn parking_binding(&self, vehicle: VehicleHandle) -> Option<ParkingBinding> {
        self.execution.assert_usable();
        self.state.parking_binding(vehicle)
    }

    /// 显式泊位的排他资源状态。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn parking_space_state(&self, space: ParkingSpaceOrdinal) -> Option<ParkingSpaceState> {
        self.execution.assert_usable();
        self.state.parking_space_state(space)
    }

    /// 设施显式池、虚拟池和总量的守恒查询。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn parking_facility_counts(
        &self,
        facility: laneflow_static_contract::ParkingFacilityOrdinal,
    ) -> Option<ParkingFacilityCounts> {
        self.execution.assert_usable();
        self.state.parking_facility_counts(facility)
    }

    /// 稳定按组序号的当前 aspect。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn committed_signal_groups(&self) -> CommittedSignalGroupBatch {
        self.execution.assert_usable();
        self.state.committed_signal_groups()
    }

    /// 已提交车辆快照。`Completed` 仍可读；stale 句柄返回 `None`。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn vehicle(&self, handle: VehicleHandle) -> Option<VehicleState> {
        self.execution.assert_usable();
        self.state.vehicle(handle)
    }

    /// WaitingZone 的已提交计数；未知 zone 返回 `None`。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn waiting_zone(
        &self,
        zone: laneflow_static_contract::WaitingZoneOrdinal,
    ) -> Option<crate::WaitingZoneSnapshot> {
        self.execution.assert_usable();
        self.state.waiting_zone(zone)
    }

    /// 按 `(zone ordinal, admission sequence)` 排列的全部 Waiting member。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn waiting_zone_members(&self) -> &[crate::WaitingZoneMember] {
        self.execution.assert_usable();
        self.state.waiting_zone_members()
    }

    /// 刚完成 successful tick 的 Waiting admission decision batch。
    /// 跨修订成功切换后置空；需要历史记录的调用方必须在切换前消费。
    /// 同修订切换、生命周期命令和失败操作保留原批次。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn latest_waiting_decisions(&self) -> &[crate::WaitingDecision] {
        self.execution.assert_usable();
        self.state.latest_waiting_decisions()
    }

    /// 刚完成 successful tick 的 Waiting transition event batch。
    /// 跨修订成功切换后置空；需要历史记录的调用方必须在切换前消费。
    /// 同修订切换、生命周期命令和失败操作保留原批次。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn latest_transition_events(&self) -> &[crate::TrafficTransitionEvent] {
        self.execution.assert_usable();
        self.state.latest_transition_events()
    }

    /// 稳定更新顺序，含 Active / Parked / Completed。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn live_vehicles(&self) -> &[VehicleHandle] {
        self.execution.assert_usable();
        self.state.live_vehicles()
    }

    /// 本世界已注册路线的边序列。句柄无效时返回 `None`。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn route_edges(
        &self,
        route: RouteHandle,
    ) -> Option<&[laneflow_static_contract::LaneEdgeOrdinal]> {
        self.execution.assert_usable();
        self.state.route_edges(route)
    }

    /// 已登记路线的窗口，按源出现下标严格升序。有效普通路线返回空切片。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic。
    #[must_use]
    pub fn route_handoff_windows(
        &self,
        route: RouteHandle,
    ) -> Option<&[(u32, laneflow_static_network::vehicle::HandoffBinding)]> {
        self.execution.assert_usable();
        Some(self.state.compiled_route(route)?.handoff_windows())
    }

    /// 本世界当前有效路线句柄，按槽位下标。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn live_routes(&self) -> impl Iterator<Item = RouteHandle> + '_ {
        self.execution.assert_usable();
        self.state.live_routes()
    }

    /// 本世界已注册路线在 `hop` 处的机动门只读定位（#285 复杂路口观测 G1 §2）。
    ///
    /// 只查询本世界已注册 `CompiledRoute.hop_gate`、相应边与共享静态路网整数毫米
    /// 边长；Gate 在该 hop 的 from-edge 末端，不在调用方重跑 route
    /// normalization。stale route、越界 hop 或该 hop 没有 Gate 时返回
    /// `None`，不就近选择另一道 Gate。读取为 O(1)、无堆分配，不改变世界或
    /// 摘要；同一静态 Gate 的重复经过按各自 hop 分别返回，不折叠。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn route_gate(&self, route: RouteHandle, hop: u32) -> Option<RouteGateObservation> {
        self.execution.assert_usable();
        self.state.route_gate(route, hop)
    }
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 当前世界唯一所选策略，借用同一个共享路网修订。
    #[must_use]
    pub(crate) fn policy(self) -> Option<laneflow_static_network::PolicyView<'a>> {
        self.binding.policy_binding.policy(&self.binding.revision)
    }

    /// 把当前修订内的 passage 地址派生为可持久化的稳定 locator。
    ///
    /// 地址需属于当前世界的已安装路口仲裁器。
    #[must_use]
    pub(crate) fn conflict_passage_locator(
        self,
        address: crate::ConflictPassageAddress,
    ) -> Option<crate::ConflictPassageLocator> {
        if !self.conflict_read().contains_address(address) {
            return None;
        }
        let zone = address.zone();
        Some(crate::ConflictPassageLocator::new(
            self.binding
                .revision
                .identity()
                .stable_id(address.stream())?,
            self.binding.revision.identity().stable_id(zone)?,
        ))
    }

    /// 返回已注册路线中的 exact conflict occurrence locator。
    ///
    /// 该只读派生不授予通行权；循环路线中的重复 passage 由 occurrence 下标区分，
    /// 其 `stable_locator` 仍只包含跨修订所需的两个稳定 ID。
    #[must_use]
    pub(crate) fn conflict_passage_occurrence_locator(
        self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
    ) -> Option<crate::ConflictPassageOccurrenceLocator> {
        let compiled = self.compiled_route(route)?;
        let occurrence = *compiled
            .conflicts
            .get(usize::try_from(conflict_occurrence_index).ok()?)?;
        let stable_locator = crate::ConflictPassageLocator::new(
            self.binding
                .revision
                .identity()
                .stable_id(occurrence.stream)?,
            self.binding
                .revision
                .identity()
                .stable_id(occurrence.zone)?,
        );
        compiled.conflict_occurrence_locator(route, conflict_occurrence_index, stable_locator)
    }

    /// 返回该车辆当前由 Conflict arbiter 单独持有的 committed reservation。
    #[must_use]
    pub(crate) fn conflict_reservation(
        self,
        vehicle: VehicleHandle,
    ) -> Option<crate::ConflictReservation> {
        self.conflict_read().reservation(vehicle)
    }

    /// 校验车辆位置是否仍停留在资格授予的 admission Gate 边界（上游边终点或规范跨过侧）。
    pub(crate) fn conflict_eligibility_position_valid(
        self,
        state: &VehicleState,
        eligibility: crate::ConflictEligibilityState,
    ) -> bool {
        let hop = eligibility.locator().admission_gate_hop();
        let Some(compiled) = self.compiled_route(state.route) else {
            return false;
        };
        let Some(edge) = compiled.edges.get(hop as usize) else {
            return false;
        };
        let at_upstream_edge_end = state.route_edge_index == hop
            && state.progress_mm
                == self.binding.revision.traffic().lane_lengths_millimetres()[edge.index()]
            && state.carry_um == 0;
        let at_canonical_crossed_side = hop.checked_add(1).is_some_and(|crossed_hop| {
            compiled.edges.get(crossed_hop as usize).is_some()
                && state.route_edge_index == crossed_hop
                && state.progress_mm == 0
                && state.carry_um == 0
        });
        at_upstream_edge_end || at_canonical_crossed_side
    }

    /// 同一资格谓词同时用于已发布状态与拍后暂存，信号时刻由调用方显式选择。
    pub(crate) fn conflict_eligibility_valid_with_signals(
        self,
        state: &VehicleState,
        eligibility: crate::ConflictEligibilityState,
        signals: crate::kernel::tick::gate_policy::SignalFrame<'_>,
    ) -> bool {
        let locator = eligibility.locator();
        if state.status != VehicleStatus::Active
            || self.conflict_reservation(state.handle).is_some()
            || locator.route() != state.route
            || self.conflict_passage_occurrence_locator(
                state.route,
                locator.conflict_occurrence_index(),
            ) != Some(locator)
            || !self.conflict_eligibility_position_valid(state, eligibility)
        {
            return false;
        }
        let Some(gate) = self
            .compiled_route(state.route)
            .and_then(|compiled| compiled.hop_gate.get(locator.admission_gate_hop() as usize))
            .copied()
            .flatten()
        else {
            return false;
        };
        matches!(
            self.gate_policy_decision_with_signals(gate, state.profile, signals),
            crate::GatePolicyDecision::Candidate(_)
        )
    }

    /// 从 reservation 级 exact route/Gate/passage 证明构造 downstream 派生计划。
    pub(crate) fn reservation_downstream_claim_plan(
        self,
        range: crate::ConflictPassageRange,
        vehicle: VehicleState,
    ) -> Result<ReservationDownstreamClaimPlan, ConflictAcquireError> {
        let [gate, target] = self.reservation_clearance(range, vehicle.length_mm)?;
        let invalid = ConflictAcquireError::InvalidBundle;
        self.with_gap_edges(ReservationDownstreamClaimPlan {
            route: range.route(),
            plan: crate::kernel::conflict::downstream_claim_plan(gate, target)?,
            min_gap_mm: self.min_gap_mm(&vehicle).ok_or(invalid)?,
            stack_gap_mm: self.stack_gap_mm(&vehicle).ok_or(invalid)?,
            stacked: false,
            gap_edges: 0,
        })
    }

    /// 把单车计划的终点延长到 `target`，并按叠放间距重求间距段；不得越过下一未授权 Gate 或登记横移的源边
    /// 末端。终点不变时仍是单车计划（联合设计 §6.11）。
    pub(crate) fn extend_downstream_claim_plan(
        self,
        single: ReservationDownstreamClaimPlan,
        gate_hop: u32,
        target: crate::DownstreamRoutePoint,
    ) -> Result<ReservationDownstreamClaimPlan, ConflictAcquireError> {
        let compiled = self
            .compiled_route(single.route)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let plan = single.plan.with_authorized_target(
            &compiled.edges,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            compiled.next_bound_hop(gate_hop),
            target,
        )?;
        self.with_gap_edges(ReservationDownstreamClaimPlan {
            plan,
            stacked: target != single.target(),
            ..single
        })
    }

    /// 车辆自身的最小间距。
    pub(crate) fn min_gap_mm(self, state: &VehicleState) -> Option<u32> {
        self.binding
            .profiles
            .get(state.profile)
            .map(|profile| profile.min_gap_mm())
    }

    /// 车辆自身的叠放间距：最小间距加停稳余量（联合设计 §6.11）。
    pub(crate) fn stack_gap_mm(self, state: &VehicleState) -> Option<u32> {
        self.binding
            .stack_gaps_mm
            .get(state.profile.index())
            .copied()
    }

    /// 按计划的终点和间距数出并入声明的间距段。
    fn with_gap_edges(
        self,
        mut plan: ReservationDownstreamClaimPlan,
    ) -> Result<ReservationDownstreamClaimPlan, ConflictAcquireError> {
        plan.gap_edges = 0;
        self.compiled_route(plan.route)
            .ok_or(ConflictAcquireError::InvalidBundle)?
            .visit_gap_span(
                self.binding.revision.traffic(),
                plan.target(),
                plan.gap_mm(),
                |_| plan.gap_edges += 1,
            );
        Ok(plan)
    }

    /// 逐条给出计划的物理区间，包括并入声明的间距段；同一物理边可能重复。
    pub(crate) fn visit_downstream_claims(
        self,
        plan: ReservationDownstreamClaimPlan,
        mut visit: impl FnMut(crate::DownstreamInterval),
    ) -> Result<(), ConflictAcquireError> {
        let compiled = self
            .compiled_route(plan.route)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let traffic = self.binding.revision.traffic();
        crate::kernel::conflict::visit_downstream_intervals(
            &compiled.edges,
            traffic.lane_lengths_millimetres(),
            plan.plan,
            &mut visit,
        )?;
        if plan.gap_edges != 0 {
            compiled.visit_gap_span(traffic, plan.target(), plan.gap_mm(), visit);
        }
        Ok(())
    }

    /// 使用调用方已经按资源轴预留的 scratch 填充 downstream 物理资源并集。
    pub(crate) fn derive_reservation_downstream_claims_from_plan(
        self,
        plan: ReservationDownstreamClaimPlan,
        output: &mut Vec<crate::DownstreamInterval>,
    ) -> Result<(), ConflictAcquireError> {
        if output.capacity() < plan.raw_interval_capacity() {
            return Err(ConflictAcquireError::Capacity);
        }
        output.clear();
        self.visit_downstream_claims(plan, |interval| output.push(interval))?;
        crate::kernel::conflict::merge_downstream_intervals(output);
        Ok(())
    }

    /// 单车授权的 Gate crossed side 与终点：最远 passage clearance 加实际车长。
    pub(crate) fn reservation_clearance(
        self,
        range: crate::ConflictPassageRange,
        vehicle_length_mm: u32,
    ) -> Result<[crate::DownstreamRoutePoint; 2], ConflictAcquireError> {
        let compiled = self
            .compiled_route(range.route())
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let first = usize::try_from(range.first_conflict_occurrence_index())
            .map_err(|_| ConflictAcquireError::InvalidBundle)?;
        let end = range
            .first_conflict_occurrence_index()
            .checked_add(range.passage_count())
            .and_then(|end| usize::try_from(end).ok())
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let occurrences = compiled
            .conflicts
            .get(first..end)
            .filter(|occurrences| {
                !occurrences.is_empty()
                    && occurrences.iter().all(|occurrence| {
                        occurrence.admission_hop == range.admission_gate_hop()
                            && occurrence.maneuver_index == range.maneuver_occurrence_index()
                    })
            })
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let farthest = occurrences
            .iter()
            .map(|occurrence| occurrence.clearance)
            .max()
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let gate_hop = usize::try_from(range.admission_gate_hop())
            .map_err(|_| ConflictAcquireError::InvalidBundle)?;
        let gate_edge = *compiled
            .edges
            .get(gate_hop)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let gate_progress_mm = *self
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres()
            .get(gate_edge.index())
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let gate =
            crate::DownstreamRoutePoint::new(range.admission_gate_hop(), gate_progress_mm, 0)
                .ok_or(ConflictAcquireError::InvalidBundle)?;
        let farthest =
            crate::DownstreamRoutePoint::new(farthest.route_edge_index, farthest.progress_mm, 0)
                .ok_or(ConflictAcquireError::InvalidBundle)?;
        let target = crate::kernel::conflict::downstream_claim_target(
            &compiled.edges,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            farthest,
            vehicle_length_mm,
        )?;
        Ok([gate, target])
    }

    /// 策略派生的求值前沿证明时长（毫秒）。
    #[must_use]
    pub(crate) const fn frontier_proof_horizon_ms(self) -> Option<u64> {
        self.binding.policy_binding.horizon()
    }

    /// 按代际感知句柄读取已提交车辆状态；句柄失效返回 `None`。
    #[inline(always)]
    pub(crate) fn vehicle_state(self, handle: VehicleHandle) -> Option<VehicleState> {
        self.committed.vehicles.state(handle)
    }

    /// 本世界已注册路线的边序列。句柄无效时返回 `None`。
    #[must_use]
    pub(crate) fn route_edges(
        self,
        route: RouteHandle,
    ) -> Option<&'a [laneflow_static_contract::LaneEdgeOrdinal]> {
        Some(self.compiled_route(route)?.edges.as_slice())
    }

    /// 按路线句柄读取已编译路线；句柄失效返回 `None`。
    pub(crate) fn compiled_route(self, route: RouteHandle) -> Option<&'a CompiledRoute> {
        crate::kernel::tables::compiled_route_for_handle(&self.committed.routes, route)
    }
}

impl crate::kernel::phase::StepWorkspace<'_> {
    /// 返回已注册路线中的 exact conflict occurrence locator。
    ///
    /// 该只读派生不授予通行权；循环路线中的重复 passage 由 occurrence 下标区分，
    /// 其 `stable_locator` 仍只包含跨修订所需的两个稳定 ID。
    #[must_use]
    pub(crate) fn conflict_passage_occurrence_locator(
        &self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
    ) -> Option<crate::ConflictPassageOccurrenceLocator> {
        self.read_view()
            .conflict_passage_occurrence_locator(route, conflict_occurrence_index)
    }

    /// 返回该车辆当前由 Conflict arbiter 单独持有的 committed reservation。
    #[must_use]
    pub(crate) fn conflict_reservation(
        &self,
        vehicle: VehicleHandle,
    ) -> Option<crate::ConflictReservation> {
        self.read_view().conflict_reservation(vehicle)
    }

    /// 同一资格谓词同时用于已发布状态与拍后暂存，信号时刻由调用方显式选择。
    pub(crate) fn conflict_eligibility_valid_with_signals(
        &self,
        state: &VehicleState,
        eligibility: crate::ConflictEligibilityState,
        signals: crate::kernel::tick::gate_policy::SignalFrame<'_>,
    ) -> bool {
        self.read_view()
            .conflict_eligibility_valid_with_signals(state, eligibility, signals)
    }

    /// 策略派生的求值前沿证明时长（毫秒）。
    #[must_use]
    pub(crate) fn frontier_proof_horizon_ms(&self) -> Option<u64> {
        self.read_view().frontier_proof_horizon_ms()
    }

    /// 按代际感知句柄读取已提交车辆状态；句柄失效返回 `None`。
    #[inline(always)]
    pub(crate) fn vehicle_state(&self, handle: VehicleHandle) -> Option<VehicleState> {
        self.read_view().vehicle_state(handle)
    }

    /// 按路线句柄读取已编译路线；句柄失效返回 `None`。
    pub(crate) fn compiled_route(&self, route: RouteHandle) -> Option<&CompiledRoute> {
        self.read_view().compiled_route(route)
    }
}

impl crate::kernel::phase::CommittedStateMut<'_> {
    /// 全空时清空 Conflict 资格表，恢复紧凑表示。
    pub(crate) fn normalize_conflict_eligibility(&mut self) {
        #[cfg(test)]
        let _scan =
            super::eligibility_commit_research::begin(3, self.committed.conflict_eligibility.len());
        if self
            .committed
            .conflict_eligibility
            .iter()
            .all(Option::is_none)
        {
            self.committed.conflict_eligibility.clear();
        }
    }

    /// 按路线句柄读取已编译路线；句柄失效返回 `None`。
    pub(crate) fn compiled_route(&self, route: RouteHandle) -> Option<&CompiledRoute> {
        self.read_view().compiled_route(route)
    }
}

fn map_conflict_install_error(
    error: crate::kernel::conflict::ConflictInstallError,
) -> InstallError {
    match error {
        crate::kernel::conflict::ConflictInstallError::InvalidNetwork => {
            InstallError::ConflictArbiterInvalidNetwork
        }
        crate::kernel::conflict::ConflictInstallError::CapacityOverflow => {
            InstallError::ConflictArbiterCapacityOverflow
        }
        crate::kernel::conflict::ConflictInstallError::AllocationFailed => {
            InstallError::ConflictArbiterAllocationFailed
        }
    }
}

#[cfg(test)]
mod conflict_preflight_tests {
    use super::*;
    use crate::kernel::execution::WorldExecution;
    use std::num::NonZeroU32;

    fn assert_preflight(world: &TrafficWorld, expected: bool) {
        assert_eq!(
            world.state.conflict_state_valid(),
            expected,
            "serial reference"
        );
        assert_eq!(
            world
                .state
                .conflict_state_valid_with(Some(world.execution.resources())),
            expected,
            "pooled slots and authority checks",
        );
    }

    #[test]
    fn pooled_preflight_checks_slots_and_orphaned_resource_owners() {
        for workers in [4, 16] {
            let (mut world, vehicle) =
                crate::admin::format_admission::tests::world_with_conflict_reservation();
            world.execution = WorldExecution::start_private(
                crate::ExecutionConfig::new(NonZeroU32::new(workers).unwrap()),
                &world.state,
            );
            assert!(world.conflict_reservation(vehicle).is_some());
            assert_preflight(&world, true);
            let original = world.vehicle(vehicle).unwrap();
            // 空车位自身合法；孤立 reservation 必须由同一次 join 中的裁决检查拒绝。
            world
                .state
                .committed
                .vehicles
                .slot_mut(vehicle.index() as usize)
                .state = None;
            assert_preflight(&world, false);
            // owner 仍存在但车辆字段不合法，车位检查不能被裁决检查通过所掩盖。
            let mut invalid = original;
            invalid.route = RouteHandle::new(u32::MAX, 0);
            world
                .state
                .committed
                .vehicles
                .slot_mut(vehicle.index() as usize)
                .state = Some(invalid);
            assert_preflight(&world, false);
            world
                .state
                .committed
                .vehicles
                .slot_mut(vehicle.index() as usize)
                .state = Some(original);
            assert_preflight(&world, true);
            world
                .step(TickInput::new(100))
                .expect("read-only failed preflight leaves world usable");
        }
    }
}

#[cfg(test)]
mod conflict_install_error_tests {
    use super::*;

    #[test]
    fn conflict_install_errors_keep_distinct_host_remediation_semantics() {
        assert_eq!(
            map_conflict_install_error(
                crate::kernel::conflict::ConflictInstallError::InvalidNetwork
            ),
            InstallError::ConflictArbiterInvalidNetwork
        );
        assert_eq!(
            map_conflict_install_error(
                crate::kernel::conflict::ConflictInstallError::CapacityOverflow
            ),
            InstallError::ConflictArbiterCapacityOverflow
        );
        assert_eq!(
            map_conflict_install_error(
                crate::kernel::conflict::ConflictInstallError::AllocationFailed
            ),
            InstallError::ConflictArbiterAllocationFailed
        );
    }
}

/// 按给定时刻重算全部信号组指示：先填 Red，再由有效相位覆盖所属信号组的灯态。
pub(crate) fn fill_signal_aspects(
    revision: &SharedNetworkRevision,
    time_ms: u64,
    aspects: &mut [SignalAspect],
) {
    aspects.fill(SignalAspect::Red);
    let relations = revision.traffic().relations();
    let controller_count = revision
        .traffic()
        .entity_counts()
        .count(EntityKind::SignalController);
    for raw in 0..controller_count {
        let controller = SignalControllerOrdinal::from_raw(raw);
        let Some(view) = relations.signal_controller(controller) else {
            continue;
        };
        let Some(phase_index) = controller_phase_index(relations, view, time_ms) else {
            continue;
        };
        let Some(phase) = view.phases().get(phase_index).copied() else {
            continue;
        };
        let Some((groups, values)) = relations.phase_states(phase) else {
            continue;
        };
        for (group, aspect) in groups.iter().copied().zip(values.iter().copied()) {
            if let Some(slot) = aspects.get_mut(group.index()) {
                *slot = aspect;
            }
        }
    }
}

/// 控制器在 `time_ms` 所处相位在其相位序列中的位置；空程序为 `None`。
///
/// 灯色与按相位解释都经此求相位，保证同一时刻的二者一致。
pub(crate) fn controller_phase_index(
    relations: &laneflow_static_network::SharedRelationClosure,
    view: laneflow_static_network::SignalControllerView<'_>,
    time_ms: u64,
) -> Option<usize> {
    let cycle_ms = view.cycle_ms();
    if cycle_ms == 0 || view.phases().is_empty() {
        return None;
    }
    let position =
        u64::try_from((u128::from(time_ms) + u128::from(view.offset_ms())) % u128::from(cycle_ms))
            .expect("cycle position fits u64");
    let index = view
        .phases()
        .partition_point(|phase| relations.phase_end_offset_ms(*phase).unwrap_or(0) <= position);
    (index < view.phases().len()).then_some(index)
}

/// 校验信号控制器程序：周期与相位非空，相位时长不短于固定步长且为其整数倍。
pub(crate) fn validate_signal_programs(
    revision: &SharedNetworkRevision,
    fixed_delta_time_ms: u64,
) -> Result<(), InstallError> {
    let relations = revision.traffic().relations();
    let controller_count = revision
        .traffic()
        .entity_counts()
        .count(EntityKind::SignalController);
    for raw in 0..controller_count {
        let controller = SignalControllerOrdinal::from_raw(raw);
        let Some(view) = relations.signal_controller(controller) else {
            return Err(InstallError::InvalidSignalProgram);
        };
        if view.cycle_ms() == 0 || view.phases().is_empty() {
            return Err(InstallError::InvalidSignalProgram);
        }
        for phase in view.phases() {
            let Some(duration_ms) = relations.phase_duration_ms(*phase) else {
                return Err(InstallError::InvalidSignalProgram);
            };
            if duration_ms < fixed_delta_time_ms {
                return Err(InstallError::PhaseShorterThanTick);
            }
            if duration_ms % fixed_delta_time_ms != 0 {
                return Err(InstallError::PhaseNotMultipleOfTick);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod overflow_tests {
    use super::*;
    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_contract::{LaneEdgeOrdinal, VehicleProfileOrdinal};
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    fn world() -> TrafficWorld {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD)
            .expect("checked canonical network input");
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .expect("shared network revision");
        let origin = *revision.canonical_origin();
        TrafficWorld::install(crate::WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://overflow-tests",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .expect("non-empty fixture key"),
            },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .expect("install")
    }

    #[test]
    fn step_rejects_tick_and_time_overflow() {
        let mut world = world();
        world.state.committed.tick_index = u64::MAX;
        world.state.committed.time_ms = 0;
        assert_eq!(
            world.step(TickInput::new(100)).unwrap_err(),
            StepError::Overflow
        );
        assert_eq!(world.state.committed.tick_index, u64::MAX);
        assert_eq!(world.state.committed.time_ms, 0);

        world.state.committed.tick_index = 0;
        world.state.committed.time_ms = u64::MAX;
        assert_eq!(
            world.step(TickInput::new(100)).unwrap_err(),
            StepError::Overflow
        );
        assert_eq!(world.state.committed.tick_index, 0);
        assert_eq!(world.state.committed.time_ms, u64::MAX);
    }

    #[test]
    fn overlap_blocker_skips_inactive_and_unrelated_edges() {
        let mut world = world();
        let edge_for_length = |world: &TrafficWorld, length: u32| {
            let index = world
                .traffic()
                .lane_lengths_millimetres()
                .iter()
                .position(|actual| *actual == length)
                .expect("fixture LaneEdge length");
            LaneEdgeOrdinal::try_from_usize(index).expect("fixture LaneEdge ordinal")
        };
        let route = world
            .register_route(RouteRegisterInput::new(vec![
                edge_for_length(&world, 10_000),
                edge_for_length(&world, 8_000),
                edge_for_length(&world, 12_000),
            ]))
            .expect("register route");
        let profile = VehicleProfileOrdinal::from_raw(0);
        let positions = [(0, 0), (0, 6_000), (1, 2_000), (2, 0)];
        let vehicles = positions.map(|(occurrence, progress)| {
            let spawn_occurrence = if occurrence == 1 { 2 } else { occurrence };
            let spawn_progress = if occurrence == 1 { 6_000 } else { progress };
            let vehicle = world
                .spawn_vehicle(
                    VehicleSpawnInput::new(profile, route, spawn_occurrence, spawn_progress, 0)
                        .with_open_entrance(),
                )
                .expect("non-overlapping vehicle");
            if occurrence == 1 {
                let index = usize::try_from(vehicle.index()).expect("vehicle index");
                let mut vehicle_slot = world.state.committed.vehicles.slot_mut(index);
                let state = vehicle_slot.state.as_mut().expect("vehicle");
                state.route_edge_index = occurrence;
                state.progress_mm = progress;
            }
            vehicle
        });
        for vehicle in vehicles.iter().take(3).copied() {
            let index = usize::try_from(vehicle.index()).expect("vehicle index");
            world
                .state
                .committed
                .vehicles
                .slot_mut(index)
                .state
                .as_mut()
                .expect("live vehicle")
                .status = VehicleStatus::Parked;
        }
        world.state.rebuild_active_order();
        world.state.derived.spawn_overlap.mark_stale();
        assert_eq!(world.state.committed.live_order.len(), 4);
        assert_eq!(world.state.derived.active_order.len(), 1);

        let vehicle_length = world.profiles().get(profile).expect("profile").length_mm();
        reset_overlap_blocker_inspections();
        assert_eq!(
            world.state.overlap_blocker(route, 0, 1, vehicle_length),
            None
        );
        assert_eq!(overlap_blocker_inspections(), 0);
    }
}

#[cfg(test)]
mod route_gate_tests {
    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_contract::ManeuverPathOrdinal;
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    use super::*;

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    /// 沿 fixture 机动路径注册路线，使路线携带 Gate 出现记录。
    fn world_with_path_route() -> (TrafficWorld, RouteHandle) {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD)
            .expect("checked canonical network input");
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .expect("shared network revision");
        let origin = *revision.canonical_origin();
        let mut world = TrafficWorld::install(crate::WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: Arc::clone(&revision),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://route-gate-tests",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .expect("non-empty fixture key"),
            },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .expect("install");
        let edges = world
            .traffic()
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture maneuver path")
            .edges()
            .to_vec();
        let route = world
            .register_route(RouteRegisterInput::new(edges))
            .expect("route along fixture maneuver path");
        (world, route)
    }

    #[test]
    fn route_gate_matches_compiled_hop_gate_per_hop() {
        let (world, route) = world_with_path_route();
        let compiled = world.state.compiled_route(route).expect("compiled route");
        assert!(
            compiled.hop_gate.iter().any(Option::is_some),
            "fixture route must carry at least one Gate"
        );
        for (hop, expected) in compiled.hop_gate.iter().enumerate() {
            let hop = u32::try_from(hop).expect("hop index fits u32");
            let observation = world.route_gate(route, hop);
            match expected {
                Some(gate) => {
                    let observation = observation.expect("hop with Gate must locate");
                    assert_eq!(observation.route(), route);
                    assert_eq!(observation.hop(), hop);
                    assert_eq!(observation.gate(), *gate);
                    let edge = compiled.edges[hop as usize];
                    assert_eq!(observation.edge(), edge);
                    assert_eq!(
                        observation.progress_mm(),
                        world.traffic().lane_lengths_millimetres()[edge.index()],
                        "Gate 位于该 hop 的 from-edge 末端"
                    );
                }
                None => assert_eq!(observation, None, "hop without Gate must not locate"),
            }
        }
    }

    #[test]
    fn route_gate_rejects_out_of_range_hop_and_stale_route() {
        let (mut world, route) = world_with_path_route();
        let hop_count = u32::try_from(
            world
                .state
                .compiled_route(route)
                .expect("compiled route")
                .edges
                .len(),
        )
        .expect("hop count fits u32");
        assert_eq!(world.route_gate(route, hop_count), None);
        assert_eq!(world.route_gate(route, u32::MAX), None);

        let stale = RouteHandle::new(route.index(), route.generation() + 1);
        assert_eq!(world.route_gate(stale, 0), None);

        world.remove_route(route).expect("remove unused route");
        assert_eq!(world.route_gate(route, 0), None, "removed route is stale");
    }

    #[test]
    fn conflict_route_borrow_preserves_liveness_and_committed_state() {
        let (mut world, route) = world_with_path_route();
        let expected_edges = world.state.compiled_route(route).unwrap().edges.clone();
        let before = crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        {
            let mut step = world.state.step_workspace();
            let (compiled, mut conflict) = step
                .committed
                .prepare_conflict_for_route(&mut step.derived, &mut step.workspace.conflict, route)
                .expect("live route and disjoint Conflict staging");
            conflict.clear_approach_frontier();
            assert_eq!(compiled.edges, expected_edges);
        }
        let after = crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        assert_eq!(before, after, "受限暂存借用不能修改已提交正本");

        let stale = RouteHandle::new(route.index(), route.generation() + 1);
        let out_of_range = RouteHandle::new(u32::MAX, route.generation());
        for invalid in [stale, out_of_range] {
            let mut step = world.state.step_workspace();
            assert!(
                step.committed
                    .prepare_conflict_for_route(
                        &mut step.derived,
                        &mut step.workspace.conflict,
                        invalid,
                    )
                    .is_none()
            );
        }
        world.remove_route(route).unwrap();
        let mut step = world.state.step_workspace();
        assert!(
            step.committed
                .prepare_conflict_for_route(&mut step.derived, &mut step.workspace.conflict, route,)
                .is_none(),
            "已移除路线不能取得准备视图"
        );
    }

    #[test]
    fn route_gate_read_does_not_change_state_or_digest() {
        let (world, route) = world_with_path_route();
        let before =
            crate::deterministic_state_digest(&world.capture_snapshot().expect("snapshot before"))
                .expect("digest before");
        for hop in 0..8 {
            let _ = world.route_gate(route, hop);
        }
        let after =
            crate::deterministic_state_digest(&world.capture_snapshot().expect("snapshot after"))
                .expect("digest after");
        assert_eq!(before, after);
        assert_eq!(world.command_cursor(), 1);
    }
}

#[cfg(test)]
mod source_tests {
    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_contract::{ExactByteLength, NetworkRevisionId, Sha256Digest};
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    use super::*;

    use crate::PublishedLfcaReference;

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    fn revision() -> Arc<SharedNetworkRevision> {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD)
            .expect("checked canonical network input");
        build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .expect("shared network revision")
    }

    fn reference_for(origin_revision: NetworkRevisionId) -> PublishedLfcaReference {
        PublishedLfcaReference::new(
            "asset://city/roads",
            Sha256Digest::from_bytes([9; 32]),
            ExactByteLength::new(4_096),
            origin_revision,
        )
        .expect("non-empty key")
    }

    #[test]
    fn install_binds_matching_revision() {
        let revision = revision();
        let origin = *revision.canonical_origin();
        // digest / length 与修订 origin 不同（重发布语义），同修订判据只比对修订标识。
        let reference = reference_for(origin.network_revision());
        let world = TrafficWorld::install(crate::WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: revision.clone(),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: CommittedNetworkSource::Published { reference },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .expect("source matches installed revision");
        assert_eq!(world.world_generation(), WorldGeneration::INITIAL);
        assert_eq!(
            world.committed_source(),
            &CommittedNetworkSource::Published {
                reference: reference_for(origin.network_revision())
            }
        );
        assert_eq!(
            world.committed_source().network_revision(),
            revision.canonical_origin().network_revision()
        );
    }

    #[test]
    fn install_rejects_revision_mismatch() {
        let revision = revision();
        let mismatched = NetworkRevisionId::from_digest(Sha256Digest::from_bytes([1; 32]));
        let error = match TrafficWorld::install(crate::WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: revision.clone(),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: CommittedNetworkSource::Published {
                reference: reference_for(mismatched),
            },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        }) {
            Err(error) => error,
            Ok(_) => panic!("mismatched revision must fail closed"),
        };
        assert_eq!(
            error,
            InstallError::SourceRevisionMismatch {
                source_revision: mismatched,
                installed_revision: revision.canonical_origin().network_revision(),
            }
        );
    }
}
