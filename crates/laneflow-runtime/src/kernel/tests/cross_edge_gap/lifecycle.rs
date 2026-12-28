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
    profiles: Vec<Profile>,
    target: Arc<SharedNetworkRevision>,
    diff: Vec<u8>,
    binding: crate::SemanticDiffOriginBinding,
}

impl Revision {
    /// 目标修订中各车型的叠放间距，步长 100 ms。
    pub(in crate::kernel::held_approach::tests) fn stack_gaps_mm(&self) -> Vec<u32> {
        let scene = Scene::install_profiles(Arc::clone(&self.target), (), 100, 1, &self.profiles);
        scene.world.state.binding.stack_gaps_mm.to_vec()
    }
}

pub(in crate::kernel::held_approach::tests) fn revise(
    base: Network,
    target: Network,
    cars: &[Run],
) -> (Bench, Revision) {
    let profiles = base.profiles.clone();
    let (base, target, diff, binding) =
        compile_conflict_modules("held-approach.lfre", module(base), module(target));
    let mut scene = Scene::install_profiles(base, (), 100, 1, &profiles);
    for &car in cars {
        scene.place(car);
    }
    (
        scene,
        Revision {
            profiles,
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

// P 与 Q 共用内部边和出口，前缀边不属于任一机动。
const PREFIXED_P: Route = &["before", "entry-p", "shared", "exit"];
const P: Route = &["entry-p", "shared", "exit"];
const Q: Route = &["entry-q", "shared", "exit"];

fn shared_exit(width_mm: u32) -> Network {
    let mut p = path("p-path", P, &[]);
    p.width_mm = Some(width_mm);
    Network {
        roads: vec![
            ("before", -40., -20.),
            ("entry-p", -20., 0.),
            ("entry-q", -20., 0.),
            ("exit", 10., 90.),
        ],
        links: vec![("before", "entry-p")],
        turns: vec![("shared", 0., 10.)],
        paths: vec![p, path("q-path", Q, &[])],
        streams: Vec::new(),
        gap_ms: (8000, 500),
        profiles: vec![Profile {
            width_m: 2.55,
            ..CAR
        }],
        parking: vec![("exit", 65.)],
        curves: Vec::new(),
    }
}

fn shared_exit_scene(rear_from_exit: i32, width_mm: u32) -> (Bench, Revision) {
    let front = (50_000 + 4_500 + rear_from_exit) as u32;
    let (mut scene, revision) = revise(
        shared_exit(2550),
        shared_exit(width_mm),
        &[(PREFIXED_P, 0, front, 0)],
    );
    scene.reserve(0, PREFIXED_P, "exit");
    (scene, revision)
}

fn trim_or_change(scene: &mut Bench, route: Route) -> Result<(), ParkingError> {
    change_on(scene, route, 2)
}

fn change_on(scene: &mut Bench, route: Route, cursor: u32) -> Result<(), ParkingError> {
    let (input, _) = scene.input_on(route, 0, 1, 0);
    let (new_entry_anchor, _) = scene.entry(route, "exit");
    let new_entry_route_occurrence = route.iter().rposition(|key| *key == "exit").unwrap() as u32;
    let before = scene.world.capture_snapshot().unwrap();
    let result = scene.world.rebind_parking_route(
        scene.cars[0].vehicle,
        RebindParkingTarget::VirtualPool {
            facility: FACILITY,
            new_route: input.route(),
            new_current_route_occurrence: cursor,
            new_entry_anchor,
            new_entry_route_occurrence,
        },
    );
    if result.is_err() {
        assert_eq!(scene.world.capture_snapshot().unwrap(), before);
    }
    result.map(|_| ())
}

#[test]
fn shared_exit_retains_the_actual_path_through_prefix_trimming_and_cold_restore() {
    let (mut scene, revision) = shared_exit_scene(-1, 2100);
    assert!(matches!(
        trim_or_change(&mut scene, Q),
        Err(ParkingError::VehicleDesign(
            crate::VehicleDesignError::ChangedOccurrence(_)
        ))
    ));
    trim_or_change(&mut scene, P).unwrap();
    let before = scene.world.capture_snapshot().unwrap();
    let restored = reload(&scene, &before).unwrap();
    for mut state in [scene, restored] {
        let error = state.prepare(&revision).err().unwrap();
        assert!(
            matches!(
                error,
                CutoverError::VehicleDesign {
                    vehicle: 0,
                    source: crate::VehicleDesignError::Outside {
                        target: crate::VehicleDesignTarget::Path {
                            entry: 0,
                            exit: 2,
                            ..
                        },
                        violation: laneflow_static_contract::DimensionError {
                            actual_mm: 2550,
                            bound_mm: 2100,
                            ..
                        }
                    }
                }
            ),
            "{error:?}"
        );
        assert_eq!(state.world.capture_snapshot().unwrap(), before);
    }
}

#[test]
fn shared_exit_rebind_after_clearance_matches_direct_delta_and_quiescent_cutover() {
    let mut reference = None;
    for mode in 0..3 {
        let (mut scene, revision) = shared_exit_scene(0, 2100);
        let prepared = if mode == 0 {
            None
        } else {
            Some(scene.prepare(&revision).unwrap())
        };
        trim_or_change(&mut scene, Q).unwrap();
        let mut transaction = prepared.unwrap_or_else(|| scene.prepare(&revision).unwrap());
        if mode == 1 {
            let _ = transaction.pump(&mut scene.world).unwrap();
        }
        let _ = transaction.commit(&mut scene.world).unwrap();
        let snapshot = scene.world.capture_snapshot().unwrap();
        let mut restored = reload(&scene, &snapshot).unwrap();
        let digest = crate::deterministic_state_digest(&snapshot).unwrap();
        assert_eq!(*reference.get_or_insert(digest), digest);
        for _ in 0..300 {
            scene.step();
            restored.step();
            let a = scene.world.capture_snapshot().unwrap();
            let b = restored.world.capture_snapshot().unwrap();
            assert_eq!(
                crate::deterministic_state_digest(&a).unwrap(),
                crate::deterministic_state_digest(&b).unwrap()
            );
            let target = crate::ParkingTarget::VirtualPool(FACILITY);
            if scene.world.parking_arrived(scene.cars[0].vehicle, target) {
                for world in [&mut scene.world, &mut restored.world] {
                    let vehicle = world.live_vehicles()[0];
                    assert!(world.parking_arrived(vehicle, target));
                    world.park_vehicle(vehicle, target).unwrap();
                }
                assert_eq!(
                    scene.world.capture_snapshot().unwrap(),
                    restored.world.capture_snapshot().unwrap()
                );
                break;
            }
        }
        assert_eq!(
            scene.world.vehicle(scene.cars[0].vehicle).unwrap().status(),
            crate::VehicleStatus::Parked
        );
    }
}

#[test]
fn parked_and_completed_keep_their_route_constraints_without_road_occupancy() {
    for width in [2549, 2550, 2551] {
        // 取等也要跨修订，故从稍宽的源路网收紧到车宽。
        let base_width = if width == 2550 { 2551 } else { 2550 };
        let (base, target, diff, binding) = compile_conflict_modules(
            "held-approach.lfre",
            module_for_width(shared_exit(base_width), Some(base_width)),
            module_for_width(shared_exit(width), Some(width)),
        );
        let revision = Revision {
            profiles: shared_exit(2550).profiles,
            target,
            diff,
            binding,
        };
        let park = |scene: &mut Bench| {
            let (input, _) = scene.input_on(P, 0, 1, 0);
            let before = scene.world.capture_snapshot().unwrap();
            let result = scene.world.spawn_parked_vehicle(
                crate::ParkedVehicleSpawnInput::new(input.profile(), input.route(), 0, 0),
                crate::ParkingTarget::VirtualPool(FACILITY),
            );
            if result.is_err() {
                assert_eq!(scene.world.capture_snapshot().unwrap(), before);
            }
            result
        };
        let mut direct =
            Scene::install_profiles(Arc::clone(&revision.target), (), 100, 1, &revision.profiles);
        let result = park(&mut direct);
        if width < 2550 {
            assert!(matches!(
                result,
                Err(ParkingError::VehicleDesign(
                    crate::VehicleDesignError::Outside { .. }
                ))
            ));
        } else {
            result.unwrap();
        }
        for parked in [true, false] {
            let mut scene =
                Scene::install_profiles(Arc::clone(&base), (), 100, 1, &revision.profiles);
            let vehicle = if parked {
                park(&mut scene).unwrap().vehicle
            } else {
                scene.place((P, 0, 108_000, 0));
                assert!(scene.finishes());
                scene.cars[0].vehicle
            };
            let before = scene.world.capture_snapshot().unwrap();
            let profile = &scene.world.profiles().profile_set().profiles()[0];
            assert_eq!(
                before.used_profiles(),
                &[(profile.id(), profile.content_digest())]
            );
            scene.world.despawn_vehicle(vehicle).unwrap();
            assert!(
                scene
                    .world
                    .capture_snapshot()
                    .unwrap()
                    .used_profiles()
                    .is_empty()
            );
            let mut cold = reload(&scene, &before).unwrap();
            let transaction = cold.prepare(&revision);
            if width < 2550 {
                let error = transaction.err().unwrap();
                let CutoverError::VehicleDesign {
                    source:
                        crate::VehicleDesignError::Outside {
                            target: crate::VehicleDesignTarget::Edge { index, .. },
                            ..
                        },
                    ..
                } = error
                else {
                    panic!("{error:?}");
                };
                assert_eq!(index, if parked { 0 } else { 2 });
                assert_eq!(cold.world.capture_snapshot().unwrap(), before);
            } else {
                let _ = transaction.unwrap().commit(&mut cold.world).unwrap();
                let saved = cold.world.capture_snapshot().unwrap();
                let mut restored = reload(&cold, &saved).unwrap();
                cold.step();
                restored.step();
                assert_eq!(
                    cold.world.capture_snapshot().unwrap(),
                    restored.world.capture_snapshot().unwrap()
                );
            }
        }
    }
}

#[test]
fn a_shared_internal_edge_and_an_earlier_cycle_do_not_prove_occurrence_identity() {
    // 车身完整落在共用内部边上，或车头恰到出口，均仍有同一次机动。
    for delta in [-10_000, -4_500] {
        let (mut scene, _) = shared_exit_scene(delta, 2100);
        assert!(matches!(
            change_on(&mut scene, Q, 1),
            Err(ParkingError::VehicleDesign(
                crate::VehicleDesignError::ChangedOccurrence(_)
            ))
        ));
        change_on(&mut scene, P, 1).unwrap();
    }

    // 仍然含有 P 的循环路线，最后一次经过却从 Q 而来。
    let mut network = shared_exit(2550);
    network.roads.retain(|(key, _, _)| *key != "before");
    network.links = vec![("exit", "entry-q")];
    let lap_m = 110.0;
    let ring = Curve {
        pivot: -20.0,
        origin: [0., 0.],
        heading: 0.,
        arcs: vec![(lap_m, lap_m / std::f64::consts::TAU)],
    };
    network.curves = ["entry-p", "entry-q", "shared", "exit"]
        .map(|key| (key, ring.clone()))
        .to_vec();
    let mut scene = Scene::install_profiles(
        compile_module(module(network)),
        (),
        100,
        1,
        &shared_exit(2550).profiles,
    );
    // 以实测的出口起点为基准，曲线长度不依赖名义里程。
    let (input, stations) = scene.input_on(P, 0, 1, 0);
    let vehicle = scene
        .world
        .spawn_vehicle(VehicleSpawnInput::new(
            input.profile(),
            input.route(),
            2,
            4_499,
            0,
        ))
        .unwrap();
    scene.cars.push(Placed { vehicle, stations });
    scene.reserve(0, P, "exit");
    const PQ: Route = &["entry-p", "shared", "exit", "entry-q", "shared", "exit"];
    assert!(matches!(
        change_on(&mut scene, PQ, 5),
        Err(ParkingError::VehicleDesign(
            crate::VehicleDesignError::ChangedOccurrence(_)
        ))
    ));
}

#[test]
fn prefix_trim_during_catch_up_preserves_the_occupied_path_and_continuation() {
    let mut reference = None;
    for mode in 0..3 {
        let (base, target, diff, binding) = compile_conflict_modules(
            "held-approach.lfre",
            module(shared_exit(2550)),
            module_for_width(shared_exit(2550), Some(2551)),
        );
        let revision = Revision {
            profiles: shared_exit(2550).profiles,
            target,
            diff,
            binding,
        };
        let mut scene = Scene::install_profiles(base, (), 100, 1, &revision.profiles);
        scene.place((PREFIXED_P, 0, 54_499, 0));
        scene.reserve(0, PREFIXED_P, "exit");
        let prepared = (mode != 0).then(|| scene.prepare(&revision).unwrap());
        trim_or_change(&mut scene, P).unwrap();
        let mut tx = prepared.unwrap_or_else(|| scene.prepare(&revision).unwrap());
        if mode == 1 {
            let _ = tx.pump(&mut scene.world).unwrap();
        }
        let _ = tx.commit(&mut scene.world).unwrap();
        let snapshot = scene.world.capture_snapshot().unwrap();
        let mut cold = reload(&scene, &snapshot).unwrap();
        let digest = crate::deterministic_state_digest(&snapshot).unwrap();
        assert_eq!(*reference.get_or_insert(digest), digest);
        for _ in 0..30 {
            cold.step();
            scene.step();
            assert_eq!(
                cold.world.capture_snapshot().unwrap(),
                scene.world.capture_snapshot().unwrap()
            );
        }
    }
}

#[test]
fn shared_exit_holds_the_approach_until_the_conflict_reservation_is_released() {
    let mut network = shared_exit(2550);
    for path in &mut network.paths {
        path.gates = &[0];
    }
    network.streams = vec![
        stream("p", "p-path", "joint", ((1, 2.), (2, 5.)), &[]),
        stream("q", "q-path", "joint", ((1, 2.), (2, 5.)), &["p"]),
    ];
    let mut scene = Scene::install_profiles(
        compile_module(module(network)),
        (),
        100,
        1,
        &shared_exit(2550).profiles,
    );
    scene.place((P, 0, 20_000, 0));
    scene.reserve(0, P, "exit");
    assert!(scene.until(20_000, |s| s.front_mm(0) >= 34_500).is_some());
    assert!(scene.holds(0));
    // 从合法在途快照取整到出口边车尾零点，保留仍延至出口后 5 m 的冲突预约。
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    assert_eq!(snapshot.vehicles[0].route_edge_index, 2);
    snapshot.vehicles[0].progress_mm = 4500;
    snapshot.vehicles[0].carry_um = 0;
    let mut cold = reload(&scene, &snapshot).unwrap();
    cold.cars.push(Placed {
        vehicle: cold.world.live_vehicles()[0],
        stations: scene.cars[0].stations.clone(),
    });
    assert_eq!(cold.front_mm(0), 34_500);
    assert!(cold.holds(0));
    assert!(matches!(
        trim_or_change(&mut cold, Q),
        Err(ParkingError::VehicleDesign(
            crate::VehicleDesignError::ChangedOccurrence(crate::VehicleDesignTarget::Path {
                entry: 0,
                exit: 2,
                ..
            })
        ))
    ));
    assert!(cold.holds(0));
    assert!(cold.until(10_000, |s| !s.holds(0)).is_some());
    trim_or_change(&mut cold, Q).unwrap();
    let _ = reload(&cold, &cold.world.capture_snapshot().unwrap()).unwrap();
}

#[test]
fn stopped_before_a_gate_can_change_path_to_the_same_parking_entry() {
    const OTHER: Route = &["entry-p", "other", "exit"];
    for direct in [false, true] {
        let mut network = shared_exit(2550);
        network.paths = vec![path("p-path", P, &[0]), path("q-path", OTHER, &[0])];
        if direct {
            network.turns.clear();
            for key in ["shared", "other"] {
                network.roads.push((key, 0., 10.));
                network.links.extend([("entry-p", key), (key, "exit")]);
            }
            network.paths[0].edges = &["entry-p", "shared"];
            network.paths[1].edges = &["entry-p", "other"];
        } else {
            network.turns.push(("other", 0., 10.));
        }
        let revision = compile_module(module(network));
        for front in [19_999, 20_000, 20_001] {
            let mut scene = Scene::install_profiles(
                Arc::clone(&revision),
                (),
                100,
                1,
                &shared_exit(2550).profiles,
            );
            scene.place((P, 0, front, 0));
            scene.reserve(0, P, "exit");
            assert!(!scene.holds(0));
            let result = scene.rebind(0, OTHER, "exit");
            if front <= 20_000 {
                result.unwrap();
            } else {
                // rebind_on 同时核对被拒时整个快照不变。
                assert_eq!(result, Err(ParkingError::RebindCurrentOccurrenceMismatch));
            }
            let _ = reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
        }
    }
}

#[test]
fn entry_end_and_first_internal_zero_retain_the_same_occurrence() {
    const B: Route = &["entry-p", "shared", "other"];
    for gated in [false, true] {
        let mut network = shared_exit(2550);
        network.roads.push(("other", 10., 90.));
        network.paths[1] = path("q-path", B, &[]);
        if gated {
            for path in &mut network.paths {
                path.gates = &[0];
            }
        }
        network.curves.push(("other", Curve::turn(10., 10.)));
        network.parking.push(("other", 65.));
        let revision = compile_module(module(network));
        for (i, progress, allowed) in [
            (0, 19_999, true),
            (0, 20_000, gated),
            (1, 0, false),
            (1, 1, false),
        ] {
            let mut scene = Scene::install_profiles(
                Arc::clone(&revision),
                (),
                100,
                1,
                &shared_exit(2550).profiles,
            );
            let (input, stations) = scene.input_on(P, 0, 1, 0);
            let vehicle = scene
                .world
                .spawn_vehicle(VehicleSpawnInput::new(
                    input.profile(),
                    input.route(),
                    i,
                    progress,
                    0,
                ))
                .unwrap();
            scene.cars.push(Placed { vehicle, stations });
            scene.reserve(0, P, "exit");
            let result = scene.rebind(0, B, "other");
            if allowed {
                result.unwrap()
            } else {
                assert!(matches!(
                    result,
                    Err(ParkingError::VehicleDesign(
                        crate::VehicleDesignError::ChangedOccurrence(
                            crate::VehicleDesignTarget::Path {
                                entry: 0,
                                exit: 2,
                                ..
                            }
                        )
                    ))
                ));
            }
            let _ = reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
        }
    }
}

// LFPS 中的闲置车型也必须在目标修订中解析。纯祖先没有对应车型，策略仍要给出明确的逐门决定。
#[test]
fn a_missing_idle_class_rejects_cutover_without_changing_the_world() {
    use laneflow_static_contract::{ManeuverGateOrdinal, RightOfWayPolicySetOrdinal};
    let street = || {
        Merge {
            own_m: 10.,
            side_m: 16.4,
            later_m: None,
            exit_m: 60.,
            side: false,
        }
        .network()
    };
    let (road, target, diff, binding) = compile_conflict_modules(
        "held-approach.lfre",
        module_with_classes(street(), None, &[], true),
        module(street()),
    );
    let policy = road
        .policy()
        .policy(RightOfWayPolicySetOrdinal::from_raw(0))
        .unwrap();
    assert_eq!(
        policy.gate_classes(ManeuverGateOrdinal::from_raw(0)).len(),
        3
    );
    let mut scene = Scene::install_set(
        road,
        (),
        100,
        1,
        laneflow_synth_generator::test_profiles::compile(
            NAMESPACE,
            &[
                laneflow_synth_generator::test_profiles::car("car", "road-user"),
                laneflow_synth_generator::test_profiles::car("idle", "idle-class"),
            ],
        ),
    );
    let revision = Revision {
        profiles: vec![CAR],
        target,
        diff,
        binding,
    };
    let saved = scene.world.capture_snapshot().unwrap();
    let events = scene.world.latest_transition_events().to_vec();
    assert!(matches!(
        scene.prepare(&revision),
        Err(CutoverError::Profiles(
            laneflow_static_network::ProfileClassError::UnknownClass { .. }
        ))
    ));
    assert_eq!(saved, scene.world.capture_snapshot().unwrap());
    assert_eq!(events, scene.world.latest_transition_events());
}
