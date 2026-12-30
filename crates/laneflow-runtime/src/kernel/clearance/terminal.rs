//! 终点前只有一条无分支道路时的充分条件。推导见借道转弯 §5.3.1。
//! 全部输入来自目标修订与 LFPS，不读取当前车数、当前灯色或出口是否空闲。
use super::{ClearanceError, progress::Corridor};
use crate::kernel::tick::{rests_behind_leader, stack_gap_of};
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

#[derive(Clone, Copy)]
pub(super) struct Fleet {
    shortest: u64,
    longest: u64,
}

impl Fleet {
    pub(super) fn read(profiles: &ResolvedVehicleProfiles, step: u64) -> Option<Self> {
        if step != STEP_MS {
            return None;
        }
        let mut fleet = Self {
            shortest: u64::MAX,
            longest: 0,
        };
        for v in profiles.vehicles() {
            let gap = v.min_gap_mm();
            // 保留余数的停车界和起步检查必须与生成、替换所用的独立到达判定一致。
            if gap > 2_000
                || v.desired_speed_mm_s() < 150
                || !(1.0..=5.0).contains(&v.max_accel())
                || !(0.0..=3.0).contains(&v.time_headway())
                || !(2.0..=v.emergency_decel()).contains(&v.comfort_decel())
                || v.emergency_decel() > 10.0
                || !rests_behind_leader(v, SPEED_MM_S, i64::from(gap) + 2, 999, 0.1)
                || stack_gap_of(v, 0.1) < gap + 2
            {
                return None;
            }
            let length = u64::from(v.length_mm());
            fleet.shortest = fleet.shortest.min(length);
            fleet.longest = fleet.longest.max(length);
        }
        (fleet.longest > 0).then_some(fleet)
    }

    /// 可以对更宽的前车长度区间证明，但不能排除任何能在下游生成的车型。
    pub(super) fn covering(self, lengths_mm: Option<[u32; 2]>) -> Option<Self> {
        let Some([lo, hi]) = lengths_mm else {
            return Some(self);
        };
        let [shortest, longest] = [lo, hi].map(u64::from);
        (shortest > 0 && shortest <= self.shortest && longest >= self.longest)
            .then_some(Self { shortest, longest })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Road {
    clear: u64,
    end: u64,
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

    /// 返回扣除损失后取 1 mm/拍所需的 N，非自由流旅行时间。
    pub(super) fn loss_budget(
        self,
        fleet: Fleet,
        gate: Gate,
        phase: Phase,
        car: &CheckedVehicleProfile,
    ) -> Result<u64, ClearanceError> {
        let target = self.clear + u64::from(car.length_mm());
        let available_mm = self.end.checked_sub(target).ok_or(ClearanceError::Source)?;
        // 清尾后放不下两辆最短前车，即便它们之间间距为零。最前一辆驶至
        // 目标 + 本车间距 + 2 mm 时，前方仍有 1 m。6.25 m 覆盖本车舒适停车界。
        let minimum_mm =
            (fleet.longest + u64::from(car.min_gap_mm()) + FREE_MM + FAR_MM).max(6_251);
        let exclusive_mm = 2 * fleet.shortest;
        if !(minimum_mm..exclusive_mm).contains(&available_mm) {
            return Err(ClearanceError::Downstream {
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
        Ok(2 * self.end + target + 2 * (FAR_MM * 1_000).div_ceil(NEAR_UM))
    }
}
