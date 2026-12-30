//! 终点前只有一条无分支道路时的充分条件。推导见借道转弯 §5.3.1、限时清空 §4。
//! 全部输入来自目标修订与 LFPS，不读取当前车数、当前灯色或出口是否空闲。
use super::{ClearanceError, progress::Corridor};
use crate::kernel::state::WorldState;
use crate::kernel::tick::{rests_behind_leader, stack_gap_of};
use crate::{VehicleHandle, VehicleStatus};
use laneflow_static_contract::{
    EntityKind, ManeuverGateOrdinal as Gate, SignalPhaseOrdinal as Phase,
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
    Queue(u64),
}

impl Budget {
    pub(super) fn steps(self) -> u64 {
        match self {
            Self::Short(n) | Self::Queue(n) => n,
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
            Self::Queue(max) if (1..=max).contains(&ticks) => Ok(Some(ticks * STEP_MS)),
            Self::Queue(_) => Err(invalid),
        }
    }

    fn check_members(self, world: &WorldState, owner: VehicleHandle) -> Option<u64> {
        let read = world.read_view();
        let ledger = read.conflict_read();
        let held = ledger.reservation(owner)?;
        let duties = ledger.duties_to(owner);
        let mut total = 0_u64;
        let mut stopped = false;
        for member in read.clearing_members(&held) {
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
            if matches!(self, Self::Short(_)) {
                continue;
            }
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
            if p.route_edge_index() as usize != body.route.edges.len() - 1
                || u64::from(length.checked_sub(p.progress_mm())?) < END_ROOM_MM
            {
                return None;
            }
        }
        total.checked_sub(u64::from(stopped))
    }
}

impl Road {
    pub(super) fn read(revision: &SharedNetworkRevision, gate: Gate) -> Option<Self> {
        let traffic = revision.traffic();
        let relations = traffic.relations();
        let maneuvers = traffic.maneuvers();
        let g = relations.maneuver_gate(gate)?;
        let path = maneuvers.maneuver_path(g.path())?;
        if g.transition_index() != 0
            || path.maneuver_gates() != [gate]
            || !path.waiting_zones().is_empty()
            || traffic.entity_counts().count(EntityKind::ParkingFacility) != 0
            || revision.station_mapping().has_crossing_permits()
        {
            return None;
        }
        // 同时检查物理前后继与机动出现。共享后继、分叉、环、另一个门及出口
        // 之后的可选延续都会破坏对最前一辆车的推理。全程同速，无降限目标。
        let edges = path.edges();
        for (i, &edge) in edges.iter().enumerate() {
            if traffic.lane_speed_limits_millimetres_per_second()[edge.index()] != SPEED_MM_S
                || traffic.lane_lengths_millimetres()[edge.index()] > 1_000_000
                || traffic.predecessors(edge)? != &edges[i.saturating_sub(1)..i]
                || traffic.successors(edge)? != &edges[i + 1..(i + 2).min(edges.len())]
                || (i > 0 && relations.stop_line_for_edge(edge).is_some())
            {
                return None;
            }
            let moves = maneuvers.transition_candidates(edge)?;
            match (moves, edges.get(i + 1)) {
                ([], None) => {}
                ([m], Some(&next))
                    if m.maneuver_path() == g.path()
                        && m.successor() == next
                        && m.transition_index() as usize == i
                        && m.maneuver_gate() == (i == 0).then_some(gate) => {}
                _ => return None,
            }
        }
        let road = Corridor::read(revision, gate).ok()?;
        // 清空点和终点在同一条出口边，中途没有可截断路线的另一条边。
        let (remaining, _) = road.exit?;
        let end = road.length_mm.checked_add(u64::from(remaining))?;
        (end <= 1_000_000).then_some(Self {
            clear: road.length_mm,
            end,
        })
    }

    /// 限时清空 §4.1 至 §4.3。用最短组合求最多可能计入的前车数，再按最长
    /// 组合包住每个目标。宁可拒绝不确定的混合车队，也不能漏掉刚能装下的成员。
    fn queue_losses(self, fleet: Fleet, target: u64) -> Option<u64> {
        let room = self.end.checked_sub(target)?;
        // 首项使用申请车的间距，也在同一车型集的闭区间内。
        let count = room / (fleet.shortest + fleet.least_gap);
        let stride = fleet.greatest_gap + fleet.longest;
        let last = count.checked_mul(stride)?;
        if room.checked_sub(last)? < END_ROOM_MM {
            return None;
        }
        // 目标 P 以毫米计。2q(1000 P) ≤ 2(P + 99000)，P ≥ 1 m 时取等。
        // 对 T、T+stride、…、T+last 求和。所有目标与车辆数都不超过 10^6。
        // 不扣静止那一拍，所得全部计入 N，另按原声明检查行程、步长和总时长。
        let near_loss = (FAR_MM * 1_000).div_ceil(NEAR_UM) - FAR_MM;
        Some((count + 1) * (2 * (target + near_loss) + last))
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
            return self.queue_losses(fleet, target).map(Budget::Queue).ok_or(
                ClearanceError::Downstream {
                    gate,
                    phase,
                    profile: car.id(),
                    available_mm,
                    minimum_mm,
                    exclusive_mm,
                },
            );
        }
        // 初始前车（包括负有腾让义务者）至多 2H 拍让开。后来插入的车必须
        // 独立留足余量，不能重新开始计时。远段每两拍至少 1 mm，至多 T 个
        // 损失拍。最后 1 m 每两拍至少 10 µm，全部计损失。H、T 均不超过 1 km。
        Ok(Budget::Short(
            2 * self.end + target + 2 * (FAR_MM * 1_000).div_ceil(NEAR_UM),
        ))
    }
}
