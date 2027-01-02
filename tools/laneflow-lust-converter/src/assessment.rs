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
    collections::{BTreeMap, BTreeSet, HashSet},
    io::{self, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use laneflow_static_network::SpatialBuildOption;
use serde::Serialize;

use crate::{
    DirectionProfile, ModelFault, RejectionCode, Result, SourceShapeRecovery,
    config::{Delivery, GapAcceptance},
    convert::{
        arrival::Arrivals,
        inputs::VerifiedInputs,
        junction::{
            network_regeneration::{
                SurveyedPlans,
                maneuver_survey::{ManeuverRow as SurveyRow, ManeuverSurvey, MissingReason, Turn},
            },
            regeneration::{CandidateCounts, MissingConnection},
        },
        population::select_population,
        routes::{compiled::checked_revision_with_spatial, validate_population_route_edges},
        topology::{
            NetworkSource, SourceGroup, TopologyConvertOptions,
            convert_network_packages_with_splice, normalize_network, regeneration_groups,
            survey_maneuvers,
        },
    },
    lane_checks::{
        arrivals::{self, RoadArrivals},
        readback::{self, LaneRows},
    },
    output::{
        emit::junction_regeneration::SourceControls,
        report::{ConnectionRecord, RegeneratedManeuver},
    },
    source::recheck_source_revision,
    sumo::{SUMO_ID_PREFIX, SumoNetwork, SumoTlLogic},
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
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GroupAssessmentOptions {
    pub direction_profile: DirectionProfile,
    pub source_shape_recovery: SourceShapeRecovery,
    /// 来源让行采用的间隙接受参数。没有选定时，含让行义务的来源组以缺少方案拒绝。
    pub gap_acceptance: Option<GapAcceptance>,
    pub junction_geometry: JunctionGeometry,
    /// 跳过来源控制检查，查看几何、交会与读回的结果。跳过后各组的制品不绑定让行，
    /// 只用于核查。只对重新生成的路口几何有意义。
    pub skip_source_controls: bool,
    /// 外部车道的发布几何离来源折线的横向距离上限，单位毫米。给出后报告超限的车道数。
    pub lane_deviation_limit_mm: Option<u32>,
    /// 只评估这些路口所在的来源组，供开发中快速核对。留空评估全部来源组。路口标识用来源
    /// 的写法或报告里带前缀的写法都可以。
    pub junctions: BTreeSet<String>,
}

/// 逐来源组的核查结果，按来源组的确定顺序排列。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupAssessment {
    format_version: &'static str,
    direction_profile: DirectionProfile,
    junction_geometry: JunctionGeometry,
    source_controls: &'static str,
    /// 逐来源组转换编制来源让行所用的间隙接受参数。跳过来源控制检查或沿用来源路口几何时
    /// 不编制让行。
    #[serde(skip_serializing_if = "Option::is_none")]
    gap_acceptance: Option<GapAcceptance>,
    scope: Scope,
    summary: Summary,
    lanes: LaneReport,
    arrivals: ArrivalReport,
    /// 整网逐条机动的核查。只在核查重新生成的路口几何时给出。
    #[serde(skip_serializing_if = "Option::is_none")]
    maneuvers: Option<ManeuverReport>,
    groups: Vec<GroupOutcome>,
}

/// 评估范围。只评估一部分来源组时，报告里的各项数量都只统计这一部分，不代表全网。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    coverage: Coverage,
    /// 来源网络的来源组总数。
    source_groups: usize,
    /// 用来指定来源组的路口。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    junctions: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Coverage {
    AllGroups,
    SelectedGroups,
}

/// 逐条机动的核查结果。它在不裁剪的来源网络上取得，与逐来源组的转换结果相互独立：
/// 连接规划不经来源控制前检，来源控制检查不在第一处停止。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManeuverReport {
    /// 来源控制检查所按的间隙接受参数。它决定有来源让行义务的机动是否另记一项发现，与逐来源组
    /// 转换是否编制让行无关。
    #[serde(skip_serializing_if = "Option::is_none")]
    gap_acceptance: Option<GapAcceptance>,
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
    /// 所核查机动的进出车道里，来源有可执行换道窗口的车道数，每条车道只计一次。连接的
    /// 接点不得进入这些车道上原窗口的范围，所以这个数变大时取得连接的机动数可能变小。
    kept_window_lanes: usize,
    /// 连接的最小半径小于目标的机动，按半径从小到大排列。
    below_target_radius: Vec<TightTurn>,
    /// 取得连接的高速公路出入口渐变段数。
    motorway_tapers: usize,
    /// 短于目标长度的高速公路出入口渐变段，按长度从小到大排列。
    below_target_taper: Vec<ShortTaper>,
    rows: Vec<ManeuverOutcome>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShortTaper {
    id: String,
    length_mm: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TightTurn {
    id: String,
    min_radius_mm: u32,
    target_radius_mm: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManeuverOutcome {
    id: String,
    junction: String,
    /// 所属来源组的序号，即 `groups` 里的 `index`。
    group: usize,
    turn: Turn,
    connection: Connection,
    source_controls: Vec<RejectionCode>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum Connection {
    Planned(ConnectionRecord),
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
    /// 来回拐超过上限。
    weave: usize,
    /// 与路口外的其他车道新靠近到车身可能相碰。
    near_lane: usize,
}

impl From<CandidateCounts> for CandidateRejections {
    fn from(counts: CandidateCounts) -> Self {
        Self {
            outside_surface: counts.outside_surface,
            unproven: counts.unproven,
            invalid: counts.invalid,
            work_limit: counts.work_limit,
            weave: counts.weave,
            near_lane: counts.near_lane,
        }
    }
}

impl ManeuverReport {
    fn new(survey: ManeuverSurvey, gap_acceptance: Option<GapAcceptance>) -> Self {
        let connected = |row: &SurveyRow| row.connection.is_ok();
        let unremarked = |row: &SurveyRow| row.source_controls.is_empty();
        let mut report = Self {
            gap_acceptance,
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
            kept_window_lanes: survey.window_lanes,
            below_target_radius: Vec::new(),
            motorway_tapers: 0,
            below_target_taper: Vec::new(),
            rows: Vec::with_capacity(survey.maneuvers.len()),
        };
        for row in survey.maneuvers {
            for code in &row.source_controls {
                *report
                    .source_control_findings
                    .entry(code.stable_name())
                    .or_default() += 1;
            }
            let connection = match row.connection {
                Ok(shape) => {
                    let record = ConnectionRecord::from(shape.curve).with_taper(shape.taper_m);
                    let target_radius_mm = (shape.target_radius_m * 1_000.0) as u32;
                    if let Some(min_radius_mm) = record.below_target_radius(target_radius_mm) {
                        report.below_target_radius.push(TightTurn {
                            id: row.path_id.clone(),
                            min_radius_mm,
                            target_radius_mm,
                        });
                    }
                    report.motorway_tapers += usize::from(shape.taper_m.is_some());
                    if let Some(length_mm) = record.below_target_taper() {
                        report.below_target_taper.push(ShortTaper {
                            id: row.path_id.clone(),
                            length_mm,
                        });
                    }
                    Connection::Planned(record)
                }
                Err(reason) => {
                    let (reason, message, candidates) = match reason {
                        MissingReason::Owner(message) => ("junction", Some(message), None),
                        MissingReason::Connection(MissingConnection::Attachment(message)) => {
                            ("attachment", Some(message), None)
                        }
                        MissingReason::Connection(MissingConnection::Candidates(counts)) => {
                            ("candidates", None, Some(counts.into()))
                        }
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
            .below_target_radius
            .sort_by(|a, b| (a.min_radius_mm, &a.id).cmp(&(b.min_radius_mm, &b.id)));
        report
            .below_target_taper
            .sort_by(|a, b| (a.length_mm, &a.id).cmp(&(b.length_mm, &b.id)));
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

/// 外部车道发布几何的独立校验结果。
///
/// 范围是读回了制品的来源组：转换成功的，以及转换完成后因新增路幅重叠被拒的。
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
    /// 来源里路幅分离或恰好相接、发布后路幅重叠超过 10 mm 的车道对数。所在来源组被拒。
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

/// 固定人口的到达位置在完成转换的来源组里的提供情况。
///
/// 一个到达位置只要有一条车道在某个完成转换的来源组里发布了到达切点，就算已提供。
/// 没有提供不使来源组被拒：车道照常发布，以该处为终点的行程在登记路线时才会失败。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArrivalReport {
    /// 有到达请求的外部道路数。
    roads: usize,
    /// 这些道路上不同的到达位置数。
    positions: usize,
    /// 已提供的到达位置数。
    published: usize,
    /// 没有车道提供任何到达位置的道路数。
    roads_without_lane: usize,
    /// 有到达位置没有提供的道路，按道路标识排列。
    missing: Vec<MissingArrivals>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct MissingArrivals {
    road: String,
    /// 没有提供的到达位置，是来源坐标里离道路起点的距离。
    positions_mm: Vec<u32>,
    /// 以这些位置为终点的行程数。
    trips: usize,
}

/// 一个来源组的结果。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupOutcome {
    /// 来源组在全网确定顺序里的序号，不随评估范围变化。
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
    Converted {
        published_maneuvers: u64,
        /// 入口车道的停止线为避开接触而后移的机动，和后移的距离。
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        stop_line_setbacks_mm: BTreeMap<String, u32>,
        /// 来源让它在路口内等候、改在停止线等候的机动。
        #[serde(skip_serializing_if = "Vec::is_empty")]
        stop_line_waits: Vec<String>,
        /// 直行按道路限速定目标半径时不能转换，改为都按转弯的目标半径规划。
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        turn_targets: bool,
    },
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

impl GroupAssessment {
    /// 把报告写成一行 JSON，以换行结尾。`assess-groups` 的标准输出和基线测试写出的报告都经
    /// 这里，选项相同时内容相同。
    ///
    /// # Errors
    /// 写入 `output` 失败时返回错误。
    pub fn write_json(&self, mut output: impl Write) -> io::Result<()> {
        serde_json::to_writer(&mut output, self)?;
        writeln!(output)?;
        output.flush()
    }

    /// 评估的来源组数。
    #[must_use]
    pub fn groups(&self) -> usize {
        self.summary.groups
    }

    /// 只评估了一部分来源组时，来源网络的来源组总数；评估全部来源组时为 `None`。
    #[must_use]
    pub fn partial_of(&self) -> Option<usize> {
        (self.scope.coverage == Coverage::SelectedGroups).then_some(self.scope.source_groups)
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

    /// 来源里路幅分离或恰好相接、发布后路幅重叠的车道对数。
    #[must_use]
    pub fn new_lane_overlaps(&self) -> usize {
        self.lanes.new_overlaps
    }

    /// 完成转换的来源组里，没有车道提供的到达位置数，和它们所在的道路数。
    #[must_use]
    pub fn missing_arrivals(&self) -> (usize, usize) {
        (
            self.arrivals.positions - self.arrivals.published,
            self.arrivals.missing.len(),
        )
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
/// 来源、人口或到达站位不可用，来源组无法划分，或指定的路口不属于任何来源组时返回
/// 错误。单个来源组的拒绝保留在结果中，不作为错误返回。
pub fn assess_groups(
    source_dir: &Path,
    options: GroupAssessmentOptions,
) -> Result<GroupAssessment> {
    let inputs = AssessmentInputs::read(source_dir, &options)?;
    assess_network(&inputs.source(), &inputs.verified.options, options)
}

/// 已核验的固定来源和到达站位。
struct AssessmentInputs {
    verified: VerifiedInputs,
    arrivals: Arrivals,
}

impl AssessmentInputs {
    fn read(source_dir: &Path, options: &GroupAssessmentOptions) -> Result<Self> {
        let source = verify_source(source_dir)?;
        let verified = VerifiedInputs::read(
            &source,
            Delivery::Executable,
            options.direction_profile,
            options.source_shape_recovery,
        )?;
        recheck_source_revision(source.source_dir())?;
        let population = select_population(
            &verified.vehicles,
            verified.options.require_lust_population_count,
        )?;
        validate_population_route_edges(&verified.network, &population)?;
        let arrivals = Arrivals::from_population(&verified.network, &population)?;
        Ok(Self { verified, arrivals })
    }

    fn source(&self) -> NetworkSource<'_> {
        NetworkSource {
            network: &self.verified.network,
            signals: &self.verified.signals,
            profiles: self.verified.profiles.rows(),
            arrivals: &self.arrivals,
            report_source: &self.verified.source,
        }
    }
}

/// 所给路口所在的来源组，连同它们在全网确定顺序里的序号。没有给出路口时取全部来源组。
fn select_groups(
    groups: Vec<SourceGroup>,
    junctions: &BTreeSet<String>,
) -> Result<Vec<(usize, SourceGroup)>> {
    let holds = |group: &SourceGroup, junction: &String| group.junctions.contains(junction);
    let unknown: Vec<&String> = junctions
        .iter()
        .filter(|junction| !groups.iter().any(|group| holds(group, junction)))
        .collect();
    if !unknown.is_empty() {
        return Err(ModelFault::AssessmentJunctionUnknown.at(
            &unknown,
            format!("junctions are not in any source group: {unknown:?}"),
        ));
    }
    Ok(groups
        .into_iter()
        .enumerate()
        .filter(|(_, group)| {
            junctions.is_empty() || junctions.iter().any(|junction| holds(group, junction))
        })
        .collect())
}

pub(crate) fn assess_network(
    source: &NetworkSource<'_>,
    conversion: &TopologyConvertOptions,
    options: GroupAssessmentOptions,
) -> Result<GroupAssessment> {
    let survey = survey_network(source, conversion, &options)?;
    Ok(assess_surveyed(source, conversion, &options, survey))
}

/// 在不裁剪的整网上取得的部分：要评估的来源组，以及逐条机动的核查。不受是否跳过来源控制
/// 影响，其余选项相同的两次评估可以共用。
#[derive(Clone)]
struct NetworkSurvey {
    scope: Scope,
    groups: Vec<(usize, SourceGroup)>,
    maneuvers: Option<ManeuverReport>,
    /// 各路口的规划结果。逐来源组转换时，能确定与重新规划相同的直接取用。
    plans: Arc<SurveyedPlans>,
}

fn assessment_conversion(
    conversion: &TopologyConvertOptions,
    options: &GroupAssessmentOptions,
) -> TopologyConvertOptions {
    let mut conversion = conversion.clone();
    conversion.gap_acceptance = options.gap_acceptance;
    conversion.emit_infeasibility_report = false;
    conversion.regenerate_junction_geometry =
        options.junction_geometry == JunctionGeometry::Regenerated;
    conversion.source_controls = if options.skip_source_controls {
        SourceControls::SkippedForAssessment
    } else {
        SourceControls::Enforced
    };
    conversion
}

fn survey_network(
    source: &NetworkSource<'_>,
    conversion: &TopologyConvertOptions,
    options: &GroupAssessmentOptions,
) -> Result<NetworkSurvey> {
    let conversion = assessment_conversion(conversion, options);
    let topology = normalize_network(source.network, &conversion, source.report_source)?;
    let groups = regeneration_groups(source.network, &topology, source.signals, source.arrivals)?;
    let junctions: BTreeSet<String> = options
        .junctions
        .iter()
        .map(|id| {
            let id = id.strip_prefix(SUMO_ID_PREFIX).unwrap_or(id);
            format!("{SUMO_ID_PREFIX}{id}")
        })
        .collect();
    let scope = Scope {
        coverage: if junctions.is_empty() {
            Coverage::AllGroups
        } else {
            Coverage::SelectedGroups
        },
        source_groups: groups.len(),
        junctions: junctions.iter().cloned().collect(),
    };
    let groups = select_groups(groups, &junctions)?;
    let indices: Vec<usize> = groups.iter().map(|&(index, _)| index).collect();
    let (maneuvers, plans) = match options.junction_geometry {
        JunctionGeometry::Regenerated => {
            let (survey, plans) = survey_maneuvers(source, &topology, &conversion, &indices)?;
            let report = ManeuverReport::new(survey, conversion.gap_acceptance);
            (Some(report), plans)
        }
        JunctionGeometry::Source => (None, SurveyedPlans::new()),
    };
    Ok(NetworkSurvey {
        scope,
        groups,
        maneuvers,
        plans: Arc::new(plans),
    })
}

/// 逐来源组裁剪、转换并读回。各组裁剪后各自归一化，不用整网的归一化结果；能确定与重新规划
/// 相同时，取用整网核查的规划结果。
fn assess_surveyed(
    source: &NetworkSource<'_>,
    conversion: &TopologyConvertOptions,
    options: &GroupAssessmentOptions,
    survey: NetworkSurvey,
) -> GroupAssessment {
    let conversion = assessment_conversion(conversion, options);
    let NetworkSurvey {
        scope,
        groups,
        maneuvers,
        plans,
    } = survey;
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(groups.len().max(1));
    // 每个来源组独立转换，结果按来源组序号归位，与线程数和完成顺序无关。
    let mut rows: Vec<(GroupOutcome, ReadBack)> = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                threads.spawn(|| {
                    let mut rows = Vec::new();
                    loop {
                        let next = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(index, ref group)) = groups.get(next) else {
                            break;
                        };
                        let (result, read) = assess_group(source, &conversion, group, &plans);
                        rows.push((
                            GroupOutcome {
                                index,
                                junctions: group.junctions.iter().cloned().collect(),
                                maneuvers: group.maneuvers,
                                result,
                            },
                            read,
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
    let mut arrival_rows = Vec::new();
    let mut outcomes = Vec::with_capacity(rows.len());
    for (outcome, read) in rows {
        summary.maneuvers += outcome.maneuvers;
        match &outcome.result {
            GroupResult::Converted { .. } => {
                summary.converted_groups += 1;
                summary.converted_maneuvers += outcome.maneuvers;
                arrival_rows.push(read.arrivals);
            }
            GroupResult::Rejected { code, .. } => {
                let tally = summary.rejected.entry(code.stable_name()).or_default();
                tally.groups += 1;
                tally.maneuvers += outcome.maneuvers;
            }
        }
        outcomes.push(outcome);
        lane_rows.push(read.lanes);
    }
    GroupAssessment {
        format_version: "0.10",
        direction_profile: options.direction_profile,
        junction_geometry: options.junction_geometry,
        source_controls: match (options.junction_geometry, conversion.source_controls) {
            (JunctionGeometry::Source, _) => "notApplicable",
            (_, SourceControls::Enforced) => "enforced",
            (_, SourceControls::SkippedForAssessment) => "skipped",
        },
        gap_acceptance: conversion.gap_acceptance.filter(|_| {
            options.junction_geometry == JunctionGeometry::Regenerated
                && conversion.source_controls == SourceControls::Enforced
        }),
        scope,
        summary,
        lanes: lane_report(lane_rows, options.lane_deviation_limit_mm),
        arrivals: arrival_report(arrival_rows),
        maneuvers,
        groups: outcomes,
    }
}

fn lane_report(rows: Vec<LaneRows>, limit_mm: Option<u32>) -> LaneReport {
    let mut deviations: BTreeMap<String, u32> = BTreeMap::new();
    let mut unresolved: HashSet<String> = HashSet::new();
    let mut gaps: BTreeMap<[String; 2], readback::LaneGap> = BTreeMap::new();
    for group in rows {
        for (lane, deviation) in group.deviations_mm {
            let worst = deviations.entry(lane).or_default();
            *worst = (*worst).max(deviation);
        }
        unresolved.extend(group.unresolved);
        for gap in group.gaps {
            // 同一对车道在多个来源组里出现时，取发布间隙最小的一次。
            match gaps.entry(gap.lanes.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(gap);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    if gap.published_m < slot.get().published_m {
                        slot.insert(gap);
                    }
                }
            }
        }
    }
    unresolved.retain(|lane| !deviations.contains_key(lane));
    let overlaps: Vec<_> = gaps
        .values()
        .filter(|gap| gap.is_new_overlap())
        .map(|gap| LaneOverlap {
            lanes: gap.lanes.clone(),
            source_gap_mm: gap.source_gap_mm(),
            published_overlap_mm: gap.published_overlap_mm(),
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

/// 一条道路两端各属一个来源组，可能被读回两次，这里按道路合并。
fn arrival_report(rows: Vec<BTreeMap<String, RoadArrivals>>) -> ArrivalReport {
    let mut roads: BTreeMap<String, RoadArrivals> = BTreeMap::new();
    for (id, row) in rows.into_iter().flatten() {
        let road = roads.entry(id).or_default();
        road.requested.extend(row.requested);
        road.published.extend(row.published);
    }
    ArrivalReport {
        roads: roads.len(),
        positions: roads.values().map(|road| road.requested.len()).sum(),
        published: roads.values().map(|road| road.published.len()).sum(),
        roads_without_lane: roads
            .values()
            .filter(|road| road.published.is_empty())
            .count(),
        missing: roads
            .iter()
            .filter(|(_, road)| road.missing().next().is_some())
            .map(|(id, road)| MissingArrivals {
                road: format!("{SUMO_ID_PREFIX}{id}"),
                positions_mm: road.missing().map(|(position, _)| position).collect(),
                trips: road.missing().map(|(_, trips)| trips).sum(),
            })
            .collect(),
    }
}

/// 从一个来源组的制品读回的数据。
#[derive(Default)]
struct ReadBack {
    lanes: LaneRows,
    arrivals: BTreeMap<String, RoadArrivals>,
}

/// 裁出所给路口的网络，连同它们用到的信号程序和到达站位。
fn slice_source(
    source: &NetworkSource<'_>,
    junctions: &[&str],
) -> (SumoNetwork, Vec<SumoTlLogic>, Arrivals) {
    let mut network = source.network.for_junction_owners(junctions);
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
    (network, programs, arrivals)
}

fn assess_group(
    source: &NetworkSource<'_>,
    conversion: &TopologyConvertOptions,
    group: &SourceGroup,
    plans: &SurveyedPlans,
) -> (GroupResult, ReadBack) {
    let junctions: Vec<&str> = group
        .junctions
        .iter()
        .map(|id| id.strip_prefix(SUMO_ID_PREFIX).unwrap_or(id))
        .collect();
    let (network, programs, arrivals) = slice_source(source, &junctions);

    // 转换里的断言失败也只记在这个来源组上，其余来源组照常核查。
    let converted = catch_unwind(AssertUnwindSafe(|| {
        let (artifacts, cuts, splice) = convert_network_packages_with_splice(
            &network,
            &programs,
            source.profiles,
            conversion,
            source.report_source.clone(),
            &arrivals,
            plans,
        )?;
        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )?;
        let read = ReadBack {
            lanes: readback::read_back(&network, &revision, &cuts, splice.as_ref())?,
            arrivals: arrivals::read_back(&network, &revision, &arrivals),
        };
        let converted = GroupResult::Converted {
            published_maneuvers: artifacts.counts.maneuver_paths,
            stop_line_setbacks_mm: (artifacts.junction_regeneration.iter())
                .filter_map(|(id, record)| Some((id.clone(), record.stop_line_setback_mm()?)))
                .collect(),
            stop_line_waits: (artifacts.junction_regeneration.iter())
                .filter(|(_, record)| record.waits_at_stop_line())
                .map(|(id, _)| id.clone())
                .collect(),
            turn_targets: (artifacts.junction_regeneration.values())
                .any(RegeneratedManeuver::uses_turn_targets),
        };
        Ok::<_, crate::Error>((converted, read))
    }));
    match converted {
        // 新增路幅重叠的来源组被拒，读回的车道数据照常进入报告，重叠的车道对因此留在清单里。
        Ok(Ok((converted, read))) => match read.lanes.reject_new_overlaps() {
            Ok(()) => (converted, read),
            Err(error) => (GroupResult::rejected(&error), read),
        },
        Ok(Err(error)) => (GroupResult::rejected(&error), ReadBack::default()),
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
            ReadBack::default(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, path::PathBuf};

    use laneflow_compiler::RigidTwoAxleGeometryInput;

    use super::*;
    use crate::{
        convert::{arrival::DestinationRoad, profiles::VehicleProfiles},
        output::{
            emit::{TopologyArtifacts, junction_regeneration::MAX_SETBACK_MM},
            geom::ReportSource,
        },
        sumo::SumoNetwork,
    };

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
        assess_arrivals(options, &Arrivals::default())
    }

    /// 在所给道路的站位上各有若干行程结束。两条道路都只有 0 号车道，长 28 m。
    fn arrivals(roads: &[(&str, &[(u32, usize)])]) -> Arrivals {
        Arrivals {
            roads: roads
                .iter()
                .map(|&(road, positions)| {
                    let destination = DestinationRoad {
                        reference_lane: format!("{road}_0"),
                        length_mm: 28_000,
                        vehicles_at: positions
                            .iter()
                            .map(|&(position, trips)| {
                                let trip = |index| format!("{road}-{position}-{index}");
                                (position, (0..trips).map(trip).collect())
                            })
                            .collect(),
                    };
                    (road.to_owned(), destination)
                })
                .collect(),
            positions: Vec::new(),
        }
    }

    fn fixture() -> (SumoNetwork, Vec<crate::output::model::VehicleProfile>) {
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
        (network, profiles)
    }

    fn assess_arrivals(options: GroupAssessmentOptions, arrivals: &Arrivals) -> GroupAssessment {
        let (network, profiles) = fixture();
        let report_source = ReportSource::unverified_unknown();
        assess_network(
            &NetworkSource {
                network: &network,
                signals: &[],
                profiles: &profiles,
                arrivals,
                report_source: &report_source,
            },
            &TopologyConvertOptions::default(),
            options,
        )
        .expect("assessment")
    }

    #[test]
    fn conversions_that_take_the_surveyed_plans_report_the_same() {
        let (network, profiles) = fixture();
        let report_source = ReportSource::unverified_unknown();
        let source = NetworkSource {
            network: &network,
            signals: &[],
            profiles: &profiles,
            arrivals: &Arrivals::default(),
            report_source: &report_source,
        };
        let conversion = TopologyConvertOptions::default();
        for skip_source_controls in [false, true] {
            let options = GroupAssessmentOptions {
                skip_source_controls,
                ..GroupAssessmentOptions::default()
            };
            let survey = survey_network(&source, &conversion, &options).expect("survey");
            assert_eq!(
                survey.plans.keys().collect::<Vec<_>>(),
                ["sumo:J", "sumo:K"]
            );
            let replanned = NetworkSurvey {
                plans: Arc::default(),
                ..survey.clone()
            };
            assert_eq!(
                assess_surveyed(&source, &conversion, &options, survey),
                assess_surveyed(&source, &conversion, &options, replanned)
            );
        }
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
                .contains("source yield obligations and no selected gap acceptance parameters")
        );

        // 结果与线程调度无关。
        assert_eq!(assess(false), enforced);
    }

    #[test]
    fn selected_gap_parameters_let_the_yielding_group_convert() {
        let options = GroupAssessmentOptions {
            gap_acceptance: Some(GapAcceptance::UrbanConservativeV1),
            ..GroupAssessmentOptions::default()
        };
        let selected = assess_with(options.clone());
        assert_eq!(selected.converted_groups(), 2);
        assert_eq!(
            selected.maneuvers_with_finding(RejectionCode::SourceYieldWithoutPlan),
            0
        );
        let report = serde_json::to_value(&selected).expect("report");
        assert_eq!(report["formatVersion"], "0.10");
        assert_eq!(report["gapAcceptance"], "urban-conservative-v1");
        assert_eq!(
            report["maneuvers"]["gapAcceptance"],
            "urban-conservative-v1"
        );
        assert_eq!(report["maneuvers"]["clearGroups"], 2);

        // 跳过来源控制检查时，转换不编制让行，逐条机动的核查仍按选定的参数。两处分别记录，
        // 参数不同的两份报告才能区分。
        for (gap_acceptance, clear_groups) in [(None, 1), (options.gap_acceptance, 2)] {
            let skipped = assess_with(GroupAssessmentOptions {
                skip_source_controls: true,
                gap_acceptance,
                ..GroupAssessmentOptions::default()
            });
            let report = serde_json::to_value(&skipped).expect("report");
            assert_eq!(report["sourceControls"], "skipped");
            assert!(report.get("gapAcceptance").is_none(), "{report}");
            assert_eq!(
                report["maneuvers"].get("gapAcceptance").cloned(),
                gap_acceptance.map(|_| serde_json::json!("urban-conservative-v1"))
            );
            assert_eq!(report["maneuvers"]["clearGroups"], clear_groups);
            assert_eq!(
                skipped.maneuvers_with_finding(RejectionCode::SourceYieldWithoutPlan),
                2 - clear_groups
            );
        }

        // 没有选定参数，或沿用来源路口几何时，不记录。
        for options in [
            GroupAssessmentOptions::default(),
            GroupAssessmentOptions {
                junction_geometry: JunctionGeometry::Source,
                ..options
            },
        ] {
            let report = serde_json::to_value(assess_with(options)).expect("report");
            assert!(report.get("gapAcceptance").is_none(), "{report}");
            assert!(
                report["maneuvers"].get("gapAcceptance").is_none(),
                "{report}"
            );
        }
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
    fn skipping_source_controls_lets_the_crossing_group_convert() {
        let skipped = assess(true);
        assert_eq!(skipped.groups(), 2);
        // 两条直行连接相交。来源声明了冲突和让行，近到车身可能相碰不再是拒绝理由。
        assert_eq!(skipped.converted_groups(), 2);
        assert_eq!(
            skipped.rejected_groups(RejectionCode::SourceYieldWithoutPlan),
            0
        );
        let report = serde_json::to_value(&skipped).expect("report");
        assert_eq!(report["sourceControls"], "skipped");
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

    /// 一条两车道的道路接到一个直行路口。两条车道在来源里路幅恰好相接，折点错开 0.16 m，
    /// 外侧车道的折点前有一条 0.6 m 的短弦，倒圆半径因此较小。全部坐标向北平移 `north` 米。
    fn touching_lanes_before_a_bend(north: f64) -> GroupAssessment {
        let shape = |points: &[[f64; 2]]| {
            points
                .iter()
                .map(|[x, y]| format!("{x:.2},{:.2}", y + north))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let lane = |id: &str, index: u32, points: &[[f64; 2]]| {
            let length: f64 = points
                .windows(2)
                .map(|w| libm::hypot(w[1][0] - w[0][0], w[1][1] - w[0][1]))
                .sum();
            format!(
                r#"<lane id="{id}" index="{index}" length="{length:.2}" speed="10" shape="{}"/>"#,
                shape(points)
            )
        };
        let xml = format!(
            r#"<net>
              <location netOffset="0,0" convBoundary="-200,-200,200,200"/>
              <edge id="W" from="w" to="J">{}{}</edge>
              <edge id="E" from="J" to="e">{}{}</edge>
              <edge id=":J_0" function="internal">{}{}</edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0 :J_0_1" shape="{}">
                <request index="0" response="00" foes="00" cont="0"/>
                <request index="1" response="00" foes="00" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from="W" to="E" fromLane="1" toLane="1" via=":J_0_1"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
              <connection from=":J_0" to="E" fromLane="1" toLane="1"/>
            </net>"#,
            lane("W_0", 0, &[[0., 0.], [25., 0.], [50., 2.5]]),
            lane(
                "W_1",
                1,
                &[[0., 3.2], [24.24, 3.2], [24.84, 3.2], [49.84, 5.7]]
            ),
            lane("E_0", 0, &[[70., 4.5], [100., 7.5]]),
            lane("E_1", 1, &[[69.84, 7.7], [99.84, 10.7]]),
            lane(":J_0_0", 0, &[[50., 2.5], [70., 4.5]]),
            lane(":J_0_1", 1, &[[49.84, 5.7], [69.84, 7.7]]),
            shape(&[[49., 0.], [71., 2.], [70., 10.], [48., 8.]]),
        );
        let network = crate::sumo::parse_sumo_network_xml(&xml).expect("network");
        let (_, profiles) = fixture();
        assess_network(
            &NetworkSource {
                network: &network,
                signals: &[],
                profiles: &profiles,
                arrivals: &Arrivals::default(),
                report_source: &ReportSource::unverified_unknown(),
            },
            &TopologyConvertOptions::default(),
            GroupAssessmentOptions {
                junction_geometry: JunctionGeometry::Source,
                ..GroupAssessmentOptions::default()
            },
        )
        .expect("assessment")
    }

    #[test]
    fn lanes_that_touch_in_the_source_are_judged_alike_wherever_the_network_lies() {
        for north in [0., 20.] {
            let report = touching_lanes_before_a_bend(north);
            let text = serde_json::to_string_pretty(&report).expect("report");
            assert_eq!(report.lanes.new_overlaps, 1, "{north}: {text}");
            let row = &report.lanes.overlaps[0];
            assert_eq!(row.lanes, ["sumo:W_0", "sumo:W_1"]);
            assert_eq!((row.source_gap_mm, row.published_overlap_mm), (0, 26));
        }
    }

    /// 指定来源组的结果与全网评估里的同一组逐项相同：结论、拒绝代码、涉及的对象和文字，
    /// 以及逐条机动的核查。
    fn assert_same_outcomes(partial: &GroupAssessment, whole: &GroupAssessment, groups: &[usize]) {
        let selected: Vec<_> = groups.iter().map(|&index| &whole.groups[index]).collect();
        assert_eq!(partial.groups.iter().collect::<Vec<_>>(), selected);
        assert_eq!(partial.partial_of(), Some(whole.groups()));
        assert_eq!(partial.summary.groups, groups.len());
        assert_eq!(partial.maneuvers.is_some(), whole.maneuvers.is_some());
        if let (Some(partial), Some(whole)) = (&partial.maneuvers, &whole.maneuvers) {
            let rows: Vec<_> = whole
                .rows
                .iter()
                .filter(|row| groups.contains(&row.group))
                .collect();
            assert_eq!(partial.rows.iter().collect::<Vec<_>>(), rows);
            // 只计所选来源组用到的车道。
            assert!(partial.kept_window_lanes <= whole.kept_window_lanes);
        }
    }

    #[test]
    fn a_selected_source_group_gets_the_same_outcome_as_in_the_whole_assessment() {
        for options in [
            GroupAssessmentOptions::default(),
            GroupAssessmentOptions {
                skip_source_controls: true,
                ..GroupAssessmentOptions::default()
            },
            GroupAssessmentOptions {
                junction_geometry: JunctionGeometry::Source,
                ..GroupAssessmentOptions::default()
            },
        ] {
            let whole = assess_with(options.clone());
            assert_eq!(whole.partial_of(), None);
            // 来源的写法和报告里带前缀的写法都可以；`K` 的序号仍是它在全网里的序号。
            for (junction, index) in [("J", 0), ("sumo:K", 1)] {
                let partial = assess_with(GroupAssessmentOptions {
                    junctions: BTreeSet::from([junction.to_owned()]),
                    ..options.clone()
                });
                assert_same_outcomes(&partial, &whole, &[index]);
            }
        }
    }

    #[test]
    fn kept_window_lanes_count_only_the_lanes_of_the_selected_groups() {
        // `J` 的进出道路各有一条车道，没有换道窗口；`K` 的进出道路各有两条平行车道，
        // 可以相互换道。
        let edge = |id: &str, from: &str, to: &str, x: f64, lanes: u32| {
            let rows: String = (0..lanes)
                .map(|index| {
                    let z = 3.2 * f64::from(index);
                    format!(
                        r#"<lane id="{id}_{index}" index="{index}" length="80" speed="10" shape="{x},{z} {},{z}"/>"#,
                        x + 80.
                    )
                })
                .collect();
            format!(r#"<edge id="{id}" from="{from}" to="{to}">{rows}</edge>"#)
        };
        let junction = |id: &str, x: f64, lanes: u32, entry: &str, exit: &str| {
            let inner = |index| format!(":{id}_0_{index}");
            let rows: String = (0..lanes)
                .map(|index| {
                    let z = 3.2 * f64::from(index);
                    format!(
                        r#"<lane id="{}" index="{index}" length="20" speed="10" shape="{x},{z} {},{z}"/>"#,
                        inner(index),
                        x + 20.
                    )
                })
                .collect();
            let names: Vec<_> = (0..lanes).map(inner).collect();
            let requests: String = (0..lanes)
                .map(|index| {
                    let none = "0".repeat(lanes as usize);
                    format!(
                        r#"<request index="{index}" response="{none}" foes="{none}" cont="0"/>"#
                    )
                })
                .collect();
            let connections: String = (0..lanes)
                .map(|index| {
                    format!(
                        r#"<connection from="{entry}" to="{exit}" fromLane="{index}" toLane="{index}" via="{}"/><connection from=":{id}_0" to="{exit}" fromLane="{index}" toLane="{index}"/>"#,
                        inner(index)
                    )
                })
                .collect();
            (
                format!(r#"<edge id=":{id}_0" function="internal">{rows}</edge>"#),
                format!(
                    r#"<junction id="{id}" type="priority" intLanes="{}" shape="{},-6 {},-6 {},12 {},12">{requests}</junction>"#,
                    names.join(" "),
                    x - 1.,
                    x + 21.,
                    x + 21.,
                    x - 1.
                ),
                connections,
            )
        };
        let (j_edge, j_node, j_links) = junction("J", 0., 1, "JW", "JE");
        let (k_edge, k_node, k_links) = junction("K", 300., 2, "KW", "KE");
        let ends: String = ["jw", "je", "kw", "ke"]
            .map(|id| format!(r#"<junction id="{id}" type="dead_end" intLanes=""/>"#))
            .concat();
        let xml = [
            r#"<net><location netOffset="0,0" convBoundary="-500,-500,500,500"/>"#.to_owned(),
            edge("JW", "jw", "J", -80., 1),
            edge("JE", "J", "je", 20., 1),
            edge("KW", "kw", "K", 220., 2),
            edge("KE", "K", "ke", 320., 2),
            j_edge,
            k_edge,
            ends,
            j_node,
            k_node,
            j_links,
            k_links,
            "</net>".to_owned(),
        ]
        .concat();
        let network = crate::sumo::parse_sumo_network_xml(&xml).expect("network");
        let (_, profiles) = fixture();
        let kept = |junctions: &[&str]| {
            let report = assess_network(
                &NetworkSource {
                    network: &network,
                    signals: &[],
                    profiles: &profiles,
                    arrivals: &Arrivals::default(),
                    report_source: &ReportSource::unverified_unknown(),
                },
                &TopologyConvertOptions::default(),
                GroupAssessmentOptions {
                    junctions: junctions.iter().map(|id| (*id).to_owned()).collect(),
                    ..GroupAssessmentOptions::default()
                },
            )
            .expect("assessment");
            report.maneuvers.expect("maneuver survey").kept_window_lanes
        };
        assert_eq!(kept(&[]), 4);
        assert_eq!(kept(&["J"]), 0);
        assert_eq!(kept(&["K"]), 4);
        assert_eq!(kept(&["J", "K"]), 4);
    }

    #[test]
    fn a_report_states_which_source_groups_it_covers() {
        let whole = serde_json::to_value(assess(false)).expect("report");
        assert_eq!(
            whole["scope"],
            serde_json::json!({ "coverage": "allGroups", "sourceGroups": 2 })
        );
        let partial = assess_with(GroupAssessmentOptions {
            junctions: BTreeSet::from(["K".to_owned()]),
            ..GroupAssessmentOptions::default()
        });
        let partial = serde_json::to_value(&partial).expect("report");
        assert_eq!(
            partial["scope"],
            serde_json::json!({
                "coverage": "selectedGroups", "sourceGroups": 2, "junctions": ["sumo:K"]
            })
        );
        assert_eq!(partial["summary"]["groups"], 1);
    }

    #[test]
    fn junctions_select_whole_source_groups_and_unknown_ones_are_rejected() {
        let group = |junctions: &[&str]| SourceGroup {
            junctions: junctions.iter().map(|&id| id.to_owned()).collect(),
            maneuvers: 1,
        };
        let groups = || vec![group(&["a"]), group(&["b", "c"]), group(&["d"])];
        let select = |junctions: &[&str]| {
            let junctions = junctions.iter().map(|&id| id.to_owned()).collect();
            select_groups(groups(), &junctions)
                .map(|rows| rows.into_iter().map(|(index, _)| index).collect::<Vec<_>>())
        };
        assert_eq!(select(&[]).expect("all"), [0, 1, 2]);
        // 同一来源组的两个路口只选出一组，组里的其余路口随之参加。
        assert_eq!(select(&["c", "b"]).expect("one group"), [1]);
        assert_eq!(select(&["d", "a"]).expect("two groups"), [0, 2]);
        // 有一个路口不属于任何来源组就整次拒绝，不悄悄缩小范围。
        let error = select(&["a", "x", "y"]).unwrap_err();
        assert_eq!(
            error.rejection(),
            (
                RejectionCode::ConverterInvariant,
                vec!["x".to_owned(), "y".to_owned()]
            )
        );
    }

    #[test]
    fn arrival_positions_count_only_where_the_source_group_converts() {
        let requested = arrivals(&[("E", &[(10_000, 2), (16_000, 1)]), ("KE", &[(10_000, 1)])]);
        // 沿用来源的路口内部车道时两个来源组都能转换，三个到达位置都从制品里找到。
        let source = assess_arrivals(
            GroupAssessmentOptions {
                junction_geometry: JunctionGeometry::Source,
                ..GroupAssessmentOptions::default()
            },
            &requested,
        );
        assert_eq!(source.converted_groups(), 2);
        assert_eq!(source.missing_arrivals(), (0, 0));
        let report = serde_json::to_value(&source).expect("report");
        assert_eq!(
            report["arrivals"],
            serde_json::json!({
                "roads": 2, "positions": 3, "published": 3, "roadsWithoutLane": 0, "missing": []
            })
        );
        // 重新生成时 `KE` 所在的来源组被拒，它的到达位置不计入。
        let regenerated = assess_arrivals(GroupAssessmentOptions::default(), &requested);
        assert_eq!(regenerated.converted_groups(), 1);
        let counted = &regenerated.arrivals;
        assert_eq!(
            (counted.roads, counted.positions, counted.published),
            (1, 2, 2)
        );
    }

    #[test]
    fn an_arrival_position_the_artifact_does_not_hold_is_missing() {
        // 制品按一个到达位置编译，再按两个到达位置核对：多出的一个在制品里没有切点。
        let (network, profiles) = fixture();
        let compiled = arrivals(&[("E", &[(10_000, 2)])]);
        let (artifacts, ..) = convert_network_packages_with_splice(
            &network,
            &[],
            &profiles,
            &TopologyConvertOptions::default(),
            ReportSource::unverified_unknown(),
            &compiled,
            &SurveyedPlans::new(),
        )
        .expect("artifacts");
        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .expect("revision");
        let requested = arrivals(&[("E", &[(10_000, 2), (16_000, 3)])]);
        let rows = arrivals::read_back(&network, &revision, &requested);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows["E"].missing().collect::<Vec<_>>(), [(16_000, 3)]);
    }

    #[test]
    fn missing_arrivals_are_merged_by_road_and_listed_with_their_trips() {
        let row = |requested: &[(u32, usize)], published: &[u32]| RoadArrivals {
            requested: requested.iter().copied().collect(),
            published: published.iter().copied().collect(),
        };
        // `A` 在两个来源组里各读回一次，各提供一个位置；`B` 没有提供任何位置。
        let a = [(5_000, 2), (7_000, 1), (9_000, 4)];
        let report = arrival_report(vec![
            BTreeMap::from([("A".to_owned(), row(&a, &[5_000]))]),
            BTreeMap::from([
                ("A".to_owned(), row(&a, &[7_000])),
                ("B".to_owned(), row(&[(3_000, 3), (8_000, 1)], &[])),
            ]),
        ]);
        assert_eq!(
            serde_json::to_value(&report).expect("report"),
            serde_json::json!({
                "roads": 2, "positions": 5, "published": 2, "roadsWithoutLane": 1,
                "missing": [
                    { "road": "sumo:A", "positionsMm": [9_000], "trips": 4 },
                    { "road": "sumo:B", "positionsMm": [3_000, 8_000], "trips": 4 },
                ]
            })
        );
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

    /// 每种结果各取机动最少的一个来源组单独评估，结果须与全网评估相同。用完候选额度的
    /// 来源组单独就要几分钟，不取。
    fn assert_selected_groups_match(
        source: &Path,
        whole: &GroupAssessment,
        options: &GroupAssessmentOptions,
    ) {
        let mut picked: BTreeMap<&str, &GroupOutcome> = BTreeMap::new();
        for group in &whole.groups {
            let kind = match &group.result {
                GroupResult::Converted { .. } => "converted",
                GroupResult::Rejected {
                    code: RejectionCode::RecoveryBudget,
                    ..
                } => continue,
                GroupResult::Rejected { code, .. } => code.stable_name(),
            };
            let slot = picked.entry(kind).or_insert(group);
            if group.maneuvers < slot.maneuvers {
                *slot = group;
            }
        }
        assert!(picked.len() > 1 && picked.contains_key("converted"));
        let mut groups: Vec<usize> = picked.values().map(|group| group.index).collect();
        groups.sort_unstable();
        let partial = assess_groups(
            source,
            GroupAssessmentOptions {
                junctions: picked
                    .values()
                    .map(|group| group.junctions[0].clone())
                    .collect(),
                ..options.clone()
            },
        )
        .expect("partial assessment");
        assert_same_outcomes(&partial, whole, &groups);
    }

    /// 一份全网评估报告的写出位置。没有指定目录时不写。
    struct ReportOutput(Option<PathBuf>);

    impl ReportOutput {
        fn write(self, report: &GroupAssessment) {
            let Some(path) = self.0 else {
                return;
            };
            std::fs::create_dir_all(path.parent().expect("report directory"))
                .expect("create report directory");
            let file = std::fs::File::create_new(path).expect("create report");
            report
                .write_json(io::BufWriter::new(file))
                .expect("write report");
        }
    }

    /// `LUST_ASSESSMENT_OUTPUT_DIR` 指定的目录。设了它，基线测试就把报告写成该目录下的
    /// `<name>.json`，供核对转换器改动时直接使用，不必再用 `assess-groups` 重算。
    fn report_directory() -> Option<PathBuf> {
        std::env::var_os("LUST_ASSESSMENT_OUTPUT_DIR").map(PathBuf::from)
    }

    /// 先检查全部报告都没有重名，再读取来源和评估。已有的报告可能出自另一份代码，既不
    /// 覆盖，也不让两次运行的报告混在一个目录里。
    fn with_reports<const N: usize, T>(
        directory: Option<&Path>,
        names: [&str; N],
        assess: impl FnOnce([ReportOutput; N]) -> T,
    ) -> T {
        assess(names.map(|name| {
            let path = directory.map(|directory| directory.join(format!("{name}.json")));
            if let Some(path) = &path {
                assert!(!path.exists(), "report exists: {}", path.display());
            }
            ReportOutput(path)
        }))
    }

    #[test]
    fn a_leftover_report_stops_the_baseline_before_it_assesses_anything() {
        let directory =
            std::env::temp_dir().join(format!("lust-assessment-reports-{}", std::process::id()));
        std::fs::create_dir(&directory).expect("report directory");
        let [first, second] = ["first.json", "second.json"].map(|file| directory.join(file));
        std::fs::write(&second, "earlier run").expect("leftover report");
        let mut assessed = false;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            with_reports(Some(&directory), ["first", "second"], |_| {
                assessed = true;
            });
        }));
        assert!(outcome.is_err());
        assert!(!assessed);
        assert!(!first.exists());
        let kept = std::fs::read_to_string(&second).expect("leftover report");
        assert_eq!(kept, "earlier run");

        // 没有重名时两份都写出，内容与 `assess-groups` 的输出相同。
        std::fs::remove_file(&second).expect("remove leftover report");
        let report = assess(false);
        with_reports(Some(&directory), ["first", "second"], |outputs| {
            for output in outputs {
                output.write(&report);
            }
        });
        let mut expected = Vec::new();
        report.write_json(&mut expected).expect("report");
        for path in [first, second] {
            assert_eq!(std::fs::read(path).expect("report"), expected);
        }
        std::fs::remove_dir_all(&directory).expect("remove report directory");
    }

    /// 固定来源上的逐来源组基线。数字只应随转换器的改进增加。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_group_assessment() {
        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = |skip_source_controls| GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            skip_source_controls,
            ..GroupAssessmentOptions::default()
        };
        let names = ["5deg-regenerated", "5deg-regenerated-skip-source-controls"];
        let directory = report_directory();
        let (enforced, skipped) = with_reports(directory.as_deref(), names, |[first, second]| {
            let inputs =
                AssessmentInputs::read(&source, &options(false)).expect("fixed LuST inputs");
            let (network, conversion) = (inputs.source(), &inputs.verified.options);
            // 整网核查耗时长，两种配置共用一份。它与来源控制选项无关，由
            // `every_maneuver_lists_its_connection_and_all_source_control_findings` 核对。
            let survey = survey_network(&network, conversion, &options(false)).expect("survey");
            let enforced = assess_surveyed(&network, conversion, &options(false), survey.clone());
            first.write(&enforced);
            let skipped = assess_surveyed(&network, conversion, &options(true), survey);
            second.write(&skipped);
            (enforced, skipped)
        });
        assert_selected_groups_match(&source, &enforced, &options(false));
        assert_eq!(
            (enforced.summary.groups, enforced.summary.maneuvers),
            (1_992, 14_098)
        );
        assert_eq!(
            (
                enforced.summary.converted_groups,
                enforced.summary.converted_maneuvers
            ),
            (157, 521)
        );
        let controls = [
            (RejectionCode::SourceYieldWithoutPlan, 1_754),
            (RejectionCode::SourceRequestAsymmetric, 52),
            (RejectionCode::SourceContinuation, 3),
        ];
        // 每张表都是完整的：没有列出的类别，包括未归类和笼统的校验类，都是 0 组。
        assert_eq!(
            rejected(&enforced),
            expected(
                controls
                    .into_iter()
                    .chain([
                        (RejectionCode::LaneNotEmittable, 8),
                        (RejectionCode::InteractionNewOverlap, 7),
                        (RejectionCode::ConnectionMissing, 3),
                        (RejectionCode::InteractionUnproven, 3),
                        (RejectionCode::ConnectionNearLane, 2),
                        (RejectionCode::RoadEditingSource, 2),
                        (RejectionCode::CompilerRejected, 1),
                    ])
                    .collect::<Vec<_>>()
            )
        );

        assert_eq!(
            (
                skipped.summary.converted_groups,
                skipped.summary.converted_maneuvers
            ),
            (1_681, 11_452)
        );
        assert_eq!(
            rejected(&skipped),
            expected([
                (RejectionCode::LaneNotEmittable, 119),
                (RejectionCode::LaneChangeWindowChanged, 61),
                (RejectionCode::OccupancyAtSignal, 45),
                (RejectionCode::ConnectionMissing, 17),
                (RejectionCode::ConnectionWeave, 17),
                (RejectionCode::ConflictPassage, 8),
                // 到达站位设为折点的条件不成立，切出的片段短于规范弦长下限。
                (RejectionCode::CompilerRejected, 11),
                (RejectionCode::InteractionNewOverlap, 10),
                (RejectionCode::InteractionUnproven, 10),
                (RejectionCode::InteractionPrecondition, 6),
                (RejectionCode::ConnectionNearLane, 2),
                (RejectionCode::GateStorage, 3),
                (RejectionCode::RoadEditingSource, 2),
            ])
        );

        // 整网逐条机动的核查。连接规划的数字只应随转换器的改进增加，来源控制检查的
        // 发现只应减少。
        let maneuvers = enforced.maneuvers.as_ref().expect("maneuver survey");
        assert_eq!((maneuvers.total, maneuvers.connected), (14_098, 14_047));
        assert_eq!(
            maneuvers.without_connection,
            BTreeMap::from([("attachment", 6), ("candidates", 45)])
        );
        // 半径小于目标的机动照常转换，逐条列出，最急的在前。其中 367 条是直行，目标按道路限速定。
        let tightest = &maneuvers.below_target_radius[0];
        let turns = (maneuvers.below_target_radius.iter())
            .filter(|row| row.target_radius_mm == 6_000)
            .count();
        assert_eq!(
            (
                maneuvers.below_target_radius.len(),
                turns,
                tightest.id.as_str(),
                tightest.min_radius_mm
            ),
            (
                1_485,
                1_118,
                "sumo:-27536:-31496#7_0-to---31974_0::-27536_7_0",
                1_406
            )
        );
        // 取得连接的高速公路出入口渐变段中，四处的七条因车道不够长没有达到 80 m，最短的在前。
        let short: Vec<_> = maneuvers
            .below_target_taper
            .iter()
            .map(|taper| taper.length_mm)
            .collect();
        assert_eq!(
            (maneuvers.motorway_tapers, short.as_slice()),
            (
                85,
                [42_758, 42_763, 53_360, 53_413, 55_542, 58_078, 74_383].as_slice()
            )
        );
        // `-31622#4-AddedOnRampNode` 上两条并排的车道都达到 80 m。它们的限速是 130 km/h，目标半径约
        // 237 m，其中一条为此占用更长的车道。
        let ramp = "sumo:-31622#4-AddedOnRampNode:";
        let lengths: Vec<_> = maneuvers
            .rows
            .iter()
            .filter(|row| row.id.starts_with(ramp))
            .filter_map(|row| match row.connection {
                Connection::Planned(record) => record.taper_length_mm(),
                Connection::Missing { .. } => None,
            })
            .collect();
        assert_eq!(lengths, [107_549, 80_521]);
        let findings = [
            (RejectionCode::SourceYieldWithoutPlan, 6_065),
            (RejectionCode::SourceContinuation, 4),
            (RejectionCode::SourceRequestAsymmetric, 125),
        ];
        for (code, count) in findings {
            assert_eq!(enforced.maneuvers_with_finding(code), count, "{code:?}");
        }
        assert_eq!(maneuvers.source_control_findings.len(), findings.len());
        assert_eq!(
            (maneuvers.without_source_control_findings, maneuvers.clear),
            (7_905, 7_875)
        );
        assert_eq!(
            (
                maneuvers.connected_groups,
                maneuvers.groups_without_source_control_findings,
                maneuvers.clear_groups
            ),
            (1_956, 183, 178)
        );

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

    /// 固定来源上编制来源让行后的逐组结果。没有选定间隙接受参数时的结果由
    /// `fixed_lust_group_assessment` 记录。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_source_yield_assessment() {
        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            gap_acceptance: Some(GapAcceptance::UrbanConservativeV1),
            ..GroupAssessmentOptions::default()
        };
        let directory = report_directory();
        let names = ["5deg-regenerated-source-yield"];
        let report = with_reports(directory.as_deref(), names, |[output]| {
            let report = assess_groups(&source, options).expect("assessment");
            output.write(&report);
            report
        });
        assert_eq!(
            (
                report.summary.converted_groups,
                report.summary.converted_maneuvers
            ),
            (1_489, 10_341)
        );
        assert_eq!(
            rejected(&report),
            expected([
                (RejectionCode::ConflictPassage, 203),
                (RejectionCode::LaneNotEmittable, 108),
                (RejectionCode::SourceRequestAsymmetric, 52),
                (RejectionCode::LaneChangeWindowChanged, 47),
                (RejectionCode::ConnectionMissing, 17),
                (RejectionCode::ConnectionWeave, 17),
                (RejectionCode::CompilerRejected, 11),
                (RejectionCode::InteractionNewOverlap, 10),
                (RejectionCode::InteriorGate, 10),
                (RejectionCode::GateStorage, 11),
                (RejectionCode::InteractionUnproven, 9),
                (RejectionCode::SourceContinuation, 3),
                (RejectionCode::ConnectionNearLane, 2),
                (RejectionCode::RoadEditingSource, 2),
                // `-5428` 的让行关系成环。
                (RejectionCode::SourceYieldWithoutPlan, 1),
            ])
        );
        // 停止线后移以后才能转换的来源组。
        let setbacks: Vec<_> = report
            .groups
            .iter()
            .filter_map(|group| match &group.result {
                GroupResult::Converted {
                    stop_line_setbacks_mm: setbacks,
                    ..
                } => setbacks.values().max(),
                GroupResult::Rejected { .. } => None,
            })
            .collect();
        assert_eq!(setbacks.len(), 59);
        assert!(setbacks.iter().all(|&&setback| setback <= MAX_SETBACK_MM));
        // 按尺寸范围重算后，以下四组的停止线需要额外后移。共用入口的各条机动取值相同。
        let outcome = |id: &str| {
            &report
                .groups
                .iter()
                .find(|group| group.junctions.iter().any(|key| key == id))
                .expect("fixed source junction")
                .result
        };
        for (id, expected) in [
            ("sumo:-12622", &[2_439][..]),
            ("sumo:-20892", &[1_145, 1_145]),
            ("sumo:-32798-AddedOnRampNode", &[2_582]),
            ("sumo:-9646", &[1_384, 1_384, 1_532, 1_532]),
        ] {
            let GroupResult::Converted {
                stop_line_setbacks_mm,
                ..
            } = outcome(id)
            else {
                panic!("expected a converted group at {id}")
            };
            let mut actual: Vec<_> = stop_line_setbacks_mm.values().copied().collect();
            actual.sort_unstable();
            assert_eq!(actual, expected, "{id}");
        }
        for id in ["sumo:-20782", "sumo:-26782"] {
            assert!(
                matches!(
                    outcome(id),
                    GroupResult::Rejected {
                        code: RejectionCode::GateStorage,
                        ..
                    }
                ),
                "{id}"
            );
        }
        // 各有一条机动改在停止线等候的来源组。
        let waits: Vec<_> = report
            .groups
            .iter()
            .filter_map(|group| match &group.result {
                GroupResult::Converted {
                    stop_line_waits, ..
                } => Some(stop_line_waits.len()),
                GroupResult::Rejected { .. } => None,
            })
            .filter(|&count| count > 0)
            .collect();
        assert_eq!(waits, [1; 15]);
        let findings = [
            (RejectionCode::SourceContinuation, 4),
            (RejectionCode::SourceRequestAsymmetric, 125),
        ];
        for (code, count) in findings {
            assert_eq!(report.maneuvers_with_finding(code), count, "{code:?}");
        }
        let maneuvers = report.maneuvers.as_ref().expect("maneuver survey");
        assert_eq!(maneuvers.source_control_findings.len(), findings.len());
    }

    /// 固定来源上默认 2° 方向档的连接规划覆盖。5° 的数字由
    /// `fixed_lust_group_assessment` 记录。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_connection_coverage_at_2deg() {
        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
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
                &NetworkSource {
                    network: &input.network,
                    signals: &input.signals,
                    profiles: input.profiles.rows(),
                    arrivals: &arrivals,
                    report_source: &input.source,
                },
                &topology,
                &input.options,
                &(0..1_992).collect::<Vec<_>>(),
            )
            .expect("maneuver survey")
            .0,
            input.options.gap_acceptance,
        );
        // 直道的端向不因所接路口改变，端向一致的多车道直道都按共享走廊发射，来源里能
        // 执行的换道窗口随之进入基线；这些车道上的接点须留在原窗口之外。
        //
        // 到达站位与方向档无关。两档下都只剩一条 0.103 m 的短车道没有接点，
        // 它两端的两个路口各有一条机动。
        assert_eq!(
            (
                report.total,
                report.connected,
                report.connected_groups,
                report.kept_window_lanes,
                report.without_connection["attachment"]
            ),
            (14_098, 13_663, 1_704, 178, 6)
        );
    }

    /// 固定来源上，每个来源组裁剪后重新绑定的续行证据与整网相同。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_slices_keep_source_continuation_evidence() {
        use crate::convert::junction::RequestBindings;

        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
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
            let network = input.network.for_junction_owners(&junctions);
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

    /// 读一道门的结果。制品按参与者类别各给出一条门规则，转换器对各类别编制相同的控制，
    /// 所以逐类别读取并核对结果相同，每道门只计一次。
    fn gate_result<T: PartialEq + std::fmt::Debug>(
        revision: &laneflow_static_network::SharedNetworkRevision,
        policy: laneflow_static_network::PolicyView<'_>,
        gate: laneflow_static_contract::ManeuverGateOrdinal,
        read: impl Fn(laneflow_static_network::ResolvedGatePolicy) -> T,
    ) -> T {
        let rules = policy.gate_classes(gate);
        let classes = revision
            .identity()
            .entity_count(laneflow_static_contract::EntityKind::ParticipantClass);
        assert_eq!(rules.len(), classes as usize, "{gate:?}");
        let mut results = rules.iter().map(|&rule| (rule.class(), read(rule)));
        let (_, first) = results.next().expect("a rule for every class");
        for (class, result) in results {
            assert_eq!(result, first, "{gate:?}, {class:?}");
        }
        first
    }

    /// 固定来源的 `-19544`：请求 3、4 在首个相位是 `G`，让同相为 `g` 的请求 7，也让在路口内等候的
    /// 请求 1。制品里这两道门是许可，报告只列这两处改编，其余的门保持来源的等级。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_19544_reports_every_changed_green() {
        use laneflow_compiler::GateInterpretation::{
            PermissiveGroup, PhasedGroup, ProtectedGroup, Uncontrolled,
        };
        use laneflow_static_contract::{
            EntityKind, ManeuverGateOrdinal, RightOfWayPolicySetOrdinal,
        };

        use crate::convert::junction::RequestBindings;

        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            gap_acceptance: Some(GapAcceptance::UrbanConservativeV1),
            ..GroupAssessmentOptions::default()
        };
        let inputs = AssessmentInputs::read(&source, &options).expect("fixed LuST inputs");
        let source = inputs.source();
        let conversion = assessment_conversion(&inputs.verified.options, &options);
        let (network, programs, arrivals) = slice_source(&source, &["-19544"]);
        let (artifacts, _, _) = convert_network_packages_with_splice(
            &network,
            &programs,
            source.profiles,
            &conversion,
            source.report_source.clone(),
            &arrivals,
            &SurveyedPlans::new(),
        )
        .expect("convert -19544");

        let topology = normalize_network(&network, &conversion, source.report_source).unwrap();
        let requests = RequestBindings::new(&network, &topology);
        let index = |path: &str| requests.binding(path).expect("request").index;
        let changed: BTreeMap<_, _> = artifacts
            .junction_regeneration
            .iter()
            .filter_map(|(path, record)| {
                let record = serde_json::to_value(record).unwrap();
                let rows = record.get("yieldingGreens")?.as_array().unwrap();
                let rows: Vec<_> = rows
                    .iter()
                    .map(|row| {
                        let targets: BTreeSet<_> = row["yieldTo"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|id| index(id.as_str().unwrap()))
                            .collect();
                        (row["phase"].as_str().unwrap().to_owned(), targets)
                    })
                    .collect();
                Some((index(path), rows))
            })
            .collect();
        let first = vec![("sumo:-19544:phase-0".to_owned(), BTreeSet::from([1, 7]))];
        assert_eq!(changed, BTreeMap::from([(3, first.clone()), (4, first)]));

        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let policy = revision
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let gates = revision
            .traffic()
            .entity_counts()
            .count(EntityKind::ManeuverGate);
        let interpretations: Vec<_> = (0..gates)
            .map(|raw| {
                let gate = ManeuverGateOrdinal::from_raw(raw);
                gate_result(&revision, policy, gate, |rule| rule.interpretation())
            })
            .collect();
        let count = |kind| {
            interpretations
                .iter()
                .filter(|&&found| found == kind)
                .count()
        };
        assert_eq!(
            [ProtectedGroup, PermissiveGroup, PhasedGroup, Uncontrolled].map(count),
            [5, 2, 1, 1]
        );
    }

    /// 固定来源的 `-10130`：四条左转在路口内等候，其中请求 7、15 的最早接触落在连接开头的直弦内，
    /// 门须插在弦内。各相位的等级从制品读回，请求 12 的许可绿和保护绿与来源相同。请求 6、14 的 `G`
    /// 在换相后让仍在路口内等候的左转，编为许可，报告只列这两处改编。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_10130_reads_back_both_green_levels() {
        use laneflow_compiler::GateInterpretation::{PermissiveGroup, ProtectedGroup};
        use laneflow_static_contract::{
            EntityKind, ManeuverGateOrdinal, RightOfWayPolicySetOrdinal,
        };

        use crate::{
            convert::{junction::RequestBindings, routes::compiled::edge_ordinal},
            output::emit::edge_key,
        };

        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            gap_acceptance: Some(GapAcceptance::UrbanConservativeV1),
            ..GroupAssessmentOptions::default()
        };
        let inputs = AssessmentInputs::read(&source, &options).expect("fixed LuST inputs");
        let source = inputs.source();
        let conversion = assessment_conversion(&inputs.verified.options, &options);
        let (network, programs, arrivals) = slice_source(&source, &["-10130"]);
        let (artifacts, _, splice) = convert_network_packages_with_splice(
            &network,
            &programs,
            source.profiles,
            &conversion,
            source.report_source.clone(),
            &arrivals,
            &SurveyedPlans::new(),
        )
        .expect("convert -10130");
        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let topology = normalize_network(&network, &conversion, source.report_source).unwrap();
        let requests = RequestBindings::new(&network, &topology);
        let [program] = programs.as_slice() else {
            panic!("one signal program");
        };
        let policy = revision
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let relations = revision.traffic().relations();
        let maneuvers = revision.traffic().maneuvers();
        let gates: Vec<_> = (0..revision
            .traffic()
            .entity_counts()
            .count(EntityKind::ManeuverGate))
            .map(ManeuverGateOrdinal::from_raw)
            .collect();

        let index = |path: &str| requests.binding(path).expect("request").index;
        let mut waiting_inside = BTreeSet::new();
        let mut changed = BTreeMap::new();
        for (path, connectors) in &splice.expect("regenerated junction").connectors {
            let request = index(path);
            let record = serde_json::to_value(&artifacts.junction_regeneration[path]).unwrap();
            if record.get("interiorGate").is_some() {
                waiting_inside.insert(request);
            }
            let rows = record
                .get("yieldingGreens")
                .and_then(|rows| rows.as_array());
            for row in rows.into_iter().flatten() {
                let targets: BTreeSet<_> = row["yieldTo"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| index(id.as_str().unwrap()))
                    .collect();
                let phase = row["phase"].as_str().unwrap().to_owned();
                assert_eq!(changed.insert((request, phase), targets), None);
            }
            // 连接的首段只属于这一条机动。
            let connector = edge_ordinal(&revision, &edge_key(&connectors[0])).unwrap();
            let [entry] = gates
                .iter()
                .filter(|&&gate| {
                    let gate = relations.maneuver_gate(gate).unwrap();
                    let edges = maneuvers.maneuver_path(gate.path()).unwrap().edges();
                    gate.signal_group().is_some() && edges.contains(&connector)
                })
                .collect::<Vec<_>>()[..]
            else {
                panic!("one signalled gate for request {request}");
            };
            let rules = policy.gate_classes(*entry);
            assert_eq!(
                rules.len(),
                revision
                    .identity()
                    .entity_count(laneflow_static_contract::EntityKind::ParticipantClass)
                    as usize
            );
            for (phase, row) in program.phases.iter().enumerate() {
                let expected = match row.state.as_bytes()[request] {
                    b'g' => PermissiveGroup,
                    b'G' if [6, 14].contains(&request) => PermissiveGroup,
                    b'G' => ProtectedGroup,
                    _ => continue,
                };
                for &rule in rules {
                    assert_eq!(
                        policy.gate_interpretation_at(rule, phase),
                        Some(expected),
                        "request {request}, phase {phase}, class {:?}",
                        rule.class()
                    );
                }
            }
        }
        assert_eq!(waiting_inside, BTreeSet::from([4, 7, 12, 15]));
        let phase = "sumo:-10130:phase-4".to_owned();
        assert_eq!(
            changed,
            BTreeMap::from([
                ((6, phase.clone()), BTreeSet::from([4, 12])),
                ((14, phase), BTreeSet::from([4, 12])),
            ])
        );
        // 逐相位对照覆盖了请求 12 的两种绿灯：先是许可，随后是保护。
        let greens: String = program
            .phases
            .iter()
            .map(|row| char::from(row.state.as_bytes()[12]))
            .collect();
        assert_eq!(greens, "ggGyrrrr");
    }

    /// 一个来源组的制品里，由信号编制的内容。路口按机动所属计，一组可以有多个路口。
    #[derive(Default)]
    struct SignalLevels {
        /// 保护绿编为许可的机动所属的路口，每条机动一项。
        permissive: Vec<String>,
        /// 按相位解释的入口门，每个路口一项，逐门给出受保护的相位。
        phased: BTreeMap<u32, Vec<Vec<usize>>>,
        /// 改编为占用互斥的让行。
        ordered: usize,
    }

    fn read_signal_levels(artifacts: &TopologyArtifacts) -> SignalLevels {
        use laneflow_compiler::GateInterpretation::{PhasedGroup, ProtectedGroup};
        use laneflow_static_contract::{
            EntityKind, JunctionOrdinal, ManeuverGateOrdinal, RightOfWayPolicySetOrdinal,
        };

        let mut levels = SignalLevels::default();
        for (path, record) in &artifacts.junction_regeneration {
            let record = serde_json::to_value(record).unwrap();
            if record.get("yieldingGreens").is_some() {
                let junction = path.split(':').nth(1).unwrap();
                levels.permissive.push(junction.to_owned());
            }
            let ordered = record.get("signalOrderedYields");
            levels.ordered += ordered.map_or(0, |rows| rows.as_array().unwrap().len());
        }

        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let traffic = revision.traffic();
        let relations = traffic.relations();
        let counts = traffic.entity_counts();
        let policy = revision
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let mut owners = HashMap::new();
        for junction in 0..counts.count(EntityKind::Junction) {
            let movements = relations
                .junction_movements(JunctionOrdinal::from_raw(junction))
                .unwrap();
            for &movement in movements {
                for &path in relations.movement_paths(movement).unwrap() {
                    owners.insert(path, junction);
                }
            }
        }
        for ordinal in
            (0..counts.count(EntityKind::ManeuverGate)).map(ManeuverGateOrdinal::from_raw)
        {
            let protected = gate_result(&revision, policy, ordinal, |rule| {
                // 各控制器至多 14 个相位。黄灯沿用前一绿灯的等级，也在其内。
                (rule.interpretation() == PhasedGroup).then(|| {
                    (0..14)
                        .filter(|&phase| {
                            policy.gate_interpretation_at(rule, phase) == Some(ProtectedGroup)
                        })
                        .collect()
                })
            });
            if let Some(protected) = protected {
                let gate = relations.maneuver_gate(ordinal).unwrap();
                levels
                    .phased
                    .entry(owners[&gate.path()])
                    .or_default()
                    .push(protected);
            }
        }
        levels
    }

    /// 固定来源上含信号的来源组：能够转换的组数，以及制品里改编和按相位解释的数量。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_signal_gate_levels() {
        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            gap_acceptance: Some(GapAcceptance::UrbanConservativeV1),
            ..GroupAssessmentOptions::default()
        };
        let inputs = AssessmentInputs::read(&source, &options).expect("fixed LuST inputs");
        let source = inputs.source();
        let conversion = assessment_conversion(&inputs.verified.options, &options);
        let topology = normalize_network(source.network, &conversion, source.report_source)
            .expect("normalize");
        let entered: HashMap<&str, &str> = source
            .network
            .edges
            .iter()
            .filter_map(|edge| Some((edge.id.as_str(), edge.to_junction_id.as_deref()?)))
            .collect();
        let signalled: BTreeSet<&str> = source
            .network
            .connections
            .iter()
            .filter(|link| link.tl_id.is_some())
            .filter_map(|link| entered.get(link.from_edge_id.as_str()).copied())
            .collect();
        let groups: Vec<Vec<String>> =
            regeneration_groups(source.network, &topology, source.signals, source.arrivals)
                .expect("source groups")
                .into_iter()
                .map(|group| -> Vec<String> {
                    let bare = |id: String| id.trim_start_matches(SUMO_ID_PREFIX).to_owned();
                    group.junctions.into_iter().map(bare).collect()
                })
                .filter(|group| group.iter().any(|id| signalled.contains(id.as_str())))
                .collect();
        assert_eq!(groups.len(), 201);

        let next = AtomicUsize::new(0);
        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        let converted: Vec<(&[String], SignalLevels)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut read = Vec::new();
                        while let Some(group) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let junctions: Vec<_> = group.iter().map(String::as_str).collect();
                            let (network, programs, arrivals) = slice_source(&source, &junctions);
                            if let Ok((artifacts, _, _)) = convert_network_packages_with_splice(
                                &network,
                                &programs,
                                source.profiles,
                                &conversion,
                                source.report_source.clone(),
                                &arrivals,
                                &SurveyedPlans::new(),
                            ) {
                                read.push((group.as_slice(), read_signal_levels(&artifacts)));
                            }
                        }
                        read
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|handle| handle.join().unwrap())
                .collect()
        });
        assert_eq!(converted.len(), 136);
        let levels = || converted.iter().map(|(_, levels)| levels);
        let permissive: Vec<_> = levels().flat_map(|row| &row.permissive).collect();
        assert_eq!(
            (
                permissive.len(),
                permissive.iter().collect::<BTreeSet<_>>().len()
            ),
            (242, 118)
        );
        let phased: Vec<_> = levels().flat_map(|row| row.phased.values()).collect();
        assert_eq!(
            (phased.iter().map(|gates| gates.len()).sum(), phased.len()),
            (277_usize, 125)
        );
        assert_eq!(levels().map(|row| row.ordered).sum::<usize>(), 2_142);

        // `-8584` 与 `-18262` 共用控制器 `joinedS_0`。它的请求 0、1、2 在相位 4 是 `g`，在相位 5
        // 是 `G`，相位 6 的黄灯沿用保护。
        let (_, joined) = converted
            .iter()
            .find(|(group, _)| group.iter().any(|id| id == "-8584"))
            .expect("the joined group converts");
        assert_eq!(
            joined.phased.values().map(Vec::len).collect::<Vec<_>>(),
            [3, 3]
        );
        assert!(
            joined
                .phased
                .values()
                .any(|gates| gates.iter().all(|protected| *protected == [5, 6])),
            "{:?}",
            joined.phased
        );
    }

    /// 固定来源的三个来源组合编成一份制品。`-22650` 须后移停止线，`-12` 与 `-4214` 的直行须改按转弯的
    /// 目标半径规划。各组的重选互不影响，结果与逐组转换相同。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_groups_convert_together_as_they_do_alone() {
        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            gap_acceptance: Some(GapAcceptance::UrbanConservativeV1),
            ..GroupAssessmentOptions::default()
        };
        let inputs = AssessmentInputs::read(&source, &options).expect("fixed LuST inputs");
        let source = inputs.source();
        let conversion = assessment_conversion(&inputs.verified.options, &options);
        let records = |junctions: &[&str]| -> BTreeMap<String, serde_json::Value> {
            let (network, programs, arrivals) = slice_source(&source, junctions);
            let (artifacts, _, _) = convert_network_packages_with_splice(
                &network,
                &programs,
                source.profiles,
                &conversion,
                source.report_source.clone(),
                &arrivals,
                &SurveyedPlans::new(),
            )
            .unwrap_or_else(|error| panic!("convert {junctions:?}: {error}"));
            (artifacts.junction_regeneration.iter())
                .map(|(id, record)| (id.clone(), serde_json::to_value(record).unwrap()))
                .collect()
        };
        let has = |records: &BTreeMap<String, serde_json::Value>, field: &str| {
            records.values().any(|record| record.get(field).is_some())
        };
        let [moved, signalled, other] = ["-22650", "-12", "-4214"].map(|id| records(&[id]));
        assert!(has(&moved, "stopLineSetbackMm"));
        assert!(has(&signalled, "turnTargets") && has(&other, "turnTargets"));
        let together = records(&["-22650", "-12", "-4214"]);
        let alone: BTreeMap<_, _> = [moved, signalled, other].into_iter().flatten().collect();
        assert_eq!(together, alone);
    }

    /// 固定来源上沿用来源路口几何时的车道校验基线。完成转换的来源组和读回的车道只应随转换器的
    /// 改进增加；偏离出自折点的倒圆，车道数随读回的车道变化。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_source_junction_lane_baseline() {
        let source = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let options = GroupAssessmentOptions {
            direction_profile: DirectionProfile::Compact5Deg,
            junction_geometry: JunctionGeometry::Source,
            lane_deviation_limit_mm: Some(500),
            ..GroupAssessmentOptions::default()
        };
        let directory = report_directory();
        let report = with_reports(directory.as_deref(), ["5deg-source"], |[output]| {
            let report = assess_groups(&source, options.clone()).expect("fixed LuST assessment");
            output.write(&report);
            report
        });
        assert_selected_groups_match(&source, &report, &options);
        assert_eq!(
            (
                report.summary.converted_groups,
                report.summary.converted_maneuvers
            ),
            (1_036, 6_317)
        );
        // 路口 -12 的来源组须完成转换（#1800）。只看总数时，另一组补上相同的数量
        // 就会掩盖它被拒。
        let junction = format!("{SUMO_ID_PREFIX}-12");
        let group = report
            .groups
            .iter()
            .find(|group| group.junctions.contains(&junction))
            .expect("source group of junction -12");
        assert!(
            matches!(group.result, GroupResult::Converted { .. }),
            "junction -12: {:?}",
            group.result
        );
        assert_eq!(
            rejected(&report),
            expected([
                (RejectionCode::RecoveryExhausted, 559),
                (RejectionCode::LaneNotEmittable, 383),
                (RejectionCode::RecoveryBudget, 12),
                (RejectionCode::CompilerRejected, 1),
                (RejectionCode::RoadEditingSource, 1),
            ])
        );
        let lanes = &report.lanes;
        assert_eq!((lanes.checked, lanes.unresolved), (5_642, 0));
        assert_eq!(
            lanes.deviation_at_least,
            BTreeMap::from([
                ("50mm", 1_441),
                ("300mm", 370),
                ("500mm", 259),
                ("1000mm", 150),
            ])
        );
        // 偏离只出现在折点的倒圆处，最大值在约 90° 的折点上。
        assert_eq!(lanes.max_deviation_mm, 1_701);
        assert_eq!(lanes.over_limit, Some(259));
        // 新增重叠的来源组被拒，所以这里只能是 0。
        assert_eq!((lanes.pairs_checked, lanes.new_overlaps), (3_481, 0));
        assert_eq!(lanes.max_overlap_mm, 0);

        // 到达位置的提供情况。已提供的只应增加；没有车道提供到达位置的道路，按报告里的
        // 清单逐条查原因。
        let arrivals = &report.arrivals;
        assert_eq!(
            (arrivals.roads, arrivals.positions, arrivals.published),
            (1_576, 5_259, 5_221)
        );
        assert_eq!(
            (arrivals.roads_without_lane, arrivals.missing.len()),
            (14, 14)
        );
        // 同一位置可以是多条行程的终点，所以行程数单独固定。
        let trips: usize = arrivals.missing.iter().map(|row| row.trips).sum();
        assert_eq!(trips, 38);
    }
}
