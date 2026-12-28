//! Internal conversion model plus Serialize DTOs for routes.toml / manifest.toml.
//!
//! Traffic / Spatial structs are the converter's intermediate representation: they are
//! compiled into `network.lfca` via the checked compiler path, never serialized directly.

use std::collections::BTreeMap;

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrafficPackage {
    pub format_version: &'static str,
    pub units: Units,
    pub lane_graph: LaneGraph,
    pub junctions: Vec<Junction>,
    pub movements: Vec<Movement>,
    pub maneuver_paths: Vec<ManeuverPath>,
    pub vehicle_profiles: Vec<VehicleProfile>,
    pub signals: Signals,
    pub parking: Parking,
    /// 转换期决策记录：被移除并焊接的点状 stub 内边数量（不序列化，仅入报告计数）。
    #[serde(skip)]
    pub dropped_point_stub_edges: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Units {
    pub distance: &'static str,
    pub time: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LaneGraph {
    pub edges: Vec<LaneEdge>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LaneEdge {
    pub id: String,
    pub length: f64,
    pub speed_limit: f64,
    #[serde(skip)]
    pub road: Option<String>,
    #[serde(skip)]
    pub index: u32,
    #[serde(skip)]
    pub width: f64,
    #[serde(skip)]
    pub passenger: crate::sumo::net::PassengerAccess,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Junction {
    pub id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Movement {
    pub id: String,
    pub junction_id: String,
    /// SUMO road edge the movement enters from (approach key source).
    pub from_road_edge_id: String,
    /// SUMO road edge the movement exits onto (approach key source).
    pub to_road_edge_id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManeuverPath {
    pub id: String,
    pub movement_id: String,
    pub entry_edge_id: String,
    pub internal_edge_ids: Vec<String>,
    pub exit_edge_id: String,
}

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub(crate) struct Route {
    pub id: String,
    pub edge_ids: Vec<String>,
    pub handoffs: Vec<RouteWindow>,
}

/// 工作负载目录以规范字节序的十六进制保存三个稳定身份。
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteWindow {
    pub source_index: u32,
    pub owner_kind: u16,
    pub owner: String,
    pub left_member: String,
    pub right_member: String,
    pub stations_mm: [u64; 2],
}

impl From<laneflow_runtime::StableRouteHandoffWindow> for RouteWindow {
    fn from(window: laneflow_runtime::StableRouteHandoffWindow) -> Self {
        let hex =
            |id: laneflow_static_contract::StableId128| super::digest::hex_encode(id.as_bytes());
        Self {
            source_index: window.source_index,
            owner_kind: window.owner_kind,
            owner: hex(window.owner),
            left_member: hex(window.left_member),
            right_member: hex(window.right_member),
            stations_mm: window.stations_mm,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VehicleProfile {
    pub id: String,
    pub length: f64,
    pub model: &'static str,
    #[serde(skip)]
    pub geometry: Option<laneflow_compiler::RoadVehicleGeometryInput>,
    pub desired_speed: f64,
    pub min_gap: f64,
    pub time_headway: f64,
    pub max_acceleration: f64,
    pub comfortable_deceleration: f64,
    pub emergency_deceleration: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Signals {
    pub stop_lines: Vec<StopLine>,
    pub maneuver_gates: Vec<ManeuverGate>,
    pub groups: Vec<SignalGroup>,
    pub controllers: Vec<SignalController>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StopLine {
    pub id: String,
    pub edge_id: String,
    pub location: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManeuverGate {
    pub id: String,
    pub maneuver_path_id: String,
    pub transition_index: u32,
    pub stop_line_id: String,
    pub signal_control: SignalControl,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum SignalControl {
    Group { group_id: String },
    None,
}

impl SignalControl {
    pub(crate) fn group_id(&self) -> Option<&str> {
        match self {
            Self::Group { group_id } => Some(group_id),
            Self::None => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SignalGroup {
    pub id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignalController {
    pub id: String,
    pub kind: &'static str,
    pub offset_ms: u64,
    pub group_ids: Vec<String>,
    pub phases: Vec<SignalPhase>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignalPhase {
    pub id: String,
    pub duration_ms: u64,
    pub states: Vec<SignalGroupState>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignalGroupState {
    pub group_id: String,
    pub aspect: &'static str,
    /// 来源相位状态字符（`G` 保护绿、`g` 许可绿等）；只供宿主策略样例区分保护时段，
    /// 不进入输出。
    #[serde(skip)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub source_state: char,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Parking {
    pub areas: Vec<Never>,
    pub spaces: Vec<Never>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) enum Never {}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SpatialPackage {
    pub format_version: &'static str,
    pub frame_id: String,
    pub edges: Vec<SpatialEdge>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SpatialEdge {
    pub traffic_edge_id: String,
    pub centerline: Centerline,
    #[serde(skip)]
    pub source_end_before_weld: Option<[f64; 3]>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Centerline {
    pub points: Vec<[f64; 3]>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ManifestToml {
    pub manifest_version: u32,
    pub generator: &'static str,
    pub fixed_step_ms: u64,
    pub counts: ManifestCounts,
    pub files: BTreeMap<String, ManifestFileDigest>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ManifestCounts {
    pub lane_edges: u64,
    pub junctions: u64,
    pub movements: u64,
    pub maneuver_paths: u64,
    pub vehicle_profiles: u64,
    pub signal_controllers: u64,
    pub signal_groups: u64,
    pub stop_lines: u64,
    pub maneuver_gates: u64,
    pub routes: u64,
    pub population_records: u64,
    pub parking_registry_empty: bool,
}

#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct ManifestFileDigest {
    pub bytes: u64,
    pub sha256: String,
}

pub(crate) const ROUTES_FORMAT_VERSION: &str = "0.4";

/// Demand-side routes + population table, serialized as `routes.toml`.
#[derive(Debug, Serialize)]
pub(crate) struct RoutesToml {
    pub format_version: &'static str,
    pub profile_set_id: String,
    pub selection: PopulationSelection,
    pub routes: Vec<Route>,
    pub records: Vec<PopulationTableRecord>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PopulationSelection {
    pub arrival_derivation_id: &'static str,
    pub depart_start_seconds: &'static str,
    pub depart_end_seconds_exclusive: &'static str,
    pub require_lust_candidate_count: bool,
    pub candidate_count_expected: Option<u64>,
    pub selected_count: u64,
    pub route_catalog_count: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub(crate) struct Arrival {
    pub reference_lane_id: String,
    pub reference_length_mm: u32,
    pub lane_id: String,
    pub position_mm: u32,
}

#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct PopulationTableRecord {
    pub population_rank: u32,
    pub vehicle_id: String,
    pub vehicle_profile_id: String,
    pub depart_seconds: String,
    pub route_id: String,
    pub road_edge_ids: Vec<String>,
    pub source_file_ordinal: u8,
    pub source_vehicle_ordinal: u64,
    pub arrival: Arrival,
}
