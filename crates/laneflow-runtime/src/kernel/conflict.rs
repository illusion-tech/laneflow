//! 冲突候选、间隙证明与组合资源的单写者核心。
//!
//! W7 已把仲裁、crossing、tail-clear、快照与在线切换接入生产固定步进。

mod arbiter;
mod downstream;
mod model;
mod read;
mod state;
mod storage;
mod write;

use self::state::ConflictCellWorkspace;

#[cfg(test)]
pub(crate) use self::downstream::derive_downstream_claims_from_plan;
pub(in crate::kernel) use self::downstream::leader_window_offset_mm;
pub(crate) use self::downstream::{
    DownstreamClaimPlan, downstream_claim_plan, downstream_claim_target, visit_gap_span,
};
pub use self::downstream::{DownstreamInterval, DownstreamRoutePoint};
#[cfg(test)]
pub(crate) use self::downstream::{derive_downstream_claims, prove_downstream_clearance};
pub(super) use self::downstream::{merge_downstream_intervals, visit_downstream_intervals};
pub use self::model::{
    ApproachEstimate, ConflictEligibilityState, ConflictGapOutcome, ConflictLagReference,
    ConflictPassageAddress, ConflictPassageLocator, ConflictPassageOccurrenceLocator,
    ConflictYieldOutcome, GateCandidateKind, GatePolicyDecision,
};
#[cfg(test)]
pub(crate) use self::model::{ApproachEtaInput, coverage_min_priority};
pub(crate) use self::model::{
    ApproachFrontierCell, ConflictCandidateOrderKey, PreparedApproachEta, check_gap,
    interpret_gate_policy,
};
pub(crate) use self::state::{
    ClearingDuty, CommittedConflictIndexEntry, ConflictAcquireError, ConflictClearOutcome,
    ConflictCommittedState, ConflictDerivedIndexes, ConflictGrant, ConflictInstallError,
    ConflictPassageStage, ConflictPersistenceView, ConflictWorkspace, GrantResourceBundle,
    RestoredConflictCell, RestoredConflictReservation, WaitingAdmissionEntitlement,
};
pub use self::state::{ConflictPassageRange, ConflictReservation, ConflictResourceNoGrant};

pub(crate) use storage::{RebindConflictError, RelativeDownstreamEnd};

#[cfg(test)]
use self::{model::*, state::*};
#[cfg(test)]
use crate::RouteHandle;
use crate::VehicleHandle;
#[cfg(test)]
use laneflow_static_contract::{
    ConflictZoneId, ConflictZoneOrdinal, GateInterpretation, GateProhibition, LaneEdgeOrdinal,
    ParticipantStreamId, ParticipantStreamOrdinal, SignalAspect, WaitingZoneOrdinal,
};

#[cfg(test)]
thread_local! {
    static CONFLICT_WORK_COUNTS: core::cell::Cell<ConflictWorkCounts> =
        const { core::cell::Cell::new(ConflictWorkCounts::ZERO) };
    static CONFLICT_ALLOCATION_FAILPOINT: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
    pub(in crate::kernel) static FAIL_WINDOW_GROWTH: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: CONFLICT_WORK_COUNTS, CONFLICT_ALLOCATION_FAILPOINT, FAIL_WINDOW_GROWTH);

/// 测试专用：设置 scratch 分配 failpoint 的剩余放行次数。
#[cfg(test)]
pub(crate) fn set_allocation_failpoint(remaining: Option<usize>) {
    CONFLICT_ALLOCATION_FAILPOINT.with(|slot| slot.set(remaining));
}

/// 测试专用：消耗一次 failpoint 放行额度，归零时注入 `ScratchAllocFailed`。
#[cfg(test)]
pub(crate) fn check_allocation_failpoint() -> Result<(), ConflictAcquireError> {
    CONFLICT_ALLOCATION_FAILPOINT.with(|slot| match slot.get() {
        Some(0) => {
            slot.set(None);
            Err(ConflictAcquireError::ScratchAllocFailed)
        }
        Some(remaining) => {
            slot.set(Some(remaining - 1));
            Ok(())
        }
        None => Ok(()),
    })
}

/// 测试专用访问计数；不进入生产世界布局、公开 API 或持久状态。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConflictWorkCounts {
    pub(crate) vehicle_grant_lookups: usize,
    pub(crate) grant_update_lookups: usize,
    pub(crate) reservation_rows_scanned: usize,
    pub(crate) visited_passages: usize,
    pub(crate) frontier_updates: usize,
    pub(crate) eta_preparations: usize,
    pub(crate) eta_distance_evaluations: usize,
    pub(crate) candidates: usize,
    pub(crate) yield_queries: usize,
    pub(crate) cell_claim_queries: usize,
    pub(crate) downstream_claim_queries: usize,
    pub(crate) downstream_interval_visits: usize,
    pub(crate) owner_record_moves: usize,
    pub(crate) commit_resource_visits: usize,
    pub(crate) collision_rejections: usize,
    pub(crate) wait_for_nodes: usize,
    pub(crate) wait_for_edges: usize,
    pub(crate) wait_for_visits: usize,
    pub(crate) wait_for_reorders: usize,
    pub(crate) wait_for_rollbacks: usize,
    pub(crate) wait_for_thresholds: usize,
}

#[cfg(test)]
impl ConflictWorkCounts {
    const ZERO: Self = Self {
        vehicle_grant_lookups: 0,
        grant_update_lookups: 0,
        reservation_rows_scanned: 0,
        visited_passages: 0,
        frontier_updates: 0,
        eta_preparations: 0,
        eta_distance_evaluations: 0,
        candidates: 0,
        yield_queries: 0,
        cell_claim_queries: 0,
        downstream_claim_queries: 0,
        downstream_interval_visits: 0,
        owner_record_moves: 0,
        commit_resource_visits: 0,
        collision_rejections: 0,
        wait_for_nodes: 0,
        wait_for_edges: 0,
        wait_for_visits: 0,
        wait_for_reorders: 0,
        wait_for_rollbacks: 0,
        wait_for_thresholds: 0,
    };

    /// 逐字段回绕减法：块级诊断记录任务线程计数增量。
    pub(crate) fn wrapping_sub(self, other: Self) -> Self {
        Self {
            vehicle_grant_lookups: self
                .vehicle_grant_lookups
                .wrapping_sub(other.vehicle_grant_lookups),
            grant_update_lookups: self
                .grant_update_lookups
                .wrapping_sub(other.grant_update_lookups),
            reservation_rows_scanned: self
                .reservation_rows_scanned
                .wrapping_sub(other.reservation_rows_scanned),
            visited_passages: self.visited_passages.wrapping_sub(other.visited_passages),
            frontier_updates: self.frontier_updates.wrapping_sub(other.frontier_updates),
            eta_preparations: self.eta_preparations.wrapping_sub(other.eta_preparations),
            eta_distance_evaluations: self
                .eta_distance_evaluations
                .wrapping_sub(other.eta_distance_evaluations),
            candidates: self.candidates.wrapping_sub(other.candidates),
            yield_queries: self.yield_queries.wrapping_sub(other.yield_queries),
            cell_claim_queries: self
                .cell_claim_queries
                .wrapping_sub(other.cell_claim_queries),
            downstream_claim_queries: self
                .downstream_claim_queries
                .wrapping_sub(other.downstream_claim_queries),
            downstream_interval_visits: self
                .downstream_interval_visits
                .wrapping_sub(other.downstream_interval_visits),
            owner_record_moves: self
                .owner_record_moves
                .wrapping_sub(other.owner_record_moves),
            commit_resource_visits: self
                .commit_resource_visits
                .wrapping_sub(other.commit_resource_visits),
            collision_rejections: self
                .collision_rejections
                .wrapping_sub(other.collision_rejections),
            wait_for_nodes: self.wait_for_nodes.wrapping_sub(other.wait_for_nodes),
            wait_for_edges: self.wait_for_edges.wrapping_sub(other.wait_for_edges),
            wait_for_visits: self.wait_for_visits.wrapping_sub(other.wait_for_visits),
            wait_for_reorders: self.wait_for_reorders.wrapping_sub(other.wait_for_reorders),
            wait_for_rollbacks: self
                .wait_for_rollbacks
                .wrapping_sub(other.wait_for_rollbacks),
            wait_for_thresholds: self
                .wait_for_thresholds
                .wrapping_sub(other.wait_for_thresholds),
        }
    }

    /// 逐字段回绕加法：join 后把块级增量汇总回协调器线程。
    pub(crate) fn wrapping_add(self, other: Self) -> Self {
        Self {
            vehicle_grant_lookups: self
                .vehicle_grant_lookups
                .wrapping_add(other.vehicle_grant_lookups),
            grant_update_lookups: self
                .grant_update_lookups
                .wrapping_add(other.grant_update_lookups),
            reservation_rows_scanned: self
                .reservation_rows_scanned
                .wrapping_add(other.reservation_rows_scanned),
            visited_passages: self.visited_passages.wrapping_add(other.visited_passages),
            frontier_updates: self.frontier_updates.wrapping_add(other.frontier_updates),
            eta_preparations: self.eta_preparations.wrapping_add(other.eta_preparations),
            eta_distance_evaluations: self
                .eta_distance_evaluations
                .wrapping_add(other.eta_distance_evaluations),
            candidates: self.candidates.wrapping_add(other.candidates),
            yield_queries: self.yield_queries.wrapping_add(other.yield_queries),
            cell_claim_queries: self
                .cell_claim_queries
                .wrapping_add(other.cell_claim_queries),
            downstream_claim_queries: self
                .downstream_claim_queries
                .wrapping_add(other.downstream_claim_queries),
            downstream_interval_visits: self
                .downstream_interval_visits
                .wrapping_add(other.downstream_interval_visits),
            owner_record_moves: self
                .owner_record_moves
                .wrapping_add(other.owner_record_moves),
            commit_resource_visits: self
                .commit_resource_visits
                .wrapping_add(other.commit_resource_visits),
            collision_rejections: self
                .collision_rejections
                .wrapping_add(other.collision_rejections),
            wait_for_nodes: self.wait_for_nodes.wrapping_add(other.wait_for_nodes),
            wait_for_edges: self.wait_for_edges.wrapping_add(other.wait_for_edges),
            wait_for_visits: self.wait_for_visits.wrapping_add(other.wait_for_visits),
            wait_for_reorders: self.wait_for_reorders.wrapping_add(other.wait_for_reorders),
            wait_for_rollbacks: self
                .wait_for_rollbacks
                .wrapping_add(other.wait_for_rollbacks),
            wait_for_thresholds: self
                .wait_for_thresholds
                .wrapping_add(other.wait_for_thresholds),
        }
    }
}

/// 测试专用：对当前线程的访问计数应用一次更新。
#[cfg(test)]
pub(crate) fn count_conflict_work(update: impl FnOnce(&mut ConflictWorkCounts)) {
    CONFLICT_WORK_COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

/// 测试专用：清零当前线程的访问计数。
#[cfg(test)]
pub(crate) fn reset_conflict_work_counts() {
    CONFLICT_WORK_COUNTS.with(|counts| counts.set(ConflictWorkCounts::ZERO));
}

/// 测试专用：读取当前线程的访问计数快照。
#[cfg(test)]
pub(crate) fn conflict_work_counts() -> ConflictWorkCounts {
    CONFLICT_WORK_COUNTS.with(core::cell::Cell::get)
}

/// 测试专用：整体写入当前线程的访问计数（P3 块级诊断 join 汇总）。
#[cfg(test)]
pub(crate) fn set_conflict_work_counts(value: ConflictWorkCounts) {
    CONFLICT_WORK_COUNTS.with(|counts| counts.set(value));
}

/// 安装时暂存三个所有者；安装完成即分配到世界的对应分区。
pub(crate) struct ConflictArbiter {
    committed: ConflictCommittedState,
    derived: ConflictDerivedIndexes,
    workspace: ConflictWorkspace,
}

/// 已提交查询可省略暂存覆盖层；组合裁决显式传入覆盖层。
#[derive(Clone, Copy)]
pub(crate) struct ConflictRead<'a> {
    committed: &'a ConflictCommittedState,
    derived: &'a ConflictDerivedIndexes,
    workspace: Option<&'a ConflictWorkspace>,
}

/// 提交和管理事务的资源写视图，不拥有世界或管理操作入口。
pub(crate) struct ConflictWrite<'a> {
    committed: &'a mut ConflictCommittedState,
    derived: &'a mut ConflictDerivedIndexes,
    workspace: &'a mut ConflictWorkspace,
}

/// 准备阶段仅暴露暂存与容量准备，不提供 reservation 提交/释放。
pub(crate) struct ConflictResolution<'a>(ConflictWrite<'a>);

impl<'a> ConflictResolution<'a> {
    /// 构造准备阶段写视图（仅暂存与容量准备）。
    pub(crate) fn new(
        committed: &'a mut ConflictCommittedState,
        derived: &'a mut ConflictDerivedIndexes,
        workspace: &'a mut ConflictWorkspace,
    ) -> Self {
        Self(ConflictWrite::new(committed, derived, workspace))
    }

    /// 清空全部 cell 的接近 frontier。
    pub(crate) fn clear_approach_frontier(&mut self) {
        self.0.clear_approach_frontier()
    }

    /// 向指定 cell 的 frontier 插入已归约的接近 owner。
    pub(crate) fn insert_approach_owner_reduced(
        &mut self,
        address: ConflictPassageAddress,
        vehicle: VehicleHandle,
        vehicle_update_sequence: u32,
        estimate: ApproachEstimate,
    ) -> Result<(), ConflictAcquireError> {
        self.0
            .insert_approach_owner_reduced(address, vehicle, vehicle_update_sequence, estimate)
    }

    /// 按 cell 下标分段并行插入接近 owner。`entries(range, insert)` 在每段内
    /// 只对落在 `range` 的 cell 调用 `insert`（cell 下标、车辆、序号、估计）；
    /// `touched` 列出全部插入的 cell 下标，供下一拍稀疏清空。
    /// 每个 cell 的两项归约与插入顺序无关，结果与逐项串行插入相同。
    pub(crate) fn insert_approach_owners_partitioned(
        &mut self,
        resources: &crate::kernel::execution::ExecutionResources,
        touched: impl ExactSizeIterator<Item = usize>,
        entries: impl Fn(
            core::ops::Range<usize>,
            &mut dyn FnMut(usize, VehicleHandle, u32, ApproachEstimate),
        ) + Sync,
    ) -> Result<(), ConflictAcquireError> {
        const MAX_PARTS: usize = 128;
        self.0.ensure_cells()?;
        let cells = self.0.workspace.cell_workspace.as_mut_slice();
        let len = cells.len();
        let count = resources
            .dispatch_threads()
            .saturating_mul(2)
            .min(MAX_PARTS)
            .min(len)
            .max(1);
        let span = len.div_ceil(count).max(1);
        let mut parts: [Option<(usize, &mut [ConflictCellWorkspace])>; MAX_PARTS] =
            std::array::from_fn(|_| None);
        let mut rest = cells;
        for (part, slot) in parts[..count].iter_mut().enumerate() {
            let start = (part * span).min(len);
            let (head, tail) = std::mem::take(&mut rest).split_at_mut(span.min(len - start));
            *slot = Some((start, head));
            rest = tail;
        }
        resources.for_each_part(&mut parts[..count], 1, |_, part| {
            let Some((start, cells)) = part[0].as_mut() else {
                return;
            };
            let start = *start;
            let end = start + cells.len();
            entries(start..end, &mut |index, vehicle, sequence, estimate| {
                cells[index - start]
                    .frontier
                    .insert_owner_reduced(vehicle, sequence, estimate);
            });
        });
        self.0.note_frontier_dirty(touched);
        Ok(())
    }

    /// 同链候选必须另外证明共同路线、叠放空间和全部逐车硬边界。
    pub(crate) fn try_acquire_with_platoon(
        &mut self,
        tick: u64,
        bundle: GrantResourceBundle<'_>,
        members: &[VehicleHandle],
    ) -> Result<ConflictGrant, ConflictAcquireError> {
        self.0.try_acquire_with_platoon(tick, bundle, members)
    }

    /// 丢弃全部 staged 资源、grant 与 owner 暂存记录。
    pub(crate) fn discard_staged(&mut self) {
        self.0.discard_staged();
    }
}

/// 判断两个 downstream 区间是否在同一边上重叠，或间距小于各自的最小跟车间隙。
pub(crate) fn intervals_conflict(
    left: DownstreamInterval,
    left_min_gap: u32,
    right: DownstreamInterval,
    right_min_gap: u32,
) -> bool {
    if left.edge != right.edge {
        return false;
    }
    if left.start_mm < right.end_mm && right.start_mm < left.end_mm {
        return true;
    }
    if left.end_mm <= right.start_mm {
        right.start_mm - left.end_mm < left.gap_after(left_min_gap)
    } else {
        left.start_mm - right.end_mm < right.gap_after(right_min_gap)
    }
}

/// 测试基准使用的 Waiting wait-for 图规范节点。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum WaitingDependencyNode {
    Owner(u32),
    Zone(WaitingZoneOrdinal),
}

/// 加入候选依赖后是否形成含两个以上 owner 的 SCC。
#[cfg(test)]
pub(crate) fn contains_multi_owner_waiting_cycle(
    edges: &[(WaitingDependencyNode, WaitingDependencyNode)],
) -> bool {
    WaitingCycleScratch::default()
        .contains_multi_owner_cycle(edges)
        .unwrap_or(true)
}

#[cfg(test)]
#[derive(Default)]
struct WaitingCycleScratch {
    nodes: Vec<WaitingDependencyNode>,
    forward: Vec<(usize, usize)>,
    reverse: Vec<(usize, usize)>,
    forward_offsets: Vec<usize>,
    reverse_offsets: Vec<usize>,
    visited: Vec<bool>,
    finish: Vec<usize>,
    dfs_stack: Vec<(usize, usize)>,
    component_stack: Vec<usize>,
}

#[cfg(test)]
impl WaitingCycleScratch {
    fn contains_multi_owner_cycle(
        &mut self,
        edges: &[(WaitingDependencyNode, WaitingDependencyNode)],
    ) -> Result<bool, ConflictAcquireError> {
        let node_limit = edges
            .len()
            .checked_mul(2)
            .ok_or(ConflictAcquireError::Capacity)?;
        reserve_for_len(&mut self.nodes, node_limit)?;
        self.nodes.clear();
        for (from, to) in edges {
            self.nodes.push(*from);
            self.nodes.push(*to);
        }
        self.nodes.sort_unstable();
        self.nodes.dedup();
        if self.nodes.is_empty() {
            return Ok(false);
        }

        reserve_for_len(&mut self.forward, edges.len())?;
        self.forward.clear();
        for (from, to) in edges {
            self.forward.push((
                self.nodes
                    .binary_search(from)
                    .expect("collected source node"),
                self.nodes.binary_search(to).expect("collected target node"),
            ));
        }
        self.forward.sort_unstable();
        self.forward.dedup();

        #[cfg(test)]
        count_conflict_work(|counts| {
            counts.wait_for_nodes += self.nodes.len();
            counts.wait_for_edges += self.forward.len();
        });

        reserve_for_len(&mut self.reverse, self.forward.len())?;
        self.reverse.clear();
        self.reverse
            .extend(self.forward.iter().map(|(from, to)| (*to, *from)));
        self.reverse.sort_unstable();

        let node_count = self.nodes.len();
        fill_dependency_offsets(&mut self.forward_offsets, node_count, &self.forward)?;
        fill_dependency_offsets(&mut self.reverse_offsets, node_count, &self.reverse)?;
        reserve_for_len(&mut self.visited, node_count)?;
        self.visited.clear();
        self.visited.resize(node_count, false);
        reserve_for_len(&mut self.finish, node_count)?;
        self.finish.clear();
        reserve_for_len(&mut self.dfs_stack, node_count)?;
        self.dfs_stack.clear();

        for root in 0..node_count {
            if self.visited[root] {
                continue;
            }
            self.visited[root] = true;
            #[cfg(test)]
            count_conflict_work(|counts| counts.wait_for_visits += 1);
            self.dfs_stack.push((root, self.forward_offsets[root]));
            while let Some((node, next)) = self.dfs_stack.last_mut() {
                let end = self.forward_offsets[*node + 1];
                if *next < end {
                    let target = self.forward[*next].1;
                    *next += 1;
                    if !self.visited[target] {
                        self.visited[target] = true;
                        #[cfg(test)]
                        count_conflict_work(|counts| counts.wait_for_visits += 1);
                        self.dfs_stack.push((target, self.forward_offsets[target]));
                    }
                } else {
                    let (node, _) = self.dfs_stack.pop().expect("non-empty DFS stack");
                    self.finish.push(node);
                }
            }
        }

        self.visited.fill(false);
        reserve_for_len(&mut self.component_stack, node_count)?;
        self.component_stack.clear();
        for finish_index in (0..self.finish.len()).rev() {
            let root = self.finish[finish_index];
            if self.visited[root] {
                continue;
            }
            self.visited[root] = true;
            #[cfg(test)]
            count_conflict_work(|counts| counts.wait_for_visits += 1);
            let mut owner_count =
                usize::from(matches!(self.nodes[root], WaitingDependencyNode::Owner(_)));
            self.component_stack.push(root);
            while let Some(node) = self.component_stack.pop() {
                for (_, target) in
                    &self.reverse[self.reverse_offsets[node]..self.reverse_offsets[node + 1]]
                {
                    if !self.visited[*target] {
                        self.visited[*target] = true;
                        #[cfg(test)]
                        count_conflict_work(|counts| counts.wait_for_visits += 1);
                        owner_count += usize::from(matches!(
                            self.nodes[*target],
                            WaitingDependencyNode::Owner(_)
                        ));
                        self.component_stack.push(*target);
                    }
                }
            }
            if owner_count >= 2 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 测试专用：统计 wait-for 图 scratch 保留的逻辑字节数。
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            nodes,
            forward,
            reverse,
            forward_offsets,
            reverse_offsets,
            visited,
            finish,
            dfs_stack,
            component_stack,
        } = self;
        retained_vec_bytes(nodes)
            + retained_vec_bytes(forward)
            + retained_vec_bytes(reverse)
            + retained_vec_bytes(forward_offsets)
            + retained_vec_bytes(reverse_offsets)
            + retained_vec_bytes(visited)
            + retained_vec_bytes(finish)
            + retained_vec_bytes(dfs_stack)
            + retained_vec_bytes(component_stack)
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
fn retained_vec_bytes<T>(values: &Vec<T>) -> u64 {
    u64::try_from(
        values
            .capacity()
            .checked_mul(core::mem::size_of::<T>())
            .expect("retained byte count fits usize"),
    )
    .expect("retained byte count fits u64")
}

#[cfg(any(test, feature = "execution-evidence"))]
fn retained_slice_bytes<T>(values: &[T]) -> u64 {
    u64::try_from(
        values
            .len()
            .checked_mul(core::mem::size_of::<T>())
            .expect("retained byte count fits usize"),
    )
    .expect("retained byte count fits u64")
}

fn reserve_for_len<T>(values: &mut Vec<T>, required: usize) -> Result<(), ConflictAcquireError> {
    if values.capacity() < required {
        #[cfg(test)]
        check_allocation_failpoint()?;
        values
            .try_reserve_exact(required.saturating_sub(values.len()))
            .map_err(|_| ConflictAcquireError::ScratchAllocFailed)?;
    }
    Ok(())
}

#[cfg(test)]
fn fill_dependency_offsets(
    offsets: &mut Vec<usize>,
    node_count: usize,
    edges: &[(usize, usize)],
) -> Result<(), ConflictAcquireError> {
    let required = node_count
        .checked_add(1)
        .ok_or(ConflictAcquireError::Capacity)?;
    reserve_for_len(offsets, required)?;
    offsets.clear();
    offsets.resize(required, 0);
    for (from, _) in edges {
        offsets[*from + 1] += 1;
    }
    for index in 1..offsets.len() {
        offsets[index] += offsets[index - 1];
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/conflict.rs"]
mod tests;
