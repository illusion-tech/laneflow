use super::*;

#[test]
fn live_conflict_reservation_survives_structural_revalidation() {
    let (world, vehicle) = world_with_conflict_reservation();
    let target = conflict_revision(true);
    let target_origin = *target.canonical_origin();
    let rebinding =
        CrossRevisionRebinding::build(world.state.binding.revision.identity(), target.identity())
            .expect("same semantics rebind");
    let mut candidate = migrate_structural_clone(
        &world.state,
        target,
        source_for(target_origin, "fixture://live-conflict-target"),
        &rebinding,
    )
    .expect("live reservation migrates before 3A revalidation");
    assert!(candidate.conflict_reservation(vehicle).is_some());
    assert_eq!(revalidate_vehicle_on(&mut candidate, vehicle), Ok(()));
    assert!(candidate.conflict_state_valid());
    let before = world.capture_snapshot().expect("source snapshot");
    let after = candidate.capture_snapshot().expect("target snapshot");
    assert_eq!(
        before.vehicles[vehicle.index() as usize].conflict_reservation,
        after.vehicles[vehicle.index() as usize].conflict_reservation
    );
    assert_eq!(before.conflict_lag_states, after.conflict_lag_states);
}

#[test]
fn live_conflict_reservation_follows_stable_passage_across_cross_revision_static_insertion() {
    let (base, target, semantic_diff, semantic_diff_binding) =
        compile_conflict_cutover_test_pair(true, false);
    let (mut world, vehicle) = live_conflict_cutover_world(Arc::clone(&base));
    let source_reservation = world
        .conflict_reservation(vehicle)
        .expect("source reservation");
    let source_range = source_reservation.passage_range();
    let source_address = world
        .state
        .compiled_route(source_range.route())
        .expect("source compiled route")
        .conflicts[source_range.first_conflict_occurrence_index() as usize]
        .address();
    let source_locator = (
        base.identity()
            .stable_id(source_address.stream())
            .expect("source stream identity"),
        base.identity()
            .stable_id(source_address.zone())
            .expect("source zone identity"),
    );
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
        LfcaOriginBinding::from_canonical_origin(*target.canonical_origin()),
        Some(semantic_diff_binding),
        MigrationPolicyKind::CrossRevisionDirect,
        world.world_binding(),
    );
    let transaction = world
        .prepare_cross_revision_cutover(
            Arc::clone(&target),
            crate::admin::cutover::tests::transaction_tests::source_for(
                *target.canonical_origin(),
                "fixture://live-conflict-insertion-target",
            ),
            &descriptor,
            &semantic_diff,
            &CutoverPreflightLimits::new(1_048_576),
            &CutoverTransactionLimits::default(),
        )
        .expect("stable passage survives insertion during Prepare");
    let _commit = transaction
        .commit(&mut world)
        .expect("commit inserted passage cutover");

    let target_reservation = world
        .conflict_reservation(vehicle)
        .expect("target reservation");
    let target_range = target_reservation.passage_range();
    assert_eq!(target_range.passage_count(), source_range.passage_count());
    let target_address = world
        .state
        .compiled_route(target_range.route())
        .expect("target compiled route")
        .conflicts[target_range.first_conflict_occurrence_index() as usize]
        .address();
    assert_eq!(
        (
            target
                .identity()
                .stable_id(target_address.stream())
                .expect("target stream identity"),
            target
                .identity()
                .stable_id(target_address.zone(),)
                .expect("target zone identity"),
        ),
        source_locator,
        "reservation must follow stream/zone stable identity, not target table order"
    );
    assert_eq!(
        target
            .identity()
            .entity_count(laneflow_static_contract::EntityKind::ConflictZone),
        base.identity()
            .entity_count(laneflow_static_contract::EntityKind::ConflictZone)
            + 1
    );
    assert_eq!(
        target_reservation.acquired_tick(),
        source_reservation.acquired_tick()
    );
    assert_eq!(
        target_reservation.downstream_target(),
        source_reservation.downstream_target()
    );
    assert!(world.state.conflict_state_valid());
    assert!(world.state.migration_journal().is_none());
}

#[test]
fn live_conflict_reservation_rejects_same_stable_passage_with_changed_anchor_atomically() {
    let (base, target, semantic_diff, semantic_diff_binding) =
        compile_conflict_cutover_test_pair(false, true);
    let (mut world, vehicle) = live_conflict_cutover_world(Arc::clone(&base));
    let before = world
        .capture_snapshot()
        .expect("snapshot before failed cutover");
    let before_revision = *world.revision().canonical_origin();
    let target_origin = *target.canonical_origin();
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
        LfcaOriginBinding::from_canonical_origin(target_origin),
        Some(semantic_diff_binding),
        MigrationPolicyKind::CrossRevisionDirect,
        world.world_binding(),
    );
    let error = match world.prepare_cross_revision_cutover(
        Arc::clone(&target),
        crate::admin::cutover::tests::transaction_tests::source_for(
            target_origin,
            "fixture://live-conflict-anchor-target",
        ),
        &descriptor,
        &semantic_diff,
        &CutoverPreflightLimits::new(1_048_576),
        &CutoverTransactionLimits::default(),
    ) {
        Ok(_) => panic!("changed stable passage anchor must reject Prepare"),
        Err(error) => error,
    };
    assert_eq!(error, CutoverError::ConflictRevalidationFailed);
    assert_eq!(*world.revision().canonical_origin(), before_revision);
    assert_eq!(
        world
            .capture_snapshot()
            .expect("snapshot after failed cutover"),
        before
    );
    assert!(world.conflict_reservation(vehicle).is_some());
    assert!(world.state.migration_journal().is_none());
    let retry = match world.prepare_cross_revision_cutover(
        target,
        crate::admin::cutover::tests::transaction_tests::source_for(
            target_origin,
            "fixture://live-conflict-anchor-retry",
        ),
        &descriptor,
        &semantic_diff,
        &CutoverPreflightLimits::new(1_048_576),
        &CutoverTransactionLimits::default(),
    ) {
        Ok(_) => panic!("changed stable passage anchor retry must reject Prepare"),
        Err(error) => error,
    };
    assert_eq!(retry, CutoverError::ConflictRevalidationFailed);
    assert!(world.state.migration_journal().is_none());
}

#[test]
fn eligibility_clears_when_target_vehicle_is_no_longer_at_gate() {
    let (source, vehicle) = world_with_conflict_eligibility();
    let target_revision = conflict_revision(true);
    let target_origin = *target_revision.canonical_origin();
    let rebinding = CrossRevisionRebinding::build(
        source.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .expect("same semantics rebind");
    let mut target = migrate_structural_clone(
        &source.state,
        target_revision,
        source_for(target_origin, "fixture://eligibility-position-target"),
        &rebinding,
    )
    .expect("baseline eligibility migration");
    target
        .committed
        .vehicles
        .slot_mut(vehicle.index() as usize)
        .state
        .as_mut()
        .expect("vehicle")
        .progress_mm -= 1;

    migrate_conflict_state(
        &source.state,
        &mut target,
        &rebinding,
        source.state.committed.time_ms,
    )
    .expect("invalid target eligibility is cleared");
    assert!(target.committed.conflict_eligibility.is_empty());

    let mut projected = source.capture_snapshot().expect("source snapshot");
    project_expected_conflict(
        &source.state,
        &target,
        &rebinding,
        &mut projected,
        source.state.committed.time_ms,
    )
    .expect("independent projection clears invalid eligibility");
    assert!(
        projected.vehicles[vehicle.index() as usize]
            .conflict_eligibility
            .is_none()
    );
}

#[test]
fn eligibility_clears_when_target_occurrence_is_not_mappable() {
    let (source, vehicle) = world_with_conflict_eligibility();
    let target_revision = conflict_revision(true);
    let target_origin = *target_revision.canonical_origin();
    let rebinding = CrossRevisionRebinding::build(
        source.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .expect("same semantics rebind");
    let mut target = migrate_structural_clone(
        &source.state,
        target_revision,
        source_for(target_origin, "fixture://eligibility-occurrence-target"),
        &rebinding,
    )
    .expect("baseline eligibility migration");
    let route = target.vehicle_state(vehicle).expect("vehicle").route;
    target.committed.routes[route.index() as usize]
        .compiled
        .as_mut()
        .expect("compiled route")
        .conflicts
        .clear();

    migrate_conflict_state(
        &source.state,
        &mut target,
        &rebinding,
        source.state.committed.time_ms,
    )
    .expect("unmappable eligibility is cleared");
    assert!(target.committed.conflict_eligibility.is_empty());

    let mut projected = source.capture_snapshot().expect("source snapshot");
    project_expected_conflict(
        &source.state,
        &target,
        &rebinding,
        &mut projected,
        source.state.committed.time_ms,
    )
    .expect("independent projection clears unmappable eligibility");
    assert!(
        projected.vehicles[vehicle.index() as usize]
            .conflict_eligibility
            .is_none()
    );
}

#[test]
fn conflict_finalization_waits_for_removed_history_at_commit_time() {
    let mut target = installed_world(FULL_SPATIAL_LFCA, "fixture://finalization-time");
    let address = target
        .state
        .conflict_read()
        .addresses()
        .next()
        .expect("fixture conflict address");
    crate::kernel::conflict::ConflictWrite::new(
        &mut target.state.committed.conflict,
        &mut target.state.derived.conflict,
        &mut target.state.workspace.conflict,
    )
    .restore_lag_reference(address, crate::ConflictLagReference::CutoverFloor(100))
    .expect("seed Prepare floor");
    let plan = ConflictCutoverFinalizationPlan {
        floor_addresses: vec![address],
        removed_history_ready_at_ms: Some(500),
    };

    assert_eq!(
        finalize_conflict_cutover_floors(&mut target.state, &plan, 499),
        Err(CutoverError::ConflictRevalidationFailed)
    );
    assert_eq!(
        target.state.conflict_read().lag_reference(address),
        Some(crate::ConflictLagReference::CutoverFloor(100)),
        "failed finalization must not mutate any floor"
    );

    finalize_conflict_cutover_floors(&mut target.state, &plan, 500)
        .expect("history becomes eligible exactly at T_commit");
    assert_eq!(
        target.state.conflict_read().lag_reference(address),
        Some(crate::ConflictLagReference::CutoverFloor(500))
    );
}

#[test]
fn conflict_migration_needs_no_traversal_staging_without_reservations() {
    let (source, owner) = world_with_conflict_eligibility();
    let (mut target, _) = world_with_conflict_eligibility();
    let rebinding = CrossRevisionRebinding::build(
        source.state.binding.revision.identity(),
        target.state.binding.revision.identity(),
    )
    .unwrap();
    assert!(source.conflict_reservation(owner).is_none());
    // 门前有车但没有预约。只需资格表、来源索引和两张地址表，不能按在册数再预留一张通行表。
    with_staging_allocation_failure_after(4, || {
        migrate_conflict_state(
            &source.state,
            &mut target.state,
            &rebinding,
            source.state.committed.time_ms,
        )
    })
    .unwrap();
    assert!(target.state.conflict_state_valid());
    assert_eq!(
        target
            .state
            .committed
            .conflict
            .windows
            .retained_logical_bytes(),
        0
    );
}

#[test]
fn conflict_migration_routes_every_scratch_reservation_through_staging_axis() {
    let (source, _) = crate::admin::format_admission::tests::world_with_conflict_reservation();
    let target = conflict_revision(true);
    let target_origin = *target.canonical_origin();
    let rebinding =
        CrossRevisionRebinding::build(source.state.binding.revision.identity(), target.identity())
            .expect("same-semantics rebind");
    let before = source
        .capture_snapshot()
        .expect("source before allocation failures");
    let mut fail_after = 0;
    loop {
        let result = with_staging_allocation_failure_after(fail_after, || {
            migrate_structural_clone(
                &source.state,
                Arc::clone(&target),
                source_for(target_origin, "fixture://conflict-staging-target"),
                &rebinding,
            )
        });
        match result {
            Err(error) => assert_eq!(
                error,
                CutoverError::StagingAllocFailed,
                "Conflict staging allocation {fail_after}"
            ),
            Ok(candidate) => {
                assert!(candidate.conflict_state_valid());
                break;
            }
        }
        assert_eq!(source.capture_snapshot().expect("unchanged source"), before);
        fail_after += 1;
        assert!(fail_after < 64, "staging allocation enumeration terminates");
    }
    assert!(
        fail_after > 14,
        "Conflict migration exercised authority scratch"
    );
}
