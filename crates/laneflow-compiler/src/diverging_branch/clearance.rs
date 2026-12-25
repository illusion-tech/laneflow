//! 一对分支的让开位置与投影提前量。

use core::ops::ControlFlow;

use laneflow_static_contract::{AuthoringLaneOrdinal, LaneEdgeOrdinal};

use crate::ledger::BoundedVec;

use super::Interruption;
use super::distance::{Candidate, Piece, Segment, for_each_piece};
use super::road::{BranchEdge, Road};

/// 并行车道到路段终点为止，中心线距离还可以增大的幅度（米）。
const PARALLEL_GROWTH_METERS: f64 = 0.010;

/// 一对分支已经求出的结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Clearance {
    /// 让开位置的里程（毫米），尚未取整。
    pub(super) at_mm: f64,
    /// 让开位置之前前车里程与最近点里程之差的最大值（毫米），不小于 0，尚未取整。
    pub(super) advance_mm: f64,
    /// 后车分支到最近点所到达的最远一条边为止的边数。
    pub(super) follower_edges: usize,
    /// 前车分支到让开位置所在的边为止的边数。
    pub(super) leader_edges: usize,
}

/// 按两条分支当前的长度能得出的结论。
pub(super) enum Evaluation {
    Cleared(Clearance),
    /// 后车分支还没有达到比较范围的终点。
    ExtendFollower,
    /// 前车分支走完仍未让开；没有合法后继时，分支终点就是让开位置。
    ExtendLeader(Clearance),
}

/// 前车分支上已比较过的一段的累计结果。
#[derive(Clone, Copy)]
struct Progress {
    advance_mm: f64,
    /// 最近点到达的最远一条边在后车分支中的位置。
    reach: usize,
}

impl Progress {
    fn through(self, piece: &Piece, leader: &Segment, until_mm: f64) -> Self {
        if until_mm <= piece.mileages(leader).0 {
            return self;
        }
        Self {
            advance_mm: self.advance_mm.max(piece.maximum_advance(leader, until_mm)),
            reach: self.reach.max(piece.follower_edge),
        }
    }

    fn clearance(self, at_mm: f64, leader_edges: usize) -> Clearance {
        Clearance {
            at_mm,
            advance_mm: self.advance_mm,
            follower_edges: self.reach + 1,
            leader_edges,
        }
    }
}

/// 两条并行车道到路段终点为止的距离要求。
#[derive(Clone, Copy)]
struct Adjacency {
    leader: AuthoringLaneOrdinal,
    follower: AuthoringLaneOrdinal,
    threshold_meters: f64,
}

/// 逐片比较时的状态，只在一片处理完后更新。
#[derive(Clone, Copy)]
struct State {
    progress: Progress,
    /// 路口内最近一次分开之处；再次靠近时清除。
    separated: Option<Clearance>,
    /// 路口内首次成为并行车道之处。
    parallel: Option<Clearance>,
}

/// 前车分支比较完一条边之后的状态。
///
/// 后车分支不变时，前车分支延伸后由此继续，不必从头比较。
#[derive(Clone, Copy)]
pub(super) struct Checkpoint {
    state: State,
    adjacency: Option<Adjacency>,
    end_mm: f64,
}

impl Checkpoint {
    const START: Self = Self {
        state: State {
            progress: Progress {
                advance_mm: 0.0,
                reach: 0,
            },
            separated: None,
            parallel: None,
        },
        adjacency: None,
        end_mm: 0.0,
    };
}

enum Stop {
    Cleared(Clearance),
    ExtendFollower,
    /// 从前车里程 `from_mm` 起两车分处同一路段的不同车道，须先求出此后的距离要求。
    MeasureLanes {
        follower_edge: usize,
        from_mm: f64,
    },
}

/// 比较一对分支。
pub(super) struct Comparison<'a, 'r> {
    pub(super) road: &'r Road<'a>,
    /// 末端为分流点的共用边。
    pub(super) shared: LaneEdgeOrdinal,
    pub(super) follower: &'r [BranchEdge],
    /// 后车分支是否已经不能再延伸。
    pub(super) follower_complete: bool,
    pub(super) leader: &'r [BranchEdge],
    /// 判定间距（毫米）。
    pub(super) separation_mm: f64,
}

impl Comparison<'_, '_> {
    /// `checkpoints` 依次是前车分支前几条边比较完之后的状态，须由同一条后车分支得出；这里从其后的
    /// 一条边继续，并补上新比较完的各边。
    pub(super) fn evaluate(
        &self,
        checkpoints: &mut BoundedVec<Checkpoint>,
        candidates: &mut BoundedVec<Candidate>,
    ) -> Result<Evaluation, Interruption> {
        // 里程不能说明尚未经过的边离得多远：分支可能折返，须整段参与比较。这样结果也与它切成几条
        // 边无关。
        if !self.follower_complete && self.road.stops_midway(self.shared, self.follower) {
            return Ok(Evaluation::ExtendFollower);
        }
        let Checkpoint {
            mut state,
            mut adjacency,
            mut end_mm,
        } = checkpoints.last().copied().unwrap_or(Checkpoint::START);
        let compared = checkpoints.len();
        // 暂存中不能留有其他后车分支的线段。
        candidates.clear();
        let junction_edges = self
            .leader
            .iter()
            .position(|edge| !self.road.is_internal(edge.edge))
            .unwrap_or(self.leader.len());
        for (index, edge) in self.leader.iter().enumerate().skip(compared) {
            if index > 0 {
                if index == junction_edges
                    && let Some(separated) = state.separated
                {
                    return Ok(Evaluation::Cleared(separated));
                }
                // 重新共边：从共用边的起点起按同边占用跟车。
                if self.follower.iter().any(|other| other.edge == edge.edge) {
                    return Ok(Evaluation::Cleared(
                        state.progress.clearance(edge.start_mm as f64, index),
                    ));
                }
            }
            for segment in self.road.segments(index, *edge, false) {
                end_mm = segment.end_mm;
                // 求出距离要求后从中断的那一片继续，已处理的各片不重复计入。
                let mut visited = 0_usize;
                loop {
                    let mut position = 0_usize;
                    let stop =
                        for_each_piece(&segment, self.follower_segments(), candidates, |piece| {
                            position += 1;
                            if position <= visited {
                                return ControlFlow::Continue(());
                            }
                            self.visit(
                                piece,
                                &segment,
                                index < junction_edges,
                                adjacency.as_ref(),
                                &mut state,
                            )?;
                            visited = position;
                            ControlFlow::Continue(())
                        })?;
                    match stop {
                        ControlFlow::Continue(()) => break,
                        ControlFlow::Break(Stop::Cleared(clearance)) => {
                            return Ok(Evaluation::Cleared(clearance));
                        }
                        ControlFlow::Break(Stop::ExtendFollower) => {
                            return Ok(Evaluation::ExtendFollower);
                        }
                        ControlFlow::Break(Stop::MeasureLanes {
                            follower_edge,
                            from_mm,
                        }) => {
                            candidates.clear();
                            adjacency =
                                self.measure_lanes(index, follower_edge, from_mm, candidates)?;
                            candidates.clear();
                        }
                    }
                }
            }
            checkpoints.push(Checkpoint {
                state,
                adjacency,
                end_mm,
            })?;
        }
        Ok(Evaluation::ExtendLeader(
            state.progress.clearance(end_mm, self.leader.len()),
        ))
    }

    fn follower_segments(&self) -> impl Iterator<Item = Segment> {
        let count = self.follower.len();
        self.follower
            .iter()
            .enumerate()
            .flat_map(move |(index, edge)| self.road.segments(index, *edge, index + 1 == count))
    }

    /// 处理前车线段上的一片，得出让开位置或需要更长的后车分支时停止。
    fn visit(
        &self,
        piece: &Piece,
        leader: &Segment,
        in_junction: bool,
        adjacency: Option<&Adjacency>,
        state: &mut State,
    ) -> ControlFlow<Stop> {
        let (start_mm, end_mm) = piece.mileages(leader);
        let edges = leader.edge_index + 1;
        let before = state.progress;
        let found = |at_mm| before.through(piece, leader, at_mm).clearance(at_mm, edges);

        let mut parallel = state.parallel;
        if let Some((leader_lane, follower_lane)) = self.lanes(leader, piece) {
            match adjacency {
                Some(known) if known.leader == leader_lane && known.follower == follower_lane => {
                    if parallel.is_none() {
                        parallel = piece
                            .first_reaching(leader, known.threshold_meters)
                            .map(found);
                    }
                }
                _ => {
                    return ControlFlow::Break(Stop::MeasureLanes {
                        follower_edge: piece.follower_edge,
                        from_mm: start_mm,
                    });
                }
            }
        }

        let separation = self.separation_mm / 1_000.0;
        let mut separated = state.separated;
        let cleared = if in_junction {
            if !piece.ends_at_least(separation) {
                separated = None;
            } else if let Some(at_mm) = piece.last_reaching(leader, separation) {
                separated = Some(found(at_mm));
            } else if separated.is_none() {
                separated = Some(found(start_mm));
            }
            // 并行之前的分开要等驶出路口才能确认；没有这样的分开时，并行就是最先成立的一处。
            parallel.filter(|parallel| {
                separated.is_none_or(|separated| separated.at_mm >= parallel.at_mm)
            })
        } else {
            let separated = piece.first_reaching(leader, separation).map(found);
            match (separated, parallel) {
                (Some(separated), Some(parallel)) if parallel.at_mm < separated.at_mm => {
                    Some(parallel)
                }
                (separated, parallel) => separated.or(parallel),
            }
        };

        // 比较范围还须延伸到比前车里程再远一个判定间距处，最近点也不能停在它的末端。
        let until_mm = cleared.map_or(end_mm, |clearance| clearance.at_mm);
        let follower_end_mm = self
            .follower
            .last()
            .map_or(0, |last| last.start_mm + self.road.length_mm(last.edge))
            as f64;
        if !self.follower_complete
            && (piece.at_follower_end || follower_end_mm < until_mm + self.separation_mm)
        {
            return ControlFlow::Break(Stop::ExtendFollower);
        }
        if let Some(clearance) = cleared {
            return ControlFlow::Break(Stop::Cleared(clearance));
        }
        *state = State {
            progress: before.through(piece, leader, end_mm),
            separated,
            parallel,
        };
        ControlFlow::Continue(())
    }

    /// 两车分处同一 RoadSection 的不同 AuthoringLane 时，返回前车与后车的车道。
    fn lanes(
        &self,
        leader: &Segment,
        piece: &Piece,
    ) -> Option<(AuthoringLaneOrdinal, AuthoringLaneOrdinal)> {
        let leader = self.road.lane(self.leader[leader.edge_index].edge)?;
        let follower = self.road.lane(self.follower[piece.follower_edge].edge)?;
        (leader.road_section == follower.road_section && leader.ordinal != follower.ordinal)
            .then_some((leader.ordinal, follower.ordinal))
    }

    /// 沿两条车道量到路段终点，求出成为并行车道所需的距离。
    fn measure_lanes(
        &self,
        leader_index: usize,
        follower_index: usize,
        from_mm: f64,
        candidates: &mut BoundedVec<Candidate>,
    ) -> Result<Option<Adjacency>, Interruption> {
        let leader = self.leader[leader_index];
        let follower = self.follower[follower_index];
        let (Some(leader_lane), Some(follower_lane)) =
            (self.road.lane(leader.edge), self.road.lane(follower.edge))
        else {
            return Ok(None);
        };
        let follower_rest = self.road.rest_of_lane(follower_lane, follower.edge);
        let mut widest = 0.0_f64;
        for edge in along_lane(
            self.road,
            leader,
            self.road.rest_of_lane(leader_lane, leader.edge),
        ) {
            for segment in self.road.segments(leader_index, edge, false) {
                if segment.end_mm <= from_mm {
                    continue;
                }
                let follower_edges = self.follower[..follower_index]
                    .iter()
                    .copied()
                    .chain(along_lane(self.road, follower, follower_rest));
                let result = for_each_piece::<()>(
                    &segment,
                    follower_edges.flat_map(|edge| self.road.segments(0, edge, false)),
                    candidates,
                    |piece| {
                        if piece.mileages(&segment).1 > from_mm {
                            widest = widest.max(piece.maximum_distance_from(&segment, from_mm));
                        }
                        ControlFlow::Continue(())
                    },
                )?;
                debug_assert!(result.is_continue());
            }
        }
        Ok(Some(Adjacency {
            leader: leader_lane.ordinal,
            follower: follower_lane.ordinal,
            threshold_meters: widest - PARALLEL_GROWTH_METERS,
        }))
    }
}

/// 从 `first` 起沿车道依次经过的各边；`edges` 的首项就是 `first`。
fn along_lane<'a>(
    road: &'a Road<'_>,
    first: BranchEdge,
    edges: &'a [LaneEdgeOrdinal],
) -> impl Iterator<Item = BranchEdge> + 'a {
    edges.iter().scan(first.start_mm, move |start_mm, edge| {
        let current = BranchEdge {
            edge: *edge,
            start_mm: *start_mm,
        };
        *start_mm += road.length_mm(*edge);
        Some(current)
    })
}
