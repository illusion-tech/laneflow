use laneflow_static_contract::{
    ConflictZoneOrdinal, LaneEdgeOrdinal, ManeuverGateOrdinal, ManeuverPathOrdinal,
    ParticipantClassOrdinal, ParticipantStreamOrdinal, WaitingZoneOrdinal,
};
use laneflow_static_network::{
    AccessCell, BoundedDistance, ConflictPathAnchor, SharedManeuverNetwork, SharedNetworkRevision,
    SharedTrafficNetwork, VehicleProfileView, vehicle::HandoffBinding,
};

#[cfg(test)]
use std::cell::Cell;

use crate::{RouteError, RouteHandle, VehicleState};

/// 机动路径在编译后路线中的一次出现记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ManeuverOccurrence {
    pub path: ManeuverPathOrdinal,
    pub entry_route_edge_index: u32,
    pub exit_route_edge_index: u32,
}

/// 下一盏绑定 `SignalGroup` 的 hop 门。距离从本 hop 的 from 边起点算起。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NextControlled {
    pub hop: u32,
    pub gate: ManeuverGateOrdinal,
    pub distance_from_hop_start: BoundedDistance,
}

/// 限速下降转换：与共享静态路网 `speed_limit_transitions` 同形。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SpeedLimitDrop {
    pub from_route_edge_index: u32,
    pub to_edge: LaneEdgeOrdinal,
    pub target_mm_s: u32,
}

/// 注册时物化的等待区出现记录。#282 未消费前也不得静默丢弃。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitingOccurrence {
    pub zone: WaitingZoneOrdinal,
    pub maneuver_index: u32,
    pub entry_hop: u32,
    pub release_hop: u32,
    pub storage_length_mm: u32,
    /// 释放当前 membership 前可能请求的后继区间尾；注册时派生，不持久化。
    pub dependency_end: u32,
}

/// 路线 occurrence 坐标；同一 `LaneEdgeOrdinal` 在循环路线中的不同下标不会折叠。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct RoutePosition {
    pub route_edge_index: u32,
    pub progress_mm: u32,
}

/// `ParticipantStream` owner-local passage 在一条 compiled route 中的一次出现。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictPassageOccurrence {
    pub stream: ParticipantStreamOrdinal,
    pub passage_local_index: u32,
    pub zone: ConflictZoneOrdinal,
    pub maneuver_index: u32,
    pub admission_hop: u32,
    pub entry: RoutePosition,
    pub clearance: RoutePosition,
}

impl ConflictPassageOccurrence {
    /// 该出现记录的规范 passage 地址。
    pub(crate) const fn address(self) -> crate::ConflictPassageAddress {
        crate::ConflictPassageAddress::new(self.zone, self.stream, self.passage_local_index)
    }
}

/// `conflicts` 中属于一个 admission hop 的连续半开区间。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConflictGateRange {
    pub start: u32,
    pub len: u32,
}

/// 从路线 occurrence 起点到最近几何停止位置的距离。
///
/// `None` 表示这条 occurrence 之后没有该类屏障。`Some(BeyondFinite)` 表示有屏障，
/// 但距离超出有限毫米窗口。不记录授权、灯色，也不保存跨拍忽略状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NearestMotionBarriers {
    /// 最近冲突准入。锚点是 admission hop 后继 occurrence 的起点。
    pub(crate) conflict_from_occurrence_start: Option<BoundedDistance>,
    /// 最近等待入口。锚点是 entry hop 后继 occurrence 的起点。
    pub(crate) waiting_from_occurrence_start: Option<BoundedDistance>,
}

/// 一个路线出现记录上只取决于（路线, 游标）的运动输入，编译时按游标连续存放。
///
/// 逐车准备从一行连续数据取得，不再分别访问边表、车道长度、限速、路终后缀、
/// 限速下降、门 hop 与屏障表。各字段与从源数组逐项读取的结果相同（见 [`route_hop`]）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RouteHop {
    pub edge: LaneEdgeOrdinal,
    pub length_mm: Option<u32>,
    pub limit_mm_s: Option<u32>,
    pub remaining_to_end: Option<BoundedDistance>,
    /// 第一个 `from_route_edge_index >= 游标` 的限速下降下标。
    pub speed_drop_first: u32,
    /// 第一个 `>= 游标` 的 `gate_hops` 下标。
    pub gate_first: u32,
    pub barriers: Option<NearestMotionBarriers>,
    /// 下一受控门从本 hop 起点算的距离；没有受控门为 `None`。
    pub signal_from_start: Option<BoundedDistance>,
}

/// 本世界 compiled 路线：分段 `u32` 前缀、后缀 `BoundedDistance`、hop 门、
/// 受控 hop 链、最近停止距离和限速下降转换。
/// 不上 `u64`，不把 world 身份写进 `RouteHandle`，不存「当前红灯」（ADR 0028 / 0029）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompiledRoute {
    pub(super) handoff_windows: Box<[(u32, HandoffBinding)]>,
    pub edges: Vec<LaneEdgeOrdinal>,
    pub maneuvers: Vec<ManeuverOccurrence>,
    pub hop_gate: Vec<Option<ManeuverGateOrdinal>>,
    /// 按 route order 排列的实际 Gate hops；稀疏路线不逐车扫描空 hop 后缀。
    pub gate_hops: Vec<u32>,
    pub remaining_to_end: Vec<BoundedDistance>,
    pub occurrence_segments: Box<[u32]>,
    pub occurrence_offsets: Box<[u32]>,
    pub segment_totals: Box<[u32]>,
    /// 路线出现记录排序索引（#1216）：`(边序数, 路线下标)` 按 (边, 下标) 升序，
    /// 每条边的出现记录成连续段。游标查询取**首次不早于游标**的出现记录——
    /// 循环路线重复边不得回选身后出现记录（身后目标对 `None` 距离是正确语义，
    /// 误选即把真实前方进入者误判"已过区间"）。
    pub edge_occurrence_index: Box<[(LaneEdgeOrdinal, u32)]>,
    pub next_controlled: Vec<Option<NextControlled>>,
    pub speed_limit_drop: Vec<SpeedLimitDrop>,
    pub waiting: Vec<WaitingOccurrence>,
    pub conflicts: Vec<ConflictPassageOccurrence>,
    pub conflict_gate_ranges: Vec<ConflictGateRange>,
    pub final_conflict_clearance: Option<(RoutePosition, u32)>,
    /// 与 `edges` 等长。同一条边在循环路线中的两次出现各有一行。
    pub nearest_motion_barriers: Vec<NearestMotionBarriers>,
    /// 静态 Waiting maneuver 覆盖位，按路线出现记录索引；空 Waiting 路线不分配。
    pub waiting_maneuver_bits: Box<[u64]>,
    /// 与 `edges` 等长的逐游标运动输入；为空时由 [`route_hop`] 从源数组逐项读取。
    pub hops: Vec<RouteHop>,
    /// 路线经过的分流点及其相容的分流邻接关系；没有时不分配。
    pub(crate) diverges: super::diverging::RouteDiverges,
}

#[cfg(any(test, feature = "execution-evidence"))]
impl CompiledRoute {
    /// 测试用：编译路线持有的逻辑字节数。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            edges,
            handoff_windows,
            maneuvers,
            hop_gate,
            gate_hops,
            remaining_to_end,
            occurrence_segments,
            occurrence_offsets,
            segment_totals,
            edge_occurrence_index,
            next_controlled,
            speed_limit_drop,
            waiting,
            conflicts,
            conflict_gate_ranges,
            final_conflict_clearance: _,
            nearest_motion_barriers,
            waiting_maneuver_bits,
            hops,
            diverges,
        } = self;
        crate::kernel::state::vec_bytes(edges)
            + crate::kernel::state::slice_bytes(handoff_windows)
            + crate::kernel::state::vec_bytes(maneuvers)
            + crate::kernel::state::vec_bytes(hop_gate)
            + crate::kernel::state::vec_bytes(gate_hops)
            + crate::kernel::state::vec_bytes(remaining_to_end)
            + crate::kernel::state::slice_bytes(occurrence_segments)
            + crate::kernel::state::slice_bytes(occurrence_offsets)
            + crate::kernel::state::slice_bytes(segment_totals)
            + crate::kernel::state::slice_bytes(edge_occurrence_index)
            + crate::kernel::state::vec_bytes(next_controlled)
            + crate::kernel::state::vec_bytes(speed_limit_drop)
            + crate::kernel::state::vec_bytes(waiting)
            + crate::kernel::state::vec_bytes(conflicts)
            + crate::kernel::state::vec_bytes(conflict_gate_ranges)
            + crate::kernel::state::vec_bytes(nearest_motion_barriers)
            + crate::kernel::state::slice_bytes(waiting_maneuver_bits)
            + crate::kernel::state::vec_bytes(hops)
            + diverges.retained_logical_bytes()
    }
}

/// 游标处的运动输入：有预编译行就读行，否则从源数组逐项读取（结果相同）。
#[inline]
pub(crate) fn route_hop(
    compiled: &CompiledRoute,
    cursor: usize,
    lengths: &[u32],
    speeds: &[u32],
) -> Option<RouteHop> {
    if let Some(hop) = compiled.hops.get(cursor) {
        return Some(*hop);
    }
    derive_route_hop(compiled, cursor, lengths, speeds)
}

fn derive_route_hop(
    compiled: &CompiledRoute,
    cursor: usize,
    lengths: &[u32],
    speeds: &[u32],
) -> Option<RouteHop> {
    let edge = *compiled.edges.get(cursor)?;
    let cursor_u32 = u32::try_from(cursor).ok()?;
    Some(RouteHop {
        edge,
        length_mm: lengths.get(edge.index()).copied(),
        limit_mm_s: speeds.get(edge.index()).copied(),
        remaining_to_end: compiled.remaining_to_end.get(cursor).copied(),
        speed_drop_first: u32::try_from(
            compiled
                .speed_limit_drop
                .partition_point(|drop| drop.from_route_edge_index < cursor_u32),
        )
        .ok()?,
        gate_first: u32::try_from(compiled.gate_hops.partition_point(|hop| *hop < cursor_u32))
            .ok()?,
        barriers: compiled.nearest_motion_barriers.get(cursor).copied(),
        signal_from_start: compiled
            .next_controlled
            .get(cursor)
            .copied()
            .flatten()
            .map(|next| next.distance_from_hop_start),
    })
}

impl CompiledRoute {
    /// 车头仍在本次转换的门线上游端。即使与下一边零点同里程，也尚未跨门。
    pub(super) fn at_gate_line(&self, cursor: usize, progress: u32, lengths: &[u32]) -> bool {
        self.hop_gate.get(cursor).is_some_and(Option::is_some)
            && progress == lengths[self.edges[cursor].index()]
    }

    /// 从路线起点到该位置的里程。
    pub(crate) fn mileage_mm(&self, cursor: u32, progress_mm: u32) -> Option<i64> {
        let cursor = usize::try_from(cursor).ok()?;
        let segment = usize::try_from(*self.occurrence_segments.get(cursor)?).ok()?;
        let before: i64 = self
            .segment_totals
            .get(..segment)?
            .iter()
            .copied()
            .map(i64::from)
            .sum();
        Some(before + i64::from(*self.occurrence_offsets.get(cursor)?) + i64::from(progress_mm))
    }

    /// 路线终点的里程。
    pub(crate) fn end_mm(&self) -> i64 {
        self.segment_totals.iter().copied().map(i64::from).sum()
    }

    /// 起点在 `mileage_mm` 之前的最后一条边；没有时取第一条边。
    pub(crate) fn cursor_before(&self, mileage_mm: i64) -> usize {
        let (mut first, mut end) = (0, self.edges.len());
        while end - first > 1 {
            let middle = first + (end - first) / 2;
            let start_mm = u32::try_from(middle)
                .ok()
                .and_then(|cursor| self.mileage_mm(cursor, 0));
            if start_mm.is_some_and(|start_mm| start_mm < mileage_mm) {
                first = middle;
            } else {
                end = middle;
            }
        }
        first
    }

    pub(crate) fn handoff_windows(&self) -> &[(u32, HandoffBinding)] {
        &self.handoff_windows
    }

    /// 当前普通路段的首个出现。未执行横移时不能沿源边末端向后补出目标边上的车尾。
    pub(crate) fn ordinary_leg_start(&self, cursor: usize) -> usize {
        let count = self
            .handoff_windows
            .partition_point(|&(i, _)| (i as usize) < cursor);
        count
            .checked_sub(1)
            .map_or(0, |index| self.handoff_windows[index].0 as usize + 1)
    }

    /// 按当前源数组重建逐游标运动输入行。编译时调用；测试改写源数组后也要调用。
    pub(crate) fn refresh_hops(
        &mut self,
        lengths: &[u32],
        speeds: &[u32],
    ) -> Result<(), RouteError> {
        let mut hops = try_route_vec(self.edges.len())?;
        self.hops.clear();
        for cursor in 0..self.edges.len() {
            hops.push(
                derive_route_hop(self, cursor, lengths, speeds)
                    .ok_or(RouteError::AllocationFailed)?,
            );
        }
        self.hops = hops;
        Ok(())
    }

    pub(crate) fn waiting_maneuver_at_hop(&self, hop: u32) -> Option<bool> {
        let hop = usize::try_from(hop).ok()?;
        if hop >= self.edges.len() {
            return None;
        }
        if self.waiting.is_empty() {
            return Some(false);
        }
        self.waiting_maneuver_bits
            .get(hop / 64)
            .map(|word| word & (1 << (hop % 64)) != 0)
    }

    /// 把路线内 conflict occurrence 下标定位成对外 locator；越界返回 `None`。
    pub(crate) fn conflict_occurrence_locator(
        &self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
        stable_locator: crate::ConflictPassageLocator,
    ) -> Option<crate::ConflictPassageOccurrenceLocator> {
        let occurrence = *self
            .conflicts
            .get(usize::try_from(conflict_occurrence_index).ok()?)?;
        Some(crate::ConflictPassageOccurrenceLocator::new(
            route,
            occurrence.maneuver_index,
            occurrence.admission_hop,
            conflict_occurrence_index,
            occurrence.address(),
            stable_locator,
        ))
    }

    /// 游标定位（#1216）：边 `edge` 的出现记录区间内取**首次不早于** `cursor`
    /// 的出现记录下标。全部出现记录早于游标=真在身后（`None`——身后目标对
    /// 距离函数返 `None` 是正确语义，不得回选身后出现记录冒充目标）；边不在
    /// 路线（不在表）同返 `None`，由调用方既有 fail-closed 归口承接。
    pub(crate) fn first_edge_occurrence_at_or_after(
        &self,
        edge: LaneEdgeOrdinal,
        cursor: u32,
    ) -> Option<u32> {
        let table = &self.edge_occurrence_index;
        let segment_start = table.partition_point(|(candidate, _)| candidate.raw() < edge.raw());
        let segment = &table[segment_start..];
        let segment_end = segment.partition_point(|(candidate, _)| candidate.raw() == edge.raw());
        let within = &segment[..segment_end];
        let position = within.partition_point(|(_, index)| *index < cursor);
        within.get(position).map(|(_, index)| *index)
    }
}

#[cfg(test)]
fn logical_vec_bytes<T>(len: usize) -> u64 {
    u64::try_from(len)
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(std::mem::size_of::<T>()).expect("type size fits u64"))
}

/// 路线登记表槽位：代际、可选编译路线与存活车辆计数。
#[derive(Clone, Debug)]
pub(crate) struct RouteSlot {
    pub generation: u32,
    pub compiled: Option<CompiledRoute>,
    pub live_vehicles: u32,
}

/// 从只读登记表按完整句柄取得编译路线，不借用其他阶段状态。
pub(crate) fn compiled_route_for_handle(
    routes: &[RouteSlot],
    route: RouteHandle,
) -> Option<&CompiledRoute> {
    let slot = routes.get(usize::try_from(route.index()).ok()?)?;
    if slot.generation != route.generation() {
        return None;
    }
    slot.compiled.as_ref()
}

#[cfg(any(test, feature = "execution-evidence"))]
impl RouteSlot {
    /// 测试用：槽位内编译路线持有的逻辑字节数。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            generation: _,
            compiled,
            live_vehicles: _,
        } = self;
        compiled
            .as_ref()
            .map_or(0, CompiledRoute::retained_logical_bytes)
    }
}

/// 车辆登记表槽位：代际与可选车辆状态。
#[derive(Clone, Debug)]
pub(crate) struct VehicleSlot {
    pub generation: u32,
    pub state: Option<VehicleState>,
}

#[cfg(test)]
thread_local! {
    static ROUTE_RESERVATIONS_BEFORE_FAILURE: Cell<Option<usize>> = const { Cell::new(None) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: ROUTE_RESERVATIONS_BEFORE_FAILURE);

#[cfg(test)]
struct RouteAllocationFailpointReset(Option<usize>);

#[cfg(test)]
impl Drop for RouteAllocationFailpointReset {
    fn drop(&mut self) {
        ROUTE_RESERVATIONS_BEFORE_FAILURE.with(|remaining| remaining.set(self.0));
    }
}

/// 只供同线程单元测试确定性覆盖第 N 次路线编译预留失败。
#[cfg(test)]
pub(crate) fn with_route_allocation_failure_after<T>(
    successful_reservations: usize,
    run: impl FnOnce() -> T,
) -> T {
    ROUTE_RESERVATIONS_BEFORE_FAILURE.with(|remaining| {
        let _reset =
            RouteAllocationFailpointReset(remaining.replace(Some(successful_reservations)));
        run()
    })
}

fn try_reserve_route_exact<T>(values: &mut Vec<T>, capacity: usize) -> Result<(), RouteError> {
    if capacity == 0 {
        return Ok(());
    }
    #[cfg(test)]
    {
        let fail = ROUTE_RESERVATIONS_BEFORE_FAILURE.with(|remaining| match remaining.get() {
            Some(0) => true,
            Some(value) => {
                remaining.set(Some(value - 1));
                false
            }
            None => false,
        });
        if fail {
            return Err(RouteError::AllocationFailed);
        }
    }
    values
        .try_reserve_exact(capacity)
        .map_err(|_| RouteError::AllocationFailed)
}

pub(crate) fn try_route_vec<T>(capacity: usize) -> Result<Vec<T>, RouteError> {
    let mut values = Vec::new();
    try_reserve_route_exact(&mut values, capacity)?;
    Ok(values)
}

fn try_route_vec_filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>, RouteError> {
    let mut values = try_route_vec(len)?;
    values.resize(len, value);
    Ok(values)
}

fn route_pair_connected(
    traffic: &SharedTrafficNetwork,
    from: LaneEdgeOrdinal,
    to: LaneEdgeOrdinal,
) -> bool {
    if traffic
        .successors(from)
        .is_some_and(|successors| successors.contains(&to))
    {
        return true;
    }
    traffic
        .maneuvers()
        .transition_candidates(from)
        .is_some_and(|candidates| {
            candidates
                .iter()
                .any(|candidate| candidate.successor() == to)
        })
}

fn claim_internal_coverage(
    coverage: &mut [Option<ManeuverPathOrdinal>],
    entry_index: usize,
    exit_index: usize,
    path: ManeuverPathOrdinal,
) -> Result<(), RouteError> {
    for slot in coverage
        .iter_mut()
        .take(exit_index)
        .skip(entry_index.saturating_add(1))
    {
        if slot.is_some() {
            return Err(RouteError::ManeuverMismatch);
        }
        *slot = Some(path);
    }
    Ok(())
}

fn hop_ranges_overlap(a_entry: u32, a_exit: u32, b_entry: u32, b_exit: u32) -> bool {
    a_entry < b_exit && b_entry < a_exit
}

fn record_occurrence(
    coverage: &mut [Option<ManeuverPathOrdinal>],
    maneuvers: &[ManeuverOccurrence],
    entry_index: usize,
    exit_index: usize,
    path: ManeuverPathOrdinal,
) -> Result<(), RouteError> {
    if coverage.get(entry_index).copied().flatten().is_some() {
        return Err(RouteError::ManeuverMismatch);
    }
    let entry = u32::try_from(entry_index).expect("route edge index fits u32");
    let exit = u32::try_from(exit_index).expect("route edge index fits u32");
    if maneuvers.iter().any(|occ| {
        hop_ranges_overlap(
            occ.entry_route_edge_index,
            occ.exit_route_edge_index,
            entry,
            exit,
        )
    }) {
        return Err(RouteError::ManeuverMismatch);
    }
    claim_internal_coverage(coverage, entry_index, exit_index, path)
}

/// 按完整路线的终点规则编译注册输入。
pub(crate) fn compile_route(
    revision: &SharedNetworkRevision,
    edges: &[LaneEdgeOrdinal],
    live_conflict_occurrence_count: u64,
    route_conflict_occurrence_capacity: u64,
) -> Result<CompiledRoute, RouteError> {
    compile_route_leg(
        revision,
        edges,
        RouteLegEnd::Destination,
        live_conflict_occurrence_count,
        route_conflict_occurrence_capacity,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteLegEnd {
    Destination,
    BoundHandoffSource,
}

/// 注册期唯一出现记录编译器。物化分段 `u32` 索引、受控 hop 链与限速下降转换。
pub(super) fn compile_route_leg(
    revision: &SharedNetworkRevision,
    edges: &[LaneEdgeOrdinal],
    end: RouteLegEnd,
    live_conflict_occurrence_count: u64,
    route_conflict_occurrence_capacity: u64,
) -> Result<CompiledRoute, RouteError> {
    let traffic = revision.traffic();
    if edges.is_empty() {
        return Err(RouteError::EmptySequence);
    }
    let count = traffic.lane_edge_count();
    for edge in edges {
        if edge.raw() >= count {
            return Err(RouteError::UnknownEdge);
        }
    }
    let first = edges[0];
    let last = *edges.last().expect("non-empty route");
    // 横移的普通段在已绑定的源边结束，该边的停止线由交接预检判定。
    if end == RouteLegEnd::Destination && traffic.relations().stop_line_for_edge(last).is_some() {
        return Err(RouteError::ManeuverMismatch);
    }
    if traffic.relations().lane_edge_junction(first).is_some()
        || traffic.relations().lane_edge_junction(last).is_some()
    {
        return Err(RouteError::ManeuverMismatch);
    }
    for pair in edges.windows(2) {
        if !route_pair_connected(traffic, pair[0], pair[1]) {
            return Err(RouteError::Disconnected);
        }
    }

    let network = traffic.maneuvers();
    let transition_len = edges.len().saturating_sub(1);
    let mut maneuvers: Vec<ManeuverOccurrence> = try_route_vec(transition_len)?;
    let mut coverage = try_route_vec_filled(edges.len(), None)?;
    for entry_index in 0..transition_len {
        let Some(path_ordinal) = unique_entry_path_match(
            network,
            edges[entry_index],
            edges[entry_index + 1],
            &edges[entry_index..],
        )?
        else {
            continue;
        };
        let path = network
            .maneuver_path(path_ordinal)
            .ok_or(RouteError::ManeuverMismatch)?;
        let exit_index = entry_index
            .checked_add(path.edges().len())
            .and_then(|value| value.checked_sub(1))
            .ok_or(RouteError::ManeuverMismatch)?;
        if exit_index >= edges.len() {
            return Err(RouteError::ManeuverMismatch);
        }
        record_occurrence(
            &mut coverage,
            &maneuvers,
            entry_index,
            exit_index,
            path_ordinal,
        )?;
        maneuvers.push(ManeuverOccurrence {
            path: path_ordinal,
            entry_route_edge_index: u32::try_from(entry_index).expect("route edge index fits u32"),
            exit_route_edge_index: u32::try_from(exit_index).expect("route edge index fits u32"),
        });
    }
    for (index, edge) in edges.iter().enumerate() {
        if traffic.relations().lane_edge_junction(*edge).is_some() && coverage[index].is_none() {
            return Err(RouteError::ManeuverMismatch);
        }
    }

    compile_route_tables(
        revision,
        edges,
        maneuvers,
        Vec::new(),
        live_conflict_occurrence_count,
        route_conflict_occurrence_capacity,
    )
}

pub(super) fn compile_route_tables(
    revision: &SharedNetworkRevision,
    edges: &[LaneEdgeOrdinal],
    maneuvers: Vec<ManeuverOccurrence>,
    windows: Vec<(u32, HandoffBinding)>,
    live_conflict_occurrence_count: u64,
    route_conflict_occurrence_capacity: u64,
) -> Result<CompiledRoute, RouteError> {
    let traffic = revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    let speeds = traffic.lane_speed_limits_millimetres_per_second();
    let mut remaining_to_end = try_route_vec_filled(edges.len(), BoundedDistance::Finite(0))?;
    let mut suffix = BoundedDistance::Finite(0);
    for index in (0..edges.len()).rev() {
        let edge = edges[index];
        suffix = suffix.add_u32(*lengths.get(edge.index()).unwrap_or(&0));
        remaining_to_end[index] = suffix;
    }
    let mut route_lengths = try_route_vec(edges.len())?;
    route_lengths.extend(
        edges
            .iter()
            .map(|edge| *lengths.get(edge.index()).unwrap_or(&0)),
    );
    let (occurrence_segments, occurrence_offsets, segment_totals) =
        segmented_route_coordinates(&route_lengths)?;
    // 出现记录排序索引（#1216）：注册期一次、(边, 下标) 排序——游标查询走
    // 二分 + partition_point，不随路线长线性扫。
    let mut edge_occurrence_index = try_route_vec(edges.len())?;
    edge_occurrence_index.extend(edges.iter().enumerate().map(|(index, edge)| {
        (
            *edge,
            u32::try_from(index).expect("route edge index fits u32"),
        )
    }));
    edge_occurrence_index.sort_unstable_by(|left, right| {
        left.0.raw().cmp(&right.0.raw()).then(left.1.cmp(&right.1))
    });

    let hop_count = edges.len().saturating_sub(1);
    let mut hop_gate = try_route_vec_filled(hop_count, None)?;
    for hop in 0..hop_count {
        hop_gate[hop] = hop_gate_at(
            traffic.maneuvers(),
            &maneuvers,
            hop,
            edges[hop],
            edges[hop + 1],
        );
    }
    let mut gate_hops = try_route_vec(hop_gate.iter().filter(|gate| gate.is_some()).count())?;
    for (hop, gate) in hop_gate.iter().enumerate() {
        if gate.is_some() {
            gate_hops.push(u32::try_from(hop).expect("hop fits u32"));
        }
    }

    let conflict_occurrence_count = count_conflict_occurrences(revision, &maneuvers)?;
    checked_conflict_occurrence_total(
        live_conflict_occurrence_count,
        conflict_occurrence_count,
        route_conflict_occurrence_capacity,
    )?;
    let (conflicts, conflict_gate_ranges, final_conflict_clearance) = compile_conflicts(
        revision,
        edges.len(),
        &maneuvers,
        &hop_gate,
        conflict_occurrence_count,
    )?;

    let mut next_controlled = try_route_vec_filled(hop_count, None)?;
    let mut next: Option<NextControlled> = None;
    for hop in (0..hop_count).rev() {
        let length = route_lengths[hop];
        if let Some(gate) = hop_gate[hop].filter(|gate| {
            traffic
                .relations()
                .maneuver_gate(*gate)
                .and_then(|view| view.signal_group())
                .is_some()
        }) {
            next = Some(NextControlled {
                hop: u32::try_from(hop).expect("hop index fits u32"),
                gate,
                distance_from_hop_start: BoundedDistance::Finite(0).add_u32(length),
            });
        } else if let Some(controlled) = next.as_mut() {
            controlled.distance_from_hop_start = controlled.distance_from_hop_start.add_u32(length);
        }
        next_controlled[hop] = next;
    }

    let mut speed_limit_drop = try_route_vec(hop_count)?;
    for (from_index, pair) in edges.windows(2).enumerate() {
        let from_speed = *speeds.get(pair[0].index()).unwrap_or(&0);
        let to_speed = *speeds.get(pair[1].index()).unwrap_or(&0);
        if to_speed < from_speed {
            speed_limit_drop.push(SpeedLimitDrop {
                from_route_edge_index: u32::try_from(from_index).expect("route index fits u32"),
                to_edge: pair[1],
                target_mm_s: to_speed,
            });
        }
    }

    let waiting = compile_waiting(
        traffic,
        &hop_gate,
        &maneuvers,
        &occurrence_segments,
        &occurrence_offsets,
        &segment_totals,
    )?;
    let nearest_motion_barriers =
        compile_nearest_motion_barriers(&route_lengths, &conflicts, &waiting)?;
    let mut compiled_edges = try_route_vec(edges.len())?;
    compiled_edges.extend_from_slice(edges);
    let waiting_maneuver_bits = compile_waiting_maneuver_bits(edges.len(), &maneuvers, &waiting)?;
    let diverges = super::diverging::RouteDiverges::compile(
        traffic,
        edges,
        &route_lengths,
        &edge_occurrence_index,
        &windows,
    )?;
    let mut compiled = CompiledRoute {
        edges: compiled_edges,
        handoff_windows: windows.into_boxed_slice(),
        maneuvers,
        hop_gate,
        gate_hops,
        remaining_to_end,
        occurrence_segments: occurrence_segments.into_boxed_slice(),
        occurrence_offsets: occurrence_offsets.into_boxed_slice(),
        segment_totals: segment_totals.into_boxed_slice(),
        edge_occurrence_index: edge_occurrence_index.into_boxed_slice(),
        next_controlled,
        speed_limit_drop,
        waiting,
        conflicts,
        conflict_gate_ranges,
        final_conflict_clearance,
        nearest_motion_barriers,
        waiting_maneuver_bits,
        hops: Vec::new(),
        diverges,
    };
    compiled.refresh_hops(lengths, speeds)?;
    Ok(compiled)
}

fn compile_waiting_maneuver_bits(
    hops: usize,
    maneuvers: &[ManeuverOccurrence],
    waiting: &[WaitingOccurrence],
) -> Result<Box<[u64]>, RouteError> {
    if waiting.is_empty() {
        return Ok(Box::default());
    }
    let mut bits = try_route_vec_filled(hops.div_ceil(64), 0_u64)?;
    for occurrence in waiting {
        let maneuver = maneuvers
            .get(occurrence.maneuver_index as usize)
            .ok_or(RouteError::ManeuverMismatch)?;
        for hop in maneuver.entry_route_edge_index..maneuver.exit_route_edge_index {
            let hop = hop as usize;
            let word = bits.get_mut(hop / 64).ok_or(RouteError::ManeuverMismatch)?;
            *word |= 1 << (hop % 64);
        }
    }
    Ok(bits.into_boxed_slice())
}

/// 分段 `u32` 前缀。下一条边长会让当前段溢出时封段、开新段。不上 `u64`（ADR 0028）。
type SegmentedRouteCoordinates = (Vec<u32>, Vec<u32>, Vec<u32>);

fn segmented_route_coordinates(
    edge_lengths: &[u32],
) -> Result<SegmentedRouteCoordinates, RouteError> {
    let mut segments = try_route_vec(edge_lengths.len())?;
    let mut offsets = try_route_vec(edge_lengths.len())?;
    let mut totals = try_route_vec(edge_lengths.len())?;
    let mut current_total = 0_u32;
    let mut current_has_occurrence = false;
    for edge_length in edge_lengths.iter().copied() {
        let must_start_segment =
            current_has_occurrence && current_total.checked_add(edge_length).is_none();
        if must_start_segment {
            totals.push(current_total);
            current_total = 0;
        }
        segments.push(u32::try_from(totals.len()).expect("segment index fits"));
        offsets.push(current_total);
        current_total = current_total
            .checked_add(edge_length)
            .expect("admitted edge length fits a new segment");
        current_has_occurrence = true;
    }
    if current_has_occurrence {
        totals.push(current_total);
    }
    Ok((segments, offsets, totals))
}

fn compile_waiting(
    traffic: &SharedTrafficNetwork,
    hop_gate: &[Option<ManeuverGateOrdinal>],
    maneuvers: &[ManeuverOccurrence],
    occurrence_segments: &[u32],
    occurrence_offsets: &[u32],
    segment_totals: &[u32],
) -> Result<Vec<WaitingOccurrence>, RouteError> {
    let network = traffic.maneuvers();
    let relations = traffic.relations();
    let waiting_capacity = maneuvers.iter().try_fold(0_usize, |total, occurrence| {
        let path = network
            .maneuver_path(occurrence.path)
            .ok_or(RouteError::ManeuverMismatch)?;
        total
            .checked_add(path.waiting_zones().len())
            .ok_or(RouteError::AllocationFailed)
    })?;
    let mut waiting = try_route_vec(waiting_capacity)?;
    for (maneuver_index, occurrence) in maneuvers.iter().enumerate() {
        let path = network
            .maneuver_path(occurrence.path)
            .ok_or(RouteError::ManeuverMismatch)?;
        for zone in path.waiting_zones() {
            let view = relations
                .waiting_zone(*zone)
                .ok_or(RouteError::ManeuverMismatch)?;
            let entry_gate = relations
                .maneuver_gate(view.entry_gate())
                .ok_or(RouteError::ManeuverMismatch)?;
            let release_gate = relations
                .maneuver_gate(view.release_gate())
                .ok_or(RouteError::ManeuverMismatch)?;
            if entry_gate.path() != occurrence.path || release_gate.path() != occurrence.path {
                return Err(RouteError::ManeuverMismatch);
            }
            let entry_hop = occurrence
                .entry_route_edge_index
                .checked_add(entry_gate.transition_index())
                .ok_or(RouteError::ManeuverMismatch)?;
            let release_hop = occurrence
                .entry_route_edge_index
                .checked_add(release_gate.transition_index())
                .ok_or(RouteError::ManeuverMismatch)?;
            let entry_index = usize::try_from(entry_hop).expect("hop fits usize");
            let release_index = usize::try_from(release_hop).expect("hop fits usize");
            if hop_gate.get(entry_index).copied().flatten() != Some(view.entry_gate())
                || hop_gate.get(release_index).copied().flatten() != Some(view.release_gate())
            {
                return Err(RouteError::ManeuverMismatch);
            }
            let storage_start = entry_index
                .checked_add(1)
                .ok_or(RouteError::WaitingStorageSpanUnbounded)?;
            let storage_end = release_index
                .checked_add(1)
                .ok_or(RouteError::WaitingStorageSpanUnbounded)?;
            let storage_length_mm = match distance_to_occurrence_start(
                occurrence_segments,
                occurrence_offsets,
                segment_totals,
                storage_start,
                0,
                storage_end,
            ) {
                Some(BoundedDistance::Finite(value)) => value,
                Some(BoundedDistance::BeyondFinite) | None => {
                    return Err(RouteError::WaitingStorageSpanUnbounded);
                }
            };
            waiting.push(WaitingOccurrence {
                zone: *zone,
                maneuver_index: u32::try_from(maneuver_index).expect("occurrence index fits u32"),
                entry_hop,
                release_hop,
                storage_length_mm,
                dependency_end: 0,
            });
        }
    }
    for index in 0..waiting.len() {
        let end = waiting.partition_point(|item| item.entry_hop <= waiting[index].release_hop);
        waiting[index].dependency_end =
            u32::try_from(end).map_err(|_| RouteError::ManeuverMismatch)?;
    }
    Ok(waiting)
}

#[derive(Clone, Copy)]
struct BarrierHopMark {
    conflict: bool,
    waiting: bool,
}

/// 从路线末尾回填最近冲突准入和等待入口。
///
/// 每一行是一个路线 occurrence。距离锚在该 hop 后继 occurrence 的起点，不加车长，
/// 也不读取 passage 入口。构建成本随 occurrence、冲突出现记录和等待出现记录线性增长。
pub(crate) fn compile_nearest_motion_barriers(
    edge_lengths: &[u32],
    conflicts: &[ConflictPassageOccurrence],
    waiting: &[WaitingOccurrence],
) -> Result<Vec<NearestMotionBarriers>, RouteError> {
    let occurrences = edge_lengths.len();
    let hop_count = occurrences.saturating_sub(1);
    let mut marks = try_route_vec_filled(
        hop_count,
        BarrierHopMark {
            conflict: false,
            waiting: false,
        },
    )?;
    for conflict in conflicts {
        let hop =
            usize::try_from(conflict.admission_hop).map_err(|_| RouteError::ManeuverMismatch)?;
        let mark = marks.get_mut(hop).ok_or(RouteError::ManeuverMismatch)?;
        mark.conflict = true;
    }
    for entry in waiting {
        let hop = usize::try_from(entry.entry_hop).map_err(|_| RouteError::ManeuverMismatch)?;
        let mark = marks.get_mut(hop).ok_or(RouteError::ManeuverMismatch)?;
        mark.waiting = true;
    }

    let mut barriers = try_route_vec_filled(
        occurrences,
        NearestMotionBarriers {
            conflict_from_occurrence_start: None,
            waiting_from_occurrence_start: None,
        },
    )?;
    let mut next_conflict: Option<BoundedDistance> = None;
    let mut next_waiting: Option<BoundedDistance> = None;
    for index in (0..occurrences).rev() {
        let length = edge_lengths[index];
        let conflict = if marks.get(index).is_some_and(|mark| mark.conflict) {
            Some(BoundedDistance::Finite(0).add_u32(length))
        } else {
            next_conflict.map(|distance| distance.add_u32(length))
        };
        let waiting_distance = if marks.get(index).is_some_and(|mark| mark.waiting) {
            Some(BoundedDistance::Finite(0).add_u32(length))
        } else {
            next_waiting.map(|distance| distance.add_u32(length))
        };
        barriers[index] = NearestMotionBarriers {
            conflict_from_occurrence_start: conflict,
            waiting_from_occurrence_start: waiting_distance,
        };
        next_conflict = conflict;
        next_waiting = waiting_distance;
    }
    Ok(barriers)
}

fn count_conflict_occurrences(
    revision: &SharedNetworkRevision,
    maneuvers: &[ManeuverOccurrence],
) -> Result<u64, RouteError> {
    let conflict = revision.conflict();
    let mut count = 0_u64;
    for occurrence in maneuvers {
        let streams = conflict
            .maneuver_path_participant_streams(occurrence.path)
            .ok_or(RouteError::ManeuverMismatch)?;
        for stream in streams {
            let view = conflict
                .participant_stream(*stream)
                .filter(|view| view.maneuver_path() == occurrence.path)
                .ok_or(RouteError::ManeuverMismatch)?;
            count = count
                .checked_add(
                    u64::try_from(view.passages().len())
                        .map_err(|_| RouteError::AllocationFailed)?,
                )
                .ok_or(RouteError::AllocationFailed)?;
        }
    }
    Ok(count)
}

fn checked_conflict_occurrence_total(
    current: u64,
    added: u64,
    capacity: u64,
) -> Result<u64, RouteError> {
    let total =
        current
            .checked_add(added)
            .ok_or(RouteError::ConflictOccurrenceCapacityExceeded {
                current,
                added,
                capacity,
            })?;
    if total > capacity {
        return Err(RouteError::ConflictOccurrenceCapacityExceeded {
            current,
            added,
            capacity,
        });
    }
    Ok(total)
}

pub(super) fn map_conflict_anchor(
    revision: &SharedNetworkRevision,
    route_edge_count: usize,
    occurrence: ManeuverOccurrence,
    anchor: ConflictPathAnchor,
) -> Result<RoutePosition, RouteError> {
    let traffic = revision.traffic();
    let path = traffic
        .maneuvers()
        .maneuver_path(occurrence.path)
        .ok_or(RouteError::ManeuverMismatch)?;
    let path_edge_count = path.edges().len();
    let expected_exit = usize::try_from(occurrence.entry_route_edge_index)
        .expect("route edge index fits usize")
        .checked_add(path_edge_count)
        .and_then(|value| value.checked_sub(1))
        .ok_or(RouteError::ManeuverMismatch)?;
    if u32::try_from(expected_exit).ok() != Some(occurrence.exit_route_edge_index) {
        return Err(RouteError::ManeuverMismatch);
    }

    let position = match anchor {
        ConflictPathAnchor::Gate(gate) => {
            let gate = traffic
                .relations()
                .maneuver_gate(gate)
                .filter(|gate| gate.path() == occurrence.path)
                .ok_or(RouteError::ManeuverMismatch)?;
            let route_edge_index = occurrence
                .entry_route_edge_index
                .checked_add(gate.transition_index())
                .and_then(|value| value.checked_add(1))
                .ok_or(RouteError::ManeuverMismatch)?;
            RoutePosition {
                route_edge_index,
                progress_mm: 0,
            }
        }
        ConflictPathAnchor::EdgeBoundary(boundary) => {
            let boundary = usize::try_from(boundary).expect("path boundary fits usize");
            if boundary > path_edge_count {
                return Err(RouteError::ManeuverMismatch);
            }
            if boundary < path_edge_count {
                RoutePosition {
                    route_edge_index: occurrence
                        .entry_route_edge_index
                        .checked_add(u32::try_from(boundary).expect("path boundary fits u32"))
                        .ok_or(RouteError::ManeuverMismatch)?,
                    progress_mm: 0,
                }
            } else if expected_exit + 1 < route_edge_count {
                RoutePosition {
                    route_edge_index: occurrence
                        .exit_route_edge_index
                        .checked_add(1)
                        .ok_or(RouteError::ManeuverMismatch)?,
                    progress_mm: 0,
                }
            } else {
                let last = *path.edges().last().ok_or(RouteError::ManeuverMismatch)?;
                let progress_mm = *traffic
                    .lane_lengths_millimetres()
                    .get(last.index())
                    .ok_or(RouteError::ManeuverMismatch)?;
                RoutePosition {
                    route_edge_index: occurrence.exit_route_edge_index,
                    progress_mm,
                }
            }
        }
        ConflictPathAnchor::Interior {
            path_edge_index,
            progress_millimetres,
        } => {
            let path_edge = *path
                .edges()
                .get(usize::try_from(path_edge_index).expect("path edge index fits usize"))
                .ok_or(RouteError::ManeuverMismatch)?;
            let length = *traffic
                .lane_lengths_millimetres()
                .get(path_edge.index())
                .ok_or(RouteError::ManeuverMismatch)?;
            if progress_millimetres == 0 || progress_millimetres >= length {
                return Err(RouteError::ManeuverMismatch);
            }
            RoutePosition {
                route_edge_index: occurrence
                    .entry_route_edge_index
                    .checked_add(path_edge_index)
                    .ok_or(RouteError::ManeuverMismatch)?,
                progress_mm: progress_millimetres,
            }
        }
    };
    if usize::try_from(position.route_edge_index).expect("route position fits usize")
        >= route_edge_count
    {
        return Err(RouteError::ManeuverMismatch);
    }
    Ok(position)
}

type CompiledConflicts = (
    Vec<ConflictPassageOccurrence>,
    Vec<ConflictGateRange>,
    Option<(RoutePosition, u32)>,
);

fn try_conflict_occurrence_vec(
    capacity: usize,
) -> Result<Vec<ConflictPassageOccurrence>, RouteError> {
    try_route_vec(capacity)
}

fn compile_conflicts(
    revision: &SharedNetworkRevision,
    route_edge_count: usize,
    maneuvers: &[ManeuverOccurrence],
    hop_gate: &[Option<ManeuverGateOrdinal>],
    expected_count: u64,
) -> Result<CompiledConflicts, RouteError> {
    let traffic = revision.traffic();
    let conflict = revision.conflict();
    let capacity = usize::try_from(expected_count).map_err(|_| RouteError::AllocationFailed)?;
    let mut conflicts = try_conflict_occurrence_vec(capacity)?;
    for (maneuver_index, occurrence) in maneuvers.iter().copied().enumerate() {
        let streams = conflict
            .maneuver_path_participant_streams(occurrence.path)
            .ok_or(RouteError::ManeuverMismatch)?;
        for stream in streams {
            let stream_view = conflict
                .participant_stream(*stream)
                .filter(|view| view.maneuver_path() == occurrence.path)
                .ok_or(RouteError::ManeuverMismatch)?;
            for (passage_local_index, passage) in stream_view.passages().iter().copied().enumerate()
            {
                let admission_gate = traffic
                    .relations()
                    .maneuver_gate(passage.admission_gate())
                    .filter(|gate| gate.path() == occurrence.path)
                    .ok_or(RouteError::ManeuverMismatch)?;
                let admission_hop = occurrence
                    .entry_route_edge_index
                    .checked_add(admission_gate.transition_index())
                    .ok_or(RouteError::ManeuverMismatch)?;
                if hop_gate
                    .get(usize::try_from(admission_hop).expect("admission hop fits usize"))
                    .copied()
                    .flatten()
                    != Some(passage.admission_gate())
                {
                    return Err(RouteError::ManeuverMismatch);
                }
                let entry =
                    map_conflict_anchor(revision, route_edge_count, occurrence, passage.entry())?;
                let clearance =
                    map_conflict_anchor(revision, route_edge_count, occurrence, passage.exit())?;
                if entry >= clearance {
                    return Err(RouteError::ManeuverMismatch);
                }
                conflicts.push(ConflictPassageOccurrence {
                    stream: *stream,
                    passage_local_index: u32::try_from(passage_local_index)
                        .map_err(|_| RouteError::AllocationFailed)?,
                    zone: passage.conflict_zone(),
                    maneuver_index: u32::try_from(maneuver_index)
                        .map_err(|_| RouteError::AllocationFailed)?,
                    admission_hop,
                    entry,
                    clearance,
                });
            }
        }
    }
    if conflicts.len() != capacity {
        return Err(RouteError::ManeuverMismatch);
    }

    finalize_conflicts(conflicts, hop_gate.len())
}

fn finalize_conflicts(
    mut conflicts: Vec<ConflictPassageOccurrence>,
    hop_count: usize,
) -> Result<CompiledConflicts, RouteError> {
    conflicts.sort_unstable_by_key(|occurrence| {
        (
            occurrence.admission_hop,
            occurrence.entry,
            occurrence.clearance,
            occurrence.stream.raw(),
            occurrence.passage_local_index,
        )
    });

    let mut conflict_gate_ranges = try_route_vec_filled(hop_count, ConflictGateRange::default())?;
    let mut cursor = 0_usize;
    for (hop, range) in conflict_gate_ranges.iter_mut().enumerate() {
        let start = cursor;
        while conflicts.get(cursor).is_some_and(|occurrence| {
            usize::try_from(occurrence.admission_hop).expect("admission hop fits usize") == hop
        }) {
            cursor += 1;
        }
        range.start = u32::try_from(start).map_err(|_| RouteError::AllocationFailed)?;
        range.len = u32::try_from(cursor - start).map_err(|_| RouteError::AllocationFailed)?;
    }
    if cursor != conflicts.len() {
        return Err(RouteError::ManeuverMismatch);
    }

    let final_conflict_clearance = conflicts
        .iter()
        .enumerate()
        .max_by_key(|(index, occurrence)| (occurrence.clearance, *index))
        .map(|(index, occurrence)| {
            (
                occurrence.clearance,
                u32::try_from(index).expect("format-bounded conflict occurrence index fits u32"),
            )
        });
    Ok((conflicts, conflict_gate_ranges, final_conflict_clearance))
}

/// 在机动路径入口跳上，用剩余边序列唯一匹配完整 `path.edges()` 前缀。
///
/// 只认 `transition_index == 0`；多条不同 path 都匹配则歧义；有入口候选但对不上完整
/// 路径则失败。非入口跳返回 `Ok(None)`，由 occurrence 覆盖表在编译结束时对路口内部边
/// 失败关闭。
pub(crate) fn unique_entry_path_match(
    network: &SharedManeuverNetwork,
    from: LaneEdgeOrdinal,
    to: LaneEdgeOrdinal,
    remaining: &[LaneEdgeOrdinal],
) -> Result<Option<ManeuverPathOrdinal>, RouteError> {
    let Some(candidates) = network.transition_candidates(from) else {
        return Ok(None);
    };
    let mut matched = None;
    let mut saw_entry = false;
    for candidate in candidates {
        if candidate.successor() != to || candidate.transition_index() != 0 {
            continue;
        }
        let path = network
            .maneuver_path(candidate.maneuver_path())
            .ok_or(RouteError::ManeuverMismatch)?;
        saw_entry = true;
        if remaining.starts_with(path.edges()) {
            match matched {
                None => matched = Some(candidate.maneuver_path()),
                Some(first) if first != candidate.maneuver_path() => {
                    return Err(RouteError::AmbiguousManeuver);
                }
                Some(_) => {}
            }
        }
    }
    if !saw_entry {
        return Ok(None);
    }
    matched.ok_or(RouteError::ManeuverMismatch).map(Some)
}

#[cfg(test)]
fn unique_entry_path_match_filtered<'a>(
    remaining: &[LaneEdgeOrdinal],
    entry_paths: impl IntoIterator<Item = (ManeuverPathOrdinal, &'a [LaneEdgeOrdinal])>,
) -> Result<Option<ManeuverPathOrdinal>, RouteError> {
    let mut matched = None;
    let mut saw_entry = false;
    for (path, edges) in entry_paths {
        saw_entry = true;
        if remaining.starts_with(edges) {
            match matched {
                None => matched = Some(path),
                Some(first) if first != path => return Err(RouteError::AmbiguousManeuver),
                Some(_) => {}
            }
        }
    }
    if !saw_entry {
        return Ok(None);
    }
    matched.ok_or(RouteError::ManeuverMismatch).map(Some)
}

/// 注册时按 hop 下标物化闸。tick 读 `hop_gate` 列，不得再线性扫机动出现记录。
pub(super) fn hop_gate_at(
    network: &SharedManeuverNetwork,
    maneuvers: &[ManeuverOccurrence],
    hop_index: usize,
    from: LaneEdgeOrdinal,
    to: LaneEdgeOrdinal,
) -> Option<ManeuverGateOrdinal> {
    let hop = u32::try_from(hop_index).ok()?;
    // 完整普通机动按路线出现顺序互不重叠，出口可与下一入口共边。
    let i = maneuvers.partition_point(|m| m.exit_route_edge_index <= hop);
    let occurrence = maneuvers.get(i)?;
    let transition_index = hop.checked_sub(occurrence.entry_route_edge_index)?;
    network
        .transition_candidates(from)?
        .iter()
        .find(|candidate| {
            candidate.successor() == to
                && candidate.maneuver_path() == occurrence.path
                && candidate.transition_index() == transition_index
        })?
        .maneuver_gate()
}

pub(super) fn access_cell_denied(cell: Option<AccessCell>) -> bool {
    !cell.is_some_and(AccessCell::permits)
}

/// 检查该参与类在 `cursor` 之后的余下边与机动是否被通行规则拒绝。
pub(crate) fn route_access_denied(
    traffic: &SharedTrafficNetwork,
    class: ParticipantClassOrdinal,
    edges: &[LaneEdgeOrdinal],
    cursor: usize,
    maneuvers: impl Iterator<Item = (ManeuverPathOrdinal, u32)>,
) -> bool {
    for edge in edges.iter().skip(cursor) {
        if access_cell_denied(traffic.relations().edge_access(*edge, class)) {
            return true;
        }
    }
    let cursor = u32::try_from(cursor).expect("route cursor fits u32");
    for (path, exit_index) in maneuvers {
        if exit_index <= cursor {
            continue;
        }
        if access_cell_denied(traffic.relations().path_access(path, class)) {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RouteRearPosition {
    BeforeRouteStart,
    Position(RoutePosition),
}

/// 车尾路线坐标是否到达或超过 `target`；无法定位时返回 `None`。
pub(crate) fn vehicle_rear_at_or_beyond(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    route_edge_index: usize,
    progress_mm: u32,
    carry_um: u16,
    vehicle_length_mm: u32,
    target: RoutePosition,
) -> Option<bool> {
    Some(
        match route_rear_position(
            lengths,
            edges,
            route_edge_index,
            progress_mm,
            carry_um,
            vehicle_length_mm,
        )? {
            RouteRearPosition::BeforeRouteStart => false,
            RouteRearPosition::Position(rear) => rear >= target,
        },
    )
}

/// 冷生命周期 Conflict 检查内部错误；调用方把非规范 cursor 映射到各自既有
/// invariant 错误面。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConflictCapabilityError {
    InvalidCursor,
    AuthorityRequired,
    DownstreamClearance(crate::ConflictDownstreamClearanceError),
}

/// 冷生命周期 Conflict 检查选项。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConflictCapabilityOptions {
    /// 已经由既有 Conflict reservation 授权的准入跳；仅该跳豁免 `AuthorityRequired`。
    pub(crate) authorized_hop: Option<u32>,
    /// 快照恢复在装载 Conflict aggregate 之前暂缓 `AuthorityRequired`，
    /// 但仍完整校验后续未通过冲突门的空下游净空。
    pub(crate) defer_authority_required: bool,
}

fn canonical_route_point(
    edges: &[LaneEdgeOrdinal],
    lengths: &[u32],
    route_edge_index: usize,
    progress_mm: u32,
) -> Option<(usize, u32)> {
    let edge = *edges.get(route_edge_index)?;
    let edge_length = *lengths.get(edge.index())?;
    if progress_mm > edge_length {
        return None;
    }
    if progress_mm == edge_length && route_edge_index + 1 < edges.len() {
        Some((route_edge_index + 1, 0))
    } else {
        Some((route_edge_index, progress_mm))
    }
}

fn exact_route_distance_mm(
    edges: &[LaneEdgeOrdinal],
    lengths: &[u32],
    from: (usize, u32),
    to: (usize, u32),
) -> Option<u64> {
    if from > to {
        return None;
    }
    if from.0 == to.0 {
        return Some(u64::from(to.1 - from.1));
    }
    let first_edge = *edges.get(from.0)?;
    let first_length = *lengths.get(first_edge.index())?;
    let mut total = u64::from(first_length.checked_sub(from.1)?);
    for edge in &edges[from.0 + 1..to.0] {
        let edge_length = *lengths.get(edge.index())?;
        total = total.checked_add(u64::from(edge_length))?;
    }
    total.checked_add(u64::from(to.1))
}

pub(super) fn route_rear_position(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    mut route_edge_index: usize,
    mut progress_mm: u32,
    carry_um: u16,
    length_mm: u32,
) -> Option<RouteRearPosition> {
    if carry_um >= 1_000 {
        return None;
    }
    let edge = *edges.get(route_edge_index)?;
    let edge_length = *lengths.get(edge.index())?;
    if progress_mm > edge_length || (progress_mm == edge_length && carry_um != 0) {
        return None;
    }
    if progress_mm == edge_length && carry_um == 0 && route_edge_index + 1 < edges.len() {
        route_edge_index += 1;
        progress_mm = 0;
    }

    // 边长、车长和放行线都是整数毫米。先取整车头再减车长恰好得到
    // 向下取整的车尾，沿相邻 occurrence 回退也保持这一性质。
    let mut remaining_mm = length_mm;
    while remaining_mm > progress_mm {
        remaining_mm -= progress_mm;
        if route_edge_index == 0 {
            return Some(RouteRearPosition::BeforeRouteStart);
        }
        route_edge_index -= 1;
        let previous = *edges.get(route_edge_index)?;
        progress_mm = *lengths.get(previous.index())?;
    }
    let rear = RoutePosition {
        route_edge_index: u32::try_from(route_edge_index).ok()?,
        progress_mm: progress_mm - remaining_mm,
    };
    Some(RouteRearPosition::Position(rear))
}

/// 冷生命周期的 Conflict authority 与空下游净空边界。
///
/// Gate 上游或精确停在线上可以由下一次 production tick 取得 grant，但仍须证明剩余
/// 路线上每道未通过冲突门的最远清空点加实际车长不越过下一道门、登记横移源边末端、
/// 路线终点等硬边界且距该门处于有限距离内；车辆前端已越过 Gate、但车尾尚未清空该
/// Gate 完整 coverage 时，spawn/replace/rebind 不能凭空制造 reservation。该入口只用于
/// 低频生命周期预检，允许按 route-local Gate range 扫描。
#[cfg(test)]
pub(crate) fn check_conflict_capability(
    compiled: &CompiledRoute,
    lengths: &[u32],
    route_edge_index: usize,
    progress_mm: u32,
    carry_um: u16,
    vehicle_length_mm: u32,
) -> Result<(), ConflictCapabilityError> {
    check_conflict_capability_inner(
        compiled,
        lengths,
        route_edge_index,
        progress_mm,
        carry_um,
        vehicle_length_mm,
        ConflictCapabilityOptions::default(),
        ConflictCheckScope::Both { min_gap_mm: 0 },
    )
}

/// 冷生命周期 Conflict 能力检查模式。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConflictCheckScope {
    /// 只核验剩余未通过冲突门的静态空下游净空与有限距离（不依赖当前交通或既有裁决权）。
    DownstreamClearanceOnly { min_gap_mm: u32 },
    /// 只核验已越过但未清空的冲突门是否缺失既有裁决权。
    AuthorityOnly,
    /// 同时核验既有裁决权与剩余未通过冲突门的空下游净空。
    Both { min_gap_mm: u32 },
}

impl ConflictCheckScope {
    /// 车头恰在门线上时查询距离最短。授权目标和前车查询末端都须可表示。
    fn finite_limit_mm(self) -> Option<u64> {
        let min_gap_mm = match self {
            Self::AuthorityOnly => return None,
            Self::DownstreamClearanceOnly { min_gap_mm } | Self::Both { min_gap_mm } => min_gap_mm,
        };
        let offset = super::conflict::leader_window_offset_mm(min_gap_mm);
        Some(u64::from(u32::MAX) - offset.max(0).unsigned_abs())
    }
}

/// 核验剩余路线上每道未通过冲突门的空下游净空与有限距离（不随当前交通变化）。
///
/// 在 `spawn_vehicle`、`replace_completed_vehicle` 与 `leave_parking` 中排在等待区起步
/// 之后、开放入口/出发声明与重叠检查之前，避免临时阻塞或重叠遮蔽永久路线错误。
pub(crate) fn check_conflict_downstream_clearance(
    compiled: &CompiledRoute,
    lengths: &[u32],
    route_edge_index: usize,
    progress_mm: u32,
    carry_um: u16,
    profile: VehicleProfileView,
) -> Result<(), ConflictCapabilityError> {
    check_conflict_capability_inner(
        compiled,
        lengths,
        route_edge_index,
        progress_mm,
        carry_um,
        profile.length_mm(),
        ConflictCapabilityOptions::default(),
        ConflictCheckScope::DownstreamClearanceOnly {
            min_gap_mm: profile.min_gap_mm(),
        },
    )
}

/// 核验已越过但尚未清空的冲突门是否缺失既有 Conflict authority。
pub(crate) fn check_conflict_authority_with_options(
    compiled: &CompiledRoute,
    lengths: &[u32],
    route_edge_index: usize,
    progress_mm: u32,
    carry_um: u16,
    vehicle_length_mm: u32,
    options: ConflictCapabilityOptions,
) -> Result<(), ConflictCapabilityError> {
    check_conflict_capability_inner(
        compiled,
        lengths,
        route_edge_index,
        progress_mm,
        carry_um,
        vehicle_length_mm,
        options,
        ConflictCheckScope::AuthorityOnly,
    )
}

/// 带可选既有授权跳的 Conflict 能力与空下游净空检查。
///
/// 仅豁免已经重证的同一次普通准入，其他跨过但未清空的入口仍须拒绝；未通过的每道
/// 冲突门均按剩余路线的静态硬边界核验整车清空所需的空下游净空。
pub(crate) fn check_conflict_capability_with_options(
    compiled: &CompiledRoute,
    lengths: &[u32],
    route_edge_index: usize,
    progress_mm: u32,
    carry_um: u16,
    profile: VehicleProfileView,
    options: ConflictCapabilityOptions,
) -> Result<(), ConflictCapabilityError> {
    check_conflict_capability_inner(
        compiled,
        lengths,
        route_edge_index,
        progress_mm,
        carry_um,
        profile.length_mm(),
        options,
        ConflictCheckScope::Both {
            min_gap_mm: profile.min_gap_mm(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn check_conflict_capability_inner(
    compiled: &CompiledRoute,
    lengths: &[u32],
    route_edge_index: usize,
    progress_mm: u32,
    carry_um: u16,
    vehicle_length_mm: u32,
    options: ConflictCapabilityOptions,
    scope: ConflictCheckScope,
) -> Result<(), ConflictCapabilityError> {
    if compiled.final_conflict_clearance.is_none() {
        return Ok(());
    }
    let edge = *compiled
        .edges
        .get(route_edge_index)
        .ok_or(ConflictCapabilityError::InvalidCursor)?;
    let edge_length = *lengths
        .get(edge.index())
        .ok_or(ConflictCapabilityError::InvalidCursor)?;
    if progress_mm > edge_length || (progress_mm == edge_length && carry_um != 0) {
        return Err(ConflictCapabilityError::InvalidCursor);
    }
    let mut front = (
        u32::try_from(route_edge_index).map_err(|_| ConflictCapabilityError::InvalidCursor)?,
        progress_mm,
        carry_um,
    );
    if progress_mm == edge_length && carry_um == 0 && route_edge_index + 1 < compiled.edges.len() {
        front = (
            u32::try_from(route_edge_index + 1)
                .map_err(|_| ConflictCapabilityError::InvalidCursor)?,
            0,
            0,
        );
    }
    let rear = route_rear_position(
        lengths,
        compiled.edges.as_slice(),
        route_edge_index,
        progress_mm,
        carry_um,
        vehicle_length_mm,
    )
    .ok_or(ConflictCapabilityError::InvalidCursor)?;
    let last_edge_index = compiled
        .edges
        .len()
        .checked_sub(1)
        .ok_or(ConflictCapabilityError::InvalidCursor)?;
    let last_edge = *compiled
        .edges
        .get(last_edge_index)
        .ok_or(ConflictCapabilityError::InvalidCursor)?;
    let last_edge_length = *lengths
        .get(last_edge.index())
        .ok_or(ConflictCapabilityError::InvalidCursor)?;
    let route_end = (last_edge_index, last_edge_length);
    let finite_limit_mm = scope.finite_limit_mm();

    for (gate_hop, range) in compiled.conflict_gate_ranges.iter().copied().enumerate() {
        if range.len == 0 {
            continue;
        }
        let gate_hop_u32 =
            u32::try_from(gate_hop).map_err(|_| ConflictCapabilityError::InvalidCursor)?;
        let end = range
            .start
            .checked_add(range.len)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let occurrences = compiled
            .conflicts
            .get(range.start as usize..end as usize)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let farthest = occurrences
            .iter()
            .max_by_key(|occurrence| occurrence.clearance)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let gate_edge = *compiled
            .edges
            .get(gate_hop)
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let gate_progress = *lengths
            .get(gate_edge.index())
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let gate_crossed_side = if gate_hop + 1 < compiled.edges.len() {
            (
                u32::try_from(gate_hop + 1).map_err(|_| ConflictCapabilityError::InvalidCursor)?,
                0,
                0,
            )
        } else {
            (gate_hop_u32, gate_progress, 0)
        };
        if front > gate_crossed_side {
            if matches!(scope, ConflictCheckScope::DownstreamClearanceOnly { .. })
                || options.authorized_hop == Some(gate_hop_u32)
            {
                continue;
            }
            let cleared = match rear {
                RouteRearPosition::BeforeRouteStart => false,
                RouteRearPosition::Position(position) => position >= farthest.clearance,
            };
            if cleared || options.defer_authority_required {
                continue;
            }
            return Err(ConflictCapabilityError::AuthorityRequired);
        }
        let Some(finite_mm) = finite_limit_mm else {
            return Ok(());
        };

        // 未通过的冲突门：核验最远清空点加实际车长能否在不越过硬边界的前提下到达。
        let gate = compiled
            .hop_gate
            .get(gate_hop)
            .copied()
            .flatten()
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let gate_point = (
            usize::try_from(gate_crossed_side.0)
                .map_err(|_| ConflictCapabilityError::InvalidCursor)?,
            gate_crossed_side.1,
        );
        let farthest_index = usize::try_from(farthest.clearance.route_edge_index)
            .map_err(|_| ConflictCapabilityError::InvalidCursor)?;
        let farthest_point = canonical_route_point(
            &compiled.edges,
            lengths,
            farthest_index,
            farthest.clearance.progress_mm,
        )
        .ok_or(ConflictCapabilityError::InvalidCursor)?;

        // 与逐拍授权共用下一道门或登记横移的选择规则。最小间距只扩大
        // 前车查询窗口，不占用到物理边界之间的整车清空空间。
        let (physical_point, physical_limit) = if let Some(hop) =
            compiled.next_bound_hop(gate_hop_u32)
        {
            let index = usize::try_from(hop).map_err(|_| ConflictCapabilityError::InvalidCursor)?;
            let limit = match compiled.hop_gate.get(index).copied() {
                Some(Some(next_gate)) => crate::DownstreamClearanceLimit::NextGate {
                    hop,
                    gate: next_gate,
                },
                Some(None) => crate::DownstreamClearanceLimit::Handoff { source_hop: hop },
                None => return Err(ConflictCapabilityError::InvalidCursor),
            };
            ((index + 1, 0), limit)
        } else {
            (route_end, crate::DownstreamClearanceLimit::RouteEnd)
        };
        let distance = |point| {
            exact_route_distance_mm(&compiled.edges, lengths, gate_point, point)
                .ok_or(ConflictCapabilityError::InvalidCursor)
        };
        let required_mm = distance(farthest_point)?
            .checked_add(u64::from(vehicle_length_mm))
            .ok_or(ConflictCapabilityError::InvalidCursor)?;
        let physical_mm = distance(physical_point)?;
        let (available_mm, limit) = if physical_mm <= finite_mm {
            (physical_mm, physical_limit)
        } else {
            (
                finite_mm,
                crate::DownstreamClearanceLimit::BeyondFiniteDistance,
            )
        };
        if required_mm > available_mm {
            return Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: gate_hop_u32,
                    gate,
                    limit,
                    deficit_mm: required_mm - available_mm,
                },
            ));
        }
    }
    Ok(())
}

const OCCUPANCY_INTERVAL_CAP: usize = 16;

/// 车身最多跨过的边数。每条边至少 `MIN_LANE_EDGE_LENGTH_MM`，再留出首尾两段不满一条边的余量。
pub(crate) fn body_interval_slots(length_mm: u32) -> usize {
    let min_edge = laneflow_static_contract::MIN_LANE_EDGE_LENGTH_MM;
    let spanned = length_mm.div_ceil(min_edge).saturating_add(1);
    usize::try_from(spanned).unwrap_or(usize::MAX)
}

#[cfg(test)]
#[test]
fn body_interval_slots_follow_the_shortest_legal_edge() {
    assert_eq!(body_interval_slots(0), 1);
    assert_eq!(body_interval_slots(4_500), 46);
    assert_eq!(body_interval_slots(128_000), 1_281);
    assert!(body_interval_slots(128_000) < 128_001);
}
type OccupancyInterval = (LaneEdgeOrdinal, u32, u32);
type OccupancyStack = ([OccupancyInterval; OCCUPANCY_INTERVAL_CAP], usize, bool);

/// 从前杠位置沿路线向车尾逐边展开车身占用区间并回调；下标或长度缺失返回 `None`。
pub(crate) fn for_each_occupancy_interval(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    mut index: usize,
    mut end: u32,
    mut remaining: u32,
    mut visit: impl FnMut(LaneEdgeOrdinal, u32, u32),
) -> Option<()> {
    while remaining > 0 {
        let edge = *edges.get(index)?;
        let edge_length = *lengths.get(edge.index())?;
        let start = end.saturating_sub(remaining);
        let hi = end.min(edge_length);
        if hi > start {
            visit(edge, start, hi);
        }
        remaining = remaining.saturating_sub(hi.saturating_sub(start));
        if remaining == 0 || index == 0 {
            break;
        }
        index -= 1;
        end = *lengths.get(edges.get(index)?.index())?;
    }
    Some(())
}

/// 准入使用实际车身，加上零进度前杠的退化入口点。
/// 同一点不能同时生成两辆车，否则它们在下一拍会一起进入同一非空区间。
/// 跟车候选也保留此点，使其他 incoming branch 看见已经进入共享边的车辆。
pub(crate) fn for_each_admission_interval(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    index: usize,
    progress: u32,
    length: u32,
    mut visit: impl FnMut(LaneEdgeOrdinal, u32, u32),
) -> Option<()> {
    if progress == 0 && length > 0 {
        let edge = *edges.get(index)?;
        lengths.get(edge.index())?;
        visit(edge, 0, 0);
    }
    for_each_occupancy_interval(lengths, edges, index, progress, length, visit)
}

/// 两个准入区间是否重叠；同为一点的零进度退化入口视为重叠。
pub(crate) fn admission_intervals_overlap(a_lo: u32, a_hi: u32, b_lo: u32, b_hi: u32) -> bool {
    (a_lo == a_hi && b_lo == b_hi && a_lo == b_lo) || (a_lo < b_hi && b_lo < a_hi)
}

fn occupancy_intervals_stack(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    index: usize,
    end: u32,
    remaining: u32,
) -> Option<OccupancyStack> {
    let mut intervals = [(LaneEdgeOrdinal::from_raw(0), 0, 0); OCCUPANCY_INTERVAL_CAP];
    let mut count = 0;
    let mut overflow = false;
    for_each_occupancy_interval(lengths, edges, index, end, remaining, |edge, lo, hi| {
        if count < OCCUPANCY_INTERVAL_CAP {
            intervals[count] = (edge, lo, hi);
            count += 1;
        } else {
            overflow = true;
        }
    })?;
    Some((intervals, count, overflow))
}

#[cfg(test)]
fn occupancy_intervals_vec(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    index: usize,
    end: u32,
    remaining: u32,
) -> Option<Vec<OccupancyInterval>> {
    let mut intervals = Vec::new();
    for_each_occupancy_interval(lengths, edges, index, end, remaining, |edge, lo, hi| {
        intervals.push((edge, lo, hi));
    })?;
    Some(intervals)
}

#[cfg(test)]
fn occupancy_slices_overlap(left: &[OccupancyInterval], right: &[OccupancyInterval]) -> bool {
    left.iter().any(|(edge, a_lo, a_hi)| {
        right
            .iter()
            .any(|(other, b_lo, b_hi)| *edge == *other && *a_lo < *b_hi && *b_lo < *a_hi)
    })
}

/// 两个 route cursor 展开的完整车身物理 footprint 是否逐项相等。
///
/// 短车身走固定栈；超过 16 个物理区间时才按 route occurrence 上界可失败预留。
#[allow(clippy::too_many_arguments)]
pub(crate) fn occupancy_footprints_equal(
    lengths: &[u32],
    a_edges: &[LaneEdgeOrdinal],
    a_index: usize,
    a_progress: u32,
    a_length: u32,
    b_edges: &[LaneEdgeOrdinal],
    b_index: usize,
    b_progress: u32,
    b_length: u32,
) -> Result<bool, ()> {
    let Some((left, left_n, left_overflow)) =
        occupancy_intervals_stack(lengths, a_edges, a_index, a_progress, a_length)
    else {
        return Ok(false);
    };
    let Some((right, right_n, right_overflow)) =
        occupancy_intervals_stack(lengths, b_edges, b_index, b_progress, b_length)
    else {
        return Ok(false);
    };
    if !left_overflow && !right_overflow {
        return Ok(left[..left_n] == right[..right_n]);
    }

    let mut left_full = Vec::new();
    left_full.try_reserve_exact(a_edges.len()).map_err(|_| ())?;
    for_each_occupancy_interval(
        lengths,
        a_edges,
        a_index,
        a_progress,
        a_length,
        |edge, lo, hi| left_full.push((edge, lo, hi)),
    )
    .ok_or(())?;
    let mut right_full = Vec::new();
    right_full
        .try_reserve_exact(b_edges.len())
        .map_err(|_| ())?;
    for_each_occupancy_interval(
        lengths,
        b_edges,
        b_index,
        b_progress,
        b_length,
        |edge, lo, hi| right_full.push((edge, lo, hi)),
    )
    .ok_or(())?;
    Ok(left_full == right_full)
}

/// 测试用：两个 route cursor 展开的车身物理 footprint 是否重叠。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn bodies_overlap(
    lengths: &[u32],
    a_edges: &[LaneEdgeOrdinal],
    a_index: usize,
    a_progress: u32,
    a_length: u32,
    b_edges: &[LaneEdgeOrdinal],
    b_index: usize,
    b_progress: u32,
    b_length: u32,
) -> bool {
    // 空车身不制造路线外的负坐标，但重合的零进度前杠仍共享同一入口点。
    if a_progress == 0
        && b_progress == 0
        && a_length > 0
        && b_length > 0
        && a_edges
            .get(a_index)
            .is_some_and(|edge| Some(edge) == b_edges.get(b_index))
    {
        return true;
    }
    let Some((left, left_n, left_overflow)) =
        occupancy_intervals_stack(lengths, a_edges, a_index, a_progress, a_length)
    else {
        return false;
    };
    let Some((right, right_n, right_overflow)) =
        occupancy_intervals_stack(lengths, b_edges, b_index, b_progress, b_length)
    else {
        return false;
    };
    if left_overflow || right_overflow {
        let Some(left) = occupancy_intervals_vec(lengths, a_edges, a_index, a_progress, a_length)
        else {
            return false;
        };
        let Some(right) = occupancy_intervals_vec(lengths, b_edges, b_index, b_progress, b_length)
        else {
            return false;
        };
        return occupancy_slices_overlap(&left, &right);
    }
    occupancy_slices_overlap(&left[..left_n], &right[..right_n])
}

/// 前车占用相对后车前保险杠的间隙。走完占用才返回 `Some`；中途失败丢弃局部结果。
/// 后车剩余边序列上每一次同名边出现都计入，取最近间隙。
#[allow(clippy::too_many_arguments)]
pub(crate) fn occupancy_front_gap(
    lengths: &[u32],
    follower_edges: &[LaneEdgeOrdinal],
    follower_index: usize,
    follower_progress: u32,
    leader_edges: &[LaneEdgeOrdinal],
    leader_index: usize,
    leader_progress: u32,
    leader_length: u32,
) -> Option<i64> {
    occupancy_front_contact(
        lengths,
        follower_edges,
        follower_index,
        follower_progress,
        leader_edges,
        leader_index,
        leader_progress,
        leader_length,
    )
    .map(|(gap_mm, _)| gap_mm)
}

/// 同 [`occupancy_front_gap`]，并给出从这一位置到前车车头的车身长度。
///
/// 前车从其他来路驶入、车尾还在原来的边上时，两者都只算到汇入点；它的路线从车身中段开始时，只算到
/// 路线起点。
#[allow(clippy::too_many_arguments)]
pub(crate) fn occupancy_front_contact(
    lengths: &[u32],
    follower_edges: &[LaneEdgeOrdinal],
    follower_index: usize,
    follower_progress: u32,
    leader_edges: &[LaneEdgeOrdinal],
    leader_index: usize,
    leader_progress: u32,
    leader_length: u32,
) -> Option<(i64, i64)> {
    let mut nearest: Option<(i64, i64)> = None;
    let mut body_mm = 0;
    for_each_admission_interval(
        lengths,
        leader_edges,
        leader_index,
        leader_progress,
        leader_length,
        |edge, lo, hi| {
            // 占用从车头向车尾逐边给出。
            body_mm += i64::from(hi) - i64::from(lo);
            for (found, candidate) in follower_edges.iter().enumerate().skip(follower_index) {
                if *candidate != edge {
                    continue;
                }
                let bumper = if found == follower_index {
                    if hi <= follower_progress {
                        continue;
                    }
                    i64::from(lo) - i64::from(follower_progress)
                } else {
                    let Some(front_to_rear) = remaining_along_route_i64(
                        lengths,
                        follower_edges,
                        follower_index,
                        follower_progress,
                        found,
                        lo,
                    ) else {
                        continue;
                    };
                    front_to_rear
                };
                if nearest.is_none_or(|(gap_mm, _)| bumper < gap_mm) {
                    nearest = Some((bumper, body_mm));
                }
            }
        },
    )?;
    nearest
}

/// 占用/投影有符号间隙（ADR 0028）。`i64` 只服务空隙，不是把路线前缀加宽到 `u64` 的先例。
pub(crate) fn remaining_along_route_i64(
    lengths: &[u32],
    edges: &[LaneEdgeOrdinal],
    from_index: usize,
    from_progress: u32,
    to_index: usize,
    to_progress: u32,
) -> Option<i64> {
    if to_index < from_index || (to_index == from_index && to_progress < from_progress) {
        return None;
    }
    if to_index == from_index {
        return Some(i64::from(to_progress) - i64::from(from_progress));
    }
    let from_edge = *edges.get(from_index)?;
    let mut distance = i64::from(*lengths.get(from_edge.index())?) - i64::from(from_progress);
    for edge in edges.get(from_index + 1..to_index)? {
        distance = distance.checked_add(i64::from(*lengths.get(edge.index())?))?;
    }
    distance.checked_add(i64::from(to_progress))
}

/// 当前进度到路终。O(1) 读后缀列再扣边内进度；不上 `u64`。
pub(crate) fn remaining_to_route_end(
    remaining_to_end: BoundedDistance,
    from_progress: u32,
) -> BoundedDistance {
    remaining_to_end.saturating_sub(from_progress)
}

/// 当前进度到目标边起点。两端后缀相减，不扫剩余边。
///
/// 两端都 `BeyondFinite` 时差仍越界，不能恢复近处有限窗口；限速下降用
/// [`distance_to_occurrence_start`]。
#[cfg(test)]
pub(crate) fn remaining_to_occurrence_start(
    remaining_to_end: &[BoundedDistance],
    from_index: usize,
    from_progress: u32,
    to_index: usize,
) -> Option<BoundedDistance> {
    if to_index < from_index {
        return None;
    }
    let from = remaining_to_end.get(from_index).copied()?;
    let to = remaining_to_end.get(to_index).copied()?;
    Some(
        from.saturating_sub(from_progress)
            .saturating_sub_bounded(to),
    )
}

/// 当前进度到目标边起点。用分段 `u32` 坐标算查询窗口，不上 `u64`。
///
/// 窗口本身溢出才是 `BeyondFinite`；路终越界不影响近处有限距离。
pub(crate) fn distance_to_occurrence_start(
    segments: &[u32],
    offsets: &[u32],
    totals: &[u32],
    from_index: usize,
    from_progress: u32,
    to_index: usize,
) -> Option<BoundedDistance> {
    if to_index < from_index {
        return None;
    }
    let from_seg = usize::try_from(*segments.get(from_index)?).ok()?;
    let to_seg = usize::try_from(*segments.get(to_index)?).ok()?;
    if to_seg < from_seg {
        return None;
    }
    let from_off = offsets.get(from_index)?.checked_add(from_progress)?;
    let to_off = *offsets.get(to_index)?;
    if from_seg == to_seg {
        return Some(BoundedDistance::Finite(to_off.saturating_sub(from_off)));
    }
    let from_total = *totals.get(from_seg)?;
    let mut distance = BoundedDistance::Finite(from_total.checked_sub(from_off)?);
    for total in totals.get(from_seg + 1..to_seg)? {
        distance = distance.add_u32(*total);
    }
    Some(distance.add_u32(to_off))
}

/// 当前 route cursor 到目标 occurrence 内 exact progress 的分段有界距离。
pub(crate) fn distance_to_occurrence_progress(
    segments: &[u32],
    offsets: &[u32],
    totals: &[u32],
    from_index: usize,
    from_progress: u32,
    to_index: usize,
    to_progress: u32,
) -> Option<BoundedDistance> {
    if to_index < from_index {
        return None;
    }
    let from_seg = usize::try_from(*segments.get(from_index)?).ok()?;
    let to_seg = usize::try_from(*segments.get(to_index)?).ok()?;
    if to_seg < from_seg {
        return None;
    }
    let from_off = offsets.get(from_index)?.checked_add(from_progress)?;
    let to_off = offsets.get(to_index)?.checked_add(to_progress)?;
    if from_seg == to_seg {
        return Some(BoundedDistance::Finite(to_off.checked_sub(from_off)?));
    }
    let from_total = *totals.get(from_seg)?;
    let mut distance = BoundedDistance::Finite(from_total.checked_sub(from_off)?);
    for total in totals.get(from_seg + 1..to_seg)? {
        distance = distance.add_u32(*total);
    }
    Some(distance.add_u32(to_off))
}

#[cfg(test)]
mod unique_entry_path_match_tests {
    use super::*;
    use laneflow_static_contract::LaneEdgeOrdinal;

    fn edge(raw: u32) -> LaneEdgeOrdinal {
        LaneEdgeOrdinal::from_raw(raw)
    }

    fn path(raw: u32) -> ManeuverPathOrdinal {
        ManeuverPathOrdinal::from_raw(raw)
    }

    #[test]
    fn remaining_abd_selects_path_abd_not_abc() {
        let abc = [edge(0), edge(1), edge(2)];
        let abd = [edge(0), edge(1), edge(3)];
        let remaining = [edge(0), edge(1), edge(3)];
        let matched = unique_entry_path_match_filtered(
            &remaining,
            [(path(0), abc.as_slice()), (path(1), abd.as_slice())],
        )
        .expect("unique");
        assert_eq!(matched, Some(path(1)));
    }

    #[test]
    fn remaining_abc_selects_path_abc() {
        let abc = [edge(0), edge(1), edge(2)];
        let abd = [edge(0), edge(1), edge(3)];
        let remaining = [edge(0), edge(1), edge(2)];
        let matched = unique_entry_path_match_filtered(
            &remaining,
            [(path(0), abc.as_slice()), (path(1), abd.as_slice())],
        )
        .expect("unique");
        assert_eq!(matched, Some(path(0)));
    }

    #[test]
    fn two_prefix_matches_are_ambiguous() {
        let short = [edge(0), edge(1), edge(2)];
        let long = [edge(0), edge(1), edge(2), edge(3)];
        let remaining = [edge(0), edge(1), edge(2), edge(3)];
        assert_eq!(
            unique_entry_path_match_filtered(
                &remaining,
                [(path(0), short.as_slice()), (path(1), long.as_slice())],
            ),
            Err(RouteError::AmbiguousManeuver)
        );
    }

    #[test]
    fn entry_without_complete_path_is_mismatch() {
        let abc = [edge(0), edge(1), edge(2)];
        let abd = [edge(0), edge(1), edge(3)];
        let remaining = [edge(0), edge(1)];
        assert_eq!(
            unique_entry_path_match_filtered(
                &remaining,
                [(path(0), abc.as_slice()), (path(1), abd.as_slice())],
            ),
            Err(RouteError::ManeuverMismatch)
        );
    }

    #[test]
    fn no_entry_candidate_is_not_a_maneuver_start() {
        let remaining = [edge(0), edge(1)];
        assert_eq!(unique_entry_path_match_filtered(&remaining, []), Ok(None));
    }

    #[test]
    fn duplicate_same_path_is_unique() {
        let abc = [edge(0), edge(1), edge(2)];
        let remaining = [edge(0), edge(1), edge(2)];
        let matched = unique_entry_path_match_filtered(
            &remaining,
            [(path(0), abc.as_slice()), (path(0), abc.as_slice())],
        )
        .expect("unique");
        assert_eq!(matched, Some(path(0)));
    }

    #[test]
    fn overlapping_internal_coverage_is_mismatch() {
        let mut coverage = [None, None, None, None];
        claim_internal_coverage(&mut coverage, 0, 3, path(0)).unwrap();
        assert_eq!(
            claim_internal_coverage(&mut coverage, 1, 3, path(1)),
            Err(RouteError::ManeuverMismatch)
        );
    }

    #[test]
    fn adjacent_occurrences_do_not_share_internal_slots() {
        let mut coverage = [None, None, None, None, None];
        claim_internal_coverage(&mut coverage, 0, 2, path(0)).unwrap();
        claim_internal_coverage(&mut coverage, 2, 4, path(1)).unwrap();
        assert_eq!(coverage[1], Some(path(0)));
        assert_eq!(coverage[2], None);
        assert_eq!(coverage[3], Some(path(1)));
    }

    #[test]
    fn hop_ranges_touching_at_exit_do_not_overlap() {
        assert!(!hop_ranges_overlap(0, 2, 2, 4));
        assert!(hop_ranges_overlap(0, 3, 2, 4));
    }

    #[test]
    fn occurrence_starting_on_last_internal_is_mismatch() {
        let mut coverage = [None, None, None, None];
        record_occurrence(&mut coverage, &[], 0, 3, path(0)).unwrap();
        let recorded = [ManeuverOccurrence {
            path: path(0),
            entry_route_edge_index: 0,
            exit_route_edge_index: 3,
        }];
        assert_eq!(
            record_occurrence(&mut coverage, &recorded, 2, 3, path(1)),
            Err(RouteError::ManeuverMismatch)
        );
    }

    #[test]
    fn record_adjacent_occurrences_succeeds() {
        let mut coverage = [None, None, None, None, None];
        record_occurrence(&mut coverage, &[], 0, 2, path(0)).unwrap();
        let recorded = [ManeuverOccurrence {
            path: path(0),
            entry_route_edge_index: 0,
            exit_route_edge_index: 2,
        }];
        record_occurrence(&mut coverage, &recorded, 2, 4, path(1)).unwrap();
    }
}

#[cfg(test)]
pub(crate) mod compile_route_tests {
    use super::*;
    use std::sync::Arc;

    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    #[test]
    fn waiting_maneuver_bits_follow_occurrences_cross_words_and_account_capacity() {
        let world = crate::kernel::waiting::tests::multi_gate_world(1);
        let state = world.vehicle(world.live_vehicles()[0]).unwrap();
        let mut compiled = world.state.compiled_route(state.route).unwrap().clone();
        let mut waiting = compiled.waiting[0];
        waiting.maneuver_index = 1;
        let maneuvers = [
            ManeuverOccurrence {
                path: ManeuverPathOrdinal::from_raw(0),
                entry_route_edge_index: 0,
                exit_route_edge_index: 2,
            },
            ManeuverOccurrence {
                path: ManeuverPathOrdinal::from_raw(0),
                entry_route_edge_index: 63,
                exit_route_edge_index: 66,
            },
        ];
        compiled.edges = vec![compiled.edges[0]; 67];
        compiled.waiting = vec![waiting];
        compiled.waiting_maneuver_bits = Box::default();
        let empty_bytes = compiled.retained_logical_bytes();
        compiled.waiting_maneuver_bits =
            compile_waiting_maneuver_bits(67, &maneuvers, &[waiting]).unwrap();
        assert_eq!(compiled.waiting_maneuver_bits.len(), 2);
        assert_eq!(
            compiled.retained_logical_bytes() - empty_bytes,
            crate::kernel::state::slice_bytes(&compiled.waiting_maneuver_bits)
        );
        for hop in 0..67 {
            assert_eq!(
                compiled.waiting_maneuver_at_hop(hop),
                Some((63..66).contains(&hop)),
                "hop={hop}"
            );
        }
        assert_eq!(compiled.waiting_maneuver_at_hop(67), None);
        assert!(
            compile_waiting_maneuver_bits(67, &maneuvers, &[])
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            with_route_allocation_failure_after(0, || compile_waiting_maneuver_bits(
                67,
                &maneuvers,
                &[waiting]
            )),
            Err(RouteError::AllocationFailed)
        );
    }

    fn revision() -> Arc<laneflow_static_network::SharedNetworkRevision> {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
        build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap()
    }

    #[test]
    fn s1_fixture_compiles_the_single_maneuver_path() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        let compiled =
            compile_route(revision.as_ref(), path.edges(), 0, u64::MAX).expect("compile");
        assert_eq!(compiled.maneuvers.len(), 1);
        assert_eq!(compiled.maneuvers[0].path, ManeuverPathOrdinal::from_raw(0));
        assert_eq!(compiled.maneuvers[0].entry_route_edge_index, 0);
        assert_eq!(
            compiled.maneuvers[0].exit_route_edge_index,
            u32::try_from(path.edges().len() - 1).expect("path length")
        );
        assert_eq!(
            compiled.hop_gate.first().copied().flatten(),
            path.maneuver_gates().first().copied()
        );
        let lengths = traffic.lane_lengths_millimetres();
        let mut expected = BoundedDistance::Finite(0);
        for index in (0..path.edges().len()).rev() {
            expected = expected.add_u32(*lengths.get(path.edges()[index].index()).unwrap());
            assert_eq!(compiled.remaining_to_end[index], expected);
        }
        assert_eq!(
            remaining_to_route_end(compiled.remaining_to_end[0], 0),
            compiled.remaining_to_end[0]
        );
        let hop_count = path.edges().len().saturating_sub(1);
        assert_eq!(compiled.hop_gate.len(), hop_count);
        assert_eq!(compiled.next_controlled.len(), hop_count);
        assert_eq!(compiled.nearest_motion_barriers.len(), path.edges().len());
        if let Some(gate) = compiled.hop_gate.first().copied().flatten() {
            let next = compiled
                .next_controlled
                .first()
                .copied()
                .flatten()
                .expect("first hop with a gate is controlled");
            assert_eq!(next.hop, 0);
            assert_eq!(next.gate, gate);
            let suffix = remaining_to_occurrence_start(
                &compiled.remaining_to_end,
                0,
                0,
                usize::try_from(next.hop).expect("hop") + 1,
            );
            if matches!(suffix, Some(BoundedDistance::Finite(_))) {
                assert_eq!(suffix, Some(next.distance_from_hop_start));
            }
        }
    }

    #[test]
    fn every_conflict_anchor_has_one_exact_route_position() {
        let revision = revision();
        let path = revision
            .traffic()
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        assert_eq!(path.edges().len(), 3, "fixture shape");
        let occurrence = ManeuverOccurrence {
            path: ManeuverPathOrdinal::from_raw(0),
            entry_route_edge_index: 2,
            exit_route_edge_index: 4,
        };
        let gate = path.maneuver_gates()[0];
        assert_eq!(
            map_conflict_anchor(
                revision.as_ref(),
                6,
                occurrence,
                ConflictPathAnchor::Gate(gate)
            ),
            Ok(RoutePosition {
                route_edge_index: 3,
                progress_mm: 0,
            })
        );
        assert_eq!(
            map_conflict_anchor(
                revision.as_ref(),
                6,
                occurrence,
                ConflictPathAnchor::EdgeBoundary(0),
            ),
            Ok(RoutePosition {
                route_edge_index: 2,
                progress_mm: 0,
            })
        );
        assert_eq!(
            map_conflict_anchor(
                revision.as_ref(),
                6,
                occurrence,
                ConflictPathAnchor::EdgeBoundary(1),
            ),
            Ok(RoutePosition {
                route_edge_index: 3,
                progress_mm: 0,
            })
        );
        assert_eq!(
            map_conflict_anchor(
                revision.as_ref(),
                6,
                occurrence,
                ConflictPathAnchor::EdgeBoundary(3),
            ),
            Ok(RoutePosition {
                route_edge_index: 5,
                progress_mm: 0,
            })
        );
        let terminal_length = revision.traffic().lane_lengths_millimetres()
            [path.edges().last().expect("last edge").index()];
        assert_eq!(
            map_conflict_anchor(
                revision.as_ref(),
                5,
                occurrence,
                ConflictPathAnchor::EdgeBoundary(3),
            ),
            Ok(RoutePosition {
                route_edge_index: 4,
                progress_mm: terminal_length,
            })
        );
        assert_eq!(
            map_conflict_anchor(
                revision.as_ref(),
                6,
                occurrence,
                ConflictPathAnchor::Interior {
                    path_edge_index: 1,
                    progress_millimetres: 1,
                },
            ),
            Ok(RoutePosition {
                route_edge_index: 3,
                progress_mm: 1,
            })
        );
    }

    #[test]
    fn conflict_multiplicity_sorts_ranges_and_uses_max_clearance() {
        let occurrence = |stream: u32,
                          passage_local_index: u32,
                          maneuver_index: u32,
                          admission_hop: u32,
                          route_edge_index: u32,
                          entry_mm: u32,
                          clearance_mm: u32| ConflictPassageOccurrence {
            stream: ParticipantStreamOrdinal::from_raw(stream),
            passage_local_index,
            zone: ConflictZoneOrdinal::from_raw(passage_local_index),
            maneuver_index,
            admission_hop,
            entry: RoutePosition {
                route_edge_index,
                progress_mm: entry_mm,
            },
            clearance: RoutePosition {
                route_edge_index,
                progress_mm: clearance_mm,
            },
        };
        let conflicts = vec![
            occurrence(1, 1, 1, 3, 4, 6_500, 10_000),
            occurrence(0, 0, 0, 0, 1, 2_000, 6_000),
            occurrence(1, 0, 1, 3, 4, 3_000, 7_000),
            occurrence(0, 1, 1, 3, 4, 5_000, 11_000),
            occurrence(1, 0, 0, 0, 1, 3_000, 7_000),
            occurrence(0, 1, 0, 0, 1, 5_000, 11_000),
            occurrence(0, 0, 1, 3, 4, 2_000, 6_000),
            occurrence(1, 1, 0, 0, 1, 6_500, 10_000),
        ];

        let (conflicts, ranges, final_clearance) =
            finalize_conflicts(conflicts, 6).expect("finalize repeated conflicts");
        assert_eq!(
            ranges,
            [
                ConflictGateRange { start: 0, len: 4 },
                ConflictGateRange { start: 4, len: 0 },
                ConflictGateRange { start: 4, len: 0 },
                ConflictGateRange { start: 4, len: 4 },
                ConflictGateRange { start: 8, len: 0 },
                ConflictGateRange { start: 8, len: 0 },
            ]
        );
        assert_eq!(
            conflicts
                .iter()
                .map(|value| (
                    value.maneuver_index,
                    value.stream.raw(),
                    value.passage_local_index,
                ))
                .collect::<Vec<_>>(),
            [
                (0, 0, 0),
                (0, 1, 0),
                (0, 0, 1),
                (0, 1, 1),
                (1, 0, 0),
                (1, 1, 0),
                (1, 0, 1),
                (1, 1, 1),
            ]
        );
        assert_eq!(
            final_clearance,
            Some((
                RoutePosition {
                    route_edge_index: 4,
                    progress_mm: 11_000,
                },
                6,
            )),
            "final clearance is the maximum exit, not the last sorted entry",
        );
    }

    #[test]
    fn conflict_vector_and_gate_range_allocation_failpoints_are_closed() {
        assert_eq!(
            with_route_allocation_failure_after(0, || try_conflict_occurrence_vec(1)),
            Err(RouteError::AllocationFailed),
        );
        assert_eq!(
            with_route_allocation_failure_after(0, || finalize_conflicts(Vec::new(), 1)),
            Err(RouteError::AllocationFailed),
        );
    }

    #[test]
    fn millimetre_rear_clearance_matches_unrounded_positions_across_repeated_edges() {
        let a = LaneEdgeOrdinal::from_raw(0);
        let b = LaneEdgeOrdinal::from_raw(1);
        let edges = [a, b, a];
        let lengths = [5, 3];
        // (出现下标，边内毫米，沿整条路线的毫米)；接缝为下游出现位置零点。
        let points = [
            (0, 0, 0),
            (0, 2, 2),
            (1, 0, 5),
            (1, 2, 7),
            (2, 0, 8),
            (2, 2, 10),
        ];
        for (front_index, front_mm, front_absolute_mm) in points {
            for carry_um in [0, 1, 999] {
                for length_mm in [0, 1, 3, 5, 8, 14] {
                    let rear_um = (i64::from(front_absolute_mm) - i64::from(length_mm)) * 1_000
                        + i64::from(carry_um);
                    for (index, progress_mm, target_absolute_mm) in points {
                        let target = RoutePosition {
                            route_edge_index: index,
                            progress_mm,
                        };
                        assert_eq!(
                            super::vehicle_rear_at_or_beyond(
                                &lengths,
                                &edges,
                                front_index as usize,
                                front_mm,
                                carry_um,
                                length_mm,
                                target
                            ),
                            Some(rear_um >= i64::from(target_absolute_mm) * 1_000),
                            "front {front_index}/{front_mm}/{carry_um}, length {length_mm}, target {target:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn three_a_rear_clears_on_the_integer_millimetre_at_the_next_occurrence() {
        let revision = revision();
        let path = revision
            .traffic()
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        let final_clearance = RoutePosition {
            route_edge_index: 2,
            progress_mm: 0,
        };
        let compiled = CompiledRoute {
            edges: path.edges().to_vec(),
            handoff_windows: Box::default(),
            maneuvers: Vec::new(),
            hop_gate: Vec::new(),
            gate_hops: Vec::new(),
            remaining_to_end: Vec::new(),
            occurrence_segments: Box::default(),
            occurrence_offsets: Box::default(),
            segment_totals: Box::default(),
            edge_occurrence_index: Box::default(),
            next_controlled: Vec::new(),
            speed_limit_drop: Vec::new(),
            waiting: Vec::new(),
            conflicts: vec![ConflictPassageOccurrence {
                stream: ParticipantStreamOrdinal::from_raw(7),
                passage_local_index: 3,
                zone: ConflictZoneOrdinal::from_raw(5),
                maneuver_index: 0,
                admission_hop: 0,
                entry: RoutePosition {
                    route_edge_index: 1,
                    progress_mm: 1,
                },
                clearance: final_clearance,
            }],
            conflict_gate_ranges: vec![ConflictGateRange { start: 0, len: 1 }],
            final_conflict_clearance: Some((final_clearance, 0)),
            nearest_motion_barriers: Vec::new(),
            waiting_maneuver_bits: Box::default(),
            hops: Vec::new(),
            diverges: Default::default(),
        };
        assert_eq!(
            compiled.retained_logical_bytes(),
            logical_vec_bytes::<LaneEdgeOrdinal>(3)
                + logical_vec_bytes::<ConflictPassageOccurrence>(1)
                + logical_vec_bytes::<ConflictGateRange>(1)
        );
        let lengths = revision.traffic().lane_lengths_millimetres();

        assert_eq!(
            check_conflict_capability(&compiled, lengths, 2, 4_499, 999, 4_500),
            Err(ConflictCapabilityError::AuthorityRequired),
            "one micrometre before clearance requires pre-existing authority",
        );
        assert_eq!(
            check_conflict_capability(&compiled, lengths, 2, 4_500, 0, 4_500),
            Ok(())
        );
        assert_eq!(
            check_conflict_capability(&compiled, lengths, 2, 4_500, 1, 4_500),
            Ok(())
        );
        assert_eq!(
            check_conflict_capability(&compiled, lengths, 2, 4_500, 0, 4_499),
            Ok(()),
            "a shorter vehicle clears the same passage earlier",
        );
        assert!(matches!(
            check_conflict_capability(&compiled, lengths, 2, 4_500, 0, 4_501),
            Err(ConflictCapabilityError::AuthorityRequired)
        ));

        let previous_length = lengths[path.edges()[1].index()];
        assert_eq!(
            check_conflict_capability(&compiled, lengths, 1, previous_length, 0, 0),
            check_conflict_capability(&compiled, lengths, 2, 0, 0, 0),
            "previous edge end and next edge zero are one canonical position",
        );
        assert_eq!(
            check_conflict_capability(&compiled, lengths, 1, previous_length, 1, 0),
            Err(ConflictCapabilityError::InvalidCursor),
        );
    }

    #[test]
    fn downstream_clearance_checks_exact_short_extra_repeated_and_passed() {
        let e0 = LaneEdgeOrdinal::from_raw(0);
        let e1 = LaneEdgeOrdinal::from_raw(1);
        let e2 = LaneEdgeOrdinal::from_raw(2);
        let e3 = LaneEdgeOrdinal::from_raw(3);
        let g0 = ManeuverGateOrdinal::from_raw(10);
        let g1 = ManeuverGateOrdinal::from_raw(11);
        let lengths = [13_000_u32, 13_000, 5_000, 1_000];
        let base_route = |clearance_mm: u32, with_next_gate: bool| CompiledRoute {
            edges: vec![e0, e1, e2, e3],
            handoff_windows: Box::default(),
            maneuvers: Vec::new(),
            hop_gate: vec![Some(g0), with_next_gate.then_some(g1), None],
            gate_hops: if with_next_gate { vec![0, 1] } else { vec![0] },
            remaining_to_end: Vec::new(),
            occurrence_segments: Box::default(),
            occurrence_offsets: Box::default(),
            segment_totals: Box::default(),
            edge_occurrence_index: Box::default(),
            next_controlled: Vec::new(),
            speed_limit_drop: Vec::new(),
            waiting: Vec::new(),
            conflicts: vec![ConflictPassageOccurrence {
                stream: ParticipantStreamOrdinal::from_raw(0),
                passage_local_index: 0,
                zone: ConflictZoneOrdinal::from_raw(0),
                maneuver_index: 0,
                admission_hop: 0,
                entry: RoutePosition {
                    route_edge_index: 1,
                    progress_mm: 1_000,
                },
                clearance: RoutePosition {
                    route_edge_index: 1,
                    progress_mm: clearance_mm,
                },
            }],
            conflict_gate_ranges: vec![
                ConflictGateRange { start: 0, len: 1 },
                ConflictGateRange::default(),
                ConflictGateRange::default(),
            ],
            final_conflict_clearance: Some((
                RoutePosition {
                    route_edge_index: 1,
                    progress_mm: clearance_mm,
                },
                0,
            )),
            nearest_motion_barriers: Vec::new(),
            waiting_maneuver_bits: Box::default(),
            hops: Vec::new(),
            diverges: Default::default(),
        };

        // NextGate 边界：13_000 - 8_500 = 4_500（恰够）、4_501（差 1 mm）、4_499（多 1 mm）。
        let next_gate_route = base_route(8_500, true);
        assert_eq!(
            check_conflict_capability(&next_gate_route, &lengths, 0, 0, 0, 4_500),
            Ok(())
        );
        assert_eq!(
            check_conflict_capability(&next_gate_route, &lengths, 0, 0, 0, 4_499),
            Ok(())
        );
        assert_eq!(
            check_conflict_capability(&next_gate_route, &lengths, 0, 0, 0, 4_501),
            Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: 0,
                    gate: g0,
                    limit: crate::DownstreamClearanceLimit::NextGate { hop: 1, gate: g1 },
                    deficit_mm: 1,
                }
            ))
        );
        // 清空点本身已越过下一道门时，长度差包含超出量与车长。
        let mut past_next_gate = base_route(11_000, true);
        past_next_gate.conflicts[0].clearance = RoutePosition {
            route_edge_index: 2,
            progress_mm: 200,
        };
        assert_eq!(
            check_conflict_capability(&past_next_gate, &lengths, 0, 0, 0, 4_500),
            Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: 0,
                    gate: g0,
                    limit: crate::DownstreamClearanceLimit::NextGate { hop: 1, gate: g1 },
                    deficit_mm: 4_700,
                }
            ))
        );

        // RouteEnd 边界：13_000 - 11_000 + 5_000 + 1_000 = 8_000 mm。
        let route_end_route = base_route(11_000, false);
        assert_eq!(
            check_conflict_capability(&route_end_route, &lengths, 0, 0, 0, 8_000),
            Ok(())
        );
        assert_eq!(
            check_conflict_capability(&route_end_route, &lengths, 0, 0, 0, 8_001),
            Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: 0,
                    gate: g0,
                    limit: crate::DownstreamClearanceLimit::RouteEnd,
                    deficit_mm: 1,
                }
            ))
        );

        // 已通过的门（车尾已清空）不拒绝；重复经过的第二道门仍会检出不足。
        let short_first = base_route(11_000, true);
        assert_eq!(
            check_conflict_capability(&short_first, &lengths, 2, 4_500, 0, 4_500),
            Ok(()),
            "already cleared gate 0 is skipped"
        );
        let repeated = CompiledRoute {
            edges: vec![e0, e1, e2, e0, e1],
            handoff_windows: Box::default(),
            maneuvers: Vec::new(),
            hop_gate: vec![Some(g0), None, None, Some(g0)],
            gate_hops: vec![0, 3],
            remaining_to_end: Vec::new(),
            occurrence_segments: Box::default(),
            occurrence_offsets: Box::default(),
            segment_totals: Box::default(),
            edge_occurrence_index: Box::default(),
            next_controlled: Vec::new(),
            speed_limit_drop: Vec::new(),
            waiting: Vec::new(),
            conflicts: vec![
                ConflictPassageOccurrence {
                    stream: ParticipantStreamOrdinal::from_raw(0),
                    passage_local_index: 0,
                    zone: ConflictZoneOrdinal::from_raw(0),
                    maneuver_index: 0,
                    admission_hop: 0,
                    entry: RoutePosition {
                        route_edge_index: 1,
                        progress_mm: 1_000,
                    },
                    clearance: RoutePosition {
                        route_edge_index: 1,
                        progress_mm: 11_000,
                    },
                },
                ConflictPassageOccurrence {
                    stream: ParticipantStreamOrdinal::from_raw(0),
                    passage_local_index: 0,
                    zone: ConflictZoneOrdinal::from_raw(0),
                    maneuver_index: 1,
                    admission_hop: 3,
                    entry: RoutePosition {
                        route_edge_index: 4,
                        progress_mm: 1_000,
                    },
                    clearance: RoutePosition {
                        route_edge_index: 4,
                        progress_mm: 11_000,
                    },
                },
            ],
            conflict_gate_ranges: vec![
                ConflictGateRange { start: 0, len: 1 },
                ConflictGateRange::default(),
                ConflictGateRange::default(),
                ConflictGateRange { start: 1, len: 1 },
            ],
            final_conflict_clearance: Some((
                RoutePosition {
                    route_edge_index: 4,
                    progress_mm: 11_000,
                },
                1,
            )),
            nearest_motion_barriers: Vec::new(),
            waiting_maneuver_bits: Box::default(),
            hops: Vec::new(),
            diverges: Default::default(),
        };
        // 第 1 次经过 hop=0 净空 20_000 mm 充足，第 2 次经过 hop=3 距终点仅 2_000 mm。
        assert_eq!(
            check_conflict_capability(&repeated, &lengths, 0, 0, 0, 4_500),
            Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: 3,
                    gate: g0,
                    limit: crate::DownstreamClearanceLimit::RouteEnd,
                    deficit_mm: 2_500,
                }
            ))
        );
        // 即使已持有第 1 道门授权，仍须检出后续未通过的第 2 道门不足。
        assert_eq!(
            check_conflict_capability_inner(
                &repeated,
                &lengths,
                1,
                1_000,
                0,
                4_500,
                ConflictCapabilityOptions {
                    authorized_hop: Some(0),
                    defer_authority_required: false,
                },
                ConflictCheckScope::Both { min_gap_mm: 2_000 },
            ),
            Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: 3,
                    gate: g0,
                    limit: crate::DownstreamClearanceLimit::RouteEnd,
                    deficit_mm: 2_500,
                }
            ))
        );
    }

    #[test]
    fn downstream_clearance_checks_leader_window_and_reports_tightest_bound() {
        use crate::DownstreamClearanceLimit::{BeyondFiniteDistance, RouteEnd};

        // 门后 429 条 10 km 边，有限距离上限落在尾边中间。每条边都在合法长度内。
        let gate = ManeuverGateOrdinal::from_raw(12);
        let mut edges = vec![LaneEdgeOrdinal::from_raw(0)];
        edges.extend(std::iter::repeat_n(LaneEdgeOrdinal::from_raw(1), 429));
        edges.push(LaneEdgeOrdinal::from_raw(2));
        let mut hop_gate = vec![None; 430];
        hop_gate[0] = Some(gate);
        let mut ranges = vec![ConflictGateRange::default(); 430];
        ranges[0] = ConflictGateRange { start: 0, len: 1 };
        let mut route = CompiledRoute {
            edges,
            handoff_windows: Box::default(),
            maneuvers: Vec::new(),
            hop_gate,
            gate_hops: vec![0],
            remaining_to_end: Vec::new(),
            occurrence_segments: Box::default(),
            occurrence_offsets: Box::default(),
            segment_totals: Box::default(),
            edge_occurrence_index: Box::default(),
            next_controlled: Vec::new(),
            speed_limit_drop: Vec::new(),
            waiting: Vec::new(),
            conflicts: vec![ConflictPassageOccurrence {
                stream: ParticipantStreamOrdinal::from_raw(0),
                passage_local_index: 0,
                zone: ConflictZoneOrdinal::from_raw(0),
                maneuver_index: 0,
                admission_hop: 0,
                entry: RoutePosition {
                    route_edge_index: 1,
                    progress_mm: 1,
                },
                clearance: RoutePosition {
                    route_edge_index: 430,
                    progress_mm: 0,
                },
            }],
            conflict_gate_ranges: ranges,
            final_conflict_clearance: None,
            nearest_motion_barriers: Vec::new(),
            waiting_maneuver_bits: Box::default(),
            hops: Vec::new(),
            diverges: Default::default(),
        };
        let set_clearance = |route: &mut CompiledRoute, progress_mm| {
            let clearance = RoutePosition {
                route_edge_index: 430,
                progress_mm,
            };
            route.conflicts[0].clearance = clearance;
            route.final_conflict_clearance = Some((clearance, 0));
        };
        let mut check = |min_gap_mm: u32, target_mm: u32, end_mm: u32| {
            set_clearance(&mut route, target_mm - 4_500);
            check_conflict_capability_inner(
                &route,
                &[1_000, 10_000_000, end_mm],
                0,
                1_000,
                0,
                4_500,
                ConflictCapabilityOptions::default(),
                ConflictCheckScope::Both { min_gap_mm },
            )
        };
        let rejected = |limit, deficit_mm| {
            Err(ConflictCapabilityError::DownstreamClearance(
                crate::ConflictDownstreamClearanceError {
                    gate_hop: 0,
                    gate,
                    limit,
                    deficit_mm,
                },
            ))
        };
        let max = u32::MAX - 429 * 10_000_000;
        for gap in [0_u32, 1, 2_000] {
            let cap = max - gap.saturating_sub(1);
            assert_eq!(check(gap, cap - 1, max + 1), Ok(()));
            assert_eq!(check(gap, cap, cap), Ok(()));
            assert_eq!(
                check(gap, cap + 1, max + 1),
                rejected(BeyondFiniteDistance, 1)
            );
            // 两个限制都触发时选较紧的一个，相等时保留物理边界。
            assert_eq!(
                check(gap, cap + 2, cap + 1),
                rejected(BeyondFiniteDistance, 2)
            );
            assert_eq!(check(gap, cap + 2, cap), rejected(RouteEnd, 2));
            assert_eq!(check(gap, cap + 2, cap - 1), rejected(RouteEnd, 3));
        }

        // 分阶段准入与切换重验都须使用真实车型的间距。目标本身仍可表示。
        let profiles = laneflow_static_network::ResolvedVehicleProfiles::bind(
            &revision(),
            laneflow_synth_generator::test_profiles::full(),
        )
        .unwrap();
        let profile = profiles
            .get(laneflow_static_contract::VehicleProfileOrdinal::from_raw(0))
            .expect("fixture profile");
        assert!(profile.min_gap_mm() > 1);
        let target = max - (profile.min_gap_mm() - 1) + 1;
        set_clearance(&mut route, target - profile.length_mm());
        let lengths = [1_000, 10_000_000, max];
        assert_eq!(
            check_conflict_downstream_clearance(&route, &lengths, 0, 1_000, 0, profile),
            rejected(BeyondFiniteDistance, 1),
        );
        assert_eq!(
            check_conflict_capability_with_options(
                &route,
                &lengths,
                0,
                1_000,
                0,
                profile,
                ConflictCapabilityOptions::default(),
            ),
            rejected(BeyondFiniteDistance, 1),
        );
    }

    #[test]
    fn conflict_capacity_checked_add_overflow_is_closed() {
        assert_eq!(
            checked_conflict_occurrence_total(u64::MAX, 1, u64::MAX).unwrap_err(),
            RouteError::ConflictOccurrenceCapacityExceeded {
                current: u64::MAX,
                added: 1,
                capacity: u64::MAX,
            },
        );
    }

    #[test]
    fn conflict_occurrence_10k_100k_retained_logical_bytes_are_linear() {
        let per_occurrence = logical_vec_bytes::<ConflictPassageOccurrence>(1);
        assert_eq!(
            per_occurrence,
            u64::try_from(std::mem::size_of::<ConflictPassageOccurrence>())
                .expect("type size fits u64"),
        );
        let product = per_occurrence.checked_mul(10_000).expect("10k ledger");
        let scaling = per_occurrence.checked_mul(100_000).expect("100k ledger");
        assert_eq!(scaling, product * 10);
        println!(
            "conflict-route-scale-evidence retained_logical_bytes_per_occurrence={per_occurrence} occurrences=10000/100000 retained_logical_bytes={product}/{scaling}"
        );
    }

    #[test]
    fn suffix_window_cannot_recover_nearby_finite_when_both_ends_overflow() {
        let remaining = [BoundedDistance::BeyondFinite, BoundedDistance::BeyondFinite];
        assert_eq!(
            remaining_to_occurrence_start(&remaining, 0, 999, 1),
            Some(BoundedDistance::BeyondFinite)
        );
        assert_eq!(
            BoundedDistance::Finite(6_000).saturating_sub(999),
            BoundedDistance::Finite(5_001)
        );
    }

    #[test]
    fn segmented_window_recovers_nearby_finite_across_suffix_overflow() {
        let lengths = [1_000_u32, u32::MAX];
        let (segments, offsets, totals) =
            segmented_route_coordinates(&lengths).expect("segmented coordinates");
        assert_eq!(segments.as_slice(), [0, 1]);
        assert_eq!(
            distance_to_occurrence_start(&segments, &offsets, &totals, 0, 100, 1),
            Some(BoundedDistance::Finite(900))
        );
        let remaining = [
            BoundedDistance::Finite(1_000).add_u32(u32::MAX),
            BoundedDistance::Finite(u32::MAX),
        ];
        assert_eq!(remaining[0], BoundedDistance::BeyondFinite);
        assert_eq!(
            remaining_to_occurrence_start(&remaining, 0, 100, 1),
            Some(BoundedDistance::BeyondFinite)
        );
    }

    #[test]
    fn starting_on_internal_maneuver_edge_is_mismatch() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        assert!(
            path.edges().len() >= 3,
            "fixture path must have an internal hop"
        );
        assert_eq!(
            compile_route(revision.as_ref(), &path.edges()[1..], 0, u64::MAX).unwrap_err(),
            RouteError::ManeuverMismatch
        );
    }

    #[test]
    fn ending_on_stop_line_edge_is_mismatch() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        let entry = path.edges()[0];
        assert!(
            traffic.relations().stop_line_for_edge(entry).is_some(),
            "fixture path entry must carry a StopLine"
        );
        assert_eq!(
            compile_route(revision.as_ref(), &[entry], 0, u64::MAX).unwrap_err(),
            RouteError::ManeuverMismatch
        );
    }

    #[test]
    fn s1_path_hops_are_connected_by_successor_or_maneuver() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        for pair in path.edges().windows(2) {
            assert!(
                route_pair_connected(traffic, pair[0], pair[1]),
                "path hop {:?} -> {:?} must be connected",
                pair[0],
                pair[1]
            );
        }
        compile_route(revision.as_ref(), path.edges(), 0, u64::MAX)
            .expect("full path still compiles");
    }

    #[test]
    fn internal_maneuver_hop_is_not_an_entry_match() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        assert!(
            path.edges().len() >= 3,
            "fixture path must have an internal hop"
        );
        assert_eq!(
            unique_entry_path_match(
                traffic.maneuvers(),
                path.edges()[1],
                path.edges()[2],
                &path.edges()[1..],
            ),
            Ok(None)
        );
    }

    #[test]
    fn single_internal_edge_is_mismatch() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        let internal = path.edges()[1];
        assert!(
            traffic.relations().lane_edge_junction(internal).is_some(),
            "fixture internal edge must belong to a junction"
        );
        assert_eq!(
            compile_route(revision.as_ref(), &[internal], 0, u64::MAX).unwrap_err(),
            RouteError::ManeuverMismatch
        );
    }

    #[test]
    fn ending_on_internal_maneuver_edge_is_mismatch() {
        let revision = revision();
        let traffic = revision.traffic();
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(0))
            .expect("fixture path");
        let prefix = &path.edges()[..2];
        assert!(
            traffic
                .relations()
                .lane_edge_junction(*prefix.last().expect("prefix"))
                .is_some(),
            "truncated path must end on a junction-owned edge"
        );
        assert_eq!(
            compile_route(revision.as_ref(), prefix, 0, u64::MAX).unwrap_err(),
            RouteError::ManeuverMismatch
        );
    }

    fn conflict_at(admission_hop: u32) -> ConflictPassageOccurrence {
        ConflictPassageOccurrence {
            stream: ParticipantStreamOrdinal::from_raw(0),
            passage_local_index: 0,
            zone: ConflictZoneOrdinal::from_raw(0),
            maneuver_index: 0,
            admission_hop,
            entry: RoutePosition {
                route_edge_index: 40,
                progress_mm: 9_000,
            },
            clearance: RoutePosition {
                route_edge_index: 40,
                progress_mm: 9_500,
            },
        }
    }

    fn waiting_at(entry_hop: u32) -> WaitingOccurrence {
        WaitingOccurrence {
            zone: WaitingZoneOrdinal::from_raw(entry_hop),
            maneuver_index: 0,
            entry_hop,
            release_hop: entry_hop,
            storage_length_mm: 1,
            dependency_end: 0,
        }
    }

    #[test]
    fn nearest_motion_barriers_follow_occurrence_anchors() {
        let lengths = [100, 200, 300, 400];
        let barriers = compile_nearest_motion_barriers(
            &lengths,
            &[conflict_at(0), conflict_at(2)],
            &[waiting_at(1)],
        )
        .expect("barriers");
        assert_eq!(barriers.len(), lengths.len());
        assert_eq!(
            barriers
                .iter()
                .map(|row| row.conflict_from_occurrence_start)
                .collect::<Vec<_>>(),
            [
                Some(BoundedDistance::Finite(100)),
                Some(BoundedDistance::Finite(500)),
                Some(BoundedDistance::Finite(300)),
                None,
            ]
        );
        assert_eq!(
            barriers
                .iter()
                .map(|row| row.waiting_from_occurrence_start)
                .collect::<Vec<_>>(),
            [
                Some(BoundedDistance::Finite(300)),
                Some(BoundedDistance::Finite(200)),
                None,
                None,
            ]
        );
        let repeated = compile_nearest_motion_barriers(&[50, 50, 50], &[conflict_at(1)], &[])
            .expect("repeated lengths");
        assert_eq!(
            repeated
                .iter()
                .map(|row| row.conflict_from_occurrence_start)
                .collect::<Vec<_>>(),
            [
                Some(BoundedDistance::Finite(100)),
                Some(BoundedDistance::Finite(50)),
                None,
            ]
        );
        let overflow = compile_nearest_motion_barriers(&[u32::MAX, 1, 1], &[conflict_at(1)], &[])
            .expect("overflow");
        assert_eq!(
            overflow[0].conflict_from_occurrence_start,
            Some(BoundedDistance::BeyondFinite)
        );
        assert_eq!(
            overflow[1].conflict_from_occurrence_start,
            Some(BoundedDistance::Finite(1))
        );
        assert_eq!(overflow[2].conflict_from_occurrence_start, None);
        let empty = compile_nearest_motion_barriers(&lengths, &[], &[]).expect("no barriers");
        assert!(empty.iter().all(|row| {
            row.conflict_from_occurrence_start.is_none()
                && row.waiting_from_occurrence_start.is_none()
        }));
        assert_eq!(
            crate::kernel::state::vec_bytes(&barriers),
            u64::try_from(barriers.capacity()).unwrap().saturating_mul(
                u64::try_from(std::mem::size_of::<NearestMotionBarriers>()).unwrap()
            )
        );
        assert!(std::mem::size_of::<NearestMotionBarriers>() > 0);
        assert_eq!(
            compile_nearest_motion_barriers(&lengths, &[conflict_at(9)], &[]).unwrap_err(),
            RouteError::ManeuverMismatch
        );
    }

    #[test]
    fn nearest_motion_barrier_allocation_failure_is_closed() {
        let lengths = [1_000, 1_000, 1_000];
        assert_eq!(
            with_route_allocation_failure_after(0, || {
                compile_nearest_motion_barriers(&lengths, &[], &[])
            }),
            Err(RouteError::AllocationFailed)
        );
        assert_eq!(
            with_route_allocation_failure_after(1, || {
                compile_nearest_motion_barriers(&lengths, &[], &[])
            }),
            Err(RouteError::AllocationFailed)
        );
        let built = with_route_allocation_failure_after(2, || {
            compile_nearest_motion_barriers(&lengths, &[], &[])
        })
        .expect("both reservations succeed");
        assert_eq!(built.len(), 3);
    }
}

#[cfg(test)]
mod occupancy_interval_tests {
    use super::*;
    use laneflow_static_contract::LaneEdgeOrdinal;

    fn edge(raw: u32) -> LaneEdgeOrdinal {
        LaneEdgeOrdinal::from_raw(raw)
    }

    fn chain(start: u32, count: usize) -> Vec<LaneEdgeOrdinal> {
        (0..count)
            .map(|offset| edge(start + u32::try_from(offset).expect("edge ordinal")))
            .collect()
    }

    fn overflow_count() -> usize {
        OCCUPANCY_INTERVAL_CAP + 1
    }

    fn overflow_body_length() -> u32 {
        u32::try_from(overflow_count() * 2 - 1).expect("body fits")
    }

    #[test]
    fn overflow_without_shared_edges_is_not_overlap() {
        let span = overflow_count();
        let lengths = vec![2; span * 2];
        let left = chain(0, span);
        let right = chain(u32::try_from(span).expect("start"), span);
        let last = span - 1;
        let body = overflow_body_length();
        assert!(!bodies_overlap(
            &lengths, &left, last, 2, body, &right, last, 2, body,
        ));
    }

    #[test]
    fn overflow_is_not_overlap_when_only_dropped_interval_is_disjoint() {
        let span = overflow_count();
        let lengths = vec![2; span];
        let edges = chain(0, span);
        let last = span - 1;
        assert!(!bodies_overlap(
            &lengths,
            &edges,
            last,
            2,
            overflow_body_length(),
            &edges,
            0,
            1,
            1,
        ));
    }

    #[test]
    fn overflow_still_overlaps_when_only_dropped_interval_collides() {
        let span = overflow_count();
        let lengths = vec![2; span];
        let edges = chain(0, span);
        let last = span - 1;
        assert!(bodies_overlap(
            &lengths,
            &edges,
            last,
            2,
            overflow_body_length(),
            &edges,
            0,
            2,
            1,
        ));
    }

    #[test]
    fn occupancy_front_gap_discards_partial_walk() {
        let lengths = [1];
        let follower = [edge(0)];
        let leader = [edge(99), edge(0)];
        assert_eq!(
            occupancy_front_gap(&lengths, &follower, 0, 0, &leader, 1, 1, 2),
            None
        );
    }

    #[test]
    fn occupancy_front_gap_returns_rear_bumper_on_same_edge() {
        let lengths = [10_000];
        let edges = [edge(0)];
        assert_eq!(
            occupancy_front_gap(&lengths, &edges, 0, 1_000, &edges, 0, 6_000, 2_000),
            Some(3_000)
        );
    }

    #[test]
    fn occupancy_front_gap_uses_later_repeated_edge() {
        let lengths = [10_000, 5_000];
        let follower = [edge(0), edge(1), edge(0)];
        let leader = [edge(0)];
        assert_eq!(
            occupancy_front_gap(&lengths, &follower, 0, 9_000, &leader, 0, 1_000, 1_000),
            Some(6_000)
        );
    }

    #[test]
    fn occupancy_front_gap_prefers_nearest_repeated_edge() {
        let lengths = [10_000, 5_000];
        let follower = [edge(0), edge(1), edge(0)];
        let leader = [edge(0)];
        assert_eq!(
            occupancy_front_gap(&lengths, &follower, 0, 1_000, &leader, 0, 6_000, 2_000),
            Some(3_000)
        );
    }
}
