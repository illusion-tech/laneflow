use super::state::{ConflictAcquireError, ConflictResourceNoGrant};
#[cfg(test)]
use super::*;
use crate::kernel::tables::CompiledRoute;
use crate::kernel::vehicle_store::MotionPosition;
use laneflow_static_contract::LaneEdgeOrdinal;
use laneflow_static_network::{SharedTrafficNetwork, vehicle::HandoffBinding};

/// 前车恰好留足最小间距时允许通行，闭区间查询只需查到该点前 1 mm。
/// 最小间距为零时偏移为 -1，授权目标本身仍须落在有限距离内。
pub(in crate::kernel) fn leader_window_offset_mm(min_gap_mm: u32) -> i64 {
    i64::from(min_gap_mm) - 1
}

/// 下游物理 claim 的规范半开区间。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DownstreamInterval {
    pub(super) edge: LaneEdgeOrdinal,
    pub(super) start_mm: u32,
    pub(super) end_mm: u32,
    /// 授权终点之后并入声明的间距段。它本身就是间距，比较时不再向前扩展（联合设计 §6.6）。
    gap_span: bool,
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
    /// 在已证明的单车下界上恢复历史授权终点，不得越过 `next_bound_hop` 的边末；非末边的边尾须写作
    /// 下边零点。
    pub(crate) fn with_authorized_target(
        self,
        route_edges: &[LaneEdgeOrdinal],
        edge_lengths_mm: &[u32],
        next_bound_hop: Option<u32>,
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
        if let Some(hop) = next_bound_hop {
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

    /// 车头是否已到达这里；两者用同一条路线表示。
    pub(crate) fn reached_by(self, front: MotionPosition) -> bool {
        (front.route_edge_index, front.progress_mm) >= (self.route_edge_index, self.progress_mm)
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

/// 使用调用方已经显式预留的 scratch 填充物理区间并集，不含授权终点之后的间距段。
#[cfg(test)]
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
    merge_downstream_intervals(output);
    Ok(())
}

/// 规范化为按物理边排序、互不重叠的并集。
pub(in crate::kernel) fn merge_downstream_intervals(output: &mut Vec<DownstreamInterval>) {
    output.sort_unstable();
    let mut write_index = 0;
    for read_index in 0..output.len() {
        let interval = output[read_index];
        if write_index != 0
            && output[write_index - 1].edge == interval.edge
            && interval.start_mm <= output[write_index - 1].end_mm
        {
            let prior = &mut output[write_index - 1];
            if prior.gap_span == interval.gap_span {
                prior.end_mm = prior.end_mm.max(interval.end_mm);
            } else if prior.gap_span {
                // 循环路线再次经过已声明的边。声明从边的起点算起，连同其后的最小间距已盖住间距段。
                *prior = interval;
            }
        } else {
            output[write_index] = interval;
            write_index += 1;
        }
    }
    output.truncate(write_index);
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

/// 从 `from` 起沿路线向前 `gap_mm`，逐条给出经过的路线出现与边内区间。
///
/// 到路线终点或登记横移的源边末端为止（联合设计 §6.6）。`edge_at` 按路线下标取边。
pub(crate) fn visit_gap_ahead(
    traffic: &SharedTrafficNetwork,
    windows: &[(u32, HandoffBinding)],
    edge_at: impl Fn(usize) -> Option<LaneEdgeOrdinal>,
    from: DownstreamRoutePoint,
    gap_mm: u32,
    mut visit: impl FnMut(usize, LaneEdgeOrdinal, u32, u32),
) {
    let lengths = traffic.lane_lengths_millimetres();
    let ends_after = |index: usize| {
        windows
            .binary_search_by_key(&index, |(source, _)| *source as usize)
            .is_ok()
    };
    let mut index = from.route_edge_index as usize;
    let mut start = from.progress_mm;
    if start == 0 && index.checked_sub(1).is_some_and(ends_after) {
        return;
    }
    let mut left = gap_mm;
    while left > 0
        && let Some(edge) = edge_at(index)
        && let Some(length) = lengths.get(edge.index())
    {
        let take = left.min(length.saturating_sub(start));
        if take > 0 {
            visit(index, edge, start, start + take);
        }
        left -= take;
        if left == 0 || ends_after(index) {
            return;
        }
        index += 1;
        start = 0;
    }
}

/// 间距段中须并入声明的部分：`from` 之后进入的边，且车道图中另有来路（联合设计 §6.6）。
///
/// `from` 恰在接缝时，后一条边也算在此后进入。
pub(crate) fn visit_gap_span(
    traffic: &SharedTrafficNetwork,
    windows: &[(u32, HandoffBinding)],
    edge_at: impl Fn(usize) -> Option<LaneEdgeOrdinal>,
    from: DownstreamRoutePoint,
    gap_mm: u32,
    mut visit: impl FnMut(usize, DownstreamInterval),
) {
    visit_gap_ahead(
        traffic,
        windows,
        &edge_at,
        from,
        gap_mm,
        |index, edge, start_mm, end_mm| {
            let entered_from = (start_mm == 0)
                .then(|| index.checked_sub(1).and_then(&edge_at))
                .flatten();
            if let Some(previous) = entered_from
                && traffic
                    .predecessors(edge)
                    .is_some_and(|all| all.iter().any(|&other| other != previous))
            {
                visit(
                    index,
                    DownstreamInterval {
                        edge,
                        start_mm,
                        end_mm,
                        gap_span: true,
                    },
                );
            }
        },
    );
}

impl CompiledRoute {
    /// 源边下标不小于 `index` 的第一处登记横移。源边末端与 Gate 同样位于该出现的边末。
    pub(in crate::kernel) fn next_handoff_hop(&self, index: u32) -> Option<u32> {
        let windows = self.handoff_windows();
        let next = windows.partition_point(|&(source, _)| source < index);
        windows.get(next).map(|&(source, _)| source)
    }

    /// `gate_hop` 之后最近的 Gate 或登记横移。在 `gate_hop` 获准的车辆未经再次获准不能越过它的边末
    /// （联合设计 §6.6）。
    pub(in crate::kernel) fn next_bound_hop(&self, gate_hop: u32) -> Option<u32> {
        let next = self.gate_hops.partition_point(|&hop| hop <= gate_hop);
        let gate = self.gate_hops.get(next).copied();
        gate.into_iter()
            .chain(self.next_handoff_hop(gate_hop))
            .min()
    }

    /// 沿本路线求 [`visit_gap_ahead`]。
    pub(in crate::kernel) fn visit_gap_ahead(
        &self,
        traffic: &SharedTrafficNetwork,
        from: DownstreamRoutePoint,
        gap_mm: u32,
        mut visit: impl FnMut(LaneEdgeOrdinal, u32, u32),
    ) {
        visit_gap_ahead(
            traffic,
            self.handoff_windows(),
            |index| self.edges.get(index).copied(),
            from,
            gap_mm,
            |_, edge, start_mm, end_mm| visit(edge, start_mm, end_mm),
        );
    }

    /// 沿本路线求 [`visit_gap_span`]。
    pub(in crate::kernel) fn visit_gap_span(
        &self,
        traffic: &SharedTrafficNetwork,
        from: DownstreamRoutePoint,
        gap_mm: u32,
        mut visit: impl FnMut(DownstreamInterval),
    ) {
        visit_gap_span(
            traffic,
            self.handoff_windows(),
            |index| self.edges.get(index).copied(),
            from,
            gap_mm,
            |_, interval| visit(interval),
        );
    }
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
            gap_span: false,
        })
    }

    /// 把区间换到另一修订中的对应边，其余不变。
    pub(crate) const fn on_edge(self, edge: LaneEdgeOrdinal) -> Self {
        Self { edge, ..self }
    }

    /// 比较时区间末端之后还须留出的间距。
    pub(crate) const fn gap_after(self, min_gap_mm: u32) -> u32 {
        if self.gap_span { 0 } else { min_gap_mm }
    }

    /// 声明连同其后须留出的间距是否盖住 `other`。
    pub(crate) fn covers(self, min_gap_mm: u32, other: Self) -> bool {
        self.edge == other.edge
            && self.start_mm <= other.start_mm
            && u64::from(self.end_mm) + u64::from(self.gap_after(min_gap_mm))
                >= u64::from(other.end_mm)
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
