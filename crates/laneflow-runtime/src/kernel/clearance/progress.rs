//! 配时的必要条件。先从最终路网还原清空行程，再用实际车型否决过于乐观的声明。
//! 两种起步对照不能穷尽下游占用、腾让或合法后续命令，不能据此签发依据。
use super::ClearanceError::{self, Source};
use crate::kernel::tables::{ManeuverOccurrence, map_conflict_anchor};
use crate::kernel::units::{round_mm, round_um};
use laneflow_motion_kernel::{ProposalInput, raw_proposal};
use laneflow_static_contract::{ManeuverGateOrdinal as Gate, SignalPhaseOrdinal as Phase};
use laneflow_static_network::{CheckedVehicleProfile, SharedNetworkRevision};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Progress {
    pub(crate) distance_mm: u32,
    pub(crate) lost_steps: u32,
    pub(crate) progress_mm: u32,
}

pub(super) struct Corridor {
    // 均从实际门量起。车尾的清空点可以早于车头所需到达的出口边。
    pub(super) clear_mm: u64,
    pub(super) exit_mm: u64,
    pub(super) end_mm: u64,
    limit_to_clear: u32,
    limit_to_exit: u32,
    exit_speed: u32,
}

impl Corridor {
    pub(super) fn read(
        revision: &SharedNetworkRevision,
        gate: Gate,
    ) -> Result<Self, ClearanceError> {
        let traffic = revision.traffic();
        let view = traffic.relations().maneuver_gate(gate).ok_or(Source)?;
        let path = view.path();
        let edges = traffic
            .maneuvers()
            .maneuver_path(path)
            .ok_or(Source)?
            .edges();
        let occurrence = ManeuverOccurrence {
            path,
            entry_route_edge_index: 0,
            exit_route_edge_index: u32::try_from(edges.len().checked_sub(1).ok_or(Source)?)
                .map_err(|_| Source)?,
        };
        let network = revision.conflict();
        let mut last = None;
        for &stream in network
            .maneuver_path_participant_streams(path)
            .ok_or(Source)?
        {
            for p in network.participant_stream(stream).ok_or(Source)?.passages() {
                if p.admission_gate() == gate {
                    let end = map_conflict_anchor(revision, edges.len(), occurrence, p.exit())
                        .map_err(|_| Source)?;
                    last = last.max(Some(end));
                }
            }
        }
        let last = last.ok_or(Source)?;
        let first = view.transition_index().checked_add(1).ok_or(Source)? as usize;
        let lengths = traffic.lane_lengths_millimetres();
        let limits = traffic.lane_speed_limits_millimetres_per_second();
        let mut end_mm = 0_u64;
        let mut limit_to_exit = u32::MAX;
        let mut clearance = None;
        for (i, edge) in edges.iter().enumerate().skip(first) {
            let length = lengths[edge.index()];
            limit_to_exit = limit_to_exit.min(limits[edge.index()]);
            if i == last.route_edge_index as usize {
                if last.progress_mm > length {
                    return Err(Source);
                }
                let clear = end_mm
                    .checked_add(u64::from(last.progress_mm))
                    .ok_or(Source)?;
                clearance = Some((clear, limit_to_exit));
            }
            end_mm = end_mm.checked_add(u64::from(length)).ok_or(Source)?;
        }
        let (clear_mm, limit_to_clear) = clearance.ok_or(Source)?;
        let exit = edges.last().ok_or(Source)?.index();
        Ok(Self {
            clear_mm,
            exit_mm: end_mm.checked_sub(u64::from(lengths[exit])).ok_or(Source)?,
            end_mm,
            limit_to_clear,
            limit_to_exit,
            exit_speed: limits[exit],
        })
    }
}

impl Progress {
    pub(super) fn check(
        self,
        revision: &SharedNetworkRevision,
        gate: Gate,
        phase: Phase,
        vehicle: &CheckedVehicleProfile,
        step: u64,
        clear_ms: u64,
    ) -> Result<(), ClearanceError> {
        let profile = vehicle.id();
        let missing = ClearanceError::Missing {
            gate,
            phase,
            profile,
        };
        let road = Corridor::read(revision, gate)?;
        let distance = road
            .clear_mm
            .checked_add(u64::from(vehicle.length_mm()))
            .ok_or(Source)?;
        if self.progress_mm == 0 || u64::from(self.distance_mm) < distance {
            return Err(missing);
        }
        let steps =
            u64::from(self.lost_steps) + u64::from(self.distance_mm.div_ceil(self.progress_mm));
        let required = steps.checked_mul(step).ok_or(Source)?;
        if required > clear_ms {
            return Err(ClearanceError::Budget {
                gate,
                phase,
                profile,
                shortfall_ms: required - clear_ms,
            });
        }
        // 目标恰在出口起点时，最后一毫米的限速和跨入出口后的限速都要覆盖。
        let on_exit = distance >= road.exit_mm;
        let limit = if on_exit {
            road.limit_to_exit
        } else {
            road.limit_to_clear
        };
        let desired = limit.min(vehicle.desired_speed_mm_s());
        let cap = u64::from(desired).checked_mul(step).ok_or(Source)? / 1_000;
        let required_mm = self.progress_mm;
        let insufficient = |available_mm, occupied_exit| ClearanceError::Progress {
            gate,
            phase,
            profile,
            required_mm,
            available_mm,
            occupied_exit,
        };
        if cap < u64::from(required_mm) {
            return Err(insufficient(cap, false));
        }
        let proposal = |speed: u32, limit: u32, leader: Option<(u64, u32)>| {
            let (travel, next) = raw_proposal(&ProposalInput {
                speed_m_s: speed as f32 / 1_000.,
                desired_m_s: limit as f32 / 1_000.,
                leader_m: leader.map(|(gap, _)| gap as f32 / 1_000_000.),
                leader_speed_m_s: leader.map_or(0., |(_, v)| v as f32 / 1_000.),
                min_gap_m: vehicle.min_gap_mm() as f32 / 1_000.,
                time_headway: vehicle.time_headway(),
                max_accel: vehicle.max_accel(),
                comfort_decel: vehicle.comfort_decel(),
                emergency_decel: vehicle.emergency_decel(),
                delta_s: step as f32 / 1_000.,
            })
            .ok_or(Source)?;
            Ok::<_, ClearanceError>((
                round_um(f64::from(travel)).ok_or(Source)?,
                round_mm(f64::from(next)).ok_or(Source)?,
            ))
        };
        // 静止、无前车、没有额外停车点。速度量化后不再上升时无需按作者给的 N 空转。
        let mut speed = 0;
        for lost in 0..=self.lost_steps {
            let (travel, next) = proposal(speed, desired, None)?;
            let available = travel / 1_000;
            if available >= u64::from(required_mm) {
                break;
            }
            if next <= speed || lost == self.lost_steps {
                return Err(insufficient(available, false));
            }
            speed = next;
        }
        // 出口已有同型前车，车尾恰好留足整车和最小车距。两车从静止起步，
        // 前车自由行驶，后车每拍只读拍初位置。首拍留给越门，此后才计损失。
        if !on_exit {
            return Ok(());
        }
        let vehicle_mm = u64::from(vehicle.length_mm());
        let min_gap = u64::from(vehicle.min_gap_mm());
        let lead_front = distance.checked_add(min_gap + vehicle_mm).ok_or(Source)?;
        let Some(room) = road.end_mm.checked_sub(lead_front) else {
            return Ok(());
        };
        let lead_limit = road.exit_speed.min(vehicle.desired_speed_mm_s());
        let mut gap = (distance + min_gap).checked_mul(1_000).ok_or(Source)?;
        let (mut advanced, mut lead_speed, mut speed) = (0_u64, 0, 0);
        let mut best = 0;
        for tick in 0..=u64::from(self.lost_steps) + 1 {
            if advanced >= room * 1_000 {
                return Ok(());
            }
            let (travel, next) = proposal(speed, desired, Some((gap, lead_speed)))?;
            if tick > 0 {
                best = best.max(travel / 1_000);
                if best >= u64::from(required_mm) {
                    return Ok(());
                }
            }
            let (forward, lead_next) = proposal(lead_speed, lead_limit, None)?;
            advanced = advanced.checked_add(forward).ok_or(Source)?;
            gap = gap
                .checked_add(forward)
                .and_then(|v| v.checked_sub(travel))
                .ok_or(Source)?;
            lead_speed = lead_next;
            speed = next;
        }
        Err(insufficient(best, true))
    }
}
