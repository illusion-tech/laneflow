//! 整网来源让行的编制：移除已证明不接触的让行，把始终由红灯隔开的让行改编为占用互斥，为在
//! 路口内等候的机动选定内部机动门。没有信号控制的路口里取不到内部机动门的，改在停止线等候。
//!
//! 接触在尚未切开的连接上求得。选定的门切开连接以后，通行段和移除的让行都从最终制品重新核验。

use std::collections::{BTreeMap, BTreeSet};

use laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS;
use laneflow_static_network::SharedNetworkRevision;

use super::{
    CONTACT_WORK, ConflictRelation, ControlPair, ManeuverPath, PublishedPath, RequestBindings,
    SourceContinuationEvidence, TrafficPackage, published_vehicle_bodies, read_published_paths,
};
use crate::{
    ModelFault, Result,
    output::emit::{
        LaneCuts, TopologyArtifacts,
        junction_exclusions::SignalOrder,
        junction_passages::{
            Contact, classify_contact, contact_missing, contact_outside, removed_yield_contact,
        },
    },
};

/// 切开连接后各边按整毫米重新取长度。门到最早接触的距离留出这一舍入。
const STATION_ROUNDING_MM: f64 = 2.0;

/// 在弦内插入的门到最早接触的距离。插入的点按发布坐标舍入，两侧的弦向随之略变，比规范点多留一些。
const INSERTED_GATE_MARGIN_MM: f64 = 5.0;

/// 切开直弦后，两侧的弦至少留下的长度。比规范弦长下限多出的 2 mm 留给发布坐标的舍入。
const MIN_CHORD_MM: f64 = 102.0;
const _: () = assert!(MIN_CHORD_MM > SPATIAL_MIN_SEGMENT_LENGTH_METERS as f64 * 1_000.0);

/// 内部机动门在连接上的位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GatePosition {
    /// 已有的规范点，给出下标。
    Point(usize),
    /// 首弦内须插入的点，给出它到连接起点的距离占首弦的比例，严格在 0 和 1 之间。
    FirstChord(f64),
}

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
    /// 各内部机动门在连接上的位置。
    pub gates: BTreeMap<String, GatePosition>,
    /// 来源让它在路口内等候、因取不到内部机动门而改在停止线等候的机动。
    pub stop_line_waits: BTreeSet<String>,
    pub removed: Vec<RemovedYield>,
    /// 先后由信号给出而改编为占用互斥的来源让行：让行的机动和它让的机动。
    pub signal_ordered: Vec<(String, String)>,
}

/// 从连接尚未切开的制品求出全部冲突关系的接触，据此移除或改编让行，并选定内部机动门。
///
/// # Errors
/// 接触只出现在路口外、占用互斥的双方不接触、证明未完成，或受信号控制的路口里连接内部没有可设门的
/// 位置时拒绝。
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
    let vehicles = published_vehicle_bodies(&artifacts.profiles_lfps, &revision, traffic)?;
    let paths = read_published_paths(&revision, cuts, traffic, &pairs)?;
    // 有让行义务且来源允许驶入后续行的机动在路口内等候。来源的让行即使随后全部移除或改编为占用
    // 互斥，它仍须在那里等其余冲突机动清空，也仍可能在入口转红后停在路口内。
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
    let order = SignalOrder::new(&traffic.signals);
    for mut pair in pairs {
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
                let [yielding, priority] = ids;
                // 对方在路口内等候时，入口转红后车辆仍可能停在内部机动门前，还没有取得预约。
                // 占用互斥不保证它先走，保留来源的让行。
                if pair.relation == ConflictRelation::Yield
                    && order.separates(yielding, priority)
                    && !waiting.contains(priority)
                    && !approaches(requests, yielding, priority)
                {
                    plan.signal_ordered
                        .push((yielding.to_owned(), priority.to_owned()));
                    pair.relation = ConflictRelation::OccupancyOnly;
                    pair.gates.sort_unstable();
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

    let junction = |id: &str| requests.binding(id).map(|row| row.junction_id.as_str());
    let signalled: BTreeSet<_> = (traffic.signals.maneuver_gates.iter())
        .filter(|gate| gate.signal_control.group_id().is_some())
        .filter_map(|gate| junction(&gate.maneuver_path_id))
        .collect();
    // 在路口内等候的机动，全部冲突关系都绑定到内部机动门。没有剩余冲突关系的不设门。取不到内部
    // 机动门时，没有信号控制的路口里改在停止线等候，冲突关系仍绑定到入口门。
    for id in waiting {
        let Some((front_mm, other)) = earliest.get(&id) else {
            continue;
        };
        if let Some(gate) = interior_gate(&paths[id.as_str()], *front_mm) {
            plan.gates.insert(id, gate);
        } else if junction(&id).is_some_and(|junction| !signalled.contains(junction)) {
            plan.stop_line_waits.insert(id);
        } else {
            return Err(ModelFault::InteriorGateUnavailable.at(
                [&id, other],
                format!(
                    "junction regeneration {id:?}: no gate position inside the connector precedes the first possible contact with {other:?} at {front_mm} mm"
                ),
            ));
        }
    }
    for (id, transition) in plan.pairs.iter_mut().flat_map(|pair| &mut pair.gates) {
        if plan.gates.contains_key(id) {
            *transition = 1;
        }
    }
    Ok(plan)
}

/// 来源在 `path` 的内部等候点把 `target` 列为来车。
fn approaches(requests: &RequestBindings, path: &str, target: &str) -> bool {
    matches!(
        requests.source_continuation(path),
        SourceContinuationEvidence::Complete(stages)
            if stages
                .iter()
                .any(|stage| stage.approach_path_ids.iter().any(|id| id == target))
    )
}

/// 连接内部、早于 `front_mm` 且离它最近的规范点；没有时取首弦内的一点。连接的两端不算在内。
fn interior_gate(path: &PublishedPath<'_>, front_mm: u64) -> Option<GatePosition> {
    let [entry, _] = path.connector();
    let start: u64 = path.edges[..entry]
        .iter()
        .map(|edge| u64::from(edge.length_mm))
        .sum();
    let connector = &path.edges[entry];
    let arc = connector.segments.last()?.cumulative_end_meters;
    let scale = f64::from(connector.length_mm) / f64::from(arc);
    let ends: Vec<_> = connector
        .segments
        .iter()
        .map(|segment| f64::from(segment.cumulative_end_meters) * scale)
        .collect();
    gate_before(&ends, front_mm as f64 - start as f64)
}

/// 连接内部早于 `contact` 的门位置。`ends` 是各弦末端到连接起点的距离，最后一个是连接的终点。
///
/// 弦是直线，在首弦内插一点不改变连接的形状，但切出的两段都须不短于 [`MIN_CHORD_MM`]。
fn gate_before(ends: &[f64], contact: f64) -> Option<GatePosition> {
    let (_, interior) = ends.split_last()?;
    if let Some(index) = interior
        .iter()
        .rposition(|end| end + STATION_ROUNDING_MM <= contact)
    {
        return Some(GatePosition::Point(index + 1));
    }
    let chord = ends[0];
    let station = (contact - INSERTED_GATE_MARGIN_MM).min(chord - MIN_CHORD_MM);
    (station >= MIN_CHORD_MM).then(|| GatePosition::FirstChord(station / chord))
}

/// 在最终制品上重新证明移除的让行，更新核对的全长。只核对一侧或两侧的连接在 `split` 中的：切开连接
/// 时插入的点按发布坐标舍入，弦向随之略变，两段的长度也各按整毫米取，切开前的证明不能沿用。
///
/// # Errors
/// 双方不再能证明全程不接触时拒绝。
pub(super) fn reprove_removed(
    removed: &mut [RemovedYield],
    split: &BTreeSet<String>,
    revision: &SharedNetworkRevision,
    lfps: &[u8],
    cuts: &LaneCuts,
    traffic: &TrafficPackage,
) -> Result<()> {
    let affected: Vec<_> = removed
        .iter_mut()
        .filter(|row| split.contains(&row.yielding) || split.contains(&row.priority))
        .collect();
    if affected.is_empty() {
        return Ok(());
    }
    let pairs: Vec<_> = affected
        .iter()
        .map(|row| ControlPair {
            gates: [&row.yielding, &row.priority].map(|id| (id.clone(), 0)),
            relation: ConflictRelation::Yield,
        })
        .collect();
    let vehicles = published_vehicle_bodies(lfps, revision, traffic)?;
    let paths = read_published_paths(revision, cuts, traffic, &pairs)?;
    for row in affected {
        let ids = [row.yielding.as_str(), row.priority.as_str()];
        let [left, right] = ids.map(|id| paths[id].geometry(id, &vehicles));
        match classify_contact(left, right, &mut CONTACT_WORK.clone())? {
            Contact::Separated { swept_mm } => row.swept_mm = swept_mm,
            Contact::InsideJunction(_) | Contact::OutsideOnly => {
                return Err(removed_yield_contact(ids));
            }
        }
    }
    Ok(())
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
    use super::*;

    #[test]
    fn a_gate_is_inserted_only_when_no_connector_point_precedes_the_contact() {
        use GatePosition::{FirstChord, Point};

        // 3 m 的直弦后接一串 150 mm 的短弦，末尾又是直弦。
        let ends = [3_000.0, 3_150.0, 3_300.0, 6_000.0];
        for (contact, expected) in [
            // 有合用的规范点时取最近的一个，不在它后面的弦内插点。
            (9_000.0, Some(Point(3))),
            (3_302.0, Some(Point(3))),
            (3_301.0, Some(Point(2))),
            (3_002.0, Some(Point(1))),
            // 首弦的末端晚于接触，或离接触太近：在首弦内插点，后段留出最短弦。
            (
                3_001.0,
                Some(FirstChord((3_000.0 - MIN_CHORD_MM) / 3_000.0)),
            ),
            (1_505.0, Some(FirstChord(0.5))),
            // 前段也不能短于最短弦，恰好等于时可以。
            (107.0, Some(FirstChord(MIN_CHORD_MM / 3_000.0))),
            (106.0, None),
            (-1.0, None),
        ] {
            assert_eq!(gate_before(&ends, contact), expected, "{contact}");
        }
        // 首弦切不开。
        assert_eq!(gate_before(&[150.0, 300.0], 149.0), None);
        // 连接只有一条弦时，它的终点不能设门。弦长恰好够切成两条最短弦时，从中点切开。
        assert_eq!(gate_before(&[203.0], 9_000.0), None);
        assert_eq!(gate_before(&[204.0], 9_000.0), Some(FirstChord(0.5)));
        assert_eq!(gate_before(&[10_000.0], 2_505.0), Some(FirstChord(0.25)));
    }
}
