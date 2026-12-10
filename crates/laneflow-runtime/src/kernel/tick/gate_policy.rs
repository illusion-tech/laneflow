use super::kinematics::MotionReach;
use crate::kernel::tables::{CompiledRoute, distance_to_occurrence_start};
use laneflow_static_contract::VehicleProfileOrdinal;
use laneflow_static_network::BoundedDistance;

/// 同一时刻的信号组灯色与该时刻本身；按相位解释据此求相位，保证与灯色一致。
#[derive(Clone, Copy)]
pub(crate) struct SignalFrame<'a> {
    pub(crate) aspects: &'a [laneflow_static_contract::SignalAspect],
    pub(crate) time_ms: u64,
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 沿实际有门的 hop 找这一拍够得到的最近拒绝门，含没有信号组的门。
    ///
    /// 距离算到该 hop 的边末，与 `apply_travel_mm` 停住的位置相同。超出本拍上界就停，
    /// 更远的门留到后面的拍。`start` 为第一个不早于游标的 `gate_hops` 下标，
    /// 由编译行给出。
    pub(super) fn restrictive_gate_stop_from(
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
        self.gate_policy_decision_with_signals(gate, profile, self.committed_signals())
    }

    /// 已提交时刻的信号视图。
    pub(crate) fn committed_signals(self) -> SignalFrame<'a> {
        SignalFrame {
            aspects: &self.committed.signal_aspects,
            time_ms: self.committed.time_ms,
        }
    }

    /// 本拍定稿时下一提交时刻的信号视图；已提交时刻在定稿后才前进。
    pub(crate) fn next_signals(
        self,
        aspects: &'a [laneflow_static_contract::SignalAspect],
    ) -> SignalFrame<'a> {
        SignalFrame {
            aspects,
            time_ms: self
                .committed
                .time_ms
                .saturating_add(self.binding.config.fixed_delta_time_ms()),
        }
    }

    /// 按调用方给定的信号时刻求值机动门的策略决定；未知门、未知配置或无适用规则失败关闭为 `DenyAndStop`。
    pub(crate) fn gate_policy_decision_with_signals(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
        signals: SignalFrame<'_>,
    ) -> crate::GatePolicyDecision {
        let Some((rule, signal_group)) = self.gate_rule_and_group(gate, profile) else {
            return crate::GatePolicyDecision::DenyAndStop;
        };
        let aspect = signal_group.and_then(|group| signals.aspects.get(group.index()).copied());
        let Some(interpretation) =
            self.gate_interpretation_at_time(rule, signal_group, signals.time_ms)
        else {
            return crate::GatePolicyDecision::DenyAndStop;
        };
        crate::kernel::conflict::interpret_gate_policy(
            rule,
            interpretation,
            signal_group.is_some(),
            aspect,
        )
        .unwrap_or(crate::GatePolicyDecision::DenyAndStop)
    }

    /// 门规则在 `time_ms` 的有效解释；只有 `PhasedGroup` 需要求信号组所属控制器的
    /// 相位位置，其余解释原样返回。无法求得相位时为 `None`，调用方失败关闭。
    pub(crate) fn gate_interpretation_at_time(
        self,
        rule: laneflow_static_network::ResolvedGatePolicy,
        signal_group: Option<laneflow_static_contract::SignalGroupOrdinal>,
        time_ms: u64,
    ) -> Option<laneflow_static_contract::GateInterpretation> {
        if rule.interpretation() != laneflow_static_contract::GateInterpretation::PhasedGroup {
            return Some(rule.interpretation());
        }
        let relations = self.binding.revision.traffic().relations();
        let controller = relations.signal_group(signal_group?)?.controller();
        let view = relations.signal_controller(controller)?;
        let position = crate::kernel::world::controller_phase_index(relations, view, time_ms)?;
        self.policy()?.gate_interpretation_at(rule, position)
    }

    /// 门规则在信号组所属控制器的第 `phase_position` 个相位的有效解释。
    pub(crate) fn gate_interpretation_at_phase(
        self,
        rule: laneflow_static_network::ResolvedGatePolicy,
        phase_position: usize,
    ) -> Option<laneflow_static_contract::GateInterpretation> {
        if rule.interpretation() != laneflow_static_contract::GateInterpretation::PhasedGroup {
            return Some(rule.interpretation());
        }
        self.policy()?.gate_interpretation_at(rule, phase_position)
    }

    /// 门规则与本门信号组；未知门、未知配置或无适用规则为 `None`，调用方
    /// 失败关闭。
    pub(super) fn gate_rule_and_group(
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
    pub(super) fn gate_decision_with_aspect(
        self,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        profile: VehicleProfileOrdinal,
    ) -> crate::GatePolicyDecision {
        let Some((rule, signal_group)) = self.gate_rule_and_group(gate, profile) else {
            return crate::GatePolicyDecision::DenyAndStop;
        };
        // 黄灯相位按相位保护表沿用向前最近绿灯的等级。
        let Some(interpretation) =
            self.gate_interpretation_at_time(rule, signal_group, self.committed.time_ms)
        else {
            return crate::GatePolicyDecision::DenyAndStop;
        };
        crate::kernel::conflict::interpret_gate_policy(
            rule,
            interpretation,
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
