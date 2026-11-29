use laneflow_motion_kernel::max_next_speed_for_decel;
mod columnar_motion;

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

use laneflow_static_contract::{LaneEdgeOrdinal, MAX_VEHICLE_LENGTH_MM, VehicleProfileOrdinal};
use laneflow_static_network::{BoundedDistance, VehicleProfileView};

use crate::admin::migration_journal::VehicleDelta;
use crate::kernel::conflict::{
    ApproachEstimate, ConflictAcquireError, ConflictGapOutcome, ConflictLagReference,
    DownstreamInterval, check_gap, derive_downstream_claims_from_plan, intervals_conflict,
};
use crate::kernel::occupancy::LeaderQueryHorizon;
use crate::kernel::state::{ContenderBuilt, ContenderRank};
#[cfg(test)]
use crate::kernel::tables::occupancy_front_gap;
use crate::kernel::tables::{
    CompiledRoute, body_interval_slots, distance_to_occurrence_progress,
    distance_to_occurrence_start, for_each_occupancy_interval, remaining_to_route_end,
};
use crate::kernel::units::{ceil_mm, floor_mm, floor_um, round_mm, round_um};
use crate::kernel::vehicle_store::MotionPosition;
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
    Open(Vec<DownstreamInterval>),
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
        let safe_quantize =
            self.feasible_follower_room_um() != laneflow_motion_kernel::NO_FOLLOWER_ROOM;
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
        MotionLimits {
            stop,
            barrier: barrier.map(|b| b.distance),
            hard_room_mm: ordinary_room,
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

    /// 整数几何 §5 跟车安全量化与已提交速度共同使用的停车界。
    fn feasible_follower_room_um(&self) -> u64 {
        self.safe_room_um()
            .filter(|&room| follower_feasible(self.speed_mm_s, self.emergency_decel, room))
            .unwrap_or(laneflow_motion_kernel::NO_FOLLOWER_ROOM)
    }

    fn raw_proposal(&self, delta_s: f32) -> Option<(f32, f32)> {
        self.proposal.or_else(|| {
            #[cfg(test)]
            note_columnar_work(1, 1);
            iidm_step(
                si_speed(self.speed_mm_s),
                si_speed(self.desired_mm_s),
                leader_gap_m(self.leader_gap),
                si_speed(self.leader_speed_mm_s),
                si_meters(self.min_gap_mm),
                self.time_headway,
                self.max_accel,
                self.comfort_decel,
                self.emergency_decel,
                delta_s,
            )
        })
    }
}

/// 新生成用来对照求解器本拍硬截断的预测。不是步进结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlacementMotion {
    pub(crate) committed_travel_mm: u32,
    pub(crate) hard_clamped: bool,
}

/// 新生成这一拍的入口硬截断。空结果不是停车点。材料不齐不假装有人来抢。
#[derive(Clone, Copy, Debug)]
enum AdmissionPreview {
    Clear,
    Stop(crate::kernel::waiting::WaitingStopConstraint),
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
    incoming: &'a [(crate::ConflictPassageAddress, ApproachEstimate)],
    obstacle: Option<&'a VehicleState>,
}

/// 这一辆还没提交的车，对已经在路上的车多出来的压力。
pub(crate) struct IncomingPressure<'a> {
    pub(crate) approaches: &'a [(crate::ConflictPassageAddress, ApproachEstimate)],
    pub(crate) ranks: &'a [(usize, ContenderRank, u32)],
    pub(crate) waiting: Option<(usize, u32, crate::kernel::state::WaitingEntrant)>,
    pub(crate) candidate: &'a VehicleState,
    /// 新车这一拍自己的停车点。整次生成只算一遍。
    pub(crate) candidate_blocked_at: Option<u32>,
    /// 新车在自己第一处够得到的入口上占得上的下游。整次生成只算一遍。
    pub(crate) candidate_claims: &'a [DownstreamInterval],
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

#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum StepFailpoint {
    AfterGrants,
    AfterTransitions,
    AllocationAfterGrants,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BarrierQueryCounts {
    pub(crate) conflict_scans: u32,
    pub(crate) waiting_entry_scans: u32,
    pub(crate) signal_gates: u32,
    pub(crate) hard_room_permissions: u32,
}

#[cfg(test)]
std::thread_local! {
    pub(super) static STEP_FAILPOINT: std::cell::Cell<Option<StepFailpoint>> = const { std::cell::Cell::new(None) };
    static MOTION_CACHE_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static HORIZON_CALCULATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MOTION_CALCULATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MOTION_CACHE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MOTION_CACHE_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BARRIER_QUERIES: std::cell::Cell<BarrierQueryCounts> = const {
        std::cell::Cell::new(BarrierQueryCounts {
            conflict_scans: 0,
            waiting_entry_scans: 0,
            signal_gates: 0,
            hard_room_permissions: 0,
        })
    };
}

#[cfg(test)]
pub(crate) fn reset_barrier_query_counts() {
    BARRIER_QUERIES.with(|counts| counts.set(BarrierQueryCounts::default()));
}

#[cfg(test)]
pub(crate) fn barrier_query_counts() -> BarrierQueryCounts {
    BARRIER_QUERIES.with(std::cell::Cell::get)
}

#[cfg(test)]
fn note_barrier_query(update: impl FnOnce(&mut BarrierQueryCounts)) {
    BARRIER_QUERIES.with(|counts| {
        let mut current = counts.get();
        update(&mut current);
        counts.set(current);
    });
}

#[cfg(test)]
pub(crate) fn motion_cache_limit() -> usize {
    MOTION_CACHE_LIMIT.get()
}

/// 测试专用：MotionPreview 缓存复用/重算计数；机制测量探针读取，不改变语义。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MotionCacheUse {
    pub(crate) hits: usize,
    pub(crate) misses: usize,
}

#[cfg(test)]
pub(crate) fn motion_cache_use() -> MotionCacheUse {
    MotionCacheUse {
        hits: MOTION_CACHE_HITS.with(std::cell::Cell::get),
        misses: MOTION_CACHE_MISSES.with(std::cell::Cell::get),
    }
}

#[cfg(test)]
fn note_motion_cache_use(hit: bool) {
    if hit {
        MOTION_CACHE_HITS.with(|value| value.set(value.get() + 1));
    } else {
        MOTION_CACHE_MISSES.with(|value| value.set(value.get() + 1));
    }
}

/// P5 分发阈值：Active 投影低于该值时融合执行逐车运动；初版保守选择
///（与 P2 同值、独立常量），待增量 E 机制证据登记后校准。只决定本阶段
/// 谁执行，不改变语义、首错、容量和输出。
const MOTION_DISPATCH_MIN_ACTIVE: usize = 1_024;

// W5-B：P7（commit）分配窗口的 cfg(test) 诊断挂点。生产调用链与签名
// 不变；发布构建零开销零语义变化。Drop 守卫保证单出口正确计量；
// 计数器的读取/存储无堆分配（TLS Cell + 全局计数器读），测试代码的
// 断言与输出全部在窗口外执行。
#[cfg(test)]
thread_local! {
    static COMMIT_ALLOC_WINDOW: core::cell::Cell<Option<(u64, u64)>> =
        const { core::cell::Cell::new(None) };
}

#[cfg(test)]
struct CommitAllocWindowGuard {
    allocations: u64,
    reallocations: u64,
}

#[cfg(test)]
impl Drop for CommitAllocWindowGuard {
    fn drop(&mut self) {
        let stats = stats_alloc::INSTRUMENTED_SYSTEM.stats();
        COMMIT_ALLOC_WINDOW.with(|window| {
            window.set(Some((
                stats
                    .allocations
                    .try_into()
                    .unwrap_or(u64::MAX)
                    .wrapping_sub(self.allocations),
                stats
                    .reallocations
                    .try_into()
                    .unwrap_or(u64::MAX)
                    .wrapping_sub(self.reallocations),
            )));
        });
    }
}

/// 测试专用：读取最近一次 commit 的（allocations, reallocations）窗口。
#[cfg(test)]
pub(crate) fn last_commit_alloc_window() -> Option<(u64, u64)> {
    COMMIT_ALLOC_WINDOW.with(core::cell::Cell::get)
}

#[cfg(test)]
fn begin_commit_alloc_window() -> CommitAllocWindowGuard {
    let stats = stats_alloc::INSTRUMENTED_SYSTEM.stats();
    CommitAllocWindowGuard {
        allocations: stats.allocations.try_into().unwrap_or(u64::MAX),
        reallocations: stats.reallocations.try_into().unwrap_or(u64::MAX),
    }
}

/// 测试专用：P5 本阶段谁执行的计数证据（与 P2 的 WaitingPreviewPathCounts
/// 相互独立，按阶段自己的口径断言；融合/分发/回退互斥）。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MotionPathCounts {
    pub(crate) dispatched: usize,
    pub(crate) fused: usize,
    pub(crate) slot_fallback: usize,
}

#[cfg(test)]
pub(crate) fn motion_path_counts() -> MotionPathCounts {
    MOTION_PATH_COUNTS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn count_motion_path(update: impl FnOnce(&mut MotionPathCounts)) {
    MOTION_PATH_COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

#[cfg(test)]
thread_local! {
    static MOTION_PATH_COUNTS: std::cell::Cell<MotionPathCounts> = const { std::cell::Cell::new(MotionPathCounts { dispatched: 0, fused: 0, slot_fallback: 0 }) };
    static BEFORE_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> = const { std::cell::RefCell::new(None) };
    /// 生产分发阈值为保守 1_024；小场景测试经该守卫强制 P5 真实分发。
    static MOTION_FORCE_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 组合矩阵融合侧入口：强制 P5 保持融合（fuse 优先于 force）。
    static MOTION_FORCE_FUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// join 完成后把槽位改写为缺失的注入位置（完成前沿检出测试）。
    static MOTION_SLOT_GAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// 块级计数诊断开关：开启时分发路径按块记录并汇总四计数；
    /// 关闭时热态分发无 LaneFlow 自有分配（分配证据预算口径）。
    static MOTION_DIAGNOSTICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LAST_MOTION_DISPATCH_STATS: std::cell::Cell<Option<crate::kernel::execution::DispatchStats>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: STEP_FAILPOINT, MOTION_CACHE_LIMIT, HORIZON_CALCULATIONS, MOTION_CALCULATIONS, MOTION_CACHE_HITS, MOTION_CACHE_MISSES, BARRIER_QUERIES, COMMIT_ALLOC_WINDOW, MOTION_PATH_COUNTS, MOTION_FORCE_DISPATCH, MOTION_FORCE_FUSE, MOTION_SLOT_GAP, MOTION_DIAGNOSTICS, LAST_MOTION_DISPATCH_STATS, BEFORE_COMMIT);

/// #963：只在成功准备一拍后暂停一次；生产构建没有同步点或调用方停止协议。
#[cfg(test)]
pub(crate) fn before_next_commit(callback: impl FnOnce() + Send + 'static) {
    BEFORE_COMMIT.with(|slot| {
        assert!(slot.borrow_mut().replace(Box::new(callback)).is_none());
    });
}

#[cfg(test)]
fn motion_dispatch_forced() -> bool {
    MOTION_FORCE_DISPATCH.with(std::cell::Cell::get)
}

#[cfg(test)]
fn motion_dispatch_fuse_forced() -> bool {
    MOTION_FORCE_FUSE.with(std::cell::Cell::get)
}

#[cfg(not(test))]
fn motion_dispatch_fuse_forced() -> bool {
    false
}

#[cfg(test)]
pub(crate) struct ForceMotionFuseGuard(bool);

#[cfg(test)]
impl Drop for ForceMotionFuseGuard {
    fn drop(&mut self) {
        MOTION_FORCE_FUSE.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P5 保持融合（#706 增量 E 组合矩阵融合侧入口，
/// fuse 优先于 force），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_motion_fuse() -> ForceMotionFuseGuard {
    ForceMotionFuseGuard(MOTION_FORCE_FUSE.with(|forced| forced.replace(true)))
}

#[cfg(test)]
pub(crate) struct ForceMotionDispatchGuard(bool);

#[cfg(test)]
impl Drop for ForceMotionDispatchGuard {
    fn drop(&mut self) {
        MOTION_FORCE_DISPATCH.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P5 真实分发（工作集非空时），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_motion_dispatch() -> ForceMotionDispatchGuard {
    ForceMotionDispatchGuard(MOTION_FORCE_DISPATCH.with(|forced| forced.replace(true)))
}

/// 测试专用：最近一次 P5 分发的调度统计（与 P2 的统计槽位按阶段分离）。
#[cfg(test)]
pub(crate) fn last_motion_dispatch_stats() -> Option<crate::kernel::execution::DispatchStats> {
    LAST_MOTION_DISPATCH_STATS.with(std::cell::Cell::get)
}

/// 块级计数诊断开关的复位守卫。
#[cfg(test)]
pub(crate) struct MotionDiagnosticsGuard(bool);

#[cfg(test)]
impl Drop for MotionDiagnosticsGuard {
    fn drop(&mut self) {
        MOTION_DIAGNOSTICS.with(|flag| flag.set(self.0));
    }
}

/// 测试专用：开启 P5 分发路径的块级计数诊断（计数对拍类测试使用；
/// 分配证据测试保持关闭以守住零 LaneFlow 自有分配预算）。
#[cfg(test)]
pub(crate) fn enable_motion_diagnostics() -> MotionDiagnosticsGuard {
    MotionDiagnosticsGuard(MOTION_DIAGNOSTICS.with(|flag| flag.replace(true)))
}

/// 测试专用：horizon/运动内核重算计数（分发路径经块级记录汇总后的总值）。
#[cfg(test)]
pub(crate) fn motion_diagnostic_counts() -> (usize, usize) {
    (
        HORIZON_CALCULATIONS.with(std::cell::Cell::get),
        MOTION_CALCULATIONS.with(std::cell::Cell::get),
    )
}

/// 线程本地四计数快照；分发 join 后按块级记录汇总回协调器线程。
#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct MotionTlsSnapshot {
    horizon: usize,
    motion: usize,
    hits: usize,
    misses: usize,
}

#[cfg(test)]
fn motion_tls_snapshot() -> MotionTlsSnapshot {
    MotionTlsSnapshot {
        horizon: HORIZON_CALCULATIONS.with(std::cell::Cell::get),
        motion: MOTION_CALCULATIONS.with(std::cell::Cell::get),
        hits: MOTION_CACHE_HITS.with(std::cell::Cell::get),
        misses: MOTION_CACHE_MISSES.with(std::cell::Cell::get),
    }
}

/// 块级诊断记录：一个执行块的四计数增量（任务写本块独占槽，join 后
/// 由协调器汇总进线程本地计数器，使分发路径读到的总值与融合一致）。
#[cfg(test)]
#[derive(Default)]
struct MotionWorkChunkRecord {
    horizon: std::sync::atomic::AtomicU64,
    motion: std::sync::atomic::AtomicU64,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
impl MotionWorkChunkRecord {
    fn store_deltas(&self, before: MotionTlsSnapshot) {
        use std::sync::atomic::Ordering;
        let after = motion_tls_snapshot();
        self.horizon.store(
            after.horizon.wrapping_sub(before.horizon) as u64,
            Ordering::Relaxed,
        );
        self.motion.store(
            after.motion.wrapping_sub(before.motion) as u64,
            Ordering::Relaxed,
        );
        self.hits.store(
            after.hits.wrapping_sub(before.hits) as u64,
            Ordering::Relaxed,
        );
        self.misses.store(
            after.misses.wrapping_sub(before.misses) as u64,
            Ordering::Relaxed,
        );
    }
}

/// 汇总：协调器线程计数器 = 分发前基线 + 全部块增量（调用线程自己的块
/// 增量经记录回灌，不重复计）。
#[cfg(test)]
fn aggregate_motion_tls(baseline: MotionTlsSnapshot, records: &[MotionWorkChunkRecord]) {
    use std::sync::atomic::Ordering;
    let mut sums = MotionTlsSnapshot::default();
    for record in records {
        sums.horizon += record.horizon.load(Ordering::Relaxed) as usize;
        sums.motion += record.motion.load(Ordering::Relaxed) as usize;
        sums.hits += record.hits.load(Ordering::Relaxed) as usize;
        sums.misses += record.misses.load(Ordering::Relaxed) as usize;
    }
    HORIZON_CALCULATIONS.with(|v| v.set(baseline.horizon + sums.horizon));
    MOTION_CALCULATIONS.with(|v| v.set(baseline.motion + sums.motion));
    MOTION_CACHE_HITS.with(|v| v.set(baseline.hits + sums.hits));
    MOTION_CACHE_MISSES.with(|v| v.set(baseline.misses + sums.misses));
}

/// P5 任务侧错误/失败注入（进程级原子量，按世界身份 + Active 紧凑位置
/// 武装；与 P2 的 preview_injection 相互独立，P2 融合首遍不会消费）。
#[cfg(test)]
mod motion_injection {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) const DISABLED_WORLD: u64 = u64::MAX;

    pub(super) static NONFINITE_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);
    pub(super) static NONFINITE_POSITIONS: AtomicU64 = AtomicU64::new(0);
    pub(super) static ARRIVAL_RESERVE_FAILURE_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);
    pub(super) static SLOT_RESERVE_FAILURE_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);

    pub(super) fn position_mask(positions: &[usize]) -> u64 {
        positions.iter().fold(0_u64, |mask, position| {
            assert!(
                *position < u64::BITS as usize,
                "motion injection position fits mask"
            );
            mask | (1_u64 << position)
        })
    }

    pub(super) fn nonfinite_injected(world_id: crate::WorldId, active_position: usize) -> bool {
        NONFINITE_WORLD.load(Ordering::SeqCst) == world_id.get()
            && active_position < u64::BITS as usize
            && NONFINITE_POSITIONS.load(Ordering::SeqCst) & (1_u64 << active_position) != 0
    }

    pub(super) fn arrival_reserve_injected(world_id: crate::WorldId) -> bool {
        ARRIVAL_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(super) fn slot_reserve_injected(world_id: crate::WorldId) -> bool {
        SLOT_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }
}

/// 只恢复 NonFinite 两个字段的复位守卫：与到达/预留类注入可任意组合
///（全量快照恢复会被后创建的兄弟注入覆盖）。
#[cfg(test)]
pub(crate) struct MotionNonfiniteGuard(u64, u64);

#[cfg(test)]
impl Drop for MotionNonfiniteGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        motion_injection::NONFINITE_WORLD.store(self.0, Ordering::SeqCst);
        motion_injection::NONFINITE_POSITIONS.store(self.1, Ordering::SeqCst);
    }
}

/// 测试专用：按 Active 紧凑位置武装 P5 逐车 NonFiniteMotion 注入。
#[cfg(test)]
pub(crate) fn inject_motion_nonfinite(
    world_id: crate::WorldId,
    positions: &[usize],
) -> MotionNonfiniteGuard {
    use std::sync::atomic::Ordering;
    MotionNonfiniteGuard(
        motion_injection::NONFINITE_WORLD.swap(world_id.get(), Ordering::SeqCst),
        motion_injection::NONFINITE_POSITIONS
            .swap(motion_injection::position_mask(positions), Ordering::SeqCst),
    )
}

/// 原子武装世界注入的复位守卫。
#[cfg(test)]
pub(crate) struct MotionBoolGuard(&'static std::sync::atomic::AtomicU64, u64);

#[cfg(test)]
impl Drop for MotionBoolGuard {
    fn drop(&mut self) {
        self.0.store(self.1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
fn swap_motion_world(
    flag: &'static std::sync::atomic::AtomicU64,
    world_id: crate::WorldId,
) -> MotionBoolGuard {
    MotionBoolGuard(
        flag,
        flag.swap(world_id.get(), std::sync::atomic::Ordering::SeqCst),
    )
}

/// 测试专用：武装世界下一次到达观察真实预留强制失败（#792 按武装世界隔离）。
#[cfg(test)]
pub(crate) fn fail_motion_arrival_reserve(world_id: crate::WorldId) -> MotionBoolGuard {
    swap_motion_world(&motion_injection::ARRIVAL_RESERVE_FAILURE_WORLD, world_id)
}

/// 测试专用：武装世界下一次结果槽位预留强制失败（冷态/增长回退测试，#792 按武装世界隔离）。
#[cfg(test)]
pub(crate) fn fail_motion_slot_reserve(world_id: crate::WorldId) -> MotionBoolGuard {
    swap_motion_world(&motion_injection::SLOT_RESERVE_FAILURE_WORLD, world_id)
}

#[cfg(test)]
pub(crate) struct MotionSlotGapGuard(Option<usize>);

#[cfg(test)]
impl Drop for MotionSlotGapGuard {
    fn drop(&mut self) {
        MOTION_SLOT_GAP.with(|gap| gap.set(self.0));
    }
}

/// 测试专用：join 完成后把指定 Active 位置的槽位改写为 `Pending`，
/// 验证完成前沿不变量在首错之前的检出。
#[cfg(test)]
pub(crate) fn drop_motion_slot_at(position: usize) -> MotionSlotGapGuard {
    MotionSlotGapGuard(MOTION_SLOT_GAP.with(|gap| gap.replace(Some(position))))
}

/// 到达观察的规范消费：真实 `try_reserve(1)` + 追加（含注入失败面）。
pub(super) fn push_parking_arrival(
    parking_arrivals: &mut Vec<ParkingArrivalObservation>,
    arrival: ParkingArrivalObservation,
    _world_id: crate::WorldId,
) -> Result<(), StepError> {
    #[cfg(test)]
    if motion_injection::arrival_reserve_injected(_world_id)
        && parking_arrivals.len() == parking_arrivals.capacity()
    {
        // R4：注入仅在真实必要增长时触发（余量足够不得伪造预留失败）。
        return Err(StepError::ParkingObservationAllocFailed);
    }
    parking_arrivals
        .try_reserve(1)
        .map_err(|_| StepError::ParkingObservationAllocFailed)?;
    parking_arrivals.push(arrival);
    Ok(())
}

#[cfg(test)]
fn injected_step_failure(point: StepFailpoint) -> Result<(), StepError> {
    STEP_FAILPOINT.with(|failpoint| {
        if point == StepFailpoint::AfterGrants
            && failpoint.get() == Some(StepFailpoint::AllocationAfterGrants)
        {
            failpoint.set(None);
            crate::kernel::conflict::set_allocation_failpoint(Some(0));
            return Ok(());
        }
        if failpoint.get() == Some(point) {
            failpoint.set(None);
            Err(StepError::ParkingObservationAllocFailed)
        } else {
            Ok(())
        }
    })
}

#[cfg(test)]
pub(crate) mod transaction_tests {
    use super::*;
    use crate::admin::cutover_migration::tests::{conflict_scale_revision, conflict_scale_world};

    pub(crate) struct CacheLimitGuard(usize);

    impl CacheLimitGuard {
        pub(crate) fn set(limit: usize) -> Self {
            Self(MOTION_CACHE_LIMIT.replace(limit))
        }
    }

    impl Drop for CacheLimitGuard {
        fn drop(&mut self) {
            MOTION_CACHE_LIMIT.set(self.0);
        }
    }

    #[test]
    fn same_tick_cache_matches_full_calculation_with_zero_partial_and_full_capacity() {
        let mut cached = crate::kernel::waiting::tests::multi_gate_world(8);
        let mut partial = crate::kernel::waiting::tests::multi_gate_world(8);
        let mut uncached = crate::kernel::waiting::tests::multi_gate_world(8);
        for world in [&mut cached, &mut partial, &mut uncached] {
            // 槽位复用打乱 handle 次序；中间车辆完成后 live 与 Active 序号不同。
            let middle = world.live_vehicles()[3];
            let old = world.state.vehicle_state(middle).unwrap();
            world.despawn_vehicle(middle).unwrap();
            world
                .spawn_vehicle(
                    crate::VehicleSpawnInput::new(old.profile, old.route, 2, 20_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
            let first = world.live_vehicles()[0];
            let old = world.state.vehicle_state(first).unwrap();
            world.despawn_vehicle(first).unwrap();
            world
                .spawn_vehicle(
                    crate::VehicleSpawnInput::new(
                        old.profile,
                        old.route,
                        old.route_edge_index,
                        old.progress_mm,
                        old.speed_mm_s,
                    )
                    .with_open_entrance(),
                )
                .unwrap();
        }
        let mut work = [(0, 0); 3];
        for _ in 0..64 {
            for (index, (world, limit)) in [
                (&mut cached, usize::MAX),
                (&mut partial, 3),
                (&mut uncached, 0),
            ]
            .into_iter()
            .enumerate()
            {
                let _guard = CacheLimitGuard::set(limit);
                HORIZON_CALCULATIONS.set(0);
                MOTION_CALCULATIONS.set(0);
                world.step(TickInput::new(100)).unwrap();
                work[index].0 += HORIZON_CALCULATIONS.get();
                work[index].1 += MOTION_CALCULATIONS.get();
                assert!(world.state.workspace.motion_cache.is_empty());
            }
            for world in [&cached, &partial] {
                assert_eq!(
                    world.capture_snapshot().unwrap(),
                    uncached.capture_snapshot().unwrap()
                );
                assert_eq!(
                    world.latest_transition_events(),
                    uncached.latest_transition_events()
                );
                assert_eq!(
                    world.latest_waiting_decisions(),
                    uncached.latest_waiting_decisions()
                );
                assert_eq!(
                    world.latest_conflict_decisions(),
                    uncached.latest_conflict_decisions()
                );
            }
        }
        assert!(
            work[0].0 < work[1].0 && work[1].0 < work[2].0,
            "horizon work: {work:?}"
        );
        assert!(
            work[0].1 < work[1].1 && work[1].1 < work[2].1,
            "motion work: {work:?}"
        );
        eprintln!(
            "same-tick work (horizon, motion), full/partial/none: {work:?}; entry_bytes={} preview_bytes={}",
            std::mem::size_of::<MotionCacheEntry>(),
            std::mem::size_of::<MotionPreview>()
        );
    }

    #[test]
    fn wrong_generation_cache_entries_cannot_supply_horizon_or_motion() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
        let mut reference = crate::kernel::waiting::tests::multi_gate_world(2);
        for world in [&mut world, &mut reference] {
            world.state.rebuild_occupancy_index().unwrap();
            world.state.prepare_waiting_step(0.1).unwrap();
        }
        reference.state.workspace.motion_cache.clear();
        let workspace = &mut world.state.workspace;
        for entry in &mut workspace.motion_cache {
            entry.vehicle =
                crate::VehicleHandle::new(entry.vehicle.index(), entry.vehicle.generation() + 1);
            entry.horizon = Some(LeaderQueryHorizon::new(0, 0));
            let preview = entry
                .preview_index
                .and_then(|index| workspace.motion_previews.get_mut(index.get() as usize - 1))
                .expect("near Gate preview");
            preview.next.progress_mm = u32::MAX;
            preview.bounds = MotionBounds::HardStopped;
        }
        let mut actual = crate::kernel::motion_updates::MotionUpdates::with_capacity(
            world.state.committed.vehicles.capacity(),
        );
        let mut expected = crate::kernel::motion_updates::MotionUpdates::with_capacity(
            reference.state.committed.vehicles.capacity(),
        );
        assert_eq!(
            world
                .state
                .step_workspace()
                .stage_vehicle_transitions(0.1, 1, 100, &mut actual, None),
            reference.state.step_workspace().stage_vehicle_transitions(
                0.1,
                1,
                100,
                &mut expected,
                None
            )
        );
        assert_eq!(
            actual
                .iter(&world.state.committed.vehicles)
                .collect::<Vec<_>>(),
            expected
                .iter(&reference.state.committed.vehicles)
                .collect::<Vec<_>>()
        );
        assert!(world.state.workspace.motion_cache.is_empty());
    }

    #[test]
    fn motion_preview_storage_is_counted_consumed_and_discarded_on_failure() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
        let mut fresh = crate::kernel::waiting::tests::multi_gate_world(2);
        assert_eq!(world.state.workspace.motion_cache.capacity(), 0);
        world.state.rebuild_occupancy_index().unwrap();
        world.state.prepare_waiting_step(0.1).unwrap();
        world.state.prepare_conflict_step(0.1, 1, None).unwrap();
        assert!(!world.state.workspace.motion_cache.is_empty());
        let with_previews = world.state.workspace.retained_logical_bytes();
        let previews = std::mem::take(&mut world.state.workspace.motion_cache);
        assert_eq!(
            with_previews - world.state.workspace.retained_logical_bytes(),
            (previews.capacity() * std::mem::size_of::<MotionCacheEntry>()) as u64
        );
        world.state.workspace.motion_cache = previews;
        let empty_workspace = {
            world.state.workspace.motion_cache = Vec::new();
            world.state.workspace.retained_logical_bytes()
        };
        for capacity in [10_000, 100_000] {
            world.state.workspace.motion_cache = Vec::with_capacity(capacity);
            let bytes = world.state.workspace.retained_logical_bytes() - empty_workspace;
            assert_eq!(
                bytes,
                (capacity * std::mem::size_of::<MotionCacheEntry>()) as u64
            );
            eprintln!("motion-cache retained capacity={capacity} bytes={bytes}");
        }
        // 上面停在内部准备阶段，不能把尚未丢弃的 grant 当成公开 step 的输入。
        world = crate::kernel::waiting::tests::multi_gate_world(2);
        let before = world.capture_snapshot().unwrap();
        STEP_FAILPOINT.set(Some(StepFailpoint::AfterGrants));
        assert_eq!(
            world.step(TickInput::new(100)),
            Err(StepError::ParkingObservationAllocFailed)
        );
        assert!(world.state.workspace.motion_cache.is_empty());
        assert_eq!(world.capture_snapshot().unwrap(), before);
        for _ in 0..24 {
            world.step(TickInput::new(100)).unwrap();
            fresh.step(TickInput::new(100)).unwrap();
            assert!(world.state.workspace.motion_cache.is_empty());
            assert_eq!(
                world.capture_snapshot().unwrap(),
                fresh.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_transition_events(),
                fresh.latest_transition_events()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                fresh.latest_conflict_decisions()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                fresh.latest_waiting_decisions()
            );
        }
    }

    #[test]
    fn every_new_conflict_scratch_allocation_failure_is_atomic_and_retryable() {
        let revision = conflict_scale_revision();
        for waiting in [false, true] {
            let mut failures = 0;
            for allocation in 0..200 {
                let mut world = if waiting {
                    crate::kernel::waiting::tests::multi_gate_world(2)
                } else {
                    conflict_scale_world(std::sync::Arc::clone(&revision), 2)
                };
                let before = world.capture_snapshot().unwrap();
                let events = world.latest_transition_events().to_vec();
                let delta = world.config().fixed_delta_time_ms();
                crate::kernel::conflict::set_allocation_failpoint(Some(allocation));
                let result = world.step(TickInput::new(delta));
                crate::kernel::conflict::set_allocation_failpoint(None);
                if result.is_ok() {
                    break;
                }
                assert_eq!(
                    result,
                    Err(StepError::ConflictScratchAllocFailed),
                    "allocation {allocation}"
                );
                failures += 1;
                assert_eq!(world.capture_snapshot().unwrap(), before);
                assert_eq!(world.latest_transition_events(), events);
                assert!(world.state.conflict_state_valid());
                world
                    .step(TickInput::new(delta))
                    .expect("retry after allocation failure");
            }
            assert!(
                failures >= 12,
                "all actual index, graph and output allocation sites are visited"
            );
            assert!(
                failures < 200,
                "the successful end of the allocation sequence must be reached"
            );
        }
    }

    #[test]
    fn failed_grant_and_transition_staging_preserves_world_and_can_retry() {
        let revision = conflict_scale_revision();
        for point in [StepFailpoint::AfterGrants, StepFailpoint::AfterTransitions] {
            let mut world = conflict_scale_world(std::sync::Arc::clone(&revision), 2);
            let before =
                crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
            let tick = world.tick_index();
            let time = world.time_ms();
            let decisions = world.latest_conflict_decisions().to_vec();
            STEP_FAILPOINT.with(|failpoint| failpoint.set(Some(point)));
            assert_eq!(
                world.step(TickInput::new(4)),
                Err(StepError::ParkingObservationAllocFailed)
            );
            assert!(world.state.conflict_state_valid());
            assert_eq!(world.tick_index(), tick);
            assert_eq!(world.time_ms(), time);
            assert_eq!(world.latest_conflict_decisions(), decisions);
            assert_eq!(
                crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap(),
                before
            );
            world
                .step(TickInput::new(4))
                .expect("failure must not poison the next tick");
            assert!(world.state.conflict_state_valid());
            assert!(
                world
                    .latest_conflict_decisions()
                    .iter()
                    .any(|decision| decision.outcome() == crate::ConflictDecisionOutcome::Granted)
            );
        }
    }

    fn journal_trace(world: &TrafficWorld) -> String {
        format!(
            "{:?}",
            world
                .state
                .migration_journal()
                .unwrap()
                .records_from(0)
                .collect::<Vec<_>>()
        )
    }

    fn waiting_retry_world() -> TrafficWorld {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
        let initial = world.vehicle(world.state.committed.live_order[0]).unwrap();
        world.state.arm_migration_journal(128 * 1_024).unwrap();
        world.step(TickInput::new(100)).unwrap();
        assert!(!world.latest_conflict_decisions().is_empty());
        assert!(!world.latest_waiting_decisions().is_empty());
        assert!(!world.latest_transition_events().is_empty());
        // 生命周期命令保留上次发布批次；在相同路线重新制造一次有效申请。
        world.despawn_vehicle(initial.handle).unwrap();
        world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    initial.profile,
                    initial.route,
                    initial.route_edge_index,
                    initial.progress_mm,
                    initial.speed_mm_s,
                )
                .with_open_entrance(),
            )
            .unwrap();
        world
            .state
            .workspace
            .conflict
            .set_serial_for_test(u64::MAX - 1);
        world
    }

    #[test]
    fn conflict_serial_retry_preserves_nonempty_batches_and_journal() {
        for point in [StepFailpoint::AfterGrants, StepFailpoint::AfterTransitions] {
            let mut world = waiting_retry_world();
            let mut fresh = waiting_retry_world();
            let before = world.capture_snapshot().unwrap();
            let conflicts = world.latest_conflict_decisions().to_vec();
            let waiting = world.latest_waiting_decisions().to_vec();
            let events = world.latest_transition_events().to_vec();
            let journal = journal_trace(&world);
            let stats = world.migration_journal_stats();
            STEP_FAILPOINT.set(Some(point));
            assert_eq!(
                world.step(TickInput::new(100)),
                Err(StepError::ParkingObservationAllocFailed)
            );
            assert_eq!(
                world.state.workspace.conflict.serial_for_test(),
                u64::MAX - 1
            );
            assert!(world.state.workspace.conflict_grants.is_empty());
            assert!(world.state.conflict_state_valid());
            assert_eq!(world.capture_snapshot().unwrap(), before);
            assert_eq!(world.latest_conflict_decisions(), conflicts);
            assert_eq!(world.latest_waiting_decisions(), waiting);
            assert_eq!(world.latest_transition_events(), events);
            assert_eq!(world.migration_journal_stats(), stats);
            assert_eq!(journal_trace(&world), journal);

            world.step(TickInput::new(100)).unwrap();
            fresh.step(TickInput::new(100)).unwrap();
            assert_eq!(world.state.workspace.conflict.serial_for_test(), u64::MAX);
            assert_eq!(
                world.capture_snapshot().unwrap(),
                fresh.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                fresh.latest_conflict_decisions()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                fresh.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_transition_events(),
                fresh.latest_transition_events()
            );
            assert_eq!(journal_trace(&world), journal_trace(&fresh));
        }
    }

    #[test]
    fn conflict_serial_retry_after_real_allocation_failure() {
        let revision = conflict_scale_revision();
        let mut world = conflict_scale_world(std::sync::Arc::clone(&revision), 2);
        let mut fresh = conflict_scale_world(revision, 2);
        for target in [&mut world, &mut fresh] {
            target
                .state
                .workspace
                .conflict
                .set_serial_for_test(u64::MAX - 1);
        }
        let before = world.capture_snapshot().unwrap();
        STEP_FAILPOINT.set(Some(StepFailpoint::AllocationAfterGrants));
        let failed = world.step(TickInput::new(4));
        crate::kernel::conflict::set_allocation_failpoint(None);
        assert_eq!(failed, Err(StepError::ConflictScratchAllocFailed));
        assert_eq!(
            world.state.workspace.conflict.serial_for_test(),
            u64::MAX - 1
        );
        assert!(world.state.workspace.conflict_grants.is_empty());
        assert_eq!(world.capture_snapshot().unwrap(), before);
        world.step(TickInput::new(4)).unwrap();
        fresh.step(TickInput::new(4)).unwrap();
        assert_eq!(world.state.workspace.conflict.serial_for_test(), u64::MAX);
        assert_eq!(
            world.capture_snapshot().unwrap(),
            fresh.capture_snapshot().unwrap()
        );
        assert_eq!(
            world.latest_conflict_decisions(),
            fresh.latest_conflict_decisions()
        );
        assert_eq!(
            world.latest_transition_events(),
            fresh.latest_transition_events()
        );
    }

    #[test]
    fn conflict_serial_exhaustion_preserves_earlier_step_errors() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
        world.state.workspace.conflict.set_serial_for_test(u64::MAX);
        let before = world.capture_snapshot().unwrap();
        assert!(matches!(
            world.step(TickInput::new(1)),
            Err(StepError::DeltaMismatch { .. })
        ));
        for _ in 0..2 {
            assert_eq!(
                world.step(TickInput::new(100)),
                Err(StepError::ConflictInvariantViolation)
            );
            assert_eq!(world.state.workspace.conflict.serial_for_test(), u64::MAX);
            assert_eq!(world.capture_snapshot().unwrap(), before);
            assert!(world.state.workspace.conflict_grants.is_empty());
        }
    }

    #[test]
    fn failed_empty_event_tick_preserves_previous_batch_and_retries_like_fresh() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
        let mut fresh = crate::kernel::waiting::tests::multi_gate_world(2);
        for _ in 0..64 {
            fresh.step(TickInput::new(100)).unwrap();
            if !world.latest_transition_events().is_empty()
                && fresh.latest_transition_events().is_empty()
            {
                let before = world.capture_snapshot().unwrap();
                let events = world.latest_transition_events().to_vec();
                STEP_FAILPOINT.set(Some(StepFailpoint::AfterTransitions));
                assert_eq!(
                    world.step(TickInput::new(100)),
                    Err(StepError::ParkingObservationAllocFailed)
                );
                assert_eq!(world.capture_snapshot().unwrap(), before);
                assert_eq!(world.latest_transition_events(), events);
                world.step(TickInput::new(100)).unwrap();
                assert_eq!(
                    world.capture_snapshot().unwrap(),
                    fresh.capture_snapshot().unwrap()
                );
                assert_eq!(
                    world.latest_transition_events(),
                    fresh.latest_transition_events()
                );
                assert_eq!(
                    world.latest_waiting_decisions(),
                    fresh.latest_waiting_decisions()
                );
                assert_eq!(
                    world.latest_conflict_decisions(),
                    fresh.latest_conflict_decisions()
                );
                return;
            }
            world.step(TickInput::new(100)).unwrap();
        }
        panic!("fixture must transition from a nonempty event batch to an empty one");
    }

    #[test]
    fn failed_zero_non_entry_tick_preserves_outputs_and_retries_like_fresh() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
        let mut fresh = crate::kernel::waiting::tests::multi_gate_world(2);
        for _ in 0..64 {
            fresh.step(TickInput::new(100)).unwrap();
            let previous_non_entry = world
                .latest_waiting_decisions()
                .iter()
                .any(|decision| decision.zone().is_none());
            let next_has_no_non_entry = fresh
                .latest_waiting_decisions()
                .iter()
                .all(|decision| decision.zone().is_some());
            if previous_non_entry && next_has_no_non_entry {
                let before = world.capture_snapshot().unwrap();
                let waiting = world.latest_waiting_decisions().to_vec();
                let conflict = world.latest_conflict_decisions().to_vec();
                let events = world.latest_transition_events().to_vec();
                STEP_FAILPOINT.set(Some(StepFailpoint::AfterTransitions));
                assert_eq!(
                    world.step(TickInput::new(100)),
                    Err(StepError::ParkingObservationAllocFailed)
                );
                assert_eq!(world.capture_snapshot().unwrap(), before);
                assert_eq!(world.latest_waiting_decisions(), waiting);
                assert_eq!(world.latest_conflict_decisions(), conflict);
                assert_eq!(world.latest_transition_events(), events);
                world.step(TickInput::new(100)).unwrap();
                assert_eq!(
                    world.capture_snapshot().unwrap(),
                    fresh.capture_snapshot().unwrap()
                );
                assert_eq!(
                    world.latest_waiting_decisions(),
                    fresh.latest_waiting_decisions()
                );
                assert_eq!(
                    world.latest_conflict_decisions(),
                    fresh.latest_conflict_decisions()
                );
                assert_eq!(
                    world.latest_transition_events(),
                    fresh.latest_transition_events()
                );
                return;
            }
            world.step(TickInput::new(100)).unwrap();
        }
        panic!("fixture must transition from non-entry Gate decisions to none");
    }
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
        self.rebuild_occupancy_index_with(execution)?;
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
    parking_arrivals: Vec<ParkingArrivalObservation>,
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
        let mut handoffs = Vec::new();
        let mut handoff_plans = Vec::new();
        let mut changed_handoffs = false;
        let parking_arrivals = match self.stage_vehicle_transitions_with_handoffs(
            delta_s,
            tick_index,
            time_ms,
            &mut updates,
            requests,
            &mut handoffs,
            &mut handoff_plans,
            &mut changed_handoffs,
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
        // 武装期 TICK 记录在状态写回前开帧、写回后闭帧；无变化条目被过滤，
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
        self.committed.handoffs = handoffs;
        self.derived.handoff_plans = handoff_plans;
        updates.publish(&mut self.committed.vehicles);
        self.commit_waiting_additions(&updates);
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

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 无 Waiting/Conflict 停车约束地推进一步活动车辆。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle(
        self,
        state: VehicleState,
        delta_s: f32,
    ) -> Option<VehicleState> {
        self.advance_active_vehicle_with_waiting_stop(state, delta_s, None, None)
    }

    /// 在跟车、信号、停车与 Waiting/Conflict 停车约束下推进一步活动车辆。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle_with_waiting_stop(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
    ) -> Option<VehicleState> {
        let parking_binding = self.committed.parking.binding(state.handle);
        self.advance_active_vehicle_with_parking_binding(
            state,
            delta_s,
            waiting_stop,
            conflict_stop,
            parking_binding,
            None,
        )
    }

    /// 冷路径差异验证入口；正式 P5 使用跨阶段基础数据。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle_with_parking_binding(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
        parking_binding: Option<ParkingBinding>,
        horizon: Option<LeaderQueryHorizon>,
    ) -> Option<VehicleState> {
        self.advance_active_vehicle_with_basis(
            state,
            delta_s,
            waiting_stop,
            conflict_stop,
            parking_binding,
            horizon,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    fn advance_active_vehicle_with_basis(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
        parking_binding: Option<ParkingBinding>,
        horizon: Option<LeaderQueryHorizon>,
        basis: Option<MotionBasis>,
    ) -> Option<VehicleState> {
        self.calculate_active_vehicle_motion(
            state,
            delta_s,
            waiting_stop,
            conflict_stop,
            parking_binding,
            horizon,
            None,
            None,
            false,
            basis,
            None,
            None,
        )
    }

    /// 拍初已知资源停止查询的共用只读原语（#1272 R6-1 复审修）：P2 申请
    /// 预览、P3 补算与 P5 正式运动同一实现——沿编译路线自游标起找最近
    /// 未授权入口（位置屏障）与制动窗内最近已知阻塞（停止目标）。授权
    /// 事实只读 committed（已持裁决权、排队成员资格）；P4 本拍裁决与
    /// 申请预览按合同 §3.1.1 的门排除经 `overlay` 叠加。Conflict 只读面
    /// 由调用方传入（P2 用拍初 committed 面，P3/P5 叠加本拍 staged 面）。
    ///
    /// 几何上界只决定能否省掉某一类搜索。给不出证明、进度和余量都为
    /// 0，或索引缺行时，仍走完整查询。`cursor_row` 键已核对时从中读游
    /// 标处最近屏障，与从编译路线读取相同。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resource_stop_at(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        compiled: &CompiledRoute,
        profile: Option<VehicleProfileView>,
        cursor_row: Option<&MotionCursorRow>,
        overlay: ResourceStopOverlay,
        conflict_read: crate::kernel::conflict::ConflictRead<'_>,
    ) -> Result<Option<ResourceBarrier>, StepError> {
        let position = state.position();
        // F2' 复审修（合同 §3.1.1）：查询窗用制动前视窗——已知阻塞的停止
        // 目标在窗内即参与速度归约，与本拍位移无关；不可证明时退回本拍
        // 上界。「尚未授权」本身不再制造停止目标：占用事实决定它只是位置
        // 屏障还是已知阻塞（F4 只退窗口没有拆语义，本修补上另一半）。
        let reach = profile.and_then(|profile| {
            MotionReach::from_braking_window(
                state.speed_mm_s(),
                profile.desired_speed_mm_s(),
                profile.max_accel(),
                profile.comfort_decel(),
                delta_s,
            )
            .or_else(|| MotionReach::from_tick(state.speed_mm_s(), profile.max_accel(), delta_s))
        });
        let (skip_conflict, skip_waiting) =
            match cursor_row.filter(|row| row.matches(state.route(), position.route_edge_index)) {
                Some(row) => unreachable_barrier_classes_with(row.hop.barriers, position, reach),
                None => unreachable_barrier_classes(compiled, position, reach),
            };
        if skip_conflict && skip_waiting {
            return Ok(None);
        }
        let owned_hop = conflict_read
            .reservation(state.handle())
            .map(|reservation| reservation.passage_range().admission_gate_hop());
        let first_hop = if position.progress_mm == 0 && position.carry_um == 0 {
            position.route_edge_index.saturating_sub(1)
        } else {
            position.route_edge_index
        };
        let held_waiting_hop = state.waiting_membership().and_then(|member| {
            let index = compiled.waiting.partition_point({
                #[cfg(test)]
                super::route_query_research::note_search("tick:4232");
                |entry| entry.release_hop < member.release_hop
            });
            compiled
                .waiting
                .get(index)
                .filter(|entry| {
                    entry.release_hop == member.release_hop && entry.zone == member.waiting_zone
                })
                .map(|entry| entry.entry_hop)
        });
        let authorized =
            |hop| [overlay.grant_hop, owned_hop, held_waiting_hop].contains(&Some(hop));
        let gate_distance = |hop: u32| -> Result<BoundedDistance, StepError> {
            crate::kernel::tables::distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                position.route_edge_index as usize,
                position.progress_mm,
                hop as usize + 1,
            )
            .ok_or(StepError::ConflictInvariantViolation)
        };
        let within_window = |distance: BoundedDistance| match distance {
            BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
            BoundedDistance::BeyondFinite => false,
        };
        // Conflict 扫描：最近未授权入口（位置屏障）与制动窗内最近已知阻塞
        // （停止目标）分别记录——近处空闲入口不遮挡窗内更远的已知阻塞
        // （R4-2 复审修）。同一 admission Gate 的多个 passage 用
        // partition_point 整段跳过。申请预览的门排除只跳过该门自身的停止
        // 目标记录（R6-1），位置屏障照常。
        let mut conflict_barrier: Option<(u32, BoundedDistance)> = None;
        let mut conflict_stop: Option<(u32, BoundedDistance)> = None;
        if !skip_conflict {
            #[cfg(test)]
            note_barrier_query(|counts| counts.conflict_scans += 1);
            // R5-3 复审修：一次定位后按 admission_hop 单调顺序推进（合同
            // §10.3 窗内单调行走），不再每门重做 partition_point。
            let mut index = compiled.conflicts.partition_point({
                #[cfg(test)]
                super::route_query_research::note_search("tick:4253");
                |entry| entry.admission_hop < first_hop
            });
            while let Some(entry) = compiled.conflicts.get(index) {
                let hop = entry.admission_hop;
                if authorized(hop) {
                    index += 1;
                    continue;
                }
                let distance = gate_distance(hop)?;
                if conflict_barrier.is_none() {
                    conflict_barrier = Some((hop, distance));
                }
                if conflict_stop.is_none() && overlay.exclude_stop_hop != Some(hop) {
                    // 出现记录按路线距离有序：首个窗外目标之后全部窗外。
                    if !within_window(distance) {
                        break;
                    }
                    let occupied = compiled.conflicts[index..]
                        .iter()
                        .take_while(|entry| entry.admission_hop == hop)
                        .any(|entry| {
                            conflict_read.cells_unavailable(state.handle(), &[entry.address()])
                        });
                    let blocked = overlay.conflict_denied_hop == Some(hop)
                        || (occupied
                            && match self.vehicle_state(state.handle()) {
                                Some(vehicle) => self
                                    .ordinary_platoon_truncation(vehicle, hop, conflict_read)?
                                    .unwrap_or(true),
                                None => true,
                            });
                    if blocked {
                        conflict_stop = Some((hop, distance));
                    }
                }
                if conflict_stop.is_some() {
                    break;
                }
                // 跳过同一 admission hop 的其余 passage，保持单调推进。
                while compiled
                    .conflicts
                    .get(index)
                    .is_some_and(|next| next.admission_hop == hop)
                {
                    index += 1;
                }
            }
        }
        // Waiting 扫描：同构二分；已知阻塞 = 容量满载或物理存储不足（R4-3
        // 复审修，生产 PhysicalStorage 口径）或 P4 本拍明确拒绝；申请预览
        // 的门排除同样只跳过该门自身的停止目标记录。
        let mut waiting_barrier: Option<(u32, BoundedDistance)> = None;
        let mut waiting_stop: Option<(u32, BoundedDistance)> = None;
        if !skip_waiting {
            #[cfg(test)]
            note_barrier_query(|counts| counts.waiting_entry_scans += 1);
            let waiting = compiled.waiting.partition_point({
                #[cfg(test)]
                super::route_query_research::note_search("tick:4273");
                |entry| entry.entry_hop < first_hop
            });
            for entry in &compiled.waiting[waiting..] {
                let hop = entry.entry_hop;
                if authorized(hop) {
                    continue;
                }
                let distance = gate_distance(hop)?;
                if waiting_barrier.is_none() {
                    waiting_barrier = Some((hop, distance));
                }
                if waiting_stop.is_none() && overlay.exclude_stop_hop != Some(hop) {
                    if !within_window(distance) {
                        break;
                    }
                    let blocked = waiting_zone_unavailable(self, entry, profile)
                        || overlay.waiting_denied_hop == Some(hop);
                    if blocked {
                        waiting_stop = Some((hop, distance));
                    }
                }
                if waiting_stop.is_some() {
                    break;
                }
            }
        }
        // 申请资格不能决定运动屏障。既有裁决权和本拍 grant 只授权各自的 Gate。
        let barrier = [conflict_barrier, waiting_barrier]
            .into_iter()
            .flatten()
            .min_by_key(|&(hop, _)| hop);
        let stop = [conflict_stop, waiting_stop]
            .into_iter()
            .flatten()
            .min_by_key(|&(hop, _)| hop);
        let constraint = barrier
            .map(|(hop, distance)| crate::kernel::waiting::WaitingStopConstraint { distance, hop });
        let stop = stop
            .map(|(hop, distance)| crate::kernel::waiting::WaitingStopConstraint { distance, hop });
        // 停止目标只出现在未授权门上，屏障必先于或同于它被记录。
        let Some(constraint) = constraint else {
            return Ok(stop.map(|stop| ResourceBarrier {
                constraint: stop,
                stop: None,
            }));
        };
        Ok(Some(ResourceBarrier { constraint, stop }))
    }

    pub(crate) fn preview_active_vehicle_with_waiting_stop(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        horizon: Option<LeaderQueryHorizon>,
    ) -> Option<MotionPreview> {
        self.preview_active_vehicle_with_basis_output(
            state,
            delta_s,
            waiting_stop,
            None,
            horizon,
            None,
        )
    }

    /// 完整运动预览（P2 融合第一遍 / P3 派发补算共用入口）。`conflict_stop`
    /// 传「仅停止目标」形态的拍初资源停止（R6-1：申请预览按合同 §3.1.1
    /// 纳入其他资源的停止义务；位置屏障不进预览——授权后屏障解除会造成
    /// 复用下的少位移）。
    pub(crate) fn preview_active_vehicle_with_basis_output(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
        horizon: Option<LeaderQueryHorizon>,
        basis_output: Option<&mut Option<MotionBasis>>,
    ) -> Option<MotionPreview> {
        let mut bounds = MotionBounds::Unknown;
        let next = self.calculate_active_vehicle_motion(
            state,
            delta_s,
            waiting_stop,
            conflict_stop,
            self.committed.parking.binding(state.handle),
            horizon,
            Some(&mut bounds),
            None,
            false,
            None,
            basis_output,
            None,
        )?;
        Some(MotionPreview {
            next: next.into(),
            waiting_stop,
            conflict_stop: conflict_stop.and_then(|barrier| barrier.stop),
            bounds,
        })
    }

    /// P2 逐车独立预览原语：受检读取 state/route/profile，求值 Waiting 前视窗
    /// 与必要的运动预览，不触碰共享工作区。融合/分发共用同一领域原语：
    /// state/route/profile 缺失为 `WaitingInvariantViolation`；horizon 或预览
    /// 非有限为 `NonFiniteMotion`。无后续 Gate、Gate 距离非有限或超出前视窗时
    /// 按原语义返回 `None` 字段；明确不可达且无 membership 时保留 horizon，
    /// 省略运动预览，运动内核内部错误随完整求值后移 P5。调用方负责 Active 过滤（`vehicle` 必须来自
    /// `update_sequence` 处的 live 配对）与 `update_sequence` 暂存。
    #[cfg(test)]
    pub(crate) fn waiting_preview_entry(
        self,
        vehicle: crate::VehicleHandle,
        update_sequence: usize,
        delta_s: f32,
        cache_reachability: bool,
    ) -> Result<WaitingPreviewEntry, StepError> {
        self.waiting_preview_entry_with_basis(
            vehicle,
            update_sequence,
            delta_s,
            cache_reachability,
            None,
        )
    }

    pub(crate) fn waiting_preview_entry_with_basis(
        self,
        vehicle: crate::VehicleHandle,
        update_sequence: usize,
        delta_s: f32,
        cache_reachability: bool,
        basis_cache: Option<&mut Vec<MotionBasis>>,
    ) -> Result<WaitingPreviewEntry, StepError> {
        debug_assert_eq!(
            self.committed.live_order.get(update_sequence),
            Some(&vehicle),
            "preview entry provenance"
        );
        #[cfg(test)]
        {
            if crate::kernel::waiting::injected_preview_panics(
                self.binding.world_id,
                update_sequence,
            ) {
                panic!("injected P2 preview panic at logical position {update_sequence}");
            }
            if let Some(error) = crate::kernel::waiting::injected_preview_error(
                self.binding.world_id,
                update_sequence,
            ) {
                return Err(error);
            }
        }
        let row = self
            .committed
            .vehicles
            .active_binding(vehicle)
            .ok_or(StepError::WaitingInvariantViolation)?;
        let compiled = self
            .compiled_route(row.route())
            .ok_or(StepError::WaitingInvariantViolation)?;
        let position = row.position();
        // 同一 C(T) 的保守原语不产生领域错误；仅缓存前缀需要这次计算。
        let gate_reachable = cache_reachability.then(|| {
            super::conflict_tick::gate_may_be_reached_on_route(
                self,
                compiled,
                position,
                row.speed_mm_s(),
                row.profile(),
                delta_s,
            )
        });
        let cursor = position.route_edge_index as usize;
        let gate_index = compiled.gate_hops.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:1788");
            |hop| (*hop as usize) < cursor
        });
        let Some(gate_hop) = compiled.gate_hops.get(gate_index).copied() else {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: None,
                preview: None,
                basis_index: None,
            });
        };
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(row.profile())
            .ok_or(StepError::WaitingInvariantViolation)?;
        let horizon = leader_query_horizon(row.speed_mm_s(), profile, delta_s)
            .ok_or(StepError::NonFiniteMotion)?;
        let gate_distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            position.progress_mm,
            (gate_hop as usize)
                .checked_add(1)
                .ok_or(StepError::WaitingInvariantViolation)?,
        );
        let Some(BoundedDistance::Finite(gate_distance_mm)) = gate_distance else {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: Some(horizon),
                preview: None,
                basis_index: None,
            });
        };
        if gate_distance_mm > horizon.front_query_mm {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: Some(horizon),
                preview: None,
                basis_index: None,
            });
        }
        // 本拍可达性不是运动复用证明；这里只省略没有 membership 的入口
        // 预览。已有 horizon 仍供 P5 使用，最终运动及资源转移不能省略。
        if gate_reachable == Some(false) && row.control().waiting.is_none() {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: Some(horizon),
                preview: None,
                basis_index: None,
            });
        }
        // R6-1 复审修：P2 第一遍预览纳入拍初已知资源停止目标（合同
        // §3.1.1——申请预览仅排除本次待申请资源自身；排除在 P3 派发按
        // 门叠加，这里给全量版供缓存与派发复用）。无停止目标时与原
        // conflict=None 预览逐位一致。
        let tick_stop = self
            .resource_stop_at(
                &row.state(),
                delta_s,
                compiled,
                Some(profile),
                None,
                ResourceStopOverlay::default(),
                self.conflict_read(),
            )?
            .and_then(|barrier| barrier.stop)
            .map(|stop| ResourceBarrier {
                constraint: stop,
                stop: Some(stop),
            });
        let mut basis = None;
        let preview = self
            .preview_active_vehicle_with_basis_output(
                row.state(),
                delta_s,
                None,
                tick_stop,
                Some(horizon),
                (cache_reachability && basis_cache.is_some()).then_some(&mut basis),
            )
            .ok_or(StepError::NonFiniteMotion)?;
        let basis_index = basis_cache
            .and_then(|bases| basis.and_then(|basis| store_motion_payload(bases, basis)));
        Ok(WaitingPreviewEntry {
            gate_reachable,
            horizon: Some(horizon),
            preview: Some(preview),
            basis_index,
        })
    }

    /// 用指定前车空隙预测本拍硬截断。不写入世界。
    ///
    /// `leader_constraint_only` 时硬房间只含这名前车的快照空隙。否则先问下一拍
    /// 会不会在入口硬截断，再交给现有运动内核。红灯、无信号拒绝门和路的尽头
    /// 仍由内核处理。材料不齐时这次预览失败，不假装有一个停得住的停车点。
    pub(crate) fn placement_motion(
        self,
        state: VehicleState,
        leader: Option<(i64, u32)>,
        leader_constraint_only: bool,
        update_sequence: u32,
        extra_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        incoming: &[(crate::ConflictPassageAddress, ApproachEstimate)],
    ) -> Result<PlacementMotion, PlacementMotionError> {
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let admission_stop = if leader_constraint_only {
            extra_stop
        } else {
            match self.admission_stop(&state, update_sequence, incoming) {
                AdmissionPreview::Clear => extra_stop,
                AdmissionPreview::Stop(stop) => Some(closer_stop(stop, extra_stop)),
                AdmissionPreview::Unprovable => return Err(PlacementMotionError::Unprovable),
                AdmissionPreview::Alloc => return Err(PlacementMotionError::Alloc),
            }
        };
        let mut bounds = MotionBounds::Unknown;
        // 生成预检的停止点全部来自实际事实（让行/排队/候选占位截断），按
        // 「已知阻塞」参与速度归约（F2' 二分的位置屏障通道只属于运行期
        // 未授权入口）。
        let admission_barrier = admission_stop.map(|constraint| ResourceBarrier {
            constraint,
            stop: Some(constraint),
        });
        self.calculate_active_vehicle_motion(
            state,
            delta_s,
            None,
            admission_barrier,
            self.committed.parking.binding(state.handle),
            None,
            Some(&mut bounds),
            Some(leader),
            leader_constraint_only,
            None,
            None,
            None,
        )
        .ok_or(PlacementMotionError::Unprovable)?;
        let (committed_travel_mm, hard_clamped) = match bounds {
            MotionBounds::HardStopped => (0, true),
            MotionBounds::Travel {
                committed_mm,
                exhausted,
                ..
            } => (committed_mm, exhausted),
            MotionBounds::Unknown => return Err(PlacementMotionError::Unprovable),
        };
        Ok(PlacementMotion {
            committed_travel_mm,
            hard_clamped,
        })
    }

    /// 下一拍会在哪一处够得到的入口硬截断。够不到的后缀不再查让行、下游或排队。
    fn admission_stop(
        self,
        state: &VehicleState,
        candidate_sequence: u32,
        incoming: &[(crate::ConflictPassageAddress, ApproachEstimate)],
    ) -> AdmissionPreview {
        #[cfg(any(test, feature = "placement-fixtures"))]
        if state.handle.index() == u32::MAX {
            CANDIDATE_ADMISSION_CALLS.with(|cell| cell.set(cell.get().saturating_add(1)));
        }
        let source = ContenderBuilt {
            generation: self.binding.world_generation,
            sequence: self.committed.observation_state_sequence,
        };
        if self.derived.spawn_contenders.built_for != Some(source) {
            return AdmissionPreview::Unprovable;
        }
        let Some(compiled) = self.compiled_route(state.route) else {
            return AdmissionPreview::Clear;
        };
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile);
        let Some(profile) = profile else {
            return AdmissionPreview::Unprovable;
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let reach = MotionReach::from_tick(state.speed_mm_s, profile.max_accel(), delta_s);
        let first_hop = if state.progress_mm == 0 && state.carry_um == 0 {
            state.route_edge_index.saturating_sub(1)
        } else {
            state.route_edge_index
        };
        let mut conflict_index = compiled.conflicts.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:1942");
            |entry| entry.admission_hop < first_hop
        });
        let mut waiting_index = compiled.waiting.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:1945");
            |entry| entry.entry_hop < first_hop
        });
        let mut deferred: Option<crate::kernel::waiting::WaitingStopConstraint> = None;
        let mut blocked_by_reach = false;
        let mut granted_hop: Option<u32> = None;
        loop {
            let conflict_hop = compiled
                .conflicts
                .get(conflict_index)
                .map(|entry| entry.admission_hop);
            let waiting_hop = compiled
                .waiting
                .get(waiting_index)
                .map(|entry| entry.entry_hop);
            let Some(hop) = (match (conflict_hop, waiting_hop) {
                (Some(conflict), Some(waiting)) => Some(conflict.min(waiting)),
                (Some(conflict), None) => Some(conflict),
                (None, Some(waiting)) => Some(waiting),
                (None, None) => None,
            }) else {
                break;
            };
            let Some(stop_index) = usize::try_from(hop).ok().and_then(|hop| hop.checked_add(1))
            else {
                return AdmissionPreview::Unprovable;
            };
            let Some(distance) = distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                state.route_edge_index as usize,
                state.progress_mm,
                stop_index,
            ) else {
                return AdmissionPreview::Unprovable;
            };
            let within = match distance {
                BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
                BoundedDistance::BeyondFinite => false,
            };
            if let Some(stop) = deferred
                && hop >= stop.hop
            {
                return AdmissionPreview::Stop(stop);
            }
            if !within {
                blocked_by_reach = true;
                break;
            }
            if granted_hop.is_some_and(|granted| hop > granted) {
                return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                    distance,
                    hop,
                });
            }
            let mut hop_granted = false;
            if conflict_hop == Some(hop) {
                if self.hop_is_restrictive(compiled, hop, state.profile) {
                    break;
                }
                match self.conflict_hop_admission(
                    state,
                    compiled,
                    hop,
                    conflict_index,
                    distance,
                    candidate_sequence,
                    incoming,
                ) {
                    AdmissionPreview::Clear => hop_granted = true,
                    other => return other,
                }
                while conflict_index < compiled.conflicts.len()
                    && compiled.conflicts[conflict_index].admission_hop == hop
                {
                    conflict_index = conflict_index.saturating_add(1);
                }
            }
            if waiting_hop == Some(hop) {
                match self.waiting_hop_admission(
                    state,
                    compiled,
                    waiting_index,
                    distance,
                    candidate_sequence,
                    profile.min_gap_mm(),
                ) {
                    AdmissionPreview::Clear => hop_granted = true,
                    AdmissionPreview::Stop(stop) if stop.hop <= hop => {
                        return AdmissionPreview::Stop(stop);
                    }
                    AdmissionPreview::Stop(stop) => deferred = Some(stop),
                    AdmissionPreview::Unprovable => return AdmissionPreview::Unprovable,
                    AdmissionPreview::Alloc => return AdmissionPreview::Alloc,
                }
                waiting_index = compiled.waiting.len();
            }
            if hop_granted {
                granted_hop = Some(hop);
            }
        }
        if blocked_by_reach {
            AdmissionPreview::Clear
        } else if let Some(stop) = deferred {
            AdmissionPreview::Stop(stop)
        } else {
            AdmissionPreview::Clear
        }
    }

    fn hop_is_restrictive(
        self,
        compiled: &CompiledRoute,
        hop: u32,
        profile: VehicleProfileOrdinal,
    ) -> bool {
        usize::try_from(hop).ok().is_some_and(|index| {
            compiled
                .hop_gate
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|gate| self.gate_is_restrictive(gate, profile))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn conflict_hop_admission(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        occurrence_index: usize,
        gate_distance: BoundedDistance,
        candidate_sequence: u32,
        incoming: &[(crate::ConflictPassageAddress, ApproachEstimate)],
    ) -> AdmissionPreview {
        let overlay = CandidateOverlay {
            incoming,
            obstacle: (state.handle.index() == u32::MAX).then_some(state),
        };
        let stop = AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance: gate_distance,
            hop,
        });
        let mut index = occurrence_index;
        let mut owned = false;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let address = compiled.conflicts[index].address();
            if self
                .conflict_read()
                .cells_unavailable(state.handle, std::slice::from_ref(&address))
            {
                owned = true;
            }
            index = index.saturating_add(1);
        }
        if owned {
            return stop;
        }
        let Some(rank) =
            self.candidate_rank(compiled, hop, occurrence_index, state, candidate_sequence)
        else {
            return AdmissionPreview::Unprovable;
        };
        let staged = match self.acquisitions_before(rank, overlay) {
            Ok(staged) => staged,
            Err(preview) => return preview,
        };
        index = occurrence_index;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let occurrence = &compiled.conflicts[index];
            let zone = occurrence.zone.index();
            if self.derived.spawn_contenders.best.get(zone).is_none() {
                return AdmissionPreview::Unprovable;
            }
            if staged.zones.contains(&zone) {
                return stop;
            }
            index = index.saturating_add(1);
        }
        if !rank.is_protected() {
            match self.yield_outcome(state, compiled, hop, occurrence_index, &[]) {
                YieldAdmission::Clear => {}
                YieldAdmission::Stop => return stop,
                YieldAdmission::Unprovable => return AdmissionPreview::Unprovable,
            }
        }
        self.downstream_admission(state, compiled, hop, gate_distance, rank, overlay)
    }

    fn candidate_rank(
        self,
        compiled: &CompiledRoute,
        hop: u32,
        occurrence_index: usize,
        state: &VehicleState,
        candidate_sequence: u32,
    ) -> Option<ContenderRank> {
        let gate = compiled
            .hop_gate
            .get(usize::try_from(hop).ok()?)
            .copied()
            .flatten()?;
        let protected = match self.gate_policy_decision(gate, state.profile) {
            crate::GatePolicyDecision::DenyAndStop => return None,
            crate::GatePolicyDecision::Candidate(crate::GateCandidateKind::Protected) => true,
            crate::GatePolicyDecision::Candidate(_) => false,
        };
        let policy = self.policy()?;
        let mut priority = None;
        let mut saw_stream = false;
        let mut index = occurrence_index;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let rule = policy.stream(compiled.conflicts[index].stream, state.class)?;
            saw_stream = true;
            priority =
                Some(priority.map_or(rule.priority(), |current: i32| current.min(rule.priority())));
            index = index.saturating_add(1);
        }
        if !saw_stream {
            return None;
        }
        let (first_eligible, waiting_sequence) =
            self.admission_clocks(state, hop, occurrence_index as u32);
        Some(ContenderRank::new(
            protected,
            priority,
            first_eligible,
            waiting_sequence,
            candidate_sequence,
        ))
    }

    fn admission_clocks(
        self,
        state: &VehicleState,
        hop: u32,
        occurrence_index: u32,
    ) -> (u64, Option<u64>) {
        let stored = self
            .committed
            .conflict_eligibility
            .get(state.handle.index() as usize)
            .copied()
            .flatten();
        // 正式步进把新资格记在下一拍。预览漏记时也用下一拍，不能和刚记下的车挤在同一拍。
        let first = stored
            .and_then(|item| item.tick_if_same_passage(state.route, hop, occurrence_index))
            .unwrap_or_else(|| self.committed.tick_index.saturating_add(1));
        let waiting = state
            .waiting_membership
            .map(|member| member.admission_sequence);
        (first, waiting)
    }

    /// 这辆已经在路上的申请者这一拍能不能真正占上。让行失败、格子被占、下游放不下、
    /// 或者更早的车已经占了这个路口，都算没占上。没占上的不挡后面的车。
    fn earlier_request(
        self,
        contender: crate::kernel::state::ZoneContender,
        zone: usize,
        staged: &StagedAcquire,
        overlay: CandidateOverlay<'_>,
    ) -> AdmissionPreview {
        let Some(state) = self.vehicle_state(contender.vehicle) else {
            return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                distance: BoundedDistance::Finite(0),
                hop: contender.hop,
            });
        };
        if state.status != VehicleStatus::Active {
            return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                distance: BoundedDistance::Finite(0),
                hop: contender.hop,
            });
        }
        if staged.zones.contains(&zone) {
            return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                distance: BoundedDistance::Finite(0),
                hop: contender.hop,
            });
        }
        let Some(compiled) = self.compiled_route(state.route) else {
            return AdmissionPreview::Unprovable;
        };
        let occurrence_index = compiled.conflicts.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:2231");
            |entry| entry.admission_hop < contender.hop
        });
        let mut index = occurrence_index;
        while index < compiled.conflicts.len()
            && compiled.conflicts[index].admission_hop == contender.hop
        {
            let address = compiled.conflicts[index].address();
            if self
                .conflict_read()
                .cells_unavailable(state.handle, std::slice::from_ref(&address))
            {
                return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                    distance: BoundedDistance::Finite(0),
                    hop: contender.hop,
                });
            }
            index = index.saturating_add(1);
        }
        if !contender.rank.is_protected() {
            match self.yield_outcome(
                &state,
                compiled,
                contender.hop,
                occurrence_index,
                overlay.incoming,
            ) {
                YieldAdmission::Clear => {}
                YieldAdmission::Stop => {
                    return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                        distance: BoundedDistance::Finite(0),
                        hop: contender.hop,
                    });
                }
                YieldAdmission::Unprovable => return AdmissionPreview::Unprovable,
            }
        }
        match self.claim_intervals(
            &state,
            contender.hop,
            contender.rank.update_sequence(),
            overlay.obstacle,
        ) {
            Ok(ClaimRead::NoGrant) => {
                AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                    distance: BoundedDistance::Finite(0),
                    hop: contender.hop,
                })
            }
            Ok(ClaimRead::Open(intervals)) => {
                let Some(profile) = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .vehicle_profile(state.profile)
                else {
                    return AdmissionPreview::Unprovable;
                };
                if intervals.iter().any(|interval| {
                    self.conflict_read().committed_downstream_conflicts(
                        *interval,
                        state.handle,
                        profile.min_gap_mm(),
                    ) || staged
                        .intervals
                        .iter()
                        .any(|(staged_interval, staged_gap)| {
                            intervals_conflict(
                                *interval,
                                profile.min_gap_mm(),
                                *staged_interval,
                                *staged_gap,
                            )
                        })
                }) {
                    return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                        distance: BoundedDistance::Finite(0),
                        hop: contender.hop,
                    });
                }
                AdmissionPreview::Clear
            }
            Err(preview) => preview,
        }
    }

    fn yield_outcome(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        occurrence_index: usize,
        incoming: &[(crate::ConflictPassageAddress, ApproachEstimate)],
    ) -> YieldAdmission {
        let Some(policy) = self.policy() else {
            return YieldAdmission::Unprovable;
        };
        let mut index = occurrence_index;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let occurrence = compiled.conflicts[index];
            index = index.saturating_add(1);
            let Some((zone, targets)) = policy.yield_targets(
                occurrence.stream,
                state.class,
                occurrence.passage_local_index,
            ) else {
                return YieldAdmission::Unprovable;
            };
            if zone != occurrence.zone {
                return YieldAdmission::Unprovable;
            }
            let Some(stream) = policy.stream(occurrence.stream, state.class) else {
                return YieldAdmission::Unprovable;
            };
            let Some(gap_index) = stream.gap_profile_index() else {
                if targets.is_empty() {
                    continue;
                }
                return YieldAdmission::Unprovable;
            };
            let Some(gap) = self
                .binding
                .policy_binding
                .gaps()
                .get(gap_index as usize)
                .copied()
            else {
                return YieldAdmission::Unprovable;
            };
            for target in targets {
                let address = crate::ConflictPassageAddress::new(
                    occurrence.zone,
                    target.stream(),
                    target.passage_local_index(),
                );
                let Some(cell) = self.conflict_read().cell_index_of(address) else {
                    return YieldAdmission::Unprovable;
                };
                let Some(cached) = self.approach_excluding_subject(cell, address, state.handle)
                else {
                    return YieldAdmission::Unprovable;
                };
                let approach = incoming
                    .iter()
                    .fold(cached, |current, (candidate, estimate)| {
                        if *candidate != address || *estimate == ApproachEstimate::Unprovable {
                            current
                        } else {
                            more_urgent(current, *estimate)
                        }
                    });
                let lag = self
                    .conflict_read()
                    .lag_reference(address)
                    .unwrap_or(ConflictLagReference::NoHistory);
                match check_gap(
                    self.committed.time_ms,
                    lag,
                    gap.required_lag_ms(),
                    approach,
                    gap.required_lead_ms(),
                ) {
                    Some(ConflictGapOutcome::Accepted) => {}
                    Some(ConflictGapOutcome::ApproachUnprovable) | None => {
                        return YieldAdmission::Unprovable;
                    }
                    Some(ConflictGapOutcome::LagGap | ConflictGapOutcome::LeadGap) => {
                        return YieldAdmission::Stop;
                    }
                }
            }
        }
        YieldAdmission::Clear
    }

    fn downstream_admission(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        gate_distance: BoundedDistance,
        candidate_rank: ContenderRank,
        overlay: CandidateOverlay<'_>,
    ) -> AdmissionPreview {
        let stop = AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance: gate_distance,
            hop,
        });
        let Some(hop_index) = usize::try_from(hop).ok() else {
            return AdmissionPreview::Unprovable;
        };
        let Some(range) = compiled.conflict_gate_ranges.get(hop_index).copied() else {
            return AdmissionPreview::Unprovable;
        };
        if range.len == 0 {
            return AdmissionPreview::Clear;
        }
        let Ok(maneuver_index) = u32::try_from(compiled.maneuvers.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:2436");
            |entry| entry.exit_route_edge_index <= hop
        })) else {
            return AdmissionPreview::Unprovable;
        };
        let Some(passage) = crate::ConflictPassageRange::new(
            state.route,
            maneuver_index,
            hop,
            range.start,
            range.len,
        ) else {
            return AdmissionPreview::Unprovable;
        };
        let plan = match self.reservation_downstream_claim_plan(passage, state.length_mm) {
            Ok(plan) => plan,
            Err(ConflictAcquireError::NoGrant(_)) => return stop,
            Err(_) => return AdmissionPreview::Unprovable,
        };
        let target = plan.target();
        let required = match distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            target.route_edge_index() as usize,
            target.progress_mm(),
        ) {
            Some(BoundedDistance::Finite(value)) => value,
            Some(BoundedDistance::BeyondFinite) => return stop,
            None => return AdmissionPreview::Unprovable,
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return AdmissionPreview::Unprovable;
        };
        let mut claims = Vec::new();
        if super::placement::admission_reserve_denied(
            super::placement::AdmissionReserve::Downstream,
        ) || claims.try_reserve(plan.raw_interval_capacity()).is_err()
        {
            return AdmissionPreview::Alloc;
        }
        if derive_downstream_claims_from_plan(
            &compiled.edges,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            plan.plan,
            &mut claims,
        )
        .is_err()
        {
            return AdmissionPreview::Unprovable;
        }
        match self.earlier_downstream_blocks(
            candidate_rank,
            &claims,
            profile.min_gap_mm(),
            stop,
            overlay,
        ) {
            AdmissionPreview::Clear => {}
            other => return other,
        }
        if claims.iter().any(|interval| {
            self.conflict_read().committed_downstream_conflicts(
                *interval,
                state.handle,
                profile.min_gap_mm(),
            )
        }) {
            return stop;
        }
        let window = required.saturating_add(profile.min_gap_mm());
        let leader_gap = self.derived.occupancy.leader_gap(
            state.handle,
            &compiled.edges,
            state.route_edge_index as usize,
            state.progress_mm,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            LeaderQueryHorizon::new(window, window),
        );
        if leader_gap.is_some_and(|gap| {
            gap < i64::from(required).saturating_add(i64::from(profile.min_gap_mm()))
        }) {
            return stop;
        }
        if let Some(next_gate) = compiled.gate_hops.iter().copied().find(|item| *item > hop) {
            let Some(boundary) =
                crate::DownstreamRoutePoint::new(next_gate.saturating_add(1), 0, 0)
            else {
                return AdmissionPreview::Unprovable;
            };
            if plan.target() > boundary {
                return stop;
            }
        }
        match self.claim_blocked_by_parking_or_waiting(
            state,
            compiled,
            hop,
            candidate_rank.update_sequence(),
            plan.target(),
        ) {
            Ok(true) => stop,
            Ok(false) => AdmissionPreview::Clear,
            Err(AdmissionPreview::Alloc) => AdmissionPreview::Alloc,
            Err(_) => AdmissionPreview::Unprovable,
        }
    }

    /// 排在候选前面、并且这一拍真能占上的下游声明。没申请到的不算占用。
    fn earlier_downstream_blocks(
        self,
        candidate_rank: ContenderRank,
        claims: &[DownstreamInterval],
        gap_mm: u32,
        blocked: AdmissionPreview,
        overlay: CandidateOverlay<'_>,
    ) -> AdmissionPreview {
        let staged = match self.acquisitions_before(candidate_rank, overlay) {
            Ok(staged) => staged,
            Err(preview) => return preview,
        };
        if claims.iter().any(|interval| {
            staged
                .intervals
                .iter()
                .any(|(staged_interval, staged_gap)| {
                    intervals_conflict(*interval, gap_mm, *staged_interval, *staged_gap)
                })
        }) {
            blocked
        } else {
            AdmissionPreview::Clear
        }
    }

    /// 名次更靠前、并且把更前面的人这一拍已经占上的路口和下游算进去之后仍然占得上的声明。
    fn acquisitions_before(
        self,
        rank: ContenderRank,
        overlay: CandidateOverlay<'_>,
    ) -> Result<StagedAcquire, AdmissionPreview> {
        note_acquisition_replay();
        let mut earlier = Vec::new();
        note_admission_scratch();
        let lists = self.derived.spawn_contenders.read_all_zones();
        let contender_count = lists
            .iter()
            .fold(0usize, |count, list| count.saturating_add(list.len()));
        if super::placement::admission_reserve_denied(super::placement::AdmissionReserve::Order)
            || earlier.try_reserve(contender_count).is_err()
        {
            return Err(AdmissionPreview::Alloc);
        }
        for (zone, list) in lists.iter().enumerate() {
            for contender in list {
                if contender.rank.sorts_before(rank) {
                    earlier.push((zone, *contender));
                }
            }
        }
        sort_ranked_contenders(&mut earlier)?;
        let mut staged = StagedAcquire {
            intervals: Vec::new(),
            zones: Vec::new(),
        };
        let mut cursor = 0usize;
        while cursor < earlier.len() {
            let vehicle = earlier[cursor].1.vehicle;
            let hop = earlier[cursor].1.hop;
            let start = cursor;
            while cursor < earlier.len()
                && earlier[cursor].1.vehicle == vehicle
                && earlier[cursor].1.hop == hop
            {
                cursor = cursor.saturating_add(1);
            }
            let group = &earlier[start..cursor];
            if group.iter().any(|(zone, _)| staged.zones.contains(zone)) {
                continue;
            }
            let (zone, contender) = group[0];
            match self.earlier_request(contender, zone, &staged, overlay) {
                AdmissionPreview::Clear => {}
                AdmissionPreview::Stop(_) => continue,
                other => return Err(other),
            }
            if staged.zones.try_reserve(group.len()).is_err() {
                return Err(AdmissionPreview::Alloc);
            }
            for (group_zone, _) in group {
                staged.zones.push(*group_zone);
            }
            let Some(state) = self.vehicle_state(contender.vehicle) else {
                continue;
            };
            if state.status != VehicleStatus::Active {
                continue;
            }
            let Some(profile) = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
            else {
                return Err(AdmissionPreview::Unprovable);
            };
            let ClaimRead::Open(intervals) = self.claim_intervals(
                &state,
                contender.hop,
                contender.rank.update_sequence(),
                overlay.obstacle,
            )?
            else {
                continue;
            };
            if intervals.is_empty() {
                continue;
            }
            if super::placement::admission_reserve_denied(
                super::placement::AdmissionReserve::Downstream,
            ) || staged.intervals.try_reserve(intervals.len()).is_err()
            {
                return Err(AdmissionPreview::Alloc);
            }
            for interval in intervals {
                staged.intervals.push((interval, profile.min_gap_mm()));
            }
        }
        Ok(staged)
    }

    fn claim_intervals(
        self,
        state: &VehicleState,
        hop: u32,
        update_sequence: u32,
        obstacle: Option<&VehicleState>,
    ) -> Result<ClaimRead, AdmissionPreview> {
        let Some(compiled) = self.compiled_route(state.route) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(hop_index) = usize::try_from(hop).ok() else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(range) = compiled.conflict_gate_ranges.get(hop_index).copied() else {
            return Err(AdmissionPreview::Unprovable);
        };
        if range.len == 0 {
            return Ok(ClaimRead::Open(Vec::new()));
        }
        let Ok(maneuver_index) = u32::try_from(compiled.maneuvers.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:2699");
            |entry| entry.exit_route_edge_index <= hop
        })) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(passage) = crate::ConflictPassageRange::new(
            state.route,
            maneuver_index,
            hop,
            range.start,
            range.len,
        ) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let plan = match self.reservation_downstream_claim_plan(passage, state.length_mm) {
            Ok(plan) => plan,
            Err(ConflictAcquireError::NoGrant(_)) => return Ok(ClaimRead::NoGrant),
            Err(_) => return Err(AdmissionPreview::Unprovable),
        };
        let mut claims = Vec::new();
        if super::placement::admission_reserve_denied(
            super::placement::AdmissionReserve::Downstream,
        ) || claims.try_reserve(plan.raw_interval_capacity()).is_err()
        {
            return Err(AdmissionPreview::Alloc);
        }
        if derive_downstream_claims_from_plan(
            &compiled.edges,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            plan.plan,
            &mut claims,
        )
        .is_err()
        {
            return Err(AdmissionPreview::Unprovable);
        }
        let target = plan.target();
        let required = match distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            target.route_edge_index() as usize,
            target.progress_mm(),
        ) {
            Some(BoundedDistance::Finite(value)) => value,
            Some(BoundedDistance::BeyondFinite) => return Ok(ClaimRead::NoGrant),
            None => return Err(AdmissionPreview::Unprovable),
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let leader_gap = self.derived.occupancy.leader_gap(
            state.handle,
            &compiled.edges,
            state.route_edge_index as usize,
            state.progress_mm,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            LeaderQueryHorizon::new(u32::MAX, u32::MAX),
        );
        if leader_gap.is_some_and(|gap| {
            gap < i64::from(required).saturating_add(i64::from(profile.min_gap_mm()))
        }) {
            return Ok(ClaimRead::NoGrant);
        }
        if let Some(next_gate) = compiled.gate_hops.iter().copied().find(|item| *item > hop) {
            let Some(boundary) =
                crate::DownstreamRoutePoint::new(next_gate.saturating_add(1), 0, 0)
            else {
                return Err(AdmissionPreview::Unprovable);
            };
            if target > boundary {
                return Ok(ClaimRead::NoGrant);
            }
        }
        if self.claim_blocked_by_parking_or_waiting(
            state,
            compiled,
            hop,
            update_sequence,
            target,
        )? {
            return Ok(ClaimRead::NoGrant);
        }
        if let Some(obstacle) = obstacle
            && self.obstacle_blocks_claims(&claims, profile.min_gap_mm(), obstacle)?
        {
            return Ok(ClaimRead::NoGrant);
        }
        Ok(ClaimRead::Open(claims))
    }

    /// 这一拍会申请、且下游和候选声明重叠的车。算不清的跳过。分配失败往外传。
    pub(crate) fn contenders_sharing_downstream(
        self,
        claims: &[DownstreamInterval],
        claim_gap_mm: u32,
    ) -> Result<Vec<crate::VehicleHandle>, PlacementMotionError> {
        if claims.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        let lists = self.derived.spawn_contenders.read_all_zones();
        let zone_count = lists.len();
        let mut zone_index = 0usize;
        while zone_index < zone_count {
            let zone = zone_index;
            zone_index = zone_index.saturating_add(1);
            let len = self
                .derived
                .spawn_contenders
                .best
                .get(zone)
                .map(|list| list.len())
                .unwrap_or(0);
            let mut item = 0usize;
            while item < len {
                let Some(contender) = self
                    .derived
                    .spawn_contenders
                    .best
                    .get(zone)
                    .and_then(|list| list.get(item))
                    .copied()
                else {
                    break;
                };
                item = item.saturating_add(1);
                if found.contains(&contender.vehicle) {
                    continue;
                }
                let Some(state) = self.vehicle_state(contender.vehicle) else {
                    continue;
                };
                if state.status != VehicleStatus::Active {
                    continue;
                }
                let gap = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .vehicle_profile(state.profile)
                    .map(|profile| profile.min_gap_mm())
                    .unwrap_or(0);
                match self.claim_intervals(
                    &state,
                    contender.hop,
                    contender.rank.update_sequence(),
                    None,
                ) {
                    Ok(ClaimRead::Open(theirs)) => {
                        let overlaps = theirs.iter().any(|interval| {
                            claims.iter().any(|claim| {
                                intervals_conflict(*claim, claim_gap_mm, *interval, gap)
                            })
                        });
                        if overlaps {
                            found
                                .try_reserve(1)
                                .map_err(|_| PlacementMotionError::Alloc)?;
                            found.push(contender.vehicle);
                        }
                    }
                    Ok(ClaimRead::NoGrant) => {}
                    Err(AdmissionPreview::Alloc) => return Err(PlacementMotionError::Alloc),
                    Err(_) => {}
                }
            }
        }
        Ok(found)
    }

    /// 车身沿路线从后杠铺到前杠。半开区间；贴在一点上的零长度不占下游。
    fn body_intervals(
        self,
        state: &VehicleState,
    ) -> Result<Vec<DownstreamInterval>, AdmissionPreview> {
        let Some(compiled) = self.compiled_route(state.route) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let Ok(index) = usize::try_from(state.route_edge_index) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let mut intervals = Vec::new();
        note_admission_scratch();
        let slots = body_interval_slots(state.length_mm);
        note_body_reserve(slots);
        if intervals.try_reserve(slots).is_err() {
            return Err(AdmissionPreview::Alloc);
        }
        let walked = for_each_occupancy_interval(
            lengths,
            &compiled.edges,
            index,
            state.progress_mm,
            state.length_mm,
            |edge, start_mm, end_mm| {
                if let Some(interval) = DownstreamInterval::new(edge, start_mm, end_mm) {
                    intervals.push(interval);
                }
            },
        );
        if walked.is_none() {
            return Err(AdmissionPreview::Unprovable);
        }
        Ok(intervals)
    }

    /// 已有声明和这辆还没提交的车身，在同一条边上叠住或间距小于最小跟车间隙。
    fn obstacle_blocks_claims(
        self,
        claims: &[DownstreamInterval],
        claim_gap_mm: u32,
        obstacle: &VehicleState,
    ) -> Result<bool, AdmissionPreview> {
        if claims.is_empty() {
            return Ok(false);
        }
        let body = self.body_intervals(obstacle)?;
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(obstacle.profile)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let body_gap_mm = profile.min_gap_mm();
        Ok(claims.iter().any(|claim| {
            body.iter()
                .any(|occupied| intervals_conflict(*claim, claim_gap_mm, *occupied, body_gap_mm))
        }))
    }

    /// 已预约车位，或下一拍预览真正会用上的排队停车点，挡住这段声明。
    fn claim_blocked_by_parking_or_waiting(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        update_sequence: u32,
        target: crate::DownstreamRoutePoint,
    ) -> Result<bool, AdmissionPreview> {
        if self.reserved_parking_blocks_claim(state, target)? {
            return Ok(true);
        }
        let Some(stop_hop) = self.next_tick_waiting_stop_hop(state, compiled, update_sequence)?
        else {
            return Ok(false);
        };
        if stop_hop <= hop {
            return Ok(false);
        }
        let Some(boundary) = crate::DownstreamRoutePoint::new(stop_hop.saturating_add(1), 0, 0)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        Ok(target > boundary)
    }

    /// 下一拍排队阶段会写下的停车 hop。够不着的满区没有计划，也不成停车点。
    /// 给得进并且预览越过下一处入口时，停车点在那一处。
    fn next_tick_waiting_stop_hop(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        update_sequence: u32,
    ) -> Result<Option<u32>, AdmissionPreview> {
        if compiled.waiting.is_empty() {
            return Ok(None);
        }
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let Some(horizon) = leader_query_horizon(state.speed_mm_s, profile, delta_s) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let cursor = state.route_edge_index as usize;
        let gate_index = compiled.gate_hops.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:2994");
            |gate| (*gate as usize) < cursor
        });
        let Some(gate_hop) = compiled.gate_hops.get(gate_index).copied() else {
            return Ok(None);
        };
        let Some(gate_index) = usize::try_from(gate_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let gate_distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            state.progress_mm,
            gate_index,
        );
        let Some(BoundedDistance::Finite(gate_distance_mm)) = gate_distance else {
            return Ok(None);
        };
        if gate_distance_mm > horizon.front_query_mm {
            return Ok(None);
        }
        let Some(preview) =
            self.preview_active_vehicle_with_waiting_stop(*state, delta_s, None, Some(horizon))
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let first_pending = compiled.waiting.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:3025");
            |occurrence| occurrence.entry_hop < state.route_edge_index
        });
        let Some((occurrence_index, occurrence)) = compiled
            .waiting
            .iter()
            .copied()
            .enumerate()
            .skip(first_pending)
            .find(|(_, occurrence)| {
                let held = state.waiting_membership.is_some_and(|membership| {
                    membership.waiting_zone == occurrence.zone
                        && membership.release_hop == occurrence.release_hop
                }) && state.maneuver_traversal.is_some_and(|traversal| {
                    traversal.maneuver_occurrence_index == occurrence.maneuver_index
                });
                !held && state.route_edge_index <= occurrence.entry_hop
            })
        else {
            return Ok(None);
        };
        if preview.next.route_edge_index <= occurrence.entry_hop {
            return Ok(None);
        }
        let Some(entry_index) = usize::try_from(occurrence.entry_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(BoundedDistance::Finite(approach_mm)) = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            state.progress_mm,
            entry_index,
        ) else {
            return Ok(None);
        };
        match self.waiting_grant(
            state,
            occurrence,
            approach_mm,
            update_sequence,
            profile.min_gap_mm(),
            None,
        ) {
            WaitingGrant::Denied => Ok(Some(occurrence.entry_hop)),
            WaitingGrant::Granted => Ok(compiled
                .waiting
                .get(occurrence_index.saturating_add(1))
                .filter(|next| preview.next.route_edge_index > next.entry_hop)
                .map(|next| next.entry_hop)),
            WaitingGrant::Unprovable => Err(AdmissionPreview::Unprovable),
        }
    }

    /// 格点到达去掉这辆车自己。只读这个格子留下的两名车，不随更后面的人变长。
    /// 格点不存在或按需求值不成立时返回 `None`，调用方按不可证明处理。
    fn approach_excluding_subject(
        self,
        cell: usize,
        address: crate::ConflictPassageAddress,
        subject: crate::VehicleHandle,
    ) -> Option<ApproachEstimate> {
        #[cfg(any(test, feature = "placement-fixtures"))]
        {
            EXCLUSION_CALLS.with(|count| count.set(count.get().saturating_add(1)));
            EXCLUSION_WORK.with(|count| count.set(count.get().saturating_add(1)));
        }
        self.contender_cell(cell, address)
            .ok()
            .flatten()
            .map(|slot| slot.value_excluding(subject))
    }

    /// 已预约的停车入口在声明终点前面时，下一拍不会把这段下游占上。
    fn reserved_parking_blocks_claim(
        self,
        state: &VehicleState,
        target: crate::DownstreamRoutePoint,
    ) -> Result<bool, AdmissionPreview> {
        let Some(ParkingBinding::Reserved(reservation)) =
            self.committed.parking.binding(state.handle)
        else {
            return Ok(false);
        };
        if reservation.route() != state.route {
            return Err(AdmissionPreview::Unprovable);
        }
        let Some((_, progress_mm)) = self.reservation_anchor(reservation) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(parking) =
            crate::DownstreamRoutePoint::new(reservation.entry_route_occurrence(), progress_mm, 0)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        Ok(target > parking)
    }

    /// 新车这一拍自己的停车点和占得上的下游。整次生成只算一遍。
    pub(crate) fn candidate_hold(
        self,
        candidate: &VehicleState,
        update_sequence: u32,
        first_hop: Option<u32>,
        incoming: &[(crate::ConflictPassageAddress, ApproachEstimate)],
    ) -> Result<(Option<u32>, Vec<DownstreamInterval>), PlacementMotionError> {
        let blocked = match self.admission_stop(candidate, update_sequence, incoming) {
            AdmissionPreview::Clear => None,
            AdmissionPreview::Stop(stop) => Some(stop.hop),
            AdmissionPreview::Unprovable => return Err(PlacementMotionError::Unprovable),
            AdmissionPreview::Alloc => return Err(PlacementMotionError::Alloc),
        };
        let claims = if let Some(hop) = first_hop {
            if blocked.is_none_or(|stop| hop < stop) {
                match self.claim_intervals(candidate, hop, update_sequence, None) {
                    Ok(ClaimRead::Open(claims)) => claims,
                    Ok(ClaimRead::NoGrant) => Vec::new(),
                    Err(AdmissionPreview::Alloc) => return Err(PlacementMotionError::Alloc),
                    Err(_) => return Err(PlacementMotionError::Unprovable),
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        Ok((blocked, claims))
    }

    /// 新车的接近或更优先的名次，会不会在这一拍给这辆已有车多加一个停车点。
    pub(crate) fn incoming_hard_stop(
        self,
        existing: &VehicleState,
        existing_sequence: u32,
        pressure: IncomingPressure<'_>,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, PlacementMotionError> {
        let Some(compiled) = self.compiled_route(existing.route) else {
            return Ok(None);
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(existing.profile)
        else {
            return Err(PlacementMotionError::Unprovable);
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let reach = MotionReach::from_tick(existing.speed_mm_s, profile.max_accel(), delta_s);
        let first_hop = if existing.progress_mm == 0 && existing.carry_um == 0 {
            existing.route_edge_index.saturating_sub(1)
        } else {
            existing.route_edge_index
        };
        let candidate_blocked_at = pressure.candidate_blocked_at;
        let candidate_claims = pressure.candidate_claims;
        let candidate_gap = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(pressure.candidate.profile)
            .map(|profile| profile.min_gap_mm())
            .unwrap_or(0);
        let candidate_reaches =
            |gate: u32| candidate_blocked_at.is_none_or(|blocked| gate < blocked);
        let mut conflict_stop = None;
        let mut index = compiled.conflicts.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("tick:3197");
            |entry| entry.admission_hop < first_hop
        });
        while index < compiled.conflicts.len() {
            let hop = compiled.conflicts[index].admission_hop;
            let Some(stop_index) = usize::try_from(hop).ok().and_then(|hop| hop.checked_add(1))
            else {
                return Err(PlacementMotionError::Unprovable);
            };
            let Some(distance) = distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                existing.route_edge_index as usize,
                existing.progress_mm,
                stop_index,
            ) else {
                return Err(PlacementMotionError::Unprovable);
            };
            let within = match distance {
                BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
                BoundedDistance::BeyondFinite => false,
            };
            if !within || self.hop_is_restrictive(compiled, hop, existing.profile) {
                break;
            }
            let stop = crate::kernel::waiting::WaitingStopConstraint { distance, hop };
            let displaced = pressure.ranks.iter().any(|(zone, rank, candidate_hop)| {
                candidate_reaches(*candidate_hop)
                    && compiled.conflicts[index..]
                        .iter()
                        .take_while(|entry| entry.admission_hop == hop)
                        .any(|entry| entry.zone.index() == *zone)
                    && self
                        .derived
                        .spawn_contenders
                        .read_zone(*zone)
                        .is_some_and(|list| {
                            list.iter().any(|best| {
                                best.vehicle == existing.handle && rank.sorts_before(best.rank)
                            })
                        })
            });
            if displaced {
                conflict_stop = Some(stop);
                break;
            }
            match self.claim_intervals(existing, hop, existing_sequence, None) {
                Ok(ClaimRead::NoGrant) => {}
                Ok(ClaimRead::Open(old_claims)) => {
                    match self.obstacle_blocks_claims(
                        &old_claims,
                        profile.min_gap_mm(),
                        pressure.candidate,
                    ) {
                        Ok(true) => {
                            conflict_stop = Some(stop);
                            break;
                        }
                        Ok(false) => {}
                        Err(AdmissionPreview::Alloc) => {
                            return Err(PlacementMotionError::Alloc);
                        }
                        Err(_) => return Err(PlacementMotionError::Unprovable),
                    }
                    if let Some(old_rank) =
                        self.candidate_rank(compiled, hop, index, existing, existing_sequence)
                    {
                        let candidate_ahead =
                            pressure.ranks.iter().any(|(_, rank, candidate_hop)| {
                                candidate_reaches(*candidate_hop) && rank.sorts_before(old_rank)
                            });
                        if candidate_ahead
                            && !candidate_claims.is_empty()
                            && old_claims.iter().any(|interval| {
                                candidate_claims.iter().any(|candidate_interval| {
                                    intervals_conflict(
                                        *interval,
                                        profile.min_gap_mm(),
                                        *candidate_interval,
                                        candidate_gap,
                                    )
                                })
                            })
                        {
                            conflict_stop = Some(stop);
                            break;
                        }
                    }
                }
                Err(AdmissionPreview::Alloc) => return Err(PlacementMotionError::Alloc),
                Err(_) => {}
            }
            let protected = self
                .candidate_rank(compiled, hop, index, existing, existing_sequence)
                .is_some_and(|rank| rank.is_protected());
            if !protected {
                match (
                    self.yield_outcome(existing, compiled, hop, index, &[]),
                    self.yield_outcome(existing, compiled, hop, index, pressure.approaches),
                ) {
                    (YieldAdmission::Clear, YieldAdmission::Stop) => {
                        conflict_stop = Some(stop);
                        break;
                    }
                    (YieldAdmission::Clear, YieldAdmission::Unprovable) => {
                        return Err(PlacementMotionError::Unprovable);
                    }
                    _ => {}
                }
            }
            while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop
            {
                index = index.saturating_add(1);
            }
        }
        let waiting_stop = self.induced_waiting_stop(
            existing,
            existing_sequence,
            profile.min_gap_mm(),
            reach,
            candidate_blocked_at,
            pressure,
        )?;
        Ok(nearer_induced(conflict_stop, waiting_stop))
    }

    /// 排队入口不必同时是冲突入口。新车抢走名额时，按这辆旧车自己的入口复核。
    fn induced_waiting_stop(
        self,
        existing: &VehicleState,
        existing_sequence: u32,
        min_gap_mm: u32,
        reach: Option<MotionReach>,
        candidate_blocked_at: Option<u32>,
        pressure: IncomingPressure<'_>,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, PlacementMotionError> {
        let Some(compiled) = self.compiled_route(existing.route) else {
            return Ok(None);
        };
        let Some((zone, waiting_hop, entrant)) = pressure.waiting else {
            return Ok(None);
        };
        if candidate_blocked_at.is_some_and(|blocked| waiting_hop >= blocked) {
            return Ok(None);
        }
        let first_hop = if existing.progress_mm == 0 && existing.carry_um == 0 {
            existing.route_edge_index.saturating_sub(1)
        } else {
            existing.route_edge_index
        };
        let Some(occurrence) = compiled
            .waiting
            .iter()
            .copied()
            .find(|entry| entry.zone.index() == zone && entry.entry_hop >= first_hop)
        else {
            return Ok(None);
        };
        let hop = occurrence.entry_hop;
        let Some(stop_index) = usize::try_from(hop).ok().and_then(|hop| hop.checked_add(1)) else {
            return Err(PlacementMotionError::Unprovable);
        };
        let Some(distance) = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            existing.route_edge_index as usize,
            existing.progress_mm,
            stop_index,
        ) else {
            return Err(PlacementMotionError::Unprovable);
        };
        let within = match distance {
            BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
            BoundedDistance::BeyondFinite => false,
        };
        if !within || self.hop_is_restrictive(compiled, hop, existing.profile) {
            return Ok(None);
        }
        let BoundedDistance::Finite(approach) = distance else {
            return Ok(None);
        };
        let without = self.waiting_grant(
            existing,
            occurrence,
            approach,
            existing_sequence,
            min_gap_mm,
            None,
        );
        let with = self.waiting_grant(
            existing,
            occurrence,
            approach,
            existing_sequence,
            min_gap_mm,
            Some(entrant),
        );
        if matches!(
            (without, with),
            (WaitingGrant::Granted, WaitingGrant::Denied)
        ) {
            Ok(Some(crate::kernel::waiting::WaitingStopConstraint {
                distance,
                hop,
            }))
        } else {
            Ok(None)
        }
    }

    fn waiting_hop_admission(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        occurrence_index: usize,
        gate_distance: BoundedDistance,
        candidate_sequence: u32,
        min_gap_mm: u32,
    ) -> AdmissionPreview {
        let Some(occurrence) = compiled.waiting.get(occurrence_index).copied() else {
            return AdmissionPreview::Unprovable;
        };
        let stop_here = AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance: gate_distance,
            hop: occurrence.entry_hop,
        });
        let Some(approach_mm) = (|| {
            let BoundedDistance::Finite(mm) = gate_distance else {
                return None;
            };
            Some(mm)
        })() else {
            return AdmissionPreview::Unprovable;
        };
        let granted = match self.waiting_grant(
            state,
            occurrence,
            approach_mm,
            candidate_sequence,
            min_gap_mm,
            None,
        ) {
            WaitingGrant::Granted => true,
            WaitingGrant::Denied => false,
            WaitingGrant::Unprovable => return AdmissionPreview::Unprovable,
        };
        if !granted {
            return stop_here;
        }
        let Some(next) = compiled
            .waiting
            .get(occurrence_index.saturating_add(1))
            .copied()
        else {
            return AdmissionPreview::Clear;
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let Some(preview) =
            self.preview_active_vehicle_with_waiting_stop(*state, delta_s, None, None)
        else {
            return AdmissionPreview::Unprovable;
        };
        if preview.next.route_edge_index <= next.entry_hop {
            return AdmissionPreview::Clear;
        }
        let Some(stop_index) = usize::try_from(next.entry_hop)
            .ok()
            .and_then(|hop| hop.checked_add(1))
        else {
            return AdmissionPreview::Unprovable;
        };
        let Some(distance) = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            stop_index,
        ) else {
            return AdmissionPreview::Unprovable;
        };
        let BoundedDistance::Finite(_) = distance else {
            return AdmissionPreview::Unprovable;
        };
        AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance,
            hop: next.entry_hop,
        })
    }

    fn waiting_grant(
        self,
        state: &VehicleState,
        occurrence: crate::kernel::tables::WaitingOccurrence,
        approach_mm: u32,
        candidate_sequence: u32,
        min_gap_mm: u32,
        extra: Option<crate::kernel::state::WaitingEntrant>,
    ) -> WaitingGrant {
        let zone_index = occurrence.zone.index();
        let Some(zone_state) = self.committed.waiting_zones.get(zone_index) else {
            return WaitingGrant::Unprovable;
        };
        let Some(zone) = self
            .binding
            .revision
            .traffic()
            .relations()
            .waiting_zone(occurrence.zone)
        else {
            return WaitingGrant::Unprovable;
        };
        // R6-2 复审修：拍初已占存储读派生聚合（与队列链同维护的 O(1) 读，
        // 原逐成员遍历的 Unprovable 保守语义由异常哨兵保留）。
        let Some(mut used) = self
            .derived
            .waiting_occupied_storage_mm
            .get(zone_index)
            .filter(|used| **used != u64::MAX)
            .copied()
        else {
            return WaitingGrant::Unprovable;
        };
        let mut occupancy = zone_state.occupancy;
        let Some(entrants) = self.derived.spawn_contenders.read_waiting(zone_index) else {
            return WaitingGrant::Unprovable;
        };
        let mut extra = extra;
        let mut cursor = 0usize;
        loop {
            let listed = entrants.get(cursor).copied();
            let extra_first = match (extra, listed) {
                (Some(next), Some(listed)) => {
                    (next.approach_mm, next.update_sequence)
                        <= (listed.approach_mm, listed.update_sequence)
                }
                (Some(_), None) => true,
                _ => false,
            };
            let Some(entrant) = (if extra_first {
                extra.take()
            } else {
                cursor = cursor.saturating_add(1);
                listed
            }) else {
                break;
            };
            let closer = entrant.approach_mm < approach_mm
                || (entrant.approach_mm == approach_mm
                    && entrant.update_sequence < candidate_sequence);
            if !closer {
                break;
            }
            if occupancy >= zone.max_occupancy() {
                continue;
            }
            let gap = if occupancy == 0 {
                0
            } else {
                u64::from(entrant.min_gap_mm)
            };
            let Some(next_used) = used
                .checked_add(gap)
                .and_then(|value| value.checked_add(u64::from(entrant.length_mm)))
            else {
                return WaitingGrant::Unprovable;
            };
            if next_used > u64::from(occurrence.storage_length_mm) {
                continue;
            }
            used = next_used;
            occupancy = occupancy.saturating_add(1);
        }
        if occupancy >= zone.max_occupancy() {
            return WaitingGrant::Denied;
        }
        let gap = if occupancy == 0 {
            0
        } else {
            u64::from(min_gap_mm)
        };
        let Some(required) = used
            .checked_add(gap)
            .and_then(|value| value.checked_add(u64::from(state.length_mm)))
        else {
            return WaitingGrant::Unprovable;
        };
        if required > u64::from(occurrence.storage_length_mm) {
            WaitingGrant::Denied
        } else {
            WaitingGrant::Granted
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_motion_inputs(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: &CompiledRoute,
        profile: VehicleProfileView,
        delta_s: f32,
        parking_binding: Option<ParkingBinding>,
        horizon: Option<LeaderQueryHorizon>,
        leader_gap_override: Option<Option<(i64, u32)>>,
    ) -> Option<MotionInputs> {
        self.prepare_motion_inputs_at(
            state,
            compiled,
            profile,
            delta_s,
            parking_binding,
            horizon,
            leader_gap_override,
            None,
        )
    }

    /// 同 [`Self::prepare_motion_inputs`]；`cursor_row` 是本车所在（路线, 游标）的
    /// 物理行缓存，键已核对，结果与不给时相同。
    #[allow(clippy::too_many_arguments)]
    fn prepare_motion_inputs_at(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: &CompiledRoute,
        profile: VehicleProfileView,
        delta_s: f32,
        parking_binding: Option<ParkingBinding>,
        horizon: Option<LeaderQueryHorizon>,
        leader_gap_override: Option<Option<(i64, u32)>>,
        cursor_row: Option<&MotionCursorRow>,
    ) -> Option<MotionInputs> {
        let position = state.position();
        let cursor_row =
            cursor_row.filter(|row| row.matches(state.route(), position.route_edge_index));
        #[cfg(test)]
        note_columnar_work(0, 1);
        let edges = compiled.edges.as_slice();
        let cursor = usize::try_from(position.route_edge_index).ok()?;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let speed_limits = self
            .binding
            .revision
            .traffic()
            .lane_speed_limits_millimetres_per_second();
        let hop = match cursor_row {
            Some(row) => row.hop,
            None => crate::kernel::tables::route_hop(compiled, cursor, lengths, speed_limits)?,
        };
        let current_limit = hop.limit_mm_s?;
        let desired_mm_s = profile.desired_speed_mm_s().min(current_limit);
        let horizon = match horizon {
            Some(horizon) => horizon,
            None => leader_query_horizon(state.speed_mm_s(), profile, delta_s)?,
        };
        let leader = match leader_gap_override {
            Some(leader) => leader,
            None => self.derived.occupancy.leader_observation(
                state.handle(),
                edges,
                cursor,
                position.progress_mm,
                lengths,
                horizon,
            ),
        };
        let leader_gap = leader.map(|(gap, _)| gap);
        let leader_speed_mm_s = leader.map_or(0, |(_, speed)| speed);
        let selected_handoff = self.selected_handoff(state.handle());
        let (route_end, parking, parking_brake, reservation_distance) = match selected_handoff {
            Some((record, plan)) => {
                let distances = super::handoff::selected_motion_distances(
                    self,
                    compiled,
                    record,
                    plan,
                    parking_binding,
                )
                .ok()?;
                (
                    distances.route_end,
                    distances.parking,
                    distances.parking_brake,
                    distances.protection,
                )
            }
            None => (
                remaining_to_route_end(hop.remaining_to_end?, position.progress_mm),
                self.parking_stop_distance(
                    compiled,
                    state.route(),
                    (cursor, position.progress_mm),
                    parking_binding,
                )?,
                None,
                super::handoff::execution::reservation_distance(
                    self.handoff_reservations(),
                    compiled,
                    Some(state.handle()),
                    cursor,
                    position.progress_mm,
                ),
            ),
        };
        let reach = MotionReach::from_tick(state.speed_mm_s(), profile.max_accel(), delta_s);
        // #1272：停止目标速度归约的查询范围是制动前视窗（距离比较前毫米向上
        // 取整），本拍位移上界只保留给位置截断类裁剪（hard_room 许可读取）。
        let window = MotionReach::from_braking_window(
            state.speed_mm_s(),
            profile.desired_speed_mm_s(),
            profile.max_accel(),
            profile.comfort_decel(),
            delta_s,
        )
        .or(reach);
        // 窗外没有受控门时与逐门解释同为 None，不再读受控链。
        let signal_stop = if window.is_some_and(|window| {
            hop.signal_from_start.is_none_or(|distance| {
                window.class_is_unreachable(Some(distance), position.progress_mm)
            })
        }) {
            None
        } else {
            self.signal_stop_distance(compiled, state, cursor, window)
        };
        let parking_stop = parking.map(|(_, distance)| distance);
        let selected_stop = select_movement_stop(signal_stop, parking_stop, route_end);
        let mut movement_stop = (!matches!(selected_stop.attribution, StopAttribution::RouteEnd))
            .then_some(selected_stop.distance);
        // 信号链看不到没有信号组的拒绝门。窗内查询硬房间；位置截断仍按本拍
        // reach（apply_travel 的真实跨门检查不变）。
        let gate_unreachable =
            cursor_row.is_some_and(|row| row.gate_stop_unreachable(position.progress_mm, window));
        let gate_stop = (!gate_unreachable)
            .then(|| {
                self.restrictive_gate_stop_from(
                    compiled,
                    state,
                    cursor,
                    window,
                    hop.gate_first as usize,
                )
            })
            .flatten();
        // 普通纵向运动到横移源边末端必须停车。跨过该出现的唯一途径是获准的横移。
        let handoff_stop = compiled
            .handoff_windows()
            .get(
                compiled
                    .handoff_windows()
                    .partition_point(|(i, _)| (*i as usize) < cursor),
            )
            .and_then(|(i, _)| {
                crate::kernel::tables::distance_to_occurrence_start(
                    &compiled.occurrence_segments,
                    &compiled.occurrence_offsets,
                    &compiled.segment_totals,
                    cursor,
                    position.progress_mm,
                    *i as usize + 1,
                )
            });
        let handoff_traffic_stop = reservation_distance
            .map(|distance| BoundedDistance::Finite(distance.saturating_sub(profile.min_gap_mm())));
        for gate_stop in [gate_stop, handoff_stop, handoff_traffic_stop]
            .into_iter()
            .flatten()
        {
            movement_stop = match movement_stop {
                Some(current) if !stop_is_nearer_or_equal(gate_stop, current) => Some(current),
                Some(_) | None => Some(gate_stop),
            };
        }
        #[cfg(feature = "motion-trace")]
        crate::kernel::motion_trace::record(state.handle(), |tick| {
            crate::kernel::motion_trace::TraceEvent::Stops {
                tick,
                vehicle: state.handle(),
                window_mm: window.map(|window| window.millimeters),
                signal_skipped: signal_stop.is_none()
                    && window.is_some_and(|window| {
                        hop.signal_from_start.is_none_or(|distance| {
                            window.class_is_unreachable(Some(distance), position.progress_mm)
                        })
                    }),
                signal: signal_stop.map(Into::into),
                gate: gate_stop.map(Into::into),
                movement: movement_stop.map(Into::into),
            }
        });
        let edge_length_mm = hop.length_mm?;
        let envelope_m = speed_limit_path_envelope_from(
            (edge_length_mm, current_limit),
            edges,
            lengths,
            speed_limits,
            position,
            delta_s,
            selected_handoff.is_some(),
        )?;
        let edge_remaining_mm = edge_length_mm.saturating_sub(position.progress_mm);
        // 到不了本边尽头时，许可读数不会收紧这一次 hard_room。真正跨边仍在 apply_travel_mm 里检查。
        let permitted_for_hard_room = reach.is_some_and(|reach| reach.excludes(edge_remaining_mm))
            || {
                #[cfg(test)]
                note_barrier_query(|counts| counts.hard_room_permissions += 1);
                let compiled = self.compiled_route(state.route())?;
                // F1：拍初到当前 hop 边末（该门停止线）的距离。
                self.hop_gate_permitted_with_dilemma(
                    compiled,
                    cursor,
                    state.profile(),
                    state.speed_mm_s(),
                    Some(edge_remaining_mm),
                )
            };
        let speed_drop_first = hop.speed_drop_first as usize;
        let mut inputs = MotionInputs {
            speed_mm_s: state.speed_mm_s(),
            desired_mm_s,
            current_limit_mm_s: current_limit,
            speed_drop_first,
            min_gap_mm: profile.min_gap_mm(),
            time_headway: profile.time_headway(),
            max_accel: profile.max_accel(),
            comfort_decel: profile.comfort_decel(),
            emergency_decel: profile.emergency_decel(),
            leader_gap,
            leader_speed_mm_s,
            carry_um: position.carry_um,
            route_end,
            movement_stop,
            parking_brake,
            parking,
            edge_length_mm,
            permitted_for_hard_room,
            envelope_m,
            proposal: None,
        };
        if let Some(distance) = reservation_distance {
            inputs.preserve_handoff_clearance(
                distance,
                selected_handoff.is_some(),
                self.binding.config.fixed_delta_time_ms(),
                delta_s,
            )?;
        }
        Some(inputs)
    }

    #[allow(clippy::too_many_arguments)]
    fn calculate_active_vehicle_motion(
        self,
        mut state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
        parking_binding: Option<ParkingBinding>,
        horizon: Option<LeaderQueryHorizon>,
        motion_bounds: Option<&mut MotionBounds>,
        leader_gap_override: Option<Option<(i64, u32)>>,
        leader_constraint_only: bool,
        basis_override: Option<MotionBasis>,
        basis_output: Option<&mut Option<MotionBasis>>,
        before_route_walk: Option<&mut (u32, u64)>,
    ) -> Option<VehicleState> {
        #[cfg(test)]
        MOTION_CALCULATIONS.set(MOTION_CALCULATIONS.get() + 1);
        let compiled = self.compiled_route(state.route)?;
        let mut inputs =
            match basis_override.filter(|basis| basis.matches(&state, delta_s, parking_binding)) {
                Some(basis) => basis.inputs,
                None => self.prepare_motion_inputs(
                    &state,
                    compiled,
                    self.binding
                        .revision
                        .traffic()
                        .relations()
                        .vehicle_profile(state.profile)?,
                    delta_s,
                    parking_binding,
                    horizon,
                    leader_gap_override,
                )?,
            };
        let edges = compiled.edges.as_slice();
        let cursor = state.route_edge_index as usize;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let speed_limits = self
            .binding
            .revision
            .traffic()
            .lane_speed_limits_millimetres_per_second();
        let limits = inputs.limits(
            state.progress_mm,
            waiting_stop,
            conflict_stop,
            leader_constraint_only,
        );
        let parking = inputs.parking;
        let proposal = inputs.raw_proposal(delta_s)?;
        inputs.proposal = Some(proposal);
        #[cfg(feature = "motion-trace")]
        trace_motion(
            state.handle,
            crate::kernel::motion_trace::MotionPath::Scalar,
            crate::kernel::motion_trace::TraceStart {
                route_edge_index: state.route_edge_index,
                progress_mm: state.progress_mm,
                speed_mm_s: state.speed_mm_s,
                carry_um: state.carry_um,
            },
            &inputs,
            limits.stop,
            limits.hard_room_mm,
            delta_s,
        );
        if let Some(output) = basis_output {
            *output = Some(MotionBasis {
                vehicle: state.handle,
                route: state.route,
                profile: state.profile,
                cursor: state.route_edge_index,
                progress_mm: state.progress_mm,
                delta_bits: delta_s.to_bits(),
                parking_binding,
                inputs,
            });
        }
        let (mut travel_m, next_speed_m) = si_comfort_travel(
            &inputs,
            limits.stop,
            compiled,
            lengths,
            speed_limits,
            cursor,
            state.progress_mm,
            delta_s,
        )?;
        #[cfg(feature = "motion-trace")]
        crate::kernel::motion_trace::record(state.handle, |tick| {
            crate::kernel::motion_trace::TraceEvent::SpeedDrop {
                tick,
                vehicle: state.handle,
                path: crate::kernel::motion_trace::MotionPath::Scalar,
                speed_m_s: next_speed_m,
            }
        });
        if travel_m < 0.0 {
            travel_m = 0.0;
        }
        if !travel_m.is_finite() || !next_speed_m.is_finite() {
            return None;
        }

        let hard_room = limits.hard_room_mm;
        let follower_room = inputs.feasible_follower_room_um();
        let safe_quantize = follower_room != laneflow_motion_kernel::NO_FOLLOWER_ROOM;
        let exhausted_speed = |regular: Option<u32>, arrives: bool| {
            // 整数几何 §5.1：保持义务下的到线零速，优先于其余正常行。
            if arrives {
                return 0;
            }
            limits
                .exhausted_speed_cap(&inputs, delta_s)
                .min(regular.unwrap_or(u32::MAX))
        };
        if hard_room == 0 {
            if let Some(bounds) = motion_bounds {
                *bounds = MotionBounds::HardStopped;
            }
            state.speed_mm_s = exhausted_speed(quantize_mm(safe_quantize, next_speed_m), false)
                .min(inputs.current_limit_mm_s);
            if let Some(budget) = before_route_walk {
                *budget = (state.speed_mm_s, 0);
            }
            state.carry_um = 0;
            let arrived = parking
                .is_some_and(|(reservation, _)| self.parking_arrived_for(state, reservation));
            if matches!(inputs.route_end, BoundedDistance::Finite(0)) && !arrived {
                state.status = VehicleStatus::Completed;
            }
            return Some(state);
        }

        let regular_um = quantize_um(safe_quantize, travel_m)?;
        let regular_speed = quantize_mm(safe_quantize, next_speed_m);
        // 整数几何 §5.1：候选终速取耗尽与终态清零之前的量化值。
        let held = regular_speed.and_then(|speed| {
            scalar_hold(
                &inputs,
                limits.stop,
                follower_room,
                delta_s,
                speed,
                regular_um,
            )
        });
        let (carry_um, travel_um, commit_speed, arrives) = match held {
            Some(commit) => (
                commit.carry_um,
                commit.travel_um,
                Some(commit.speed_mm_s),
                commit.arrives,
            ),
            None => (state.carry_um, regular_um, regular_speed, false),
        };
        #[cfg(feature = "motion-trace")]
        if let Some(commit) = held {
            crate::kernel::motion_trace::record(state.handle, |tick| {
                crate::kernel::motion_trace::TraceEvent::Hold {
                    tick,
                    vehicle: state.handle,
                    path: crate::kernel::motion_trace::MotionPath::Scalar,
                    commit,
                }
            });
        }
        let um = u64::from(carry_um).saturating_add(travel_um);
        let travel_mm_for_bounds = u32::try_from((um / 1_000).min(u64::from(hard_room))).ok()?;
        let exhausted_for_bounds = travel_mm_for_bounds == hard_room;
        if let Some(bounds) = motion_bounds {
            *bounds = MotionBounds::Travel {
                meters: travel_m,
                proposed_mm: um / 1_000,
                committed_mm: travel_mm_for_bounds,
                exhausted: exhausted_for_bounds,
                window_mm: motion_preview_window_mm(&inputs, delta_s),
            };
        }
        let travel_mm = travel_mm_for_bounds;
        let exhausted = exhausted_for_bounds;
        let initial_carry_um = state.carry_um;
        if exhausted {
            state.carry_um = 0;
        } else {
            state.carry_um = u16::try_from(um % 1_000).ok()?;
        }
        if let Some(budget) = before_route_walk {
            let speed = if exhausted {
                exhausted_speed(commit_speed, arrives)
            } else {
                commit_speed?
            };
            let travel_um = (u64::from(travel_mm) * 1000 + u64::from(state.carry_um))
                .saturating_sub(u64::from(initial_carry_um));
            *budget = (speed.min(inputs.current_limit_mm_s), travel_um);
        }
        self.apply_route_travel_mm(
            &mut state,
            compiled,
            travel_mm,
            0,
            waiting_stop,
            conflict_stop,
        )?;
        let committed_index = usize::try_from(state.route_edge_index).ok()?;
        let committed_edge = *edges.get(committed_index)?;
        let committed_limit = *speed_limits.get(committed_edge.index())?;
        let remaining = remaining_to_route_end(
            *compiled.remaining_to_end.get(committed_index)?,
            state.progress_mm,
        );
        let at_route_end = matches!(remaining, BoundedDistance::Finite(0));
        if exhausted || at_route_end {
            state.speed_mm_s = if at_route_end {
                0
            } else {
                exhausted_speed(commit_speed, arrives).min(committed_limit)
            };
            state.carry_um = 0;
            let arrived = parking
                .is_some_and(|(reservation, _)| self.parking_arrived_for(state, reservation));
            if at_route_end && !arrived {
                state.status = VehicleStatus::Completed;
            }
            return Some(state);
        }
        let speed_mm_s = commit_speed?.min(committed_limit);
        state.speed_mm_s = speed_mm_s;
        Some(state)
    }

    /// 从给定游标续行；横移在本拍已走的距离上界也计入黄灯困境判断。
    pub(super) fn apply_route_travel_mm(
        self,
        state: &mut VehicleState,
        compiled: &CompiledRoute,
        travel_mm: u32,
        prior_mm: u32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
    ) -> Option<()> {
        let start = *state;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        apply_travel_mm(state, &compiled.edges, lengths, travel_mm, |index| {
            let distance = distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                start.route_edge_index as usize,
                start.progress_mm,
                index + 1,
            );
            let distance = match distance {
                Some(BoundedDistance::Finite(mm)) => prior_mm.checked_add(mm),
                _ => None,
            };
            self.hop_gate_permitted_with_dilemma(
                compiled,
                index,
                start.profile,
                start.speed_mm_s,
                distance,
            ) && waiting_stop.is_none_or(|waiting| waiting.hop as usize != index)
                && conflict_stop.is_none_or(|barrier| barrier.constraint.hop as usize != index)
        })
    }

    /// 按同一拍初 binding 计算停车入口距离；外层 `None` 表示绑定不一致的失败关闭。
    pub(crate) fn parking_stop_distance(
        self,
        compiled: &CompiledRoute,
        route: crate::RouteHandle,
        front: (usize, u32),
        parking_binding: Option<ParkingBinding>,
    ) -> Option<Option<(ParkingReservation, BoundedDistance)>> {
        let Some(ParkingBinding::Reserved(reservation)) = parking_binding else {
            return Some(None);
        };
        if reservation.route() != route {
            return None;
        }
        let (edge, progress_mm) = self.reservation_anchor(reservation)?;
        let entry_index = usize::try_from(reservation.entry_route_occurrence()).ok()?;
        if compiled.edges.get(entry_index).copied()? != edge {
            return None;
        }
        let distance = distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            front.0,
            front.1,
            entry_index,
            progress_mm,
        )?;
        Some(Some((reservation, distance)))
    }

    /// 测试专用：读本拍占用索引上的前保险杠间隙。不是生产热路径。
    ///
    /// 使用与 `advance_active_vehicle` 相同的公式窗。公式非有限时 panic，
    /// 不得把失败关闭写成「本拍无前车」。调用前必须已 `rebuild_occupancy_index`。
    #[cfg(test)]
    pub(crate) fn leader_bumper_gap(
        self,
        follower: &VehicleState,
        edges: &[LaneEdgeOrdinal],
        lengths: &[u32],
    ) -> Option<i64> {
        let cursor = usize::try_from(follower.route_edge_index).ok()?;
        let horizon = self.leader_query_horizon_for(follower);
        self.derived.occupancy.leader_gap(
            follower.handle,
            edges,
            cursor,
            follower.progress_mm,
            lengths,
            horizon,
        )
    }

    /// 测试专用：计算该跟车车辆本拍的跟车前视查询窗。
    #[cfg(test)]
    pub(crate) fn leader_query_horizon_for(self, follower: &VehicleState) -> LeaderQueryHorizon {
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(follower.profile)
            .expect("test follower profile");
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        leader_query_horizon(follower.speed_mm_s, profile, delta_s)
            .expect("finite leader query horizon")
    }

    /// `cfg(test)` 全扫描再按 `bumper_gap_horizon` 过滤，不是生产热路径。
    #[cfg(test)]
    pub(crate) fn leader_bumper_gap_scan(
        self,
        follower: &VehicleState,
        edges: &[LaneEdgeOrdinal],
        lengths: &[u32],
    ) -> Option<i64> {
        let cursor = usize::try_from(follower.route_edge_index).ok()?;
        let accept = i64::from(self.leader_query_horizon_for(follower).bumper_gap_mm);
        let mut best: Option<i64> = None;
        for handle in self.committed.live_order.iter().copied() {
            if handle == follower.handle {
                continue;
            }
            let Some(leader) = self.vehicle_state(handle) else {
                continue;
            };
            if leader.status != VehicleStatus::Active {
                continue;
            }
            let Some(leader_edges) = self.route_edges(leader.route) else {
                continue;
            };
            let Ok(leader_index) = usize::try_from(leader.route_edge_index) else {
                continue;
            };
            let Some(gap) = occupancy_front_gap(
                lengths,
                edges,
                cursor,
                follower.progress_mm,
                leader_edges,
                leader_index,
                leader.progress_mm,
                leader.length_mm,
            ) else {
                continue;
            };
            if gap > accept {
                continue;
            }
            best = Some(best.map_or(gap, |current| current.min(gap)));
        }
        best
    }

    /// 下一受控门是拓扑链。绿灯则沿链继续，直到当前限制的门；不要在注册时冻红灯列。
    ///
    /// 停车距离读 hop 上已物化的 `distance_from_hop_start`，不靠两条「到路终」后缀相减。
    /// 路终越界时近处有界门距仍是 `Finite`。
    ///
    /// `reach` 有值且下一扇门已被证明严格远于本拍上界时，不再解释该门和更远的门。
    /// `None` 保持逐门解释。
    pub(crate) fn signal_stop_distance(
        self,
        compiled: &CompiledRoute,
        state: impl crate::kernel::vehicle_store::MotionRead,
        cursor: usize,
        reach: Option<MotionReach>,
    ) -> Option<BoundedDistance> {
        let position = state.position();
        let mut hop = cursor;
        let mut from_cursor_start = BoundedDistance::Finite(0);
        let mut accumulated = false;
        while hop < compiled.next_controlled.len() {
            let next = compiled.next_controlled[hop]?;
            from_cursor_start = if accumulated {
                from_cursor_start.add_bounded(next.distance_from_hop_start)
            } else {
                next.distance_from_hop_start
            };
            accumulated = true;
            if reach.is_some_and(|reach| {
                reach.class_is_unreachable(Some(from_cursor_start), position.progress_mm)
            }) {
                #[cfg(feature = "motion-trace")]
                crate::kernel::motion_trace::record(state.handle(), |tick| {
                    crate::kernel::motion_trace::TraceEvent::GateBeyondWindow {
                        tick,
                        vehicle: state.handle(),
                        hop: next.hop,
                    }
                });
                return None;
            }
            #[cfg(test)]
            note_barrier_query(|counts| counts.signal_gates += 1);
            let stop_distance = from_cursor_start.saturating_sub(position.progress_mm);
            let dilemma_exempt = matches!(stop_distance, BoundedDistance::Finite(mm)
            if self.gate_yellow_dilemma_exempt(
                next.gate,
                state.profile(),
                state.speed_mm_s(),
                mm,
            ));
            let restrictive = self.gate_is_restrictive(next.gate, state.profile());
            #[cfg(feature = "motion-trace")]
            crate::kernel::motion_trace::record(state.handle(), |tick| {
                crate::kernel::motion_trace::TraceEvent::Gate {
                    tick,
                    vehicle: state.handle(),
                    hop: next.hop,
                    distance: stop_distance.into(),
                    restrictive,
                    dilemma_exempt,
                }
            });
            if restrictive && !dilemma_exempt {
                return Some(stop_distance);
            }
            let next_hop = usize::try_from(next.hop).ok()?.checked_add(1)?;
            if next_hop <= hop {
                return None;
            }
            hop = next_hop;
        }
        None
    }

    /// 沿实际有门的 hop 找这一拍够得到的最近拒绝门，含没有信号组的门。
    ///
    /// 距离算到该 hop 的边末，与 `apply_travel_mm` 停住的位置相同。超出本拍上界就停，
    /// 更远的门留到后面的拍。`start` 为第一个不早于游标的 `gate_hops` 下标，
    /// 由编译行给出。
    fn restrictive_gate_stop_from(
        self,
        compiled: &CompiledRoute,
        state: impl crate::kernel::vehicle_store::MotionRead,
        cursor: usize,
        reach: Option<MotionReach>,
        start: usize,
    ) -> Option<BoundedDistance> {
        let position = state.position();
        for hop in compiled.gate_hops.get(start..)?.iter().copied() {
            let stop_index = usize::try_from(hop).ok()?.checked_add(1)?;
            let BoundedDistance::Finite(distance) = distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                cursor,
                position.progress_mm,
                stop_index,
            )?
            else {
                return None;
            };
            if reach.is_some_and(|reach| reach.excludes(distance)) {
                return None;
            }
            if compiled
                .hop_gate
                .get(usize::try_from(hop).ok()?)
                .copied()
                .flatten()
                .is_some_and(|gate| {
                    self.gate_is_restrictive(gate, state.profile())
                        && !self.gate_yellow_dilemma_exempt(
                            gate,
                            state.profile(),
                            state.speed_mm_s(),
                            distance,
                        )
                })
            {
                return Some(BoundedDistance::Finite(distance));
            }
        }
        None
    }

    /// 判断该机动门对指定车辆配置是否拒绝并停车。
    pub(crate) fn gate_is_restrictive(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> bool {
        matches!(
            self.gate_policy_decision(gate, profile),
            crate::GatePolicyDecision::DenyAndStop
        )
    }

    /// 按当前已提交信号求值机动门的策略决定。
    pub(crate) fn gate_policy_decision(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> crate::GatePolicyDecision {
        self.gate_policy_decision_with_signals(gate, profile, &self.committed.signal_aspects)
    }

    /// 按调用方给定的信号时刻求值机动门的策略决定；未知门、未知配置或无适用规则失败关闭为 `DenyAndStop`。
    pub(crate) fn gate_policy_decision_with_signals(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
        signal_aspects: &[laneflow_static_contract::SignalAspect],
    ) -> crate::GatePolicyDecision {
        let Some((rule, signal_group)) = self.gate_rule_and_group(gate, profile) else {
            return crate::GatePolicyDecision::DenyAndStop;
        };
        let aspect = signal_group.and_then(|group| signal_aspects.get(group.index()).copied());
        crate::kernel::conflict::interpret_gate_policy(rule, signal_group.is_some(), aspect)
            .unwrap_or(crate::GatePolicyDecision::DenyAndStop)
    }

    /// 门规则与本门信号组；未知门、未知配置或无适用规则为 `None`，调用方
    /// 失败关闭。
    fn gate_rule_and_group(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> Option<(
        laneflow_static_network::ResolvedGatePolicy,
        Option<laneflow_static_contract::SignalGroupOrdinal>,
    )> {
        let gate_view = self
            .binding
            .revision
            .traffic()
            .relations()
            .maneuver_gate(gate)?;
        let class = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(profile)
            .map(|p| p.class())?;
        let rule = self.policy().and_then(|policy| policy.gate(gate, class))?;
        Some((*rule, gate_view.signal_group()))
    }

    /// #1272 黄灯困境区逐拍许可（本拍有效法规决定的能力判据）：该门当前
    /// 决定为 `DenyAndStop`、**拒绝来自黄灯灯色本身**（绿列解释不拒绝——
    /// `Always` 等独立禁令不得被豁免）、且按该车紧急减速度的完整停车距离
    /// 放不进到停止线的距离时，当拍该门对该车为许可。逐拍、无状态、独立
    /// 于 raw proposal；红灯与既有政策解释不受影响。
    pub(crate) fn gate_yellow_dilemma_exempt(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
        speed_mm_s: u32,
        distance_mm: u32,
    ) -> bool {
        if self.gate_policy_decision(gate, profile) != crate::GatePolicyDecision::DenyAndStop {
            return false;
        }
        let Some(gate_view) = self
            .binding
            .revision
            .traffic()
            .relations()
            .maneuver_gate(gate)
        else {
            return false;
        };
        let Some(group) = gate_view.signal_group() else {
            return false;
        };
        if self.committed.signal_aspects.get(group.index()).copied()
            != Some(laneflow_static_contract::SignalAspect::Yellow)
        {
            return false;
        }
        // F1 复审修 1：拒绝须来自黄灯本身——绿列解释仍拒绝说明存在独立
        // 禁令（Always / OnRed），不得被困境区豁免解除。
        if self.gate_decision_with_aspect(gate, profile) == crate::GatePolicyDecision::DenyAndStop {
            return false;
        }
        let Some(emergency) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(profile)
            .map(|profile| profile.emergency_decel())
        else {
            return false;
        };
        // #196：按已提交整数状态精确求值 `Φ_e(V) > 1000·D`，与整数几何 §5.1 的
        // 连续判据共用同一表达式，不读 `carry_um`。
        laneflow_motion_kernel::stop_distance_um(speed_mm_s, emergency)
            > u64::from(distance_mm) * 1_000
    }

    /// 以本门组按绿灯灯色求值该门的策略决定；供困境区豁免区分「黄灯
    /// 造成的拒绝」与「独立禁令造成的拒绝」。只替换本门组的灯色解释，
    /// 不复制整个世界的灯色数组——逐门 O(1)、零分配（vehicle-following
    /// §10.3 的逐目标合同）。
    fn gate_decision_with_aspect(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> crate::GatePolicyDecision {
        let Some((rule, signal_group)) = self.gate_rule_and_group(gate, profile) else {
            return crate::GatePolicyDecision::DenyAndStop;
        };
        crate::kernel::conflict::interpret_gate_policy(
            rule,
            signal_group.is_some(),
            Some(laneflow_static_contract::SignalAspect::Green),
        )
        .unwrap_or(crate::GatePolicyDecision::DenyAndStop)
    }

    /// #1272 跨门判定的黄灯困境区许可：只有拍初按紧急减速度真正停不住的
    /// 黄灯拒绝门才放行跨越（F1 复审修 1：可停车辆到达边界也不得跨门；
    /// `Always` 禁令门不得跨门）。`distance_mm` 是拍初到该门停止线的距离。
    pub(crate) fn hop_gate_permitted_with_dilemma(
        self,
        compiled: &CompiledRoute,
        hop_index: usize,
        profile: VehicleProfileOrdinal,
        speed_mm_s: u32,
        distance_mm: Option<u32>,
    ) -> bool {
        if compiled
            .handoff_windows()
            .binary_search_by_key(&hop_index, |(i, _)| *i as usize)
            .is_ok()
        {
            return false;
        }
        match compiled.hop_gate.get(hop_index).copied().flatten() {
            Some(gate) => {
                !self.gate_is_restrictive(gate, profile)
                    || distance_mm.is_some_and(|mm| {
                        self.gate_yellow_dilemma_exempt(gate, profile, speed_mm_s, mm)
                    })
            }
            None => true,
        }
    }
}

/// P5 逐车独立计算的固定大小结果（#706 增量 B）：最终下一状态 + 停车到达
/// 观察候选。`arrival` 只表示按原语判定应生成到达观察，不代表已完成输出
/// 预留或发布；真实 `try_reserve` 与追加由协调器在该车原逻辑位置执行
///（首错交错顺序：该车全部可失败计算先于其到达 reserve）。
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct VehicleMotionOutcome {
    pub(crate) next: VehicleState,
    pub(crate) arrival: Option<ParkingArrivalObservation>,
}

/// P5 任务视图：拍初基线只读投影 + 本拍已冻结的协调器暂存（P4 裁决的
/// waiting/conflict 运动计划与 P2 motion_cache）。逐车原语只读这些输入、
/// 写独占结果槽位；grant 生命周期不出协调器（视图不含可写引用）。
#[derive(Clone, Copy)]
struct MotionTaskView<'a> {
    read: crate::kernel::phase::StepReadView<'a>,
    waiting_plans: &'a [crate::kernel::waiting::WaitingVehiclePlan],
    waiting_plan_by_vehicle: &'a [Option<std::num::NonZeroU32>],
    conflict_motion_by_vehicle: &'a [Option<crate::kernel::conflict_tick::ConflictMotionPlan>],
    conflict_next_eligibility: &'a [Option<crate::ConflictEligibilityState>],
    conflict_staged: &'a crate::kernel::conflict::ConflictWorkspace,
    motion_cache: &'a [MotionCacheEntry],
    motion_previews: &'a [MotionPreview],
    motion_bases: &'a [MotionBasis],
}

impl MotionTaskView<'_> {
    /// waiting_stop_for 的冻结暂存视图版：读取本拍 Waiting 裁决暂存与编译路线；
    /// 检查与错误变体与 StepWorkspace::waiting_stop_for 逐行一致。
    fn waiting_stop_for(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        compiled: Option<&CompiledRoute>,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, StepError> {
        let Some(plan) = self
            .waiting_plan_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .and_then(|index| self.waiting_plans.get(index.get() as usize - 1).copied())
            .filter(|plan| plan.vehicle == state.handle())
        else {
            return Ok(None);
        };
        let Some(stop_hop) = plan.stop_hop else {
            return Ok(None);
        };
        let compiled = compiled.ok_or(StepError::WaitingInvariantViolation)?;
        let position = state.position();
        let stop_index = usize::try_from(stop_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(StepError::WaitingInvariantViolation)?;
        let distance = crate::kernel::tables::distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            position.route_edge_index as usize,
            position.progress_mm,
            stop_index,
        )
        .ok_or(StepError::WaitingInvariantViolation)?;
        Ok(Some(crate::kernel::waiting::WaitingStopConstraint {
            distance,
            hop: stop_hop,
        }))
    }

    /// 不带物理行缓存的 [`Self::conflict_stop_at`]。
    #[cfg(test)]
    fn conflict_stop_for(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        compiled: &CompiledRoute,
        profile: Option<VehicleProfileView>,
    ) -> Result<Option<ResourceBarrier>, StepError> {
        self.conflict_stop_at(state, delta_s, compiled, profile, None)
    }

    /// conflict_stop_for 的冻结暂存视图版：P4 裁决 motion plan + 拍初
    /// reservation（committed 合并层）+ 静态编译路线；错误变体逐行一致。
    /// 扫描本体在 [`crate::kernel::phase::StepReadView::resource_stop_at`]
    /// 共用只读原语（#1272 R6-1），这里只叠加 P4 的 grant/no-grant。
    fn conflict_stop_at(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        compiled: &CompiledRoute,
        profile: Option<VehicleProfileView>,
        cursor_row: Option<&MotionCursorRow>,
    ) -> Result<Option<ResourceBarrier>, StepError> {
        let grant_hop = self
            .conflict_motion_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .filter(|plan| plan.outcome == crate::ConflictDecisionOutcome::Granted)
            .map(|plan| plan.gate_hop);
        // R4-4 复审修：P4 本拍已明确拒绝的门（NoGrant——LeadGap/Occupied/
        // WaitingCycle 等）合入 P5 停止目标（合同：P4 确定的动态停止在 P5
        // 合并并重新归约）；Deferred/NotEvaluated 不是拒绝事实。
        let conflict_denied_hop = self
            .conflict_motion_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .filter(|plan| matches!(plan.outcome, crate::ConflictDecisionOutcome::NoGrant(_)))
            .map(|plan| plan.gate_hop);
        let waiting_denied_hop = self
            .waiting_plan_by_vehicle
            .get(state.handle().index() as usize)
            .copied()
            .flatten()
            .and_then(|index| self.waiting_plans.get(index.get() as usize - 1))
            .filter(|plan| {
                matches!(
                    plan.decision,
                    crate::kernel::waiting::WaitingDecisionOutcome::NoGrant(_)
                )
            })
            .map(|plan| plan.entry_hop);
        self.read.resource_stop_at(
            state,
            delta_s,
            compiled,
            profile,
            cursor_row,
            ResourceStopOverlay {
                grant_hop,
                conflict_denied_hop,
                waiting_denied_hop,
                exclude_stop_hop: None,
            },
            crate::kernel::conflict::ConflictRead::new(
                &self.read.committed.conflict,
                &self.read.derived.conflict,
                self.conflict_staged,
            ),
        )
    }

    /// P5 逐车运动原语：Parking binding 校验 → reservation/arrived_before 判定
    /// → waiting/conflict stop → MotionPreview 复用证明或重算 → next state 与
    /// 停车到达检查。逐车检查次序与错误变体保持串行原义（checkpoint-map
    /// §4 #5-14）；读取拍初 C(T)、P2 motion_cache 与已冻结的 P4 裁决暂存，
    /// 不写入任何共享状态。融合与分发路径调用同一原语；到达观察仅为候选，
    /// 真实预留由协调器在该车原逻辑位置执行。
    #[cfg(test)]
    fn vehicle_motion_outcome(
        self,
        state: &VehicleState,
        active_index: usize,
        delta_s: f32,
    ) -> Result<VehicleMotionOutcome, StepError> {
        #[cfg(test)]
        if motion_injection::nonfinite_injected(self.read.binding.world_id, active_index) {
            return Err(StepError::NonFiniteMotion);
        }
        let handle = state.handle;
        let parking_binding = self.read.committed.parking.binding(handle);
        if !self
            .read
            .parking_state_valid_with_binding(handle, state, parking_binding)
        {
            return Err(StepError::ParkingInvariantViolation);
        }
        let reservation = match parking_binding {
            Some(ParkingBinding::Reserved(reservation)) => Some(reservation),
            Some(ParkingBinding::Occupied(_)) => {
                return Err(StepError::ParkingInvariantViolation);
            }
            None => None,
        };
        let arrived_before = reservation
            .is_some_and(|reservation| self.read.parking_arrived_for(*state, reservation));
        let compiled = self.read.compiled_route(state.route);
        let waiting_stop = self.waiting_stop_for(state, compiled)?;
        let compiled = compiled.ok_or(StepError::ConflictInvariantViolation)?;
        let profile = self
            .read
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile);
        let conflict_stop = self.conflict_stop_for(state, delta_s, compiled, profile)?;
        let cached = self
            .motion_cache
            .get(active_index)
            .filter(|entry| entry.vehicle == handle);
        let reused = cached
            .and_then(|entry| entry.preview(self.motion_previews))
            .and_then(|preview| preview.reuse(waiting_stop, conflict_stop))
            .map(|motion| motion.apply(*state));
        #[cfg(test)]
        let cache_served = reused.is_some();
        let next = reused
            .or_else(|| {
                self.read.advance_active_vehicle_with_basis(
                    *state,
                    delta_s,
                    waiting_stop,
                    conflict_stop,
                    parking_binding,
                    cached.and_then(|entry| entry.horizon),
                    cached
                        .and_then(|entry| entry.basis_index)
                        .and_then(|index| self.motion_bases.get(index.get() as usize - 1))
                        .copied(),
                )
            })
            .ok_or(StepError::NonFiniteMotion)?;
        // 复用/重算分类口径不变：成功求值后、到达检查前记账（与提取前同位）。
        #[cfg(test)]
        note_motion_cache_use(cache_served);
        let arrival = if let Some(reservation) = reservation {
            if next.status != VehicleStatus::Active {
                return Err(StepError::ParkingInvariantViolation);
            }
            (!arrived_before && self.read.parking_arrived_for(next, reservation)).then(|| {
                ParkingArrivalObservation {
                    vehicle: handle,
                    target: reservation.target(),
                }
            })
        } else {
            None
        };
        Ok(VehicleMotionOutcome { next, arrival })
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
                self.waiting_stop_for(&state)?,
                self.motion_conflict_stop_for(&state, delta_s)?,
                self.committed.parking.binding(state.handle),
                None,
                None,
                None,
                false,
                None,
                None,
                Some(&mut budget),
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
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile);
        MotionTaskView {
            read: self.read_view(),
            waiting_plans: &self.workspace.waiting_plans,
            waiting_plan_by_vehicle: &self.workspace.waiting_plan_by_vehicle,
            conflict_motion_by_vehicle: &self.workspace.conflict_motion_by_vehicle,
            conflict_staged: &self.workspace.conflict,
            conflict_next_eligibility: &self.workspace.conflict_next_eligibility,
            motion_cache: &self.workspace.motion_cache,
            motion_previews: &self.workspace.motion_previews,
            motion_bases: &self.workspace.motion_bases,
        }
        .conflict_stop_at(state, delta_s, compiled, profile, None)
    }
}

impl crate::kernel::phase::StepWorkspace<'_> {
    #[cfg(test)]
    pub(crate) fn stage_vehicle_transitions(
        &mut self,
        delta_s: f32,
        tick_index: u64,
        time_ms: u64,
        updates: &mut super::motion_updates::MotionUpdates,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<Vec<ParkingArrivalObservation>, StepError> {
        self.stage_vehicle_transitions_with_handoffs(
            delta_s,
            tick_index,
            time_ms,
            updates,
            &[],
            &mut Vec::new(),
            &mut Vec::new(),
            &mut false,
            execution,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_vehicle_transitions_with_handoffs(
        &mut self,
        delta_s: f32,
        tick_index: u64,
        time_ms: u64,
        updates: &mut super::motion_updates::MotionUpdates,
        requests: &[crate::RouteHandoffRequest],
        handoffs: &mut Vec<super::handoff::execution::ActiveRouteHandoff>,
        plans: &mut Vec<std::sync::Arc<super::handoff::execution::PreparedRouteHandoff>>,
        changed_handoffs: &mut bool,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<Vec<ParkingArrivalObservation>, StepError> {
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
        let mut parking_arrivals = Vec::new();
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
        };
        columnar_motion::prepare(
            self.workspace,
            read,
            execution,
            delta_s,
            &mut parking_arrivals,
            updates,
        )?;
        *changed_handoffs =
            self.stage_handoffs(&grants, updates, handoffs, plans, &mut parking_arrivals)?;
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
        self.finalize_conflict_step_with(updates, execution)?;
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
        self.finalize_waiting_outputs(updates, tick_index, execution)?;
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
        updates.validate_with(&self.committed.vehicles, execution)?;
        self.committed.prepare_vehicle_storage(updates)?;
        Ok(parking_arrivals)
    }
}

fn si_meters(mm: u32) -> f32 {
    mm as f32 / 1_000.0
}

fn si_speed(mm_s: u32) -> f32 {
    mm_s as f32 / 1_000.0
}

fn closer_stop(
    primary: crate::kernel::waiting::WaitingStopConstraint,
    extra: Option<crate::kernel::waiting::WaitingStopConstraint>,
) -> crate::kernel::waiting::WaitingStopConstraint {
    let Some(extra) = extra else {
        return primary;
    };
    let primary_mm = match primary.distance {
        BoundedDistance::Finite(mm) => mm,
        BoundedDistance::BeyondFinite => u32::MAX,
    };
    let extra_mm = match extra.distance {
        BoundedDistance::Finite(mm) => mm,
        BoundedDistance::BeyondFinite => u32::MAX,
    };
    if extra_mm < primary_mm {
        extra
    } else {
        primary
    }
}

fn nearer_induced(
    left: Option<crate::kernel::waiting::WaitingStopConstraint>,
    right: Option<crate::kernel::waiting::WaitingStopConstraint>,
) -> Option<crate::kernel::waiting::WaitingStopConstraint> {
    match (left, right) {
        (Some(left), right) => Some(closer_stop(left, right)),
        (None, right) => right,
    }
}

fn more_urgent(current: ApproachEstimate, incoming: ApproachEstimate) -> ApproachEstimate {
    match (current, incoming) {
        (ApproachEstimate::Unprovable, _) | (_, ApproachEstimate::Unprovable) => {
            ApproachEstimate::Unprovable
        }
        (ApproachEstimate::OutsideHorizon, other) | (other, ApproachEstimate::OutsideHorizon) => {
            other
        }
        (ApproachEstimate::Finite(current_ms), ApproachEstimate::Finite(incoming_ms)) => {
            ApproachEstimate::Finite(current_ms.min(incoming_ms))
        }
    }
}

/// 从游标起点到某个路线目标起点的距离，见 [`MotionCursorRow`]。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CursorDistance {
    /// 路线在游标之后没有这个目标。
    Absent,
    /// 有限距离；进度不超过行的 `progress_limit` 时，实际距离为它减去进度。
    Finite(u32),
    /// 给不出有限距离，调用方回到编译路线逐项计算。
    Unknown,
}

/// 物理行上一次运动所在（路线, 游标）的派生量，在 P2 按物理行连续存放。
///
/// 内容只取决于编译路线与车道表：路线句柄含世代，世界世代变化时整表作废，所以
/// 键相同时与从编译路线现算的结果相同。逐车准备从这一行读取游标行、最近 Gate
/// 停止点与限速下降的起点距离、本边入口 Gate 与 Waiting 覆盖位，常见的
/// 「本拍够不着」判定不再访问编译路线的各个数组。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MotionCursorRow {
    route: crate::RouteHandle,
    cursor: u32,
    hop: crate::kernel::tables::RouteHop,
    /// 到 `gate_hops[hop.gate_first]` 停止点（下一出现记录）起点。
    gate_stop: CursorDistance,
    /// 到 `speed_limit_drop[hop.speed_drop_first]` 下降点（下一出现记录）起点。
    speed_drop: CursorDistance,
    /// 进度不超过它时，上面两个距离恰为起点距离减去进度：起点偏移加进度不溢出，
    /// 且不越过本段总长。
    progress_limit: u32,
    /// 游标前一 hop 没有门行或有 Gate（与 `FinalizeHints::with_motion` 的入口判定相同）。
    entry_gate: bool,
    /// `waiting_maneuver_at_hop(cursor)`。
    waiting_maneuver: Option<bool>,
}

impl MotionCursorRow {
    /// 从编译路线现算一行；游标处没有运动输入行时为 `None`。
    pub(crate) fn derive(
        route: crate::RouteHandle,
        compiled: &CompiledRoute,
        cursor: u32,
        lengths: &[u32],
        speeds: &[u32],
    ) -> Option<Self> {
        let index = usize::try_from(cursor).ok()?;
        let hop = crate::kernel::tables::route_hop(compiled, index, lengths, speeds)?;
        let start = |to: usize| match distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            index,
            0,
            to,
        ) {
            Some(BoundedDistance::Finite(mm)) => CursorDistance::Finite(mm),
            _ => CursorDistance::Unknown,
        };
        let gate_stop = match compiled.gate_hops.get(hop.gate_first as usize) {
            None => CursorDistance::Absent,
            Some(&gate) => (gate as usize)
                .checked_add(1)
                .map_or(CursorDistance::Unknown, start),
        };
        let speed_drop = match compiled.speed_limit_drop.get(hop.speed_drop_first as usize) {
            None => CursorDistance::Absent,
            Some(drop) => (drop.from_route_edge_index as usize)
                .checked_add(1)
                .map_or(CursorDistance::Unknown, start),
        };
        let progress_limit = compiled
            .occurrence_offsets
            .get(index)
            .zip(compiled.occurrence_segments.get(index))
            .and_then(|(&offset, &segment)| {
                let total = *compiled
                    .segment_totals
                    .get(usize::try_from(segment).ok()?)?;
                Some((u32::MAX - offset).min(total.checked_sub(offset)?))
            })
            .unwrap_or(0);
        Some(Self {
            route,
            cursor,
            hop,
            gate_stop,
            speed_drop,
            progress_limit,
            entry_gate: index.checked_sub(1).is_some_and(|previous| {
                compiled.hop_gate.get(previous).is_none_or(Option::is_some)
            }),
            waiting_maneuver: compiled.waiting_maneuver_at_hop(cursor),
        })
    }

    pub(crate) fn matches(&self, route: crate::RouteHandle, cursor: u32) -> bool {
        self.route == route && self.cursor == cursor
    }

    pub(crate) fn cursor(&self) -> u32 {
        self.cursor
    }

    pub(crate) fn hop(&self) -> crate::kernel::tables::RouteHop {
        self.hop
    }

    pub(crate) fn entry_gate(&self) -> bool {
        self.entry_gate
    }

    pub(crate) fn waiting_maneuver(&self) -> Option<bool> {
        self.waiting_maneuver
    }

    /// 为真时 `restrictive_gate_stop_from` 必然返回 `None`：游标之后没有 Gate，或最近
    /// Gate 停止点本拍够不着（逐门查询在第一扇门就返回）。
    fn gate_stop_unreachable(&self, progress_mm: u32, reach: Option<MotionReach>) -> bool {
        match self.gate_stop {
            CursorDistance::Absent => true,
            CursorDistance::Finite(start) => {
                progress_mm <= self.progress_limit
                    && reach.is_some_and(|reach| reach.excludes(start.saturating_sub(progress_mm)))
            }
            CursorDistance::Unknown => false,
        }
    }

    /// 到最近限速下降起点的有限距离；`Some(None)` 为游标之后没有下降，`None` 表示
    /// 要从编译路线逐项计算。
    pub(crate) fn speed_drop_distance(&self, progress_mm: u32) -> Option<Option<u32>> {
        match self.speed_drop {
            CursorDistance::Absent => Some(None),
            CursorDistance::Finite(start) if progress_mm <= self.progress_limit => {
                Some(Some(start.saturating_sub(progress_mm)))
            }
            CursorDistance::Finite(_) | CursorDistance::Unknown => None,
        }
    }
}

/// 本拍运动位移的保守上界，单位毫米。只用来决定能否跳过停止查询。
#[derive(Clone, Copy, Debug)]
pub(crate) struct MotionReach {
    millimeters: f64,
}

impl MotionReach {
    /// 拍初速度、最大加速度和步长能证明的位移上界。
    ///
    /// 超出已证明范围时返回 `None`，调用方改做完整查询。50 mm 覆盖舍入和亚毫米余量。
    pub(crate) fn from_tick(speed_mm_s: u32, max_accel_m_s2: f32, delta_s: f32) -> Option<Self> {
        let dt = f64::from(delta_s);
        let accel = f64::from(max_accel_m_s2);
        if !(dt.is_finite() && (0.004..=1.0).contains(&dt)) {
            return None;
        }
        if !(accel.is_finite() && (0.5..=50.0).contains(&accel)) {
            return None;
        }
        if speed_mm_s > 100_000 {
            return None;
        }
        // 500 = 0.5 × 1_000，把 m/s² 的半加速度项换成毫米。
        let millimeters = f64::from(speed_mm_s) * dt + 500.0 * accel * dt * dt + 50.0;
        millimeters.is_finite().then_some(Self { millimeters })
    }

    /// #1272 停止目标制动前视窗（毫米向上取整）：`dt·(v+u) + u²/b_c`，u 取
    /// 本拍可达且不超过期望的速度上界。用作停止查询的裁剪界；不可证明时
    /// `None`，调用方做完整查询。
    pub(crate) fn from_braking_window(
        speed_mm_s: u32,
        desired_mm_s: u32,
        max_accel_m_s2: f32,
        comfort_m_s2: f32,
        delta_s: f32,
    ) -> Option<Self> {
        // 与 from_tick 相同的已证明范围：合法步长 4–1000 ms、加速度 0.5–50、
        // 速度 ≤100 m/s；窗外推导只在合法域内成立，短于 4 ms 不证明。
        if !(delta_s.is_finite() && (0.004..=1.0).contains(&delta_s)) {
            return None;
        }
        if !(max_accel_m_s2.is_finite() && (0.5..=50.0).contains(&max_accel_m_s2)) {
            return None;
        }
        if !(comfort_m_s2.is_finite() && (0.5..=50.0).contains(&comfort_m_s2)) {
            return None;
        }
        if speed_mm_s > 100_000 || desired_mm_s > 100_000 {
            return None;
        }
        let window = speed_drop_window_upper(
            si_speed(speed_mm_s),
            si_speed(desired_mm_s),
            max_accel_m_s2,
            comfort_m_s2,
            delta_s,
        )?;
        let millimeters = (f64::from(window.max(0.0)) * 1_000.0).ceil();
        millimeters.is_finite().then_some(Self { millimeters })
    }

    /// 距离严格大于上界时，该停止位置本拍不可能收紧位移。
    pub(crate) fn excludes(self, distance_mm: u32) -> bool {
        f64::from(distance_mm) > self.millimeters
    }

    /// `None` 表示没有这类屏障。`BeyondFinite` 用 `u32::MAX - progress` 做保守下界。
    fn class_is_unreachable(
        self,
        distance_from_start: Option<BoundedDistance>,
        progress_mm: u32,
    ) -> bool {
        match distance_from_start {
            None => true,
            Some(BoundedDistance::Finite(distance_mm)) => {
                self.excludes(distance_mm.saturating_sub(progress_mm))
            }
            Some(BoundedDistance::BeyondFinite) => {
                self.excludes(u32::MAX.saturating_sub(progress_mm))
            }
        }
    }
}

/// 进度和余量都为 0、上界无效或索引缺行时，两类都不跳过。
fn unreachable_barrier_classes(
    compiled: &CompiledRoute,
    position: crate::kernel::vehicle_store::MotionPosition,
    reach: Option<MotionReach>,
) -> (bool, bool) {
    if position.progress_mm == 0 && position.carry_um == 0 || reach.is_none() {
        return (false, false);
    }
    let cursor = position.route_edge_index as usize;
    let barriers = compiled
        .hops
        .get(cursor)
        .map(|hop| hop.barriers)
        .unwrap_or_else(|| compiled.nearest_motion_barriers.get(cursor).copied());
    unreachable_barrier_classes_with(barriers, position, reach)
}

/// 同 [`unreachable_barrier_classes`]，游标处最近屏障已经取得。
fn unreachable_barrier_classes_with(
    barriers: Option<crate::kernel::tables::NearestMotionBarriers>,
    position: crate::kernel::vehicle_store::MotionPosition,
    reach: Option<MotionReach>,
) -> (bool, bool) {
    if position.progress_mm == 0 && position.carry_um == 0 {
        return (false, false);
    }
    let Some(reach) = reach else {
        return (false, false);
    };
    let Some(row) = barriers else {
        return (false, false);
    };
    (
        reach.class_is_unreachable(row.conflict_from_occurrence_start, position.progress_mm),
        reach.class_is_unreachable(row.waiting_from_occurrence_start, position.progress_mm),
    )
}

fn finite_meters(distance: BoundedDistance) -> Option<f32> {
    match distance {
        BoundedDistance::Finite(mm) => Some(si_meters(mm)),
        BoundedDistance::BeyondFinite => None,
    }
}

/// 整数几何 §5.1 停车可行性保持的目标距离（mm）。没有目标或不可有限表示时为
/// [`laneflow_motion_kernel::NO_HOLD_TARGET`]；`u32::MAX` mm 的有限距离远在任何
/// 停车距离之外，按无目标处理不改变判定。
fn hold_target_mm(distance: Option<BoundedDistance>) -> u32 {
    match distance {
        Some(BoundedDistance::Finite(mm)) => mm,
        Some(BoundedDistance::BeyondFinite) | None => laneflow_motion_kernel::NO_HOLD_TARGET,
    }
}

/// 标量路径的整数几何 §5.1 停车可行性保持（与运动内核完成原语同一定义）。
fn scalar_hold(
    inputs: &MotionInputs,
    stop: Option<BoundedDistance>,
    follower_room: u64,
    delta_s: f32,
    regular_speed_mm_s: u32,
    regular_travel_um: u64,
) -> Option<laneflow_motion_kernel::HoldCommit> {
    laneflow_motion_kernel::hold_stop_feasibility(
        &laneflow_motion_kernel::HoldState {
            speed_mm_s: inputs.speed_mm_s,
            carry_um: inputs.carry_um,
            feasible_follower_room_um: follower_room,
            comfort_decel: inputs.comfort_decel,
            emergency_decel: inputs.emergency_decel,
            delta_ms: laneflow_motion_kernel::delta_ms(delta_s),
        },
        [hold_target_mm(stop), hold_target_mm(Some(inputs.route_end))],
        regular_speed_mm_s,
        regular_travel_um,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StopAttribution {
    SignalStop,
    ParkingStop,
    RouteEnd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SelectedStop {
    distance: BoundedDistance,
    attribution: StopAttribution,
}

/// 数值更近者优先；完全同值时调用顺序编码
/// `SignalStop -> ParkingStop -> RouteEnd` 的归因正本。
fn select_movement_stop(
    signal: Option<BoundedDistance>,
    parking: Option<BoundedDistance>,
    route_end: BoundedDistance,
) -> SelectedStop {
    let mut selected = SelectedStop {
        distance: route_end,
        attribution: StopAttribution::RouteEnd,
    };
    if let Some(distance) = parking {
        let candidate = SelectedStop {
            distance,
            attribution: StopAttribution::ParkingStop,
        };
        if stop_is_nearer_or_equal(candidate.distance, selected.distance) {
            selected = candidate;
        }
    }
    if let Some(distance) = signal {
        let candidate = SelectedStop {
            distance,
            attribution: StopAttribution::SignalStop,
        };
        if stop_is_nearer_or_equal(candidate.distance, selected.distance) {
            selected = candidate;
        }
    }
    selected
}

fn stop_is_nearer_or_equal(candidate: BoundedDistance, current: BoundedDistance) -> bool {
    match (candidate, current) {
        (BoundedDistance::Finite(candidate), BoundedDistance::Finite(current)) => {
            candidate <= current
        }
        (BoundedDistance::Finite(_), BoundedDistance::BeyondFinite)
        | (BoundedDistance::BeyondFinite, BoundedDistance::BeyondFinite) => true,
        (BoundedDistance::BeyondFinite, BoundedDistance::Finite(_)) => false,
    }
}

/// 求解器本拍从前车快照空隙承认的硬房间。`hard_room_mm` 与新生成共用这条整数规则。
pub(crate) fn snapshot_leader_room_mm(gap_mm: i64, min_gap_mm: u32) -> u32 {
    let leftover = gap_mm.saturating_sub(i64::from(min_gap_mm));
    if leftover <= 0 {
        0
    } else {
        u32::try_from(leftover).unwrap_or(u32::MAX)
    }
}

/// 本拍硬约束。`BeyondFinite` 路终/停车距离不参与包络；Finite 侧保持 `u32`，不上 `u64`。
/// Waiting 入口对本车的「真实不可用」（合同 §3.1.1，R4-3 复审修）：容量
/// 满载，或物理存储不足——生产 PhysicalStorage 口径（已占存储、本车间隙
/// 与本车长之和超过入口存储长度）。已占存储读 `DerivedIndexes` 的派生聚合
/// （R6-2 复审修：与队列链同维护的 O(1) 读——队首不计前方间隙、空区首车
/// 前方间隙为零的口径由聚合维护点保证，运动层不再逐成员重扫解释内部
/// 存储）。区号缺行、关系缺失或聚合异常哨兵按不可用（保守制动）。
/// 本车已有 membership 的入口由调用方 authorized 排除。
fn waiting_zone_unavailable(
    read: crate::kernel::phase::StepReadView<'_>,
    occurrence: &crate::kernel::tables::WaitingOccurrence,
    profile: Option<VehicleProfileView>,
) -> bool {
    let Some(zone_state) = read.committed.waiting_zones.get(occurrence.zone.index()) else {
        return true;
    };
    let relations = read.binding.revision.traffic().relations();
    let Some(zone) = relations.waiting_zone(occurrence.zone) else {
        return true;
    };
    if zone_state.occupancy >= zone.max_occupancy() {
        return true;
    }
    let Some(profile) = profile else {
        return true;
    };
    let Some(&occupied) = read
        .derived
        .waiting_occupied_storage_mm
        .get(occurrence.zone.index())
    else {
        return true;
    };
    if occupied == u64::MAX {
        return true;
    }
    let subject_gap = if occupied == 0 {
        0
    } else {
        u64::from(profile.min_gap_mm())
    };
    let required = occupied
        .saturating_add(subject_gap)
        .saturating_add(u64::from(profile.length_mm()));
    required > u64::from(occurrence.storage_length_mm)
}

fn hard_room_mm(
    leader_gap: Option<i64>,
    min_gap_mm: u32,
    signal_stop: Option<BoundedDistance>,
    route_end: BoundedDistance,
    edge_length_mm: u32,
    progress_mm: u32,
    hop_permitted: bool,
) -> u32 {
    let mut room = u32::MAX;
    if let Some(gap) = leader_gap {
        room = room.min(snapshot_leader_room_mm(gap, min_gap_mm));
    }
    if let Some(BoundedDistance::Finite(stop)) = signal_stop {
        room = room.min(stop);
    }
    if let BoundedDistance::Finite(remaining) = route_end {
        room = room.min(remaining);
    }
    if !hop_permitted {
        room = room.min(edge_length_mm.saturating_sub(progress_mm));
    }
    room
}

/// vehicle-following §10.2 整数停车界（µm）：拍初后杠间隙扣除保留的最小间隙、
/// 1 mm 归零容差与本车微米余数，下限 0。
pub(crate) fn follower_safe_room_um(gap_mm: i64, min_gap_mm: u32, carry_um: u16) -> u64 {
    let g0 = u64::try_from(gap_mm.max(0)).unwrap_or(0);
    let raw_um = g0
        .saturating_sub(g0.min(u64::from(min_gap_mm)))
        .saturating_mul(1_000);
    raw_um.saturating_sub(u64::from(MINIMUM_GAP_TOLERANCE_MM) * 1_000 + u64::from(carry_um))
}

/// vehicle-following §10.2 跟车可行：按已提交速度与档位的精确值比较停车界。
pub(crate) fn follower_feasible(speed_mm_s: u32, emergency: f32, room_um: u64) -> bool {
    emergency.is_finite()
        && emergency > 0.0
        && laneflow_motion_kernel::stop_distance_um(speed_mm_s, emergency) <= room_um
}

/// 整数停车界转为运动内核读取的米值，按 `SAFE_SPEED_SHRINK` 向安全方向收缩。
fn safe_room_meters(room_um: u64) -> f32 {
    (room_um as f64 / 1_000_000.0 * f64::from(laneflow_motion_kernel::SAFE_SPEED_SHRINK)) as f32
}

/// 行程 SI 米到微米：默认 ties-even，跟车安全量化路径向零取整（整数几何 §5）。
fn quantize_um(toward_zero: bool, meters: f32) -> Option<u64> {
    if toward_zero {
        floor_um(f64::from(meters))
    } else {
        round_um(f64::from(meters))
    }
}

/// 速度 SI 到 mm/s：默认 ties-even，跟车安全量化路径向零取整（整数几何 §5）。
fn quantize_mm(toward_zero: bool, speed_m_s: f32) -> Option<u32> {
    if toward_zero {
        floor_mm(f64::from(speed_m_s))
    } else {
        round_mm(f64::from(speed_m_s))
    }
}

fn leader_gap_m(gap: Option<i64>) -> Option<f32> {
    gap.map(|gap| if gap <= 0 { 0.0 } else { gap as f32 / 1_000.0 })
}

/// #1500：按 [`si_comfort_travel`] 与运动内核同式的步骤，重算停止归约中的
/// 各项数值并记录；只读，不参与求值。
#[cfg(feature = "motion-trace")]
#[allow(clippy::too_many_arguments)]
fn trace_motion(
    vehicle: crate::VehicleHandle,
    path: crate::kernel::motion_trace::MotionPath,
    start: crate::kernel::motion_trace::TraceStart,
    basis: &MotionInputs,
    stop: Option<BoundedDistance>,
    hard_room_mm: u32,
    delta_s: f32,
) {
    crate::kernel::motion_trace::record(vehicle, |tick| {
        let speed = si_speed(basis.speed_mm_s);
        let proposal_speed = basis
            .proposal
            .or_else(|| basis.raw_proposal(delta_s))
            .map_or(f32::NAN, |(_, speed)| speed);
        let floor = (speed - basis.emergency_decel * delta_s).max(0.0);
        let safe_cap = basis.leader_gap.map(|_| {
            laneflow_motion_kernel::safe_speed(
                speed,
                basis.emergency_decel,
                delta_s,
                basis.safe_room_m(),
            )
        });
        let mut candidate = proposal_speed;
        if candidate.is_finite()
            && let Some(cap) = safe_cap
        {
            candidate = candidate.min(cap);
        }
        candidate = candidate.max(floor);
        let stop_m = stop
            .and_then(finite_meters)
            .unwrap_or(f32::INFINITY)
            .min(finite_meters(basis.route_end).unwrap_or(f32::INFINITY));
        let stop_recomputed = stop_m > 0.0 && stop_m.is_finite() && candidate > 0.0;
        let (comfort, emergency, reduced) = if stop_recomputed {
            let comfort = max_next_speed_for_decel(
                speed,
                candidate,
                delta_s,
                stop_m,
                0.0,
                basis.comfort_decel,
            );
            let emergency = max_next_speed_for_decel(
                speed,
                candidate,
                delta_s,
                stop_m,
                0.0,
                basis.emergency_decel,
            );
            let cap = motion_stop_target_cap(
                speed,
                candidate,
                delta_s,
                stop_m,
                basis.comfort_decel,
                basis.emergency_decel,
            );
            (comfort, emergency, candidate.min(cap))
        } else {
            (None, None, candidate)
        };
        crate::kernel::motion_trace::TraceEvent::Motion {
            tick,
            vehicle,
            path,
            motion: Some(crate::kernel::motion_trace::TraceMotion {
                start,
                desired_mm_s: basis.desired_mm_s,
                current_limit_mm_s: basis.current_limit_mm_s,
                comfort_decel: basis.comfort_decel,
                emergency_decel: basis.emergency_decel,
                leader_gap_mm: basis.leader_gap,
                leader_speed_mm_s: basis.leader_speed_mm_s,
                stop_m,
                hard_room_mm,
                proposal_speed,
                floor,
                safe_cap,
                candidate,
                stop_recomputed,
                comfort,
                emergency,
                reduced,
            }),
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn si_comfort_travel(
    basis: &MotionInputs,
    signal_stop: Option<BoundedDistance>,
    compiled: &CompiledRoute,
    _lengths: &[u32],
    _speed_limits: &[u32],
    cursor: usize,
    progress_mm: u32,
    delta_s: f32,
) -> Option<(f32, f32)> {
    let speed = si_speed(basis.speed_mm_s);
    let leader_m = leader_gap_m(basis.leader_gap);
    let min_gap_m = si_meters(basis.min_gap_mm);
    let route_end = basis.route_end;
    let envelope = basis.envelope_m;
    let (_, mut next_speed) = basis.proposal?;
    // #1272 候选形成与停止目标速度归约（与运动内核同式）：减速下界先于
    // 空间目标；目标距离 0 归耗尽语义，不在此归零。
    let floor_tier = basis.emergency_decel;
    let floor = (speed - floor_tier * delta_s).max(0.0);
    // 整数几何 §5 第 3 步：`max(min(u_raw, V_safe), F)`（与运动内核同式）。
    if next_speed.is_finite() && basis.leader_gap.is_some() {
        next_speed = next_speed.min(laneflow_motion_kernel::safe_speed(
            speed,
            floor_tier,
            delta_s,
            basis.safe_room_m(),
        ));
    }
    next_speed = next_speed.max(floor);
    let stop_target = signal_stop
        .and_then(finite_meters)
        .unwrap_or(f32::INFINITY)
        .min(finite_meters(route_end).unwrap_or(f32::INFINITY));
    if stop_target > 0.0 && stop_target.is_finite() && next_speed > 0.0 {
        next_speed = next_speed.min(motion_stop_target_cap(
            speed,
            next_speed,
            delta_s,
            stop_target,
            basis.comfort_decel,
            basis.emergency_decel,
        ));
    }
    // vehicle-following §10.2：拍内停稳档位还须停进跟车停车界（与运动内核同式）。
    let stop_room = if basis.leader_gap.is_some() {
        stop_target.min(basis.safe_room_m())
    } else {
        stop_target
    };
    let mut travel = motion_stop_aware_travel(
        speed,
        next_speed,
        delta_s,
        stop_room,
        basis.comfort_decel,
        basis.emergency_decel,
    );
    travel = clamp_si_travel(
        travel,
        leader_m,
        min_gap_m,
        signal_stop,
        route_end,
        envelope,
    );
    if !travel.is_finite() || !next_speed.is_finite() {
        return None;
    }
    next_speed = constrain_upcoming_speed_limits(
        speed,
        next_speed,
        delta_s,
        compiled,
        cursor,
        progress_mm,
        basis.comfort_decel,
        basis.emergency_decel,
        basis.speed_drop_first,
    )?;
    travel = motion_stop_aware_travel(
        speed,
        next_speed,
        delta_s,
        stop_room,
        basis.comfort_decel,
        basis.emergency_decel,
    );
    travel = clamp_si_travel(
        travel,
        leader_m,
        min_gap_m,
        signal_stop,
        route_end,
        envelope,
    );
    travel = clamp_travel_to_speed_down_boundary(
        travel,
        speed,
        next_speed,
        delta_s,
        compiled,
        cursor,
        progress_mm,
        basis.speed_drop_first,
    )?;
    Some((travel.max(0.0), next_speed.max(0.0)))
}

/// L=0 停止目标级联（与运动内核 `cap_next_speed_for_stop_target` 同式）：
/// 舒适 → 紧急 → 具名投影；两域皆空时保持档位下界推进，位移由硬空间收到目标，线上速度交耗尽层按主导源分档。
fn motion_stop_target_cap(
    speed: f32,
    next: f32,
    delta_s: f32,
    distance: f32,
    comfort: f32,
    emergency: f32,
) -> f32 {
    let floor_tier = emergency;
    max_next_speed_for_decel(speed, next, delta_s, distance, 0.0, comfort)
        .or_else(|| max_next_speed_for_decel(speed, next, delta_s, distance, 0.0, emergency))
        .unwrap_or_else(|| (speed - floor_tier * delta_s).max(0.0))
}

/// 与运动内核同式的拍内停稳位移：终速 0 且档位减速度足以本拍停住时用实际
/// 停车位移 `v²/(2b)`（舒适档优先，两档都停不进目标时保留终态梯形交边界
/// 投影），未停稳用梯形积分。
fn motion_stop_aware_travel(
    speed: f32,
    next: f32,
    delta_s: f32,
    stop_target: f32,
    comfort: f32,
    emergency: f32,
) -> f32 {
    let trapezoid = ((speed + next) * 0.5 * delta_s).max(0.0);
    if next > 0.0 || speed <= 0.0 {
        return trapezoid;
    }
    let comfort_stop = (speed * speed) / (2.0 * comfort);
    if speed <= comfort * delta_s && comfort_stop <= stop_target {
        return comfort_stop;
    }
    let emergency_stop = (speed * speed) / (2.0 * emergency);
    if speed <= emergency * delta_s && emergency_stop <= stop_target {
        return emergency_stop;
    }
    trapezoid
}

fn clamp_si_travel(
    mut travel: f32,
    leader_m: Option<f32>,
    min_gap_m: f32,
    signal_stop: Option<BoundedDistance>,
    route_end: BoundedDistance,
    envelope: f32,
) -> f32 {
    if let Some(gap) = leader_m {
        travel = travel.min((gap - min_gap_m).max(0.0));
    }
    if let Some(stop) = signal_stop.and_then(finite_meters) {
        travel = travel.min(stop.max(0.0));
    }
    if let Some(end) = finite_meters(route_end) {
        travel = travel.min(end.max(0.0));
    }
    travel.min(envelope).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn iidm_step(
    speed: f32,
    desired: f32,
    leader_gap: Option<f32>,
    leader_speed: f32,
    min_gap_m: f32,
    time_headway: f32,
    accel_max: f32,
    comfort: f32,
    emergency: f32,
    delta_s: f32,
) -> Option<(f32, f32)> {
    laneflow_motion_kernel::raw_proposal(&laneflow_motion_kernel::ProposalInput {
        speed_m_s: speed,
        desired_m_s: desired,
        leader_m: leader_gap,
        leader_speed_m_s: leader_speed,
        min_gap_m,
        time_headway,
        max_accel: accel_max,
        comfort_decel: comfort,
        emergency_decel: emergency,
        delta_s,
    })
}

/// `first` 为游标所在边的（边长, 限速），已由编译行取得；后续边仍按边表读取。
fn speed_limit_path_envelope_from(
    first: (u32, u32),
    edges: &[LaneEdgeOrdinal],
    lengths: &[u32],
    speed_limits: &[u32],
    position: MotionPosition,
    delta_s: f32,
    selected_handoff: bool,
) -> Option<f32> {
    if delta_s <= 0.0 {
        return None;
    }
    let mut remaining_t = delta_s;
    let mut index = position.route_edge_index as usize;
    let mut progress_mm = position.progress_mm;
    let mut total = 0.0;
    let mut current = Some(first);
    loop {
        let (length, limit) = match current.take() {
            Some(first) => first,
            None => {
                let edge = *edges.get(index)?;
                (
                    *lengths.get(edge.index())?,
                    *speed_limits.get(edge.index())?,
                )
            }
        };
        let length = si_meters(length);
        let limit = si_speed(limit);
        let leftover = (length - si_meters(progress_mm)).max(0.0);
        if limit <= 0.0 {
            break;
        }
        let cap = limit * remaining_t;
        // 已选轨迹单独提供真实终点距离。普通边链读尽后继续遵守末边限速，
        // 曲线和清尾当拍可达的所有下游边还会在横移求证中逐边限速。
        if cap <= leftover || (selected_handoff && index + 1 == edges.len()) {
            total += cap;
            break;
        }
        total += leftover;
        remaining_t -= leftover / limit;
        if remaining_t <= 0.0 || index + 1 >= edges.len() {
            break;
        }
        index += 1;
        progress_mm = 0;
    }
    total.is_finite().then_some(total.max(0.0))
}

#[allow(clippy::too_many_arguments)]
/// 本世界限速下降转换。不扫剩余边；限速值写在 drop 列，与共享静态路网边热列同形。
fn constrain_upcoming_speed_limits(
    current_speed: f32,
    mut next_speed: f32,
    delta_s: f32,
    compiled: &CompiledRoute,
    cursor: usize,
    progress_mm: u32,
    comfort: f32,
    emergency: f32,
    first: usize,
) -> Option<f32> {
    // Twice the candidate's full-stop distance at comfortable deceleration is a
    // conservative window even for a zero-speed target. Keep the original
    // solver inside it: merely testing feasibility at the candidate can change
    // its f32 result by one ULP near a binding limit.
    let constraint_window =
        delta_s * (current_speed + next_speed) + next_speed * next_speed / comfort;
    for drop in &compiled.speed_limit_drop[first..] {
        let from = usize::try_from(drop.from_route_edge_index).ok()?;
        let limit = si_speed(drop.target_mm_s);
        let to_index = from.checked_add(1)?;
        match distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            progress_mm,
            to_index,
        )? {
            BoundedDistance::BeyondFinite => break,
            BoundedDistance::Finite(0) => {
                next_speed = next_speed.min(limit.max(0.0));
            }
            BoundedDistance::Finite(mm) => {
                let distance = si_meters(mm);
                // Drops are in route order, so every later target is farther.
                // next_speed only decreases; this initial window remains an
                // upper bound after a nearer target has constrained it.
                if distance > constraint_window {
                    break;
                }
                if limit >= next_speed {
                    continue;
                }
                next_speed = cap_next_speed_for_limit(
                    current_speed,
                    next_speed,
                    delta_s,
                    distance,
                    limit,
                    comfort,
                    emergency,
                )?;
            }
        }
    }
    Some(next_speed.max(0.0))
}

/// IIDM 加速度不超过 max_accel，后续限速投影只降速；使用相同 f32 顺序，
/// 该窗包含完整制动约束窗与两次积分位移。不能证明时保留分段求值。
fn speed_drop_window_upper(
    speed: f32,
    desired: f32,
    max_accel: f32,
    comfort: f32,
    delta_s: f32,
) -> Option<f32> {
    if ![speed, desired, max_accel, comfort, delta_s]
        .iter()
        .all(|value| value.is_finite())
        || speed < 0.0
        || desired < 0.0
        || max_accel <= 0.0
        || comfort <= 0.0
        || delta_s <= 0.0
    {
        return None;
    }
    let next = (speed + max_accel * delta_s).max(0.0).min(desired);
    // #1272 复审修 7：floor 可把候选抬到 desired 之上（v > desired 的
    // 降速中间态），上界取 max(v, ·) 覆盖归一化后的共同候选。
    let upper = next.max(speed.max(0.0));
    let window = delta_s * (speed + upper) + upper * upper / comfort;
    window.is_finite().then_some(window)
}

/// #1272 完整预览复用证明的制动前视窗（毫米向上取整）；不可证明时返回
/// `u64::MAX`，使任何窗外比较失败、复用一律重算。
fn motion_preview_window_mm(inputs: &MotionInputs, delta_s: f32) -> u64 {
    speed_drop_window_upper(
        si_speed(inputs.speed_mm_s),
        si_speed(inputs.desired_mm_s),
        inputs.max_accel,
        inputs.comfort_decel,
        delta_s,
    )
    .map(|window| (f64::from(window.max(0.0)) * 1_000.0).ceil() as u64)
    .unwrap_or(u64::MAX)
}

fn cap_next_speed_for_limit(
    current_speed: f32,
    next_speed: f32,
    delta_s: f32,
    distance: f32,
    limit: f32,
    comfort: f32,
    emergency: f32,
) -> Option<f32> {
    if let Some(capped) =
        max_next_speed_for_decel(current_speed, next_speed, delta_s, distance, limit, comfort)
    {
        return Some(capped);
    }
    max_next_speed_for_decel(
        current_speed,
        next_speed,
        delta_s,
        distance,
        limit,
        emergency,
    )
    // 两域皆空（#1272）：crossing 无法合规时按 §8.1 投影——travel 投影到首个
    // 违规边界、final speed 不超过目标限速，不再归零。
    .or(Some(limit.max(0.0).min(next_speed).max(0.0)))
}

#[allow(clippy::too_many_arguments)]
fn clamp_travel_to_speed_down_boundary(
    mut travel: f32,
    current_speed: f32,
    next_speed: f32,
    delta_s: f32,
    compiled: &CompiledRoute,
    cursor: usize,
    progress_mm: u32,
    first: usize,
) -> Option<f32> {
    let min_travel = 0.5 * current_speed * delta_s;
    for drop in &compiled.speed_limit_drop[first..] {
        let from = usize::try_from(drop.from_route_edge_index).ok()?;
        let limit = si_speed(drop.target_mm_s);
        let to_index = from.checked_add(1)?;
        let BoundedDistance::Finite(mm) = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            progress_mm,
            to_index,
        )?
        else {
            break;
        };
        if mm == 0 {
            continue;
        }
        let distance = si_meters(mm);
        // A later route occurrence cannot clamp a travel that already ends
        // before this boundary. Preserve the existing boundary calculation.
        if distance >= travel {
            break;
        }
        if limit >= current_speed || limit >= next_speed {
            continue;
        }
        if min_travel <= distance && travel > distance {
            travel = travel.min(distance);
        }
    }
    Some(travel.max(0.0))
}

fn apply_travel_mm(
    state: &mut VehicleState,
    edges: &[LaneEdgeOrdinal],
    lengths: &[u32],
    mut remaining: u32,
    hop_permitted: impl Fn(usize) -> bool,
) -> Option<()> {
    let mut index = usize::try_from(state.route_edge_index).ok()?;
    // 亚毫米余量也表示前进：已在边界时必须过门，余量才能归属下一条边。
    while remaining > 0 || state.carry_um > 0 {
        let edge = *edges.get(index)?;
        let edge_length = *lengths.get(edge.index())?;
        let leftover = edge_length.saturating_sub(state.progress_mm);
        if remaining < leftover {
            state.progress_mm = state.progress_mm.saturating_add(remaining);
            break;
        }
        remaining -= leftover;
        if !hop_permitted(index) || index + 1 >= edges.len() {
            state.progress_mm = edge_length;
            break;
        }
        index += 1;
        state.progress_mm = 0;
    }
    state.route_edge_index = u32::try_from(index).ok()?;
    Some(())
}

#[cfg(test)]
mod motion_reuse_tests {
    use super::*;
    use crate::kernel::waiting::WaitingStopConstraint;

    /// 测试里的资源停止点按「已知阻塞」语义参与速度归约（位置屏障通道
    /// 属于运行期未授权入口，由 conflict_stop_at 的占用事实分类）。
    fn stop_barrier(stop: WaitingStopConstraint) -> ResourceBarrier {
        ResourceBarrier {
            constraint: stop,
            stop: Some(stop),
        }
    }

    #[test]
    fn near_stop_reuses_hard_stops_and_submillimetre_motion_but_not_crossings() {
        let (mut world, follower, leader) =
            crate::kernel::occupancy::tests::zero_progress_merge_fixture();
        let state = VehicleState {
            speed_mm_s: 0,
            carry_um: 0,
            ..world.vehicle(follower).unwrap()
        };
        // 合流前车把 follower 挡在距真实 hop 边界 2 mm 处，远小于跟车窗。
        let stop = WaitingStopConstraint {
            hop: 0,
            distance: BoundedDistance::Finite(2),
        };
        let profile = world
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .unwrap();
        let horizon = leader_query_horizon(0, profile, 0.016).unwrap();
        let view = world.state.read_view();
        let preview = view
            .preview_active_vehicle_with_waiting_stop(state, 0.016, None, None)
            .unwrap();
        assert_eq!(preview.next.apply(state), state);
        assert!(matches!(preview.bounds, MotionBounds::HardStopped));
        assert!(horizon.bumper_gap_mm > 2);
        assert_eq!(
            preview
                .reuse(None, Some(stop_barrier(stop)))
                .map(|motion| motion.apply(state)),
            view.advance_active_vehicle_with_waiting_stop(
                state,
                0.016,
                None,
                Some(stop_barrier(stop))
            )
        );
        assert_eq!(
            preview
                .reuse(Some(stop), None)
                .map(|motion| motion.apply(state)),
            view.advance_active_vehicle_with_waiting_stop(state, 0.016, Some(stop), None)
        );

        world.despawn_vehicle(leader).unwrap();
        world.state.ensure_current_occupancy().unwrap();
        let state = VehicleState {
            carry_um: 1,
            ..state
        };
        let view = world.state.read_view();
        let preview = view
            .preview_active_vehicle_with_waiting_stop(state, 0.001, None, None)
            .unwrap();
        let next = preview.next.apply(state);
        assert_eq!(next.route_edge_index, state.route_edge_index);
        assert_eq!(next.progress_mm, state.progress_mm);
        assert!(next.carry_um > 0);
        assert_ne!(next, state);
        // 整数位置相同仍有亚毫米运动；实际位移证明保留余量和非零速度。
        assert!(matches!(
            preview.bounds,
            MotionBounds::Travel { proposed_mm: 0, .. }
        ));
        assert_eq!(
            preview
                .reuse(None, Some(stop_barrier(stop)))
                .map(|motion| motion.apply(state)),
            Some(next)
        );
        assert_eq!(
            Some(next),
            view.advance_active_vehicle_with_waiting_stop(
                state,
                0.001,
                None,
                Some(stop_barrier(stop))
            )
        );

        let crossing = view
            .preview_active_vehicle_with_waiting_stop(state, 0.1, None, None)
            .unwrap();
        let stopped = view
            .advance_active_vehicle_with_waiting_stop(state, 0.1, None, Some(stop_barrier(stop)))
            .unwrap();
        assert_ne!(crossing.next.apply(state), stopped);
        assert!(crossing.reuse(None, Some(stop_barrier(stop))).is_none());
    }

    #[test]
    fn reused_motion_matches_full_calculation_across_integer_and_carry_boundaries() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
        world.state.rebuild_occupancy_index().unwrap();
        let base = world.vehicle(world.state.derived.active_order[0]).unwrap();
        let view = world.state.read_view();
        let compiled = view.compiled_route(base.route).unwrap();
        let lengths = world.traffic().lane_lengths_millimetres();
        let limits = world.traffic().lane_speed_limits_millimetres_per_second();
        let mut reused = 0;
        let mut hard_stopped_reused = 0;
        let mut constrained_fallbacks = 0;
        for cursor in 0..compiled.edges.len() {
            let edge = compiled.edges[cursor];
            let length = lengths[edge.index()];
            let limit = limits[edge.index()];
            for progress in [0, 1, length / 2, length - 1, length] {
                for speed in [0, 1, limit / 2, limit] {
                    for carry in [0, 1, 999] {
                        let state = VehicleState {
                            route_edge_index: cursor as u32,
                            progress_mm: progress,
                            speed_mm_s: speed,
                            carry_um: carry,
                            ..base
                        };
                        let stops: Vec<_> = (cursor..compiled.edges.len() - 1)
                            .map(|hop| WaitingStopConstraint {
                                hop: hop as u32,
                                distance: distance_to_occurrence_start(
                                    &compiled.occurrence_segments,
                                    &compiled.occurrence_offsets,
                                    &compiled.segment_totals,
                                    cursor,
                                    progress,
                                    hop + 1,
                                )
                                .unwrap(),
                            })
                            .collect();
                        let barriers: Vec<_> =
                            stops.iter().map(|stop| stop_barrier(*stop)).collect();
                        for (delta_s, waiting_stop) in
                            [0.001, 0.016, 0.033, 0.1].into_iter().flat_map(|delta_s| {
                                [None, stops.first().copied()].map(|stop| (delta_s, stop))
                            })
                        {
                            let preview = view
                                .preview_active_vehicle_with_waiting_stop(
                                    state,
                                    delta_s,
                                    waiting_stop,
                                    None,
                                )
                                .unwrap();
                            let next = preview.next.apply(state);
                            for conflict_stop in
                                std::iter::once(None).chain(barriers.iter().copied().map(Some))
                            {
                                let expected = view
                                    .advance_active_vehicle_with_waiting_stop(
                                        state,
                                        delta_s,
                                        waiting_stop,
                                        conflict_stop,
                                    )
                                    .unwrap();
                                if let Some(actual) = preview
                                    .reuse(waiting_stop, conflict_stop)
                                    .map(|motion| motion.apply(state))
                                {
                                    assert_eq!(
                                        actual, expected,
                                        "state={state:?}, delta_s={delta_s}, stop={conflict_stop:?}"
                                    );
                                    reused += 1;
                                    hard_stopped_reused += usize::from(matches!(
                                        preview.bounds,
                                        MotionBounds::HardStopped
                                    ));
                                } else if expected != next {
                                    constrained_fallbacks += 1;
                                }
                            }
                            for changed in
                                std::iter::once(None).chain(stops.iter().copied().map(Some))
                            {
                                if changed == waiting_stop {
                                    continue;
                                }
                                for conflict in
                                    std::iter::once(None).chain(barriers.iter().copied().map(Some))
                                {
                                    let actual = preview
                                        .reuse(changed, conflict)
                                        .map(|motion| motion.apply(state));
                                    if waiting_stop.is_some() {
                                        assert!(actual.is_none());
                                    } else if let Some(actual) = actual {
                                        assert_eq!(
                                            Some(actual),
                                            view.advance_active_vehicle_with_waiting_stop(
                                                state, delta_s, changed, conflict
                                            )
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(reused > 100);
        assert!(hard_stopped_reused > 0);
        assert!(
            constrained_fallbacks > 0,
            "near barriers must exercise an actual change in motion"
        );
    }

    #[test]
    fn projected_target_beyond_the_ordinary_cursor_retains_speed_and_travel_at_completion() {
        let (world, _, handle) = crate::kernel::occupancy::tests::zero_progress_merge_fixture();
        let mut state = world.vehicle(handle).unwrap();
        state.progress_mm = 11_980;
        state.carry_um = 234;
        let view = world.state.read_view();
        let mut basis = None;
        let dt = 0.016;
        view.preview_active_vehicle_with_basis_output(
            state,
            dt,
            None,
            None,
            None,
            Some(&mut basis),
        )
        .unwrap();
        let mut basis = basis.unwrap();
        // 普通游标还差 20 mm 到边末，已选路径的前杠离真正停止点还有 2 m。
        basis.inputs.route_end = BoundedDistance::Finite(2_000);
        let traffic = view.binding.revision.traffic();
        let compiled = view.compiled_route(state.route).unwrap();
        let edges = &compiled.edges;
        let lengths = traffic.lane_lengths_millimetres();
        let limits = traffic.lane_speed_limits_millimetres_per_second();
        let endpoint = edges[state.route_edge_index as usize].index();
        let position = MotionPosition::from(&state);
        let first = (lengths[endpoint], limits[endpoint]);
        let projected = |selected| {
            speed_limit_path_envelope_from(first, edges, lengths, limits, position, dt, selected)
                .unwrap()
        };
        assert_eq!(projected(false), basis.inputs.envelope_m);
        basis.inputs.envelope_m = projected(true);
        assert!(basis.inputs.envelope_m > 0.15);
        let mut budget = (0, 0);
        let ordinary = view
            .calculate_active_vehicle_motion(
                state,
                dt,
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                Some(basis),
                None,
                Some(&mut budget),
            )
            .unwrap();
        assert_eq!(ordinary.status, VehicleStatus::Completed);
        assert_eq!(ordinary.speed_mm_s, 0);
        assert!(budget.0 > 0);
        assert!((60_000..=66_000).contains(&budget.1));
        // 前边仅余 20 mm，再续行到 1 m/s 的末边，两种行驶方式都受低速边约束。
        let mut lower_limits = limits.to_vec();
        lower_limits[endpoint] = 1_000;
        let prior = edges[0].index();
        let before_cut = MotionPosition {
            route_edge_index: 0,
            progress_mm: lengths[prior] - 20,
            carry_um: 0,
        };
        for selected in [false, true] {
            let room = speed_limit_path_envelope_from(
                (lengths[prior], limits[prior]),
                edges,
                lengths,
                &lower_limits,
                before_cut,
                dt,
                selected,
            )
            .unwrap();
            assert_eq!(round_mm(f64::from(room)), Some(34));
        }
    }

    #[test]
    fn motion_bounds_preserve_integer_exhaustion_float_clamps_and_hop_barriers() {
        let world = crate::kernel::waiting::tests::multi_gate_world(1);
        let next = world.vehicle(world.state.derived.active_order[0]).unwrap();
        for (meters, proposed_mm, distance) in [
            (0.000_999_6, 1, 1), // round_um 已把亚毫米结果进位；等于新边界会清余量。
            (0.001_1, 0, 1),     // 整数提案不能代替 SI clamp 的证明。
            (si_meters(u32::MAX), u64::from(u32::MAX) + 1, u32::MAX),
        ] {
            let preview = MotionPreview {
                next: next.into(),
                waiting_stop: None,
                conflict_stop: None,
                bounds: MotionBounds::Travel {
                    meters,
                    proposed_mm,
                    committed_mm: 0,
                    exhausted: false,
                    window_mm: 0,
                },
            };
            let stop = WaitingStopConstraint {
                hop: next.route_edge_index + 1,
                distance: BoundedDistance::Finite(distance),
            };
            assert!(preview.reuse(None, Some(stop_barrier(stop))).is_none());
            assert!(preview.reuse(Some(stop), None).is_none());
        }
        let preview = MotionPreview {
            next: next.into(),
            waiting_stop: None,
            conflict_stop: None,
            bounds: MotionBounds::Travel {
                meters: 0.000_1,
                proposed_mm: 0,
                committed_mm: 0,
                exhausted: false,
                window_mm: 0,
            },
        };
        let stop = WaitingStopConstraint {
            hop: next.route_edge_index,
            distance: BoundedDistance::Finite(1),
        };
        assert_eq!(
            preview.reuse(None, Some(stop_barrier(stop))),
            Some(next.into())
        );
        assert!(
            MotionPreview {
                next: super::super::vehicle_store::MotionValue {
                    route_edge_index: stop.hop + 1,
                    ..next.into()
                },
                ..preview
            }
            .reuse(None, Some(stop_barrier(stop)))
            .is_none()
        );
        assert!(
            MotionPreview {
                bounds: MotionBounds::Unknown,
                ..preview
            }
            .reuse(None, Some(stop_barrier(stop)))
            .is_none()
        );
    }
}

#[cfg(test)]
mod preview {
    use super::*;

    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_contract::{
        LaneEdgeOrdinal, ParticipantClassOrdinal, VehicleProfileOrdinal,
    };
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    use crate::{RouteHandle, RouteRegisterInput, VehicleHandle, VehicleSpawnInput, WorldConfig};
    fn install_fixture(
        revision: std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
        config: crate::WorldConfig,
    ) -> Result<crate::TrafficWorld, crate::InstallError> {
        let origin = *revision.canonical_origin();
        crate::TrafficWorld::install(crate::WorldInstallInput {
            revision: std::sync::Arc::clone(&revision),
            config,
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: crate::CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://in-process",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .expect("non-empty fixture key"),
            },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
    }

    fn preview_route(world: &mut TrafficWorld) -> RouteHandle {
        let traffic = world.traffic();
        let mut edges = Vec::new();
        let count = traffic.lane_edge_count();
        for raw in 0..count {
            let edge = LaneEdgeOrdinal::from_raw(raw);
            if traffic.relations().lane_edge_junction(edge).is_some() {
                continue;
            }
            if traffic.relations().stop_line_for_edge(edge).is_some() {
                continue;
            }
            edges.push(edge);
            if let Some(succ) = traffic
                .successors(edge)
                .and_then(|items| items.first().copied())
                && traffic.relations().stop_line_for_edge(succ).is_none()
            {
                edges.push(succ);
            }
            break;
        }
        world
            .register_route(RouteRegisterInput::new(edges))
            .expect("preview route")
    }

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    #[test]
    fn speed_drop_window_covers_actual_proposals_and_rejects_unprovable_inputs() {
        for speed_mm_s in [0, 1, 66_789, 100_000, u32::MAX] {
            for desired_mm_s in [0, 1, 66_789, 100_000] {
                for max_accel in [0.5, 2.0, 50.0] {
                    for comfort in [0.5, 2.0, 20.0] {
                        for delta_s in [0.004, 0.033, 1.0] {
                            let speed = si_speed(speed_mm_s);
                            let desired = si_speed(desired_mm_s);
                            let upper = speed_drop_window_upper(
                                speed, desired, max_accel, comfort, delta_s,
                            )
                            .unwrap();
                            for leader_m in [None, Some(0.0), Some(0.001), Some(100.0)] {
                                let (_, next) = laneflow_motion_kernel::raw_proposal(
                                    &laneflow_motion_kernel::ProposalInput {
                                        speed_m_s: speed,
                                        desired_m_s: desired,
                                        leader_m,
                                        leader_speed_m_s: 0.0,
                                        min_gap_m: 2.0,
                                        time_headway: 1.6,
                                        max_accel,
                                        comfort_decel: comfort,
                                        emergency_decel: 50.0,
                                        delta_s,
                                    },
                                )
                                .unwrap();
                                let actual = delta_s * (speed + next) + next * next / comfort;
                                assert!(actual <= upper, "full braking window covered");
                            }
                        }
                    }
                }
            }
        }
        for (max_accel, comfort, delta_s) in [
            (f32::NAN, 2.0, 0.033),
            (2.0, 0.0, 0.033),
            (2.0, 2.0, f32::INFINITY),
            (2.0, 2.0, 0.0),
        ] {
            assert!(speed_drop_window_upper(1.0, 10.0, max_accel, comfort, delta_s).is_none());
        }
    }

    fn protection_motion_inputs(speed: u32, room_mm: u32) -> MotionInputs {
        MotionInputs {
            speed_mm_s: speed,
            desired_mm_s: speed,
            current_limit_mm_s: speed,
            speed_drop_first: 0,
            min_gap_mm: 2_000,
            time_headway: 1.,
            max_accel: 1.,
            comfort_decel: 2.,
            emergency_decel: 4.,
            leader_gap: None,
            leader_speed_mm_s: 0,
            carry_um: 0,
            route_end: BoundedDistance::Finite(100_000),
            parking_brake: None,
            movement_stop: Some(BoundedDistance::Finite(room_mm)),
            parking: None,
            edge_length_mm: 100_000,
            permitted_for_hard_room: true,
            envelope_m: 1.,
            proposal: None,
        }
    }

    #[test]
    fn selected_path_reserves_whole_millimetres_for_both_motion_and_next_tick_braking() {
        for (distance, expected_speed) in [(2_551, 1_000), (2_552, 1_001)] {
            let mut inputs = protection_motion_inputs(1_001, distance - 2_000);
            inputs
                .preserve_handoff_clearance(distance, true, 100, 0.1)
                .unwrap();
            let (_, speed) = inputs.raw_proposal(0.1).unwrap();
            // 维持 1,001 mm/s 本拍需 100.1 mm，下一拍需 2,450.701 mm。
            // 保住两项整数界的最小距离为 101 + 2,451 mm。
            assert_eq!(quantize_mm(false, speed).unwrap(), expected_speed);
        }
    }

    #[test]
    fn a_protection_with_less_than_half_a_ticks_travel_uses_the_ordinary_stop() {
        let mut inputs = protection_motion_inputs(1_000, 40);
        // 100 ms 内全拍梯形减到零也需要 50 mm；当前位置距扣除最小间距的硬边界仅 40 mm。
        inputs
            .preserve_handoff_clearance(2_040, false, 100, 0.1)
            .unwrap();
        let limits = inputs.limits(0, None, None, false);
        assert_eq!(limits.hard_room_mm, 40);
        assert_eq!(limits.exhausted_speed_cap(&inputs, 0.1), 600);
    }

    #[test]
    fn distant_speed_drop_preserves_candidate_but_near_drop_keeps_solver_rounding() {
        let mut route = CompiledRoute {
            edges: vec![LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)],
            handoff_windows: Box::default(),
            maneuvers: Vec::new(),
            hop_gate: vec![None, None],
            gate_hops: Vec::new(),
            remaining_to_end: vec![
                BoundedDistance::Finite(75_266),
                BoundedDistance::Finite(1_000),
            ],
            occurrence_segments: Box::new([0, 0]),
            occurrence_offsets: Box::new([0, 74_266]),
            segment_totals: Box::new([75_266]),
            edge_occurrence_index: Box::default(),
            next_controlled: vec![None, None],
            speed_limit_drop: vec![crate::kernel::tables::SpeedLimitDrop {
                from_route_edge_index: 0,
                to_edge: LaneEdgeOrdinal::from_raw(1),
                target_mm_s: 42_074,
            }],
            waiting: Vec::new(),
            conflicts: Vec::new(),
            conflict_gate_ranges: Vec::new(),
            final_conflict_clearance: None,
            nearest_motion_barriers: Vec::new(),
            waiting_maneuver_bits: Box::default(),
            hops: Vec::new(),
        };
        // A direct feasibility shortcut changes this real f32 boundary by one ULP.
        let candidate = 66.89_f32;
        let inputs = MotionInputs {
            speed_mm_s: 65_761,
            desired_mm_s: 100_000,
            current_limit_mm_s: 100_000,
            speed_drop_first: 0,
            min_gap_mm: 2_000,
            time_headway: 1.6,
            max_accel: 35.0,
            comfort_decel: 18.758,
            emergency_decel: 20.0,
            leader_gap: None,
            leader_speed_mm_s: 0,
            carry_um: 0,
            route_end: BoundedDistance::Finite(75_266),
            parking_brake: None,
            movement_stop: None,
            parking: None,
            edge_length_mm: 74_266,
            permitted_for_hard_room: true,
            envelope_m: 100.0,
            proposal: None,
        };
        assert!(columnar_motion::speed_drop_may_constrain(
            &route, &inputs, 0, 0, 0.033
        ));
        let upper_window = speed_drop_window_upper(65.761, 100.0, 35.0, 18.758, 0.033).unwrap();
        assert!(
            si_meters(route.occurrence_offsets[1]) <= upper_window,
            "rounding-sensitive drop keeps full solver"
        );
        let near = constrain_upcoming_speed_limits(
            65.761, candidate, 0.033, &route, 0, 0, 18.758, 20.0, 0,
        )
        .unwrap();
        assert_eq!(near.to_bits(), candidate.to_bits() - 1);

        // The same drop beyond twice the full-stop distance cannot bind.
        route.occurrence_offsets[1] = 300_000;
        route.segment_totals[0] = 301_000;
        route.remaining_to_end[0] = BoundedDistance::Finite(301_000);
        assert!(!columnar_motion::speed_drop_may_constrain(
            &route, &inputs, 0, 0, 0.033
        ));
        assert!(
            si_meters(route.occurrence_offsets[1]) > upper_window,
            "distant drop outside proved window"
        );
        let far = constrain_upcoming_speed_limits(
            65.761, candidate, 0.033, &route, 0, 0, 18.758, 20.0, 0,
        )
        .unwrap();
        assert_eq!(far.to_bits(), candidate.to_bits());
        route.occurrence_offsets = Box::default();
        assert!(
            columnar_motion::speed_drop_may_constrain(&route, &inputs, 0, 0, 0.033),
            "missing distance keeps full path"
        );
    }

    #[test]
    fn preview_follower_constraints() {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .unwrap();
        let route = preview_route(&mut world);
        let profile = world
            .traffic()
            .relations()
            .vehicle_profile(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        let edge_len = world.traffic().lane_lengths_millimetres()
            [world.route_edges(route).unwrap()[0].index()];
        let follower_at = 4_500;
        let leader_at =
            (follower_at + profile.length_mm() + profile.min_gap_mm() + 2_000).min(edge_len);
        assert!(
            leader_at >= follower_at + profile.length_mm(),
            "preview edge is {edge_len} mm"
        );
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, leader_at, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    follower_at,
                    0,
                )
                .with_open_entrance(),
            )
            .unwrap();
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let state = world.state.vehicle_state(follower).unwrap();
        let next = world.state.advance_active_vehicle(state, 0.1_f32).unwrap();
        assert!(
            next.progress_mm > state.progress_mm || next.carry_um > state.carry_um,
            "follower should start moving, {} -> {}",
            state.progress_mm,
            next.progress_mm
        );
    }

    fn install_preview_world() -> TrafficWorld {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .unwrap()
    }

    #[test]
    fn failed_signal_boundary_publication_preserves_committed_world_and_retries() {
        let mut world = install_preview_world();
        assert!(!world.state.committed.signal_aspects.is_empty());
        assert_eq!(
            world.state.workspace.next_signal_aspects.len(),
            world.state.committed.signal_aspects.len()
        );
        let boundary = (1..6_000)
            .find(|tick| {
                world.state.committed.time_ms = (tick - 1) * 100;
                world.state.refresh_signals();
                crate::kernel::world::fill_signal_aspects(
                    &world.state.binding.revision,
                    tick * 100,
                    &mut world.state.workspace.next_signal_aspects,
                );
                world.state.committed.signal_aspects != world.state.workspace.next_signal_aspects
            })
            .expect("fixture crosses an ordinary signal phase");
        world.state.committed.tick_index = boundary - 1;
        let before = world.capture_snapshot().unwrap();
        let signals = world.state.committed.signal_aspects.clone();
        let next_signals = world.state.workspace.next_signal_aspects.clone();
        STEP_FAILPOINT.with(|failpoint| failpoint.set(Some(StepFailpoint::AfterTransitions)));
        assert_eq!(
            world.step(TickInput::new(100)),
            Err(StepError::ParkingObservationAllocFailed)
        );
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert_eq!(world.state.committed.signal_aspects, signals);
        assert_eq!(world.state.workspace.next_signal_aspects, next_signals);
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(world.state.committed.signal_aspects, next_signals);
        assert_eq!(world.time_ms(), boundary * 100);
        assert!(world.state.conflict_state_valid());
    }

    #[test]
    fn successful_ticks_reuse_preallocated_scratch() {
        let mut world = install_preview_world();
        let route = preview_route(&mut world);
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        world.step(TickInput::new(100)).unwrap();
        let next_cap = world.state.workspace.next_states.capacity();
        let live_cap = world.state.committed.live_order.capacity();
        let vehicle_cap = world.state.committed.vehicles.capacity();
        let occupancy_records = world.state.derived.occupancy.records_capacity();
        let occupancy_scratch = world.state.workspace.occupancy_scratch.capacity();
        let occupancy_offsets = world.state.derived.occupancy.offsets_capacity();
        let occupancy_suffix = world.state.derived.occupancy.suffix_capacity();
        for _ in 0..16 {
            world.step(TickInput::new(100)).unwrap();
            assert_eq!(world.state.workspace.next_states.capacity(), next_cap);
            assert_eq!(world.state.committed.live_order.capacity(), live_cap);
            assert_eq!(world.state.committed.vehicles.capacity(), vehicle_cap);
            assert_eq!(
                world.state.derived.occupancy.records_capacity(),
                occupancy_records
            );
            assert_eq!(
                world.state.workspace.occupancy_scratch.capacity(),
                occupancy_scratch
            );
            assert_eq!(
                world.state.derived.occupancy.offsets_capacity(),
                occupancy_offsets
            );
            assert_eq!(
                world.state.derived.occupancy.suffix_capacity(),
                occupancy_suffix
            );
        }
    }

    #[test]
    fn step_error_is_copy_without_diagnostic_allocation() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<StepError>();
        assert!(
            std::mem::size_of::<StepError>() <= 32,
            "StepError must stay a small Copy code, size={}",
            std::mem::size_of::<StepError>()
        );
    }

    #[test]
    fn overflow_step_leaves_committed_time_unchanged() {
        let mut world = install_preview_world();
        world.state.committed.tick_index = u64::MAX;
        let time = world.state.committed.time_ms;
        assert_eq!(world.step(TickInput::new(100)), Err(StepError::Overflow));
        assert_eq!(world.state.committed.tick_index, u64::MAX);
        assert_eq!(world.state.committed.time_ms, time);
    }

    #[test]
    fn non_finite_motion_after_staging_does_not_commit_earlier_vehicles() {
        let mut world = install_preview_world();
        let route = preview_route(&mut world);
        let profile = world
            .traffic()
            .relations()
            .vehicle_profile(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        let edge_len = world.traffic().lane_lengths_millimetres()
            [world.route_edges(route).unwrap()[0].index()];
        let follower_at = 4_500;
        let leader_at =
            (follower_at + profile.length_mm() + profile.min_gap_mm() + 2_000).min(edge_len);
        assert!(
            leader_at >= follower_at + profile.length_mm(),
            "preview edge is {edge_len} mm"
        );
        let first = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, leader_at, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    follower_at,
                    0,
                )
                .with_open_entrance(),
            )
            .unwrap();
        let before_progress = world.state.vehicle_state(first).unwrap().progress_mm;
        let before_tick = world.state.committed.tick_index;
        assert_eq!(
            world.step(TickInput::new(50)),
            Err(StepError::DeltaMismatch {
                expected_delta_time_ms: 100,
                actual_delta_time_ms: 50,
            })
        );
        assert_eq!(world.state.committed.tick_index, before_tick);
        assert_eq!(
            world.state.vehicle_state(first).unwrap().progress_mm,
            before_progress
        );
        assert_eq!(world.state.committed.time_ms, 0);
    }

    fn travel_state(route_edge_index: u32, progress_mm: u32) -> VehicleState {
        VehicleState {
            handle: VehicleHandle::new(0, 0),
            profile: VehicleProfileOrdinal::from_raw(0),
            class: ParticipantClassOrdinal::from_raw(0),
            route: RouteHandle::new(0, 0),
            route_edge_index,
            progress_mm,
            carry_um: 0,
            speed_mm_s: 0,
            length_mm: 4_500,
            status: VehicleStatus::Active,
            maneuver_traversal: None,
            waiting_membership: None,
        }
    }

    #[test]
    fn apply_travel_hops_when_remaining_equals_leftover_and_hop_is_permitted() {
        let edges = [LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)];
        let lengths = [1_000, 2_000];
        let mut state = travel_state(0, 500);
        apply_travel_mm(&mut state, &edges, &lengths, 500, |index| {
            index + 1 < edges.len()
        })
        .unwrap();
        assert_eq!(state.route_edge_index, 1);
        assert_eq!(state.progress_mm, 0);
    }

    #[test]
    fn apply_travel_stays_at_length_when_remaining_equals_leftover_and_hop_is_denied() {
        let edges = [LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)];
        let lengths = [1_000, 2_000];
        let mut state = travel_state(0, 500);
        apply_travel_mm(&mut state, &edges, &lengths, 500, |_| false).unwrap();
        assert_eq!(state.route_edge_index, 0);
        assert_eq!(state.progress_mm, 1_000);
    }

    #[test]
    fn hard_stop_clears_carry_um() {
        let mut world = install_preview_world();
        let route = preview_route(&mut world);
        let profile = world
            .traffic()
            .relations()
            .vehicle_profile(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        let edge_len = world.traffic().lane_lengths_millimetres()
            [world.route_edges(route).unwrap()[0].index()];
        let follower_at = 4_500;
        let leader_at = (follower_at + profile.length_mm() + profile.min_gap_mm()).min(edge_len);
        assert!(leader_at >= follower_at + profile.length_mm());
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, leader_at, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    follower_at,
                    0,
                )
                .with_open_entrance(),
            )
            .unwrap();
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let mut state = world.state.vehicle_state(follower).unwrap();
        state.carry_um = 777;
        let next = world.state.advance_active_vehicle(state, 0.1_f32).unwrap();
        assert_eq!(next.carry_um, 0);
        assert_eq!(next.speed_mm_s, 0);
        assert_eq!(next.progress_mm, 4_500);
        assert_eq!(next.status, VehicleStatus::Active);
    }

    #[test]
    fn crawl_retains_sub_millimetre_carry() {
        let mut world = install_preview_world();
        let route = preview_route(&mut world);
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let state = world.state.vehicle_state(follower).unwrap();
        let next = world
            .state
            .advance_active_vehicle(state, 0.004_f32)
            .unwrap();
        assert_eq!(next.progress_mm, state.progress_mm);
        assert!(next.carry_um > state.carry_um);
        assert!(next.speed_mm_s > 0);
        assert_eq!(next.status, VehicleStatus::Active);
    }

    #[test]
    fn movement_stop_retains_exact_tie_attribution() {
        let at = BoundedDistance::Finite(4_000);
        assert_eq!(
            select_movement_stop(Some(at), Some(at), BoundedDistance::Finite(5_000)),
            SelectedStop {
                distance: at,
                attribution: StopAttribution::SignalStop,
            }
        );
        assert_eq!(
            select_movement_stop(None, Some(at), at),
            SelectedStop {
                distance: at,
                attribution: StopAttribution::ParkingStop,
            }
        );
        assert_eq!(
            select_movement_stop(Some(at), Some(at), at),
            SelectedStop {
                distance: at,
                attribution: StopAttribution::SignalStop,
            }
        );
        assert_eq!(
            select_movement_stop(
                Some(BoundedDistance::Finite(6_000)),
                Some(BoundedDistance::Finite(3_000)),
                BoundedDistance::Finite(4_000),
            ),
            SelectedStop {
                distance: BoundedDistance::Finite(3_000),
                attribution: StopAttribution::ParkingStop,
            }
        );
        assert_eq!(
            select_movement_stop(
                Some(BoundedDistance::Finite(6_000)),
                Some(BoundedDistance::Finite(5_000)),
                BoundedDistance::Finite(4_000),
            ),
            SelectedStop {
                distance: BoundedDistance::Finite(4_000),
                attribution: StopAttribution::RouteEnd,
            }
        );
    }

    /// vehicle-following §10.2 整数停车界：扣除保留的 min_gap、1 mm 归零容差与微米
    /// 余数；间隙不超过 min_gap + 1 mm 时为零。
    #[test]
    fn follower_safe_room_deducts_min_gap_tolerance_and_carry() {
        assert_eq!(follower_safe_room_um(2_002, 2_000, 0), 1_000);
        assert_eq!(follower_safe_room_um(2_002, 2_000, 640), 360);
        assert_eq!(follower_safe_room_um(2_001, 2_000, 0), 0);
        assert_eq!(follower_safe_room_um(1_500, 2_000, 0), 0);
        assert_eq!(follower_safe_room_um(-5, 2_000, 0), 0);
        assert_eq!(follower_safe_room_um(12_000, 2_000, 999), 9_998_001);
    }

    /// 跟车可行按实际停车距离 `v²/(2b)` 判定（拍内停稳不按整拍梯形）；复审例：
    /// 0.5 m/s、6 m/s²、间隙 2023 mm 时停车距离 20.833 mm ≤ 22 mm，可行；
    /// 44 mm/s、0.5 m/s²、间隙 2002 mm 时 1.936 mm > 1 mm，不可行。
    #[test]
    fn follower_feasibility_uses_actual_stopping_distance() {
        assert!(follower_feasible(
            500,
            6.0,
            follower_safe_room_um(2_023, 2_000, 0)
        ));
        assert!(!follower_feasible(
            44,
            0.5,
            follower_safe_room_um(2_002, 2_000, 0)
        ));
        assert!(follower_feasible(0, 6.0, 0));
        assert!(!follower_feasible(1, 6.0, 0));
        assert!(follower_feasible(100, 4.0, 1_250));
        assert!(!follower_feasible(100, 4.0, 1_249));
        assert!(!follower_feasible(1_000, 0.0, u64::MAX));
    }

    #[test]
    fn iidm_committed_speed_rounds_f32_si() {
        let (_, next) = iidm_step(
            si_speed(9_639),
            si_speed(12_516),
            Some(5_560.0_f32 / 1_000.0),
            si_speed(9_639),
            2.0,
            1.4,
            1.8,
            2.0,
            4.5,
            8.0_f32 / 1_000.0,
        )
        .unwrap();
        // IDM 加速度约 -13.3 m/s²，按 §9 夹到 -b = -2.0：9.639 - 2.0 × 0.008。
        assert_eq!(round_mm(f64::from(next)), Some(9_623));
    }

    #[test]
    fn signal_chain_skips_gates_beyond_the_reach() {
        use laneflow_static_contract::{ManeuverPathOrdinal, SignalAspect};

        use crate::kernel::tables::NextControlled;

        let mut world = install_preview_world();
        let edges = world
            .traffic()
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path")
            .edges()
            .to_vec();
        let route = world
            .register_route(RouteRegisterInput::new(edges))
            .expect("route");
        let vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("spawn");
        let mut state = world.state.vehicle_state(vehicle).expect("state");
        state.progress_mm = 0;
        state.speed_mm_s = 0;
        state.carry_um = 0;
        let profile = world
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .expect("profile");
        let gates = world
            .state
            .read_view()
            .compiled_route(route)
            .expect("compiled")
            .hop_gate
            .clone();
        let gate = gates
            .into_iter()
            .flatten()
            .find(|gate| {
                world
                    .traffic()
                    .relations()
                    .maneuver_gate(*gate)
                    .and_then(|view| view.signal_group())
                    .is_some()
            })
            .expect("signal gate");
        let slot = usize::try_from(route.index()).expect("slot");
        let write_chain = |world: &mut crate::TrafficWorld, first_mm: u32| {
            let compiled = world.state.committed.routes[slot]
                .compiled
                .as_mut()
                .expect("compiled");
            compiled.next_controlled = vec![
                Some(NextControlled {
                    hop: 0,
                    gate,
                    distance_from_hop_start: BoundedDistance::Finite(first_mm),
                }),
                Some(NextControlled {
                    hop: 1,
                    gate,
                    distance_from_hop_start: BoundedDistance::Finite(20_000),
                }),
            ];
        };
        write_chain(&mut world, 20);
        let reach = MotionReach::from_tick(0, profile.max_accel(), 0.033).expect("reach");
        assert!(!reach.excludes(20));
        assert!(reach.excludes(20_020));

        let query = |world: &crate::TrafficWorld, reach: Option<MotionReach>| {
            reset_barrier_query_counts();
            let view = world.state.read_view();
            let compiled = view.compiled_route(route).expect("compiled");
            let stop = view.signal_stop_distance(compiled, &state, 0, reach);
            (stop, barrier_query_counts().signal_gates)
        };

        world
            .state
            .committed
            .signal_aspects
            .fill(SignalAspect::Green);
        let (green, green_reads) = query(&world, Some(reach));
        assert_eq!(
            green, None,
            "near green does not stop, far gate is not read"
        );
        assert_eq!(green_reads, 1);

        world.state.committed.signal_aspects.fill(SignalAspect::Red);
        let (red, red_reads) = query(&world, Some(reach));
        assert_eq!(red, Some(BoundedDistance::Finite(20)));
        assert_eq!(red_reads, 1);

        write_chain(&mut world, 20_000);
        let (far_red, far_reads) = query(&world, Some(reach));
        assert_eq!(far_red, None);
        assert_eq!(far_reads, 0);
        let (exact, exact_reads) = query(&world, None);
        assert_eq!(exact, Some(BoundedDistance::Finite(20_000)));
        assert_eq!(exact_reads, 1);
    }
}

#[cfg(test)]
mod barrier_query_tests {
    use super::*;

    use crate::kernel::conflict_tick::ConflictMotionPlan;
    use crate::kernel::tables::{
        ConflictPassageOccurrence, RoutePosition, WaitingOccurrence,
        compile_nearest_motion_barriers,
    };
    use crate::kernel::waiting::WaitingMembership;
    use crate::{ConflictDecisionOutcome, TickInput, VehicleSpawnInput, VehicleStatus};
    use laneflow_static_contract::{
        ConflictZoneOrdinal, ParticipantStreamOrdinal, SignalAspect, VehicleProfileOrdinal,
        WaitingZoneOrdinal,
    };

    #[test]
    fn motion_reach_is_strict_and_abandons_unproven_ranges() {
        let exact = MotionReach::from_tick(0, 0.5, 1.0).expect("proven");
        assert!(!exact.excludes(300));
        assert!(exact.excludes(301));
        assert!(exact.class_is_unreachable(None, 0));
        assert!(exact.class_is_unreachable(Some(BoundedDistance::BeyondFinite), 0));
        assert!(!exact.class_is_unreachable(Some(BoundedDistance::Finite(300)), 0));

        let sample = MotionReach::from_tick(10_000, 3.0, 0.033).expect("sample");
        assert!(
            sample.millimeters > 381.0 && sample.millimeters < 382.0,
            "10 m/s, 3 m/s², 33 ms reaches about 381.6 mm, got {}",
            sample.millimeters
        );
        assert!(!sample.excludes(381));
        assert!(sample.excludes(382));

        assert!(MotionReach::from_tick(100_001, 1.0, 0.033).is_none());
        assert!(MotionReach::from_tick(0, 0.4, 0.033).is_none());
        assert!(MotionReach::from_tick(0, 50.1, 0.033).is_none());
        assert!(MotionReach::from_tick(0, 0.5, 0.003).is_none());
        assert!(MotionReach::from_tick(0, 0.5, 1.001).is_none());
        assert!(MotionReach::from_tick(0, f32::NAN, 0.033).is_none());
        assert!(MotionReach::from_tick(100_000, 50.0, 1.0).is_some());
        assert!(MotionReach::from_tick(0, 0.5, 0.004).is_some());
    }

    #[test]
    fn unreachable_barrier_queries_stay_out_of_the_tick() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
        world.state.rebuild_occupancy_index().expect("occupancy");
        let handle = world.state.committed.live_order[0];
        let base = world.state.vehicle_state(handle).expect("vehicle");
        let lengths = world.traffic().lane_lengths_millimetres().to_vec();
        let speeds = world
            .traffic()
            .lane_speed_limits_millimetres_per_second()
            .to_vec();
        let slot = usize::try_from(base.route.index()).expect("slot");
        let (edge_length, first_zone, first_release, conflict_absent) = {
            let compiled = world.state.committed.routes[slot]
                .compiled
                .as_mut()
                .expect("compiled");
            let first = compiled.waiting[0];
            compiled.waiting.push(WaitingOccurrence {
                zone: WaitingZoneOrdinal::from_raw(first.zone.raw().saturating_add(1)),
                maneuver_index: first.maneuver_index,
                entry_hop: 1,
                release_hop: first.release_hop.saturating_add(1),
                storage_length_mm: 1,
                dependency_end: 0,
            });
            let edge_lengths: Vec<u32> = compiled
                .edges
                .iter()
                .map(|edge| lengths[edge.index()])
                .collect();
            compiled.nearest_motion_barriers = compile_nearest_motion_barriers(
                &edge_lengths,
                &compiled.conflicts,
                &compiled.waiting,
            )
            .expect("rebuild barriers");
            compiled
                .refresh_hops(&lengths, &speeds)
                .expect("rebuild hop rows");
            let absent = compiled.nearest_motion_barriers[0]
                .conflict_from_occurrence_start
                .is_none();
            (edge_lengths[0], first.zone, first.release_hop, absent)
        };
        assert!(
            edge_length > 1_000,
            "idle edge is long enough to stand far from its gate"
        );
        assert!(
            conflict_absent,
            "this fixture has no conflict admission ahead"
        );

        let mut far = base;
        far.route_edge_index = 0;
        far.progress_mm = 1;
        far.carry_um = 0;
        far.speed_mm_s = 0;
        let mut near = base;
        near.route_edge_index = 0;
        near.progress_mm = edge_length - 1;
        near.carry_um = 0;
        near.speed_mm_s = 0;

        let production = |world: &mut crate::TrafficWorld, state: &VehicleState, delta_s: f32| {
            reset_barrier_query_counts();
            let phase = world.state.step_workspace();
            let pruned = phase
                .motion_conflict_stop_for(state, delta_s)
                .expect("production");
            let exact = phase.conflict_stop_for(state).expect("exact");
            let counts = barrier_query_counts();
            (pruned, exact, counts)
        };

        let (pruned, exact, counts) = production(&mut world, &far, 0.033);
        assert_eq!(pruned, None);
        assert!(
            exact.is_some(),
            "exact query still sees the far waiting entry"
        );
        assert_eq!(counts.waiting_entry_scans, 0);
        assert_eq!(counts.conflict_scans, 0);
        for carry in [0_u16, 1, 999] {
            let state = VehicleState {
                carry_um: carry,
                ..far
            };
            let (_, exact, _) = production(&mut world, &state, 0.033);
            let view = world.state.read_view();
            assert_eq!(
                view.advance_active_vehicle_with_waiting_stop(state, 0.033, None, exact),
                view.advance_active_vehicle_with_waiting_stop(state, 0.033, None, None),
                "carry {carry} is unchanged when the only stop is beyond reach"
            );
        }

        let (pruned, exact, counts) = production(&mut world, &near, 0.033);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert_eq!(pruned.expect("near gate").constraint.hop, 0);
        assert_eq!(counts.waiting_entry_scans, 1);
        assert_eq!(counts.conflict_scans, 0);

        let mut boundary = far;
        boundary.progress_mm = 0;
        boundary.carry_um = 0;
        boundary.speed_mm_s = 5_000;
        let (pruned, exact, counts) = production(&mut world, &boundary, 0.033);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert!(
            counts.waiting_entry_scans >= 1,
            "zero progress and carry keep the query"
        );

        let (pruned, exact, counts) = production(&mut world, &far, 0.001);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert!(
            counts.waiting_entry_scans >= 1,
            "a step shorter than 4 ms is not proven"
        );

        let mut authorized = near;
        authorized.speed_mm_s = 100_000;
        authorized.waiting_membership = Some(WaitingMembership {
            waiting_zone: first_zone,
            admission_sequence: 1,
            release_hop: first_release,
        });
        let (pruned, exact, counts) = production(&mut world, &authorized, 1.0);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        let later = pruned.expect("later gate");
        assert_eq!(later.constraint.hop, 1);
        assert_eq!(counts.waiting_entry_scans, 1);
        let BoundedDistance::Finite(later_mm) = later.constraint.distance else {
            panic!("later unauthorized gate still has a finite stop distance");
        };
        let accel = world
            .traffic()
            .relations()
            .vehicle_profile(authorized.profile)
            .expect("profile")
            .max_accel();
        let reach = MotionReach::from_tick(authorized.speed_mm_s, accel, 1.0).expect("reach");
        assert!(
            !reach.excludes(later_mm),
            "an authorized near gate must not hide the next gate inside the reach"
        );

        let compiled = world.state.committed.routes[slot]
            .compiled
            .as_mut()
            .expect("compiled");
        compiled.nearest_motion_barriers.clear();
        // 编译行也随源表一起缺失，查询回到逐项读取。
        compiled.hops.clear();
        let (pruned, exact, counts) = production(&mut world, &far, 0.033);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert!(exact.is_some());
        assert!(
            counts.waiting_entry_scans >= 1,
            "a missing index is not an empty barrier list"
        );

        let mut at_start = far;
        at_start.progress_mm = 0;
        at_start.speed_mm_s = 0;
        reset_barrier_query_counts();
        world
            .state
            .advance_active_vehicle(at_start, 0.004)
            .expect("short step");
        assert_eq!(barrier_query_counts().hard_room_permissions, 0);
        let mut at_end = near;
        at_end.speed_mm_s = 0;
        reset_barrier_query_counts();
        world
            .state
            .advance_active_vehicle(at_end, 0.004)
            .expect("near edge end");
        assert_eq!(barrier_query_counts().hard_room_permissions, 1);
    }

    fn conflict_passage(admission_hop: u32) -> ConflictPassageOccurrence {
        ConflictPassageOccurrence {
            stream: ParticipantStreamOrdinal::from_raw(0),
            passage_local_index: admission_hop,
            zone: ConflictZoneOrdinal::from_raw(0),
            maneuver_index: 0,
            admission_hop,
            entry: RoutePosition {
                route_edge_index: admission_hop.saturating_add(1),
                progress_mm: 4_000,
            },
            clearance: RoutePosition {
                route_edge_index: admission_hop.saturating_add(1),
                progress_mm: 8_000,
            },
        }
    }

    fn waiting_on(template: WaitingOccurrence, entry_hop: u32) -> WaitingOccurrence {
        WaitingOccurrence {
            entry_hop,
            release_hop: entry_hop,
            ..template
        }
    }

    fn install_barriers(
        world: &mut crate::TrafficWorld,
        route_slot: usize,
        conflicts: Vec<ConflictPassageOccurrence>,
        waiting: Vec<WaitingOccurrence>,
    ) -> u32 {
        let lengths = world.traffic().lane_lengths_millimetres().to_vec();
        let speeds = world
            .traffic()
            .lane_speed_limits_millimetres_per_second()
            .to_vec();
        let compiled = world.state.committed.routes[route_slot]
            .compiled
            .as_mut()
            .expect("compiled route");
        let edge_lengths: Vec<u32> = compiled
            .edges
            .iter()
            .map(|edge| lengths[edge.index()])
            .collect();
        compiled.conflicts = conflicts;
        compiled.waiting = waiting;
        compiled.nearest_motion_barriers =
            compile_nearest_motion_barriers(&edge_lengths, &compiled.conflicts, &compiled.waiting)
                .expect("barrier table");
        compiled.refresh_hops(&lengths, &speeds).expect("hop rows");
        assert!(
            !compiled.conflicts.is_empty(),
            "the production search must see a real admission list"
        );
        edge_lengths[0]
    }

    fn query_conflict(
        world: &mut crate::TrafficWorld,
        state: &VehicleState,
        delta_s: f32,
    ) -> (
        Option<ResourceBarrier>,
        Option<ResourceBarrier>,
        BarrierQueryCounts,
    ) {
        reset_barrier_query_counts();
        let phase = world.state.step_workspace();
        let pruned = phase
            .motion_conflict_stop_for(state, delta_s)
            .expect("production conflict stop");
        let exact = phase.conflict_stop_for(state).expect("exact conflict stop");
        (pruned, exact, barrier_query_counts())
    }

    #[test]
    fn nonempty_conflict_admissions_skip_and_return_independently() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
        let handle = world.state.committed.live_order[0];
        let base = world.state.vehicle_state(handle).expect("vehicle");
        let slot = usize::try_from(base.route.index()).expect("slot");
        let template = world.state.committed.routes[slot]
            .compiled
            .as_ref()
            .expect("compiled")
            .waiting[0];
        let edge_length = install_barriers(
            &mut world,
            slot,
            vec![conflict_passage(0)],
            vec![waiting_on(template, 1)],
        );
        let mut near = base;
        near.route_edge_index = 0;
        near.progress_mm = edge_length - 1;
        near.carry_um = 0;
        near.speed_mm_s = 0;
        world.state.workspace.conflict_motion_by_vehicle.fill(None);

        let (pruned, exact, counts) = query_conflict(&mut world, &near, 0.033);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert_eq!(pruned.expect("near conflict").constraint.hop, 0);
        assert_eq!(counts.conflict_scans, 1);
        assert_eq!(counts.waiting_entry_scans, 0);

        install_barriers(
            &mut world,
            slot,
            vec![conflict_passage(1)],
            vec![waiting_on(template, 0)],
        );
        let (pruned, exact, counts) = query_conflict(&mut world, &near, 0.033);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert_eq!(pruned.expect("near waiting entry").constraint.hop, 0);
        assert_eq!(counts.conflict_scans, 0);
        assert_eq!(counts.waiting_entry_scans, 1);

        install_barriers(
            &mut world,
            slot,
            vec![conflict_passage(0), conflict_passage(1)],
            Vec::new(),
        );
        let mut far = near;
        far.progress_mm = 1;
        world.state.workspace.conflict_motion_by_vehicle[handle.index() as usize] =
            Some(ConflictMotionPlan {
                gate_hop: 0,
                outcome: ConflictDecisionOutcome::Granted,
                grant_index: None,
            });
        let (pruned, exact, counts) = query_conflict(&mut world, &far, 0.033);
        assert_eq!(pruned, None);
        assert_eq!(
            exact
                .expect("exact still walks the later admission")
                .constraint
                .hop,
            1
        );
        assert_eq!(counts.conflict_scans, 0);
        assert_eq!(counts.waiting_entry_scans, 0);

        let mut authorized_near = near;
        authorized_near.speed_mm_s = 100_000;
        let (pruned, exact, counts) = query_conflict(&mut world, &authorized_near, 1.0);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        let later = pruned.expect("later unauthorized admission");
        assert_eq!(later.constraint.hop, 1);
        assert_eq!(counts.conflict_scans, 1);
        let BoundedDistance::Finite(later_mm) = later.constraint.distance else {
            panic!("later admission has a finite stop");
        };
        let accel = world
            .traffic()
            .relations()
            .vehicle_profile(authorized_near.profile)
            .expect("profile")
            .max_accel();
        let reach = MotionReach::from_tick(100_000, accel, 1.0).expect("reach");
        assert!(!reach.excludes(later_mm));

        install_barriers(
            &mut world,
            slot,
            vec![conflict_passage(0)],
            vec![waiting_on(template, 1)],
        );
        world.state.workspace.conflict_motion_by_vehicle.fill(None);
        let mut lookback = base;
        lookback.route_edge_index = 1;
        lookback.progress_mm = 0;
        lookback.carry_um = 0;
        lookback.speed_mm_s = 5_000;
        let (pruned, exact, counts) = query_conflict(&mut world, &lookback, 0.033);
        assert_eq!(
            pruned.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        assert_eq!(
            pruned.expect("previous admission").constraint.hop,
            0,
            "standing on the next occurrence still checks the admission behind it"
        );
        assert!(counts.conflict_scans >= 1);
    }

    #[test]
    fn committed_motion_restores_the_conflict_query_on_the_next_tick() {
        let (mut world, route) =
            crate::admin::cutover_migration::tests::signal_frontier_world(10_000, None, false);
        let compiled = world
            .state
            .read_view()
            .compiled_route(route)
            .expect("compiled")
            .clone();
        assert!(!compiled.conflicts.is_empty());
        let admission = compiled.conflicts[0].admission_hop;
        assert_eq!(admission, 0);
        let edge = compiled.edges[admission as usize];
        let edge_length = world.traffic().lane_lengths_millimetres()[edge.index()];
        let profile = world
            .traffic()
            .relations()
            .vehicle_profile(VehicleProfileOrdinal::from_raw(0))
            .expect("profile");
        let gate = compiled.hop_gate[admission as usize].expect("admission gate");
        assert!(
            world
                .state
                .gate_is_restrictive(gate, VehicleProfileOrdinal::from_raw(0)),
            "a red admission is restrictive once it is actually interpreted"
        );
        let speed = 5_000;
        let delta_s = 0.1;
        let reach = MotionReach::from_tick(speed, profile.max_accel(), delta_s).expect("reach");
        let beyond = u32::try_from(reach.millimeters.floor() as u64)
            .expect("reach fits")
            .saturating_add(20);
        assert!(reach.excludes(beyond));
        assert!(edge_length > beyond + 1);
        let handle = world
            .state
            .place_existing_active_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    admission,
                    edge_length - beyond,
                    speed,
                )
                .with_open_entrance(),
            )
            .expect("spawn");
        {
            let mut vehicle_slot = world
                .state
                .committed
                .vehicles
                .slot_mut(handle.index() as usize);
            let state = vehicle_slot.state.as_mut().expect("state");
            state.carry_um = 999;
        }
        world.state.rebuild_occupancy_index().expect("occupancy");
        let before = world.state.vehicle_state(handle).expect("before");
        assert_eq!(before.carry_um, 999);
        assert!(reach.excludes(edge_length - before.progress_mm));

        reset_barrier_query_counts();
        world.step(TickInput::new(100)).expect("first tick");
        // F2' 复审修：停止查询按制动前视窗——窗外屏障的第一拍即扫描
        // （发现已知阻塞的停止目标）；本拍位移不受影响（下方 mid 断言），
        // 够不着的屏障仍不产生运动差异。
        assert_eq!(
            barrier_query_counts().conflict_scans,
            1,
            "the first tick scans within the braking window"
        );
        let mid = world.state.vehicle_state(handle).expect("mid");
        assert_eq!(mid.route_edge_index, admission);
        assert!(mid.progress_mm > before.progress_mm);
        assert!(mid.progress_mm < edge_length);
        assert_eq!(mid.status, VehicleStatus::Active);
        let remaining = edge_length - mid.progress_mm;
        let mid_reach = MotionReach::from_tick(mid.speed_mm_s, profile.max_accel(), delta_s)
            .expect("mid reach");
        assert!(
            !mid_reach.excludes(remaining),
            "committed progress {remaining} mm must be inside the next reach {}",
            mid_reach.millimeters
        );

        // 灯保持红时，信号和冲突停在同一扇门。这里临时改成绿灯，只比较运动内核：
        // 恢复出来的冲突停止本身就能拦住车，不依赖红灯。
        let red_aspects = world.state.committed.signal_aspects.clone();
        world
            .state
            .committed
            .signal_aspects
            .fill(SignalAspect::Green);
        world.state.workspace.conflict_motion_by_vehicle.fill(None);
        let (stop, exact, _) = query_conflict(&mut world, &mid, delta_s);
        assert_eq!(
            stop.map(|barrier| barrier.constraint),
            exact.map(|barrier| barrier.constraint),
            "F2'：占用分类（known_blocked）不属裁剪等价面，只对几何断言"
        );
        let stop = stop.expect("the committed state restores the admission stop");
        let view = world.state.read_view();
        let held = view
            .advance_active_vehicle_with_waiting_stop(mid, delta_s, None, Some(stop))
            .expect("held motion");
        let free = view
            .advance_active_vehicle_with_waiting_stop(mid, delta_s, None, None)
            .expect("free motion");
        assert_eq!(held.route_edge_index, admission);
        assert!(
            free.route_edge_index > held.route_edge_index || free.progress_mm > held.progress_mm,
            "without the restored admission stop the vehicle travels farther"
        );
        world.state.committed.signal_aspects = red_aspects;

        reset_barrier_query_counts();
        world.step(TickInput::new(100)).expect("second tick");
        assert!(
            barrier_query_counts().conflict_scans >= 1,
            "the next tick queries the admission again"
        );
        let after = world.state.vehicle_state(handle).expect("after");
        assert_eq!(after.status, VehicleStatus::Active);
        assert_eq!(
            after.route_edge_index, admission,
            "an unauthorized admission does not let the vehicle cross"
        );
        assert!(after.progress_mm <= edge_length);
        // #1272：到位拍速度按耗尽决策表紧急衰减（可为正、逐拍下降），
        // 不越线即可；不再要求一拍清零。
        assert!(
            after.progress_mm < edge_length || after.speed_mm_s <= mid.speed_mm_s,
            "reaching the admission holds the vehicle at the boundary"
        );
    }
}

#[cfg(test)]
#[path = "phase_equivalence.rs"]
mod phase_equivalence;

/// #1278 整拍级完成顺序强制：P2/P3/P5 池分发换序下成功与失败路径的等价。
#[cfg(test)]
#[path = "tick_completion_order.rs"]
mod tick_completion_order;

#[cfg(test)]
use crate::TrafficWorld;

#[cfg(test)]
mod r5_reuse_tests {
    use super::*;
    use crate::kernel::waiting::WaitingStopConstraint;

    /// R5-1 复审修回归：stop 与缓存 waiting_stop 相同（远端速度目标已被
    /// 覆盖）不能证明较近的 constraint 屏障未被越过——必须拒绝复用并重算
    /// （评审复现：近屏障 C 未授权，车被复用预览后提交到 C 门后）。
    #[test]
    fn matching_far_stop_does_not_bypass_the_nearer_barrier() {
        let far = WaitingStopConstraint {
            distance: BoundedDistance::Finite(3_010),
            hop: 4,
        };
        let near = WaitingStopConstraint {
            distance: BoundedDistance::Finite(510),
            hop: 2,
        };
        let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
        world.state.rebuild_occupancy_index().unwrap();
        let state = world.vehicle(world.state.derived.active_order[0]).unwrap();
        let preview = MotionPreview {
            next: state.into(),
            waiting_stop: Some(far),
            conflict_stop: None,
            bounds: MotionBounds::Travel {
                meters: 0.1,
                proposed_mm: 2_326,
                committed_mm: 2_326,
                exhausted: false,
                window_mm: 0,
            },
        };
        let barrier = ResourceBarrier {
            constraint: near,
            stop: Some(far),
        };
        assert!(
            preview.reuse(Some(far), Some(barrier)).is_none(),
            "近屏障在提案范围内：stop 匹配缓存也不得复用"
        );
    }
}
