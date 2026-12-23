#[cfg(test)]
use super::*;
use crate::{RouteHandle, VehicleHandle};
use core::cmp::Ordering;
use laneflow_static_contract::{
    ConflictZoneId, ConflictZoneOrdinal, GateInterpretation, GateProhibition, ParticipantStreamId,
    ParticipantStreamOrdinal, SignalAspect,
};
use laneflow_static_network::ResolvedGatePolicy;

/// 静态 passage cell 的规范地址；同一流中的 owner-local 下标不会跨流解释。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConflictPassageAddress {
    pub(super) zone: ConflictZoneOrdinal,
    pub(super) stream: ParticipantStreamOrdinal,
    pub(super) passage_local_index: u32,
}

impl ConflictPassageAddress {
    /// 由冲突区、参与者流与流内 passage 下标构造规范地址。
    pub(crate) const fn new(
        zone: ConflictZoneOrdinal,
        stream: ParticipantStreamOrdinal,
        passage_local_index: u32,
    ) -> Self {
        Self {
            zone,
            stream,
            passage_local_index,
        }
    }

    /// 返回地址所属的 ConflictZone ordinal。
    #[must_use]
    pub const fn zone(self) -> ConflictZoneOrdinal {
        self.zone
    }

    /// 返回地址所属的 ParticipantStream ordinal。
    #[must_use]
    pub const fn stream(self) -> ParticipantStreamOrdinal {
        self.stream
    }

    /// 返回流内的 owner-local passage 下标。
    #[must_use]
    pub const fn passage_local_index(self) -> u32 {
        self.passage_local_index
    }
}

/// 可持久化、可跨修订重绑定的冲突通行段定位值。
///
/// 同一 `(ParticipantStream, ConflictZone)` 在受检 LFCA 中至多对应一条 passage；
/// Runtime ordinal/local index 不进入该值。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictPassageLocator {
    pub(super) participant_stream_stable_id: ParticipantStreamId,
    pub(super) conflict_zone_stable_id: ConflictZoneId,
}

impl ConflictPassageLocator {
    /// 由参与者流与冲突区的稳定 ID 构造持久定位值。
    pub(crate) const fn new(
        participant_stream_stable_id: ParticipantStreamId,
        conflict_zone_stable_id: ConflictZoneId,
    ) -> Self {
        Self {
            participant_stream_stable_id,
            conflict_zone_stable_id,
        }
    }

    /// 返回参与者流的稳定 ID。
    #[must_use]
    pub const fn participant_stream_stable_id(self) -> ParticipantStreamId {
        self.participant_stream_stable_id
    }

    /// 返回冲突区的稳定 ID。
    #[must_use]
    pub const fn conflict_zone_stable_id(self) -> ConflictZoneId {
        self.conflict_zone_stable_id
    }
}

/// 动态 Route 中一次 passage occurrence 的精确运行时定位信息。
///
/// `conflict_occurrence_index` 区分循环路线中稳定 locator 相同的重复出现记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictPassageOccurrenceLocator {
    pub(super) route: RouteHandle,
    pub(super) maneuver_occurrence_index: u32,
    pub(super) admission_gate_hop: u32,
    pub(super) conflict_occurrence_index: u32,
    pub(super) address: ConflictPassageAddress,
    pub(super) stable_locator: ConflictPassageLocator,
}

impl ConflictPassageOccurrenceLocator {
    /// 组装动态 Route 中一次 passage occurrence 的完整运行时定位。
    pub(crate) const fn new(
        route: RouteHandle,
        maneuver_occurrence_index: u32,
        admission_gate_hop: u32,
        conflict_occurrence_index: u32,
        address: ConflictPassageAddress,
        stable_locator: ConflictPassageLocator,
    ) -> Self {
        Self {
            route,
            maneuver_occurrence_index,
            admission_gate_hop,
            conflict_occurrence_index,
            address,
            stable_locator,
        }
    }

    /// 返回所属的 Route 句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }

    /// 返回机动出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }

    /// 返回准入 Gate 的 hop 下标。
    #[must_use]
    pub const fn admission_gate_hop(self) -> u32 {
        self.admission_gate_hop
    }

    /// 返回冲突出现记录下标；区分循环路线中同一稳定 locator 的重复出现记录。
    #[must_use]
    pub const fn conflict_occurrence_index(self) -> u32 {
        self.conflict_occurrence_index
    }

    /// 回指共享静态路网中的规范 passage 地址。
    #[must_use]
    pub const fn address(self) -> ConflictPassageAddress {
        self.address
    }

    /// 返回可持久化、可跨修订重绑定的稳定定位值。
    #[must_use]
    pub const fn stable_locator(self) -> ConflictPassageLocator {
        self.stable_locator
    }
}

/// 策略解释后、进入资源仲裁前的候选类型；既无等待区入口也无冲突通行段的
/// 候选不经仲裁、直接映射为 NotRequired，且仅当 finalized 运动确实过门时发布。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateCandidateKind {
    /// 受保护候选：信号绿灯给出专用路权，候选排序中优先于许可候选。
    Protected,
    /// 许可候选：绿灯（或圆灯红灯的有条件解释）放行，让行义务由资源仲裁处理。
    Permissive,
    /// 无信号绑定的无控制候选。
    Uncontrolled,
}

/// 门规则只生成 deny 或候选，不直接授予通行权。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GatePolicyDecision {
    /// 门规则拒绝：车辆必须在该 Gate 前停车。
    DenyAndStop,
    /// 门规则放行为候选，进入组合资源仲裁。
    Candidate(GateCandidateKind),
}

/// 按受检 gate rule 解释当前灯态。错误 binding 失败关闭。
///
/// `interpretation` 是该门在灯态同一时刻的有效解释：`PhasedGroup` 须先按相位位置
/// 换算为受保护或许可组解释；未换算的 `PhasedGroup` 失败关闭。
pub(crate) fn interpret_gate_policy(
    rule: ResolvedGatePolicy,
    interpretation: GateInterpretation,
    signal_bound: bool,
    aspect: Option<SignalAspect>,
) -> Option<GatePolicyDecision> {
    interpret_gate_declaration(interpretation, rule.prohibition(), signal_bound, aspect)
}

pub(super) fn interpret_gate_declaration(
    interpretation: GateInterpretation,
    prohibition: GateProhibition,
    signal_bound: bool,
    aspect: Option<SignalAspect>,
) -> Option<GatePolicyDecision> {
    if prohibition == GateProhibition::Always {
        return Some(GatePolicyDecision::DenyAndStop);
    }
    if (interpretation == GateInterpretation::Uncontrolled) == signal_bound
        || interpretation == GateInterpretation::PhasedGroup
    {
        return None;
    }
    if !signal_bound {
        if prohibition == GateProhibition::OnRed || aspect.is_some() {
            return None;
        }
        return Some(GatePolicyDecision::Candidate(
            GateCandidateKind::Uncontrolled,
        ));
    }
    let aspect = aspect?;
    if prohibition == GateProhibition::OnRed && aspect == SignalAspect::Red {
        return Some(GatePolicyDecision::DenyAndStop);
    }
    let candidate = match (interpretation, aspect) {
        (GateInterpretation::ProtectedGroup, SignalAspect::Green)
        | (GateInterpretation::DirectionalRightProtected, SignalAspect::Green) => {
            Some(GateCandidateKind::Protected)
        }
        (GateInterpretation::PermissiveGroup, SignalAspect::Green)
        | (GateInterpretation::DirectionalRightPermissive, SignalAspect::Green)
        | (GateInterpretation::CnCircularRightTurn, SignalAspect::Red | SignalAspect::Green) => {
            Some(GateCandidateKind::Permissive)
        }
        (GateInterpretation::Uncontrolled, _) => return None,
        _ => None,
    };
    Some(candidate.map_or(
        GatePolicyDecision::DenyAndStop,
        GatePolicyDecision::Candidate,
    ))
}

/// §6.3 的完整稳定候选键。presence 单独编码，合法整数不充当 absent sentinel。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictCandidateOrderKey {
    pub(super) kind: GateCandidateKind,
    pub(super) priority: Option<i32>,
    pub(super) first_eligible_tick: u64,
    pub(super) waiting_admission_sequence: Option<u64>,
    pub(super) vehicle_update_sequence: u32,
}

impl ConflictCandidateOrderKey {
    pub(crate) fn is_protected(self) -> bool {
        self.kind == GateCandidateKind::Protected
    }

    /// 构造 §6.3 稳定候选键；各 presence 由 `Option` 单独编码。
    pub(crate) const fn new(
        kind: GateCandidateKind,
        priority: Option<i32>,
        first_eligible_tick: u64,
        waiting_admission_sequence: Option<u64>,
        vehicle_update_sequence: u32,
    ) -> Self {
        Self {
            kind,
            priority,
            first_eligible_tick,
            waiting_admission_sequence,
            vehicle_update_sequence,
        }
    }

    pub(super) fn tuple(self) -> (u8, u8, core::cmp::Reverse<i32>, u64, u8, u64, u32) {
        (
            u8::from(self.kind != GateCandidateKind::Protected),
            u8::from(self.priority.is_none()),
            core::cmp::Reverse(self.priority.unwrap_or_default()),
            self.first_eligible_tick,
            u8::from(self.waiting_admission_sequence.is_none()),
            self.waiting_admission_sequence.unwrap_or_default(),
            self.vehicle_update_sequence,
        )
    }
}

impl ConflictCandidateOrderKey {
    /// 把（本键, `tail`）按字典序无损编码为两个 `u128`，整数比较与元组比较一致。
    pub(crate) fn packed(self, tail: u32) -> (u128, u128) {
        let (kind, no_priority, priority, first_eligible_tick, no_waiting, waiting, sequence) =
            self.tuple();
        // Reverse<i32> 升序即 i32 降序：翻转符号位得到保序的无符号值后再取反。
        let priority = !((priority.0 as u32) ^ 0x8000_0000);
        let high = (u128::from(kind) << 98)
            | (u128::from(no_priority) << 97)
            | (u128::from(priority) << 65)
            | (u128::from(first_eligible_tick) << 1)
            | u128::from(no_waiting);
        let low = (u128::from(waiting) << 64) | (u128::from(sequence) << 32) | u128::from(tail);
        (high, low)
    }
}

impl Ord for ConflictCandidateOrderKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.tuple().cmp(&other.tuple())
    }
}

impl PartialOrd for ConflictCandidateOrderKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 同一 Gate coverage 的实际规则优先级；声明/流遍历顺序不影响最小值。
#[cfg(test)]
pub(crate) fn coverage_min_priority(priorities: impl IntoIterator<Item = i32>) -> Option<i32> {
    priorities.into_iter().min()
}

/// 一辆车对一个 exact Gate occurrence 的首次资格时钟。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictEligibilityState {
    pub(super) locator: ConflictPassageOccurrenceLocator,
    pub(super) first_eligible_tick: u64,
}

impl ConflictEligibilityState {
    /// 返回该资格记录对应的 passage occurrence 定位。
    #[must_use]
    pub const fn locator(self) -> ConflictPassageOccurrenceLocator {
        self.locator
    }

    /// 返回首次取得资格的 tick。
    #[must_use]
    pub const fn first_eligible_tick(self) -> u64 {
        self.first_eligible_tick
    }

    /// 已存资格仍指向同一路线、同一入口和同一次出现时，沿用原来的首次时刻。
    pub(crate) fn tick_if_same_passage(
        self,
        route: crate::RouteHandle,
        hop: u32,
        occurrence_index: u32,
    ) -> Option<u64> {
        if self.locator.route == route
            && self.locator.admission_gate_hop == hop
            && self.locator.conflict_occurrence_index == occurrence_index
        {
            Some(self.first_eligible_tick)
        } else {
            None
        }
    }

    /// 按最新资格与 locator 更新首次资格时钟；失去资格时清除记录，occurrence 变化时重新计时。
    pub(crate) fn update(
        current: Option<Self>,
        locator: ConflictPassageOccurrenceLocator,
        eligible: bool,
        tick: u64,
    ) -> Option<Self> {
        if !eligible {
            return None;
        }
        Some(match current {
            Some(current) if current.locator == locator => current,
            Some(_) | None => Self {
                locator,
                first_eligible_tick: tick,
            },
        })
    }
}

/// 对一个 passage cell 的保守最早到达证明。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApproachEstimate {
    /// 证明计算失败，无法给出保守到达下界。
    Unprovable,
    /// 保守最早到达的相对耗时下界（毫秒，自当前接近状态起算、向下取整），
    /// 非绝对时刻。
    Finite(u64),
    /// 保守下界超出证明时窗，本时窗内不可到达。
    OutsideHorizon,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ApproachOwner {
    pub(super) vehicle: VehicleHandle,
    pub(super) vehicle_update_sequence: u32,
    pub(super) estimate: ApproachEstimate,
}

impl ApproachOwner {
    pub(super) fn rank(self) -> (u8, u64, u32) {
        match self.estimate {
            ApproachEstimate::Unprovable => (0, 0, self.vehicle_update_sequence),
            ApproachEstimate::Finite(ms) => (1, ms, self.vehicle_update_sequence),
            ApproachEstimate::OutsideHorizon => (2, 0, self.vehicle_update_sequence),
        }
    }
}

/// 每个静态 cell 只保留两个不同 owner，查询时可排除 subject 自身。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ApproachFrontierCell {
    pub(super) first: Option<ApproachOwner>,
    pub(super) second: Option<ApproachOwner>,
}

impl ApproachFrontierCell {
    /// 调用方必须先完成 owner-local current/upcoming/repeated 归约。
    pub(crate) fn insert_owner_reduced(
        &mut self,
        vehicle: VehicleHandle,
        vehicle_update_sequence: u32,
        estimate: ApproachEstimate,
    ) {
        if estimate == ApproachEstimate::OutsideHorizon {
            return;
        }
        let incoming = ApproachOwner {
            vehicle,
            vehicle_update_sequence,
            estimate,
        };
        let mut owners = [self.first, self.second, Some(incoming)];
        let mut reduced = [None, None, None];
        let mut len = 0;
        for owner in owners.iter_mut().filter_map(Option::take) {
            if let Some(index) =
                reduced[..len]
                    .iter()
                    .position(|current: &Option<ApproachOwner>| {
                        current.is_some_and(|current| current.vehicle == owner.vehicle)
                    })
            {
                let current = reduced[index].expect("matched owner exists");
                reduced[index] = Some(if owner.rank() < current.rank() {
                    owner
                } else {
                    current
                });
            } else {
                reduced[len] = Some(owner);
                len += 1;
            }
        }
        reduced[..len].sort_unstable_by_key(|owner| owner.expect("dense owners").rank());
        self.first = reduced.first().copied().flatten();
        self.second = reduced.get(1).copied().flatten();
    }

    /// 这个格子上是否已经留下至少一名车。
    #[cfg(any(test, feature = "placement-fixtures"))]
    pub(crate) fn occupied(self) -> bool {
        self.first.is_some()
    }

    /// 这个格子留下的两名车。没有第二名时后一格是空的。
    pub(crate) fn retained_owners(self) -> [Option<VehicleHandle>; 2] {
        [
            self.first.map(|owner| owner.vehicle),
            self.second.map(|owner| owner.vehicle),
        ]
    }

    /// 返回排除 subject 自身后的最优接近估计；无其他 owner 时视为 `OutsideHorizon`。
    pub(crate) fn value_excluding(self, subject: VehicleHandle) -> ApproachEstimate {
        self.first
            .filter(|owner| owner.vehicle != subject)
            .or_else(|| self.second.filter(|owner| owner.vehicle != subject))
            .map_or(ApproachEstimate::OutsideHorizon, |owner| owner.estimate)
    }
}

/// 单车 frontier 遍历内复用的 directed ETA 输入；不跨车辆或 tick 保留。
#[derive(Clone, Copy, Debug)]
pub(crate) struct PreparedApproachEta {
    pub(super) carry: f64,
    pub(super) speed: f64,
    pub(super) acceleration: f64,
    pub(super) reachable: f64,
    pub(super) speed_squared: f64,
    pub(super) twice_acceleration: f64,
}

impl PreparedApproachEta {
    pub(crate) fn new(
        carry_um: u16,
        speed_mm_s: u32,
        max_acceleration_m_s2: f32,
        proof_horizon_ms: u64,
    ) -> Option<Self> {
        #[cfg(test)]
        count_conflict_work(|counts| counts.eta_preparations += 1);
        if carry_um >= 1_000 || !max_acceleration_m_s2.is_finite() || max_acceleration_m_s2 < 0.0 {
            return None;
        }
        let carry = upper_div(f64::from(carry_um), 1_000.0)?;
        let speed = f64::from(speed_mm_s);
        let acceleration = upper_mul(f64::from(max_acceleration_m_s2), 1_000.0)?;
        let horizon_s = upper_div(proof_horizon_ms as f64, 1_000.0)?;
        let reachable = upper_add(
            upper_mul(speed, horizon_s)?,
            upper_mul(
                0.5,
                upper_mul(acceleration, upper_mul(horizon_s, horizon_s)?)?,
            )?,
        )?;
        // u32 速度、有限非负 f32 加速度及 u64 时长的这些乘积均在 f64
        // 有限范围内；提前求值不会遮蔽 distance == 0 的 Finite(0)。
        Some(Self {
            carry,
            speed,
            acceleration,
            reachable,
            speed_squared: upper_mul(speed, speed)?,
            twice_acceleration: upper_mul(2.0, acceleration)?,
        })
    }

    pub(crate) fn lower_bound(self, exact_distance_mm: u64) -> ApproachEstimate {
        #[cfg(test)]
        count_conflict_work(|counts| counts.eta_distance_evaluations += 1);
        let distance = exact_distance_mm as f64;
        if distance >= u64::MAX as f64 || distance as u64 != exact_distance_mm {
            return ApproachEstimate::Unprovable;
        }
        let calculated = (|| -> Option<ApproachEstimate> {
            let d_lower = lower_sub(distance, self.carry)?.max(0.0);
            if d_lower == 0.0 {
                return Some(ApproachEstimate::Finite(0));
            }
            if self.reachable < d_lower {
                return Some(ApproachEstimate::OutsideHorizon);
            }
            let eta_s = if self.acceleration > 0.0 {
                let radicand = upper_add(
                    self.speed_squared,
                    upper_mul(self.twice_acceleration, d_lower)?,
                )?;
                let denominator = upper_add(upper_sqrt(radicand)?, self.speed)?;
                lower_div(lower_mul(2.0, d_lower)?, denominator)?
            } else if self.speed > 0.0 {
                lower_div(d_lower, self.speed)?
            } else {
                return Some(ApproachEstimate::OutsideHorizon);
            };
            let millis = lower_mul(eta_s.max(0.0), 1_000.0)?;
            finite_approach_estimate(millis)
        })();
        calculated.unwrap_or(ApproachEstimate::Unprovable)
    }
}

/// 测试 oracle 的完整输入；不进入生产构建。
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ApproachEtaInput {
    pub(crate) exact_distance_mm: u64,
    pub(crate) carry_um: u16,
    pub(crate) speed_mm_s: u32,
    pub(crate) max_acceleration_m_s2: f32,
    pub(crate) proof_horizon_ms: u64,
}

#[cfg(test)]
pub(super) fn approach_eta_lower_bound(input: ApproachEtaInput) -> ApproachEstimate {
    PreparedApproachEta::new(
        input.carry_um,
        input.speed_mm_s,
        input.max_acceleration_m_s2,
        input.proof_horizon_ms,
    )
    .map_or(ApproachEstimate::Unprovable, |prepared| {
        prepared.lower_bound(input.exact_distance_mm)
    })
}

/// #676 等价 oracle：逐出现记录执行完整 directed 运算，不复用准备对象。
#[cfg(test)]
pub(super) fn reference_approach_eta_lower_bound(input: ApproachEtaInput) -> ApproachEstimate {
    if input.carry_um >= 1_000
        || !input.max_acceleration_m_s2.is_finite()
        || input.max_acceleration_m_s2 < 0.0
    {
        return ApproachEstimate::Unprovable;
    }
    let distance = input.exact_distance_mm as f64;
    if distance >= u64::MAX as f64 || distance as u64 != input.exact_distance_mm {
        return ApproachEstimate::Unprovable;
    }
    let calculated = (|| -> Option<ApproachEstimate> {
        let carry = upper_div(f64::from(input.carry_um), 1_000.0)?;
        let d_lower = lower_sub(distance, carry)?.max(0.0);
        if d_lower == 0.0 {
            return Some(ApproachEstimate::Finite(0));
        }
        let speed = f64::from(input.speed_mm_s);
        let acceleration = upper_mul(f64::from(input.max_acceleration_m_s2), 1_000.0)?;
        let horizon_s = upper_div(input.proof_horizon_ms as f64, 1_000.0)?;
        let reachable = upper_add(
            upper_mul(speed, horizon_s)?,
            upper_mul(
                0.5,
                upper_mul(acceleration, upper_mul(horizon_s, horizon_s)?)?,
            )?,
        )?;
        if reachable < d_lower {
            return Some(ApproachEstimate::OutsideHorizon);
        }
        let eta_s = if acceleration > 0.0 {
            let radicand = upper_add(
                upper_mul(speed, speed)?,
                upper_mul(upper_mul(2.0, acceleration)?, d_lower)?,
            )?;
            let denominator = upper_add(upper_sqrt(radicand)?, speed)?;
            lower_div(lower_mul(2.0, d_lower)?, denominator)?
        } else if speed > 0.0 {
            lower_div(d_lower, speed)?
        } else {
            return Some(ApproachEstimate::OutsideHorizon);
        };
        let millis = lower_mul(eta_s.max(0.0), 1_000.0)?;
        finite_approach_estimate(millis)
    })();
    calculated.unwrap_or(ApproachEstimate::Unprovable)
}

pub(super) fn finite_approach_estimate(millis: f64) -> Option<ApproachEstimate> {
    if !millis.is_finite() || millis < 0.0 || millis >= u64::MAX as f64 {
        return None;
    }
    Some(ApproachEstimate::Finite(millis.floor() as u64))
}

pub(super) fn lower_sub(left: f64, right: f64) -> Option<f64> {
    directed(left - right, false)
}
pub(super) fn lower_mul(left: f64, right: f64) -> Option<f64> {
    directed(left * right, false)
}
pub(super) fn lower_div(left: f64, right: f64) -> Option<f64> {
    if right <= 0.0 {
        return None;
    }
    directed(left / right, false)
}
pub(super) fn upper_add(left: f64, right: f64) -> Option<f64> {
    directed(left + right, true)
}
pub(super) fn upper_mul(left: f64, right: f64) -> Option<f64> {
    directed(left * right, true)
}
pub(super) fn upper_div(left: f64, right: f64) -> Option<f64> {
    if right <= 0.0 {
        return None;
    }
    directed(left / right, true)
}
pub(super) fn upper_sqrt(value: f64) -> Option<f64> {
    if value < 0.0 {
        return None;
    }
    directed(value.sqrt(), true)
}
pub(super) fn directed(value: f64, upper: bool) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    Some(if value == 0.0 {
        value
    } else if upper {
        value.next_up()
    } else {
        value.next_down()
    })
}

/// 已清空 cell 的滞后基准；切换保守基准与真实 clear 不混淆。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictLagReference {
    /// 无清空历史：该 cell 尚无可计的滞后基准。
    NoHistory,
    /// 真实清空发生的毫秒时刻。
    ActualClear(u64),
    /// cutover 提交时刻本身；作为滞后检查的保守起点，不声称真实清空事件。
    CutoverFloor(u64),
}

/// 间隙 normal outcome。lag 相等通过，lead 相等拒绝。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictGapOutcome {
    /// 间隙检查通过，允许 crossing。
    Accepted,
    /// 后随间隙不足：滞后基准（实际清空或切换保守起点 `CutoverFloor`）起算
    /// 的已逝时间小于 required lag。
    LagGap,
    /// 前导间隙不足：对方保守最早到达早于或等于 required lead（仅严格更晚
    /// 被接受）。
    LeadGap,
    /// 接近估计不可证明，保守拒绝 crossing。
    ApproachUnprovable,
}

/// exact yield-target cell 的完整检查结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictYieldOutcome {
    /// yield 目标 cell 检查通过。
    Accepted,
    /// yield 目标 cell 仍被其它车辆占用。
    Occupied,
    /// yield 目标 cell 的后随间隙不足。
    LagGap,
    /// yield 目标 cell 的前导间隙不足。
    LeadGap,
    /// yield 目标 cell 的接近估计不可证明。
    ApproachUnprovable,
}

/// 组合滞后基准与接近估计执行间隙检查；时钟无法相减等不可证明情形返回 `None`。
pub(crate) fn check_gap(
    now_ms: u64,
    reference: ConflictLagReference,
    required_lag_ms: u64,
    approach: ApproachEstimate,
    required_lead_ms: u64,
) -> Option<ConflictGapOutcome> {
    let reference = match reference {
        ConflictLagReference::NoHistory => None,
        ConflictLagReference::ActualClear(at) | ConflictLagReference::CutoverFloor(at) => Some(at),
    };
    if let Some(reference) = reference {
        let elapsed = now_ms.checked_sub(reference)?;
        if elapsed < required_lag_ms {
            return Some(ConflictGapOutcome::LagGap);
        }
    }
    Some(match approach {
        ApproachEstimate::OutsideHorizon => ConflictGapOutcome::Accepted,
        ApproachEstimate::Finite(ms) if ms > required_lead_ms => ConflictGapOutcome::Accepted,
        ApproachEstimate::Finite(_) => ConflictGapOutcome::LeadGap,
        ApproachEstimate::Unprovable => ConflictGapOutcome::ApproachUnprovable,
    })
}
