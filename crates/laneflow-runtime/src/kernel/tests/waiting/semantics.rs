use super::*;

#[test]
fn sparse_waiting_tick_work_ignores_idle_static_zones_and_preserves_history() {
    for idle_zones in [0, 256] {
        let revision =
            waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::IdleZones(idle_zones));
        for armed in [false, true] {
            let (mut empty, _) = waiting_scale_world(Arc::clone(&revision), 0);
            assert_eq!(empty.state.committed.waiting_zones.len(), idle_zones + 1);
            if armed {
                empty.state.arm_migration_journal(16 * 1_024).unwrap();
            }
            assert_eq!(
                step_waiting_counts(&mut empty),
                WaitingWorkCounts::default()
            );

            let (mut world, zone) = waiting_scale_world(Arc::clone(&revision), 1);
            let vehicle = VehicleHandle::new(0, 0);
            let initial = world.state.vehicle_state(vehicle).unwrap();
            if armed {
                world.state.arm_migration_journal(16 * 1_024).unwrap();
            }
            assert_eq!(
                step_waiting_counts(&mut world),
                WaitingWorkCounts {
                    checked_zones: 1,
                    staged_zones: 1,
                    journal_zones: usize::from(armed),
                    committed_zones: 1,
                    member_vehicles: 1,
                }
            );
            assert_eq!(world.waiting_zone_members().len(), 1);
            // 第二拍的已提交状态只经由上一拍提交改变：成员行完整校验移到入口，
            // 不再逐 zone 检查。
            assert_eq!(
                step_waiting_counts(&mut world),
                WaitingWorkCounts {
                    member_vehicles: 1,
                    ..WaitingWorkCounts::default()
                }
            );
            world.despawn_vehicle(vehicle).unwrap();
            for _ in 0..3 {
                assert_eq!(
                    step_waiting_counts(&mut world),
                    WaitingWorkCounts::default()
                );
                assert_eq!(
                    world.state.committed.waiting_zones[zone.index()].next_admission_sequence,
                    1
                );
            }
            let restored = roundtrip(&world);
            assert_eq!(
                restored.state.committed.waiting_zones[zone.index()].next_admission_sequence,
                1
            );
            let next = world
                .spawn_vehicle(
                    VehicleSpawnInput::new(
                        initial.profile,
                        initial.route,
                        initial.route_edge_index,
                        initial.progress_mm,
                        initial.speed_mm_s,
                    )
                    .with_open_entrance(),
                )
                .unwrap();
            assert_eq!(step_waiting_counts(&mut world).committed_zones, 1);
            assert_eq!(
                world
                    .state
                    .vehicle_state(next)
                    .unwrap()
                    .waiting_membership
                    .unwrap()
                    .admission_sequence,
                1
            );
            assert_eq!(
                world.state.committed.waiting_zones[zone.index()].next_admission_sequence,
                2
            );
        }
    }
}

#[test]
fn successful_same_tick_enter_leave_journals_counter_without_member() {
    let (mut world, zone) = waiting_scale_world_at_delta(waiting_scale_revision(), 1, 1_000);
    world.state.arm_migration_journal(16 * 1_024).unwrap();
    assert_eq!(step_waiting_counts(&mut world).journal_zones, 1);
    assert!(world.waiting_zone_members().is_empty());
    assert_eq!(
        world.state.committed.waiting_zones[zone.index()].occupancy,
        0
    );
    assert_eq!(
        world.state.committed.waiting_zones[zone.index()].next_admission_sequence,
        1
    );
    let record = world
        .state
        .migration_journal()
        .unwrap()
        .records_from(0)
        .next()
        .unwrap();
    let JournalRecord::Tick { waiting_zones, .. } = record else {
        panic!("tick");
    };
    assert_eq!(
        waiting_zone_delta_stream(waiting_zones).collect::<Vec<_>>(),
        [(zone, 1)]
    );
    assert_eq!(
        world
            .latest_transition_events()
            .iter()
            .filter(|event| matches!(
                event.kind(),
                TrafficTransitionKind::WaitingEntered { .. }
                    | TrafficTransitionKind::WaitingLeft { .. }
            ))
            .count(),
        2
    );
    assert_eq!(step_waiting_counts(&mut world).committed_zones, 0);
    assert_eq!(
        roundtrip(&world).state.committed.waiting_zones[zone.index()].next_admission_sequence,
        1
    );
}

#[test]
#[ignore = "manual release-mode Waiting 10k/100k scale evidence"]
fn waiting_10k_100k_scale_evidence() {
    let revision = waiting_scale_revision();
    let (mut product_world, product_zone) = waiting_scale_world(Arc::clone(&revision), 10_000);
    let product_retained_bytes = waiting_retained_bytes(&product_world);
    let (product_p50_ns, product_p95_ns) = waiting_prepare_samples(&mut product_world);
    assert!(
        product_p95_ns <= 4_000_000,
        "10k Waiting p95 hard gate exceeded: {product_p95_ns} ns"
    );
    product_world
        .step(TickInput::new(4))
        .expect("10k correctness step");
    assert_eq!(
        product_world
            .waiting_zone(product_zone)
            .expect("10k zone")
            .occupancy(),
        1
    );
    assert!(product_world.state.waiting_state_valid());
    drop(product_world);

    let (mut scale_world, scale_zone) = waiting_scale_world(revision, 100_000);
    let scale_retained_bytes = waiting_retained_bytes(&scale_world);
    let (scale_p50_ns, scale_p95_ns) = waiting_prepare_samples(&mut scale_world);
    scale_world
        .step(TickInput::new(4))
        .expect("100k correctness step");
    assert_eq!(
        scale_world
            .waiting_zone(scale_zone)
            .expect("100k zone")
            .occupancy(),
        1
    );
    assert!(scale_world.state.waiting_state_valid());
    assert!(
        scale_retained_bytes <= product_retained_bytes.saturating_mul(11),
        "Waiting retained memory grows faster than the 10x population plus 10% margin"
    );
    assert!(
        scale_p95_ns <= product_p95_ns.saturating_mul(20).max(1),
        "100k Waiting p95 grows faster than the 10x population plus 2x margin"
    );

    eprintln!(
        "waiting-g2-scale-evidence 10k_p50_ns={product_p50_ns} \
             10k_p95_ns={product_p95_ns} 10k_retained_bytes={product_retained_bytes} \
             100k_p50_ns={scale_p50_ns} 100k_p95_ns={scale_p95_ns} \
             100k_retained_bytes={scale_retained_bytes}"
    );
}

#[test]
fn successful_entry_persists_counter_membership_journal_and_despawn_release() {
    let (mut world, route, occurrence) = waiting_world();
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("spawn upstream of entry");
    world.state.arm_migration_journal(16 * 1_024).expect("arm");
    world.step(TickInput::new(100)).expect("entry step");

    let membership = world
        .vehicle(vehicle)
        .and_then(|state| state.waiting_membership())
        .expect("entry commits membership");
    assert_eq!(membership.waiting_zone(), occurrence.zone);
    assert_eq!(membership.admission_sequence(), 0);
    assert_eq!(membership.release_hop(), occurrence.release_hop);
    let zone = world.waiting_zone(occurrence.zone).expect("zone");
    assert_eq!(zone.occupancy(), 1);
    assert_eq!(zone.next_admission_sequence(), 1);
    assert_eq!(world.waiting_zone_members().len(), 1);
    assert!(matches!(
        world.latest_waiting_decisions(),
        [WaitingDecision {
            outcome: WaitingDecisionOutcome::Granted,
            ..
        }]
    ));
    assert!(
        world
            .latest_transition_events()
            .iter()
            .any(|event| matches!(
                event.kind(),
                TrafficTransitionKind::WaitingEntered {
                    admission_sequence: 0,
                    ..
                }
            ))
    );

    let records = world
        .state
        .migration_journal()
        .expect("journal")
        .records_from(0)
        .collect::<Vec<_>>();
    let JournalRecord::Tick {
        entries,
        waiting_zones,
        ..
    } = records[0]
    else {
        panic!("entry produces tick record");
    };
    assert_eq!(entries.len(), VEHICLE_DELTA_BYTES);
    let delta = VehicleDelta::decode(entries);
    assert!(delta.traversal_present);
    assert!(delta.membership_present);
    assert_eq!(delta.admission_sequence, 0);
    assert_eq!(
        waiting_zone_delta_stream(waiting_zones).collect::<Vec<_>>(),
        [(occurrence.zone, 1)]
    );
    world.state.disarm_migration_journal();

    let captured = world.capture_snapshot().expect("capture");
    let digest = deterministic_state_digest(&captured).expect("digest");
    let restored = restore_lfrs(
        &encode_lfrs(&captured),
        world.revision(),
        world.profiles().profile_set().clone(),
        world.committed_source().clone(),
        world.config(),
        crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
    )
    .expect("restore Waiting state");
    let restored_world = restored.world();
    assert_eq!(
        restored_world
            .waiting_zone(occurrence.zone)
            .expect("restored zone")
            .next_admission_sequence(),
        1
    );
    assert_eq!(restored_world.waiting_zone_members().len(), 1);
    assert_eq!(
        deterministic_state_digest(&restored_world.capture_snapshot().expect("capture"))
            .expect("digest"),
        digest
    );

    let cutover_target = world.revision();
    let origin = *cutover_target.canonical_origin();
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(origin),
        LfcaOriginBinding::from_canonical_origin(origin),
        None,
        MigrationPolicyKind::SameRevisionRestore,
        world.world_binding(),
    );
    let cutover_source = world.committed_source().clone();
    let _cutover_events = world
        .cutover_same_revision(
            cutover_target,
            cutover_source,
            &descriptor,
            &CutoverPreflightLimits::new(1_048_576),
        )
        .expect("same-revision Waiting cutover");
    assert_eq!(
        world
            .vehicle(vehicle)
            .and_then(|state| state.waiting_membership()),
        Some(membership)
    );
    assert_eq!(
        world
            .waiting_zone(occurrence.zone)
            .expect("cutover zone")
            .next_admission_sequence(),
        1
    );

    let release = world
        .despawn_vehicle(vehicle)
        .expect("despawn member")
        .waiting_release
        .expect("typed release payload");
    assert_eq!(release.waiting_zone(), occurrence.zone);
    assert_eq!(release.admission_sequence(), 0);
    let zone = world.waiting_zone(occurrence.zone).expect("zone");
    assert_eq!(zone.occupancy(), 0);
    assert_eq!(zone.next_admission_sequence(), 1);
    assert!(world.waiting_zone_members().is_empty());

    let empty_with_history = world.capture_snapshot().expect("empty history capture");
    assert_eq!(empty_with_history.waiting_zones.len(), 1);
    assert_eq!(empty_with_history.waiting_zones[0].occupancy, 0);
    assert_eq!(
        empty_with_history.waiting_zones[0].next_admission_sequence,
        1
    );
    let empty_digest = deterministic_state_digest(&empty_with_history).expect("empty digest");
    let mut changed_counter = empty_with_history.clone();
    changed_counter.waiting_zones[0].next_admission_sequence = 2;
    assert_ne!(
        deterministic_state_digest(&changed_counter).expect("changed digest"),
        empty_digest
    );
    let restored_empty = restore_lfrs(
        &encode_lfrs(&empty_with_history),
        world.revision(),
        world.profiles().profile_set().clone(),
        world.committed_source().clone(),
        world.config(),
        crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
    )
    .expect("restore empty zone history");
    assert_eq!(
        restored_empty
            .world()
            .waiting_zone(occurrence.zone)
            .expect("restored empty zone")
            .next_admission_sequence(),
        1
    );
}

fn roundtrip(world: &TrafficWorld) -> TrafficWorld {
    let snapshot = world.capture_snapshot().expect("capture");
    let restored = restore_lfrs(
        &encode_lfrs(&snapshot),
        world.revision(),
        world.profiles().profile_set().clone(),
        world.committed_source().clone(),
        world.config(),
        crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
    )
    .expect("restore")
    .into_world();
    assert_eq!(
        deterministic_state_digest(&snapshot).expect("digest"),
        deterministic_state_digest(&restored.capture_snapshot().expect("restored capture"))
            .expect("digest"),
    );
    restored
}

#[test]
fn parked_retained_cursor_is_not_a_waiting_arrival_and_outputs_use_live_order() {
    let (mut world, route, occurrence) = waiting_world();
    let profile = VehicleProfileOrdinal::from_raw(0);
    let parked = world
        .spawn_parked_vehicle(
            crate::ParkedVehicleSpawnInput::new(profile, route, occurrence.entry_hop, 0),
            crate::ParkingTarget::ExplicitSpace(
                laneflow_static_contract::ParkingSpaceOrdinal::from_raw(0),
            ),
        )
        .expect("Parked retained cursor is not lane occupancy")
        .vehicle;
    assert!(
        world
            .vehicle(parked)
            .expect("parked")
            .maneuver_traversal()
            .is_none()
    );
    roundtrip(&world);
    crate::admin::cutover_migration::revalidate_migrated_vehicles(&mut world.state)
        .expect("Parked cutover validation");
    let entry = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let member = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                profile,
                route,
                occurrence.entry_hop,
                world.traffic().lane_lengths_millimetres()[entry.index()] - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("active after parked");
    world.step(TickInput::new(100)).expect("admit");
    assert_eq!(world.live_vehicles(), &[parked, member]);
    assert!(!world.latest_waiting_decisions().is_empty());
    assert!(
        world
            .latest_waiting_decisions()
            .iter()
            .all(|row| row.vehicle_update_sequence() == 1)
    );
    assert!(!world.latest_transition_events().is_empty());
    assert!(
        world
            .latest_transition_events()
            .iter()
            .all(|row| row.vehicle_update_sequence() == 1)
    );
    let latest = world.latest_transition_events().to_vec();
    let target = world.revision();
    let origin = *target.canonical_origin();
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(origin),
        LfcaOriginBinding::from_canonical_origin(origin),
        None,
        MigrationPolicyKind::SameRevisionRestore,
        world.world_binding(),
    );
    let _ = world
        .cutover_same_revision(
            target,
            world.committed_source().clone(),
            &descriptor,
            &CutoverPreflightLimits::new(1_048_576),
        )
        .expect("same revision");
    assert_eq!(world.latest_transition_events(), latest);
}

#[test]
fn rebind_refreshes_member_rows_without_reordering_authority() {
    let (mut world, zone) = waiting_scale_world(waiting_scale_revision(), 1);
    world.step(TickInput::new(4)).expect("entry");
    let vehicle = world.live_vehicles()[0];
    let old = world.vehicle(vehicle).expect("member");
    let edges = world.route_edges(old.route()).expect("route").to_vec();
    let facility = laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0);
    world
        .reserve_parking(
            vehicle,
            crate::ReserveParkingTarget::VirtualPool {
                facility,
                entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
                entry_route_occurrence: (edges.len() - 1) as u32,
            },
        )
        .expect("reserve beyond maneuver");
    let new_route = world
        .register_route(RouteRegisterInput::new(edges[1..].to_vec()))
        .expect("shorter prefix");
    let before = world.waiting_zone(zone).expect("zone");
    world
        .rebind_parking_route(
            vehicle,
            crate::RebindParkingTarget::VirtualPool {
                facility,
                new_route,
                new_current_route_occurrence: old.route_edge_index() - 1,
                new_entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
                new_entry_route_occurrence: (edges.len() - 2) as u32,
            },
        )
        .expect("rebind");
    let member = world
        .vehicle(vehicle)
        .expect("member")
        .waiting_membership()
        .expect("membership");
    assert_eq!(
        member.release_hop(),
        old.waiting_membership().expect("old").release_hop() - 1
    );
    assert_eq!(
        world.waiting_zone_members()[0].release_hop(),
        member.release_hop()
    );
    assert_eq!(
        world.waiting_zone_members()[0].admission_sequence(),
        member.admission_sequence()
    );
    assert_eq!(world.waiting_zone(zone).expect("zone"), before);
    roundtrip(&world);
}

#[test]
fn signal_boundary_phase_roundtrips_without_reinterpreting_history() {
    for restrictive_before in [true, false] {
        let (mut world, route, occurrence) = waiting_world();
        let edges = world.route_edges(route).expect("route").to_vec();
        let entry_length = world.traffic().lane_lengths_millimetres()
            [edges[occurrence.entry_hop as usize].index()];
        let member = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    occurrence.entry_hop,
                    entry_length - 100,
                    8_000,
                )
                .with_open_entrance(),
            )
            .expect("spawn");
        world.step(TickInput::new(100)).expect("entry");
        let release_length = world.traffic().lane_lengths_millimetres()
            [edges[occurrence.release_hop as usize].index()];
        let (length, profile) = {
            let mut vehicle_slot = world
                .state
                .committed
                .vehicles
                .slot_mut(member.index() as usize);
            let member_state = vehicle_slot.state.as_mut().expect("member");
            member_state.route_edge_index = occurrence.release_hop;
            member_state.progress_mm = release_length;
            member_state.speed_mm_s = 0;
            member_state.carry_um = 0;
            (member_state.length_mm, member_state.profile)
        };
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    occurrence.release_hop + 1,
                    length,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("leader keeps the same release boundary on green");
        let gate = world.state.compiled_route(route).expect("route").hop_gate
            [occurrence.release_hop as usize]
            .expect("release gate");
        let boundary = (1..6_000)
            .find(|&tick| {
                world.state.committed.time_ms = (tick - 1) * 100;
                world.state.refresh_signals();
                let before = world.state.gate_is_restrictive(gate, profile);
                world.state.committed.time_ms = tick * 100;
                world.state.refresh_signals();
                before == restrictive_before
                    && world.state.gate_is_restrictive(gate, profile) != before
            })
            .expect("ordinary signal phase boundary");
        world.state.committed.tick_index = boundary - 1;
        world.state.committed.time_ms = (boundary - 1) * 100;
        world.state.refresh_signals();
        world.step(TickInput::new(100)).expect("boundary step");
        let state = world.vehicle(member).expect("member");
        assert_eq!(
            matches!(
                state.maneuver_traversal().expect("phase").phase(),
                ManeuverTraversalPhase::Waiting { .. }
            ),
            restrictive_before
        );
        assert_eq!(
            world.state.gate_is_restrictive(gate, profile),
            !restrictive_before
        );
        assert!(world.latest_waiting_decisions().iter().any(|decision| {
            decision.vehicle() == member
                && decision.anchor().hop() == occurrence.release_hop
                && decision.outcome()
                    == if restrictive_before {
                        WaitingDecisionOutcome::NotEvaluated
                    } else {
                        WaitingDecisionOutcome::NotRequired
                    }
        }));
        let mut restored = roundtrip(&world);
        crate::admin::cutover_migration::revalidate_migrated_vehicles(&mut world.state)
            .expect("migration validates history");
        let target = world.revision();
        let origin = *target.canonical_origin();
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(origin),
            LfcaOriginBinding::from_canonical_origin(origin),
            None,
            MigrationPolicyKind::SameRevisionRestore,
            world.world_binding(),
        );
        let _ = world
            .cutover_same_revision(
                target,
                world.committed_source().clone(),
                &descriptor,
                &CutoverPreflightLimits::new(1_048_576),
            )
            .expect("same-revision boundary cutover");
        world.step(TickInput::new(100)).expect("next tick");
        restored
            .step(TickInput::new(100))
            .expect("restored next tick");
        assert_eq!(world.vehicle(member), restored.vehicle(member));
    }
}

#[test]
fn target_only_waiting_interval_rejects_active_cursor_without_membership() {
    use crate::admin::cutover_migration::{CrossRevisionRebinding, migrate_structural_clone};

    let base = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::AdditionalGate);
    let target = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::SecondZone);
    let (mut world, zone) = waiting_scale_world_at_delta(base, 1, 1_000);
    let rebinding =
        CrossRevisionRebinding::build(world.state.binding.revision.identity(), target.identity())
            .expect("rebinding");
    let origin = *target.canonical_origin();
    let source = CommittedNetworkSource::Published {
        reference: PublishedLfcaReference::new(
            "fixture://waiting-added-target",
            origin.canonical_artifact_digest(),
            origin.canonical_artifact_byte_length(),
            origin.network_revision(),
        )
        .expect("source"),
    };
    // entry 上游可切换；新增区间本身合法，并非一律禁止添加 WaitingZone。
    let candidate = migrate_structural_clone(
        &world.state,
        Arc::clone(&target),
        source.clone(),
        &rebinding,
    )
    .expect("upstream cursor permits target-only zone");
    assert_eq!(candidate.committed.waiting_zones.len(), 2);

    world
        .step(TickInput::new(1_000))
        .expect("cross original release");
    let state = world
        .state
        .vehicle_state(VehicleHandle::new(0, 0))
        .expect("vehicle");
    let occurrence = world
        .state
        .compiled_route(state.route)
        .expect("route")
        .waiting[0];
    assert_eq!(state.route_edge_index, occurrence.release_hop + 1);
    assert!(state.waiting_membership.is_none());
    assert!(matches!(
        state.maneuver_traversal.expect("phase").phase,
        ManeuverTraversalPhase::Committed { .. }
    ));
    assert_eq!(world.waiting_zone(zone).expect("zone").occupancy(), 0);
    roundtrip(&world);
    let before = world.capture_snapshot().expect("before");
    let error = migrate_structural_clone(&world.state, target, source, &rebinding)
        .err()
        .expect("target interval requires an existing membership");
    assert_eq!(
        error,
        crate::CutoverError::VehicleRevalidationFailed { vehicle: 0 }
    );
    assert_eq!(world.capture_snapshot().expect("after"), before);
    world
        .step(TickInput::new(1_000))
        .expect("source remains usable");
}

#[test]
fn restore_counts_sorted_members_across_occupied_and_empty_zones() {
    let revision = waiting_scale_revision_with_layout(20.0, 2, ScaleLayout::SecondZone);
    let (mut world, _) = waiting_scale_world(revision, 2);
    for _ in 0..1_000 {
        if world
            .state
            .committed
            .waiting_zones
            .iter()
            .all(|zone| zone.occupancy != 0)
        {
            break;
        }
        world.step(TickInput::new(4)).unwrap();
    }
    assert_eq!(world.state.committed.waiting_zones.len(), 2);
    assert!(
        world
            .state
            .committed
            .waiting_zones
            .iter()
            .all(|zone| zone.occupancy == 1)
    );
    let restored = roundtrip(&world);
    assert_eq!(restored.waiting_zone_members().len(), 2);
    for empty_zone in 0..2 {
        let mut copy = roundtrip(&world);
        let member = copy.state.derived.waiting_queue_ends[empty_zone]
            .head
            .unwrap();
        copy.despawn_vehicle(member).unwrap();
        let restored = roundtrip(&copy);
        assert_eq!(
            restored.state.committed.waiting_zones[empty_zone].occupancy,
            0
        );
        assert_ne!(
            restored.state.committed.waiting_zones[empty_zone].next_admission_sequence,
            0
        );
        assert_eq!(restored.waiting_zone_members().len(), 1);
    }
}

#[test]
fn sparse_member_validation_and_output_keep_queue_order() {
    let revision = waiting_scale_revision_with_layout(20.0, 2, ScaleLayout::SecondZone);
    let (mut world, _) = waiting_scale_world(revision, 2);
    for _ in 0..1_000 {
        if world
            .state
            .committed
            .waiting_zones
            .iter()
            .all(|zone| zone.occupancy == 1)
        {
            break;
        }
        world.step(TickInput::new(4)).unwrap();
    }
    assert!(
        world
            .state
            .committed
            .waiting_zones
            .iter()
            .all(|zone| zone.occupancy == 1)
    );
    let expected = world.state.derived.waiting_member_rows.clone();
    world.state.committed.live_order.reverse();
    world.state.derived.active_order.reverse();
    world.state.rebuild_waiting_member_rows();
    assert_eq!(world.state.derived.waiting_member_rows, expected);
    assert!(world.state.waiting_member_rows_valid());

    let before = world.capture_snapshot().unwrap();
    // 绕过入口直接改写派生行：令下一拍走完整校验。
    world.state.derived.waiting_member_rows.reverse();
    world.state.workspace.committed_check.invalidate();
    assert_eq!(
        world.step(TickInput::new(4)),
        Err(crate::StepError::WaitingInvariantViolation)
    );
    assert_eq!(world.capture_snapshot().unwrap(), before);
    world.state.derived.waiting_member_rows.reverse();
    world.state.derived.waiting_member_rows[0].release_hop += 1;
    world.state.workspace.committed_check.invalidate();
    assert_eq!(
        world.step(TickInput::new(4)),
        Err(crate::StepError::WaitingInvariantViolation)
    );
    world.state.derived.waiting_member_rows[0].release_hop -= 1;
    let member = world.state.derived.waiting_member_rows[0].vehicle;
    world.state.derived.waiting_links[member.index() as usize].previous = Some(member);
    assert_eq!(
        world.step(TickInput::new(4)),
        Err(crate::StepError::WaitingInvariantViolation)
    );
    world.state.derived.waiting_links[member.index() as usize].previous = None;
    assert_eq!(world.capture_snapshot().unwrap(), before);
    world
        .step(TickInput::new(4))
        .expect("retry valid member batch and queue");
    assert!(world.state.waiting_state_valid());
}

#[test]
fn a_new_car_may_enter_a_waiting_zone_before_the_next_entry_is_decided() {
    // 第一拍只裁决第一个等候区，下一个入口要到下一拍才裁决。新车按当前速度停不到它前面，也不能因此拒绝生成。
    let revision = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::SecondZone);
    let (mut world, _) = waiting_scale_world_at_delta(revision, 1, 1_000);
    let vehicle = world.state.committed.live_order[0];
    let route = world.vehicle(vehicle).unwrap().route();
    world.despawn_vehicle(vehicle).unwrap();
    let edges = world.route_edges(route).unwrap();
    let lengths = world.traffic().lane_lengths_millimetres();
    let storage = edges.iter().position(|edge| lengths[edge.index()] == 8_000);
    let storage = u32::try_from(storage.unwrap()).unwrap();
    let front = lengths[edges[storage as usize - 1].index()] - 1;
    let speed = 8_600;
    assert!(!crate::kernel::placement::can_stop_before(
        speed, 4.5, 8_001
    ));
    let input = VehicleSpawnInput::new(
        VehicleProfileOrdinal::from_raw(0),
        route,
        storage - 1,
        front,
        speed,
    );
    let vehicle = world.spawn_vehicle(input.with_open_entrance()).unwrap();
    for entered in [storage, storage + 1] {
        world.step(TickInput::new(1_000)).unwrap();
        let state = world.vehicle(vehicle).unwrap();
        assert_eq!(state.route_edge_index(), entered);
        assert!(state.speed_mm_s() > 0);
    }
}

#[test]
fn malformed_waiting_snapshot_aggregate_fails_closed() {
    let (mut world, route, occurrence) = waiting_world();
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("vehicle");
    world.step(TickInput::new(100)).expect("entry");
    let snapshot = world.capture_snapshot().expect("capture");
    let restore = |captured: &crate::CapturedSnapshot| {
        restore_lfrs(
            &encode_lfrs(captured),
            world.revision(),
            world.profiles().profile_set().clone(),
            world.committed_source().clone(),
            world.config(),
            crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
        )
        .map(|_| ())
    };

    let mut missing_membership = snapshot.clone();
    missing_membership.vehicles[0].waiting_membership = None;
    missing_membership.waiting_zones[0].occupancy = 0;
    assert_eq!(
        restore(&missing_membership),
        Err(SnapshotRestoreError::InvalidWaitingAuthority {
            snapshot_vehicle_id: 1
        })
    );

    let mut occupancy_mismatch = snapshot.clone();
    occupancy_mismatch.waiting_zones[0].occupancy = 0;
    assert_eq!(
        restore(&occupancy_mismatch),
        Err(SnapshotRestoreError::WaitingInvariantViolation)
    );

    let mut missing_zone = snapshot.clone();
    missing_zone.waiting_zones.clear();
    assert_eq!(
        restore(&missing_zone),
        Err(SnapshotRestoreError::WaitingInvariantViolation)
    );

    let mut exhausted_counter = snapshot.clone();
    exhausted_counter.waiting_zones[0].next_admission_sequence = 0;
    assert_eq!(
        restore(&exhausted_counter),
        Err(SnapshotRestoreError::WaitingInvariantViolation)
    );

    let mut duplicate_zone = snapshot.clone();
    duplicate_zone
        .waiting_zones
        .push(duplicate_zone.waiting_zones[0]);
    assert_eq!(
        restore(&duplicate_zone),
        Err(SnapshotRestoreError::InvalidWaitingZoneState)
    );

    let mut membership_without_traversal = snapshot;
    membership_without_traversal.vehicles[0].maneuver_traversal = None;
    assert!(matches!(
        restore(&membership_without_traversal),
        Err(SnapshotRestoreError::InvalidWaitingAuthority { .. })
    ));
}

#[test]
fn restore_rejects_actual_waiting_gap_below_profile_minimum() {
    let revision = waiting_scale_revision_with(20.0, 2);
    let (mut world, zone) = waiting_scale_world(revision, 2);
    world.step(TickInput::new(4)).expect("admit front member");

    let front = VehicleHandle::new(0, 0);
    let front_state = world.state.vehicle_state(front).expect("front state");
    let membership = front_state.waiting_membership.expect("front membership");
    let profile = world.profiles().get(front_state.profile).expect("profile");
    let front_progress_mm = 15_000_u32;
    let follower_progress_at_minimum = front_progress_mm
        .checked_sub(front_state.length_mm)
        .and_then(|value| value.checked_sub(profile.min_gap_mm()))
        .expect("20 metre storage fits both vehicles");

    let mut exact_gap = world.capture_snapshot().expect("capture");
    let front_index = exact_gap
        .vehicles
        .iter()
        .position(|vehicle| vehicle.waiting_membership.is_some())
        .expect("front row");
    let follower_index = exact_gap
        .vehicles
        .iter()
        .position(|vehicle| vehicle.waiting_membership.is_none())
        .expect("follower row");
    let traversal = exact_gap.vehicles[front_index]
        .maneuver_traversal
        .expect("front traversal");
    let mut follower_membership = exact_gap.vehicles[front_index]
        .waiting_membership
        .expect("front membership row");
    follower_membership.admission_sequence = 1;
    exact_gap.vehicles[front_index].route_edge_index = membership.release_hop;
    exact_gap.vehicles[front_index].progress_mm = front_progress_mm;
    exact_gap.vehicles[front_index].speed_mm_s = 0;
    exact_gap.vehicles[follower_index].route_edge_index = membership.release_hop;
    exact_gap.vehicles[follower_index].progress_mm = follower_progress_at_minimum;
    exact_gap.vehicles[follower_index].speed_mm_s = 0;
    exact_gap.vehicles[follower_index].maneuver_traversal = Some(traversal);
    exact_gap.vehicles[follower_index].waiting_membership = Some(follower_membership);
    let zone_identity = exact_gap.waiting_zones[0].waiting_zone;
    let zone_state = exact_gap
        .waiting_zones
        .iter_mut()
        .find(|state| state.waiting_zone == zone_identity)
        .expect("zone state");
    zone_state.occupancy = 2;
    zone_state.next_admission_sequence = 2;

    let restore = |captured: &crate::CapturedSnapshot| {
        restore_lfrs(
            &encode_lfrs(captured),
            world.revision(),
            world.profiles().profile_set().clone(),
            world.committed_source().clone(),
            world.config(),
            crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
        )
        .map(|_| ())
    };
    restore(&exact_gap).expect("exact profile minimum gap is valid");

    let mut one_millimetre_short = exact_gap;
    one_millimetre_short.vehicles[follower_index].progress_mm = follower_progress_at_minimum + 1;
    assert_eq!(
        restore(&one_millimetre_short),
        Err(SnapshotRestoreError::WaitingInvariantViolation)
    );
    assert_eq!(
        world.waiting_zone(zone).expect("source zone").occupancy(),
        1,
        "malformed restore must not mutate the source world"
    );
}

#[test]
fn waiting_rebind_rejects_target_cursor_past_release_gate() {
    let revision = waiting_scale_revision();
    let (mut world, _) = waiting_scale_world(revision, 1);
    world.step(TickInput::new(4)).expect("admit member");
    let vehicle = VehicleHandle::new(0, 0);
    let state = world.state.vehicle_state(vehicle).expect("member state");
    let membership = state.waiting_membership.expect("membership");
    let target_cursor = membership
        .release_hop
        .checked_add(1)
        .expect("fixture release has a following internal edge");
    let compiled = world
        .state
        .compiled_route(state.route)
        .expect("compiled route");
    let traversal = state.maneuver_traversal.expect("traversal");
    let maneuver = compiled
        .maneuvers
        .get(traversal.maneuver_occurrence_index as usize)
        .expect("maneuver");
    assert!(target_cursor < maneuver.exit_route_edge_index);
    assert_eq!(
        world
            .state
            .rebind_waiting_authority(state, state.route, target_cursor as usize),
        Err(WaitingBindingError::AuthorityMismatch)
    );
}

#[test]
fn same_tick_release_does_not_return_physical_storage_to_later_candidate() {
    let (mut world, route, occurrence) = waiting_world();
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    let member = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("member spawn");
    world.step(TickInput::new(100)).expect("member entry");
    assert!(
        world
            .vehicle(member)
            .and_then(|state| state.waiting_membership())
            .is_some()
    );

    let release_edge = world.route_edges(route).expect("route")[occurrence.release_hop as usize];
    let release_length = world.traffic().lane_lengths_millimetres()[release_edge.index()];
    let member_index = member.index() as usize;
    let mut vehicle_slot = world.state.committed.vehicles.slot_mut(member_index);
    let member_state = vehicle_slot.state.as_mut().expect("member");
    member_state.route_edge_index = occurrence.release_hop;
    member_state.progress_mm = release_length;
    member_state.speed_mm_s = 0;
    member_state.carry_um = 0;
    member_state.maneuver_traversal = Some(ManeuverTraversalState {
        route,
        maneuver_occurrence_index: occurrence.maneuver_index,
        phase: ManeuverTraversalPhase::Committed {
            last_crossed_gate_hop: occurrence.entry_hop,
        },
    });
    drop(vehicle_slot);

    let follower = world
        .state
        .restore_unparked_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
            0,
            crate::VehicleStatus::Active,
            None,
            None,
            Default::default(),
        )
        .expect("follower spawn");
    world
        .state
        .workspace
        .frontier_maintenance
        .note_active_source(follower);
    world
        .state
        .committed
        .signal_aspects
        .fill(laneflow_static_contract::SignalAspect::Green);
    world
        .step(TickInput::new(100))
        .expect("release and no-grant step");

    assert!(
        world
            .vehicle(member)
            .and_then(|state| state.waiting_membership())
            .is_none()
    );
    assert!(
        world
            .vehicle(follower)
            .and_then(|state| state.waiting_membership())
            .is_none()
    );
    let zone = world.waiting_zone(occurrence.zone).expect("zone");
    assert_eq!(zone.occupancy(), 0);
    assert_eq!(zone.next_admission_sequence(), 1);
    assert!(world.latest_waiting_decisions().iter().any(|decision| {
        decision.vehicle() == follower
            && decision.outcome()
                == WaitingDecisionOutcome::NoGrant(WaitingNoGrantReason::PhysicalStorage)
    }));
    assert!(world.latest_transition_events().iter().any(|event| {
        event.vehicle() == member
            && matches!(event.kind(), TrafficTransitionKind::WaitingLeft { .. })
    }));
    assert!(world.latest_transition_events().iter().any(|event| {
        event.vehicle() == follower
            && matches!(
                event.kind(),
                TrafficTransitionKind::ProjectionApplied {
                    reason: WaitingProjectionReason::PhysicalStorage,
                    ..
                }
            )
    }));
}

#[test]
fn release_gate_wins_zero_travel_tie_then_green_leader_stop_is_committed() {
    let (mut world, route, occurrence) = waiting_world();
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    let member = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("member spawn");
    world.step(TickInput::new(100)).expect("member entry");

    let release_edge = world.route_edges(route).expect("route")[occurrence.release_hop as usize];
    let release_length = world.traffic().lane_lengths_millimetres()[release_edge.index()];
    let mut vehicle_slot = world
        .state
        .committed
        .vehicles
        .slot_mut(member.index() as usize);
    let member_state = vehicle_slot.state.as_mut().expect("member");
    member_state.route_edge_index = occurrence.release_hop;
    member_state.progress_mm = release_length;
    member_state.speed_mm_s = 0;
    member_state.carry_um = 0;
    member_state.maneuver_traversal = Some(ManeuverTraversalState {
        route,
        maneuver_occurrence_index: occurrence.maneuver_index,
        phase: ManeuverTraversalPhase::Committed {
            last_crossed_gate_hop: occurrence.entry_hop,
        },
    });
    drop(vehicle_slot);
    let profile = world
        .profiles()
        .get(VehicleProfileOrdinal::from_raw(0))
        .expect("profile");
    let _leader = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.release_hop + 1,
                profile.length_mm(),
                0,
            )
            .with_open_entrance(),
        )
        .expect("leader touching release boundary");

    world.step(TickInput::new(100)).expect("red release tie");
    assert!(matches!(
        world
            .vehicle(member)
            .and_then(|state| state.maneuver_traversal())
            .expect("traversal")
            .phase(),
        ManeuverTraversalPhase::Waiting { release_gate_hop }
            if release_gate_hop == occurrence.release_hop
    ));
    assert!(world.latest_waiting_decisions().iter().any(|decision| {
        decision.vehicle() == member
            && decision.anchor().hop() == occurrence.release_hop
            && decision.outcome() == WaitingDecisionOutcome::NotEvaluated
    }));

    world
        .state
        .committed
        .signal_aspects
        .fill(laneflow_static_contract::SignalAspect::Green);
    world.step(TickInput::new(100)).expect("green leader stop");
    let state = world.vehicle(member).expect("member");
    assert_eq!(state.route_edge_index(), occurrence.release_hop);
    assert_eq!(state.progress_mm(), release_length);
    assert!(matches!(
        state.maneuver_traversal().expect("traversal").phase(),
        ManeuverTraversalPhase::Committed {
            last_crossed_gate_hop
        } if last_crossed_gate_hop == occurrence.entry_hop
    ));
    assert!(state.waiting_membership().is_some());
    assert!(world.latest_waiting_decisions().iter().any(|decision| {
        decision.vehicle() == member
            && decision.anchor().hop() == occurrence.release_hop
            && decision.outcome() == WaitingDecisionOutcome::NotRequired
    }));
}

#[test]
fn counter_exhaustion_and_each_checked_scratch_reservation_leave_step_atomic() {
    let atomic_failure = |fail_after: Option<usize>| {
        let (mut world, route, occurrence) = waiting_world();
        let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
        let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
        let _vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    occurrence.entry_hop,
                    entry_length - 100,
                    8_000,
                )
                .with_open_entrance(),
            )
            .expect("vehicle");
        world.state.arm_migration_journal(16 * 1_024).unwrap();
        let before = world.capture_snapshot().expect("before");
        let members_before = world.state.derived.waiting_member_rows.clone();
        let guard = fail_after.map(fail_waiting_reservation_after);
        let error = world
            .step(TickInput::new(100))
            .expect_err("injected failure");
        assert_eq!(error, crate::StepError::WaitingScratchAllocFailed);
        assert_eq!(world.capture_snapshot().expect("after"), before);
        assert!(world.latest_waiting_decisions().is_empty());
        assert!(world.latest_transition_events().is_empty());
        assert_eq!(world.state.derived.waiting_member_rows, members_before);
        assert_eq!(
            world
                .state
                .migration_journal()
                .unwrap()
                .records_from(0)
                .count(),
            0
        );
        drop(guard);
        world.step(TickInput::new(100)).expect("retry");
        assert_eq!(
            world.state.committed.waiting_zones[occurrence.zone.index()].next_admission_sequence,
            1
        );
        let record = world
            .state
            .migration_journal()
            .unwrap()
            .records_from(0)
            .next()
            .unwrap();
        let JournalRecord::Tick { waiting_zones, .. } = record else {
            panic!("tick");
        };
        assert_eq!(
            waiting_zone_delta_stream(waiting_zones).collect::<Vec<_>>(),
            [(occurrence.zone, 1)]
        );
    };
    atomic_failure(Some(0));

    let (mut world, route, occurrence) = waiting_world();
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    let _vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("vehicle");
    world.state.committed.waiting_zones[occurrence.zone.index()].next_admission_sequence = u64::MAX;
    let before = world.capture_snapshot().expect("before exhaustion");
    let next_state_capacity = world.state.workspace.next_states.capacity();
    assert_eq!(
        world.step(TickInput::new(100)),
        Err(crate::StepError::WaitingAdmissionSequenceExhausted)
    );
    assert_eq!(world.capture_snapshot().expect("after exhaustion"), before);
    assert_eq!(
        world.state.workspace.next_states.capacity(),
        next_state_capacity
    );
}

#[test]
fn leader_constraint_prevents_rear_request_while_physical_front_enters() {
    let (mut world, route, occurrence) = waiting_world();
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    let rear = world
        .state
        .place_existing_active_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 7_100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("rear first in live order");
    let front = world
        .state
        .place_existing_active_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("physical front second in live order");
    world
        .state
        .committed
        .vehicles
        .slot_mut(rear.index() as usize)
        .state
        .as_mut()
        .expect("rear")
        .speed_mm_s = 100_000;
    world
        .state
        .committed
        .vehicles
        .slot_mut(front.index() as usize)
        .state
        .as_mut()
        .expect("front")
        .speed_mm_s = 100_000;

    world.step(TickInput::new(100)).expect("ordered admission");
    assert!(
        world
            .vehicle(front)
            .and_then(|state| state.waiting_membership())
            .is_some()
    );
    assert!(
        world
            .vehicle(rear)
            .and_then(|state| state.waiting_membership())
            .is_none()
    );
    assert!(world.latest_waiting_decisions().iter().any(|decision| {
        decision.vehicle() == front && decision.outcome() == WaitingDecisionOutcome::Granted
    }));
    assert!(
        world
            .latest_waiting_decisions()
            .iter()
            .all(|decision| decision.vehicle() != rear)
    );
}

#[test]
fn same_tick_enter_leave_orders_events_and_despawn_without_member_is_absent() {
    let (mut world, route, mut occurrence) = waiting_world();
    occurrence.release_hop = occurrence.entry_hop;
    world.state.committed.routes[route.index() as usize]
        .compiled
        .as_mut()
        .expect("route")
        .waiting[0] = occurrence;
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 100,
                8_000,
            )
            .with_open_entrance(),
        )
        .expect("vehicle");
    world
        .state
        .committed
        .vehicles
        .slot_mut(vehicle.index() as usize)
        .state
        .as_mut()
        .expect("vehicle")
        .speed_mm_s = 1_000_000;
    world
        .state
        .committed
        .signal_aspects
        .fill(laneflow_static_contract::SignalAspect::Green);
    world.step(TickInput::new(100)).expect("enter and leave");

    assert!(
        world
            .vehicle(vehicle)
            .and_then(|state| state.waiting_membership())
            .is_none()
    );
    assert_eq!(
        world
            .waiting_zone(occurrence.zone)
            .expect("zone")
            .next_admission_sequence(),
        1
    );
    let transition_kinds = world
        .latest_transition_events()
        .iter()
        .filter(|event| event.vehicle() == vehicle)
        .map(|event| event.kind())
        .collect::<Vec<_>>();
    assert!(
        matches!(
            transition_kinds.as_slice(),
            [
                TrafficTransitionKind::GateCrossed { .. },
                TrafficTransitionKind::WaitingLeft { .. },
                TrafficTransitionKind::WaitingEntered { .. }
            ]
        ),
        "{transition_kinds:?}"
    );
    let latest = world.latest_transition_events().to_vec();
    let event_cursor = world.event_cursor();
    let record = world.despawn_vehicle(vehicle).expect("despawn");
    assert!(record.waiting_release.is_none());
    assert_eq!(world.latest_transition_events(), latest);
    assert_eq!(world.event_cursor(), event_cursor);
}

#[test]
fn exact_scratch_reserve_covers_additional_rows_with_partial_spare_capacity() {
    let mut rows = Vec::<u64>::with_capacity(4);
    rows.extend([1, 2]);
    let additional = rows.capacity() - rows.len() + 1;
    reserve_waiting_exact(&mut rows, additional).expect("reserve whole additional batch");
    assert!(rows.capacity() - rows.len() >= additional);
}

#[test]
fn not_required_uses_final_projected_gate_frontier() {
    let (mut world, _) = waiting_scale_world_at_delta(waiting_scale_revision(), 1, 1_000);
    let vehicle = VehicleHandle::new(0, 0);
    let mut projected = world.state.vehicle_state(vehicle).expect("vehicle");
    let occurrence = world
        .state
        .compiled_route(projected.route)
        .expect("route")
        .waiting[0];
    world
        .state
        .prepare_waiting_step(1.0)
        .expect("unconstrained preview");
    assert!(world.state.workspace.next_states[0].1.route_edge_index > occurrence.release_hop);
    // 独立检验 output staging：实际 movement 被 entry projection 截断。
    let edge = world.route_edges(projected.route).expect("route")[occurrence.entry_hop as usize];
    projected.progress_mm = world.traffic().lane_lengths_millimetres()[edge.index()];
    projected.speed_mm_s = 0;
    projected.carry_um = 0;
    world
        .state
        .prepare_conflict_step(1.0, 1, None)
        .expect("formal grant");
    let mut updates = [(vehicle.index() as usize, projected)];
    world
        .state
        .finalize_waiting_step(&mut updates)
        .expect("finalize projected motion");
    world
        .state
        .finalize_conflict_step(&mut updates)
        .expect("finalize authority");
    world
        .state
        .finalize_waiting_outputs(&updates, 1)
        .expect("finalize outputs");
    let decisions = &world.state.workspace.waiting_staged_decisions;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].vehicle(), vehicle);
    assert_eq!(decisions[0].outcome(), WaitingDecisionOutcome::Granted);
    assert_eq!(decisions[0].anchor().hop(), occurrence.entry_hop);
    assert!(
        world.state.workspace.staged_transition_events.is_empty(),
        "grant is not a successful entry"
    );
}

// #675：线性预言机只存在于测试，保持优化前的首错与扫描顺序。
fn linear_waiting_bootstrap(
    world: &TrafficWorld,
    route: RouteHandle,
    cursor: usize,
    vehicle_length_mm: u32,
) -> Result<Option<ManeuverTraversalState>, WaitingBindingError> {
    let compiled = world
        .state
        .compiled_route(route)
        .ok_or(WaitingBindingError::InvalidRoute)?;
    let cursor = u32::try_from(cursor).map_err(|_| WaitingBindingError::InvalidRoute)?;
    for occurrence in &compiled.waiting {
        if cursor <= occurrence.release_hop && vehicle_length_mm > occurrence.storage_length_mm {
            return Err(WaitingBindingError::VehicleTooLong);
        }
    }
    let mut initial = None;
    for (index, maneuver) in compiled.maneuvers.iter().enumerate() {
        if !compiled
            .waiting
            .iter()
            .any(|waiting| waiting.maneuver_index as usize == index)
        {
            continue;
        }
        if cursor < maneuver.entry_route_edge_index || cursor >= maneuver.exit_route_edge_index {
            continue;
        }
        let hop = first_gate_hop(compiled, maneuver).ok_or(WaitingBindingError::InvalidRoute)?;
        if cursor > hop {
            return Err(WaitingBindingError::StatefulManeuverInterior);
        }
        let candidate = ManeuverTraversalState {
            route,
            maneuver_occurrence_index: u32::try_from(index)
                .map_err(|_| WaitingBindingError::InvalidRoute)?,
            phase: ManeuverTraversalPhase::PreGate { next_gate_hop: hop },
        };
        if initial.replace(candidate).is_some() {
            return Err(WaitingBindingError::InvalidRoute);
        }
    }
    Ok(initial)
}

fn repeated_waiting_route(world: &mut TrafficWorld, count: usize) -> RouteHandle {
    let original = world
        .state
        .vehicle_state(VehicleHandle::new(0, 0))
        .expect("vehicle")
        .route;
    let path = world.route_edges(original).expect("route")[64..].to_vec();
    world
        .register_route(RouteRegisterInput::new(path.repeat(count)))
        .expect("repeated route")
}

#[test]
fn waiting_lookup_bootstrap_matches_linear_oracle_at_every_route_boundary() {
    for layout in [ScaleLayout::SingleZone, ScaleLayout::SecondZone] {
        let revision = waiting_scale_revision_with_layout(8.0, 1, layout);
        let (mut world, _) = waiting_scale_world(revision, 1);
        let route = repeated_waiting_route(&mut world, 32);
        let compiled = world.state.compiled_route(route).expect("route");
        assert!(
            compiled
                .waiting
                .windows(2)
                .all(|pair| pair[0].entry_hop < pair[1].entry_hop)
        );
        assert!(
            compiled
                .maneuvers
                .windows(2)
                .all(|pair| pair[0].exit_route_edge_index <= pair[1].entry_route_edge_index)
        );
        for cursor in 0..=compiled.edges.len() {
            for length in [0, 4_500, 8_000, u32::MAX] {
                assert_eq!(
                    world
                        .state
                        .validate_waiting_bootstrap(route, cursor, length),
                    linear_waiting_bootstrap(&world, route, cursor, length),
                    "cursor={cursor} length={length}"
                );
            }
        }
        let occurrence = compiled.waiting[0];
        assert_eq!(
            world.state.validate_waiting_bootstrap(
                route,
                occurrence.entry_hop as usize + 1,
                u32::MAX
            ),
            Err(WaitingBindingError::VehicleTooLong),
            "length error precedes interior error"
        );
        assert_eq!(
            world
                .state
                .validate_waiting_bootstrap(RouteHandle::new(u32::MAX, 0), 0, 0),
            Err(WaitingBindingError::InvalidRoute)
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            world.state.validate_waiting_bootstrap(route, usize::MAX, 0),
            Err(WaitingBindingError::InvalidRoute)
        );
    }
}

#[test]
fn waiting_lookup_next_occurrence_matches_linear_oracle_and_visits_at_most_one() {
    let (mut world, _) = waiting_scale_world(
        waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::SecondZone),
        1,
    );
    let route = repeated_waiting_route(&mut world, 64);
    let compiled = world.state.compiled_route(route).expect("route");
    for index in 0..compiled.waiting.len() {
        let current = compiled.waiting[index];
        for preview in [
            current.entry_hop,
            current.release_hop,
            current.release_hop + 1,
            u32::MAX,
        ] {
            WAITING_LOOKUP_VISITS.with(|counts| counts.set([0; 4]));
            let actual = next_crossed_waiting(compiled, index as u32, preview);
            let expected = compiled
                .waiting
                .iter()
                .skip(index + 1)
                .find(|next| preview > next.entry_hop);
            assert_eq!(actual, expected, "index={index} preview={preview}");
            assert_eq!(
                WAITING_LOOKUP_VISITS.with(|counts| counts.get()[3]),
                usize::from(index + 1 < compiled.waiting.len())
            );
        }
    }
}

#[test]
fn waiting_lookup_work_scales_with_length_checks_and_logarithmic_searches() {
    for count in [1_usize, 16, 256, 1_024] {
        let (mut world, _) =
            waiting_scale_world_with_route_capacity(waiting_scale_revision(), 1, 4, 8_192);
        let route = repeated_waiting_route(&mut world, count);
        let compiled = world.state.compiled_route(route).expect("route");
        let tail = *compiled.waiting.last().expect("tail");
        WAITING_LOOKUP_VISITS.with(|counts| counts.set([0; 4]));
        let state = world
            .state
            .validate_waiting_bootstrap(route, tail.entry_hop as usize, 4_500)
            .expect("bootstrap")
            .expect("traversal");
        assert_eq!(state.maneuver_occurrence_index as usize, count - 1);
        let visits = WAITING_LOOKUP_VISITS.with(|counts| counts.get());
        let limit = count.ilog2() as usize + 2;
        assert_eq!(visits[0], count);
        assert!(visits[1] <= limit && visits[2] <= limit, "{visits:?}");
        let vehicle = VehicleHandle::new(0, 0);
        world.despawn_vehicle(vehicle).expect("despawn");
        let entry_hop = world.state.compiled_route(route).unwrap().waiting[0].entry_hop;
        let edge = world.route_edges(route).unwrap()[entry_hop as usize];
        let length = world.traffic().lane_lengths_millimetres()[edge.index()];
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    entry_hop,
                    length - 1,
                    10_000,
                )
                .with_open_entrance(),
            )
            .expect("spawn");
        WAITING_LOOKUP_VISITS.with(|counts| counts.set([0; 4]));
        world.step(TickInput::new(4)).expect("entry step");
        assert_eq!(
            WAITING_LOOKUP_VISITS.with(|counts| counts.get()[3]),
            usize::from(count > 1)
        );
        assert_eq!(
            world.latest_waiting_decisions()[0].outcome(),
            WaitingDecisionOutcome::Granted
        );
        assert_eq!(world.waiting_zone_members().len(), 1);
    }
}

#[test]
fn repeated_route_tail_uses_current_occurrence_for_candidate_phase_and_outputs() {
    let (mut world, _) = waiting_scale_world(waiting_scale_revision(), 1);
    let vehicle = VehicleHandle::new(0, 0);
    let original = world.state.vehicle_state(vehicle).expect("vehicle").route;
    let path = world.route_edges(original).expect("route")[64..].to_vec();
    let route = world
        .register_route(RouteRegisterInput::new(path.repeat(128)))
        .expect("128 Waiting occurrences");
    let occurrence = world.state.compiled_route(route).expect("route").waiting[127];
    let entry_edge = world.route_edges(route).expect("route")[occurrence.entry_hop as usize];
    let entry_length = world.traffic().lane_lengths_millimetres()[entry_edge.index()];
    world
        .despawn_vehicle(vehicle)
        .expect("remove fixture vehicle");
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                occurrence.entry_hop,
                entry_length - 1,
                10_000,
            )
            .with_open_entrance(),
        )
        .expect("tail entry bootstrap");
    world.step(TickInput::new(4)).expect("tail admission");
    let state = world.state.vehicle_state(vehicle).expect("vehicle");
    let traversal = state.maneuver_traversal.expect("tail phase");
    assert_eq!(traversal.maneuver_occurrence_index, 127);
    assert_eq!(
        traversal.phase,
        ManeuverTraversalPhase::Committed {
            last_crossed_gate_hop: occurrence.entry_hop,
        }
    );
    let decisions = world.latest_waiting_decisions();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].anchor().maneuver_occurrence_index(), 127);
    assert_eq!(decisions[0].anchor().hop(), occurrence.entry_hop);
    assert_eq!(decisions[0].outcome(), WaitingDecisionOutcome::Granted);
    let mut boundary = state;
    boundary.route_edge_index = occurrence.release_hop;
    let release_edge = world.route_edges(route).expect("route")[occurrence.release_hop as usize];
    boundary.progress_mm = world.traffic().lane_lengths_millimetres()[release_edge.index()];
    assert_eq!(
        non_entry_gate_anchors(
            world.state.compiled_route(route).expect("route"),
            state.route_edge_index,
            &boundary,
            world.traffic().lane_lengths_millimetres()
        )
        .collect::<Vec<_>>(),
        [(127, occurrence.release_hop)]
    );
}

#[test]
fn compiled_gate_index_is_sparse_and_empty_for_gate_free_route() {
    let (mut world, _) = waiting_scale_world(waiting_scale_revision(), 1);
    let route = world
        .state
        .vehicle_state(VehicleHandle::new(0, 0))
        .expect("vehicle")
        .route;
    let compiled = world.state.compiled_route(route).expect("route");
    assert_eq!(compiled.gate_hops, [64, 65]);
    assert!(compiled.next_controlled.iter().all(Option::is_none));
    let prefix = compiled.edges[..64].to_vec();
    let gate_free = world
        .register_route(RouteRegisterInput::new(prefix))
        .expect("gate-free route");
    assert!(
        world
            .state
            .compiled_route(gate_free)
            .expect("compiled prefix")
            .gate_hops
            .is_empty()
    );
    for cursor in [0, 63] {
        assert_eq!(
            world
                .state
                .validate_waiting_bootstrap(gate_free, cursor, u32::MAX),
            Ok(None)
        );
        assert_eq!(
            world.state.validate_waiting_bootstrap(route, cursor, 4_500),
            Ok(None)
        );
    }
}

#[test]
fn completions_cover_old_and_new_occurrences_in_unified_event_batch() {
    let (mut world, _) = waiting_scale_world(waiting_scale_revision(), 1);
    world.step(TickInput::new(4)).expect("enter old membership");
    let vehicle = VehicleHandle::new(0, 0);
    let mut old = world.state.vehicle_state(vehicle).expect("vehicle");
    let compiled = world.state.compiled_route(old.route).expect("route");
    let path = compiled.edges[64..].to_vec();
    let repeated = path.repeat(3);
    let route = world
        .register_route(RouteRegisterInput::new(repeated))
        .expect("three occurrences of one path");
    let compiled = world.state.compiled_route(route).expect("repeated route");
    let [first, second, third] = compiled.waiting.as_slice() else {
        panic!("three occurrences")
    };
    let (first, second, third) = (*first, *second, *third);
    old.route = route;
    old.route_edge_index = first.release_hop;
    old.waiting_membership
        .as_mut()
        .expect("old membership")
        .release_hop = first.release_hop;
    old.maneuver_traversal = Some(ManeuverTraversalState {
        route,
        maneuver_occurrence_index: first.maneuver_index,
        phase: ManeuverTraversalPhase::Committed {
            last_crossed_gate_hop: first.entry_hop,
        },
    });
    let plan_index = world.state.workspace.waiting_plan_by_vehicle[vehicle.index() as usize]
        .expect("entry plan")
        .get() as usize
        - 1;
    let mut plan = world.state.workspace.waiting_plans[plan_index];
    plan.maneuver_index = second.maneuver_index;
    plan.entry_hop = second.entry_hop;
    plan.release_hop = second.release_hop;
    plan.admission_sequence = Some(1);
    world.state.workspace.waiting_plans[plan_index] = plan;
    let mut next = old;
    next.route_edge_index = second.release_hop;
    next.maneuver_traversal = Some(ManeuverTraversalState {
        route,
        maneuver_occurrence_index: second.maneuver_index,
        phase: ManeuverTraversalPhase::Committed {
            last_crossed_gate_hop: second.entry_hop,
        },
    });
    let events_for =
        |world: &mut TrafficWorld, old: crate::VehicleState, next: crate::VehicleState| {
            world
                .state
                .committed
                .vehicles
                .slot_mut(old.handle.index() as usize)
                .state = Some(old);
            world.state.workspace.next_state_by_vehicle[old.handle.index() as usize] = 1;
            let mut events = Vec::new();
            let updates = crate::kernel::motion_updates::MotionUpdates::from_states(
                &[(old.handle.index() as usize, next)],
                &world.state.committed.vehicles,
            );
            world
                .state
                .step_workspace()
                .visit_transition_events(&updates, 2, |event| events.push(event))
                .unwrap();
            events
        };
    let completed = |events: Vec<TrafficTransitionEvent>| {
        events
            .into_iter()
            .filter_map(|event| match event.kind {
                TrafficTransitionKind::ManeuverTraversalCompleted {
                    maneuver_occurrence_index,
                } => Some(maneuver_occurrence_index),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        completed(events_for(&mut world, old, next)),
        [first.maneuver_index]
    );

    // 跨过前两次 occurrence，在第三次 entry 的 evaluation horizon 停下。
    plan.stop_hop = Some(third.entry_hop);
    plan.stop_zone = Some(third.zone);
    plan.stop_maneuver_index = Some(third.maneuver_index);
    plan.projection = Some(WaitingProjectionReason::EvaluationHorizon);
    world.state.workspace.waiting_plans[plan_index] = plan;
    next.route_edge_index = third.entry_hop;
    next.progress_mm = world.traffic().lane_lengths_millimetres()
        [world.route_edges(route).expect("route")[third.entry_hop as usize].index()];
    let events = events_for(&mut world, old, next);
    assert_eq!(
        events
            .iter()
            .filter(|event| !matches!(event.kind(), TrafficTransitionKind::GateCrossed { .. }))
            .count(),
        6
    );
    assert_eq!(
        completed(events),
        [first.maneuver_index, second.maneuver_index]
    );
    assert_eq!(
        non_entry_gate_anchors(
            world.state.compiled_route(route).expect("route"),
            old.route_edge_index,
            &next,
            world.traffic().lane_lengths_millimetres()
        )
        .map(|(_, hop)| hop)
        .collect::<Vec<_>>(),
        [first.release_hop, second.release_hop]
    );
}
