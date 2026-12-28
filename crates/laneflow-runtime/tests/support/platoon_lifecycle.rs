use super::*;
use crate::three_car_platoon::recover;

fn route(world: &mut TrafficWorld, keys: &[&str]) -> RouteHandle {
    let edges: Vec<_> = keys.iter().map(|k| edge(&world.revision(), k)).collect();
    world
        .register_route(RouteRegisterInput::new(edges))
        .unwrap()
}

fn selector(world: &TrafficWorld, key: &str) -> VirtualEntryAnchorSelector {
    let revision = world.revision();
    let entries = revision
        .traffic()
        .relations()
        .parking_facility(ParkingFacilityOrdinal::from_raw(0))
        .unwrap();
    let index = entries
        .virtual_entries()
        .iter()
        .position(|a| a.lane_edge() == edge(&revision, key))
        .unwrap();
    VirtualEntryAnchorSelector::from_raw(index as u32)
}

fn park_ahead(world: &mut TrafficWorld, car: VehicleHandle) {
    let entry_anchor = selector(world, "continue");
    world
        .reserve_parking(
            car,
            ReserveParkingTarget::VirtualPool {
                facility: ParkingFacilityOrdinal::from_raw(0),
                entry_anchor,
                entry_route_occurrence: 4,
            },
        )
        .unwrap();
}

fn rebound(
    world: &TrafficWorld,
    route: RouteHandle,
    current: u32,
    entry: u32,
    branch: &str,
) -> RebindParkingTarget {
    RebindParkingTarget::VirtualPool {
        facility: ParkingFacilityOrdinal::from_raw(0),
        new_route: route,
        new_current_route_occurrence: current,
        new_entry_route_occurrence: entry,
        new_entry_anchor: selector(world, branch),
    }
}

fn bytes(world: &TrafficWorld) -> Vec<u8> {
    encode_lfrs(&world.capture_snapshot().unwrap())
}

fn rear_endpoint(world: &TrafficWorld) -> (u32, u32) {
    let image = bytes(world);
    let wire = snapshot_wire::size_prefixed_root_as_runtime_snapshot(&image).unwrap();
    let rows = wire.vehicles();
    let bound = rows.get(rows.len() - 1).conflict_reservation().unwrap();
    let end = bound.downstream_end();
    (end.relative_hop_offset(), end.progress_mm())
}

fn published_state(world: &TrafficWorld) -> (Vec<u8>, u64) {
    (bytes(world), world.command_cursor())
}

fn convoy(clearance: f64, size: usize) -> (TrafficWorld, Vec<VehicleHandle>) {
    let revision = compile_road_editing_revision(lifecycle_module(clearance, false));
    convoy_on(revision, size)
}

fn lifecycle_module(clearance: f64, additional_profile: bool) -> lfre::RoadEditingSourceModule {
    conflict_road_editing_module_with_shape_and_speed(
        2,
        false,
        true,
        false,
        13.,
        ConflictPolicyFixture {
            fork_after_exit: true,
            lifecycle_parking: true,
            close_internal_m: 240.,
            include_long_vehicle: additional_profile,
            clearance: Some((2, clearance)),
            ..Default::default()
        },
    )
}

fn convoy_on(
    revision: Arc<SharedNetworkRevision>,
    size: usize,
) -> (TrafficWorld, Vec<VehicleHandle>) {
    let mut world = install_fixture(
        revision,
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 6,
            route_capacity: 6,
            route_edge_occurrence_capacity: 24,
            route_conflict_occurrence_capacity: 8,
            fixed_delta_time_ms: 100,
        })
        .unwrap(),
    )
    .unwrap();
    let path = route(
        &mut world,
        &[
            "prefix",
            "east-entry",
            "east-internal",
            "west-exit",
            "continue",
        ],
    );
    let profile = conflict_profile(&world.revision(), "car");
    let mut cars = Vec::new();
    for tick in 0..550 {
        if cars.len() < size && tick % 35 == 0 {
            let car = world
                .spawn_vehicle(VehicleSpawnInput::new(profile, path, 1, 0, 0))
                .unwrap();
            cars.push(car);
        }
        step(&mut world);
        if cars.len() == size
            && cars
                .iter()
                .all(|v| world.conflict_reservation(*v).is_some())
        {
            return (world, cars);
        }
    }
    panic!("all platoon members must acquire before the first release");
}

#[test]
fn rear_authority_after_leader_clearance_or_removal_survives_trim_and_cold_commands() {
    for remove in [false, true] {
        let (mut world, cars) = convoy(5., 2);
        let (front, rear) = (cars[0], cars[1]);
        let held = world.conflict_reservation(rear).unwrap();
        let trim = route(
            &mut world,
            &["east-entry", "east-internal", "west-exit", "continue"],
        );
        let missing_gate = route(&mut world, &["west-exit", "continue"]);
        let fork = route(
            &mut world,
            &[
                "prefix",
                "east-entry",
                "east-internal",
                "west-exit",
                "branch",
            ],
        );
        park_ahead(&mut world, rear);
        if remove {
            assert!(
                world
                    .despawn_vehicle(front)
                    .unwrap()
                    .conflict_release
                    .is_some()
            );
        } else {
            for _ in 0..550 {
                step(&mut world);
                if world.conflict_reservation(front).is_none() {
                    break;
                }
            }
        }
        assert!(world.conflict_reservation(front).is_none());
        assert_eq!(world.conflict_reservation(rear), Some(held));
        let mut restored = recover(&world, 4);
        for live in [&mut world, &mut restored] {
            // 冷恢复按发布顺序重建进程内句柄，移除前车后尾车可能占用新槽位。
            let rear = *live.live_vehicles().last().unwrap();
            if !remove {
                let front = live.live_vehicles()[0];
                let pos = live.vehicle(front).unwrap();
                assert_eq!(pos.route_edge_index(), 3);
                assert!((9_500..12_000).contains(&pos.progress_mm()));
                let before = published_state(live);
                let early = ReserveParkingTarget::ExplicitSpace {
                    space: ParkingSpaceOrdinal::from_raw(0),
                    entry_route_occurrence: 3,
                };
                assert_eq!(
                    live.reserve_parking(front, early),
                    Err(ParkingError::ConflictTraversalActive)
                );
                assert_eq!(published_state(live), before);
                park_ahead(live, front);
                let before = published_state(live);
                let change = rebound(live, fork, 3, 4, "branch");
                assert_eq!(
                    live.rebind_parking_route(front, change),
                    Err(ParkingError::ConflictTraversalActive)
                );
                assert_eq!(published_state(live), before);
            }
            // Gate 后内部边 240 m、出口 13 m。两车与 2.006 m 的叠放间距使终点在
            // 出口起点后 16.006 m。
            assert_eq!(rear_endpoint(live), (3, 3_006));
            let old_cursor = live.vehicle(rear).unwrap().route_edge_index();
            let change = rebound(live, trim, old_cursor - 1, 3, "continue");
            live.rebind_parking_route(rear, change).unwrap();
            assert_eq!(rear_endpoint(live), (3, 3_006));
            let mapped = live.conflict_reservation(rear).unwrap();
            assert_eq!(mapped.admission_gate_hop() + 1, held.admission_gate_hop());
            assert_eq!(
                (
                    mapped.owner(),
                    mapped.acquired_tick(),
                    mapped.downstream_claim_count()
                ),
                (rear, held.acquired_tick(), held.downstream_claim_count())
            );
            for _ in 0..550 {
                let pos = live.vehicle(rear).unwrap();
                if pos.route_edge_index() == 2 && pos.progress_mm() >= 4_500 {
                    break;
                }
                step(live);
            }
            assert_eq!(live.conflict_reservation(rear), Some(mapped));
            let before = published_state(live);
            let change = rebound(live, missing_gate, 0, 1, "continue");
            assert!(matches!(
                live.rebind_parking_route(rear, change),
                Err(ParkingError::VehicleDesign(
                    laneflow_runtime::VehicleDesignError::ChangedOccurrence(
                        laneflow_runtime::VehicleDesignTarget::Path {
                            entry: 0,
                            exit: 2,
                            ..
                        }
                    )
                ))
            ));
            assert_eq!(published_state(live), before);
        }
        assert_eq!(bytes(&world), bytes(&restored));
    }
}

#[test]
fn middle_member_can_rebind_downstream_after_fulfilling_the_rears_obligation() {
    let (base, target, diff, binding) =
        compile_conflict_cutover_pair(lifecycle_module(0.5, false), lifecycle_module(0.5, true));
    let (mut world, cars) = convoy_on(base, 3);
    let (middle, rear) = (cars[1], cars[2]);
    let fork = route(
        &mut world,
        &[
            "prefix",
            "east-entry",
            "east-internal",
            "west-exit",
            "branch",
        ],
    );
    park_ahead(&mut world, middle);
    // 中车义务点为清空点后两辆车的车长与末车最小间距之和。
    let gap = world
        .profiles()
        .get(world.vehicle(rear).unwrap().profile())
        .unwrap()
        .min_gap_mm();
    let required = 500 + 9_000 + gap;
    for _ in 0..550 {
        step(&mut world);
        let pos = world.vehicle(middle).unwrap();
        if pos.route_edge_index() == 3 && pos.progress_mm() > required {
            assert!(world.conflict_reservation(middle).is_none());
            let held = world.conflict_reservation(rear).unwrap();
            let change = rebound(&world, fork, 3, 4, "branch");
            world.rebind_parking_route(middle, change).unwrap();
            assert_eq!(world.vehicle(middle).unwrap().route(), fork);
            assert_eq!(world.conflict_reservation(rear), Some(held));
            check_cutovers(&mut world, target.clone(), &diff, binding);
            let mut restored = recover(&world, 4);
            for _ in 0..550 {
                step(&mut world);
                step(&mut restored);
                if world.vehicle(middle).unwrap().route_edge_index() == 4
                    && world.conflict_reservation(rear).is_none()
                {
                    assert_eq!(bytes(&world), bytes(&restored));
                    return;
                }
            }
            break;
        }
    }
    panic!("middle member must take the branch while the rear completes its passage");
}

fn check_cutovers(
    world: &mut TrafficWorld,
    target: Arc<SharedNetworkRevision>,
    diff: &[u8],
    binding: SemanticDiffOriginBinding,
) {
    let expected = world.capture_snapshot().unwrap();
    let end = rear_endpoint(world);
    for cross in [false, true] {
        let base = world.revision();
        let revision = if cross { target.clone() } else { base.clone() };
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(*revision.canonical_origin()),
            cross.then_some(binding),
            if cross {
                MigrationPolicyKind::CrossRevisionDirect
            } else {
                MigrationPolicyKind::SameRevisionRestore
            },
            world.world_binding(),
        );
        let source = published_source(&revision, "fixture://platoon-lifecycle-target");
        let limits = CutoverPreflightLimits::new(16 << 20);
        if cross {
            let commit = world
                .prepare_cross_revision_cutover(
                    revision,
                    source,
                    &descriptor,
                    diff,
                    &limits,
                    &CutoverTransactionLimits::default(),
                )
                .unwrap()
                .commit(world)
                .unwrap();
            assert_eq!(commit.events.as_slice().len(), 1);
        } else {
            assert_eq!(
                world
                    .cutover_same_revision(revision, source, &descriptor, &limits)
                    .unwrap()
                    .as_slice()
                    .len(),
                1
            );
        }
        assert_eq!(
            world.capture_snapshot().unwrap().vehicles(),
            expected.vehicles()
        );
        assert_eq!(
            world.capture_snapshot().unwrap().routes(),
            expected.routes()
        );
        assert_eq!(rear_endpoint(world), end);
        recover(world, 4);
    }
}

#[test]
fn a_platoon_with_individual_parking_survives_revision_cutover_after_member_release() {
    let (base, target, diff, binding) =
        compile_conflict_cutover_pair(lifecycle_module(5., false), lifecycle_module(5., true));
    for remove_middle in [false, true] {
        let (mut world, cars) = convoy_on(base.clone(), 3);
        let rear = cars[2];
        reserve_exit(&mut world, rear, 3);
        if remove_middle {
            world.despawn_vehicle(cars[1]).unwrap();
        } else {
            for _ in 0..550 {
                step(&mut world);
                if world.conflict_reservation(cars[0]).is_none() {
                    break;
                }
            }
            assert!(world.conflict_reservation(cars[0]).is_none());
        }
        assert!(world.conflict_reservation(rear).is_some());
        assert_eq!(rear_endpoint(&world), (3, 9_512));
        check_cutovers(&mut world, target.clone(), &diff, binding);
    }
}

#[test]
fn target_changes_to_platoon_edges_clearance_or_member_parking_reject_prepare_atomically() {
    for (connected, span, clearance, parking) in [
        (true, 241., 5., 12_000),
        (true, 240., 7., 12_000),
        (true, 240., 5., 9_499),
        (false, 240., 5., 12_000),
    ] {
        let changed = conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.,
            ConflictPolicyFixture {
                fork_after_exit: connected,
                lifecycle_parking: true,
                close_internal_m: span,
                clearance: Some((2, clearance)),
                exit_parking_mm: Some(parking),
                ..Default::default()
            },
        );
        let (base, target, diff, binding) =
            compile_conflict_cutover_pair(lifecycle_module(5., false), changed);
        let (mut world, cars) = convoy_on(base.clone(), 3);
        reserve_exit(&mut world, cars[2], 3);
        let before = published_state(&world);
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(*target.canonical_origin()),
            Some(binding),
            MigrationPolicyKind::CrossRevisionDirect,
            world.world_binding(),
        );
        for _ in 0..2 {
            let result = world.prepare_cross_revision_cutover(
                target.clone(),
                published_source(&target, "fixture://changed-platoon-target"),
                &descriptor,
                &diff,
                &CutoverPreflightLimits::new(16 << 20),
                &CutoverTransactionLimits::default(),
            );
            let expected = if connected {
                CutoverError::ConflictRevalidationFailed
            } else {
                CutoverError::RouteRevalidationFailed
            };
            assert_eq!(
                result.err(),
                Some(expected),
                "connected={connected}, span={span}, clearance={clearance}, parking={parking}"
            );
            assert_eq!(published_state(&world), before);
            assert_eq!(world.revision().network_revision(), base.network_revision());
        }
    }
}

#[test]
fn restore_rejects_endpoints_below_clearance_at_a_noncanonical_seam_or_past_the_next_gate() {
    let (mut world, [route, _]) = scene(ConflictPolicyFixture {
        close_internal_m: 240.,
        clearance: Some((1, 180.)),
        next_gate: true,
        ..Default::default()
    });
    let car = spawn(&mut world, route, "car", 12_900, 3_000);
    step(&mut world);
    assert!(world.conflict_reservation(car).is_some());
    let original = bytes(&world);
    let root = snapshot_wire::size_prefixed_root_as_runtime_snapshot(&original).unwrap();
    let row = root.vehicles().get(0).conflict_reservation().unwrap();
    let end = row.downstream_end();
    assert_eq!((end.relative_hop_offset(), end.progress_mm()), (1, 184_500));
    let offset = wire_table_field_offset(
        row._tab,
        snapshot_wire::ConflictReservationBinding::VT_DOWNSTREAM_END,
    );
    for (hop, mm) in [(1_u32, 184_499_u32), (1, 240_000), (2, 1), (3, 0)] {
        let mut image = original.clone();
        image[offset..offset + 4].copy_from_slice(&hop.to_le_bytes());
        image[offset + 4..offset + 8].copy_from_slice(&mm.to_le_bytes());
        let restored = restore_lfrs(
            &image,
            world.revision(),
            world.profiles().profile_set().clone(),
            world.committed_source().clone(),
            world.config(),
            world.execution_config(),
            SnapshotRestoreLimits::new(16 << 20, 4096),
        );
        assert!(
            matches!(
                restored,
                Err(SnapshotRestoreError::InvalidConflictAuthority { .. })
            ),
            "hop={hop}, mm={mm}: {:?}",
            restored.err()
        );
    }
    assert_eq!(bytes(&world), original);
    recover(&world, 4);
}
