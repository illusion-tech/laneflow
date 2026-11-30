use super::state::{ConflictAcquireError, ConflictResourceNoGrant};
#[cfg(test)]
use super::*;
use laneflow_static_contract::LaneEdgeOrdinal;

/// 下游物理 claim 的规范半开区间。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DownstreamInterval {
    pub(super) edge: LaneEdgeOrdinal,
    pub(super) start_mm: u32,
    pub(super) end_mm: u32,
}

/// Route occurrence 上带微米余数的规范位置，用于 mandatory downstream proof。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DownstreamRoutePoint {
    pub(super) route_edge_index: u32,
    pub(super) progress_mm: u32,
    pub(super) carry_um: u16,
}

/// downstream claim 的已验证派生计划。
///
/// `raw_interval_capacity` 是合并重复物理边之前的 route occurrence 数。持久化与
/// cutover 调用方先通过各自的资源预算入口预留该容量，再调用无分配填充入口，
/// 从而不让共享语义 helper 隐式改变错误轴。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DownstreamClaimPlan {
    pub(super) gate_crossed_side: DownstreamRoutePoint,
    pub(super) target: DownstreamRoutePoint,
    pub(super) raw_interval_capacity: usize,
}

impl DownstreamClaimPlan {
    /// 在已证明的单车下界上恢复历史授权终点；非末边的边尾须写作下边零点。
    pub(crate) fn with_authorized_target(
        self,
        route_edges: &[LaneEdgeOrdinal],
        edge_lengths_mm: &[u32],
        next_gate_hop: Option<u32>,
        target: DownstreamRoutePoint,
    ) -> Result<Self, ConflictAcquireError> {
        let index = target.route_edge_index as usize;
        let length = route_edges
            .get(index)
            .and_then(|edge| edge_lengths_mm.get(edge.index()))
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        if target < self.target
            || target.progress_mm > *length
            || (target.progress_mm == *length && index + 1 < route_edges.len())
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        if let Some(hop) = next_gate_hop {
            let crossed = hop
                .checked_add(1)
                .ok_or(ConflictAcquireError::InvalidBundle)?;
            if (target.route_edge_index, target.progress_mm) > (crossed, 0) {
                return Err(ConflictAcquireError::InvalidBundle);
            }
        }
        downstream_claim_plan(self.gate_crossed_side, target)
    }

    /// 返回合并重复物理边之前的 route occurrence 数，供调用方预留容量。
    #[must_use]
    pub(crate) const fn raw_interval_capacity(self) -> usize {
        self.raw_interval_capacity
    }

    /// 返回 downstream claim 的终点位置。
    pub(crate) const fn target(self) -> DownstreamRoutePoint {
        self.target
    }
}

impl DownstreamRoutePoint {
    /// 同一对应 Gate 下的相对出现坐标；调用方另行证明所经物理边逐项相同。
    pub(crate) fn rebase(self, source_hop: u32, target_hop: u32) -> Option<Self> {
        let offset = self.route_edge_index.checked_sub(source_hop)?;
        Self::new(
            target_hop.checked_add(offset)?,
            self.progress_mm,
            self.carry_um,
        )
    }

    /// 构造带微米余数的路线点；`carry_um` 达到 1000 时返回 `None`（须先归一进位）。
    pub(crate) const fn new(
        route_edge_index: u32,
        progress_mm: u32,
        carry_um: u16,
    ) -> Option<Self> {
        if carry_um >= 1_000 {
            return None;
        }
        Some(Self {
            route_edge_index,
            progress_mm,
            carry_um,
        })
    }

    /// 返回路线边下标。
    #[must_use]
    pub const fn route_edge_index(self) -> u32 {
        self.route_edge_index
    }
    /// 返回边上进度（毫米）。
    #[must_use]
    pub const fn progress_mm(self) -> u32 {
        self.progress_mm
    }
    /// 返回毫米以下的微米余数。
    #[must_use]
    pub const fn carry_um(self) -> u16 {
        self.carry_um
    }
}

/// 从 Gate crossed side 到“最远 passage clearance + 实际车长”的物理 claim。
///
/// `storage_upper_bound` 已由 leader、next Gate、RouteEnd、ParkingStop 与 Waiting hard
/// boundary 取最小值。目标位于整数毫米上，存储上界向下取整即可精确判断是否达到。
#[cfg(test)]
pub(crate) fn prove_downstream_clearance(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    gate_crossed_side: DownstreamRoutePoint,
    farthest_clearance: DownstreamRoutePoint,
    vehicle_length_mm: u32,
    storage_upper_bound: DownstreamRoutePoint,
    output: &mut Vec<DownstreamInterval>,
) -> Result<(), ConflictAcquireError> {
    let target = downstream_claim_target(
        route_edges,
        edge_lengths_mm,
        farthest_clearance,
        vehicle_length_mm,
    )?;
    if (
        storage_upper_bound.route_edge_index,
        storage_upper_bound.progress_mm,
    ) < (target.route_edge_index, target.progress_mm)
    {
        return Err(ConflictAcquireError::NoGrant(
            ConflictResourceNoGrant::DownstreamStorageBoundary,
        ));
    }
    derive_downstream_claims(
        route_edges,
        edge_lengths_mm,
        gate_crossed_side,
        target,
        output,
    )
}

/// 从 reservation 级路线证明重建 mandatory downstream 物理资源并集。
///
/// 输出只包含 `(physical edge, start, end)`；循环路线中同一物理边的重叠
/// occurrence 会合并。持久化与切换必须重新调用本函数并精确比较结果，不能
/// 为合并后的物理区间虚构单一来源 occurrence。
#[cfg(test)]
pub(crate) fn derive_downstream_claims(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    gate_crossed_side: DownstreamRoutePoint,
    target: DownstreamRoutePoint,
    output: &mut Vec<DownstreamInterval>,
) -> Result<(), ConflictAcquireError> {
    let plan = downstream_claim_plan(gate_crossed_side, target)?;
    reserve_for_len(output, plan.raw_interval_capacity)?;
    derive_downstream_claims_from_plan(route_edges, edge_lengths_mm, plan, output)
}

/// 校验起终点并生成已验证的派生计划；carry 未归一或顺序倒置时失败关闭。
pub(crate) fn downstream_claim_plan(
    gate_crossed_side: DownstreamRoutePoint,
    target: DownstreamRoutePoint,
) -> Result<DownstreamClaimPlan, ConflictAcquireError> {
    if gate_crossed_side.carry_um != 0 || target.carry_um != 0 {
        return Err(ConflictAcquireError::InvalidBundle);
    }
    if gate_crossed_side > target {
        return Err(ConflictAcquireError::InvalidBundle);
    }
    let start_index = usize::try_from(gate_crossed_side.route_edge_index)
        .map_err(|_| ConflictAcquireError::InvalidBundle)?;
    let target_index = usize::try_from(target.route_edge_index)
        .map_err(|_| ConflictAcquireError::InvalidBundle)?;
    let required = target_index
        .checked_sub(start_index)
        .and_then(|value| value.checked_add(1))
        .ok_or(ConflictAcquireError::InvalidBundle)?;
    Ok(DownstreamClaimPlan {
        gate_crossed_side,
        target,
        raw_interval_capacity: required,
    })
}

/// 使用调用方已经显式预留的 scratch 填充物理区间并集。
pub(crate) fn derive_downstream_claims_from_plan(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    plan: DownstreamClaimPlan,
    output: &mut Vec<DownstreamInterval>,
) -> Result<(), ConflictAcquireError> {
    if output.capacity() < plan.raw_interval_capacity {
        return Err(ConflictAcquireError::Capacity);
    }
    output.clear();
    visit_downstream_intervals(route_edges, edge_lengths_mm, plan, |interval| {
        output.push(interval)
    })?;
    output.sort_unstable();
    let mut write_index = 0;
    for read_index in 0..output.len() {
        let interval = output[read_index];
        if write_index != 0
            && output[write_index - 1].edge == interval.edge
            && interval.start_mm <= output[write_index - 1].end_mm
        {
            output[write_index - 1].end_mm = output[write_index - 1].end_mm.max(interval.end_mm);
        } else {
            output[write_index] = interval;
            write_index += 1;
        }
    }
    output.truncate(write_index);
    Ok(())
}

pub(in crate::kernel) fn visit_downstream_intervals(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    plan: DownstreamClaimPlan,
    mut visit: impl FnMut(DownstreamInterval),
) -> Result<(), ConflictAcquireError> {
    let gate_crossed_side = plan.gate_crossed_side;
    let target = plan.target;
    let start_index = usize::try_from(gate_crossed_side.route_edge_index)
        .map_err(|_| ConflictAcquireError::InvalidBundle)?;
    let target_index = usize::try_from(target.route_edge_index)
        .map_err(|_| ConflictAcquireError::InvalidBundle)?;
    for index in start_index..=target_index {
        let edge = *route_edges
            .get(index)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let length = *edge_lengths_mm
            .get(edge.index())
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let start = if index == start_index {
            gate_crossed_side.progress_mm
        } else {
            0
        };
        let end = if index == target_index {
            target.progress_mm
        } else {
            length
        };
        if start > length || end > length || start > end {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        if let Some(interval) = DownstreamInterval::new(edge, start, end) {
            visit(interval);
        }
    }
    Ok(())
}

/// 由最远 passage clearance 加实际车长推出 claim 终点；越出路线时按存储边界拒绝。
pub(crate) fn downstream_claim_target(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    farthest_clearance: DownstreamRoutePoint,
    vehicle_length_mm: u32,
) -> Result<DownstreamRoutePoint, ConflictAcquireError> {
    if farthest_clearance.carry_um != 0 {
        return Err(ConflictAcquireError::InvalidBundle);
    }
    advance_route_point(
        route_edges,
        edge_lengths_mm,
        farthest_clearance,
        vehicle_length_mm,
    )
    .ok_or(ConflictAcquireError::NoGrant(
        ConflictResourceNoGrant::DownstreamStorageBoundary,
    ))
}

pub(super) fn advance_route_point(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    mut point: DownstreamRoutePoint,
    mut distance_mm: u32,
) -> Option<DownstreamRoutePoint> {
    if point.carry_um != 0 {
        return None;
    }
    let mut index = usize::try_from(point.route_edge_index).ok()?;
    loop {
        let edge = *route_edges.get(index)?;
        let length = *edge_lengths_mm.get(edge.index())?;
        if point.progress_mm > length {
            return None;
        }
        let available = length - point.progress_mm;
        if distance_mm < available || (distance_mm == available && index + 1 == route_edges.len()) {
            point.progress_mm = point.progress_mm.checked_add(distance_mm)?;
            return Some(point);
        }
        distance_mm -= available;
        index = index.checked_add(1)?;
        route_edges.get(index)?;
        point.route_edge_index = u32::try_from(index).ok()?;
        point.progress_mm = 0;
        if distance_mm == 0 {
            return Some(point);
        }
    }
}

impl DownstreamInterval {
    /// 构造半开区间；`start_mm >= end_mm` 时返回 `None`。
    pub(crate) const fn new(edge: LaneEdgeOrdinal, start_mm: u32, end_mm: u32) -> Option<Self> {
        if start_mm >= end_mm {
            return None;
        }
        Some(Self {
            edge,
            start_mm,
            end_mm,
        })
    }

    /// 返回区间所在的 LaneEdge ordinal。
    #[must_use]
    pub const fn edge(self) -> LaneEdgeOrdinal {
        self.edge
    }
    /// 返回区间起点（毫米）。
    #[must_use]
    pub const fn start_mm(self) -> u32 {
        self.start_mm
    }
    /// 返回区间终点（毫米，开区间端点）。
    #[must_use]
    pub const fn end_mm(self) -> u32 {
        self.end_mm
    }
}
