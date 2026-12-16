//! 可选恢复的空间依赖与同修订验收。原规则通过的车道不使用这里的偏差上限。
use super::*;
use crate::output::{
    geom::recovery::paired as paired_turn,
    model::{LaneEdge, SpatialEdge},
    proximity,
    report::{NeighborReadback, PairedEvidence, ShapeReadback},
    source_shape,
};
use laneflow_static_network::SharedNetworkRevision;

mod branches;
mod bridge;
mod contact;
mod meetings;
pub(super) use branches::branch_ends;
type Point = [f64; 3];
const GEOMETRY_BUDGET: usize = 32_000_000;

fn missing_neighbor(id: &str, field: &str) -> Error {
    CheckFault::LocalNeighborMissing.at([id], format!("{id}: {field} mismatch"))
}

/// 资格初筛按两侧都可能移动计算。最终核验另以实际发布路幅和中心线检索。
#[derive(Clone, Copy)]
struct Bounds {
    x: [f64; 2],
    z: [f64; 2],
}

impl Bounds {
    fn new(points: impl Iterator<Item = Point>, radius: f64) -> Option<Self> {
        if !radius.is_finite() || radius <= 0. {
            return None;
        }
        let mut bounds = Self {
            x: [f64::INFINITY, f64::NEG_INFINITY],
            z: [f64::INFINITY, f64::NEG_INFINITY],
        };
        for p in points {
            if !p.iter().all(|n| n.is_finite()) {
                return None;
            }
            for (axis, v) in [(&mut bounds.x, p[0]), (&mut bounds.z, p[2])] {
                axis[0] = axis[0].min((v - radius).next_down());
                axis[1] = axis[1].max((v + radius).next_up());
            }
        }
        (bounds.x[0] <= bounds.x[1]).then_some(bounds)
    }

    fn intersects(self, other: Self) -> bool {
        self.x[0] <= other.x[1]
            && other.x[0] <= self.x[1]
            && self.z[0] <= other.z[1]
            && other.z[0] <= self.z[1]
    }
}

struct Envelope<'a> {
    bounds: Bounds,
    points: &'a [Point],
    before_weld: Option<Point>,
    radius: f64,
}

impl<'a> Envelope<'a> {
    fn new(points: &'a [Point], before_weld: Option<Point>, width: f64) -> Option<Self> {
        let radius = (0.5 * width + source_shape::MAX_DEVIATION_M).next_up();
        let bounds = Bounds::new(points.iter().copied().chain(before_weld), radius)?;
        Some(Self {
            bounds,
            points,
            before_weld,
            radius,
        })
    }

    // 末弦连同焊接前的终点一起包围，覆盖原末弦和焊接后的末弦。
    fn chords(&self) -> impl Iterator<Item = Bounds> + '_ {
        self.points.windows(2).enumerate().map(|(i, pair)| {
            let end = self.before_weld.filter(|_| i + 2 == self.points.len());
            Bounds::new(pair.iter().copied().chain(end), self.radius)
                .expect("coordinates and radius checked by whole-lane bounds")
        })
    }

    fn intersects(&self, other: &Self) -> bool {
        if !self.bounds.intersects(other.bounds) {
            return false;
        }
        // 点桩保留整边范围。长曲线的整边矩形可能覆盖远处路口，逐弦排除。
        if self.points.len() < 2 || other.points.len() < 2 {
            return true;
        }
        self.chords()
            .any(|a| a.intersects(other.bounds) && other.chords().any(|b| a.intersects(b)))
    }
}

fn require_mapping_neighbors(
    adjusted: &BTreeSet<String>,
    traces: &BTreeMap<&str, Trace>,
    geometry: EdgeGeometry<'_>,
) -> Result<()> {
    let mapped = adjusted
        .iter()
        .map(|id| {
            let lane = &traces[id.as_str()];
            let radius = lane.width_m * 0.5 + source_shape::MAX_DEVIATION_M;
            let bounds = Bounds::new(lane.source.iter().chain(&lane.published).copied(), radius)
                .ok_or_else(|| {
                    mismatch(
                        CheckFault::RecoveryInputInconsistent,
                        id,
                        "mapped contact extent",
                    )
                })?;
            Ok((id, lane, bounds))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut missing = BTreeSet::new();
    let mut failure = None;
    for other in &geometry.full_traffic.lane_graph.edges {
        if traces.contains_key(other.id.as_str()) {
            continue;
        }
        let curve = geometry.curves.get(other.id.as_str()).ok_or_else(|| {
            mismatch(
                CheckFault::RecoveryInputInconsistent,
                &other.id,
                "source centerline",
            )
        })?;
        let envelope = Envelope::new(
            &curve.centerline.points,
            curve.source_end_before_weld,
            other.width,
        )
        .ok_or_else(|| {
            mismatch(
                CheckFault::RecoveryInputInconsistent,
                &other.id,
                "source extent",
            )
        })?;
        for (id, lane, bounds) in &mapped {
            if bounds.intersects(envelope.bounds)
                && [&lane.source, &lane.published].into_iter().any(|points| {
                    Envelope::new(points, None, lane.width_m)
                        .is_some_and(|mapped| mapped.intersects(&envelope))
                })
            {
                missing.insert(other.id.clone());
                failure.get_or_insert_with(|| {
                    missing_neighbor(id, &format!("contact neighbor outside input: {}", other.id))
                });
                break;
            }
        }
    }
    if let Some(error) = failure {
        if let Some(collector) = geometry.mapping_neighbors {
            collector.borrow_mut().extend(missing);
        }
        return Err(error);
    }
    Ok(())
}

fn neighbor_path<'a>(
    local: &HashMap<&str, &'a ManeuverPath>,
    path: &ManeuverPath,
) -> Result<&'a str> {
    let selected = local
        .get(path.id.as_str())
        .ok_or_else(|| missing_neighbor(&path.id, "neighbor maneuver"))?;
    if selected.movement_id != path.movement_id || !path_edges(selected).eq(path_edges(path)) {
        return Err(mismatch(
            CheckFault::RecoveryInputInconsistent,
            &path.id,
            "neighbor maneuver identity",
        ));
    }
    Ok(&selected.id)
}

/// 只补实际需要共同站位对应的内边所缺的邻道。新邻道自身不发起空间扩张。
pub(super) fn include_mapping_neighbors<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    mut component: Component<'a>,
    missing: &BTreeSet<String>,
) -> Result<Component<'a>> {
    for edge in &traffic.lane_graph.edges {
        if missing.contains(&edge.id)
            && component.edges.insert(&edge.id)
            && geometry.repair(&edge.id).is_err()
        {
            component.failed.insert(&edge.id);
        }
    }
    if let Some(id) = missing
        .iter()
        .find(|id| !component.edges.contains(id.as_str()))
    {
        return Err(missing_neighbor(id, "contact neighbor outside input"));
    }
    let paths: HashMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    for path in &geometry.full_traffic.maneuver_paths {
        if path.internal_edge_ids.iter().any(|id| missing.contains(id)) {
            component.paths.insert(neighbor_path(&paths, path)?);
        }
    }
    component.expand(traffic, |id| geometry.repair(id).is_err())
}

pub(super) fn include_neighbors<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    mut component: Component<'a>,
    added: &BTreeSet<&str>,
) -> Result<Component<'a>> {
    let lanes: HashMap<_, _> = traffic
        .lane_graph
        .edges
        .iter()
        .map(|e| (e.id.as_str(), e))
        .collect();
    let bounds_for = |edge: &LaneEdge| {
        let curve = geometry.curves.get(edge.id.as_str()).ok_or_else(|| {
            mismatch(
                CheckFault::RecoveryInputInconsistent,
                &edge.id,
                "source centerline",
            )
        })?;
        if edge.width <= 0. {
            return Err(mismatch(
                CheckFault::RecoveryInputInconsistent,
                &edge.id,
                "source width",
            ));
        }
        Envelope::new(
            &curve.centerline.points,
            curve.source_end_before_weld,
            edge.width,
        )
        .ok_or_else(|| {
            mismatch(
                CheckFault::RecoveryInputInconsistent,
                &edge.id,
                "source extent",
            )
        })
    };
    let active = added
        .iter()
        .map(|id| bounds_for(lanes[id]))
        .collect::<Result<Vec<_>>>()?;
    let mut nearby = BTreeSet::new();
    for lane in &geometry.full_traffic.lane_graph.edges {
        let bounds = bounds_for(lane)?;
        if active.iter().any(|a| a.intersects(&bounds)) {
            let id = lane.id.as_str();
            let local = lanes
                .get(id)
                .ok_or_else(|| missing_neighbor(id, "neighbor outside input"))?;
            nearby.insert(local.id.as_str());
            if component.edges.insert(local.id.as_str()) && geometry.repair(id).is_err() {
                component.failed.insert(local.id.as_str());
            }
        }
    }
    // 转弯可能经多条内边。对邻近内边按完整机动展开，避免用首段代表整个转弯。
    let local_paths: HashMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    let junctions: HashMap<_, _> = geometry
        .full_traffic
        .movements
        .iter()
        .map(|m| (m.id.as_str(), m.junction_id.as_str()))
        .collect();
    let affected_junctions: BTreeSet<_> = geometry
        .full_traffic
        .maneuver_paths
        .iter()
        .filter(|p| {
            p.internal_edge_ids
                .iter()
                .any(|id| added.contains(id.as_str()))
        })
        .map(|p| {
            junctions
                .get(p.movement_id.as_str())
                .copied()
                .ok_or_else(|| {
                    mismatch(
                        CheckFault::RecoveryInputInconsistent,
                        &p.id,
                        "movement owner",
                    )
                })
        })
        .collect::<Result<_>>()?;
    for path in &geometry.full_traffic.maneuver_paths {
        if path
            .internal_edge_ids
            .iter()
            .any(|id| nearby.contains(id.as_str()))
            || path_edges(path).any(|id| added.contains(id))
            || junctions
                .get(path.movement_id.as_str())
                .is_some_and(|owner| affected_junctions.contains(owner))
        {
            component.paths.insert(neighbor_path(&local_paths, path)?);
        }
    }
    let branches = branches::Branches::new(&geometry.full_traffic.maneuver_paths, |id| {
        added.contains(id)
    });
    component
        .paths
        .extend(branches.users(&traffic.maneuver_paths)?);
    component.expand(traffic, |id| geometry.repair(id).is_err())
}

struct Trace {
    source: Vec<Point>,
    published: Vec<Point>,
    /// 外部车道的发布片段对应的来源区间，按原车道的绝对站位，单位米。内部车道没有。
    external_interval: Option<[f64; 2]>,
    width_m: f64,
    bounds: Bounds,
}

impl Trace {
    fn view(&self) -> proximity::Lane<'_> {
        proximity::Lane {
            source: &self.source,
            published: &self.published,
            width_m: self.width_m,
        }
    }

    fn read(
        revision: &SharedNetworkRevision,
        lane: &LaneEdge,
        spatial: &SpatialEdge,
        cuts: &LaneCuts,
        (shared, source_interval): (bool, [f64; 2]),
    ) -> Result<Self> {
        let id = lane.id.as_str();
        let fail = || {
            mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "neighbor LFCA geometry or footprint",
            )
        };
        if !lane.width.is_finite() || lane.width <= 0. {
            return Err(fail());
        }
        let mut source = spatial.centerline.points.clone();
        if let Some(p) = spatial.source_end_before_weld {
            *source.last_mut().ok_or_else(fail)? = p;
        }
        source.dedup();
        let mut published = Vec::new();
        let mut width_m = lane.width;
        let tail = edge_key(id);
        let pose = revision
            .spatial()
            .and_then(|s| s.lane_pose())
            .ok_or_else(fail)?;
        for key in cuts
            .lane(id)
            .iter()
            .map(|c| c.key.as_str())
            .chain(std::iter::once(tail.as_str()))
        {
            let ordinal =
                crate::convert::routes::compiled::edge_ordinal(revision, key).ok_or_else(fail)?;
            if let Some(owner) = revision
                .traffic()
                .relations()
                .lane_edge_authoring_lane(ordinal)
            {
                if let Some(footprint) = revision.station_mapping().lane_footprint(owner) {
                    for [l, r] in footprint.ends_mm {
                        let mm = f64::from(l.abs_diff(r)) + 2. * f64::from(footprint.error_mm);
                        width_m = width_m.max((mm / 1_000.).next_up());
                    }
                } else {
                    // 历史共享走廊的两端也可能是 add_single_lane 的独立片段。
                    // 核对当前片段的所有者，不能把缺失的多车道断面降格为单车道。
                    let rel = revision.traffic().relations();
                    let members = rel
                        .authoring_section(owner)
                        .and_then(|s| rel.section_lanes(s));
                    if members != Some(std::slice::from_ref(&owner)) {
                        return Err(mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            key,
                            "required corridor footprint",
                        ));
                    }
                }
                // add_single_lane 编制两端同宽的独立车道，没有声明完整横断面。
                // 此时 LFCA 不发布 footprint，名义路幅等于编制时使用的 lane.width。
            } else if lane.road.is_some() || shared {
                return Err(fail());
            }
            // 显式内边没有走廊断面，以来源的名义宽度核对。
            let curve = pose.lane_geometry(ordinal).ok_or_else(fail)?;
            if curve.points().len() < 2 {
                return Err(fail());
            }
            let mut points = curve
                .points()
                .iter()
                .map(|p| [p.x, p.y, p.z].map(f64::from));
            if let Some(previous) = published.last()
                && points.next().as_ref() != Some(previous)
            {
                return Err(mismatch(
                    CheckFault::PublishedGeometryMismatch,
                    key,
                    "neighbor fragment continuity",
                ));
            }
            published.extend(points);
        }
        let bounds = Bounds::new(
            source.iter().chain(&published).copied(),
            (width_m / 2.).next_up(),
        )
        .ok_or_else(fail)?;
        Ok(Self {
            source,
            published,
            external_interval: lane.road.as_ref().map(|_| source_interval),
            width_m,
            bounds,
        })
    }
}

fn paired_readback(
    id: &str,
    context: &contact::Context<'_>,
    recovered: &BTreeMap<String, geom::recovery::Candidate>,
) -> Result<Box<PairedEvidence>> {
    let fail = || {
        mismatch(
            CheckFault::RecoveryInputInconsistent,
            id,
            "paired turn owner or publication",
        )
    };
    let (path, ids) = super::paired::owner(context.full, id).ok_or_else(fail)?;
    let (local, edges) = super::paired::owner(context.local, id).ok_or_else(fail)?;
    if path.id != local.id || edges != ids || !path_edges(path).eq(path_edges(local)) {
        return Err(fail());
    }
    let [Some(a), Some(b)] = ids.map(|key| recovered.get(key)) else {
        return Err(fail());
    };
    let [Some(first), Some(last)] = ids.map(|key| context.traces.get(key)) else {
        return Err(fail());
    };
    if first.source.last() != last.source.first()
        || !paired_turn::matched(&a.observation, &b.observation)
        || !paired_turn::check(&a.observation, &first.published)
        || !paired_turn::check(&b.observation, &last.published)
    {
        return Err(fail());
    }
    let join_degrees =
        paired_turn::join_degrees(&first.published, &last.published).ok_or_else(fail)?;
    Ok(Box::new(PairedEvidence {
        path: path.id.clone(),
        edges: ids.map(str::to_owned),
        join_degrees,
    }))
}

fn read_traces<'a>(
    lanes: impl Iterator<Item = &'a LaneEdge>,
    geometry: EdgeGeometry<'_>,
    revision: &SharedNetworkRevision,
    cuts: &LaneCuts,
    shared: &HashSet<&str>,
) -> Result<BTreeMap<&'a str, Trace>> {
    let mut traces = BTreeMap::new();
    for edge in lanes {
        let spatial = geometry.curves.get(edge.id.as_str()).ok_or_else(|| {
            mismatch(
                CheckFault::RecoveryInputInconsistent,
                &edge.id,
                "neighbor source",
            )
        })?;
        traces.insert(
            edge.id.as_str(),
            Trace::read(
                revision,
                edge,
                spatial,
                cuts,
                (
                    shared.contains(edge.id.as_str()),
                    geometry.source_interval(edge),
                ),
            )?,
        );
    }
    Ok(traces)
}

/// 初选和终验都在同件制品上比较完整分支。交会变化仅允许触发原池改选。
pub(in crate::output::emit) fn strict_conflicts(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    revision: &SharedNetworkRevision,
    cuts: &LaneCuts,
    active: &BTreeSet<String>,
    shared: &HashSet<&str>,
) -> Result<Vec<BTreeSet<String>>> {
    let requests = geometry.requests.ok_or_else(|| {
        mismatch_in(
            CheckFault::RecoveryInputInconsistent,
            "strict branches",
            "missing request bindings",
        )
    })?;
    let branches = branches::Branches::new(&geometry.full_traffic.maneuver_paths, |id| {
        active.contains(id)
    });
    let users = branches.users(&traffic.maneuver_paths)?;
    let ids: HashSet<_> = traffic
        .maneuver_paths
        .iter()
        .filter(|p| users.contains(p.id.as_str()))
        .flat_map(path_edges)
        .collect();
    let traces = read_traces(
        traffic
            .lane_graph
            .edges
            .iter()
            .filter(|e| ids.contains(e.id.as_str())),
        geometry,
        revision,
        cuts,
        shared,
    )?;
    let mut budgets = active
        .iter()
        .map(|k| (k.clone(), GEOMETRY_BUDGET))
        .collect();
    let mut topology = meetings::Check::new(&traffic.maneuver_paths, requests);
    let mut conflicts = branches.conflicts(&traces, &mut budgets, &mut topology)?;
    conflicts.extend(topology.order_conflicts(&mut budgets)?);
    conflicts.sort();
    conflicts.dedup();
    Ok(conflicts)
}

pub(in crate::output::emit) fn check(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    revision: &SharedNetworkRevision,
    cuts: &LaneCuts,
    recovered: &BTreeMap<String, geom::recovery::Candidate>,
    shared: &HashSet<&str>,
) -> Result<BTreeMap<String, Box<ShapeReadback>>> {
    let requests = geometry.requests.ok_or_else(|| {
        mismatch_in(
            CheckFault::RecoveryInputInconsistent,
            "source shape",
            "explicit selection",
        )
    })?;
    let traces = read_traces(
        traffic.lane_graph.edges.iter(),
        geometry,
        revision,
        cuts,
        shared,
    )?;
    let mut sorted: Vec<_> = traces.iter().collect();
    sorted.sort_by(|(_, a), (_, b)| a.bounds.x[0].total_cmp(&b.bounds.x[0]));
    let mut result = BTreeMap::new();
    let mut topology = meetings::Check::new(&traffic.maneuver_paths, requests);
    let context = contact::Context {
        local: &traffic.maneuver_paths,
        full: &geometry.full_traffic.maneuver_paths,
        traces: &traces,
        shared,
    };
    let mut contacts = contact::Contacts::default();
    let mut budgets = BTreeMap::new();
    let checks_shape = |_: &str, c: &geom::recovery::Candidate| {
        c.observation.strict_branch
            || c.observation.source_deviation.is_some()
            || paired_turn::is_paired(&c.observation)
    };
    let branches = branches::Branches::new(context.full, |id| {
        recovered.get(id).is_some_and(|c| checks_shape(id, c))
    });
    branches.users(context.local)?;
    for (id, candidate) in recovered.iter().filter(|(id, c)| checks_shape(id, c)) {
        let trace = traces.get(id.as_str()).ok_or_else(|| {
            mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "shape publication",
            )
        })?;
        let mut deviation = source_shape::measure(&trace.source, &trace.published, &[])
            .map_err(|e| mismatch(CheckFault::RecoveredGeometryInvalid, id, e))?;
        if let Some(interval) = trace.external_interval {
            // 两端及全程按弧长分数核对。真实到达点对应 LFCA 片段的末点，
            // 量化后它在整条折线上的分数可能与送编时不同。来源折线只含保留的区间，
            // 到达站位先换成区间内的比例。
            let mut anchors = Vec::new();
            for cut in cuts.lane(id).iter().filter(|c| c.is_arrival) {
                let ordinal = crate::convert::routes::compiled::edge_ordinal(revision, &cut.key)
                    .ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            &cut.key,
                            "arrival fragment",
                        )
                    })?;
                let point = revision
                    .spatial()
                    .and_then(|s| s.lane_pose())
                    .and_then(|pose| pose.lane_geometry(ordinal))
                    .and_then(|g| g.points().last().map(|p| [p.x, p.y, p.z].map(f64::from)))
                    .ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            &cut.key,
                            "arrival fragment endpoint",
                        )
                    })?;
                let fraction =
                    arrival::source_fraction(cut.position_mm, interval).ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedCutMismatch,
                            &cut.key,
                            "source interval for cut",
                        )
                    })?;
                anchors.push((fraction, point));
            }
            if !anchors.is_empty() {
                let upper = source_shape::interior_anchor_upper_m(&trace.source, &anchors)
                    .map_err(|e| mismatch(CheckFault::RecoveredGeometryInvalid, id, e))?;
                deviation.anchor_upper_m = deviation.anchor_upper_m.max(upper);
            }
        }
        let authored = geom::recovery::line_points(&candidate.repaired.program)
            .ok_or_else(|| mismatch(CheckFault::RecoveryInputInconsistent, id, "shape program"))?;
        let source = &geometry.curves[id.as_str()].centerline.points;
        if authored.first() != source.first()
            || authored.last() != source.last()
            || deviation.upper_m > source_shape::MAX_DEVIATION_M
            || deviation.anchor_upper_m > source_shape::MAX_ANCHOR_M
        {
            return Err(mismatch(
                CheckFault::RecoveredShapeOutOfBounds,
                id,
                "shape or endpoint bound",
            ));
        }
        let strict_branch = candidate.observation.strict_branch;
        let is_paired = paired_turn::is_paired(&candidate.observation);
        if strict_branch && (is_paired || candidate.observation.source_deviation.is_some()) {
            return Err(mismatch(
                CheckFault::RecoveryInputInconsistent,
                id,
                "strict branch candidate outside original pool",
            ));
        }
        if (is_paired || strict_branch)
            && (trace.external_interval.is_some()
                || shared.contains(id.as_str())
                || geometry.direction != GeometryDirectionProfile::Compact5Deg
                || [source.first(), source.last()]
                    .map(|p| p.map(|v| v.map(|x| f64::from(x as f32))))
                    != [
                        trace.published.first().copied(),
                        trace.published.last().copied(),
                    ])
        {
            return Err(mismatch(
                CheckFault::RecoveryInputInconsistent,
                id,
                "internal recovery endpoints or profile",
            ));
        }
        let paired = if is_paired {
            Some(paired_readback(id, &context, recovered)?)
        } else {
            None
        };
        let mut report = Box::new(ShapeReadback {
            original_rejection: if strict_branch {
                "initial strict assignment changed split or merge meetings"
            } else if paired.is_some() {
                "no complete independent turn assignment"
            } else {
                "no qualified candidate under original rules"
            },
            paired,
            deviation,
            neighbors: BTreeMap::new(),
            requests: BTreeMap::new(),
            contact_maps: BTreeMap::new(),
        });
        // 单边领域内的连续核验单独计费。达到上限时不签发该项。
        let mut remaining = GEOMETRY_BUDGET;
        proximity::same_lane(trace.view(), &mut remaining).map_err(|err| {
            mismatch(
                proximity_fault(err),
                id,
                &format!("self proximity: {err:?}"),
            )
        })?;
        let end = sorted.partition_point(|(_, b)| b.bounds.x[0] <= trace.bounds.x[1]);
        for &(&other, b) in &sorted[..end] {
            if other == id || !trace.bounds.intersects(b.bounds) {
                continue;
            }
            let check = proximity::pair(trace.view(), b.view(), &mut remaining);
            let ordinary = match check {
                Err(proximity::Rejection::Unproven) => bridge::check(
                    [id, other],
                    &traces,
                    &traffic.maneuver_paths,
                    &geometry.full_traffic.maneuver_paths,
                    shared,
                    &mut remaining,
                )
                .map(|(c, via)| (c, Some(Box::new(via)))),
                result => result.map(|c| (c, None)),
            };
            // 按这对车道实际采用的资格判断。任一侧使用 500 mm 档时，
            // 始终执行接触区间包含核查，反向遍历得出相同结论。
            let fitted_pair = report.paired.is_some()
                && recovered
                    .get(other)
                    .is_none_or(|c| c.observation.source_deviation.is_none());
            let (check, bridge, continuation, retained_domain) = match ordinary {
                Ok((check, bridge)) => (check, bridge, None, None),
                Err(proximity::Rejection::NewOverlap | proximity::Rejection::Unproven)
                    if fitted_pair =>
                {
                    let (check, domain) =
                        proximity::retained_domain([trace.view(), b.view()], &mut remaining)
                            .map_err(|err| {
                                branches.neighbor_error(
                                    [id, other],
                                    [trace, b],
                                    err,
                                    &mut remaining,
                                )
                            })?;
                    (check, None, None, Some(domain))
                }
                Err(proximity::Rejection::NewOverlap | proximity::Rejection::Unproven)
                    if trace.external_interval.is_none() || b.external_interval.is_none() =>
                {
                    let (check, witness) = contacts
                        .check([id, other], &context, &mut remaining)
                        .map_err(|err| {
                            err.neighbor_error([id, other], &context, &branches, &mut remaining)
                        })?;
                    if let Some(w) = &witness {
                        topology.record(
                            id,
                            w.edges.each_ref().map(String::as_str),
                            &[w.meeting],
                            &mut report,
                        )?;
                    }
                    (check, None, witness, None)
                }
                Err(err) => {
                    return Err(branches.neighbor_error(
                        [id, other],
                        [trace, b],
                        err,
                        &mut remaining,
                    ));
                }
            };
            topology.record(id, [id, other], &check.meetings, &mut report)?;
            report.neighbors.insert(
                other.to_owned(),
                NeighborReadback {
                    source_clearance_m: check.source_clearance_m,
                    published_clearance_m: check.published_clearance_m,
                    meetings: check.meetings,
                    bridge,
                    continuation,
                    retained_domain,
                },
            );
        }
        budgets.insert(id.clone(), remaining);
        result.insert(id.clone(), report);
    }
    contacts.finish(&context, &mut result, &mut budgets, |ids| {
        require_mapping_neighbors(ids, &traces, geometry)
    })?;
    // 来自同一机动的普通严格内边也可能在远端改变分流或合流的顺序。
    // 与真实使用方同件读回，固定分支只核对交会，不授予额外路幅资格。
    branches.check(&traces, &mut budgets, &mut topology)?;
    // A 的改变也可能使固定 B 上的 AB 交点越过 BC。固定 B 与固定 C 的
    // 交会只作为排序锚点，不能用它们为 A 的新重叠提供授权。
    for id in topology.interior_lanes(geometry.full_traffic)? {
        if result.contains_key(&id) {
            continue;
        }
        let trace = &traces[id.as_str()];
        let mut remaining = GEOMETRY_BUDGET;
        let end = sorted.partition_point(|(_, b)| b.bounds.x[0] <= trace.bounds.x[1]);
        for &(&other, b) in &sorted[..end] {
            if other == id
                || result.contains_key(other)
                || !trace.bounds.intersects(b.bounds)
                || topology.recorded(&id, other).is_some()
            {
                continue;
            }
            let events =
                proximity::fixed_events(trace.view(), b.view(), &mut remaining).map_err(|err| {
                    mismatch(
                        proximity_fault(err),
                        &id,
                        &format!("fixed event with {other}: {err:?}"),
                    )
                })?;
            for event in events {
                topology.record_station(&id, other, &event);
            }
        }
    }
    topology.finish(&mut budgets)?;
    Ok(result)
}

/// 恢复形状的邻近核对没有通过时的类别。额度用完表示核对没有做完，不是形状不合格。
fn proximity_fault(rejection: proximity::Rejection) -> CheckFault {
    match rejection {
        proximity::Rejection::InvalidGeometry => CheckFault::RecoveredGeometryInvalid,
        proximity::Rejection::Unproven => CheckFault::RecoveredShapeUnproven,
        proximity::Rejection::CreatedContact => CheckFault::RecoveredContactCreated,
        proximity::Rejection::NewOverlap => CheckFault::RecoveredOverlapNew,
        proximity::Rejection::ChangedMeetings => CheckFault::RecoveredMeetingsChanged,
        proximity::Rejection::ChangedCoverage => CheckFault::RecoveredCoverageChanged,
        proximity::Rejection::Budget => CheckFault::RecoveredShapeBudget,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes_consider_both_moving_lanes_and_ignore_unproven_grade_separation() {
        let a = Envelope::new(&[[0., 0., 0.], [20., 0., 0.]], None, 3.2).unwrap();
        for (z, intersects) in [(4., true), (4.2, true), (4.201, false)] {
            let points = [[10., 6., z], [5., 6., z]];
            let b = Envelope::new(&points, None, 3.2).unwrap();
            assert_eq!(a.intersects(&b), intersects);
        }
    }

    #[test]
    fn chord_bounds_skip_distant_bends_and_keep_both_final_chords() {
        let points = [[0., 0., 0.], [100., 0., 0.], [100., 0., 100.]];
        let bend = Envelope::new(&points, None, 3.2).unwrap();
        let middle = Envelope::new(&[[49., 0., 50.], [51., 0., 50.]], None, 3.2).unwrap();
        assert!(bend.bounds.intersects(middle.bounds));
        assert!(!bend.intersects(&middle));
        assert!(!middle.intersects(&bend));

        let welded = Envelope::new(&points, Some([0., 0., 100.]), 3.2).unwrap();
        assert!(welded.intersects(&middle));
        let side = Envelope::new(&[[99., 0., 40.], [101., 0., 40.]], None, 3.2).unwrap();
        assert!(welded.intersects(&side));
    }
}
