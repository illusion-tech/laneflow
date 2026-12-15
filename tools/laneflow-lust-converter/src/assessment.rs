//! 逐来源组核查。
//!
//! 整网转换在第一处拒绝停止，只能给出一个原因。这里把来源网络按来源组逐一裁出，
//! 各自走一遍正式的转换流程，给出每个来源组的结果和拒绝类别，并对转换成功的来源组
//! 从制品读回车道几何，做独立于生成流程的校验。另在不裁剪的整网上逐条机动核查连接
//! 规划和来源控制，每条机动列出全部发现。
//!
//! 结果只用于核查。裁剪后的网络缺少外围路口，跨来源组的车道对不参加核对，
//! 所以转换成功的来源组数是整网结果的上界。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use laneflow_static_network::{SharedNetworkRevision, SpatialBuildOption};
use serde::Serialize;

use crate::{
    DirectionProfile, RejectionCode, Result, SourceShapeRecovery,
    config::Delivery,
    convert::{
        arrival::Arrivals,
        inputs::VerifiedInputs,
        junction::network_regeneration::maneuver_survey::{
            ManeuverRow as SurveyRow, ManeuverSurvey, MissingReason, Turn,
        },
        population::select_population,
        routes::{
            compiled::{checked_revision_with_spatial, edge_ordinal_by_key},
            validate_population_route_edges,
        },
        topology::{
            SourceGroup, TopologyConvertOptions, convert_network_packages_with_splice,
            normalize_network, regeneration_groups, survey_maneuvers,
        },
    },
    lane_checks::{self, Point},
    output::{
        emit::{
            LaneCuts, SUMO_LANE_WIDTH_METERS, edge_key,
            junction_regeneration::{JunctionSplice, SourceControls},
        },
        geom::ReportSource,
    },
    source::recheck_source_revision,
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork, SumoTlLogic},
    verify_source,
};

/// 核查哪一种路口几何。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JunctionGeometry {
    /// 全网路口重新生成，即可执行转换的流程。
    #[default]
    Regenerated,
    /// 沿用来源的路口内部车道，不重新生成。
    Source,
}

impl std::str::FromStr for JunctionGeometry {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "regenerated" => Ok(Self::Regenerated),
            "source" => Ok(Self::Source),
            other => Err(format!("expected regenerated or source, got {other:?}")),
        }
    }
}

/// 逐来源组核查的选项。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GroupAssessmentOptions {
    pub direction_profile: DirectionProfile,
    pub source_shape_recovery: SourceShapeRecovery,
    pub junction_geometry: JunctionGeometry,
    /// 跳过来源控制检查，查看几何、交会与读回的结果。跳过后各组的制品不绑定让行，
    /// 只用于核查。只对重新生成的路口几何有意义。
    pub skip_source_controls: bool,
    /// 外部车道的发布几何离来源折线的横向距离上限，单位毫米。给出后报告超限的车道数。
    pub lane_deviation_limit_mm: Option<u32>,
}

/// 全部来源组的核查结果，按来源组的确定顺序排列。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupAssessment {
    format_version: &'static str,
    direction_profile: DirectionProfile,
    junction_geometry: JunctionGeometry,
    source_controls: &'static str,
    summary: Summary,
    lanes: LaneReport,
    /// 整网逐条机动的核查。只在核查重新生成的路口几何时给出。
    #[serde(skip_serializing_if = "Option::is_none")]
    maneuvers: Option<ManeuverReport>,
    groups: Vec<GroupOutcome>,
}

/// 整网逐条机动的核查结果。它在不裁剪的来源网络上取得，与逐来源组的转换结果相互独立：
/// 连接规划不经来源控制前检，来源控制检查不在第一处停止。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManeuverReport {
    total: usize,
    /// 取得满足几何资格的连接的机动数。
    connected: usize,
    /// 没有取得连接的机动数，按原因。
    without_connection: BTreeMap<&'static str, usize>,
    /// 来源控制检查的各类发现所涉的机动数。一条机动可以有多类发现。
    source_control_findings: BTreeMap<&'static str, usize>,
    /// 来源控制检查没有发现的机动数。
    without_source_control_findings: usize,
    /// 取得连接且来源控制检查没有发现的机动数。
    clear: usize,
    /// 全部机动都取得连接的来源组数。
    connected_groups: usize,
    /// 全部机动的来源控制检查都没有发现的来源组数。
    groups_without_source_control_findings: usize,
    /// 全部机动都取得连接且来源控制检查没有发现的来源组数。
    clear_groups: usize,
    rows: Vec<ManeuverOutcome>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManeuverOutcome {
    id: String,
    junction: String,
    /// 所属来源组在 `groups` 里的序号。
    group: usize,
    turn: Turn,
    connection: Connection,
    source_controls: Vec<RejectionCode>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum Connection {
    Planned,
    #[serde(rename_all = "camelCase")]
    Missing {
        /// `junction`：所属路口在规划前即被拒绝；`attachment`：进出车道上没有可用的接点；
        /// `candidates`：候选都未通过。
        reason: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        candidates: Option<CandidateRejections>,
    },
}

/// 候选未通过的次数，按原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CandidateRejections {
    outside_surface: usize,
    unproven: usize,
    invalid: usize,
    work_limit: usize,
}

impl ManeuverReport {
    fn new(survey: ManeuverSurvey) -> Self {
        let connected = |row: &SurveyRow| row.missing.is_none();
        let unremarked = |row: &SurveyRow| row.source_controls.is_empty();
        let mut report = Self {
            total: survey.maneuvers.len(),
            connected: survey.planned(),
            without_connection: BTreeMap::new(),
            source_control_findings: BTreeMap::new(),
            without_source_control_findings: survey
                .maneuvers
                .iter()
                .filter(|row| unremarked(row))
                .count(),
            clear: survey
                .maneuvers
                .iter()
                .filter(|row| connected(row) && unremarked(row))
                .count(),
            connected_groups: survey.groups_where(connected),
            groups_without_source_control_findings: survey.groups_where(unremarked),
            clear_groups: survey.groups_where(|row| connected(row) && unremarked(row)),
            rows: Vec::with_capacity(survey.maneuvers.len()),
        };
        for row in survey.maneuvers {
            for code in &row.source_controls {
                *report
                    .source_control_findings
                    .entry(code.stable_name())
                    .or_default() += 1;
            }
            let connection = match row.missing {
                None => Connection::Planned,
                Some(reason) => {
                    let (reason, message, candidates) = match reason {
                        MissingReason::Owner(message) => ("junction", Some(message), None),
                        MissingReason::Attachment(message) => ("attachment", Some(message), None),
                        MissingReason::Candidates(
                            [outside_surface, unproven, invalid, work_limit],
                        ) => (
                            "candidates",
                            None,
                            Some(CandidateRejections {
                                outside_surface,
                                unproven,
                                invalid,
                                work_limit,
                            }),
                        ),
                    };
                    *report.without_connection.entry(reason).or_default() += 1;
                    Connection::Missing {
                        reason,
                        message,
                        candidates,
                    }
                }
            };
            report.rows.push(ManeuverOutcome {
                id: row.path_id,
                junction: row.owner,
                group: row.group,
                turn: row.turn,
                connection,
                source_controls: row.source_controls.into_iter().collect(),
            });
        }
        report
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    groups: usize,
    maneuvers: usize,
    converted_groups: usize,
    converted_maneuvers: usize,
    /// 各拒绝类别下的来源组数和机动数。每个来源组只计第一处拒绝。
    rejected: BTreeMap<&'static str, Tally>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
struct Tally {
    groups: usize,
    maneuvers: usize,
}

/// 转换成功的来源组里，外部车道发布几何的独立校验结果。
///
/// 一条车道两端各属一个来源组，可能被读回两次，这里按车道标识合并，取较差的一次。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LaneReport {
    /// 读回了发布几何的外部车道数。
    checked: usize,
    /// 在制品里没有找到发布片段的外部车道数。
    unresolved: usize,
    /// 发布几何离来源折线的最大横向距离不小于各阈值的车道数。
    deviation_at_least: BTreeMap<&'static str, usize>,
    max_deviation_mm: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit_mm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    over_limit: Option<usize>,
    /// 参加核对的车道对：同一道路的相邻车道，以及对向道路的内侧车道。
    pairs_checked: usize,
    /// 来源里路幅分离、发布后路幅重叠超过 10 mm 的车道对数。
    new_overlaps: usize,
    max_overlap_mm: u32,
    /// 偏离不小于 50 mm 的车道，按车道标识排列。
    deviations: Vec<LaneDeviation>,
    overlaps: Vec<LaneOverlap>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LaneDeviation {
    lane: String,
    deviation_mm: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LaneOverlap {
    lanes: [String; 2],
    /// 来源里两条路幅之间的间隙。
    source_gap_mm: u32,
    /// 发布后两条路幅重叠的深度。
    published_overlap_mm: u32,
}

/// 一个来源组的结果。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupOutcome {
    index: usize,
    junctions: Vec<String>,
    maneuvers: usize,
    #[serde(flatten)]
    result: GroupResult,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum GroupResult {
    #[serde(rename_all = "camelCase")]
    Converted { published_maneuvers: u64 },
    Rejected {
        code: RejectionCode,
        subjects: Vec<String>,
        /// 编译器给出的诊断代码，按出现次序，不重复。
        #[serde(skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<&'static str>,
        message: String,
    },
}

impl GroupResult {
    fn rejected(error: &crate::Error) -> Self {
        let (code, subjects) = error.rejection();
        let mut diagnostics = Vec::new();
        for diagnostic in error.compiler_diagnostics() {
            let name = diagnostic.code().as_str();
            if !diagnostics.contains(&name) {
                diagnostics.push(name);
            }
        }
        Self::Rejected {
            code,
            subjects,
            diagnostics,
            message: error.to_string(),
        }
    }
}

const DEVIATION_THRESHOLDS_MM: [(u32, &str); 4] = [
    (50, "50mm"),
    (300, "300mm"),
    (500, "500mm"),
    (1_000, "1000mm"),
];
/// 路幅重叠不超过这个深度不计为新增重叠，留给规范坐标的量化。
const OVERLAP_TOLERANCE_MM: i64 = 10;

impl GroupAssessment {
    /// 来源组总数。
    #[must_use]
    pub fn groups(&self) -> usize {
        self.summary.groups
    }

    /// 转换成功并通过读回的来源组数。
    #[must_use]
    pub fn converted_groups(&self) -> usize {
        self.summary.converted_groups
    }

    /// 某一拒绝类别下的来源组数。
    #[must_use]
    pub fn rejected_groups(&self, code: RejectionCode) -> usize {
        self.summary
            .rejected
            .get(code.stable_name())
            .map_or(0, |tally| tally.groups)
    }

    /// 读回了发布几何的外部车道数。
    #[must_use]
    pub fn lanes_checked(&self) -> usize {
        self.lanes.checked
    }

    /// 发布几何离来源折线的最大横向距离，单位毫米。
    #[must_use]
    pub fn max_lane_deviation_mm(&self) -> u32 {
        self.lanes.max_deviation_mm
    }

    /// 来源里路幅分离、发布后路幅重叠的车道对数。
    #[must_use]
    pub fn new_lane_overlaps(&self) -> usize {
        self.lanes.new_overlaps
    }

    /// 整网逐条机动的核查里，机动总数和取得连接的机动数。没有做这项核查时为 `None`。
    #[must_use]
    pub fn maneuvers_connected(&self) -> Option<(usize, usize)> {
        self.maneuvers
            .as_ref()
            .map(|report| (report.connected, report.total))
    }

    /// 来源控制检查有某一类发现的机动数。
    #[must_use]
    pub fn maneuvers_with_finding(&self, code: RejectionCode) -> usize {
        self.maneuvers.as_ref().map_or(0, |report| {
            report
                .source_control_findings
                .get(code.stable_name())
                .copied()
                .unwrap_or(0)
        })
    }
}

/// 核验固定 LuST 输入，逐来源组走转换流程并出具结果。
///
/// # Errors
///
/// 来源、人口或到达站位不可用，或来源组无法划分时返回错误。单个来源组的拒绝
/// 保留在结果中，不作为错误返回。
pub fn assess_groups(
    source_dir: &Path,
    options: GroupAssessmentOptions,
) -> Result<GroupAssessment> {
    let verified = verify_source(source_dir)?;
    let input = VerifiedInputs::read(
        &verified,
        Delivery::Executable,
        options.direction_profile,
        options.source_shape_recovery,
    )?;
    recheck_source_revision(verified.source_dir())?;
    let population =
        select_population(&input.vehicles, input.options.require_lust_population_count)?;
    validate_population_route_edges(&input.network, &population)?;
    let arrivals = Arrivals::from_population(&input.network, &population)?;
    assess_network(
        &Source {
            network: &input.network,
            signals: &input.signals,
            profiles: input.profiles.rows(),
            arrivals: &arrivals,
            report_source: &input.source,
        },
        &input.options,
        options,
    )
}

pub(crate) struct Source<'a> {
    pub network: &'a SumoNetwork,
    pub signals: &'a [SumoTlLogic],
    pub profiles: &'a [crate::output::model::VehicleProfile],
    pub arrivals: &'a Arrivals,
    pub report_source: &'a ReportSource,
}

/// 一个来源组里读回的车道校验数据，合并前的原始行。
#[derive(Default)]
struct LaneRows {
    deviations_mm: Vec<(String, u32)>,
    unresolved: Vec<String>,
    /// 车道对、来源路幅间隙、发布路幅间隙，单位毫米。负值是重叠。
    gaps_mm: Vec<([String; 2], i64, i64)>,
}

pub(crate) fn assess_network(
    source: &Source<'_>,
    conversion: &TopologyConvertOptions,
    options: GroupAssessmentOptions,
) -> Result<GroupAssessment> {
    let mut conversion = conversion.clone();
    conversion.emit_infeasibility_report = false;
    conversion.regenerate_junction_geometry =
        options.junction_geometry == JunctionGeometry::Regenerated;
    conversion.source_controls = if options.skip_source_controls {
        SourceControls::SkippedForAssessment
    } else {
        SourceControls::Enforced
    };
    let topology = normalize_network(source.network, &conversion, source.report_source)?;
    let groups = regeneration_groups(source.network, &topology, source.signals, source.arrivals)?;
    let maneuvers = match options.junction_geometry {
        JunctionGeometry::Regenerated => Some(ManeuverReport::new(survey_maneuvers(
            source.network,
            &topology,
            source.signals,
            source.profiles,
            &conversion,
            source.report_source,
            source.arrivals,
        )?)),
        JunctionGeometry::Source => None,
    };

    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(groups.len().max(1));
    // 每个来源组独立转换，结果按来源组序号归位，与线程数和完成顺序无关。
    let mut rows: Vec<(GroupOutcome, LaneRows)> = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                threads.spawn(|| {
                    let mut rows = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(group) = groups.get(index) else {
                            break;
                        };
                        let (result, lanes) = assess_group(source, &conversion, group);
                        rows.push((
                            GroupOutcome {
                                index,
                                junctions: group.junctions.iter().cloned().collect(),
                                maneuvers: group.maneuvers,
                                result,
                            },
                            lanes,
                        ));
                    }
                    rows
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("assessment worker"))
            .collect()
    });
    rows.sort_by_key(|(outcome, _)| outcome.index);

    let mut summary = Summary {
        groups: rows.len(),
        ..Summary::default()
    };
    let mut lane_rows = Vec::with_capacity(rows.len());
    let mut outcomes = Vec::with_capacity(rows.len());
    for (outcome, lanes) in rows {
        summary.maneuvers += outcome.maneuvers;
        match &outcome.result {
            GroupResult::Converted { .. } => {
                summary.converted_groups += 1;
                summary.converted_maneuvers += outcome.maneuvers;
            }
            GroupResult::Rejected { code, .. } => {
                let tally = summary.rejected.entry(code.stable_name()).or_default();
                tally.groups += 1;
                tally.maneuvers += outcome.maneuvers;
            }
        }
        outcomes.push(outcome);
        lane_rows.push(lanes);
    }
    Ok(GroupAssessment {
        format_version: "0.4",
        direction_profile: options.direction_profile,
        junction_geometry: options.junction_geometry,
        source_controls: match (options.junction_geometry, conversion.source_controls) {
            (JunctionGeometry::Source, _) => "notApplicable",
            (_, SourceControls::Enforced) => "enforced",
            (_, SourceControls::SkippedForAssessment) => "skipped",
        },
        summary,
        lanes: lane_report(lane_rows, options.lane_deviation_limit_mm),
        maneuvers,
        groups: outcomes,
    })
}

fn lane_report(rows: Vec<LaneRows>, limit_mm: Option<u32>) -> LaneReport {
    let mut deviations: BTreeMap<String, u32> = BTreeMap::new();
    let mut unresolved: HashSet<String> = HashSet::new();
    let mut gaps: BTreeMap<[String; 2], (i64, i64)> = BTreeMap::new();
    for group in rows {
        for (lane, deviation) in group.deviations_mm {
            let worst = deviations.entry(lane).or_default();
            *worst = (*worst).max(deviation);
        }
        unresolved.extend(group.unresolved);
        for (lanes, source_gap, published_gap) in group.gaps_mm {
            let row = gaps.entry(lanes).or_insert((source_gap, published_gap));
            if published_gap < row.1 {
                *row = (source_gap, published_gap);
            }
        }
    }
    unresolved.retain(|lane| !deviations.contains_key(lane));
    let overlaps: Vec<_> = gaps
        .iter()
        .filter(|(_, (source_gap, published_gap))| {
            *source_gap >= 0 && *published_gap < -OVERLAP_TOLERANCE_MM
        })
        .map(|(lanes, (source_gap, published_gap))| LaneOverlap {
            lanes: lanes.clone(),
            source_gap_mm: u32::try_from(*source_gap).unwrap_or(u32::MAX),
            published_overlap_mm: u32::try_from(-published_gap).unwrap_or(u32::MAX),
        })
        .collect();
    LaneReport {
        checked: deviations.len(),
        unresolved: unresolved.len(),
        deviation_at_least: DEVIATION_THRESHOLDS_MM
            .iter()
            .map(|&(threshold, name)| {
                (
                    name,
                    deviations.values().filter(|&&d| d >= threshold).count(),
                )
            })
            .collect(),
        max_deviation_mm: deviations.values().copied().max().unwrap_or(0),
        limit_mm,
        over_limit: limit_mm.map(|limit| deviations.values().filter(|&&d| d > limit).count()),
        pairs_checked: gaps.len(),
        new_overlaps: overlaps.len(),
        max_overlap_mm: overlaps
            .iter()
            .map(|row| row.published_overlap_mm)
            .max()
            .unwrap_or(0),
        deviations: deviations
            .into_iter()
            .filter(|&(_, deviation)| deviation >= DEVIATION_THRESHOLDS_MM[0].0)
            .map(|(lane, deviation_mm)| LaneDeviation { lane, deviation_mm })
            .collect(),
        overlaps,
    }
}

fn assess_group(
    source: &Source<'_>,
    conversion: &TopologyConvertOptions,
    group: &SourceGroup,
) -> (GroupResult, LaneRows) {
    let mut network = source.network.clone();
    let junctions: Vec<&str> = group
        .junctions
        .iter()
        .map(|id| id.strip_prefix(SUMO_ID_PREFIX).unwrap_or(id))
        .collect();
    network.retain_junction_owners(&junctions);
    let controllers: HashSet<String> = network
        .connections
        .iter()
        .filter_map(|link| link.tl_id.clone())
        .collect();
    network
        .tl_logics
        .retain(|logic| controllers.contains(&logic.id));
    let programs: Vec<SumoTlLogic> = source
        .signals
        .iter()
        .filter(|logic| controllers.contains(&logic.id))
        .cloned()
        .collect();
    let roads: HashSet<&str> = network.edges.iter().map(|edge| edge.id.as_str()).collect();
    let arrivals = source.arrivals.on_roads(|road| roads.contains(road));

    // 转换里的断言失败也只记在这个来源组上，其余来源组照常核查。
    let converted = catch_unwind(AssertUnwindSafe(|| {
        let (artifacts, cuts, splice) = convert_network_packages_with_splice(
            &network,
            &programs,
            source.profiles,
            conversion,
            source.report_source.clone(),
            &arrivals,
        )?;
        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )?;
        let lanes = check_lanes(&network, &revision, &cuts, splice.as_ref())?;
        Ok::<_, crate::Error>((artifacts.counts.maneuver_paths, lanes))
    }));
    match converted {
        Ok(Ok((published_maneuvers, lanes))) => (
            GroupResult::Converted {
                published_maneuvers,
            },
            lanes,
        ),
        Ok(Err(error)) => (GroupResult::rejected(&error), LaneRows::default()),
        Err(panic) => (
            GroupResult::Rejected {
                code: RejectionCode::Unclassified,
                subjects: Vec::new(),
                diagnostics: Vec::new(),
                message: format!(
                    "conversion panicked: {}",
                    panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("no message")
                ),
            },
            LaneRows::default(),
        ),
    }
}

/// 把来源组里每条外部车道的发布片段从制品读回，量它离来源的偏离，并核对
/// 同一道路的相邻车道和对向道路的内侧车道之间的路幅间隙。
fn check_lanes(
    network: &SumoNetwork,
    revision: &SharedNetworkRevision,
    cuts: &LaneCuts,
    splice: Option<&JunctionSplice>,
) -> Result<LaneRows> {
    let origin = network.location.canonical_origin()?;
    let geometry = revision.spatial().and_then(|spatial| spatial.lane_pose());
    let published_edge = |key: &str| -> Option<Vec<Point>> {
        let points = geometry?
            .lane_geometry(edge_ordinal_by_key(revision, key)?)?
            .points();
        Some(
            points
                .iter()
                .map(|point| [f64::from(point.x), f64::from(point.z)])
                .collect(),
        )
    };
    // 一条来源车道的发布片段：到达站位切出的各段，以及路口重新生成后保留的各段。
    let mut retained: HashMap<&str, Vec<&str>> = HashMap::new();
    for (fragment, part) in splice.iter().flat_map(|splice| &splice.source_parts) {
        retained
            .entry(part.lane.as_str())
            .or_default()
            .push(fragment.as_str());
    }
    let fragments = |lane_id: &str| -> Vec<Vec<Point>> {
        let mut holders = vec![lane_id];
        holders.extend(retained.get(lane_id).into_iter().flatten().copied());
        let mut keys: Vec<String> = Vec::new();
        for holder in holders {
            keys.extend(cuts.lane(holder).iter().map(|cut| cut.key.clone()));
            keys.push(edge_key(holder));
        }
        keys.sort();
        keys.dedup();
        keys.iter().filter_map(|key| published_edge(key)).collect()
    };

    struct Checked<'a> {
        lane: &'a SumoLane,
        source: Vec<Point>,
        published: Vec<Vec<Point>>,
        width_m: f64,
    }
    let mut rows = LaneRows::default();
    let mut checked: Vec<Checked<'_>> = Vec::new();
    for lane in network.lanes.iter().filter(|lane| !lane.function_internal) {
        let id = lane.laneflow_id();
        let published = fragments(&id);
        if published.is_empty() {
            rows.unresolved.push(id);
            continue;
        }
        let source = lane
            .shape
            .iter()
            .map(|&point| {
                network
                    .location
                    .canonical_point(origin, point)
                    .map(|[x, _, z]| [x, z])
            })
            .collect::<Result<Vec<Point>>>()?;
        let deviation = lane_checks::lateral_deviation(&published, &source);
        rows.deviations_mm.push((id, millimetres(deviation)));
        checked.push(Checked {
            lane,
            source,
            published,
            width_m: lane
                .width
                .map(|width| width.to_f64())
                .transpose()?
                .unwrap_or(SUMO_LANE_WIDTH_METERS),
        });
    }

    let ends: HashMap<&str, (Option<&str>, Option<&str>)> = network
        .edges
        .iter()
        .map(|edge| {
            (
                edge.id.as_str(),
                (
                    edge.from_junction_id.as_deref(),
                    edge.to_junction_id.as_deref(),
                ),
            )
        })
        .collect();
    let mut by_road: BTreeMap<&str, Vec<&Checked<'_>>> = BTreeMap::new();
    for row in &checked {
        by_road
            .entry(row.lane.edge_id.as_str())
            .or_default()
            .push(row);
    }
    for lanes in by_road.values_mut() {
        lanes.sort_by_key(|row| row.lane.index);
    }
    let mut pairs: Vec<[&Checked<'_>; 2]> = Vec::new();
    for (road, lanes) in &by_road {
        pairs.extend(
            lanes
                .windows(2)
                .filter(|pair| pair[0].lane.index + 1 == pair[1].lane.index)
                .map(|pair| [pair[0], pair[1]]),
        );
        // 对向道路只取一次，并且只比较两侧最内侧的车道。
        let Some(&(Some(from), Some(to))) = ends.get(road) else {
            continue;
        };
        for (other, opposite) in &by_road {
            if road < other
                && ends.get(other) == Some(&(Some(to), Some(from)))
                && let (Some(a), Some(b)) = (lanes.last(), opposite.last())
            {
                pairs.push([a, b]);
            }
        }
    }
    for [a, b] in pairs {
        let reach = (a.width_m + b.width_m) * 0.5;
        let source_gap = lane_checks::min_distance(
            std::slice::from_ref(&a.source),
            std::slice::from_ref(&b.source),
        ) - reach;
        let published_gap = lane_checks::min_distance(&a.published, &b.published) - reach;
        let mut lanes = [a.lane.laneflow_id(), b.lane.laneflow_id()];
        lanes.sort();
        rows.gaps_mm.push((
            lanes,
            signed_millimetres(source_gap),
            signed_millimetres(published_gap),
        ));
    }
    Ok(rows)
}

fn millimetres(metres: f64) -> u32 {
    // 偏离量非负；无法计算时记为最大值，使它出现在报告里。
    if metres.is_finite() {
        (metres * 1_000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        u32::MAX
    }
}

fn signed_millimetres(metres: f64) -> i64 {
    if metres.is_finite() {
        (metres * 1_000.0).round() as i64
    } else {
        i64::MAX
    }
}

#[cfg(test)]
mod tests {
    use laneflow_compiler::RigidTwoAxleGeometryInput;

    use super::*;
    use crate::convert::profiles::VehicleProfiles;

    /// 两个互不相连的路口：`J` 只有一条直行；`K` 有两条相交的直行，其中一条让行。
    const NETWORK: &str = r#"<net>
          <location netOffset="0,0" convBoundary="-100,-100,300,100"/>
          <edge id="W" from="w" to="J"><lane id="W_0" index="0" length="28" speed="5" shape="-40,0 -12,0"/></edge>
          <edge id="E" from="J" to="e"><lane id="E_0" index="0" length="28" speed="5" shape="12,0 40,0"/></edge>
          <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="24" speed="5" shape="-12,0 12,0"/></edge>
          <edge id="KW" from="kw" to="K"><lane id="KW_0" index="0" length="28" speed="5" shape="160,0 188,0"/></edge>
          <edge id="KE" from="K" to="ke"><lane id="KE_0" index="0" length="28" speed="5" shape="212,0 240,0"/></edge>
          <edge id="KN" from="kn" to="K"><lane id="KN_0" index="0" length="28" speed="5" shape="200,40 200,12"/></edge>
          <edge id="KS" from="K" to="ks"><lane id="KS_0" index="0" length="28" speed="5" shape="200,-12 200,-40"/></edge>
          <edge id=":K_0" function="internal"><lane id=":K_0_0" index="0" length="24" speed="5" shape="188,0 212,0"/></edge>
          <edge id=":K_1" function="internal"><lane id=":K_1_0" index="0" length="24" speed="5" shape="200,12 200,-12"/></edge>
          <junction id="w" type="dead_end" intLanes=""/>
          <junction id="e" type="dead_end" intLanes=""/>
          <junction id="kw" type="dead_end" intLanes=""/>
          <junction id="ke" type="dead_end" intLanes=""/>
          <junction id="kn" type="dead_end" intLanes=""/>
          <junction id="ks" type="dead_end" intLanes=""/>
          <junction id="J" type="priority" intLanes=":J_0_0" shape="-13,-6 13,-6 13,6 -13,6">
            <request index="0" response="0" foes="0" cont="0"/>
          </junction>
          <junction id="K" type="priority" intLanes=":K_0_0 :K_1_0" shape="187,-13 213,-13 213,13 187,13">
            <request index="0" response="10" foes="10" cont="0"/>
            <request index="1" response="00" foes="01" cont="0"/>
          </junction>
          <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
          <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
          <connection from="KW" to="KE" fromLane="0" toLane="0" via=":K_0_0"/>
          <connection from=":K_0" to="KE" fromLane="0" toLane="0"/>
          <connection from="KN" to="KS" fromLane="0" toLane="0" via=":K_1_0"/>
          <connection from=":K_1" to="KS" fromLane="0" toLane="0"/>
        </net>"#;

    fn assess(skip_source_controls: bool) -> GroupAssessment {
        assess_with(GroupAssessmentOptions {
            skip_source_controls,
            ..GroupAssessmentOptions::default()
        })
    }

    fn assess_with(options: GroupAssessmentOptions) -> GroupAssessment {
        let network = crate::sumo::parse_sumo_network_xml(NETWORK).expect("network");
        let mut profiles =
            VehicleProfiles::explicit_xml(include_str!("../tests/fixtures/minimal/vtypes.add.xml"))
                .expect("profiles")
                .rows()[..1]
                .to_vec();
        profiles[0].geometry = Some(
            RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let report_source = ReportSource::unverified_unknown();
        assess_network(
            &Source {
                network: &network,
                signals: &[],
                profiles: &profiles,
                arrivals: &Arrivals::default(),
                report_source: &report_source,
            },
            &TopologyConvertOptions::default(),
            options,
        )
        .expect("assessment")
    }

    #[test]
    fn each_source_group_gets_its_own_outcome_and_rejection_category() {
        let enforced = assess(false);
        assert_eq!(enforced.groups(), 2);
        assert_eq!(enforced.converted_groups(), 1);
        assert_eq!(
            enforced.rejected_groups(RejectionCode::SourceYieldWithoutPlan),
            1
        );

        let report = serde_json::to_value(&enforced).expect("report");
        assert_eq!(report["sourceControls"], "enforced");
        assert_eq!(report["summary"]["maneuvers"], 3);
        assert_eq!(report["summary"]["convertedManeuvers"], 1);
        let [straight, crossing] = report["groups"].as_array().expect("groups").as_slice() else {
            panic!("two source groups");
        };
        assert_eq!(straight["junctions"], serde_json::json!(["sumo:J"]));
        assert_eq!(straight["status"], "converted");
        assert_eq!(straight["publishedManeuvers"], 1);
        assert_eq!(crossing["junctions"], serde_json::json!(["sumo:K"]));
        assert_eq!(crossing["status"], "rejected");
        assert_eq!(crossing["code"], "LF-LUST-SOURCE-YIELD-WITHOUT-PLAN");
        assert_eq!(crossing["subjects"].as_array().expect("subjects").len(), 1);
        assert!(
            crossing["message"]
                .as_str()
                .expect("message")
                .contains("source yield obligations without a qualified network gate")
        );

        // 结果与线程调度无关。
        assert_eq!(assess(false), enforced);
    }

    #[test]
    fn a_compiler_rejection_lists_the_diagnostic_codes_it_carries() {
        let bundle = laneflow_compiler::road_editing::CanonicalFrameInput::try_new("").unwrap_err();
        let code = bundle.diagnostics()[0].code().as_str();
        // 外层补充上下文不影响诊断代码。
        let error = crate::Error::from(bundle).in_model_context(|inner| format!("group: {inner}"));
        let row = serde_json::to_value(GroupResult::rejected(&error)).expect("row");
        assert_eq!(row["code"], "LF-LUST-ROAD-EDITING-SOURCE");
        assert_eq!(row["diagnostics"], serde_json::json!([code]));

        // 不是编译器拒绝的，没有这一项。
        let error = crate::CheckFault::ContactMissing.at(["m"], "no contact");
        let row = serde_json::to_value(GroupResult::rejected(&error)).expect("row");
        assert!(row.get("diagnostics").is_none(), "{row}");
    }

    #[test]
    fn every_maneuver_lists_its_connection_and_all_source_control_findings() {
        let enforced = assess(false);
        assert_eq!(enforced.maneuvers_connected(), Some((3, 3)));
        assert_eq!(
            enforced.maneuvers_with_finding(RejectionCode::SourceYieldWithoutPlan),
            1
        );
        let report = serde_json::to_value(&enforced).expect("report");
        let maneuvers = &report["maneuvers"];
        assert_eq!(maneuvers["total"], 3);
        assert_eq!(maneuvers["withoutSourceControlFindings"], 2);
        assert_eq!(maneuvers["clear"], 2);
        assert_eq!(maneuvers["connectedGroups"], 2);
        assert_eq!(maneuvers["groupsWithoutSourceControlFindings"], 1);
        assert_eq!(maneuvers["clearGroups"], 1);
        let rows = maneuvers["rows"].as_array().expect("rows");
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row["connection"]["status"], "planned");
            assert_eq!(row["turn"], "straight");
        }
        // 只有让行的那条机动有发现；它所在的来源组正是逐组转换里被拒的那一组。
        let found: Vec<_> = rows
            .iter()
            .filter(|row| !row["sourceControls"].as_array().expect("codes").is_empty())
            .collect();
        let [yielding] = found.as_slice() else {
            panic!("one maneuver with source control findings");
        };
        assert_eq!(yielding["junction"], "sumo:K");
        assert_eq!(
            yielding["sourceControls"],
            serde_json::json!(["LF-LUST-SOURCE-YIELD-WITHOUT-PLAN"])
        );
        let group = yielding["group"].as_u64().expect("group") as usize;
        assert_eq!(report["groups"][group]["status"], "rejected");
        assert_eq!(report["groups"][group]["subjects"][0], yielding["id"]);

        // 跳过来源控制检查只影响逐组转换，逐条机动的核查不变。
        let skipped = serde_json::to_value(assess(true)).expect("report");
        assert_eq!(skipped["maneuvers"], report["maneuvers"]);

        // 沿用来源的路口内部车道时不做这项核查。
        let source = assess_with(GroupAssessmentOptions {
            junction_geometry: JunctionGeometry::Source,
            ..GroupAssessmentOptions::default()
        });
        assert_eq!(source.maneuvers_connected(), None);
        assert!(
            serde_json::to_value(&source)
                .expect("report")
                .get("maneuvers")
                .is_none()
        );
    }

    #[test]
    fn skipping_source_controls_exposes_the_next_rejection_without_converting_the_group() {
        let skipped = assess(true);
        assert_eq!(skipped.groups(), 2);
        assert_eq!(skipped.converted_groups(), 1);
        // 来源控制不再拦住相交的路口，露出的是读回核对的拒绝：两条连接的接触范围超出来源。
        assert_eq!(
            skipped.rejected_groups(RejectionCode::SourceYieldWithoutPlan),
            0
        );
        assert_eq!(
            skipped.rejected_groups(RejectionCode::InteractionNewOverlap),
            1
        );
        let report = serde_json::to_value(&skipped).expect("report");
        assert_eq!(report["sourceControls"], "skipped");
        assert_eq!(
            report["groups"][1]["subjects"].as_array().map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn converted_groups_have_their_external_lanes_read_back_and_checked() {
        // 沿用来源的路口内部车道时两个路口都能转换，四条直线车道都贴着来源。
        let source = assess_with(GroupAssessmentOptions {
            junction_geometry: JunctionGeometry::Source,
            lane_deviation_limit_mm: Some(10),
            ..GroupAssessmentOptions::default()
        });
        assert_eq!(source.converted_groups(), 2);
        assert_eq!(source.lanes_checked(), 6);
        assert!(source.max_lane_deviation_mm() <= 1);
        assert_eq!(source.new_lane_overlaps(), 0);
        let report = serde_json::to_value(&source).expect("report");
        assert_eq!(report["junctionGeometry"], "source");
        assert_eq!(report["sourceControls"], "notApplicable");
        assert_eq!(report["lanes"]["unresolved"], 0);
        assert_eq!(report["lanes"]["limitMm"], 10);
        assert_eq!(report["lanes"]["overLimit"], 0);
        assert_eq!(report["lanes"]["deviationAtLeast"]["50mm"], 0);
        assert!(
            report["lanes"]["deviations"]
                .as_array()
                .expect("rows")
                .is_empty()
        );

        // 重新生成时只有转换成功的来源组参加车道校验。
        let regenerated = assess(false);
        assert_eq!(regenerated.converted_groups(), 1);
        assert_eq!(regenerated.lanes_checked(), 2);
        assert!(regenerated.max_lane_deviation_mm() <= 1);
        let report = serde_json::to_value(&regenerated).expect("report");
        assert!(report["lanes"].get("limitMm").is_none());
    }

    /// 各拒绝类别下的来源组数，只含出现过的类别。
    fn rejected(report: &GroupAssessment) -> BTreeMap<&'static str, usize> {
        report
            .summary
            .rejected
            .iter()
            .map(|(&name, tally)| (name, tally.groups))
            .collect()
    }

    fn expected(
        rows: impl IntoIterator<Item = (RejectionCode, usize)>,
    ) -> BTreeMap<&'static str, usize> {
        rows.into_iter()
            .map(|(code, groups)| (code.stable_name(), groups))
            .collect()
    }

    /// 固定来源上的逐来源组基线。数字只应随转换器的改进增加。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_group_assessment() {
        let source = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let assess = |skip_source_controls| {
            assess_groups(
                &source,
                GroupAssessmentOptions {
                    direction_profile: DirectionProfile::Compact5Deg,
                    skip_source_controls,
                    ..GroupAssessmentOptions::default()
                },
            )
            .expect("fixed LuST assessment")
        };
        let enforced = assess(false);
        assert_eq!(
            (enforced.summary.groups, enforced.summary.maneuvers),
            (1_992, 14_098)
        );
        assert_eq!(
            (
                enforced.summary.converted_groups,
                enforced.summary.converted_maneuvers
            ),
            (41, 137)
        );
        let controls = [
            (RejectionCode::SourceContinuation, 1_174),
            (RejectionCode::SourceYieldWithoutPlan, 388),
            (RejectionCode::SourcePermissiveGreen, 181),
            (RejectionCode::SourceRequestAsymmetric, 52),
            (RejectionCode::SourceYieldAtSignal, 14),
        ];
        // 每张表都是完整的：没有列出的类别，包括未归类和笼统的校验类，都是 0 组。
        assert_eq!(
            rejected(&enforced),
            expected(
                controls
                    .into_iter()
                    .chain([
                        (RejectionCode::InteractionCreatedContact, 41),
                        (RejectionCode::InteractionNewOverlap, 33),
                        (RejectionCode::InteractionUnproven, 33),
                        (RejectionCode::LaneNotEmittable, 16),
                        (RejectionCode::InteractionChangedMeetings, 10),
                        (RejectionCode::ConnectionMissing, 7),
                        (RejectionCode::ConflictPassage, 1),
                        (RejectionCode::InteractionPrecondition, 1),
                    ])
                    .collect::<Vec<_>>()
            )
        );

        let skipped = assess(true);
        assert_eq!(
            (
                skipped.summary.converted_groups,
                skipped.summary.converted_maneuvers
            ),
            (47, 151)
        );
        assert_eq!(
            rejected(&skipped),
            expected([
                (RejectionCode::InteractionCreatedContact, 781),
                (RejectionCode::InteractionUnproven, 592),
                (RejectionCode::InteractionNewOverlap, 265),
                (RejectionCode::LaneNotEmittable, 176),
                (RejectionCode::InteractionChangedMeetings, 74),
                (RejectionCode::ConnectionMissing, 25),
                (RejectionCode::CompilerRejected, 14),
                (RejectionCode::InteractionUnprovenCrossing, 12),
                (RejectionCode::ConflictPassage, 2),
                (RejectionCode::InteractionPrecondition, 2),
                (RejectionCode::GateStorage, 1),
                (RejectionCode::RoadEditingSource, 1),
            ])
        );

        // 整网逐条机动的核查。连接规划的数字只应随转换器的改进增加，来源控制检查的
        // 发现只应减少。
        let maneuvers = enforced.maneuvers.as_ref().expect("maneuver survey");
        assert_eq!((maneuvers.total, maneuvers.connected), (14_098, 14_061));
        assert_eq!(
            maneuvers.without_connection,
            BTreeMap::from([("attachment", 2), ("candidates", 35)])
        );
        let findings = [
            (RejectionCode::SourceYieldWithoutPlan, 6_065),
            (RejectionCode::SourceContinuation, 1_686),
            (RejectionCode::SourceYieldAtSignal, 1_047),
            (RejectionCode::SourcePermissiveGreen, 414),
            (RejectionCode::SourceRequestAsymmetric, 125),
        ];
        for (code, count) in findings {
            assert_eq!(enforced.maneuvers_with_finding(code), count, "{code:?}");
        }
        assert_eq!(maneuvers.source_control_findings.len(), findings.len());
        assert_eq!(
            (maneuvers.without_source_control_findings, maneuvers.clear),
            (7_888, 7_863)
        );
        assert_eq!(
            (
                maneuvers.connected_groups,
                maneuvers.groups_without_source_control_findings,
                maneuvers.clear_groups
            ),
            (1_967, 183, 176)
        );
        assert_eq!(skipped.maneuvers.as_ref(), Some(maneuvers));

        // 逐组裁剪后的来源控制结论与不裁剪的逐条机动结论一致：没有任何发现的来源组，
        // 正是逐组转换里没有被来源控制拒绝的那些；被来源控制拒绝的来源组，它记下的类别
        // 在所涉机动的发现之内。
        let found: HashMap<_, _> = maneuvers
            .rows
            .iter()
            .map(|row| (row.id.as_str(), &row.source_controls))
            .collect();
        let mut by_group: BTreeMap<usize, bool> = BTreeMap::new();
        for row in &maneuvers.rows {
            *by_group.entry(row.group).or_insert(true) &= row.source_controls.is_empty();
        }
        let source_codes = controls.map(|(code, _)| code);
        for group in &enforced.groups {
            match &group.result {
                GroupResult::Rejected { code, subjects, .. } if source_codes.contains(code) => {
                    assert!(!by_group[&group.index], "group {}", group.index);
                    assert!(
                        subjects
                            .iter()
                            .any(|subject| found[subject.as_str()].contains(code)),
                        "group {} {code:?}",
                        group.index
                    );
                }
                _ => assert!(by_group[&group.index], "group {}", group.index),
            }
        }
    }

    /// 固定来源上默认 2° 方向档的连接规划覆盖。5° 的数字由
    /// `fixed_lust_group_assessment` 记录。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_connection_coverage_at_2deg() {
        let source = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let verified = verify_source(&source).expect("fixed LuST source");
        let mut input = VerifiedInputs::read(
            &verified,
            Delivery::Executable,
            DirectionProfile::Balanced2Deg,
            SourceShapeRecovery::default(),
        )
        .expect("fixed LuST inputs");
        input.options.regenerate_junction_geometry = true;
        let population =
            select_population(&input.vehicles, input.options.require_lust_population_count)
                .expect("population");
        let arrivals = Arrivals::from_population(&input.network, &population).expect("arrivals");
        let topology = normalize_network(&input.network, &input.options, &input.source)
            .expect("normalized source");
        let report = ManeuverReport::new(
            survey_maneuvers(
                &input.network,
                &topology,
                &input.signals,
                input.profiles.rows(),
                &input.options,
                &input.source,
                &arrivals,
            )
            .expect("maneuver survey"),
        );
        assert_eq!((report.total, report.connected), (14_098, 12_407));
        assert_eq!(report.connected_groups, 855);
        // 到达站位与方向档无关。两档下都只剩一条 0.103 m 的短车道没有接点，
        // 它两端的两个路口各有一条机动。
        assert_eq!(report.without_connection["attachment"], 2);
    }

    /// 固定来源上，每个来源组裁剪后重新绑定的续行证据与整网相同。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_slices_keep_source_continuation_evidence() {
        use crate::convert::junction::RequestBindings;

        let source = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let verified = verify_source(&source).expect("fixed LuST source");
        let input = VerifiedInputs::read(
            &verified,
            Delivery::Executable,
            DirectionProfile::Compact5Deg,
            SourceShapeRecovery::default(),
        )
        .expect("fixed LuST inputs");
        let population =
            select_population(&input.vehicles, input.options.require_lust_population_count)
                .expect("population");
        let arrivals = Arrivals::from_population(&input.network, &population).expect("arrivals");
        let bind = |network: &SumoNetwork| {
            let topology =
                normalize_network(network, &input.options, &input.source).expect("normalize");
            let requests = RequestBindings::new(network, &topology);
            (topology, requests)
        };
        let (topology, whole) = bind(&input.network);
        let groups = regeneration_groups(&input.network, &topology, &input.signals, &arrivals)
            .expect("source groups");
        assert_eq!(groups.len(), 1_992);

        let (mut paths, mut continuing, mut staged) = (0, 0, 0);
        let mut changed = Vec::new();
        for group in &groups {
            let junctions: Vec<&str> = group
                .junctions
                .iter()
                .map(|id| id.strip_prefix(SUMO_ID_PREFIX).unwrap_or(id))
                .collect();
            let mut network = input.network.clone();
            network.retain_junction_owners(&junctions);
            let (topology, sliced) = bind(&network);
            for path in &topology.maneuver_paths {
                paths += 1;
                continuing +=
                    usize::from(sliced.binding(&path.id).and_then(|row| row.cont) == Some(true));
                let found = format!("{:?}", sliced.source_continuation(&path.id));
                staged += usize::from(found.starts_with("Complete"));
                if found != format!("{:?}", whole.source_continuation(&path.id)) {
                    changed.push(path.id.clone());
                }
            }
        }
        assert_eq!(paths, 14_098);
        // 固定来源有 1,855 条来源允许内部续行的机动，整网上全部绑定完整。
        assert_eq!(continuing, 1_855);
        assert!(staged >= continuing, "{staged} staged of {continuing}");
        assert!(
            changed.is_empty(),
            "{} maneuvers changed continuation evidence after slicing: {:?}",
            changed.len(),
            &changed[..changed.len().min(20)]
        );
    }

    /// 固定来源上沿用来源路口几何时的车道校验基线：偏离和重叠的数字只应随转换器的
    /// 改进减少。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_source_junction_lane_baseline() {
        let source = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let report = assess_groups(
            &source,
            GroupAssessmentOptions {
                direction_profile: DirectionProfile::Compact5Deg,
                junction_geometry: JunctionGeometry::Source,
                lane_deviation_limit_mm: Some(500),
                ..GroupAssessmentOptions::default()
            },
        )
        .expect("fixed LuST assessment");
        assert_eq!(
            (
                report.summary.converted_groups,
                report.summary.converted_maneuvers
            ),
            (869, 4_942)
        );
        assert_eq!(
            rejected(&report),
            expected([
                (RejectionCode::RecoveryExhausted, 793),
                (RejectionCode::RecoveryBudget, 21),
                (RejectionCode::LaneNotEmittable, 302),
                (RejectionCode::CompilerRejected, 6),
                (RejectionCode::RoadEditingSource, 1),
            ])
        );
        let lanes = &report.lanes;
        assert_eq!((lanes.checked, lanes.unresolved), (4_743, 0));
        assert_eq!(
            lanes.deviation_at_least,
            BTreeMap::from([
                ("50mm", 3_907),
                ("300mm", 2_386),
                ("500mm", 1_536),
                ("1000mm", 577),
            ])
        );
        assert_eq!(lanes.max_deviation_mm, 36_699);
        assert_eq!(lanes.over_limit, Some(1_530));
        assert_eq!((lanes.pairs_checked, lanes.new_overlaps), (2_892, 712));
        assert_eq!(lanes.max_overlap_mm, 3_200);
    }
}
