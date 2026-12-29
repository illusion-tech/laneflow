use super::*;
use laneflow_runtime::{
    SnapshotDigestLimits, SnapshotRestoreError, SnapshotRestoreLimits, TrafficWorld,
    deterministic_state_digest, encode_lfrs, restore_lfrs,
};

fn joint_module(extra_profile: bool) -> RoadEditingSourceModule {
    use crate::{ConflictPolicyFixture, conflict_road_editing_module_with_shape_and_speed};
    let road = module(400.);
    let junction = conflict_road_editing_module_with_shape_and_speed(
        2,
        false,
        true,
        false,
        13.,
        ConflictPolicyFixture {
            close_internal_m: 240.,
            clearance: Some((1, 180.)),
            include_long_vehicle: extra_profile,
            ..Default::default()
        },
    );
    let limits = CompileProfile::single_network_10k_stable_entities();
    let mut builder = RoadEditingSourceModuleBuilder::new(
        road.header().clone(),
        road.geometry_accuracy_profile(),
        road.geometry_direction_profile(),
        &limits,
    )
    .unwrap();
    for input in [&road, &junction] {
        for alignment in input.road_alignments() {
            builder.add_alignment(alignment.clone()).unwrap();
        }
        for region in input.conflict_zone_regions() {
            builder.add_conflict_zone_region(region.clone()).unwrap();
        }
    }
    for decl in road.declarations().iter().chain(
        junction
            .declarations()
            .iter()
            .filter(|d| !matches!(d, RoadEditingDeclaration::CanonicalFrame(_))),
    ) {
        builder.add_declaration(decl.clone()).unwrap();
    }
    builder.finish().unwrap()
}

fn check_invalid_snapshots(world: &TrafficWorld, bytes: &[u8]) {
    let root = crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(bytes).unwrap();
    assert_eq!(
        (
            root.format_version(),
            root.runtime_state_version(),
            laneflow_runtime::RUNTIME_STATE_DIGEST_VERSION
        ),
        (11, 9, 12)
    );
    let format_slot = crate::wire_table_field_offset(
        root._tab,
        crate::snapshot_wire::RuntimeSnapshot::VT_FORMAT_VERSION,
    );
    let state_slot = crate::wire_table_field_offset(
        root._tab,
        crate::snapshot_wire::RuntimeSnapshot::VT_RUNTIME_STATE_VERSION,
    );
    for (format, state) in [(10_u32, 8_u16), (10, 9), (11, 8), (9, 7), (9, 8), (10, 7)] {
        let mut mixed = bytes.to_vec();
        mixed[format_slot..format_slot + 4].copy_from_slice(&format.to_le_bytes());
        mixed[state_slot..state_slot + 2].copy_from_slice(&state.to_le_bytes());
        let error = restore_lfrs(
            &mixed,
            world.revision(),
            world.profiles().profile_set().clone(),
            world.committed_source().clone(),
            world.config(),
            world.execution_config(),
            SnapshotRestoreLimits::new(16 << 20, 4096),
        )
        .unwrap_err();
        let expected = if format != laneflow_runtime::SNAPSHOT_FORMAT_VERSION {
            SnapshotRestoreError::UnsupportedFormatVersion { actual: format }
        } else {
            SnapshotRestoreError::UnsupportedRuntimeStateVersion { actual: state }
        };
        assert_eq!(error, expected);
    }
    let ordinary = root
        .vehicles()
        .iter()
        .find_map(|v| v.conflict_reservation())
        .unwrap();
    let lateral = root
        .vehicles()
        .iter()
        .find_map(|v| v.handoffs().iter().next())
        .unwrap();
    for damage_lateral in [false, true] {
        let mut damaged = bytes.to_vec();
        let expected = if damage_lateral {
            let offset = crate::wire_table_field_offset(
                lateral._tab,
                crate::snapshot_wire::CommittedHandoff::VT_MOTION,
            );
            let mut motion = *lateral.motion();
            motion.set_rear_travel_um(u64::MAX);
            damaged[offset..offset + motion.0.len()].copy_from_slice(&motion.0);
            SnapshotRestoreError::InvalidHandoffState
        } else {
            let offset = crate::wire_table_field_offset(
                ordinary._tab,
                crate::snapshot_wire::ConflictReservationBinding::VT_DOWNSTREAM_END,
            );
            damaged[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            SnapshotRestoreError::InvalidConflictAuthority {
                snapshot_vehicle_id: 2,
            }
        };
        assert_eq!(
            restore_lfrs(
                &damaged,
                world.revision(),
                world.profiles().profile_set().clone(),
                world.committed_source().clone(),
                world.config(),
                world.execution_config(),
                SnapshotRestoreLimits::new(16 << 20, 4096)
            )
            .unwrap_err(),
            expected
        );
    }
}

#[test]
fn ordinary_and_lateral_reservations_roundtrip_together_before_and_after_front_transfer() {
    use crate::{compile_conflict_cutover_pair, published_source, register_first_stream};
    use laneflow_runtime::{
        CutoverError, CutoverPreflightLimits, CutoverTransactionLimits, LfcaOriginBinding,
        MigrationPolicyKind, NetworkRevisionCutoverDescriptor, TickInput, VehicleSpawnInput,
    };
    let (base, target, diff, binding) =
        compile_conflict_cutover_pair(joint_module(false), joint_module(true));
    let (mut world, request, config) =
        execution::drive_revision(2_000, 100, base.clone(), registration::driving());
    let route = register_first_stream(&mut world);
    let car = world
        .spawn_vehicle(VehicleSpawnInput::new(
            conflict_profile(&base, "car"),
            route,
            0,
            12_900,
            3_000,
        ))
        .unwrap();
    let tick = TickInput::new(100);
    world.step_with_route_handoffs(tick, &[request]).unwrap();
    let limits = CutoverPreflightLimits::new(16 << 20);
    for transferred in [false, true] {
        for _ in 0..200 {
            if world
                .vehicle_route_handoffs(request.vehicle)
                .next()
                .unwrap()
                .front_handed_off
                == transferred
            {
                break;
            }
            world.step(tick).unwrap();
        }
        let held = world.conflict_reservation(car).unwrap();
        let handoff = world
            .vehicle_route_handoffs(request.vehicle)
            .next()
            .unwrap();
        assert_eq!(handoff.front_handed_off, transferred);
        let before = world.capture_snapshot().unwrap();
        let bytes = encode_lfrs(&before);
        check_invalid_snapshots(&world, &bytes);
        assert_eq!(
            world
                .direct_state_digest(SnapshotDigestLimits::new(16 << 20))
                .unwrap(),
            deterministic_state_digest(&before).unwrap()
        );
        let cross = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(*target.canonical_origin()),
            Some(binding),
            MigrationPolicyKind::CrossRevisionDirect,
            world.world_binding(),
        );
        assert!(matches!(
            world.prepare_cross_revision_cutover(
                target.clone(),
                published_source(&target, "fixture://joint-target"),
                &cross,
                &diff,
                &limits,
                &CutoverTransactionLimits::default()
            ),
            Err(CutoverError::ActiveHandoff)
        ));
        assert_eq!(world.capture_snapshot().unwrap(), before);

        let mut restored = restore_lfrs(
            &bytes,
            base.clone(),
            world.profiles().profile_set().clone(),
            world.committed_source().clone(),
            config,
            world.execution_config(),
            SnapshotRestoreLimits::new(16 << 20, 4096),
        )
        .unwrap()
        .into_world();
        assert_eq!(restored.capture_snapshot().unwrap(), before);
        assert_eq!(
            restored
                .direct_state_digest(SnapshotDigestLimits::new(16 << 20))
                .unwrap(),
            deterministic_state_digest(&before).unwrap()
        );
        let source = world.committed_source().clone();
        for live in [&mut world, &mut restored] {
            let same = NetworkRevisionCutoverDescriptor::new(
                LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
                LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
                None,
                MigrationPolicyKind::SameRevisionRestore,
                live.world_binding(),
            );
            assert_eq!(
                live.cutover_same_revision(base.clone(), source.clone(), &same, &limits)
                    .unwrap()
                    .as_slice()
                    .len(),
                1
            );
            assert_eq!(
                live.conflict_reservation(car).unwrap().acquired_tick(),
                held.acquired_tick()
            );
            assert_eq!(
                live.vehicle_route_handoffs(request.vehicle).next(),
                Some(handoff)
            );
            live.step(tick).unwrap();
        }
        assert_eq!(
            world.capture_snapshot().unwrap(),
            restored.capture_snapshot().unwrap()
        );
        if transferred {
            let record = before
                .routes()
                .iter()
                .find(|r| !r.handoff_windows().is_empty())
                .unwrap();
            let replay = |live: &mut TrafficWorld| {
                let mut frames = Vec::new();
                // 从共存检查点重放移除、路线重新登记和后续步进，比较每次发布。
                for command in 0..6 {
                    match command {
                        0 => {
                            live.despawn_vehicle(request.vehicle).unwrap();
                        }
                        1 => {
                            live.remove_route(request.route).unwrap();
                        }
                        2 => {
                            live.register_admitted_route(registration::admitted_command(
                                &before, record,
                            ))
                            .unwrap();
                        }
                        _ => {
                            live.step(tick).unwrap();
                        }
                    }
                    let snapshot = live.capture_snapshot().unwrap();
                    let frame = (
                        deterministic_state_digest(&snapshot).unwrap(),
                        live.command_cursor(),
                        live.event_cursor(),
                        live.latest_transition_events().to_vec(),
                        live.latest_conflict_decisions().to_vec(),
                    );
                    assert_eq!(
                        frame.0,
                        live.direct_state_digest(SnapshotDigestLimits::new(16 << 20))
                            .unwrap()
                    );
                    frames.push(frame);
                }
                frames
            };
            assert_eq!(replay(&mut world), replay(&mut restored));
        }
    }
}
