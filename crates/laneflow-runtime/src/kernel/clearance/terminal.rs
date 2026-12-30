//! 终端道路、一次分流、一次汇入及同进出口两条机动的充分条件。推导见借道转弯 §5.3.1、限时清空 §4。
//! 全部输入来自目标修订与 LFPS，不读取当前车数、当前灯色或出口是否空闲。
use super::{ClearanceError, isolation::Facilities, progress::Corridor};
use crate::kernel::state::WorldState;
use crate::kernel::tick::{rests_behind_leader, stack_gap_of};
use crate::{VehicleHandle, VehicleStatus};
use laneflow_static_contract::{
    LaneEdgeOrdinal, ManeuverGateOrdinal as Gate, ManeuverPathOrdinal as Path,
    SignalPhaseOrdinal as Phase,
};
use laneflow_static_network::{
    CheckedVehicleProfile, ResolvedVehicleProfiles, SharedNetworkRevision,
};

const STEP_MS: u64 = 100;
const SPEED_MM_S: u32 = 5_000;
const FAR_MM: u64 = 1_000;
const FREE_MM: u64 = 2;
const NEAR_UM: u64 = 10;
/// 5 m/s 以 2 m/s² 停下所需的距离，另留 1 mm 覆盖行程余数。
const END_ROOM_MM: u64 = 6_251;

#[derive(Clone, Copy)]
pub(super) struct Fleet {
    shortest: u64,
    longest: u64,
    least_gap: u64,
    greatest_gap: u64,
}

impl Fleet {
    pub(super) fn read(profiles: &ResolvedVehicleProfiles, step: u64) -> Option<Self> {
        if step != STEP_MS {
            return None;
        }
        let mut fleet = Self {
            shortest: u64::MAX,
            longest: 0,
            least_gap: u64::MAX,
            greatest_gap: 0,
        };
        for v in profiles.vehicles() {
            let gap = v.min_gap_mm();
            let stack = stack_gap_of(v, 0.1);
            // 保留余数的停车界和起步检查必须与生成、替换所用的独立到达判定一致。
            if gap > 2_000
                || v.desired_speed_mm_s() < 150
                || !(1.0..=5.0).contains(&v.max_accel())
                || !(0.0..=3.0).contains(&v.time_headway())
                || !(2.0..=v.emergency_decel()).contains(&v.comfort_decel())
                || v.emergency_decel() > 10.0
                || !rests_behind_leader(v, SPEED_MM_S, i64::from(gap) + 2, 999, 0.1)
                || stack < gap + 2
                || stack == u32::MAX
            {
                return None;
            }
            let length = u64::from(v.length_mm());
            fleet.shortest = fleet.shortest.min(length);
            fleet.longest = fleet.longest.max(length);
            fleet.least_gap = fleet.least_gap.min(u64::from(stack));
            fleet.greatest_gap = fleet.greatest_gap.max(u64::from(stack));
        }
        (fleet.longest > 0).then_some(fleet)
    }

    /// 可以对更宽的前车长度区间证明，但不能排除任何能在下游生成的车型。
    pub(super) fn covering(self, lengths_mm: Option<[u32; 2]>) -> Option<Self> {
        let Some([lo, hi]) = lengths_mm else {
            return Some(self);
        };
        let [shortest, longest] = [lo, hi].map(u64::from);
        (shortest > 0 && shortest <= self.shortest && longest >= self.longest).then_some(Self {
            shortest,
            longest,
            ..self
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Road {
    clear: u64,
    end: u64,
}

/// 绑定时已由终点、车型集和门核对的损失拍数。只有队列推导提供按实际余程收紧的续行界。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Budget {
    Short(u64),
    Queue { steps: u64, last_room_mm: u64 },
}

impl Budget {
    pub(super) fn steps(self) -> u64 {
        match self {
            Self::Short(steps) | Self::Queue { steps, .. } => steps,
        }
    }

    /// 限时清空 §4.2。只能在恢复或切换时使用。候选世界的占用索引此时未必有效。
    /// 未兑现成员已由预约的到位间距相互保护，其他活动车辆须在每一项保护空间之外。
    pub(super) fn remaining_ms(
        self,
        world: &WorldState,
        owner: VehicleHandle,
    ) -> Result<Option<u64>, ClearanceError> {
        let invalid = ClearanceError::Deadline(owner);
        let ticks = self.check_members(world, owner).ok_or(invalid)?;
        match self {
            Self::Short(_) => Ok(None),
            Self::Queue { steps, .. } if (1..=steps).contains(&ticks) => Ok(Some(ticks * STEP_MS)),
            Self::Queue { .. } => Err(invalid),
        }
    }

    fn check_members(self, world: &WorldState, owner: VehicleHandle) -> Option<u64> {
        let read = world.read_view();
        let ledger = read.conflict_read();
        let held = ledger.reservation(owner)?;
        let duties = ledger.duties_to(owner);
        let mut total = 0_u64;
        let mut stopped = false;
        let mut members = read.clearing_members(&held).peekable();
        while let Some(member) = members.next() {
            let member = member?;
            for &h in world.live_vehicles() {
                if h == owner || duties.iter().any(|d| d.vehicle == h) {
                    continue;
                }
                let v = world.vehicle_state(h)?;
                if v.status == VehicleStatus::Active
                    && !read.passes_beyond(member, read.body_of(&v)?)?
                {
                    return None;
                }
            }
            let Self::Queue { last_room_mm, .. } = self else {
                continue;
            };
            let v = member.state;
            let body = read.body_of(&v)?;
            let p = member.required;
            let target = body
                .route
                .mileage_mm(p.route_edge_index(), p.progress_mm())?;
            let remaining = u64::try_from(target.checked_sub(body.front_mm)?).ok()?;
            let d = remaining
                .checked_mul(1_000)?
                .checked_sub(u64::from(v.carry_um()))?;
            let q =
                d.min(1_000_000).div_ceil(NEAR_UM) + d.saturating_sub(1_000_000).div_ceil(1_000);
            total = total.checked_add(q.checked_mul(2)?)?;
            // 记录按本车、从近到远的未到位成员排列。只扣最后一辆的静止拍。
            stopped = v.speed_mm_s() == 0;
            let edge = *body.route.edges.last()?;
            let length = read.binding.revision.traffic().lane_lengths_millimetres()[edge.index()];
            // §4.9。中间车可能已被移除，按实际目标检查，不能按剩余车数重排。
            let room = u64::from(length.checked_sub(p.progress_mm())?);
            if p.route_edge_index() as usize != body.route.edges.len() - 1
                || room < last_room_mm
                || (room < END_ROOM_MM && (v.handle == owner || members.peek().is_some()))
            {
                return None;
            }
        }
        total.checked_sub(u64::from(stopped))
    }
}

struct Merge {
    at: usize,
    peer: Path,
}

impl Merge {
    /// §4.7。由汇入边的另一条物理来路找对方，不能从出口的机动列表猜测汇入点。
    fn read(
        revision: &SharedNetworkRevision,
        path: Path,
        edges: &[LaneEdgeOrdinal],
        at: usize,
    ) -> Option<Self> {
        let traffic = revision.traffic();
        let edge = edges[at];
        let previous = edges[at - 1];
        let other = match *traffic.predecessors(edge)? {
            [a, b] if a == previous => b,
            [a, b] if b == previous => a,
            _ => return None,
        };
        let &[hop] = traffic.maneuvers().transition_candidates(other)? else {
            return None;
        };
        let peer = hop.maneuver_path();
        (other != previous && hop.successor() == edge && peer != path).then_some(Self { at, peer })
    }
}

/// 先逐条核对，再比对共用进口的后继或汇入后的完整边序列。
struct Branch<'a> {
    gate: Gate,
    path: Path,
    edges: &'a [LaneEdgeOrdinal],
    road: Road,
    split: Option<usize>,
    merge: Option<Merge>,
}

impl<'a> Branch<'a> {
    fn read(
        revision: &'a SharedNetworkRevision,
        gate: Gate,
        facilities: &Facilities,
        shortest_mm: u64,
    ) -> Option<Self> {
        let traffic = revision.traffic();
        let relations = traffic.relations();
        let maneuvers = traffic.maneuvers();
        let g = relations.maneuver_gate(gate)?;
        let path = maneuvers.maneuver_path(g.path())?;
        if g.transition_index() != 0
            || path.maneuver_gates() != [gate]
            || !path.waiting_zones().is_empty()
        {
            return None;
        }
        let edges = path.edges();
        let entry = *edges.first()?;
        let starts = maneuvers.transition_candidates(entry)?;
        if edges.len() < 2
            || !traffic.predecessors(entry)?.is_empty()
            || !(1..=2).contains(&starts.len())
        {
            return None;
        }
        // §4.8。两条机动可能共用物理首跳，分流点要从物理后继中找。
        let paired = starts.len() == 2;
        let mut split = None;
        let mut merge = None;
        for (i, &edge) in edges.iter().enumerate() {
            facilities.check_edge(revision, edge, i > 0 && i + 1 < edges.len())?;
            if traffic.lane_speed_limits_millimetres_per_second()[edge.index()] != SPEED_MM_S
                || traffic.lane_lengths_millimetres()[edge.index()] > 1_000_000
                || (i > 0 && relations.stop_line_for_edge(edge).is_some())
            {
                return None;
            }
            if i > 0 && traffic.predecessors(edge)? != [edges[i - 1]] {
                if merge.is_some() || (paired && split.is_none()) {
                    return None;
                }
                merge = Some(Merge::read(revision, g.path(), edges, i)?);
            }
            let moves = maneuvers.transition_candidates(edge)?;
            let successors = traffic.successors(edge)?;
            let Some(&next) = edges.get(i + 1) else {
                if !moves.is_empty() || !successors.is_empty() {
                    return None;
                }
                break;
            };
            // 共用前段和后段都从两门各查一遍，分别核对本机动在该处的出现。
            let before_split = paired && split.is_none();
            let shared = before_split || merge.is_some();
            if moves.len() != 1 + usize::from(shared)
                || !moves.iter().any(|m| {
                    m.maneuver_path() == g.path()
                        && m.successor() == next
                        && m.transition_index() as usize == i
                        && m.maneuver_gate() == (i == 0).then_some(gate)
                })
            {
                return None;
            }
            if successors != [next] {
                if !before_split || successors.len() != 2 || !successors.contains(&next) {
                    return None;
                }
                split = Some(i);
            }
        }
        // §4.5 只允许越门即分流。共用首跳还必须证明两条路线再次汇入同一出口。
        if paired && (split.is_none() || (split != Some(0) && merge.is_none())) {
            return None;
        }
        let road = Corridor::read(revision, gate).ok()?;
        // §4.6。最短车清尾时车头也须到出口，取等对应出口零点。
        // 授权、释放和分流让开仍以真实清空点为准。
        // 汇入时还要保证另一侧已经释放的车辆整车在共同出口上。
        if road.clear_mm.checked_add(shortest_mm)? < road.exit_mm
            || road.end_mm > 1_000_000
            || (merge.is_some() && road.clear_mm < road.exit_mm)
        {
            return None;
        }
        Some(Self {
            gate,
            path: g.path(),
            edges,
            split,
            merge,
            road: Road {
                clear: road.clear_mm,
                end: road.end_mm,
            },
        })
    }

    /// 限时清空 §4.5、§4.7、§4.8。两门共用冲突资源，直至本门最后一段清空才释放整份预约。
    fn check_gates(&self, revision: &SharedNetworkRevision, peer: &Self) -> Option<()> {
        let traffic = revision.traffic();
        let relations = traffic.relations();
        let gate = relations.maneuver_gate(self.gate)?;
        let other = relations.maneuver_gate(peer.gate)?;
        let junction =
            |p| relations.movement_junction(traffic.maneuvers().maneuver_path(p)?.movement());
        if (self.edges[0] == peer.edges[0]) != (gate.stop_line() == other.stop_line())
            || gate.signal_group().is_none()
            || other.signal_group().is_none()
            || junction(self.path)? != junction(peer.path)?
        {
            return None;
        }

        let conflicts = revision.conflict();
        let passages = |p| {
            let &[stream] = conflicts.maneuver_path_participant_streams(p)? else {
                return None;
            };
            Some(conflicts.participant_stream(stream)?.passages())
        };
        let ours = passages(self.path)?;
        let theirs = passages(peer.path)?;
        if !ours.iter().any(|a| {
            a.admission_gate() == self.gate
                && theirs.iter().any(|b| {
                    b.admission_gate() == peer.gate && a.conflict_zone() == b.conflict_zone()
                })
        }) {
            return None;
        }

        Some(())
    }

    fn check_merge(&self, revision: &SharedNetworkRevision, peer: &Self) -> Option<()> {
        let ours = self.merge.as_ref()?;
        let theirs = peer.merge.as_ref()?;
        if ours.peer != peer.path
            || theirs.peer != self.path
            || self.edges[ours.at..] != peer.edges[theirs.at..]
            || ![self.path, peer.path].iter().any(|path| {
                revision
                    .borrowed_turns()
                    .binary_search_by_key(path, |&(id, _)| id)
                    .is_ok()
            })
        {
            return None;
        }
        // 路线若能从内部边开始，就能绕开首跳门直接进入汇入段。
        let traffic = revision.traffic();
        let relations = traffic.relations();
        let junction = relations
            .movement_junction(traffic.maneuvers().maneuver_path(self.path)?.movement())?;
        for path in [self, peer] {
            for &edge in &path.edges[1..path.edges.len() - 1] {
                if relations.lane_edge_junction(edge) != Some(junction) {
                    return None;
                }
            }
        }
        Some(())
    }

    fn check_split(&self, revision: &SharedNetworkRevision, peer: &Self, at: usize) -> Option<()> {
        let start = at + 1;
        if self.edges[..start] != peer.edges[..start] || self.edges[start] == peer.edges[start] {
            return None;
        }
        let traffic = revision.traffic();
        // 门在进口末端。F 只累加共用内部边，D 从实际分流点沿前车分支量起。
        let lengths = traffic.lane_lengths_millimetres();
        let offset = self.edges[1..start].iter().try_fold(0u64, |mm, edge| {
            mm.checked_add(u64::from(lengths[edge.index()]))
        })?;
        let rows = traffic.diverging_branches().branches(self.edges[at]);
        if rows.len() != 2 {
            return None;
        }
        for (leader, follower) in [(self, peer), (peer, self)] {
            let row = traffic
                .diverging_branches()
                .branches(self.edges[at])
                .find(|r| {
                    !r.leader_branch().is_empty()
                        && !r.follower_branch().is_empty()
                        && leader.edges[start..].starts_with(r.leader_branch())
                        && follower.edges[start..].starts_with(r.follower_branch())
                })?;
            if offset.checked_add(u64::from(row.clearance_millimetres()))? > leader.road.clear {
                return None;
            }
        }
        Some(())
    }
}

impl Road {
    pub(super) fn read(
        revision: &SharedNetworkRevision,
        gate: Gate,
        facilities: &Facilities,
        fleet: Fleet,
    ) -> Option<Self> {
        let branch = |g| Branch::read(revision, g, facilities, fleet.shortest);
        let own = branch(gate)?;
        let maneuvers = revision.traffic().maneuvers();
        let other_gate = if own.split.is_some() {
            maneuvers
                .transition_candidates(own.edges[0])?
                .iter()
                .find(|m| m.maneuver_path() != own.path)?
                .maneuver_gate()?
        } else if let Some(merge) = &own.merge {
            let &[gate] = maneuvers.maneuver_path(merge.peer)?.maneuver_gates() else {
                return None;
            };
            gate
        } else {
            return Some(own.road);
        };
        let peer = branch(other_gate)?;
        if own.split != peer.split
            || own.merge.is_some() != peer.merge.is_some()
            || (own.edges[0] == peer.edges[0]) != own.split.is_some()
        {
            return None;
        }
        own.check_gates(revision, &peer)?;
        if let Some(at) = own.split {
            own.check_split(revision, &peer, at)?;
        }
        if own.merge.is_some() {
            own.check_merge(revision, &peer)?;
        }
        Some(own.road)
    }

    /// 限时清空 §4.1 至 §4.3。用最短组合求最多可能计入的前车数，再按最长
    /// 组合包住每个目标。宁可拒绝不确定的混合车队，也不能漏掉刚能装下的成员。
    fn queue_budget(self, fleet: Fleet, target: u64) -> Option<Budget> {
        let room = self.end.checked_sub(target)?;
        // 首项使用申请车的间距，也在同一车型集的闭区间内。
        let shortest_stride = fleet.shortest + fleet.least_gap;
        let count = room / shortest_stride;
        let stride = fleet.greatest_gap + fleet.longest;
        let last = count.checked_mul(stride)?;
        // §4.9。只放宽多前车队列的最后一项。余量小于最短组合时，终点前
        // 放不下还能影响它的车。距路终至少 1 m 时，清零余数仍能保证进度。
        let last_room_mm = if count >= 2 && shortest_stride >= END_ROOM_MM {
            FAR_MM
        } else {
            END_ROOM_MM
        };
        if room.checked_sub(last)? < last_room_mm {
            return None;
        }
        // 目标 P 以毫米计。2q(1000 P) ≤ 2(P + 99000)，P ≥ 1 m 时取等。
        // 对 T、T+stride、…、T+last 求和。所有目标与车辆数都不超过 10^6。
        // 不扣静止那一拍，所得全部计入 N，另按原声明检查行程、步长和总时长。
        let near_loss = (FAR_MM * 1_000).div_ceil(NEAR_UM) - FAR_MM;
        Some(Budget::Queue {
            steps: (count + 1) * (2 * (target + near_loss) + last),
            last_room_mm,
        })
    }

    /// 返回扣除损失后取 1 mm/拍所需的 N，非自由流旅行时间。
    pub(super) fn loss_budget(
        self,
        fleet: Fleet,
        gate: Gate,
        phase: Phase,
        car: &CheckedVehicleProfile,
    ) -> Result<Budget, ClearanceError> {
        let target = self.clear + u64::from(car.length_mm());
        let available_mm = self.end.checked_sub(target).ok_or(ClearanceError::Source)?;
        // 清尾后放不下两辆最短前车，即便它们之间间距为零。最前一辆驶至
        // 目标 + 本车间距 + 2 mm 时，前方仍有 1 m。6.25 m 覆盖本车舒适停车界。
        let minimum_mm =
            (fleet.longest + u64::from(car.min_gap_mm()) + FREE_MM + FAR_MM).max(END_ROOM_MM);
        let exclusive_mm = 2 * fleet.shortest;
        if !(minimum_mm..exclusive_mm).contains(&available_mm) {
            return self
                .queue_budget(fleet, target)
                .ok_or(ClearanceError::Downstream {
                    gate,
                    phase,
                    profile: car.id(),
                    available_mm,
                    minimum_mm,
                    exclusive_mm,
                });
        }
        // 初始前车（包括负有腾让义务者）至多 2H 拍让开。后来插入的车必须
        // 独立留足余量，不能重新开始计时。远段每两拍至少 1 mm，至多 T 个
        // 损失拍。最后 1 m 每两拍至少 10 µm，全部计损失。H、T 均不超过 1 km。
        Ok(Budget::Short(
            2 * self.end + target + 2 * (FAR_MM * 1_000).div_ceil(NEAR_UM),
        ))
    }
}
