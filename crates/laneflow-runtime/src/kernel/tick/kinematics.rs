use super::{MINIMUM_GAP_TOLERANCE_MM, MotionInputs};
use crate::VehicleState;
use crate::kernel::conflict::ApproachEstimate;
use crate::kernel::tables::{CompiledRoute, distance_to_occurrence_start};
use crate::kernel::units::{floor_mm, floor_um, round_mm, round_um};
use crate::kernel::vehicle_store::MotionPosition;
use laneflow_motion_kernel::max_next_speed_for_decel;
use laneflow_static_contract::LaneEdgeOrdinal;
use laneflow_static_network::{BoundedDistance, VehicleProfileView};

pub(super) fn si_meters(mm: u32) -> f32 {
    mm as f32 / 1_000.0
}

pub(super) fn si_speed(mm_s: u32) -> f32 {
    mm_s as f32 / 1_000.0
}

pub(super) fn closer_stop(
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

pub(super) fn nearer_induced(
    left: Option<crate::kernel::waiting::WaitingStopConstraint>,
    right: Option<crate::kernel::waiting::WaitingStopConstraint>,
) -> Option<crate::kernel::waiting::WaitingStopConstraint> {
    match (left, right) {
        (Some(left), right) => Some(closer_stop(left, right)),
        (None, right) => right,
    }
}

pub(super) fn more_urgent(
    current: ApproachEstimate,
    incoming: ApproachEstimate,
) -> ApproachEstimate {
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
    pub(super) route: crate::RouteHandle,
    pub(super) cursor: u32,
    pub(super) hop: crate::kernel::tables::RouteHop,
    /// 到 `gate_hops[hop.gate_first]` 停止点（下一出现记录）起点。
    pub(super) gate_stop: CursorDistance,
    /// 到 `speed_limit_drop[hop.speed_drop_first]` 下降点（下一出现记录）起点。
    pub(super) speed_drop: CursorDistance,
    /// 进度不超过它时，上面两个距离恰为起点距离减去进度：起点偏移加进度不溢出，
    /// 且不越过本段总长。
    pub(super) progress_limit: u32,
    /// 游标前一 hop 没有门行或有 Gate（与 `FinalizeHints::with_motion` 的入口判定相同）。
    pub(super) entry_gate: bool,
    /// `waiting_maneuver_at_hop(cursor)`。
    pub(super) waiting_maneuver: Option<bool>,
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
    pub(super) fn gate_stop_unreachable(
        &self,
        progress_mm: u32,
        reach: Option<MotionReach>,
    ) -> bool {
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
    pub(super) millimeters: f64,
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
    pub(super) fn class_is_unreachable(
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
pub(super) fn unreachable_barrier_classes(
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
pub(super) fn unreachable_barrier_classes_with(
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

pub(super) fn finite_meters(distance: BoundedDistance) -> Option<f32> {
    match distance {
        BoundedDistance::Finite(mm) => Some(si_meters(mm)),
        BoundedDistance::BeyondFinite => None,
    }
}

/// 整数几何 §5.1 停车可行性保持的目标距离（mm）。没有目标或不可有限表示时为
/// [`laneflow_motion_kernel::NO_HOLD_TARGET`]；`u32::MAX` mm 的有限距离远在任何
/// 停车距离之外，按无目标处理不改变判定。
pub(super) fn hold_target_mm(distance: Option<BoundedDistance>) -> u32 {
    match distance {
        Some(BoundedDistance::Finite(mm)) => mm,
        Some(BoundedDistance::BeyondFinite) | None => laneflow_motion_kernel::NO_HOLD_TARGET,
    }
}

/// 标量路径的整数几何 §5.1 停车可行性保持（与运动内核完成原语同一定义）。
pub(super) fn scalar_hold(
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
pub(super) enum StopAttribution {
    SignalStop,
    ParkingStop,
    RouteEnd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SelectedStop {
    pub(super) distance: BoundedDistance,
    pub(super) attribution: StopAttribution,
}

/// 数值更近者优先；完全同值时调用顺序编码
/// `SignalStop -> ParkingStop -> RouteEnd` 的归因正本。
pub(super) fn select_movement_stop(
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

pub(super) fn stop_is_nearer_or_equal(
    candidate: BoundedDistance,
    current: BoundedDistance,
) -> bool {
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
pub(super) fn waiting_zone_unavailable(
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

pub(super) fn hard_room_mm(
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

/// 静止车辆的前车不动时，本拍位移和末速是否都为零。
///
/// 只看跟车约束：Gate、限速和路终等其他约束只会让车辆更难起步，但它们随时可能解除。
/// 位移和末速都为零时状态不变，下一拍的结论也相同。
pub(crate) fn rests_behind_leader(
    profile: VehicleProfileView,
    speed_limit_mm_s: u32,
    gap_mm: i64,
    carry_um: u16,
    delta_s: f32,
) -> bool {
    let min_gap_mm = profile.min_gap_mm();
    let room_mm = snapshot_leader_room_mm(gap_mm, min_gap_mm);
    if room_mm == 0 {
        return true;
    }
    // 查询窗之外的前车不参与本拍运动，后车照常起步。
    if super::leader_query_horizon(0, profile, delta_s)
        .is_none_or(|horizon| gap_mm > i64::from(horizon.bumper_gap_mm))
    {
        return false;
    }
    let proposal = iidm_step(&laneflow_motion_kernel::ProposalInput {
        speed_m_s: 0.0,
        desired_m_s: si_speed(profile.desired_speed_mm_s().min(speed_limit_mm_s)),
        leader_m: leader_gap_m(Some(gap_mm)),
        leader_speed_m_s: 0.0,
        min_gap_m: si_meters(min_gap_mm),
        time_headway: profile.time_headway(),
        max_accel: profile.max_accel(),
        comfort_decel: profile.comfort_decel(),
        emergency_decel: profile.emergency_decel(),
        delta_s,
    });
    let Some((_, proposed_m_s)) = proposal else {
        return false;
    };
    let room_m = safe_room_meters(follower_safe_room_um(gap_mm, min_gap_mm, carry_um));
    let next_m_s = proposed_m_s
        .min(laneflow_motion_kernel::safe_speed(
            0.0,
            profile.emergency_decel(),
            delta_s,
            room_m,
        ))
        .max(0.0);
    let travel_m = (next_m_s * 0.5 * delta_s).min(si_meters(room_mm));
    quantize_mm(true, next_m_s) == Some(0) && quantize_um(true, travel_m) == Some(0)
}

/// vehicle-following §10.2 跟车可行：按已提交速度与档位的精确值比较停车界。
pub(crate) fn follower_feasible(speed_mm_s: u32, emergency: f32, room_um: u64) -> bool {
    emergency.is_finite()
        && emergency > 0.0
        && laneflow_motion_kernel::stop_distance_um(speed_mm_s, emergency) <= room_um
}

/// 整数停车界转为运动内核读取的米值，按 `SAFE_SPEED_SHRINK` 向安全方向收缩。
pub(super) fn safe_room_meters(room_um: u64) -> f32 {
    (room_um as f64 / 1_000_000.0 * f64::from(laneflow_motion_kernel::SAFE_SPEED_SHRINK)) as f32
}

/// 行程 SI 米到微米：默认 ties-even，跟车安全量化路径向零取整（整数几何 §5）。
pub(super) fn quantize_um(toward_zero: bool, meters: f32) -> Option<u64> {
    if toward_zero {
        floor_um(f64::from(meters))
    } else {
        round_um(f64::from(meters))
    }
}

/// 速度 SI 到 mm/s：默认 ties-even，跟车安全量化路径向零取整（整数几何 §5）。
pub(super) fn quantize_mm(toward_zero: bool, speed_m_s: f32) -> Option<u32> {
    if toward_zero {
        floor_mm(f64::from(speed_m_s))
    } else {
        round_mm(f64::from(speed_m_s))
    }
}

pub(super) fn leader_gap_m(gap: Option<i64>) -> Option<f32> {
    gap.map(|gap| if gap <= 0 { 0.0 } else { gap as f32 / 1_000.0 })
}

/// #1500：按 [`si_comfort_travel`] 与运动内核同式的步骤，重算停止归约中的
/// 各项数值并记录；只读，不参与求值。
#[cfg(feature = "motion-trace")]
pub(super) fn trace_motion(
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

pub(super) fn si_comfort_travel(
    basis: &MotionInputs,
    signal_stop: Option<BoundedDistance>,
    compiled: &CompiledRoute,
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
    let speed_drops = SpeedDropCursor {
        compiled,
        cursor,
        progress_mm,
        first: basis.speed_drop_first,
    };
    next_speed = constrain_upcoming_speed_limits(
        speed,
        next_speed,
        delta_s,
        speed_drops,
        basis.comfort_decel,
        basis.emergency_decel,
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
    travel = clamp_travel_to_speed_down_boundary(travel, speed, next_speed, delta_s, speed_drops)?;
    Some((travel.max(0.0), next_speed.max(0.0)))
}

/// L=0 停止目标级联（与运动内核 `cap_next_speed_for_stop_target` 同式）：
/// 舒适 → 紧急 → 具名投影；两域皆空时保持档位下界推进，位移由硬空间收到目标，线上速度交耗尽层按主导源分档。
pub(super) fn motion_stop_target_cap(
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
pub(super) fn motion_stop_aware_travel(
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

pub(super) fn clamp_si_travel(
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

pub(super) fn iidm_step(input: &laneflow_motion_kernel::ProposalInput) -> Option<(f32, f32)> {
    laneflow_motion_kernel::raw_proposal(input)
}

/// `first` 为游标所在边的（边长, 限速），已由编译行取得；后续边仍按边表读取。
pub(super) fn speed_limit_path_envelope_from(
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

/// 路线上限速下降转换的查找位置：编译路线、游标、游标边内进度与首个待查下降行。
#[derive(Clone, Copy)]
pub(super) struct SpeedDropCursor<'a> {
    pub(super) compiled: &'a CompiledRoute,
    pub(super) cursor: usize,
    pub(super) progress_mm: u32,
    pub(super) first: usize,
}

/// 本世界限速下降转换。不扫剩余边；限速值写在 drop 列，与共享静态路网边热列同形。
pub(super) fn constrain_upcoming_speed_limits(
    current_speed: f32,
    mut next_speed: f32,
    delta_s: f32,
    speed_drops: SpeedDropCursor<'_>,
    comfort: f32,
    emergency: f32,
) -> Option<f32> {
    let SpeedDropCursor {
        compiled,
        cursor,
        progress_mm,
        first,
    } = speed_drops;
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
pub(super) fn speed_drop_window_upper(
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
pub(super) fn motion_preview_window_mm(inputs: &MotionInputs, delta_s: f32) -> u64 {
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

pub(super) fn cap_next_speed_for_limit(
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

pub(super) fn clamp_travel_to_speed_down_boundary(
    mut travel: f32,
    current_speed: f32,
    next_speed: f32,
    delta_s: f32,
    speed_drops: SpeedDropCursor<'_>,
) -> Option<f32> {
    let SpeedDropCursor {
        compiled,
        cursor,
        progress_mm,
        first,
    } = speed_drops;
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

pub(super) fn apply_travel_mm(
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
