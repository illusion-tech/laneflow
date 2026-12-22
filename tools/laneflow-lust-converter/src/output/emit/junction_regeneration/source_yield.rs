//! 整网来源让行的编制：移除已证明不接触的让行，为在路口内等候的机动选定内部机动门，并拒绝
//! 会使车辆互相等待的编制。
//!
//! 接触在尚未切开的连接上求得。选定的门切开连接以后，通行段仍从最终制品重新核验。

use std::collections::{BTreeMap, BTreeSet};

use super::{
    CONTACT_WORK, ConflictRelation, ControlPair, GapParameters, JunctionConflict, ManeuverPath,
    PublishedPath, RequestBindings, SourceContinuationEvidence, TrafficPackage,
    canonical_vehicle_bodies, read_published_paths,
};
use crate::{
    ModelFault, Result,
    output::emit::{
        LaneCuts, TopologyArtifacts,
        junction_passages::{Contact, classify_contact, contact_missing, contact_outside},
        junction_yield::ConflictSide,
    },
};

/// 切开连接后各边按整毫米重新取长度。门到最早接触的距离留出这一舍入。
const STATION_ROUNDING_MM: f64 = 2.0;

/// 已证明不接触而移除的来源让行。
#[derive(Debug)]
pub(super) struct RemovedYield {
    pub yielding: String,
    pub priority: String,
    /// 两侧各自核对的全长，从进口车道起点到出口车道末端。
    pub swept_mm: [u64; 2],
}

#[derive(Default)]
pub(super) struct SourceYieldPlan {
    /// 保留的冲突关系，两侧各自绑定到所选的门。
    pub pairs: Vec<ControlPair>,
    /// 内部机动门在连接规范点中的下标。
    pub gate_points: BTreeMap<String, usize>,
    pub removed: Vec<RemovedYield>,
}

/// 从连接尚未切开的制品求出全部冲突关系的接触，据此移除让行并选定内部机动门。
///
/// # Errors
/// 接触只出现在路口外、占用互斥的双方不接触、证明未完成，或连接内部没有可设门的位置时拒绝。
pub(super) fn plan(
    artifacts: &TopologyArtifacts,
    cuts: &LaneCuts,
    traffic: &TrafficPackage,
    pairs: Vec<ControlPair>,
    requests: &RequestBindings,
) -> Result<SourceYieldPlan> {
    use crate::convert::routes::compiled::checked_revision_with_spatial;
    use laneflow_static_network::SpatialBuildOption;

    let mut plan = SourceYieldPlan::default();
    if pairs.is_empty() {
        return Ok(plan);
    }
    let revision = checked_revision_with_spatial(
        &artifacts.network_lfca,
        SpatialBuildOption::RetainAvailable,
    )?;
    let vehicles = canonical_vehicle_bodies(traffic)?;
    let paths = read_published_paths(&revision, cuts, traffic, &pairs)?;
    // 有让行义务且来源允许驶入后续行的机动在路口内等候。来源的让行即使随后全部移除，它仍须
    // 在那里等其余冲突机动清空。
    let waiting: BTreeSet<_> = pairs
        .iter()
        .filter(|pair| pair.relation == ConflictRelation::Yield)
        .map(|pair| pair.gates[0].0.clone())
        .filter(|id| {
            requests
                .binding(id)
                .is_some_and(|row| row.cont == Some(true))
        })
        .collect();
    // 各机动最早可能接触时的车头位置，以及当时的对方。
    let mut earliest = BTreeMap::<String, (u64, String)>::new();
    for pair in pairs {
        let ids = pair.gates.each_ref().map(|(id, _)| id.as_str());
        let [left, right] = ids.map(|id| paths[id].geometry(id, &vehicles));
        match classify_contact(left, right, &mut CONTACT_WORK.clone())? {
            Contact::InsideJunction(proof) => {
                let bumpers = proof.bumper_stations_mm();
                for (side, id) in ids.into_iter().enumerate() {
                    let front_mm = bumpers[side].first_front_mm;
                    if earliest.get(id).is_none_or(|&(known, _)| front_mm < known) {
                        earliest.insert(id.to_owned(), (front_mm, ids[1 - side].to_owned()));
                    }
                }
                plan.pairs.push(pair);
            }
            Contact::OutsideOnly => return Err(contact_outside(ids)),
            Contact::Separated { swept_mm } => {
                if pair.relation != ConflictRelation::Yield {
                    return Err(contact_missing(ids));
                }
                let [(yielding, _), (priority, _)] = pair.gates;
                plan.removed.push(RemovedYield {
                    yielding,
                    priority,
                    swept_mm,
                });
            }
        }
    }

    // 在路口内等候的机动，全部冲突关系都绑定到内部机动门。没有剩余冲突关系的不设门。
    for id in waiting {
        let Some((front_mm, other)) = earliest.get(&id) else {
            continue;
        };
        let point = interior_gate(&paths[id.as_str()], *front_mm).ok_or_else(|| {
            ModelFault::InteriorGateUnavailable.at(
                [&id, other],
                format!(
                    "junction regeneration {id:?}: no connector point precedes the first possible contact with {other:?} at {front_mm} mm"
                ),
            )
        })?;
        plan.gate_points.insert(id, point);
    }
    for (id, transition) in plan.pairs.iter_mut().flat_map(|pair| &mut pair.gates) {
        if plan.gate_points.contains_key(id) {
            *transition = 1;
        }
    }
    Ok(plan)
}

/// 一条机动要让的来车，以及它停下时车头到冲突通行段的距离。
struct Foe<'a> {
    id: &'a str,
    /// 被同车道的前车挡住，至多停到入口车道末端。
    from_entry_mm: u64,
    /// 自己等候让行，停在所绑定的门前。
    from_gate_mm: u64,
}

/// 让行等候与同车道排队不成环。
///
/// 等候让行的车辆会挡住同车道的后车。首车即使完全驶入路口，跟在它后面的同向车辆排起队来，也
/// 总有一辆占着入口车道，所以不按门到入口的距离排除。运行时不因来车被前车挡住就当它不会到来。
/// 被挡住的恰好是对方要让的来车，等候又互相依赖时，双方一直不能放行。
///
/// 停下的来车离冲突通行段足够远时，按提前间隙不再要求让它，这样的依赖不计入。
///
/// # Errors
/// 成环时拒绝，并指明环上等候的机动和各自所等的来车。
pub(super) fn require_no_deadlock(
    artifacts: &TopologyArtifacts,
    cuts: &LaneCuts,
    traffic: &TrafficPackage,
    conflicts: &[JunctionConflict<'_>],
    gap: GapParameters<'_>,
) -> Result<()> {
    if conflicts
        .iter()
        .all(|conflict| conflict.relation != ConflictRelation::Yield)
    {
        return Ok(());
    }
    let revision = crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca)?;
    let paths: BTreeMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|path| (path.id.as_str(), path))
        .collect();
    let mut targets = BTreeMap::<&str, Vec<Foe<'_>>>::new();
    for conflict in conflicts
        .iter()
        .filter(|conflict| conflict.relation == ConflictRelation::Yield)
    {
        let priority = &conflict.passages.second;
        let [gate_mm, passage_mm] =
            stations_mm(&revision, cuts, paths[priority.stage.path], priority)?;
        targets
            .entry(conflict.passages.first.stage.path)
            .or_default()
            .push(Foe {
                id: priority.stage.path,
                from_entry_mm: passage_mm,
                from_gate_mm: passage_mm - gate_mm,
            });
    }
    // 报告哪一个环只取决于机动标识。
    for foes in targets.values_mut() {
        foes.sort_by_key(|foe| foe.id);
    }
    // 会等候让行的机动，按入口车道归并。
    let entry = |id: &str| paths[id].entry_edge_id.as_str();
    let mut blocking = BTreeMap::<&str, BTreeSet<&str>>::new();
    for &id in targets.keys() {
        blocking.entry(entry(id)).or_default().insert(id);
    }
    let acceleration = traffic
        .vehicle_profiles
        .iter()
        .map(|profile| profile.max_acceleration)
        .fold(0.0, f64::max);
    let lead_ms = LONGEST_STEP_MS + gap.lead_ms + gap.clearance_ms;
    // 等候的机动 -> 使它不能放行的等候的机动，以及它所等的来车。后者自己等候，或排在同车道等候
    // 的车辆后面。
    let waits = |id: &str| {
        targets[id].iter().flat_map(|foe| {
            blocking
                .get(entry(foe.id))
                .into_iter()
                .flatten()
                .copied()
                .filter(|&next| {
                    let distance_mm = if next == foe.id {
                        foe.from_gate_mm
                    } else {
                        foe.from_entry_mm
                    };
                    may_arrive_within(distance_mm, acceleration, lead_ms)
                })
                .map(|next| (foe.id, next))
        })
    };
    let Some(cycle) = find_cycle(targets.keys().copied(), waits) else {
        return Ok(());
    };
    let mut subjects = Vec::new();
    for id in cycle.iter().flat_map(|&(id, priority)| [id, priority]) {
        if !subjects.contains(&id) {
            subjects.push(id);
        }
    }
    let steps: Vec<_> = cycle
        .iter()
        .map(|(id, priority)| format!("{id:?} waits for {priority:?}"))
        .collect();
    Err(ModelFault::YieldWaitsCyclic.at(
        subjects,
        format!(
            "junction regeneration: yielding vehicles can hold up the traffic they wait for, so that none proceeds: {}",
            steps.join("; ")
        ),
    ))
}

/// 运行时允许的最长固定步长。提前间隙包含一个步长，按最长的计算，对任何步长都成立。
const LONGEST_STEP_MS: u64 = 1_000;

/// 从静止起步的车辆能否在 `within_ms` 内驶过这段距离。留出 1 ms 的舍入，不能确定时按能计。
fn may_arrive_within(distance_mm: u64, acceleration: f64, within_ms: u64) -> bool {
    let arrival_ms = 1_000.0 * libm::sqrt(2.0 * distance_mm as f64 / 1_000.0 / acceleration);
    arrival_ms <= within_ms as f64 + 1.0
}

/// 所绑定的门和冲突通行段起点到路口入口的距离。
fn stations_mm(
    revision: &laneflow_static_network::SharedNetworkRevision,
    cuts: &LaneCuts,
    path: &ManeuverPath,
    side: &ConflictSide<'_>,
) -> Result<[u64; 2]> {
    use laneflow_compiler::road_editing::PathAnchorInput;

    // 入口车道之后的各边依次对应机动边界 1、2……
    let lengths = revision.traffic().lane_lengths_millimetres();
    let mut boundaries = vec![0];
    for key in super::passage_edge_keys(cuts, path)
        .skip(1)
        .take(path.internal_edge_ids.len() + 1)
    {
        let length = lengths[super::published_edge(revision, &key)?.index()];
        boundaries.push(boundaries[boundaries.len() - 1] + u64::from(length));
    }
    let station = |boundary: u32| {
        let index = (boundary as usize).checked_sub(1)?;
        boundaries.get(index).copied()
    };
    let passage = match side.entry {
        PathAnchorInput::EdgeBoundary { boundary_index } => station(boundary_index),
        PathAnchorInput::Interior {
            path_edge_index,
            progress_meters,
        } => {
            station(path_edge_index).map(|start| start + (progress_meters * 1_000.0).round() as u64)
        }
        PathAnchorInput::Gate(_) => None,
    };
    station(side.stage.transition + 1)
        .zip(passage)
        .filter(|(gate, passage)| gate <= passage)
        .map(|(gate, passage)| [gate, passage])
        .ok_or_else(|| {
            ModelFault::ConflictGateInvalid.at(
                [&path.id],
                format!(
                    "junction regeneration {:?}: the conflict passage does not follow its gate",
                    path.id
                ),
            )
        })
}

/// 从 `starts` 依次深度优先查找，返回第一个环。每一项是环上的节点和它走向下一节点所经的边。
fn find_cycle<'a, I>(
    starts: impl Iterator<Item = &'a str>,
    next: impl Fn(&'a str) -> I,
) -> Option<Vec<(&'a str, &'a str)>>
where
    I: Iterator<Item = (&'a str, &'a str)>,
{
    let mut finished = BTreeSet::new();
    for start in starts {
        if finished.contains(start) {
            continue;
        }
        let mut trail = vec![(start, "", next(start))];
        while let Some((_, edge, rest)) = trail.last_mut() {
            let Some((via, node)) = rest.next() else {
                let (node, ..) = trail.pop().expect("nonempty trail");
                finished.insert(node);
                continue;
            };
            *edge = via;
            if let Some(at) = trail.iter().position(|&(id, ..)| id == node) {
                return Some(
                    trail[at..]
                        .iter()
                        .map(|&(id, edge, _)| (id, edge))
                        .collect(),
                );
            }
            if !finished.contains(node) {
                trail.push((node, "", next(node)));
            }
        }
    }
    None
}

/// 连接内部、早于 `front_mm` 且离它最近的规范点。连接的两端不算在内。
fn interior_gate(path: &PublishedPath<'_>, front_mm: u64) -> Option<usize> {
    let [entry, _] = path.connector();
    let start: u64 = path.edges[..entry]
        .iter()
        .map(|edge| u64::from(edge.length_mm))
        .sum();
    let connector = &path.edges[entry];
    let (last, interior) = connector.segments.split_last()?;
    let scale = f64::from(connector.length_mm) / f64::from(last.cumulative_end_meters);
    interior
        .iter()
        .rposition(|segment| {
            let station = start as f64 + f64::from(segment.cumulative_end_meters) * scale;
            station + STATION_ROUNDING_MM <= front_mm as f64
        })
        .map(|segment| segment + 1)
}

impl SourceYieldPlan {
    /// 来源内部等候点须等其清空的每条机动，都要与等候的机动有冲突区，或已证明不接触。
    ///
    /// # Errors
    /// 有机动两者都没有时拒绝。
    pub(super) fn require_occupied(
        &self,
        paths: &[ManeuverPath],
        requests: &RequestBindings,
    ) -> Result<()> {
        let covered: BTreeSet<_> = self
            .pairs
            .iter()
            .map(|pair| pair.gates.each_ref().map(|(id, _)| id.as_str()))
            .chain(
                self.removed
                    .iter()
                    .map(|row| [row.yielding.as_str(), row.priority.as_str()]),
            )
            .flat_map(|[a, b]| [[a, b], [b, a]])
            .collect();
        for path in paths {
            let SourceContinuationEvidence::Complete(stages) =
                requests.source_continuation(&path.id)
            else {
                continue;
            };
            if let Some(lane) = stages
                .iter()
                .flat_map(|stage| &stage.occupied_lanes)
                .find(|lane| !covered.contains(&[path.id.as_str(), lane.path_id.as_str()]))
            {
                return Err(ModelFault::ContinuationOccupiedUnprotected.at(
                    [&path.id, &lane.path_id],
                    format!(
                        "junction regeneration {:?}: source waits for {:?} to clear {:?}, but the two maneuvers share no conflict zone",
                        path.id, lane.path_id, lane.lane_id,
                    ),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{LONGEST_STEP_MS, find_cycle, may_arrive_within};

    #[test]
    fn the_longest_step_is_the_runtime_limit() {
        let config = |fixed_delta_time_ms| {
            laneflow_runtime::WorldConfig::try_new(laneflow_runtime::WorldConfigInput {
                vehicle_capacity: 1,
                route_capacity: 1,
                route_edge_occurrence_capacity: 1,
                route_conflict_occurrence_capacity: 1,
                fixed_delta_time_ms,
            })
        };
        assert!(config(LONGEST_STEP_MS).is_ok());
        assert!(config(LONGEST_STEP_MS + 1).is_err());
    }

    #[test]
    fn arrival_is_excluded_only_when_it_is_certainly_too_late() {
        // 以 2 m/s² 从静止起步，3 s 驶过 9 m。
        assert!(may_arrive_within(9_000, 2.0, 3_000));
        assert!(may_arrive_within(9_000, 2.0, 2_999));
        assert!(!may_arrive_within(9_000, 2.0, 2_998));
        assert!(may_arrive_within(0, 2.0, 0));
    }

    #[test]
    fn a_cycle_is_found_past_branches_that_lead_nowhere() {
        let next = |id: &str| -> Vec<(&'static str, &'static str)> {
            match id {
                "a" => vec![("p", "b"), ("q", "c")],
                "c" => vec![("r", "b"), ("s", "d")],
                "d" => vec![("t", "c")],
                _ => Vec::new(),
            }
        };
        let search =
            |starts: &[&'static str]| find_cycle(starts.iter().copied(), |id| next(id).into_iter());
        assert_eq!(search(&["a"]), Some(vec![("c", "s"), ("d", "t")]));
        assert_eq!(search(&["b"]), None);
    }
}
