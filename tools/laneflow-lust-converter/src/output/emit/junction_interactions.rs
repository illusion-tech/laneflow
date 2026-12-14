//! 按来源机动与车道核对最终制品的空间关系。

mod fixed_external;
mod merge;
mod pair;

pub(crate) use fixed_external::FixedExternalContact;

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    CheckFault, Result,
    output::proximity::{Lane, MeetingKind},
};
pub(super) use pair::PairRejection;
use pair::{PairTopology, compare_pair};

pub(super) use trace::SourceTraceSet;
mod trace;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum LaneEnd {
    Head,
    Tail,
}

type Attachment<'a> = (&'a str, LaneEnd);

struct TraceGeometry {
    points: Vec<Point>,
    width: f64,
    uniform_width: bool,
}

impl TraceGeometry {
    fn new(id: &str, edges: &[trace::TraceEdge]) -> Result<Self> {
        let mut points = Vec::new();
        let mut width = 0.0_f64;
        let mut uniform_width = true;
        for edge in edges {
            if edge.points.len() < 2 || !edge.width_m.is_finite() || edge.width_m <= 0.0 {
                return Err(invalid(
                    CheckFault::ReadbackIncomplete,
                    id,
                    &format!(
                        "invalid geometry or {} width on {:?}",
                        if edge.width_read_from_lfca {
                            "LFCA"
                        } else {
                            "authored"
                        },
                        edge.edge_id,
                    ),
                ));
            }
            if points
                .last()
                .is_some_and(|last| edge.points.first() != Some(last))
            {
                return Err(invalid(
                    CheckFault::ReadbackChainDiscontinuous,
                    id,
                    &format!("discontinuous comparison chain at {:?}", edge.edge_id),
                ));
            }
            if width != 0.0 && width != edge.width_m {
                uniform_width = false;
            }
            width = width.max(edge.width_m);
            for &point in &edge.points {
                if points.last() != Some(&point) {
                    points.push(point);
                }
            }
        }
        Ok(Self {
            points,
            width,
            uniform_width,
        })
    }
}

struct InteractionTrace<'a> {
    id: &'a str,
    maneuver: bool,
    start: Attachment<'a>,
    end: Attachment<'a>,
    source: TraceGeometry,
    welded_source: Option<TraceGeometry>,
    published: TraceGeometry,
}

impl<'a> InteractionTrace<'a> {
    fn from_maneuver(id: &'a str, maneuver: &'a trace::ManeuverTrace) -> Result<Self> {
        if maneuver.source.is_empty() || maneuver.published.is_empty() {
            return Err(invalid(
                CheckFault::ReadbackIncomplete,
                id,
                "missing complete maneuver identity chain",
            ));
        }
        let published = &maneuver.published_connector;
        let generated = match published.first() {
            Some(edge)
                if edge.ordinal.is_some()
                    && matches!(&edge.origin,
                trace::EdgeOrigin::Source { lane_id, .. } if lane_id == &maneuver.entry_lane_id) =>
            {
                &published[1..]
            }
            _ => published.as_slice(),
        };
        if generated.is_empty()
            || generated.iter().enumerate().any(|(index, edge)| {
                edge.ordinal.is_none()
                    || !matches!(&edge.origin, trace::EdgeOrigin::Regenerated { path_id, piece }
                    if path_id == id && *piece == index)
            })
        {
            return Err(invalid(
                CheckFault::ReadbackIncomplete,
                id,
                "published connector identity is incomplete",
            ));
        }
        let source = TraceGeometry::new(id, &maneuver.source_connector)?;
        if source.points.len() < 2 {
            return Err(invalid(
                CheckFault::ReadbackIncomplete,
                id,
                &format!(
                    "no source connector interval for interaction comparison in {:?}",
                    maneuver.owner_id,
                ),
            ));
        }
        Ok(Self {
            id,
            maneuver: true,
            start: (&maneuver.entry_lane_id, LaneEnd::Tail),
            end: (&maneuver.exit_lane_id, LaneEnd::Head),
            welded_source: maneuver
                .welded_source_connector
                .as_ref()
                .map(|edges| TraceGeometry::new(id, edges))
                .transpose()?,
            source,
            published: TraceGeometry::new(id, &maneuver.published_connector)?,
        })
    }

    fn from_external(id: &'a str, lane: &trace::ExternalTrace) -> Result<Self> {
        if lane.published.iter().any(|edge| {
            edge.ordinal.is_none()
                || !matches!(&edge.origin, trace::EdgeOrigin::Source { lane_id, .. } if lane_id == id)
        }) {
            return Err(invalid(
                CheckFault::ReadbackIncomplete,
                id,
                "published external identity is incomplete",
            ));
        }
        Ok(Self {
            id,
            maneuver: false,
            start: (id, LaneEnd::Head),
            end: (id, LaneEnd::Tail),
            source: TraceGeometry::new(id, std::slice::from_ref(&lane.source))?,
            welded_source: None,
            published: TraceGeometry::new(id, &lane.published)?,
        })
    }

    fn bounds(&self) -> Result<TraceBounds> {
        let bounds = |geometry: &TraceGeometry| {
            Bounds::expanded(&geometry.points, geometry.width).ok_or_else(|| {
                invalid(
                    CheckFault::ReadbackIncomplete,
                    self.id,
                    "missing finite interaction bounds",
                )
            })
        };
        Ok(TraceBounds {
            source: bounds(&self.source)?,
            published: bounds(&self.published)?,
        })
    }

    fn source_for(&self, peer: &Self) -> &TraceGeometry {
        let own_entry = peer.id == self.start.0 && peer.end == self.start;
        let own_exit = peer.id == self.end.0 && self.end == peer.start;
        if self.maneuver
            && !peer.maneuver
            && own_entry != own_exit
            && let Some(welded) = &self.welded_source
        {
            return welded;
        }
        &self.source
    }

    fn lane<'b>(&'b self, source: &'b TraceGeometry) -> Lane<'b> {
        Lane {
            source: &source.points,
            published: &self.published.points,
            width_m: source.width,
        }
    }

    fn endpoints(&self) -> [(Attachment<'a>, [Point; 2]); 2] {
        [
            (
                self.start,
                [self.source.points[0], self.published.points[0]],
            ),
            (
                self.end,
                [
                    self.source.points[self.source.points.len() - 1],
                    self.published.points[self.published.points.len() - 1],
                ],
            ),
        ]
    }
}

#[derive(Debug)]
pub(super) enum ReadbackRejection {
    Invalid(crate::Error),
    Pair {
        lanes: [String; 2],
        reason: PairRejection,
        fixed_external: Option<Box<FixedExternalContact>>,
        merge: Option<Box<merge::MergeRetry>>,
        fork: Option<Box<super::junction_regeneration::fork::ForkRetry>>,
    },
}

impl From<crate::Error> for ReadbackRejection {
    fn from(error: crate::Error) -> Self {
        Self::Invalid(error)
    }
}

impl From<ReadbackRejection> for crate::Error {
    fn from(error: ReadbackRejection) -> Self {
        match error {
            ReadbackRejection::Invalid(error) => error,
            ReadbackRejection::Pair {
                lanes: [left, right],
                reason,
                ..
            } => CheckFault::PairRejected
                .at([&left, &right], format!("{left:?} / {right:?}: {reason:?}"))
                .rejected(reason.code(), [left, right]),
        }
    }
}

pub(super) fn verify(
    traces: &trace::InteractionTraces,
    yield_pairs: &[(String, String)],
) -> std::result::Result<(), ReadbackRejection> {
    let mut rows = Vec::with_capacity(traces.maneuvers.len() + traces.externals.len());
    for (id, maneuver) in &traces.maneuvers {
        for lane_id in [&maneuver.entry_lane_id, &maneuver.exit_lane_id] {
            if !traces
                .externals
                .get(lane_id)
                .is_some_and(|lane| lane.path_ids.contains(id))
            {
                return Err(invalid(
                    CheckFault::ReadbackIncomplete,
                    id,
                    &format!("missing external use on {lane_id:?}"),
                )
                .into());
            }
        }
        rows.push(InteractionTrace::from_maneuver(id, maneuver)?);
    }
    for (id, lane) in &traces.externals {
        rows.push(InteractionTrace::from_external(id, lane)?);
    }
    let bounds = rows
        .iter()
        .map(InteractionTrace::bounds)
        .collect::<Result<Vec<_>>>()?;
    let mut attachments = BTreeMap::new();
    for row in &rows {
        for (end, geometry) in row.endpoints() {
            if attachments
                .insert(end, geometry)
                .is_some_and(|existing| existing != geometry)
            {
                return Err(invalid(
                    CheckFault::AttachmentMismatch,
                    row.id,
                    &format!("source or published attachment does not match {end:?}"),
                )
                .into());
            }
        }
    }
    // 仅实际发射并复核过让行通道的源机动对有横穿资格。
    let controlled: BTreeSet<_> = yield_pairs.iter().map(|(a, b)| ordered_ids(a, b)).collect();
    let mut contacts = vec![Vec::new(); rows.len()];
    let mut row_work = vec![WORK_LIMIT; rows.len()];
    for (row, work) in rows.iter().zip(&mut row_work) {
        if row.maneuver {
            // 检查重生成连接的回绕。来源折返可能正是本轮修复的对象。
            let points = &row.published.points;
            crate::output::proximity::same_lane(
                Lane {
                    source: points,
                    published: points,
                    width_m: row.published.width,
                },
                work,
            )
            .map_err(|reason| {
                invalid(
                    CheckFault::PublishedSelfContact,
                    row.id,
                    &format!("published self-contact: {reason:?}"),
                )
            })?;
        }
    }
    let mut index_work = WORK_LIMIT;
    visit_neighbor_pairs(&bounds, &mut index_work, |a, b| {
        let left = &rows[a];
        let right = &rows[b];
        let source = [left.source_for(right), right.source_for(left)];
        if [source[0], &left.published, source[1], &right.published]
            .into_iter()
            .any(|shape| !shape.uniform_width)
        {
            return Err(CheckFault::PiecewiseWidthUnsupported
                .at(
                    [left.id, right.id],
                    format!(
                        "{:?} / {:?}: piecewise lane width requires a contact comparison",
                        left.id, right.id,
                    ),
                )
                .into());
        }
        let allowance = row_work[a].min(row_work[b]);
        let mut work = allowance;
        let shared_approach_chords = if left.maneuver
            && right.maneuver
            && left.start == right.start
            && left.end != right.end
        {
            shared_approach_chords(&traces.maneuvers[left.id], &traces.maneuvers[right.id])
        } else {
            [0; 2]
        };
        let topology = PairTopology {
            shared_start: left.start == right.start,
            shared_end: left.end == right.end,
            a_then_b: left.end == right.start,
            b_then_a: right.end == left.start,
            source_conflict: left.maneuver
                && right.maneuver
                && controlled.contains(&ordered_ids(left.id, right.id)),
            shared_approach_chords,
        };
        let events = compare_pair(
            left.lane(source[0]),
            right.lane(source[1]),
            [left.published.width, right.published.width],
            topology,
            &mut work,
        )
        .map_err(|reason| ReadbackRejection::Pair {
            lanes: [left.id.to_owned(), right.id.to_owned()],
            reason,
            fixed_external: if reason
                == PairRejection::Geometry(crate::output::proximity::Rejection::CreatedContact)
            {
                FixedExternalContact::from_readback(traces, left, right).map(Box::new)
            } else {
                None
            },
            merge: merge::MergeRetry::from_readback([left, right], source, topology, reason)
                .map(Box::new),
            fork: None,
        })?;
        let used = allowance - work;
        row_work[a] -= used;
        row_work[b] -= used;
        for event in events
            .into_iter()
            .filter(|event| event.kind == MeetingKind::Crossing)
        {
            for (axis, row, peer) in [(0, a, b), (1, b, a)] {
                contacts[row].push(OrderAnchor {
                    peer,
                    source: event.source[axis],
                    published: event.published[axis],
                    source_error: event.source_error[axis],
                    published_error: event.published_error[axis],
                });
            }
        }
        Ok::<_, ReadbackRejection>(())
    })?;
    for (row, anchors) in contacts.iter_mut().enumerate() {
        check_crossing_order(rows[row].id, anchors, &mut row_work[row])?;
    }
    Ok(())
}

fn ordered_ids<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a <= b { (a, b) } else { (b, a) }
}

fn shared_approach_chords(a: &trace::ManeuverTrace, b: &trace::ManeuverTrace) -> [usize; 2] {
    let chord_count = |a: &[trace::TraceEdge], b: &[trace::TraceEdge]| {
        a.iter()
            .zip(b)
            .take_while(|(a, b)| {
                matches!(a.origin, trace::EdgeOrigin::Source { .. })
                    && a.origin == b.origin
                    && a.ordinal == b.ordinal
                    && a.points == b.points
                    && a.width_m == b.width_m
            })
            .map(|(edge, _)| {
                edge.points
                    .windows(2)
                    .filter(|points| points[0] != points[1])
                    .count()
            })
            .sum()
    };
    let published = chord_count(&a.published_connector, &b.published_connector);
    if published == 0 {
        return [0; 2];
    }
    [
        chord_count(&a.source_connector, &b.source_connector),
        published,
    ]
}

const WORK_LIMIT: usize = 32_000_000;

type Point = [f64; 3];

#[derive(Clone, Copy)]
struct Bounds {
    low: [f64; 2],
    high: [f64; 2],
}

impl Bounds {
    fn expanded(points: &[Point], width: f64) -> Option<Self> {
        if points.len() < 2 || !width.is_finite() || width <= 0.0 {
            return None;
        }
        let mut low = [f64::INFINITY; 2];
        let mut high = [f64::NEG_INFINITY; 2];
        for &[x, y, z] in points {
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return None;
            }
            for (axis, value) in [x, z].into_iter().enumerate() {
                low[axis] = low[axis].min(value);
                high[axis] = high[axis].max(value);
            }
        }
        for axis in 0..2 {
            // 只用于排除，两版都留出几何比较的数值余量。
            let pad =
                width * 0.5 + 0.001 + 32.0 * f64::EPSILON * low[axis].abs().max(high[axis].abs());
            low[axis] -= pad;
            high[axis] += pad;
        }
        low.into_iter()
            .chain(high)
            .all(f64::is_finite)
            .then_some(Self { low, high })
    }

    fn overlaps(self, other: Self) -> bool {
        (0..2).all(|axis| self.low[axis] <= other.high[axis] && other.low[axis] <= self.high[axis])
    }
}

#[derive(Clone, Copy)]
struct TraceBounds {
    source: Bounds,
    published: Bounds,
}

impl TraceBounds {
    fn start(self) -> f64 {
        self.source.low[0].min(self.published.low[0])
    }

    fn end(self) -> f64 {
        self.source.high[0].max(self.published.high[0])
    }

    fn overlaps(self, other: Self) -> bool {
        self.source.overlaps(other.source) || self.published.overlaps(other.published)
    }
}

fn spend(work: &mut usize, amount: usize) -> crate::Result<()> {
    *work = work.checked_sub(amount).ok_or_else(|| {
        CheckFault::ReadbackBudget.because("network: interaction work limit reached")
    })?;
    Ok(())
}

fn invalid(fault: CheckFault, id: &str, reason: &str) -> crate::Error {
    fault.at([id], format!("{id}: {reason}"))
}

/// 只在两版均可排除空间相交时跳过，包含原有接触后来消失的邻道。
fn visit_neighbor_pairs<E: From<crate::Error>>(
    bounds: &[TraceBounds],
    work: &mut usize,
    mut compare: impl FnMut(usize, usize) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    spend(
        work,
        bounds
            .len()
            .saturating_mul(bounds.len().max(1).ilog2() as usize + 1),
    )?;
    let mut ordered: Vec<_> = (0..bounds.len()).collect();
    ordered.sort_unstable_by(|&a, &b| {
        bounds[a]
            .start()
            .total_cmp(&bounds[b].start())
            .then(a.cmp(&b))
    });
    let mut active = Vec::<usize>::new();
    for current in ordered {
        let window = bounds[current];
        spend(work, active.len() + 1)?;
        active.retain(|&prior| bounds[prior].end() >= window.start());
        for &prior in &active {
            if bounds[prior].overlaps(window) {
                compare(prior.min(current), prior.max(current))?;
            }
        }
        active.push(current);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct OrderAnchor {
    peer: usize,
    source: f64,
    published: f64,
    source_error: f64,
    published_error: f64,
}

/// 单对机动可能各自保留交点，沿同一条机动仍可能交换两个不同邻道的次序。
fn check_crossing_order(
    id: &str,
    anchors: &mut [OrderAnchor],
    work: &mut usize,
) -> crate::Result<()> {
    spend(
        work,
        anchors
            .len()
            .saturating_mul(anchors.len().max(1).ilog2() as usize + 1),
    )?;
    anchors.sort_unstable_by(|a, b| a.source.total_cmp(&b.source).then(a.peer.cmp(&b.peer)));
    for pair in anchors.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        if a.source + a.source_error >= b.source - b.source_error {
            return Err(invalid(
                CheckFault::CrossingOrderUnproven,
                id,
                "source crossing order cannot be proven",
            ));
        }
        if a.published + a.published_error >= b.published - b.published_error {
            return Err(invalid(
                CheckFault::CrossingOrderUnproven,
                id,
                "published crossing order changed or cannot be proven",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weld_baseline_is_only_used_for_the_maneuvers_own_external_joins() {
        let line = |end| TraceGeometry {
            points: vec![[0.0, 0.0, 0.0], [end, 0.0, 0.0]],
            width: 3.2,
            uniform_width: true,
        };
        let main = InteractionTrace {
            id: "turn",
            maneuver: true,
            start: ("inlet", LaneEnd::Tail),
            end: ("outlet", LaneEnd::Head),
            source: line(2.0),
            welded_source: Some(line(1.0)),
            published: line(1.0),
        };
        let outside = |id| InteractionTrace {
            id,
            maneuver: false,
            start: (id, LaneEnd::Head),
            end: (id, LaneEnd::Tail),
            source: line(2.0),
            welded_source: None,
            published: line(2.0),
        };
        assert_eq!(main.source_for(&outside("inlet")).points[1][0], 1.0);
        assert_eq!(main.source_for(&outside("outlet")).points[1][0], 1.0);
        assert_eq!(main.source_for(&outside("adjacent")).points[1][0], 2.0);
        let same_end_other_path = InteractionTrace {
            maneuver: true,
            ..outside("outlet")
        };
        assert_eq!(main.source_for(&same_end_other_path).points[1][0], 2.0);
    }

    fn bounds(x: f64, z: f64) -> Bounds {
        Bounds::expanded(&[[x, 0.0, z], [x + 2.0, 0.0, z]], 2.0).unwrap()
    }

    #[test]
    fn index_keeps_old_only_and_new_only_neighbors_and_excludes_another_row() {
        let rows = [
            TraceBounds {
                source: bounds(0.0, 0.0),
                published: bounds(10.0, 0.0),
            },
            TraceBounds {
                source: bounds(3.0, 0.0),
                published: bounds(20.0, 0.0),
            },
            TraceBounds {
                source: bounds(10.0, 10.0),
                published: bounds(12.0, 0.0),
            },
            TraceBounds {
                source: bounds(0.0, 10.0),
                published: bounds(0.0, 10.0),
            },
        ];
        let mut found = Vec::new();
        let mut work = 100;
        visit_neighbor_pairs::<crate::Error>(&rows, &mut work, |a, b| {
            found.push((a, b));
            Ok(())
        })
        .unwrap();
        assert_eq!(found, [(0, 1), (0, 2)]);
        let used = 100 - work;
        assert!(
            visit_neighbor_pairs::<crate::Error>(&rows, &mut (used - 1), |_, _| Ok(())).is_err()
        );
    }

    #[test]
    fn order_check_detects_a_reversal_between_distinct_neighbors() {
        let first = OrderAnchor {
            peer: 3,
            source: 0.2,
            published: 0.3,
            source_error: 0.01,
            published_error: 0.01,
        };
        let second = OrderAnchor {
            peer: 1,
            source: 0.8,
            published: 0.6,
            ..first
        };
        check_crossing_order("movement", &mut [second, first], &mut 100).unwrap();
        let reversed = OrderAnchor {
            published: 0.2,
            ..second
        };
        assert!(check_crossing_order("movement", &mut [first, reversed], &mut 100).is_err());
    }
}
