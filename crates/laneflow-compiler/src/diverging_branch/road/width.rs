//! 分流首边的可达车宽。把完整机动的内部位置保留在各自路径中，
//! 不在两条路径共用的内部边上切换。先由最宽的边向前驱传播，每个状态只展开一次。

use super::{BoundedVec, LaneEdgeOrdinal, LedgerError, PassBudget, Plan, Road};
use core::cmp::Reverse;

pub(in crate::diverging_branch) struct Widths {
    by_state: BoundedVec<u32>,
    work: u64,
}

impl Widths {
    pub(in crate::diverging_branch) fn plan(road: &Road<'_>) -> Plan {
        let n = road.lir.lane_edges.len() + road.lir.maneuver_path_edges.len();
        let links = road.lir.lane_edge_successors.len() + road.lir.maneuver_path_edges.len();
        Plan::ZERO
            .array::<u32>(n)
            .array::<usize>(n + 1)
            .array::<usize>(links)
            .array::<(u32, usize)>(n)
            .array::<usize>(n)
    }

    pub(in crate::diverging_branch) fn build(
        road: &Road<'_>,
        pass: &PassBudget<'_>,
        limit: u64,
    ) -> Result<Self, LedgerError> {
        let lir = road.lir;
        let lanes = lir.lane_edges.len();
        let n = lanes + lir.maneuver_path_edges.len();
        let mut widths = pass.vec(n)?;
        widths.resize(n, 0u32)?;
        let mut starts = pass.vec(n + 1)?;
        starts.resize(n + 1, 0usize)?;
        let mut seeds = pass.vec(n)?;
        for edge in road.edges().filter(|e| !road.is_internal(*e)) {
            seeds.push((
                lir.lane_edges[edge.index()].design_vehicle.width_mm,
                edge.index(),
            ))?;
        }
        for path in &lir.maneuver_paths {
            let range = path.edges.as_usize_range();
            for i in range.start + 1..range.end - 1 {
                let e = lir.maneuver_path_edges[i];
                seeds.push((lir.lane_edges[e.index()].design_vehicle.width_mm, lanes + i))?;
            }
        }
        // 入、出口共用路口外状态。普通连接不能从内部位置直接跳出。
        let links = |visit: &mut dyn FnMut(usize, usize)| {
            for edge in road.edges().filter(|e| !road.is_internal(*e)) {
                let row = &lir.lane_edges[edge.index()];
                for next in &lir.lane_edge_successors[row.successors.as_usize_range()] {
                    if !road.is_internal(*next) {
                        visit(edge.index(), next.index())
                    }
                }
            }
            for path in &lir.maneuver_paths {
                let range = path.edges.as_usize_range();
                let mut from = lir.maneuver_path_edges[range.start].index();
                for i in range.start + 1..range.end {
                    let to = if i + 1 == range.end {
                        lir.maneuver_path_edges[i].index()
                    } else {
                        lanes + i
                    };
                    visit(from, to);
                    from = to;
                }
            }
        };
        links(&mut |_, to| starts[to + 1] += 1);
        for i in 1..=n {
            starts[i] += starts[i - 1];
        }
        let mut predecessors = pass.vec(starts[n])?;
        predecessors.resize(starts[n], 0usize)?;
        links(&mut |from, to| {
            starts[to + 1] -= 1;
            predecessors[starts[to + 1]] = from;
        });
        starts.rotate_left(1);
        starts[n] = predecessors.len();
        seeds.sort_unstable_by_key(|&(width, i)| (Reverse(width), i));
        let mut work = 0u64;
        let mut pending = pass.vec(n)?;
        'seeds: for &(width, seed) in seeds.iter() {
            if widths[seed] != 0 {
                continue;
            }
            widths[seed] = width;
            pending.push(seed)?;
            while let Some(to) = pending.pop() {
                for &from in &predecessors[starts[to]..starts[to + 1]] {
                    work += 1;
                    // 超预算的表永不查询，搜索入口会以首个分流点发出定位诊断。
                    if work > limit {
                        break 'seeds;
                    }
                    if widths[from] == 0 {
                        widths[from] = width;
                        pending.push(from)?;
                    }
                }
            }
        }
        Ok(Self {
            by_state: widths,
            work,
        })
    }

    pub(in crate::diverging_branch) fn bytes(&self) -> u64 {
        self.by_state.granted_bytes()
    }
    pub(in crate::diverging_branch) fn work(&self) -> u64 {
        self.work
    }

    pub(in crate::diverging_branch) fn reachable(
        &self,
        road: &Road<'_>,
        shared: LaneEdgeOrdinal,
        first: LaneEdgeOrdinal,
    ) -> u32 {
        if !road.is_internal(first) {
            return self.by_state[first.index()];
        }
        road.maneuver_members(shared)
            .iter()
            .filter_map(|m| {
                let path = &road.lir.maneuver_paths[m.path as usize];
                let next = path.edges.as_usize_range().start + m.position as usize + 1;
                (road.lir.maneuver_path_edges[next] == first)
                    .then(|| self.by_state[road.lir.lane_edges.len() + next])
            })
            .max()
            .expect("next_edge only returns legal internal steps")
    }
}
