//! 联合设计 §6.6：授权所需的空间，以及授权时可以略过的旁支前车。
//!
//! 略过只取决于拍初已提交状态和静态路网，每次现算，不保存。

use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverGateOrdinal, ManeuverPathOrdinal};
use laneflow_static_network::VehicleProfileView;

use super::{Body, BranchLink};
use crate::kernel::held_approach::rest_window_mm;
use crate::kernel::phase::StepReadView;
use crate::kernel::tick::rests_behind_leader;
use crate::{DownstreamRoutePoint, ParkingBinding, VehicleHandle, VehicleState};

/// 行程余数对起步最不利的取值。
const WORST_CARRY_UM: u16 = 999;

/// 判断一辆车能否独立到达某个车头位置所需的车辆参数。
#[derive(Clone, Copy)]
pub(super) struct Reach {
    profile: VehicleProfileView,
    speed_limit_mm_s: u32,
    delta_s: f32,
    /// 前车在这么远以外时不影响静止车辆起步。
    pub(super) window_mm: i64,
}

impl Reach {
    /// 前方 `rear_mm` 处的车尾一直不动时，车辆仍会到达 `target_mm`。里程从同一点量起。
    ///
    /// 假定车辆静止、车头在目标之前 1 mm；停稳判定对余量是单调的，更靠后的车辆也能到达。
    pub(super) fn arrives_behind(self, target_mm: i64, rear_mm: i64) -> bool {
        !rests_behind_leader(
            self.profile,
            self.speed_limit_mm_s,
            rear_mm - (target_mm - 1),
            WORST_CARRY_UM,
            self.delta_s,
        )
    }

    /// 车辆停稳时到前方车尾的最大距离，包括最小间距。车尾在这一距离以外就不妨碍到达。
    pub(super) fn rest_gap_mm(self) -> i64 {
        let (mut rests, mut starts) = (0, self.window_mm + 1);
        while starts - rests > 1 {
            let gap_mm = rests + (starts - rests) / 2;
            if self.arrives_behind(1, gap_mm) {
                starts = gap_mm;
            } else {
                rests = gap_mm;
            }
        }
        rests
    }

    /// 同 [`Self::arrives_behind`]，前方是旁支前车。到达之前就让开的，只须能到达让开的位置。
    pub(super) fn arrives_past(self, target_mm: i64, body: Body<'_>, link: BranchLink) -> bool {
        self.arrives_behind(
            target_mm.min(body.front_mm + link.follower_release_mm),
            body.front_mm + link.gap_mm,
        )
    }
}

impl<'a> StepReadView<'a> {
    /// 除可以略过的旁支前车以外，前车都让出了到 `required` 为止的路段和其后的 `gap_mm`。
    ///
    /// `None` 表示车辆、路线或车型不一致。
    pub(crate) fn leaders_leave_room(
        self,
        state: &VehicleState,
        required: DownstreamRoutePoint,
        gap_mm: u32,
    ) -> Option<bool> {
        let body = self.body_of(state)?;
        let required_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?;
        let within_mm = required_mm - body.front_mm + i64::from(gap_mm) - 1;
        if within_mm < 0 {
            return Some(true);
        }
        // 超出有限毫米窗口的空间无法证明，按没有让出处理，与所需位置本身超出窗口时相同。
        let Ok(window_mm) = u32::try_from(within_mm) else {
            return Some(false);
        };
        let ordinary = self.derived.occupancy.leader_gap(
            state.handle,
            &body.route.edges,
            body.cursor,
            body.progress_mm,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            crate::kernel::occupancy::LeaderQueryHorizon::new(window_mm, window_mm),
        );
        if ordinary.is_some() {
            return Some(false);
        }
        self.each_branch_leaves_room(state, body, required_mm, within_mm)
    }

    /// [`Self::leaders_leave_room`] 中只看旁支前车的部分。
    pub(crate) fn branch_leaders_leave_room(
        self,
        state: &VehicleState,
        required: DownstreamRoutePoint,
        gap_mm: u32,
    ) -> Option<bool> {
        let body = self.body_of(state)?;
        let required_mm = body
            .route
            .mileage_mm(required.route_edge_index(), required.progress_mm())?;
        let within_mm = required_mm - body.front_mm + i64::from(gap_mm) - 1;
        self.each_branch_leaves_room(state, body, required_mm, within_mm)
    }

    fn each_branch_leaves_room(
        self,
        state: &VehicleState,
        body: Body<'a>,
        required_mm: i64,
        within_mm: i64,
    ) -> Option<bool> {
        let mut allowed = Some(true);
        // 证明用的参数只在遇到间隙不足的旁支前车时才需要。
        self.visit_branch_leaders(state.handle, body, within_mm, |leader| {
            if allowed == Some(true) {
                allowed = self.may_pass(state, body, required_mm, leader.vehicle, leader.link);
            }
        });
        allowed
    }

    /// 旁支前车 `leader` 是否满足 §6.6 的四项略过条件。
    fn may_pass(
        self,
        subject: &VehicleState,
        subject_body: Body<'a>,
        required_mm: i64,
        leader: VehicleHandle,
        link: BranchLink,
    ) -> Option<bool> {
        // 条件 1：车尾已经离开共用边。
        if link.rear_mm < 0 {
            return Some(false);
        }
        // 条件 2：持有已提交的预约，最远 clearance 不早于让开位置。准入预检中的新车没有预约。
        let Some(reservation) = self.conflict_read().reservation(leader) else {
            return Some(false);
        };
        let state = self.vehicle_state(leader)?;
        let body = self.body_of(&state)?;
        let release_mm =
            body.route.diverges.point(link.leader_point).point_mm as i64 + link.clearance_mm;
        let range = reservation.passage_range();
        let first = usize::try_from(range.first_conflict_occurrence_index()).ok()?;
        let count = usize::try_from(range.passage_count()).ok()?;
        let farthest = body
            .route
            .conflicts
            .get(first..first.checked_add(count)?)?
            .iter()
            .map(|occurrence| occurrence.clearance)
            .max()?;
        if body
            .route
            .mileage_mm(farthest.route_edge_index, farthest.progress_mm)?
            < release_mm
        {
            return Some(false);
        }
        // 条件 3：能独立到达使车尾处于让开位置的车头位置。
        let front_mm = release_mm + i64::from(state.length_mm);
        if !self.arrives_alone(&state, body, range.admission_gate_hop(), front_mm)? {
            return Some(false);
        }
        // 条件 4：让开后不会过早回到 subject 的路线。
        Some(!self.returns_early(body, subject, subject_body, required_mm)?)
    }

    pub(super) fn reach_of(
        self,
        state: &VehicleState,
        body: Body<'a>,
        target_mm: i64,
    ) -> Option<Reach> {
        let traffic = self.binding.revision.traffic();
        let profile = traffic.relations().vehicle_profile(state.profile)?;
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let edge = body.route.edges[body.route.cursor_before(target_mm)];
        Some(Reach {
            profile,
            speed_limit_mm_s: *traffic
                .lane_speed_limits_millimetres_per_second()
                .get(edge.index())?,
            delta_s,
            window_mm: rest_window_mm(profile, delta_s)?,
        })
    }

    /// 已经越过 `gate_hop` 处 Gate 的车辆能否独立到达车头里程 `target_mm`。
    fn arrives_alone(
        self,
        state: &VehicleState,
        body: Body<'a>,
        gate_hop: u32,
        target_mm: i64,
    ) -> Option<bool> {
        if !self.bounds_reach(state, body, gate_hop, target_mm)? {
            return Some(false);
        }
        let reach = self.reach_of(state, body, target_mm)?;
        let farthest_mm = target_mm + reach.window_mm;
        // 其他来路的汇入点都当作停着一辆车的车尾，不论那里此刻有没有车。
        for index in body.cursor + 1..body.route.edges.len() {
            let start_mm = body.route.mileage_mm(u32::try_from(index).ok()?, 0)?;
            if start_mm > farthest_mm {
                break;
            }
            if self.joined_from_elsewhere(body, index) && !reach.arrives_behind(target_mm, start_mm)
            {
                return Some(false);
            }
        }
        self.leaders_let_arrive(state.handle, body, reach, target_mm)
    }

    /// 各硬边界都不早于车头里程 `target_mm`。
    fn bounds_reach(
        self,
        state: &VehicleState,
        body: Body<'a>,
        gate_hop: u32,
        target_mm: i64,
    ) -> Option<bool> {
        let route = body.route;
        let next_gate = route
            .gate_hops
            .get(route.gate_hops.partition_point(|hop| *hop <= gate_hop))
            .copied();
        let next_handoff = route.next_handoff_hop(u32::try_from(body.cursor).ok()?);
        // 下一道 Gate 和登记横移的源边末端都在这一条边的末端。
        for hop in [next_gate, next_handoff].into_iter().flatten() {
            if route.mileage_mm(hop.checked_add(1)?, 0)? < target_mm {
                return Some(false);
            }
        }
        if let Some(ParkingBinding::Reserved(reservation)) =
            self.committed.parking.binding(state.handle)
        {
            let (_, progress_mm) = self.reservation_anchor(reservation)?;
            if route.mileage_mm(reservation.entry_route_occurrence(), progress_mm)? < target_mm {
                return Some(false);
            }
        }
        Some(route.end_mm() >= target_mm)
    }

    /// 拍初在前方的车辆都不再前进时，车辆仍会到达 `target_mm`。
    fn leaders_let_arrive(
        self,
        vehicle: VehicleHandle,
        body: Body<'a>,
        reach: Reach,
        target_mm: i64,
    ) -> Option<bool> {
        let within_mm = target_mm + reach.window_mm - body.front_mm;
        // 超出有限毫米窗口时可能有查不到的前车，不能证明会到达。
        let Ok(window_mm) = u32::try_from(within_mm.max(0)) else {
            return Some(false);
        };
        if let Some(leader) = self.nearest_ordinary_leader(vehicle, body, window_mm)
            && !reach.arrives_behind(target_mm, body.front_mm + leader.gap_mm)
        {
            return Some(false);
        }
        let mut arrives = true;
        self.visit_branch_leaders(vehicle, body, within_mm, |leader| {
            arrives &= reach.arrives_past(target_mm, body, leader.link);
        });
        Some(arrives)
    }

    /// 路线第 `index` 条边是否还可以从前一条边以外驶入。
    fn joined_from_elsewhere(self, body: Body<'a>, index: usize) -> bool {
        let edges = &body.route.edges;
        self.binding
            .revision
            .traffic()
            .predecessors(edges[index])
            .is_some_and(|all| all.iter().any(|other| *other != edges[index - 1]))
    }

    /// `leader` 不经须重新授权的 Gate 就能驶到的某处汇入点，是否会使 `subject` 不能独立到达
    /// `required_mm`。只看合法连接，不看 `leader` 登记的路线。
    fn returns_early(
        self,
        leader: Body<'a>,
        subject: &VehicleState,
        subject_body: Body<'a>,
        required_mm: i64,
    ) -> Option<bool> {
        let route = subject_body.route;
        let reach = self.reach_of(subject, subject_body, required_mm)?;
        // 停在这些边起点的车尾会挡住 subject。余量越大越不会停稳，所以它们首尾相接。
        let first = subject_body.cursor + 1;
        let mut end = first;
        let mut joined = false;
        while end < route.edges.len()
            && !reach.arrives_behind(required_mm, route.mileage_mm(u32::try_from(end).ok()?, 0)?)
        {
            joined |= self.joined_from_elsewhere(subject_body, end);
            end += 1;
        }
        if !joined {
            return Some(false);
        }
        let blocked = |from: LaneEdgeOrdinal, to: LaneEdgeOrdinal| {
            (first..end).any(|index| route.edges[index] == to && route.edges[index - 1] != from)
        };
        Some(Search::new(self).reaches(leader, blocked))
    }
}

/// 从一辆车所在的边出发，沿不须重新授权的合法连接作前向搜索。
struct Search<'a> {
    read: StepReadView<'a>,
    visited: [Place; SEARCH_LIMIT],
    len: usize,
}

/// 搜索的边数上限。超出时按会过早回来处理：略过只为少等，前车让开后自然不再妨碍。
const SEARCH_LIMIT: usize = 64;

/// 搜索到达的一条边；在路口内时还带上所走的机动路径。
#[derive(Clone, Copy, Eq, PartialEq)]
struct Place {
    edge: LaneEdgeOrdinal,
    path: Option<ManeuverPathOrdinal>,
}

impl<'a> Search<'a> {
    fn new(read: StepReadView<'a>) -> Self {
        Self {
            read,
            visited: [Place {
                edge: LaneEdgeOrdinal::from_raw(0),
                path: None,
            }; SEARCH_LIMIT],
            len: 0,
        }
    }

    /// 是否会走过一条使 `blocked` 成立的连接，或超出搜索上限。
    fn reaches(
        mut self,
        body: Body<'_>,
        blocked: impl Fn(LaneEdgeOrdinal, LaneEdgeOrdinal) -> bool,
    ) -> bool {
        let traffic = self.read.binding.revision.traffic();
        let maneuvers = traffic.maneuvers();
        let internal = |edge| traffic.relations().lane_edge_junction(edge).is_some();
        let edges = &body.route.edges;
        let edge = edges[body.cursor];
        if internal(edge) {
            // 走过的边决定还可以沿哪些机动路径驶出路口。
            for candidate in maneuvers.transition_candidates(edge).unwrap_or(&[]) {
                let path = candidate.maneuver_path();
                let travelled = maneuvers.maneuver_path(path).is_some_and(|view| {
                    view.edges()[..=candidate.transition_index() as usize]
                        .iter()
                        .rev()
                        .zip(edges[..=body.cursor].iter().rev())
                        .all(|(left, right)| left == right)
                });
                if travelled
                    && !self.visit(Place {
                        edge,
                        path: Some(path),
                    })
                {
                    return true;
                }
            }
        } else {
            self.visit(Place { edge, path: None });
        }
        let mut next = 0;
        while next < self.len {
            let from = self.visited[next];
            next += 1;
            let ordinary = traffic
                .successors(from.edge)
                .filter(|_| from.path.is_none())
                .unwrap_or(&[]);
            let candidates = maneuvers.transition_candidates(from.edge).unwrap_or(&[]);
            // 没有内部边的机动也列在普通后继里；沿它行驶仍须经过它的 Gate，由下面处理。
            let direct = |edge| {
                candidates.iter().any(|candidate| {
                    candidate.transition_index() == 0 && candidate.successor() == edge
                })
            };
            for &edge in ordinary
                .iter()
                .filter(|edge| !internal(**edge) && !direct(**edge))
            {
                if blocked(from.edge, edge) || !self.visit(Place { edge, path: None }) {
                    return true;
                }
            }
            for candidate in candidates {
                let path = candidate.maneuver_path();
                let follows = match from.path {
                    Some(current) => current == path,
                    None => candidate.transition_index() == 0,
                };
                if !follows
                    || candidate
                        .maneuver_gate()
                        .is_some_and(|gate| self.needs_grant(path, gate))
                {
                    continue;
                }
                let edge = candidate.successor();
                let place = Place {
                    edge,
                    path: internal(edge).then_some(path),
                };
                if blocked(from.edge, edge) || !self.visit(place) {
                    return true;
                }
            }
        }
        false
    }

    /// 登记一处；没有空位时返回 `false`。
    fn visit(&mut self, place: Place) -> bool {
        if self.visited[..self.len].contains(&place) {
            return true;
        }
        let Some(slot) = self.visited.get_mut(self.len) else {
            return false;
        };
        *slot = place;
        self.len += 1;
        true
    }

    /// 越过这道 Gate 是否须取得冲突预约。
    fn needs_grant(&self, path: ManeuverPathOrdinal, gate: ManeuverGateOrdinal) -> bool {
        let conflict = self.read.binding.revision.conflict();
        conflict
            .maneuver_path_participant_streams(path)
            .unwrap_or(&[])
            .iter()
            .filter_map(|stream| conflict.participant_stream(*stream))
            .flat_map(|stream| stream.passages())
            .any(|passage| passage.admission_gate() == gate)
    }
}
