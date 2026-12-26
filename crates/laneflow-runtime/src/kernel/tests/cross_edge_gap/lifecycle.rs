//! 停车改绑、保存恢复与修订切换之后，间距段仍须由声明覆盖。

use super::*;
use crate::admin::cutover_migration::tests::compile_conflict_modules;
use crate::{
    CutoverError, CutoverPreflightLimits, CutoverTransactionLimits, LfcaOriginBinding,
    MigrationPolicyKind, NetworkRevisionCutoverDescriptor, ParkingError, RebindParkingTarget,
    ReserveParkingTarget, SnapshotRestoreError, VirtualEntryAnchorSelector,
};
use laneflow_static_contract::ParkingFacilityOrdinal;

const FACILITY: ParkingFacilityOrdinal = ParkingFacilityOrdinal::from_raw(0);

impl Bench {
    /// 停车设施在某条道路上的入口，以及它在路线上的下标。
    fn entry(&self, route: Route, road: &str) -> (VirtualEntryAnchorSelector, u32) {
        let edge = self.edge(road);
        let revision = self.world.revision();
        let entries = revision
            .traffic()
            .relations()
            .parking_facility(FACILITY)
            .unwrap()
            .virtual_entries();
        let at = entries
            .iter()
            .position(|entry| entry.lane_edge() == edge)
            .unwrap();
        let hop = route.iter().position(|key| *key == road).unwrap();
        (VirtualEntryAnchorSelector::from_raw(at as u32), hop as u32)
    }

    pub(in crate::kernel::held_approach::tests) fn reserve(
        &mut self,
        car: usize,
        route: Route,
        road: &str,
    ) {
        let (entry_anchor, entry_route_occurrence) = self.entry(route, road);
        self.world
            .reserve_parking(
                self.cars[car].vehicle,
                ReserveParkingTarget::VirtualPool {
                    facility: FACILITY,
                    entry_anchor,
                    entry_route_occurrence,
                },
            )
            .unwrap();
    }

    /// 改走 `route`，在 `road` 上停车。两条路线到分叉处相同，车辆的路线下标不变。
    pub(in crate::kernel::held_approach::tests) fn rebind(
        &mut self,
        car: usize,
        route: Route,
        road: &str,
    ) -> Result<(), ParkingError> {
        let edges: Vec<_> = route.iter().map(|key| self.edge(key)).collect();
        let new_route = self
            .world
            .register_route(RouteRegisterInput::new(edges))
            .unwrap();
        self.rebind_on(car, new_route, route, road)
    }

    /// 同 [`Self::rebind`]，`new_route` 是已经登记的 `route`。
    pub(in crate::kernel::held_approach::tests) fn rebind_on(
        &mut self,
        car: usize,
        new_route: crate::RouteHandle,
        route: Route,
        road: &str,
    ) -> Result<(), ParkingError> {
        let vehicle = self.cars[car].vehicle;
        let (new_entry_anchor, new_entry_route_occurrence) = self.entry(route, road);
        let before = self.world.capture_snapshot().unwrap();
        let result = self.world.rebind_parking_route(
            vehicle,
            RebindParkingTarget::VirtualPool {
                facility: FACILITY,
                new_route,
                new_current_route_occurrence: self
                    .world
                    .vehicle(vehicle)
                    .unwrap()
                    .route_edge_index(),
                new_entry_anchor,
                new_entry_route_occurrence,
            },
        );
        if result.is_err() {
            assert_eq!(self.world.capture_snapshot().unwrap(), before);
        }
        result.map(|_| ())
    }
}

#[test]
fn rebinding_must_keep_every_edge_that_can_stop_the_vehicle_short() {
    // 授权终点在出口 5.5 m 处。前方车尾离它不到 2.003 m 时，静止的车辆差 1 mm 到不了。
    for (name, side, exit_m, allowed) in [
        ("间距段进入另有来路的分支", true, 6.5, false),
        ("间距恰止于分叉处", true, 7.5, false),
        ("只差 1 mm", true, 7.502, false),
        ("分叉处的车尾不妨碍到达", true, 7.503, true),
        ("两条分支都没有其他来路", false, 6.5, false),
    ] {
        for (from, road, to, target) in [
            (LEFT, "left", RIGHT, "right"),
            (RIGHT, "right", LEFT, "left"),
        ] {
            let network = Fork {
                own: (2, 1.0),
                exit_m,
                left_m: 37.5,
                side,
                min_gaps_m: vec![2.0],
            };
            let mut scene = bench(network.network(), 100, 1, &[(from, 0, STOP_MM, 0)]);
            scene.reserve(0, from, road);
            assert!(scene.until(10_000, |scene| scene.holds(0)).is_some());
            let claims = scene.claims(0);
            let result = scene.rebind(0, to, target);
            assert_eq!(
                result.is_ok(),
                allowed,
                "{name}: {road} 改为 {target}: {result:?}"
            );
            if let Err(error) = result {
                assert_eq!(error, ParkingError::ConflictTraversalActive);
            }
            assert_eq!(scene.claims(0), claims);
            assert!(scene.holds(0));
        }
    }
}

#[test]
fn a_leader_may_take_the_shared_branch_only_after_its_obligation_ends() {
    // 后车需要前车到达 85.506 m。分叉处离这里不到一个叠放间距（2.006 m）时，前车不能改走另一分支。
    for (side, exit_m, allowed) in [
        (true, 6.5, false),
        (false, 6.5, false),
        (false, 7.511, false),
        (false, 7.512, true),
        (false, 8.0, true),
    ] {
        let cars = [
            (RIGHT, 0, STOP_MM, 0),
            (RIGHT, 0, STOP_MM - CAR_MM - 3_000, 0),
        ];
        let mut scene = bench(chain(side, exit_m), 100, 1, &cars);
        scene.reserve(0, RIGHT, "right");
        assert!(
            scene
                .until(20_000, |scene| scene.holds(1) && !scene.holds(0))
                .is_some()
        );
        assert!(scene.front_mm(0) < 85_506);
        let result = scene.rebind(0, LEFT, "left");
        assert_eq!(result.is_ok(), allowed, "{result:?}");
        if !allowed {
            assert_eq!(result, Err(ParkingError::ConflictTraversalActive));
            // 越过后车所需的位置后，即使后车仍持有预约也可以改绑。
            assert!(
                scene
                    .until(10_000, |scene| scene.front_mm(0) >= 85_506)
                    .is_some()
            );
            assert!(scene.holds(1) && scene.front_mm(0) < 86_500);
            scene.rebind(0, LEFT, "left").unwrap();
        }
        scene.world.capture_snapshot().unwrap();
    }
}

#[test]
fn a_snapshot_whose_claims_do_not_cover_the_head_is_refused() {
    let cars = [
        (RIGHT, 0, STOP_MM, 0),
        (RIGHT, 0, STOP_MM - CAR_MM - 3_000, 0),
    ];
    let mut scene = bench(chain(true, 6.5), 100, 1, &cars);
    assert!(
        scene
            .until(20_000, |scene| scene.holds(0) && scene.holds(1))
            .is_some()
    );
    let snapshot = scene.world.capture_snapshot().unwrap();
    let to_left = |cars: &[usize]| {
        let mut snapshot = snapshot.clone();
        for &car in cars {
            let id = snapshot.vehicles[car].snapshot_route_id;
            let row = snapshot
                .routes
                .iter_mut()
                .find(|row| row.snapshot_route_id == id)
                .unwrap();
            let edges = LEFT.iter().map(|key| {
                derive_canonical_stable_id_v1(EntityKind::LaneEdge, NAMESPACE, key).unwrap()
            });
            row.edges = edges.collect();
        }
        snapshot
    };
    assert_eq!(
        reload(&scene, &to_left(&[0])).err(),
        Some(SnapshotRestoreError::InvalidConflictPlatoon)
    );
    // 后车驶入同一分支，或只有后车驶入这条分支时，声明都已覆盖。
    for cars in [&[][..], &[0, 1], &[1]] {
        let mut restored = reload(&scene, &to_left(cars)).unwrap();
        for _ in 0..100 {
            restored.step();
        }
    }
}

#[test]
fn a_snapshot_whose_claims_overlap_a_gap_is_refused() {
    // S 的间距段在汇入后的出口上占 1 m；来车的授权终点在汇入点前 0.5 m 或汇入点后 0.9 m。
    for (side_m, valid) in [(10.0, true), (15.0, false), (16.4, false)] {
        let holding = |own, side| {
            let network = Merge {
                own_m: 14.5,
                side_m,
                later_m: None,
                exit_m: 40.0,
                side: true,
            };
            let cars = [(OWN, 0, own, 0), (SIDE, 0, side, 0)];
            let mut scene = bench(network.network(), 100, 1, &cars);
            for _ in 0..10 {
                scene.step();
            }
            assert_eq!(
                [scene.holds(0), scene.holds(1)],
                [own == STOP_MM, side == STOP_MM]
            );
            scene
        };
        let (own, side) = (holding(STOP_MM, 20_000), holding(20_000, STOP_MM));
        let mut joined = side.world.capture_snapshot().unwrap();
        joined.vehicles[0] = own.world.capture_snapshot().unwrap().vehicles[0].clone();
        let restored = reload(&side, &joined);
        assert_eq!(restored.is_ok(), valid, "{side_m}: {:?}", restored.err());
    }
}

/// 目标修订及它与来源修订的语义差异。
pub(in crate::kernel::held_approach::tests) struct Revision {
    target: Arc<SharedNetworkRevision>,
    diff: Vec<u8>,
    binding: crate::SemanticDiffOriginBinding,
}

impl Revision {
    /// 目标修订中各车型的叠放间距，步长 100 ms。
    pub(in crate::kernel::held_approach::tests) fn stack_gaps_mm(&self) -> Vec<u32> {
        let scene = Scene::install(Arc::clone(&self.target), (), 100, 1);
        scene.world.state.binding.stack_gaps_mm.to_vec()
    }
}

pub(in crate::kernel::held_approach::tests) fn revise(
    base: Network,
    target: Network,
    cars: &[Run],
) -> (Bench, Revision) {
    let (base, target, diff, binding) =
        compile_conflict_modules("held-approach.lfre", module(base), module(target));
    let mut scene = Scene::install(base, (), 100, 1);
    for &car in cars {
        scene.place(car);
    }
    (
        scene,
        Revision {
            target,
            diff,
            binding,
        },
    )
}

impl Bench {
    pub(in crate::kernel::held_approach::tests) fn prepare(
        &mut self,
        revision: &Revision,
    ) -> Result<crate::CutoverTransaction<'static>, CutoverError> {
        self.prepare_within(revision, &CutoverTransactionLimits::default())
    }

    pub(in crate::kernel::held_approach::tests) fn prepare_within(
        &mut self,
        revision: &Revision,
        limits: &CutoverTransactionLimits,
    ) -> Result<crate::CutoverTransaction<'static>, CutoverError> {
        let origin = *revision.target.canonical_origin();
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*self.world.revision().canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(origin),
            Some(revision.binding),
            MigrationPolicyKind::CrossRevisionDirect,
            self.world.world_binding(),
        );
        self.world.prepare_cross_revision_cutover(
            Arc::clone(&revision.target),
            crate::admin::cutover::tests::transaction_tests::source_for(
                origin,
                "fixture://cross-edge-gap-target",
            ),
            &descriptor,
            &revision.diff,
            &CutoverPreflightLimits::new(1_048_576),
            limits,
        )
    }

    /// 切换被拒绝时世界不变；`released` 成立后同一切换成功。
    fn refused_until(&mut self, revision: &Revision, released: impl Fn(&Self) -> bool) {
        let before = self.world.capture_snapshot().unwrap();
        assert_eq!(
            self.prepare(revision).err(),
            Some(CutoverError::ConflictRevalidationFailed)
        );
        assert_eq!(self.world.capture_snapshot().unwrap(), before);
        assert!(self.until(20_000, |scene| released(scene)).is_some());
        let transaction = self.prepare(revision).unwrap();
        let _ = transaction.commit(&mut self.world).unwrap();
        assert!(self.finishes());
    }
}

fn single(own_m: f64, side: bool) -> Network {
    Merge {
        own_m,
        side_m: 16.4,
        later_m: None,
        exit_m: 40.0,
        side,
    }
    .network()
}

#[test]
fn a_revision_that_changes_the_claimed_gap_waits_for_the_release() {
    let cars = [(OWN, 0, STOP_MM, 0)];
    for (base, target) in [(false, true), (true, false)] {
        let (mut scene, revision) = revise(single(14.5, base), single(14.5, target), &cars);
        assert!(scene.until(10_000, |scene| scene.holds(0)).is_some());
        scene.refused_until(&revision, |scene| !scene.holds(0));

        // 间距止于出口之前，增减来路不改变声明。
        let (mut scene, revision) = revise(single(10.0, base), single(10.0, target), &cars);
        assert!(scene.until(10_000, |scene| scene.holds(0)).is_some());
        let claims = scene.claims(0).len();
        let transaction = scene.prepare(&revision).unwrap();
        let _ = transaction.commit(&mut scene.world).unwrap();
        assert!(scene.holds(0));
        assert_eq!(scene.claims(0).len(), claims);
        assert!(scene.finishes());
    }
}

#[test]
fn a_reservation_granted_during_a_cutover_is_checked_too() {
    let cars = [(OWN, 0, STOP_MM, 0)];
    for (own_m, allowed) in [(14.5, false), (10.0, true)] {
        let (mut scene, revision) = revise(single(own_m, false), single(own_m, true), &cars);
        assert!(!scene.holds(0));
        let mut transaction = scene.prepare(&revision).unwrap();
        while !scene.holds(0) {
            scene.step();
        }
        match transaction.pump(&mut scene.world) {
            Ok(pump) => {
                assert!(allowed && pump.caught_up, "{own_m}");
                let _ = transaction.commit(&mut scene.world).unwrap();
                assert!(scene.holds(0));
            }
            Err(error) => {
                assert!(!allowed, "{own_m}: {error:?}");
                assert_eq!(error, CutoverError::ConflictRevalidationFailed);
                assert!(scene.holds(0));
            }
        }
        assert!(scene.finishes());
    }
}

#[test]
fn a_revision_that_uncovers_the_gap_of_the_head_waits_for_the_follower() {
    let cars = [
        (LEFT, 0, STOP_MM, 0),
        (RIGHT, 0, STOP_MM - CAR_MM - 3_000, 0),
    ];
    let (mut scene, revision) = revise(chain(false, 6.5), chain(true, 6.5), &cars);
    assert!(
        scene
            .until(20_000, |scene| scene.holds(0) && scene.holds(1))
            .is_some()
    );
    scene.refused_until(&revision, |scene| !scene.holds(1));
}

#[test]
fn a_vehicle_from_the_other_approach_counts_from_the_merge() {
    // 链首须到达 14.5 m，间距 3 m；后车间距 2 m，链首前移到 21 m 就够它清空。汇入点在 20 m，来车的车头
    // 在 21.5 m，车尾还在它自己的来路上，不占用链首的路线。
    let mut network = Merge {
        own_m: 10.0,
        side_m: 6.4,
        later_m: None,
        exit_m: 40.0,
        side: true,
    }
    .network();
    network.profiles = with_gaps(&[2.0, 3.0]);
    let cars = [
        (OWN, 1, STOP_MM, 0),
        (OWN, 0, STOP_MM - CAR_MM - MIN_GAP_MM, 0),
    ];
    let mut scene = bench(network, 100, 1, &cars);
    let both = |scene: &mut Bench| scene.holds(0) && scene.holds(1);
    assert!(scene.until(20_000, both).is_some());
    scene.place((SIDE, 0, EXIT_MM + 1_500, 0));
    let snapshot = scene.world.capture_snapshot().unwrap();
    let restored = reload(&scene, &snapshot);
    assert!(restored.is_ok(), "{:?}", restored.err());
    // 来车是直接放入的，链首可能须急停，只核对都能走完。
    let finishes = (0..1_000).any(|_| {
        scene.step();
        scene.all_completed()
    });
    assert!(finishes);
}
