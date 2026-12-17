//! Parsed SUMO network model (lanes, edges, junctions, connections, location).

use crate::sumo::decimal::ExactDecimal;

/// Pinned LuST `<location>` lexical anchors from `real-road-workloads.md` §2.2.
pub const LUST_NET_OFFSET: &str = "-285448.66,-5492398.13";
pub const LUST_CONV_BOUNDARY: &str = "0.00,0.00,13613.76,11455.04";

/// Spatial frame ID fixed by §3.2.
pub const LUST_FRAME_ID: &str = "lust-v2.0-c4bd5bd3-convboundary-center";

/// External ID namespace prefix for every SUMO identity.
pub const SUMO_ID_PREFIX: &str = "sumo:";

/// Parsed SUMO network used by topology conversion.
#[derive(Clone, Debug)]
pub struct SumoNetwork {
    pub location: SumoLocation,
    pub edges: Vec<SumoEdge>,
    pub lanes: Vec<SumoLane>,
    pub junctions: Vec<SumoJunction>,
    pub connections: Vec<SumoConnection>,
    /// `<tlLogic>` elements embedded in the net (often actuated stubs).
    pub tl_logics: Vec<SumoTlLogic>,
}

/// `<location>` attributes as exact decimals.
#[derive(Clone, Debug)]
pub struct SumoLocation {
    pub net_offset: (ExactDecimal, ExactDecimal),
    pub conv_boundary: (ExactDecimal, ExactDecimal, ExactDecimal, ExactDecimal),
    pub net_offset_raw: String,
    pub conv_boundary_raw: String,
}

impl SumoLocation {
    /// Canonical origin = midpoint of projected `convBoundary`.
    pub fn canonical_origin(&self) -> crate::Result<(ExactDecimal, ExactDecimal)> {
        let (min_x, min_y, max_x, max_y) = self.conv_boundary;
        let projected_min_x = min_x.checked_sub(self.net_offset.0)?;
        let projected_min_y = min_y.checked_sub(self.net_offset.1)?;
        let projected_max_x = max_x.checked_sub(self.net_offset.0)?;
        let projected_max_y = max_y.checked_sub(self.net_offset.1)?;
        Ok((
            projected_min_x.midpoint(projected_max_x)?,
            projected_min_y.midpoint(projected_max_y)?,
        ))
    }

    pub(crate) fn canonical_point(
        &self,
        origin: (ExactDecimal, ExactDecimal),
        point: (ExactDecimal, ExactDecimal),
    ) -> crate::Result<[f64; 3]> {
        let x = point
            .0
            .checked_sub(self.net_offset.0)?
            .checked_sub(origin.0)?;
        let z = point
            .1
            .checked_sub(self.net_offset.1)?
            .checked_sub(origin.1)?;
        Ok([x.to_f64()?, 0.0, z.to_f64()?])
    }

    /// Whether this location matches the pinned LuST anchors.
    pub fn matches_lust_anchors(&self) -> bool {
        self.net_offset_raw == LUST_NET_OFFSET && self.conv_boundary_raw == LUST_CONV_BOUNDARY
    }
}

/// One SUMO `<edge>`.
#[derive(Clone, Debug)]
pub struct SumoEdge {
    pub id: String,
    pub from_junction_id: Option<String>,
    pub to_junction_id: Option<String>,
    /// 来源的道路类型，例如 `highway.motorway`。
    pub road_type: Option<String>,
    pub function_internal: bool,
}

/// One SUMO `<lane>` (external or internal).
#[derive(Clone, Debug)]
pub struct SumoLane {
    pub id: String,
    pub edge_id: String,
    pub index: u32,
    pub length: ExactDecimal,
    pub speed: ExactDecimal,
    pub width: Option<ExactDecimal>,
    pub passenger: PassengerAccess,
    pub shape: Vec<(ExactDecimal, ExactDecimal)>,
    pub function_internal: bool,
}

/// LuST 的六种入选车型共用 SUMO 的 passenger 类别。方向依源行驶方向。
#[derive(Clone, Copy, Debug)]
pub struct PassengerAccess {
    pub allowed: bool,
    pub change_left: Crossing,
    pub change_right: Crossing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Crossing {
    Allowed,
    PassengerDenied,
    /// 许可限定了车型，而 LFCA 的具名跨越规则仅能按方向表达。
    ClassRestricted,
}

impl SumoLane {
    /// LaneFlow external ID (`sumo:{laneId}`).
    pub fn laneflow_id(&self) -> String {
        format!("{SUMO_ID_PREFIX}{}", self.id)
    }
}

/// One SUMO `<junction>`.
#[derive(Clone, Debug)]
pub struct SumoJunction {
    pub id: String,
    pub junction_type: String,
    /// 内部结点的首个入口是自身续行前段，其余入口声明接近对手。
    pub(crate) inc_lane_ids: Vec<String>,
    pub int_lane_ids: Vec<String>,
    /// 内部结点缺少此声明时，占用条件未证。
    pub(crate) int_lanes_declared: bool,
    pub(super) shape_raw: Option<String>,
    /// 请求属性解析失败时仅使本路口的交叉旁证不可用。
    pub(crate) requests: Option<Vec<SumoRequest>>,
}

#[derive(Clone, Debug)]
pub(crate) struct SumoRequest {
    pub index: usize,
    pub foes: String,
    pub response: String,
    pub cont: Option<bool>,
}

impl SumoJunction {
    /// 读取来源轮廓。几何重生成以前的拓扑路径不依赖可选轮廓。
    pub(crate) fn shape(&self) -> crate::Result<Option<Vec<(ExactDecimal, ExactDecimal)>>> {
        self.shape_raw
            .as_deref()
            .map(super::net_parse::parse_shape)
            .transpose()
            .map_err(|error| {
                super::SourceFault::JunctionShape {
                    junction: self.id.clone(),
                    reason: error.to_string(),
                }
                .into()
            })
    }

    /// Whether this source node may own emitted Traffic junctions.
    pub fn can_own_road_junction(&self) -> bool {
        self.junction_type != "dead_end" && self.junction_type != "internal"
    }
}

/// One SUMO `<connection>`.
#[derive(Clone, Debug)]
pub struct SumoConnection {
    pub from_edge_id: String,
    pub to_edge_id: String,
    pub from_lane: u32,
    pub to_lane: u32,
    pub via_lane_ids: Vec<String>,
    pub tl_id: Option<String>,
    pub link_index: Option<u32>,
}

/// One SUMO `<tlLogic>` program (from net stub or `tll.static.xml`).
// programID 仅作 parser 必填校验（SUMO schema），转换按 `id` 匹配程序，值不携带。
#[derive(Clone, Debug)]
pub struct SumoTlLogic {
    pub id: String,
    pub logic_type: String,
    pub offset: ExactDecimal,
    pub phases: Vec<SumoTlPhase>,
}

/// One `<phase>` inside a tlLogic.
#[derive(Clone, Debug)]
pub struct SumoTlPhase {
    pub duration: ExactDecimal,
    pub state: String,
}

impl SumoNetwork {
    /// 裁到所给路口的来源网络：只含它们的进出道路、内部车道、内部结点、连接和请求行，
    /// 各行保持原来的顺序。信号程序不裁剪。
    ///
    /// 用于逐来源组核查和局部试编。裁剪后的网络缺少外围路口，边界上的车道只有一端
    /// 带着连接，所以结果只用于核查，不能替代整网转换。
    pub(crate) fn for_junction_owners(&self, owners: &[&str]) -> Self {
        use std::collections::HashSet;

        let owned = |id: &Option<String>| id.as_deref().is_some_and(|id| owners.contains(&id));
        let mut incoming = HashSet::new();
        let mut outgoing = HashSet::new();
        let mut internal = HashSet::new();
        for edge in &self.edges {
            let id = edge.id.as_str();
            if owned(&edge.to_junction_id) {
                incoming.insert(id);
            }
            if owned(&edge.from_junction_id) {
                outgoing.insert(id);
            }
            if edge.function_internal {
                internal.insert(id);
            }
        }
        let connections: Vec<_> = self
            .connections
            .iter()
            .filter(|connection| {
                let from = connection.from_edge_id.as_str();
                outgoing.contains(connection.to_edge_id.as_str())
                    && (incoming.contains(from) || internal.contains(from))
            })
            .cloned()
            .collect();
        let through: HashSet<_> = connections
            .iter()
            .map(|connection| connection.from_edge_id.as_str())
            .collect();
        let via: HashSet<_> = connections
            .iter()
            .flat_map(|connection| connection.via_lane_ids.iter().map(String::as_str))
            .collect();
        let via_edges: HashSet<_> = self
            .lanes
            .iter()
            .filter(|lane| via.contains(lane.id.as_str()))
            .map(|lane| lane.edge_id.as_str())
            .collect();
        let kept = |id: &str| {
            incoming.contains(id)
                || outgoing.contains(id)
                || through.contains(id)
                || via_edges.contains(id)
        };
        let edges: Vec<_> = self
            .edges
            .iter()
            .filter(|edge| kept(&edge.id))
            .cloned()
            .collect();
        let edge_ids: HashSet<_> = edges.iter().map(|edge| edge.id.as_str()).collect();
        let lanes: Vec<_> = self
            .lanes
            .iter()
            .filter(|lane| edge_ids.contains(lane.edge_id.as_str()))
            .cloned()
            .collect();
        // 内部结点与它所在的内部车道同名，随车道保留。它带着续行控制的声明，
        // 少了它，裁剪后重新绑定的续行证据会与整网不同。
        let helpers: HashSet<_> = lanes
            .iter()
            .filter(|lane| lane.function_internal)
            .map(|lane| lane.id.as_str())
            .collect();
        let junctions = self
            .junctions
            .iter()
            .filter(|junction| {
                owners.contains(&junction.id.as_str())
                    || (junction.junction_type == "internal"
                        && helpers.contains(junction.id.as_str()))
            })
            .cloned()
            .collect();
        Self {
            location: self.location.clone(),
            edges,
            lanes,
            junctions,
            connections,
            tl_logics: self.tl_logics.clone(),
        }
    }

    /// Count external (non-internal) lanes.
    pub fn external_lane_count(&self) -> usize {
        self.lanes
            .iter()
            .filter(|lane| !lane.function_internal)
            .count()
    }

    /// Count distinct external edge IDs.
    pub fn external_edge_count(&self) -> usize {
        self.edges
            .iter()
            .filter(|edge| !edge.function_internal)
            .count()
    }

    /// Look up an edge by id.
    pub fn edge(&self, edge_id: &str) -> Option<&SumoEdge> {
        self.edges.iter().find(|edge| edge.id == edge_id)
    }

    /// Look up a junction by id.
    pub fn junction(&self, junction_id: &str) -> Option<&SumoJunction> {
        self.junctions
            .iter()
            .find(|junction| junction.id == junction_id)
    }

    /// Look up a lane by id.
    #[cfg(test)]
    pub fn lane(&self, lane_id: &str) -> Option<&SumoLane> {
        self.lanes.iter().find(|lane| lane.id == lane_id)
    }

    /// Controller IDs declared by net `<tlLogic>` elements, sorted uniquely.
    pub fn net_tl_logic_ids(&self) -> Vec<String> {
        let mut ids = self
            .tl_logics
            .iter()
            .map(|logic| logic.id.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        ids
    }
}
