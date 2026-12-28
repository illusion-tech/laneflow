//! 来源 `G` 与 `g` 兼有的受控机动按相位解释（#1723）：宿主策略经正式编译入口出具
//! LFCA，共享静态路网读回的逐相位等级与来源相位状态一致。

use super::*;
use crate::convert::profiles::{convert_vehicle_profiles, select_passenger_vtypes};
use crate::convert::topology::{
    TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
};
use crate::output::model::Signals;
use crate::source::verify::prepare_verified_lust_inputs;
use crate::sumo::{SumoNetwork, parse_sumo_network_xml, parse_tll_static_xml, parse_vtypes_xml};
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_static_contract::{
    EntityKind, GateInterpretation, ManeuverGateOrdinal, SignalAspect, SignalGroupId,
    SignalGroupOrdinal,
};
use laneflow_static_network::{PolicyView, SharedNetworkRevision};
use std::collections::{HashMap, HashSet};

/// link 0 依次为 `G`、`g`、`y`、`r`、`r`；link 1 只在第 3 相位为 `G`。
const MIXED: &str = r#"<additional><tlLogic id="J" type="static" programID="1" offset="0"><phase duration="31" state="Gr"/><phase duration="31" state="gr"/><phase duration="4" state="yr"/><phase duration="31" state="rG"/><phase duration="4" state="ry"/></tlLogic></additional>"#;

/// 每个来源信号组在其控制器各相位的来源状态字符。
fn source_states(signals: &Signals) -> HashMap<&str, Vec<char>> {
    let mut states = HashMap::new();
    for controller in &signals.controllers {
        for group in &controller.group_ids {
            states.insert(
                group.as_str(),
                controller
                    .phases
                    .iter()
                    .map(|phase| {
                        phase
                            .states
                            .iter()
                            .find(|state| &state.group_id == group)
                            .unwrap()
                            .source_state
                    })
                    .collect(),
            );
        }
    }
    states
}

fn group_ordinal(revision: &SharedNetworkRevision, group: &str) -> SignalGroupOrdinal {
    let id = derive_canonical_stable_id_v1(
        EntityKind::SignalGroup,
        crate::output::emit::LUST_NAMESPACE,
        &crate::output::emit::id_key(group),
    )
    .unwrap();
    revision
        .identity()
        .ordinal(SignalGroupId::from_untyped(id))
        .unwrap()
}

fn policy_view<'a>(
    revision: &'a SharedNetworkRevision,
    policy: laneflow_static_contract::RightOfWayPolicySetId,
) -> PolicyView<'a> {
    let ordinal = revision.identity().ordinal(policy).unwrap();
    revision.policy().policy(ordinal).unwrap()
}

/// 来源状态字符对应的等级；黄灯沿周期向前跳过连续黄灯取最近绿灯，红灯为 `None`。
fn expected_at(states: &[char], position: usize) -> Option<GateInterpretation> {
    let mut cursor = position;
    for _ in 0..states.len() {
        match states[cursor] {
            'G' => return Some(GateInterpretation::ProtectedGroup),
            'g' => return Some(GateInterpretation::PermissiveGroup),
            'y' | 'u' => cursor = (cursor + states.len() - 1) % states.len(),
            _ => return None,
        }
    }
    None
}

/// 核对每道受控门的读回规则与来源状态，返回按相位解释的门数与受控门数。
fn check_against_source(
    revision: &SharedNetworkRevision,
    policy: PolicyView<'_>,
    signals: &Signals,
) -> (usize, usize) {
    let states = source_states(signals);
    let by_ordinal: HashMap<SignalGroupOrdinal, &Vec<char>> = states
        .iter()
        .map(|(group, chars)| (group_ordinal(revision, group), chars))
        .collect();
    let relations = revision.traffic().relations();
    let (mut phased, mut controlled) = (0, 0);
    for raw in 0..revision.identity().entity_count(EntityKind::ManeuverGate) {
        let gate = ManeuverGateOrdinal::from_raw(raw);
        let Some(group) = relations.maneuver_gate(gate).unwrap().signal_group() else {
            continue;
        };
        controlled += 1;
        let chars = by_ordinal[&group];
        let rules = policy.gate_classes(gate);
        assert_eq!(
            rules.len(),
            revision
                .identity()
                .entity_count(EntityKind::ParticipantClass) as usize
        );
        let protected = chars.contains(&'G');
        let permissive = chars.contains(&'g');
        let expected = match (protected, permissive) {
            (true, false) => GateInterpretation::ProtectedGroup,
            (false, true) => GateInterpretation::PermissiveGroup,
            _ => GateInterpretation::PhasedGroup,
        };
        for rule in rules {
            assert_eq!(rule.interpretation(), expected);
        }
        if expected != GateInterpretation::PhasedGroup {
            continue;
        }
        phased += 1;
        for position in 0..chars.len() {
            if let Some(level) = expected_at(chars, position) {
                for rule in rules {
                    assert_eq!(policy.gate_interpretation_at(*rule, position), Some(level));
                }
            }
        }
    }
    (phased, controlled)
}

#[test]
fn mixed_source_greens_read_back_as_phased_rules() {
    let due = DUE.replace("A B C", "west south");
    let (converted, source) =
        observe::capture_source(|| convert_with_signals(JUNCTION, MIXED, &due));
    converted.unwrap();
    let (lfca, policy) = registration_fixture::with_source_signal_policy(&source).unwrap();
    let revision = checked_revision(&lfca).unwrap();
    let view = policy_view(&revision, policy);
    let signals = &source.traffic.as_ref().unwrap().signals;
    assert_eq!(check_against_source(&revision, view, signals), (1, 2));
}

/// 只保留给定控制器 link 的受控连接、途经内部车道与两端车道；其余路网、程序一并删去。
fn controller_slice(mut net: SumoNetwork, links: &[(&str, &[u32])]) -> SumoNetwork {
    let selected = |connection: &crate::sumo::SumoConnection| {
        links.iter().any(|(controller, indices)| {
            connection.tl_id.as_deref() == Some(*controller)
                && connection
                    .link_index
                    .is_some_and(|index| indices.contains(&index))
        })
    };
    let lane_of = |net: &SumoNetwork, id: &str| {
        let lane = net.lanes.iter().find(|lane| lane.id == id).unwrap();
        (lane.edge_id.clone(), lane.index)
    };
    let mut kept: HashSet<(String, u32)> = HashSet::new();
    for connection in net
        .connections
        .iter()
        .filter(|connection| selected(connection))
    {
        kept.insert((connection.from_edge_id.clone(), connection.from_lane));
        kept.insert((connection.to_edge_id.clone(), connection.to_lane));
        for via in &connection.via_lane_ids {
            kept.insert(lane_of(&net, via));
        }
    }
    // 两端都保留的连接把途经车道补齐，直到闭合。
    loop {
        let before = kept.len();
        for connection in &net.connections {
            if kept.contains(&(connection.from_edge_id.clone(), connection.from_lane))
                && kept.contains(&(connection.to_edge_id.clone(), connection.to_lane))
            {
                for via in &connection.via_lane_ids {
                    kept.insert(lane_of(&net, via));
                }
            }
        }
        if kept.len() == before {
            break;
        }
    }
    let kept_ids: HashSet<String> = net
        .lanes
        .iter()
        .filter(|lane| kept.contains(&(lane.edge_id.clone(), lane.index)))
        .map(|lane| lane.id.clone())
        .collect();
    net.connections.retain(|connection| {
        kept.contains(&(connection.from_edge_id.clone(), connection.from_lane))
            && kept.contains(&(connection.to_edge_id.clone(), connection.to_lane))
            && (connection.tl_id.is_none() || selected(connection))
    });
    net.lanes.retain(|lane| kept_ids.contains(&lane.id));
    let lanes = &net.lanes;
    net.edges
        .retain(|edge| lanes.iter().any(|lane| lane.edge_id == edge.id));
    for junction in &mut net.junctions {
        junction.int_lane_ids.retain(|id| kept_ids.contains(id));
    }
    net.junctions
        .retain(|junction| !junction.int_lane_ids.is_empty());
    net.tl_logics
        .retain(|logic| links.iter().any(|(controller, _)| logic.id == *controller));
    net
}

/// 固定 LuST 中 `joinedS_0` 相位 4→5 与 `joinedS_1` 相位 0→1 的同灯色换资格直行机动：
/// 宿主策略按来源 `G`/`g` 写规则，经正式编译入口出具并读回。
///
/// `-10130` 请求 12 的内部车道 `:-10130_12_0` 与两处的转弯内部车道目前在几何修复
/// 预算内不可发射，转换器无法为它们出具 LFCA，故不在此样本中。
#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn pinned_lust_mixed_greens_compile_and_read_back_by_phase() {
    const LINKS: [(&str, &[u32]); 2] = [
        ("joinedS_0", &[6, 13, 14]),
        ("joinedS_1", &[1, 2, 3, 7, 8, 9]),
    ];
    let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("LuST"));
    let files = prepare_verified_lust_inputs(&root).unwrap();
    let network = controller_slice(parse_sumo_network_xml(files.net_xml()).unwrap(), &LINKS);
    let mut tll = parse_tll_static_xml(files.tll_xml()).unwrap();
    tll.retain(|logic| LINKS.iter().any(|(controller, _)| logic.id == *controller));
    assert_eq!(tll.len(), 2);
    // LuST 车型不带刚性几何，沿用仓库内同名 passenger1 的车型样例。
    let types = parse_vtypes_xml(super::super::VTYPES).unwrap();
    let profiles = convert_vehicle_profiles(&select_passenger_vtypes(&types).unwrap()).unwrap();
    let (run, source) = observe::capture_source(|| {
        convert_network_topology_with_tll_and_profiles(
            &network,
            &tll,
            &profiles,
            &TopologyConvertOptions::default(),
            files.report_source().clone(),
        )
    });
    run.unwrap();
    let (lfca, policy) = registration_fixture::with_source_signal_policy(&source).unwrap();
    let revision = checked_revision(&lfca).unwrap();
    let view = policy_view(&revision, policy);
    let signals = &source.traffic.as_ref().unwrap().signals;
    // 所选直行机动在来源中都兼有 `G` 与 `g`。
    assert_eq!(check_against_source(&revision, view, signals), (9, 9));

    let states = source_states(signals);
    let relations = revision.traffic().relations();
    let rules_of = |group: SignalGroupOrdinal| {
        (0..revision.identity().entity_count(EntityKind::ManeuverGate))
            .map(ManeuverGateOrdinal::from_raw)
            .find(|gate| relations.maneuver_gate(*gate).unwrap().signal_group() == Some(group))
            .map(|gate| view.gate_classes(gate))
            .unwrap()
    };
    // 同灯色换资格：相邻两相位都是绿灯，保护等级改变。
    for (controller, from) in [("joinedS_0", 4), ("joinedS_1", 0)] {
        let id = format!("sumo:{controller}");
        let source_controller = signals
            .controllers
            .iter()
            .find(|candidate| candidate.id == id)
            .unwrap();
        let switching = source_controller
            .group_ids
            .iter()
            .filter(|group| {
                let chars = &states[group.as_str()];
                matches!((chars[from], chars[from + 1]), ('G', 'g') | ('g', 'G'))
            })
            .collect::<Vec<_>>();
        assert!(!switching.is_empty(), "{controller} {from}->{}", from + 1);
        for group in switching {
            let ordinal = group_ordinal(&revision, group);
            let rules = rules_of(ordinal);
            let phases = relations
                .signal_controller(relations.signal_group(ordinal).unwrap().controller())
                .unwrap()
                .phases();
            for position in [from, from + 1] {
                let aspect = relations
                    .signal_phase(phases[position])
                    .unwrap()
                    .states()
                    .find(|(candidate, _)| *candidate == ordinal)
                    .map(|(_, aspect)| aspect);
                assert_eq!(aspect, Some(SignalAspect::Green));
            }
            for &rule in rules {
                assert_ne!(
                    view.gate_interpretation_at(rule, from),
                    view.gate_interpretation_at(rule, from + 1)
                );
            }
        }
    }
}
