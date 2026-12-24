//! #1855 验收：车辆接近更低限速时保持拍初制动档位，越过边界时不高于目标限速；标量
//! 预览、列式批次与三个数值后端逐拍一致。车型取 placement_admission 的 profile 0：
//! 舒适减速度 2 m/s²、紧急减速度 4 m/s²。

use laneflow_motion_kernel::{Backend, Kernel};

use super::placement_admission_tests::{add_edge, install_dt, register_named, revision, spawn};
use crate::{TickInput, VehicleState};

const EDGES: [&str; 4] = ["first", "second", "third", "fourth"];

struct Approach<'a> {
    /// 各边的长度（m）与限速（m/s）。
    edges: &'a [(f64, f64)],
    delta_ms: u64,
    start_mm: u32,
    speed_mm_s: u32,
    /// 后车与前车的初始前保险杠间距（mm）。
    follower_gap_mm: Option<u32>,
    /// 全程适用的减速度上界（m/s²）。
    decel: u64,
}

impl Approach<'_> {
    /// 推进到全部车辆进入最后一条边，返回逐拍已提交状态。
    fn run(&self, backend: Backend) -> Option<Vec<VehicleState>> {
        let kernel = Kernel::for_backend(backend)?;
        let keys = &EDGES[..self.edges.len()];
        let revision = revision("runtime/placement-plain", |module| {
            for (index, &(length, limit)) in self.edges.iter().enumerate() {
                add_edge(
                    module,
                    keys[index],
                    length,
                    limit,
                    keys.get(index + 1).copied(),
                );
            }
        });
        let mut world = install_dt(revision, self.delta_ms);
        world.state.workspace.motion_kernel = kernel;
        let route = register_named(&mut world, "runtime/placement-plain", keys);
        let mut vehicles =
            vec![spawn(&mut world, route, 0, self.start_mm, self.speed_mm_s).expect("leader")];
        if let Some(gap) = self.follower_gap_mm {
            let start = self.start_mm - gap;
            vehicles.push(spawn(&mut world, route, 0, start, self.speed_mm_s).expect("follower"));
        }
        let delta_s = self.delta_ms as f32 / 1_000.0;
        let last = keys.len() - 1;
        // 跟车安全量化向零取整，另计 1 mm/s。
        let step = (self.decel * self.delta_ms) as u32 + 1;
        let mut trace = Vec::new();
        for _ in 0..60_000 / self.delta_ms {
            let old: Vec<_> = vehicles
                .iter()
                .map(|&vehicle| world.vehicle(vehicle).expect("live vehicle"))
                .collect();
            if old
                .iter()
                .all(|state| state.route_edge_index() as usize == last)
            {
                return Some(trace);
            }
            // `step` 在拍初重建占用索引；预览须读取同一拍初前车位置。
            world.state.rebuild_occupancy_index().expect("occupancy");
            let previews: Vec<_> = old
                .iter()
                .map(|&state| {
                    world
                        .state
                        .read_view()
                        .preview_active_vehicle_with_waiting_stop(state, delta_s, None, None)
                        .expect("scalar preview")
                        .next
                        .apply(state)
                })
                .collect();
            world.step(TickInput::new(self.delta_ms)).expect("step");
            for (old, preview) in old.into_iter().zip(previews) {
                let next = world.vehicle(old.handle()).expect("live vehicle");
                assert_eq!(next, preview, "scalar preview matches the columnar commit");
                let edge = next.route_edge_index() as usize;
                let limit = (self.edges[edge].1 * 1_000.0).round() as u32;
                assert!(next.speed_mm_s() <= limit, "{next:?} exceeds {limit}");
                let drop = old.speed_mm_s().saturating_sub(next.speed_mm_s());
                assert!(drop <= step, "{old:?} -> {next:?}, step {step}");
                trace.push(next);
            }
        }
        panic!("approach must reach the last edge");
    }

    fn check(&self) {
        let reference = self.run(Backend::Scalar).expect("scalar backend");
        for backend in [Backend::Avx2, Backend::Avx512] {
            if let Some(trace) = self.run(backend) {
                assert!(trace == reference, "backend={backend:?}");
            }
        }
    }
}

#[test]
fn comfortable_approach_never_exceeds_comfort_deceleration() {
    let single: &[_] = &[(200.0, 13.75), (60.0, 5.0)];
    let repeated: &[_] = &[(180.0, 13.75), (12.0, 9.0), (30.0, 3.0)];
    for (edges, follower_gap_mm) in [(single, None), (single, Some(30_000)), (repeated, None)] {
        for delta_ms in [16, 100, 250] {
            for start_mm in (60_000..90_000).step_by(9_187) {
                for speed_mm_s in [6_000, 13_000] {
                    Approach {
                        edges,
                        delta_ms,
                        start_mm,
                        speed_mm_s,
                        follower_gap_mm,
                        decel: 2,
                    }
                    .check();
                }
            }
        }
    }
}

/// 13 m/s 降到 5 m/s：舒适制动需 36 m，紧急制动需 18 m。起点只满足后者。
#[test]
fn emergency_only_approach_never_exceeds_emergency_deceleration() {
    for delta_ms in [16, 100, 250] {
        for start_mm in [166_000, 173_333, 181_999] {
            Approach {
                edges: &[(200.0, 13.75), (60.0, 5.0)],
                delta_ms,
                start_mm,
                speed_mm_s: 13_000,
                follower_gap_mm: None,
                decel: 4,
            }
            .check();
        }
    }
}
