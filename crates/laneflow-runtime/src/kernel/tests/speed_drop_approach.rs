//! #1855 验收：车辆接近更低限速时保持拍初制动档位，越过边界时不高于目标限速；标量
//! 预览、列式批次与三个数值后端逐拍一致。车型取 placement_admission 的 profile 0：
//! 舒适减速度 2 m/s²、紧急减速度 4 m/s²。

use laneflow_motion_kernel::{Backend, Kernel};

use super::placement_admission_tests::{
    add_edge, candidate, install_dt, register_named, shared_revision, spawn,
};
use laneflow_compiler::{PortableDiffBase, PortablePublicationCandidate};
use laneflow_format::{FormatLimits, preflight_object_values};
use laneflow_static_contract::{
    ExactByteLength, PortableObjectKind, SEMANTIC_DIFF_FORMAT_VERSION, Sha256Digest,
};
use sha2::{Digest, Sha256};

use crate::{
    CommittedNetworkSource, CutoverPreflightLimits, CutoverTransactionLimits, LfcaOriginBinding,
    MigrationPolicyKind, NetworkRevisionCutoverDescriptor, PublishedLfcaReference,
    SemanticDiffOriginBinding, TickInput, TrafficWorld, VehicleState,
};

const EDGES: [&str; 4] = ["first", "second", "third", "fourth"];

struct Approach<'a> {
    /// 各边的长度（m）与限速（m/s）。
    edges: &'a [(f64, f64)],
    /// 车辆生成后，以在线修订切换到这些限速（m/s）。
    revised_limits: Option<&'a [f64]>,
    delta_ms: u64,
    start_mm: u32,
    speed_mm_s: u32,
    /// 后车与前车的初始前保险杠间距（mm）。
    follower_gap_mm: Option<u32>,
    /// 减速度上界（m/s²）：不越过边界的每一拍都适用；起始可行时越界的一拍也适用。
    decel: u64,
    /// 起始状态能以 `decel` 在边界前降到限速。
    feasible: bool,
}

const NAMESPACE: &str = "runtime/placement-plain";

impl Approach<'_> {
    fn network(
        &self,
        base: PortableDiffBase<'_>,
        limits: Option<&[f64]>,
    ) -> PortablePublicationCandidate {
        candidate(NAMESPACE, base, |module| {
            for (index, &(length, limit)) in self.edges.iter().enumerate() {
                let limit = limits.map_or(limit, |limits| limits[index]);
                let next = EDGES[..self.edges.len()].get(index + 1).copied();
                add_edge(module, EDGES[index], length, limit, next);
            }
        })
    }

    /// 以跨修订切换降低限速；车辆、路线与运动状态原样保留。
    fn revise(&self, world: &mut TrafficWorld, base: &PortablePublicationCandidate) {
        let Some(limits) = self.revised_limits else {
            return;
        };
        let base = preflight_object_values(
            base.canonical_artifact().bytes(),
            PortableObjectKind::CanonicalArtifact,
            FormatLimits::HARD,
        )
        .expect("base artifact");
        let target = self.network(PortableDiffBase::Artifact(base), Some(limits));
        let revision = shared_revision(&target);
        let origin = *revision.canonical_origin();
        let diff = target.semantic_diff().bytes();
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*world.revision().canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(origin),
            Some(SemanticDiffOriginBinding::new(
                SEMANTIC_DIFF_FORMAT_VERSION,
                Sha256Digest::from_bytes(Sha256::digest(diff).into()),
                ExactByteLength::new(diff.len() as u64),
            )),
            MigrationPolicyKind::CrossRevisionDirect,
            world.world_binding(),
        );
        let source = CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://speed-drop-revision",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("source"),
        };
        let transaction = world
            .prepare_cross_revision_cutover(
                revision,
                source,
                &descriptor,
                diff,
                &CutoverPreflightLimits::new(1_048_576),
                &CutoverTransactionLimits::default(),
            )
            .expect("prepare");
        let _commit = transaction.commit(world).expect("commit");
    }

    /// 推进到全部车辆进入最后一条边，返回逐拍已提交状态。
    fn run(&self, backend: Backend) -> Option<Vec<VehicleState>> {
        let kernel = Kernel::for_backend(backend)?;
        let base = self.network(PortableDiffBase::Genesis, None);
        let mut world = install_dt(shared_revision(&base), self.delta_ms);
        let route = register_named(&mut world, NAMESPACE, &EDGES[..self.edges.len()]);
        let mut starts = vec![self.start_mm];
        starts.extend(self.follower_gap_mm.map(|gap| self.start_mm - gap));
        for start in starts {
            spawn(&mut world, route, 0, start, self.speed_mm_s).expect("spawn");
        }
        self.revise(&mut world, &base);
        world.state.workspace.motion_kernel = kernel;
        let vehicles = world.live_vehicles().to_vec();
        let limits: Vec<_> = (0..self.edges.len())
            .map(|edge| {
                let limit = self
                    .revised_limits
                    .map_or(self.edges[edge].1, |limits| limits[edge]);
                (limit * 1_000.0).round() as u32
            })
            .collect();
        let delta_s = self.delta_ms as f32 / 1_000.0;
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
                .all(|state| state.route_edge_index() as usize == self.edges.len() - 1)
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
                let edges = old.route_edge_index() as usize..=next.route_edge_index() as usize;
                let crossed = edges.end() > edges.start();
                // 越过边界的一拍不高于所越过各边的限速。
                let limit = limits[*edges.start() + usize::from(crossed)..=*edges.end()]
                    .iter()
                    .min()
                    .expect("edge");
                assert!(next.speed_mm_s() <= *limit, "{next:?} exceeds {limit}");
                let drop = old.speed_mm_s().saturating_sub(next.speed_mm_s());
                assert!(
                    drop <= step || (crossed && !self.feasible),
                    "{old:?} -> {next:?}, step {step}"
                );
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
                        revised_limits: None,
                        delta_ms,
                        start_mm,
                        speed_mm_s,
                        follower_gap_mm,
                        decel: 2,
                        feasible: true,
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
                revised_limits: None,
                delta_ms,
                start_mm,
                speed_mm_s: 13_000,
                follower_gap_mm: None,
                decel: 4,
                feasible: true,
            }
            .check();
        }
    }
}

/// 在线修订降低前方限速后，紧急减速度也可能不够。到达边界前仍只按紧急减速度制动，
/// 只有实际越过边界的一拍才收到限速；一拍越过多条边时取其中最低的限速。
#[test]
fn infeasible_approach_brakes_at_emergency_until_it_actually_crosses() {
    // 10.401 m/s、距边界 2 m、步长 100 ms：第二拍紧急制动行程恰好到达边界，而以 5 m/s
    // 为终速的行程不会到达。
    let cases: &[(&[_], &[_], _)] = &[
        (&[(200.0, 13.75), (60.0, 13.75)], &[13.75, 5.0], 2_000),
        (&[(200.0, 13.75), (60.0, 13.75)], &[13.75, 5.0], 7_345),
        (
            // 中间边足够短，路径限速包络允许在一拍内越过它。
            &[(200.0, 13.75), (0.25, 13.75), (60.0, 13.75)],
            &[13.75, 3.0, 13.75],
            4_000,
        ),
    ];
    for &(edges, limits, distance_mm) in cases {
        for delta_ms in [16, 100, 250] {
            for speed_mm_s in [10_401, 13_000] {
                Approach {
                    edges,
                    revised_limits: Some(limits),
                    delta_ms,
                    start_mm: 200_000 - distance_mm,
                    speed_mm_s,
                    follower_gap_mm: None,
                    decel: 4,
                    feasible: false,
                }
                .check();
            }
        }
    }
}
