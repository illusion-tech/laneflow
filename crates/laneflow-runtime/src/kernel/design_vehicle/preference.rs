//! 只影响一次候选展示。注册和显式绑定不读展示偏好。

use laneflow_static_contract::{GateProhibition, VehicleProfileOrdinal};

use crate::kernel::handoff::HandoffRouteRef;
use crate::kernel::tables::{CompiledRoute, ConflictCapabilityOptions, ManeuverOccurrence};
use crate::{ReserveParkingTarget, RouteHandle, RouteHandoffTrial, TrafficWorld, VehicleStatus};

/// 路线候选展示偏好。只收到类别或尺寸时，保留全部合法候选。
#[derive(Clone, Copy, Debug, Default)]
pub enum RouteDisplayPreference<'a> {
    /// 显示全部合法走法。
    #[default]
    ShowAll,
    /// 仅当同一进出口的普通走法通过完整静态绑定时，隐藏这一次借道候选。
    PreferOrdinary {
        /// 本世界的实际车型。
        profile: VehicleProfileOrdinal,
        /// 原候选上的停车请求。没有停车任务才传空。
        parking: Option<ReserveParkingTarget>,
        /// 依照登记顺序给出每一处横移试算，缺少任一项均保留借道候选。
        handoffs: &'a [RouteHandoffTrial],
    },
}

impl TrafficWorld {
    /// 两个句柄均指向本世界已登记的完整路线。`entry` 是这次机动进口边的路线下标。
    /// 只有该次机动改变、替换后从路线起点通过全套静态检查时，才可隐藏借道候选。
    /// 无法定位、缺少证据或候选有误时保留。按绑定策略核对每道门的永久禁令，
    /// 灯色、当前排队与泊位占用不参与选择。
    /// 此查询不会修改路线，显式指定任一候选仍按其自身约束绑定。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic。
    #[must_use]
    pub fn can_hide_borrowed_route(
        &self,
        borrowed: RouteHandle,
        ordinary: RouteHandle,
        entry: u32,
        preference: RouteDisplayPreference<'_>,
    ) -> bool {
        self.execution.assert_usable();
        let RouteDisplayPreference::PreferOrdinary {
            profile,
            parking,
            handoffs,
        } = preference
        else {
            return false;
        };
        let state = &self.state;
        if handoffs.iter().any(|trial| {
            state.binding.profiles.profile_set().ordinal(trial.profile) != Some(profile)
        }) {
            return false;
        }
        let (Some(old), Some(new), Some(profile)) = (
            state.compiled_route(borrowed),
            state.compiled_route(ordinary),
            state.binding.profiles.get(profile),
        ) else {
            return false;
        };
        let Some((a, b)) = same_occurrence(old, new, entry) else {
            return false;
        };
        if state.binding.borrowed_steering(a.path).is_none()
            || state.binding.borrowed_steering(b.path).is_some()
        {
            return false;
        }
        // 连通、完整机动匹配及登记窗口由编译路线保证。替换会移动上游门的下游
        // 边界，因此不能只查被替换的那一段，也不能从进口开始截去前缀。
        let policy = state.binding.policy_binding.policy(&state.binding.revision);
        if state.route_suffix_denied(ordinary, profile.class(), 0)
            || new.gate_hops.iter().any(|&hop| {
                new.hop_gate[hop as usize]
                    .and_then(|gate| policy?.gate(gate, profile.class()))
                    .is_none_or(|row| row.prohibition() == GateProhibition::Always)
            })
            || state
                .check_route_design(ordinary, profile, 0, 0, 0, 0, VehicleStatus::Active, None)
                .is_err()
            || state
                .validate_waiting_bootstrap(ordinary, 0, profile.length_mm())
                .is_err()
            || state
                .check_active_conflict_capability_with_options(
                    ordinary,
                    0,
                    0,
                    0,
                    profile,
                    ConflictCapabilityOptions::default(),
                )
                .is_err()
        {
            return false;
        }
        let stop = if let Some(request) = parking {
            let Some(at) = request
                .entry_route_occurrence()
                .checked_sub(a.exit_route_edge_index)
                .and_then(|suffix| b.exit_route_edge_index.checked_add(suffix))
            else {
                return false;
            };
            let Some(stop) =
                state.candidate_parking_stop(ordinary, request, at, profile.length_mm())
            else {
                return false;
            };
            Some(stop)
        } else {
            None
        };
        HandoffRouteRef::proves_replacement(&state.binding.revision, new, profile, handoffs, stop)
    }
}

fn same_occurrence(
    old: &CompiledRoute,
    new: &CompiledRoute,
    entry: u32,
) -> Option<(ManeuverOccurrence, ManeuverOccurrence)> {
    let at = |route: &CompiledRoute| {
        route
            .maneuvers
            .iter()
            .find(|m| m.entry_route_edge_index == entry)
            .copied()
    };
    let (a, b) = (at(old)?, at(new)?);
    if old.edges.get(..=entry as usize)? != new.edges.get(..=entry as usize)?
        || old.edges.get(a.exit_route_edge_index as usize..)?
            != new.edges.get(b.exit_route_edge_index as usize..)?
        || old.handoff_windows().len() != new.handoff_windows().len()
    {
        return None;
    }
    for ((i, x), (j, y)) in old.handoff_windows().iter().zip(new.handoff_windows()) {
        let matching_position = if *i < entry {
            i == j
        } else {
            i.checked_sub(a.exit_route_edge_index)? == j.checked_sub(b.exit_route_edge_index)?
        };
        if x != y || !matching_position {
            return None;
        }
    }
    Some((a, b))
}
