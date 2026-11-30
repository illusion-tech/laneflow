//! `LF-ROUTING-G2-LINEAR-v1` 具名 fixture 的常规回归（不计时、不插桩分配器）。
//!
//! 两个 G2 证据入口默认 ignored，默认测试与夜间 Evidence 都不运行它们，fixture
//! 损坏会长期不可见（#1288）。本测试复用完整的 4,096 边 `build_fixture()`，在
//! 默认测试流程中覆盖编译、发射、发射后检查、共享修订构建、世界安装、预热、
//! 全量观测、成本载荷接收与候选注册移除；耗时与分配仍由两个证据入口手动取证。

use laneflow_compiler::CompileProfile;
use laneflow_runtime::{ObservationExportMode, TickInput};

mod support {
    /// 共享的 Routing G2 证据 fixture 与具名工作负载常量。
    pub mod routing_evidence;
}

use sha2::{Digest, Sha256};
use support::routing_evidence::{
    CandidateAdmissionFixture, DELTA_MS, EDGE_COUNT, LONG_ROUTE_EDGE_COUNT, ReceiverLimits,
    TYPICAL_ROUTE_EDGE_COUNT, WARMUP_TICKS, build_fixture, receive_cost_snapshot,
    workload_manifest,
};

#[test]
fn routing_g2_fixture_builds_and_serves_full_workload() {
    let mut fixture = build_fixture();

    let expected_profile = CompileProfile::single_network_10k_stable_entities();
    assert_eq!(fixture.compile_profile_id, expected_profile.profile_id());
    let manifest = workload_manifest(fixture.compile_profile_id);
    assert!(manifest.contains(&format!("compileProfile={}\n", fixture.compile_profile_id)));
    assert_eq!(
        fixture.workload_manifest_digest.as_bytes(),
        &<[u8; 32]>::from(Sha256::digest(manifest.as_bytes()))
    );

    assert_eq!(fixture.world.tick_index(), u64::from(WARMUP_TICKS));
    assert_eq!(fixture.initial_full.entry_count(), EDGE_COUNT as u64);
    assert_eq!(fixture.stable_route.len(), EDGE_COUNT);

    receive_cost_snapshot(
        fixture.cost_binding,
        &fixture.cost_payload,
        ReceiverLimits::EXACT_WORKLOAD,
    )
    .expect("receive cost snapshot");

    for edge_count in [1, TYPICAL_ROUTE_EDGE_COUNT, LONG_ROUTE_EDGE_COUNT] {
        let route = fixture
            .register_candidate(fixture.candidate_input(edge_count))
            .expect("register candidate route");
        assert_eq!(
            fixture.world.route_edges(route).map(<[_]>::len),
            Some(edge_count)
        );
        fixture
            .world
            .remove_route(route)
            .expect("remove candidate route");
    }

    fixture
        .world
        .step(TickInput::new(DELTA_MS))
        .expect("tick after candidate lifecycle");
    let full = fixture
        .export_observation(ObservationExportMode::Full)
        .expect("full observation after lifecycle");
    assert_eq!(full.entry_count(), EDGE_COUNT as u64);
}
