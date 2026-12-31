//! 固定步进接收的交接申请和已提交的车辆组合预约。

use laneflow_static_contract::{CanonicalFrameOrdinal, LaneEdgeOrdinal, NetworkRevisionId};
use laneflow_static_network::{
    BoundedDistance, SharedNetworkRevision, StationAddress, StationCandidates,
    vehicle::{
        BodyEnvelope, GeometryWorkLimits, HandoffFootprint, HandoffLaneSide, HandoffQuery,
        HandoffStationRange, HandoffSweepPlan, HandoffWindow, PoseBounds,
    },
};
use std::sync::Arc;

use super::{
    CursorRun, HandoffRouteRef, LocatedTrajectory, RouteHandoffSpeedPlan, RouteHandoffTrial,
    sample::LocatedSample,
};
use crate::{
    DownstreamInterval, RouteHandle, StepError, StepOutcome, TickInput, TrafficWorld,
    VehicleHandle, VehicleState, VehicleStatus,
    kernel::{
        conflict::intervals_conflict,
        conflict_tick::StackMember,
        motion_updates::MotionUpdates,
        phase::{StepReadView, StepWorkspace},
        tables::CompiledRoute,
    },
};

/// 本拍申请在已登记的路线出现上进行横移。身份和起始前杠必须匹配拍初状态。
#[derive(Clone, Copy, Debug)]
pub struct RouteHandoffRequest {
    /// 车辆完整句柄。
    pub vehicle: VehicleHandle,
    /// 车辆本次行驶的已登记路线。
    pub route: RouteHandle,
    /// 窗口所属修订。
    pub revision: NetworkRevisionId,
    /// 已登记窗口的源出现下标。
    pub source_index: u32,
    /// 用于整车投影的数值递增站位窗口，单位毫米。
    pub station_window_mm: [u64; 2],
    /// 沿行驶方向的后轴起止站位，单位毫米。
    pub rear_stations_mm: [u64; 2],
    /// 转向速率求证采用的最高后轴速度，单位米每秒。
    pub speed_m_s: f64,
    /// 轮迹和扫过的逻辑预算。
    pub limits: GeometryWorkLimits,
}

/// 已提交候选的行程与前杠交接阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteHandoffProgress {
    /// 此车路线中的源出现。
    pub source_index: u32,
    /// 从候选起点累计走完的整数毫米，拍间积分保留余数。
    pub rear_travel_mm: u64,
    /// 前杠中点是否已跨入目标路线。
    pub front_handed_off: bool,
    /// 组合预约首次实际进入的刻度。
    pub acquired_tick: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ActiveRouteHandoff {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) source_index: u32,
    pub(crate) trajectory_version: u16,
    pub(crate) station_window_mm: [u64; 2],
    pub(crate) rear_stations_mm: [u64; 2],
    pub(crate) admitted_speed_bits: u64,
    pub(crate) tracks: u32,
    pub(crate) sweep: u32,
    pub(crate) rear_travel_um: u64,
    pub(crate) front_handed_off: bool,
    pub(crate) acquired_tick: u64,
    pub(crate) protections: Vec<HandoffProtection>,
}

impl ActiveRouteHandoff {
    /// 复制除保护区外的全部字段；保护区由调用方写入，复用记录槽已有的容量。
    fn assign_scalars(&mut self, source: &Self) {
        self.vehicle = source.vehicle;
        self.source_index = source.source_index;
        self.trajectory_version = source.trajectory_version;
        self.station_window_mm = source.station_window_mm;
        self.rear_stations_mm = source.rear_stations_mm;
        self.admitted_speed_bits = source.admitted_speed_bits;
        self.tracks = source.tracks;
        self.sweep = source.sweep;
        self.rear_travel_um = source.rear_travel_um;
        self.front_handed_off = source.front_handed_off;
        self.acquired_tick = source.acquired_tick;
    }
}

/// 跨拍复用的横移暂存。两份提交缓冲交替使用；上一拍提交的记录退役后留作记录槽，
/// 续行时把新状态写入槽内，保护区沿用槽已有的容量，稳态不再逐拍分配。
#[derive(Default)]
pub(crate) struct HandoffBuffers {
    /// 下一拍的提交缓冲，空而保留容量。
    pub(crate) next: Vec<ActiveRouteHandoff>,
    pub(crate) next_plans: Vec<Arc<PreparedRouteHandoff>>,
    pub(crate) slots: HandoffSlots,
}

/// 续行使用的记录槽与暂存。
#[derive(Default)]
pub(crate) struct HandoffSlots {
    /// 退役的记录槽。
    pub(crate) pool: Vec<ActiveRouteHandoff>,
    /// 本拍物理保护区的暂存。
    pub(crate) protections: Vec<HandoffProtection>,
}

impl HandoffSlots {
    /// 暂存前一次性预留槽池容量。每项候选至多产生一个记录槽：暂存中归还的槽与失败
    /// 清理回收的本拍记录合计不超过 `committed + granted`；提交时另有 `committed` 条
    /// 已提交记录退役。预留后，暂存归还、失败回收与 P7 退役都只移动元素。
    fn reserve(&mut self, committed: usize, granted: usize) -> Result<(), StepError> {
        let additional = committed
            .checked_mul(2)
            .and_then(|n| n.checked_add(granted))
            .ok_or(StepError::VehicleStorageAllocFailed)?;
        self.pool
            .try_reserve(additional)
            .map_err(|_| StepError::VehicleStorageAllocFailed)
    }
}

impl std::fmt::Debug for HandoffBuffers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandoffBuffers")
            .field("next", &self.next.capacity())
            .field("next_plans", &self.next_plans.capacity())
            .field("pool", &self.slots.pool.len())
            .field("protections", &self.slots.protections.capacity())
            .finish()
    }
}

impl HandoffBuffers {
    /// 退役一份提交缓冲：记录移入槽池，缓冲清空后留作下一拍使用。槽池容量已由
    /// [`HandoffSlots::reserve`] 在暂存前预留，这里只移动、不分配；P7 和失败清理均调用它。
    pub(crate) fn recycle(
        &mut self,
        mut handoffs: Vec<ActiveRouteHandoff>,
        mut plans: Vec<Arc<PreparedRouteHandoff>>,
    ) {
        let pool = &mut self.slots.pool;
        debug_assert!(
            pool.capacity() - pool.len() >= handoffs.len(),
            "handoff slot pool must be reserved before commit or cleanup"
        );
        pool.append(&mut handoffs);
        plans.clear();
        self.next = handoffs;
        self.next_plans = plans;
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let records = |v: &Vec<ActiveRouteHandoff>| {
            crate::kernel::state::vec_bytes(v)
                + v.iter()
                    .map(|r| crate::kernel::state::vec_bytes(&r.protections))
                    .sum::<u64>()
        };
        records(&self.next)
            + records(&self.slots.pool)
            + crate::kernel::state::vec_bytes(&self.next_plans)
            + crate::kernel::state::vec_bytes(&self.slots.protections)
    }
}

/// 每个角色按物理边的稳定身份顺序保存规范半开区间。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HandoffProtection {
    pub(crate) role: u8,
    pub(crate) edge: LaneEdgeOrdinal,
    pub(crate) start_mm: u32,
    pub(crate) end_mm: u32,
}

/// 按原候选重建轨迹、源侧连续分段、目标末段与速度计划，不写入快照。
pub(crate) struct PreparedRouteHandoff {
    vehicle: VehicleHandle,
    route: RouteHandle,
    profile: laneflow_static_contract::VehicleProfileOrdinal,
    source_index: u32,
    admitted_speed_bits: u64,
    limits: GeometryWorkLimits,
    acquired_tick: u64,
    query: HandoffQuery,
    window: HandoffWindow,
    body: BodyEnvelope,
    runs: [std::ops::Range<usize>; 2],
    terminal_front: (u32, u32),
    sweep: Arc<HandoffSweepPlan>,
    full_target: StationAddress,
    clearance_um: u64,
    plan: RouteHandoffSpeedPlan,
}

impl PreparedRouteHandoff {
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        (std::mem::size_of::<Self>()
            + std::mem::size_of::<HandoffSweepPlan>()
            + self.sweep.retained_bytes()) as u64
            + crate::kernel::state::vec_bytes(&self.plan.windows)
    }
    fn prepare(
        record: &ActiveRouteHandoff,
        route: HandoffRouteRef<'_>,
        trial: &RouteHandoffTrial,
        profile: laneflow_static_network::VehicleProfileView,
        vehicle: VehicleState,
        config: &super::HandoffDrivingConfig,
        dt: u32,
    ) -> Option<(Self, [Option<StationCandidates>; 2])> {
        let preview = route
            .preview(
                record.source_index,
                trial,
                profile,
                super::Admission::BoundVehicle,
            )
            .ok()?;
        let plan = preview.speed_plan(trial, config, dt).ok()?;
        let p = preview.trajectory?;
        let terminal_front = p.terminal_front(trial.limits.sweep)?.2;
        let (report, sweep) =
            p.revision
                .prepare_handoff_sweep(&p.query, p.window, p.body, trial.limits.sweep);
        let sides = report.sides.ok()?;
        Some((
            Self {
                sweep: Arc::new(sweep?),
                full_target: target_end(&sides)?,
                clearance_um: clearance_motion_um(&p, trial.limits.tracks)?,
                vehicle: vehicle.handle,
                route: vehicle.route,
                profile: vehicle.profile,
                source_index: record.source_index,
                admitted_speed_bits: record.admitted_speed_bits,
                limits: trial.limits,
                acquired_tick: record.acquired_tick,
                query: p.query,
                window: p.window,
                body: p.body,
                runs: p.cursor_runs.map(CursorRun::indices),
                terminal_front,
                plan,
            },
            sides,
        ))
    }
    fn located<'a>(&self, binding: HandoffRouteRef<'a>) -> Option<LocatedTrajectory<'a>> {
        if self.query.revision != binding.revision.network_revision() {
            return None;
        }
        Some(LocatedTrajectory {
            revision: binding.revision,
            query: self.query,
            window: self.window,
            body: self.body,
            comfort_decel: self.plan.comfort_decel,
            cursor_runs: [
                CursorRun::in_route(binding.edges, self.runs[0].clone())?,
                CursorRun::in_route(binding.edges, self.runs[1].clone())?,
            ],
        })
    }
    /// 同拍授权和提交后的稀疏计划均按槽位升序。恢复后的空缓存按原轨迹重建。
    pub(in crate::kernel) fn cached<'a>(
        plans: &'a [Arc<Self>],
        record: &ActiveRouteHandoff,
        vehicle: &VehicleState,
    ) -> Option<&'a Arc<Self>> {
        let index = plans
            .binary_search_by_key(&record.vehicle.index(), |plan| plan.vehicle.index())
            .ok()?;
        let plan = &plans[index];
        (plan.vehicle == record.vehicle
            && plan.vehicle == vehicle.handle
            && plan.route == vehicle.route
            && plan.profile == vehicle.profile
            && plan.acquired_tick == record.acquired_tick
            && plan.source_index == record.source_index
            && record.trajectory_version == 1
            && plan.query.station_window_mm == record.station_window_mm
            && plan.query.rear_stations_mm == record.rear_stations_mm
            && plan.admitted_speed_bits == record.admitted_speed_bits
            && plan.limits.tracks == record.tracks
            && plan.limits.sweep == record.sweep)
            .then_some(plan)
    }
}

/// 提交态的前杠定位和退出候选时的余程按一毫米求界。
const COMMITTED_TRAVEL_TOLERANCE_MM: u64 = 1;

pub(super) fn clearance_motion_um(path: &LocatedTrajectory<'_>, work: u32) -> Option<u64> {
    let (mm, carry) = path
        .revision
        .handoff_reservation_length(
            &path.query,
            path.window,
            COMMITTED_TRAVEL_TOLERANCE_MM,
            work,
        )
        .bounds
        .ok()?
        .distance
        .clearance_motion();
    Some(mm * 1000 + u64::from(carry))
}

struct HandoffMovement {
    vehicle: VehicleState,
    prepared: Arc<PreparedRouteHandoff>,
    cleared: bool,
}

/// 一次续行的输入记录与写回位置。`out` 是复用的记录槽，`physical` 暂存本拍物理保护区。
struct HandoffAdvance<'a> {
    candidate: &'a ActiveRouteHandoff,
    out: &'a mut ActiveRouteHandoff,
    physical: &'a mut Vec<HandoffProtection>,
}

#[derive(Default)]
pub(crate) struct HandoffGrants {
    pub(crate) records: Vec<ActiveRouteHandoff>,
    plans: Vec<Arc<PreparedRouteHandoff>>,
}

impl HandoffGrants {
    pub(super) fn selected(
        &self,
        vehicle: VehicleHandle,
    ) -> Option<(&ActiveRouteHandoff, &PreparedRouteHandoff)> {
        let record = self.records.iter().find(|r| r.vehicle == vehicle)?;
        let plan = self.plans.iter().find(|p| p.vehicle == vehicle)?;
        Some((record, plan))
    }
}

impl TrafficWorld {
    /// 读取这辆车在当前成功提交拍仍有效的横移记录。
    #[must_use = "迭代器只有消费时才读取已提交状态"]
    pub fn vehicle_route_handoffs(
        &self,
        handle: VehicleHandle,
    ) -> impl Iterator<Item = RouteHandoffProgress> + '_ {
        self.execution.assert_usable();
        self.state
            .committed
            .handoffs
            .iter()
            .filter(move |h| h.vehicle == handle)
            .map(|h| RouteHandoffProgress {
                source_index: h.source_index,
                rear_travel_mm: h.rear_travel_um / 1000,
                front_handed_off: h.front_handed_off,
                acquired_tick: h.acquired_tick,
            })
    }
    /// 用同一拍初状态裁决一次固定步进及其横移申请。未获授予的申请仅在本拍有效。
    /// 已进入的车辆继续沿原候选前进。申请按世界车辆更新次序受理。
    ///
    /// # Errors
    ///
    /// 句柄或修订不匹配、重复申请或无法证明已提交预约仍安全时，整拍失败。
    ///
    /// # Panics
    ///
    /// 世界的执行作用域已经失效时产生 panic。
    pub fn step_with_route_handoffs(
        &mut self,
        input: TickInput,
        requests: &[RouteHandoffRequest],
    ) -> Result<StepOutcome, StepError> {
        self.execution.assert_usable();
        self.execution.run(&mut self.state, |state, resources| {
            #[cfg(feature = "execution-evidence")]
            let _step = crate::kernel::execution_evidence::step();
            state.step_vehicles_with_handoffs(input, requests, Some(resources))
        })
    }
}

/// 已选曲线余长下界与车尾清空后开始普通续行的前杠游标。
pub(in crate::kernel) struct SelectedPath<'a> {
    pub(super) path: LocatedTrajectory<'a>,
    pub(super) sweep: Arc<HandoffSweepPlan>,
    pub(super) remaining_mm: u64,
    pub(super) clearance_remaining_mm: u64,
    pub(in crate::kernel) terminal_front: (u32, u32),
}

impl SelectedPath<'_> {
    pub(super) fn route_end_distance(&self, route: &CompiledRoute) -> Option<BoundedDistance> {
        let (cursor, progress) = self.terminal_front;
        let tail = crate::kernel::tables::remaining_to_route_end(
            *route.remaining_to_end.get(cursor as usize)?,
            progress,
        );
        Some(self.distance_with_suffix(tail))
    }

    pub(super) fn distance_with_suffix(&self, tail: BoundedDistance) -> BoundedDistance {
        u32::try_from(self.remaining_mm)
            .map_or(BoundedDistance::BeyondFinite, |mm| tail.add_u32(mm))
    }
}

impl ActiveRouteHandoff {
    /// 冷恢复和同拍授权从相同的准备计划取得续行起点。
    pub(in crate::kernel) fn selected_path<'a>(
        &self,
        world: StepReadView<'a>,
        route: &'a CompiledRoute,
        vehicle: VehicleState,
        selected: Option<&PreparedRouteHandoff>,
    ) -> Option<SelectedPath<'a>> {
        let binding = route.handoff_binding(&world.binding.revision)?;
        let rebuilt;
        let prepared = match selected.or_else(|| {
            PreparedRouteHandoff::cached(&world.derived.handoff_plans, self, &vehicle)
                .map(Arc::as_ref)
        }) {
            Some(plan) => plan,
            None => {
                let (trial, profile) = self.trial(world.binding, vehicle)?;
                rebuilt = PreparedRouteHandoff::prepare(
                    self,
                    binding,
                    &trial,
                    profile,
                    vehicle,
                    world.binding.config.handoff_driving()?,
                    world.binding.config.fixed_delta_time_ms().try_into().ok()?,
                )?
                .0;
                &rebuilt
            }
        };
        Some(SelectedPath {
            path: prepared.located(binding)?,
            sweep: Arc::clone(&prepared.sweep),
            clearance_remaining_mm: prepared
                .clearance_um
                .saturating_sub(self.rear_travel_um)
                .div_ceil(1000),
            remaining_mm: prepared
                .plan
                .length_lower_um
                .saturating_sub(self.rear_travel_um)
                / 1000,
            terminal_front: prepared.terminal_front,
        })
    }

    /// 停车命令须从本次横移可恢复普通行驶的前杠位置抵达入口。
    pub(in crate::kernel) fn parking_entry_reachable(
        &self,
        world: StepReadView<'_>,
        vehicle: VehicleState,
        entry: (u32, u32),
    ) -> bool {
        let prove = || {
            if entry.0 <= self.source_index {
                return Some(false);
            }
            let binding = world
                .compiled_route(vehicle.route)?
                .handoff_binding(&world.binding.revision)?;
            let (trial, profile) = self.trial(world.binding, vehicle)?;
            let path =
                match PreparedRouteHandoff::cached(&world.derived.handoff_plans, self, &vehicle) {
                    Some(plan) => plan.located(binding)?,
                    None => {
                        binding
                            .preview(
                                self.source_index,
                                &trial,
                                profile,
                                super::Admission::BoundVehicle,
                            )
                            .ok()?
                            .trajectory?
                    }
                };
            Some(path.parking_entry_reachable(trial.limits.sweep, entry))
        };
        prove() == Some(true)
    }

    pub(crate) fn sample(
        &self,
        binding: &crate::kernel::state::WorldBindingState,
        route: &CompiledRoute,
        vehicle: VehicleState,
        plans: &[Arc<PreparedRouteHandoff>],
    ) -> Option<LocatedSample> {
        self.geometry(binding, route, vehicle, plans)
            .map(|(sample, _, _)| sample)
    }

    pub(super) fn geometry(
        &self,
        binding: &crate::kernel::state::WorldBindingState,
        route: &CompiledRoute,
        vehicle: VehicleState,
        plans: &[Arc<PreparedRouteHandoff>],
    ) -> Option<(LocatedSample, PoseBounds, CanonicalFrameOrdinal)> {
        binding.config.handoff_driving()?;
        let (trial, profile) = self.trial(binding, vehicle)?;
        let binding = route.handoff_binding(&binding.revision)?;
        let path = match PreparedRouteHandoff::cached(plans, self, &vehicle) {
            Some(plan) => plan.located(binding)?,
            None => {
                binding
                    .preview(
                        self.source_index,
                        &trial,
                        profile,
                        super::Admission::BoundVehicle,
                    )
                    .ok()?
                    .trajectory?
            }
        };
        let (sample, pose, progress) = position_on(&path, self.rear_travel_um, trial.limits, true)?;
        committed_position(vehicle, &sample, progress).then_some((sample, pose, path.query.frame))
    }

    fn requested(request: &RouteHandoffRequest, tick: u64) -> Self {
        Self {
            vehicle: request.vehicle,
            source_index: request.source_index,
            trajectory_version: 1,
            station_window_mm: request.station_window_mm,
            rear_stations_mm: request.rear_stations_mm,
            admitted_speed_bits: if request.speed_m_s == 0. {
                0
            } else {
                request.speed_m_s.to_bits()
            },
            tracks: request
                .limits
                .tracks
                .min(GeometryWorkLimits::STANDARD.tracks),
            sweep: request.limits.sweep.min(GeometryWorkLimits::STANDARD.sweep),
            rear_travel_um: 0,
            front_handed_off: false,
            acquired_tick: tick,
            protections: Vec::new(),
        }
    }

    pub(super) fn trial(
        &self,
        binding: &crate::kernel::state::WorldBindingState,
        vehicle: VehicleState,
    ) -> Option<(
        RouteHandoffTrial,
        laneflow_static_network::VehicleProfileView,
    )> {
        let speed = f64::from_bits(self.admitted_speed_bits);
        if self.trajectory_version != 1
            || !speed.is_finite()
            || speed.is_sign_negative()
            || self.tracks > GeometryWorkLimits::STANDARD.tracks
            || self.sweep > GeometryWorkLimits::STANDARD.sweep
        {
            return None;
        }
        Some((
            RouteHandoffTrial {
                profile: binding.profiles.profile_set().get(vehicle.profile)?.id(),
                station_window_mm: self.station_window_mm,
                rear_stations_mm: self.rear_stations_mm,
                speed_m_s: speed,
                limits: GeometryWorkLimits {
                    tracks: self.tracks,
                    sweep: self.sweep,
                },
            },
            binding.profiles.get(vehicle.profile)?,
        ))
    }
}

impl LocatedTrajectory<'_> {
    /// 展示与授予共用完整扫过范围及清尾后的保护距离。只看本路线的静态空间，
    /// 不能把终点或下一次横移之外的边计入，也不在这里查询其他车辆。
    pub(super) fn initial_protections(
        &self,
        route: &CompiledRoute,
        trial: &RouteHandoffTrial,
        profile: laneflow_static_network::VehicleProfileView,
        dt_ms: u64,
    ) -> Option<([Option<StationCandidates>; 2], Vec<HandoffProtection>)> {
        let sides = self
            .revision
            .prepare_handoff_sweep(&self.query, self.window, self.body, trial.limits.sweep)
            .0
            .sides
            .ok()?;
        let physical = protections(
            route,
            self,
            &sides,
            target_end(&sides)?,
            profile,
            handoff_tick_travel_mm(trial, dt_ms),
        )?;
        Some((sides, physical))
    }

    pub(super) fn entry_reachable(&self, from: (u32, u32), limits: GeometryWorkLimits) -> bool {
        let Some((start, _, _)) = position_on(self, 0, limits, false) else {
            return false;
        };
        // 入口接受闭区间内任一前杠位置。按路线出现和有向进度比较，反向车道也递增。
        entry_progress(&start).is_some_and(|[_, last]| from <= (start.front_occurrence, last))
    }

    /// 限速、余程及停车入口共用车尾清空时的唯一目标前杠游标。
    pub(super) fn terminal_front(
        &self,
        sweep: u32,
    ) -> Option<(HandoffStationRange, HandoffFootprint, (u32, u32))> {
        let rear = HandoffStationRange::from_millimetres([self.query.rear_stations_mm[1]; 2])?;
        let foot = self
            .revision
            .handoff_footprint(&self.query, self.window, self.body, rear, sweep)
            .footprint
            .ok()?;
        let cursor = {
            let mut addresses = foot.front.addresses();
            let (Some(target), None) = (addresses.next(), addresses.next()) else {
                return None;
            };
            (
                self.cursor_runs[1].resolve(target.edge).ok()?,
                target.progress_mm[0],
            )
        };
        foot.sides[0].is_none().then_some((rear, foot, cursor))
    }

    fn parking_entry_reachable(&self, sweep: u32, entry: (u32, u32)) -> bool {
        self.terminal_front(sweep)
            .is_some_and(|(_, _, endpoint)| entry >= endpoint)
    }

    fn preserves_parking(
        &self,
        world: StepReadView<'_>,
        vehicle: VehicleHandle,
        sweep: u32,
    ) -> bool {
        match world.committed.parking.binding(vehicle) {
            None => true,
            Some(crate::ParkingBinding::Reserved(r)) => {
                world.reservation_anchor(r).is_some_and(|(_, mm)| {
                    self.parking_entry_reachable(sweep, (r.entry_route_occurrence(), mm))
                })
            }
            Some(crate::ParkingBinding::Occupied(_)) => false,
        }
    }
}

/// 前杠列按已提交侧别取有向毫米下界。前杠可能横跨共边时保留源游标。
/// 所有占用、停车和释放判断继续读取取样中的完整几何区间。
pub(super) fn position_on(
    path: &LocatedTrajectory<'_>,
    travel_um: u64,
    limits: GeometryWorkLimits,
    reserved: bool,
) -> Option<(LocatedSample, PoseBounds, u32)> {
    let (sample, pose) = path
        .sample_geometry(
            travel_um / 1000,
            (travel_um % 1000) as u16,
            COMMITTED_TRAVEL_TOLERANCE_MM,
            limits,
            if reserved {
                super::sample::Sampling::Reserved
            } else {
                super::sample::Sampling::Grant
            },
        )
        .0
        .ok()?;
    let progress_mm = sample.footprint.front.addresses().next()?.progress_mm[0];
    Some((sample, pose, progress_mm))
}

fn half_open(
    revision: &SharedNetworkRevision,
    address: StationAddress,
    role: u8,
) -> Option<HandoffProtection> {
    let edge = address.edge;
    let length = *revision
        .traffic()
        .lane_lengths_millimetres()
        .get(edge.index())?;
    let [lo, hi] = address.progress_mm;
    if lo > hi || hi > length || length == 0 {
        return None;
    }
    Some(HandoffProtection {
        role,
        edge,
        start_mm: lo.min(length - 1),
        end_mm: hi.saturating_add(1).min(length),
    })
}

fn overlap(left: &HandoffProtection, right: &HandoffProtection) -> bool {
    left.edge == right.edge && left.start_mm < right.end_mm && right.start_mm < left.end_mm
}

impl<'a> StepReadView<'a> {
    pub(in crate::kernel) fn handoff_reservations(
        self,
    ) -> impl Iterator<Item = &'a ActiveRouteHandoff> {
        self.committed.handoffs.iter().chain(
            self.handoff_grants
                .into_iter()
                .flat_map(|grants| &grants.records),
        )
    }

    /// 同拍新获准的车辆仍在普通入口；已有预约的车辆从已提交行程取样。
    pub(in crate::kernel) fn selected_handoff(
        self,
        vehicle: VehicleHandle,
    ) -> Option<(&'a ActiveRouteHandoff, Option<&'a PreparedRouteHandoff>)> {
        let records = &self.committed.handoffs;
        if let Ok(index) = records.binary_search_by_key(&vehicle.index(), |r| r.vehicle.index()) {
            let record = &records[index];
            return (record.vehicle == vehicle).then_some((record, None));
        }
        self.handoff_grants?
            .selected(vehicle)
            .map(|(record, plan)| (record, Some(plan)))
    }

    /// 已获准的换道是否与车辆的某段声明重叠或间距不足（联合设计 §6.6）。
    pub(in crate::kernel) fn handoffs_deny_claims(
        self,
        owner: VehicleHandle,
        gap_mm: u32,
        claims: &[DownstreamInterval],
    ) -> Option<bool> {
        for &claim in claims {
            if self.handoff_hits_claim(owner, gap_mm, claim)? {
                return Some(true);
            }
        }
        Some(false)
    }

    /// 换道保护是否与车辆的一段声明重叠或间距不足。自身的保护不计；运动阶段也计入本拍刚获准的换道。
    pub(in crate::kernel) fn handoff_hits_claim(
        self,
        owner: VehicleHandle,
        gap_mm: u32,
        claim: DownstreamInterval,
    ) -> Option<bool> {
        for held in self.handoff_reservations() {
            if held.vehicle != owner
                && self.protections_hit_claim(held.vehicle, &held.protections, gap_mm, claim)?
            {
                return Some(true);
            }
        }
        Some(false)
    }

    /// `changer` 的换道保护是否与一段声明重叠或间距不足。
    pub(in crate::kernel) fn protections_hit_claim(
        self,
        changer: VehicleHandle,
        protections: &[HandoffProtection],
        gap_mm: u32,
        claim: DownstreamInterval,
    ) -> Option<bool> {
        let changer_gap_mm = self
            .binding
            .profiles
            .get(self.vehicle_state(changer)?.profile)?
            .min_gap_mm();
        for p in protections {
            let interval = DownstreamInterval::new(p.edge, p.start_mm, p.end_mm)?;
            if intervals_conflict(claim, gap_mm, interval, changer_gap_mm) {
                return Some(true);
            }
        }
        Some(false)
    }

    /// 换道保护是否落在车辆所需位置之后须留出的间距以内（联合设计 §6.6）。自身的保护不计。
    pub(in crate::kernel) fn handoff_inside_gap(self, member: StackMember) -> Option<bool> {
        for held in self.handoff_reservations() {
            if held.vehicle != member.state.handle
                && self.protection_inside_gap(member, &held.protections)?
            {
                return Some(true);
            }
        }
        Some(false)
    }

    /// 不论下一条边有没有其他来路都计入，因为换道的车辆从相邻车道进入，不经过汇入点。
    pub(in crate::kernel) fn protection_inside_gap(
        self,
        member: StackMember,
        protections: &[HandoffProtection],
    ) -> Option<bool> {
        let mut inside = false;
        self.compiled_route(member.state.route)?.visit_gap_ahead(
            self.binding.revision.traffic(),
            member.required,
            member.gap_mm,
            |edge, start_mm, end_mm| {
                inside |= protections
                    .iter()
                    .any(|p| p.edge == edge && p.start_mm < end_mm && start_mm < p.end_mm);
            },
        );
        Some(inside)
    }
}

fn handoff_tick_travel_mm(trial: &RouteHandoffTrial, dt_ms: u64) -> u64 {
    let speed = super::clearance_plan::admitted_speed_mm_s(trial.speed_m_s);
    // 配置规定步长至多一秒，首尾速度都不超过已证上限。
    (u64::from(speed) * dt_ms).div_ceil(1_000)
}

fn target_end(sides: &[Option<StationCandidates>; 2]) -> Option<StationAddress> {
    sides[1].as_ref()?.addresses().last()
}

fn protections(
    route: &CompiledRoute,
    path: &LocatedTrajectory<'_>,
    sides: &[Option<StationCandidates>; 2],
    full_target: StationAddress,
    profile: laneflow_static_network::VehicleProfileView,
    tick_travel_mm: u64,
) -> Option<Vec<HandoffProtection>> {
    let mut pieces = Vec::new();
    fill_protections(
        route,
        path,
        sides,
        full_target,
        profile,
        tick_travel_mm,
        &mut pieces,
    )?;
    Some(pieces)
}

/// 把规范保护区写入 `pieces`，复用其容量；失败时内容无效。
fn fill_protections(
    route: &CompiledRoute,
    path: &LocatedTrajectory<'_>,
    sides: &[Option<StationCandidates>; 2],
    full_target: StationAddress,
    profile: laneflow_static_network::VehicleProfileView,
    tick_travel_mm: u64,
    pieces: &mut Vec<HandoffProtection>,
) -> Option<()> {
    let revision = path.revision;
    let traffic = revision.traffic();
    pieces.clear();
    for (i, side) in sides.iter().enumerate() {
        if let Some(side) = side {
            for address in side.addresses() {
                let physical = half_open(revision, address, [1, 2][i])?;
                pieces.push(physical);
                pieces.push(HandoffProtection {
                    role: 3,
                    ..physical
                });
            }
        }
    }
    // 容纳整车，并为可能几乎整拍都落在目标普通路线上的余程保留间距。
    let target = target_end(sides)?;
    let run = path.cursor_runs[1];
    let mut index = run.resolve(full_target.edge).ok()? as usize;
    let mut start = full_target.progress_mm[1];
    let remaining = run.resolve(target.edge).ok()? as usize;
    let upper = target.progress_mm[1];
    if remaining == index
        && upper.min(start) < target.progress_mm[0].max(full_target.progress_mm[0])
    {
        return None;
    }
    // 每次从获准时的同一出现、同一进度量取下游长度。较窄的剩余外包与
    // 起点之间也须连续保护，补段不抵扣下游长度，更不能越过下一次横移。
    if (remaining, upper) < (index, start) {
        for i in remaining..=index {
            let edge = *route.edges.get(i)?;
            let lo = if i == remaining { upper } else { 0 };
            let hi = if i == index {
                start
            } else {
                traffic.lane_lengths_millimetres()[edge.index()]
            };
            if lo < hi {
                pieces.push(HandoffProtection {
                    role: 4,
                    edge,
                    start_mm: lo,
                    end_mm: hi,
                });
            }
        }
    }
    let minimum = profile.length_mm().checked_add(profile.min_gap_mm())?;
    let reach = u32::try_from(tick_travel_mm)
        .ok()?
        .max(profile.length_mm())
        .checked_add(profile.min_gap_mm())?;
    let mut left = reach;
    while left > 0 {
        let edge = *route.edges.get(index)?;
        let length = traffic.lane_lengths_millimetres()[edge.index()];
        let take = left.min(length.checked_sub(start)?);
        if take != 0 {
            pieces.push(HandoffProtection {
                role: 4,
                edge,
                start_mm: start,
                end_mm: start + take,
            });
            left -= take;
        }
        if left > 0
            && (index + 1 == route.edges.len()
                || route
                    .handoff_windows()
                    .binary_search_by_key(&index, |(i, _)| *i as usize)
                    .is_ok())
        {
            // 路线终点和下一横移源边均为普通游标的硬边界，余程到此即止。
            if reach - left < minimum {
                return None;
            }
            break;
        }
        index = index.checked_add(1)?;
        start = 0;
    }
    pieces.sort_unstable_by_key(|p| {
        (
            p.role,
            revision.identity().stable_id(p.edge),
            p.start_mm,
            p.end_mm,
        )
    });
    let mut used = 0usize;
    for i in 0..pieces.len() {
        let next = pieces[i];
        if used != 0 {
            let prior = &mut pieces[used - 1];
            if prior.role == next.role && prior.edge == next.edge && prior.end_mm >= next.start_mm {
                prior.end_mm = prior.end_mm.max(next.end_mm);
                continue;
            }
        }
        pieces[used] = next;
        used += 1;
    }
    pieces.truncate(used);
    Some(())
}

fn uncertain_footprint_is_reserved(
    revision: &SharedNetworkRevision,
    foot: &HandoffFootprint,
    protections: &[HandoffProtection],
) -> bool {
    let held = |address, role| {
        half_open(revision, address, role).is_some_and(|p| {
            protections.iter().any(|held| {
                held.role == role
                    && held.edge == p.edge
                    && held.start_mm <= p.start_mm
                    && held.end_mm >= p.end_mm
            })
        })
    };
    for (side, role) in foot.sides.iter().zip([1, 2]) {
        if let Some(side) = side
            && side.witness().is_none()
            && !side.enclosure.addresses().all(|a| held(a, role))
        {
            return false;
        }
    }
    let Some(target) = foot.possible_target_front else {
        return true;
    };
    if foot.front.addresses().next().is_none() {
        return false;
    }
    foot.front.addresses().all(|source| held(source, 1)) && held(target, 2)
}

pub(super) fn committed_position(
    vehicle: VehicleState,
    sample: &LocatedSample,
    progress_mm: u32,
) -> bool {
    sample.front_occurrence == vehicle.route_edge_index
        && vehicle.progress_mm == progress_mm
        && vehicle.carry_um == 0
}

fn entry_progress(sample: &LocatedSample) -> Option<[u32; 2]> {
    if sample.footprint.front_side != HandoffLaneSide::Source {
        return None;
    }
    Some(sample.footprint.front.addresses().next()?.progress_mm)
}

pub(super) fn matches_entry(vehicle: VehicleState, sample: &LocatedSample) -> bool {
    sample.front_occurrence == vehicle.route_edge_index
        && entry_progress(sample).is_some_and(|[first, last]| {
            (first..=last).contains(&vehicle.rounded_front_progress_mm())
        })
}

fn stop_lines_allow(
    world: StepReadView<'_>,
    route: HandoffRouteRef<'_>,
    path: &LocatedTrajectory<'_>,
    vehicle: VehicleState,
    sides: &[Option<StationCandidates>; 2],
    current: &HandoffFootprint,
    reached: Option<(&HandoffFootprint, u64)>,
) -> bool {
    let mapping = path.revision.station_mapping();
    let relations = path.revision.traffic().relations();
    for (index, side) in sides.iter().enumerate() {
        let Some(side) = side else {
            continue;
        };
        let prior = side
            .addresses()
            .next()
            .and_then(|h| mapping.preceding_lane_edge(h.edge));
        let mut edges = prior
            .into_iter()
            .chain(side.addresses().map(|h| h.edge))
            .peekable();
        while let Some(edge) = edges.next() {
            if relations.stop_line_for_edge(edge).is_none() {
                continue;
            }
            let Some(station) = mapping.edge_end_station_mm(edge) else {
                return false;
            };
            if !side.station_relation(station).is_eq() {
                continue;
            }
            let Some(gate) = edges
                .peek()
                .and_then(|&next| route.selected_gate(path.cursor_runs[index], edge, next))
            else {
                return false;
            };
            if world.gate_policy_decision(gate, vehicle.profile)
                == crate::GatePolicyDecision::DenyAndStop
            {
                let already_entered = |foot: &HandoffFootprint| {
                    foot.sides[index]
                        .as_ref()
                        .is_some_and(|side| side.has_passed_station(station))
                };
                // 先前已提交的这一侧实体确已越线，允许尾部清空。黄灯仅在有实体见证时
                // 才能以上界距离套用原有紧急停车困境裁决。
                if !already_entered(current)
                    && !reached.is_some_and(|(foot, travel_um)| {
                        already_entered(foot)
                            && u32::try_from(travel_um.div_ceil(1000))
                                .ok()
                                .is_some_and(|mm| {
                                    world.gate_yellow_dilemma_exempt(
                                        gate,
                                        vehicle.profile,
                                        vehicle.speed_mm_s,
                                        mm,
                                    )
                                })
                    })
                {
                    return false;
                }
            }
        }
    }
    true
}

impl StepWorkspace<'_> {
    pub(crate) fn grant_handoffs(
        &self,
        requests: &[RouteHandoffRequest],
        tick: u64,
    ) -> Result<HandoffGrants, StepError> {
        let mut grants = HandoffGrants::default();
        if requests.is_empty() {
            return Ok(grants);
        }
        let world = self.read_view();
        let config = world
            .binding
            .config
            .handoff_driving()
            .ok_or(StepError::InvalidHandoffRequest)?;
        for (i, r) in requests.iter().enumerate() {
            if !r.speed_m_s.is_finite()
                || r.speed_m_s < 0.
                || r.revision != world.binding.revision.network_revision()
                || !world
                    .vehicle_state(r.vehicle)
                    .is_some_and(|v| v.status == VehicleStatus::Active && v.route == r.route)
                || !world.compiled_route(r.route).is_some_and(|route| {
                    route
                        .handoff_windows()
                        .binary_search_by_key(&r.source_index, |w| w.0)
                        .is_ok()
                })
                || requests[..i].iter().any(|other| other.vehicle == r.vehicle)
                || self
                    .committed
                    .handoffs
                    .iter()
                    .any(|h| h.vehicle == r.vehicle)
            {
                return Err(StepError::InvalidHandoffRequest);
            }
        }
        for vehicle in &self.derived.active_order {
            let Some(request) = requests.iter().find(|r| r.vehicle == *vehicle) else {
                continue;
            };
            let mut record = ActiveRouteHandoff::requested(request, tick);
            let vehicle = world
                .vehicle_state(*vehicle)
                .ok_or(StepError::InvalidHandoffRequest)?;
            let route = world
                .compiled_route(vehicle.route)
                .ok_or(StepError::InvalidHandoffRequest)?;
            let binding = route
                .handoff_binding(&world.binding.revision)
                .ok_or(StepError::InvalidHandoffRequest)?;
            let Some((trial, profile)) = record.trial(world.binding, vehicle) else {
                continue;
            };
            let Some((prepared, sides)) = PreparedRouteHandoff::prepare(
                &record,
                binding,
                &trial,
                profile,
                vehicle,
                config,
                u32::try_from(world.binding.config.fixed_delta_time_ms())
                    .map_err(|_| StepError::HandoffUnproven)?,
            ) else {
                continue;
            };
            let path = prepared
                .located(binding)
                .ok_or(StepError::HandoffUnproven)?;
            if !path.preserves_parking(world, vehicle.handle, trial.limits.sweep) {
                continue;
            }
            let Some((sample, _, _)) = position_on(&path, 0, trial.limits, false) else {
                continue;
            };
            if !matches_entry(vehicle, &sample) {
                continue;
            }
            if world.binding.has_borrowed_turns() {
                let horizon = crate::kernel::tick::leader_query_horizon(
                    vehicle.speed_mm_s,
                    profile,
                    world.binding.config.fixed_delta_time_ms() as f32 / 1_000.0,
                )
                .ok_or(StepError::HandoffUnproven)?;
                if let Some(leader) = world
                    .borrowed_handoff_leader(
                        vehicle,
                        route,
                        &record,
                        prepared.terminal_front,
                        horizon.bumper_gap_mm,
                    )
                    .map_err(|_| StepError::HandoffUnproven)?
                    && (leader.gap_mm < 1 + i64::from(leader.projected.carry_um != 0)
                        || !world
                            .stops_behind(&leader.projected, leader.gap_mm)
                            .ok_or(StepError::HandoffUnproven)?)
                {
                    continue;
                }
            }
            let Some(physical) = protections(
                route,
                &path,
                &sides,
                prepared.full_target,
                profile,
                handoff_tick_travel_mm(&trial, world.binding.config.fixed_delta_time_ms()),
            ) else {
                continue;
            };
            let prior = world.committed.handoffs.iter().chain(&grants.records);
            if physical.iter().any(|p| {
                prior
                    .clone()
                    .flat_map(|h| &h.protections)
                    .any(|other| overlap(p, other))
                    || DownstreamInterval::new(p.edge, p.start_mm, p.end_mm).is_none_or(
                        |interval| {
                            self.conflict_read().handoff_downstream_conflicts(
                                interval,
                                vehicle.handle,
                                profile.min_gap_mm(),
                            )
                        },
                    )
            }) || self.handoff_blocks_clearance(vehicle.handle, &physical)?
                || self.handoff_cuts_off_approach(vehicle.handle, &physical)?
            {
                continue;
            }
            let entrants = super::entrants::check_other_entrants(
                world,
                sides.each_ref().map(Option::as_ref),
                u32::MAX,
                Some(vehicle.handle),
                &physical,
                Some(&grants),
            )
            .map_err(|_| StepError::HandoffUnproven)?;
            if entrants.side_blockers.iter().any(Option::is_some) {
                continue;
            }
            // 刚选定的目标路径也须能在其他车的保护前停住，双方的源车道可能互不相交。
            if super::entrants::selected_entrant_blocks(
                world,
                &record,
                &prepared,
                prior.flat_map(|held| &held.protections),
            )
            .map_err(|_| StepError::HandoffUnproven)?
            {
                continue;
            }
            record.protections = physical;
            grants
                .records
                .try_reserve(1)
                .map_err(|_| StepError::VehicleStorageAllocFailed)?;
            grants
                .plans
                .try_reserve(1)
                .map_err(|_| StepError::VehicleStorageAllocFailed)?;
            grants.records.push(record);
            grants.plans.push(Arc::new(prepared));
        }
        grants.plans.sort_unstable_by_key(|p| p.vehicle.index());
        Ok(grants)
    }

    pub(in crate::kernel) fn stage_handoffs(
        &self,
        grants: &HandoffGrants,
        updates: &mut MotionUpdates,
        result: &mut Vec<ActiveRouteHandoff>,
        plans: &mut Vec<Arc<PreparedRouteHandoff>>,
        parking_arrivals: &mut crate::kernel::config::ParkingArrivals,
        slots: &mut HandoffSlots,
    ) -> Result<bool, StepError> {
        slots.reserve(self.committed.handoffs.len(), grants.records.len())?;
        let HandoffSlots {
            pool,
            protections: physical,
        } = slots;
        if grants.records.is_empty() && self.committed.handoffs.is_empty() {
            return Ok(false);
        }
        let world = self.read_view();
        result
            .try_reserve(
                self.committed
                    .handoffs
                    .len()
                    .saturating_add(grants.records.len()),
            )
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        plans
            .try_reserve(
                self.committed
                    .handoffs
                    .len()
                    .saturating_add(grants.records.len()),
            )
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        // 既有授权优先。新申请按已提交 live 顺序，后来的申请可见同拍先获准的保护。
        let mut finished = false;
        let mut parking_arrival_changed = false;
        for existing in [true, false] {
            // 暂存行仍按拍初顺序排列；任意位置的普通完成提案都可能由本次横移改写。
            for index in 0..updates.len() {
                let (_, ordinary) = updates.get(index, &self.committed.vehicles);
                let handle = ordinary.handle;
                let candidate = if existing {
                    self.committed.handoffs.iter().find(|h| h.vehicle == handle)
                } else {
                    grants.records.iter().find(|r| r.vehicle == handle)
                };
                let Some(candidate) = candidate else {
                    continue;
                };
                let vehicle = world
                    .vehicle_state(handle)
                    .ok_or(StepError::HandoffUnproven)?;
                // 记录槽复用上一拍退役的记录；槽池为空时才新建。
                let mut slot = pool.pop().unwrap_or_else(|| candidate.clone());
                let advanced = self.advance_handoff(
                    vehicle,
                    ordinary,
                    HandoffAdvance {
                        candidate,
                        out: &mut slot,
                        physical: &mut *physical,
                    },
                    existing,
                    grants,
                );
                let advanced = match advanced {
                    Ok(advanced) => advanced,
                    Err(error) => {
                        pool.push(slot);
                        return Err(error);
                    }
                };
                match advanced {
                    Some(movement) => {
                        if let Some(crate::ParkingBinding::Reserved(r)) =
                            world.committed.parking.binding(handle)
                        {
                            let arrived = world.parking_arrived_for(movement.vehicle, r);
                            parking_arrival_changed |= world.parking_arrived_for(ordinary, r)
                                != (movement.cleared && arrived)
                                || existing && movement.cleared && arrived;
                        }
                        updates.set_handoff_motion(
                            index,
                            movement.vehicle,
                            &self.committed.vehicles,
                            world.compiled_route(vehicle.route),
                            world.binding.revision.traffic().lane_lengths_millimetres(),
                        )?;
                        if movement.cleared {
                            finished = true;
                            pool.push(slot);
                        } else {
                            result.push(slot);
                            plans.push(movement.prepared);
                        }
                    }
                    None => {
                        pool.push(slot);
                        if existing {
                            return Err(StepError::HandoffUnproven);
                        }
                    }
                }
            }
        }
        if parking_arrival_changed {
            world.rebuild_parking_arrivals(updates, parking_arrivals, result)?;
        }
        result.sort_unstable_by_key(|h| (h.vehicle.index(), h.source_index));
        plans.sort_unstable_by_key(|p| p.vehicle.index());
        Ok(!result.is_empty() || finished)
    }

    /// 正常游标提供普通提交预算。普通路线先结束时，要取回生命周期裁决前的数值提案。
    pub(super) fn ordinary_handoff_budget(
        &self,
        vehicle: VehicleState,
        ordinary: VehicleState,
        route: &CompiledRoute,
        grants: &HandoffGrants,
    ) -> Result<Option<(u32, u64)>, StepError> {
        if ordinary.status == VehicleStatus::Completed {
            return self
                .handoff_motion_at_ordinary_end(vehicle, grants)
                .map(Some);
        }
        let distance = crate::kernel::tables::distance_to_occurrence_progress(
            &route.occurrence_segments,
            &route.occurrence_offsets,
            &route.segment_totals,
            vehicle.route_edge_index as usize,
            vehicle.progress_mm,
            ordinary.route_edge_index as usize,
            ordinary.progress_mm,
        );
        let Some(BoundedDistance::Finite(mm)) = distance else {
            return Ok(None);
        };
        let travel_um = (u64::from(mm) * 1000 + u64::from(ordinary.carry_um))
            .saturating_sub(u64::from(vehicle.carry_um));
        Ok(Some((ordinary.speed_mm_s, travel_um)))
    }

    fn advance_handoff(
        &self,
        vehicle: VehicleState,
        ordinary: VehicleState,
        advance: HandoffAdvance<'_>,
        existing: bool,
        grants: &HandoffGrants,
    ) -> Result<Option<HandoffMovement>, StepError> {
        let HandoffAdvance {
            candidate,
            out,
            physical,
        } = advance;
        let world = self.read_view();
        let revision = &world.binding.revision;
        let config = world
            .binding
            .config
            .handoff_driving()
            .ok_or(StepError::InvalidHandoffRequest)?;
        let dt = u32::try_from(world.binding.config.fixed_delta_time_ms())
            .map_err(|_| StepError::HandoffUnproven)?;
        let route = world
            .compiled_route(vehicle.route)
            .ok_or(StepError::HandoffUnproven)?;
        let binding = route
            .handoff_binding(revision)
            .ok_or(StepError::HandoffUnproven)?;
        let Some((trial, profile)) = candidate.trial(world.binding, vehicle) else {
            return Ok(None);
        };
        let plans = if existing {
            &self.derived.handoff_plans[..]
        } else {
            &grants.plans
        };
        let prepared = match PreparedRouteHandoff::cached(plans, candidate, &vehicle) {
            Some(cached) => Arc::clone(cached),
            None => {
                let Some((p, _)) = PreparedRouteHandoff::prepare(
                    candidate, binding, &trial, profile, vehicle, config, dt,
                ) else {
                    return Ok(None);
                };
                Arc::new(p)
            }
        };
        let path = prepared
            .located(binding)
            .ok_or(StepError::HandoffUnproven)?;
        let Some((current, _, progress_mm)) =
            position_on(&path, candidate.rear_travel_um, trial.limits, existing)
        else {
            return Ok(None);
        };
        if (existing && !committed_position(vehicle, &current, progress_mm))
            || (!existing && !matches_entry(vehicle, &current))
            || candidate.front_handed_off
                != (current.footprint.front_side == HandoffLaneSide::Target)
        {
            return Ok(None);
        }
        let remaining = prepared
            .sweep
            .remaining(revision, current.rear, trial.limits.sweep);
        let Ok(full) = remaining.protection.sides else {
            return Ok(None);
        };
        let tick_travel_mm =
            handoff_tick_travel_mm(&trial, world.binding.config.fixed_delta_time_ms());
        if fill_protections(
            route,
            &path,
            &full,
            prepared.full_target,
            profile,
            tick_travel_mm,
            physical,
        )
        .is_none()
        {
            return Ok(None);
        }
        if physical.iter().any(|p| {
            DownstreamInterval::new(p.edge, p.start_mm, p.end_mm).is_none_or(|interval| {
                self.conflict_read().handoff_downstream_conflicts(
                    interval,
                    vehicle.handle,
                    profile.min_gap_mm(),
                )
            })
        }) {
            return Ok(None);
        }
        let plan = &prepared.plan;
        let mut cap = profile.desired_speed_mm_s();
        // 目标车道、补段及下游沿用原限速，角色 3 是两侧区间的副本。
        // 源车道按余程连续车身扫过取限速，持续预约仍完整阻挡其他车。
        let speeds = revision
            .traffic()
            .lane_speed_limits_millimetres_per_second();
        for p in physical.iter().filter(|p| matches!(p.role, 2 | 4)) {
            cap = cap.min(speeds[p.edge.index()]);
        }
        if let Some(source) = &remaining.source_sweep {
            for address in source.addresses() {
                cap = cap.min(speeds[address.edge.index()]);
            }
        }
        if ordinary.status == VehicleStatus::Parked
            || vehicle.maneuver_traversal != ordinary.maneuver_traversal
            || vehicle.waiting_membership != ordinary.waiting_membership
        {
            return Ok(None);
        }
        let Some((ordinary_speed, ordinary_um)) =
            self.ordinary_handoff_budget(vehicle, ordinary, route, grants)?
        else {
            return Ok(None);
        };
        let mut proposed = ordinary_speed.min(cap);
        if !stop_lines_allow(
            world,
            binding,
            &path,
            vehicle,
            &full,
            &current.footprint,
            None,
        ) {
            let horizon = plan
                .stop_horizon_um(vehicle.speed_mm_s, proposed)
                .ok_or(StepError::HandoffUnproven)?;
            let ahead = candidate
                .rear_travel_um
                .checked_add(horizon)
                .ok_or(StepError::HandoffUnproven)?;
            let range = if ahead <= plan.length_lower_um {
                let Ok(bounds) = revision
                    .reserved_handoff_travel_after_motion(
                        &path.query,
                        path.window,
                        ahead / 1000,
                        (ahead % 1000) as u16,
                        COMMITTED_TRAVEL_TOLERANCE_MM,
                        trial.limits.tracks,
                    )
                    .bounds
                else {
                    return Ok(None);
                };
                bounds.rear
            } else {
                HandoffStationRange::from_millimetres([path.query.rear_stations_mm[1]; 2])
                    .ok_or(StepError::HandoffUnproven)?
            };
            let span = current.rear.hull(range);
            let Some(lookahead) = prepared
                .sweep
                .movement(revision, span, trial.limits.sweep)
                .sides
                .ok()
            else {
                return Ok(None);
            };
            let far = revision
                .handoff_footprint(
                    &path.query,
                    path.window,
                    path.body,
                    range,
                    trial.limits.sweep,
                )
                .footprint
                .ok();
            if !stop_lines_allow(
                world,
                binding,
                &path,
                vehicle,
                &lookahead,
                &current.footprint,
                far.as_ref().map(|foot| (foot, horizon)),
            ) {
                let drop = (f64::from(profile.comfort_decel()) * f64::from(dt)).floor() as u32;
                proposed = proposed.min(vehicle.speed_mm_s.saturating_sub(drop));
            }
        }
        let Ok((next_speed, travel, _)) = plan.motion_from_proven_position(
            candidate.rear_travel_um,
            vehicle.speed_mm_s,
            proposed,
            ordinary_um,
            existing && proposed == ordinary_speed,
        ) else {
            return Ok(None);
        };
        // 普通步进的硬空间以整毫米向外取整。对已选曲线按真实积分余量核验
        // 本拍行程及可停车的末速，使最后一拍能在曲线上界与入口处停稳。
        let parking = world
            .parking_stop_distance(
                route,
                vehicle.route,
                (
                    prepared.terminal_front.0 as usize,
                    prepared.terminal_front.1,
                ),
                self.committed.parking.binding(vehicle.handle),
            )
            .ok_or(StepError::ParkingInvariantViolation)?;
        let (next_speed, travel) = if let Some((_, BoundedDistance::Finite(suffix))) = parking {
            let room = prepared
                .clearance_um
                .saturating_sub(candidate.rear_travel_um)
                + u64::from(suffix) * 1000;
            let hold = laneflow_motion_kernel::hold_parking_motion(
                &laneflow_motion_kernel::HoldState {
                    speed_mm_s: vehicle.speed_mm_s,
                    carry_um: 0,
                    feasible_follower_room_um: laneflow_motion_kernel::NO_FOLLOWER_ROOM,
                    comfort_decel: profile.comfort_decel(),
                    emergency_decel: profile.emergency_decel(),
                    delta_ms: dt,
                    limit: laneflow_motion_kernel::LimitHold::None,
                },
                room,
                next_speed,
                travel,
            );
            match hold {
                Some(h) if h.travel_um <= ordinary_um => (h.speed_mm_s, h.travel_um),
                Some(_) => return Ok(None),
                None => (next_speed, travel),
            }
        } else {
            (next_speed, travel)
        };
        if travel == 0 && !existing {
            return Ok(None);
        }
        let total = candidate
            .rear_travel_um
            .checked_add(travel)
            .ok_or(StepError::HandoffUnproven)?;
        let mut moved = vehicle;
        moved.speed_mm_s = next_speed;
        let terminal = total.checked_sub(prepared.clearance_um);
        let (front_index, front_mm, carry_um, next_foot, next_rear) = if let Some(min_remainder) =
            terminal
        {
            let Some((rear, foot, (index, progress_mm))) = path.terminal_front(trial.limits.sweep)
            else {
                return Ok(None);
            };
            // 提交较小的已证余程，它不超过本拍行程；普通游标还会在硬边界截停。
            if travel > tick_travel_mm * 1000 {
                return Ok(None);
            }
            let endpoint = VehicleState {
                route_edge_index: index,
                progress_mm,
                carry_um: 0,
                ..vehicle
            };
            moved = self.continue_after_handoff(
                endpoint,
                route,
                min_remainder,
                travel,
                next_speed,
                self.waiting_stop_for(&vehicle)?,
            )?;
            (
                moved.route_edge_index,
                moved.progress_mm,
                moved.carry_um,
                foot,
                rear,
            )
        } else {
            let Some((sample, _, mm)) = position_on(&path, total, trial.limits, existing) else {
                return Ok(None);
            };
            (
                sample.front_occurrence,
                mm,
                0,
                sample.footprint,
                sample.rear,
            )
        };
        let rear = current.rear.hull(next_rear);
        let Some(this_tick) = prepared
            .sweep
            .movement(revision, rear, trial.limits.sweep)
            .sides
            .ok()
        else {
            return Ok(None);
        };
        let entrants = super::entrants::check_other_entrants(
            world,
            this_tick.each_ref().map(Option::as_ref),
            u32::MAX,
            Some(vehicle.handle),
            physical,
            Some(grants),
        )
        .map_err(|_| StepError::HandoffUnproven)?;
        if entrants.side_blockers.iter().any(Option::is_some)
            || !stop_lines_allow(
                world,
                binding,
                &path,
                vehicle,
                &this_tick,
                &current.footprint,
                Some((&next_foot, travel)),
            )
        {
            return Ok(None);
        }
        if (candidate.front_handed_off && next_foot.front_side == HandoffLaneSide::Source)
            || !uncertain_footprint_is_reserved(revision, &next_foot, &candidate.protections)
        {
            return Ok(None);
        }
        moved.route_edge_index = front_index;
        moved.progress_mm = front_mm;
        moved.carry_um = carry_um;
        if world.binding.has_borrowed_turns()
            && !world
                .handoff_target_advance_fits(
                    route,
                    candidate,
                    prepared.terminal_front,
                    vehicle,
                    moved,
                    travel,
                )
                .map_err(|_| StepError::HandoffUnproven)?
        {
            return Ok(None);
        }
        out.assign_scalars(candidate);
        out.front_handed_off = next_foot.front_side == HandoffLaneSide::Target;
        out.rear_travel_um = total;
        if terminal.is_some() {
            std::mem::swap(&mut out.protections, physical);
        } else {
            let Some(remaining) = prepared
                .sweep
                .remaining(revision, next_rear, trial.limits.sweep)
                .protection
                .sides
                .ok()
            else {
                return Ok(None);
            };
            if fill_protections(
                route,
                &path,
                &remaining,
                prepared.full_target,
                profile,
                tick_travel_mm,
                &mut out.protections,
            )
            .is_none()
                || !uncertain_footprint_is_reserved(revision, &next_foot, &out.protections)
            {
                return Ok(None);
            }
        }
        Ok(Some(HandoffMovement {
            vehicle: moved,
            prepared,
            cleared: terminal.is_some(),
        }))
    }
}

impl crate::kernel::state::WorldState {
    /// 冷恢复在候选世界完成登记后重建每项几何、游标和组合保护。
    pub(crate) fn validate_restored_handoffs(&self) -> bool {
        let read = self.read_view();
        self.committed
            .handoffs
            .iter()
            .enumerate()
            .all(|(i, record)| {
                let verify = || {
                    let vehicle = read.vehicle_state(record.vehicle)?;
                    let revision = &self.binding.revision;
                    let config = self.binding.config.handoff_driving()?;
                    let route = read.compiled_route(vehicle.route)?;
                    let binding = route.handoff_binding(revision)?;
                    let (trial, profile) = record.trial(&self.binding, vehicle)?;
                    let rebuilt;
                    let prepared = if let Some(cached) =
                        PreparedRouteHandoff::cached(&self.derived.handoff_plans, record, &vehicle)
                    {
                        cached.as_ref()
                    } else {
                        rebuilt = PreparedRouteHandoff::prepare(
                            record,
                            binding,
                            &trial,
                            profile,
                            vehicle,
                            config,
                            self.binding.config.fixed_delta_time_ms().try_into().ok()?,
                        )?
                        .0;
                        &rebuilt
                    };
                    let path = &prepared.located(binding)?;
                    if !prepared
                        .plan
                        .can_resume_at(record.rear_travel_um, vehicle.speed_mm_s)
                    {
                        return None;
                    }
                    if record.rear_travel_um >= prepared.clearance_um {
                        return None;
                    }
                    if !path.preserves_parking(read, vehicle.handle, trial.limits.sweep) {
                        return None;
                    }
                    let (sample, _, position) =
                        position_on(path, record.rear_travel_um, trial.limits, true)?;
                    let sides = prepared
                        .sweep
                        .remaining(revision, sample.rear, trial.limits.sweep)
                        .protection
                        .sides
                        .ok()?;
                    let required = protections(
                        route,
                        path,
                        &sides,
                        prepared.full_target,
                        profile,
                        handoff_tick_travel_mm(&trial, read.binding.config.fixed_delta_time_ms()),
                    )?;
                    if required.iter().any(|p| {
                        DownstreamInterval::new(p.edge, p.start_mm, p.end_mm).is_none_or(
                            |interval| {
                                read.conflict_read().handoff_downstream_conflicts(
                                    interval,
                                    record.vehicle,
                                    profile.min_gap_mm(),
                                )
                            },
                        )
                    }) {
                        return None;
                    }
                    let entrants = super::entrants::check_other_entrants(
                        read,
                        sides.each_ref().map(Option::as_ref),
                        u32::MAX,
                        Some(vehicle.handle),
                        &required,
                        None,
                    )
                    .ok()?;
                    // 恢复的是整段剩余保护。源、目标及下游来车均须仍有停车余量。
                    if entrants.side_blockers.iter().any(Option::is_some) {
                        return None;
                    }
                    let disjoint = self.committed.handoffs[..i].iter().all(|other| {
                        other.vehicle != record.vehicle
                            && !other
                                .protections
                                .iter()
                                .any(|a| required.iter().any(|b| overlap(a, b)))
                    });
                    Some(
                        vehicle.status == VehicleStatus::Active
                            && disjoint
                            && record.acquired_tick > 0
                            && record.acquired_tick <= self.committed.tick_index
                            && record.rear_travel_um > 0
                            && record.front_handed_off
                                == (sample.footprint.front_side == HandoffLaneSide::Target)
                            && committed_position(vehicle, &sample, position)
                            && uncertain_footprint_is_reserved(
                                revision,
                                &sample.footprint,
                                &required,
                            )
                            && required == record.protections,
                    )
                };
                verify() == Some(true)
            })
    }
}

pub(crate) fn reservation_distance<'a>(
    reservations: impl Iterator<Item = &'a ActiveRouteHandoff>,
    route: &CompiledRoute,
    owner: Option<VehicleHandle>,
    index: usize,
    front: u32,
) -> Option<u32> {
    let mut nearest = None;
    for protected in reservations
        .filter(|h| Some(h.vehicle) != owner)
        .flat_map(|h| &h.protections)
    {
        let first = route
            .edge_occurrence_index
            .partition_point(|&(edge, i)| (edge.raw(), i) < (protected.edge.raw(), index as u32));
        for &(edge, i) in &route.edge_occurrence_index[first..] {
            if edge != protected.edge {
                break;
            }
            let i = i as usize;
            if i == index && protected.end_mm <= front {
                continue;
            }
            let target = if i == index {
                protected.start_mm.max(front)
            } else {
                protected.start_mm
            };
            if let Some(laneflow_static_network::BoundedDistance::Finite(mm)) =
                crate::kernel::tables::distance_to_occurrence_progress(
                    &route.occurrence_segments,
                    &route.occurrence_offsets,
                    &route.segment_totals,
                    index,
                    front,
                    i,
                    target,
                )
            {
                nearest = Some(nearest.map_or(mm, |previous: u32| previous.min(mm)));
            }
            break;
        }
    }
    nearest
}
