//! 按来源机动与车道核对最终制品的空间关系。

mod pair;

use std::collections::BTreeMap;

use crate::{
    CheckFault, Result,
    output::{
        clearance::{BODY_CONTACT_METERS, may_touch, sources_touch},
        proximity::Lane,
    },
};
use pair::compare_lanes;

use super::junction_exclusions::{PairRelation, ProtectedPairs};
use crate::output::model::ManeuverPath;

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

    fn lane(&self) -> Lane<'_> {
        Lane {
            source: &self.source.points,
            published: &self.published.points,
            width_m: self.source.width,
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

/// 一条外部车道在制品中的中心线。
pub(super) fn published_lane(traces: &trace::InteractionTraces, id: &str) -> Option<Vec<Point>> {
    let lane = traces.externals.get(id)?;
    Some(TraceGeometry::new(id, &lane.published).ok()?.points)
}

/// 按来源关系分三类核对读回的空间关系：
///
/// - 外部车道之间比较路幅接触，既有接触不得加深或外扩，也不得新增接触；
/// - 连接与不属于它的外部车道，中心距不得新小于车身接触距离；
/// - 两条连接的中心距小于车身接触距离时，须已有通行保护。
///
/// 连接新靠近外部车道的各处在其他核对都通过后一并报告：错误指向其中第一处，涉及的全部
/// 外部车道写入 `near_lanes`，调用方据此重选连接。
pub(super) fn verify(
    traces: &trace::InteractionTraces,
    paths: &[ManeuverPath],
    protected: &ProtectedPairs,
    near_lanes: &mut Vec<String>,
) -> Result<()> {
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
                ));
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
                ));
            }
        }
    }
    let paths: BTreeMap<_, _> = paths.iter().map(|path| (path.id.as_str(), path)).collect();
    let related = RelatedLanes::collect(traces);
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
    let mut near: Vec<[&str; 2]> = Vec::new();
    visit_neighbor_pairs(&bounds, &mut index_work, |a, b| {
        let left = &rows[a];
        let right = &rows[b];
        match (left.maneuver, right.maneuver) {
            (true, true) => {
                let pair = [left, right].map(|row| paths[row.id]);
                if PairRelation::between(pair[0], pair[1]) == PairRelation::Independent
                    && !protected.contains(left.id, right.id)
                    && may_touch(&left.published.points, &right.published.points)
                {
                    return Err(CheckFault::PairUnprotected.at(
                        [left.id, right.id],
                        format!(
                            "{:?} / {:?}: connections may touch without a source conflict or an exclusion",
                            left.id, right.id,
                        ),
                    ));
                }
                Ok(())
            }
            (false, false) => compare_externals([left, right], [a, b], &mut row_work),
            (maneuver, _) => {
                let (connection, lane) = if maneuver {
                    (left, right)
                } else {
                    (right, left)
                };
                if !related.contains(connection, lane.id)
                    && may_touch(&connection.published.points, &lane.published.points)
                    && !sources_touch(&connection.source.points, &lane.source.points)
                {
                    near.push([connection.id, lane.id]);
                }
                Ok(())
            }
        }
    })?;
    let Some(&[connection, lane]) = near.first() else {
        return Ok(());
    };
    near_lanes.extend(near.iter().map(|pair| pair[1].to_owned()));
    Err(CheckFault::ConnectionNearLane.at(
        [connection, lane],
        format!("{connection:?} / {lane:?}: connection newly comes close enough to touch the lane"),
    ))
}

/// 进出车道，以及同一入口分出、同一出口汇入的其他机动的进出车道。
struct RelatedLanes<'a> {
    exits: BTreeMap<&'a str, Vec<&'a str>>,
    entries: BTreeMap<&'a str, Vec<&'a str>>,
}

impl<'a> RelatedLanes<'a> {
    fn collect(traces: &'a trace::InteractionTraces) -> Self {
        let mut exits = BTreeMap::<_, Vec<_>>::new();
        let mut entries = BTreeMap::<_, Vec<_>>::new();
        for maneuver in traces.maneuvers.values() {
            let (entry, exit) = (
                maneuver.entry_lane_id.as_str(),
                maneuver.exit_lane_id.as_str(),
            );
            exits.entry(entry).or_default().push(exit);
            entries.entry(exit).or_default().push(entry);
        }
        Self { exits, entries }
    }

    fn contains(&self, connection: &InteractionTrace<'_>, lane: &str) -> bool {
        self.exits[connection.start.0].contains(&lane)
            || self.entries[connection.end.0].contains(&lane)
    }
}

fn compare_externals(
    lanes: [&InteractionTrace<'_>; 2],
    rows: [usize; 2],
    row_work: &mut [usize],
) -> Result<()> {
    let [left, right] = lanes;
    if [
        &left.source,
        &left.published,
        &right.source,
        &right.published,
    ]
    .into_iter()
    .any(|shape| !shape.uniform_width)
    {
        return Err(CheckFault::PiecewiseWidthUnsupported.at(
            [left.id, right.id],
            format!(
                "{:?} / {:?}: piecewise lane width requires a contact comparison",
                left.id, right.id,
            ),
        ));
    }
    let allowance = row_work[rows[0]].min(row_work[rows[1]]);
    let mut work = allowance;
    compare_lanes(
        left.lane(),
        right.lane(),
        [left.published.width, right.published.width],
        &mut work,
    )
    .map_err(|reason| {
        CheckFault::PairRejected
            .at(
                [left.id, right.id],
                format!("{:?} / {:?}: {reason:?}", left.id, right.id),
            )
            .rejected(reason.code(), [left.id, right.id])
    })?;
    for row in rows {
        row_work[row] -= allowance - work;
    }
    Ok(())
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
            // 只用于排除，两版都留出几何比较的数值余量。窄车道也要留够车身接触距离。
            let pad = (width * 0.5).max(BODY_CONTACT_METERS * 0.5)
                + 0.001
                + 32.0 * f64::EPSILON * low[axis].abs().max(high[axis].abs());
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
fn visit_neighbor_pairs(
    bounds: &[TraceBounds],
    work: &mut usize,
    mut compare: impl FnMut(usize, usize) -> Result<()>,
) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use laneflow_static_contract::LaneEdgeOrdinal;

    use super::*;
    use trace::{EdgeOrigin, ExternalTrace, InteractionTraces, ManeuverTrace, TraceEdge};

    /// 一条车道或连接的来源点列和发布点列。
    type Shapes = [Vec<[f64; 2]>; 2];

    fn unchanged(points: &[[f64; 2]]) -> Shapes {
        [points.to_vec(), points.to_vec()]
    }

    fn edge(id: &str, points: &[[f64; 2]], origin: EdgeOrigin) -> TraceEdge {
        TraceEdge {
            edge_id: id.to_owned(),
            ordinal: Some(LaneEdgeOrdinal::from_raw(0)),
            points: points.iter().map(|&[x, z]| [x, 0.0, z]).collect(),
            width_m: 3.2,
            width_read_from_lfca: false,
            origin,
        }
    }

    /// 机动按（编号，入口车道，出口车道，连接）给出。进出车道各长 10 m，沿 x 方向接到
    /// 连接两端。
    fn verified(
        maneuvers: &[(&str, &str, &str, Shapes)],
        others: &[(&str, Shapes)],
        protected: &[[&str; 2]],
    ) -> Result<()> {
        let mut traces = InteractionTraces {
            maneuvers: BTreeMap::new(),
            externals: BTreeMap::new(),
        };
        let mut add_lane = |id: &str, [source, published]: &Shapes, path: Option<&str>| {
            let origin = || EdgeOrigin::Source {
                lane_id: id.to_owned(),
                stations_m: [0.0, 10.0],
            };
            traces
                .externals
                .entry(id.to_owned())
                .or_insert_with(|| ExternalTrace {
                    source: edge(id, source, origin()),
                    published: vec![edge(id, published, origin())],
                    path_ids: BTreeSet::new(),
                })
                .path_ids
                .extend(path.map(str::to_owned));
        };
        for (id, shapes) in others {
            add_lane(id, shapes, None);
        }
        for (id, entry, exit, shapes) in maneuvers {
            let ends = shapes
                .each_ref()
                .map(|points| [points[0], points[points.len() - 1]]);
            let before = ends.map(|[[x, z], _]| vec![[x - 10.0, z], [x, z]]);
            let after = ends.map(|[_, [x, z]]| vec![[x, z], [x + 10.0, z]]);
            add_lane(entry, &before, Some(id));
            add_lane(exit, &after, Some(id));
        }
        for (id, entry, exit, [source, published]) in maneuvers {
            let origin = || EdgeOrigin::Regenerated {
                path_id: (*id).to_owned(),
                piece: 0,
            };
            let [source, published] =
                [source, published].map(|points| vec![edge(id, points, origin())]);
            traces.maneuvers.insert(
                (*id).to_owned(),
                ManeuverTrace {
                    owner_id: "J".to_owned(),
                    entry_lane_id: (*entry).to_owned(),
                    exit_lane_id: (*exit).to_owned(),
                    source: source.clone(),
                    published: published.clone(),
                    source_connector: source,
                    published_connector: published,
                },
            );
        }
        let paths: Vec<_> = maneuvers
            .iter()
            .map(|(id, entry, exit, _)| ManeuverPath {
                id: (*id).to_owned(),
                movement_id: String::new(),
                entry_edge_id: (*entry).to_owned(),
                internal_edge_ids: Vec::new(),
                exit_edge_id: (*exit).to_owned(),
            })
            .collect();
        let mut pairs = ProtectedPairs::default();
        for [a, b] in protected {
            pairs.insert(a, b);
        }
        verify(&traces, &paths, &pairs, &mut Vec::new())
    }

    fn fault(result: Result<()>) -> Option<CheckFault> {
        result
            .err()
            .map(|error| error.check_fault().expect("a readback check").0)
    }

    #[test]
    fn connections_that_may_touch_need_protection_whatever_the_source_contact_was() {
        // 来源两条连接相距 6 m，发布后交叉。
        let a = [[0.0, 0.0], [20.0, 0.0]];
        let apart = vec![[0.0, 6.0], [20.0, 6.0]];
        let crossing = vec![[0.0, 6.0], [20.0, -6.0]];
        let a = ("a", "west-0", "east-0", unchanged(&a));
        let b = ("b", "west-1", "east-1", [apart, crossing]);
        let pair = [a.clone(), b.clone()];
        assert_eq!(
            fault(verified(&pair, &[], &[])),
            Some(CheckFault::PairUnprotected)
        );
        assert_eq!(fault(verified(&pair, &[], &[["b", "a"]])), None);
        // 同一入口车道分出的两条连接由交通运行时处理。
        let split = (
            "b",
            "west-0",
            "east-1",
            unchanged(&[[0.0, 0.0], [10.0, 1.0], [20.0, 6.0]]),
        );
        assert_eq!(fault(verified(&[a, split], &[], &[])), None);
    }

    #[test]
    fn a_connection_may_not_newly_near_a_lane_that_is_not_its_own() {
        let straight = [[0.0, 0.0], [20.0, 0.0]];
        let a = ("a", "west-0", "east-0", unchanged(&straight));
        let lane = |z: f64| vec![[8.0, z], [12.0, z]];
        for (source, published, expected) in [
            (2.6, 2.6, None),
            (2.6, 2.4, Some(CheckFault::ConnectionNearLane)),
            // 来源本来就相距不到 2.5 m。
            (2.4, 1.0, None),
        ] {
            let other = ("other", [lane(source), lane(published)]);
            assert_eq!(
                fault(verified(std::slice::from_ref(&a), &[other], &[])),
                expected,
                "{source} {published}"
            );
        }
        // 来源在十进制下恰好相距 2.50 m，浮点相减略小于 2.5 m，仍按不接触处理，整体平移后
        // 结论相同；再近 1 cm 才算来源本来就相距不到 2.5 m。
        for (source, published, other, expected) in [
            (1.60, 1.70, 4.10, Some(CheckFault::ConnectionNearLane)),
            (0.0, 0.10, 2.50, Some(CheckFault::ConnectionNearLane)),
            (1.60, 1.70, 4.09, None),
        ] {
            let line = |z: f64| vec![[0.0, z], [20.0, z]];
            let a = ("a", "west-0", "east-0", [line(source), line(published)]);
            let other = ("other", unchanged(&lane(other)));
            assert_eq!(
                fault(verified(&[a], &[other], &[])),
                expected,
                "{source} {published}"
            );
        }
        // 同一入口分出的另一条机动的出口车道贴近连接时不查。
        let b = (
            "b",
            "west-0",
            "east-1",
            [
                vec![[0.0, 0.0], [20.0, 6.0]],
                vec![[0.0, 0.0], [3.0, 0.3], [6.0, 2.4]],
            ],
        );
        assert_eq!(fault(verified(&[a, b], &[], &[])), None);
    }

    #[test]
    fn external_lanes_may_not_gain_contact() {
        let lane = |z: f64| vec![[0.0, z], [20.0, z]];
        for (published, expected) in [(3.3, None), (3.0, Some(CheckFault::PairRejected))] {
            let others = [
                ("one", unchanged(&lane(0.0))),
                ("two", [lane(3.3), lane(published)]),
            ];
            assert_eq!(fault(verified(&[], &others, &[])), expected, "{published}");
        }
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
        visit_neighbor_pairs(&rows, &mut work, |a, b| {
            found.push((a, b));
            Ok(())
        })
        .unwrap();
        assert_eq!(found, [(0, 1), (0, 2)]);
        let used = 100 - work;
        assert!(visit_neighbor_pairs(&rows, &mut (used - 1), |_, _| Ok(())).is_err());
    }
}
