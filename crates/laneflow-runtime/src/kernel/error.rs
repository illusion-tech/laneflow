use thiserror::Error;

use laneflow_static_contract::{ManeuverGateOrdinal, NetworkRevisionId};

use crate::{RouteHandle, VehicleHandle, VehicleReplaceBlock};

/// 安装或完整交通恢复后的执行能力初始化失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ExecutionInitError {
    /// LaneFlow 持有的线程登记容量无法预留。
    #[error("执行资源登记预留失败")]
    ResourceReservationFailed,
    /// 线程创建失败；返回前已 join 所有先前启动的线程。
    #[error("辅助线程启动失败")]
    WorkerStartFailed,
    /// 当前后端不能提供宿主指定的线程数，不会静默降级。
    #[error("执行线程数不受支持: requested={requested}, max_supported={max_supported}")]
    UnsupportedWorkerCount {
        /// 宿主请求的非零线程数。
        requested: u32,
        /// 当前后端支持的线程数上限。
        max_supported: u32,
    },
}

/// 必需执行计划准备失败；不改变活动世界。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ExecutionPlanError {
    /// 执行计划布局长度超出平台可表示范围。
    #[error("执行计划布局长度溢出")]
    SizeOverflow,
    /// 必需计划或其缓冲预留失败。
    #[error("执行计划预留失败")]
    ReservationFailed,
}

/// `TrafficWorld::committed_pose_source` 失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum CommittedPoseSourceError {
    /// 句柄不指向当前世界的有效已提交车辆：槽位不存在、车辆已移除或代际失效。
    /// 同槽位复用的新车辆有新代际，不接管旧句柄。
    #[error("句柄不指向有效已提交车辆: {handle:?}")]
    UnknownVehicle {
        /// 被拒绝的代际句柄。
        handle: VehicleHandle,
    },
}

/// `TrafficWorld::install` 失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum InstallError {
    /// 借道及受其影响的普通流必须一并通过来源、策略和配时检查。
    #[error(transparent)]
    Clearance(#[from] crate::ClearanceError),
    /// 候选世界的车型绑定认证失败。
    #[error("车型绑定认证失败 {0}")]
    ProfileBinding(#[from] crate::ProfileBindingError),
    /// 无法按路网类别解析全部车型。
    #[error("配置集绑定失败 {0}")]
    Profiles(#[from] laneflow_static_network::ProfileClassError),
    /// 交通准备完成后，必需执行计划无法建立。
    #[error("执行计划准备失败: {0}")]
    ExecutionPlan(ExecutionPlanError),
    /// 共享静态路网含门、冲突区或参与者流，必须显式固定路权策略（`install`；跨修订
    /// cutover 以 `PolicyInstall` 内嵌同样可达）。
    #[error("共享静态路网含门、冲突区或参与者流，必须显式固定路权策略")]
    PolicyRequired,
    /// 共享静态路网中不存在指定的路权策略（`install` 的策略绑定解析；跨修订 cutover 以
    /// `PolicyInstall` 内嵌同样可达）。
    #[error("共享静态路网中不存在指定路权策略 {policy:?}")]
    UnknownPolicy {
        /// 共享静态路网中不存在的路权策略集稳定身份。
        policy: laneflow_static_contract::RightOfWayPolicySetId,
    },
    /// 策略间隙参数的步长派生超出可移植毫秒值域（`install`；跨修订 cutover 以
    /// `PolicyInstall` 内嵌同样可达）。
    #[error("策略间隙参数 {gap_profile_index} 的步长派生超出可移植毫秒值域")]
    PolicyGapOverflow {
        /// 步长派生溢出的间隙 profile 下标。
        gap_profile_index: u32,
    },
    /// 世界策略派生表容量算术溢出（`install`；跨修订 cutover 以 `PolicyInstall` 内嵌
    /// 同样可达）。
    #[error("世界策略派生表容量算术溢出")]
    PolicyCapacityOverflow,
    /// 世界策略派生表分配失败（`install`；恢复路径与跨修订 cutover 的 `PolicyInstall`
    /// 内嵌同样可达）。
    #[error("世界策略派生表分配失败")]
    PolicyAllocationFailed,
    /// 冲突仲裁状态容量超出当前平台（`install`）。
    #[error("冲突仲裁状态容量超出当前平台")]
    ConflictArbiterCapacityOverflow,
    /// 冲突仲裁状态分配失败（`install`；恢复路径同样可达）。
    #[error("冲突仲裁状态分配失败")]
    ConflictArbiterAllocationFailed,
    /// 共享路网的冲突通行关系不满足仲裁器安装不变量（`install`）。
    #[error("共享路网中的冲突通行关系不满足仲裁器安装不变量")]
    ConflictArbiterInvalidNetwork,
    /// 交通安装完成后，执行配置不受当前后端支持。
    #[error("执行初始化失败: {0}")]
    ExecutionInit(ExecutionInitError),
    /// 某个信号 phase 的 `durationMs` 短于固定步长。
    #[error("信号 phase 时长短于 fixed_delta_time_ms")]
    PhaseShorterThanTick,
    /// 某个信号 phase 的 `durationMs` 不能被固定步长整除。
    #[error("信号 phase 时长必须是 fixed_delta_time_ms 的正整数倍")]
    PhaseNotMultipleOfTick,
    /// 信号 controller 的 cycle 非法。
    #[error("信号 controller cycle 必须为正且含 phase")]
    InvalidSignalProgram,
    /// 已提交来源的修订标识与共享路网修订不一致。
    #[error("已提交来源的修订标识与共享路网修订不一致")]
    SourceRevisionMismatch {
        /// 来源指名的修订标识。
        source_revision: NetworkRevisionId,
        /// 共享路网修订 origin 的修订标识。
        installed_revision: NetworkRevisionId,
    },
    /// 编辑来源的差异基线与共享路网修订 origin 的 LFCA digest / length 不一致
    /// （安装与快照恢复共用交通准备路径）。
    #[error("编辑来源的差异基线与共享路网修订 LFCA 不对应")]
    EditableDiffBaseMismatch,
}

/// `TrafficWorld::step` 失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum StepError {
    /// 越门授权无法对应唯一的信号窗口。
    #[error("越门授权窗口不成立")]
    ClearanceWindow,
    /// 本拍提交将违反清空期限。失败后原预约和占用保持有效。
    #[error("车辆 {0:?} 未能在预约期限内清空")]
    ClearanceDeadline(crate::VehicleHandle),
    /// 借道跟车、拍内限速或所需的路径出现无法核实，整拍未提交。
    #[error("车辆 {0:?} 的借道行驶约束不成立")]
    BorrowedMotion(crate::VehicleHandle),
    /// 调用方 delta 与 world 固定步长不一致。
    #[error("tick delta 与 fixed_delta_time_ms 不一致")]
    DeltaMismatch {
        /// world 配置的固定步长。
        expected_delta_time_ms: u64,
        /// 本次输入的步长。
        actual_delta_time_ms: u64,
    },
    /// `tick_index` 或 `time_ms` 的 checked 加法溢出。
    #[error("tick_index 或 time_ms 溢出")]
    Overflow,
    /// 当前观测 stream 的状态序号无法继续递增。
    #[error("观测状态序号已耗尽")]
    ObservationStateSequenceExhausted,
    /// 本拍运动产生非有限速度或位移。
    #[error("步进运动非有限")]
    NonFiniteMotion,
    /// 占用记录数超过车辆容量、合法车长/最短边或后缀下标编码给出的上限。
    #[error("占用记录数超过规划上限")]
    OccupancyCapacityExceeded,
    /// 占用索引缓冲 `try_reserve` 失败。
    #[error("占用索引分配失败")]
    OccupancyAllocFailed,
    /// P5 实际活动回报暂存或 P6 非活动/稀疏控制转移准备存储失败；世界保持不变。
    #[error("车辆运动或稀疏存储分配失败")]
    VehicleStorageAllocFailed,
    /// Active 车辆占用区间遍历失败（路线下标或边长越界）。
    #[error("占用区间遍历失败")]
    OccupancyIntervalIncomplete,
    /// parking 状态矩阵、资源反向 binding 或 reservation anchor 不闭合。
    #[error("parking runtime aggregate 不变量损坏")]
    ParkingInvariantViolation,
    /// arrival observation 缓冲预留失败。
    #[error("parking arrival observation 分配失败")]
    ParkingObservationAllocFailed,
    /// WaitingZone committed state、membership、queue 或 counter 不闭合。
    #[error("WaitingZone runtime aggregate 不变量损坏")]
    WaitingInvariantViolation,
    /// Waiting claim/decision/transition/event staging scratch 预留失败。
    #[error("WaitingZone tick scratch 分配失败")]
    WaitingScratchAllocFailed,
    /// Conflict 候选、claim、decision 或 transition staging scratch 预留失败。
    #[error("Conflict tick scratch 分配失败")]
    ConflictScratchAllocFailed,
    /// 某个 zone 的 admission sequence 无法覆盖本拍 successful entries。
    #[error("WaitingZone admission sequence 已耗尽")]
    WaitingAdmissionSequenceExhausted,
    /// completion、traversal 或 ledger 的 Conflict authority 不闭合。
    #[error("Conflict runtime aggregate 不变量损坏")]
    ConflictInvariantViolation,
    /// 已接收的横移申请无法绑定本拍的车辆、路线或显式世界配置。
    #[error("横移申请与已提交车辆、路线或驾驶配置不符")]
    InvalidHandoffRequest,
    /// 活动横移未能完整证明本拍运动和组合预约。
    #[error("未能证明横移运动或保护区间，整拍未提交")]
    HandoffUnproven,
}

/// 路线注册或移除失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum RouteError {
    /// 世界没有启用动态换道驾驶配置。
    #[error("登记横向交接窗口需要显式换道驾驶配置")]
    HandoffDisabled,
    /// 交接声明的修订、出现顺序、方向或物理窗口未通过绑定。
    #[error("路线的横向交接窗口无法绑定")]
    InvalidHandoffWindow,
    /// 边序列为空。
    #[error("路线边序列不能为空")]
    EmptySequence,
    /// 边序号越出共享静态路网。
    #[error("路线含未知 LaneEdge")]
    UnknownEdge,
    /// 相邻边在共享静态路网车道后继或机动转移中都不连通。
    #[error("路线边序列不连通")]
    Disconnected,
    /// 路线数量达到 world 容量。
    #[error("路线数量达到容量")]
    CapacityExceeded,
    /// 全部存活路线的边出现记录总数会超过 world 容量。
    #[error("路线边出现记录总数达到容量")]
    EdgeOccurrenceCapacityExceeded,
    /// 全部存活路线的冲突 passage 出现记录总数会超过 world 容量。
    #[error("路线冲突出现记录总数达到容量: current={current}, added={added}, capacity={capacity}")]
    ConflictOccurrenceCapacityExceeded {
        /// 提交候选路线前的存活冲突出现记录数。
        current: u64,
        /// 候选路线将增加的冲突出现记录数。
        added: u64,
        /// world 配置的冲突出现记录容量。
        capacity: u64,
    },
    /// 路线编译所需缓冲无法预留。
    #[error("路线编译缓冲分配失败")]
    AllocationFailed,
    /// 本次成功路线命令本应推进输入命令游标，但游标已耗尽。
    #[error("输入命令游标已耗尽")]
    CommandCursorExhausted,
    /// 句柄不是本世界有效路线。
    #[error("路线句柄无效或已失效")]
    StaleHandle,
    /// 仍有 live 车辆引用该路线。
    #[error("路线仍被车辆引用")]
    InUse {
        /// 仍引用该路线的车辆。
        vehicle: VehicleHandle,
        /// 被拒绝移除的路线。
        route: RouteHandle,
    },
    /// 剩余边序列同时匹配多条完整机动路径。
    #[error("路线机动路径匹配不唯一")]
    AmbiguousManeuver,
    /// 走到机动入口，但剩余边序列对不上任何一条完整机动路径。
    #[error("路线对不上完整机动路径")]
    ManeuverMismatch,
    /// WaitingZone entry/release 的本地存储跨度不能证明为有限 `u32` 毫米。
    #[error("WaitingZone 本地存储跨度超出有限 u32 毫米范围")]
    WaitingStorageSpanUnbounded,
}

/// 出发声明自身不合法的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum DepartureStateError {
    /// 出现记录下标不在候选路线里。
    #[error("出发出现记录越界")]
    RouteIndexOutOfRange,
    /// 进度超过该出现记录的边长。
    #[error("出发进度非法")]
    InvalidProgress,
    /// 出发位置在当前摆放位置之后。
    #[error("出发位置在当前摆放之后")]
    AfterPlacement,
    /// 出发速度超出 `0..=100_000` mm/s。
    #[error("出发速度越界")]
    SpeedOutOfRange,
}

/// 开放入口或范围内车身无法解释。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum EntranceBodyError {
    /// 绑定的出现记录不是路线起点，或方向不是顺行。
    #[error("开放入口绑定不合法")]
    InvalidBinding,
    /// 车尾超出路线起点，但没有绑定开放入口。
    #[error("车尾超出路线起点但没有绑定开放入口")]
    Unbound,
    /// 超出的车尾仍落在已建模的前驱上，路线没有包含。
    #[error("范围内车尾没有写进路线")]
    InDomainTail,
    /// 静止插入的车身会跨越尚未执行的横向交接，缺少该处的双侧位置。
    #[error("插入车身跨越路线交接窗口")]
    HandoffStraddled,
}

/// 冲突门下游空净空不足的最紧硬边界来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownstreamClearanceLimit {
    /// 受路线上下一道机动门限制（门位于该边末端）。
    NextGate {
        /// 下一道门所在的路线出现记录下标。
        hop: u32,
        /// 下一道机动门的静态序数。
        gate: ManeuverGateOrdinal,
    },
    /// 受路线前方尚未完成的登记横向交接源边末端限制。
    Handoff {
        /// 登记横移源边所在的路线出现记录下标。
        source_hop: u32,
    },
    /// 受路线终点限制。
    RouteEnd,
    /// 从门线到授权目标或前车查询末端的距离超出有限 `u32` 毫米范围。
    BeyondFiniteDistance,
}

impl core::fmt::Display for DownstreamClearanceLimit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::NextGate { hop, gate } => {
                write!(f, "下一道门（hop={hop}, gate={}）", gate.raw())
            }
            Self::Handoff { source_hop } => {
                write!(f, "登记横移源边末端（hop={source_hop}）")
            }
            Self::RouteEnd => f.write_str("路线终点"),
            Self::BeyondFiniteDistance => f.write_str("有限距离上限"),
        }
    }
}

/// 绑定路线时，某个未通过冲突门的空下游净空不足以让整车清空其冲突通行段。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
#[error(
    "冲突门（hop={gate_hop}, gate={}）下游空净空不足：受限于{limit}，长度差 {deficit_mm} mm",
    gate.raw()
)]
pub struct ConflictDownstreamClearanceError {
    /// 未通过的冲突门所在的路线出现记录下标（门位于该边末端）。
    pub gate_hop: u32,
    /// 未通过的冲突门的静态序数。
    pub gate: ManeuverGateOrdinal,
    /// 最紧硬边界。物理边界与有限距离上限相同时报告物理边界。
    pub limit: DownstreamClearanceLimit,
    /// 超出最紧边界的毫米数（严格大于 0）。有限距离同时约束授权目标和
    /// 前车查询末端，后者为目标加最小跟车间距再减 1 mm。
    pub deficit_mm: u64,
}

/// `spawn_vehicle` 失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum SpawnError {
    /// 车辆 profile 序号越界。
    #[error("未知车辆 profile")]
    UnknownProfile,
    /// 路线句柄无效。
    #[error("未知或失效路线句柄")]
    UnknownRoute,
    /// 路线序列下标越界。
    #[error("路线序列下标越界")]
    RouteIndexOutOfRange,
    /// 进度超过边长。
    #[error("spawn 进度非法")]
    InvalidProgress,
    /// 初速超过当前边基础限速。
    #[error("spawn 初速超过当前边基础限速")]
    SpeedExceedsLimit,
    /// 车辆数量达到 world 容量。
    #[error("车辆数量达到容量")]
    CapacityExceeded,
    /// `(class, Route)` 后缀准入 deny。
    #[error("路线后缀准入拒绝")]
    AccessDenied,
    /// 编制车体不满足绑定路线的道路尺寸约束。
    #[error(transparent)]
    VehicleDesign(#[from] crate::VehicleDesignError),
    /// 与已提交车辆车身重叠。
    #[error("spawn 与已提交车辆重叠")]
    Overlap,
    /// 车型长度超过某个尚未清除 Waiting occurrence 的本地存储跨度。
    #[error("车辆长度超过 WaitingZone 本地存储跨度")]
    WaitingVehicleTooLong,
    /// 调用方试图在无法重建既有 Gate/Waiting authority 的 maneuver interior 生成车辆。
    #[error("不能在 stateful maneuver interior 创建无 Waiting authority 的车辆")]
    WaitingStatefulManeuverInterior,
    /// 调用方试图在已越过 Conflict Gate、但车尾尚未清空 coverage 的位置
    /// 创建没有既有 Conflict authority 的车辆。
    #[error("不能在冲突通行段内部创建无 Conflict authority 的车辆")]
    ConflictAuthorityRequired,
    /// 剩余路线上某道未通过冲突门的空下游净空不足以让整车清空其最远冲突通行段。
    /// 已提交世界不变，同一输入再试仍会失败，须更换路线或更短车型。
    #[error("{0}")]
    ConflictDownstreamClearance(ConflictDownstreamClearanceError),
    /// 当前必须停车的约束按紧急制动仍满足不了。已提交世界不变，调用方可稍后重试。
    #[error("新生成满足不了当前停车约束")]
    StopConstraintUnsatisfiable,
    /// 按紧急制动降不到前方更低限速。已提交世界不变。同一初速和路线再试仍会失败，调用方须降低初速或更换输入。
    #[error("新生成降不到前方限速")]
    DownstreamSpeedUnsatisfiable,
    /// 新车使已有后车无法安全制动，或使后车无法按借道跟车要求保留 1 mm 净距。
    /// 已提交世界不变，调用方可稍后重试。
    #[error("新生成使后车不满足安全跟车条件")]
    UnsafeFollower {
        /// 不满足安全跟车条件的已有后车。
        follower: VehicleHandle,
    },
    /// 新车相对前车无法安全制动，或新车无法按借道跟车要求保留 1 mm 净距。
    /// 已提交世界不变，调用方可稍后重试。
    #[error("新生成相对前车不满足安全跟车条件")]
    UnsafeLeader {
        /// 不满足跟车条件时对应的已有前车。
        leader: VehicleHandle,
    },
    /// 车尾还在某条分支的让开位置之前，路线却没有写明从哪里驶入这条分支。
    /// 已提交世界不变。同一输入再试仍会失败，调用方须向前补足路线。
    #[error("路线缺少驶入当前分支所经的边")]
    BranchOriginMissing,
    /// 准入查询重建占用索引时分配失败。已提交世界不变。
    #[error("占用索引分配失败")]
    OccupancyAllocFailed,
    /// 新车稀疏控制记录的容量准备失败；已提交世界保持不变。
    #[error("车辆稀疏存储分配失败")]
    VehicleStorageAllocFailed,
    /// 出发声明自身不合法。已提交世界不变。须修正声明。
    #[error("出发声明不合法")]
    InvalidDepartureState(DepartureStateError),
    /// 初速超过这份出发声明的速度上界。已提交世界不变。须降低初速或更换输入。
    #[error("初速超过出发状态的速度上界")]
    InitialSpeedExceedsDepartureBound,
    /// 开放入口不合法，或范围内车尾没有写进路线。已提交世界不变。须修正输入。
    #[error("开放入口或范围内车身无法解释")]
    EntranceBody(EntranceBodyError),
    /// 本次成功生成本应推进观测状态序号，但序号已耗尽。
    #[error("观测状态序号已耗尽")]
    ObservationStateSequenceExhausted,
    /// 本次成功生成本应推进输入命令游标，但游标已耗尽。
    #[error("输入命令游标已耗尽")]
    CommandCursorExhausted,
}

/// `replace_completed_vehicle` 失败。预检失败时已提交世界不变。
#[derive(Clone, Copy, Debug, PartialEq, Error)]
pub enum ReplaceError {
    /// 句柄无效或已失效。
    #[error("未知或失效车辆句柄")]
    StaleHandle,
    /// 旧车不是 Completed。
    #[error("只能替换 Completed 车辆")]
    NotCompleted,
    /// 旧车仍占用停车位。
    #[error("Completed 车辆仍占用停车位")]
    ParkingOccupied,
    /// Completed 车辆仍携带 maneuver traversal 或 Waiting membership。
    #[error("Completed 车辆携带悬空 Waiting authority")]
    WaitingInvariantViolation,
    /// Completed 车辆仍携带冲突 reservation/downstream authority。
    #[error("Completed 车辆携带悬空 Conflict authority")]
    ConflictInvariantViolation,
    /// 车辆 profile 序号越界。
    #[error("未知车辆 profile")]
    UnknownProfile,
    /// 路线句柄无效。
    #[error("未知或失效路线句柄")]
    UnknownRoute,
    /// 路线序列下标越界。
    #[error("路线序列下标越界")]
    RouteIndexOutOfRange,
    /// 进度超过边长。
    #[error("replace 进度非法")]
    InvalidProgress,
    /// 初速超过当前边基础限速。
    #[error("replace 初速超过当前边基础限速")]
    SpeedExceedsLimit,
    /// 车辆数量达到 world 容量。
    #[error("车辆数量达到容量")]
    CapacityExceeded,
    /// `(class, Route)` 后缀准入 deny。
    #[error("路线后缀准入拒绝")]
    AccessDenied,
    /// 编制车体不满足绑定路线的道路尺寸约束。
    #[error(transparent)]
    VehicleDesign(#[from] crate::VehicleDesignError),
    /// 入口占用/重叠；可原样重放同一 `VehicleSpawnInput`。
    #[error("入口占用阻塞")]
    Blocked(VehicleReplaceBlock),
    /// 车型长度超过某个尚未清除 Waiting occurrence 的本地存储跨度。
    #[error("车辆长度超过 WaitingZone 本地存储跨度")]
    WaitingVehicleTooLong,
    /// 新 Active 候选落在无法重建既有 Gate/Waiting authority 的 maneuver interior。
    #[error("不能在 stateful maneuver interior 创建无 Waiting authority 的车辆")]
    WaitingStatefulManeuverInterior,
    /// 新 Active 候选已越过 Conflict Gate、但车尾尚未清空 coverage，且没有
    /// 可继承的 Conflict authority。
    #[error("不能在冲突通行段内部创建无 Conflict authority 的车辆")]
    ConflictAuthorityRequired,
    /// 剩余路线上某道未通过冲突门的空下游净空不足以让整车清空其最远冲突通行段。
    /// 已提交世界不变，同一输入再试仍会失败，须更换路线或更短车型。
    #[error("{0}")]
    ConflictDownstreamClearance(ConflictDownstreamClearanceError),
    /// 当前必须停车的约束按紧急制动仍满足不了。已提交世界不变，调用方可稍后重试。
    #[error("新生成满足不了当前停车约束")]
    StopConstraintUnsatisfiable,
    /// 按紧急制动降不到前方更低限速。已提交世界不变。同一初速和路线再试仍会失败，调用方须降低初速或更换输入。
    #[error("新生成降不到前方限速")]
    DownstreamSpeedUnsatisfiable,
    /// 新车使已有后车无法安全制动，或使后车无法按借道跟车要求保留 1 mm 净距。
    /// 已提交世界不变，调用方可稍后重试。
    #[error("新生成使后车不满足安全跟车条件")]
    UnsafeFollower {
        /// 不满足安全跟车条件的已有后车。
        follower: VehicleHandle,
    },
    /// 新车相对前车无法安全制动，或新车无法按借道跟车要求保留 1 mm 净距。
    /// 已提交世界不变，调用方可稍后重试。
    #[error("新生成相对前车不满足安全跟车条件")]
    UnsafeLeader {
        /// 不满足跟车条件时对应的已有前车。
        leader: VehicleHandle,
    },
    /// 车尾还在某条分支的让开位置之前，路线却没有写明从哪里驶入这条分支。
    /// 已提交世界不变。同一输入再试仍会失败，调用方须向前补足路线。
    #[error("路线缺少驶入当前分支所经的边")]
    BranchOriginMissing,
    /// 准入查询重建占用索引时分配失败。已提交世界不变。
    #[error("占用索引分配失败")]
    OccupancyAllocFailed,
    /// 替换车辆的稀疏控制容量准备失败；已提交世界保持不变。
    #[error("车辆稀疏存储分配失败")]
    VehicleStorageAllocFailed,
    /// 出发声明自身不合法。已提交世界不变。须修正声明。
    #[error("出发声明不合法")]
    InvalidDepartureState(DepartureStateError),
    /// 初速超过这份出发声明的速度上界。已提交世界不变。须降低初速或更换输入。
    #[error("初速超过出发状态的速度上界")]
    InitialSpeedExceedsDepartureBound,
    /// 开放入口不合法，或范围内车尾没有写进路线。已提交世界不变。须修正输入。
    #[error("开放入口或范围内车身无法解释")]
    EntranceBody(EntranceBodyError),
    /// 本次成功替换本应推进观测状态序号，但序号已耗尽。
    #[error("观测状态序号已耗尽")]
    ObservationStateSequenceExhausted,
    /// 本次成功替换本应推进输入命令游标，但游标已耗尽。
    #[error("输入命令游标已耗尽")]
    CommandCursorExhausted,
}

/// 停车生命周期命令失败。所有变体都保证已提交世界零副作用。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ParkingError {
    /// 车辆句柄不属于当前世界或已失效；全部带车辆句柄的停车入口共用。
    #[error("未知或失效车辆句柄")]
    StaleVehicle,
    /// 泊位目标在当前修订中不存在（目标解析阶段）。
    #[error("未知停车位")]
    UnknownSpace,
    /// 停车设施目标在当前修订中不存在（目标解析阶段）。
    #[error("未知停车设施")]
    UnknownFacility,
    /// 车辆 profile 序号越出共享静态路网（`spawn_parked_vehicle`）。
    #[error("未知车辆 profile")]
    UnknownProfile,
    /// 路线句柄无效或不属于当前世界（reserve/leave/rebind/spawn_parked 的路线解析）。
    #[error("未知或失效路线句柄")]
    UnknownRoute,
    /// 停车 target 种类与命令种类不匹配；当前无构造点，防御性保留。
    #[error("停车 target kind 与命令不匹配")]
    TargetKindMismatch,
    /// 车辆生命周期状态不允许该命令（reserve/cancel/leave/rebind 的状态前置校验）。
    #[error("车辆生命周期状态不允许该停车命令")]
    InvalidVehicleStatus,
    /// 车辆已绑定其它停车 payload（`reserve_parking`）。
    #[error("车辆已绑定其他停车 payload")]
    VehicleAlreadyBound,
    /// 显式泊位已被其它车辆绑定（reserve/spawn_parked 的目标可用性检查）。
    #[error("停车目标已被其他车辆绑定")]
    TargetBoundByOther,
    /// 虚拟池容量已耗尽（reserve/spawn_parked 的目标可用性检查）。
    #[error("虚拟停车容量已耗尽")]
    VirtualCapacityExhausted,
    /// 虚拟池入口 selector 不属于目标设施（reserve/rebind 的入口锚解析）。
    #[error("虚拟入口 selector 不属于目标设施")]
    EntrySelectorNotOwned,
    /// 虚拟池出口 selector 不属于目标设施（`leave_parking` 的出口锚解析）。
    #[error("虚拟出口 selector 不属于目标设施")]
    ExitSelectorNotOwned,
    /// 路线出现记录下标越界（reserve/leave/rebind/spawn_parked 的出现记录解析）。
    #[error("路线 occurrence 越界")]
    RouteOccurrenceOutOfRange,
    /// 停车锚点进度越界（`spawn_parked_vehicle`）。
    #[error("停车 retained cursor 进度越界")]
    InvalidProgress,
    /// 停车锚与路线 occurrence 的 LaneEdge 不一致（reserve/leave/rebind 的锚点-occurrence 校验）。
    #[error("路线 occurrence 与停车 anchor 的 LaneEdge 不匹配")]
    RouteOccurrenceAnchorMismatch,
    /// 停车入口已被越过——位于车辆当前出现记录/进度之前，或同进度但 carry 非零、
    /// 不可前向到达（reserve/rebind 的入口可达性校验）。
    #[error("停车入口不再前向可达")]
    EntryNotForwardReachable,
    /// 路线后缀准入策略拒绝（reserve/leave/rebind/spawn_parked）。
    #[error("路线后缀准入拒绝")]
    AccessDenied,
    /// 编制车体不满足绑定路线的道路尺寸约束。
    #[error(transparent)]
    VehicleDesign(#[from] crate::VehicleDesignError),
    /// 车型长度超过 WaitingZone 本地存储跨度（leave/rebind 的等待区校验）。
    #[error("车辆长度超过 WaitingZone 本地存储跨度")]
    WaitingVehicleTooLong,
    /// 需在 stateful maneuver interior 建立无既有 Waiting authority 的状态；当前无构造点
    /// （内部映射为 `WaitingTraversalConflict`），防御性保留。
    #[error("不能在 stateful maneuver interior 创建无 Waiting authority 的车辆")]
    WaitingStatefulManeuverInterior,
    /// 停车 entry 与既有 Waiting/maneuver traversal 状态冲突：含区间重叠、stateful
    /// maneuver interior、裁决不匹配及到站车辆仍有遍历/等待成员等映射路径
    /// （reserve/park/leave/rebind）。
    #[error("停车 entry 与 Waiting traversal 区间冲突")]
    WaitingTraversalConflict,
    /// 车辆没有 exact Reserved binding（cancel/park/rebind）。
    #[error("车辆没有 exact Reserved binding")]
    NotReserved,
    /// 车辆尚未精确到达停车入口（`park_vehicle`）。
    #[error("车辆尚未精确到达停车入口")]
    NotArrived,
    /// 车辆没有 exact Occupied binding（`leave_parking`）。
    #[error("车辆没有 exact Occupied binding")]
    NotOccupied,
    /// 存在在途 Conflict authority，不能完成该生命周期转换（park/rebind）。
    #[error("active Conflict authority 期间不能完成该停车生命周期转换")]
    ConflictTraversalActive,
    /// rebind 的当前出现记录与车辆已提交物理 LaneEdge 不一致（`rebind_parking_route`）。
    #[error("rebind current occurrence 与车辆物理 LaneEdge 不匹配")]
    RebindCurrentOccurrenceMismatch,
    /// 重绑后，当前出现不能再按原路线的无门接缝规则接受已有车速。
    #[error("停车重绑后出现 {occurrence} 的车道边 {edge:?} 不允许当前车速")]
    RebindSpeedExceedsLimit {
        /// 候选路线的当前出现。
        occurrence: u32,
        /// 候选出现的稳定车道边标识。
        edge: laneflow_static_contract::LaneEdgeId,
    },
    /// rebind 会改变车辆完整车身占用 footprint，或改变它与旁支车辆的先后关系
    /// （`rebind_parking_route`）。
    #[error("rebind 会改变车辆完整车身占用 footprint")]
    RebindBodyFootprintMismatch,
    /// 此停车操作需要的路线或物理空间仍受横移预约保护。
    #[error("停车操作与横移预约或交接窗口冲突")]
    HandoffConflict,
    /// leave 出口 anchor 与已提交车辆物理重叠（`leave_parking`）。
    #[error("leave 插入与已提交车辆发生物理重叠")]
    LeavePhysicalOverlap {
        /// 阻塞 leave 插入的已提交车辆。
        blocker: VehicleHandle,
    },
    /// leave 会让移动 direct follower 无法安全制动（`leave_parking`）。
    #[error("leave 会让移动 direct follower 无法安全制动")]
    LeaveUnsafeFollower {
        /// 无法安全制动的移动 direct follower。
        follower: VehicleHandle,
    },
    /// 车尾还在某条分支的让开位置之前，路线却没有写明从哪里驶入这条分支（`leave_parking`）。
    /// 同一路线再试仍会失败，调用方须向前补足路线。
    #[error("路线缺少驶入当前分支所经的边")]
    BranchOriginMissing,
    /// 需要既有 Conflict authority 才能建立该状态（leave/rebind 的裁决校验）。
    #[error("不能在冲突通行段内部恢复无 Conflict authority 的 Active 车辆")]
    ConflictAuthorityRequired,
    /// 剩余路线上某道未通过冲突门的空下游净空不足以让整车清空其最远冲突通行段
    /// （leave/rebind 的空下游净空校验）。
    #[error("{0}")]
    ConflictDownstreamClearance(ConflictDownstreamClearanceError),
    /// 车辆数量达到 world 容量（`spawn_parked_vehicle`）。
    #[error("车辆数量达到容量")]
    VehicleCapacityExceeded,
    /// 停车稀疏状态或派生缓冲分配失败（reserve/leave/rebind/spawn_parked）。
    #[error("停车稀疏状态分配失败")]
    AllocationFailed,
    /// 路线引用计数耗尽（提交路径的路线引用递增）。
    #[error("路线引用计数已耗尽")]
    RouteReferenceCapacityExceeded,
    /// 停车运行时 aggregate 不变量损坏；属内部防御，正常输入不应触达。
    #[error("停车运行时 aggregate 不变量损坏")]
    InvariantViolation,
    /// 提交路径需要推进观测状态序号但序号已耗尽（park/leave/despawn 的 Active 转换
    /// 提交）。
    #[error("观测状态序号已耗尽")]
    ObservationStateSequenceExhausted,
    /// 提交路径需要推进输入命令游标但游标已耗尽（全部停车入口）。
    #[error("输入命令游标已耗尽")]
    CommandCursorExhausted,
}
