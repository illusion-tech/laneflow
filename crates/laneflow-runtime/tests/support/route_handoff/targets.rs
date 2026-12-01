//! #1637 查询给出的每段允许子区间都能原样注册为路线交接窗口。
use super::*;
use laneflow_static_contract::{EntityKind, ParticipantClassId};
use laneflow_static_network::vehicle::HandoffTargetSide;

#[test]
fn every_queried_allowed_window_registers_as_a_route_handoff() {
    let rev = compile_road_editing_revision(module(0.));
    let mut world = install_fixture(
        Arc::clone(&rev),
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 2,
            route_capacity: 4,
            route_edge_occurrence_capacity: 64,
            route_conflict_occurrence_capacity: 32,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置")
        .with_handoff_driving(registration::driving()),
    )
    .unwrap();
    let relations = rev.traffic().relations();
    let section = [0, 1]
        .into_iter()
        .map(RoadSectionOrdinal::from_raw)
        .find(|&s| relations.section_lanes(s).unwrap().len() == 2)
        .unwrap();
    let lanes = relations.section_lanes(section).unwrap();
    let source = relations.authoring_edge_chain(lanes[0]).unwrap();
    let target = relations.authoring_edge_chain(lanes[1]).unwrap();
    let car = laneflow_compiler::derive_canonical_stable_id_v1(
        EntityKind::ParticipantClass,
        "city/runtime-conflict",
        "car",
    )
    .map(ParticipantClassId::from_untyped)
    .ok()
    .and_then(|id| rev.identity().ordinal(id))
    .unwrap();
    let mut registered = 0;
    for (i, &from) in source.iter().enumerate() {
        for t in rev.handoff_targets(from, Some(car)).unwrap() {
            assert_eq!(t.side(), HandoffTargetSide::Right);
            assert_eq!(t.owner(), BoundaryOwner::Section(section));
            let j = target.iter().position(|&e| e == t.edges()[1]).unwrap();
            let edges: Vec<_> = source[..=i].iter().chain(&target[j..]).copied().collect();
            for stations_mm in t.allowed_stations_mm() {
                let route = RouteRegisterInput::new(edges.clone()).with_handoffs(vec![
                    RouteHandoffOccurrence {
                        revision: rev.network_revision(),
                        source_index: u32::try_from(i).unwrap(),
                        owner: t.owner(),
                        left_index: t.left_index(),
                        stations_mm,
                    },
                ]);
                let handle = world
                    .register_route(route)
                    .unwrap_or_else(|e| panic!("{i} -> {j} {stations_mm:?}: {e}"));
                world.remove_route(handle).unwrap();
                registered += 1;
            }
        }
    }
    // 源链切于 10、22、26 米，目标链切于 10、28 米。s0 与 t1 只共享开端点，不配对；
    // 其余 s0→t0、s1→t1、s2→t1、s3→t1、s3→t2 各有一段允许子区间。
    assert_eq!(registered, 5);
}
