//! 以固定人口、来源准入和转换器实际生成的停止线核对末条道路。

use super::*;
use crate::{
    convert::{junction::NormalizedTopology, signals::convert_signals},
    sumo::{SumoNetwork, parse_tll_static_xml},
};
use std::collections::HashSet;

pub(super) fn check_arrival_attributes(xml: &str, rows: &[DueVehicle]) {
    // 生产 DUE 模型目前只保存出发位置。按原文件中的车辆出现位置查到达属性。
    let doc = roxmltree::Document::parse(xml).unwrap();
    let mut nodes = doc.descendants().filter(|n| n.has_tag_name("vehicle"));
    for row in rows {
        let node = nodes.next().expect("source vehicle at ordinal");
        if is_population_candidate(&row.type_id, &row.depart) {
            assert_eq!(node.attribute("id"), Some(row.id.as_str()));
            assert_eq!(node.attribute("arrivalPos"), Some("random"), "{}", row.id);
            assert_eq!(node.attribute("arrivalLane"), None, "{}", row.id);
        }
    }
    assert!(nodes.next().is_none());
}

pub(super) fn check_destinations(
    network: &SumoNetwork,
    topology: &NormalizedTopology,
    signal_xml: &str,
    vehicles: &[DueVehicle],
    selected: &[PopulationRecord],
) {
    let programs = parse_tll_static_xml(signal_xml).unwrap();
    let signals = convert_signals(network, &programs, &topology.path_by_connection)
        .unwrap()
        .signals;
    let stops: HashSet<_> = signals
        .stop_lines
        .into_iter()
        .map(|line| line.edge_id)
        .collect();
    let mut stopped_roads = HashSet::new();
    let mut clear_roads = HashSet::new();
    for lane in network
        .lanes
        .iter()
        .filter(|l| !l.function_internal && l.passenger.allowed)
    {
        if stops.contains(&lane.laneflow_id()) {
            stopped_roads.insert(lane.edge_id.as_str());
        } else {
            clear_roads.insert(lane.edge_id.as_str());
        }
    }

    let count = |records: &[PopulationRecord]| {
        let mut all_stopped = 0;
        let mut distinct_roads = HashSet::new();
        let mut mixed = 0;
        for row in records {
            let road = row.road_edge_ids.last().unwrap().as_str();
            match (stopped_roads.contains(road), clear_roads.contains(road)) {
                (true, false) => {
                    all_stopped += 1;
                    distinct_roads.insert(road);
                }
                (true, true) => mixed += 1,
                (false, true) => {}
                (false, false) => panic!(
                    "no passenger lane on terminal road {road} for {}",
                    row.vehicle_id
                ),
            }
        }
        (all_stopped, distinct_roads.len(), mixed)
    };

    // 只对固定前缀之外的候选做历史对照，选中人口及排名由生产入口给出。
    let selected_positions: HashSet<_> = selected
        .iter()
        .map(|r| (r.source_file_ordinal, r.source_vehicle_ordinal))
        .collect();
    let tail: Vec<_> = vehicles
        .iter()
        .filter(|v| {
            is_population_candidate(&v.type_id, &v.depart)
                && !selected_positions.contains(&(v.source_file_ordinal, v.source_vehicle_ordinal))
        })
        .cloned()
        .collect();
    assert_eq!(
        tail.len(),
        POPULATION_CANDIDATE_COUNT - POPULATION_SELECTED_COUNT
    );
    let tail = select_population(&tail, false).unwrap();
    assert_eq!(count(selected), (2_196, 453, 1));
    assert_eq!(count(&tail), (132, 102, 0));
    assert_eq!(
        population_route_failures(network, topology, &tail).len(),
        564
    );
}
