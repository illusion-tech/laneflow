//! 在共享出入口上接合已核验的机动曲线，并保留未替换机动的来源延续。

use crate::ModelFault;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::{
    edge_key,
    junction_conflict_readback::Conflicts,
    junction_exclusions::{ProtectedPairs, SignalOrder, plan_exclusions},
    junction_interactions,
    junction_yield::{ConflictRelation, JunctionConflict, YieldPolicy},
};

use crate::{
    Error, Result,
    convert::{
        arrival::Arrivals,
        junction::{
            RequestBindings,
            requests::{SourceContinuationEvidence, SourceRequestEvidence},
        },
        signals::SignalArmAuthority,
    },
    output::{
        digest::hex_sha256,
        geom::junction_curve::ConnectionShape,
        model::{
            Centerline, LaneEdge, ManeuverGate, ManeuverPath, SignalControl, Signals, SpatialEdge,
            SpatialPackage, StopLine, TrafficPackage,
        },
        report::{
            ConnectionRecord, DesignCurveCheck, Excursion, InteriorGate, RegeneratedManeuver,
            RemovedSourceYield, StopLineWait, VehicleRecord, VehicleSweep,
        },
        source_shape::measure_regenerated,
    },
};

mod phase_evidence;
mod source_yield;
mod windows;

pub(crate) use super::junction_yield::GapParameters;
use phase_evidence::EntryYield;
pub(super) use phase_evidence::SignalAdmission;
pub(crate) use windows::SourceWindowBaseline;

/// 一对机动的接触证明的工作额度。
const CONTACT_WORK: usize = 4_000_000;

/// 为避开停止线之前的接触，停止线最多后移的距离。
pub(crate) const MAX_SETBACK_MM: u32 = 3_000;

/// 后移停止线时比估算多留的距离，合计仍不超过 [`MAX_SETBACK_MM`]。连接随停止线重选，发布坐标的
/// 舍入也会使接触位置略变。
const SETBACK_MARGIN_MM: u32 = 10;

type Point = [f64; 3];
type SourceSweepSurface = [Vec<[f64; 2]>; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct JunctionStation {
    pub chord: usize,
    pub fraction: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct JunctionReplacement {
    pub path_id: String,
    pub entry: JunctionStation,
    pub exit: JunctionStation,
    pub points: Vec<Point>,
    /// 生成该点列的连续设计曲线的控制点。未知时为空，逐车型的连续检查记为未证。
    pub curves: Vec<[Point; 6]>,
    /// 高速公路出入口的渐变段，适用 80 m 的长度目标。
    pub motorway_taper: bool,
    /// 为避开停止线之前的接触，入口车道的停止线从照常选取的位置后移的距离。
    pub stop_setback_mm: Option<u32>,
    pub sweep_surface: Option<SourceSweepSurface>,
}

#[derive(Debug, Default)]
pub(crate) struct JunctionSplice {
    pub connectors: BTreeMap<String, Vec<String>>,
    pub source_parts: BTreeMap<String, SourcePart>,
}

#[derive(Debug)]
pub(crate) struct SourcePart {
    pub lane: String,
    pub from_m: f64,
    pub to_m: f64,
}

#[derive(Default)]
struct Joins {
    departing: Option<JunctionStation>,
    arriving: Option<JunctionStation>,
}

struct Replay {
    departure: Option<String>,
    arrival: Option<String>,
}

/// 切开共享外车道后接合新机动。通过旧端点的使用方复用独立的原始延续，
/// 以免把从车道断面派生的片段误作为路口内部边。
pub(crate) fn splice(
    traffic: &mut TrafficPackage,
    spatial: &mut SpatialPackage,
    internal: &mut HashSet<String>,
    replacements: Vec<JunctionReplacement>,
    replaced: &BTreeMap<String, ReplacedManeuver>,
) -> Result<JunctionSplice> {
    let mut joins = BTreeMap::<String, Joins>::new();
    let mut planned = BTreeMap::new();
    {
        let paths: HashMap<_, _> = traffic
            .maneuver_paths
            .iter()
            .map(|path| (path.id.as_str(), path))
            .collect();
        for replacement in replacements {
            let path = paths.get(replacement.path_id.as_str()).ok_or_else(|| {
                invalid(
                    ModelFault::ReplacementWithoutManeuver,
                    &replacement.path_id,
                    "unknown maneuver",
                )
            })?;
            assign_join(
                &mut joins
                    .entry(path.entry_edge_id.clone())
                    .or_default()
                    .departing,
                replacement.entry,
                &path.entry_edge_id,
            )?;
            assign_join(
                &mut joins.entry(path.exit_edge_id.clone()).or_default().arriving,
                replacement.exit,
                &path.exit_edge_id,
            )?;
            if planned.insert(path.id.clone(), replacement).is_some() {
                return Err(invalid(
                    ModelFault::ReplacementDuplicate,
                    &path.id,
                    "duplicate replacement",
                ));
            }
        }
    }

    let mut keys: HashSet<_> = traffic
        .lane_graph
        .edges
        .iter()
        .map(|edge| edge_key(&edge.id))
        .collect();
    let lane_indices: HashMap<_, _> = traffic
        .lane_graph
        .edges
        .iter()
        .enumerate()
        .map(|(index, edge)| (edge.id.clone(), index))
        .collect();
    let spatial_indices: HashMap<_, _> = spatial
        .edges
        .iter()
        .enumerate()
        .map(|(index, edge)| (edge.traffic_edge_id.clone(), index))
        .collect();
    let mut outcome = JunctionSplice::default();
    let mut replays = BTreeMap::new();

    let mut needs_departure = HashSet::new();
    let mut needs_arrival = HashSet::new();
    for path in &traffic.maneuver_paths {
        if !planned.contains_key(&path.id) {
            needs_departure.insert(path.entry_edge_id.clone());
            needs_arrival.insert(path.exit_edge_id.clone());
        }
    }

    for (id, joins) in joins {
        let lane_index = index(&lane_indices, &id)?;
        let spatial_index = index(&spatial_indices, &id)?;
        let source = traffic.lane_graph.edges[lane_index].clone();
        if source.road.is_none() {
            return Err(invalid(
                ModelFault::AttachmentInvalid,
                &id,
                "attachment lane is not external",
            ));
        }
        let points = &spatial.edges[spatial_index].centerline.points;
        let first = JunctionStation {
            chord: 0,
            fraction: 0.0,
        };
        let last = JunctionStation {
            chord: points.len().checked_sub(2).ok_or_else(|| {
                invalid(
                    ModelFault::AttachmentInvalid,
                    &id,
                    "external lane has no chord",
                )
            })?,
            fraction: 1.0,
        };
        let before = locate(points, joins.arriving.unwrap_or(first), &id)?;
        let after = locate(points, joins.departing.unwrap_or(last), &id)?;
        if before.along >= after.along {
            return Err(invalid(
                ModelFault::AttachmentInvalid,
                &id,
                "arrival and departure attachments overlap",
            ));
        }
        let total = arclength(points);
        if !total.is_finite() || total <= 0.0 {
            return Err(invalid(
                ModelFault::AttachmentInvalid,
                &id,
                "invalid source length",
            ));
        }
        let scaled = |distance: f64| distance / total * source.length;
        let prefix_cut = before.along > 0.0;
        let suffix_cut = after.along < total;
        let mut replay = Replay {
            departure: None,
            arrival: None,
        };
        if prefix_cut || suffix_cut {
            if suffix_cut
                && traffic
                    .signals
                    .stop_lines
                    .iter()
                    .any(|stop| stop.edge_id == id)
            {
                return Err(invalid(
                    ModelFault::StopLineWouldMove,
                    &id,
                    "moved departure would move a source signal stop line",
                ));
            }
            outcome.source_parts.insert(
                id.clone(),
                SourcePart {
                    lane: id.clone(),
                    from_m: scaled(before.along),
                    to_m: scaled(after.along),
                },
            );
            let original_first = locate(points, first, &id)?;
            let original_last = locate(points, last, &id)?;
            let enter_points = (prefix_cut && needs_arrival.contains(&id))
                .then(|| cut_polyline(points, original_first, before));
            let leave_points = (suffix_cut && needs_departure.contains(&id))
                .then(|| cut_polyline(points, after, original_last));
            let kept = cut_polyline(points, before, after);
            traffic.lane_graph.edges[lane_index].length =
                scaled(after.along) - scaled(before.along);
            let centerline = &mut spatial.edges[spatial_index];
            centerline.centerline.points = kept;
            if suffix_cut {
                centerline.source_end_before_weld = None;
            }
            for (role, retained, from, to, replay_key) in [
                (
                    "before",
                    enter_points,
                    0.0,
                    scaled(before.along),
                    &mut replay.arrival,
                ),
                (
                    "after",
                    leave_points,
                    scaled(after.along),
                    source.length,
                    &mut replay.departure,
                ),
            ] {
                if let Some(part) = retained {
                    let name = fragment_id(role, &id);
                    append_fragment(traffic, spatial, internal, &mut keys, &source, &name, part)?;
                    outcome.source_parts.insert(
                        name.clone(),
                        SourcePart {
                            lane: id.clone(),
                            from_m: from,
                            to_m: to,
                        },
                    );
                    *replay_key = Some(name);
                }
            }
        }
        replays.insert(id, replay);
    }

    let mut retired = HashSet::new();
    for i in 0..traffic.maneuver_paths.len() {
        let path = &traffic.maneuver_paths[i];
        if let Some(replacement) = planned.remove(&path.id) {
            let path_id = path.id.clone();
            let entry = &traffic.lane_graph.edges[index(&lane_indices, &path.entry_edge_id)?];
            let exit = &traffic.lane_graph.edges[index(&lane_indices, &path.exit_edge_id)?];
            let mut attributes = entry.clone();
            // 连接限速取进出车道与来源内部车道的最小值，再按连接转得最急处降低，与车型无关。
            attributes.speed_limit = attributes.speed_limit.min(exit.speed_limit);
            attributes.width = attributes.width.min(exit.width);
            attributes.passenger.allowed &= exit.passenger.allowed;
            for original in &path.internal_edge_ids {
                let edge = &traffic.lane_graph.edges[index(&lane_indices, original)?];
                attributes.speed_limit = attributes.speed_limit.min(edge.speed_limit);
                attributes.passenger.allowed &= edge.passenger.allowed;
            }
            let shape = &(replaced.get(&path_id))
                .ok_or_else(|| {
                    invalid(
                        ModelFault::RegenerationPlanInconsistent,
                        &path_id,
                        "missing connection shape",
                    )
                })?
                .shape;
            attributes.speed_limit = shape.limit_speed(attributes.speed_limit);
            check_seams(spatial, &spatial_indices, path, &replacement.points)?;
            retired.extend(path.internal_edge_ids.iter().cloned());
            let name = fragment_id("turn", &path_id);
            append_fragment(
                traffic,
                spatial,
                internal,
                &mut keys,
                &attributes,
                &name,
                replacement.points,
            )?;
            traffic.maneuver_paths[i].internal_edge_ids = vec![name.clone()];
            outcome.connectors.insert(path_id, vec![name]);
        } else {
            let path = &mut traffic.maneuver_paths[i];
            if let Some(id) = replays
                .get(&path.entry_edge_id)
                .and_then(|replay| replay.departure.as_ref())
            {
                path.internal_edge_ids.insert(0, id.clone());
            }
            if let Some(id) = replays
                .get(&path.exit_edge_id)
                .and_then(|replay| replay.arrival.as_ref())
            {
                path.internal_edge_ids.push(id.clone());
            }
        }
    }
    let used: HashSet<_> = traffic
        .maneuver_paths
        .iter()
        .flat_map(|path| path.internal_edge_ids.iter())
        .collect();
    retired.retain(|id| !used.contains(id));
    traffic
        .lane_graph
        .edges
        .retain(|edge| !retired.contains(&edge.id));
    spatial
        .edges
        .retain(|edge| !retired.contains(&edge.traffic_edge_id));
    internal.retain(|id| !retired.contains(id));
    Ok(outcome)
}

/// 把连接在规范点 `index` 处切成两段，`points` 留下前段，返回后段。
fn split_points(id: &str, points: &mut Vec<Point>, index: usize) -> Result<Vec<Point>> {
    if !(1..points.len().saturating_sub(1)).contains(&index) {
        return Err(invalid(
            ModelFault::AttachmentInvalid,
            id,
            "gate must be at an interior connector point",
        ));
    }
    // 复用已核验弦端。编译与读回检查两个片段的全部规范点。
    let tail = points.split_off(index);
    points.push(tail[0]);
    Ok(tail)
}

fn assign_join(
    slot: &mut Option<JunctionStation>,
    station: JunctionStation,
    id: &str,
) -> Result<()> {
    if slot.is_some_and(|existing| existing != station) {
        return Err(invalid(
            ModelFault::AttachmentInvalid,
            id,
            "maneuvers chose different attachments on a shared lane",
        ));
    }
    *slot = Some(station);
    Ok(())
}

fn fragment_id(role: &str, source: &str) -> String {
    // 为由车道键派生的准入规则键留出前缀空间。发射前检查键冲突。
    let digest = hex_sha256(source.as_bytes());
    format!("regen-{role}-{}", &digest[..32])
}

fn index(indices: &HashMap<String, usize>, id: &str) -> Result<usize> {
    indices
        .get(id)
        .copied()
        .ok_or_else(|| invalid(ModelFault::RegenerationPlanInconsistent, id, "missing lane"))
}

fn append_fragment(
    traffic: &mut TrafficPackage,
    spatial: &mut SpatialPackage,
    internal: &mut HashSet<String>,
    keys: &mut HashSet<String>,
    attributes: &LaneEdge,
    id: &str,
    points: Vec<Point>,
) -> Result<()> {
    let length = arclength(&points);
    if points.len() < 2 || !length.is_finite() || length <= 0.0 {
        return Err(invalid(
            ModelFault::AttachmentInvalid,
            id,
            "invalid connector geometry",
        ));
    }
    if !keys.insert(edge_key(id)) {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            id,
            "generated lane identity collides with an existing lane",
        ));
    }
    let mut edge = attributes.clone();
    edge.id = id.to_owned();
    edge.length = length;
    edge.road = None;
    edge.index = 0;
    traffic.lane_graph.edges.push(edge);
    spatial.edges.push(SpatialEdge {
        traffic_edge_id: id.to_owned(),
        centerline: Centerline { points },
        source_end_before_weld: None,
    });
    internal.insert(id.to_owned());
    Ok(())
}

#[derive(Clone, Copy)]
struct Located {
    after: usize,
    point: Point,
    along: f64,
}

fn locate(points: &[Point], station: JunctionStation, id: &str) -> Result<Located> {
    let after = station
        .chord
        .checked_add(1)
        .filter(|&i| i < points.len())
        .ok_or_else(|| {
            invalid(
                ModelFault::AttachmentInvalid,
                id,
                "attachment chord is out of range",
            )
        })?;
    if !(0.0..=1.0).contains(&station.fraction) {
        return Err(invalid(
            ModelFault::AttachmentInvalid,
            id,
            "attachment fraction is out of range",
        ));
    }
    let a = points[after - 1];
    let b = points[after];
    let point = match station.fraction {
        0.0 => a,
        1.0 => b,
        t => std::array::from_fn(|i| a[i] + t * (b[i] - a[i])),
    };
    let along = arclength(&points[..after]) + station.fraction * chord(a, b);
    Ok(Located {
        after,
        point,
        along,
    })
}

/// 两端裁切重叠时提供实际弧长和来源总弧长，使用与接合相同的定位。
///
/// # Errors
/// 任一接点无法定位时拒绝。
pub(crate) fn overlapping_attachments(
    points: &[Point],
    arrival: JunctionStation,
    departure: JunctionStation,
    id: &str,
) -> Result<Option<([f64; 2], f64)>> {
    let before = locate(points, arrival, id)?.along;
    let after = locate(points, departure, id)?.along;
    Ok((before >= after).then(|| ([before, after], arclength(points))))
}

fn cut_polyline(points: &[Point], start: Located, end: Located) -> Vec<Point> {
    let mut cut = vec![start.point];
    if start.after < end.after {
        cut.extend_from_slice(&points[start.after..end.after]);
    }
    cut.push(end.point);
    cut.dedup();
    cut
}

fn arclength(points: &[Point]) -> f64 {
    points.windows(2).map(|p| chord(p[0], p[1])).sum()
}

fn chord(a: Point, b: Point) -> f64 {
    (0..3)
        .map(|i| a[i] - b[i])
        .map(|d| d * d)
        .sum::<f64>()
        .sqrt()
}

fn check_seams(
    spatial: &SpatialPackage,
    indices: &HashMap<String, usize>,
    path: &ManeuverPath,
    points: &[Point],
) -> Result<()> {
    let entry = &spatial.edges[index(indices, &path.entry_edge_id)?];
    let exit = &spatial.edges[index(indices, &path.exit_edge_id)?];
    let same = |a: Option<&Point>, b: Option<&Point>| {
        a.zip(b)
            .is_some_and(|(a, b)| a.map(|x| x as f32) == b.map(|x| x as f32))
    };
    if !same(entry.centerline.points.last(), points.first())
        || !same(exit.centerline.points.first(), points.last())
    {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            &path.id,
            "replacement does not meet its canonical attachments",
        ));
    }
    Ok(())
}

fn invalid(fault: ModelFault, id: &str, reason: &str) -> Error {
    fault.at([id], format!("junction regeneration {id:?}: {reason}"))
}

pub(crate) struct JunctionTrial<'a> {
    pub junctions: &'a [&'a str],
    pub replacements: Vec<JunctionReplacement>,
    pub gate_points: BTreeMap<String, usize>,
    pub yield_policy: Option<GapParameters<'a>>,
    pub yield_pairs: Vec<(String, String)>,
    /// 现有有向来源义务的两侧准入门。未指定时沿用单门选择。
    pub yield_gate_transitions: BTreeMap<(String, String), [u32; 2]>,
    /// 局部试编显式提供的占用对。整网须先绑定来源阶段和目标内边。
    pub occupancy_pairs: Vec<[(String, u32); 2]>,
    #[cfg(test)]
    pub excluded_paths: std::collections::BTreeSet<String>,
    #[cfg(test)]
    pub continuation_paths: std::collections::BTreeSet<String>,
}

/// 来源控制检查是否执行。
///
/// 交付制品的转换始终执行。逐来源组核查可以跳过，用来在来源控制尚不能表达时查看
/// 几何、交会与读回的结果；跳过后得到的制品不绑定让行，不能交付。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourceControls {
    #[default]
    Enforced,
    /// 不核对相位准入、请求矩阵、内部续行和让行。信号绑定的范围仍然核对。
    SkippedForAssessment,
}

#[derive(Clone, Copy)]
pub(crate) struct JunctionTrialSource<'a> {
    pub arrivals: &'a Arrivals,
    pub phase_authority: &'a [SignalArmAuthority],
    pub pinned_layout: bool,
    pub source_controls: SourceControls,
}

impl JunctionTrial<'_> {
    pub(crate) fn includes_junction(&self, id: &str) -> bool {
        self.junctions.contains(&id)
    }

    /// 联合编译所选来源路口的机动和使用方，保留可表达的源灯控。
    pub(crate) fn compile(
        self,
        traffic: &mut TrafficPackage,
        spatial: &mut SpatialPackage,
        internal: &mut HashSet<String>,
        source: JunctionTrialSource<'_>,
        direction: laneflow_compiler::GeometryDirectionProfile,
    ) -> Result<(super::TopologyArtifacts, super::LaneCuts, JunctionSplice)> {
        let junction = self.junctions.first().copied().ok_or_else(|| {
            invalid(
                ModelFault::TrialScopeInvalid,
                "scope",
                "no source junction selected",
            )
        })?;
        if let Some(&unknown) = self.junctions.iter().find(|&&id| {
            !traffic
                .movements
                .iter()
                .any(|movement| movement.junction_id == id)
        }) {
            return Err(invalid(
                ModelFault::TrialScopeInvalid,
                unknown,
                "unknown junction or no source maneuvers",
            ));
        }
        let moves: HashSet<_> = traffic
            .movements
            .iter()
            .filter(|movement| self.includes_junction(&movement.junction_id))
            .map(|movement| movement.id.as_str())
            .collect();
        #[cfg(test)]
        let retained_movements = {
            let exits: HashSet<_> = traffic
                .maneuver_paths
                .iter()
                .filter(|path| {
                    moves.contains(path.movement_id.as_str())
                        && !self.excluded_paths.contains(&path.id)
                })
                .map(|path| path.exit_edge_id.as_str())
                .collect();
            let mut ids = HashSet::new();
            for id in &self.continuation_paths {
                let path = traffic
                    .maneuver_paths
                    .iter()
                    .find(|path| path.id == *id)
                    .ok_or_else(|| {
                        invalid(
                            ModelFault::TrialScopeInvalid,
                            id,
                            "unknown source continuation",
                        )
                    })?;
                if !exits.contains(path.entry_edge_id.as_str()) || self.excluded_paths.contains(id)
                {
                    return Err(invalid(
                        ModelFault::TrialScopeInvalid,
                        id,
                        "continuation does not follow an admitted source exit",
                    ));
                }
                ids.insert(id.as_str());
            }
            ids
        };
        traffic.maneuver_paths.retain(|path| {
            #[cfg(test)]
            if retained_movements.contains(path.id.as_str()) {
                return true;
            }
            moves.contains(path.movement_id.as_str())
        });
        #[cfg(test)]
        traffic
            .maneuver_paths
            .retain(|path| !self.excluded_paths.contains(&path.id));
        if traffic.maneuver_paths.is_empty() {
            return Err(invalid(
                ModelFault::TrialScopeInvalid,
                junction,
                "no maneuver in selected junctions",
            ));
        }
        let used_movements: HashSet<_> = traffic
            .maneuver_paths
            .iter()
            .map(|path| path.movement_id.as_str())
            .collect();
        traffic
            .movements
            .retain(|movement| used_movements.contains(movement.id.as_str()));
        let retained_owners: HashSet<_> = traffic
            .movements
            .iter()
            .map(|movement| movement.junction_id.as_str())
            .collect();
        traffic
            .junctions
            .retain(|junction| retained_owners.contains(junction.id.as_str()));
        let paths: HashSet<_> = traffic
            .maneuver_paths
            .iter()
            .map(|path| path.id.as_str())
            .collect();
        let lanes: HashSet<_> = traffic
            .maneuver_paths
            .iter()
            .flat_map(|path| {
                std::iter::once(path.entry_edge_id.as_str())
                    .chain(path.internal_edge_ids.iter().map(String::as_str))
                    .chain(std::iter::once(path.exit_edge_id.as_str()))
            })
            .collect();
        retain_source_signals(&mut traffic.signals, &paths, source.phase_authority)?;
        traffic
            .lane_graph
            .edges
            .retain(|edge| lanes.contains(edge.id.as_str()));
        spatial
            .edges
            .retain(|edge| lanes.contains(edge.traffic_edge_id.as_str()));
        internal.retain(|edge| lanes.contains(edge.as_str()));

        if !cfg!(test)
            && let Some(plan) = self
                .replacements
                .iter()
                .find(|plan| plan.sweep_surface.is_none())
        {
            return Err(invalid(
                ModelFault::SweepSurfaceMissing,
                &plan.path_id,
                "missing source surface for published sweep",
            ));
        }
        compile_regenerated(
            RegenerationPlan {
                scope: RegenerationScope::Trial(junction),
                replacements: self.replacements,
                gate_points: self.gate_points,
                yield_policy: self.yield_policy,
                yield_pairs: self.yield_pairs,
                yield_gate_transitions: self.yield_gate_transitions,
                occupancy_pairs: self.occupancy_pairs,
                requests: None,
            },
            traffic,
            spatial,
            internal,
            source,
            direction,
        )
    }
}

pub(crate) struct FullJunctionRegeneration {
    pub replacements: Vec<JunctionReplacement>,
    /// 来源让行采用的间隙接受参数。
    pub gap: Option<GapParameters<'static>>,
}

pub(crate) struct FullJunctionSource<'a> {
    pub trial_source: JunctionTrialSource<'a>,
    pub network: &'a crate::sumo::SumoNetwork,
    pub welds: &'a [crate::convert::junction::StubWeldRecord],
    pub requests: (&'a RequestBindings, bool),
    pub window_baseline: &'a SourceWindowBaseline<'a>,
    /// 读回发现须重选连接的情况时，记在这里。
    pub findings: &'a mut ReadbackFindings,
}

/// 读回制品时才能发现、重选连接时须顾及的情况。车道都用在制品中的标识。
#[derive(Default)]
pub(crate) struct ReadbackFindings {
    /// 有连接新靠近的外部车道，和它们在制品中的中心线。选连接时这些车道还没有发射，只能按
    /// 来源折线预估；重选时按这里的中心线核对。
    near_lanes: BTreeMap<String, Vec<Point>>,
    /// 停止线之前就可能接触的入口车道，和停止线须从照常选取的位置后移的距离，单位毫米。
    setbacks: BTreeMap<String, u32>,
    /// 本轮使停止线后移的拒绝。本轮报告的那一条不在其中。
    setback_causes: Vec<crate::Error>,
    /// 直行按道路限速定目标半径时不能转换、改为都按转弯的目标半径规划的路口。
    turn_target_junctions: BTreeSet<String>,
}

impl ReadbackFindings {
    /// 从头选连接，`junctions` 中的路口都按转弯的目标半径规划。
    pub(crate) fn with_turn_targets(junctions: BTreeSet<String>) -> Self {
        Self {
            turn_target_junctions: junctions,
            ..Self::default()
        }
    }

    pub(crate) fn turn_target_junctions(&self) -> &BTreeSet<String> {
        &self.turn_target_junctions
    }

    pub(crate) fn near_lanes(&self) -> usize {
        self.near_lanes.len()
    }

    pub(crate) fn near_lane(&self, lane_id: &str) -> Option<&[Point]> {
        self.near_lanes.get(lane_id).map(Vec::as_slice)
    }

    pub(crate) fn setbacks(&self) -> &BTreeMap<String, u32> {
        &self.setbacks
    }

    pub(crate) fn take_setback_causes(&mut self) -> Vec<crate::Error> {
        std::mem::take(&mut self.setback_causes)
    }

    /// 按各机动估算的距离再后移入口车道的停止线。`current` 是本轮连接已经后移的距离。
    fn set_back(
        &mut self,
        contacts: StopLineContacts,
        paths: &[ManeuverPath],
        current: &HashMap<String, u32>,
    ) {
        self.setback_causes = contacts.causes.into_values().collect();
        for path in paths {
            let Some(&more) = contacts.setbacks.get(&path.id) else {
                continue;
            };
            let more = u32::try_from(more).unwrap_or(u32::MAX);
            let total = (current.get(&path.id).copied().unwrap_or(0))
                .saturating_add(more)
                .saturating_add(SETBACK_MARGIN_MM)
                .min(MAX_SETBACK_MM);
            let lane = &path.entry_edge_id;
            let setback = self.setbacks.entry(lane.clone()).or_default();
            *setback = total.max(*setback);
            // 停止线后移以后，这条车道在制品中的中心线随之变短。
            self.near_lanes.remove(lane);
        }
    }
}

/// 停止线之前就可能发生、后移停止线可以避开的接触。
#[derive(Default)]
struct StopLineContacts {
    /// 各机动的停止线还须后移的距离，单位毫米。
    setbacks: BTreeMap<String, u64>,
    /// 各路口最先发现的一处。
    causes: BTreeMap<String, crate::Error>,
}

enum RegenerationScope<'a> {
    Trial(&'a str),
    FullNetwork {
        traces: &'a junction_interactions::SourceTraceSet,
        /// 来源已给出先后的机动对。
        protected: ProtectedPairs,
        requests: &'a RequestBindings,
        /// 各机动的来源内部等候点到来源入口车道末端的距离，单位毫米。
        waiting_points: BTreeMap<String, u32>,
        window_baseline: &'a SourceWindowBaseline<'a>,
        findings: &'a mut ReadbackFindings,
    },
}

impl RegenerationScope<'_> {
    fn label(&self) -> &str {
        match self {
            Self::Trial(id) => id,
            Self::FullNetwork { .. } => "full network",
        }
    }
}

struct RegenerationPlan<'a> {
    scope: RegenerationScope<'a>,
    replacements: Vec<JunctionReplacement>,
    gate_points: BTreeMap<String, usize>,
    yield_policy: Option<GapParameters<'a>>,
    yield_pairs: Vec<(String, String)>,
    yield_gate_transitions: BTreeMap<(String, String), [u32; 2]>,
    occupancy_pairs: Vec<[(String, u32); 2]>,
    requests: Option<(&'a RequestBindings, bool)>,
}

/// 来源控制检查的一处发现交给它处理：返回错误就在这一处停止，返回 `Ok` 则继续检查。
pub(crate) type SourceFindings<'f> = dyn FnMut(Error) -> Result<()> + 'f;

/// 在第一处发现停止。交付流程使用。
fn stop_at_first(error: Error) -> Result<()> {
    Err(error)
}

/// 整网前检在生成前、发射前使用同一份完整来源控制证据。
pub(crate) fn qualify_full_network_source(
    maneuver_paths: &[ManeuverPath],
    signals: &Signals,
    phase_authority: &[SignalArmAuthority],
    requests: &RequestBindings,
    controls: SourceControls,
) -> Result<Vec<(String, String)>> {
    examine_full_network_source(
        maneuver_paths,
        signals,
        phase_authority,
        requests,
        controls,
        &mut stop_at_first,
    )
}

/// 不在第一处停止的来源控制检查结果。
pub(crate) struct SourceControlSurvey {
    /// 来源让行的成对义务：让行的机动和被让的机动。
    pub yields: Vec<(String, String)>,
    /// 全部发现，按检查的顺序排列。每项带着拒绝类别和所涉的机动。
    pub findings: Vec<Error>,
}

/// 与 [`qualify_full_network_source`] 做同样的检查，但不在第一处停止：逐条机动的发现
/// 全部收齐，连同来源让行的成对义务一并返回。信号范围本身不完整仍作为错误返回。
pub(crate) fn survey_full_network_source(
    maneuver_paths: &[ManeuverPath],
    signals: &Signals,
    phase_authority: &[SignalArmAuthority],
    requests: &RequestBindings,
) -> Result<SourceControlSurvey> {
    let mut findings = Vec::new();
    let yields = examine_full_network_source(
        maneuver_paths,
        signals,
        phase_authority,
        requests,
        SourceControls::Enforced,
        &mut |error| {
            findings.push(error);
            Ok(())
        },
    )?;
    Ok(SourceControlSurvey { yields, findings })
}

fn examine_full_network_source(
    maneuver_paths: &[ManeuverPath],
    signals: &Signals,
    phase_authority: &[SignalArmAuthority],
    requests: &RequestBindings,
    controls: SourceControls,
    report: &mut SourceFindings<'_>,
) -> Result<Vec<(String, String)>> {
    let paths: HashSet<_> = maneuver_paths.iter().map(|path| path.id.as_str()).collect();
    check_source_signal_scope(signals, &paths, phase_authority)?;
    if controls == SourceControls::SkippedForAssessment {
        return Ok(Vec::new());
    }
    let mut yields = Vec::new();
    let order = SignalOrder::new(signals);
    for path in maneuver_paths {
        let request = match requests.source_request(&path.id) {
            SourceRequestEvidence::Complete(request) => request,
            SourceRequestEvidence::MissingRequest => {
                report(
                    invalid(
                        ModelFault::SourceRequestEvidence,
                        &path.id,
                        "missing source request row",
                    )
                    .rejected(
                        crate::RejectionCode::SourceRequestUnbound,
                        [path.id.as_str()],
                    ),
                )?;
                continue;
            }
            SourceRequestEvidence::UnboundRequest => {
                report(
                    invalid(
                        ModelFault::SourceRequestEvidence,
                        &path.id,
                        "unbound source request matrix",
                    )
                    .rejected(
                        crate::RejectionCode::SourceRequestUnbound,
                        [path.id.as_str()],
                    ),
                )?;
                continue;
            }
            SourceRequestEvidence::Asymmetric(request) => {
                let pair = request
                    .pairs
                    .iter()
                    .find(|pair| pair.source_foe != pair.target_foe)
                    .expect("asymmetric evidence contains an asymmetric pair");
                report(
                    invalid(
                        ModelFault::SourceRequestEvidence,
                        &path.id,
                        &format!(
                            "asymmetric source foes with {:?} at {:?}/{}: {} versus {}",
                            pair.target_path_id,
                            request.binding.junction_id,
                            request.binding.index,
                            pair.source_foe,
                            pair.target_foe,
                        ),
                    )
                    .rejected(
                        crate::RejectionCode::SourceRequestAsymmetric,
                        [path.id.as_str()],
                    ),
                )?;
                continue;
            }
        };
        if !matches!(
            request.junction_type,
            "priority" | "traffic_light" | "unregulated"
        ) {
            report(
                invalid(
                    ModelFault::SourceRequestEvidence,
                    &path.id,
                    &format!(
                        "unsupported source junction control {:?}",
                        request.junction_type
                    ),
                )
                .rejected(
                    crate::RejectionCode::SourceControlUnsupported,
                    [path.id.as_str()],
                ),
            )?;
        }
        let first_yield = yields.len();
        for pair in request.pairs {
            if !paths.contains(pair.target_path_id) {
                report(
                    invalid(
                        ModelFault::SourceRequestEvidence,
                        &path.id,
                        &format!("missing source request peer {:?}", pair.target_path_id),
                    )
                    .rejected(
                        crate::RejectionCode::SourceRequestUnbound,
                        [path.id.as_str()],
                    ),
                )?;
                continue;
            }
            if pair.source_yields {
                if !pair.source_foe || !pair.target_foe || pair.target_yields {
                    report(
                        invalid(
                            ModelFault::SourceRequestEvidence,
                            &path.id,
                            &format!(
                                "source yield to {:?} lacks a unilateral paired conflict",
                                pair.target_path_id
                            ),
                        )
                        .rejected(
                            crate::RejectionCode::SourceYieldNotUnilateral,
                            [path.id.as_str()],
                        ),
                    )?;
                    continue;
                }
                yields.push((path.id.clone(), pair.target_path_id.to_owned()));
            }
        }
        if let Err(error) = validate_source_continuation(
            &path.id,
            request.binding.cont,
            requests,
            &yields[first_yield..],
            &order,
        ) {
            report(error.rejected(crate::RejectionCode::SourceContinuation, [path.id.as_str()]))?;
        }
    }
    Ok(yields)
}

/// 内部等候点上要让的来车须全部是请求矩阵中的让行对象，请求矩阵多出的对象须始终由红灯与本机动
/// 隔开。须等其清空的机动在接触证明之后另行核对，见 [`source_yield`]。
fn validate_source_continuation(
    path: &str,
    permits_advance: Option<bool>,
    requests: &RequestBindings,
    parent_yields: &[(String, String)],
    order: &SignalOrder<'_>,
) -> Result<()> {
    let stages = match requests.source_continuation(path) {
        SourceContinuationEvidence::Absent => return Ok(()),
        SourceContinuationEvidence::Unbound => {
            return Err(invalid(
                ModelFault::ContinuationUnbound,
                path,
                "unbound source interior continuation",
            ));
        }
        SourceContinuationEvidence::Complete(stages) => stages,
    };
    let has_interior_obligation = stages
        .iter()
        .any(|stage| !stage.approach_path_ids.is_empty() || !stage.occupied_lanes.is_empty());
    if !has_interior_obligation && (permits_advance != Some(true) || parent_yields.is_empty()) {
        return Ok(());
    }
    if permits_advance != Some(true) {
        return Err(invalid(
            ModelFault::ContinuationNeedsBothStages,
            path,
            "source maneuver needs both entry and interior continuation authority",
        ));
    }
    let [stage] = stages else {
        return Err(invalid(
            ModelFault::ContinuationStagesMerged,
            path,
            "source maneuver needs separate interior continuation stages",
        ));
    };
    let parent: BTreeSet<_> = parent_yields
        .iter()
        .map(|(_, target)| target.as_str())
        .collect();
    let approaching: BTreeSet<_> = stage.approach_path_ids.iter().map(String::as_str).collect();
    if !approaching.is_subset(&parent)
        || parent
            .difference(&approaching)
            .any(|target| !order.separates(path, target))
    {
        return Err(invalid(
            ModelFault::ContinuationApproachDiffers,
            path,
            &format!(
                "source interior continuation {:?} yields to other maneuvers than the request row (request targets {}, approaching paths {})",
                stage.junction_id,
                parent.len(),
                approaching.len(),
            ),
        ));
    }
    Ok(())
}

/// 将完整来源网络与所有机动接合，只有最终制品的整网资格通过后才返回 LFCA。
pub(crate) fn compile_full_network(
    plan: FullJunctionRegeneration,
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    internal: &HashSet<String>,
    source: FullJunctionSource<'_>,
    direction: laneflow_compiler::GeometryDirectionProfile,
) -> Result<(super::TopologyArtifacts, super::LaneCuts, JunctionSplice)> {
    let FullJunctionSource {
        trial_source,
        network,
        welds,
        requests,
        window_baseline,
        findings,
    } = source;
    validate_complete_replacements(&traffic.maneuver_paths, &plan.replacements)?;
    let yield_pairs = qualify_full_network_source(
        &traffic.maneuver_paths,
        &traffic.signals,
        trial_source.phase_authority,
        requests.0,
        trial_source.source_controls,
    )?;
    let yield_policy = if yield_pairs.is_empty() {
        None
    } else {
        Some(plan.gap.ok_or_else(|| {
            invalid(
                ModelFault::SourceYieldUnqualified,
                "full network",
                "source yield has no qualified timing",
            )
        })?)
    };
    let traces = junction_interactions::SourceTraceSet::collect(traffic, spatial, network, welds)?;
    let protected =
        ProtectedPairs::from_source(&traffic.maneuver_paths, requests.0, &traffic.signals);
    let occupancy_pairs = plan_exclusions(
        &traffic.maneuver_paths,
        &traffic.movements,
        &plan.replacements,
        &protected,
    )?;
    compile_regenerated(
        RegenerationPlan {
            scope: RegenerationScope::FullNetwork {
                traces: &traces,
                protected,
                requests: requests.0,
                waiting_points: source_waiting_points(traffic, requests.0),
                window_baseline,
                findings,
            },
            replacements: plan.replacements,
            gate_points: BTreeMap::new(),
            yield_policy,
            yield_pairs,
            yield_gate_transitions: BTreeMap::new(),
            occupancy_pairs,
            requests: Some(requests),
        },
        &mut traffic.clone(),
        &mut spatial.clone(),
        &mut internal.clone(),
        trial_source,
        direction,
    )
}

/// 来源内部等候点到来源入口车道末端的距离。等候点前的内部车道不在机动里时没有这一项。
fn source_waiting_points(
    traffic: &TrafficPackage,
    requests: &RequestBindings,
) -> BTreeMap<String, u32> {
    let lengths: HashMap<_, _> = traffic
        .lane_graph
        .edges
        .iter()
        .map(|lane| (lane.id.as_str(), lane.length))
        .collect();
    traffic
        .maneuver_paths
        .iter()
        .filter_map(|path| {
            let SourceContinuationEvidence::Complete([stage]) =
                requests.source_continuation(&path.id)
            else {
                return None;
            };
            let last = path
                .internal_edge_ids
                .iter()
                .position(|id| *id == stage.preceding_lane_id)?;
            let metres: f64 = path.internal_edge_ids[..=last]
                .iter()
                .map(|id| lengths.get(id.as_str()))
                .sum::<Option<f64>>()?;
            Some((path.id.clone(), (metres * 1_000.0).round() as u32))
        })
        .collect()
}

fn validate_complete_replacements(
    paths: &[ManeuverPath],
    replacements: &[JunctionReplacement],
) -> Result<()> {
    if paths.is_empty() {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            "full network",
            "no source maneuvers",
        ));
    }
    let mut incoming: HashSet<_> = paths.iter().map(|path| path.id.as_str()).collect();
    if incoming.len() != paths.len() {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            "full network",
            "duplicate source maneuver identity",
        ));
    }
    let mut seen = HashSet::with_capacity(replacements.len());
    for replacement in replacements {
        let id = replacement.path_id.as_str();
        if !seen.insert(id) {
            return Err(invalid(
                ModelFault::ReplacementDuplicate,
                id,
                "duplicate replacement",
            ));
        }
        if !incoming.remove(id) {
            return Err(invalid(
                ModelFault::ReplacementWithoutManeuver,
                id,
                "replacement has no source maneuver",
            ));
        }
        if replacement.sweep_surface.is_none() {
            return Err(invalid(
                ModelFault::SweepSurfaceMissing,
                id,
                "missing source surface for published sweep",
            ));
        }
    }
    if let Some(path) = paths
        .iter()
        .find(|path| incoming.contains(path.id.as_str()))
    {
        return Err(invalid(
            ModelFault::ReplacementMissing,
            &path.id,
            "missing full-network replacement",
        ));
    }
    Ok(())
}

fn compile_regenerated(
    RegenerationPlan {
        mut scope,
        mut replacements,
        gate_points,
        yield_policy,
        yield_pairs,
        mut yield_gate_transitions,
        occupancy_pairs,
        requests,
    }: RegenerationPlan<'_>,
    traffic: &mut TrafficPackage,
    spatial: &mut SpatialPackage,
    internal: &mut HashSet<String>,
    source: JunctionTrialSource<'_>,
    direction: laneflow_compiler::GeometryDirectionProfile,
) -> Result<(super::TopologyArtifacts, super::LaneCuts, JunctionSplice)> {
    let stop_setbacks: HashMap<_, _> = replacements
        .iter()
        .filter_map(|plan| Some((plan.path_id.clone(), plan.stop_setback_mm?)))
        .collect();
    let replaced = compare_replacements(traffic, spatial, &replacements)?;
    let surfaces: Vec<_> = replacements
        .iter_mut()
        .filter_map(|plan| {
            plan.sweep_surface
                .take()
                .map(|rings| (plan.path_id.clone(), rings, plan.curves.clone()))
        })
        .collect();
    let mut network = RegeneratedNetwork::new(
        (traffic, spatial, internal),
        replacements,
        &replaced,
        source,
        requests,
        direction,
    )?;
    network.split_connectors(&gate_points)?;
    if !yield_pairs.is_empty() && yield_policy.is_none() {
        return Err(invalid(
            ModelFault::SourceYieldUnqualified,
            scope.label(),
            "source yield requires explicit gap timing",
        ));
    }
    if yield_pairs.is_empty() && yield_policy.is_some() {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            scope.label(),
            "missing source yield conflicts",
        ));
    }
    let mut control_pairs: Vec<_> = yield_pairs
        .into_iter()
        .map(|pair| {
            let explicit = yield_gate_transitions.remove(&pair);
            let (a, b) = pair;
            let gates = match explicit {
                Some([first, second]) => [(a, first), (b, second)],
                None => [a, b].map(|path| {
                    let transition = u32::from(gate_points.contains_key(&path));
                    (path, transition)
                }),
            };
            ControlPair {
                gates,
                relation: ConflictRelation::Yield,
            }
        })
        .chain(occupancy_pairs.into_iter().map(|mut gates| {
            gates.sort_unstable();
            ControlPair {
                gates,
                relation: ConflictRelation::OccupancyOnly,
            }
        }))
        .collect();
    if let Some((pair, _)) = yield_gate_transitions.first_key_value() {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            scope.label(),
            &format!("gate stages were supplied for unbound source yield {pair:?}"),
        ));
    }
    let (mut artifacts, mut cuts) = network.compile(None)?;
    let mut removed = Vec::new();
    let mut signal_ordered = Vec::new();
    let mut yielding_greens = HashMap::new();
    let mut interior = BTreeSet::new();
    let mut stop_line_waits = BTreeSet::new();
    if let RegenerationScope::FullNetwork { requests, .. } = &scope {
        let mut plan =
            source_yield::plan(&artifacts, &cuts, network.traffic, control_pairs, requests)?;
        if source.source_controls == SourceControls::Enforced {
            plan.require_occupied(&network.traffic.maneuver_paths, requests)?;
        }
        if !plan.gates.is_empty() {
            let gate_points = network.place_gates(&plan.gates)?;
            network.split_connectors(&gate_points)?;
            (artifacts, cuts) = network.compile(None)?;
        }
        control_pairs = std::mem::take(&mut plan.pairs);
        removed = plan.removed;
        signal_ordered = plan.signal_ordered;
        interior.extend(plan.gates.into_keys());
        stop_line_waits = plan.stop_line_waits;
    }
    let mut exclusions = ProtectedPairs::default();
    // 运行时不安装有机动门而没有策略的制品，所以没有冲突关系的信号路口也要出具策略。
    if !control_pairs.is_empty() || !network.traffic.signals.maneuver_gates.is_empty() {
        add_conflict_entry_gates(network.traffic, &control_pairs)?;
        let mut contacts = StopLineContacts::default();
        let conflicts = read_conflict_passages(
            &artifacts,
            &cuts,
            network.traffic,
            &control_pairs,
            &stop_setbacks,
            &mut contacts,
        );
        if let RegenerationScope::FullNetwork { findings, .. } = &mut scope {
            findings.set_back(contacts, &network.traffic.maneuver_paths, &stop_setbacks);
        }
        let conflicts = conflicts?;
        let yields = control_pairs
            .iter()
            .any(|pair| pair.relation == ConflictRelation::Yield);
        let entry_yields = control_pairs
            .iter()
            .filter(|pair| pair.relation == ConflictRelation::Yield)
            .map(|pair| pair.gates.each_ref())
            .filter(|[(_, transition), _]| *transition == 0)
            .map(|[(yielding, _), (priority, transition)]| EntryYield {
                yielding,
                priority,
                waits_inside: *transition != 0,
            });
        let admissions = phase_evidence::signal_admissions(
            &network.traffic.signals,
            source.phase_authority,
            entry_yields,
        )?;
        (artifacts, cuts) = network.compile(Some(YieldPolicy {
            conflicts: &conflicts,
            gap: yield_policy.filter(|_| yields),
            admissions: &admissions,
        }))?;
        let published = read_conflict_passages(
            &artifacts,
            &cuts,
            network.traffic,
            &control_pairs,
            &stop_setbacks,
            &mut StopLineContacts::default(),
        )?;
        if published != conflicts {
            return Err(invalid(
                ModelFault::PublishedPassagesChanged,
                scope.label(),
                "conflict passages changed in the published LFCA",
            ));
        }
        let published = read_conflicts(&artifacts, &cuts, network.traffic, &control_pairs)?;
        published.verify(&Conflicts::planned(&conflicts)?)?;
        exclusions = published.exclusions();
        read_gates(&artifacts, &cuts, network.traffic, &admissions)?;
        yielding_greens = admissions
            .into_iter()
            .map(|(id, admission)| (id, admission.yielding_greens))
            .collect();
    }
    let RegeneratedNetwork {
        traffic,
        spatial,
        splice,
        ..
    } = network;
    let mut connector_records =
        verify_published_connectors(&artifacts, traffic, &splice, &surfaces)?;
    let mut interior_gates = BTreeMap::new();
    let mut entry_waits = BTreeMap::new();
    if let RegenerationScope::FullNetwork {
        traces,
        mut protected,
        waiting_points,
        window_baseline,
        findings,
        ..
    } = scope
    {
        use crate::convert::routes::compiled::checked_revision_with_spatial;
        use laneflow_static_network::SpatialBuildOption;

        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )?;
        source_yield::reprove_removed(
            &mut removed,
            &interior,
            &revision,
            &artifacts.profiles_lfps,
            &cuts,
            traffic,
        )?;
        let published = traces.read_published(traffic, &revision, &splice, &cuts)?;
        // 占用互斥只认从制品读出的。已移除的让行不再给出先后，两条连接仍须相距够远。
        protected.extend(exclusions);
        for row in &removed {
            protected.remove(&row.yielding, &row.priority);
        }
        let mut near = Vec::new();
        let verified = junction_interactions::verify(
            &published,
            &traffic.maneuver_paths,
            &protected,
            &mut near,
        );
        // 这一轮新靠近的车道全部记下，重选时一并核对。
        for lane in near {
            if let Some(points) = junction_interactions::published_lane(&published, &lane) {
                findings.near_lanes.entry(lane).or_insert(points);
            }
        }
        verified?;
        window_baseline.verify(&revision, &cuts)?;
        let lengths = revision.traffic().lane_lengths_millimetres();
        for id in interior {
            let before = published_edge(&revision, &edge_key(&splice.connectors[&id][0]))?;
            let gate = InteriorGate {
                distance_mm: lengths[before.index()],
                source_waiting_point_mm: waiting_points.get(&id).copied(),
            };
            interior_gates.insert(id, gate);
        }
        for id in stop_line_waits {
            let wait = StopLineWait {
                source_waiting_point_mm: waiting_points.get(&id).copied(),
            };
            entry_waits.insert(id, wait);
        }
    }
    let mut removed_yields = BTreeMap::<String, Vec<_>>::new();
    for row in removed {
        removed_yields
            .entry(row.yielding)
            .or_default()
            .push(RemovedSourceYield {
                yield_to: row.priority,
                separated_over_mm: row.swept_mm,
            });
    }
    let mut signal_ordered_yields = BTreeMap::<String, Vec<_>>::new();
    for (yielding, priority) in signal_ordered {
        signal_ordered_yields
            .entry(yielding)
            .or_default()
            .push(priority);
    }
    // 只有规范点列逐点通过 LFCA 读回复核之后才发布来源对照。对照取最终的点列，包括插入的门。
    let geometry: HashMap<_, _> = spatial
        .edges
        .iter()
        .map(|edge| (edge.traffic_edge_id.as_str(), &edge.centerline.points))
        .collect();
    artifacts.junction_regeneration = replaced
        .into_iter()
        .map(|(id, replaced)| {
            let connectors = &splice.connectors[&id];
            let mut points: Vec<_> = connectors
                .iter()
                .flat_map(|connector| geometry[connector.as_str()].iter().copied())
                .collect();
            // 前后两段共用切开处的一点。
            points.dedup();
            let mut record = replaced.publish(&id, connectors.clone(), &points)?;
            if let Some(readback) = connector_records.remove(&id) {
                record.vehicles = readback.vehicles;
                record.nominal_width_mm = readback.nominal_width_mm;
                record.nominal_width_sweep = readback.nominal_width_sweep;
                record.nominal_width_excursion = readback.nominal_width_excursion;
            }
            record.stop_line_setback_mm = stop_setbacks.get(&id).copied();
            record.interior_gate = interior_gates.remove(&id);
            record.stop_line_wait = entry_waits.remove(&id);
            record.removed_source_yields = removed_yields.remove(&id).unwrap_or_default();
            record.signal_ordered_yields = signal_ordered_yields.remove(&id).unwrap_or_default();
            record.yielding_greens = yielding_greens.remove(&id).unwrap_or_default();
            Ok((id, record))
        })
        .collect::<Result<_>>()?;
    Ok((artifacts, cuts, splice))
}

/// 接合重新生成的连接之后的网络，连同编译它所需的来源资料。
struct RegeneratedNetwork<'a> {
    traffic: &'a mut TrafficPackage,
    spatial: &'a mut SpatialPackage,
    internal: &'a mut HashSet<String>,
    splice: JunctionSplice,
    /// 各段连接已核验的点列。
    curves: HashMap<String, crate::output::geom::RepairedCurve>,
    original_arrival_geometry: BTreeMap<String, (f64, SpatialEdge)>,
    source: JunctionTrialSource<'a>,
    requests: Option<(&'a RequestBindings, bool)>,
    direction: laneflow_compiler::GeometryDirectionProfile,
    /// 首次编译为到达切点选定的程序，以后各次沿用。
    selected: super::arrival_recovery::Programs,
    arrivals_selected: bool,
}

impl<'a> RegeneratedNetwork<'a> {
    fn new(
        (traffic, spatial, internal): (
            &'a mut TrafficPackage,
            &'a mut SpatialPackage,
            &'a mut HashSet<String>,
        ),
        replacements: Vec<JunctionReplacement>,
        replaced: &BTreeMap<String, ReplacedManeuver>,
        source: JunctionTrialSource<'a>,
        requests: Option<(&'a RequestBindings, bool)>,
        direction: laneflow_compiler::GeometryDirectionProfile,
    ) -> Result<Self> {
        let original_arrival_geometry =
            original_arrival_geometry(traffic, spatial, source.arrivals);
        let splice = splice(traffic, spatial, internal, replacements, replaced)?;
        let mut network = Self {
            traffic,
            spatial,
            internal,
            splice,
            curves: HashMap::new(),
            original_arrival_geometry,
            source,
            requests,
            direction,
            selected: super::arrival_recovery::Programs::new(),
            arrivals_selected: false,
        };
        network.approve_curves()?;
        Ok(network)
    }

    fn approve_curves(&mut self) -> Result<()> {
        let connectors: HashSet<_> = self
            .splice
            .connectors
            .values()
            .flatten()
            .map(String::as_str)
            .collect();
        self.curves = self
            .spatial
            .edges
            .iter()
            .filter(|edge| connectors.contains(edge.traffic_edge_id.as_str()))
            .map(|edge| {
                Ok((
                    edge.traffic_edge_id.clone(),
                    approved_curve(&edge.centerline.points)?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(())
    }

    /// 给出各门所在的规范点下标。门在首弦内的，先在连接上插入这一点。
    fn place_gates(
        &mut self,
        gates: &BTreeMap<String, source_yield::GatePosition>,
    ) -> Result<BTreeMap<String, usize>> {
        let connectors: HashMap<_, _> = gates
            .iter()
            .filter_map(|(path_id, gate)| {
                let [connector] = self.splice.connectors.get(path_id)?.as_slice() else {
                    return None;
                };
                Some((connector.as_str(), (path_id, gate)))
            })
            .collect();
        let mut placed = BTreeMap::new();
        for edge in &mut self.spatial.edges {
            let Some(&(path_id, gate)) = connectors.get(edge.traffic_edge_id.as_str()) else {
                continue;
            };
            let points = &mut edge.centerline.points;
            let point = match *gate {
                source_yield::GatePosition::Point(point) => point,
                source_yield::GatePosition::FirstChord(fraction) => {
                    let &[from, to, ..] = points.as_slice() else {
                        return Err(invalid(
                            ModelFault::RegenerationPlanInconsistent,
                            path_id,
                            "gate connector has no chord",
                        ));
                    };
                    let inserted =
                        std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * fraction);
                    points.insert(1, inserted);
                    1
                }
            };
            placed.insert(path_id.clone(), point);
        }
        if placed.len() != gates.len() {
            return Err(invalid(
                ModelFault::RegenerationPlanInconsistent,
                "full network",
                "gate has no regenerated connector",
            ));
        }
        Ok(placed)
    }

    /// 在给出的规范点处切开连接，前段末尾设内部机动门。
    fn split_connectors(&mut self, gate_points: &BTreeMap<String, usize>) -> Result<()> {
        if gate_points.is_empty() {
            return Ok(());
        }
        let edges = &self.traffic.lane_graph.edges;
        let mut keys: HashSet<_> = edges.iter().map(|edge| edge_key(&edge.id)).collect();
        let lanes: HashMap<_, _> = edges
            .iter()
            .enumerate()
            .map(|(index, edge)| (edge.id.clone(), index))
            .collect();
        let shapes: HashMap<_, _> = self
            .spatial
            .edges
            .iter()
            .enumerate()
            .map(|(index, edge)| (edge.traffic_edge_id.clone(), index))
            .collect();
        for (path_id, &point) in gate_points {
            let Some([connector]) = self.splice.connectors.get(path_id).map(Vec::as_slice) else {
                return Err(invalid(
                    ModelFault::RegenerationPlanInconsistent,
                    path_id,
                    "gate point has no regenerated maneuver",
                ));
            };
            let pieces = vec![connector.clone(), fragment_id("exit", path_id)];
            let points = &mut self.spatial.edges[index(&shapes, connector)?]
                .centerline
                .points;
            let tail = split_points(path_id, points, point)?;
            let lane = &mut self.traffic.lane_graph.edges[index(&lanes, connector)?];
            lane.length = arclength(points);
            let attributes = lane.clone();
            append_fragment(
                self.traffic,
                self.spatial,
                self.internal,
                &mut keys,
                &attributes,
                &pieces[1],
                tail,
            )?;
            self.splice.connectors.insert(path_id.clone(), pieces);
        }
        for path in &mut self.traffic.maneuver_paths {
            if gate_points.contains_key(&path.id) {
                path.internal_edge_ids
                    .clone_from(&self.splice.connectors[&path.id]);
            }
        }
        add_split_gates(self.traffic, &self.splice, gate_points)?;
        self.approve_curves()
    }

    fn compile(
        &mut self,
        yield_policy: Option<YieldPolicy<'_>>,
    ) -> Result<(super::TopologyArtifacts, super::LaneCuts)> {
        let output = super::compile_network_lfca_inner(
            self.traffic,
            self.spatial,
            None,
            self.internal,
            self.source.arrivals,
            self.source.pinned_layout,
            super::CompileGeometry {
                direction: self.direction,
                requests: self.requests,
                arrival_selection: Some(&mut self.selected),
                regeneration: Some(super::RegeneratedGeometry {
                    curves: &self.curves,
                    source_parts: &self.splice.source_parts,
                    original_arrival_geometry: &self.original_arrival_geometry,
                    arrivals_selected: self.arrivals_selected,
                    yield_policy,
                }),
            },
        )?;
        self.arrivals_selected = true;
        Ok(output)
    }
}

fn check_source_signal_scope(
    signals: &Signals,
    paths: &HashSet<&str>,
    phase_authority: &[SignalArmAuthority],
) -> Result<(HashSet<String>, HashSet<String>)> {
    let mut stop_ids = HashSet::new();
    let mut group_ids = HashSet::new();
    let source_arms: HashSet<_> = phase_authority
        .iter()
        .map(|arm| (arm.maneuver_path_id.as_str(), arm.signal_group_id.as_str()))
        .collect();
    for gate in &signals.maneuver_gates {
        if !paths.contains(gate.maneuver_path_id.as_str()) {
            continue;
        }
        if gate.transition_index != 0 {
            return Err(invalid(
                ModelFault::SourceSignalEvidence,
                &gate.id,
                "source signal gate has no verified position in the regenerated connector",
            ));
        }
        stop_ids.insert(gate.stop_line_id.clone());
        if let Some(group) = gate.signal_control.group_id() {
            if !source_arms.contains(&(gate.maneuver_path_id.as_str(), group)) {
                return Err(invalid(
                    ModelFault::SourceSignalEvidence,
                    &gate.id,
                    "missing source signal phase authority for gate",
                ));
            }
            group_ids.insert(group.to_owned());
        }
    }

    for gate in &signals.maneuver_gates {
        if !paths.contains(gate.maneuver_path_id.as_str())
            && (stop_ids.contains(&gate.stop_line_id)
                || gate
                    .signal_control
                    .group_id()
                    .is_some_and(|id| group_ids.contains(id)))
        {
            return Err(invalid(
                ModelFault::TrialSignalUsersMissing,
                &gate.maneuver_path_id,
                "trial is missing a source signal or shared stop user",
            ));
        }
    }
    for controller in &signals.controllers {
        let retained = controller
            .group_ids
            .iter()
            .filter(|id| group_ids.contains(*id))
            .count();
        if retained != 0 && retained != controller.group_ids.len() {
            return Err(invalid(
                ModelFault::TrialSignalUsersMissing,
                &controller.id,
                "trial is missing source controller groups",
            ));
        }
    }
    phase_evidence::check_phase_authority(signals, &group_ids, phase_authority)?;
    Ok((stop_ids, group_ids))
}

fn retain_source_signals(
    signals: &mut Signals,
    paths: &HashSet<&str>,
    phase_authority: &[SignalArmAuthority],
) -> Result<()> {
    let (stop_ids, group_ids) = check_source_signal_scope(signals, paths, phase_authority)?;
    signals
        .maneuver_gates
        .retain(|gate| paths.contains(gate.maneuver_path_id.as_str()));
    signals
        .stop_lines
        .retain(|stop| stop_ids.contains(&stop.id));
    signals.groups.retain(|group| group_ids.contains(&group.id));
    signals
        .controllers
        .retain(|controller| controller.group_ids.iter().any(|id| group_ids.contains(id)));
    Ok(())
}

fn add_split_gates(
    traffic: &mut TrafficPackage,
    splice: &JunctionSplice,
    gate_points: &BTreeMap<String, usize>,
) -> Result<()> {
    for path in gate_points.keys() {
        let [before, _] = splice.connectors[path].as_slice() else {
            return Err(invalid(
                ModelFault::RegenerationPlanInconsistent,
                path,
                "missing connector edge before gate",
            ));
        };
        let stop_line_id = fragment_id("stop", before);
        traffic.signals.stop_lines.push(StopLine {
            id: stop_line_id.clone(),
            edge_id: before.clone(),
            location: "edgeEnd",
        });
        traffic.signals.maneuver_gates.push(ManeuverGate {
            id: fragment_id("interior-gate", path),
            maneuver_path_id: path.clone(),
            transition_index: 1,
            stop_line_id,
            signal_control: SignalControl::None,
        });
    }
    Ok(())
}

struct ControlPair {
    gates: [(String, u32); 2],
    relation: ConflictRelation,
}

fn add_conflict_entry_gates(traffic: &mut TrafficPackage, pairs: &[ControlPair]) -> Result<()> {
    let gated: HashSet<_> = traffic
        .signals
        .maneuver_gates
        .iter()
        .filter(|gate| gate.transition_index == 0)
        .map(|gate| gate.maneuver_path_id.as_str())
        .collect();
    let paths: HashMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|path| (path.id.as_str(), path))
        .collect();
    // 受来源信号控制的机动已有停止线，同一入口车道的其余机动沿用它。
    let existing: HashMap<_, _> = traffic
        .signals
        .maneuver_gates
        .iter()
        .filter(|gate| gate.transition_index == 0)
        .filter_map(|gate| {
            let path = paths.get(gate.maneuver_path_id.as_str())?;
            Some((path.entry_edge_id.as_str(), gate.stop_line_id.clone()))
        })
        .collect();
    let mut entry_stops = BTreeMap::new();
    // 入口停止线也是候选。读回后仍须证明停得下整车且早于可能接触。
    for (id, _) in pairs
        .iter()
        .flat_map(|pair| &pair.gates)
        .filter(|(_, transition)| *transition == 0)
    {
        let path = paths.get(id.as_str()).ok_or_else(|| {
            invalid(
                ModelFault::RegenerationPlanInconsistent,
                id,
                "missing source conflict maneuver",
            )
        })?;
        if !gated.contains(id.as_str()) {
            let lane = path.entry_edge_id.as_str();
            entry_stops.entry(lane).or_insert_with(|| {
                existing
                    .get(lane)
                    .cloned()
                    .unwrap_or_else(|| fragment_id("stop", lane))
            });
        }
    }
    let gates: Vec<_> = traffic
        .maneuver_paths
        .iter()
        .filter(|path| !gated.contains(path.id.as_str()))
        .filter_map(|path| {
            let stop = entry_stops.get(path.entry_edge_id.as_str())?;
            Some(ManeuverGate {
                id: fragment_id("gate", &path.id),
                maneuver_path_id: path.id.clone(),
                transition_index: 0,
                stop_line_id: stop.clone(),
                signal_control: SignalControl::None,
            })
        })
        .collect();
    let stops: Vec<_> = entry_stops
        .into_iter()
        .filter(|(lane, _)| !existing.contains_key(lane))
        .map(|(lane, id)| StopLine {
            id,
            edge_id: lane.to_owned(),
            location: "edgeEnd",
        })
        .collect();
    traffic.signals.stop_lines.extend(stops);
    traffic.signals.maneuver_gates.extend(gates);
    Ok(())
}

fn canonical_vehicle_bodies(
    traffic: &TrafficPackage,
) -> Result<Vec<super::junction_passages::PassageVehicle>> {
    use super::junction_passages::PassageVehicle;
    use laneflow_static_contract::millimetres_from_si;

    traffic
        .vehicle_profiles
        .iter()
        .map(|profile| {
            let invalid_field =
                |reason| invalid(ModelFault::VehicleBodyInvalid, &profile.id, reason);
            let length_mm = millimetres_from_si(profile.length)
                .filter(|&length| length > 0)
                .ok_or_else(|| invalid_field("invalid vehicle length"))?;
            let min_gap_mm = millimetres_from_si(profile.min_gap)
                .ok_or_else(|| invalid_field("invalid vehicle minimum gap"))?;
            let body = profile.geometry.ok_or_else(|| {
                invalid(
                    ModelFault::VehicleBodyInvalid,
                    &profile.id,
                    "missing vehicle body for junction sweep",
                )
            })?;
            let geometry = body.canonical(length_mm).map_err(|error| {
                invalid(
                    ModelFault::VehicleBodyInvalid,
                    &profile.id,
                    &error.to_string(),
                )
            })?;
            Ok(PassageVehicle {
                geometry,
                length_mm,
                min_gap_mm,
            })
        })
        .collect()
}

/// 不能直接用准备发射的配置代替实际车体。按稳定标识从 LFCA 逐款读回，
/// 保留来源顺序，供车身扫掠和按来源车型出具的报告共同使用。
fn published_vehicle_bodies(
    lfps: &[u8],
    revision: &laneflow_static_network::SharedNetworkRevision,
    traffic: &TrafficPackage,
) -> Result<Vec<super::junction_passages::PassageVehicle>> {
    use super::junction_passages::{PassageVehicle, SizeRange};
    use crate::convert::routes::compiled::route_vehicle;
    let profiles = crate::convert::routes::compiled::checked_profiles(revision, lfps)?;
    let source = canonical_vehicle_bodies(traffic)?;
    if profiles.classes().len() != source.len() {
        return Err(invalid(
            ModelFault::PublishedReadbackIncomplete,
            "vehicle profiles",
            "LFPS vehicle count differs from the source",
        ));
    }
    let range = SizeRange::from_profiles("vehicle profiles", &source)?;
    let mut vehicles = Vec::with_capacity(source.len());
    for (profile, expected) in traffic.vehicle_profiles.iter().zip(source) {
        let vehicle = route_vehicle(&profiles, &profile.id).ok_or_else(|| {
            invalid(
                ModelFault::PublishedReadbackIncomplete,
                &profile.id,
                "missing LFPS vehicle profile",
            )
        })?;
        let actual = PassageVehicle {
            geometry: vehicle.profile.geometry(),
            length_mm: vehicle.profile.length_mm(),
            min_gap_mm: vehicle.profile.min_gap_mm(),
        };
        if !range.admits(&actual)
            || actual.length_mm != expected.length_mm
            || actual.geometry != expected.geometry
            || actual.min_gap_mm != expected.min_gap_mm
        {
            return Err(invalid(
                ModelFault::VehicleBodyInvalid,
                &profile.id,
                "LFPS vehicle or minimum gap differs from the canonical source or exceeds the size range",
            ));
        }
        vehicles.push(actual);
    }
    Ok(vehicles)
}

/// 这一步没有局部收紧。所有车型对所有边和机动共用同一判定，逐款检查一次，
/// 再遍历制品中的全部边和机动（含不参与冲突的路径），不只检查当前人口经过的路段。
pub(super) fn verify_published_sizes(
    revision: &laneflow_static_network::SharedNetworkRevision,
    lfps: &[u8],
    traffic: &TrafficPackage,
    extra_edges: u64,
) -> Result<()> {
    use laneflow_static_contract::{EntityKind, ManeuverPathOrdinal};

    let road = revision.traffic();
    let counts = road.entity_counts();
    if traffic.vehicle_profiles.is_empty()
        && crate::convert::routes::compiled::checked_profiles(revision, lfps)?
            .classes()
            .is_empty()
    {
        return Ok(());
    }
    published_vehicle_bodies(lfps, revision, traffic)?;
    let lengths = road.lane_lengths_millimetres();
    if lengths.len() as u64 != traffic.lane_graph.edges.len() as u64 + extra_edges
        || lengths.contains(&0)
    {
        return Err(invalid(
            ModelFault::PublishedReadbackIncomplete,
            "lanes",
            "missing LFCA lane lengths",
        ));
    }
    let path_count = counts.count(EntityKind::ManeuverPath);
    if path_count as usize != traffic.maneuver_paths.len() {
        return Err(invalid(
            ModelFault::PublishedReadbackIncomplete,
            "maneuvers",
            "LFCA maneuver count differs from the source",
        ));
    }
    for index in 0..path_count {
        let path = road
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(index));
        if path.is_none_or(|p| {
            p.edges().is_empty() || p.edges().iter().any(|edge| edge.index() >= lengths.len())
        }) {
            return Err(invalid(
                ModelFault::PublishedReadbackIncomplete,
                &index.to_string(),
                "incomplete LFCA maneuver path",
            ));
        }
    }
    Ok(())
}

/// 一条机动的连接在读回时取得的记录。
#[derive(Default)]
struct ConnectorReadback {
    vehicles: BTreeMap<String, VehicleRecord>,
    nominal_width_mm: u32,
    nominal_width_sweep: VehicleSweep,
    nominal_width_excursion: Option<Excursion>,
}

fn excursion_record(
    sampled: Option<crate::output::geom::junction_sweep::SampledExcursion>,
) -> Option<Excursion> {
    let millimetres = |meters: f64, up: bool| {
        let value = meters * 1_000.0;
        (if up { value.ceil() } else { value.floor() }).clamp(0.0, f64::from(u32::MAX)) as u32
    };
    sampled.map(|row| Excursion {
        from_mm: millimetres(row.from_m, false),
        to_mm: millimetres(row.to_m, true),
        max_mm: millimetres(row.max_m, true).max(1),
    })
}

fn verify_published_connectors(
    artifacts: &super::TopologyArtifacts,
    traffic: &TrafficPackage,
    splice: &JunctionSplice,
    surfaces: &[(String, SourceSweepSurface, Vec<[Point; 6]>)],
) -> Result<BTreeMap<String, ConnectorReadback>> {
    use crate::convert::routes::compiled::{checked_revision_with_spatial, edge_ordinal};
    use crate::output::geom::junction_sweep::{SampledExcursion, SweepRejection, SweepSurface};
    use laneflow_static_network::SpatialBuildOption;

    // 每种车型、每段几何各用一份额度，结论互不影响。
    const RECORD_WORK: usize = 7_000_000;

    let mut records = BTreeMap::new();
    if surfaces.is_empty() {
        return Ok(records);
    }
    let revision = checked_revision_with_spatial(
        &artifacts.network_lfca,
        SpatialBuildOption::RetainAvailable,
    )?;
    let limits = revision
        .traffic()
        .lane_speed_limits_millimetres_per_second();
    let poses = revision
        .spatial()
        .and_then(|spatial| spatial.lane_pose())
        .ok_or_else(|| {
            invalid(
                ModelFault::PublishedReadbackIncomplete,
                "sweep",
                "missing LFCA lane geometry",
            )
        })?;
    let vehicles = published_vehicle_bodies(&artifacts.profiles_lfps, &revision, traffic)?;
    for (path, rings, curves) in surfaces {
        let mut preparation = 1_000_000;
        let surface = SweepSurface::prepare(rings, &mut preparation).map_err(|rejection| {
            invalid(
                ModelFault::ConnectorOffSurface,
                path,
                &format!("published surface: {rejection:?}"),
            )
        })?;
        let mut work = 7_000_000 + preparation;
        let connectors = splice.connectors.get(path).ok_or_else(|| {
            invalid(
                ModelFault::RegenerationPlanInconsistent,
                path,
                "missing regenerated connector",
            )
        })?;
        let mut speed_mm_s = u32::MAX;
        let mut width_m = f64::INFINITY;
        let mut offset_m = 0.0;
        let mut published = Vec::with_capacity(connectors.len());
        for id in connectors {
            let lane = edge_ordinal(&revision, &edge_key(id)).ok_or_else(|| {
                invalid(
                    ModelFault::PublishedReadbackIncomplete,
                    id,
                    "missing published connector",
                )
            })?;
            let geometry = poses.lane_geometry(lane).ok_or_else(|| {
                invalid(
                    ModelFault::PublishedReadbackIncomplete,
                    id,
                    "missing published sweep geometry",
                )
            })?;
            // 连接能否发布只取决于规范中心线是否留在该机动的可用路面内。
            surface
                .certify_published_centerline(geometry.points(), geometry.segments(), &mut work)
                .map_err(|rejection| {
                    invalid(
                        ModelFault::ConnectorOffSurface,
                        path,
                        &format!("published centerline on {id:?}: {rejection:?}"),
                    )
                })?;
            speed_mm_s = speed_mm_s.min(limits[lane.index()]);
            width_m = traffic
                .lane_graph
                .edges
                .iter()
                .find(|edge| edge.id == *id)
                .map_or(width_m, |edge| width_m.min(edge.width));
            published.push((id, geometry, offset_m));
            offset_m += geometry
                .segments()
                .last()
                .map_or(0.0, |segment| f64::from(segment.cumulative_end_meters));
        }
        if !width_m.is_finite() || width_m <= 0.0 {
            return Err(invalid(
                ModelFault::PublishedReadbackIncomplete,
                path,
                "missing published connector width",
            ));
        }
        // 路幅越出可用路面时不拒绝，只记录。取样采不到越出不等于没有越出，
        // 所以先给出扫掠结论，只有结论不是留在路面内时才取样。
        let mut nominal_width_sweep = VehicleSweep::Clear;
        for (id, geometry, _) in &published {
            let mut allowance = RECORD_WORK;
            let sweep = match surface.certify_published_width(
                geometry.points(),
                geometry.segments(),
                width_m,
                &mut allowance,
            ) {
                Ok(()) => VehicleSweep::Clear,
                Err(SweepRejection::OutsideSurface) => VehicleSweep::OutsideSurface,
                Err(SweepRejection::Unproven | SweepRejection::WorkLimit) => VehicleSweep::Unproven,
                Err(rejection) => {
                    return Err(invalid(
                        ModelFault::ConnectorOffSurface,
                        path,
                        &format!("nominal width record on {id:?}: {rejection:?}"),
                    ));
                }
            };
            nominal_width_sweep = nominal_width_sweep.max(sweep);
        }
        let nominal_width_excursion = if nominal_width_sweep == VehicleSweep::Clear {
            None
        } else {
            published.iter().fold(None, |found, (_, geometry, at)| {
                SampledExcursion::join(
                    found,
                    surface.sample_width_excursion(geometry.points(), geometry.segments(), width_m),
                    *at,
                )
            })
        };
        let speed_m_s = f64::from(speed_mm_s) / 1_000.0;
        let mut rows = BTreeMap::new();
        for (profile, body) in traffic.vehicle_profiles.iter().zip(&vehicles) {
            let unexpected = |id: &str, rejection: SweepRejection| {
                invalid(
                    ModelFault::ConnectorOffSurface,
                    path,
                    &format!(
                        "vehicle record on {id:?} for {:?}: {rejection:?}",
                        profile.id
                    ),
                )
            };
            let mut published_sweep = VehicleSweep::Clear;
            for (id, geometry, _) in &published {
                let mut allowance = RECORD_WORK;
                let sweep = match surface.certify_published_chords(
                    geometry.points(),
                    geometry.segments(),
                    body.geometry,
                    body.length_mm,
                    &mut allowance,
                ) {
                    Ok(()) => VehicleSweep::Clear,
                    Err(SweepRejection::OutsideSurface) => VehicleSweep::OutsideSurface,
                    Err(SweepRejection::Unproven | SweepRejection::WorkLimit) => {
                        VehicleSweep::Unproven
                    }
                    Err(rejection) => return Err(unexpected(id, rejection)),
                };
                published_sweep = published_sweep.max(sweep);
            }
            // 分段转弯逐段检查。没有保留设计曲线的连接，连续检查留作未证。
            let mut design_curve = if curves.is_empty() {
                DesignCurveCheck::Unproven
            } else {
                DesignCurveCheck::Clear
            };
            for &controls in curves {
                let mut allowance = RECORD_WORK;
                let check = match surface.certify(
                    controls,
                    body.geometry,
                    body.length_mm,
                    speed_m_s,
                    &mut allowance,
                ) {
                    Ok(()) => DesignCurveCheck::Clear,
                    Err(SweepRejection::SteeringAngle) => DesignCurveCheck::SteeringAngle,
                    Err(SweepRejection::SteeringRate) => DesignCurveCheck::SteeringRate,
                    Err(SweepRejection::OutsideSurface) => DesignCurveCheck::OutsideSurface,
                    Err(SweepRejection::Unproven | SweepRejection::WorkLimit) => {
                        DesignCurveCheck::Unproven
                    }
                    Err(rejection) => return Err(unexpected("design curve", rejection)),
                };
                design_curve = design_curve.max(check);
            }
            // 扫掠已证明留在路面内时不必取样。
            let published_excursion = if published_sweep == VehicleSweep::Clear {
                None
            } else {
                published.iter().fold(None, |found, (_, geometry, at)| {
                    SampledExcursion::join(
                        found,
                        surface.sample_vehicle_excursion(
                            geometry.points(),
                            geometry.segments(),
                            body.geometry,
                            body.length_mm,
                        ),
                        *at,
                    )
                })
            };
            rows.insert(
                profile.id.clone(),
                VehicleRecord {
                    speed_mm_s,
                    design_curve,
                    published_sweep,
                    published_excursion: excursion_record(published_excursion),
                },
            );
        }
        records.insert(
            path.clone(),
            ConnectorReadback {
                vehicles: rows,
                nominal_width_mm: (width_m * 1_000.0).round() as u32,
                nominal_width_sweep,
                nominal_width_excursion: excursion_record(nominal_width_excursion),
            },
        );
    }
    Ok(records)
}

/// 机动从门前末片到出口车道末端依次经过的车道边。
fn passage_edge_keys<'a>(
    cuts: &'a super::LaneCuts,
    path: &'a ManeuverPath,
) -> impl Iterator<Item = String> + 'a {
    std::iter::once(edge_key(&path.entry_edge_id))
        .chain(path.internal_edge_ids.iter().map(|id| edge_key(id)))
        // 到达切点只拆分出口。后续片段仍可能承载车身及控制清空。
        .chain(
            cuts.lane(&path.exit_edge_id)
                .iter()
                .map(|cut| cut.key.clone()),
        )
        .chain(std::iter::once(edge_key(&path.exit_edge_id)))
}

fn published_edge(
    revision: &laneflow_static_network::SharedNetworkRevision,
    key: &str,
) -> Result<laneflow_static_contract::LaneEdgeOrdinal> {
    crate::convert::routes::compiled::edge_ordinal(revision, key).ok_or_else(|| {
        invalid(
            ModelFault::PublishedReadbackIncomplete,
            key,
            "missing LFCA path edge",
        )
    })
}

fn read_passage_edges<'r>(
    revision: &'r laneflow_static_network::SharedNetworkRevision,
    cuts: &super::LaneCuts,
    path: &ManeuverPath,
) -> Result<Vec<super::junction_passages::PassageEdge<'r>>> {
    use super::junction_passages::PassageEdge;

    let poses = revision
        .spatial()
        .and_then(|s| s.lane_pose())
        .ok_or_else(|| {
            invalid(
                ModelFault::PublishedReadbackIncomplete,
                "yield",
                "missing LFCA lane geometry",
            )
        })?;
    let lengths = revision.traffic().lane_lengths_millimetres();
    passage_edge_keys(cuts, path)
        .map(|key| {
            let ordinal = published_edge(revision, &key)?;
            let pose = poses.lane_geometry(ordinal).ok_or_else(|| {
                invalid(
                    ModelFault::PublishedReadbackIncomplete,
                    &key,
                    "missing LFCA path geometry",
                )
            })?;
            Ok(PassageEdge {
                ordinal: Some(ordinal),
                points: pose.points(),
                segments: pose.segments(),
                length_mm: lengths[ordinal.index()],
            })
        })
        .collect()
}

/// 同一进口车道上、排在机动首边之前的到达切分片段，按行驶顺序。
fn read_approach_edges<'r>(
    revision: &'r laneflow_static_network::SharedNetworkRevision,
    cuts: &super::LaneCuts,
    path: &ManeuverPath,
) -> Result<Vec<super::junction_passages::PassageEdge<'r>>> {
    use super::junction_passages::PassageEdge;
    use crate::convert::routes::compiled::edge_ordinal;

    let poses = revision
        .spatial()
        .and_then(|s| s.lane_pose())
        .ok_or_else(|| {
            invalid(
                ModelFault::PublishedReadbackIncomplete,
                "yield",
                "missing LFCA lane geometry",
            )
        })?;
    let lengths = revision.traffic().lane_lengths_millimetres();
    cuts.lane(&path.entry_edge_id)
        .iter()
        .map(|cut| {
            let ordinal = edge_ordinal(revision, &cut.key).ok_or_else(|| {
                invalid(
                    ModelFault::PublishedReadbackIncomplete,
                    &cut.key,
                    "missing LFCA entry fragment",
                )
            })?;
            let pose = poses.lane_geometry(ordinal).ok_or_else(|| {
                invalid(
                    ModelFault::PublishedReadbackIncomplete,
                    &cut.key,
                    "missing LFCA entry fragment geometry",
                )
            })?;
            Ok(PassageEdge {
                ordinal: Some(ordinal),
                points: pose.points(),
                segments: pose.segments(),
                length_mm: lengths[ordinal.index()],
            })
        })
        .collect()
}

/// 把带前缀的边表里的门和锚点换回机动自己的编号。门后的通行段不会落在前缀上。
fn localize_side(side: &mut super::junction_yield::ConflictSide<'_>, shift: u32) -> Result<()> {
    use laneflow_compiler::road_editing::PathAnchorInput;

    let id = side.stage.path;
    let outside = || {
        invalid(
            ModelFault::ConflictGateInvalid,
            id,
            "conflict passage reaches the approach before the maneuver",
        )
    };
    side.stage.transition = side
        .stage
        .transition
        .checked_sub(shift)
        .ok_or_else(outside)?;
    for anchor in [&mut side.entry, &mut side.exit] {
        match anchor {
            PathAnchorInput::Gate(_) => {}
            PathAnchorInput::EdgeBoundary { boundary_index } => {
                *boundary_index = boundary_index.checked_sub(shift).ok_or_else(outside)?;
            }
            PathAnchorInput::Interior {
                path_edge_index, ..
            } => {
                *path_edge_index = path_edge_index.checked_sub(shift).ok_or_else(outside)?;
            }
        }
    }
    Ok(())
}

/// 一条机动从进口车道起点到出口车道末端的已发布边表。
struct PublishedPath<'r> {
    edges: Vec<super::junction_passages::PassageEdge<'r>>,
    /// 到达切点在进口车道上切出的前缀片段数，排在机动自己的边之前。
    approach: usize,
    /// 路口内连接的边数。
    internal: usize,
}

impl PublishedPath<'_> {
    /// 入口车道末端和出口车道起点在边表里的边界。
    fn connector(&self) -> [usize; 2] {
        let entry = self.approach + 1;
        [entry, entry + self.internal]
    }

    fn geometry<'a, 'g>(
        &'g self,
        id: &'a str,
        vehicles: &'g [super::junction_passages::PassageVehicle],
    ) -> super::junction_passages::PassageGeometry<'a, 'g> {
        super::junction_passages::PassageGeometry {
            id,
            edges: &self.edges,
            connector: self.connector(),
            vehicles,
        }
    }
}

/// 读回参与冲突关系的各条机动。
fn read_published_paths<'t, 'r>(
    revision: &'r laneflow_static_network::SharedNetworkRevision,
    cuts: &super::LaneCuts,
    traffic: &'t TrafficPackage,
    pairs: &[ControlPair],
) -> Result<HashMap<&'t str, PublishedPath<'r>>> {
    let participants: HashSet<_> = pairs
        .iter()
        .flat_map(|pair| &pair.gates)
        .map(|(id, _)| id.as_str())
        .collect();
    let mut paths = HashMap::with_capacity(participants.len());
    for path in &traffic.maneuver_paths {
        if !participants.contains(path.id.as_str()) {
            continue;
        }
        // 到达切点把进口车道拆成普通接续的片段，原车道键只对应门前的末片。
        // 等候的车身可以跨过这些接缝，后轴也可能落在上游的片段上。储车长度和
        // 门前的车身证明都从同一份前缀起算，前缀排在机动自己的边之前。
        let mut edges = read_approach_edges(revision, cuts, path)?;
        let approach = edges.len();
        edges.extend(read_passage_edges(revision, cuts, path)?);
        paths.insert(
            path.id.as_str(),
            PublishedPath {
                edges,
                approach,
                internal: path.internal_edge_ids.len(),
            },
        );
    }
    if let Some(id) = participants.iter().find(|id| !paths.contains_key(*id)) {
        return Err(invalid(
            ModelFault::RegenerationPlanInconsistent,
            id,
            "missing geometry for conflict maneuver",
        ));
    }
    Ok(paths)
}

fn read_conflicts<'a>(
    artifacts: &super::TopologyArtifacts,
    cuts: &super::LaneCuts,
    traffic: &TrafficPackage,
    pairs: &'a [ControlPair],
) -> Result<Conflicts<'a>> {
    use crate::convert::routes::compiled::checked_revision;

    let revision = checked_revision(&artifacts.network_lfca)?;
    let ids = pairs
        .iter()
        .flat_map(|pair| &pair.gates)
        .map(|(id, _)| id.as_str());
    let paths = published_maneuvers(&revision, cuts, traffic, ids)?;
    Conflicts::published(&revision, &paths)
}

/// 从制品核对每道机动门的解释和各绿灯相位的等级。
fn read_gates(
    artifacts: &super::TopologyArtifacts,
    cuts: &super::LaneCuts,
    traffic: &TrafficPackage,
    admissions: &HashMap<String, SignalAdmission>,
) -> Result<()> {
    use crate::convert::routes::compiled::checked_revision;

    let revision = checked_revision(&artifacts.network_lfca)?;
    let gates = &traffic.signals.maneuver_gates;
    let ids = gates.iter().map(|gate| gate.maneuver_path_id.as_str());
    let paths = published_maneuvers(&revision, cuts, traffic, ids)?;
    phase_evidence::verify_published_gates(&revision, &paths, gates, admissions)
}

/// 所给机动在制品里的车道边。
fn published_maneuvers<'a>(
    revision: &laneflow_static_network::SharedNetworkRevision,
    cuts: &super::LaneCuts,
    traffic: &TrafficPackage,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashMap<Vec<laneflow_static_contract::LaneEdgeOrdinal>, &'a str>> {
    let sources: HashMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|path| (path.id.as_str(), path))
        .collect();
    let mut paths = HashMap::new();
    for id in ids {
        let path = sources.get(id).ok_or_else(|| {
            invalid(
                ModelFault::RegenerationPlanInconsistent,
                id,
                "missing gated maneuver",
            )
        })?;
        // 出口车道切分后，机动自己只到第一个片段。
        let edges = passage_edge_keys(cuts, path)
            .take(path.internal_edge_ids.len() + 2)
            .map(|key| published_edge(revision, &key))
            .collect::<Result<Vec<_>>>()?;
        paths.insert(edges, id);
    }
    Ok(paths)
}

/// 从制品求出各对冲突关系的冲突通行段。有机动在停止线之前就可能接触时，把这些接触写入
/// `contacts`，返回的一条从中取出。有一处后移不能解决时 `contacts` 留空，返回这一处所在路口最先
/// 发现的拒绝。`moved` 是各机动的停止线已经后移的距离。
fn read_conflict_passages<'a>(
    artifacts: &super::TopologyArtifacts,
    cuts: &super::LaneCuts,
    traffic: &TrafficPackage,
    pairs: &'a [ControlPair],
    moved: &HashMap<String, u32>,
    contacts: &mut StopLineContacts,
) -> Result<Vec<JunctionConflict<'a>>> {
    use super::junction_passages::{PassagePath, plan_staged_conflict, stop_line_setbacks};

    use crate::convert::routes::compiled::checked_revision_with_spatial;
    use laneflow_static_network::SpatialBuildOption;

    let revision = checked_revision_with_spatial(
        &artifacts.network_lfca,
        SpatialBuildOption::RetainAvailable,
    )?;
    let vehicles = published_vehicle_bodies(&artifacts.profiles_lfps, &revision, traffic)?;
    let range = super::junction_passages::SizeRange::from_profiles("gate storage", &vehicles)?;
    let paths = read_published_paths(&revision, cuts, traffic, pairs)?;
    let mut gates = HashMap::<&str, Vec<u32>>::new();
    for gate in &traffic.signals.maneuver_gates {
        let id = gate.maneuver_path_id.as_str();
        if paths.contains_key(id) {
            gates.entry(id).or_default().push(gate.transition_index);
        }
    }
    for transitions in gates.values_mut() {
        transitions.sort_unstable();
    }
    // 车辆只在有冲突通行段的门前等候。
    let bound: BTreeSet<_> = pairs
        .iter()
        .flat_map(|pair| &pair.gates)
        .map(|(id, transition)| (id.as_str(), *transition))
        .collect();
    let resolve = |(id, transition): &'a (String, u32), needs_storage: bool| {
        let path = &paths[id.as_str()];
        let PublishedPath {
            edges, approach, ..
        } = path;
        let transitions = gates
            .get(id.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let index = transitions.binary_search(transition).map_err(|_| {
            invalid(
                ModelFault::RegenerationPlanInconsistent,
                id,
                &format!("missing adopted gate at transition {transition}"),
            )
        })?;
        // 机动本地的边界下标加上前缀的片段数，才是这份边表里的下标。
        let shift = u32::try_from(*approach).map_err(|_| {
            invalid(
                ModelFault::RegenerationPlanInconsistent,
                id,
                "conflict gate index overflow",
            )
        })?;
        let boundary = transition
            .checked_add(1)
            .and_then(|local| local.checked_add(shift))
            .ok_or_else(|| {
                invalid(
                    ModelFault::RegenerationPlanInconsistent,
                    id,
                    "conflict gate index overflow",
                )
            })?;
        // 储车从前缀的起点算起。前面另有等候的门时，从最近的一道之后算起。
        let previous = bound
            .range((id.as_str(), 0)..(id.as_str(), *transition))
            .next_back()
            .map_or(0, |(_, gate)| *gate as usize + 1 + approach);
        let buffer = edges.get(previous..boundary as usize).ok_or_else(|| {
            invalid(
                ModelFault::RegenerationPlanInconsistent,
                id,
                "conflict gate outside path",
            )
        })?;
        if needs_storage {
            let available: u64 = buffer.iter().map(|edge| u64::from(edge.length_mm)).sum();
            // 车头可停在门上，此时车尾恰到本段起点也停得下。
            if u64::from(range.length) > available {
                return Err(invalid(
                    ModelFault::GateStorageShort,
                    id,
                    "vehicle does not fit upstream of its adopted gate",
                )
                .rejected(crate::RejectionCode::GateStorage, [id]));
            }
        }
        Ok((
            PassagePath {
                id,
                edges,
                gate_boundary: boundary,
                maneuver_end_boundary: path.connector()[1] + 1,
                connector: path.connector(),
                vehicles: &vehicles,
            },
            transitions
                .get(index + 1)
                .and_then(|next| next.checked_add(1))
                .and_then(|local| local.checked_add(shift)),
            shift,
        ))
    };
    let entries: HashMap<_, _> = (traffic.maneuver_paths.iter())
        .map(|path| (path.id.as_str(), path.entry_edge_id.as_str()))
        .collect();
    // 受来源信号控制的停止线不移动，同一入口车道的其余机动与它共用停止线。
    let controlled: HashSet<_> = (traffic.signals.maneuver_gates.iter())
        .filter(|gate| gate.transition_index == 0 && gate.signal_control.group_id().is_some())
        .filter_map(|gate| entries.get(gate.maneuver_path_id.as_str()))
        .collect();
    // 停止线还能后移的距离。门不在停止线处时，移动停止线不能使门避开接触。
    let movable_mm = |path: &PassagePath<'_, '_>| {
        let at_stop_line = path.gate_boundary as usize == path.connector[0];
        if !at_stop_line || (entries.get(path.id)).is_none_or(|lane| controlled.contains(lane)) {
            return 0;
        }
        let moved = moved.get(path.id).copied().unwrap_or(0);
        u64::from(MAX_SETBACK_MM.saturating_sub(moved))
    };
    let movements: HashMap<_, _> = (traffic.movements.iter())
        .map(|movement| (movement.id.as_str(), movement.junction_id.as_str()))
        .collect();
    let junctions: HashMap<_, _> = (traffic.maneuver_paths.iter())
        .map(|path| (path.id.as_str(), movements[path.movement_id.as_str()]))
        .collect();
    let mut conflicts = Vec::with_capacity(pairs.len());
    for ControlPair {
        gates: [a, b],
        relation,
    } in pairs
    {
        // 冲突双方在同一路口。
        let junction = junctions[a.0.as_str()];
        let sides = resolve(a, true)
            .and_then(|a| Ok([a, resolve(b, *relation == ConflictRelation::OccupancyOnly)?]));
        let [(a, next_a, shift_a), (b, next_b, shift_b)] = match sides {
            Ok(sides) => sides,
            Err(error) => {
                let mut causes = std::mem::take(contacts).causes;
                return Err(causes.remove(junction).unwrap_or(error));
            }
        };
        let geometry = [a.geometry(), b.geometry()];
        let limits = [movable_mm(&a), movable_mm(&b)];
        let passages = plan_staged_conflict(a, b, [next_a, next_b], &mut CONTACT_WORK.clone());
        let mut passages = match passages {
            Ok(passages) => passages,
            Err(error) => {
                let reaches_gate = matches!(
                    error,
                    Error::Validation {
                        fault: crate::CheckFault::PassageReachesGate,
                        ..
                    }
                );
                let ids = geometry.each_ref().map(|path| path.id);
                let needed = reaches_gate
                    .then(|| stop_line_setbacks(geometry, limits, CONTACT_WORK))
                    .and_then(|needed| needed.ok().flatten())
                    .filter(|needed| needed.iter().any(|&setback| setback > 0));
                let Some(needed) = needed else {
                    let mut causes = std::mem::take(contacts).causes;
                    return Err(causes.remove(junction).unwrap_or(error));
                };
                (contacts.causes.entry(junction.to_owned())).or_insert(error);
                for (id, setback) in ids.into_iter().zip(needed).filter(|row| row.1 > 0) {
                    let known = contacts.setbacks.entry(id.to_owned()).or_default();
                    *known = setback.max(*known);
                }
                continue;
            }
        };
        // 证明用的边表带着进口车道的前缀。发布的门和锚点按机动自己的边编号。
        localize_side(&mut passages.first, shift_a)?;
        localize_side(&mut passages.second, shift_b)?;
        conflicts.push(JunctionConflict {
            passages,
            relation: *relation,
        });
    }
    match contacts.causes.pop_first() {
        Some((_, error)) => Err(error),
        None => Ok(conflicts),
    }
}

pub(super) fn add_yield_policy(
    builder: &mut laneflow_compiler::road_editing::RoadEditingSourceModuleBuilder<'_>,
    traffic: &TrafficPackage,
    keys: &HashMap<String, super::PathKeys>,
    policy: YieldPolicy<'_>,
) -> Result<()> {
    use super::junction_yield::{YieldPath, add_junction_yield};
    let first = super::first_gate_transitions(&traffic.signals.maneuver_gates)?;
    let stops: HashMap<_, _> = traffic
        .signals
        .stop_lines
        .iter()
        .map(|stop| (stop.id.as_str(), stop.edge_id.as_str()))
        .collect();
    let paths = traffic
        .signals
        .maneuver_gates
        .iter()
        .map(|gate| {
            let id = gate.maneuver_path_id.as_str();
            Ok(YieldPath {
                source_id: id,
                keys: keys.get(id).ok_or_else(|| {
                    invalid(
                        ModelFault::RegenerationPlanInconsistent,
                        id,
                        "missing LFRE maneuver identity",
                    )
                })?,
                gate_edge: stops
                    .get(gate.stop_line_id.as_str())
                    .copied()
                    .ok_or_else(|| {
                        invalid(
                            ModelFault::RegenerationPlanInconsistent,
                            id,
                            "gate has no stop line",
                        )
                    })?,
                transition_index: gate.transition_index,
                first_transition: first[id],
                signal: match gate.signal_control.group_id() {
                    Some(_) => Some(policy.admissions.get(id).ok_or_else(|| {
                        invalid(
                            ModelFault::SourceSignalEvidence,
                            id,
                            "missing source signal phase authority for gate",
                        )
                    })?),
                    None => None,
                },
            })
        })
        .collect::<Result<Vec<_>>>()?;
    add_junction_yield(
        builder,
        crate::sumo::LUST_FRAME_ID,
        &paths,
        policy.conflicts,
        policy.gap,
    )
}

fn original_arrival_geometry(
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    arrivals: &Arrivals,
) -> BTreeMap<String, (f64, SpatialEdge)> {
    if arrivals.roads.is_empty() {
        return BTreeMap::new();
    }
    let lengths: HashMap<_, _> = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|lane| {
            lane.road
                .as_ref()
                .is_some_and(|id| arrivals.roads.contains_key(id))
        })
        .map(|lane| (lane.id.as_str(), lane.length))
        .collect();
    spatial
        .edges
        .iter()
        .filter_map(|shape| {
            let length = lengths.get(shape.traffic_edge_id.as_str())?;
            Some((shape.traffic_edge_id.clone(), (*length, shape.clone())))
        })
        .collect()
}

/// 一条机动被替换的来源折线，以及替换它的连接在规划点列上的形状。
pub(crate) struct ReplacedManeuver {
    source: Vec<Point>,
    shape: ConnectionShape,
    motorway_taper: bool,
}

impl ReplacedManeuver {
    /// 以发布的点列 `points` 与来源折线对照，其余各项留空。
    fn publish(
        self,
        id: &str,
        connectors: Vec<String>,
        points: &[Point],
    ) -> Result<RegeneratedManeuver> {
        let published: Vec<_> = points
            .iter()
            .map(|p| p.map(|x| f64::from(x as f32)))
            .collect();
        let source_deviation = measure_regenerated(&self.source, &published)
            .map_err(|reason| invalid(ModelFault::RegenerationPlanInconsistent, id, reason))?;
        let published_length_m = arclength(&published);
        Ok(RegeneratedManeuver {
            connectors,
            source_length_m: arclength(&self.source),
            published_length_m,
            source_deviation,
            shape: ConnectionRecord::from(self.shape)
                .with_taper(self.motorway_taper.then_some(published_length_m)),
            vehicles: BTreeMap::new(),
            nominal_width_mm: 0,
            nominal_width_sweep: VehicleSweep::default(),
            nominal_width_excursion: None,
            turn_targets: false,
            stop_line_setback_mm: None,
            interior_gate: None,
            stop_line_wait: None,
            removed_source_yields: Vec::new(),
            signal_ordered_yields: Vec::new(),
            yielding_greens: Vec::new(),
        })
    }
}

pub(super) fn compare_replacements(
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    replacements: &[JunctionReplacement],
) -> Result<BTreeMap<String, ReplacedManeuver>> {
    let paths: HashMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|path| (path.id.as_str(), path))
        .collect();
    let geometry: HashMap<_, _> = spatial
        .edges
        .iter()
        .map(|edge| {
            (
                edge.traffic_edge_id.as_str(),
                edge.centerline.points.as_slice(),
            )
        })
        .collect();
    let points = |id: &str| {
        geometry
            .get(id)
            .copied()
            .filter(|points| points.len() >= 2)
            .ok_or_else(|| {
                invalid(
                    ModelFault::RegenerationPlanInconsistent,
                    id,
                    "missing source geometry for comparison",
                )
            })
    };
    replacements
        .iter()
        .map(|replacement| {
            let id = &replacement.path_id;
            let path = paths.get(id.as_str()).ok_or_else(|| {
                invalid(
                    ModelFault::RegenerationPlanInconsistent,
                    id,
                    "unknown maneuver",
                )
            })?;
            let entry = points(&path.entry_edge_id)?;
            let exit = points(&path.exit_edge_id)?;
            let end = JunctionStation {
                chord: entry.len() - 2,
                fraction: 1.0,
            };
            let start = JunctionStation {
                chord: 0,
                fraction: 0.0,
            };
            let mut source = cut_polyline(
                entry,
                locate(entry, replacement.entry, &path.entry_edge_id)?,
                locate(entry, end, &path.entry_edge_id)?,
            );
            for internal in &path.internal_edge_ids {
                source.extend_from_slice(points(internal)?);
            }
            source.extend(cut_polyline(
                exit,
                locate(exit, start, &path.exit_edge_id)?,
                locate(exit, replacement.exit, &path.exit_edge_id)?,
            ));
            source.dedup();
            let direction = |points: &[Point], station: JunctionStation| {
                let [from, to] = [0, 1].map(|end| points[station.chord + end]);
                std::array::from_fn(|axis| to[axis] - from[axis])
            };
            let ends = [
                direction(entry, replacement.entry),
                direction(exit, replacement.exit),
            ];
            Ok((
                id.clone(),
                ReplacedManeuver {
                    source,
                    shape: ConnectionShape::measure(&replacement.points, ends),
                    motorway_taper: replacement.motorway_taper,
                },
            ))
        })
        .collect()
}

fn approved_curve(points: &[Point]) -> Result<crate::output::geom::RepairedCurve> {
    use laneflow_compiler::road_editing as re;

    let (&first, rest) = points.split_first().ok_or_else(|| {
        invalid(
            ModelFault::RegenerationPlanInconsistent,
            "curve",
            "empty connector",
        )
    })?;
    let segments = rest
        .iter()
        .map(|&p| {
            Ok(re::RoadEditingCurveSegment::line(
                re::RoadEditingPoint3::try_new(p[0], p[1], p[2])?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let quantized_arc_meters = points
        .windows(2)
        .map(|pair| {
            chord(
                pair[0].map(|v| f64::from(v as f32)),
                pair[1].map(|v| f64::from(v as f32)),
            )
        })
        .sum();
    Ok(crate::output::geom::RepairedCurve {
        program: re::RoadEditingCurveProgram::try_new(
            re::RoadEditingPoint3::try_new(first[0], first[1], first[2])?,
            segments,
        )?,
        quantized_arc_meters,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(error: &Error) -> ModelFault {
        error.model_fault().expect("model fault").0
    }

    #[test]
    fn opposite_attachments_overlap_unless_the_arrival_is_before_the_departure() {
        // 一条 20 m 的共用车道：上游连接在 arrival 处接回，下游连接从 departure 处接出。
        let lane = [[-10.0, 0.0, 0.0], [10.0, 0.0, 0.0]];
        let at = |fraction| JunctionStation { chord: 0, fraction };
        assert_eq!(
            overlapping_attachments(&lane, at(0.25), at(0.5), "lane").unwrap(),
            None
        );
        assert_eq!(
            overlapping_attachments(&lane, at(0.75), at(0.5), "lane").unwrap(),
            Some(([15.0, 10.0], 20.0))
        );
        // 两个接点重合时，中间没有可保留的车道，同样算重叠。
        assert_eq!(
            overlapping_attachments(&lane, at(0.5), at(0.5), "lane").unwrap(),
            Some(([10.0, 10.0], 20.0))
        );
    }

    fn source_yield_fixture(
        response: &str,
        cont: Option<bool>,
        helper: Option<&str>,
    ) -> (
        crate::convert::junction::NormalizedTopology,
        RequestBindings,
    ) {
        bind_source(&source_yield_network(response, cont, helper))
    }

    fn bind_source(
        network: &crate::sumo::SumoNetwork,
    ) -> (
        crate::convert::junction::NormalizedTopology,
        RequestBindings,
    ) {
        use crate::convert::junction::{StubWeldGate, normalize_junctions};

        let topology = normalize_junctions(network, &StubWeldGate::Unrestricted).unwrap();
        let requests = RequestBindings::new(network, &topology);
        (topology, requests)
    }

    fn source_yield_network(
        response: &str,
        cont: Option<bool>,
        helper: Option<&str>,
    ) -> crate::sumo::SumoNetwork {
        let cont = cont.map_or(String::new(), |enabled| {
            format!(r#" cont="{}""#, u8::from(enabled))
        });
        let mut xml = include_str!("../../../tests/fixtures/minimal/t-junction.net.xml")
            .replace(r#"type="traffic_light""#, r#"type="priority""#)
            .replace(r#" tl="J" linkIndex="0""#, "")
            .replace(r#" tl="J" linkIndex="1""#, "")
            .replace(
                r#"request index="0" response="00" foes="00" cont="0""#,
                &format!(r#"request index="0" response="{response}" foes="10"{cont}"#),
            )
            .replace(
                r#"request index="1" response="00" foes="00""#,
                r#"request index="1" response="00" foes="01""#,
            );
        if let Some(incoming) = helper {
            let internal = format!(
                r#"
                <edge id=":J_2" function="internal">
                    <lane id=":J_2_0" index="0" speed="13.89" length="5.00" shape="6811.88,5727.52 6816.88,5727.52"/>
                </edge>
                <junction id=":J_2_0" type="internal" incLanes="{incoming}" intLanes=":J_1_0"/>
            "#
            );
            xml = xml
                .replace(
                    "6806.88,5727.52 6811.88,5727.52 6816.88,5727.52",
                    "6806.88,5727.52 6811.88,5727.52",
                )
                .replace(r#"intLanes=":J_0_0 :J_1_0""#, r#"intLanes=":J_2_0 :J_1_0""#)
                .replace("<tlLogic", &format!("{internal}<tlLogic"))
                .replace(
                    r#"<connection from=":J_0" to="east" fromLane="0" toLane="0""#,
                    r#"<connection from=":J_2" to="east" fromLane="0" toLane="0"/>
                       <connection from=":J_0" to="east" fromLane="0" toLane="0" via=":J_2_0""#,
                );
        }
        crate::sumo::parse_sumo_network_xml(&xml).unwrap()
    }

    fn qualify_fixture(
        topology: &crate::convert::junction::NormalizedTopology,
        requests: &RequestBindings,
    ) -> Result<Vec<(String, String)>> {
        qualify_full_network_source(
            &topology.maneuver_paths,
            &Signals {
                stop_lines: Vec::new(),
                maneuver_gates: Vec::new(),
                groups: Vec::new(),
                controllers: Vec::new(),
            },
            &[],
            requests,
            SourceControls::Enforced,
        )
    }

    #[test]
    fn full_network_rejects_unbound_or_distinct_interior_obligations() {
        let (topology, requests) = source_yield_fixture("10", Some(true), None);
        let error = qualify_fixture(&topology, &requests).unwrap_err();
        assert_eq!(kind(&error), ModelFault::ContinuationUnbound, "{error}");

        let (topology, requests) = source_yield_fixture("10", Some(false), Some(":J_0_0 west_0"));
        let error = qualify_fixture(&topology, &requests).unwrap_err();
        assert_eq!(
            kind(&error),
            ModelFault::ContinuationNeedsBothStages,
            "{error}"
        );

        for (response, incoming, approaching) in [("00", ":J_0_0 west_0", 1), ("10", ":J_0_0", 0)] {
            let (topology, requests) = source_yield_fixture(response, Some(true), Some(incoming));
            let error = qualify_fixture(&topology, &requests).unwrap_err();
            assert_eq!(
                kind(&error),
                ModelFault::ContinuationApproachDiffers,
                "{error}"
            );
            // 说明文字给出各类义务的数量。
            assert!(
                error
                    .to_string()
                    .contains(&format!("approaching paths {approaching}")),
                "{error}"
            );
        }
    }

    /// 逐来源组核查在裁剪后的网络上重新绑定来源控制。裁到一个路口时，它的内部结点
    /// 随它保留，续行证据和资格结果与裁剪前相同。
    #[test]
    fn slicing_to_a_junction_keeps_its_source_continuation_evidence() {
        let observe = |network: &crate::sumo::SumoNetwork| {
            let (topology, requests) = bind_source(network);
            let continuations: Vec<_> = topology
                .maneuver_paths
                .iter()
                .map(|path| {
                    (
                        path.id.clone(),
                        format!("{:?}", requests.source_continuation(&path.id)),
                    )
                })
                .collect();
            let qualified =
                qualify_fixture(&topology, &requests).map_err(|error| error.to_string());
            (continuations, qualified)
        };
        let helper = Some(":J_0_0 west_0");
        for (cont, helper, evidence, qualifies) in [
            // 来源允许驶入并在内部续行：证据完整，资格通过。
            (Some(true), helper, "Complete", true),
            // 有内部续行义务而来源不允许驶入：证据完整，资格被拒。
            (Some(false), helper, "Complete", false),
            // 没有内部结点：没有续行。
            (Some(false), None, "Absent", true),
        ] {
            let network = source_yield_network("10", cont, helper);
            let sliced = network.for_junction_owners(&["J"]);
            assert_eq!(
                sliced
                    .junctions
                    .iter()
                    .filter(|junction| junction.junction_type == "internal")
                    .count(),
                usize::from(helper.is_some())
            );

            let whole = observe(&network);
            let (continuations, qualified) = &whole;
            assert!(
                continuations
                    .iter()
                    .any(|(path, found)| path.contains("to-east") && found.starts_with(evidence)),
                "{continuations:?}"
            );
            assert_eq!(qualified.is_ok(), qualifies, "{qualified:?}");
            assert_eq!(observe(&sliced), whole);
        }

        // 其他路口的内部结点不随所选路口保留。
        let elsewhere =
            source_yield_network("10", Some(true), helper).for_junction_owners(&["not-a-junction"]);
        assert!(elsewhere.junctions.is_empty());
    }

    #[test]
    fn full_network_requires_exact_replacement_coverage_and_source_surfaces() {
        let paths = ["path-a", "path-b"].map(|id| ManeuverPath {
            id: id.to_owned(),
            movement_id: "movement".to_owned(),
            entry_edge_id: "entry".to_owned(),
            exit_edge_id: "exit".to_owned(),
            internal_edge_ids: Vec::new(),
        });
        let replacement = |id: &str, with_surface: bool| JunctionReplacement {
            curves: Vec::new(),
            path_id: id.to_owned(),
            entry: JunctionStation {
                chord: 0,
                fraction: 1.0,
            },
            exit: JunctionStation {
                chord: 0,
                fraction: 0.0,
            },
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            motorway_taper: false,
            stop_setback_mm: None,
            sweep_surface: with_surface
                .then(|| std::array::from_fn(|_| vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]])),
        };
        for (plans, expected) in [
            (
                vec![replacement("path-a", true)],
                ModelFault::ReplacementMissing,
            ),
            (
                vec![replacement("path-a", true), replacement("path-a", true)],
                ModelFault::ReplacementDuplicate,
            ),
            (
                vec![replacement("path-a", true), replacement("extra", true)],
                ModelFault::ReplacementWithoutManeuver,
            ),
            (
                vec![replacement("path-a", true), replacement("path-b", false)],
                ModelFault::SweepSurfaceMissing,
            ),
        ] {
            let error = validate_complete_replacements(&paths, &plans).unwrap_err();
            assert_eq!(kind(&error), expected, "{error}");
        }
        let plans = [replacement("path-b", true), replacement("path-a", true)];
        validate_complete_replacements(&paths, &plans).unwrap();
    }

    #[test]
    fn same_chord_can_be_clipped_at_both_ends() {
        let points = [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [10.0, 0.0, 0.0]];
        let start = locate(
            &points,
            JunctionStation {
                chord: 0,
                fraction: 0.25,
            },
            "lane",
        )
        .unwrap();
        let end = locate(
            &points,
            JunctionStation {
                chord: 0,
                fraction: 0.75,
            },
            "lane",
        )
        .unwrap();
        assert_eq!(
            cut_polyline(&points, start, end),
            [[1.25, 0.0, 0.0], [3.75, 0.0, 0.0]]
        );
    }

    #[test]
    fn source_foldback_is_reported_without_rejecting_regenerated_geometry() {
        let source = [
            [0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
        ];
        let published = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0]];
        assert!(crate::output::source_shape::measure(&source, &published, &[]).is_err());
        let report = measure_regenerated(&source, &published).unwrap();
        assert!((report.upper_m - 1.5).abs() < 1e-9);
        assert_eq!(report.source_fraction, 0.375);
    }
}
