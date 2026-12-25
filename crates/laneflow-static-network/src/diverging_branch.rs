//! 分流邻接关系：由受检制品加载，按分流点查询。
//!
//! 加载时核对分支沿合法连接延伸、让开位置落在前车分支的末边内，以及每一对合法分支都有相容的
//! 行。让开位置由编译器求出，这里不从坐标重算。

use laneflow_format::ValueCheckedObjectView;
use laneflow_static_contract::LaneEdgeOrdinal;

use crate::builder::{
    SharedNetworkBuildOptions, allocate_vec, checked_ordinal_vector, checked_u32, poll_cancelled,
    structure_bytes,
};
use crate::traffic::logical_bytes;
use crate::{BuildError, BuildStructure, RangeU32, SharedManeuverNetwork, SharedRelationClosure};

const RELATION_SECTION: u32 = 3;
const DIVERGING_BRANCH_TABLE: u32 = 5;

/// 一对有向分支的让开位置与投影提前量。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DivergingBranchView<'a> {
    follower_branch: &'a [LaneEdgeOrdinal],
    leader_branch: &'a [LaneEdgeOrdinal],
    clearance_millimetres: u32,
    projection_advance_millimetres: u32,
}

impl<'a> DivergingBranchView<'a> {
    /// 后车分支从分流点起依次经过的边。
    #[must_use]
    pub const fn follower_branch(self) -> &'a [LaneEdgeOrdinal] {
        self.follower_branch
    }

    /// 前车分支从分流点起依次经过的边。
    #[must_use]
    pub const fn leader_branch(self) -> &'a [LaneEdgeOrdinal] {
        self.leader_branch
    }

    /// 让开位置：从分流点沿前车分支量起的里程，单位为毫米；大于 0。
    #[must_use]
    pub const fn clearance_millimetres(self) -> u32 {
        self.clearance_millimetres
    }

    /// 投影提前量，单位为毫米；不大于让开位置。
    #[must_use]
    pub const fn projection_advance_millimetres(self) -> u32 {
        self.projection_advance_millimetres
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DivergingBranchRow {
    pub(crate) follower: RangeU32,
    pub(crate) leader: RangeU32,
    pub(crate) clearance_millimetres: u32,
    pub(crate) projection_advance_millimetres: u32,
}

/// 全修订的分流邻接关系；没有车道几何的制品没有任何行。
pub struct SharedDivergingBranches {
    /// 每条 LaneEdge 作为共用边时的行区间；没有任何行时为空。
    pub(crate) row_ranges: Box<[RangeU32]>,
    pub(crate) rows: Box<[DivergingBranchRow]>,
    pub(crate) edges: Box<[LaneEdgeOrdinal]>,
    /// 每条 LaneEdge 在 `leader_rows` 中的区间；没有任何行时为空。
    pub(crate) leader_row_ranges: Box<[RangeU32]>,
    /// 前车分支经过各条边的行号，同一条边的按行号递增。
    pub(crate) leader_rows: Box<[u32]>,
}

impl SharedDivergingBranches {
    #[cfg(test)]
    pub(crate) fn empty_for_tests() -> Self {
        Self {
            row_ranges: Box::default(),
            rows: Box::default(),
            edges: Box::default(),
            leader_row_ranges: Box::default(),
            leader_rows: Box::default(),
        }
    }

    /// 从 `shared_edge` 末端分开的各对有向分支，按后车分支、前车分支的边序号排列。
    ///
    /// 该边末端不是分流点或制品没有车道几何时为空。
    pub fn branches(
        &self,
        shared_edge: LaneEdgeOrdinal,
    ) -> impl ExactSizeIterator<Item = DivergingBranchView<'_>> {
        self.shared_rows(shared_edge)
            .iter()
            .map(|row| self.view(*row))
    }

    /// [`Self::branches`] 中的第 `index` 对；越界返回 `None`。
    #[must_use]
    pub fn branch(
        &self,
        shared_edge: LaneEdgeOrdinal,
        index: usize,
    ) -> Option<DivergingBranchView<'_>> {
        self.shared_rows(shared_edge)
            .get(index)
            .map(|row| self.view(*row))
    }

    /// 前车分支经过 `edge` 的各对有向分支，不论从哪条共用边分开。
    pub fn branches_led_through(
        &self,
        edge: LaneEdgeOrdinal,
    ) -> impl ExactSizeIterator<Item = DivergingBranchView<'_>> {
        let range = self
            .leader_row_ranges
            .get(edge.index())
            .copied()
            .unwrap_or(RangeU32::new(0, 0));
        range
            .slice(&self.leader_rows)
            .iter()
            .map(|row| self.view(self.rows[*row as usize]))
    }

    fn shared_rows(&self, shared_edge: LaneEdgeOrdinal) -> &[DivergingBranchRow] {
        let range = self
            .row_ranges
            .get(shared_edge.index())
            .copied()
            .unwrap_or(RangeU32::new(0, 0));
        range.slice(&self.rows)
    }

    /// 全部行数。
    #[must_use]
    pub fn row_count(&self) -> u32 {
        u32::try_from(self.rows.len()).expect("build-checked row count fits u32")
    }

    fn view(&self, row: DivergingBranchRow) -> DivergingBranchView<'_> {
        DivergingBranchView {
            follower_branch: row.follower.slice(&self.edges),
            leader_branch: row.leader.slice(&self.edges),
            clearance_millimetres: row.clearance_millimetres,
            projection_advance_millimetres: row.projection_advance_millimetres,
        }
    }

    /// 本组件保留的逻辑字节数。
    #[must_use]
    pub fn retained_logical_bytes(&self) -> u64 {
        logical_bytes::<RangeU32>(self.row_ranges.len())
            + logical_bytes::<DivergingBranchRow>(self.rows.len())
            + logical_bytes::<LaneEdgeOrdinal>(self.edges.len())
            + logical_bytes::<RangeU32>(self.leader_row_ranges.len())
            + logical_bytes::<u32>(self.leader_rows.len())
    }
}

/// 分流邻接关系表的规模。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DivergingBranchCounts {
    pub(crate) rows: u32,
    pub(crate) edges: u32,
    /// 其中前车分支的边数。
    pub(crate) leader_edges: u32,
    pub(crate) longest_branch: u32,
}

const fn invariant() -> BuildError {
    BuildError::InputInvariant {
        structure: BuildStructure::DivergingBranches,
    }
}

const fn overflow() -> BuildError {
    BuildError::ArithmeticOverflow {
        structure: BuildStructure::DivergingBranches,
    }
}

fn table(
    view: ValueCheckedObjectView<'_>,
) -> Result<laneflow_format::RegistryCheckedTableView<'_>, BuildError> {
    view.registry_view()
        .section(RELATION_SECTION)
        .and_then(|section| section.table(DIVERGING_BRANCH_TABLE))
        .ok_or(invariant())
}

pub(crate) fn count(
    view: ValueCheckedObjectView<'_>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<DivergingBranchCounts, BuildError> {
    let table = table(view)?;
    let mut counts = DivergingBranchCounts {
        rows: table.row_count(),
        ..DivergingBranchCounts::default()
    };
    for (index, row) in table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        for tag in [2, 3] {
            let length = checked_ordinal_vector(row, tag, BuildStructure::DivergingBranches)?.len();
            counts.edges = counts.edges.checked_add(length).ok_or(overflow())?;
            if tag == 3 {
                counts.leader_edges = counts.leader_edges.checked_add(length).ok_or(overflow())?;
            }
            counts.longest_branch = counts.longest_branch.max(length);
        }
    }
    Ok(counts)
}

/// 构建时的暂存：先是按边的重复标记，随后是核对各对分支的两条路线与延伸次序。
pub(crate) fn scratch_bytes(
    counts: DivergingBranchCounts,
    lane_count: u32,
) -> Result<u64, BuildError> {
    const STRUCTURE: BuildStructure = BuildStructure::BuilderScratch;
    if counts.rows == 0 {
        return Ok(0);
    }
    let doubled = counts
        .longest_branch
        .checked_mul(2)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: STRUCTURE,
        })?;
    let search = structure_bytes::<LaneEdgeOrdinal>(doubled, STRUCTURE)?
        + structure_bytes::<Side>(doubled, STRUCTURE)?;
    Ok(structure_bytes::<u32>(lane_count, STRUCTURE)?.max(search))
}

/// 分支可以沿之延伸的已建路网数据。
#[derive(Clone, Copy)]
pub(crate) struct Connections<'a> {
    pub(crate) lane_lengths: &'a [u32],
    pub(crate) successor_ranges: &'a [RangeU32],
    pub(crate) successors: &'a [LaneEdgeOrdinal],
    pub(crate) maneuvers: &'a SharedManeuverNetwork,
    pub(crate) relations: &'a SharedRelationClosure,
}

impl Connections<'_> {
    fn is_internal(self, edge: LaneEdgeOrdinal) -> bool {
        self.relations.lane_edge_junction(edge).is_some()
    }

    /// 从 `shared` 末端出发、已依次经过 `branch` 之后可以合法驶入的各条边；可能重复。
    ///
    /// 路口外沿普通后继延伸，进入路口后只能沿一条机动路径驶到出口车道。
    fn next_edges(
        self,
        shared: LaneEdgeOrdinal,
        branch: &[LaneEdgeOrdinal],
    ) -> impl Iterator<Item = LaneEdgeOrdinal> {
        let last = branch.last().copied().unwrap_or(shared);
        let outside = !self.is_internal(last);
        let ordinary = self.successor_ranges[last.index()]
            .slice(self.successors)
            .iter()
            .copied()
            .filter(move |next| outside && !self.is_internal(*next));
        let maneuvers = self
            .maneuvers
            .transition_candidates(last)
            .unwrap_or(&[])
            .iter()
            .filter(move |candidate| {
                self.maneuvers
                    .maneuver_path(candidate.maneuver_path())
                    .is_some_and(|path| {
                        let position = candidate.transition_index() as usize;
                        self.follows_maneuver(shared, branch, path.edges(), position)
                    })
            })
            .map(|candidate| candidate.successor());
        ordinary.chain(maneuvers)
    }

    /// 分支进入路口以来的各边是否与机动路径中到 `position` 为止的各边相同。
    fn follows_maneuver(
        self,
        shared: LaneEdgeOrdinal,
        branch: &[LaneEdgeOrdinal],
        path: &[LaneEdgeOrdinal],
        position: usize,
    ) -> bool {
        let travelled = branch.iter().rev().chain(core::iter::once(&shared));
        for (offset, edge) in travelled.enumerate() {
            let Some(position) = position.checked_sub(offset) else {
                return false;
            };
            if path[position] != *edge {
                return false;
            }
            if position == 0 || !self.is_internal(*edge) {
                return position == 0;
            }
        }
        // 共用边在路口内：来路不影响从它的末端可以驶入哪些边。
        true
    }

    fn next_after(
        self,
        shared: LaneEdgeOrdinal,
        branch: &[LaneEdgeOrdinal],
        after: Option<LaneEdgeOrdinal>,
    ) -> Option<LaneEdgeOrdinal> {
        self.next_edges(shared, branch)
            .filter(|next| after.is_none_or(|after| *next > after))
            .min()
    }
}

/// 加载并核对分流邻接关系。
///
/// `required` 表示制品有车道几何和车型，此时每一对合法分支都须有相容的行；否则本表须为空。
pub(crate) fn build(
    view: ValueCheckedObjectView<'_>,
    counts: DivergingBranchCounts,
    required: bool,
    connections: Connections<'_>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<SharedDivergingBranches, BuildError> {
    const STRUCTURE: BuildStructure = BuildStructure::DivergingBranches;
    if !required && counts.rows != 0 {
        return Err(invariant());
    }
    let lane_count = u32::try_from(connections.lane_lengths.len()).map_err(|_| overflow())?;
    let mut rows = allocate_vec(counts.rows, STRUCTURE)?;
    let mut edges = allocate_vec(counts.edges, STRUCTURE)?;
    let range_count = if counts.rows == 0 { 0 } else { lane_count };
    let mut row_ranges = allocate_vec(range_count, STRUCTURE)?;
    row_ranges.resize(range_count as usize, RangeU32::new(0, 0));
    // 每条边最近一次出现在哪条分支中，用于发现同一分支内重复的边。
    let mut last_branch = allocate_vec::<u32>(range_count, STRUCTURE)?;
    last_branch.resize(range_count as usize, 0);

    let mut branch_number = 0_u32;
    for (index, row) in table(view)?.rows().enumerate() {
        let index = u32::try_from(index).map_err(|_| overflow())?;
        poll_cancelled(options, index)?;
        let shared = checked_u32(row, 1, STRUCTURE)?;
        if shared >= lane_count {
            return Err(invariant());
        }
        let shared = LaneEdgeOrdinal::from_raw(shared);
        let mut read_branch = |tag| {
            let values = checked_ordinal_vector(row, tag, STRUCTURE)?;
            let start = edges.len();
            branch_number = branch_number.checked_add(1).ok_or(overflow())?;
            for position in 0..values.len() {
                let edge = values
                    .get(position)
                    .filter(|edge| *edge < lane_count)
                    .map(LaneEdgeOrdinal::from_raw)
                    .ok_or(invariant())?;
                let seen = &mut last_branch[edge.index()];
                let repeated = core::mem::replace(seen, branch_number) == branch_number;
                if repeated
                    || !connections
                        .next_edges(shared, &edges[start..])
                        .any(|next| next == edge)
                {
                    return Err(invariant());
                }
                edges.push(edge);
            }
            Ok(RangeU32::new(
                u32::try_from(start).map_err(|_| overflow())?,
                values.len(),
            ))
        };
        let follower = read_branch(2)?;
        let leader = read_branch(3)?;
        let clearance_millimetres = checked_u32(row, 4, STRUCTURE)?;
        let mut last_edge_start = 0_u64;
        let mut branch_end = 0_u64;
        for edge in leader.slice(&edges) {
            last_edge_start = branch_end;
            branch_end += u64::from(connections.lane_lengths[edge.index()]);
        }
        let clearance = u64::from(clearance_millimetres);
        if clearance <= last_edge_start || clearance > branch_end {
            return Err(invariant());
        }
        let range: &mut RangeU32 = &mut row_ranges[shared.index()];
        if range.is_empty() {
            *range = RangeU32::new(index, 0);
        }
        *range = RangeU32::new(range.start(), index + 1 - range.start());
        rows.push(DivergingBranchRow {
            follower,
            leader,
            clearance_millimetres,
            projection_advance_millimetres: checked_u32(row, 5, STRUCTURE)?,
        });
    }
    drop(last_branch);
    let (leader_row_ranges, leader_rows) =
        index_leader_branches(&rows, &edges, counts.leader_edges, range_count, options)?;
    let result = SharedDivergingBranches {
        row_ranges: row_ranges.into_boxed_slice(),
        rows: rows.into_boxed_slice(),
        edges: edges.into_boxed_slice(),
        leader_row_ranges,
        leader_rows,
    };
    if required {
        check_coverage(
            &result,
            counts.longest_branch,
            lane_count,
            connections,
            options,
        )?;
    }
    Ok(result)
}

/// 按边列出前车分支经过它的行。分支内没有重复的边，每行在一条边上至多出现一次。
fn index_leader_branches(
    rows: &[DivergingBranchRow],
    edges: &[LaneEdgeOrdinal],
    entry_count: u32,
    range_count: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<LeaderRows, BuildError> {
    const STRUCTURE: BuildStructure = BuildStructure::DivergingBranches;
    let mut ranges = allocate_vec(range_count, STRUCTURE)?;
    ranges.resize(range_count as usize, RangeU32::new(0, 0));
    let mut leader_rows = allocate_vec(entry_count, STRUCTURE)?;
    leader_rows.resize(entry_count as usize, 0);
    for edge in rows.iter().flat_map(|row| row.leader.slice(edges)) {
        let range: &mut RangeU32 = &mut ranges[edge.index()];
        *range = RangeU32::new(0, range.len() + 1);
    }
    let mut start = 0;
    for range in &mut ranges {
        let count = range.len();
        *range = RangeU32::new(start, 0);
        start += count;
    }
    for (index, row) in rows.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| overflow())?;
        poll_cancelled(options, index)?;
        for edge in row.leader.slice(edges) {
            let range = &mut ranges[edge.index()];
            leader_rows[(range.start() + range.len()) as usize] = index;
            *range = RangeU32::new(range.start(), range.len() + 1);
        }
    }
    Ok((ranges.into_boxed_slice(), leader_rows.into_boxed_slice()))
}

type LeaderRows = (Box<[RangeU32]>, Box<[u32]>);

/// 核对时在一方分支上延伸的一条边。
#[derive(Clone, Copy)]
enum Side {
    Follower,
    Leader,
}

/// 已走过的一对分支与各行比较的结论。
enum Coverage {
    /// 已有一行的两条分支都不长于已走过的部分，继续延伸仍与它相容。
    Covered,
    /// 相容的行在这一方更长，须沿每条合法后继分别核对。
    Extend(Side),
    Missing,
}

fn comparable(left: &[LaneEdgeOrdinal], right: &[LaneEdgeOrdinal]) -> bool {
    left.iter().zip(right).all(|(left, right)| left == right)
}

fn coverage(
    branches: &SharedDivergingBranches,
    shared: LaneEdgeOrdinal,
    follower: &[LaneEdgeOrdinal],
    leader: &[LaneEdgeOrdinal],
) -> Coverage {
    let mut result = Coverage::Missing;
    for row in branches.branches(shared) {
        if !comparable(row.follower_branch, follower) || !comparable(row.leader_branch, leader) {
            continue;
        }
        if row.follower_branch.len() > follower.len() {
            result = Coverage::Extend(Side::Follower);
        } else if row.leader_branch.len() > leader.len() {
            result = Coverage::Extend(Side::Leader);
        } else {
            return Coverage::Covered;
        }
    }
    result
}

/// 从同一分流点分开的任意两条合法路线，两个方向都须至少有一行相容。
fn check_coverage(
    branches: &SharedDivergingBranches,
    longest_branch: u32,
    lane_count: u32,
    connections: Connections<'_>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    const STRUCTURE: BuildStructure = BuildStructure::DivergingBranches;
    let mut follower = allocate_vec(longest_branch, STRUCTURE)?;
    let mut leader = allocate_vec(longest_branch, STRUCTURE)?;
    let mut moves = allocate_vec(longest_branch.checked_mul(2).ok_or(overflow())?, STRUCTURE)?;
    for raw in 0..lane_count {
        poll_cancelled(options, raw)?;
        let shared = LaneEdgeOrdinal::from_raw(raw);
        let mut first_follower = None;
        while let Some(follower_edge) = connections.next_after(shared, &[], first_follower) {
            first_follower = Some(follower_edge);
            let mut first_leader = None;
            while let Some(leader_edge) = connections.next_after(shared, &[], first_leader) {
                first_leader = Some(leader_edge);
                if leader_edge == follower_edge {
                    continue;
                }
                // 没有任何行时没有预留暂存，这一对分支必然缺行。
                if branches.rows.is_empty() {
                    return Err(invariant());
                }
                follower.clear();
                leader.clear();
                follower.push(follower_edge);
                leader.push(leader_edge);
                check_pair(
                    branches,
                    shared,
                    connections,
                    &mut follower,
                    &mut leader,
                    &mut moves,
                )?;
            }
        }
    }
    Ok(())
}

/// 沿相容的行延伸一对分支，直到每条合法走法都有相容的行。
///
/// 只在某行更长的一方延伸，所以两条分支都不长于表中最长的分支，预留的容量足够。
fn check_pair(
    branches: &SharedDivergingBranches,
    shared: LaneEdgeOrdinal,
    connections: Connections<'_>,
    follower: &mut Vec<LaneEdgeOrdinal>,
    leader: &mut Vec<LaneEdgeOrdinal>,
    moves: &mut Vec<Side>,
) -> Result<(), BuildError> {
    moves.clear();
    loop {
        let (mut side, mut after) = match coverage(branches, shared, follower, leader) {
            Coverage::Missing => return Err(invariant()),
            Coverage::Extend(side) => (side, None),
            Coverage::Covered => match moves.pop() {
                None => return Ok(()),
                Some(side) => (side, branch_mut(side, follower, leader).pop()),
            },
        };
        loop {
            let branch = branch_mut(side, follower, leader);
            if let Some(next) = connections.next_after(shared, branch, after) {
                branch.push(next);
                moves.push(side);
                break;
            }
            match moves.pop() {
                None => return Ok(()),
                Some(previous) => {
                    side = previous;
                    after = branch_mut(side, follower, leader).pop();
                }
            }
        }
    }
}

fn branch_mut<'a>(
    side: Side,
    follower: &'a mut Vec<LaneEdgeOrdinal>,
    leader: &'a mut Vec<LaneEdgeOrdinal>,
) -> &'a mut Vec<LaneEdgeOrdinal> {
    match side {
        Side::Follower => follower,
        Side::Leader => leader,
    }
}
