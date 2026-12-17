//! 从来源机动身份读取原始与已发布的完整几何链。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_static_contract::{EntityKind, JunctionId, LaneEdgeOrdinal, ManeuverPathOrdinal};
use laneflow_static_network::{LanePoseNetwork, SharedNetworkRevision};

use crate::{
    CheckFault, Error, Result,
    convert::{
        junction::{STUB_WELD_RULE_VERSION, StubWeldDisposition, StubWeldRecord},
        routes::compiled::edge_ordinal,
    },
    output::{
        emit::{
            LUST_NAMESPACE, LaneCuts, SUMO_LANE_WIDTH_METERS, id_key,
            junction_regeneration::JunctionSplice,
        },
        model::{ManeuverPath, SpatialPackage, TrafficPackage},
    },
    sumo::{SUMO_ID_PREFIX, SumoNetwork},
};
use laneflow_static_contract::hypot_rte_f32;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::output::emit) enum EdgeOrigin {
    /// 原车道上的绝对来源区间。非到达布局边界按原切分记录取至毫米。
    Source {
        lane_id: String,
        stations_m: [f64; 2],
    },
    /// 这里只能归因到原机动，不能将曲线内部点冒充原车道站位。
    Regenerated { path_id: String, piece: usize },
}

#[derive(Clone, Debug)]
pub(in crate::output::emit) struct TraceEdge {
    pub(in crate::output::emit) edge_id: String,
    pub(in crate::output::emit) ordinal: Option<LaneEdgeOrdinal>,
    pub(in crate::output::emit) points: Vec<[f64; 3]>,
    /// 来源宽度或发布车道的恒定宽度。
    pub(in crate::output::emit) width_m: f64,
    /// 无路幅行的独立车道使用同次编译的恒定输入宽度。
    pub(in crate::output::emit) width_read_from_lfca: bool,
    pub(in crate::output::emit) origin: EdgeOrigin,
}

#[derive(Debug)]
pub(in crate::output::emit) struct ManeuverTrace {
    pub(in crate::output::emit) owner_id: String,
    pub(in crate::output::emit) entry_lane_id: String,
    pub(in crate::output::emit) exit_lane_id: String,
    pub(in crate::output::emit) source: Vec<TraceEdge>,
    pub(in crate::output::emit) published: Vec<TraceEdge>,
    pub(in crate::output::emit) source_connector: Vec<TraceEdge>,
    pub(in crate::output::emit) published_connector: Vec<TraceEdge>,
    /// 仅供该机动与自己的直接接续比较。第三方仍使用原始连接。
    pub(in crate::output::emit) welded_source_connector: Option<Vec<TraceEdge>>,
}

#[derive(Debug)]
pub(in crate::output::emit) struct ExternalTrace {
    pub(in crate::output::emit) source: TraceEdge,
    pub(in crate::output::emit) published: Vec<TraceEdge>,
    pub(in crate::output::emit) path_ids: BTreeSet<String>,
}

#[derive(Debug)]
pub(in crate::output::emit) struct InteractionTraces {
    pub(in crate::output::emit) maneuvers: BTreeMap<String, ManeuverTrace>,
    pub(in crate::output::emit) externals: BTreeMap<String, ExternalTrace>,
}

struct SourcePath {
    owner_id: String,
    path: ManeuverPath,
    stub: Option<SourceStub>,
}

struct SourceStub {
    id: String,
    authorized_endpoints: Option<[[f64; 3]; 2]>,
}

pub(in crate::output::emit) struct SourceTraceSet {
    lanes: BTreeMap<String, TraceEdge>,
    paths: BTreeMap<String, SourcePath>,
    external_users: BTreeMap<String, BTreeSet<String>>,
}

impl SourceTraceSet {
    /// 裁切前保存实际来源几何和完整机动身份。获准删焊的旧机动取回原始内边。
    pub(in crate::output::emit) fn collect(
        traffic: &TrafficPackage,
        spatial: &SpatialPackage,
        network: &SumoNetwork,
        welds: &[StubWeldRecord],
    ) -> Result<Self> {
        let curves: HashMap<_, _> = spatial
            .edges
            .iter()
            .map(|edge| (edge.traffic_edge_id.as_str(), edge))
            .collect();
        if curves.len() != spatial.edges.len() {
            return Err(CheckFault::TraceBindingInconsistent.because("duplicate source geometry"));
        }
        let mut lanes = BTreeMap::new();
        let mut external_users = BTreeMap::new();
        for lane in &traffic.lane_graph.edges {
            let curve = curves.get(lane.id.as_str()).ok_or_else(|| {
                CheckFault::TraceBindingInconsistent
                    .at([&lane.id], format!("missing source geometry {:?}", lane.id))
            })?;
            let mut points = curve.centerline.points.clone();
            if let Some(endpoint) = curve.source_end_before_weld {
                *points.last_mut().ok_or_else(|| {
                    CheckFault::TraceBindingInconsistent.because("empty pre-weld source edge")
                })? = endpoint;
            }
            let edge = source_edge(lane.id.clone(), points, lane.length, lane.width)?;
            if lanes.insert(lane.id.clone(), edge).is_some() {
                return Err(CheckFault::TraceBindingInconsistent
                    .at([&lane.id], format!("duplicate source lane {:?}", lane.id)));
            }
            if lane.road.is_some() {
                external_users.insert(lane.id.clone(), BTreeSet::new());
            }
        }
        let raw_lanes: HashMap<_, _> = network.lanes.iter().map(|l| (l.id.as_str(), l)).collect();
        let origin = network.location.canonical_origin()?;
        let mut stub_ids = HashMap::new();
        for weld in welds
            .iter()
            .filter(|record| record.disposition == StubWeldDisposition::Welded)
        {
            let id = format!("{SUMO_ID_PREFIX}{}", weld.stub_lane_id);
            let raw = raw_lanes
                .get(weld.stub_lane_id.as_str())
                .filter(|lane| lane.function_internal)
                .ok_or_else(|| {
                    CheckFault::TraceBindingInconsistent
                        .at([&id], format!("missing original welded lane {id:?}"))
                })?;
            let points = raw
                .shape
                .iter()
                .map(|&p| network.location.canonical_point(origin, p))
                .collect::<Result<Vec<_>>>()?;
            let width = raw
                .width
                .map(|value| value.to_f64())
                .transpose()?
                .unwrap_or(SUMO_LANE_WIDTH_METERS);
            let authorized_endpoints = authorized_stub_endpoints(weld, &raw.shape, &points)?;
            let lane = source_edge(id.clone(), points, raw.length.to_f64()?, width)?;
            if lanes.insert(id.clone(), lane).is_some()
                || stub_ids
                    .insert(
                        (weld.entry_lane_id.as_str(), weld.exit_lane_id.as_str()),
                        (
                            weld.junction_id.as_str(),
                            SourceStub {
                                id,
                                authorized_endpoints,
                            },
                        ),
                    )
                    .is_some()
            {
                return Err(
                    CheckFault::TraceBindingInconsistent.because("duplicate legacy weld identity")
                );
            }
        }
        let movement_owners: HashMap<_, _> = traffic
            .movements
            .iter()
            .map(|m| (m.id.as_str(), &m.junction_id))
            .collect();
        let mut paths = BTreeMap::new();
        for path in &traffic.maneuver_paths {
            let owner = movement_owners
                .get(path.movement_id.as_str())
                .ok_or_else(|| {
                    CheckFault::TraceBindingInconsistent.at(
                        [&path.id],
                        format!("missing source owner for {:?}", path.id),
                    )
                })?;
            for lane in [&path.entry_edge_id, &path.exit_edge_id] {
                external_users
                    .get_mut(lane)
                    .ok_or_else(|| {
                        CheckFault::TraceBindingInconsistent
                            .at([&lane], format!("missing source approach {lane:?}"))
                    })?
                    .insert(path.id.clone());
            }
            for id in &path.internal_edge_ids {
                if !lanes.contains_key(id) || external_users.contains_key(id) {
                    return Err(CheckFault::TraceBindingInconsistent
                        .at([&id], format!("invalid source internal edge {id:?}")));
                }
            }
            let stub = match stub_ids.remove(&(
                super::super::bare(&path.entry_edge_id),
                super::super::bare(&path.exit_edge_id),
            )) {
                Some((weld_owner, stub)) => {
                    if super::super::bare(owner) != super::super::bare(weld_owner)
                        || !path.internal_edge_ids.is_empty()
                    {
                        return Err(CheckFault::TraceBindingInconsistent.at(
                            [&path.id],
                            format!(
                                "wrong owner or internal edges for welded source path {:?}",
                                path.id,
                            ),
                        ));
                    }
                    Some(stub)
                }
                None => None,
            };
            if paths
                .insert(
                    path.id.clone(),
                    SourcePath {
                        owner_id: (*owner).clone(),
                        path: path.clone(),
                        stub,
                    },
                )
                .is_some()
            {
                return Err(CheckFault::TraceBindingInconsistent
                    .at([&path.id], format!("duplicate source path {:?}", path.id)));
            }
        }
        if !stub_ids.is_empty() {
            return Err(
                CheckFault::TraceBindingInconsistent.because("legacy weld lost its source path")
            );
        }
        Ok(Self {
            lanes,
            paths,
            external_users,
        })
    }

    /// 以发射路径的精确边链绑定同一已校验修订，再展开原车道的全部到达切片。
    pub(in crate::output::emit) fn read_published(
        &self,
        traffic: &TrafficPackage,
        revision: &SharedNetworkRevision,
        splice: &JunctionSplice,
        cuts: &LaneCuts,
    ) -> Result<InteractionTraces> {
        let poses = revision
            .spatial()
            .and_then(|spatial| spatial.lane_pose())
            .ok_or_else(|| {
                CheckFault::TraceBindingInconsistent.because("missing LFCA lane geometry")
            })?;
        let traffic_view = revision.traffic();
        let mut compiled = HashMap::new();
        for index in 0..traffic_view.entity_counts().count(EntityKind::ManeuverPath) {
            let ordinal = ManeuverPathOrdinal::from_raw(index);
            let path = traffic_view
                .maneuvers()
                .maneuver_path(ordinal)
                .ok_or_else(|| {
                    CheckFault::TraceBindingInconsistent.because("missing LFCA maneuver")
                })?;
            if compiled.insert(path.edges(), path.movement()).is_some() {
                return Err(
                    CheckFault::TraceBindingInconsistent.because("ambiguous LFCA maneuver chain")
                );
            }
        }
        let published_lanes: HashMap<_, _> = traffic
            .lane_graph
            .edges
            .iter()
            .map(|lane| (lane.id.as_str(), lane))
            .collect();
        let mut externals = BTreeMap::new();
        for (id, users) in &self.external_users {
            let source = &self.lanes[id];
            let interval = splice
                .source_parts
                .get(id)
                .map_or_else(|| source_interval(source), |part| [part.from_m, part.to_m]);
            if splice
                .source_parts
                .get(id)
                .is_some_and(|part| part.lane != *id)
            {
                return Err(CheckFault::TraceBindingInconsistent.at(
                    [&id],
                    format!("retained source lane {id:?} changed identity"),
                ));
            }
            let clipped = crop_source(source, interval)?;
            let lane = published_lanes
                .get(id.as_str())
                .filter(|lane| lane.road.is_some())
                .ok_or_else(|| {
                    CheckFault::TraceBindingInconsistent
                        .at([&id], format!("missing published external lane {id:?}"))
                })?;
            let mut published = Vec::new();
            let mut from = interval[0];
            for cut in cuts.lane(id) {
                let to = f64::from(cut.position_mm) / 1_000.0;
                if to <= from || to >= interval[1] {
                    return Err(CheckFault::TraceBindingInconsistent.at(
                        [&id],
                        format!(
                            "source cut {} is outside lane {id:?} interval",
                            cut.position_mm
                        ),
                    ));
                }
                published.push(read_edge(
                    revision,
                    poses,
                    &cut.key,
                    lane.width,
                    source_origin(id, [from, to]),
                )?);
                from = to;
            }
            published.push(read_edge(
                revision,
                poses,
                id,
                lane.width,
                source_origin(id, [from, interval[1]]),
            )?);
            for pair in published.windows(2) {
                let [a, b] = [published_ordinal(&pair[0])?, published_ordinal(&pair[1])?];
                if !traffic_view
                    .successors(a)
                    .is_some_and(|edges| edges.contains(&b))
                {
                    return Err(CheckFault::TraceBindingInconsistent.at(
                        [&id],
                        format!("LFCA lane {id:?} has a missing cut successor"),
                    ));
                }
            }
            externals.insert(
                id.clone(),
                ExternalTrace {
                    source: clipped,
                    published,
                    path_ids: users.clone(),
                },
            );
        }
        let mut maneuvers = BTreeMap::new();
        for path in &traffic.maneuver_paths {
            let original = self.paths.get(&path.id).ok_or_else(|| {
                CheckFault::TraceBindingInconsistent
                    .at([&path.id], format!("unknown emitted path {:?}", path.id))
            })?;
            let src = &original.path;
            if path.movement_id != src.movement_id
                || path.entry_edge_id != src.entry_edge_id
                || path.exit_edge_id != src.exit_edge_id
            {
                return Err(CheckFault::TraceBindingInconsistent.at(
                    [&path.id],
                    format!("emitted path {:?} changed source identity", path.id),
                ));
            }
            let entry = &externals[&src.entry_edge_id].published;
            let exit = &externals[&src.exit_edge_id].published;
            let mut middle = Vec::new();
            let new_connector = splice.connectors.get(&path.id);
            let mut generated_edges = path.internal_edge_ids.as_slice();
            if let Some(connector) = new_connector {
                if let Some(shared_edge) = splice.fork_approaches.get(&src.entry_edge_id) {
                    generated_edges = generated_edges
                        .strip_prefix(std::slice::from_ref(shared_edge))
                        .ok_or_else(|| {
                            CheckFault::TraceBindingInconsistent.at(
                                [&path.id],
                                format!("missing shared approach on {:?}", path.id),
                            )
                        })?;
                    let retained = &externals[&src.entry_edge_id].source;
                    let original_lane = &self.lanes[&src.entry_edge_id];
                    let part = splice
                        .source_parts
                        .get(shared_edge)
                        .filter(|part| {
                            part.lane == src.entry_edge_id
                                && part.from_m == source_interval(retained)[1]
                                && part.to_m > part.from_m
                                && part.to_m <= source_interval(original_lane)[1]
                        })
                        .ok_or_else(|| {
                            CheckFault::TraceBindingInconsistent.at(
                                [&shared_edge],
                                format!("invalid retained approach {shared_edge:?}"),
                            )
                        })?;
                    let lane = published_lanes
                        .get(shared_edge.as_str())
                        .filter(|lane| lane.road.is_none())
                        .ok_or_else(|| {
                            CheckFault::TraceBindingInconsistent.at(
                                [&shared_edge],
                                format!("missing published approach {shared_edge:?}"),
                            )
                        })?;
                    let interval = [part.from_m, part.to_m];
                    let borrowed = read_edge(
                        revision,
                        poses,
                        shared_edge,
                        lane.width,
                        source_origin(&part.lane, interval),
                    )?;
                    let source = crop_source(original_lane, interval)?;
                    let canonical = |point: &[f64; 3]| point.map(|value| f64::from(value as f32));
                    if borrowed.points.first().copied() != source.points.first().map(canonical)
                        || borrowed.points.last().copied() != source.points.last().map(canonical)
                        || borrowed.width_m != original_lane.width_m
                    {
                        return Err(CheckFault::TraceBindingInconsistent.at(
                            [&shared_edge],
                            format!(
                                "retained approach changed endpoint or width on {shared_edge:?}"
                            ),
                        ));
                    }
                    middle.push(borrowed);
                }
                if connector.as_slice() != generated_edges || connector.is_empty() {
                    return Err(CheckFault::TraceBindingInconsistent.at(
                        [&path.id],
                        format!("wrong emitted connector for {:?}", path.id),
                    ));
                }
            } else {
                check_replay(
                    path,
                    src,
                    splice,
                    source_interval(&self.lanes[&src.entry_edge_id])[1],
                )?;
            }
            for (piece, id) in generated_edges.iter().enumerate() {
                let lane = published_lanes
                    .get(id.as_str())
                    .filter(|lane| lane.road.is_none())
                    .ok_or_else(|| {
                        CheckFault::TraceBindingInconsistent
                            .at([&id], format!("missing emitted path edge {id:?}"))
                    })?;
                let origin = if new_connector.is_some() {
                    EdgeOrigin::Regenerated {
                        path_id: path.id.clone(),
                        piece,
                    }
                } else if let Some(part) = splice.source_parts.get(id) {
                    source_origin(&part.lane, [part.from_m, part.to_m])
                } else {
                    self.lanes
                        .get(id)
                        .ok_or_else(|| {
                            CheckFault::TraceBindingInconsistent
                                .at([&id], format!("missing original internal edge {id:?}"))
                        })?
                        .origin
                        .clone()
                };
                middle.push(read_edge(revision, poses, id, lane.width, origin)?);
            }
            let expected = entry
                .last()
                .into_iter()
                .chain(&middle)
                .chain(exit.first())
                .map(published_ordinal)
                .collect::<Result<Vec<_>>>()?;
            let movement = compiled.remove(expected.as_slice()).ok_or_else(|| {
                CheckFault::PublishedChainMissing.at(
                    [&path.id],
                    format!("missing exact LFCA chain for source path {:?}", path.id),
                )
            })?;
            let junction_id = derive_canonical_stable_id_v1(
                EntityKind::Junction,
                LUST_NAMESPACE,
                &id_key(&original.owner_id),
            )
            .map(JunctionId::from_untyped)
            .map_err(|error| {
                CheckFault::TraceBindingInconsistent
                    .because(format!("invalid source junction identity: {error:?}"))
            })?;
            let junction = revision.identity().ordinal(junction_id).ok_or_else(|| {
                CheckFault::TraceBindingInconsistent.at(
                    [&original.owner_id],
                    format!("missing LFCA source junction {:?}", original.owner_id),
                )
            })?;
            if Some(junction) != traffic_view.relations().movement_junction(movement) {
                return Err(CheckFault::TraceBindingInconsistent.at(
                    [&path.id],
                    format!("LFCA path {:?} changed source junction", path.id),
                ));
            }
            let original_middle: Vec<_> = src
                .internal_edge_ids
                .iter()
                .chain(original.stub.iter().map(|stub| &stub.id))
                .map(|id| &self.lanes[id])
                .collect();
            let src_entry = &self.lanes[&src.entry_edge_id];
            let src_exit = &self.lanes[&src.exit_edge_id];
            let entry_cut = source_interval(&externals[&src.entry_edge_id].source)[1];
            let exit_cut = source_interval(&externals[&src.exit_edge_id].source)[0];
            let source = std::iter::once(src_entry)
                .chain(original_middle.iter().copied())
                .chain(std::iter::once(src_exit))
                .cloned()
                .collect();
            let source_connector =
                source_connector(src_entry, entry_cut, original_middle, src_exit, exit_cut)?;
            let welded_source_connector = original
                .stub
                .as_ref()
                .and_then(|stub| welded_connector(&source_connector, stub, src_entry, src_exit));
            let published = entry.iter().chain(&middle).chain(exit).cloned().collect();
            if maneuvers
                .insert(
                    path.id.clone(),
                    ManeuverTrace {
                        owner_id: original.owner_id.clone(),
                        entry_lane_id: src.entry_edge_id.clone(),
                        exit_lane_id: src.exit_edge_id.clone(),
                        source,
                        published,
                        source_connector,
                        published_connector: middle,
                        welded_source_connector,
                    },
                )
                .is_some()
            {
                return Err(CheckFault::TraceBindingInconsistent
                    .at([&path.id], format!("duplicate emitted path {:?}", path.id)));
            }
        }
        if maneuvers.len() != self.paths.len()
            || !compiled.is_empty()
            || splice
                .connectors
                .keys()
                .any(|id| !maneuvers.contains_key(id))
        {
            return Err(CheckFault::TraceBindingInconsistent
                .because("source and LFCA maneuver populations differ"));
        }
        Ok(InteractionTraces {
            maneuvers,
            externals,
        })
    }
}

/// 来源连接：从进口接点到出口接点的来源参考几何。
///
/// 进口车道、各条内部边和出口车道必须首尾重合。Spatial 的接缝合同允许相接的两条
/// 边端点相距至多一个容差，但交会与路幅比较要用一条连续的来源参考：给这段间隙
/// 补线，或者把端点并在一起，都会改动来源的接触基准，原先分离的车道可能被当成
/// 原本就有接触。带非零接缝的机动因此在这里拒绝，间距在容差之内和超出容差分别
/// 报错。
fn source_connector(
    entry: &TraceEdge,
    entry_cut: f64,
    middle: Vec<&TraceEdge>,
    exit: &TraceEdge,
    exit_cut: f64,
) -> Result<Vec<TraceEdge>> {
    let mut before = entry;
    for &after in middle.iter().chain(std::iter::once(&exit)) {
        check_source_seam(before, after)?;
        before = after;
    }
    let mut result = Vec::with_capacity(middle.len() + 2);
    let end = source_interval(entry)[1];
    if entry_cut < end {
        result.push(crop_source(entry, [entry_cut, end])?);
    }
    result.extend(middle.into_iter().cloned());
    if exit_cut > 0.0 {
        result.push(crop_source(exit, [0.0, exit_cut])?);
    }
    Ok(result)
}

fn check_source_seam(before: &TraceEdge, after: &TraceEdge) -> Result<()> {
    let (Some(&end), Some(&start)) = (before.points.last(), after.points.first()) else {
        return Err(CheckFault::TraceBindingInconsistent.at(
            [&before.edge_id, &after.edge_id],
            format!(
                "missing source geometry on {:?} or {:?}",
                before.edge_id, after.edge_id
            ),
        ));
    };
    if end == start {
        return Ok(());
    }
    if seam_gap(end, start) > laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS {
        return Err(CheckFault::ComparisonChainDiscontinuous.at(
            [&after.edge_id],
            format!("discontinuous comparison chain at {:?}", after.edge_id),
        ));
    }
    let gap_mm = libm::hypot(
        libm::hypot(start[0] - end[0], start[1] - end[1]),
        start[2] - end[2],
    ) * 1000.0;
    Err(CheckFault::SourceSeamUnsupported.at(
        [&before.edge_id, &after.edge_id],
        format!(
            "source seam of {gap_mm:.3} mm between {:?} and {:?} is within the join tolerance \
         but is not supported by the interaction comparison",
            before.edge_id, after.edge_id
        ),
    ))
}

/// 相接两条边的端点在规范坐标下的距离，用来区分两种拒绝理由。算术与编译器判断
/// 接缝时相同：坐标先取 `f32`，差和 `hypot` 都在 `f32` 上按 x、y、z 的次序计算，
/// “在容差之内”的说法因此与编译器的结论一致。
fn seam_gap(end: [f64; 3], start: [f64; 3]) -> f32 {
    let [a, b] = [end, start].map(|point| point.map(|x| x as f32));
    hypot_rte_f32(hypot_rte_f32(b[0] - a[0], b[1] - a[1]), b[2] - a[2])
}

pub(super) fn source_connector_for_attachments(
    source: &[TraceEdge],
    entry_station: super::super::junction_regeneration::JunctionStation,
    exit_station: super::super::junction_regeneration::JunctionStation,
) -> Result<Vec<TraceEdge>> {
    use super::super::junction_regeneration::source_station_at;

    let [entry, middle @ .., exit] = source else {
        return Err(
            CheckFault::TraceBindingInconsistent.because("missing original approach or departure")
        );
    };
    let entry_cut = source_station_at(
        &entry.points,
        source_interval(entry)[1],
        entry_station,
        &entry.edge_id,
    )?;
    let exit_cut = source_station_at(
        &exit.points,
        source_interval(exit)[1],
        exit_station,
        &exit.edge_id,
    )?;
    source_connector(entry, entry_cut, middle.iter().collect(), exit, exit_cut)
}

fn authorized_stub_endpoints(
    weld: &StubWeldRecord,
    raw: &[(crate::sumo::ExactDecimal, crate::sumo::ExactDecimal)],
    canonical: &[[f64; 3]],
) -> Result<Option<[[f64; 3]; 2]>> {
    if weld.rule_version != STUB_WELD_RULE_VERSION {
        return Ok(None);
    }
    let (Some(&start), Some(&end)) = (raw.first(), raw.last()) else {
        return Ok(None);
    };
    let to_metres = |(x, y): (crate::sumo::ExactDecimal, crate::sumo::ExactDecimal)| {
        Ok::<_, Error>([x.to_f64()?, y.to_f64()?])
    };
    if to_metres(start)? != weld.entry_end_m || to_metres(end)? != weld.weld_target_m {
        return Ok(None);
    }
    Ok(canonical
        .first()
        .copied()
        .zip(canonical.last().copied())
        .map(|(a, b)| [a, b]))
}

fn welded_connector(
    connector: &[TraceEdge],
    stub: &SourceStub,
    entry: &TraceEdge,
    exit: &TraceEdge,
) -> Option<Vec<TraceEdge>> {
    let [approach_end, exit_start] = stub.authorized_endpoints?;
    // 保留两个已选接点。只有前方仍有正长来源尾段时，才能在该段内
    // 精确重放已许可的端点焊接，而无需挪动与原入口的比较边界。
    let [suffix, via, onwards @ ..] = connector else {
        return None;
    };
    if via.edge_id != stub.id
        || suffix.edge_id != entry.edge_id
        || suffix.points.last() != Some(&approach_end)
        || via.points.first() != Some(&approach_end)
        || via.points.last() != Some(&exit_start)
        || exit.points.first() != Some(&exit_start)
        || onwards
            .first()
            .is_some_and(|part| part.edge_id != exit.edge_id)
        || onwards.len() > 1
    {
        return None;
    }
    let mut prefix = suffix.clone();
    *prefix.points.last_mut()? = exit_start;
    if prefix.points.iter().all(|&point| point == exit_start) {
        return None;
    }
    Some(
        std::iter::once(prefix)
            .chain(onwards.iter().cloned())
            .collect(),
    )
}

fn check_replay(
    emitted: &ManeuverPath,
    source: &ManeuverPath,
    splice: &JunctionSplice,
    entry_length_m: f64,
) -> Result<()> {
    let mut inner = emitted.internal_edge_ids.as_slice();
    let entry = splice.source_parts.get(&source.entry_edge_id);
    let exit = splice.source_parts.get(&source.exit_edge_id);
    if let Some(retained) = entry.filter(|part| part.to_m < entry_length_m) {
        let (id, remaining) = inner.split_first().ok_or_else(|| {
            CheckFault::TraceBindingInconsistent.at(
                [&source.id],
                format!("missing source departure replay for {:?}", source.id),
            )
        })?;
        let valid = splice.source_parts.get(id).is_some_and(|part| {
            part.lane == source.entry_edge_id
                && part.from_m == retained.to_m
                && part.to_m == entry_length_m
        });
        if !valid {
            return Err(CheckFault::TraceBindingInconsistent.at(
                [&source.id],
                format!("wrong source departure replay for {:?}", source.id),
            ));
        }
        inner = remaining;
    }
    if let Some(retained) = exit.filter(|part| part.from_m > 0.0) {
        let (id, remaining) = inner.split_last().ok_or_else(|| {
            CheckFault::TraceBindingInconsistent.at(
                [&source.id],
                format!("missing source arrival replay for {:?}", source.id),
            )
        })?;
        let valid = splice.source_parts.get(id).is_some_and(|part| {
            part.lane == source.exit_edge_id && part.to_m == retained.from_m && part.from_m == 0.0
        });
        if !valid {
            return Err(CheckFault::TraceBindingInconsistent.at(
                [&source.id],
                format!("wrong source arrival replay for {:?}", source.id),
            ));
        }
        inner = remaining;
    }
    if inner != source.internal_edge_ids {
        return Err(CheckFault::TraceBindingInconsistent.at(
            [&source.id],
            format!(
                "emitted path {:?} lost its native internal chain",
                source.id
            ),
        ));
    }
    Ok(())
}

fn source_edge(id: String, points: Vec<[f64; 3]>, length: f64, width_m: f64) -> Result<TraceEdge> {
    if points.len() < 2
        || points.iter().flatten().any(|value| !value.is_finite())
        || !length.is_finite()
        || length <= 0.0
        || !width_m.is_finite()
        || width_m <= 0.0
    {
        return Err(CheckFault::TraceBindingInconsistent
            .at([&id], format!("invalid source trace edge {id:?}")));
    }
    let origin = source_origin(&id, [0.0, length]);
    Ok(TraceEdge {
        edge_id: id,
        ordinal: None,
        points,
        width_m,
        width_read_from_lfca: false,
        origin,
    })
}

fn read_edge(
    revision: &SharedNetworkRevision,
    poses: &LanePoseNetwork,
    id: &str,
    width_m: f64,
    origin: EdgeOrigin,
) -> Result<TraceEdge> {
    if !width_m.is_finite() || width_m <= 0.0 {
        return Err(
            CheckFault::TraceBindingInconsistent.at([&id], format!("invalid emitted width {id:?}"))
        );
    }
    let ordinal = edge_ordinal(revision, id).ok_or_else(|| {
        CheckFault::TraceBindingInconsistent.at([&id], format!("missing LFCA edge {id:?}"))
    })?;
    let geometry = poses.lane_geometry(ordinal).ok_or_else(|| {
        CheckFault::TraceBindingInconsistent.at([&id], format!("missing LFCA geometry for {id:?}"))
    })?;
    let footprint = revision
        .traffic()
        .relations()
        .lane_edge_authoring_lane(ordinal)
        .and_then(|lane| revision.station_mapping().lane_footprint(lane));
    let width_read_from_lfca = footprint.is_some();
    let published_width_m = if let Some(footprint) = footprint {
        let [low, high] = footprint.ends_mm.map(|[left, right]| left.abs_diff(right));
        let published_width = f64::from(low) / 1_000.0;
        if low == 0
            || low != high
            || (published_width - width_m).abs()
                > (2.0 * f64::from(footprint.error_mm) + 1.0) / 1_000.0
        {
            return Err(CheckFault::TraceBindingInconsistent
                .at([&id], format!("unexpected LFCA lane footprint for {id:?}")));
        }
        published_width
    } else {
        width_m
    };
    let points = geometry
        .points()
        .iter()
        .map(|p| [p.x, p.y, p.z].map(f64::from))
        .collect();
    Ok(TraceEdge {
        edge_id: id.to_owned(),
        ordinal: Some(ordinal),
        points,
        width_m: published_width_m,
        width_read_from_lfca,
        origin,
    })
}

fn published_ordinal(edge: &TraceEdge) -> Result<LaneEdgeOrdinal> {
    edge.ordinal.ok_or_else(|| {
        CheckFault::TraceBindingInconsistent.at(
            [&edge.edge_id],
            format!("missing LFCA ordinal for {:?}", edge.edge_id),
        )
    })
}

fn source_origin(id: &str, stations_m: [f64; 2]) -> EdgeOrigin {
    EdgeOrigin::Source {
        lane_id: id.to_owned(),
        stations_m,
    }
}

fn source_interval(source: &TraceEdge) -> [f64; 2] {
    let EdgeOrigin::Source { stations_m, .. } = &source.origin else {
        unreachable!("collected source edge")
    };
    *stations_m
}

fn crop_source(source: &TraceEdge, [low, high]: [f64; 2]) -> Result<TraceEdge> {
    let [_, length] = source_interval(source);
    if !low.is_finite() || !high.is_finite() || low < 0.0 || high <= low || high > length {
        return Err(CheckFault::TraceBindingInconsistent.at(
            [&source.edge_id],
            format!("invalid source interval on {:?}", source.edge_id),
        ));
    }
    if low == 0.0 && high == length {
        return Ok(source.clone());
    }
    let distance =
        |a: [f64; 3], b: [f64; 3]| libm::hypot(libm::hypot(a[0] - b[0], a[1] - b[1]), a[2] - b[2]);
    let total: f64 = source
        .points
        .windows(2)
        .map(|pair| distance(pair[0], pair[1]))
        .sum();
    let wanted = [low, high].map(|position| position / length * total);
    let mut points = Vec::new();
    let mut walked = 0.0;
    for pair in source.points.windows(2) {
        let span = distance(pair[0], pair[1]);
        let next = walked + span;
        let from = wanted[0].max(walked);
        let to = wanted[1].min(next);
        if from < to {
            for station in [from, to] {
                let point = if station == walked {
                    pair[0]
                } else if station == next {
                    pair[1]
                } else {
                    let t = (station - walked) / span;
                    std::array::from_fn(|i| pair[0][i] + (pair[1][i] - pair[0][i]) * t)
                };
                if points.last() != Some(&point) {
                    points.push(point);
                }
            }
        }
        walked = next;
    }
    if points.len() < 2 {
        return Err(CheckFault::TraceBindingInconsistent.at(
            [&source.edge_id],
            format!("empty source interval on {:?}", source.edge_id),
        ));
    }
    Ok(TraceEdge {
        edge_id: source.edge_id.clone(),
        ordinal: None,
        points,
        width_m: source.width_m,
        width_read_from_lfca: false,
        origin: source_origin(&source.edge_id, [low, high]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        convert::{
            arrival::{Arrivals, DestinationRoad},
            routes::compiled::checked_revision_with_spatial,
        },
        output::{
            emit::{
                CompileGeometry, RegeneratedGeometry, compile_network_lfca_inner,
                junction_regeneration::{JunctionReplacement, JunctionStation, splice},
            },
            model::{
                Centerline, Junction, LaneEdge, LaneGraph, Movement, Parking, Signals, SpatialEdge,
                Units,
            },
        },
        sumo::{
            LUST_FRAME_ID,
            net::{Crossing, PassengerAccess},
            parse_sumo_network_xml,
        },
    };
    use laneflow_compiler::GeometryDirectionProfile;
    use laneflow_static_network::SpatialBuildOption;
    use std::collections::HashSet;

    fn lane(id: &str, points: &[[f64; 3]]) -> TraceEdge {
        let length = points
            .windows(2)
            .map(|pair| libm::hypot(pair[1][0] - pair[0][0], pair[1][2] - pair[0][2]))
            .sum();
        source_edge(id.to_owned(), points.to_vec(), length, 3.2).unwrap()
    }

    #[test]
    fn source_connector_rejects_every_nonzero_source_seam() {
        let entry = lane("in", &[[-20.0, 0.0, 0.0], [0.0, 0.0, 0.0]]);
        let exit = lane("out", &[[10.0, 0.0, 0.0], [30.0, 0.0, 0.0]]);
        let internal = |first: f64, last: f64| {
            lane(
                "via",
                &[[first, 0.0, 0.0], [5.0, 0.0, 0.0], [last, 0.0, 0.0]],
            )
        };
        let rejection = |middle: Vec<&TraceEdge>, exit: &TraceEdge| {
            source_connector(&entry, 10.0, middle, exit, 5.0).unwrap_err()
        };
        let kind = |error: &Error| error.check_fault().map(|(fault, _)| fault);
        let unsupported = Some(CheckFault::SourceSeamUnsupported);
        let discontinuous = Some(CheckFault::ComparisonChainDiscontinuous);

        // 端点重合时照常建立，各条边的点列不变。
        let via = internal(0.0, 10.0);
        let edges = source_connector(&entry, 10.0, vec![&via], &exit, 5.0).unwrap();
        assert_eq!(edges.len(), 3);
        assert_eq!(edges[1].points, via.points);

        // 容差内的非零接缝不论出现在哪一处、朝哪个方向，都按不支持拒绝。
        for (first, last) in [(0.001, 10.0), (-0.001, 10.0), (0.0, 9.998), (0.0, 10.002)] {
            let error = rejection(vec![&internal(first, last)], &exit);
            assert_eq!(kind(&error), unsupported, "{first} {last}: {error}");
        }
        let halves = [
            lane("via-a", &[[0.0, 0.0, 0.0], [4.999, 0.0, 0.0]]),
            lane("via-b", &[[5.0, 0.0, 0.0], [10.0, 0.0, 0.0]]),
        ];
        let error = rejection(vec![&halves[0], &halves[1]], &exit);
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::SourceSeamUnsupported, vec!["via-a", "via-b"])),
            "{error}"
        );
        let close = lane("out", &[[0.001, 0.0, 0.0], [20.0, 0.0, 0.0]]);
        assert_eq!(kind(&rejection(Vec::new(), &close)), unsupported);
        // 接点恰在进口末点和出口首点、来源连接里没有进口和出口片段时同样检查。
        let error =
            source_connector(&entry, 20.0, vec![&internal(0.001, 10.0)], &exit, 0.0).unwrap_err();
        assert_eq!(kind(&error), unsupported, "{error}");

        // 进口和出口比内部边横向错开约 3.9 mm：并点会把整条内部边移向邻道，
        // 来源的接触基准随之改变，这里直接拒绝。
        let offset = 0.003_906_25;
        let shifted_entry = lane("in", &[[-10.0, 0.0, offset], [0.0, 0.0, offset]]);
        let shifted_exit = lane("out", &[[20.0, 0.0, offset], [30.0, 0.0, offset]]);
        let straight = lane("via", &[[0.0, 0.0, 0.0], [20.0, 0.0, 0.0]]);
        let error =
            source_connector(&shifted_entry, 5.0, vec![&straight], &shifted_exit, 0.0).unwrap_err();
        assert_eq!(kind(&error), unsupported, "{error}");
        // 报错须给出实际的错开量。
        assert!(error.to_string().contains("3.906 mm"), "{error}");

        // 超出容差的间距按不连续拒绝。
        assert_eq!(
            kind(&rejection(vec![&internal(0.01, 10.0)], &exit)),
            discontinuous
        );

        // 两种理由的分界与编译器一致。两个端点相差 3 mm 和 4 mm 时，f32 上的距离
        // 恰为容差，算作容差之内；后一个端点再远一个 f32 间隔就算不连续。
        let tolerance = laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS;
        let (end, start) = ([-0.033, 0.0, -0.010], [-0.030, 0.0, -0.006]);
        let farther = f64::from(f32::from_bits((start[2] as f32).to_bits() - 1));
        assert_eq!(seam_gap(end, start), tolerance);
        let boundary_entry = lane("in", &[[-20.0, 0.0, end[2]], end]);
        for (first, reason) in [
            (start, unsupported),
            ([start[0], 0.0, farther], discontinuous),
        ] {
            let via = lane("via", &[first, [5.0, 0.0, 0.0], [10.0, 0.0, 0.0]]);
            let error = source_connector(&boundary_entry, 0.0, vec![&via], &exit, 5.0).unwrap_err();
            assert_eq!(kind(&error), reason, "{error}");
        }
    }

    const TURN: &str = "sumo:J:A-to-B::J_1_0.:J_2_0";
    const DIRECT: &str = "sumo:K:C-to-D:direct";
    const REPLAY: &str = "sumo:J:A-to-E:direct";

    fn fixture() -> (
        TrafficPackage,
        SpatialPackage,
        SumoNetwork,
        Vec<StubWeldRecord>,
    ) {
        let lanes = [
            ("sumo:A_0", Some("A"), 0.0, 20.0, 0.0),
            ("sumo::J_1_0", None, 20.0, 25.0, 0.0),
            ("sumo::J_2_0", None, 25.0, 30.0, 0.0),
            ("sumo:B_0", Some("B"), 30.0, 50.0, 0.0),
            ("sumo:C_0", Some("C"), 0.0, 10.0, 10.0),
            ("sumo:D_0", Some("D"), 10.0, 20.0, 10.0),
            ("sumo:E_0", Some("E"), 20.0, 40.0, 0.0),
            ("sumo:U_0", Some("U"), 0.0, 20.0, 20.0),
        ];
        let traffic = TrafficPackage {
            format_version: "0.8",
            units: Units {
                distance: "meter",
                time: "second",
            },
            lane_graph: LaneGraph {
                edges: lanes
                    .iter()
                    .map(|&(id, road, start, end, _)| LaneEdge {
                        id: id.to_owned(),
                        length: end - start,
                        speed_limit: 6.0,
                        road: road.map(str::to_owned),
                        index: 0,
                        width: 3.2,
                        passenger: PassengerAccess {
                            allowed: true,
                            change_left: Crossing::Allowed,
                            change_right: Crossing::Allowed,
                        },
                    })
                    .collect(),
            },
            junctions: ["sumo:J", "sumo:K"]
                .into_iter()
                .map(|id| Junction { id: id.to_owned() })
                .collect(),
            movements: [
                ("sumo:J", "A", "B"),
                ("sumo:K", "C", "D"),
                ("sumo:J", "A", "E"),
            ]
            .into_iter()
            .map(|(owner, entry, exit)| Movement {
                id: format!("{owner}:{entry}-to-{exit}"),
                junction_id: owner.to_owned(),
                from_road_edge_id: entry.to_owned(),
                to_road_edge_id: exit.to_owned(),
            })
            .collect(),
            maneuver_paths: [
                (
                    TURN,
                    "sumo:J:A-to-B",
                    "sumo:A_0",
                    vec!["sumo::J_1_0", "sumo::J_2_0"],
                    "sumo:B_0",
                ),
                (DIRECT, "sumo:K:C-to-D", "sumo:C_0", Vec::new(), "sumo:D_0"),
                (REPLAY, "sumo:J:A-to-E", "sumo:A_0", Vec::new(), "sumo:E_0"),
            ]
            .into_iter()
            .map(|(id, movement, entry, internal, exit)| ManeuverPath {
                id: id.to_owned(),
                movement_id: movement.to_owned(),
                entry_edge_id: entry.to_owned(),
                internal_edge_ids: internal.into_iter().map(str::to_owned).collect(),
                exit_edge_id: exit.to_owned(),
            })
            .collect(),
            vehicle_profiles: Vec::new(),
            signals: Signals {
                stop_lines: Vec::new(),
                maneuver_gates: Vec::new(),
                groups: Vec::new(),
                controllers: Vec::new(),
            },
            parking: Parking {
                areas: Vec::new(),
                spaces: Vec::new(),
            },
            dropped_point_stub_edges: 1,
        };
        let spatial = SpatialPackage {
            format_version: "0.1",
            frame_id: LUST_FRAME_ID.to_owned(),
            edges: lanes
                .iter()
                .map(|&(id, _, start, end, z)| SpatialEdge {
                    traffic_edge_id: id.to_owned(),
                    centerline: Centerline {
                        points: vec![[start, 0.0, z], [end, 0.0, z]],
                    },
                    source_end_before_weld: (id == "sumo:C_0").then_some([9.8, 0.0, 10.0]),
                })
                .collect(),
        };
        let network = parse_sumo_network_xml(r#"<net version="0.27"><location netOffset="0.00,0.00" convBoundary="-100.00,-100.00,100.00,100.00"/>
            <edge id=":K_0" function="internal"><lane id=":K_0_0" index="0" speed="5" length="0.21" shape="9.8,10 9.9,10.01 10,10"/></edge>
        </net>"#).unwrap();
        let weld = StubWeldRecord {
            rule_version: "test",
            disposition: StubWeldDisposition::Welded,
            stub_lane_id: ":K_0_0".to_owned(),
            entry_lane_id: "C_0".to_owned(),
            exit_lane_id: "D_0".to_owned(),
            junction_id: "K".to_owned(),
            entry_end_m: [9.8, 10.0],
            weld_target_m: [10.0, 10.0],
            displacement_m: 0.0,
            span_m: 0.2,
            shape_len_m: 0.21,
            locality_m: 0.21,
            controlled: false,
            shared_traversal_count: 0,
            shared_traversals: Vec::new(),
            blocked_by: None,
            detail: String::new(),
        };
        (traffic, spatial, network, vec![weld])
    }

    #[test]
    fn traces_bind_true_arrival_slices_multi_edge_source_and_raw_weld() {
        let (mut traffic, mut spatial, network, welds) = fixture();
        let source = SourceTraceSet::collect(&traffic, &spatial, &network, &welds).unwrap();
        let wrong_cut_map = SourceTraceSet::collect(&traffic, &spatial, &network, &welds).unwrap();
        let mut internals = HashSet::from(["sumo::J_1_0".to_owned(), "sumo::J_2_0".to_owned()]);
        let original_arrival_geometry = ["sumo:A_0", "sumo:B_0"]
            .into_iter()
            .map(|id| {
                (
                    id.to_owned(),
                    (
                        20.0,
                        spatial
                            .edges
                            .iter()
                            .find(|edge| edge.traffic_edge_id == id)
                            .unwrap()
                            .clone(),
                    ),
                )
            })
            .collect();
        let splice = splice(
            &mut traffic,
            &mut spatial,
            &mut internals,
            vec![JunctionReplacement {
                path_id: TURN.to_owned(),
                entry: JunctionStation {
                    chord: 0,
                    fraction: 0.75,
                },
                exit: JunctionStation {
                    chord: 0,
                    fraction: 0.25,
                },
                points: vec![[15.0, 0.0, 0.0], [25.0, 0.0, 0.0], [35.0, 0.0, 0.0]],
                curves: Vec::new(),
                sweep_surface: None,
            }],
            &BTreeMap::new(),
        )
        .unwrap();
        let arrivals = Arrivals {
            roads: [("A", 5_000, 10_000), ("B", 8_000, 12_000)]
                .into_iter()
                .map(|(road, p, q)| {
                    (
                        road.to_owned(),
                        DestinationRoad {
                            reference_lane: format!("{road}_0"),
                            length_mm: 20_000,
                            vehicles_at: BTreeMap::from([
                                (p, vec!["first".to_owned()]),
                                (q, vec!["second".to_owned()]),
                            ]),
                        },
                    )
                })
                .collect(),
            positions: Vec::new(),
        };
        let (artifact, cuts) = compile_network_lfca_inner(
            &traffic,
            &spatial,
            None,
            &internals,
            &arrivals,
            false,
            CompileGeometry {
                direction: GeometryDirectionProfile::Balanced2Deg,
                requests: None,
                arrival_selection: None,
                regeneration: Some(RegeneratedGeometry {
                    curves: &HashMap::new(),
                    source_parts: &splice.source_parts,
                    original_arrival_geometry: &original_arrival_geometry,
                    yield_policy: None,
                }),
            },
        )
        .unwrap();
        let revision = checked_revision_with_spatial(
            &artifact.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let city = source
            .read_published(&traffic, &revision, &splice, &cuts)
            .unwrap();
        let turn = &city.maneuvers[TURN];
        assert_eq!(turn.owner_id, "sumo:J");
        assert_eq!(turn.entry_lane_id, "sumo:A_0");
        assert_eq!(turn.exit_lane_id, "sumo:B_0");
        assert_eq!(
            turn.source
                .iter()
                .map(|e| e.edge_id.as_str())
                .collect::<Vec<_>>(),
            ["sumo:A_0", "sumo::J_1_0", "sumo::J_2_0", "sumo:B_0"]
        );
        assert_eq!(
            turn.source_connector
                .iter()
                .map(source_interval)
                .collect::<Vec<_>>(),
            [[15.0, 20.0], [0.0, 5.0], [0.0, 5.0], [0.0, 5.0]]
        );
        assert_eq!(
            turn.source_connector.first().unwrap().points[0],
            [15.0, 0.0, 0.0]
        );
        assert_eq!(
            turn.source_connector.last().unwrap().points.last(),
            Some(&[35.0, 0.0, 0.0])
        );
        assert_eq!(turn.published.len(), 7);
        assert_eq!(turn.published_connector.len(), 1);
        assert_eq!(
            city.externals["sumo:B_0"]
                .published
                .iter()
                .map(source_interval)
                .collect::<Vec<_>>(),
            [[5.0, 8.0], [8.0, 12.0], [12.0, 20.0]]
        );
        assert!(city.externals["sumo:U_0"].path_ids.is_empty());
        assert_eq!(
            city.externals["sumo:A_0"].path_ids,
            BTreeSet::from([TURN.to_owned(), REPLAY.to_owned()])
        );
        let replay = &city.maneuvers[REPLAY];
        assert_eq!(replay.source_connector.len(), 1);
        assert_eq!(replay.published_connector.len(), 1);
        assert_eq!(
            replay.source_connector[0].origin,
            source_origin("sumo:A_0", [15.0, 20.0])
        );
        assert_eq!(
            replay.published_connector[0].origin,
            replay.source_connector[0].origin
        );
        assert_eq!(replay.published_connector[0].width_m, 3.2);
        assert!(!turn.published[0].width_read_from_lfca);
        assert_eq!(
            city.externals["sumo:B_0"].path_ids,
            BTreeSet::from([TURN.to_owned()])
        );
        let direct = &city.maneuvers[DIRECT];
        assert_eq!(direct.source[0].points.last(), Some(&[9.8, 0.0, 10.0]));
        assert_eq!(direct.source_connector[0].edge_id, "sumo::K_0_0");
        assert_eq!(direct.source_connector[0].points[1], [9.9, 0.0, 10.01]);
        assert!(direct.published_connector.is_empty());
        let error = wrong_cut_map
            .read_published(&traffic, &revision, &splice, &LaneCuts::default())
            .unwrap_err();
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::PublishedChainMissing),
            "{error}"
        );
    }
}
