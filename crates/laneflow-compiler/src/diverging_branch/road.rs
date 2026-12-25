//! 分支沿合法连接的延伸，以及分支上的中心线线段。

use laneflow_static_contract::LaneEdgeOrdinal;

use crate::ledger::{BoundedVec, LedgerError, PassBudget, Plan};
use crate::lir::{LirAuthoringLane, LirUnitStorage};

use super::distance::Segment;

/// 分支上的一条边与它的起点里程。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct BranchEdge {
    pub(super) edge: LaneEdgeOrdinal,
    /// 从分流点量到本边起点的里程，沿途取交通正本长度。
    pub(super) start_mm: u64,
}

/// 机动路径经过一条边后还要继续的一处位置。
#[derive(Clone, Copy, Default)]
struct ManeuverMember {
    path: u32,
    position: u32,
}

const NO_LANE: u32 = u32::MAX;

/// 只读路网与按边建立的索引。
pub(super) struct Road<'a> {
    pub(super) lir: &'a LirUnitStorage,
    /// 边所属的 AuthoringLane；不属于任何车道时为 [`NO_LANE`]。
    lane_by_edge: BoundedVec<u32>,
    internal: BoundedVec<bool>,
    maneuver_starts: BoundedVec<u32>,
    maneuver_members: BoundedVec<ManeuverMember>,
}

fn continuing_positions(lir: &LirUnitStorage) -> usize {
    lir.maneuver_paths
        .iter()
        .map(|path| path.edges.as_usize_range().len().saturating_sub(1))
        .sum()
}

impl<'a> Road<'a> {
    /// 索引的计划字节。
    pub(super) fn plan(lir: &LirUnitStorage) -> Plan {
        let edges = lir.lane_edges.len();
        Plan::ZERO
            .array::<u32>(edges)
            .array::<bool>(edges)
            .array::<u32>(edges + 1)
            .array::<ManeuverMember>(continuing_positions(lir))
    }

    pub(super) fn new(lir: &'a LirUnitStorage, pass: &PassBudget<'_>) -> Result<Self, LedgerError> {
        let edges = lir.lane_edges.len();
        let mut lane_by_edge = pass.vec(edges)?;
        lane_by_edge.resize(edges, NO_LANE)?;
        for lane in lir.authoring_lanes.iter() {
            for edge in &lir.authoring_lane_edges[lane.edge_chain.as_usize_range()] {
                lane_by_edge[edge.index()] = lane.ordinal.raw();
            }
        }
        let mut internal = pass.vec(edges)?;
        internal.resize(edges, false)?;
        for relation in lir.junction_internal_edges.iter() {
            internal[relation.edge.index()] = true;
        }

        // 先把每条边的项数记在下一格，累加后得到起点；填充时起点逐项后移，恰好回到终点。
        let mut maneuver_starts = pass.vec::<u32>(edges + 1)?;
        maneuver_starts.resize(edges + 1, 0)?;
        let members = || {
            lir.maneuver_paths
                .iter()
                .enumerate()
                .flat_map(|(path, row)| {
                    let edges = &lir.maneuver_path_edges[row.edges.as_usize_range()];
                    edges[..edges.len().saturating_sub(1)]
                        .iter()
                        .enumerate()
                        .map(move |(position, edge)| (edge.index(), path as u32, position as u32))
                })
        };
        let mut total = 0_u32;
        for (edge, _, _) in members() {
            maneuver_starts[edge] += 1;
            total += 1;
        }
        let mut next = total;
        for start in maneuver_starts.iter_mut().rev() {
            next -= *start;
            *start = next;
        }
        let mut maneuver_members = pass.vec(continuing_positions(lir))?;
        maneuver_members.resize(continuing_positions(lir), ManeuverMember::default())?;
        for (edge, path, position) in members() {
            let slot = maneuver_starts[edge] as usize;
            maneuver_members[slot] = ManeuverMember { path, position };
            maneuver_starts[edge] += 1;
        }
        // 每格现在是本边的终点，即下一条边的起点；整体后移一格恢复为起点。
        maneuver_starts.rotate_right(1);
        maneuver_starts[0] = 0;
        Ok(Self {
            lir,
            lane_by_edge,
            internal,
            maneuver_starts,
            maneuver_members,
        })
    }

    /// 索引持有的授予字节。
    pub(super) fn granted_bytes(&self) -> u64 {
        self.lane_by_edge.granted_bytes()
            + self.internal.granted_bytes()
            + self.maneuver_starts.granted_bytes()
            + self.maneuver_members.granted_bytes()
    }

    /// 全部车道边，按规范序号。
    pub(super) fn edges(&self) -> impl Iterator<Item = LaneEdgeOrdinal> + use<'a> {
        self.lir.lane_edges.iter().map(|edge| edge.ordinal)
    }

    pub(super) fn is_internal(&self, edge: LaneEdgeOrdinal) -> bool {
        self.internal[edge.index()]
    }

    pub(super) fn lane(&self, edge: LaneEdgeOrdinal) -> Option<&'a LirAuthoringLane> {
        let lane = self.lane_by_edge[edge.index()];
        (lane != NO_LANE).then(|| &self.lir.authoring_lanes[lane as usize])
    }

    /// 车道中从 `edge` 起到路段终点的各边。
    pub(super) fn rest_of_lane(
        &self,
        lane: &LirAuthoringLane,
        edge: LaneEdgeOrdinal,
    ) -> &'a [LaneEdgeOrdinal] {
        let chain = &self.lir.authoring_lane_edges[lane.edge_chain.as_usize_range()];
        let position = chain.iter().position(|member| *member == edge);
        position.map_or(&[], |position| &chain[position..])
    }

    /// 分支是否停在一段的中途：在机动内部，或者不在机动入口而且只有一条合法后继。
    ///
    /// 把一条边切成首尾相接的几条，只会增加这样的中途位置。
    pub(super) fn stops_midway(&self, shared: LaneEdgeOrdinal, branch: &[BranchEdge]) -> bool {
        let last = branch.last().map_or(shared, |edge| edge.edge);
        if self.is_internal(last) {
            return true;
        }
        // 机动可以没有内部边，所以路口入口按机动的首边判断，不看下一条边是否在路口内。
        let enters_junction = self
            .maneuver_members(last)
            .iter()
            .any(|member| member.position == 0);
        !enters_junction
            && self
                .next_edge(shared, branch, None)
                .is_some_and(|next| self.next_edge(shared, branch, Some(next)).is_none())
    }

    /// 经过 `edge` 后还要继续的各条机动路径。
    fn maneuver_members(&self, edge: LaneEdgeOrdinal) -> &[ManeuverMember] {
        let members = self.maneuver_starts[edge.index()] as usize
            ..self.maneuver_starts[edge.index() + 1] as usize;
        &self.maneuver_members[members]
    }

    pub(super) fn length_mm(&self, edge: LaneEdgeOrdinal) -> u64 {
        u64::from(self.lir.lane_edges[edge.index()].length_mm)
    }

    /// 从 `shared` 末端出发、已依次经过 `branch` 之后，可以合法驶入的边中大于 `after` 的最小者。
    ///
    /// 路口外沿车道图的后继延伸；进入路口后只能沿一条机动路径驶到出口车道。
    pub(super) fn next_edge(
        &self,
        shared: LaneEdgeOrdinal,
        branch: &[BranchEdge],
        after: Option<LaneEdgeOrdinal>,
    ) -> Option<LaneEdgeOrdinal> {
        let last = branch.last().map_or(shared, |edge| edge.edge);
        let ordinary = &self.lir.lane_edge_successors[self.lir.lane_edges[last.index()]
            .successors
            .as_usize_range()];
        let ordinary = ordinary
            .iter()
            .copied()
            .filter(|next| !self.is_internal(last) && !self.is_internal(*next));
        let maneuvers = self
            .maneuver_members(last)
            .iter()
            .filter(|member| self.follows_maneuver(shared, branch, **member))
            .map(|member| {
                let row = &self.lir.maneuver_paths[member.path as usize];
                self.lir.maneuver_path_edges[row.edges.as_usize_range()]
                    [member.position as usize + 1]
            });
        ordinary
            .chain(maneuvers)
            .filter(|next| after.is_none_or(|after| *next > after))
            .min()
    }

    /// 分支进入路口以来的各边是否与机动路径逐边相同。
    fn follows_maneuver(
        &self,
        shared: LaneEdgeOrdinal,
        branch: &[BranchEdge],
        member: ManeuverMember,
    ) -> bool {
        let row = &self.lir.maneuver_paths[member.path as usize];
        let path = &self.lir.maneuver_path_edges[row.edges.as_usize_range()];
        let travelled = branch
            .iter()
            .rev()
            .map(|edge| edge.edge)
            .chain(core::iter::once(shared));
        let mut position = member.position as usize;
        for edge in travelled {
            if path[position] != edge {
                return false;
            }
            if position == 0 || !self.is_internal(edge) {
                return position == 0;
            }
            position -= 1;
        }
        // 共用边在路口内：来路不影响从它的末端可以驶入哪些边。
        true
    }

    /// 分支上一条边的中心线线段。
    pub(super) fn segments(
        &self,
        edge_index: usize,
        branch_edge: BranchEdge,
        last_edge: bool,
    ) -> impl Iterator<Item = Segment> + use<'a> {
        let lir = self.lir;
        let geometry = &lir.lane_edge_geometries[branch_edge.edge.index()];
        let points = &lir.canonical_points[geometry.points.as_usize_range()];
        let rows = &lir.spatial_segments[geometry.segments.as_usize_range()];
        let start_mm = branch_edge.start_mm as f64;
        let length_mm = f64::from(lir.lane_edges[branch_edge.edge.index()].length_mm);
        // 中心线弧长与交通正本长度可以相差一个容差，里程按比例换算到正本长度。
        let scale = length_mm / f64::from(geometry.arc_length_meters);
        let count = rows.len();
        let mut segment_start_mm = start_mm;
        rows.iter().enumerate().map(move |(index, row)| {
            let last = index + 1 == count;
            let end_mm = if last {
                start_mm + length_mm
            } else {
                start_mm + f64::from(row.cumulative_end_meters) * scale
            };
            let from = points[index];
            let to = points[index + 1];
            let segment = Segment {
                from: [from.x, from.y, from.z].map(f64::from),
                to: [to.x, to.y, to.z].map(f64::from),
                start_mm: segment_start_mm,
                end_mm,
                length_meters: f64::from(row.length_meters),
                edge_index,
                last: last && last_edge,
            };
            segment_start_mm = end_mm;
            segment
        })
    }
}
