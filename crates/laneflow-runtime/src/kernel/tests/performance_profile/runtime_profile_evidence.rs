//! #583 非插桩 release 整步墙钟。固定研究窗口，不是产品认证。

use laneflow_runtime as runtime_types;
#[path = "runtime_profile.rs"]
mod support;

#[path = "runtime_cpu_sampling.rs"]
mod cpu_sampling;

#[path = "runtime_journal_ab.rs"]
mod journal_ab;

use std::time::Instant;
use support::{CASES, Fixtures, Scene};

#[derive(Clone, Copy)]
struct RoadWindowBaseline {
    count: u32,
    edges: u32,
    expected_digest: &'static str,
}

impl RoadWindowBaseline {
    fn scene(self, journal: bool) -> Scene {
        Scene::Lane {
            count: self.count,
            edges: self.edges,
            journal,
        }
    }
}

// 摘要 9 绑定 LFCA 9。以 f0dbb7ab 的运行时独立回放四个普通窗口，
// 与当前实现取得相同的格式派生摘要。
// Journal 开关共用同一状态摘要基线（#1557）。
const ROAD_1K_256: RoadWindowBaseline = RoadWindowBaseline {
    count: 1_000,
    edges: 256,
    expected_digest: ROAD_1K_256_DIGEST,
};
const ROAD_1K_256_DIGEST: &str = "12709a112670b4f35ba9e9d33b0a3ed120933bd3974381d727ec452e96e1fc23";
const ROAD_10K_256: RoadWindowBaseline = RoadWindowBaseline {
    count: 10_000,
    edges: 256,
    expected_digest: ROAD_10K_256_DIGEST,
};
const ROAD_10K_256_DIGEST: &str =
    "8cab7ef1b8e328a70c37df2b53551351b6e702db718c51d8faf92e07667b50f5";
const ROAD_10K_16: RoadWindowBaseline = RoadWindowBaseline {
    count: 10_000,
    edges: 16,
    expected_digest: ROAD_10K_16_DIGEST,
};
const ROAD_10K_16_DIGEST: &str = "106bd9dda9c065466cc3fe11442ac9c9d4825f09ed5744dff7a15649261c937b";
#[cfg(feature = "placement-fixtures")]
const STATE_DIGEST: &str = "9701ce026a7cb589e61f69745446a56aabf8d630cd123fd094b390eb4c619a2c";

#[test]
fn road_1k_256_window_matches_frozen_digest() {
    let scene = ROAD_1K_256.scene(false);
    let fixtures = Fixtures::lanes_only();
    let mut harness = fixtures.world(scene);
    harness.validate();
    for _ in 0..harness.steps {
        harness.step();
    }
    harness.validate();
    assert_eq!(
        harness.digest(),
        ROAD_1K_256.expected_digest,
        "frozen state digest mismatch for {}",
        scene.name(),
    );
}

#[cfg(feature = "placement-fixtures")]
#[test]
fn profile_resource_windows_preserve_active_resource_states() {
    let fixtures = Fixtures::new();
    for scene in [Scene::Waiting, Scene::Conflict] {
        let mut harness = fixtures.world(scene);
        harness.validate();
        for _ in 0..harness.steps {
            harness.step();
        }
        harness.validate();
        assert!(!harness.digest().is_empty());
    }
}

/// 不依赖负载的摘要正确性回归：小规模固定窗口的摘要必须与冻结基线一致。
/// 摘要算法或版本迁移时此断言失败，提醒同步更新所有冻结基线（#1301）。
#[cfg(feature = "placement-fixtures")]
#[test]
fn state_digest_matches_frozen_baseline() {
    let fixtures = Fixtures::lanes_only();
    let scene = Scene::Lane {
        count: 1,
        edges: 1,
        journal: false,
    };
    let mut harness = fixtures.world(scene);
    harness.validate();
    for _ in 0..harness.steps {
        harness.step();
    }
    harness.validate();
    assert_eq!(harness.digest(), STATE_DIGEST);
}

#[cfg(feature = "placement-fixtures")]
#[test]
fn dump_format_derived_runtime_digests_when_requested() {
    if std::env::var_os("LANEFLOW_DUMP_FORMAT_DERIVED").is_none() {
        return;
    }
    let fixtures = Fixtures::lanes_only();
    for (name, baseline) in [
        ("ROAD_1K_256_DIGEST", ROAD_1K_256),
        ("ROAD_10K_256_DIGEST", ROAD_10K_256),
        ("ROAD_10K_16_DIGEST", ROAD_10K_16),
    ] {
        let mut harness = fixtures.world(baseline.scene(false));
        harness.validate();
        for _ in 0..harness.steps {
            harness.step();
        }
        harness.validate();
        println!("format-derived-digest {name}={}", harness.digest());
    }
    let mut harness = fixtures.world(Scene::Lane {
        count: 1,
        edges: 1,
        journal: false,
    });
    harness.validate();
    for _ in 0..harness.steps {
        harness.step();
    }
    harness.validate();
    println!("format-derived-digest STATE_DIGEST={}", harness.digest());
}

#[test]
#[ignore = "manual release current Runtime profile, without diagnostic instrumentation"]
fn runtime_profile_wall_clock() {
    let fixtures = Fixtures::new();
    for scene in CASES {
        for round in 0..3 {
            let mut harness = fixtures.world(scene);
            harness.validate();
            let mut samples = vec![0; harness.steps];
            for sample in &mut samples {
                let started = Instant::now();
                harness.step();
                *sample = started.elapsed().as_nanos();
            }
            harness.validate();
            samples.sort_unstable();
            let percentile = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
            println!(
                "profile-tick scene={} round={round} steps={} delta_ms={} individual={} active={} intent={} presented=0 aggregate=0 p50_ns={} p95_ns={} p99_ns={} max_ns={} sum_ns={} journal_bytes={} digest={}",
                scene.name(),
                harness.steps,
                harness.delta_ms,
                scene.count(),
                scene.count(),
                scene.count(),
                percentile(50),
                percentile(95),
                percentile(99),
                samples.last().unwrap(),
                samples.iter().sum::<u128>(),
                harness.journal_bytes(),
                harness.digest(),
            );
        }
    }
}
