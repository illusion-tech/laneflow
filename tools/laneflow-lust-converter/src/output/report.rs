//! Conversion report for the shared static bundle (§3.6).

use serde::Serialize;
use std::collections::BTreeMap;

use crate::{
    Result,
    convert::population::{
        POPULATION_CANDIDATE_COUNT, POPULATION_DEPART_END_SECONDS, POPULATION_DEPART_START_SECONDS,
        POPULATION_DERIVATION_ID, POPULATION_SELECTED_COUNT, PopulationOrdinal,
    },
    output::{
        digest::sha256_digest,
        geom::junction_curve::{ConnectionShape, MOTORWAY_TAPER_METERS},
        json_bytes,
    },
    source::{LUST_COMMIT, LUST_REPOSITORY, LUST_TAG},
};

/// 「声明的相位状态位置无受控 link」report 序列化视图（#253 K4a）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportUnclaimedArm {
    controller_id: String,
    missing_link_indices: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveredEdge {
    #[serde(flatten)]
    pub(super) measurement: Box<super::geom::recovery::GeometryObservation>,
    pub(super) source_length_m: f64,
    pub(super) compiled_length_mm: u32,
    pub(super) source_length_delta_m: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) shape_readback: Option<Box<ShapeReadback>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegeneratedManeuver {
    pub(super) connectors: Vec<String>,
    pub(super) source_length_m: f64,
    pub(super) published_length_m: f64,
    pub(super) source_deviation: super::source_shape::Deviation,
    #[serde(flatten)]
    pub(super) shape: ConnectionRecord,
    /// 各具名车型沿该连接的检查结论。只作记录，不决定连接能否发布。
    pub(super) vehicles: BTreeMap<String, VehicleRecord>,
    /// 连接已发布的车道宽度。
    pub(super) nominal_width_mm: u32,
    /// 以连接为轴、按车道宽度展开的路幅沿已发布折弦扫掠的结论。
    pub(super) nominal_width_sweep: VehicleSweep,
    /// 路幅越出可用路面的范围。扫掠结论为留在路面内时省略；结论不是留在路面内
    /// 而这里省略，只表示取样没有采到越出，不表示没有越出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) nominal_width_excursion: Option<Excursion>,
    /// 直行按道路限速定目标半径时所属路口不能转换，改为都按转弯的目标半径规划。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) turn_targets: bool,
    /// 为避开停止线之前的接触，入口车道的停止线从照常选取的位置后移的距离。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stop_line_setback_mm: Option<u32>,
    /// 在路口内等候让行的机动所设的内部机动门。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) interior_gate: Option<InteriorGate>,
    /// 来源让它在路口内等候，因取不到内部机动门而改在停止线等候。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stop_line_wait: Option<StopLineWait>,
    /// 来源要求让行、经证明不接触而移除的关系。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) removed_source_yields: Vec<RemovedSourceYield>,
    /// 始终由红灯隔开、先后交给信号而改编为占用互斥的来源让行，给出让行的对方机动。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) signal_ordered_yields: Vec<String>,
    /// 来源为保护绿、因所让的机动仍可能驶入或通过而编为许可的相位。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) yielding_greens: Vec<YieldingGreenPhase>,
}

impl RegeneratedManeuver {
    pub(crate) fn stop_line_setback_mm(&self) -> Option<u32> {
        self.stop_line_setback_mm
    }

    pub(crate) fn use_turn_targets(&mut self) {
        self.turn_targets = true;
    }

    pub(crate) fn uses_turn_targets(&self) -> bool {
        self.turn_targets
    }

    pub(crate) fn waits_at_stop_line(&self) -> bool {
        self.stop_line_wait.is_some()
    }
}

/// 一道内部机动门的位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteriorGate {
    /// 门到路口入口，即已发布的入口车道末端的距离。
    pub(super) distance_mm: u32,
    /// 来源内部等候点到来源入口车道末端的距离。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source_waiting_point_mm: Option<u32>,
}

/// 由路口内改到停止线的等候。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StopLineWait {
    /// 来源内部等候点到来源入口车道末端的距离。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source_waiting_point_mm: Option<u32>,
}

/// 一条移除的来源让行，以及不接触的证明范围。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemovedSourceYield {
    /// 来源要求让行的对方机动。
    pub(super) yield_to: String,
    /// 全部适用车型的车身沿本机动和对方都不接触的长度，各从进口车道起点到出口车道末端。
    pub(super) separated_over_mm: [u64; 2],
}

/// 一个由保护改编为许可的绿灯相位。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YieldingGreenPhase {
    pub(super) phase: String,
    /// 在这个相位仍可能驶入或通过、本机动须让的对方机动。
    pub(super) yield_to: Vec<String>,
}

/// 一条连接中心线的转弯缓急，在规划的点列上计算。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectionRecord {
    /// 约 1 m 长度内的平均转弯半径的最小值，向下取整。超过 1 km 时按直线省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) min_radius_mm: Option<u32>,
    /// 来回拐：从入口车道到出口车道途中各处转角的绝对值之和，减去两条车道方向之差的
    /// 绝对值。单位千分之一度，向上取整。
    pub(super) weave_millidegrees: u32,
    /// 高速公路出入口的渐变段连同路口内的部分按发布坐标量得的长度，向下取整。其他连接
    /// 没有这一项。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) taper_length_mm: Option<u32>,
}

impl From<ConnectionShape> for ConnectionRecord {
    fn from(shape: ConnectionShape) -> Self {
        Self {
            min_radius_mm: (shape.min_radius_m < 1_000.0)
                .then_some((shape.min_radius_m * 1_000.0) as u32),
            weave_millidegrees: shape.weave_millidegrees(),
            taper_length_mm: None,
        }
    }
}

impl ConnectionRecord {
    pub(crate) fn with_taper(self, metres: Option<f64>) -> Self {
        Self {
            taper_length_mm: metres.map(|metres| (metres * 1_000.0) as u32),
            ..self
        }
    }

    #[cfg(test)]
    pub(crate) fn taper_length_mm(self) -> Option<u32> {
        self.taper_length_mm
    }

    /// 渐变段短于目标时给出它的长度。
    pub(crate) fn below_target_taper(self) -> Option<u32> {
        self.taper_length_mm
            .filter(|&length| f64::from(length) < MOTORWAY_TAPER_METERS * 1_000.0)
    }

    /// 最小半径小于目标 `target_mm` 时给出它。
    pub(crate) fn below_target_radius(self, target_mm: u32) -> Option<u32> {
        self.min_radius_mm.filter(|&radius| radius < target_mm)
    }
}

/// 沿已发布折弦取样得到的越出范围。姿态沿每条弦按固定间距取点，轮廓同样按固定
/// 间距取点，属于估计，最大越出量是下界。站位是参考点自该机动首条连接起点起算的弧长。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Excursion {
    /// 首个越出姿态的站位，向下取整。
    pub(super) from_mm: u32,
    /// 末个越出姿态的站位，向上取整。
    pub(super) to_mm: u32,
    /// 取样点到可用路面的最大距离，向上取整。
    pub(super) max_mm: u32,
}

/// 一种具名车型沿一条重新生成连接的记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VehicleRecord {
    /// 连续检查采用的速度，即该连接已发布的限速。
    pub(super) speed_mm_s: u32,
    /// 以该速度沿设计曲线连续检查两侧前轮和车身时，最先不满足的一项。
    pub(super) design_curve: DesignCurveCheck,
    /// 车身沿已发布折弦扫掠的结论。
    pub(super) published_sweep: VehicleSweep,
    /// 车身越出可用路面的范围，站位取后轴中点。扫掠结论为留在路面内时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) published_excursion: Option<Excursion>,
}

/// 沿设计曲线的连续检查结论，按严重程度排序。转向限值施加于每个前轮。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DesignCurveCheck {
    /// 转角、转向角速率都在限值内，车身全程留在可用路面内。
    Clear,
    /// 没有设计曲线，或资料、额度不足，未能证明。
    Unproven,
    /// 车身越出可用路面。
    OutsideSurface,
    /// 前轮转向角速率超过限值。
    SteeringRate,
    /// 前轮转角超过限值，或内侧前轮无法向前滚动。
    SteeringAngle,
}

/// 车身或名义路幅扫掠相对该机动可用路面的结论，按严重程度排序。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum VehicleSweep {
    /// 全程留在可用路面内。
    Clear,
    /// 资料或额度不足，未能证明。
    #[default]
    Unproven,
    /// 已证明越出可用路面。
    OutsideSurface,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShapeReadback {
    pub original_rejection: &'static str,
    pub deviation: super::source_shape::Deviation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paired: Option<Box<PairedEvidence>>,
    pub neighbors: BTreeMap<String, NeighborReadback>,
    pub requests: BTreeMap<String, crate::convert::junction::requests::RequestBinding>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub contact_maps: BTreeMap<String, ContactMap>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NeighborReadback {
    pub source_clearance_m: f64,
    pub published_clearance_m: f64,
    pub meetings: Vec<super::proximity::Meeting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge: Option<Box<BridgeReadback>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation: Option<Box<ContactWitness>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_domain: Option<Box<super::proximity::RetainedDomain>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PairedEvidence {
    pub path: String,
    /// 按机动的行驶顺序。
    pub edges: [String; 2],
    pub join_degrees: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ContactMap {
    /// 路幅配对的分段点。每项依次为来源与读回的归一化弧长分数。
    pub knots: Vec<[f64; 2]>,
    pub upper_m: f64,
    pub source_fraction: f64,
    pub candidate_fraction: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct ContactWitness {
    pub paths: [String; 2],
    /// 每侧从当前车道到相接车道。两侧的每种组合均通过核查。
    pub lanes: [Vec<String>; 2],
    pub edges: [String; 2],
    pub meeting: super::proximity::Meeting,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BridgeReadback {
    pub edges: [String; 3],
    /// 按行驶方向记录两个接点的机动使用方。
    pub paths: [String; 2],
}

/// Inputs used to build a conversion report.
#[derive(Clone, Debug, PartialEq)]
pub struct ConversionReportInput {
    pub(super) gap_acceptance: Option<crate::config::GapAcceptance>,
    pub(super) source_shape_recovery: Option<crate::config::SourceShapeRecovery>,
    pub(super) vehicle_geometry_derivation_id: Option<&'static str>,
    pub(super) geometry_recovery: BTreeMap<String, RecoveredEdge>,
    pub(super) junction_regeneration: BTreeMap<String, RegeneratedManeuver>,
    pub external_edge_count: u64,
    pub external_lane_count: u64,
    pub connection_count: u64,
    pub junction_count: u64,
    pub movement_count: u64,
    pub maneuver_path_count: u64,
    pub route_catalog_count: u64,
    pub vehicle_profile_count: u64,
    pub signal_controller_count: u64,
    pub signal_group_count: u64,
    pub stop_line_count: u64,
    pub maneuver_gate_count: u64,
    pub population_record_count: u64,
    /// 选中记录的源序数（§4：诊断模式不产 routes.toml，报告自承载
    /// rank → (source-file ordinal, XML vehicle ordinal) 追溯链）。
    pub population_ordinals: Vec<PopulationOrdinal>,
    pub require_lust_population_count: bool,
    pub parking_registry_empty: bool,
    /// §3.5 parking polygon 健康事实（pinned 基线 175，#253 K6）。
    pub parking_polygon_count: u64,
    /// §3.3 信号相位计数（与其他信号对象计数并列；pinned 基线 1,298，#253 K7）。
    pub signal_phase_count: u64,
    /// 「声明的相位状态位置无受控 link」health 事实（#253 K4a；通常为 empty）。
    pub unclaimed_signal_arms: Vec<crate::convert::signals::UnclaimedSignalArm>,
    /// 共享停止线处实际生成无灯绑定的来源机动。
    pub signal_uncontrolled_paths: Vec<String>,
    pub(crate) source_signal_authority: Vec<crate::convert::signals::SignalArmAuthority>,
    pub major_minor_green_collapsed: bool,
    /// 诊断模式无 network.lfca（`None` → digest 字段序列化不出现，由
    /// infeasibility_survey_bytes 接任交付物认证，#253 N1）。
    pub network_lfca_bytes: Option<Vec<u8>>,
    pub profiles_lfps_bytes: Option<Vec<u8>>,
    /// 诊断交付物 `issue253-infeasible-survey.md` 字节（fail-fast 路径 None）。
    pub infeasibility_survey_bytes: Option<Vec<u8>>,
    /// 诊断模式为 None（#253 L1：routes.toml 不产出）。
    pub routes_toml_bytes: Option<Vec<u8>>,
    pub manifest_bytes: Vec<u8>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConversionReport<'a> {
    /// 来源让行采用的间隙接受参数。
    #[serde(skip_serializing_if = "Option::is_none")]
    gap_acceptance: Option<ReportGapAcceptance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_shape_recovery: Option<crate::config::SourceShapeRecovery>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    geometry_recovery: &'a BTreeMap<String, RecoveredEdge>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    junction_regeneration: &'a BTreeMap<String, RegeneratedManeuver>,
    format_version: &'static str,
    source: ReportSource,
    health: ReportHealth<'a>,
    normalization: ReportNormalization,
    population: ReportPopulation,
    warning_boundaries: ReportWarnings,
    digests: ReportDigests,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportGapAcceptance {
    name: &'static str,
    version: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportSource {
    repository: &'static str,
    tag: &'static str,
    commit: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportHealth<'a> {
    external_edge_count: u64,
    external_lane_count: u64,
    connection_count: u64,
    parking_registry_empty: bool,
    /// parking polygon 健康事实（§3.5；pinned 基线 175，#253 K6）。
    parking_polygon_count: u64,
    /// 「声明的相位状态位置无受控 link」health 事实（K4a；pinned：controller -13968 缺 index 9）。
    unclaimed_signal_arms: Vec<ReportUnclaimedArm>,
    signal_uncontrolled_paths: &'a [String],
    #[serde(skip_serializing_if = "<[crate::convert::signals::SignalArmAuthority]>::is_empty")]
    source_signal_authority: &'a [crate::convert::signals::SignalArmAuthority],
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportNormalization {
    #[serde(skip_serializing_if = "Option::is_none")]
    vehicle_geometry_derivation_id: Option<&'static str>,
    junction_count: u64,
    movement_count: u64,
    maneuver_path_count: u64,
    route_catalog_count: u64,
    vehicle_profile_count: u64,
    signal_controller_count: u64,
    signal_group_count: u64,
    /// 信号相位计数（§3.3；pinned 基线 1,298，#253 K7）。
    signal_phase_count: u64,
    stop_line_count: u64,
    maneuver_gate_count: u64,
    signal_uncontrolled_gate_count: u64,
}

/// 选中记录的源序数（§4 追溯链条目）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportSelectedRecord {
    population_rank: u32,
    source_file_ordinal: u8,
    source_vehicle_ordinal: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportPopulation {
    derivation_id: &'static str,
    depart_start_seconds: &'static str,
    depart_end_seconds_exclusive: &'static str,
    require_lust_candidate_count: bool,
    candidate_count_expected: Option<u64>,
    selected_count_expected: Option<u64>,
    selected_count: u64,
    selected_records: Vec<ReportSelectedRecord>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportWarnings {
    /// SUMO major/minor green collapse into a single Green aspect (§3.3).
    major_minor_green_collapsed_to_green: bool,
    /// 无灯绑定只解除信号约束，来源请求矩阵中的路权尚未导入。
    uncontrolled_gate_right_of_way_not_imported: bool,
    /// LuST polygons are health facts only; Traffic Parking stays empty (§3.5).
    parking_polygons_not_synthesized: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportDigests {
    /// 诊断模式无 network.lfca：字段不出现，认证对象替换为诊断清单（#253 N1）。
    #[serde(skip_serializing_if = "Option::is_none")]
    network_lfca: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profiles_lfps: Option<String>,
    /// 诊断模式为 None。
    #[serde(skip_serializing_if = "Option::is_none")]
    routes_toml: Option<String>,
    manifest_toml: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    infeasibility_survey: Option<String>,
}

/// Serialize the conversion report JSON (pretty + trailing newline).
pub(crate) fn build_static_report(
    artifacts: &crate::convert::topology::StaticConversionArtifacts,
    network: &crate::sumo::SumoNetwork,
    manifest: &[u8],
    parking_polygon_count: u64,
    require_lust_population_count: bool,
) -> Result<Vec<u8>> {
    let counts = &artifacts.topology.counts;
    build_conversion_report(&ConversionReportInput {
        source_shape_recovery: artifacts.source_shape_recovery,
        gap_acceptance: artifacts.gap_acceptance,
        vehicle_geometry_derivation_id: artifacts.vehicle_geometry_derivation_id,
        geometry_recovery: artifacts.topology.geometry_recovery.clone(),
        junction_regeneration: artifacts.topology.junction_regeneration.clone(),
        external_edge_count: network.external_edge_count() as u64,
        external_lane_count: network.external_lane_count() as u64,
        connection_count: network.connections.len() as u64,
        junction_count: counts.junctions,
        movement_count: counts.movements,
        maneuver_path_count: counts.maneuver_paths,
        route_catalog_count: artifacts.route_count as u64,
        vehicle_profile_count: counts.vehicle_profiles,
        signal_controller_count: counts.signal_controllers,
        signal_group_count: counts.signal_groups,
        signal_phase_count: counts.signal_phases,
        stop_line_count: counts.stop_lines,
        maneuver_gate_count: counts.maneuver_gates,
        population_record_count: artifacts.population_record_count as u64,
        population_ordinals: artifacts.population_ordinals.clone(),
        require_lust_population_count,
        parking_registry_empty: counts.parking_registry_empty,
        parking_polygon_count,
        unclaimed_signal_arms: artifacts.signal_health.clone(),
        signal_uncontrolled_paths: artifacts.signal_uncontrolled_paths.clone(),
        source_signal_authority: artifacts.source_signal_authority.clone(),
        major_minor_green_collapsed: true,
        network_lfca_bytes: artifacts
            .routes_toml
            .as_ref()
            .map(|_| artifacts.topology.network_lfca.clone()),
        profiles_lfps_bytes: artifacts
            .routes_toml
            .as_ref()
            .map(|_| artifacts.topology.profiles_lfps.clone()),
        infeasibility_survey_bytes: artifacts
            .topology
            .infeasibility_report
            .as_ref()
            .map(|r| r.rendered.as_bytes().to_vec()),
        routes_toml_bytes: artifacts.routes_toml.clone(),
        manifest_bytes: manifest.to_vec(),
    })
}

pub fn build_conversion_report(input: &ConversionReportInput) -> Result<Vec<u8>> {
    let report = ConversionReport {
        source_shape_recovery: input.source_shape_recovery,
        gap_acceptance: input.gap_acceptance.map(|selected| {
            let parameters = selected.parameters();
            ReportGapAcceptance {
                name: parameters.name,
                version: parameters.version,
            }
        }),
        geometry_recovery: &input.geometry_recovery,
        junction_regeneration: &input.junction_regeneration,
        format_version: "0.3",
        source: ReportSource {
            repository: LUST_REPOSITORY,
            tag: LUST_TAG,
            commit: LUST_COMMIT,
        },
        health: ReportHealth {
            external_edge_count: input.external_edge_count,
            external_lane_count: input.external_lane_count,
            connection_count: input.connection_count,
            parking_registry_empty: input.parking_registry_empty,
            parking_polygon_count: input.parking_polygon_count,
            unclaimed_signal_arms: input
                .unclaimed_signal_arms
                .iter()
                .map(|arm| ReportUnclaimedArm {
                    controller_id: arm.controller_id.clone(),
                    missing_link_indices: arm.missing_link_indices.clone(),
                })
                .collect(),
            signal_uncontrolled_paths: &input.signal_uncontrolled_paths,
            source_signal_authority: &input.source_signal_authority,
        },
        normalization: ReportNormalization {
            vehicle_geometry_derivation_id: input.vehicle_geometry_derivation_id,
            junction_count: input.junction_count,
            movement_count: input.movement_count,
            maneuver_path_count: input.maneuver_path_count,
            route_catalog_count: input.route_catalog_count,
            vehicle_profile_count: input.vehicle_profile_count,
            signal_controller_count: input.signal_controller_count,
            signal_group_count: input.signal_group_count,
            signal_phase_count: input.signal_phase_count,
            stop_line_count: input.stop_line_count,
            maneuver_gate_count: input.maneuver_gate_count,
            signal_uncontrolled_gate_count: input.signal_uncontrolled_paths.len() as u64,
        },
        population: ReportPopulation {
            derivation_id: POPULATION_DERIVATION_ID,
            depart_start_seconds: POPULATION_DEPART_START_SECONDS,
            depart_end_seconds_exclusive: POPULATION_DEPART_END_SECONDS,
            require_lust_candidate_count: input.require_lust_population_count,
            candidate_count_expected: input
                .require_lust_population_count
                .then_some(POPULATION_CANDIDATE_COUNT as u64),
            selected_count_expected: input
                .require_lust_population_count
                .then_some(POPULATION_SELECTED_COUNT as u64),
            selected_count: input.population_record_count,
            selected_records: input
                .population_ordinals
                .iter()
                .map(|ordinal| ReportSelectedRecord {
                    population_rank: ordinal.population_rank,
                    source_file_ordinal: ordinal.source_file_ordinal,
                    source_vehicle_ordinal: ordinal.source_vehicle_ordinal,
                })
                .collect(),
        },
        warning_boundaries: ReportWarnings {
            major_minor_green_collapsed_to_green: input.major_minor_green_collapsed,
            uncontrolled_gate_right_of_way_not_imported: !input
                .signal_uncontrolled_paths
                .is_empty(),
            parking_polygons_not_synthesized: true,
        },
        digests: ReportDigests {
            network_lfca: input
                .network_lfca_bytes
                .as_ref()
                .map(|bytes| sha256_digest(bytes)),
            profiles_lfps: input
                .profiles_lfps_bytes
                .as_ref()
                .map(|bytes| sha256_digest(bytes)),
            routes_toml: input
                .routes_toml_bytes
                .as_ref()
                .map(|bytes| sha256_digest(bytes)),
            manifest_toml: sha256_digest(&input.manifest_bytes),
            infeasibility_survey: input
                .infeasibility_survey_bytes
                .as_ref()
                .map(|bytes| sha256_digest(bytes)),
        },
    };
    json_bytes("ConversionReport", &report)
}
#[cfg(test)]
mod tests {
    use crate::output::report::{ConversionReportInput, build_conversion_report};

    /// 默认的 `serde_json` 浮点解析会差末位一个单位；报告和清单的数值须按最近值读回。
    #[test]
    fn json_numbers_are_read_back_correctly_rounded() {
        for text in [
            "10.220051765441895",
            "10.220051765441896",
            "0.009999999999999787",
            "0.009999999999999789",
            "1.7743044000000001",
            "1.8793370999999999",
            "1.8715220000000001",
        ] {
            let read: f64 = serde_json::from_str(text).unwrap();
            assert_eq!(
                read.to_bits(),
                text.parse::<f64>().unwrap().to_bits(),
                "{text}"
            );
            assert_eq!(serde_json::to_string(&read).unwrap(), text);
        }
    }

    #[test]
    fn conversion_report_records_payload_digests_not_self() {
        let lfca = b"LFCA-fake\n".to_vec();
        let lfps = b"LFPS-fake\n".to_vec();
        let routes = b"format_version = \"0.1\"\n".to_vec();
        let manifest = b"manifest_version = 1\n".to_vec();
        let report = build_conversion_report(&ConversionReportInput {
            vehicle_geometry_derivation_id: None,
            source_shape_recovery: None,
            gap_acceptance: Some(crate::config::GapAcceptance::UrbanConservativeV1),
            geometry_recovery: Default::default(),
            junction_regeneration: Default::default(),
            external_edge_count: 3,
            external_lane_count: 3,
            connection_count: 4,
            junction_count: 1,
            movement_count: 2,
            maneuver_path_count: 2,
            route_catalog_count: 2,
            vehicle_profile_count: 6,
            signal_controller_count: 1,
            signal_group_count: 2,
            stop_line_count: 1,
            maneuver_gate_count: 2,
            population_record_count: 3,
            population_ordinals: vec![
                crate::convert::population::PopulationOrdinal {
                    population_rank: 0,
                    source_file_ordinal: 1,
                    source_vehicle_ordinal: 41,
                },
                crate::convert::population::PopulationOrdinal {
                    population_rank: 1,
                    source_file_ordinal: 2,
                    source_vehicle_ordinal: 7,
                },
            ],
            require_lust_population_count: false,
            parking_registry_empty: true,
            parking_polygon_count: 0,
            signal_phase_count: 0,
            unclaimed_signal_arms: Vec::new(),
            signal_uncontrolled_paths: Vec::new(),
            source_signal_authority: Vec::new(),
            major_minor_green_collapsed: true,
            network_lfca_bytes: Some(lfca.clone()),
            profiles_lfps_bytes: Some(lfps.clone()),
            infeasibility_survey_bytes: None,
            routes_toml_bytes: Some(routes.clone()),
            manifest_bytes: manifest.clone(),
        })
        .expect("report");
        let text = String::from_utf8(report.clone()).expect("utf8");
        let json: serde_json::Value = serde_json::from_slice(&report).expect("json");
        assert_eq!(json["formatVersion"], "0.3");
        assert!(json.get("geometryRecovery").is_none());
        assert_eq!(
            json["gapAcceptance"],
            serde_json::json!({"name": "urban-conservative", "version": "urban-conservative-v1"})
        );
        assert_eq!(
            json["population"]["derivationId"],
            "LF-REAL-LUST-POPULATION-v2"
        );
        assert_eq!(json["digests"]["networkLfca"], super::sha256_digest(&lfca));
        assert_eq!(json["digests"]["profilesLfps"], super::sha256_digest(&lfps));
        assert!(text.contains("majorMinorGreenCollapsedToGreen"));
        assert!(text.contains("\"selectedRecords\""));
        assert!(text.contains("\"sourceFileOrdinal\": 1"));
        assert!(text.contains("\"sourceVehicleOrdinal\": 41"));
        assert!(!text.contains("conversionReport"));
        let again = build_conversion_report(&ConversionReportInput {
            vehicle_geometry_derivation_id: None,
            source_shape_recovery: None,
            gap_acceptance: Some(crate::config::GapAcceptance::UrbanConservativeV1),
            geometry_recovery: Default::default(),
            junction_regeneration: Default::default(),
            external_edge_count: 3,
            external_lane_count: 3,
            connection_count: 4,
            junction_count: 1,
            movement_count: 2,
            maneuver_path_count: 2,
            route_catalog_count: 2,
            vehicle_profile_count: 6,
            signal_controller_count: 1,
            signal_group_count: 2,
            stop_line_count: 1,
            maneuver_gate_count: 2,
            population_record_count: 3,
            population_ordinals: vec![
                crate::convert::population::PopulationOrdinal {
                    population_rank: 0,
                    source_file_ordinal: 1,
                    source_vehicle_ordinal: 41,
                },
                crate::convert::population::PopulationOrdinal {
                    population_rank: 1,
                    source_file_ordinal: 2,
                    source_vehicle_ordinal: 7,
                },
            ],
            require_lust_population_count: false,
            parking_registry_empty: true,
            parking_polygon_count: 0,
            signal_phase_count: 0,
            unclaimed_signal_arms: Vec::new(),
            signal_uncontrolled_paths: Vec::new(),
            source_signal_authority: Vec::new(),
            major_minor_green_collapsed: true,
            network_lfca_bytes: Some(lfca),
            profiles_lfps_bytes: Some(lfps),
            infeasibility_survey_bytes: None,
            routes_toml_bytes: Some(routes),
            manifest_bytes: manifest,
        })
        .expect("report again");
        assert_eq!(report, again);
    }
}
