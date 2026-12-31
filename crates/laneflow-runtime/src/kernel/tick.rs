mod columnar_motion;
mod conflict_stop;
pub(crate) mod gate_policy;
mod injection;
mod kinematics;
mod motion;
mod waiting_stop;
mod yield_order;

use self::injection::motion_dispatch_fuse_forced;
#[cfg(test)]
pub(crate) use self::injection::*;
#[cfg(feature = "motion-trace")]
use self::kinematics::trace_motion;
#[cfg(test)]
use self::kinematics::*;
pub(crate) use self::kinematics::{
    MotionCursorRow, MotionReach, follower_feasible, follower_safe_room_um, rests_behind_leader,
    stack_gap_of,
};
use self::kinematics::{
    committed_speed_limit, finite_meters, hard_room_mm, hold_target_mm, iidm_step, leader_gap_m,
    quantize_mm, quantize_um, safe_room_meters, si_meters, si_speed, snapshot_leader_room_mm,
    speed_drop_within_window, stop_is_nearer_or_equal,
};
use self::motion::{MotionOutputs, MotionQuery, MotionStops, MotionTaskView};
#[cfg(test)]
use crate::kernel::tables::CompiledRoute;
#[cfg(test)]
use crate::kernel::units::round_mm;
#[cfg(test)]
use crate::kernel::vehicle_store::MotionPosition;
#[cfg(test)]
use laneflow_static_contract::LaneEdgeOrdinal;

/// 仅用于独立单进程诊断，不进入普通 Runtime。顺序固定：基础查询、原始标量提案、
/// P5 基础复用、完整结果复用、提案来源计算/复用、投影、有效向量/槽、整数向量、
/// 标量尾部、降速 occurrence 读取、实际路线步、数值入口调用、物理行、活动数值行。
#[cfg(test)]
static COLUMNAR_WORK: [std::sync::atomic::AtomicU64; 16] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 16];
#[cfg(test)]
static COLUMNAR_WORK_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
fn note_columnar_work(index: usize, amount: usize) {
    use std::sync::atomic::Ordering;
    if COLUMNAR_WORK_ENABLED.load(Ordering::Relaxed) {
        COLUMNAR_WORK[index].fetch_add(amount as u64, Ordering::Relaxed);
    }
}

/// 只有完整 join 后的单进程诊断入口使用；返回并清空上一拍工作量。
#[cfg(test)]
pub(crate) fn take_columnar_work() -> [u64; 16] {
    use std::sync::atomic::Ordering;
    COLUMNAR_WORK_ENABLED.store(true, Ordering::Relaxed);
    std::array::from_fn(|index| COLUMNAR_WORK[index].swap(0, Ordering::Relaxed))
}

use laneflow_static_contract::{MAX_VEHICLE_LENGTH_MM, VehicleProfileOrdinal};
use laneflow_static_network::{BoundedDistance, VehicleProfileView};

use crate::admin::migration_journal::VehicleDelta;
use crate::kernel::config::ParkingArrivals;
use crate::kernel::conflict::DownstreamInterval;
use crate::kernel::occupancy::LeaderQueryHorizon;
use crate::kernel::phase::NewVehicle;
use crate::kernel::state::{ApproachNote, ContenderRank};
#[cfg(test)]
use crate::kernel::tables::occupancy_front_gap;
use crate::kernel::tables::{distance_to_occurrence_start, remaining_to_route_end};
use crate::kernel::units::ceil_mm;
use crate::{
    ParkingArrivalObservation, ParkingBinding, ParkingReservation, StepError, StepOutcome,
    TickInput, VehicleState, VehicleStatus,
};

/// 整数毫米合同下覆盖 `s0` 边界舍入的专用容差。跟车前视公式里的
/// `minimum_gap_tolerance`。
const MINIMUM_GAP_TOLERANCE_MM: u32 = 1;

#[cfg(any(test, feature = "placement-fixtures"))]
thread_local! {
    static CANDIDATE_ADMISSION_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static EXCLUSION_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static EXCLUSION_WORK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static RECHECK_VISITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static FULL_RECHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ACQUISITION_REPLAYS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ADMISSION_SCRATCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static BODY_RESERVE_SLOTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
#[cfg(any(test, feature = "placement-fixtures"))]
crate::kernel::execution::carry_hooks!(carry_fixture_hooks: CANDIDATE_ADMISSION_CALLS, EXCLUSION_CALLS, EXCLUSION_WORK, RECHECK_VISITS, FULL_RECHECK, ACQUISITION_REPLAYS, ADMISSION_SCRATCH, BODY_RESERVE_SLOTS);

/// 还没放进世界的那辆车，这一次生成里被问了几次「会不会被拦住」。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn candidate_admission_calls() -> u64 {
    CANDIDATE_ADMISSION_CALLS.with(std::cell::Cell::get)
}

/// 把上面的计数清零。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_candidate_admission_calls() {
    CANDIDATE_ADMISSION_CALLS.with(|cell| cell.set(0));
}

/// 去掉自己时读了几次格子，以及这些读取一共做了多少次固定工作。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn exclusion_counts() -> (u64, u64) {
    (
        EXCLUSION_CALLS.with(std::cell::Cell::get),
        EXCLUSION_WORK.with(std::cell::Cell::get),
    )
}

/// 清掉格子读取计数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_exclusion_counts() {
    EXCLUSION_CALLS.with(|cell| cell.set(0));
    EXCLUSION_WORK.with(|cell| cell.set(0));
}

/// 这次生成实际复核了多少辆已经在路上的车。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn recheck_visits() -> u64 {
    RECHECK_VISITS.with(std::cell::Cell::get)
}

/// 清掉复核计数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_recheck_visits() {
    RECHECK_VISITS.with(|cell| cell.set(0));
}

/// 测试用：复核改成走完整名单，用来对照真正的受影响集合。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn set_full_recheck(enabled: bool) {
    FULL_RECHECK.with(|cell| cell.set(enabled));
}

/// 这次生成把更早的申请者重放了几次。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn acquisition_replays() -> u64 {
    ACQUISITION_REPLAYS.with(std::cell::Cell::get)
}

/// 清掉重放计数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_acquisition_replays() {
    ACQUISITION_REPLAYS.with(|cell| cell.set(0));
}

/// 这次生成预检里新申请的临时表次数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn admission_scratch_reserves() -> u64 {
    ADMISSION_SCRATCH.with(std::cell::Cell::get)
}

/// 清掉临时表计数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_admission_scratch_reserves() {
    ADMISSION_SCRATCH.with(|cell| cell.set(0));
}

pub(crate) fn full_recheck_enabled() -> bool {
    #[cfg(any(test, feature = "placement-fixtures"))]
    {
        FULL_RECHECK.with(std::cell::Cell::get)
    }
    #[cfg(not(any(test, feature = "placement-fixtures")))]
    {
        false
    }
}

pub(crate) fn note_recheck_visit() {
    #[cfg(any(test, feature = "placement-fixtures"))]
    RECHECK_VISITS.with(|count| count.set(count.get().saturating_add(1)));
}

fn note_acquisition_replay() {
    #[cfg(any(test, feature = "placement-fixtures"))]
    ACQUISITION_REPLAYS.with(|count| count.set(count.get().saturating_add(1)));
}

/// 最近一次车身区间预留了多少槽。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn body_reserve_slots() -> u64 {
    BODY_RESERVE_SLOTS.with(std::cell::Cell::get)
}

pub(crate) fn note_body_reserve(slots: usize) {
    #[cfg(any(test, feature = "placement-fixtures"))]
    {
        let recorded = u64::try_from(slots).unwrap_or(u64::MAX);
        BODY_RESERVE_SLOTS.with(|cell| cell.set(recorded));
    }
    #[cfg(not(any(test, feature = "placement-fixtures")))]
    {
        let _ = slots;
    }
}

fn note_admission_scratch() {
    #[cfg(any(test, feature = "placement-fixtures"))]
    ADMISSION_SCRATCH.with(|count| count.set(count.get().saturating_add(1)));
}

/// 这一拍临时占上的路口和下游。预检结束就丢掉，不写进已提交世界。
struct StagedAcquire {
    intervals: Vec<(DownstreamInterval, u32)>,
    zones: Vec<usize>,
}

enum ClaimRead {
    /// 占得上的声明，以及授权终点之后须留出的间距。
    Open(Vec<DownstreamInterval>, u32),
    NoGrant,
}

fn sort_ranked_contenders(
    items: &mut [(usize, crate::kernel::state::ZoneContender)],
) -> Result<(), AdmissionPreview> {
    let mut workspace = Vec::new();
    if super::placement::admission_reserve_denied(super::placement::AdmissionReserve::Order)
        || workspace.try_reserve(items.len()).is_err()
    {
        return Err(AdmissionPreview::Alloc);
    }
    workspace.extend_from_slice(items);
    super::placement::mergesort_copy(items, &mut workspace, |left, right| {
        left.1.rank.sorts_before(right.1.rank)
    });
    Ok(())
}

/// 按本拍拍初 Active 顺序保存的私有输入与预览；完整句柄防止错配槽位。
/// 完整预览只有近门少数车辆才有，存在独立稀疏载荷 `motion_previews` 中，
/// 行内只留下标，稠密行保持紧凑。
#[derive(Clone, Copy, Debug)]
pub(crate) struct MotionCacheEntry {
    pub(crate) vehicle: crate::VehicleHandle,
    pub(crate) update_sequence: usize,
    pub(crate) gate_reachable: Option<bool>,
    pub(crate) horizon: Option<LeaderQueryHorizon>,
    pub(crate) preview_index: Option<std::num::NonZeroU32>,
    pub(crate) basis_index: Option<std::num::NonZeroU32>,
}

impl MotionCacheEntry {
    /// 本行在 `previews` 中的完整预览。
    pub(crate) fn preview(self, previews: &[MotionPreview]) -> Option<MotionPreview> {
        self.preview_index
            .and_then(|index| previews.get(index.get() as usize - 1))
            .copied()
    }

    /// 写入本行完整预览：已有下标时原位覆盖，否则追加；追加失败时本行不带
    /// 预览，消费者照常重算。
    pub(crate) fn set_preview(
        &mut self,
        previews: &mut Vec<MotionPreview>,
        preview: MotionPreview,
    ) {
        if let Some(slot) = self
            .preview_index
            .and_then(|index| previews.get_mut(index.get() as usize - 1))
        {
            *slot = preview;
        } else {
            self.preview_index = store_motion_payload(previews, preview);
        }
    }
}

/// 同一拍初状态上的完整运动预览；在新增停止约束后消费前复核。
#[derive(Clone, Copy, Debug)]
pub(crate) struct MotionPreview {
    pub(crate) next: super::vehicle_store::MotionValue,
    waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
    /// 预览计算时已并入的拍初资源停止目标（R6-1）：P5 复用必须能证明
    /// 同一目标仍然成立或被更严目标覆盖，不能把「预览多刹了」当作
    /// 「P5 无资源约束」的证据。
    conflict_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
    bounds: MotionBounds,
}

/// 跨 P2/P5 保存实际消费者已经查询的基础数据，不保存第二套车辆正本。
#[derive(Clone, Copy, Debug)]
pub(crate) struct MotionBasis {
    vehicle: crate::VehicleHandle,
    route: crate::RouteHandle,
    profile: VehicleProfileOrdinal,
    cursor: u32,
    progress_mm: u32,
    delta_bits: u32,
    parking_binding: Option<ParkingBinding>,
    inputs: MotionInputs,
}

/// 稀疏载荷（基础输入、完整预览）只为实际消费者增长；可选复用分配失败时
/// 不保存，由消费者重算。返回从 1 起的下标。
pub(crate) fn store_motion_payload<T>(
    payloads: &mut Vec<T>,
    payload: T,
) -> Option<std::num::NonZeroU32> {
    let index = std::num::NonZeroU32::new(u32::try_from(payloads.len().checked_add(1)?).ok()?)?;
    if payloads.try_reserve(1).is_err() {
        return None;
    }
    payloads.push(payload);
    Some(index)
}

/// 仅为当前消费者准备数值输入；跨阶段复用时才附加完整来源证明。
#[derive(Clone, Copy, Debug)]
struct MotionInputs {
    speed_mm_s: u32,
    desired_mm_s: u32,
    current_limit_mm_s: u32,
    speed_drop_first: usize,
    min_gap_mm: u32,
    time_headway: f32,
    max_accel: f32,
    comfort_decel: f32,
    emergency_decel: f32,
    leader_gap: Option<i64>,
    /// 借道跟车不得用最后的 1 mm 吸收硬投影。停车界已含同一份容差。
    retain_gap: bool,
    /// 拍初可行的整数停车界，含共用进口的上游前视。浮点跟车仍用真实前车。
    follower_room_um: u64,
    /// 前车拍初已提交速度；只供 IDM 接近速度项（vehicle-following §9）。
    leader_speed_mm_s: u32,
    /// 本车拍初微米余数；进入 §10.2 整数停车界。
    carry_um: u16,
    route_end: BoundedDistance,
    movement_stop: Option<BoundedDistance>,
    parking_brake: Option<BoundedDistance>,
    parking: Option<(ParkingReservation, BoundedDistance)>,
    edge_length_mm: u32,
    permitted_for_hard_room: bool,
    envelope_m: f32,
    proposal: Option<(f32, f32)>,
}

impl MotionBasis {
    fn matches(
        &self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        parking_binding: Option<ParkingBinding>,
    ) -> bool {
        let position = state.position();
        self.vehicle == state.handle()
            && self.route == state.route()
            && self.profile == state.profile()
            && self.cursor == position.route_edge_index
            && self.progress_mm == position.progress_mm
            && self.inputs.speed_mm_s == state.speed_mm_s()
            && self.inputs.carry_um == position.carry_um
            && self.delta_bits == delta_s.to_bits()
            && self.parking_binding == parking_binding
    }
}

struct MotionLimits {
    stop: Option<BoundedDistance>,
    /// 位置屏障（未授权、无已知阻塞的最近资源入口）：只截断位移与跨门，
    /// 不参与速度归约；耗尽拍按屏障源取紧急衰减（F2' 复审修）。
    barrier: Option<BoundedDistance>,
    hard_room_mm: u32,
}

/// 资源停止源二分（#1272 合同 §3.1.1，F2'/R4 复审修）：未授权入口对未持有
/// 者是**位置屏障**——本拍不得越过（hard_room 截断 + 跨门谓词），「尚未
/// 申请且无已知阻塞的入口不因『没有 grant』自行制造停止目标」；已知阻塞
/// （Conflict 区被他人占用或持有、等待区容量或物理存储不足、P4 本拍明确
/// 拒绝）在制动窗内即形成参与速度归约的**停止目标**。两者可以是不同入口
/// ——近处空闲入口只作屏障，不遮挡窗内更远的已知阻塞（R4-2）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResourceBarrier {
    /// 最近未授权入口：位置屏障。
    pub(crate) constraint: crate::kernel::waiting::WaitingStopConstraint,
    /// 制动窗内最近的已知阻塞停止目标；`None` 表示窗内无已知阻塞。
    pub(crate) stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
}

/// 拍初资源停止查询（[`StepReadView::resource_stop_at`]）的裁决覆盖层
/// （#1272 R6-1 复审修）：P5 叠加 P4 本拍裁决（grant 授权门 / NoGrant
/// 停止门）；P2/P3 申请预览按合同 §3.1.1 排除本次待申请资源**自身的**
/// 停止目标（若获批该目标即解除，位置屏障不受影响），其余资源的停止
/// 义务仍然有效。制动查询范围与资源申请范围分别控制。
#[derive(Clone, Copy, Default)]
pub(crate) struct ResourceStopOverlay {
    /// P4 本拍已授权门（Granted）：扫描按已授权跳过。
    pub(crate) grant_hop: Option<u32>,
    /// P4 本拍 Conflict 明确拒绝门（NoGrant）：并入停止目标。
    pub(crate) conflict_denied_hop: Option<u32>,
    /// P4 本拍 Waiting 明确拒绝门（NoGrant）：并入停止目标。
    pub(crate) waiting_denied_hop: Option<u32>,
    /// 申请预览排除自身停止目标的门（Conflict 与 Waiting 同门一并排除）。
    pub(crate) exclude_stop_hop: Option<u32>,
}

/// 资源停止查询读取的冲突面：本拍裁决叠加、Conflict 只读面与本拍已签发通行段。
#[derive(Clone, Copy)]
pub(in crate::kernel) struct ResourceStopSurface<'a> {
    pub(in crate::kernel) overlay: ResourceStopOverlay,
    pub(in crate::kernel) conflict_read: crate::kernel::conflict::ConflictRead<'a>,
    pub(in crate::kernel) staged: crate::kernel::conflict_tick::StagedPassages<'a>,
}

impl MotionLimits {
    /// 同一耗尽边界上的前车或停车到位要求零速，其他停止源按紧急制动衰减。
    fn exhausted_speed_cap(&self, inputs: &MotionInputs, delta_s: f32) -> u32 {
        let leader_room = inputs
            .leader_gap
            .map(|gap| snapshot_leader_room_mm(gap, inputs.min_gap_mm));
        // leader 同界：几何投影独立要求零速，最严格。
        if leader_room == Some(self.hard_room_mm) {
            return 0;
        }
        // 停车入口绑定当前边界（距离恰等于 hard_room）：到位零速义务。
        let parking_binds = inputs.parking.is_some_and(|(_, distance)| {
                matches!(distance, BoundedDistance::Finite(mm) if mm == self.hard_room_mm)
            });
        if parking_binds {
            return 0;
        }
        // 停止源绑定当前边界（距离恰等于 hard_room，且非 parking/leader）：
        // 紧急衰减。
        let stop_binds =
            matches!(self.stop, Some(BoundedDistance::Finite(mm)) if mm == self.hard_room_mm);
        // 位置屏障绑定当前边界（未授权、无已知阻塞）：等待授权期间按
        // 紧急衰减耗尽，不一拍清零（F2'：#1272 语义同样适用于屏障等待）。
        let barrier_binds = matches!(
            self.barrier,
            Some(BoundedDistance::Finite(mm)) if mm == self.hard_room_mm
        );
        if !stop_binds && !barrier_binds {
            return 0;
        }
        barrier_speed_cap(inputs.speed_mm_s, inputs.emergency_decel, delta_s)
    }
}

pub(super) fn barrier_speed_cap(speed_mm_s: u32, emergency_decel: f32, delta_s: f32) -> u32 {
    let rate_mm_s2 = (emergency_decel * 1_000.0) as u64;
    speed_mm_s.saturating_sub((rate_mm_s2 as f64 * f64::from(delta_s)) as u32)
}

impl MotionInputs {
    /// 车头接近他车的横移保护时，提交位移和终速必须给下一拍留足服务制动空间。
    /// 浮点运动和整数停车保持可能分别量化梯形行程，取两者的上界。
    fn preserve_handoff_clearance(
        &mut self,
        distance_mm: u32,
        selected_path: bool,
        dt: u64,
        delta_s: f32,
    ) -> Option<()> {
        let budget_um = u64::from(distance_mm) * 1_000;
        let safe_quantize = self.follower_room_um != laneflow_motion_kernel::NO_FOLLOWER_ROOM;
        let fits = |speed: f32| {
            let next = quantize_mm(safe_quantize, speed)?;
            let float_travel = (si_speed(self.speed_mm_s) + speed) * 0.5 * delta_s;
            let float_um = quantize_um(safe_quantize, float_travel)?;
            let twice_travel_um = (u64::from(self.speed_mm_s) + u64::from(next)).checked_mul(dt)?;
            let stop = super::handoff::braking::service_stop_distance_um(
                next,
                dt,
                self.comfort_decel,
                self.min_gap_mm,
            )?;
            if selected_path {
                // 下一拍拍初独立重算剩余轨迹下界（毫米向下取整）和所需停车距离
                // （毫米向上取整）。本拍占用的行程和下拍所需空间须分别取整。
                let travel_um = float_um.max(twice_travel_um.div_ceil(2));
                let travel_mm =
                    super::handoff::braking::stop_from_cursor_mm(Some(travel_um), self.carry_um)?;
                return Some(
                    travel_mm.saturating_add(stop.div_ceil(1000)) <= u64::from(distance_mm),
                );
            }
            Some(
                stop.checked_add(float_um.max(twice_travel_um / 2))
                    .and_then(|total| total.checked_add(u64::from(self.carry_um)))
                    .is_some_and(|total| total <= budget_um),
            )
        };
        let gain = (f64::from(self.max_accel) * dt as f64).ceil() as u32;
        let peak = self
            .speed_mm_s
            .saturating_add(gain)
            .min(self.desired_mm_s.max(self.speed_mm_s));
        // 包含浮点运动提案在最大加速或限速处的整数舍入格。
        if fits(si_speed(peak.saturating_add(1)))? {
            return Some(());
        }
        let (travel, speed) = self.raw_proposal(delta_s)?;
        // 连整拍减到零的梯形都放不下时，继续二分已无解。保护边界已计入
        // movement_stop，由普通内核处理拍内停稳、紧急制动和位移硬上限。
        if fits(speed)? || !fits(0.)? {
            self.proposal = Some((travel, speed));
            return Some(());
        }
        let mut low = 0;
        let mut high = quantize_mm(false, speed)?;
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            if fits(si_speed(middle))? {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        let next = speed.min(si_speed(low));
        self.proposal = Some(((si_speed(self.speed_mm_s) + next) * 0.5 * delta_s, next));
        Some(())
    }

    fn limits(
        &self,
        progress_mm: u32,
        waiting: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict: Option<ResourceBarrier>,
        leader_constraint_only: bool,
    ) -> MotionLimits {
        let mut stop = self.movement_stop;
        // F2' 复审修（合同 §3.1.1）：资源停止源二分——未授权且无已知阻塞
        // 的入口只是位置屏障（hard_room 截断 + 跨门谓词），不参与速度
        // 归约；已知阻塞（被他人占用或持有、等待区满载）才并入停止目标。
        let barrier = conflict.map(|b| b.constraint);
        let conflict_stop = conflict.and_then(|b| b.stop);
        for constraint in [waiting, conflict_stop].into_iter().flatten() {
            if stop.is_none_or(|old| stop_is_nearer_or_equal(constraint.distance, old)) {
                stop = Some(constraint.distance);
            }
        }
        // 屏障不并入 stop 时单独截断位移（本拍不得越过屏障线）。
        let mut room_stop = stop;
        if let Some(constraint) = barrier
            && room_stop.is_none_or(|old| stop_is_nearer_or_equal(constraint.distance, old))
        {
            room_stop = Some(constraint.distance);
        }
        let ordinary_room = if leader_constraint_only {
            self.leader_gap.map_or(u32::MAX, |gap| {
                snapshot_leader_room_mm(gap, self.min_gap_mm)
            })
        } else {
            hard_room_mm(
                self.leader_gap,
                self.min_gap_mm,
                room_stop,
                self.route_end,
                self.edge_length_mm,
                progress_mm,
                self.permitted_for_hard_room,
            )
        };
        if let Some(brake) = self.parking_brake
            && stop.is_none_or(|s| stop_is_nearer_or_equal(brake, s))
        {
            stop = Some(brake);
        }
        let hard_room_mm = if self.retain_gap {
            ordinary_room.min(
                self.leader_gap
                    .map_or(u32::MAX, |gap| snapshot_leader_room_mm(gap, 1)),
            )
        } else {
            ordinary_room
        };
        MotionLimits {
            stop,
            barrier: barrier.map(|b| b.distance),
            hard_room_mm,
        }
    }

    /// vehicle-following §10.2 整数停车界（µm）；无前车为 `None`。
    fn safe_room_um(&self) -> Option<u64> {
        self.leader_gap
            .map(|gap| follower_safe_room_um(gap, self.min_gap_mm, self.carry_um))
    }

    /// 运动内核读取的停车界（米，安全方向收缩）；无前车为 `+∞`。
    fn safe_room_m(&self) -> f32 {
        self.safe_room_um().map_or(f32::INFINITY, safe_room_meters)
    }

    fn raw_proposal(&self, delta_s: f32) -> Option<(f32, f32)> {
        self.proposal.or_else(|| {
            #[cfg(test)]
            note_columnar_work(1, 1);
            iidm_step(&laneflow_motion_kernel::ProposalInput {
                speed_m_s: si_speed(self.speed_mm_s),
                desired_m_s: si_speed(self.desired_mm_s),
                leader_m: leader_gap_m(self.leader_gap),
                leader_speed_m_s: si_speed(self.leader_speed_mm_s),
                min_gap_m: si_meters(self.min_gap_mm),
                time_headway: self.time_headway,
                max_accel: self.max_accel,
                comfort_decel: self.comfort_decel,
                emergency_decel: self.emergency_decel,
                delta_s,
            })
        })
    }
}

/// 新生成用来对照求解器本拍硬截断的预测。不是步进结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlacementMotion {
    pub(crate) committed_travel_mm: u32,
    pub(crate) hard_clamped: bool,
    /// 这一拍够得到、已经拒绝车辆的入口离车头的距离。尚未裁决的入口不算。
    pub(crate) refused_entry: Option<BoundedDistance>,
}

/// 新生成这一拍的入口硬截断。空结果不是停车点。材料不齐不假装有人来抢。
#[derive(Clone, Copy, Debug)]
enum AdmissionPreview {
    Clear,
    Stop(crate::kernel::waiting::WaitingStopConstraint),
    /// 本拍先在更近的入口获准，这道入口要到下一拍才裁决。它挡住本拍的位置，但还没有拒绝车辆。
    Undecided(crate::kernel::waiting::WaitingStopConstraint),
    Unprovable,
    /// 预检自己的临时表分配失败。不是交通上的停不住。
    Alloc,
}

/// `placement_motion` 没能给出运动结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlacementMotionError {
    Unprovable,
    Alloc,
}

/// 还没提交的车，对更早申请者和已有车下游的这一拍覆盖。
#[derive(Clone, Copy)]
struct CandidateOverlay<'a> {
    incoming: &'a [ApproachNote],
    obstacle: Option<NewVehicle<'a>>,
}

/// 这一辆还没提交的车，对已经在路上的车多出来的压力。
pub(crate) struct IncomingPressure<'a> {
    pub(crate) approaches: &'a [ApproachNote],
    pub(crate) ranks: &'a [(usize, ContenderRank, u32)],
    pub(crate) waiting: Option<(usize, u32, crate::kernel::state::WaitingEntrant)>,
    pub(crate) candidate: &'a VehicleState,
    /// 新车提交后将得到的更新次序。
    pub(crate) candidate_sequence: u32,
    /// 新车这一拍自己的停车点。整次生成只算一遍。
    pub(crate) candidate_blocked_at: Option<u32>,
    /// 新车在自己第一处够得到的入口上占得上的下游。整次生成只算一遍。
    pub(crate) candidate_claims: &'a [DownstreamInterval],
    /// 新车在这些声明之后须留出的间距。
    pub(crate) candidate_gap_mm: u32,
}

/// 还没提交的新车在这一拍的申请和它的结果。
#[derive(Clone, Copy)]
pub(crate) struct NewcomerRequest<'a> {
    pub(crate) state: &'a VehicleState,
    /// 提交后将得到的更新次序。
    pub(crate) update_sequence: u32,
    pub(crate) ranks: &'a [(usize, ContenderRank, u32)],
    pub(crate) granted: bool,
    pub(crate) claims: &'a [DownstreamInterval],
    pub(crate) gap_mm: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum YieldAdmission {
    Clear,
    Stop,
    Unprovable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitingGrant {
    Granted,
    Denied,
    Unprovable,
}

/// 由共同运动内核产生的复用证明；缺失证明时只能复用完全相同的约束。
#[derive(Clone, Copy, Debug)]
enum MotionBounds {
    Unknown,
    HardStopped,
    Travel {
        meters: f32,
        proposed_mm: u64,
        committed_mm: u32,
        exhausted: bool,
        /// #1272 停止目标制动前视窗（毫米向上取整）；新目标在窗外才不改变
        /// 速度归约与停稳分支。不可证明时为 `u64::MAX`，复用一律失败。
        window_mm: u64,
    },
}

/// P2 分发槽内的紧凑预览结果：完整预览暂存在本块的预览载荷中，槽内只留
/// 块内下标（与 `basis_index` 同法），协调器规范消费时移入 `motion_previews`。
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaitingPreviewSlot {
    pub(crate) gate_reachable: Option<bool>,
    pub(crate) horizon: Option<LeaderQueryHorizon>,
    pub(crate) preview_index: Option<std::num::NonZeroU32>,
    pub(crate) basis_index: Option<std::num::NonZeroU32>,
}

/// P2 第一遍逐车独立预览的暂存输出。协调器按 Active 顺序规范消费；
/// 需要 `next` 时从 `preview` 提取（`preview.next`），不复制存储。
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaitingPreviewEntry {
    pub(crate) gate_reachable: Option<bool>,
    pub(crate) horizon: Option<LeaderQueryHorizon>,
    pub(crate) preview: Option<MotionPreview>,
    pub(crate) basis_index: Option<std::num::NonZeroU32>,
}

pub(crate) use self::motion::WaitingStopError;
use crate::kernel::conflict_tick::{ConflictInvariant, GateInvariant};

/// P2 与 P3 早段的逐车结果保持局部，到规范消费时才产生公开诊断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewError {
    Invariant(GateInvariant),
    NonFiniteMotion,
}

impl From<WaitingStopError> for PreviewError {
    fn from(_: WaitingStopError) -> Self {
        Self::Invariant(GateInvariant::Waiting)
    }
}

impl From<ConflictInvariant> for PreviewError {
    fn from(_: ConflictInvariant) -> Self {
        Self::Invariant(GateInvariant::Conflict)
    }
}

impl From<GateInvariant> for PreviewError {
    fn from(value: GateInvariant) -> Self {
        Self::Invariant(value)
    }
}

impl From<PreviewError> for StepError {
    fn from(value: PreviewError) -> Self {
        match value {
            PreviewError::Invariant(reason) => reason.into(),
            PreviewError::NonFiniteMotion => Self::NonFiniteMotion,
        }
    }
}

pub(crate) type WaitingPreviewResult = Result<WaitingPreviewSlot, PreviewError>;

impl MotionPreview {
    pub(crate) fn with_waiting_stop(
        mut self,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
    ) -> Option<Self> {
        if !self.accepts_waiting_stop(waiting_stop) {
            return None;
        }
        self.waiting_stop = waiting_stop;
        Some(self)
    }

    fn accepts_waiting_stop(
        &self,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
    ) -> bool {
        // 只能证明新增约束不改变结果；移除或替换已经参与计算的约束必须重算。
        self.waiting_stop == waiting_stop
            || (self.waiting_stop.is_none()
                && waiting_stop.is_some_and(|stop| {
                    // Waiting membership 的停车点是真实停止目标。
                    self.unaffected_by(ResourceBarrier {
                        constraint: stop,
                        stop: Some(stop),
                    })
                }))
    }

    fn reuse(
        &self,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
    ) -> Option<super::vehicle_store::MotionValue> {
        if !self.accepts_waiting_stop(waiting_stop) {
            return None;
        }
        let Some(barrier) = conflict_stop else {
            // R6-1：预览并入过拍初停止目标而 P5 无资源约束——「目标已
            // 解除」无法从拍初事实证明（拍初事实在拍内只增不减），重算。
            return self.conflict_stop.is_none().then_some(self.next);
        };
        if Some(barrier.constraint) == waiting_stop {
            return Some(self.next);
        }
        // R5-1 复审修：stop 与缓存 waiting_stop 相同只证明速度目标已被覆盖，
        // 不能证明较近的 constraint 屏障未被越过——位置与跨 hop 判据一律
        // 走下方 unaffected_by，不再在此早退。
        self.unaffected_by(barrier).then_some(self.next)
    }

    fn unaffected_by(&self, stop: ResourceBarrier) -> bool {
        // 位置屏障与速度停止目标分别判界：屏障只要求本拍提案够不到；
        // 停止目标额外要求处于制动前视窗外（窗内改变速度与停稳分支）。
        // 整数几何 §5.1（#1505）：窗口 `Δt·(v+u) + u²/b_c` 不小于本拍行程与舒适
        // 停车距离之和的两倍，窗外目标的 `1000·D − C` 仍大于常规候选的
        // `z + Φ_c(q)` 与 `Φ_c(V)`，舒适档成立、不在差带、常规候选通过，不触发
        // 余数清除或候选改写，与预览的保持结论一致。
        let position_beyond =
            |distance: BoundedDistance, proposed_mm: u64, meters: f32| match distance {
                BoundedDistance::Finite(mm) => {
                    u64::from(mm) > proposed_mm && si_meters(mm) >= meters
                }
                BoundedDistance::BeyondFinite => true,
            };
        let beyond_motion = match self.bounds {
            // 同距离的新约束可能改变停车原因与提交速度，必须重算。
            MotionBounds::Unknown => false,
            // #1272 耗尽速度上界按主导源分档，新约束可能改变主导源；已停稳
            // （速度 0）时各源上界同为 0，零位移结果不变，仍可复用。
            MotionBounds::HardStopped => self.next.speed_mm_s == 0,
            MotionBounds::Travel {
                meters,
                proposed_mm,
                window_mm,
                ..
            } => {
                position_beyond(stop.constraint.distance, proposed_mm, meters)
                    && stop.stop.is_none_or(|constraint| {
                        position_beyond(constraint.distance, proposed_mm, meters)
                            && match constraint.distance {
                                BoundedDistance::Finite(mm) => u64::from(mm) > window_mm,
                                BoundedDistance::BeyondFinite => true,
                            }
                    })
            }
        };
        beyond_motion && self.next.route_edge_index <= stop.constraint.hop
    }
}

/// P5 分发阈值：Active 投影低于该值时融合执行逐车运动；初版保守选择
///（与 P2 同值、独立常量），待增量 E 机制证据登记后校准。只决定本阶段
/// 谁执行，不改变语义、首错、容量和输出。
const MOTION_DISPATCH_MIN_ACTIVE: usize = 1_024;

/// 第二条到达才需要向量。横移重建可以在这里取回普通收集的空缓冲。
#[inline]
pub(super) fn push_parking_arrival(
    arrivals: &mut ParkingArrivals,
    arrival: ParkingArrivalObservation,
    world_id: crate::WorldId,
    spare: Option<&mut Vec<ParkingArrivalObservation>>,
) -> Result<(), StepError> {
    match arrivals {
        ParkingArrivals::Empty => *arrivals = ParkingArrivals::One(arrival),
        ParkingArrivals::One(first) => {
            let mut rows = spare.map(std::mem::take).unwrap_or_default();
            if rows.capacity() < 2 {
                grow_arrivals(&mut rows, 2, world_id)?;
            }
            rows.extend([*first, arrival]);
            *arrivals = ParkingArrivals::Many(rows);
        }
        ParkingArrivals::Many(rows) => {
            if rows.len() == rows.capacity() {
                grow_arrivals(rows, 1, world_id)?;
            }
            rows.push(arrival);
        }
    }
    Ok(())
}

fn grow_arrivals(
    rows: &mut Vec<ParkingArrivalObservation>,
    additional: usize,
    _world_id: crate::WorldId,
) -> Result<(), StepError> {
    #[cfg(test)]
    if motion_injection::arrival_reserve_injected(_world_id) {
        return Err(StepError::ParkingObservationAllocFailed);
    }
    rows.try_reserve(additional)
        .map_err(|_| StepError::ParkingObservationAllocFailed)
}

/// §10.1 跟车查询窗：静止前车最坏情况，SI 有限后 `ceil` 到毫米。
///
/// `bumper_gap_mm` 是后杠间隙接纳窗；`front_query_mm` 是出现记录行走窗
///（`ceil(bumper) + MAX_VEHICLE_LENGTH_MM`）。溢出饱和，禁止缩短行走窗。
/// 非有限输入失败关闭，不得当成「本拍无前车」。
pub(crate) fn leader_query_horizon(
    speed_mm_s: u32,
    profile: VehicleProfileView,
    delta_s: f32,
) -> Option<LeaderQueryHorizon> {
    #[cfg(test)]
    HORIZON_CALCULATIONS.set(HORIZON_CALCULATIONS.get() + 1);
    if !delta_s.is_finite() || delta_s <= 0.0 {
        return None;
    }
    let speed = si_speed(speed_mm_s);
    let accel = profile.max_accel();
    let emergency = profile.emergency_decel();
    let min_gap = si_meters(profile.min_gap_mm());
    let headway = profile.time_headway();
    if ![speed, accel, emergency, min_gap, headway]
        .into_iter()
        .all(f32::is_finite)
    {
        return None;
    }
    if accel < 0.0 || emergency <= 0.0 || min_gap < 0.0 || headway < 0.0 {
        return None;
    }
    let v_upper = speed + accel * delta_s;
    let travel_upper = 0.5 * (speed + v_upper) * delta_s;
    // §10.1：停车界为保留最小间隙处，再加 2 mm 覆盖归零容差与微米余数。
    let hard_horizon =
        min_gap + travel_upper + v_upper * v_upper / (2.0 * emergency) + si_meters(2);
    let comfort_horizon = min_gap + speed * headway;
    let minimum_gap_horizon = min_gap + travel_upper + si_meters(MINIMUM_GAP_TOLERANCE_MM);
    let bumper = hard_horizon.max(comfort_horizon).max(minimum_gap_horizon);
    if !bumper.is_finite() || bumper < 0.0 {
        return None;
    }
    let bumper_gap_mm = ceil_mm(f64::from(bumper))?;
    Some(LeaderQueryHorizon::new(
        bumper_gap_mm,
        bumper_gap_mm.saturating_add(MAX_VEHICLE_LENGTH_MM),
    ))
}

impl crate::kernel::state::WorldState {
    /// 固定步进唯一入口：预检、重建占用索引、准备并原子提交一拍。
    pub(crate) fn step_vehicles(
        &mut self,
        input: TickInput,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<StepOutcome, StepError> {
        self.step_vehicles_with_handoffs(input, &[], execution)
    }

    pub(crate) fn step_vehicles_with_handoffs(
        &mut self,
        input: TickInput,
        requests: &[crate::RouteHandoffRequest],
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<StepOutcome, StepError> {
        self.workspace.clear_motion_cache();
        #[cfg(test)]
        let preflight_timer =
            super::performance_profile::begin(super::performance_profile::Stage::Preflight);
        #[cfg(feature = "execution-evidence")]
        let preflight_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::Preflight);
        let expected = self.binding.config.fixed_delta_time_ms();
        if input.delta_time_ms != expected {
            return Err(StepError::DeltaMismatch {
                expected_delta_time_ms: expected,
                actual_delta_time_ms: input.delta_time_ms,
            });
        }
        // 完整校验移到入口：账本对得上时只核对上拍写过资格与命令改过的车位。
        let generation = self.binding.world_generation;
        let sequence = self.committed.observation_state_sequence;
        let valid = if self
            .workspace
            .committed_check
            .begin_step(generation, sequence)
        {
            self.conflict_slots_valid(self.workspace.committed_check.slots(), execution)
        } else {
            self.conflict_state_valid_with(execution)
        };
        if !valid {
            return Err(StepError::ConflictInvariantViolation);
        }
        let tick_index = self
            .committed
            .tick_index
            .checked_add(1)
            .ok_or(StepError::Overflow)?;
        let time_ms = self
            .committed
            .time_ms
            .checked_add(expected)
            .ok_or(StepError::Overflow)?;
        let observation_state_sequence = self
            .committed
            .observation_state_sequence
            .checked_next()
            .ok_or(StepError::ObservationStateSequenceExhausted)?;
        let delta_s = expected as f32 / 1_000.0;
        #[cfg(test)]
        drop(preflight_timer);
        #[cfg(feature = "execution-evidence")]
        drop(preflight_evidence);
        #[cfg(test)]
        let occupancy_timer =
            super::performance_profile::begin(super::performance_profile::Stage::Occupancy);
        #[cfg(feature = "execution-evidence")]
        let occupancy_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::Occupancy);
        self.rebuild_occupancy_index_with(
            execution.filter(|pool| pool.parallel_vehicle_rows(self.committed.live_order.len())),
        )?;
        self.derived
            .conflict
            .ensure_downstream_index(&self.committed.conflict)
            .map_err(|error| match error {
                super::conflict::ConflictAcquireError::ScratchAllocFailed => {
                    StepError::ConflictScratchAllocFailed
                }
                _ => StepError::ConflictInvariantViolation,
            })?;
        #[cfg(test)]
        drop(occupancy_timer);
        #[cfg(feature = "execution-evidence")]
        drop(occupancy_evidence);
        let plan = self.step_workspace().prepare_commit(
            delta_s,
            tick_index,
            time_ms,
            observation_state_sequence,
            requests,
            execution,
        );
        // prepare 的任一首错（包括 Waiting 预选失败）都丢弃本拍输入与证明。
        self.workspace.committed_check.end_step();
        self.workspace
            .committed_check
            .reserve(self.derived.active_order.len());
        self.workspace.clear_motion_cache();
        let plan = plan?;
        #[cfg(test)]
        {
            let callback = BEFORE_COMMIT.with(|slot| slot.borrow_mut().take());
            if let Some(callback) = callback {
                callback();
            }
        }
        Ok(self.committed_mut().commit(plan))
    }

    /// 测试专用：无 Waiting/Conflict 停车约束地推进一步活动车辆。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle(
        &self,
        state: VehicleState,
        delta_s: f32,
    ) -> Option<VehicleState> {
        self.read_view().advance_active_vehicle(state, delta_s)
    }

    /// 测试专用：读本拍占用索引上的前保险杠间隙。不是生产热路径。
    ///
    /// 使用与 `advance_active_vehicle` 相同的公式窗。公式非有限时 panic，
    /// 不得把失败关闭写成「本拍无前车」。调用前必须已 `rebuild_occupancy_index`。
    #[cfg(test)]
    pub(crate) fn leader_bumper_gap(
        &self,
        follower: &VehicleState,
        edges: &[LaneEdgeOrdinal],
        lengths: &[u32],
    ) -> Option<i64> {
        self.read_view().leader_bumper_gap(follower, edges, lengths)
    }

    /// 测试专用：计算该跟车车辆本拍的跟车前视查询窗。
    #[cfg(test)]
    pub(crate) fn leader_query_horizon_for(&self, follower: &VehicleState) -> LeaderQueryHorizon {
        self.read_view().leader_query_horizon_for(follower)
    }

    /// `cfg(test)` 全扫描再按 `bumper_gap_horizon` 过滤，不是生产热路径。
    #[cfg(test)]
    pub(crate) fn leader_bumper_gap_scan(
        &self,
        follower: &VehicleState,
        edges: &[LaneEdgeOrdinal],
        lengths: &[u32],
    ) -> Option<i64> {
        self.read_view()
            .leader_bumper_gap_scan(follower, edges, lengths)
    }

    /// 测试专用：判断该机动门对指定车辆配置是否拒绝并停车。
    #[cfg(test)]
    pub(crate) fn gate_is_restrictive(
        &self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> bool {
        self.read_view().gate_is_restrictive(gate, profile)
    }

    /// 测试专用：按当前已提交信号求值机动门的策略决定。
    #[cfg(test)]
    pub(crate) fn gate_policy_decision(
        &self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> crate::GatePolicyDecision {
        self.read_view().gate_policy_decision(gate, profile)
    }
}

/// 完整性证明仅在本模块创建；借用尚未释放便消费，不能跨 step 保存或重用。
/// 其余已校验的转移、批次和信号留在同一世界的 Workspace，避免复制工作集。
struct CommitPlan {
    handoffs: Vec<super::handoff::execution::ActiveRouteHandoff>,
    handoff_plans: Vec<std::sync::Arc<super::handoff::execution::PreparedRouteHandoff>>,
    changed_handoffs: bool,
    updates: super::motion_updates::MotionUpdates,
    parking_arrivals: ParkingArrivals,
    tick_index: u64,
    time_ms: u64,
    observation_state_sequence: crate::ObservationStateSequence,
}

impl crate::kernel::phase::StepWorkspace<'_> {
    fn prepare_commit(
        &mut self,
        delta_s: f32,
        tick_index: u64,
        time_ms: u64,
        observation_state_sequence: crate::ObservationStateSequence,
        requests: &[crate::RouteHandoffRequest],
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<CommitPlan, StepError> {
        #[cfg(test)]
        let waiting_timer =
            super::performance_profile::begin(super::performance_profile::Stage::WaitingPrepare);
        #[cfg(feature = "execution-evidence")]
        let waiting_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::WaitingPrepare);
        self.prepare_waiting_step(delta_s, execution)?;
        #[cfg(test)]
        drop(waiting_timer);
        #[cfg(feature = "execution-evidence")]
        drop(waiting_evidence);
        let serial_checkpoint = self.workspace.conflict.serial_checkpoint();
        let mut updates = std::mem::take(&mut self.workspace.motion_next);
        updates.clear();
        // 两份提交缓冲交替使用，稳态不重新分配。
        let mut handoffs = std::mem::take(&mut self.workspace.handoff_buffers.next);
        let mut handoff_plans = std::mem::take(&mut self.workspace.handoff_buffers.next_plans);
        handoffs.clear();
        handoff_plans.clear();
        let mut changed_handoffs = false;
        let parking_arrivals = match self.stage_vehicle_transitions_with_handoffs(
            delta_s,
            tick_index,
            time_ms,
            &mut updates,
            HandoffStaging {
                requests,
                handoffs: &mut handoffs,
                plans: &mut handoff_plans,
                changed_handoffs: &mut changed_handoffs,
            },
            execution,
        ) {
            Ok(arrivals) => arrivals,
            Err(error) => {
                self.rollback_waiting_step();
                self.committed
                    .prepare_conflict(&mut self.derived, &mut self.workspace.conflict)
                    .discard_staged();
                self.workspace.conflict_grants.clear();
                // grant 不离开本次准备；先丢弃所有凭证，再恢复失败 attempt 的额度。
                self.workspace.conflict.restore_serial(serial_checkpoint);
                self.workspace.conflict_staged_decisions.clear();
                self.workspace.conflict_passage_transitions.clear();
                self.workspace.clear_motion_cache();
                updates.clear();
                self.workspace.motion_next = updates;
                self.workspace
                    .handoff_buffers
                    .recycle(handoffs, handoff_plans);
                return Err(error);
            }
        };
        Ok(CommitPlan {
            handoffs,
            handoff_plans,
            changed_handoffs,
            updates,
            parking_arrivals,
            tick_index,
            time_ms,
            observation_state_sequence,
        })
    }
}

impl crate::kernel::phase::CommittedStateMut<'_> {
    /// P7 唯一入口：只消费已经完整校验的计划，不再返回 StepError。
    fn commit(mut self, plan: CommitPlan) -> StepOutcome {
        #[cfg(test)]
        let _commit_timer =
            super::performance_profile::begin(super::performance_profile::Stage::Commit);
        #[cfg(feature = "execution-evidence")]
        let _commit_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::Commit);
        // W5-B：P7 分配窗口计量（cfg(test)，生产构建无此代码）。
        #[cfg(test)]
        let _p7_alloc_window = begin_commit_alloc_window();
        let CommitPlan {
            handoffs,
            handoff_plans,
            changed_handoffs,
            mut updates,
            parking_arrivals,
            tick_index,
            time_ms,
            observation_state_sequence,
        } = plan;
        // 以下提交仅消费已预留、已验证的转移；没有可恢复错误出口。
        self.commit_conflict_transitions(&updates, time_ms);
        self.commit_waiting_removals(&updates);
        // 日志开启期间，TICK 记录在状态写回前开帧、写回后闭帧；无变化条目被过滤，
        // 零变化步进仍保留空记录（tick/时间是候选时钟与摘要头部的收敛依据）。
        let mut migration_journal = self.journal.take();
        if let Some(journal) = migration_journal.as_mut() {
            if changed_handoffs {
                journal.mark_active_handoff();
            }
            journal.begin_tick(tick_index, time_ms);
            for (slot, next) in updates.iter(&self.committed.vehicles) {
                let previous = self.committed.vehicles.slot(slot).state;
                if !previous.as_ref().is_some_and(|old| *old == next) {
                    if let Some(delta) =
                        VehicleDelta::from_state(&next, self.read_view().compiled_route(next.route))
                    {
                        journal.tick_entry(&delta);
                    } else {
                        journal.refuse_invalid_vehicle(next.handle().index());
                    }
                }
            }
            for claims in self
                .workspace
                .waiting_claims
                .chunk_by(|left, right| left.zone == right.zone)
            {
                #[cfg(test)]
                crate::kernel::waiting::count_waiting_work(|counts| counts.journal_zones += 1);
                let zone = claims[0].zone;
                journal.tick_waiting_zone(zone, self.workspace.waiting_next_counters[zone.index()]);
            }
            self.write_conflict_tick_journal(journal, &updates);
            journal.finish_tick();
        }
        *self.journal = migration_journal;
        let retired = std::mem::replace(&mut self.committed.handoffs, handoffs);
        let retired_plans = std::mem::replace(&mut self.derived.handoff_plans, handoff_plans);
        self.workspace
            .handoff_buffers
            .recycle(retired, retired_plans);
        updates.publish(&mut self.committed.vehicles);
        self.commit_waiting_additions(&updates);
        self.committed.settle_clearing_duties();
        self.commit_conflict_step();
        updates.clear();
        self.workspace.motion_next = updates;
        let vehicles = &self.committed.vehicles;
        self.derived
            .active_order
            .retain(|handle| vehicles.active_row(*handle).is_some());
        self.derived.spawn_overlap.mark_stale();
        self.committed.tick_index = tick_index;
        self.committed.time_ms = time_ms;
        self.committed.observation_state_sequence = observation_state_sequence;
        core::mem::swap(
            &mut self.committed.signal_aspects,
            &mut self.workspace.next_signal_aspects,
        );
        self.workspace.frontier_maintenance.publish();
        let slots = self
            .workspace
            .conflict_table_writes
            .committed_slots(self.committed.conflict_eligibility.version());
        self.workspace.committed_check.after_step(
            self.binding.world_generation,
            observation_state_sequence,
            slots,
        );
        StepOutcome::new(tick_index, time_ms, parking_arrivals)
    }
}

impl crate::kernel::phase::StepWorkspace<'_> {
    /// 普通游标已触及终点时，按相同 P5 约束取回路线行走与生命周期归零前的运动预算。
    /// 只对仍须沿真实曲线裁决的完成提案重算，各物理行无需常驻额外运动列。
    pub(super) fn handoff_motion_at_ordinary_end(
        &self,
        state: VehicleState,
        grants: &super::handoff::execution::HandoffGrants,
    ) -> Result<(u32, u64), StepError> {
        let world = super::phase::StepReadView {
            handoff_grants: Some(grants),
            ..self.read_view()
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1000.;
        let mut budget = (0, 0);
        world
            .calculate_active_vehicle_motion(
                state,
                delta_s,
                MotionStops {
                    waiting_stop: self.waiting_stop_for(&state)?,
                    conflict_stop: self.motion_conflict_stop_for(&state, delta_s)?,
                    ..MotionStops::default()
                },
                MotionQuery {
                    parking_binding: self.committed.parking.binding(state.handle),
                    ..MotionQuery::default()
                },
                None,
                MotionOutputs {
                    before_route_walk: Some(&mut budget),
                    ..MotionOutputs::default()
                },
            )
            .ok_or(StepError::NonFiniteMotion)?;
        Ok(budget)
    }

    /// 从给定前杠游标读取 P5 使用的同一份 Waiting/Conflict 资源裁决。
    pub(crate) fn motion_conflict_stop_for(
        &self,
        state: &VehicleState,
        delta_s: f32,
    ) -> Result<Option<ResourceBarrier>, StepError> {
        let compiled = self
            .compiled_route(state.route)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let profile = self.binding.profiles.get(state.profile);
        MotionTaskView {
            read: self.read_view(),
            waiting_plans: &self.workspace.waiting_plans,
            waiting_plan_by_vehicle: &self.workspace.waiting_plan_by_vehicle,
            conflict_motion_by_vehicle: &self.workspace.conflict_motion_by_vehicle,
            conflict_grants: &self.workspace.conflict_grants,
            conflict_staged: &self.workspace.conflict,
            conflict_next_eligibility: &self.workspace.conflict_next_eligibility,
            motion_cache: &self.workspace.motion_cache,
            motion_previews: &self.workspace.motion_previews,
            motion_bases: &self.workspace.motion_bases,
        }
        .conflict_stop_at(state, delta_s, compiled, profile, None)
        .map_err(Into::into)
    }
}

/// 本拍路线交接在车辆转换中的输入请求与回写位置。
struct HandoffStaging<'a> {
    requests: &'a [crate::RouteHandoffRequest],
    handoffs: &'a mut Vec<super::handoff::execution::ActiveRouteHandoff>,
    plans: &'a mut Vec<std::sync::Arc<super::handoff::execution::PreparedRouteHandoff>>,
    changed_handoffs: &'a mut bool,
}

impl crate::kernel::phase::StepWorkspace<'_> {
    #[cfg(test)]
    pub(super) fn stage_vehicle_transitions(
        &mut self,
        delta_s: f32,
        tick_index: u64,
        time_ms: u64,
        updates: &mut super::motion_updates::MotionUpdates,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<ParkingArrivals, StepError> {
        self.stage_vehicle_transitions_with_handoffs(
            delta_s,
            tick_index,
            time_ms,
            updates,
            HandoffStaging {
                requests: &[],
                handoffs: &mut Vec::new(),
                plans: &mut Vec::new(),
                changed_handoffs: &mut false,
            },
            execution,
        )
    }

    fn stage_vehicle_transitions_with_handoffs(
        &mut self,
        delta_s: f32,
        tick_index: u64,
        time_ms: u64,
        updates: &mut super::motion_updates::MotionUpdates,
        staging: HandoffStaging<'_>,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<ParkingArrivals, StepError> {
        let HandoffStaging {
            requests,
            handoffs,
            plans,
            changed_handoffs,
        } = staging;
        #[cfg(test)]
        let conflict_timer =
            super::performance_profile::begin(super::performance_profile::Stage::ConflictPrepare);
        #[cfg(feature = "execution-evidence")]
        let conflict_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::ConflictPrepare);
        self.prepare_conflict_step(delta_s, tick_index, execution)?;
        #[cfg(test)]
        drop(conflict_timer);
        #[cfg(feature = "execution-evidence")]
        drop(conflict_evidence);
        let grants = self.grant_handoffs(requests, tick_index)?;
        #[cfg(test)]
        injected_step_failure(StepFailpoint::AfterGrants)?;
        if !grants.records.is_empty() {
            // P2 预览没有本拍新增的保护，不能把旧速度或旧运动提案用于 P5。
            self.workspace.clear_motion_cache();
        }
        let mut parking_arrivals = ParkingArrivals::Empty;
        #[cfg(test)]
        let motion_timer =
            super::performance_profile::begin(super::performance_profile::Stage::MotionLoop);
        #[cfg(feature = "execution-evidence")]
        let motion_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::MotionLoop);
        // 与 read_view 相同的字段级只读投影：持有 committed/derived 借用期间
        // 仍可独占 workspace 字段完成发现、槽位写入与规范消费。
        let read = crate::kernel::phase::StepReadView {
            handoff_grants: Some(&grants),
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        };
        let coverage = columnar_motion::prepare(
            self.workspace,
            read,
            execution,
            delta_s,
            &mut parking_arrivals,
            updates,
        )?;
        let mut slots = std::mem::take(&mut self.workspace.handoff_buffers.slots);
        let staged = self.stage_handoffs(
            &grants,
            updates,
            handoffs,
            plans,
            &mut parking_arrivals,
            &mut slots,
        );
        self.workspace.handoff_buffers.slots = slots;
        *changed_handoffs = staged?;
        if self.binding.has_borrowed_turns() {
            self.read_view()
                .validate_borrowed_motion(updates, delta_s)?;
        }
        #[cfg(test)]
        drop(motion_timer);
        #[cfg(feature = "execution-evidence")]
        drop(motion_evidence);
        // Frontier 分类只读本拍运动结果（路线、游标、进度、速度、状态），后续收尾步骤
        // 只改控制记录且保持状态不变；紧接 P5 执行，池线程仍在空转窗口内，不必冷唤醒。
        #[cfg(feature = "execution-evidence")]
        let frontier_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::FrontierClassify);
        crate::kernel::entry_frontier::classify_pending(self, delta_s, updates, execution)?;
        #[cfg(feature = "execution-evidence")]
        drop(frontier_evidence);
        #[cfg(test)]
        let waiting_timer =
            super::performance_profile::begin(super::performance_profile::Stage::WaitingFinalize);
        #[cfg(feature = "execution-evidence")]
        let waiting_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::WaitingFinalize);
        self.finalize_waiting_step(updates)?;
        #[cfg(test)]
        drop(waiting_timer);
        #[cfg(feature = "execution-evidence")]
        drop(waiting_evidence);
        // 决策和运动使用拍初信号；资格与日志必须描述下一提交时刻。
        #[cfg(test)]
        let signal_timer =
            super::performance_profile::begin(super::performance_profile::Stage::Signals);
        #[cfg(feature = "execution-evidence")]
        let signal_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::Signals);
        crate::kernel::world::fill_signal_aspects(
            &self.binding.revision,
            time_ms,
            &mut self.workspace.next_signal_aspects,
        );
        #[cfg(test)]
        drop(signal_timer);
        #[cfg(feature = "execution-evidence")]
        drop(signal_evidence);
        #[cfg(test)]
        let conflict_timer =
            super::performance_profile::begin(super::performance_profile::Stage::ConflictFinalize);
        #[cfg(feature = "execution-evidence")]
        let conflict_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::ConflictFinalize);
        self.complete_resource_rows(updates);
        let finalized = self.finalize_conflict_step_with(updates, execution)?;
        #[cfg(test)]
        drop(conflict_timer);
        #[cfg(feature = "execution-evidence")]
        drop(conflict_evidence);
        #[cfg(test)]
        let output_timer =
            super::performance_profile::begin(super::performance_profile::Stage::WaitingOutputs);
        #[cfg(feature = "execution-evidence")]
        let output_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::WaitingOutputs);
        self.finalize_waiting_outputs(finalized, tick_index, execution)?;
        self.workspace.clear_motion_cache();
        #[cfg(test)]
        drop(output_timer);
        #[cfg(feature = "execution-evidence")]
        drop(output_evidence);
        #[cfg(test)]
        injected_step_failure(StepFailpoint::AfterTransitions)?;
        #[cfg(feature = "execution-evidence")]
        let _validate_evidence =
            super::execution_evidence::stage(super::execution_evidence::Stage::Validate);
        updates.freeze_controls();
        coverage.validate(updates)?;
        #[cfg(test)]
        updates.validate(&self.committed.vehicles)?;
        self.committed.prepare_vehicle_storage(updates)?;
        Ok(parking_arrivals)
    }
}

#[cfg(test)]
#[path = "tests/tick/transaction_tests.rs"]
pub(crate) mod transaction_tests;

#[cfg(test)]
#[path = "tests/tick/motion_reuse_tests.rs"]
mod motion_reuse_tests;

#[cfg(test)]
#[path = "tests/tick/preview.rs"]
mod preview;

#[cfg(test)]
#[path = "tests/tick/barrier_query_tests.rs"]
mod barrier_query_tests;

#[cfg(test)]
#[path = "tests/tick/r5_reuse_tests.rs"]
mod r5_reuse_tests;

#[cfg(test)]
#[path = "phase_equivalence.rs"]
mod phase_equivalence;

/// #1278 整拍级完成顺序强制：P2/P3/P5 池分发换序下成功与失败路径的等价。
#[cfg(test)]
#[path = "tick_completion_order.rs"]
mod tick_completion_order;

#[cfg(test)]
use crate::TrafficWorld;
