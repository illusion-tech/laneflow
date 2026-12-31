use laneflow_static_contract::{
    LaneEdgeOrdinal, ParkingFacilityOrdinal, ParkingSpaceOrdinal, VehicleProfileOrdinal,
};

use crate::admin::migration_journal::{
    ParkingBindingDelta, VehicleDelta, WaitingMembershipReleaseDelta,
};
use crate::kernel::conflict::{ConflictAcquireError, RebindConflictError};
use crate::kernel::occupancy::{LeaderQueryHorizon, OccupancyIndex};
use crate::kernel::placement::FreshAdmissionFailure;
use crate::kernel::tables::{
    ConflictCapabilityError, VehicleSlot, occupancy_footprints_equal, occupancy_front_gap,
};
use crate::{ParkingError, RouteHandle, TrafficWorld, VehicleHandle, VehicleState, VehicleStatus};
#[cfg(test)]
use crate::{WorldId, WorldInstallInput};

/// 停车资源的精确目标。显式泊位与设施虚拟池是两个互不借用容量的 pool。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ParkingTarget {
    /// 一个具名、排他的显式泊位。
    ExplicitSpace(ParkingSpaceOrdinal),
    /// 一个设施拥有的稀疏虚拟容量池。
    VirtualPool(ParkingFacilityOrdinal),
}

/// 安装修订内、设施 owner-local 的虚拟入口 selector。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VirtualEntryAnchorSelector(u32);

impl VirtualEntryAnchorSelector {
    /// 从原始 u32 值构造虚拟入口 selector。
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// 返回 selector 的原始 u32 值。
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// 返回 selector 在设施虚拟入口数组中的下标。
    pub(crate) fn index(self) -> usize {
        usize::try_from(self.0).expect("virtual entry selector fits usize")
    }
}

/// 安装修订内、设施 owner-local 的虚拟出口 selector。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VirtualExitAnchorSelector(u32);

impl VirtualExitAnchorSelector {
    /// 从原始 u32 值构造虚拟出口 selector。
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// 返回 selector 的原始 u32 值。
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// 返回 selector 在设施虚拟出口数组中的下标。
    pub(crate) fn index(self) -> usize {
        usize::try_from(self.0).expect("virtual exit selector fits usize")
    }
}

/// 已提交 reservation 的完整 payload。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingReservation {
    target: ParkingTarget,
    route: RouteHandle,
    entry_route_occurrence: u32,
    virtual_entry_selector: Option<VirtualEntryAnchorSelector>,
}

impl ParkingReservation {
    /// 构造一条已提交 reservation 的完整 payload。
    pub(crate) const fn new(
        target: ParkingTarget,
        route: RouteHandle,
        entry_route_occurrence: u32,
        virtual_entry_selector: Option<VirtualEntryAnchorSelector>,
    ) -> Self {
        Self {
            target,
            route,
            entry_route_occurrence,
            virtual_entry_selector,
        }
    }

    /// 返回 reservation 指向的精确停车目标。
    #[must_use]
    pub const fn target(self) -> ParkingTarget {
        self.target
    }

    /// 返回 reservation 绑定的路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }

    /// 返回入口锚点的路线出现记录下标。
    #[must_use]
    pub const fn entry_route_occurrence(self) -> u32 {
        self.entry_route_occurrence
    }

    /// 返回虚拟池入口 selector；显式泊位为 `None`。
    #[must_use]
    pub const fn virtual_entry_selector(self) -> Option<VirtualEntryAnchorSelector> {
        self.virtual_entry_selector
    }
}

/// 车辆的只读停车 binding。唯一可修改正本由 `TrafficWorld` 内部 aggregate 持有。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParkingBinding {
    /// Active 车辆已消耗目标资源并驶向精确入口。
    Reserved(ParkingReservation),
    /// Parked 车辆占用精确目标。
    Occupied(ParkingTarget),
}

impl ParkingBinding {
    /// 返回 binding 持有的精确停车目标。
    #[must_use]
    pub const fn target(self) -> ParkingTarget {
        match self {
            Self::Reserved(reservation) => reservation.target(),
            Self::Occupied(target) => target,
        }
    }
}

/// reserve 的 caller-owned typed payload。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReserveParkingTarget {
    /// 预留一个显式泊位。
    ExplicitSpace {
        /// 目标泊位序号。
        space: ParkingSpaceOrdinal,
        /// 停车入口所在的路线出现记录下标。
        entry_route_occurrence: u32,
    },
    /// 从设施虚拟池预留稀疏容量。
    VirtualPool {
        /// 拥有虚拟池的停车设施序号。
        facility: ParkingFacilityOrdinal,
        /// 设施内的虚拟入口 selector。
        entry_anchor: VirtualEntryAnchorSelector,
        /// 停车入口所在的路线出现记录下标。
        entry_route_occurrence: u32,
    },
}

impl ReserveParkingTarget {
    /// 返回请求预留的精确停车目标。
    #[must_use]
    pub const fn target(self) -> ParkingTarget {
        match self {
            Self::ExplicitSpace { space, .. } => ParkingTarget::ExplicitSpace(space),
            Self::VirtualPool { facility, .. } => ParkingTarget::VirtualPool(facility),
        }
    }

    /// 返回入口锚点的路线出现记录下标。
    #[must_use]
    pub const fn entry_route_occurrence(self) -> u32 {
        match self {
            Self::ExplicitSpace {
                entry_route_occurrence,
                ..
            }
            | Self::VirtualPool {
                entry_route_occurrence,
                ..
            } => entry_route_occurrence,
        }
    }

    /// 返回虚拟池入口 selector；显式泊位为 `None`。
    #[must_use]
    pub const fn virtual_entry_selector(self) -> Option<VirtualEntryAnchorSelector> {
        match self {
            Self::ExplicitSpace { .. } => None,
            Self::VirtualPool { entry_anchor, .. } => Some(entry_anchor),
        }
    }
}

/// leave 的 caller-owned typed payload。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaveParkingTarget {
    /// 离开一个显式泊位。
    ExplicitSpace {
        /// 目标泊位序号。
        space: ParkingSpaceOrdinal,
        /// 离场后行驶的路线句柄。
        route: RouteHandle,
        /// 停车出口所在的路线出现记录下标。
        exit_route_occurrence: u32,
    },
    /// 离开一个设施虚拟池。
    VirtualPool {
        /// 拥有虚拟池的停车设施序号。
        facility: ParkingFacilityOrdinal,
        /// 离场后行驶的路线句柄。
        route: RouteHandle,
        /// 设施内的虚拟出口 selector。
        exit_anchor: VirtualExitAnchorSelector,
        /// 停车出口所在的路线出现记录下标。
        exit_route_occurrence: u32,
    },
}

impl LeaveParkingTarget {
    /// 返回请求离开的精确停车目标。
    #[must_use]
    pub const fn target(self) -> ParkingTarget {
        match self {
            Self::ExplicitSpace { space, .. } => ParkingTarget::ExplicitSpace(space),
            Self::VirtualPool { facility, .. } => ParkingTarget::VirtualPool(facility),
        }
    }

    /// 返回离场后行驶的路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        match self {
            Self::ExplicitSpace { route, .. } | Self::VirtualPool { route, .. } => route,
        }
    }

    /// 返回出口锚点的路线出现记录下标。
    #[must_use]
    pub const fn exit_route_occurrence(self) -> u32 {
        match self {
            Self::ExplicitSpace {
                exit_route_occurrence,
                ..
            }
            | Self::VirtualPool {
                exit_route_occurrence,
                ..
            } => exit_route_occurrence,
        }
    }

    /// 返回虚拟池出口 selector；显式泊位为 `None`。
    #[must_use]
    pub const fn virtual_exit_selector(self) -> Option<VirtualExitAnchorSelector> {
        match self {
            Self::ExplicitSpace { .. } => None,
            Self::VirtualPool { exit_anchor, .. } => Some(exit_anchor),
        }
    }
}

/// rebind 的 caller-owned typed payload。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebindParkingTarget {
    /// 在显式泊位不变的前提下 rebind 到新路线。
    ExplicitSpace {
        /// 保持不变的泊位序号。
        space: ParkingSpaceOrdinal,
        /// rebind 后的新路线句柄。
        new_route: RouteHandle,
        /// 车辆当前出现记录在新路线上的下标。
        new_current_route_occurrence: u32,
        /// 停车入口在新路线上的出现记录下标。
        new_entry_route_occurrence: u32,
    },
    /// 在虚拟池不变的前提下 rebind 到新路线。
    VirtualPool {
        /// 拥有虚拟池的停车设施序号。
        facility: ParkingFacilityOrdinal,
        /// rebind 后的新路线句柄。
        new_route: RouteHandle,
        /// 车辆当前出现记录在新路线上的下标。
        new_current_route_occurrence: u32,
        /// 新入口的虚拟入口 selector。
        new_entry_anchor: VirtualEntryAnchorSelector,
        /// 停车入口在新路线上的出现记录下标。
        new_entry_route_occurrence: u32,
    },
}

impl RebindParkingTarget {
    /// 返回 rebind 保持不变的精确停车目标。
    #[must_use]
    pub const fn target(self) -> ParkingTarget {
        match self {
            Self::ExplicitSpace { space, .. } => ParkingTarget::ExplicitSpace(space),
            Self::VirtualPool { facility, .. } => ParkingTarget::VirtualPool(facility),
        }
    }

    /// 返回 rebind 后的新路线句柄。
    #[must_use]
    pub const fn new_route(self) -> RouteHandle {
        match self {
            Self::ExplicitSpace { new_route, .. } | Self::VirtualPool { new_route, .. } => {
                new_route
            }
        }
    }

    /// 返回新路线上的当前出现记录下标。
    #[must_use]
    pub const fn new_current_route_occurrence(self) -> u32 {
        match self {
            Self::ExplicitSpace {
                new_current_route_occurrence,
                ..
            }
            | Self::VirtualPool {
                new_current_route_occurrence,
                ..
            } => new_current_route_occurrence,
        }
    }

    /// 返回新路线上的入口出现记录下标。
    #[must_use]
    pub const fn new_entry_route_occurrence(self) -> u32 {
        match self {
            Self::ExplicitSpace {
                new_entry_route_occurrence,
                ..
            }
            | Self::VirtualPool {
                new_entry_route_occurrence,
                ..
            } => new_entry_route_occurrence,
        }
    }

    /// 返回新入口的虚拟池 selector；显式泊位为 `None`。
    #[must_use]
    pub const fn virtual_entry_selector(self) -> Option<VirtualEntryAnchorSelector> {
        match self {
            Self::ExplicitSpace { .. } => None,
            Self::VirtualPool {
                new_entry_anchor, ..
            } => Some(new_entry_anchor),
        }
    }
}

/// 直接构造 `Parked + Occupied` 的输入。它保留 route cursor，但不建立 lane occupancy。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkedVehicleSpawnInput {
    profile: VehicleProfileOrdinal,
    route: RouteHandle,
    route_occurrence: u32,
    progress_mm: u32,
}

impl ParkedVehicleSpawnInput {
    /// 构造 `Parked + Occupied` 直接生成的输入。
    #[must_use]
    pub const fn new(
        profile: VehicleProfileOrdinal,
        route: RouteHandle,
        route_occurrence: u32,
        progress_mm: u32,
    ) -> Self {
        Self {
            profile,
            route,
            route_occurrence,
            progress_mm,
        }
    }

    /// 返回车辆 Profile。
    #[must_use]
    pub const fn profile(self) -> VehicleProfileOrdinal {
        self.profile
    }

    /// 返回保留的路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }

    /// 返回路线出现记录下标。
    #[must_use]
    pub const fn route_occurrence(self) -> u32 {
        self.route_occurrence
    }

    /// 返回边内进度（整数毫米）。
    #[must_use]
    pub const fn progress_mm(self) -> u32 {
        self.progress_mm
    }
}

/// 支持窄幂等的命令结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParkingCommandOutcome<T> {
    /// 命令实际提交，携带本次变更记录。
    Committed(T),
    /// 窄幂等命中：绑定与资源未变化，仅回显记录；命令游标仍照常推进（外部
    /// 经快照与切换基线可观测）。
    NoChange(T),
}

impl<T> ParkingCommandOutcome<T> {
    /// 是否为无实际变化的窄幂等结果。
    #[must_use]
    pub const fn is_no_change(&self) -> bool {
        matches!(self, Self::NoChange(_))
    }

    /// 取出结果携带的记录 payload。
    #[must_use]
    pub fn into_record(self) -> T {
        match self {
            Self::Committed(record) | Self::NoChange(record) => record,
        }
    }
}

/// `reserve_parking` 提交的变更记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingReserveRecord {
    /// 预留停车资源的车辆。
    pub vehicle: VehicleHandle,
    /// 预留的精确停车目标。
    pub target: ParkingTarget,
    /// 车辆当前绑定的路线句柄。
    pub route: RouteHandle,
    /// 停车入口所在的路线出现记录下标。
    pub entry_route_occurrence: u32,
    /// 虚拟池入口 selector；显式泊位为 `None`。
    pub virtual_entry_selector: Option<VirtualEntryAnchorSelector>,
    /// 预留时车辆是否已精确到达停车入口。
    pub arrived: bool,
}

/// `cancel_parking` 提交的变更记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingCancelRecord {
    /// 取消预留的车辆。
    pub vehicle: VehicleHandle,
    /// 被取消的精确停车目标。
    pub target: ParkingTarget,
}

/// `park_vehicle` 提交的变更记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingParkRecord {
    /// 完成入位（转为 Parked）的车辆。
    pub vehicle: VehicleHandle,
    /// 占用的精确停车目标。
    pub target: ParkingTarget,
}

/// `leave_parking` 提交的变更记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingLeaveRecord {
    /// 离开车位的车辆。
    pub vehicle: VehicleHandle,
    /// 被释放的精确停车目标。
    pub target: ParkingTarget,
    /// 离场后行驶的路线句柄。
    pub route: RouteHandle,
    /// 停车出口所在的路线出现记录下标。
    pub exit_route_occurrence: u32,
    /// 虚拟池出口 selector；显式泊位为 `None`。
    pub virtual_exit_selector: Option<VirtualExitAnchorSelector>,
}

/// `rebind_parking_route` 提交的变更记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingRebindRecord {
    /// 被 rebind 的车辆。
    pub vehicle: VehicleHandle,
    /// 保持不变的精确停车目标。
    pub target: ParkingTarget,
    /// rebind 前的路线句柄。
    pub old_route: RouteHandle,
    /// rebind 后的路线句柄。
    pub new_route: RouteHandle,
    /// 车辆当前出现记录在旧路线上的下标。
    pub old_current_route_occurrence: u32,
    /// 车辆当前出现记录在新路线上的下标。
    pub new_current_route_occurrence: u32,
    /// 停车入口在新路线上的出现记录下标。
    pub new_entry_route_occurrence: u32,
    /// 新入口的虚拟池 selector；显式泊位为 `None`。
    pub virtual_entry_selector: Option<VirtualEntryAnchorSelector>,
    /// rebind 后车辆是否已精确到达停车入口。
    pub arrived: bool,
}

/// `spawn_parked_vehicle` 提交的变更记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkedVehicleSpawnRecord {
    /// 直接生成的 Parked 车辆。
    pub vehicle: VehicleHandle,
    /// 该车占用的精确停车目标。
    pub target: ParkingTarget,
}

/// `despawn_vehicle` 提交的变更记录；附带释放的停车、Waiting 与 Conflict 持有。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VehicleDespawnRecord {
    /// 被移除的车辆。
    pub vehicle: VehicleHandle,
    /// 移除时的生命周期状态。
    pub status: VehicleStatus,
    /// 被释放的停车 binding；未绑定时为 `None`。
    pub parking_binding: Option<ParkingBinding>,
    /// 被释放的 Waiting membership 记录；无等待持有时为 `None`。
    pub waiting_release: Option<crate::WaitingMembershipReleaseRecord>,
    /// 被释放的 Conflict reservation；无冲突持有时为 `None`。
    pub conflict_release: Option<crate::ConflictReservation>,
}

/// step 中首次提交 arrival 的稳定顺序 observation。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingArrivalObservation {
    /// 首次到达停车目标的车辆。
    pub vehicle: VehicleHandle,
    /// 到达的精确停车目标。
    pub target: ParkingTarget,
}

/// 单个 pool 的守恒计数。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingPoolCounts {
    /// 池总容量（容量单位数）。
    pub capacity: u64,
    /// 当前 Reserved 占用的容量。
    pub reserved: u64,
    /// 当前 Occupied 占用的容量。
    pub occupied: u64,
    /// 剩余可用容量。
    pub vacant: u64,
}

impl ParkingPoolCounts {
    /// 由 capacity/reserved/occupied 校验守恒并构造计数；不守恒时返回 `None`。
    pub(crate) fn checked(capacity: u64, reserved: u64, occupied: u64) -> Option<Self> {
        let used = reserved.checked_add(occupied)?;
        let vacant = capacity.checked_sub(used)?;
        Some(Self {
            capacity,
            reserved,
            occupied,
            vacant,
        })
    }
}

/// 一个设施显式池、虚拟池与总量的分池查询。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParkingFacilityCounts {
    /// 显式泊位池计数。
    pub explicit: ParkingPoolCounts,
    /// 虚拟池计数。
    pub virtual_pool: ParkingPoolCounts,
    /// 两池合计计数。
    pub total: ParkingPoolCounts,
}

/// 显式泊位的排他状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParkingSpaceState {
    /// 泊位空闲。
    Vacant,
    /// 泊位被预留，携带预留车辆。
    Reserved(VehicleHandle),
    /// 泊位被占用，携带 Parked 车辆。
    Occupied(VehicleHandle),
}

/// 单个设施虚拟池的稀疏 reserved/occupied 计数。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct VirtualParkingState {
    pub(crate) reserved_count: u32,
    pub(crate) occupied_count: u32,
}

/// 一个车辆槽位上的停车 binding。`binding == None` 表示该代际没有绑定。
///
/// 空槽不占用特殊 generation，这样 `u32::MAX` 仍是真实句柄代际。
#[derive(Clone, Copy, Debug, Default)]
struct ParkingBindingSlot {
    generation: u32,
    binding: Option<ParkingBinding>,
}

/// 停车运行时唯一修改正本。
///
/// 显式泊位按泊位序号保存排他状态，虚拟池只保留计数。binding 按车辆槽位下标
/// 存放，读取时核对句柄代际。安装长度是车辆容量；更高下标只在写入预检扩容。
#[derive(Clone, Debug)]
pub(crate) struct ParkingRuntimeState {
    explicit: Box<[ParkingSpaceState]>,
    virtual_pools: Box<[VirtualParkingState]>,
    bindings: Vec<ParkingBindingSlot>,
}

#[cfg(any(test, feature = "execution-evidence"))]
impl ParkingRuntimeState {
    /// 估算停车运行时状态保留的逻辑字节数（测试专用）。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            explicit,
            virtual_pools,
            bindings,
        } = self;
        crate::kernel::state::slice_bytes(explicit)
            + crate::kernel::state::slice_bytes(virtual_pools)
            + (bindings.capacity() * core::mem::size_of::<ParkingBindingSlot>()) as u64
    }
}

impl ParkingRuntimeState {
    /// 构造全部空置的停车运行时状态。`vehicle_capacity` 个 binding 槽位在这里建立。
    pub(crate) fn new(
        explicit_space_count: usize,
        facility_count: usize,
        vehicle_capacity: usize,
    ) -> Self {
        Self::try_new(explicit_space_count, facility_count, vehicle_capacity)
            .expect("parking runtime state allocation")
    }

    /// 带分配失败检查的 `new`。
    pub(crate) fn try_new(
        explicit_space_count: usize,
        facility_count: usize,
        vehicle_capacity: usize,
    ) -> Result<Self, ()> {
        let mut explicit = Vec::new();
        explicit
            .try_reserve_exact(explicit_space_count)
            .map_err(|_| ())?;
        explicit.resize(explicit_space_count, ParkingSpaceState::Vacant);
        let mut virtual_pools = Vec::new();
        virtual_pools
            .try_reserve_exact(facility_count)
            .map_err(|_| ())?;
        virtual_pools.resize(facility_count, VirtualParkingState::default());
        let mut bindings = Vec::new();
        bindings
            .try_reserve_exact(vehicle_capacity)
            .map_err(|_| ())?;
        bindings.resize(vehicle_capacity, ParkingBindingSlot::default());
        Ok(Self {
            explicit: explicit.into_boxed_slice(),
            virtual_pools: virtual_pools.into_boxed_slice(),
            bindings,
        })
    }

    /// 查询车辆当前的停车 binding。越界或代际不一致都是没有 binding，且不修改存储。
    pub(crate) fn binding(&self, vehicle: VehicleHandle) -> Option<ParkingBinding> {
        let index = usize::try_from(vehicle.index()).ok()?;
        let slot = self.bindings.get(index)?;
        if slot.generation != vehicle.generation() {
            return None;
        }
        slot.binding
    }

    /// 查询显式泊位的排他状态。
    pub(crate) fn explicit_state(&self, space: ParkingSpaceOrdinal) -> Option<ParkingSpaceState> {
        self.explicit.get(space.index()).copied()
    }

    /// 查询设施虚拟池的计数状态。
    pub(crate) fn virtual_state(
        &self,
        facility: ParkingFacilityOrdinal,
    ) -> Option<VirtualParkingState> {
        self.virtual_pools.get(facility.index()).copied()
    }

    /// 在写入前保证车辆下标 `index` 已有槽位。查询和提交段不分配。
    ///
    /// 下标落在已建立范围内时直接成功。超出范围时受检扩容；分配失败不改变表。
    pub(crate) fn try_reserve_binding_slot(&mut self, index: usize) -> Result<(), ()> {
        let required_len = index.checked_add(1).ok_or(())?;
        if required_len <= self.bindings.len() {
            return Ok(());
        }
        self.bindings
            .try_reserve_exact(required_len - self.bindings.len())
            .map_err(|_| ())?;
        self.bindings
            .resize(required_len, ParkingBindingSlot::default());
        Ok(())
    }

    /// 测试用：已建立的 binding 槽位数。
    #[cfg(test)]
    pub(crate) fn binding_slot_len(&self) -> usize {
        self.bindings.len()
    }

    fn assert_binding_slot_empty(&self, vehicle: VehicleHandle) {
        let index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        let slot = self.bindings.get(index).expect("binding slot reserved");
        assert!(slot.binding.is_none(), "parking slot occupied");
    }

    fn write_new_binding(&mut self, vehicle: VehicleHandle, binding: ParkingBinding) {
        let index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        let slot = self.bindings.get_mut(index).expect("binding slot reserved");
        assert!(slot.binding.is_none(), "parking slot occupied");
        slot.generation = vehicle.generation();
        slot.binding = Some(binding);
    }

    fn write_exact_generation(&mut self, vehicle: VehicleHandle, binding: ParkingBinding) {
        let index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        let slot = self.bindings.get_mut(index).expect("binding slot reserved");
        assert!(
            slot.generation == vehicle.generation(),
            "parking binding generation"
        );
        slot.binding = Some(binding);
    }

    /// 只取走精确代际的 binding。旧句柄不能清掉新车辆的 binding。
    fn take_exact(&mut self, vehicle: VehicleHandle) -> Option<ParkingBinding> {
        let index = usize::try_from(vehicle.index()).ok()?;
        let slot = self.bindings.get_mut(index)?;
        if slot.generation != vehicle.generation() {
            return None;
        }
        slot.binding.take()
    }

    /// 写入 `Reserved` binding 并消耗目标资源计数。
    pub(crate) fn insert_reserved(
        &mut self,
        vehicle: VehicleHandle,
        reservation: ParkingReservation,
    ) {
        self.assert_binding_slot_empty(vehicle);
        match reservation.target() {
            ParkingTarget::ExplicitSpace(space) => {
                let state = self
                    .explicit
                    .get_mut(space.index())
                    .expect("validated parking space");
                debug_assert_eq!(*state, ParkingSpaceState::Vacant);
                *state = ParkingSpaceState::Reserved(vehicle);
            }
            ParkingTarget::VirtualPool(facility) => {
                let state = self
                    .virtual_pools
                    .get_mut(facility.index())
                    .expect("validated parking facility");
                state.reserved_count = state
                    .reserved_count
                    .checked_add(1)
                    .expect("validated virtual parking count");
            }
        }
        self.write_new_binding(vehicle, ParkingBinding::Reserved(reservation));
    }

    /// 移除 `Reserved` binding、归还资源计数并返回原 reservation。
    pub(crate) fn cancel_reserved(&mut self, vehicle: VehicleHandle) -> ParkingReservation {
        let Some(ParkingBinding::Reserved(reservation)) = self.take_exact(vehicle) else {
            unreachable!("validated reservation remains present")
        };
        match reservation.target() {
            ParkingTarget::ExplicitSpace(space) => {
                let state = self
                    .explicit
                    .get_mut(space.index())
                    .expect("bound parking space exists");
                debug_assert_eq!(*state, ParkingSpaceState::Reserved(vehicle));
                *state = ParkingSpaceState::Vacant;
            }
            ParkingTarget::VirtualPool(facility) => {
                let state = self
                    .virtual_pools
                    .get_mut(facility.index())
                    .expect("bound parking facility exists");
                state.reserved_count = state
                    .reserved_count
                    .checked_sub(1)
                    .expect("bound virtual reservation counted");
            }
        }
        reservation
    }

    /// 把 `Reserved` binding 推进为 `Occupied` 并返回目标。
    pub(crate) fn occupy_reserved(&mut self, vehicle: VehicleHandle) -> ParkingTarget {
        let Some(ParkingBinding::Reserved(reservation)) = self.binding(vehicle) else {
            unreachable!("validated reservation remains present")
        };
        let target = reservation.target();
        match target {
            ParkingTarget::ExplicitSpace(space) => {
                let state = self
                    .explicit
                    .get_mut(space.index())
                    .expect("bound parking space exists");
                debug_assert_eq!(*state, ParkingSpaceState::Reserved(vehicle));
                *state = ParkingSpaceState::Occupied(vehicle);
            }
            ParkingTarget::VirtualPool(facility) => {
                let state = self
                    .virtual_pools
                    .get_mut(facility.index())
                    .expect("bound parking facility exists");
                state.reserved_count = state
                    .reserved_count
                    .checked_sub(1)
                    .expect("bound virtual reservation counted");
                state.occupied_count = state
                    .occupied_count
                    .checked_add(1)
                    .expect("validated virtual parking count");
            }
        }
        self.write_exact_generation(vehicle, ParkingBinding::Occupied(target));
        target
    }

    /// 直接写入 `Occupied` binding 并消耗目标资源计数。
    pub(crate) fn insert_occupied(&mut self, vehicle: VehicleHandle, target: ParkingTarget) {
        self.assert_binding_slot_empty(vehicle);
        match target {
            ParkingTarget::ExplicitSpace(space) => {
                let state = self
                    .explicit
                    .get_mut(space.index())
                    .expect("validated parking space");
                debug_assert_eq!(*state, ParkingSpaceState::Vacant);
                *state = ParkingSpaceState::Occupied(vehicle);
            }
            ParkingTarget::VirtualPool(facility) => {
                let state = self
                    .virtual_pools
                    .get_mut(facility.index())
                    .expect("validated parking facility");
                state.occupied_count = state
                    .occupied_count
                    .checked_add(1)
                    .expect("validated virtual parking count");
            }
        }
        self.write_new_binding(vehicle, ParkingBinding::Occupied(target));
    }

    /// 移除 `Occupied` binding、归还资源计数并返回目标。
    pub(crate) fn release_occupied(&mut self, vehicle: VehicleHandle) -> ParkingTarget {
        let Some(ParkingBinding::Occupied(target)) = self.take_exact(vehicle) else {
            unreachable!("validated occupied binding remains present")
        };
        match target {
            ParkingTarget::ExplicitSpace(space) => {
                let state = self
                    .explicit
                    .get_mut(space.index())
                    .expect("bound parking space exists");
                debug_assert_eq!(*state, ParkingSpaceState::Occupied(vehicle));
                *state = ParkingSpaceState::Vacant;
            }
            ParkingTarget::VirtualPool(facility) => {
                let state = self
                    .virtual_pools
                    .get_mut(facility.index())
                    .expect("bound parking facility exists");
                state.occupied_count = state
                    .occupied_count
                    .checked_sub(1)
                    .expect("bound virtual occupancy counted");
            }
        }
        target
    }

    /// 用新 reservation 原位替换既有 `Reserved` binding。
    pub(crate) fn replace_reservation(
        &mut self,
        vehicle: VehicleHandle,
        reservation: ParkingReservation,
    ) {
        let Some(ParkingBinding::Reserved(_)) = self.binding(vehicle) else {
            unreachable!("validated reservation remains present");
        };
        self.write_exact_generation(vehicle, ParkingBinding::Reserved(reservation));
    }
}

#[derive(Clone, Copy)]
struct ResolvedAnchor {
    target: ParkingTarget,
    edge: LaneEdgeOrdinal,
    progress_mm: u32,
    route_occurrence: u32,
    entry_selector: Option<VirtualEntryAnchorSelector>,
}

fn parking_entry_forward_reachable(
    current_occurrence: u32,
    current_progress_mm: u32,
    entry_occurrence: u32,
    entry_progress_mm: u32,
) -> bool {
    (current_occurrence, current_progress_mm) <= (entry_occurrence, entry_progress_mm)
}

fn exact_parking_arrival(
    state: VehicleState,
    reservation: ParkingReservation,
    entry_progress_mm: u32,
) -> bool {
    state.status == VehicleStatus::Active
        && state.route == reservation.route()
        && state.route_edge_index == reservation.entry_route_occurrence()
        && state.progress_mm == entry_progress_mm
        && state.speed_mm_s == 0
}

fn map_waiting_parking_error(error: crate::kernel::waiting::WaitingBindingError) -> ParkingError {
    match error {
        crate::kernel::waiting::WaitingBindingError::VehicleTooLong => {
            ParkingError::WaitingVehicleTooLong
        }
        crate::kernel::waiting::WaitingBindingError::StatefulManeuverInterior
        | crate::kernel::waiting::WaitingBindingError::AuthorityMismatch
        | crate::kernel::waiting::WaitingBindingError::ParkingConflict => {
            ParkingError::WaitingTraversalConflict
        }
        crate::kernel::waiting::WaitingBindingError::InvalidRoute => {
            ParkingError::InvariantViolation
        }
    }
}

impl crate::kernel::state::WorldState {
    /// 替换机动后，保留停车设施与入口选择，只把出现位置映射到同一条后缀。
    /// 只核对静态约束，不读取当前泊位占用。
    pub(super) fn candidate_parking_stop(
        &self,
        route: RouteHandle,
        request: ReserveParkingTarget,
        occurrence: u32,
        length_mm: u32,
    ) -> Option<(u32, u32)> {
        let anchor = self.resolve_reserve_anchor(request).ok()?;
        self.validate_anchor_on_route(route, occurrence, anchor.edge)
            .ok()?;
        self.validate_waiting_parking_anchor(route, occurrence)
            .ok()?;
        let compiled = self.compiled_route(route)?;
        let stop = compiled.mileage_mm(occurrence, anchor.progress_mm)?;
        for passage in &compiled.conflicts {
            let gate = compiled.mileage_mm(passage.admission_hop.checked_add(1)?, 0)?;
            let clear = compiled.mileage_mm(
                passage.clearance.route_edge_index,
                passage.clearance.progress_mm,
            )?;
            if gate < stop && clear.checked_add(i64::from(length_mm))? > stop {
                return None;
            }
        }
        Some((occurrence, anchor.progress_mm))
    }

    fn resolve_reserve_anchor(
        &self,
        input: ReserveParkingTarget,
    ) -> Result<ResolvedAnchor, ParkingError> {
        match input {
            ReserveParkingTarget::ExplicitSpace {
                space,
                entry_route_occurrence,
            } => {
                let view = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .parking_space(space)
                    .ok_or(ParkingError::UnknownSpace)?;
                let (edge, progress_mm) = view.entry();
                Ok(ResolvedAnchor {
                    target: ParkingTarget::ExplicitSpace(space),
                    edge,
                    progress_mm,
                    route_occurrence: entry_route_occurrence,
                    entry_selector: None,
                })
            }
            ReserveParkingTarget::VirtualPool {
                facility,
                entry_anchor,
                entry_route_occurrence,
            } => {
                let view = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .parking_facility(facility)
                    .ok_or(ParkingError::UnknownFacility)?;
                let anchor = view
                    .virtual_entries()
                    .get(entry_anchor.index())
                    .copied()
                    .ok_or(ParkingError::EntrySelectorNotOwned)?;
                Ok(ResolvedAnchor {
                    target: ParkingTarget::VirtualPool(facility),
                    edge: anchor.lane_edge(),
                    progress_mm: anchor.progress_mm(),
                    route_occurrence: entry_route_occurrence,
                    entry_selector: Some(entry_anchor),
                })
            }
        }
    }

    fn resolve_rebind_anchor(
        &self,
        input: RebindParkingTarget,
    ) -> Result<ResolvedAnchor, ParkingError> {
        match input {
            RebindParkingTarget::ExplicitSpace {
                space,
                new_entry_route_occurrence,
                ..
            } => self.resolve_reserve_anchor(ReserveParkingTarget::ExplicitSpace {
                space,
                entry_route_occurrence: new_entry_route_occurrence,
            }),
            RebindParkingTarget::VirtualPool {
                facility,
                new_entry_anchor,
                new_entry_route_occurrence,
                ..
            } => self.resolve_reserve_anchor(ReserveParkingTarget::VirtualPool {
                facility,
                entry_anchor: new_entry_anchor,
                entry_route_occurrence: new_entry_route_occurrence,
            }),
        }
    }

    fn resolve_leave_anchor(
        &self,
        input: LeaveParkingTarget,
    ) -> Result<(ParkingTarget, LaneEdgeOrdinal, u32), ParkingError> {
        match input {
            LeaveParkingTarget::ExplicitSpace { space, .. } => {
                let view = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .parking_space(space)
                    .ok_or(ParkingError::UnknownSpace)?;
                let (edge, progress_mm) = view.exit();
                Ok((ParkingTarget::ExplicitSpace(space), edge, progress_mm))
            }
            LeaveParkingTarget::VirtualPool {
                facility,
                exit_anchor,
                ..
            } => {
                let view = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .parking_facility(facility)
                    .ok_or(ParkingError::UnknownFacility)?;
                let anchor = view
                    .virtual_exits()
                    .get(exit_anchor.index())
                    .copied()
                    .ok_or(ParkingError::ExitSelectorNotOwned)?;
                Ok((
                    ParkingTarget::VirtualPool(facility),
                    anchor.lane_edge(),
                    anchor.progress_mm(),
                ))
            }
        }
    }

    fn validate_target_exists(&self, target: ParkingTarget) -> Result<(), ParkingError> {
        match target {
            ParkingTarget::ExplicitSpace(space) => self
                .binding
                .revision
                .traffic()
                .relations()
                .parking_space(space)
                .map(|_| ())
                .ok_or(ParkingError::UnknownSpace),
            ParkingTarget::VirtualPool(facility) => self
                .binding
                .revision
                .traffic()
                .relations()
                .parking_facility(facility)
                .map(|_| ())
                .ok_or(ParkingError::UnknownFacility),
        }
    }

    fn validate_anchor_on_route(
        &self,
        route: RouteHandle,
        occurrence: u32,
        anchor_edge: LaneEdgeOrdinal,
    ) -> Result<usize, ParkingError> {
        self.read_view()
            .validate_anchor_on_route(route, occurrence, anchor_edge)
    }

    fn validate_forward_reachable(
        &self,
        state: VehicleState,
        entry_occurrence: u32,
        entry_progress_mm: u32,
    ) -> Result<(), ParkingError> {
        self.read_view()
            .validate_forward_reachable(state, entry_occurrence, entry_progress_mm)
    }

    fn validate_available_target(&self, target: ParkingTarget) -> Result<(), ParkingError> {
        match target {
            ParkingTarget::ExplicitSpace(space) => match self
                .committed
                .parking
                .explicit_state(space)
                .ok_or(ParkingError::UnknownSpace)?
            {
                ParkingSpaceState::Vacant => Ok(()),
                ParkingSpaceState::Reserved(_) | ParkingSpaceState::Occupied(_) => {
                    Err(ParkingError::TargetBoundByOther)
                }
            },
            ParkingTarget::VirtualPool(facility) => {
                let view = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .parking_facility(facility)
                    .ok_or(ParkingError::UnknownFacility)?;
                let state = self
                    .committed
                    .parking
                    .virtual_state(facility)
                    .ok_or(ParkingError::UnknownFacility)?;
                let used = state
                    .reserved_count
                    .checked_add(state.occupied_count)
                    .ok_or(ParkingError::InvariantViolation)?;
                if used >= view.virtual_capacity() {
                    return Err(ParkingError::VirtualCapacityExhausted);
                }
                Ok(())
            }
        }
    }

    /// 核对 committed 资源计数与车辆 binding 一致。
    pub(crate) fn resource_matches_binding(
        &self,
        vehicle: VehicleHandle,
        binding: ParkingBinding,
    ) -> bool {
        self.read_view().resource_matches_binding(vehicle, binding)
    }

    /// 解析 reservation 的入口锚点（边与 progress_mm）。
    pub(crate) fn reservation_anchor(
        &self,
        reservation: ParkingReservation,
    ) -> Option<(LaneEdgeOrdinal, u32)> {
        self.read_view().reservation_anchor(reservation)
    }

    fn parking_binding_delta(&self, vehicle: VehicleHandle) -> ParkingBindingDelta {
        let binding = self.committed.parking.binding(vehicle);
        let semantic_entry = match binding {
            Some(ParkingBinding::Reserved(reservation))
                if matches!(reservation.target(), ParkingTarget::VirtualPool(_)) =>
            {
                self.reservation_anchor(reservation)
            }
            _ => None,
        };
        ParkingBindingDelta::new(binding, semantic_entry)
    }

    fn record_parking_update(&mut self, vehicle: VehicleHandle, command_cursor: u64) {
        let state = self
            .vehicle_state(vehicle)
            .expect("committed parking update keeps vehicle live");
        if self.admin.migration_journal.is_some() {
            let compiled = self.compiled_route(state.route);
            if let Some(delta) = VehicleDelta::from_state(&state, compiled) {
                let parking = self.parking_binding_delta(vehicle);
                if let Some(journal) = self.admin.migration_journal.as_mut() {
                    journal.record_vehicle_parking_updated(command_cursor, delta, parking);
                }
            } else if let Some(journal) = self.admin.migration_journal.as_mut() {
                journal.refuse_invalid_vehicle(state.handle().index());
            }
        }
    }

    /// 判定该状态是否已满足 exact 停车到达。
    pub(crate) fn parking_arrived_for(
        &self,
        state: VehicleState,
        reservation: ParkingReservation,
    ) -> bool {
        self.read_view().parking_arrived_for(state, reservation)
            && !self
                .committed
                .handoffs
                .iter()
                .any(|h| h.vehicle == state.handle)
    }

    /// 是否已按 exact occurrence/progress/zero-motion 提交 arrival。
    #[must_use]
    pub fn parking_arrived(&self, vehicle: VehicleHandle, target: ParkingTarget) -> bool {
        let Some(state) = self.vehicle_state(vehicle) else {
            return false;
        };
        let Some(ParkingBinding::Reserved(reservation)) = self.committed.parking.binding(vehicle)
        else {
            return false;
        };
        reservation.target() == target && self.parking_arrived_for(state, reservation)
    }

    /// snapshot/cutover 共用的闭合状态矩阵与 reservation 语义复核。
    pub(crate) fn parking_state_valid(&self, vehicle: VehicleHandle) -> bool {
        self.read_view().parking_state_valid(vehicle)
    }

    fn checked_parking_observation_commit(
        &self,
    ) -> Result<(u64, crate::ObservationStateSequence), ParkingError> {
        let command_cursor = self.checked_parking_command()?;
        let observation_state_sequence = self
            .committed
            .observation_state_sequence
            .checked_next()
            .ok_or(ParkingError::ObservationStateSequenceExhausted)?;
        Ok((command_cursor, observation_state_sequence))
    }

    fn checked_parking_command(&self) -> Result<u64, ParkingError> {
        self.committed
            .command_cursor
            .checked_add(1)
            .ok_or(ParkingError::CommandCursorExhausted)
    }

    fn route_ref_increment(&self, route: RouteHandle) -> Result<u32, ParkingError> {
        let index = usize::try_from(route.index()).map_err(|_| ParkingError::UnknownRoute)?;
        let slot = self
            .committed
            .routes
            .get(index)
            .ok_or(ParkingError::UnknownRoute)?;
        if slot.generation != route.generation() || slot.compiled.is_none() {
            return Err(ParkingError::UnknownRoute);
        }
        slot.live_vehicles
            .checked_add(1)
            .ok_or(ParkingError::RouteReferenceCapacityExceeded)
    }

    fn commit_route_ref_increment(&mut self, route: RouteHandle, value: u32) {
        let index = usize::try_from(route.index()).expect("validated route index");
        self.committed.routes[index].live_vehicles = value;
    }

    /// 原子预留显式泊位或虚拟池容量。
    ///
    /// # Errors
    ///
    /// 泊位目标解析或可用性（不存在、已被其它车辆绑定、虚拟池已满）、车辆句柄、
    /// 生命周期状态（`StaleVehicle` / `InvalidVehicleStatus`）、既有停车绑定
    /// （`VehicleAlreadyBound`）、入口 occurrence 锚点匹配与前向可达、横移导致入口不可达（`HandoffConflict`）、等待区遍历
    /// 冲突、准入策略、容量分配、命令游标耗尽或内部不变量等任一失败族命中时
    /// 返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）；失败不改变占用
    /// 状态。
    pub fn reserve_parking(
        &mut self,
        vehicle: VehicleHandle,
        input: ReserveParkingTarget,
    ) -> Result<ParkingCommandOutcome<ParkingReserveRecord>, ParkingError> {
        let state = self
            .vehicle_state(vehicle)
            .ok_or(ParkingError::StaleVehicle)?;
        if state.status != VehicleStatus::Active {
            return Err(ParkingError::InvalidVehicleStatus);
        }
        let anchor = self.resolve_reserve_anchor(input)?;
        let occurrence =
            self.validate_anchor_on_route(state.route, anchor.route_occurrence, anchor.edge)?;
        if self.route_suffix_denied(state.route, state.class, occurrence) {
            return Err(ParkingError::AccessDenied);
        }
        self.check_state_design(
            state,
            self.conflict_reservation(vehicle)
                .map(|r| r.maneuver_occurrence_index()),
        )?;
        self.validate_forward_reachable(state, anchor.route_occurrence, anchor.progress_mm)?;
        if let Ok(index) = self
            .committed
            .handoffs
            .binary_search_by_key(&vehicle.index(), |h| h.vehicle.index())
            && !self.committed.handoffs[index].parking_entry_reachable(
                self.read_view(),
                state,
                (anchor.route_occurrence, anchor.progress_mm),
            )
        {
            return Err(ParkingError::HandoffConflict);
        }
        self.check_conflict_storage_for_parking(
            state,
            state,
            anchor.route_occurrence,
            anchor.progress_mm,
        )?;
        self.validate_waiting_parking_anchor(state.route, anchor.route_occurrence)
            .map_err(|error| match error {
                crate::kernel::waiting::WaitingBindingError::ParkingConflict => {
                    ParkingError::WaitingTraversalConflict
                }
                _ => ParkingError::InvariantViolation,
            })?;
        let reservation = ParkingReservation::new(
            anchor.target,
            state.route,
            anchor.route_occurrence,
            anchor.entry_selector,
        );
        let record = ParkingReserveRecord {
            vehicle,
            target: anchor.target,
            route: state.route,
            entry_route_occurrence: anchor.route_occurrence,
            virtual_entry_selector: anchor.entry_selector,
            arrived: self.parking_arrived_for(state, reservation),
        };
        if let Some(binding) = self.committed.parking.binding(vehicle) {
            if binding == ParkingBinding::Reserved(reservation)
                && self.resource_matches_binding(vehicle, binding)
            {
                let cursor = self.checked_parking_command()?;
                self.committed.command_cursor = cursor;
                return Ok(ParkingCommandOutcome::NoChange(record));
            }
            return Err(ParkingError::VehicleAlreadyBound);
        }
        self.validate_available_target(anchor.target)?;
        let command_cursor = self.checked_parking_command()?;
        let slot_index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        self.committed
            .parking
            .try_reserve_binding_slot(slot_index)
            .map_err(|()| ParkingError::AllocationFailed)?;

        self.committed.parking.insert_reserved(vehicle, reservation);
        self.committed.command_cursor = command_cursor;
        self.record_parking_update(vehicle, command_cursor);
        self.invalidate_spawn_contenders();
        Ok(ParkingCommandOutcome::Committed(record))
    }

    /// 取消 exact reservation；重复取消是 `NotReserved`，不是 no-op。
    ///
    /// # Errors
    ///
    /// 泊位目标解析、车辆状态、exact reservation 缺失、命令游标耗尽或内部不变量
    /// 等任一失败族命中时返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）。
    pub fn cancel_parking(
        &mut self,
        vehicle: VehicleHandle,
        target: ParkingTarget,
    ) -> Result<ParkingCancelRecord, ParkingError> {
        self.validate_target_exists(target)?;
        let state = self
            .vehicle_state(vehicle)
            .ok_or(ParkingError::StaleVehicle)?;
        if state.status != VehicleStatus::Active {
            return Err(ParkingError::InvalidVehicleStatus);
        }
        let binding = self
            .committed
            .parking
            .binding(vehicle)
            .ok_or(ParkingError::NotReserved)?;
        let ParkingBinding::Reserved(reservation) = binding else {
            return Err(ParkingError::NotReserved);
        };
        if reservation.target() != target {
            return Err(ParkingError::NotReserved);
        }
        if reservation.route() != state.route || !self.resource_matches_binding(vehicle, binding) {
            return Err(ParkingError::InvariantViolation);
        }
        let command_cursor = self.checked_parking_command()?;
        self.committed.parking.cancel_reserved(vehicle);
        self.committed.command_cursor = command_cursor;
        self.record_parking_update(vehicle, command_cursor);
        self.invalidate_spawn_contenders();
        Ok(ParkingCancelRecord { vehicle, target })
    }

    /// 把 exact arrived reservation 原子提交为 `Parked + Occupied`。
    ///
    /// # Errors
    ///
    /// 泊位目标解析、车辆与 reservation 状态、冲突/等待区遍历、命令游标或观测
    /// 序号耗尽、内部不变量等任一失败族命中时返回相应 [`ParkingError`]（逐变体
    /// 规范清单见该枚举文档）。
    pub fn park_vehicle(
        &mut self,
        vehicle: VehicleHandle,
        target: ParkingTarget,
    ) -> Result<ParkingCommandOutcome<ParkingParkRecord>, ParkingError> {
        self.validate_target_exists(target)?;
        let state = self
            .vehicle_state(vehicle)
            .ok_or(ParkingError::StaleVehicle)?;
        let record = ParkingParkRecord { vehicle, target };
        match self.committed.parking.binding(vehicle) {
            Some(binding @ ParkingBinding::Occupied(current))
                if current == target
                    && state.status == VehicleStatus::Parked
                    && self.resource_matches_binding(vehicle, binding) =>
            {
                let cursor = self.checked_parking_command()?;
                self.committed.command_cursor = cursor;
                return Ok(ParkingCommandOutcome::NoChange(record));
            }
            Some(ParkingBinding::Reserved(reservation)) if reservation.target() == target => {
                if state.status != VehicleStatus::Active {
                    return Err(ParkingError::InvariantViolation);
                }
                if self.vehicle_has_conflict_authority(vehicle) {
                    return Err(ParkingError::ConflictTraversalActive);
                }
                if self
                    .committed
                    .handoffs
                    .iter()
                    .any(|record| record.vehicle == vehicle)
                {
                    return Err(ParkingError::HandoffConflict);
                }
                if reservation.route() != state.route
                    || !self
                        .resource_matches_binding(vehicle, ParkingBinding::Reserved(reservation))
                {
                    return Err(ParkingError::InvariantViolation);
                }
                if !self.parking_arrived_for(state, reservation) {
                    return Err(ParkingError::NotArrived);
                }
                if state.maneuver_traversal.is_some() || state.waiting_membership.is_some() {
                    return Err(ParkingError::WaitingTraversalConflict);
                }
            }
            Some(_) | None => return Err(ParkingError::NotReserved),
        }
        let (command_cursor, sequence) = self.checked_parking_observation_commit()?;
        self.committed
            .vehicles
            .try_prepare_pools(1, 0)
            .map_err(|_| ParkingError::AllocationFailed)?;
        self.unregister_overlap_vehicle(state);
        self.committed.parking.occupy_reserved(vehicle);
        let index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        let mut vehicle_slot = self.committed.vehicles.slot_mut(index);
        let state = vehicle_slot.state.as_mut().expect("validated live vehicle");
        state.status = VehicleStatus::Parked;
        state.speed_mm_s = 0;
        state.carry_um = 0;
        drop(vehicle_slot);
        self.remove_active_vehicle(vehicle);
        self.committed.command_cursor = command_cursor;
        self.workspace.committed_check.note_command(
            self.binding.world_generation,
            self.committed.observation_state_sequence,
            sequence,
            vehicle.index() as usize,
        );
        self.committed.observation_state_sequence = sequence;
        self.record_parking_update(vehicle, command_cursor);
        self.workspace.frontier_maintenance.invalidate(vehicle);
        Ok(ParkingCommandOutcome::Committed(record))
    }

    fn validate_leave_followers(
        &self,
        candidate: VehicleState,
        occupancy: &OccupancyIndex,
    ) -> Result<(), ParkingError> {
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let candidate_edges = self
            .route_edges(candidate.route)
            .ok_or(ParkingError::UnknownRoute)?;
        let candidate_index = usize::try_from(candidate.route_edge_index)
            .map_err(|_| ParkingError::RouteOccurrenceOutOfRange)?;
        for handle in self.derived.active_order.iter().copied() {
            #[cfg(test)]
            super::parking_command_research::note(|counts| counts.followers += 1);
            if handle == candidate.handle {
                continue;
            }
            let Some(follower) = self.vehicle_state(handle) else {
                continue;
            };
            if follower.status != VehicleStatus::Active || follower.speed_mm_s == 0 {
                continue;
            }
            let follower_edges = self
                .route_edges(follower.route)
                .ok_or(ParkingError::InvariantViolation)?;
            let follower_index = usize::try_from(follower.route_edge_index)
                .map_err(|_| ParkingError::InvariantViolation)?;
            let Some(candidate_gap) = occupancy_front_gap(
                lengths,
                follower_edges,
                follower_index,
                follower.progress_mm,
                candidate_edges,
                candidate_index,
                candidate.progress_mm,
                candidate.length_mm,
            ) else {
                continue;
            };
            let candidate_gap_limit = u32::try_from(candidate_gap.max(0)).unwrap_or(u32::MAX);
            if occupancy
                .leader_gap(
                    follower.handle,
                    follower_edges,
                    follower_index,
                    follower.progress_mm,
                    lengths,
                    LeaderQueryHorizon::new(candidate_gap_limit, u32::MAX),
                )
                .is_some()
            {
                continue;
            }
            let profile = self
                .binding
                .profiles
                .get(follower.profile)
                .ok_or(ParkingError::InvariantViolation)?;
            // 停车 §5.5 / Following §10.2：follower 对作为静止前车的 candidate 跟车可行。
            let room_um = super::tick::follower_safe_room_um(
                candidate_gap,
                profile.min_gap_mm(),
                follower.carry_um,
            );
            if !super::tick::follower_feasible(
                follower.speed_mm_s,
                profile.emergency_decel(),
                room_um,
            ) {
                return Err(ParkingError::LeaveUnsafeFollower { follower: handle });
            }
        }
        Ok(())
    }

    /// 从 `Parked + Occupied` 安全插入 exact exit anchor，并原子释放资源。
    ///
    /// # Errors
    ///
    /// 泊位目标与出口 selector 解析（含虚拟池出口锚不属于设施）、车辆状态、准入
    /// 与出口安全、冲突裁决权缺失、等待区遍历/存储跨度、锚点插入与路线引用容量、
    /// 出口物理重叠、派生占用索引重建的分配失败、命令游标或观测序号耗尽、内部
    /// 不变量等任一失败族命中时返回相应 [`ParkingError`]（逐变体规范清单见该
    /// 枚举文档）。
    pub fn leave_parking(
        &mut self,
        vehicle: VehicleHandle,
        input: LeaveParkingTarget,
    ) -> Result<ParkingLeaveRecord, ParkingError> {
        #[cfg(test)]
        super::parking_command_research::note(|counts| counts.calls += 1);
        let state = self
            .vehicle_state(vehicle)
            .ok_or(ParkingError::StaleVehicle)?;
        if state.status != VehicleStatus::Parked {
            return Err(ParkingError::InvalidVehicleStatus);
        }
        let (target, exit_edge, exit_progress_mm) = self.resolve_leave_anchor(input)?;
        let binding = self
            .committed
            .parking
            .binding(vehicle)
            .ok_or(ParkingError::NotOccupied)?;
        if binding != ParkingBinding::Occupied(target) {
            return Err(ParkingError::NotOccupied);
        }
        if !self.resource_matches_binding(vehicle, binding) {
            return Err(ParkingError::InvariantViolation);
        }
        let route = input.route();
        let occurrence =
            self.validate_anchor_on_route(route, input.exit_route_occurrence(), exit_edge)?;
        let compiled = self
            .compiled_route(route)
            .ok_or(ParkingError::UnknownRoute)?;
        let start = compiled.ordinary_leg_start(occurrence);
        if (start != 0
            && super::entrance::uncovered_tail_mm(
                self.binding.revision.traffic().lane_lengths_millimetres(),
                &compiled.edges[start..],
                occurrence - start,
                exit_progress_mm,
                state.length_mm,
            ) != Some(0))
            || self.placement_conflicts_with_handoff(
                compiled,
                occurrence,
                exit_progress_mm,
                state.length_mm,
                state.profile,
                0,
            )
        {
            return Err(ParkingError::HandoffConflict);
        }
        if self.route_suffix_denied(route, state.class, occurrence) {
            return Err(ParkingError::AccessDenied);
        }
        let candidate = VehicleState {
            route,
            route_edge_index: input.exit_route_occurrence(),
            progress_mm: exit_progress_mm,
            carry_um: 0,
            speed_mm_s: 0,
            status: VehicleStatus::Active,
            ..state
        };
        self.check_state_design(candidate, None)?;
        let traversal = self
            .validate_waiting_bootstrap(route, occurrence, state.length_mm)
            .map_err(map_waiting_parking_error)?;
        match self.check_active_conflict_downstream_clearance(
            route,
            occurrence,
            exit_progress_mm,
            0,
            self.binding
                .profiles
                .get(state.profile)
                .ok_or(ParkingError::InvariantViolation)?,
        ) {
            Ok(()) => {}
            Err(ConflictCapabilityError::InvalidCursor) => {
                return Err(ParkingError::InvariantViolation);
            }
            Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                return Err(ParkingError::ConflictDownstreamClearance(error));
            }
            Err(ConflictCapabilityError::AuthorityRequired) => {
                unreachable!("downstream-only check does not return AuthorityRequired");
            }
        }
        let candidate = VehicleState {
            maneuver_traversal: traversal,
            waiting_membership: None,
            ..candidate
        };
        if self.yield_overlap_refresh() {
            // 让出的结果不会返回给调用方。
            return Err(ParkingError::AllocationFailed);
        }
        let occupancy_error = |error| match error {
            crate::StepError::OccupancyAllocFailed => ParkingError::AllocationFailed,
            _ => ParkingError::InvariantViolation,
        };
        if let Some(blocker) = self
            .placement_overlap_blocker(route, occurrence, exit_progress_mm, state.length_mm)
            .map_err(occupancy_error)?
        {
            return Err(ParkingError::LeavePhysicalOverlap { blocker });
        }
        if self.yield_occupancy_rebuild() {
            // 让出的结果不会返回给调用方。
            return Err(ParkingError::AllocationFailed);
        }
        self.ensure_current_occupancy().map_err(occupancy_error)?;
        self.validate_leave_followers(candidate, &self.derived.occupancy)?;
        self.check_borrowed_neighbors(candidate, None)?;
        self.admit_branch_relations(&candidate)
            .map_err(|failure| match failure {
                FreshAdmissionFailure::BranchOriginMissing => ParkingError::BranchOriginMissing,
                FreshAdmissionFailure::UnsafeLeader(blocker) => {
                    ParkingError::LeavePhysicalOverlap { blocker }
                }
                FreshAdmissionFailure::UnsafeFollower(follower) => {
                    ParkingError::LeaveUnsafeFollower { follower }
                }
                FreshAdmissionFailure::OccupancyAlloc | FreshAdmissionFailure::OccupancyYield => {
                    ParkingError::AllocationFailed
                }
                FreshAdmissionFailure::StopConstraint | FreshAdmissionFailure::DownstreamSpeed => {
                    ParkingError::InvariantViolation
                }
            })?;
        match self.check_active_conflict_authority_with_options(
            route,
            occurrence,
            exit_progress_mm,
            0,
            state.length_mm,
            crate::kernel::tables::ConflictCapabilityOptions::default(),
        ) {
            Ok(()) => {}
            Err(ConflictCapabilityError::InvalidCursor) => {
                return Err(ParkingError::InvariantViolation);
            }
            Err(ConflictCapabilityError::AuthorityRequired) => {
                return Err(ParkingError::ConflictAuthorityRequired);
            }
            Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                return Err(ParkingError::ConflictDownstreamClearance(error));
            }
        }
        let new_route_ref = (route != state.route)
            .then(|| self.route_ref_increment(route))
            .transpose()?;
        let (command_cursor, sequence) = self.checked_parking_observation_commit()?;

        let active_index = self.prepare_active_insertion(vehicle);
        self.committed
            .vehicles
            .try_prepare_state(vehicle.index() as usize, Some(candidate))
            .map_err(|_| ParkingError::AllocationFailed)?;
        self.committed.parking.release_occupied(vehicle);
        if let Some(new_route_ref) = new_route_ref {
            self.release_route_ref(state.route);
            self.commit_route_ref_increment(route, new_route_ref);
        }
        let index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        self.committed.vehicles.slot_mut(index).state = Some(candidate);
        self.insert_active_vehicle(vehicle, active_index);
        self.register_overlap_vehicle(candidate);
        self.committed.command_cursor = command_cursor;
        self.workspace.committed_check.note_command(
            self.binding.world_generation,
            self.committed.observation_state_sequence,
            sequence,
            vehicle.index() as usize,
        );
        self.committed.observation_state_sequence = sequence;
        self.record_parking_update(vehicle, command_cursor);
        self.workspace
            .frontier_maintenance
            .note_active_source(vehicle);
        Ok(ParkingLeaveRecord {
            vehicle,
            target,
            route,
            exit_route_occurrence: input.exit_route_occurrence(),
            virtual_exit_selector: input.virtual_exit_selector(),
        })
    }

    /// 在保持完整物理 footprint 的前提下更换 Reserved route/entry payload。
    ///
    /// # Errors
    ///
    /// 重绑目标与入口 selector 解析、车辆与 reservation 状态、冲突遍历、等待区
    /// 遍历/存储跨度、路线与出现记录（含新入口锚可达性）、车身 footprint 一致性、
    /// 准入与裁决、出现记录容量与分配、命令游标耗尽、内部不变量等任一失败族命中
    /// 时返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）；失败保持完整
    /// 物理 footprint 不变。
    pub fn rebind_parking_route(
        &mut self,
        vehicle: VehicleHandle,
        input: RebindParkingTarget,
    ) -> Result<ParkingCommandOutcome<ParkingRebindRecord>, ParkingError> {
        let state = self
            .vehicle_state(vehicle)
            .ok_or(ParkingError::StaleVehicle)?;
        if state.status != VehicleStatus::Active {
            return Err(ParkingError::InvalidVehicleStatus);
        }
        if self.vehicle_has_conflict_authority(vehicle)
            && self.conflict_reservation(vehicle).is_none()
        {
            return Err(ParkingError::ConflictTraversalActive);
        }
        if self
            .committed
            .handoffs
            .iter()
            .any(|record| record.vehicle == vehicle)
        {
            return Err(ParkingError::HandoffConflict);
        }
        let anchor = self.resolve_rebind_anchor(input)?;
        let binding = self
            .committed
            .parking
            .binding(vehicle)
            .ok_or(ParkingError::NotReserved)?;
        let ParkingBinding::Reserved(old_reservation) = binding else {
            return Err(ParkingError::NotReserved);
        };
        if old_reservation.target() != anchor.target {
            return Err(ParkingError::NotReserved);
        }
        if old_reservation.route() != state.route
            || !self.resource_matches_binding(vehicle, binding)
        {
            return Err(ParkingError::InvariantViolation);
        }
        let new_route = input.new_route();
        let compiled = self
            .compiled_route(new_route)
            .ok_or(ParkingError::UnknownRoute)?;
        let new_edges = &compiled.edges;
        let new_current_index = usize::try_from(input.new_current_route_occurrence())
            .map_err(|_| ParkingError::RouteOccurrenceOutOfRange)?;
        let current_edge = self
            .route_edges(state.route)
            .and_then(|edges| edges.get(usize::try_from(state.route_edge_index).ok()?))
            .copied()
            .ok_or(ParkingError::InvariantViolation)?;
        if new_edges.get(new_current_index).copied() != Some(current_edge) {
            return Err(ParkingError::RebindCurrentOccurrenceMismatch);
        }
        let entry_index =
            self.validate_anchor_on_route(new_route, anchor.route_occurrence, anchor.edge)?;
        if self.route_suffix_denied(new_route, state.class, new_current_index) {
            return Err(ParkingError::AccessDenied);
        }
        let old_edges = self
            .route_edges(state.route)
            .ok_or(ParkingError::InvariantViolation)?;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let footprints_equal = occupancy_footprints_equal(
            lengths,
            old_edges,
            usize::try_from(state.route_edge_index)
                .map_err(|_| ParkingError::InvariantViolation)?,
            state.progress_mm,
            state.length_mm,
            new_edges,
            new_current_index,
            state.progress_mm,
            state.length_mm,
        )
        .map_err(|()| ParkingError::AllocationFailed)?;
        if !footprints_equal {
            return Err(ParkingError::RebindBodyFootprintMismatch);
        }
        let conflict = self
            .rebound_conflict_reservation(state, new_route, input.new_current_route_occurrence())
            .map_err(|error| match error {
                RebindConflictError::Occurrence(source) => ParkingError::VehicleDesign(source),
                RebindConflictError::Conflict(
                    ConflictAcquireError::Capacity | ConflictAcquireError::ScratchAllocFailed,
                ) => ParkingError::AllocationFailed,
                _ => ParkingError::ConflictTraversalActive,
            })?;
        let mut candidate = VehicleState {
            route: new_route,
            route_edge_index: input.new_current_route_occurrence(),
            ..state
        };
        let held = conflict.map(|r| r.maneuver_occurrence_index());
        self.preserve_active_paths(state, self, candidate, held)?;
        // 截去借道后缀可能使无门接缝重新受当前边限速约束。与生成和恢复使用同一判据。
        if self.binding.exceeds_binding_speed(
            compiled,
            candidate.route_edge_index,
            candidate.progress_mm,
            candidate.speed_mm_s,
            candidate.length_mm,
            candidate.status,
        ) {
            return Err(ParkingError::RebindSpeedExceedsLimit {
                occurrence: candidate.route_edge_index,
                edge: self
                    .binding
                    .revision
                    .identity()
                    .stable_id(current_edge)
                    .ok_or(ParkingError::InvariantViolation)?,
            });
        }
        self.check_state_design(candidate, held)?;
        let (maneuver_traversal, waiting_membership) = if let Some(held) = conflict {
            if state.waiting_membership.is_some() {
                return Err(ParkingError::ConflictTraversalActive);
            }
            let traversal = crate::ManeuverTraversalState {
                route: new_route,
                maneuver_occurrence_index: held.maneuver_occurrence_index(),
                phase: crate::ManeuverTraversalPhase::Clearing {
                    admission_gate_hop: held.admission_gate_hop(),
                },
            };
            (Some(traversal), None)
        } else {
            self.rebind_waiting_authority(state, new_route, new_current_index)
                .map_err(map_waiting_parking_error)?
        };
        candidate.maneuver_traversal = maneuver_traversal;
        candidate.waiting_membership = waiting_membership;
        self.validate_forward_reachable(candidate, anchor.route_occurrence, anchor.progress_mm)?;
        self.check_conflict_storage_for_parking(
            state,
            candidate,
            anchor.route_occurrence,
            anchor.progress_mm,
        )?;
        self.validate_waiting_parking_anchor(new_route, anchor.route_occurrence)
            .map_err(map_waiting_parking_error)?;
        match self.check_active_conflict_capability_with_options(
            new_route,
            new_current_index,
            state.progress_mm,
            state.carry_um,
            self.binding
                .profiles
                .get(state.profile)
                .ok_or(ParkingError::InvariantViolation)?,
            crate::kernel::tables::ConflictCapabilityOptions {
                authorized_hop: conflict.map(|held| held.admission_gate_hop()),
                defer_authority_required: false,
            },
        ) {
            Ok(()) => {}
            Err(ConflictCapabilityError::InvalidCursor) => {
                return Err(ParkingError::InvariantViolation);
            }
            Err(ConflictCapabilityError::AuthorityRequired) => {
                return Err(ParkingError::ConflictAuthorityRequired);
            }
            Err(ConflictCapabilityError::DownstreamClearance(error)) => {
                return Err(ParkingError::ConflictDownstreamClearance(error));
            }
        }
        let branches = self.check_rebound_branches(state, candidate)?;
        self.check_borrowed_neighbors(candidate, held)?;
        let reservation = ParkingReservation::new(
            anchor.target,
            new_route,
            anchor.route_occurrence,
            anchor.entry_selector,
        );
        let arrived = self.parking_arrived_for(candidate, reservation);
        let record = ParkingRebindRecord {
            vehicle,
            target: anchor.target,
            old_route: state.route,
            new_route,
            old_current_route_occurrence: state.route_edge_index,
            new_current_route_occurrence: input.new_current_route_occurrence(),
            new_entry_route_occurrence: anchor.route_occurrence,
            virtual_entry_selector: anchor.entry_selector,
            arrived,
        };
        if state.route == new_route
            && state.route_edge_index == input.new_current_route_occurrence()
            && old_reservation == reservation
        {
            let cursor = self.checked_parking_command()?;
            self.committed.command_cursor = cursor;
            return Ok(ParkingCommandOutcome::NoChange(record));
        }
        let new_route_ref = (new_route != state.route)
            .then(|| self.route_ref_increment(new_route))
            .transpose()?;
        let command_cursor = self.checked_parking_command()?;

        self.committed
            .vehicles
            .try_prepare_state(vehicle.index() as usize, Some(candidate))
            .map_err(|_| ParkingError::AllocationFailed)?;
        if let Some(new_route_ref) = new_route_ref {
            self.release_route_ref(state.route);
            self.commit_route_ref_increment(new_route, new_route_ref);
        }
        let index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        self.committed.vehicles.slot_mut(index).state = Some(candidate);
        if let Some(held) = conflict {
            self.install_rebound_conflict(held);
        }
        self.rebase_clearing_duties(state, input.new_current_route_occurrence());
        self.committed
            .parking
            .replace_reservation(vehicle, reservation);
        if branches {
            self.rebind_branch_records(state, candidate);
        }
        self.rebuild_waiting_member_rows();
        self.committed.command_cursor = command_cursor;
        self.record_parking_update(vehicle, command_cursor);
        self.invalidate_spawn_contenders();
        self.workspace
            .frontier_maintenance
            .note_active_source(vehicle);
        let _ = entry_index;
        Ok(ParkingCommandOutcome::Committed(record))
    }

    /// 重绑后与旁支车辆的关系是否仍然成立（跟车 §6.6）。返回旁支索引是否须随之更新。
    ///
    /// 已经驶过的分流点上，关系不得改变；前方的可以改变，但本车须能停在新的旁支前车之后。
    fn check_rebound_branches(
        &mut self,
        old: VehicleState,
        new: VehicleState,
    ) -> Result<bool, ParkingError> {
        let unrelated = |route| {
            self.compiled_route(route)
                .is_none_or(|route| route.diverges.is_empty())
        };
        if unrelated(old.route) && unrelated(new.route) {
            return Ok(false);
        }
        if self.yield_occupancy_rebuild() {
            // 让出的结果不会返回给调用方。
            return Err(ParkingError::AllocationFailed);
        }
        self.ensure_current_occupancy()
            .map_err(|error| match error {
                crate::StepError::OccupancyAllocFailed => ParkingError::AllocationFailed,
                _ => ParkingError::InvariantViolation,
            })?;
        let read = self.read_view();
        let (Some(before), Some(after)) = (read.body_of(&old), read.body_of(&new)) else {
            return Err(ParkingError::InvariantViolation);
        };
        // 两条路线都在同一门线上等候时，当前分流点尚未驶过。
        // 仍核对更早的分流点，并在下方按新分支检查本车作为后车的间距。
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let waiting = before
            .route
            .at_gate_line(before.cursor, before.progress_mm, lengths)
            && after
                .route
                .at_gate_line(after.cursor, after.progress_mm, lengths);
        let kept = read.branch_relations_kept(before, after, (!waiting).then_some(0));
        let records = after.open_points().count();
        if !kept
            || read
                .refuses_changed_branch(&new, read, &old)
                .ok_or(ParkingError::InvariantViolation)?
        {
            return Err(ParkingError::RebindBodyFootprintMismatch);
        }
        self.reserve_branch_records(records)
            .map_err(|_| ParkingError::AllocationFailed)?;
        Ok(true)
    }

    fn check_conflict_storage_for_parking(
        &self,
        old: VehicleState,
        new: VehicleState,
        hop: u32,
        progress: u32,
    ) -> Result<(), ParkingError> {
        match self.parking_preserves_conflict_storage(old, new, hop, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ParkingError::ConflictTraversalActive),
            Err(ConflictAcquireError::Capacity | ConflictAcquireError::ScratchAllocFailed) => {
                Err(ParkingError::AllocationFailed)
            }
            Err(_) => Err(ParkingError::InvariantViolation),
        }
    }

    /// 直接构造 `Parked + Occupied`；不伪造 reservation 或入口 arrival。
    ///
    /// # Errors
    ///
    /// 泊位目标解析或可用性（不存在、已被绑定、虚拟池已满）、车辆容量、profile/
    /// 路线/进度校验、准入策略、分配、路线引用容量、命令游标耗尽或内部不变量等
    /// 任一失败族命中时返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）；
    /// 失败不构造任何状态。
    pub fn spawn_parked_vehicle(
        &mut self,
        input: ParkedVehicleSpawnInput,
        target: ParkingTarget,
    ) -> Result<ParkedVehicleSpawnRecord, ParkingError> {
        self.validate_target_exists(target)?;
        self.validate_available_target(target)?;
        let live = u32::try_from(self.committed.live_order.len())
            .map_err(|_| ParkingError::VehicleCapacityExceeded)?;
        if live >= self.binding.config.vehicle_capacity() {
            return Err(ParkingError::VehicleCapacityExceeded);
        }
        let profile = self
            .binding
            .profiles
            .get(input.profile())
            .ok_or(ParkingError::UnknownProfile)?;
        let route_edges = self
            .route_edges(input.route())
            .ok_or(ParkingError::UnknownRoute)?;
        let occurrence = usize::try_from(input.route_occurrence())
            .map_err(|_| ParkingError::RouteOccurrenceOutOfRange)?;
        let edge = route_edges
            .get(occurrence)
            .copied()
            .ok_or(ParkingError::RouteOccurrenceOutOfRange)?;
        let edge_length = self.binding.revision.traffic().lane_lengths_millimetres()[edge.index()];
        if input.progress_mm() > edge_length {
            return Err(ParkingError::InvalidProgress);
        }
        if self.route_suffix_denied(input.route(), profile.class(), occurrence) {
            return Err(ParkingError::AccessDenied);
        }
        self.check_route_design(
            input.route(),
            profile,
            input.route_occurrence(),
            input.progress_mm(),
            0,
            0,
            VehicleStatus::Parked,
            None,
        )?;
        // Parked retained cursor 不是道路 arrival；真正离场时再验证 Active 绑定。
        let route_ref = self.route_ref_increment(input.route())?;
        let command_cursor = self.checked_parking_command()?;
        // 先看即将使用的槽，预检成功后才弹出空闲表，避免扩容失败丢掉空闲槽。
        let slot_index = self
            .committed
            .free_vehicles
            .last()
            .copied()
            .unwrap_or(self.committed.vehicles.len());
        self.committed
            .parking
            .try_reserve_binding_slot(slot_index)
            .map_err(|()| ParkingError::AllocationFailed)?;
        self.committed
            .vehicles
            .try_prepare_pools(1, 0)
            .map_err(|_| ParkingError::AllocationFailed)?;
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
        let vehicle = VehicleHandle::new(
            u32::try_from(slot_index).expect("vehicle index fits u32"),
            generation,
        );
        let state = VehicleState {
            handle: vehicle,
            profile: input.profile(),
            class: profile.class(),
            route: input.route(),
            route_edge_index: input.route_occurrence(),
            progress_mm: input.progress_mm(),
            carry_um: 0,
            speed_mm_s: 0,
            length_mm: profile.length_mm(),
            status: VehicleStatus::Parked,
            maneuver_traversal: None,
            waiting_membership: None,
        };
        let slot = VehicleSlot {
            generation,
            state: Some(state),
        };
        if slot_index == self.committed.vehicles.len() {
            self.committed.vehicles.push(slot);
        } else {
            *self.committed.vehicles.slot_mut(slot_index) = slot;
        }
        self.committed.live_order.push(vehicle);
        self.commit_route_ref_increment(input.route(), route_ref);
        self.committed.parking.insert_occupied(vehicle, target);
        self.committed.command_cursor = command_cursor;
        if self.admin.migration_journal.is_some() {
            let compiled = self.compiled_route(state.route);
            if let Some(delta) = VehicleDelta::from_state(&state, compiled) {
                let parking = self.parking_binding_delta(vehicle);
                if let Some(journal) = self.admin.migration_journal.as_mut() {
                    journal.record_vehicle_parking_spawned(command_cursor, delta, parking);
                }
            } else if let Some(journal) = self.admin.migration_journal.as_mut() {
                journal.refuse_invalid_vehicle(state.handle().index());
            }
        }
        Ok(ParkedVehicleSpawnRecord { vehicle, target })
    }

    /// 真正移除任意 live lifecycle 状态，同时释放 route 与可选停车 binding。
    ///
    /// # Errors
    ///
    /// 车辆句柄、命令游标耗尽（任何生命周期状态；观测序号耗尽仅限 Active）或
    /// 绑定释放不变量等任一失败族命中时返回相应 [`ParkingError`]（逐变体规范
    /// 清单见该枚举文档）。
    pub fn despawn_vehicle(
        &mut self,
        vehicle: VehicleHandle,
    ) -> Result<VehicleDespawnRecord, ParkingError> {
        let state = self
            .vehicle_state(vehicle)
            .ok_or(ParkingError::StaleVehicle)?;
        let binding = self.committed.parking.binding(vehicle);
        if !self.waiting_state_valid() || !self.conflict_state_valid() {
            return Err(ParkingError::InvariantViolation);
        }
        let valid = matches!(
            (state.status, binding),
            (
                VehicleStatus::Active,
                None | Some(ParkingBinding::Reserved(_))
            ) | (VehicleStatus::Parked, Some(ParkingBinding::Occupied(_)))
                | (VehicleStatus::Completed, None)
        );
        if !valid || binding.is_some_and(|value| !self.resource_matches_binding(vehicle, value)) {
            return Err(ParkingError::InvariantViolation);
        }
        let conflict_release = self.conflict_reservation(vehicle);
        let order_index = self
            .live_rank(vehicle)
            .ok_or(ParkingError::InvariantViolation)?;
        let (command_cursor, sequence) = match state.status {
            VehicleStatus::Active => {
                let (command_cursor, sequence) = self.checked_parking_observation_commit()?;
                (command_cursor, Some(sequence))
            }
            VehicleStatus::Parked | VehicleStatus::Completed => {
                (self.checked_parking_command()?, None)
            }
        };
        let waiting_release_delta =
            WaitingMembershipReleaseDelta::from_state(&state, self.compiled_route(state.route));
        let record = VehicleDespawnRecord {
            vehicle,
            status: state.status,
            parking_binding: binding,
            waiting_release: state.waiting_membership.map(|membership| {
                let traversal = state
                    .maneuver_traversal
                    .expect("validated Waiting member has traversal");
                crate::WaitingMembershipReleaseRecord {
                    waiting_zone: membership.waiting_zone,
                    route_anchor: crate::WaitingRouteAnchor {
                        route: state.route,
                        maneuver_occurrence_index: traversal.maneuver_occurrence_index,
                        hop: membership.release_hop,
                    },
                    admission_sequence: membership.admission_sequence,
                }
            }),
            conflict_release,
        };

        self.unregister_overlap_vehicle(state);
        self.committed
            .handoffs
            .retain(|hold| hold.vehicle != vehicle);
        match binding {
            Some(ParkingBinding::Reserved(_)) => {
                self.committed.parking.cancel_reserved(vehicle);
            }
            Some(ParkingBinding::Occupied(_)) => {
                self.committed.parking.release_occupied(vehicle);
            }
            None => {}
        }
        crate::kernel::conflict::ConflictWrite::new(
            &mut self.committed.conflict,
            &mut self.derived.conflict,
            &mut self.workspace.conflict,
        )
        .release_vehicle(vehicle, self.committed.time_ms);
        self.clear_conflict_eligibility(vehicle);
        self.release_route_ref(state.route);
        if let Some(membership) = state.waiting_membership {
            self.unlink_waiting_member(vehicle, membership);
        }
        self.committed.live_order.remove(order_index);
        if state.status == VehicleStatus::Active {
            self.remove_active_vehicle(vehicle);
        }
        self.derived.live_order_index.invalidate();
        self.derived.spawn_contenders.invalidate();
        self.invalidate_occupancy_source();
        let slot_index = usize::try_from(vehicle.index()).expect("validated vehicle index");
        let mut slot = self.committed.vehicles.slot_mut(slot_index);
        slot.state = None;
        let mut recyclable = false;
        if let Some(next_generation) = slot.generation.checked_add(1) {
            slot.generation = next_generation;
            self.committed.free_vehicles.push(slot_index);
            recyclable = true;
        }
        let generation_after = slot.generation;
        drop(slot);
        self.rebuild_waiting_member_rows();
        self.committed.command_cursor = command_cursor;
        let previous = self.committed.observation_state_sequence;
        self.workspace.committed_check.note_command(
            self.binding.world_generation,
            previous,
            sequence.unwrap_or(previous),
            slot_index,
        );
        if let Some(sequence) = sequence {
            self.committed.observation_state_sequence = sequence;
        }
        if let Some(journal) = self.admin.migration_journal.as_mut() {
            journal.record_vehicle_despawned(
                command_cursor,
                vehicle,
                u32::try_from(order_index).expect("live order index fits u32"),
                recyclable,
                generation_after,
                waiting_release_delta,
            );
        }
        self.workspace.frontier_maintenance.invalidate(vehicle);
        Ok(record)
    }
}

impl TrafficWorld {
    /// 是否已按 exact occurrence/progress/zero-motion 提交 arrival。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn parking_arrived(&self, vehicle: VehicleHandle, target: ParkingTarget) -> bool {
        self.execution.assert_usable();
        self.state.parking_arrived(vehicle, target)
    }

    /// 原子预留显式泊位或虚拟池容量。
    ///
    /// # Errors
    ///
    /// 泊位目标解析或可用性（不存在、已被其它车辆绑定、虚拟池已满）、车辆句柄、
    /// 生命周期状态（`StaleVehicle` / `InvalidVehicleStatus`）、既有停车绑定
    /// （`VehicleAlreadyBound`）、入口 occurrence 锚点匹配与前向可达、横移导致入口不可达（`HandoffConflict`）、等待区遍历
    /// 冲突、准入策略、容量分配、命令游标耗尽或内部不变量等任一失败族命中时
    /// 返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）；失败不改变占用
    /// 状态。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn reserve_parking(
        &mut self,
        vehicle: VehicleHandle,
        input: ReserveParkingTarget,
    ) -> Result<ParkingCommandOutcome<ParkingReserveRecord>, ParkingError> {
        self.execution.assert_usable();
        self.state.reserve_parking(vehicle, input)
    }

    /// 取消 exact reservation；重复取消是 `NotReserved`，不是 no-op。
    ///
    /// # Errors
    ///
    /// 泊位目标解析、车辆状态、exact reservation 缺失、命令游标耗尽或内部不变量
    /// 等任一失败族命中时返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn cancel_parking(
        &mut self,
        vehicle: VehicleHandle,
        target: ParkingTarget,
    ) -> Result<ParkingCancelRecord, ParkingError> {
        self.execution.assert_usable();
        self.state.cancel_parking(vehicle, target)
    }

    /// 把 exact arrived reservation 原子提交为 `Parked + Occupied`。
    ///
    /// # Errors
    ///
    /// 泊位目标解析、车辆与 reservation 状态、冲突/等待区遍历、命令游标或观测
    /// 序号耗尽、内部不变量等任一失败族命中时返回相应 [`ParkingError`]（逐变体
    /// 规范清单见该枚举文档）。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn park_vehicle(
        &mut self,
        vehicle: VehicleHandle,
        target: ParkingTarget,
    ) -> Result<ParkingCommandOutcome<ParkingParkRecord>, ParkingError> {
        self.execution.assert_usable();
        self.state.park_vehicle(vehicle, target)
    }

    /// 从 `Parked + Occupied` 安全插入 exact exit anchor，并原子释放资源。
    ///
    /// # Errors
    ///
    /// 泊位目标与出口 selector 解析（含虚拟池出口锚不属于设施）、车辆状态、准入
    /// 与出口安全、冲突裁决权缺失、等待区遍历/存储跨度、锚点插入与路线引用容量、
    /// 出口物理重叠、派生占用索引重建的分配失败、命令游标或观测序号耗尽、内部
    /// 不变量等任一失败族命中时返回相应 [`ParkingError`]（逐变体规范清单见该
    /// 枚举文档）。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    /// 占用索引过期且执行资源可并行时，命令会在执行作用域里重建索引；这次执行 panic
    /// 会先结算全部已分发任务，再向宿主传播，世界随之失效。
    pub fn leave_parking(
        &mut self,
        vehicle: VehicleHandle,
        input: LeaveParkingTarget,
    ) -> Result<ParkingLeaveRecord, ParkingError> {
        self.command_with_parallel_occupancy(|state| state.leave_parking(vehicle, input))
    }

    /// 在保持完整物理 footprint 的前提下更换 Reserved route/entry payload。
    ///
    /// # Errors
    ///
    /// 重绑目标与入口 selector 解析、车辆与 reservation 状态、冲突遍历、等待区
    /// 遍历/存储跨度、路线与出现记录（含新入口锚可达性）、车身 footprint 一致性、
    /// 准入与裁决、出现记录容量与分配、命令游标耗尽、内部不变量等任一失败族命中
    /// 时返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）；失败保持完整
    /// 物理 footprint 不变。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn rebind_parking_route(
        &mut self,
        vehicle: VehicleHandle,
        input: RebindParkingTarget,
    ) -> Result<ParkingCommandOutcome<ParkingRebindRecord>, ParkingError> {
        self.execution.assert_usable();
        self.command_with_parallel_occupancy(|state| state.rebind_parking_route(vehicle, input))
    }

    /// 直接构造 `Parked + Occupied`；不伪造 reservation 或入口 arrival。
    ///
    /// # Errors
    ///
    /// 泊位目标解析或可用性（不存在、已被绑定、虚拟池已满）、车辆容量、profile/
    /// 路线/进度校验、准入策略、分配、路线引用容量、命令游标耗尽或内部不变量等
    /// 任一失败族命中时返回相应 [`ParkingError`]（逐变体规范清单见该枚举文档）；
    /// 失败不构造任何状态。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn spawn_parked_vehicle(
        &mut self,
        input: ParkedVehicleSpawnInput,
        target: ParkingTarget,
    ) -> Result<ParkedVehicleSpawnRecord, ParkingError> {
        self.execution.assert_usable();
        self.state.spawn_parked_vehicle(input, target)
    }

    /// 真正移除任意 live lifecycle 状态，同时释放 route 与可选停车 binding。
    ///
    /// # Errors
    ///
    /// 车辆句柄、命令游标耗尽（任何生命周期状态；观测序号耗尽仅限 Active）或
    /// 绑定释放不变量等任一失败族命中时返回相应 [`ParkingError`]（逐变体规范
    /// 清单见该枚举文档）。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn despawn_vehicle(
        &mut self,
        vehicle: VehicleHandle,
    ) -> Result<VehicleDespawnRecord, ParkingError> {
        self.execution.assert_usable();
        self.state.despawn_vehicle(vehicle)
    }
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 横移覆盖普通提案并改变了到达判定时，按实际提交的更新顺序重算本拍观察。
    pub(super) fn rebuild_parking_arrivals(
        self,
        updates: &super::motion_updates::MotionUpdates,
        arrivals: &mut super::config::ParkingArrivals,
        next_handoffs: &[super::handoff::execution::ActiveRouteHandoff],
    ) -> Result<(), crate::StepError> {
        // 重建独立从首条内联开始，仅在第二条出现时接管此前的容量。
        let mut spare = match std::mem::take(arrivals) {
            super::config::ParkingArrivals::Many(mut rows) => {
                rows.clear();
                rows
            }
            _ => Vec::new(),
        };
        for (index, slot) in updates.slot_indices().enumerate() {
            let Some(binding) = self.committed.parking.bindings.get(slot) else {
                continue;
            };
            let Some(ParkingBinding::Reserved(r)) = binding.binding else {
                continue;
            };
            let (_, next) = updates.get(index, &self.committed.vehicles);
            if next.handle.index() as usize != slot
                || next.handle.generation() != binding.generation
                || !self.parking_arrived_for(next, r)
                || next_handoffs.iter().any(|h| h.vehicle == next.handle)
            {
                continue;
            }
            let previous = self
                .vehicle_state(next.handle)
                .ok_or(crate::StepError::ParkingInvariantViolation)?;
            if !self.parking_arrived_for(previous, r)
                || self
                    .committed
                    .handoffs
                    .iter()
                    .any(|h| h.vehicle == next.handle)
            {
                super::tick::push_parking_arrival(
                    arrivals,
                    ParkingArrivalObservation {
                        vehicle: next.handle,
                        target: r.target(),
                    },
                    self.binding.world_id,
                    Some(&mut spare),
                )?;
            }
        }
        Ok(())
    }

    /// 校验锚点边位于路线的指定出现记录位置。
    pub(crate) fn validate_anchor_on_route(
        self,
        route: RouteHandle,
        occurrence: u32,
        anchor_edge: LaneEdgeOrdinal,
    ) -> Result<usize, ParkingError> {
        let edges = self.route_edges(route).ok_or(ParkingError::UnknownRoute)?;
        let index =
            usize::try_from(occurrence).map_err(|_| ParkingError::RouteOccurrenceOutOfRange)?;
        let edge = edges
            .get(index)
            .copied()
            .ok_or(ParkingError::RouteOccurrenceOutOfRange)?;
        if edge != anchor_edge {
            return Err(ParkingError::RouteOccurrenceAnchorMismatch);
        }
        Ok(index)
    }

    /// 校验入口锚点相对当前 cursor 前向可达。
    pub(crate) fn validate_forward_reachable(
        self,
        state: VehicleState,
        entry_occurrence: u32,
        entry_progress_mm: u32,
    ) -> Result<(), ParkingError> {
        let reachable = parking_entry_forward_reachable(
            state.route_edge_index,
            state.progress_mm,
            entry_occurrence,
            entry_progress_mm,
        );
        reachable
            .then_some(())
            .ok_or(ParkingError::EntryNotForwardReachable)
    }

    /// 核对 committed 资源计数与车辆 binding 一致。
    pub(crate) fn resource_matches_binding(
        self,
        vehicle: VehicleHandle,
        binding: ParkingBinding,
    ) -> bool {
        match binding {
            ParkingBinding::Reserved(reservation) => match reservation.target() {
                ParkingTarget::ExplicitSpace(space) => {
                    self.committed.parking.explicit_state(space)
                        == Some(ParkingSpaceState::Reserved(vehicle))
                }
                ParkingTarget::VirtualPool(facility) => self
                    .committed
                    .parking
                    .virtual_state(facility)
                    .is_some_and(|state| state.reserved_count > 0),
            },
            ParkingBinding::Occupied(target) => match target {
                ParkingTarget::ExplicitSpace(space) => {
                    self.committed.parking.explicit_state(space)
                        == Some(ParkingSpaceState::Occupied(vehicle))
                }
                ParkingTarget::VirtualPool(facility) => self
                    .committed
                    .parking
                    .virtual_state(facility)
                    .is_some_and(|state| state.occupied_count > 0),
            },
        }
    }

    /// 解析 reservation 的入口锚点（边与 progress_mm）。
    pub(crate) fn reservation_anchor(
        self,
        reservation: ParkingReservation,
    ) -> Option<(LaneEdgeOrdinal, u32)> {
        match reservation.target() {
            ParkingTarget::ExplicitSpace(space) => self
                .binding
                .revision
                .traffic()
                .relations()
                .parking_space(space)
                .map(|view| view.entry()),
            ParkingTarget::VirtualPool(facility) => {
                let selector = reservation.virtual_entry_selector()?;
                let view = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .parking_facility(facility)?;
                let anchor = view.virtual_entries().get(selector.index())?;
                Some((anchor.lane_edge(), anchor.progress_mm()))
            }
        }
    }

    /// 判定该状态是否已满足 exact 停车到达。
    pub(crate) fn parking_arrived_for(
        self,
        state: VehicleState,
        reservation: ParkingReservation,
    ) -> bool {
        let Some((_, entry_progress_mm)) = self.reservation_anchor(reservation) else {
            return false;
        };
        exact_parking_arrival(state, reservation, entry_progress_mm)
    }

    /// snapshot/cutover 共用的闭合状态矩阵与 reservation 语义复核。
    pub(crate) fn parking_state_valid(self, vehicle: VehicleHandle) -> bool {
        let Some(state) = self.vehicle_state(vehicle) else {
            return false;
        };
        let binding = self.committed.parking.binding(vehicle);
        self.parking_state_valid_with_binding(vehicle, &state, binding)
    }

    /// 校验同一拍初视图已读取的车辆与 binding；不缓存或省略资源、路线和可达性检查。
    pub(crate) fn parking_state_valid_with_binding(
        self,
        vehicle: VehicleHandle,
        state: &VehicleState,
        binding: Option<ParkingBinding>,
    ) -> bool {
        if !matches!(
            (state.status, binding),
            (
                VehicleStatus::Active,
                None | Some(ParkingBinding::Reserved(_))
            ) | (VehicleStatus::Parked, Some(ParkingBinding::Occupied(_)))
                | (VehicleStatus::Completed, None)
        ) {
            return false;
        }
        let Some(binding) = binding else {
            return true;
        };
        if !self.resource_matches_binding(vehicle, binding) {
            return false;
        }
        let ParkingBinding::Reserved(reservation) = binding else {
            return true;
        };
        if reservation.route() != state.route {
            return false;
        }
        let Some((edge, progress_mm)) = self.reservation_anchor(reservation) else {
            return false;
        };
        if self
            .validate_anchor_on_route(
                reservation.route(),
                reservation.entry_route_occurrence(),
                edge,
            )
            .is_err()
        {
            return false;
        }
        if self
            .validate_waiting_parking_anchor(
                reservation.route(),
                reservation.entry_route_occurrence(),
            )
            .is_err()
        {
            return false;
        }
        self.validate_forward_reachable(*state, reservation.entry_route_occurrence(), progress_mm)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use laneflow_static_contract::{ParticipantClassOrdinal, VehicleProfileOrdinal};

    use super::*;

    fn binding_reuse_world(
        virtual_pool: bool,
    ) -> (TrafficWorld, VehicleHandle, ReserveParkingTarget) {
        use crate::admin::cutover_migration::tests::{
            ParkingRevisionShape, compiled_parking_revision,
        };
        let shape = if virtual_pool {
            ParkingRevisionShape::Facility {
                capacity: 2,
                entry_progress_m: 20.0,
            }
        } else {
            // 既有 fixture 中的 WrongKind 是相同单边上的显式泊位。
            ParkingRevisionShape::WrongKind
        };
        let revision = compiled_parking_revision(shape);
        let (mut world, route) = parking_test_world(revision, 1, 0);
        let vehicle = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    19_000,
                    0,
                )
                .with_open_entrance(),
            )
            .unwrap();
        let target = if virtual_pool {
            ReserveParkingTarget::VirtualPool {
                facility: ParkingFacilityOrdinal::from_raw(0),
                entry_anchor: VirtualEntryAnchorSelector::from_raw(0),
                entry_route_occurrence: 0,
            }
        } else {
            ReserveParkingTarget::ExplicitSpace {
                space: ParkingSpaceOrdinal::from_raw(0),
                entry_route_occurrence: 0,
            }
        };
        (world, vehicle, target)
    }

    fn parking_test_world(
        revision: std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
        workers: u32,
        world_id: u64,
    ) -> (TrafficWorld, RouteHandle) {
        let origin = *revision.canonical_origin();
        let mut world = TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config: crate::WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 4,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::new(workers).unwrap()),
            source: crate::CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://parking-binding-reuse",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .unwrap(),
            },
            world_id: WorldId::new(world_id),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .unwrap();
        let route = world
            .register_route(crate::RouteRegisterInput::new(vec![
                LaneEdgeOrdinal::from_raw(0),
            ]))
            .unwrap();
        (world, route)
    }

    fn simultaneous_arrivals(workers: u32) -> TrafficWorld {
        use crate::admin::cutover_migration::tests::{
            ParkingRevisionShape, compiled_parking_revision_with_entries,
        };
        let revision = compiled_parking_revision_with_entries(
            ParkingRevisionShape::Facility {
                capacity: 4,
                entry_progress_m: 20.0,
            },
            &[40.0, 60.0],
        );
        let (mut world, route) = parking_test_world(revision, workers, 706_321);
        // 生成顺序与道路位置不同，以便观察到按道路排序的错误。
        for index in [1, 2, 0] {
            let vehicle = world
                .spawn_vehicle(
                    crate::VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        0,
                        (index + 1) * 20_000 - 1,
                        10_000,
                    )
                    .with_open_entrance(),
                )
                .unwrap();
            world
                .reserve_parking(
                    vehicle,
                    ReserveParkingTarget::VirtualPool {
                        facility: ParkingFacilityOrdinal::from_raw(0),
                        entry_anchor: VirtualEntryAnchorSelector::from_raw(index),
                        entry_route_occurrence: 0,
                    },
                )
                .unwrap();
        }
        world
    }

    #[test]
    fn second_parking_arrival_growth_precedes_later_motion_failure_and_retries() {
        use crate::kernel::tick::{
            fail_motion_arrival_reserve, force_motion_dispatch, inject_motion_nonfinite,
        };
        let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
        let _force = force_motion_dispatch();
        let mut fresh = simultaneous_arrivals(1);
        let expected = fresh.step(crate::TickInput::new(100)).unwrap();
        let expected_snapshot = fresh.capture_snapshot().unwrap();
        let handles: Vec<_> = expected
            .parking_arrivals()
            .iter()
            .map(|row| row.vehicle)
            .collect();
        assert_eq!(handles.len(), 3);
        assert_eq!(handles, fresh.live_vehicles());
        for workers in [1, 4] {
            let mut world = simultaneous_arrivals(workers);
            let before = world.capture_snapshot().unwrap();
            let id = world.state.binding.world_id;
            {
                let _allocation = fail_motion_arrival_reserve(id);
                let _later = inject_motion_nonfinite(id, &[2]);
                assert_eq!(
                    world.step(crate::TickInput::new(100)),
                    Err(crate::StepError::ParkingObservationAllocFailed)
                );
            }
            assert_eq!(world.capture_snapshot().unwrap(), before);
            let retry = world.step(crate::TickInput::new(100)).unwrap();
            assert_eq!(retry, expected);
            assert_eq!(world.capture_snapshot().unwrap(), expected_snapshot);
        }
    }

    #[test]
    fn parking_arrival_rebuild_reuses_capacity_and_drops_unused_storage() {
        use crate::kernel::config::ParkingArrivals;
        use crate::kernel::motion_updates::MotionUpdates;
        use crate::kernel::tick::{fail_motion_arrival_reserve, push_parking_arrival};
        let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
        let world = simultaneous_arrivals(1);
        let view = world.state.read_view();
        let id = view.binding.world_id;
        let mut rows = Vec::new();
        for &vehicle in world.live_vehicles() {
            let mut next = world.vehicle(vehicle).unwrap();
            next.progress_mm += 1;
            next.speed_mm_s = 0;
            rows.push((vehicle.index() as usize, next));
        }
        let updates = |rows: &[_]| MotionUpdates::from_states(rows, &view.committed.vehicles);
        let mut arrivals = ParkingArrivals::Empty;
        let all = updates(&rows);
        view.rebuild_parking_arrivals(&all, &mut arrivals, &[])
            .unwrap();
        let expected = arrivals.as_slice().to_vec();
        assert_eq!(expected.len(), 3);
        let _guard = fail_motion_arrival_reserve(id);
        let original = arrivals.as_slice().as_ptr();
        view.rebuild_parking_arrivals(&all, &mut arrivals, &[])
            .unwrap();
        assert_eq!(arrivals.as_slice(), expected);
        assert_eq!(arrivals.as_slice().as_ptr(), original);

        // 填满剩余空间只允许最后一次追加触发故障。
        let ParkingArrivals::Many(storage) = &arrivals else {
            panic!("multiple arrivals")
        };
        let capacity = storage.capacity();
        while arrivals.as_slice().len() < capacity {
            push_parking_arrival(&mut arrivals, expected[0], id, None).unwrap();
        }
        assert_eq!(
            push_parking_arrival(&mut arrivals, expected[0], id, None),
            Err(crate::StepError::ParkingObservationAllocFailed)
        );
        assert_eq!(arrivals.as_slice().len(), capacity);

        view.rebuild_parking_arrivals(&updates(&rows[..1]), &mut arrivals, &[])
            .unwrap();
        assert!(matches!(arrivals, ParkingArrivals::One(_)));
        assert_eq!(arrivals.as_slice(), &expected[..1]);
        assert_eq!(
            push_parking_arrival(&mut arrivals, expected[1], id, None),
            Err(crate::StepError::ParkingObservationAllocFailed)
        );
        assert_eq!(arrivals.as_slice(), &expected[..1]);
        arrivals = ParkingArrivals::Many(expected);
        view.rebuild_parking_arrivals(&updates(&[]), &mut arrivals, &[])
            .unwrap();
        assert!(matches!(arrivals, ParkingArrivals::Empty));
        #[cfg(target_pointer_width = "64")]
        assert!(std::mem::size_of::<crate::StepOutcome>() <= 40);
    }

    #[test]
    fn rebuilding_arrivals_visits_the_reserved_row_after_an_ordinary_completion() {
        let (mut world, first, target) = binding_reuse_world(true);
        let mut first = world.vehicle(first).unwrap();
        let arriving = world
            .spawn_vehicle(crate::VehicleSpawnInput::new(
                first.profile,
                first.route,
                0,
                6_000,
                0,
            ))
            .unwrap();
        world.reserve_parking(arriving, target).unwrap();
        let mut arriving = world.vehicle(arriving).unwrap();
        let view = world.state.read_view();
        first.progress_mm = view.binding.revision.traffic().lane_lengths_millimetres()[0];
        first.status = VehicleStatus::Completed;
        arriving.progress_mm = 20_000;
        let updates = crate::kernel::motion_updates::MotionUpdates::from_states(
            &[
                (first.handle.index() as usize, first),
                (arriving.handle.index() as usize, arriving),
            ],
            &view.committed.vehicles,
        );
        assert_eq!((updates.len(), updates.active_len()), (2, 1));
        let mut arrivals = crate::kernel::config::ParkingArrivals::Empty;
        view.rebuild_parking_arrivals(&updates, &mut arrivals, &[])
            .unwrap();
        assert_eq!(
            arrivals.as_slice(),
            [ParkingArrivalObservation {
                vehicle: arriving.handle,
                target: target.target()
            }]
        );
    }

    #[test]
    fn binding_reuse_observes_reserve_and_cancel_between_ticks() {
        for virtual_pool in [false, true] {
            let (mut world, vehicle, target) = binding_reuse_world(virtual_pool);
            for tick in 0..72 {
                if tick == 2 {
                    world.reserve_parking(vehicle, target).unwrap();
                } else if tick == 62 {
                    assert!(world.parking_arrived(vehicle, target.target()));
                    world.cancel_parking(vehicle, target.target()).unwrap();
                }
                world.state.rebuild_occupancy_index().unwrap();
                let state = world.vehicle(vehicle).unwrap();
                // 独立预览自行读取当前 binding，正式 step 则在校验后复用拍初读取。
                let expected = world
                    .state
                    .read_view()
                    .advance_active_vehicle_with_waiting_stop(state, 0.1, None, None)
                    .unwrap();
                world.step(crate::TickInput::new(100)).unwrap();
                assert_eq!(world.vehicle(vehicle), Some(expected));
            }
            assert_eq!(world.parking_binding(vehicle), None);
            assert!(world.vehicle(vehicle).unwrap().progress_mm > 20_000);
        }
    }

    #[test]
    fn binding_reuse_preserves_parking_validation_and_atomic_failure() {
        for virtual_pool in [false, true] {
            let (mut world, vehicle, target) = binding_reuse_world(virtual_pool);
            world.reserve_parking(vehicle, target).unwrap();
            let original = world.state.committed.parking.binding(vehicle).unwrap();
            let ParkingBinding::Reserved(reservation) = original else {
                panic!("reserved fixture");
            };
            let before = world.capture_snapshot().unwrap();
            let invalid = [
                ParkingBinding::Occupied(target.target()),
                ParkingBinding::Reserved(ParkingReservation::new(
                    target.target(),
                    RouteHandle::new(3, 17),
                    reservation.entry_route_occurrence(),
                    reservation.virtual_entry_selector(),
                )),
                ParkingBinding::Reserved(ParkingReservation::new(
                    target.target(),
                    reservation.route(),
                    1,
                    reservation.virtual_entry_selector(),
                )),
            ];
            for binding in invalid {
                overwrite_binding(&mut world.state.committed.parking, vehicle, binding);
                assert!(!world.state.parking_state_valid(vehicle));
                assert_eq!(
                    world.step(crate::TickInput::new(100)),
                    Err(crate::StepError::ParkingInvariantViolation)
                );
                assert_eq!(
                    world.state.committed.parking.binding(vehicle),
                    Some(binding)
                );
                overwrite_binding(&mut world.state.committed.parking, vehicle, original);
                assert_eq!(world.capture_snapshot().unwrap(), before);
                assert!(world.latest_transition_events().is_empty());
            }
            // 修复损坏输入后，失败工作区不污染下一次正常提交。
            world.step(crate::TickInput::new(100)).unwrap();
            assert!(world.state.parking_state_valid(vehicle));
        }
    }

    fn arrival_fixture() -> (VehicleState, ParkingReservation) {
        let vehicle = VehicleHandle::new(3, 7);
        let route = RouteHandle::new(5, 11);
        (
            VehicleState {
                handle: vehicle,
                profile: VehicleProfileOrdinal::from_raw(2),
                class: ParticipantClassOrdinal::from_raw(4),
                route,
                route_edge_index: 6,
                progress_mm: 20_000,
                carry_um: 0,
                speed_mm_s: 0,
                length_mm: 4_500,
                status: VehicleStatus::Active,
                maneuver_traversal: None,
                waiting_membership: None,
            },
            ParkingReservation::new(
                ParkingTarget::VirtualPool(ParkingFacilityOrdinal::from_raw(1)),
                route,
                6,
                Some(VirtualEntryAnchorSelector::from_raw(2)),
            ),
        )
    }

    #[test]
    fn arrival_requires_every_exact_committed_field() {
        let (base, reservation) = arrival_fixture();
        for carry_um in [0, 1, 999] {
            assert!(exact_parking_arrival(
                VehicleState { carry_um, ..base },
                reservation,
                20_000
            ));
        }

        let counterexamples = [
            VehicleState {
                route: RouteHandle::new(6, 11),
                ..base
            },
            VehicleState {
                route_edge_index: 5,
                ..base
            },
            VehicleState {
                progress_mm: 20_001,
                ..base
            },
            VehicleState {
                speed_mm_s: 1,
                ..base
            },
            VehicleState {
                progress_mm: 19_999,
                carry_um: 999,
                ..base
            },
            VehicleState {
                status: VehicleStatus::Parked,
                ..base
            },
        ];
        for state in counterexamples {
            assert!(!exact_parking_arrival(state, reservation, 20_000));
        }
        assert_ne!(
            reservation.target(),
            ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0))
        );
    }

    #[test]
    fn forward_reachability_compares_occurrence_and_millimetres() {
        assert!(parking_entry_forward_reachable(3, 20_000, 3, 20_000));
        assert!(parking_entry_forward_reachable(3, 20_000, 3, 20_001));
        assert!(parking_entry_forward_reachable(3, 20_000, 4, 0));
        assert!(!parking_entry_forward_reachable(3, 20_000, 2, 99_999));
        assert!(!parking_entry_forward_reachable(3, 20_000, 3, 19_999));
    }

    #[test]
    fn parking_commands_use_the_committed_millimetre_and_keep_overshoot_atomic() {
        for virtual_pool in [false, true] {
            for (progress_mm, speed_mm_s, carry_um) in [
                (19_999, 0, 999),
                (20_000, 0, 1),
                (20_000, 0, 999),
                (20_000, 1, 999),
                (20_001, 0, 0),
            ] {
                let (mut world, vehicle, target) = binding_reuse_world(virtual_pool);
                {
                    let mut slot = world
                        .state
                        .committed
                        .vehicles
                        .slot_mut(vehicle.index() as usize);
                    let state = slot.state.as_mut().unwrap();
                    state.progress_mm = progress_mm;
                    state.speed_mm_s = speed_mm_s;
                    state.carry_um = carry_um;
                }
                world.state.invalidate_occupancy_source();
                world.state.rebuild_occupancy_index().unwrap();
                if progress_mm > 20_000 {
                    let before = world.capture_snapshot().unwrap();
                    assert_eq!(
                        world.reserve_parking(vehicle, target),
                        Err(ParkingError::EntryNotForwardReachable)
                    );
                    assert_eq!(world.capture_snapshot().unwrap(), before);
                    continue;
                }
                world.reserve_parking(vehicle, target).unwrap();
                assert_eq!(world.vehicle(vehicle).unwrap().carry_um(), carry_um);
                assert_eq!(
                    world.parking_arrived(vehicle, target.target()),
                    progress_mm == 20_000 && speed_mm_s == 0
                );
                if progress_mm < 20_000 || speed_mm_s > 0 {
                    let before = world.capture_snapshot().unwrap();
                    assert_eq!(
                        world.park_vehicle(vehicle, target.target()),
                        Err(ParkingError::NotArrived)
                    );
                    assert_eq!(world.capture_snapshot().unwrap(), before);
                } else {
                    let bytes = crate::encode_lfrs(&world.capture_snapshot().unwrap());
                    let restored = crate::restore_lfrs(
                        &bytes,
                        world.revision(),
                        world.profiles().profile_set().clone(),
                        world.committed_source().clone(),
                        world.config(),
                        world.execution_config(),
                        crate::SnapshotRestoreLimits::new(1_048_576, 1_024),
                    )
                    .unwrap();
                    let loaded = restored.world();
                    let restored_vehicle = loaded.live_vehicles()[0];
                    assert_eq!(
                        loaded.vehicle(restored_vehicle).unwrap().carry_um(),
                        carry_um
                    );
                    assert!(loaded.parking_arrived(restored_vehicle, target.target()));
                    world.park_vehicle(vehicle, target.target()).unwrap();
                    let state = world.vehicle(vehicle).unwrap();
                    assert_eq!(state.status(), VehicleStatus::Parked);
                    assert_eq!(state.carry_um(), 0);
                }
            }
        }
    }

    fn overwrite_binding(
        parking: &mut ParkingRuntimeState,
        vehicle: VehicleHandle,
        binding: ParkingBinding,
    ) {
        let index = usize::try_from(vehicle.index()).expect("vehicle index");
        let slot = &mut parking.bindings[index];
        slot.generation = vehicle.generation();
        slot.binding = Some(binding);
    }

    #[test]
    fn declared_virtual_capacity_is_not_a_runtime_storage_axis() {
        let narrow = ParkingRuntimeState::new(3, 2, 4);
        let more_facilities = ParkingRuntimeState::new(3, 8, 4);
        assert_eq!(narrow.explicit.len(), 3);
        assert_eq!(narrow.virtual_pools.len(), 2);
        assert_eq!(narrow.binding_slot_len(), 4);
        assert_eq!(
            more_facilities.binding_slot_len(),
            narrow.binding_slot_len()
        );
        assert_eq!(
            narrow.bindings.capacity(),
            more_facilities.bindings.capacity()
        );
        assert!(narrow.bindings.iter().all(|slot| slot.binding.is_none()));
        let wider = ParkingRuntimeState::new(3, 2, 32);
        assert!(wider.binding_slot_len() > narrow.binding_slot_len());
        assert!(wider.retained_logical_bytes() > narrow.retained_logical_bytes());
    }

    #[test]
    fn binding_queries_do_not_allocate_and_generations_do_not_alias() {
        let mut state = ParkingRuntimeState::try_new(1, 0, 1).expect("state");
        let space = ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0));
        let current = VehicleHandle::new(0, 4);
        let stale = VehicleHandle::new(0, 3);
        let len = state.binding_slot_len();
        let capacity = state.bindings.capacity();
        assert_eq!(state.binding(VehicleHandle::new(9, 1)), None);
        assert_eq!(state.binding(stale), None);
        assert_eq!(state.binding_slot_len(), len);
        assert_eq!(state.bindings.capacity(), capacity);

        state.try_reserve_binding_slot(0).expect("in range");
        state.insert_occupied(current, space);
        assert_eq!(state.binding(stale), None);
        assert_eq!(
            state.binding(current),
            Some(ParkingBinding::Occupied(space))
        );
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.release_occupied(stale);
        }));
        assert!(panicked.is_err());
        assert_eq!(
            state.binding(current),
            Some(ParkingBinding::Occupied(space))
        );
        assert_eq!(
            state.explicit_state(ParkingSpaceOrdinal::from_raw(0)),
            Some(ParkingSpaceState::Occupied(current))
        );
    }

    #[test]
    fn binding_slot_growth_failure_preserves_existing_state() {
        let mut state = ParkingRuntimeState::try_new(1, 0, 1).expect("state");
        let space = ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0));
        let vehicle = VehicleHandle::new(0, 1);
        state.insert_occupied(vehicle, space);
        let len = state.binding_slot_len();
        let capacity = state.bindings.capacity();
        assert!(state.try_reserve_binding_slot(usize::MAX).is_err());
        assert_eq!(state.binding_slot_len(), len);
        assert_eq!(state.bindings.capacity(), capacity);
        assert_eq!(
            state.binding(vehicle),
            Some(ParkingBinding::Occupied(space))
        );
        assert_eq!(
            state.explicit_state(ParkingSpaceOrdinal::from_raw(0)),
            Some(ParkingSpaceState::Occupied(vehicle))
        );
    }

    #[test]
    fn high_vehicle_index_reserves_only_when_a_binding_is_written() {
        let (mut world, route, target) = explicit_parking_world(1);
        let first = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    19_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("first vehicle");
        world.despawn_vehicle(first).expect("clear the only slot");
        let index = usize::try_from(first.index()).expect("index");
        world.state.committed.vehicles.slot_mut(index).generation = u32::MAX;
        world.state.committed.free_vehicles.clear();

        let active = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    19_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("high index active vehicle");
        assert_eq!(active.index(), 1);
        assert_eq!(world.state.committed.parking.binding_slot_len(), 1);
        assert_eq!(world.parking_binding(active), None);
        world.reserve_parking(active, target).expect("reserve");
        assert_eq!(world.state.committed.parking.binding_slot_len(), 2);
        assert_eq!(
            world
                .parking_binding(active)
                .map(|binding| binding.target()),
            Some(target.target())
        );
    }

    #[test]
    fn reused_slot_keeps_the_new_binding_hidden_from_the_old_handle() {
        let (mut world, route, target) = explicit_parking_world(1);
        let space = ParkingSpaceOrdinal::from_raw(0);
        let old = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    19_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("old vehicle");
        world.reserve_parking(old, target).expect("reserve old");
        world.despawn_vehicle(old).expect("despawn old");
        assert_eq!(world.state.committed.parking.binding(old), None);
        assert_eq!(
            world.parking_space_state(space),
            Some(ParkingSpaceState::Vacant)
        );

        let new = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    19_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("reused slot");
        assert_eq!(new.index(), old.index());
        assert_ne!(new.generation(), old.generation());
        world.reserve_parking(new, target).expect("reserve new");
        assert_eq!(world.state.committed.parking.binding(old), None);
        assert_eq!(world.parking_binding(old), None);
        assert_eq!(
            world.cancel_parking(old, target.target()),
            Err(crate::ParkingError::StaleVehicle)
        );
        assert_eq!(
            world.parking_binding(new).map(|binding| binding.target()),
            Some(target.target())
        );
        assert_eq!(
            world.parking_space_state(space),
            Some(ParkingSpaceState::Reserved(new))
        );
    }

    fn explicit_parking_world(
        vehicle_capacity: u32,
    ) -> (TrafficWorld, RouteHandle, ReserveParkingTarget) {
        use crate::admin::cutover_migration::tests::{
            ParkingRevisionShape, compiled_parking_revision,
        };
        let revision = compiled_parking_revision(ParkingRevisionShape::WrongKind);
        let origin = *revision.canonical_origin();
        let mut world = TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config: crate::WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: crate::CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://parking-binding-slots",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .unwrap(),
            },
            world_id: WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .unwrap();
        let route = world
            .register_route(crate::RouteRegisterInput::new(vec![
                LaneEdgeOrdinal::from_raw(0),
            ]))
            .unwrap();
        let target = ReserveParkingTarget::ExplicitSpace {
            space: ParkingSpaceOrdinal::from_raw(0),
            entry_route_occurrence: 0,
        };
        (world, route, target)
    }
}
