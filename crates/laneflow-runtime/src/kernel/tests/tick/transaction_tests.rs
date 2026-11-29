use super::*;
use crate::admin::cutover_migration::tests::{conflict_scale_revision, conflict_scale_world};

pub(crate) struct CacheLimitGuard(usize);

impl CacheLimitGuard {
    pub(crate) fn set(limit: usize) -> Self {
        Self(MOTION_CACHE_LIMIT.replace(limit))
    }
}

impl Drop for CacheLimitGuard {
    fn drop(&mut self) {
        MOTION_CACHE_LIMIT.set(self.0);
    }
}

#[test]
fn same_tick_cache_matches_full_calculation_with_zero_partial_and_full_capacity() {
    let mut cached = crate::kernel::waiting::tests::multi_gate_world(8);
    let mut partial = crate::kernel::waiting::tests::multi_gate_world(8);
    let mut uncached = crate::kernel::waiting::tests::multi_gate_world(8);
    for world in [&mut cached, &mut partial, &mut uncached] {
        // 槽位复用打乱 handle 次序；中间车辆完成后 live 与 Active 序号不同。
        let middle = world.live_vehicles()[3];
        let old = world.state.vehicle_state(middle).unwrap();
        world.despawn_vehicle(middle).unwrap();
        world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(old.profile, old.route, 2, 20_000, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        let first = world.live_vehicles()[0];
        let old = world.state.vehicle_state(first).unwrap();
        world.despawn_vehicle(first).unwrap();
        world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    old.profile,
                    old.route,
                    old.route_edge_index,
                    old.progress_mm,
                    old.speed_mm_s,
                )
                .with_open_entrance(),
            )
            .unwrap();
    }
    let mut work = [(0, 0); 3];
    for _ in 0..64 {
        for (index, (world, limit)) in [
            (&mut cached, usize::MAX),
            (&mut partial, 3),
            (&mut uncached, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let _guard = CacheLimitGuard::set(limit);
            HORIZON_CALCULATIONS.set(0);
            MOTION_CALCULATIONS.set(0);
            world.step(TickInput::new(100)).unwrap();
            work[index].0 += HORIZON_CALCULATIONS.get();
            work[index].1 += MOTION_CALCULATIONS.get();
            assert!(world.state.workspace.motion_cache.is_empty());
        }
        for world in [&cached, &partial] {
            assert_eq!(
                world.capture_snapshot().unwrap(),
                uncached.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_transition_events(),
                uncached.latest_transition_events()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                uncached.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                uncached.latest_conflict_decisions()
            );
        }
    }
    assert!(
        work[0].0 < work[1].0 && work[1].0 < work[2].0,
        "horizon work: {work:?}"
    );
    assert!(
        work[0].1 < work[1].1 && work[1].1 < work[2].1,
        "motion work: {work:?}"
    );
    eprintln!(
        "same-tick work (horizon, motion), full/partial/none: {work:?}; entry_bytes={} preview_bytes={}",
        std::mem::size_of::<MotionCacheEntry>(),
        std::mem::size_of::<MotionPreview>()
    );
}

#[test]
fn wrong_generation_cache_entries_cannot_supply_horizon_or_motion() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
    let mut reference = crate::kernel::waiting::tests::multi_gate_world(2);
    for world in [&mut world, &mut reference] {
        world.state.rebuild_occupancy_index().unwrap();
        world.state.prepare_waiting_step(0.1).unwrap();
    }
    reference.state.workspace.motion_cache.clear();
    let workspace = &mut world.state.workspace;
    for entry in &mut workspace.motion_cache {
        entry.vehicle =
            crate::VehicleHandle::new(entry.vehicle.index(), entry.vehicle.generation() + 1);
        entry.horizon = Some(LeaderQueryHorizon::new(0, 0));
        let preview = entry
            .preview_index
            .and_then(|index| workspace.motion_previews.get_mut(index.get() as usize - 1))
            .expect("near Gate preview");
        preview.next.progress_mm = u32::MAX;
        preview.bounds = MotionBounds::HardStopped;
    }
    let mut actual = crate::kernel::motion_updates::MotionUpdates::with_capacity(
        world.state.committed.vehicles.capacity(),
    );
    let mut expected = crate::kernel::motion_updates::MotionUpdates::with_capacity(
        reference.state.committed.vehicles.capacity(),
    );
    assert_eq!(
        world
            .state
            .step_workspace()
            .stage_vehicle_transitions(0.1, 1, 100, &mut actual, None),
        reference.state.step_workspace().stage_vehicle_transitions(
            0.1,
            1,
            100,
            &mut expected,
            None
        )
    );
    assert_eq!(
        actual
            .iter(&world.state.committed.vehicles)
            .collect::<Vec<_>>(),
        expected
            .iter(&reference.state.committed.vehicles)
            .collect::<Vec<_>>()
    );
    assert!(world.state.workspace.motion_cache.is_empty());
}

#[test]
fn motion_preview_storage_is_counted_consumed_and_discarded_on_failure() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
    let mut fresh = crate::kernel::waiting::tests::multi_gate_world(2);
    assert_eq!(world.state.workspace.motion_cache.capacity(), 0);
    world.state.rebuild_occupancy_index().unwrap();
    world.state.prepare_waiting_step(0.1).unwrap();
    world.state.prepare_conflict_step(0.1, 1, None).unwrap();
    assert!(!world.state.workspace.motion_cache.is_empty());
    let with_previews = world.state.workspace.retained_logical_bytes();
    let previews = std::mem::take(&mut world.state.workspace.motion_cache);
    assert_eq!(
        with_previews - world.state.workspace.retained_logical_bytes(),
        (previews.capacity() * std::mem::size_of::<MotionCacheEntry>()) as u64
    );
    world.state.workspace.motion_cache = previews;
    let empty_workspace = {
        world.state.workspace.motion_cache = Vec::new();
        world.state.workspace.retained_logical_bytes()
    };
    for capacity in [10_000, 100_000] {
        world.state.workspace.motion_cache = Vec::with_capacity(capacity);
        let bytes = world.state.workspace.retained_logical_bytes() - empty_workspace;
        assert_eq!(
            bytes,
            (capacity * std::mem::size_of::<MotionCacheEntry>()) as u64
        );
        eprintln!("motion-cache retained capacity={capacity} bytes={bytes}");
    }
    // 上面停在内部准备阶段，不能把尚未丢弃的 grant 当成公开 step 的输入。
    world = crate::kernel::waiting::tests::multi_gate_world(2);
    let before = world.capture_snapshot().unwrap();
    STEP_FAILPOINT.set(Some(StepFailpoint::AfterGrants));
    assert_eq!(
        world.step(TickInput::new(100)),
        Err(StepError::ParkingObservationAllocFailed)
    );
    assert!(world.state.workspace.motion_cache.is_empty());
    assert_eq!(world.capture_snapshot().unwrap(), before);
    for _ in 0..24 {
        world.step(TickInput::new(100)).unwrap();
        fresh.step(TickInput::new(100)).unwrap();
        assert!(world.state.workspace.motion_cache.is_empty());
        assert_eq!(
            world.capture_snapshot().unwrap(),
            fresh.capture_snapshot().unwrap()
        );
        assert_eq!(
            world.latest_transition_events(),
            fresh.latest_transition_events()
        );
        assert_eq!(
            world.latest_conflict_decisions(),
            fresh.latest_conflict_decisions()
        );
        assert_eq!(
            world.latest_waiting_decisions(),
            fresh.latest_waiting_decisions()
        );
    }
}

#[test]
fn every_new_conflict_scratch_allocation_failure_is_atomic_and_retryable() {
    let revision = conflict_scale_revision();
    for waiting in [false, true] {
        let mut failures = 0;
        for allocation in 0..200 {
            let mut world = if waiting {
                crate::kernel::waiting::tests::multi_gate_world(2)
            } else {
                conflict_scale_world(std::sync::Arc::clone(&revision), 2)
            };
            let before = world.capture_snapshot().unwrap();
            let events = world.latest_transition_events().to_vec();
            let delta = world.config().fixed_delta_time_ms();
            crate::kernel::conflict::set_allocation_failpoint(Some(allocation));
            let result = world.step(TickInput::new(delta));
            crate::kernel::conflict::set_allocation_failpoint(None);
            if result.is_ok() {
                break;
            }
            assert_eq!(
                result,
                Err(StepError::ConflictScratchAllocFailed),
                "allocation {allocation}"
            );
            failures += 1;
            assert_eq!(world.capture_snapshot().unwrap(), before);
            assert_eq!(world.latest_transition_events(), events);
            assert!(world.state.conflict_state_valid());
            world
                .step(TickInput::new(delta))
                .expect("retry after allocation failure");
        }
        assert!(
            failures >= 12,
            "all actual index, graph and output allocation sites are visited"
        );
        assert!(
            failures < 200,
            "the successful end of the allocation sequence must be reached"
        );
    }
}

#[test]
fn failed_grant_and_transition_staging_preserves_world_and_can_retry() {
    let revision = conflict_scale_revision();
    for point in [StepFailpoint::AfterGrants, StepFailpoint::AfterTransitions] {
        let mut world = conflict_scale_world(std::sync::Arc::clone(&revision), 2);
        let before = crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        let tick = world.tick_index();
        let time = world.time_ms();
        let decisions = world.latest_conflict_decisions().to_vec();
        STEP_FAILPOINT.with(|failpoint| failpoint.set(Some(point)));
        assert_eq!(
            world.step(TickInput::new(4)),
            Err(StepError::ParkingObservationAllocFailed)
        );
        assert!(world.state.conflict_state_valid());
        assert_eq!(world.tick_index(), tick);
        assert_eq!(world.time_ms(), time);
        assert_eq!(world.latest_conflict_decisions(), decisions);
        assert_eq!(
            crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap(),
            before
        );
        world
            .step(TickInput::new(4))
            .expect("failure must not poison the next tick");
        assert!(world.state.conflict_state_valid());
        assert!(
            world
                .latest_conflict_decisions()
                .iter()
                .any(|decision| decision.outcome() == crate::ConflictDecisionOutcome::Granted)
        );
    }
}

fn journal_trace(world: &TrafficWorld) -> String {
    format!(
        "{:?}",
        world
            .state
            .migration_journal()
            .unwrap()
            .records_from(0)
            .collect::<Vec<_>>()
    )
}

fn waiting_retry_world() -> TrafficWorld {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    let initial = world.vehicle(world.state.committed.live_order[0]).unwrap();
    world.state.arm_migration_journal(128 * 1_024).unwrap();
    world.step(TickInput::new(100)).unwrap();
    assert!(!world.latest_conflict_decisions().is_empty());
    assert!(!world.latest_waiting_decisions().is_empty());
    assert!(!world.latest_transition_events().is_empty());
    // 生命周期命令保留上次发布批次；在相同路线重新制造一次有效申请。
    world.despawn_vehicle(initial.handle).unwrap();
    world
        .spawn_vehicle(
            crate::VehicleSpawnInput::new(
                initial.profile,
                initial.route,
                initial.route_edge_index,
                initial.progress_mm,
                initial.speed_mm_s,
            )
            .with_open_entrance(),
        )
        .unwrap();
    world
        .state
        .workspace
        .conflict
        .set_serial_for_test(u64::MAX - 1);
    world
}

#[test]
fn conflict_serial_retry_preserves_nonempty_batches_and_journal() {
    for point in [StepFailpoint::AfterGrants, StepFailpoint::AfterTransitions] {
        let mut world = waiting_retry_world();
        let mut fresh = waiting_retry_world();
        let before = world.capture_snapshot().unwrap();
        let conflicts = world.latest_conflict_decisions().to_vec();
        let waiting = world.latest_waiting_decisions().to_vec();
        let events = world.latest_transition_events().to_vec();
        let journal = journal_trace(&world);
        let stats = world.migration_journal_stats();
        STEP_FAILPOINT.set(Some(point));
        assert_eq!(
            world.step(TickInput::new(100)),
            Err(StepError::ParkingObservationAllocFailed)
        );
        assert_eq!(
            world.state.workspace.conflict.serial_for_test(),
            u64::MAX - 1
        );
        assert!(world.state.workspace.conflict_grants.is_empty());
        assert!(world.state.conflict_state_valid());
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert_eq!(world.latest_conflict_decisions(), conflicts);
        assert_eq!(world.latest_waiting_decisions(), waiting);
        assert_eq!(world.latest_transition_events(), events);
        assert_eq!(world.migration_journal_stats(), stats);
        assert_eq!(journal_trace(&world), journal);

        world.step(TickInput::new(100)).unwrap();
        fresh.step(TickInput::new(100)).unwrap();
        assert_eq!(world.state.workspace.conflict.serial_for_test(), u64::MAX);
        assert_eq!(
            world.capture_snapshot().unwrap(),
            fresh.capture_snapshot().unwrap()
        );
        assert_eq!(
            world.latest_conflict_decisions(),
            fresh.latest_conflict_decisions()
        );
        assert_eq!(
            world.latest_waiting_decisions(),
            fresh.latest_waiting_decisions()
        );
        assert_eq!(
            world.latest_transition_events(),
            fresh.latest_transition_events()
        );
        assert_eq!(journal_trace(&world), journal_trace(&fresh));
    }
}

#[test]
fn conflict_serial_retry_after_real_allocation_failure() {
    let revision = conflict_scale_revision();
    let mut world = conflict_scale_world(std::sync::Arc::clone(&revision), 2);
    let mut fresh = conflict_scale_world(revision, 2);
    for target in [&mut world, &mut fresh] {
        target
            .state
            .workspace
            .conflict
            .set_serial_for_test(u64::MAX - 1);
    }
    let before = world.capture_snapshot().unwrap();
    STEP_FAILPOINT.set(Some(StepFailpoint::AllocationAfterGrants));
    let failed = world.step(TickInput::new(4));
    crate::kernel::conflict::set_allocation_failpoint(None);
    assert_eq!(failed, Err(StepError::ConflictScratchAllocFailed));
    assert_eq!(
        world.state.workspace.conflict.serial_for_test(),
        u64::MAX - 1
    );
    assert!(world.state.workspace.conflict_grants.is_empty());
    assert_eq!(world.capture_snapshot().unwrap(), before);
    world.step(TickInput::new(4)).unwrap();
    fresh.step(TickInput::new(4)).unwrap();
    assert_eq!(world.state.workspace.conflict.serial_for_test(), u64::MAX);
    assert_eq!(
        world.capture_snapshot().unwrap(),
        fresh.capture_snapshot().unwrap()
    );
    assert_eq!(
        world.latest_conflict_decisions(),
        fresh.latest_conflict_decisions()
    );
    assert_eq!(
        world.latest_transition_events(),
        fresh.latest_transition_events()
    );
}

#[test]
fn conflict_serial_exhaustion_preserves_earlier_step_errors() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    world.state.workspace.conflict.set_serial_for_test(u64::MAX);
    let before = world.capture_snapshot().unwrap();
    assert!(matches!(
        world.step(TickInput::new(1)),
        Err(StepError::DeltaMismatch { .. })
    ));
    for _ in 0..2 {
        assert_eq!(
            world.step(TickInput::new(100)),
            Err(StepError::ConflictInvariantViolation)
        );
        assert_eq!(world.state.workspace.conflict.serial_for_test(), u64::MAX);
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert!(world.state.workspace.conflict_grants.is_empty());
    }
}

#[test]
fn failed_empty_event_tick_preserves_previous_batch_and_retries_like_fresh() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
    let mut fresh = crate::kernel::waiting::tests::multi_gate_world(2);
    for _ in 0..64 {
        fresh.step(TickInput::new(100)).unwrap();
        if !world.latest_transition_events().is_empty()
            && fresh.latest_transition_events().is_empty()
        {
            let before = world.capture_snapshot().unwrap();
            let events = world.latest_transition_events().to_vec();
            STEP_FAILPOINT.set(Some(StepFailpoint::AfterTransitions));
            assert_eq!(
                world.step(TickInput::new(100)),
                Err(StepError::ParkingObservationAllocFailed)
            );
            assert_eq!(world.capture_snapshot().unwrap(), before);
            assert_eq!(world.latest_transition_events(), events);
            world.step(TickInput::new(100)).unwrap();
            assert_eq!(
                world.capture_snapshot().unwrap(),
                fresh.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_transition_events(),
                fresh.latest_transition_events()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                fresh.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                fresh.latest_conflict_decisions()
            );
            return;
        }
        world.step(TickInput::new(100)).unwrap();
    }
    panic!("fixture must transition from a nonempty event batch to an empty one");
}

#[test]
fn failed_zero_non_entry_tick_preserves_outputs_and_retries_like_fresh() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
    let mut fresh = crate::kernel::waiting::tests::multi_gate_world(2);
    for _ in 0..64 {
        fresh.step(TickInput::new(100)).unwrap();
        let previous_non_entry = world
            .latest_waiting_decisions()
            .iter()
            .any(|decision| decision.zone().is_none());
        let next_has_no_non_entry = fresh
            .latest_waiting_decisions()
            .iter()
            .all(|decision| decision.zone().is_some());
        if previous_non_entry && next_has_no_non_entry {
            let before = world.capture_snapshot().unwrap();
            let waiting = world.latest_waiting_decisions().to_vec();
            let conflict = world.latest_conflict_decisions().to_vec();
            let events = world.latest_transition_events().to_vec();
            STEP_FAILPOINT.set(Some(StepFailpoint::AfterTransitions));
            assert_eq!(
                world.step(TickInput::new(100)),
                Err(StepError::ParkingObservationAllocFailed)
            );
            assert_eq!(world.capture_snapshot().unwrap(), before);
            assert_eq!(world.latest_waiting_decisions(), waiting);
            assert_eq!(world.latest_conflict_decisions(), conflict);
            assert_eq!(world.latest_transition_events(), events);
            world.step(TickInput::new(100)).unwrap();
            assert_eq!(
                world.capture_snapshot().unwrap(),
                fresh.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                fresh.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                fresh.latest_conflict_decisions()
            );
            assert_eq!(
                world.latest_transition_events(),
                fresh.latest_transition_events()
            );
            return;
        }
        world.step(TickInput::new(100)).unwrap();
    }
    panic!("fixture must transition from non-entry Gate decisions to none");
}
