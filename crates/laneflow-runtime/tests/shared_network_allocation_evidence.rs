//! #441 分配账本。独立 integration test，避免污染 uninstrumented 墙钟。
//!
//! 本文件必须只有一个测试（包括 ignored），避免 libtest 同时报告另一个测试的
//! ignored/result 时，其主线程分配被进程级 `stats_alloc::Region` 计入测量。
//! 手动插桩墙钟校准独立放在 `shared_network_instrumented_wall_clock_evidence`。
//! 每条账本采样先丢一次 warmup；`retained` 必须稳定，`stats_alloc` 计数只作描述性输出。
//! `allocated_bytes` 采用 `stats_alloc` 0.1.10 净值：普通 alloc 记全量，变大 realloc
//! 只把 `new_size - old_size` 计入 `bytes_allocated`。`live_bytes` 已含该净增长；
//! `reallocated_delta_bytes` 是有符号 realloc 净值，不得再加进 `live_bytes`。

#[path = "support/policy.rs"]
mod test_policy;

use std::alloc::System;
use std::hint::black_box;
use std::sync::Arc;

use laneflow_corridor_generator::{CorridorConfig, generate};
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::WorldConfig;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

fn install_fixture(
    revision: std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
    config: laneflow_runtime::WorldConfig,
) -> Result<laneflow_runtime::TrafficWorld, laneflow_runtime::InstallError> {
    let origin = *revision.canonical_origin();
    laneflow_runtime::TrafficWorld::install(laneflow_runtime::WorldInstallInput {
        profiles: laneflow_synth_generator::test_profiles::portable(&revision),
        revision: std::sync::Arc::clone(&revision),
        config,
        execution: laneflow_runtime::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: laneflow_runtime::CommittedNetworkSource::Published {
            reference: laneflow_runtime::PublishedLfcaReference::new(
                "fixture://in-process",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("non-empty fixture key"),
        },
        world_id: laneflow_runtime::WorldId::new(0),
        policy_selection: test_policy::selection(&revision),
    })
}

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const MIN_HEADLESS: &[u8] = include_bytes!(
    "../../laneflow-compiler/tests/fixtures/portable/lfca-variants/min-headless.lfca"
);
const FULL_SPATIAL: &[u8] = include_bytes!(
    "../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
);
const CORRIDOR: &[u8] = include_bytes!("../../../examples/data/v0.2-signalized-corridor.lfca");
const CORRIDOR_CONFIG: &str =
    include_str!("../../../examples/config/v0.10-signalized-corridor.toml");

const BUILD_LIMITS: SharedNetworkBuildLimits =
    SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AllocSample {
    allocations: usize,
    reallocations: usize,
    allocated_bytes: usize,
    deallocated_bytes: usize,
    reallocated_delta_bytes: isize,
    live_bytes: usize,
    retained: u64,
}

fn build(bytes: &[u8], spatial: SpatialBuildOption) -> Arc<SharedNetworkRevision> {
    let input = check_canonical_network_input(bytes, FormatLimits::HARD).expect("checked");
    build_shared_network_revision(input, SharedNetworkBuildOptions::new(spatial, BUILD_LIMITS))
        .expect("build")
}

fn sample_from_stats(stats: stats_alloc::Stats, retained: u64) -> AllocSample {
    AllocSample {
        allocations: stats.allocations,
        reallocations: stats.reallocations,
        allocated_bytes: stats.bytes_allocated,
        deallocated_bytes: stats.bytes_deallocated,
        reallocated_delta_bytes: stats.bytes_reallocated,
        live_bytes: stats
            .bytes_allocated
            .saturating_sub(stats.bytes_deallocated),
        retained,
    }
}

fn sample_build(bytes: &[u8], spatial: SpatialBuildOption) -> AllocSample {
    let region = Region::new(GLOBAL);
    let revision = build(bytes, spatial);
    black_box(&revision);
    sample_from_stats(region.change(), revision.retained_logical_bytes())
}

fn warmup_build(bytes: &[u8], spatial: SpatialBuildOption) {
    black_box(sample_build(bytes, spatial));
}

fn assert_stable_build(
    scene: &str,
    bytes: &[u8],
    spatial: SpatialBuildOption,
    max_reallocations: usize,
) -> AllocSample {
    warmup_build(bytes, spatial);
    let first = sample_build(bytes, spatial);
    let second = sample_build(bytes, spatial);
    assert_eq!(
        first.retained, second.retained,
        "{scene} retained logical bytes must be deterministic"
    );
    assert!(
        second.reallocations <= max_reallocations,
        "{scene} reallocations {} exceed bound {max_reallocations}",
        second.reallocations
    );
    println!(
        "shared-static-network-evidence allocation scene={scene} spatial={spatial:?} allocations={} reallocations={} allocated_bytes={} deallocated_bytes={} reallocated_delta_bytes={} live_bytes={} retained={} lfca_exact={}",
        second.allocations,
        second.reallocations,
        second.allocated_bytes,
        second.deallocated_bytes,
        second.reallocated_delta_bytes,
        second.live_bytes,
        second.retained,
        bytes.len(),
    );
    second
}

fn sample_worlds(revision: &Arc<SharedNetworkRevision>, count: usize) -> AllocSample {
    let region = Region::new(GLOBAL);
    let mut worlds = Vec::with_capacity(count);
    for _ in 0..count {
        worlds.push(
            install_fixture(
                Arc::clone(revision),
                WorldConfig::try_new(laneflow_runtime::WorldConfigInput {
                    vehicle_capacity: 8,
                    route_capacity: 8,
                    route_edge_occurrence_capacity: 1_024,
                    route_conflict_occurrence_capacity: 1_024,
                    fixed_delta_time_ms: 16,
                })
                .expect("有效的交通配置"),
            )
            .expect("install"),
        );
    }
    black_box(&worlds);
    let stats = region.change();
    assert!(
        worlds
            .iter()
            .all(|world| Arc::ptr_eq(&world.revision(), revision))
    );
    sample_from_stats(stats, revision.retained_logical_bytes())
}

fn sample_held_candidate(
    current: &Arc<SharedNetworkRevision>,
    base: &[u8],
    target_lfca: &[u8],
    target_lfsm: &[u8],
    target_lfsd: &[u8],
    spatial: SpatialBuildOption,
) -> AllocSample {
    let region = Region::new(GLOBAL);
    let candidate = build(target_lfca, spatial);
    black_box((
        current,
        base,
        target_lfca,
        target_lfsm,
        target_lfsd,
        &candidate,
    ));
    sample_from_stats(region.change(), candidate.retained_logical_bytes())
}
fn allocation_ledgers_and_per_world_live_bytes() {
    assert_stable_build(
        "min-headless",
        MIN_HEADLESS,
        SpatialBuildOption::RetainAvailable,
        0,
    );
    assert_stable_build(
        "full-spatial-omit",
        FULL_SPATIAL,
        SpatialBuildOption::Omit,
        64,
    );
    assert_stable_build(
        "full-lane-spatial",
        FULL_SPATIAL,
        SpatialBuildOption::RetainAvailable,
        64,
    );
    let corridor_build = assert_stable_build(
        "corridor",
        CORRIDOR,
        SpatialBuildOption::RetainAvailable,
        256,
    );

    let config = CorridorConfig::parse(CORRIDOR_CONFIG).expect("corridor config");
    let generated = generate(&config).expect("generate corridor");
    let (target_lfsm, target_lfsd) = generated.emit_portable_sidecars().expect("sidecars");
    let base = CORRIDOR.to_vec();
    let target_lfca = generated.lfca_bytes().to_vec();
    assert!(!target_lfsm.is_empty());
    assert!(!target_lfsd.is_empty());
    let current = build(&base, SpatialBuildOption::RetainAvailable);
    black_box(sample_held_candidate(
        &current,
        &base,
        &target_lfca,
        &target_lfsm,
        &target_lfsd,
        SpatialBuildOption::RetainAvailable,
    ));
    let first = sample_held_candidate(
        &current,
        &base,
        &target_lfca,
        &target_lfsm,
        &target_lfsd,
        SpatialBuildOption::RetainAvailable,
    );
    let second = sample_held_candidate(
        &current,
        &base,
        &target_lfca,
        &target_lfsm,
        &target_lfsd,
        SpatialBuildOption::RetainAvailable,
    );
    assert_eq!(
        first.retained, second.retained,
        "held coexistence candidate retained must be deterministic"
    );
    assert!(
        second.reallocations <= 256,
        "held candidate reallocations {} exceed bound 256",
        second.reallocations
    );
    assert!(second.live_bytes > 0);
    println!(
        "shared-static-network-evidence allocation coexistence-held current_retained={} candidate_live={} candidate_retained={} reallocations={} reallocated_delta_bytes={} target_lfca={} target_lfsm={} target_lfsd={}",
        current.retained_logical_bytes(),
        second.live_bytes,
        second.retained,
        second.reallocations,
        second.reallocated_delta_bytes,
        target_lfca.len(),
        target_lfsm.len(),
        target_lfsd.len(),
    );

    let revision = build(CORRIDOR, SpatialBuildOption::RetainAvailable);
    let static_retained = usize::try_from(revision.retained_logical_bytes()).expect("retained");
    let mut per_world = Vec::new();
    for count in [2_usize, 8, 32] {
        black_box(sample_worlds(&revision, count));
        let first = sample_worlds(&revision, count);
        let second = sample_worlds(&revision, count);
        assert_eq!(
            first.retained, second.retained,
            "{count} worlds retained must be deterministic"
        );
        assert!(
            second.reallocations <= 32,
            "{count} worlds reallocations {} exceed bound 32",
            second.reallocations
        );
        let live_per = second.live_bytes / count;
        assert!(
            live_per > 0,
            "{count} worlds must allocate per-world tables"
        );
        // 占用索引、compiled 路线表、Waiting scratch 与 W7 Conflict fixed-step
        // authority/scratch 在每世界上；Conflict cell/claim payload 按首次实际仲裁
        // 延迟扩展。8 车空世界用独立的预算约束动态表，避免用世界数量
        // 乘共享静态路网大小来掩盖单世界增长。编译路线按游标另存一行运动输入
        // （每出现记录约 52 字节），预算由 15 KiB 放宽到 16 KiB。
        // 稀疏活跃成员索引等每世界派生存储计入同一上界。腾让义务的已提交表和本拍表、
        // 候选求值的成员与义务缓冲、按车型的叠放间距表使空世界增加 120 字节，至 17,492，
        // 预算由 17 KiB 放宽到 18 KiB（#1879）。
        const EMPTY_WORLD_LIVE_BUDGET: usize = 18 * 1_024;
        assert!(
            live_per < EMPTY_WORLD_LIVE_BUDGET,
            "per-world live {live_per} must stay below {EMPTY_WORLD_LIVE_BUDGET} bytes ({count} worlds, static retained {static_retained})"
        );
        // 8 车 world 仍须显著小于 corridor 共享静态路网；1/5 门覆盖必要的 W7 动态
        // authority 与编译路线的逐游标运动输入，同时继续阻止把静态路网表复制进
        // 每个 world。
        assert!(
            u64::try_from(live_per).expect("per-world") * 5 < corridor_build.retained,
            "per-world live {live_per} must not masquerade as static retained"
        );
        per_world.push(live_per);
        println!(
            "shared-static-network-evidence allocation worlds count={count} live_bytes={} live_per_world={live_per} reallocations={} reallocated_delta_bytes={} static_retained={}",
            second.live_bytes,
            second.reallocations,
            second.reallocated_delta_bytes,
            second.retained
        );
    }
    let min = *per_world.iter().min().expect("per-world");
    let max = *per_world.iter().max().expect("per-world");
    assert!(
        max <= min.saturating_mul(2) + 64,
        "per-world live bytes must stay in a tight band, got {per_world:?}"
    );
}

fn main() {
    let mut args = libtest_mimic::Arguments::from_args();
    // 全进程计数不能与框架调度并发；命令行指定更多线程也不能改变测量边界。
    args.test_threads = Some(1);
    let main_thread = std::thread::current().id();
    let tests = vec![libtest_mimic::Trial::test(
        "allocation_ledgers_and_per_world_live_bytes",
        move || {
            assert_eq!(std::thread::current().id(), main_thread);
            allocation_ledgers_and_per_world_live_bytes();
            Ok(())
        },
    )];
    libtest_mimic::run(&args, tests).exit();
}
