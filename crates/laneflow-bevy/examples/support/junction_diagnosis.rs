//! 一辆车为什么停在这里：只转述 Runtime 已提交的状态与本拍决定。
//!
//! 没有决定就说没有，不把停车说成红灯，也不把上一拍的 `Granted` 说成仍持有预约
//! （`junction-observation-and-validation.md` §3.1）。
use std::fmt::Write as _;

use laneflow_bevy::{LaneFlowJunctionObservation, LaneFlowSession};
use laneflow_runtime::{
    ConflictDecisionOutcome, ConflictNoGrantReason, VehicleHandle, VehicleState, VehicleStatus,
    WaitingDecisionOutcome, WaitingNoGrantReason, WaitingZoneOrdinal,
};
use laneflow_static_contract::{ConflictZoneOrdinal, LaneEdgeOrdinal, SignalAspect};

/// 前方这么远（毫米）以内的门和冲突区才标出来，恰好在这里的也算。
pub const AHEAD_MM: u32 = 90_000;

/// 路线上的一道机动门。同一道门在路线上出现多次时各占一条。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gate {
    pub hop: u32,
    /// 门在这条车道的末端。
    pub edge: LaneEdgeOrdinal,
    /// 这辆车本拍在这里没有得到放行。
    pub is_holding: bool,
    /// 控制这道门的信号组本拍的灯色。
    pub aspect: Option<SignalAspect>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Claim {
    /// 前方要经过，本拍没有结论。
    Ahead,
    /// 本拍申请被拒。
    Refused,
    /// 这辆车当前持有预约。
    Reserved,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnosis {
    pub vehicle: VehicleHandle,
    /// 屏幕上的一行英文；内嵌字体只有 ASCII。
    pub headline: String,
    /// 写到日志里的完整观测。
    pub detail: String,
    pub gates: Vec<Gate>,
    pub zones: Vec<(ConflictZoneOrdinal, Claim)>,
    /// 当前持有同一冲突区预约的另一辆车；只在本拍被拒时列出。
    pub holder: Option<VehicleHandle>,
    /// 前方或正在使用的待转区。
    pub waiting: Vec<WaitingZoneOrdinal>,
    /// 前保险杠到 [`AHEAD_MM`] 处依次经过的车道。
    pub path: Vec<Stretch>,
}

/// 路径在一条车道上的一段，起止是这条车道上的里程（毫米）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stretch {
    pub edge: LaneEdgeOrdinal,
    pub from_mm: u32,
    pub to_mm: u32,
    /// 走到了车道末端。机动门在末端，没走到就还不在范围内。
    pub reaches_end: bool,
}

/// 正在看哪辆车。
#[derive(Clone, Copy, Debug, Default)]
pub struct Selection {
    vehicle: Option<VehicleHandle>,
    /// 由人选定，不再自动换车。
    is_pinned: bool,
}

impl Selection {
    pub fn vehicle(self) -> Option<VehicleHandle> {
        self.vehicle
    }

    /// 没有人选定时，看没有得到放行而停下的车；它走了才换下一辆。
    pub fn follow(&mut self, session: &LaneFlowSession) {
        let is_active = |vehicle| {
            let state = session.world().vehicle(vehicle);
            state.is_some_and(|state| state.status() == VehicleStatus::Active)
        };
        let current = self.vehicle.filter(|&vehicle| is_active(vehicle));
        self.is_pinned &= current.is_some();
        if self.is_pinned || current.is_some_and(|vehicle| is_held(session, vehicle)) {
            return;
        }
        let mut live = session.world().live_vehicles().iter().copied();
        self.vehicle = live
            .clone()
            .find(|&vehicle| is_held(session, vehicle))
            .or(current)
            .or_else(|| live.find(|&vehicle| is_active(vehicle)));
    }

    /// 换看下一辆还在路上的车，并一直看着它。
    pub fn next(&mut self, session: &LaneFlowSession) {
        let states = session.junction_observation().vehicles();
        let active: Vec<_> = states
            .filter(|row| row.state().status() == VehicleStatus::Active)
            .map(|row| row.vehicle())
            .collect();
        let at = active.iter().position(|&one| Some(one) == self.vehicle);
        self.vehicle = active
            .get(at.map_or(0, |at| (at + 1) % active.len()))
            .copied();
        self.is_pinned = self.vehicle.is_some();
    }
}

/// 停在门前，而且本拍有未放行的决定。
fn is_held(session: &LaneFlowSession, vehicle: VehicleHandle) -> bool {
    let state = session.world().vehicle(vehicle);
    state.is_some_and(|state| state.speed_mm_s() == 0)
        && Decisions::of(&session.junction_observation(), vehicle)
            .held_at()
            .is_some()
}

/// 一辆车本拍的决定，附所在的路线 hop。每拍只看一辆车，直接顺序查找。
struct Decisions {
    waiting: Vec<(u32, WaitingDecisionOutcome)>,
    conflict: Vec<(u32, ConflictDecisionOutcome)>,
}

impl Decisions {
    fn of(view: &LaneFlowJunctionObservation<'_>, vehicle: VehicleHandle) -> Self {
        let waiting = view.latest_waiting_decisions().iter();
        let conflict = view.latest_conflict_decisions().iter();
        Self {
            waiting: waiting
                .filter(|one| one.vehicle() == vehicle)
                .map(|one| (one.anchor().hop(), one.outcome()))
                .collect(),
            conflict: conflict
                .filter(|one| one.vehicle() == vehicle)
                .map(|one| (one.anchor().hop(), one.outcome()))
                .collect(),
        }
    }

    /// 被拒绝的理由与所在的门。冲突决定更具体，优先采用。
    fn refusal(&self) -> Option<(u32, &'static str)> {
        let conflict = self.conflict.iter().find_map(|&(hop, outcome)| {
            let ConflictDecisionOutcome::NoGrant(reason) = outcome else {
                return None;
            };
            Some((hop, conflict_reason(reason)))
        });
        conflict.or_else(|| {
            self.waiting.iter().find_map(|&(hop, outcome)| {
                let WaitingDecisionOutcome::NoGrant(reason) = outcome else {
                    return None;
                };
                Some((hop, waiting_reason(reason)))
            })
        })
    }

    /// 门规则没有放行，因此没有进入准入求值。
    fn not_evaluated(&self) -> Option<u32> {
        let conflict = self.conflict.iter();
        conflict
            .filter(|(_, outcome)| *outcome == ConflictDecisionOutcome::NotEvaluated)
            .map(|(hop, _)| *hop)
            .next()
    }

    fn held_at(&self) -> Option<u32> {
        let refused = self.refusal().map(|(hop, _)| hop);
        refused.or_else(|| self.not_evaluated())
    }
}

fn waiting_reason(reason: WaitingNoGrantReason) -> &'static str {
    match reason {
        WaitingNoGrantReason::Capacity => "the waiting area is full",
        WaitingNoGrantReason::PhysicalStorage => "the waiting area has no room left",
        WaitingNoGrantReason::CombinedResource(reason) => conflict_reason(reason),
    }
}

fn conflict_reason(reason: ConflictNoGrantReason) -> &'static str {
    match reason {
        ConflictNoGrantReason::WaitingCapacity => "the waiting area is full",
        ConflictNoGrantReason::WaitingPhysicalStorage => "the waiting area has no room left",
        ConflictNoGrantReason::WaitingCycle => "the waiting vehicles would block each other",
        ConflictNoGrantReason::ConflictOccupied => "another vehicle has the conflict zone",
        ConflictNoGrantReason::PlatoonTruncated => "another direction goes first",
        ConflictNoGrantReason::LagGap => "too soon after the last vehicle",
        ConflictNoGrantReason::ApproachUnprovable => "an oncoming arrival time is not certain",
        ConflictNoGrantReason::LeadGap => "an oncoming vehicle is too close",
        ConflictNoGrantReason::DownstreamStorageBoundary => "no room beyond the junction",
        ConflictNoGrantReason::DownstreamClaimConflict => "the room beyond the junction is taken",
    }
}

/// 读出 `vehicle` 的观测；它不在路上时返回 `None`。
pub fn diagnose(session: &LaneFlowSession, vehicle: VehicleHandle) -> Option<Diagnosis> {
    let world = session.world();
    let state = world
        .vehicle(vehicle)
        .filter(|state| state.status() == VehicleStatus::Active)?;
    let decisions = Decisions::of(&session.junction_observation(), vehicle);
    let path = path(session, state)?;
    let gates = gates(session, state, &path, decisions.held_at());
    let zones = zones(session, state, &decisions, &gates);
    Some(Diagnosis {
        vehicle,
        headline: headline(session, state, &decisions, &gates) + &unmapped(session, &zones),
        detail: detail(session, state, &decisions, &gates),
        holder: holder(session, vehicle, &zones),
        zones,
        waiting: waiting(session, state, &gates),
        gates,
        path,
    })
}

fn path(session: &LaneFlowSession, state: VehicleState) -> Option<Vec<Stretch>> {
    let edges = session.world().route_edges(state.route())?;
    let lengths = session.world().traffic().lane_lengths_millimetres();
    let mut from_mm = state.progress_mm();
    let mut left_mm = AHEAD_MM;
    let mut path = Vec::new();
    for &edge in edges.get(state.route_edge_index() as usize..)? {
        let length_mm = *lengths.get(edge.index())?;
        let to_mm = length_mm.min(from_mm + left_mm);
        path.push(Stretch {
            edge,
            from_mm,
            to_mm,
            reaches_end: to_mm == length_mm,
        });
        left_mm -= to_mm - from_mm;
        from_mm = 0;
        if left_mm == 0 {
            break;
        }
    }
    Some(path)
}

fn gates(
    session: &LaneFlowSession,
    state: VehicleState,
    path: &[Stretch],
    held_at: Option<u32>,
) -> Vec<Gate> {
    let world = session.world();
    let relations = world.traffic().relations();
    let signals = world.committed_signal_groups();
    let hops = state.route_edge_index()..;
    hops.zip(path)
        .filter(|(_, stretch)| stretch.reaches_end)
        .filter_map(|(hop, _)| world.route_gate(state.route(), hop))
        .map(|gate| Gate {
            hop: gate.hop(),
            edge: gate.edge(),
            is_holding: held_at == Some(gate.hop()),
            aspect: relations.gate_signal_group(gate.gate()).and_then(|group| {
                let mut states = signals.as_slice().iter();
                states.find(|(one, _)| *one == group).map(|one| one.1)
            }),
        })
        .collect()
}

/// 路线在 `hop` 的门上准入的冲突区。
fn admitted_at(
    session: &LaneFlowSession,
    state: VehicleState,
    hop: u32,
) -> Vec<ConflictZoneOrdinal> {
    let world = session.world();
    let revision = world.revision();
    let conflict = revision.conflict();
    let Some(gate) = world.route_gate(state.route(), hop).map(|gate| gate.gate()) else {
        return Vec::new();
    };
    let path = world.traffic().relations().maneuver_gate(gate);
    let streams = path.and_then(|gate| conflict.maneuver_path_participant_streams(gate.path()));
    let streams = streams.unwrap_or_default().iter();
    streams
        .filter_map(|&stream| conflict.participant_stream(stream))
        .flat_map(|stream| stream.passages())
        .filter(|passage| passage.admission_gate() == gate)
        .map(|passage| passage.conflict_zone())
        .collect()
}

fn zones(
    session: &LaneFlowSession,
    state: VehicleState,
    decisions: &Decisions,
    gates: &[Gate],
) -> Vec<(ConflictZoneOrdinal, Claim)> {
    let mut zones = Vec::new();
    let mut add = |hop, claim| {
        for zone in admitted_at(session, state, hop) {
            if !zones.iter().any(|(known, _)| *known == zone) {
                zones.push((zone, claim));
            }
        }
    };
    if let Some(reservation) = session.world().conflict_reservation(state.handle()) {
        add(reservation.admission_gate_hop(), Claim::Reserved);
    }
    let refused = decisions.refusal().map(|(hop, _)| hop);
    for gate in gates {
        let claim = if refused == Some(gate.hop) {
            Claim::Refused
        } else {
            Claim::Ahead
        };
        add(gate.hop, claim);
    }
    zones
}

fn holder(
    session: &LaneFlowSession,
    vehicle: VehicleHandle,
    zones: &[(ConflictZoneOrdinal, Claim)],
) -> Option<VehicleHandle> {
    let refused = |zone: ConflictZoneOrdinal| zones.contains(&(zone, Claim::Refused));
    let world = session.world();
    let mut others = session.junction_observation().vehicles();
    others
        .find(|row| {
            let Some(range) = row.conflict_reservation().map(|one| one.passage_range()) else {
                return false;
            };
            let first = range.first_conflict_occurrence_index();
            let mut held = (first..first + range.passage_count()).filter_map(|index| {
                world.conflict_passage_occurrence_locator(range.route(), index)
            });
            row.vehicle() != vehicle && held.any(|one| refused(one.address().zone()))
        })
        .map(|row| row.vehicle())
}

fn waiting(
    session: &LaneFlowSession,
    state: VehicleState,
    gates: &[Gate],
) -> Vec<WaitingZoneOrdinal> {
    let world = session.world();
    let traffic = world.traffic();
    let ahead = gates.iter().filter_map(|gate| {
        let gate = world.route_gate(state.route(), gate.hop)?.gate();
        let path = traffic.relations().maneuver_gate(gate)?.path();
        let zones = traffic.maneuvers().maneuver_path(path)?.waiting_zones();
        zones.iter().copied().find(|&zone| {
            let zone = traffic.relations().waiting_zone(zone);
            zone.is_some_and(|zone| zone.entry_gate() == gate)
        })
    });
    let own = state.waiting_membership().map(|own| own.waiting_zone());
    let mut zones: Vec<_> = own.into_iter().chain(ahead).collect();
    zones.dedup();
    zones
}

fn headline(
    session: &LaneFlowSession,
    state: VehicleState,
    decisions: &Decisions,
    gates: &[Gate],
) -> String {
    let is_stopped = state.speed_mm_s() == 0;
    let motion = if is_stopped { "Stopped" } else { "Driving" };
    if let Some((_, reason)) = decisions.refusal() {
        return format!("{motion}, not cleared: {reason}");
    }
    if is_stopped && let Some(gate) = gates.iter().find(|gate| gate.is_holding) {
        let place = if state.waiting_membership().is_some() {
            "in the waiting area"
        } else {
            "at the stop line"
        };
        // 灯色是同一拍的另一项事实，不写成停车的原因。
        return match gate.aspect {
            Some(aspect) => format!("{motion} {place}, signal {}", name(aspect)),
            None => format!("{motion} {place}"),
        };
    }
    let reservation = session.world().conflict_reservation(state.handle());
    if reservation.is_some() {
        return format!("{motion}, holds the conflict zone");
    }
    motion.to_owned()
}

/// 路网没有给出范围的冲突区画不出来，列出编号。
fn unmapped(session: &LaneFlowSession, zones: &[(ConflictZoneOrdinal, Claim)]) -> String {
    let revision = session.world().revision();
    let has_region = |zone| {
        let spatial = revision.spatial();
        spatial.is_some_and(|spatial| spatial.conflict_zone_region(zone).is_some())
    };
    let zones = zones.iter().filter(|(zone, _)| !has_region(*zone));
    let ids: Vec<_> = zones.map(|(zone, _)| zone.raw().to_string()).collect();
    if ids.is_empty() {
        return String::new();
    }
    format!("\nno region for conflict zone {}", ids.join(", "))
}

fn name(aspect: SignalAspect) -> &'static str {
    match aspect {
        SignalAspect::Red => "red",
        SignalAspect::Yellow => "yellow",
        SignalAspect::Green => "green",
        _ => "unknown",
    }
}

fn detail(
    session: &LaneFlowSession,
    state: VehicleState,
    decisions: &Decisions,
    gates: &[Gate],
) -> String {
    let phase = state.maneuver_traversal().map(|traversal| {
        let occurrence = traversal.maneuver_occurrence_index();
        (occurrence, traversal.phase())
    });
    let mut text = format!("vehicle={:?} phase=", state.handle());
    let _ = match phase {
        Some((occurrence, phase)) => write!(text, "{phase:?}@{occurrence}"),
        None => write!(text, "none"),
    };
    if let Some(member) = state.waiting_membership() {
        let zone = member.waiting_zone().raw();
        let sequence = member.admission_sequence();
        let _ = write!(text, " member=zone{zone}#{sequence}");
    }
    for (hop, outcome) in &decisions.waiting {
        let _ = write!(text, " waiting@{hop}={outcome:?}");
    }
    for (hop, outcome) in &decisions.conflict {
        let _ = write!(text, " conflict@{hop}={outcome:?}");
    }
    if let Some(reservation) = session.world().conflict_reservation(state.handle()) {
        let _ = write!(
            text,
            " reservation=gate@{} since tick {}",
            reservation.admission_gate_hop(),
            reservation.acquired_tick()
        );
    }
    for gate in gates {
        let aspect = gate.aspect.map_or("none", name);
        let _ = write!(text, " gate@{}:{aspect}", gate.hop);
    }
    text
}
