//! 来源让行与占用互斥的 LFRE 出具。冲突区和路径站位必须先经几何核验。

use crate::ModelFault;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use laneflow_compiler::{GateInterpretation, GateProhibition, road_editing as re};

use super::{PathKeys, junction_regeneration::SignalAdmission};
use crate::{Error, Result, convert::signals::SignalGreenAuthority, output::digest::hex_sha256};

pub(super) const YIELD_POLICY_KEY: &str = "sumo-junction-yield";
const EVIDENCE_KEY: &str = "source-response";
const SIGNAL_PHASE_EVIDENCE_KEY: &str = "source-signal-phase";
const OCCUPANCY_EVIDENCE_KEY: &str = "source-occupancy";

pub(super) struct YieldPath<'a> {
    pub(super) source_id: &'a str,
    pub(super) keys: &'a PathKeys,
    pub(super) gate_edge: &'a str,
    pub(super) transition_index: u32,
    pub(super) first_transition: u32,
    /// 受来源信号控制的入口门在各绿灯相位的通行等级。
    pub(super) signal: Option<&'a SignalAdmission>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ConflictStage<'a> {
    pub(super) path: &'a str,
    pub(super) transition: u32,
}

#[derive(Debug, PartialEq)]
pub(super) struct ConflictSide<'a> {
    pub(super) stage: ConflictStage<'a>,
    pub(super) entry: re::PathAnchorInput,
    pub(super) exit: re::PathAnchorInput,
}

#[derive(Debug, PartialEq)]
pub(super) struct ConflictPassages<'a> {
    pub(super) first: ConflictSide<'a>,
    pub(super) second: ConflictSide<'a>,
    pub(super) region: Vec<re::RoadEditingPoint2>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConflictRelation {
    Yield,
    OccupancyOnly,
}

#[derive(Debug, PartialEq)]
pub(super) struct JunctionConflict<'a> {
    pub(super) passages: ConflictPassages<'a>,
    pub(super) relation: ConflictRelation,
}

/// 一份具名的间隙接受参数。
#[derive(Clone, Copy, Debug)]
pub(crate) struct GapParameters<'a> {
    pub(crate) name: &'a str,
    pub(crate) version: &'a str,
    pub(crate) lead_ms: u64,
    pub(crate) lag_ms: u64,
    pub(crate) clearance_ms: u64,
}

/// 写入制品的路权策略内容。
#[derive(Clone, Copy)]
pub(super) struct YieldPolicy<'a> {
    pub(super) conflicts: &'a [JunctionConflict<'a>],
    pub(super) gap: Option<GapParameters<'a>>,
    /// 受来源信号控制的入口门在各相位的通行等级，以机动身份为键。
    pub(super) admissions: &'a HashMap<String, SignalAdmission>,
}

struct Stream<'a> {
    path: &'a YieldPath<'a>,
    key: String,
    targets: BTreeSet<ConflictStage<'a>>,
    passages: Vec<re::ConflictPassageInput>,
    priority: i32,
    incoming: usize,
    occupancy_only: bool,
}

impl Stream<'_> {
    fn reference(&self) -> Result<re::ParticipantStreamReference> {
        Ok(re::ParticipantStreamReference::owner_scoped(
            vec![self.path.keys.junction_key.clone()],
            &self.key,
        )?)
    }

    fn gate(&self) -> Result<re::ManeuverGateReference> {
        let keys = self.path.keys;
        Ok(re::ManeuverGateReference::owner_scoped(
            vec![
                keys.junction_key.clone(),
                keys.movement_key.clone(),
                keys.path_key.clone(),
            ],
            super::maneuver_gate_key(self.path.first_transition, self.path.transition_index)
                .as_ref(),
        )?)
    }
}

fn invalid(fault: ModelFault, reason: impl Into<String>) -> Error {
    fault.because(format!("junction yield policy: {}", reason.into()))
}

fn identity(prefix: &str, source: &str) -> String {
    let digest = hex_sha256(source.as_bytes());
    format!("{prefix}-{}", &digest[..32])
}

fn position(anchor: &re::PathAnchorInput) -> Result<(u32, f64)> {
    match anchor {
        re::PathAnchorInput::EdgeBoundary { boundary_index } => Ok((*boundary_index, 0.0)),
        re::PathAnchorInput::Interior {
            path_edge_index,
            progress_meters,
        } if progress_meters.is_finite() && *progress_meters > 0.0 => {
            Ok((*path_edge_index, *progress_meters))
        }
        _ => Err(invalid(
            ModelFault::ConflictGateInvalid,
            "expected an explicit conflict station",
        )),
    }
}

fn validate_passage(side: &ConflictSide<'_>, path: &YieldPath<'_>) -> Result<()> {
    let gate_boundary = path.transition_index.checked_add(1).ok_or_else(|| {
        invalid(
            ModelFault::ConflictGateInvalid,
            format!("gate transition overflow for {:?}", side.stage.path),
        )
    })?;
    let entry = position(&side.entry)?;
    let exit = position(&side.exit)?;
    if entry.0 < gate_boundary || entry >= exit {
        return Err(invalid(
            ModelFault::ConflictGateInvalid,
            format!(
                "invalid conflict interval on {:?} after gate at edge {:?}",
                side.stage.path, path.gate_edge
            ),
        ));
    }
    Ok(())
}

/// 为已声明的机动门追加冲突区、流和同修订路权策略。每个冲突对均使用经核验的路径区间，
/// 只有有向让行对声明来车间隙。
pub(super) fn add_junction_yield(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    frame: &str,
    paths: &[YieldPath<'_>],
    conflicts: &[JunctionConflict<'_>],
    gap: Option<GapParameters<'_>>,
) -> Result<()> {
    let mut streams = collect_streams(paths)?;
    let mut sorted: Vec<_> = conflicts.iter().collect();
    sorted.sort_unstable_by_key(|pair| (pair.passages.first.stage, pair.passages.second.stage));
    let mut zones = Vec::with_capacity(sorted.len());
    let mut seen = BTreeSet::new();
    for pair in sorted {
        let first = pair.passages.first.stage;
        let second = pair.passages.second.stage;
        if !seen.insert((first.min(second), first.max(second))) {
            return Err(invalid(
                ModelFault::YieldPolicyInconsistent,
                format!("duplicate or opposing conflict {first:?} / {second:?}"),
            ));
        }
        zones.push(bind_conflict(
            &mut streams,
            frame,
            pair,
            builder
                .vehicle_design()
                .default_vehicle
                .coverage(builder.vehicle_design().minimums, re::PassageOrigin::Tool),
        )?);
    }
    if streams.is_empty() {
        return Err(invalid(
            ModelFault::YieldPolicyInconsistent,
            "missing maneuver gates",
        ));
    }
    assign_priorities(&mut streams)?;
    let policy = build_policy(&streams, gap)?;
    for (zone, region) in zones {
        builder.add_declaration(re::RoadEditingDeclaration::ConflictZone(zone))?;
        builder.add_conflict_zone_region(region)?;
    }
    for stream in streams.into_values() {
        if !stream.passages.is_empty() {
            builder.add_declaration(re::RoadEditingDeclaration::ParticipantStream(
                re::ParticipantStreamInput::try_new(
                    stream.key,
                    re::JunctionReference::local(&stream.path.keys.junction_key)?,
                    super::path_ref(stream.path.keys)?,
                    stream.passages,
                )?,
            ))?;
        }
    }
    builder.add_declaration(re::RoadEditingDeclaration::RightOfWayPolicySet(policy))?;
    Ok(())
}

fn collect_streams<'a>(
    paths: &'a [YieldPath<'a>],
) -> Result<BTreeMap<ConflictStage<'a>, Stream<'a>>> {
    let mut streams = BTreeMap::new();
    for path in paths {
        if path.source_id.is_empty() || path.gate_edge.is_empty() {
            return Err(invalid(
                ModelFault::YieldPolicyInconsistent,
                "missing source path identity or gate edge",
            ));
        }
        let stage = ConflictStage {
            path: path.source_id,
            transition: path.transition_index,
        };
        let key = if path.transition_index == path.first_transition {
            identity("yield-stream", path.source_id)
        } else {
            identity(
                "yield-stream-stage",
                &format!("{}:{}", path.transition_index, path.source_id),
            )
        };
        let old = streams.insert(
            stage,
            Stream {
                path,
                key,
                targets: BTreeSet::new(),
                passages: Vec::new(),
                priority: 0,
                incoming: 0,
                occupancy_only: false,
            },
        );
        if old.is_some() {
            return Err(invalid(
                ModelFault::YieldPolicyInconsistent,
                format!("duplicate path stage {stage:?}"),
            ));
        }
    }
    Ok(streams)
}

fn bind_conflict<'a>(
    streams: &mut BTreeMap<ConflictStage<'a>, Stream<'a>>,
    frame: &str,
    conflict: &JunctionConflict<'a>,
    coverage: re::PassageCoverage,
) -> Result<(re::ConflictZoneInput, re::ConflictZoneRegionInput)> {
    let pair = &conflict.passages;
    let from = pair.first.stage;
    let to = pair.second.stage;
    let get = |id| {
        streams.get(&id).ok_or_else(|| {
            invalid(
                ModelFault::YieldPolicyInconsistent,
                format!("missing gated path {id:?}"),
            )
        })
    };
    let yielding = get(from)?;
    let priority = get(to)?;
    let junction = &yielding.path.keys.junction_key;
    if let [Some(a), Some(b)] = [yielding.path.signal, priority.path.signal]
        && a.both_protected(b)
    {
        return Err(ModelFault::ExclusionAtSignal.at(
            [from.path, to.path],
            format!(
                "junction yield policy: conflict {from:?} -> {to:?} may be protected on both sides at once"
            ),
        ));
    }
    if from.path == to.path || junction != &priority.path.keys.junction_key {
        return Err(invalid(
            ModelFault::YieldPolicyInconsistent,
            format!("conflict {from:?} -> {to:?} lacks a shared junction"),
        ));
    }
    validate_passage(&pair.first, yielding.path)?;
    validate_passage(&pair.second, priority.path)?;

    let with_stage = from.transition != yielding.path.first_transition
        || to.transition != priority.path.first_transition;
    let (prefix, first, second) = match conflict.relation {
        ConflictRelation::Yield => ("yield-zone", from, to),
        ConflictRelation::OccupancyOnly => ("occupancy-zone", from.min(to), from.max(to)),
    };
    let paths = format!("{}:{}{}", first.path.len(), first.path, second.path);
    let key = if with_stage {
        identity(
            prefix,
            &format!("stage:{}:{}:{paths}", first.transition, second.transition),
        )
    } else {
        identity(prefix, &paths)
    };
    let zone = re::ConflictZoneInput::try_new(&key, re::JunctionReference::local(junction)?)?;
    let reference = re::ConflictZoneReference::owner_scoped(vec![junction.clone()], &key)?;
    let region = re::ConflictZoneRegionInput::try_new(
        reference.clone(),
        re::CanonicalFrameReference::local(frame)?,
        -1.0,
        1.0,
        pair.region.clone(),
    )?;
    let passage = |side: &ConflictSide<'_>| {
        re::ConflictPassageInput::new(
            coverage,
            reference.clone(),
            side.entry.clone(),
            side.exit.clone(),
        )
    };
    let first = streams.get_mut(&from).expect("first path already bound");
    first.passages.push(passage(&pair.first));
    match conflict.relation {
        ConflictRelation::Yield => {
            first.targets.insert(to);
        }
        ConflictRelation::OccupancyOnly => first.occupancy_only = true,
    }
    let second = streams.get_mut(&to).expect("second path already bound");
    second.passages.push(passage(&pair.second));
    match conflict.relation {
        ConflictRelation::Yield => second.incoming += 1,
        ConflictRelation::OccupancyOnly => second.occupancy_only = true,
    }
    Ok((zone, region))
}

fn assign_priorities<'a>(streams: &mut BTreeMap<ConflictStage<'a>, Stream<'a>>) -> Result<()> {
    let mut ready: BTreeSet<_> = streams
        .iter()
        .filter_map(|(&path, stream)| (stream.incoming == 0).then_some(path))
        .collect();
    let mut assigned = 0;
    while let Some(path) = ready.pop_first() {
        let current = &streams[&path];
        let next_priority = current.priority.checked_add(1).ok_or_else(|| {
            invalid(
                ModelFault::YieldPolicyInconsistent,
                "priority rank overflow",
            )
        })?;
        let targets: Vec<_> = current.targets.iter().copied().collect();
        for target in targets {
            let next = streams
                .get_mut(&target)
                .expect("priority path already bound");
            next.priority = next.priority.max(next_priority);
            next.incoming -= 1;
            if next.incoming == 0 {
                ready.insert(target);
            }
        }
        assigned += 1;
    }
    if assigned == streams.len() {
        Ok(())
    } else {
        Err(invalid(
            ModelFault::YieldObligationsCyclic,
            "cyclic source yield obligations",
        ))
    }
}

/// 受来源信号控制的门按各相位的等级解释，其余的门不受控制。
fn gate_rule(stream: &Stream<'_>, evidence: &[String]) -> Result<re::PolicyGateRuleInput> {
    let gate = stream.gate()?;
    let Some(signal) = stream.path.signal else {
        return Ok(re::PolicyGateRuleInput::try_new(
            &stream.key,
            gate,
            None,
            GateInterpretation::Uncontrolled,
            GateProhibition::None,
            evidence.to_vec(),
        )?);
    };
    let mut evidence = vec![SIGNAL_PHASE_EVIDENCE_KEY.to_owned()];
    if !signal.yielding_greens.is_empty() {
        evidence.push(EVIDENCE_KEY.to_owned());
    }
    let interpretation = signal.interpretation();
    if interpretation != GateInterpretation::PhasedGroup {
        return Ok(re::PolicyGateRuleInput::try_new(
            &stream.key,
            gate,
            None,
            interpretation,
            GateProhibition::None,
            evidence,
        )?);
    }
    let phases = |level| {
        signal
            .phases_at(level)
            .into_iter()
            .map(|id| super::phase_ref(&signal.controller_id, id))
            .collect::<Result<Vec<_>>>()
    };
    Ok(re::PolicyGateRuleInput::try_new_phased(
        &stream.key,
        gate,
        None,
        GateProhibition::None,
        phases(SignalGreenAuthority::Protected)?,
        phases(SignalGreenAuthority::Permissive)?,
        evidence,
    )?)
}

fn build_policy(
    streams: &BTreeMap<ConflictStage<'_>, Stream<'_>>,
    gap: Option<GapParameters<'_>>,
) -> Result<re::RightOfWayPolicySetInput> {
    let directed = streams.values().any(|stream| !stream.targets.is_empty());
    let gap = gap.filter(|_| directed);
    if directed && gap.is_none() {
        return Err(invalid(
            ModelFault::SourceYieldUnqualified,
            "directed yield requires a gap profile",
        ));
    }
    let gap_profiles = gap
        .map(|gap| {
            re::PolicyGapProfileInput::try_new(
                gap.name,
                gap.version,
                gap.lead_ms,
                gap.lag_ms,
                gap.clearance_ms,
            )
        })
        .into_iter()
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut gate_rules = Vec::with_capacity(streams.len());
    let mut stream_rules = Vec::new();
    for stream in streams.values() {
        let mut evidence = Vec::new();
        if !stream.occupancy_only || !stream.targets.is_empty() || stream.priority > 0 {
            evidence.push(EVIDENCE_KEY.to_owned());
        }
        if stream.occupancy_only {
            evidence.push(OCCUPANCY_EVIDENCE_KEY.to_owned());
        }
        gate_rules.push(gate_rule(stream, &evidence)?);
        if !stream.passages.is_empty() {
            let targets = stream
                .targets
                .iter()
                .map(|path| streams[path].reference())
                .collect::<Result<Vec<_>>>()?;
            stream_rules.push(re::PolicyStreamRuleInput::try_new(
                &stream.key,
                stream.reference()?,
                None,
                stream.priority,
                targets,
                gap.filter(|_| !stream.targets.is_empty())
                    .map(|gap| gap.name.to_owned()),
                evidence,
            )?);
        }
    }
    let mut evidence = vec![re::PolicyEvidenceInput::try_new(
        EVIDENCE_KEY,
        "source:net.xml/junction/request/response",
        Some("连接归属与有向让行来自 SUMO 请求矩阵。".to_owned()),
    )?];
    if streams.values().any(|stream| stream.occupancy_only) {
        evidence.push(re::PolicyEvidenceInput::try_new(
            OCCUPANCY_EVIDENCE_KEY,
            "source:net.xml/junction/intLanes",
            Some("占用关系使用经过规范车身扫掠核验的共享冲突区。".to_owned()),
        )?);
    }
    if streams.values().any(|stream| stream.path.signal.is_some()) {
        evidence.push(re::PolicyEvidenceInput::try_new(
            SIGNAL_PHASE_EVIDENCE_KEY,
            "source:tll.static.xml/tlLogic/phase/state",
            Some("来源连接与相位核对后的各绿灯相位通行等级。".to_owned()),
        )?);
    }
    Ok(re::RightOfWayPolicySetInput::try_new(
        YIELD_POLICY_KEY,
        re::RegulationIdentity::try_new("sumo", "junction-request-v1")?,
        evidence,
        gap_profiles,
        stream_rules,
        gate_rules,
    )?)
}

/// 制品里来源让行策略的标识。
#[cfg(test)]
pub(crate) fn published_policy_id() -> laneflow_static_contract::RightOfWayPolicySetId {
    laneflow_static_contract::RightOfWayPolicySetId::from_untyped(
        laneflow_compiler::derive_canonical_stable_id_v1(
            laneflow_static_contract::EntityKind::RightOfWayPolicySet,
            super::LUST_NAMESPACE,
            YIELD_POLICY_KEY,
        )
        .expect("canonical SUMO right-of-way policy id"),
    )
}

#[cfg(test)]
pub(crate) fn assert_runtime_yield(
    revision: &std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
    lfps: &[u8],
    yielding_route: &[laneflow_static_contract::LaneEdgeOrdinal],
    priority_route: &[laneflow_static_contract::LaneEdgeOrdinal],
) {
    assert_runtime_yield_with_profiles(
        revision,
        lfps,
        yielding_route,
        priority_route,
        [laneflow_static_contract::VehicleProfileOrdinal::from_raw(0); 2],
    );
}

#[cfg(test)]
pub(crate) fn assert_runtime_yield_with_profiles(
    revision: &std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
    lfps: &[u8],
    yielding_route: &[laneflow_static_contract::LaneEdgeOrdinal],
    priority_route: &[laneflow_static_contract::LaneEdgeOrdinal],
    [yielding_profile, priority_profile]: [laneflow_static_contract::VehicleProfileOrdinal; 2],
) {
    use crate::audit::world::install;
    use laneflow_runtime::{
        ConflictDecisionOutcome, ConflictNoGrantReason, PolicyPin, RouteRegisterInput, TickInput,
        VehicleSpawnInput, VehicleStatus, WorldConfigInput, WorldPolicySelection,
    };
    use laneflow_static_contract::{EntityKind, ParticipantStreamOrdinal};
    use laneflow_static_network::ConflictPathAnchor;

    let traffic = revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    let boundaries = |route: &[laneflow_static_contract::LaneEdgeOrdinal]| {
        let mut stations = vec![0];
        for edge in route {
            stations.push(stations.last().unwrap() + lengths[edge.index()]);
        }
        stations
    };
    let subject_stations = boundaries(yielding_route);
    let foe_stations = boundaries(priority_route);
    let passages = |route: &[laneflow_static_contract::LaneEdgeOrdinal]| {
        let count = traffic.entity_counts().count(EntityKind::ParticipantStream);
        let mut route_streams = (0..count)
            .filter_map(|ordinal| {
                revision
                    .conflict()
                    .participant_stream(ParticipantStreamOrdinal::from_raw(ordinal))
            })
            .filter(|stream| {
                traffic
                    .maneuvers()
                    .maneuver_path(stream.maneuver_path())
                    .is_some_and(|path| route.starts_with(path.edges()))
            });
        let stream = route_streams
            .next()
            .expect("compiled conflict stream at route start");
        assert!(
            route_streams.next().is_none(),
            "ambiguous compiled conflict stream at route start"
        );
        stream.passages()
    };
    let subject_passages = passages(yielding_route);
    let foe_passages = passages(priority_route);
    let zone = subject_passages
        .iter()
        .find(|subject| {
            foe_passages
                .iter()
                .any(|foe| subject.conflict_zone() == foe.conflict_zone())
        })
        .expect("common conflict zone");
    let foe_passage = foe_passages
        .iter()
        .find(|foe| foe.conflict_zone() == zone.conflict_zone())
        .expect("foe passage for the conflict zone");
    let gate_transition = |ordinal| {
        traffic
            .relations()
            .maneuver_gate(ordinal)
            .expect("compiled passage admission gate")
            .transition_index() as usize
    };
    let anchor_at = |anchor: ConflictPathAnchor, stations: &[u32]| match anchor {
        ConflictPathAnchor::Gate(ordinal) => stations[gate_transition(ordinal) + 1],
        ConflictPathAnchor::EdgeBoundary(boundary) => stations[boundary as usize],
        ConflictPathAnchor::Interior {
            path_edge_index,
            progress_millimetres,
        } => stations[path_edge_index as usize] + progress_millimetres,
    };
    let subject_gate = subject_stations[gate_transition(zone.admission_gate()) + 1];
    let subject_entry = anchor_at(zone.entry(), &subject_stations);
    assert!(
        subject_gate < subject_entry,
        "gate lies before the conflict passage"
    );
    let foe_gate = foe_stations[gate_transition(foe_passage.admission_gate()) + 1];
    let foe_exit = anchor_at(foe_passage.exit(), &foe_stations);
    let policy = published_policy_id();
    let locate = |stations: &[u32], front: u32| {
        let index = stations.partition_point(|&boundary| boundary <= front) - 1;
        (index as u32, front - stations[index])
    };
    for with_foe in [false, true] {
        let mut world = install(
            revision,
            crate::output::emit::test_profiles(lfps),
            WorldPolicySelection::Pinned(PolicyPin { policy }),
            WorldConfigInput {
                vehicle_capacity: 4,
                route_capacity: 4,
                route_edge_occurrence_capacity: 128,
                route_conflict_occurrence_capacity: 64,
                fixed_delta_time_ms: 100,
            },
        )
        .expect("install published yield network");
        let subject_route = world
            .register_route(RouteRegisterInput::new(yielding_route.to_vec()))
            .expect("register yielding route");
        let foe = with_foe.then(|| {
            let route = world
                .register_route(RouteRegisterInput::new(priority_route.to_vec()))
                .expect("register through route");
            let (edge, progress) = locate(&foe_stations, foe_gate.saturating_sub(1_500));
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(priority_profile, route, edge, progress, 1_000)
                        .with_open_entrance(),
                )
                .expect("spawn priority vehicle")
        });
        let (edge, progress) = locate(&subject_stations, subject_gate - 200);
        let subject = world
            .spawn_vehicle(
                VehicleSpawnInput::new(yielding_profile, subject_route, edge, progress, 0)
                    .with_open_entrance(),
            )
            .expect("spawn yielding vehicle upstream of its admission gate");
        let mut stationary_denial_ticks = 0;
        let mut previous_station = subject_gate - 200;
        let mut crossed_tick = None;
        let mut last_subject_decision = None;
        let mut last_foe_decision = None;
        for tick in 1..=1_200 {
            world.step(TickInput::new(100)).expect("advance fixed tick");
            let mut yield_denied = false;
            for decision in world.latest_conflict_decisions() {
                if decision.vehicle() == subject {
                    last_subject_decision = Some((tick, decision.outcome()));
                    yield_denied |= matches!(
                        decision.outcome(),
                        ConflictDecisionOutcome::NoGrant(
                            ConflictNoGrantReason::LeadGap
                                | ConflictNoGrantReason::LagGap
                                | ConflictNoGrantReason::ConflictOccupied
                                | ConflictNoGrantReason::PlatoonTruncated
                        )
                    );
                }
                if Some(decision.vehicle()) == foe {
                    last_foe_decision = Some((tick, decision.outcome()));
                }
            }
            let view = world.vehicle(subject).expect("observe yielding vehicle");
            let subject_edge = view.route_edge_index() as usize;
            let station = subject_stations[subject_edge] + view.progress_mm();
            let foe_at_passage = foe.is_some_and(|handle| {
                let view = world.vehicle(handle).expect("observe priority vehicle");
                view.status() != VehicleStatus::Completed
                    && (foe_stations[view.route_edge_index() as usize] + view.progress_mm())
                        .saturating_sub(view.length_mm())
                        < foe_exit
            });
            if foe_at_passage {
                assert!(
                    station < subject_entry,
                    "yielding vehicle entered before the priority rear cleared"
                );
                if yield_denied
                    && view.speed_mm_s() == 0
                    && station <= subject_gate
                    && station == previous_station
                {
                    stationary_denial_ticks += 1;
                    assert!(world.conflict_reservation(subject).is_none());
                }
            }
            previous_station = station;
            if station >= subject_entry {
                crossed_tick.get_or_insert(tick);
            }
            if subject_edge + 1 == yielding_route.len() {
                assert!(
                    crossed_tick.is_some(),
                    "yielding vehicle traversed the conflict passage"
                );
                assert!(
                    !with_foe || stationary_denial_ticks >= 2,
                    "expected at least two stationary ticks denied by priority traffic; observed {stationary_denial_ticks}"
                );
                break;
            }
        }
        assert!(
            world
                .vehicle(subject)
                .expect("observe end of scenario")
                .route_edge_index() as usize
                + 1
                == yielding_route.len(),
            "yielding vehicle stalled: with foe={with_foe}, stationary denial ticks={stationary_denial_ticks}, crossing={crossed_tick:?}, subject={:?}, foe={:?}, decisions={last_subject_decision:?}/{last_foe_decision:?}, subject stations={subject_stations:?}, foe stations={foe_stations:?}, subject entry={subject_entry}, foe exit={foe_exit}",
            world.vehicle(subject),
            foe.and_then(|handle| world.vehicle(handle)),
        );
    }
}
