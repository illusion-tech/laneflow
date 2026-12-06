//! SUMO 请求矩阵的机动绑定。解码后的冲突与让行记录均为来源证据。

use std::collections::HashMap;

use crate::sumo::net::SumoJunction;

use super::{ManeuverPath, NormalizedTopology, SUMO_ID_PREFIX, StubWeldDisposition, SumoNetwork};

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

#[derive(Clone, Debug, Default)]
pub(crate) struct RequestBindings {
    by_path: HashMap<String, RequestBinding>,
    #[cfg(test)]
    paths_by_junction: HashMap<String, Vec<String>>,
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
            if let Some(members) = paths.get(id.as_str())
                && let Some(bound) = bind(junction, &id, members, &welds)
            {
                #[cfg(test)]
                {
                    let mut paths = vec![String::new(); bound.len()];
                    for (path, row) in &bound {
                        paths[row.index] = path.clone();
                    }
                    result.paths_by_junction.insert(id, paths);
                }
                result.by_path.extend(bound);
            }
        }
        result
    }

    pub(crate) fn binding(&self, path_id: &str) -> Option<&RequestBinding> {
        self.by_path.get(path_id)
    }

    /// 缺少完整请求绑定或让行目标的冲突声明不一致时返回 `None`。
    /// 已明确无需向其他机动让行时，目标列表为空。
    #[cfg(test)]
    pub(crate) fn source_yield(&self, path_id: &str) -> Option<SourceYield<'_>> {
        let row = self.binding(path_id)?;
        let paths = self.paths_by_junction.get(&row.junction_id)?;
        let mut yield_to = Vec::new();
        for (index, bit) in row.response.bytes().rev().enumerate() {
            if bit == b'1' {
                let target = paths.get(index)?.as_str();
                if self.foes(path_id, target) != Some(true) {
                    return None;
                }
                yield_to.push(target);
            }
        }
        Some(SourceYield {
            yield_to,
            cont: row.cont,
        })
    }

    /// 位串最右位对应请求 0，与信号的 linkIndex 无关。双方声明不一致时无旁证。
    pub(crate) fn foes(&self, first: &str, second: &str) -> Option<bool> {
        let a = self.binding(first)?;
        let b = self.binding(second)?;
        if a.junction_id != b.junction_id || a.index == b.index {
            return None;
        }
        let ab = a.foes.as_bytes()[a.foes.len() - 1 - b.index];
        let ba = b.foes.as_bytes()[b.foes.len() - 1 - a.index];
        (ab == ba).then_some(ab == b'1')
    }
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
