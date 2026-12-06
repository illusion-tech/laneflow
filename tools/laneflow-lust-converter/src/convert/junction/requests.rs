//! SUMO 请求矩阵的机动绑定。解码后的冲突与让行记录均为来源证据。

use std::collections::{HashMap, HashSet};

use crate::sumo::net::SumoJunction;

use super::{ManeuverPath, NormalizedTopology, SUMO_ID_PREFIX, StubWeldDisposition, SumoNetwork};

mod continuations;
pub(crate) use continuations::SourceContinuationEvidence;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RequestBinding {
    pub junction_id: String,
    pub index: usize,
    pub internal_lane_id: String,
    pub foes: String,
    pub response: String,
    pub cont: Option<bool>,
}

/// 原路口请求记录的有向让行义务及是否允许驶入路口候让。
#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceYield<'a> {
    pub yield_to: Vec<&'a str>,
    pub cont: Option<bool>,
}

/// 将证据缺口与明确的零义务区分。所有状态都保留原来源，不补写缺侧请求位。
#[derive(Debug)]
pub(crate) enum SourceRequestEvidence<'a> {
    MissingRequest,
    UnboundRequest,
    Asymmetric(SourceRequest<'a>),
    Complete(SourceRequest<'a>),
}

#[derive(Debug)]
pub(crate) struct SourceRequest<'a> {
    pub junction_type: &'a str,
    /// 原行，含来源路口、内部车道、请求序号和可选的 `cont`。
    pub binding: &'a RequestBinding,
    /// 同路口其余机动的双向原位。按请求序排列，显式保留 0 位。
    pub pairs: Vec<SourceRequestPair<'a>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceRequestPair<'a> {
    /// 与信号转换使用相同的规范化机动身份。
    pub target_path_id: &'a str,
    pub source_foe: bool,
    pub target_foe: bool,
    pub source_yields: bool,
    pub target_yields: bool,
}

#[derive(Clone, Debug)]
struct BoundRequestJunction {
    junction_type: String,
    paths: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RequestBindings {
    by_path: HashMap<String, RequestBinding>,
    by_junction: HashMap<String, BoundRequestJunction>,
    unbound_paths: HashSet<String>,
    continuations: HashMap<String, continuations::BoundContinuations>,
}

impl RequestBindings {
    /// 在裁剪前按完整路口建立机动与请求行的一一对应。
    pub(crate) fn new(network: &SumoNetwork, topology: &NormalizedTopology) -> Self {
        let owners = topology
            .movements
            .iter()
            .map(|movement| (movement.id.as_str(), movement.junction_id.as_str()))
            .collect::<HashMap<_, _>>();
        let mut paths = HashMap::<_, Vec<_>>::new();
        for path in &topology.maneuver_paths {
            if let Some(&owner) = owners.get(path.movement_id.as_str()) {
                paths.entry(owner).or_default().push(path);
            }
        }
        let welds = topology
            .stub_weld_records
            .iter()
            .filter(|record| record.disposition == StubWeldDisposition::Welded)
            .map(|record| {
                (
                    (record.entry_lane_id.as_str(), record.exit_lane_id.as_str()),
                    record.stub_lane_id.as_str(),
                )
            })
            .collect::<HashMap<_, _>>();
        let mut result = Self::default();
        for junction in &network.junctions {
            if !junction.can_own_road_junction() {
                continue;
            }
            let id = format!("{SUMO_ID_PREFIX}{}", junction.id);
            let Some(members) = paths.get(id.as_str()) else {
                continue;
            };
            if let Some(bound) = bind(junction, &id, members, &welds) {
                let mut paths = vec![String::new(); bound.len()];
                for (path, row) in &bound {
                    paths[row.index] = path.clone();
                }
                result.by_junction.insert(
                    id,
                    BoundRequestJunction {
                        junction_type: junction.junction_type.clone(),
                        paths,
                    },
                );
                result.by_path.extend(bound);
            } else if junction
                .requests
                .as_ref()
                .is_none_or(|rows| !rows.is_empty())
            {
                // Some([]) 表示没有 request 元素，None 表示来源请求解析失败。
                result
                    .unbound_paths
                    .extend(members.iter().map(|path| path.id.clone()));
            }
        }
        result.continuations = continuations::bind(network, topology, &result);
        result
    }

    pub(crate) fn source_continuation(&self, path_id: &str) -> SourceContinuationEvidence<'_> {
        match self.continuations.get(path_id) {
            Some(continuations::BoundContinuations::Complete(stages)) => {
                SourceContinuationEvidence::Complete(stages)
            }
            Some(continuations::BoundContinuations::Unbound) => SourceContinuationEvidence::Unbound,
            None if self.unbound_paths.contains(path_id)
                || self
                    .binding(path_id)
                    .is_some_and(|row| row.cont == Some(true)) =>
            {
                SourceContinuationEvidence::Unbound
            }
            None => SourceContinuationEvidence::Absent,
        }
    }

    pub(crate) fn binding(&self, path_id: &str) -> Option<&RequestBinding> {
        self.by_path.get(path_id)
    }

    /// 读取完整来源范围的逐机动请求证据。路口类型仅用于标识来源控制，
    /// 逐相位信号仍以同一机动身份从信号转换结果读取。
    pub(crate) fn source_request(&self, path_id: &str) -> SourceRequestEvidence<'_> {
        let Some(binding) = self.binding(path_id) else {
            return if self.unbound_paths.contains(path_id) {
                SourceRequestEvidence::UnboundRequest
            } else {
                SourceRequestEvidence::MissingRequest
            };
        };
        let junction = &self.by_junction[&binding.junction_id];
        let pairs: Vec<_> = junction
            .paths
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != binding.index)
            .map(|(index, target)| {
                let target_row = &self.by_path[target];
                SourceRequestPair {
                    target_path_id: target,
                    source_foe: request_bit(&binding.foes, index),
                    target_foe: request_bit(&target_row.foes, binding.index),
                    source_yields: request_bit(&binding.response, index),
                    target_yields: request_bit(&target_row.response, binding.index),
                }
            })
            .collect();
        let request = SourceRequest {
            junction_type: &junction.junction_type,
            binding,
            pairs,
        };
        if request
            .pairs
            .iter()
            .any(|pair| pair.source_foe != pair.target_foe)
        {
            SourceRequestEvidence::Asymmetric(request)
        } else {
            SourceRequestEvidence::Complete(request)
        }
    }

    /// 缺少完整请求绑定或让行目标的冲突声明不一致时返回 `None`。
    /// 已明确无需向其他机动让行时，目标列表为空。
    #[cfg(test)]
    pub(crate) fn source_yield(&self, path_id: &str) -> Option<SourceYield<'_>> {
        let request = match self.source_request(path_id) {
            SourceRequestEvidence::Asymmetric(request)
            | SourceRequestEvidence::Complete(request) => request,
            SourceRequestEvidence::MissingRequest | SourceRequestEvidence::UnboundRequest => {
                return None;
            }
        };
        let yield_to = request
            .pairs
            .into_iter()
            .filter(|pair| pair.source_yields)
            .map(|pair| (pair.source_foe && pair.target_foe).then_some(pair.target_path_id))
            .collect::<Option<_>>()?;
        Some(SourceYield {
            yield_to,
            cont: request.binding.cont,
        })
    }

    /// 位串最右位对应请求 0，与信号的 linkIndex 无关。双方声明不一致时无旁证。
    pub(crate) fn foes(&self, first: &str, second: &str) -> Option<bool> {
        let a = self.binding(first)?;
        let b = self.binding(second)?;
        if a.junction_id != b.junction_id || a.index == b.index {
            return None;
        }
        let ab = request_bit(&a.foes, b.index);
        let ba = request_bit(&b.foes, a.index);
        (ab == ba).then_some(ab)
    }
}

fn request_bit(bits: &str, index: usize) -> bool {
    bits.as_bytes()[bits.len() - 1 - index] == b'1'
}

fn bind(
    junction: &SumoJunction,
    id: &str,
    paths: &[&ManeuverPath],
    welds: &HashMap<(&str, &str), &str>,
) -> Option<Vec<(String, RequestBinding)>> {
    let rows = junction.requests.as_ref()?;
    let n = junction.int_lane_ids.len();
    if n != paths.len() || n != rows.len() {
        return None;
    }
    let mut by_lane = HashMap::with_capacity(n);
    for row in rows {
        let lane = junction.int_lane_ids.get(row.index)?;
        if row.foes.len() != n
            || row.response.len() != n
            || row.foes.as_bytes()[n - 1 - row.index] != b'0'
            || !row
                .foes
                .bytes()
                .zip(row.response.bytes())
                .all(|bits| matches!(bits, (b'0', b'0') | (b'1', b'0' | b'1')))
            || by_lane.insert(lane.as_str(), row).is_some()
        {
            return None;
        }
    }

    let mut used = vec![false; n];
    let mut bound = Vec::with_capacity(n);
    for path in paths {
        // 等待点前后的内边已由 normalize_junctions 续全。主路口的
        // intLanes 列出末段，首段的 via 和 internal 辅助节点都不提供序号。
        let terminal = if let Some((last, prefix)) = path.internal_edge_ids.split_last() {
            for lane in prefix {
                if by_lane.contains_key(lane.strip_prefix(SUMO_ID_PREFIX)?) {
                    return None;
                }
            }
            last.strip_prefix(SUMO_ID_PREFIX)?
        } else {
            // 已授权删除的唯一点状 stub 仍占一个原请求序号。
            let entry = path.entry_edge_id.strip_prefix(SUMO_ID_PREFIX)?;
            let exit = path.exit_edge_id.strip_prefix(SUMO_ID_PREFIX)?;
            *welds.get(&(entry, exit))?
        };
        let row = by_lane.get(terminal)?;
        if std::mem::replace(&mut used[row.index], true) {
            return None;
        }
        bound.push((
            path.id.clone(),
            RequestBinding {
                junction_id: id.to_owned(),
                index: row.index,
                internal_lane_id: format!("{SUMO_ID_PREFIX}{terminal}"),
                foes: row.foes.clone(),
                response: row.response.clone(),
                cont: row.cont,
            },
        ));
    }
    Some(bound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        convert::junction::{StubWeldGate, normalize_junctions},
        sumo::parse_sumo_network_xml,
    };

    fn bindings(xml: &str) -> (RequestBindings, String, String) {
        let network = parse_sumo_network_xml(xml).unwrap();
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted).unwrap();
        let path = |to: &str| {
            topology.path_by_connection[&("west".to_owned(), 0, to.to_owned(), 0)].clone()
        };
        (
            RequestBindings::new(&network, &topology),
            path("east"),
            path("south"),
        )
    }

    const FIXTURE: &str = include_str!("../../../tests/fixtures/minimal/t-junction.net.xml");

    #[test]
    fn request_order_is_independent_of_signal_link_and_xml_row_order() {
        let xml = FIXTURE
            .replace(":J_0_0 :J_1_0", ":J_1_0 :J_0_0")
            .replace(
                r#"request index="0" response="00" foes="00""#,
                r#"request index="1" response="01" foes="01""#,
            )
            .replace(
                r#"request index="1" response="00" foes="00""#,
                r#"request index="0" response="00" foes="10""#,
            );
        let (requests, east, south) = bindings(&xml);
        let row = requests.binding(&east).unwrap();
        assert_eq!(row.junction_id, "sumo:J");
        assert_eq!(row.index, 1);
        assert_eq!(row.response, "01");
        assert_eq!(requests.foes(&east, &south), Some(true));
        assert_eq!(requests.foes(&south, &east), Some(true));
        assert_eq!(requests.foes(&east, &east), None);
        assert_eq!(
            requests.source_yield(&east),
            Some(SourceYield {
                yield_to: vec![south.as_str()],
                cont: Some(false),
            })
        );
        assert_eq!(
            requests.source_yield(&south),
            Some(SourceYield {
                yield_to: Vec::new(),
                cont: Some(false),
            })
        );
    }

    #[test]
    fn source_yield_retains_unknown_continuation_and_conflicting_target() {
        let xml = FIXTURE.replacen(
            r#"request index="0" response="00" foes="00" cont="0""#,
            r#"request index="0" response="10" foes="10""#,
            1,
        );
        let (requests, east, _) = bindings(&xml);
        assert_eq!(requests.source_yield(&east), None);

        let xml = xml.replace(
            r#"request index="1" response="00" foes="00""#,
            r#"request index="1" response="00" foes="01""#,
        );
        let (requests, east, south) = bindings(&xml);
        assert_eq!(
            requests.source_yield(&east),
            Some(SourceYield {
                yield_to: vec![south.as_str()],
                cont: None,
            })
        );
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn fixed_lust_left_turn_yields_to_three_opposing_through_paths() {
        let source = std::env::var_os("LUST_SOURCE_DIR").expect("LUST_SOURCE_DIR");
        let xml =
            std::fs::read_to_string(std::path::PathBuf::from(source).join("scenario/lust.net.xml"))
                .expect("read fixed LuST network");
        let network = parse_sumo_network_xml(&xml).expect("parse fixed LuST network");
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted)
            .expect("normalize fixed LuST junctions");
        let path = |from: &str, from_lane, to: &str, to_lane| {
            topology.path_by_connection[&(from.to_owned(), from_lane, to.to_owned(), to_lane)]
                .as_str()
        };
        let left = path("-30892#2", 2, "-30298", 1);
        let through = path("-30892#2", 2, "-30892#3", 2);
        let opponents: Vec<_> = (0..3)
            .map(|lane| path("--30892#3", lane, "--30892#2", lane))
            .collect();

        let requests = RequestBindings::new(&network, &topology);
        let row = requests.binding(left).expect("left turn binding");
        assert_eq!(row.internal_lane_id, "sumo::-158_8_0");
        assert_eq!(row.index, 3);
        assert_eq!(
            requests.source_yield(left),
            Some(SourceYield {
                yield_to: opponents,
                cont: Some(true),
            })
        );
        assert_eq!(
            requests.source_yield(through),
            Some(SourceYield {
                yield_to: Vec::new(),
                cont: Some(false),
            })
        );
    }

    #[test]
    fn request_evidence_keeps_all_peers_and_both_sides_of_asymmetric_foes() {
        let extra = r#"
            <edge id="north" from="N" to="J" priority="2">
                <lane id="north_0" index="0" speed="13.89" length="20.0" shape="6816.88,5747.52 6816.88,5727.52"/>
            </edge>
            <edge id=":J_2" function="internal">
                <lane id=":J_2_0" index="0" speed="13.89" length="1.0" shape="6816.88,5728.52 6816.88,5727.52"/>
            </edge>
            <junction id="N" type="dead_end" x="6816.88" y="5747.52" incLanes="" intLanes=""/>
            <connection from="north" to="east" fromLane="0" toLane="0" via=":J_2_0"/>
            <connection from=":J_2" to="east" fromLane="0" toLane="0"/>
        </net>"#;
        let xml = FIXTURE
            .replace("</net>", extra)
            .replace(
                r#"intLanes=":J_0_0 :J_1_0""#,
                r#"intLanes=":J_0_0 :J_1_0 :J_2_0""#,
            )
            .replace(r#"incLanes="west_0""#, r#"incLanes="west_0 north_0""#)
            .replace(
                r#"<request index="0" response="00" foes="00" cont="0"/>"#,
                r#"<request index="0" response="110" foes="110" cont="1"/>"#,
            )
            .replace(
                r#"<request index="1" response="00" foes="00" cont="0"/>"#,
                r#"<request index="1" response="001" foes="001" cont="0"/>
                   <request index="2" response="000" foes="000"/>"#,
            );
        let (requests, east, south) = bindings(&xml);
        let SourceRequestEvidence::Asymmetric(from_east) = requests.source_request(&east) else {
            panic!("east row should retain its asymmetric evidence");
        };
        assert_eq!(from_east.junction_type, "traffic_light");
        assert_eq!(from_east.binding.cont, Some(true));
        let third = from_east.pairs[1].target_path_id;
        assert_eq!(
            requests.binding(third).unwrap().internal_lane_id,
            "sumo::J_2_0"
        );
        assert_eq!(
            from_east.pairs,
            [
                SourceRequestPair {
                    target_path_id: &south,
                    source_foe: true,
                    target_foe: true,
                    source_yields: true,
                    target_yields: true,
                },
                SourceRequestPair {
                    target_path_id: third,
                    source_foe: true,
                    target_foe: false,
                    source_yields: true,
                    target_yields: false,
                },
            ]
        );

        let SourceRequestEvidence::Asymmetric(from_third) = requests.source_request(third) else {
            panic!("third row should retain the opposite asymmetric evidence");
        };
        assert_eq!(from_third.binding.cont, None);
        assert_eq!(
            from_third.pairs[0],
            SourceRequestPair {
                target_path_id: &east,
                source_foe: false,
                target_foe: true,
                source_yields: false,
                target_yields: true,
            }
        );
        let SourceRequestEvidence::Complete(from_south) = requests.source_request(&south) else {
            panic!("south row should be complete");
        };
        assert_eq!(
            from_south.pairs[1],
            SourceRequestPair {
                target_path_id: third,
                source_foe: false,
                target_foe: false,
                source_yields: false,
                target_yields: false,
            }
        );
    }

    #[test]
    fn request_evidence_distinguishes_missing_rows_from_incomplete_binding() {
        let missing = FIXTURE
            .lines()
            .filter(|line| !line.contains("<request "))
            .collect::<Vec<_>>()
            .join("\n");
        let (requests, east, _) = bindings(&missing);
        assert!(matches!(
            requests.source_request(&east),
            SourceRequestEvidence::MissingRequest
        ));

        let incomplete = FIXTURE.replacen(
            r#"<request index="0" response="00" foes="00" cont="0"/>"#,
            "",
            1,
        );
        let malformed = FIXTURE.replacen(r#"cont="0""#, r#"cont="bad""#, 1);
        for xml in [incomplete, malformed] {
            let (requests, east, south) = bindings(&xml);
            for path in [&east, &south] {
                assert!(matches!(
                    requests.source_request(path),
                    SourceRequestEvidence::UnboundRequest
                ));
                assert!(requests.binding(path).is_none());
            }
        }
    }

    #[test]
    fn unavailable_or_inconsistent_evidence_does_not_change_topology() {
        let (requests, east, south) = bindings(FIXTURE);
        assert_eq!(requests.foes(&east, &south), Some(false));
        let (requests, a, b) = bindings(&FIXTURE.replacen("foes=\"00\"", "foes=\"10\"", 1));
        assert_eq!((&a, &b), (&east, &south));
        assert_eq!(requests.foes(&a, &b), None);
        assert_eq!(
            requests.source_yield(&a),
            Some(SourceYield {
                yield_to: Vec::new(),
                cont: Some(false),
            })
        );
        for (old, new) in [
            ("request index=\"0\"", "request index=\"1\""),
            ("request index=\"0\"", "request index=\"2\""),
            ("request index=\"0\"", "request"),
            ("foes=\"00\"", "foes=\"02\""),
            ("foes=\"00\"", "foes=\"0\""),
            ("response=\"00\"", "response=\"10\""),
            ("cont=\"0\"", "cont=\"bad\""),
            ("intLanes=\":J_0_0 :J_1_0\"", "intLanes=\"\""),
        ] {
            let (requests, a, b) = bindings(&FIXTURE.replacen(old, new, 1));
            assert_eq!((&a, &b), (&east, &south));
            assert_eq!(requests.foes(&a, &b), None);
            assert_eq!(requests.source_yield(&a), None);
        }
    }
}
