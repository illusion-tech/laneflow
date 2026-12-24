use super::*;
use crate::{
    DownstreamRoutePoint, ParkingBinding, RebindParkingTarget, deterministic_state_digest,
};

fn module(target: bool) -> lfre::RoadEditingSourceModule {
    conflict_cutover_module_with(false, false, false, false, |module| {
        add_conflict_cutover_test_approach(
            module,
            "prefix",
            conflict_cutover_test_line((-26., 0.), (-13., 0.)),
            vec![lfre::LaneEdgeReference::local("entry").unwrap()],
        );
        if target {
            add_conflict_cutover_test_approach(
                module,
                "unrelated",
                conflict_cutover_test_line((40., 0.), (53., 0.)),
                vec![],
            );
        }
        module
            .add_declaration(lfre::RoadEditingDeclaration::ParkingFacility(
                lfre::ParkingFacilityInput::try_new("parking").unwrap(),
            ))
            .unwrap();
        let anchor = || {
            lfre::ParkingLaneAnchor::try_new(lfre::LaneEdgeReference::local("exit").unwrap(), 12.)
                .unwrap()
        };
        module
            .add_declaration(lfre::RoadEditingDeclaration::ParkingSpace(
                lfre::ParkingSpaceInput::try_new(
                    "space",
                    anchor(),
                    anchor(),
                    lfre::ParkingSpaceGeometry::try_new(1.5, 0., 5., 2.5).unwrap(),
                )
                .unwrap()
                .with_parking_facility(lfre::ParkingFacilityReference::local("parking").unwrap()),
            ))
            .unwrap();
    })
}

fn edge(revision: &SharedNetworkRevision, key: &str) -> LaneEdgeOrdinal {
    let id = laneflow_compiler::derive_canonical_stable_id_v1(
        EntityKind::LaneEdge,
        "city/runtime-live-conflict-cutover",
        key,
    )
    .unwrap();
    revision
        .identity()
        .ordinal(LaneEdgeId::from_untyped(id))
        .unwrap()
}

// 直接读取已提交的物理区间。已知路口出口在内部边 8 m 处，小客车长 4.5 m。
fn check_owner(
    world: &TrafficWorld,
    vehicle: VehicleHandle,
    route: RouteHandle,
    gate: u32,
    acquired: u64,
) {
    let state = world.vehicle(vehicle).unwrap();
    assert_eq!((state.route(), state.route_edge_index()), (route, gate + 1));
    let Some(ParkingBinding::Reserved(parking)) = world.parking_binding(vehicle) else {
        panic!("parking reservation missing")
    };
    assert_eq!(
        parking.target(),
        ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0))
    );
    assert_eq!(
        (parking.route(), parking.entry_route_occurrence()),
        (route, gate + 2)
    );
    let mut index = vec![None; world.config().vehicle_capacity() as usize];
    let view = world
        .state
        .conflict_read()
        .persistence_view(&mut index)
        .unwrap();
    let authority = view.authority(vehicle).unwrap();
    let held = authority.reservation;
    assert_eq!(
        (held.owner(), held.downstream_owner(), held.acquired_tick()),
        (vehicle, vehicle, acquired)
    );
    assert_eq!((held.route(), held.admission_gate_hop()), (route, gate));
    assert_eq!(
        held.downstream_target(),
        DownstreamRoutePoint::new(gate + 1, 12_500, 0).unwrap()
    );
    let claims: Vec<_> = authority
        .downstream_claims()
        .map(|claim| {
            let i = claim.interval;
            (
                i.edge(),
                i.start_mm(),
                i.end_mm(),
                claim.follower_min_gap_mm,
            )
        })
        .collect();
    assert_eq!(
        claims,
        [(edge(&world.revision(), "internal"), 0, 12_500, 2_000)]
    );
}

#[test]
fn prepared_cutover_replays_parking_prefix_trim_with_live_conflict_owner() {
    let (base, target, diff, binding) = compile_conflict_modules(
        "runtime-live-conflict-cutover.lfre",
        module(false),
        module(true),
    );
    let mut world = install_conflict_revision(base.clone());
    let edges = ["prefix", "entry", "internal", "exit"].map(|k| edge(&base, k));
    let old = world
        .register_route(RouteRegisterInput::new(edges.to_vec()))
        .unwrap();
    let new = world
        .register_route(RouteRegisterInput::new(edges[1..].to_vec()))
        .unwrap();
    let car = world
        .spawn_vehicle(VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            old,
            0,
            5_000,
            0,
        ))
        .unwrap();
    let space = ParkingSpaceOrdinal::from_raw(0);
    world
        .reserve_parking(
            car,
            ReserveParkingTarget::ExplicitSpace {
                space,
                entry_route_occurrence: 3,
            },
        )
        .unwrap();
    for _ in 0..200 {
        world.step(TickInput::new(100)).unwrap();
        let state = world.vehicle(car).unwrap();
        if state.route_edge_index() == 2 && state.progress_mm() >= 4_500 {
            break;
        }
    }
    let acquired = world
        .conflict_reservation(car)
        .expect("source crossed the gate")
        .acquired_tick();
    check_owner(&world, car, old, 1, acquired);
    let target_origin = *target.canonical_origin();
    let target_source = source_for(target_origin, "fixture://parking-rebind-target");
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
        LfcaOriginBinding::from_canonical_origin(target_origin),
        Some(binding),
        MigrationPolicyKind::CrossRevisionDirect,
        world.world_binding(),
    );
    let mut tx = world
        .prepare_cross_revision_cutover(
            target,
            target_source.clone(),
            &descriptor,
            &diff,
            &CutoverPreflightLimits::new(1_048_576),
            &CutoverTransactionLimits::default(),
        )
        .unwrap();
    let cursor = world.command_cursor();
    world
        .rebind_parking_route(
            car,
            RebindParkingTarget::ExplicitSpace {
                space,
                new_route: new,
                new_current_route_occurrence: 1,
                new_entry_route_occurrence: 2,
            },
        )
        .unwrap();
    check_owner(&world, car, new, 0, acquired);
    assert_eq!(world.command_cursor(), cursor + 1);
    let pump = tx.pump(&mut world).unwrap();
    assert!(pump.caught_up);
    assert_eq!(pump.applied_records, 1);

    // 目标只增加一条无关道路；静默点快照中的稳定身份、停车与冲突状态均可原样投影。
    // 晋升另发布一次切换事件。期望值的构造只读取源世界及已知的目标元数据。
    let mut expected = world.capture_snapshot().unwrap();
    expected.origin = target_origin;
    expected.source = target_source;
    expected.event_cursor += 1;
    let digest = deterministic_state_digest(&expected).unwrap();
    let commit = tx.commit(&mut world).unwrap();
    assert_eq!(commit.events.as_slice().len(), 1);
    assert_eq!(commit.final_command_cursor, cursor + 1);
    check_owner(&world, car, new, 0, acquired);
    assert_eq!(
        world
            .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
            .unwrap(),
        digest
    );
    assert_eq!(world.capture_snapshot().unwrap(), expected);
}
