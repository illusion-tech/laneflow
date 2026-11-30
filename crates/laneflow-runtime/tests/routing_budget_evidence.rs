//! #303 Routing G2 具名工作负载的分配/retained 描述性证据。
//!
//! 全局计数分配器与墙钟不能同进程测量；墙钟见 `routing_wall_clock_evidence`。
//! 本测试默认 ignored，CI 只编译；正式取证使用 release、单测试线程显式运行。

use std::alloc::System;
use std::hint::black_box;
use std::mem::size_of_val;

use laneflow_runtime::{ObservationExportMode, TickInput};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

mod support {
    /// 共享的 Routing G2 证据 fixture 与具名工作负载常量。
    pub mod routing_evidence;
}

use support::routing_evidence::{
    CandidateAdmissionFixture, EDGE_COUNT, LONG_ROUTE_EDGE_COUNT, LfSynthFixture, ReceiverLimits,
    TYPICAL_ROUTE_EDGE_COUNT, WORKLOAD_ID, build_fixture, build_lf_synth_fixture,
    fixed_input_sequence_digest, receive_cost_snapshot,
};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const STEADY_TICK_SAMPLES: u32 = 32;
const FIXED_INPUT_SEQUENCE: &str = concat!(
    "fixture:install;step(4ms)x64;observation-full(all);",
    "receive-cost(entries=4096,bytes=98304);open-admission;",
    "measure:step(4ms)x32-warmup;step(4ms)x32-ledger;",
    "observation-full-warmup;observation-full-ledger;",
    "observation-delta-zero-warmup;observation-delta-zero-ledger;",
    "receive-cost-warmup;receive-cost-ledger;",
    "candidate-register-remove(edges=1)-warmup;candidate-register-remove(edges=1)-ledger;",
    "candidate-register-remove(edges=128)-warmup;candidate-register-remove(edges=128)-ledger;",
    "candidate-register-remove(edges=4096)-warmup;candidate-register-remove(edges=4096)-ledger;",
    "step(4ms)x32-ledger;",
);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Ledger {
    allocations: usize,
    reallocations: usize,
    allocated_bytes: usize,
    deallocated_bytes: usize,
    live_delta_bytes: i128,
}

impl Ledger {
    fn from_stats(stats: stats_alloc::Stats) -> Self {
        let mut ledger = Self::default();
        ledger.record(stats);
        ledger
    }

    fn record(&mut self, stats: stats_alloc::Stats) {
        self.allocations += stats.allocations;
        self.reallocations += stats.reallocations;
        self.allocated_bytes += stats.bytes_allocated;
        self.deallocated_bytes += stats.bytes_deallocated;
        self.live_delta_bytes += stats.bytes_allocated as i128 - stats.bytes_deallocated as i128;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ObservationLedger {
    allocation: Ledger,
    entry_count: u64,
    logical_bytes: u64,
    retained_bytes: u64,
    session_logical_bytes: u64,
    session_retained_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CandidateLedger {
    allocation: Ledger,
    edge_count: usize,
    caller_input_bytes: usize,
    adjusted_route_live_bytes: i128,
}

fn tick_ledger(fixture: &mut impl CandidateAdmissionFixture, delta_ms: u64) -> Ledger {
    let region = Region::new(GLOBAL);
    for _ in 0..STEADY_TICK_SAMPLES {
        fixture
            .world_mut()
            .step(TickInput::new(delta_ms))
            .expect("steady tick");
    }
    Ledger::from_stats(region.change())
}

fn lf_synth_tick_ledger(fixture: &mut LfSynthFixture) -> Ledger {
    let mut ledger = Ledger::default();
    for _ in 0..STEADY_TICK_SAMPLES {
        // 本拍申请依赖上一拍提交结果，宿主准备、释放申请均在 Runtime 账本之外。
        let requests = fixture.step_requests();
        let region = Region::new(GLOBAL);
        fixture
            .world
            .step_with_route_handoffs(TickInput::new(fixture.fixed_delta_ms), &requests)
            .expect("steady LF-SYNTH tick");
        ledger.record(region.change());
    }
    ledger
}

fn observation_ledger(
    fixture: &mut impl CandidateAdmissionFixture,
    mode: ObservationExportMode,
) -> ObservationLedger {
    let region = Region::new(GLOBAL);
    let batch = fixture
        .export_observation(mode)
        .expect("observation evidence batch");
    black_box(&batch);
    let session_logical_bytes = fixture
        .session_mut()
        .logical_bytes()
        .expect("session logical bytes");
    let session_retained_bytes = fixture
        .session_mut()
        .retained_bytes()
        .expect("session retained bytes");

    let allocation = Ledger::from_stats(region.change());
    ObservationLedger {
        allocation,
        entry_count: batch.entry_count(),
        logical_bytes: batch.logical_bytes(),
        retained_bytes: batch.retained_bytes(),
        session_logical_bytes,
        session_retained_bytes,
    }
}

fn receiver_ledger(fixture: &impl CandidateAdmissionFixture, limits: ReceiverLimits) -> Ledger {
    let region = Region::new(GLOBAL);
    black_box(
        receive_cost_snapshot(fixture.cost_binding(), fixture.cost_payload(), limits)
            .expect("receive cost"),
    );
    Ledger::from_stats(region.change())
}

fn candidate_ledger(
    fixture: &mut impl CandidateAdmissionFixture,
    input: laneflow_runtime::CandidateRouteInput,
    edge_count: usize,
) -> CandidateLedger {
    assert_eq!(input.lane_edges().len(), edge_count);
    let handoffs = input.handoffs().len();
    let caller_input_bytes = size_of_val(input.lane_edges()) + size_of_val(input.handoffs());
    let region = Region::new(GLOBAL);
    let route = fixture
        .register_candidate(input)
        .expect("register candidate route");
    let allocation = Ledger::from_stats(region.change());
    assert_eq!(
        fixture.world_mut().route_edges(route).map(<[_]>::len),
        Some(edge_count)
    );
    assert_eq!(
        fixture
            .world_mut()
            .route_handoff_windows(route)
            .map(<[_]>::len),
        Some(handoffs)
    );
    let adjusted_route_live_bytes = allocation.live_delta_bytes + caller_input_bytes as i128;
    fixture
        .world_mut()
        .remove_route(route)
        .expect("remove measured route");
    CandidateLedger {
        allocation,
        edge_count,
        caller_input_bytes,
        adjusted_route_live_bytes,
    }
}

#[test]
#[ignore = "manual release allocation evidence; CI 只编译具名 Routing workload"]
fn routing_g2_budget_evidence() {
    let mut fixture = build_fixture();
    assert_eq!(fixture.initial_full.entry_count(), EDGE_COUNT as u64);

    black_box(tick_ledger(
        &mut fixture,
        support::routing_evidence::DELTA_MS,
    ));
    let steady_before = tick_ledger(&mut fixture, support::routing_evidence::DELTA_MS);
    assert_eq!(steady_before, Ledger::default());

    black_box(observation_ledger(
        &mut fixture,
        ObservationExportMode::Full,
    ));
    let full = observation_ledger(&mut fixture, ObservationExportMode::Full);
    assert_eq!(full.entry_count, EDGE_COUNT as u64);
    assert!(full.retained_bytes >= full.logical_bytes);

    black_box(observation_ledger(
        &mut fixture,
        ObservationExportMode::Delta,
    ));
    let delta = observation_ledger(&mut fixture, ObservationExportMode::Delta);
    assert_eq!(delta.entry_count, 0);
    assert!(delta.retained_bytes >= delta.logical_bytes);

    black_box(receiver_ledger(&fixture, ReceiverLimits::EXACT_WORKLOAD));
    let receiver = receiver_ledger(&fixture, ReceiverLimits::EXACT_WORKLOAD);
    assert_eq!(receiver, Ledger::default());

    let warm_input = fixture.candidate_input(1);
    black_box(candidate_ledger(&mut fixture, warm_input, 1));
    let one_input = fixture.candidate_input(1);
    let candidate_one = candidate_ledger(&mut fixture, one_input, 1);
    let typical_input = fixture.candidate_input(TYPICAL_ROUTE_EDGE_COUNT);
    black_box(candidate_ledger(
        &mut fixture,
        typical_input,
        TYPICAL_ROUTE_EDGE_COUNT,
    ));
    let typical_input = fixture.candidate_input(TYPICAL_ROUTE_EDGE_COUNT);
    let candidate_typical = candidate_ledger(&mut fixture, typical_input, TYPICAL_ROUTE_EDGE_COUNT);
    let long_input = fixture.candidate_input(LONG_ROUTE_EDGE_COUNT);
    black_box(candidate_ledger(
        &mut fixture,
        long_input,
        LONG_ROUTE_EDGE_COUNT,
    ));
    let long_input = fixture.candidate_input(LONG_ROUTE_EDGE_COUNT);
    let candidate_long = candidate_ledger(&mut fixture, long_input, LONG_ROUTE_EDGE_COUNT);
    assert!(candidate_one.adjusted_route_live_bytes > 0);
    assert!(candidate_typical.adjusted_route_live_bytes > candidate_one.adjusted_route_live_bytes);
    assert!(candidate_long.adjusted_route_live_bytes > candidate_typical.adjusted_route_live_bytes);

    let steady_after = tick_ledger(&mut fixture, support::routing_evidence::DELTA_MS);
    assert_eq!(steady_after, Ledger::default());

    let config = fixture.world.config();
    let observation_set = fixture.cost_binding.observation_set();
    let cost_model = fixture.cost_binding.cost_model();
    println!(
        "routing-g2-budget-evidence workload_id={WORKLOAD_ID} seed={} compile_profile={} lfca_exact_bytes={} artifact_digest={:x} topology_network_revision={:x} workload_manifest_digest={:x} state_digest={:x} selection_digest={:x} fixed_input_sequence_digest={:x} edge_count={} world_config_vehicle_capacity={} world_config_route_capacity={} world_config_route_edge_occurrence_capacity={} execution_worker_count={} world_config_fixed_delta_ms={} binding_version={} observation_tick={} observation_state_sequence={} observation_set_digest={:x} cost_model_id={:x} cost_model_version={} valid_through_tick={} snapshot_sha256={:x} cost_entry_count={} cost_exact_bytes={} receiver_limits_entries={} receiver_limits_bytes={} steady_tick_samples={} steady_before={steady_before:?} observation_full={full:?} observation_delta_zero={delta:?} receiver={receiver:?} candidate_one={candidate_one:?} candidate_typical={candidate_typical:?} candidate_long={candidate_long:?} steady_after={steady_after:?}",
        support::routing_evidence::WORKLOAD_SEED,
        fixture.compile_profile_id,
        fixture.lfca_exact_bytes,
        fixture.artifact_digest,
        fixture.network_revision.as_digest(),
        fixture.workload_manifest_digest,
        fixture.state_digest,
        fixture.initial_full.selection_digest(),
        fixed_input_sequence_digest(FIXED_INPUT_SEQUENCE),
        EDGE_COUNT,
        config.vehicle_capacity(),
        config.route_capacity(),
        config.route_edge_occurrence_capacity(),
        fixture.world.execution_config().worker_count(),
        config.fixed_delta_time_ms(),
        fixture.cost_binding.binding_version(),
        observation_set.observation_tick(),
        observation_set.observation_state_sequence().get(),
        observation_set.digest(),
        cost_model.model_id(),
        cost_model.model_version(),
        fixture.cost_binding.valid_through_tick(),
        fixture.cost_binding.snapshot_sha256(),
        fixture.cost_binding.entry_count(),
        fixture.cost_binding.exact_byte_length(),
        ReceiverLimits::EXACT_WORKLOAD.max_entry_count,
        ReceiverLimits::EXACT_WORKLOAD.max_exact_byte_length,
        STEADY_TICK_SAMPLES,
    );
}

// ===== LF-SYNTH-v2 正式负载（#1267 候选准入确定性计量） =====
//
// 条目数/字节/分配/retained 属 §5.1 不敏感类，本测试即正式登记来源；
// 与墙钟分进程（本二进制安装计数分配器）。协议：每操作先 warm-up 丢弃
// 再记 ledger；steady tick 各 32 samples。正式负载下稳态拍允许携带
// 车辆生命周期账目（如实登记，不按零断言），解释归结论文档。

const LF_SYNTH_FIXED_INPUT_SEQUENCE: &str = concat!(
    "formal-identity:verify-directory;install;register-state-routes;spawn-vehicles;",
    "step(delta)x64;observation-full(all);receive-cost(all-edges);open-admission;",
    "measure(warmup-then-ledger):step(delta)x32;observation-full;observation-delta-zero;",
    "receive-cost;candidate-register-remove(edges=1);candidate-register-remove(edges=typical);",
    "candidate-register-remove(edges=long);step(delta)x32;",
);

#[test]
#[ignore = "manual release allocation evidence for LF-SYNTH candidate admission"]
fn routing_candidate_lf_synth_budget_evidence() {
    let mut fixture = build_lf_synth_fixture();
    let edge_count = fixture.edge_count as u64;
    let typical_edges = fixture.typical_route.len();
    let long_edges = fixture.long_route.len();
    let limits = fixture.receiver_limits();
    assert_eq!(fixture.initial_full.entry_count(), edge_count);

    black_box(lf_synth_tick_ledger(&mut fixture));
    let steady_before = lf_synth_tick_ledger(&mut fixture);

    black_box(observation_ledger(
        &mut fixture,
        ObservationExportMode::Full,
    ));
    let full = observation_ledger(&mut fixture, ObservationExportMode::Full);
    assert_eq!(full.entry_count, edge_count);
    assert!(full.retained_bytes >= full.logical_bytes);

    black_box(observation_ledger(
        &mut fixture,
        ObservationExportMode::Delta,
    ));
    let delta = observation_ledger(&mut fixture, ObservationExportMode::Delta);
    assert_eq!(delta.entry_count, 0);
    assert!(delta.retained_bytes >= delta.logical_bytes);

    black_box(receiver_ledger(&fixture, limits));
    let receiver = receiver_ledger(&fixture, limits);

    let warm_input = fixture.candidate_one_input();
    black_box(candidate_ledger(&mut fixture, warm_input, 1));
    let one_input = fixture.candidate_one_input();
    let candidate_one = candidate_ledger(&mut fixture, one_input, 1);
    let warm_input = fixture.candidate_typical_input();
    black_box(candidate_ledger(&mut fixture, warm_input, typical_edges));
    let typical_input = fixture.candidate_typical_input();
    let candidate_typical = candidate_ledger(&mut fixture, typical_input, typical_edges);
    let warm_input = fixture.candidate_long_input();
    black_box(candidate_ledger(&mut fixture, warm_input, long_edges));
    let long_input = fixture.candidate_long_input();
    let candidate_long = candidate_ledger(&mut fixture, long_input, long_edges);

    assert!(candidate_long.adjusted_route_live_bytes > candidate_one.adjusted_route_live_bytes);

    let steady_after = lf_synth_tick_ledger(&mut fixture);

    let config = fixture.world.config();
    let observation_set = fixture.cost_binding().observation_set();
    println!(
        "routing-lfsynth-budget-evidence workload_id={} identity={} manifest_digest={:x} network_revision={:x} workload_manifest_digest={:x} state_digest={:x} selection_digest={:x} fixed_input_sequence_digest={:x} edge_count={} state_routes={} state_route_edges={} vehicles={} active={} parked={} typical_edges={} long_edges={} typical_handoffs={} long_handoffs={} world_config_vehicle_capacity={} world_config_route_capacity={} world_config_route_edge_occurrence_capacity={} execution_worker_count={} world_config_fixed_delta_ms={} observation_tick={} observation_state_sequence={} observation_set_digest={:x} cost_entry_count={} cost_exact_bytes={} receiver_limits_entries={} receiver_limits_bytes={} steady_tick_samples={} steady_before={steady_before:?} observation_full={full:?} observation_delta_zero={delta:?} receiver={receiver:?} candidate_one={candidate_one:?} candidate_typical={candidate_typical:?} candidate_long={candidate_long:?} steady_after={steady_after:?}",
        fixture.workload_id,
        fixture.identity_name,
        fixture.manifest_digest,
        fixture.network_revision.as_digest(),
        fixture.workload_manifest_digest,
        fixture.state_digest,
        fixture.initial_full.selection_digest(),
        fixture.fixed_input_sequence_digest(LF_SYNTH_FIXED_INPUT_SEQUENCE),
        fixture.edge_count,
        fixture.state_route_count,
        fixture.state_route_edge_total,
        fixture.vehicle_count,
        fixture.active_count,
        fixture.parked_count,
        typical_edges,
        long_edges,
        fixture.typical_handoffs.len(),
        fixture.long_handoffs.len(),
        config.vehicle_capacity(),
        config.route_capacity(),
        config.route_edge_occurrence_capacity(),
        fixture.world.execution_config().worker_count(),
        config.fixed_delta_time_ms(),
        observation_set.observation_tick(),
        observation_set.observation_state_sequence().get(),
        observation_set.digest(),
        fixture.cost_binding().entry_count(),
        fixture.cost_binding().exact_byte_length(),
        limits.max_entry_count,
        limits.max_exact_byte_length,
        STEADY_TICK_SAMPLES,
    );
}
