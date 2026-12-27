//! 分流邻接关系：由车道几何求出让开位置与投影提前量。
//!
//! 对每个分流点的每一对有向分支，沿合法连接搜索前车让开后车路线的位置。结果是整数里程，写入
//! 规范制品后由运行时直接使用。几何比较见 [`distance`]，一对分支的判定见 [`clearance`]，本模块
//! 负责枚举分支、控制搜索经过的边数与暂存容量。

mod clearance;
mod distance;
mod road;
#[cfg(test)]
pub(crate) mod tests;

use core::cmp::Ordering;

use laneflow_static_contract::LaneEdgeOrdinal;

use self::clearance::{Checkpoint, Clearance, Comparison, Evaluation};
use self::distance::Candidate;
use self::road::{BranchEdge, Road, Widths};
use crate::arena::TableRange;
use crate::ledger::{BoundedVec, Frozen, Ledger, LedgerError, LedgerStage, PassLabel, Plan};
use crate::lir::{LirDivergingBranch, LirFreezeOutput, LirUnitStorage, table_overflow};
use crate::mir::{MirLaneEdge, MirUnit};
use crate::{
    CompilationUnit, Diagnostic, DiagnosticBundle, DivergingBranchFailure,
    OperationResourceDimension, SourceProcessingDimension,
};

const INDEX_PASS: PassLabel =
    PassLabel::new(LedgerStage::CompilePipeline, "diverging-branch-index");
const SEARCH_PASS: PassLabel =
    PassLabel::new(LedgerStage::CompilePipeline, "diverging-branch-search");
const FREEZE_PASS: PassLabel =
    PassLabel::new(LedgerStage::CompilePipeline, "diverging-branch-freeze");

/// 搜索中断的原因。
enum Interruption {
    /// 一种暂存的容量不足；扩大后从头搜索。
    Shortage(Storage),
    /// 求不出当前这一对分支的让开位置。
    Unresolved {
        shared: LaneEdgeOrdinal,
        failure: DivergingBranchFailure,
    },
    Failed(DiagnosticBundle),
}

impl From<LedgerError> for Interruption {
    fn from(error: LedgerError) -> Self {
        Self::Failed(error.into())
    }
}

/// 容量随实际需要扩大的暂存。
#[derive(Clone, Copy)]
enum Storage {
    Candidates,
    Branch,
    Rows,
    Edges,
}

/// 各暂存的容量。
#[derive(Clone, Copy)]
struct Capacities {
    candidates: usize,
    branch: usize,
    rows: usize,
    edges: usize,
}

impl Capacities {
    fn initial(pairs: usize) -> Self {
        Self {
            candidates: 64,
            branch: 64,
            // 绝大多数分支对只有一行，并在两三条边内让开。
            rows: pairs.saturating_mul(2),
            edges: pairs.saturating_mul(8),
        }
    }

    fn grow(&mut self, storage: Storage) {
        let capacity = match storage {
            Storage::Candidates => &mut self.candidates,
            Storage::Branch => &mut self.branch,
            Storage::Rows => &mut self.rows,
            Storage::Edges => &mut self.edges,
        };
        *capacity = capacity.saturating_mul(2).max(64);
    }

    fn plan(&self) -> Plan {
        Plan::ZERO
            .array::<Candidate>(self.candidates)
            .array::<BranchEdge>(self.branch)
            .array::<BranchEdge>(self.branch)
            .array::<Checkpoint>(self.branch)
            .array::<Move>(self.branch.saturating_mul(2))
            .array::<Row>(self.rows)
            .array::<LaneEdgeOrdinal>(self.edges)
    }
}

/// 尚未取得最终位置的一行；两个序列依次存放在边表中。
#[derive(Clone, Copy)]
struct Row {
    shared: LaneEdgeOrdinal,
    edges_start: usize,
    follower_edges: usize,
    leader_edges: usize,
    clearance_mm: u32,
    projection_advance_mm: u32,
}

impl Row {
    fn follower<'a>(&self, edges: &'a [LaneEdgeOrdinal]) -> &'a [LaneEdgeOrdinal] {
        &edges[self.edges_start..self.edges_start + self.follower_edges]
    }

    fn leader<'a>(&self, edges: &'a [LaneEdgeOrdinal]) -> &'a [LaneEdgeOrdinal] {
        let start = self.edges_start + self.follower_edges;
        &edges[start..start + self.leader_edges]
    }

    fn compare_branches(&self, other: &Self, edges: &[LaneEdgeOrdinal]) -> Ordering {
        self.follower(edges)
            .cmp(other.follower(edges))
            .then_with(|| self.leader(edges).cmp(other.leader(edges)))
    }
}

/// 深度优先搜索中的一次选择。
#[derive(Clone, Copy)]
enum Move {
    ExtendFollower,
    /// 后车分支不再延伸，按当前长度比较。
    StopFollower,
    ExtendLeader,
}

/// 已冻结的分流邻接关系；行按共用边、后车分支、前车分支的序号序列严格递增。
#[derive(Default)]
pub(crate) struct DivergingBranches {
    pub(crate) rows: Frozen<LirDivergingBranch>,
    pub(crate) edges: Frozen<LaneEdgeOrdinal>,
}

/// 由已冻结的 LIR 求出分流邻接关系。
///
/// 没有车道几何或车型时没有这一关系，返回空表。
pub(crate) fn derive_in(
    unit: &CompilationUnit,
    mir: &MirUnit,
    frozen: &LirFreezeOutput,
    ledger: &Ledger,
) -> Result<DivergingBranches, DiagnosticBundle> {
    let lir: &LirUnitStorage = &frozen.lir;
    // 分流判定需要规范中心线，判定间距取两侧可达车道边的最大许可宽度。
    if lir.lane_edge_geometries.is_empty() {
        return Ok(DivergingBranches::default());
    }
    let pass = ledger.admit_pass(INDEX_PASS, Road::plan(lir))?;
    let road = Road::new(lir, &pass)?;
    pass.finish(road.granted_bytes())?;
    let pairs = count_pairs(&road);
    if pairs == 0 {
        return Ok(DivergingBranches::default());
    }

    let limit = unit
        .limits
        .operation_budget()
        .get(OperationResourceDimension::DivergingBranchSearchEdgeCount);
    let pass = ledger.admit_pass(INDEX_PASS, Widths::plan(&road))?;
    let widths = Widths::build(&road, &pass, limit)?;
    pass.finish(widths.bytes())?;
    let mut capacities = Capacities::initial(pairs);
    let (rows, edges) = loop {
        let pass = ledger.admit_pass(SEARCH_PASS, capacities.plan())?;
        let mut search = Search {
            road: &road,
            widths: &widths,
            travelled: widths.work(),
            limit,
            candidates: pass.vec(capacities.candidates)?,
            follower: pass.vec(capacities.branch)?,
            leader: pass.vec(capacities.branch)?,
            checkpoints: pass.vec(capacities.branch)?,
            moves: pass.vec(capacities.branch.saturating_mul(2))?,
            rows: pass.vec(capacities.rows)?,
            edges: pass.vec(capacities.edges)?,
        };
        match search.run() {
            Ok(()) => {
                let (rows, edges) = search.into_rows();
                pass.finish(rows.granted_bytes() + edges.granted_bytes())?;
                break (rows, edges);
            }
            // 结果与容量无关，扩大后从头搜索。
            Err(Interruption::Shortage(storage)) => capacities.grow(storage),
            Err(Interruption::Unresolved { shared, failure }) => {
                let names = Names { mir, frozen };
                return Err(names.unresolved(shared, &search.follower, &search.leader, failure));
            }
            Err(Interruption::Failed(diagnostics)) => return Err(diagnostics),
        }
    };
    drop(widths);
    drop(road);
    let edge_count = rows
        .iter()
        .map(|row| row.follower_edges + row.leader_edges)
        .sum::<usize>();
    admit_records(unit, mir, frozen, rows.len() + edge_count)?;
    freeze(unit, &rows, &edges, edge_count, ledger)
}

/// 冻结前核对 LIR 逻辑记录数：关系的行与两条分支的边各计一条。
fn admit_records(
    unit: &CompilationUnit,
    mir: &MirUnit,
    frozen: &LirFreezeOutput,
    records: usize,
) -> Result<(), DiagnosticBundle> {
    let observed = frozen
        .lir
        .lir_record_count
        .saturating_add(u64::try_from(records).unwrap_or(u64::MAX));
    let Some(violation) = unit
        .limits
        .source_limits()
        .exceeded(SourceProcessingDimension::LirRecordCount, observed)
    else {
        return Ok(());
    };
    let module = mir.modules.first();
    Err(DiagnosticBundle::single(
        Diagnostic::compile_limit_exceeded_at(
            violation.dimension,
            violation.limit,
            violation.observed,
            module.map(|module| module.source_span.clone()),
            module.map(|module| module.authoring_namespace_id.as_ref().into()),
        ),
    ))
}

fn freeze(
    unit: &CompilationUnit,
    rows: &[Row],
    edges: &[LaneEdgeOrdinal],
    edge_count: usize,
    ledger: &Ledger,
) -> Result<DivergingBranches, DiagnosticBundle> {
    let pass = ledger.admit_pass(
        FREEZE_PASS,
        Plan::ZERO
            .array::<LirDivergingBranch>(rows.len())
            .array::<LaneEdgeOrdinal>(edge_count),
    )?;
    let mut frozen_rows = pass.vec(rows.len())?;
    let mut frozen_edges = pass.vec(edge_count)?;
    let mut append = |branch: &[LaneEdgeOrdinal]| {
        let range = TableRange::try_from_usize(frozen_edges.len(), branch.len())
            .map_err(|overflow| table_overflow(overflow, &unit.limits, None))?;
        frozen_edges.extend_from_slice(branch)?;
        Ok::<_, DiagnosticBundle>(range)
    };
    for row in rows {
        frozen_rows.push(LirDivergingBranch {
            shared_edge: row.shared,
            follower: append(row.follower(edges))?,
            leader: append(row.leader(edges))?,
            clearance_mm: row.clearance_mm,
            projection_advance_mm: row.projection_advance_mm,
        })?;
    }
    let result = DivergingBranches {
        rows: frozen_rows.freeze()?,
        edges: frozen_edges.freeze()?,
    };
    pass.finish(result.rows.granted_bytes() + result.edges.granted_bytes())?;
    Ok(result)
}

/// 全部分流点的有向分支对数；同一对分支至少得出一行。
fn count_pairs(road: &Road<'_>) -> usize {
    let mut pairs = 0_usize;
    for shared in road.edges() {
        let mut branches = 0_usize;
        let mut last = None;
        while let Some(next) = road.next_edge(shared, &[], last) {
            branches += 1;
            last = Some(next);
        }
        pairs = pairs.saturating_add(branches.saturating_mul(branches.saturating_sub(1)));
    }
    pairs
}

/// 诊断所需的边名与来源位置。
struct Names<'a> {
    mir: &'a MirUnit,
    frozen: &'a LirFreezeOutput,
}

impl Names<'_> {
    fn edge(&self, edge: LaneEdgeOrdinal) -> &MirLaneEdge {
        let key = self.frozen.lane_edges.stage_keys_in_lir_order()[edge.index()];
        &self.mir.lane_edges[key.index()]
    }

    fn keys(&self, branch: &[BranchEdge]) -> Box<[Box<str>]> {
        branch
            .iter()
            .map(|edge| self.edge(edge.edge).stable_key.as_ref().into())
            .collect()
    }

    fn unresolved(
        &self,
        shared: LaneEdgeOrdinal,
        follower: &[BranchEdge],
        leader: &[BranchEdge],
        failure: DivergingBranchFailure,
    ) -> DiagnosticBundle {
        let shared = self.edge(shared);
        let first_edges = follower.first().into_iter().chain(leader.first());
        DiagnosticBundle::single(Diagnostic::diverging_branch(
            &shared.stable_key,
            self.keys(follower),
            self.keys(leader),
            failure,
            shared.source_span.clone(),
            first_edges
                .map(|edge| self.edge(edge.edge).source_span.clone())
                .collect(),
        ))
    }
}

struct Search<'a, 'r> {
    road: &'r Road<'a>,
    /// 判定间距：全部车型有效车宽的最大值。
    widths: &'r Widths,
    /// 已经过的边数；每延伸一条边计 1。
    travelled: u64,
    limit: u64,
    candidates: BoundedVec<Candidate>,
    follower: BoundedVec<BranchEdge>,
    leader: BoundedVec<BranchEdge>,
    /// 当前后车分支与前车分支前几条边比较完之后的状态；后车分支改变时清空，前车分支退回时截短。
    checkpoints: BoundedVec<Checkpoint>,
    moves: BoundedVec<Move>,
    rows: BoundedVec<Row>,
    edges: BoundedVec<LaneEdgeOrdinal>,
}

impl Search<'_, '_> {
    /// 交出各行，其余暂存随之释放。
    fn into_rows(self) -> (BoundedVec<Row>, BoundedVec<LaneEdgeOrdinal>) {
        (self.rows, self.edges)
    }

    fn run(&mut self) -> Result<(), Interruption> {
        for shared in self.road.edges() {
            let first_row = self.rows.len();
            let mut follower = None;
            while let Some(follower_edge) = self.road.next_edge(shared, &[], follower) {
                follower = Some(follower_edge);
                let mut leader = None;
                while let Some(leader_edge) = self.road.next_edge(shared, &[], leader) {
                    leader = Some(leader_edge);
                    if leader_edge != follower_edge {
                        self.search_pair(shared, follower_edge, leader_edge)?;
                    }
                }
            }
            self.order_rows(first_row);
        }
        Ok(())
    }

    /// 从一对首边起，沿每条合法后继搜索到让开为止。
    fn search_pair(
        &mut self,
        shared: LaneEdgeOrdinal,
        follower: LaneEdgeOrdinal,
        leader: LaneEdgeOrdinal,
    ) -> Result<(), Interruption> {
        self.follower.clear();
        self.leader.clear();
        self.checkpoints.clear();
        self.moves.clear();
        self.extend(Side::Follower, follower)?;
        self.extend(Side::Leader, leader)?;
        self.check_budget(shared)?;
        let separation_mm = f64::from(
            self.widths
                .reachable(self.road, shared, follower)
                .max(self.widths.reachable(self.road, shared, leader)),
        );
        let mut follower_complete = false;
        loop {
            let evaluation = Comparison {
                road: self.road,
                shared,
                follower: &self.follower,
                follower_complete,
                leader: &self.leader,
                separation_mm,
            }
            .evaluate(&mut self.checkpoints, &mut self.candidates)?;
            let cleared = match evaluation {
                Evaluation::Cleared(clearance) => Some(clearance),
                Evaluation::ExtendFollower => {
                    follower_complete = !self.descend(shared, Side::Follower, None)?;
                    if follower_complete {
                        self.push_move(Move::StopFollower)?;
                    }
                    None
                }
                Evaluation::ExtendLeader(end) => {
                    if self.revisits(shared, Side::Leader) {
                        return Err(never_clears(shared));
                    }
                    // 没有合法后继时，车辆在分支终点离开道路。
                    (!self.descend(shared, Side::Leader, None)?).then_some(end)
                }
            };
            let Some(clearance) = cleared else {
                continue;
            };
            self.push_row(shared, clearance)?;
            loop {
                match self.moves.pop() {
                    None => return Ok(()),
                    Some(Move::StopFollower) => {
                        follower_complete = false;
                        self.checkpoints.clear();
                    }
                    Some(Move::ExtendLeader) => {
                        let last = self.leader.pop().map(|edge| edge.edge);
                        self.checkpoints.truncate(self.leader.len());
                        if self.descend(shared, Side::Leader, last)? {
                            break;
                        }
                    }
                    Some(Move::ExtendFollower) => {
                        let last = self.follower.pop().map(|edge| edge.edge);
                        self.checkpoints.clear();
                        if self.descend(shared, Side::Follower, last)? {
                            break;
                        }
                        // 后车分支能驶回走过的边时，还须按到此为止的长度比较一次。
                        if self.revisits(shared, Side::Follower) {
                            follower_complete = true;
                            self.push_move(Move::StopFollower)?;
                            break;
                        }
                    }
                }
            }
        }
    }

    fn branch(&self, side: Side) -> &[BranchEdge] {
        match side {
            Side::Follower => &self.follower,
            Side::Leader => &self.leader,
        }
    }

    /// 分支从分流点起是否已经走过 `edge`。
    ///
    /// 第一次驶入共用边不算重复：分流之后还没有比较过它的几何。
    fn travelled_edge(&self, side: Side, edge: LaneEdgeOrdinal) -> bool {
        self.branch(side).iter().any(|other| other.edge == edge)
    }

    /// 分支的合法后继中是否有它走过的边。
    fn revisits(&self, shared: LaneEdgeOrdinal, side: Side) -> bool {
        let mut last = None;
        while let Some(next) = self.road.next_edge(shared, self.branch(side), last) {
            if self.travelled_edge(side, next) {
                return true;
            }
            last = Some(next);
        }
        false
    }

    /// 沿 `after` 之后的下一条尚未走过的合法后继延伸一条边；没有时返回 `false`。
    fn descend(
        &mut self,
        shared: LaneEdgeOrdinal,
        side: Side,
        after: Option<LaneEdgeOrdinal>,
    ) -> Result<bool, Interruption> {
        let mut last = after;
        while let Some(next) = self.road.next_edge(shared, self.branch(side), last) {
            if !self.travelled_edge(side, next) {
                self.extend(side, next)?;
                self.check_budget(shared)?;
                self.push_move(match side {
                    Side::Follower => Move::ExtendFollower,
                    Side::Leader => Move::ExtendLeader,
                })?;
                return Ok(true);
            }
            last = Some(next);
        }
        Ok(false)
    }

    fn extend(&mut self, side: Side, edge: LaneEdgeOrdinal) -> Result<(), Interruption> {
        let start_mm = self
            .branch(side)
            .last()
            .map_or(0, |last| last.start_mm + self.road.length_mm(last.edge));
        let branch = match side {
            Side::Follower => {
                self.checkpoints.clear();
                &mut self.follower
            }
            Side::Leader => &mut self.leader,
        };
        push(branch, BranchEdge { edge, start_mm }, Storage::Branch)?;
        self.travelled += 1;
        Ok(())
    }

    fn check_budget(&self, shared: LaneEdgeOrdinal) -> Result<(), Interruption> {
        if self.travelled > self.limit {
            return Err(Interruption::Unresolved {
                shared,
                failure: DivergingBranchFailure::SearchLimitExceeded {
                    limit: self.limit,
                    observed: self.travelled,
                },
            });
        }
        Ok(())
    }

    fn push_move(&mut self, value: Move) -> Result<(), Interruption> {
        push(&mut self.moves, value, Storage::Branch)
    }

    fn push_row(
        &mut self,
        shared: LaneEdgeOrdinal,
        clearance: Clearance,
    ) -> Result<(), Interruption> {
        // 让开位置总大于 0：两条中心线在分流点重合。超出 `u32` 毫米仍未让开的按始终不让开处理。
        let Some(clearance_mm) = ceil_mm(clearance.at_mm) else {
            return Err(never_clears(shared));
        };
        let clearance_mm = clearance_mm.max(1);
        // 让开位置恰在两条边的交界处时属于前一条边，前车分支到那里为止。
        let leader_edges = self.leader[..clearance.leader_edges]
            .iter()
            .rposition(|edge| edge.start_mm < u64::from(clearance_mm))
            .map_or(1, |last| last + 1);
        let projection_advance_mm = ceil_mm(clearance.advance_mm)
            .unwrap_or(u32::MAX)
            .min(clearance_mm);
        let row = Row {
            shared,
            edges_start: self.edges.len(),
            follower_edges: clearance.follower_edges,
            leader_edges,
            clearance_mm,
            projection_advance_mm,
        };
        for edge in &self.follower[..clearance.follower_edges] {
            push(&mut self.edges, edge.edge, Storage::Edges)?;
        }
        for edge in &self.leader[..leader_edges] {
            push(&mut self.edges, edge.edge, Storage::Edges)?;
        }
        push(&mut self.rows, row, Storage::Rows)
    }

    /// 把一个分流点的各行排成规范次序，并合并分支相同的行。
    ///
    /// 分支更长处的不同走法不影响让开位置之前的比较，因此分支相同的行结果也相同；仍取较大者，
    /// 与多行相容时的取值规则一致。
    fn order_rows(&mut self, first: usize) {
        let edges = &self.edges;
        let rows = &mut self.rows[first..];
        rows.sort_unstable_by(|left, right| left.compare_branches(right, edges));
        let mut kept = 0_usize;
        for index in 0..rows.len() {
            let row = rows[index];
            if index > 0 && rows[kept].compare_branches(&row, edges).is_eq() {
                let last = &mut rows[kept];
                last.clearance_mm = last.clearance_mm.max(row.clearance_mm);
                last.projection_advance_mm =
                    last.projection_advance_mm.max(row.projection_advance_mm);
            } else {
                kept = if index == 0 { 0 } else { kept + 1 };
                rows[kept] = row;
            }
        }
        let count = if rows.is_empty() { 0 } else { kept + 1 };
        self.rows.truncate(first + count);
    }
}

fn never_clears(shared: LaneEdgeOrdinal) -> Interruption {
    Interruption::Unresolved {
        shared,
        failure: DivergingBranchFailure::NeverClears,
    }
}

/// 分支所属的一方。
#[derive(Clone, Copy)]
enum Side {
    Follower,
    Leader,
}

fn push<T>(values: &mut BoundedVec<T>, value: T, storage: Storage) -> Result<(), Interruption> {
    if values.len() == values.capacity() {
        return Err(Interruption::Shortage(storage));
    }
    Ok(values.push(value)?)
}

/// 向上取整到毫米；超出 `u32` 时返回 `None`。
fn ceil_mm(value: f64) -> Option<u32> {
    let value = value.ceil().max(0.0);
    (value <= f64::from(u32::MAX)).then_some(value as u32)
}
