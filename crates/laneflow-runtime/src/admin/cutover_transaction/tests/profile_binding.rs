//! 安装实例、配置集与固定步长在切换期间保持绑定。
use super::*;
use crate::ProfileBindingError;
use crate::kernel::state::WorldState;
use laneflow_static_network::CheckedParticipantProfileSet;
use laneflow_synth_generator::test_profiles::{car, compile};

fn restore(
    bytes: &[u8],
    source: CommittedNetworkSource,
    config: WorldConfig,
    network: &[u8],
    profiles: Arc<CheckedParticipantProfileSet>,
    workers: u32,
) -> TrafficWorld {
    crate::restore_lfrs(
        bytes,
        revision(network),
        profiles,
        source,
        config,
        crate::ExecutionConfig::new(std::num::NonZeroU32::new(workers).unwrap()),
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .unwrap()
    .into_world()
}

#[test]
fn stale_transaction_cannot_adopt_a_cold_restored_instance() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let limits = CutoverTransactionLimits::default();
    for replace_set in [false, true] {
        let mut old = installed_world(ORACLE_BASE, "fixture://original");
        let (entry, exit) = entry_exit(&old);
        let route = old
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        let vehicle = spawn_on(&mut old, route, 10_000, 0);
        old.step(TickInput::new(100)).unwrap();
        let original = old.profiles().profile_set();
        let set = if replace_set {
            // 插入排序更早的闲置车型，在用车型的稳定标识与内容保持原样。
            (0..100)
                .find_map(|n| {
                    let extra = format!("idle-{n}");
                    let set = compile(
                        "city/portable-migration-oracle",
                        &[
                            car("standard-car", "passenger-car"),
                            car(&extra, "passenger-car"),
                        ],
                    );
                    (set.profiles()[1].id() == original.profiles()[0].id()).then_some(set)
                })
                .unwrap()
        } else {
            Arc::clone(original)
        };
        let mut stale = prepare(&mut old, ORACLE_TARGET, ORACLE_LFSD, &limits);
        old.abandon_in_flight_cutover().unwrap();
        let bytes = crate::encode_lfrs(&old.capture_snapshot().unwrap());
        let config = old.config();
        let source = old.committed_source().clone();
        let original_binding = old.world_binding();
        drop(old);
        let mut world = restore(&bytes, source, config, ORACLE_BASE, Arc::clone(&set), 2);
        assert_eq!(world.world_binding(), original_binding);
        let mut fresh = prepare(&mut world, ORACLE_TARGET, ORACLE_LFSD, &limits);
        assert_eq!(stale.armed_epoch, fresh.armed_epoch);
        world.step(TickInput::new(100)).unwrap();
        let before = world.world_binding();
        let journal = world.migration_journal_stats().unwrap();
        let mismatch = CutoverError::TransactionWorldMismatch {
            expected_world: WorldId::new(0),
        };
        assert_eq!(stale.pump(&mut world).err(), Some(mismatch));
        assert_eq!(stale.applied_records(), 0);
        let error = if replace_set {
            stale.commit(&mut world).err()
        } else {
            stale.abandon(&mut world).err()
        };
        assert_eq!(error, Some(mismatch));
        assert_eq!(world.migration_journal_stats(), Some(journal));
        assert_eq!(world.world_binding(), before);
        assert!(Arc::ptr_eq(world.profiles().profile_set(), &set));
        fresh.pump(&mut world).unwrap();
        let _ = fresh.commit(&mut world).unwrap();
        assert_eq!(world.event_cursor(), before.baseline_event_cursor() + 1);
        assert_eq!(world.command_cursor(), before.baseline_command_cursor());
        assert!(world.migration_journal_stats().is_none());
        assert_eq!(
            world.state.vehicle_state(vehicle).unwrap().profile.raw(),
            u32::from(replace_set)
        );
        assert!(Arc::ptr_eq(world.profiles().profile_set(), &set));

        let bytes = crate::encode_lfrs(&world.capture_snapshot().unwrap());
        let source = world.committed_source().clone();
        let digest = |w: &TrafficWorld| {
            crate::deterministic_state_digest(&w.capture_snapshot().unwrap()).unwrap()
        };
        let mut expected = vec![digest(&world)];
        for _ in 0..3 {
            world.step(TickInput::new(100)).unwrap();
            expected.push(digest(&world));
        }
        drop(world);
        let mut replay = restore(&bytes, source, config, ORACLE_TARGET, set, 1);
        for (tick, expected) in expected.into_iter().enumerate() {
            if tick != 0 {
                replay.step(TickInput::new(100)).unwrap();
            }
            assert_eq!(digest(&replay), expected);
        }
    }
}

#[test]
fn promotion_rejects_a_separate_copy_of_the_installed_profile_set() {
    let mut world = installed_world(BASE, "fixture://source");
    let before = world.world_binding();
    let copy = laneflow_synth_generator::test_profiles::portable(&world.revision());
    assert_eq!(copy.id(), world.profile_set_id());
    assert!(!Arc::ptr_eq(&copy, world.profiles().profile_set()));
    let mut tx = prepare(
        &mut world,
        TARGET,
        LFSD_BYTES,
        &CutoverTransactionLimits::default(),
    );
    let binding = &mut tx.candidate.as_mut().unwrap().binding;
    binding.profiles =
        laneflow_static_network::ResolvedVehicleProfiles::bind(&binding.revision, copy).unwrap();
    assert_eq!(
        tx.commit(&mut world).err(),
        Some(CutoverError::ProfileBinding(
            ProfileBindingError::ProfileSetInstance
        ))
    );
    assert_eq!(world.world_binding(), before);
    assert!(world.migration_journal_stats().is_none());
    world.step(TickInput::new(100)).unwrap();
}

#[test]
fn promotion_rejects_swapped_profiles_with_identical_derived_tables() {
    let mut world = installed_world(BASE, "fixture://source");
    let before = world.world_binding();
    let expected = world.profile_set_id();
    let mut tx = prepare(
        &mut world,
        TARGET,
        LFSD_BYTES,
        &CutoverTransactionLimits::default(),
    );
    let binding = &mut tx.candidate.as_mut().unwrap().binding;
    let other = compile(
        "city/portable-migration",
        &[car("other-car", "passenger-car")],
    );
    let actual = other.id();
    assert_ne!(expected, actual);
    let swapped =
        laneflow_static_network::ResolvedVehicleProfiles::bind(&binding.revision, other).unwrap();
    assert_eq!(binding.profiles.classes(), swapped.classes());
    binding.profiles = swapped;
    assert_eq!(
        tx.commit(&mut world).err(),
        Some(CutoverError::ProfileBinding(
            ProfileBindingError::ProfileSet(expected, actual)
        ))
    );
    assert_eq!(world.world_binding(), before);
    assert_eq!(world.profile_set_id(), expected);
    assert!(world.migration_journal_stats().is_none());
    world.step(TickInput::new(100)).unwrap();
}

fn replace_step_and_gaps(state: &mut WorldState, other: &TrafficWorld) {
    assert_ne!(
        state.binding.stack_gaps_mm,
        other.state.binding.stack_gaps_mm
    );
    state.binding.config = other.config();
    state
        .binding
        .stack_gaps_mm
        .clone_from(&other.state.binding.stack_gaps_mm);
}

#[test]
fn both_cutovers_reject_coherent_step_and_gap_corruption_before_arming() {
    let mut world = installed_world_with_dt(BASE, "fixture://source", 4);
    let other = installed_world_with_dt(BASE, "fixture://other", 16);
    let before = world.world_binding();
    replace_step_and_gaps(&mut world.state, &other);
    let target = revision(BASE);
    let origin = *target.canonical_origin();
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(origin),
        LfcaOriginBinding::from_canonical_origin(origin),
        None,
        MigrationPolicyKind::SameRevisionRestore,
        before,
    );
    let error = CutoverError::ProfileBinding(ProfileBindingError::Step(4, 16));
    assert_eq!(
        world
            .cutover_same_revision(
                target,
                source_for(origin, "fixture://same"),
                &descriptor,
                &preflight_limits()
            )
            .err(),
        Some(error)
    );
    let target = revision(TARGET);
    let origin = *target.canonical_origin();
    let descriptor = descriptor_for(&world, origin, LFSD_BYTES);
    assert_eq!(
        world
            .prepare_cross_revision_cutover(
                target,
                source_for(origin, "fixture://new"),
                &descriptor,
                LFSD_BYTES,
                &preflight_limits(),
                &CutoverTransactionLimits::default()
            )
            .err(),
        Some(error)
    );
    assert_eq!(world.state.admin.migration_epoch, 0);
    assert!(world.migration_journal_stats().is_none());
    assert_eq!(world.world_binding(), before);
}

#[test]
fn promotion_rechecks_both_bindings_after_prepare() {
    let other = installed_world_with_dt(BASE, "fixture://other", 16);
    for damage_source in [true, false] {
        let mut world = installed_world_with_dt(BASE, "fixture://source", 4);
        let mut tx = prepare(
            &mut world,
            TARGET,
            LFSD_BYTES,
            &CutoverTransactionLimits::default(),
        );
        let before = world.world_binding();
        let damaged = if damage_source {
            &mut world.state
        } else {
            &mut tx.candidate.as_mut().unwrap().state
        };
        replace_step_and_gaps(damaged, &other);
        assert_eq!(
            tx.commit(&mut world).err(),
            Some(CutoverError::ProfileBinding(ProfileBindingError::Step(
                4, 16
            )))
        );
        assert_eq!(world.world_binding(), before);
        assert!(world.migration_journal_stats().is_none());
        if !damage_source {
            world.step(TickInput::new(4)).unwrap();
        }
    }
}
