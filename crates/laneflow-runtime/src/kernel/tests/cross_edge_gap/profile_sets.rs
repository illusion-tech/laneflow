//! 用同一路网和两档步长核对 LFPS 类别解析、叠放间距与搜索上界。
use super::*;
use crate::kernel::{entry_frontier::horizon_reach_mm, profile_bounds::ProfileSearchBounds};
use laneflow_compiler::{
    IidmVehicleProfileInput, ParticipantClassReference, VehicleProfileInput,
    profile_set::compile_profile_set,
};
use laneflow_static_contract::{ParticipantClassId, VehicleProfileId};
use laneflow_static_network::{
    CheckedParticipantProfileSet, ProfileClassError, ResolvedVehicleProfiles,
};

fn input(key: &str) -> VehicleProfileInput<'_> {
    VehicleProfileInput {
        vehicle_profile_key: key,
        participant_class: ParticipantClassReference::imported(NAMESPACE, "road-user"),
        geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
        iidm: IidmVehicleProfileInput {
            length_meters: CAR.length_m,
            desired_speed_meters_per_second: 13.,
            min_gap_meters: CAR.min_gap_m,
            time_headway_seconds: 1.5,
            max_acceleration_meters_per_second_squared: CAR.max_accel,
            comfortable_deceleration_meters_per_second_squared: 2.,
            emergency_deceleration_meters_per_second_squared: 4.,
        },
    }
}

fn read(inputs: &[VehicleProfileInput<'_>]) -> Arc<CheckedParticipantProfileSet> {
    let artifact = compile_profile_set("fleet", inputs, FormatLimits::HARD).unwrap();
    Arc::new(CheckedParticipantProfileSet::read(artifact.bytes(), FormatLimits::HARD).unwrap())
}

fn revision() -> Arc<SharedNetworkRevision> {
    compile_module(module(street(CLEAR_MM, FAR_MM, &[], &[CAR])))
}

#[test]
fn all_classes_must_resolve_but_vehicle_size_is_a_route_decision() {
    let revision = revision();
    let car = input("car");
    let mut extra = input("idle");
    extra.participant_class = ParticipantClassReference::local("missing");
    let unknown = |kind, key| derive_canonical_stable_id_v1(kind, "fleet", key).unwrap();
    let result = ResolvedVehicleProfiles::bind(&revision, read(&[car, extra]));
    assert_eq!(
        result.unwrap_err(),
        ProfileClassError::UnknownClass {
            vehicle: VehicleProfileId::from_untyped(unknown(EntityKind::VehicleProfile, "idle")),
            class: ParticipantClassId::from_untyped(unknown(
                EntityKind::ParticipantClass,
                "missing"
            )),
        }
    );
    extra.participant_class = car.participant_class;
    extra.iidm.length_meters = 7.0;
    let resolved = ResolvedVehicleProfiles::bind(&revision, read(&[car, extra])).unwrap();
    assert_eq!(resolved.network_revision(), revision.network_revision());
    assert_eq!(resolved.classes().len(), 2);
    let larger = resolved
        .profile_set()
        .profiles()
        .iter()
        .find(|p| p.length_mm() == 7000)
        .unwrap();
    let ordinal = resolved.profile_set().ordinal(larger.id()).unwrap();
    assert_eq!(resolved.get(ordinal).unwrap().length_mm(), 7000);
    assert!(resolved.get(VehicleProfileOrdinal::from_raw(2)).is_none());
    let first = laneflow_static_contract::LaneEdgeOrdinal::from_raw(0);
    let traffic = revision.traffic();
    assert!(
        traffic
            .lane_design(first)
            .unwrap()
            .admit(traffic.vehicle_minimums(), larger.dimensions())
            .is_err()
    );
    let empty = ResolvedVehicleProfiles::bind(&revision, read(&[])).unwrap();
    assert_eq!(empty.vehicles().len(), 0);
}

#[test]
fn retained_binding_counts_private_classes_and_gaps_once_per_world() {
    let revision = revision();
    let retained = |n: usize| {
        let keys: Vec<_> = (0..n).map(|i| format!("car-{i}")).collect();
        let rows: Vec<_> = keys.iter().map(|key| input(key)).collect();
        let set = read(&rows);
        let scene = Scene::install_set(Arc::clone(&revision), (), 4, 1, Arc::clone(&set));
        let other =
            Scene::install_identified(Arc::clone(&revision), (), 16, 1, set, WorldId::new(1_843));
        let shared = scene.world.profiles().profile_set();
        assert!(Arc::ptr_eq(shared, other.world.profiles().profile_set()));
        let expected = size_of_val(shared.profiles()) as u64;
        for world in [&scene.world, &other.world] {
            let ledger = world.state.retained_memory();
            assert_eq!(ledger.shared_profile_set, expected);
            assert_eq!(ledger.shared_network, revision.retained_logical_bytes());
        }
        let binding = &scene.world.state.binding;
        let arrays = std::mem::size_of_val(binding.profiles.classes())
            + std::mem::size_of_val(&*binding.stack_gaps_mm);
        assert_eq!(binding.profiles.classes().len(), n);
        (binding.retained_logical_bytes(), arrays as u64)
    };
    let (empty, _) = retained(0);
    for count in [1, 256] {
        let (bytes, arrays) = retained(count);
        assert_eq!(bytes - empty, arrays);
    }
}

#[test]
fn empty_profiles_clear_the_rest_search_bound_and_reused_gaps() {
    let road = revision();
    let car = read(&[input("car")]);
    let scene = Scene::install_set(Arc::clone(&road), (), 4, 1, car);
    let binding = &scene.world.state.binding;
    assert_eq!(binding.profile_bounds.rest_reach_mm, 2_192);
    let mut gaps = binding.stack_gaps_mm.to_vec();
    let empty = ProfileSearchBounds::from_profiles(
        road.traffic(),
        binding.config,
        std::iter::empty(),
        &mut gaps,
    );
    assert!(gaps.is_empty());
    assert_eq!(empty.rest_reach_mm, 0);
    assert_eq!(empty.follower_bumper_mm, 0);
    assert_eq!(empty.chain_reach_mm(1_000), 0);
    drop(scene);
    let installed = Scene::install_set(road, (), 4, 1, read(&[]));
    assert_eq!(installed.world.state.binding.profile_bounds, empty);
}

#[test]
fn step_specific_gaps_match_the_world_and_only_the_idle_profile_expands_search() {
    let revision = revision();
    let traffic = revision.traffic();
    let set = read(&[input("car")]);
    let car = set.profiles()[0].id();
    let original_revision = revision.network_revision();
    let first = ResolvedVehicleProfiles::bind(&revision, Arc::clone(&set)).unwrap();
    let other = ResolvedVehicleProfiles::bind(&revision, Arc::clone(&set)).unwrap();
    assert!(Arc::ptr_eq(first.profile_set(), other.profile_set()));
    assert!(!std::ptr::eq(first.classes(), other.classes()));
    // 选一个排序在 car 之前的键，使在用车型的序号确实发生移动。
    let key = (0..100)
        .map(|i| format!("idle-{i}"))
        .find(|k| {
            let id = derive_canonical_stable_id_v1(EntityKind::VehicleProfile, "fleet", k).unwrap();
            id < car.into_untyped()
        })
        .unwrap();
    let mut idle = input(&key);
    idle.iidm.min_gap_meters = 30.;
    idle.iidm.max_acceleration_meters_per_second_squared = 8.;
    let extended = ResolvedVehicleProfiles::bind(&revision, read(&[input("car"), idle])).unwrap();
    let shifted = extended.profile_set().ordinal(car).unwrap();
    assert_eq!(shifted.raw(), 1);
    assert_eq!(extended.profile_set().get(shifted), set.profiles().first());
    assert_ne!(extended.profile_set().id(), set.id());
    assert_eq!(extended.network_revision(), original_revision);

    for (delta_ms, expected, profiles) in [(4, 2190, &first), (16, 2043, &other)] {
        let scene = Scene::install_set(Arc::clone(&revision), (), delta_ms, 1, Arc::clone(&set));
        let config = scene.world.state.binding.config;
        let mut gaps = Vec::new();
        let base =
            ProfileSearchBounds::from_profiles(traffic, config, profiles.vehicles(), &mut gaps);
        assert_eq!(gaps, [expected]);
        assert_eq!(&*scene.world.state.binding.stack_gaps_mm, gaps);
        assert_eq!(scene.world.state.binding.profile_bounds, base);
        let larger =
            ProfileSearchBounds::from_profiles(traffic, config, extended.vehicles(), &mut gaps);
        assert_eq!(gaps[shifted.index()], expected);
        assert!(larger.rest_reach_mm > base.rest_reach_mm);
        assert!(larger.follower_bumper_mm > base.follower_bumper_mm);
        let speed = *traffic
            .lane_speed_limits_millimetres_per_second()
            .iter()
            .max()
            .unwrap();
        // 对照逐车型直接取最大值，含时窗为零和计算结果饱和两端。
        for horizon_ms in [0, 1, 16, 1000, 12345, u64::MAX] {
            let travel = extended
                .vehicles()
                .map(|v| horizon_reach_mm(speed, v.max_accel(), horizon_ms))
                .fold(0.0_f64, f64::max);
            let body = extended
                .vehicles()
                .map(|v| {
                    let window =
                        crate::kernel::held_approach::rest_window_mm(v, delta_ms as f32 / 1000.)
                            .unwrap();
                    (v.length_mm() + v.min_gap_mm()).max(window as u32)
                })
                .max()
                .unwrap();
            assert_eq!(
                larger.chain_reach_mm(horizon_ms),
                (travel.ceil() as u32).saturating_add(body)
            );
        }
    }
}

#[test]
fn audit_checks_each_world_including_its_idle_rows_and_independent_time_step() {
    use crate::{ProfileAuditError as Audit, ProfileBindingError as Error};
    use laneflow_static_contract::{ExactByteLength, ParticipantClassOrdinal};
    use laneflow_static_network::ProfileSetExpectation;
    let road = revision();
    let fresh = revision();
    let mut idle = input("idle");
    idle.iidm.min_gap_meters = 30.;
    let rows = [input("car"), idle];
    let artifact = compile_profile_set("fleet", &rows, FormatLimits::HARD).unwrap();
    let expected = ProfileSetExpectation {
        length: ExactByteLength::new(artifact.bytes().len() as u64),
        digest: artifact.object_digest(),
        id: artifact.id(),
    };
    let set = read(&rows);
    let install = |ms| {
        Scene::install_identified(
            Arc::clone(&road),
            (),
            ms,
            1,
            Arc::clone(&set),
            WorldId::new(ms),
        )
        .world
    };
    let mut first = install(4);
    let other = install(16);
    assert!(Arc::ptr_eq(&first.revision(), &other.revision()));
    assert!(Arc::ptr_eq(
        first.profiles().profile_set(),
        other.profiles().profile_set()
    ));
    let car = set
        .ordinal(read(&[input("car")]).profiles()[0].id())
        .unwrap()
        .index();
    assert_eq!(first.state.binding.stack_gaps_mm[car], 2190);
    assert_eq!(other.state.binding.stack_gaps_mm[car], 2043);
    let valid_gaps = first.state.binding.stack_gaps_mm.clone();
    assert_ne!(valid_gaps[0], valid_gaps[1]);
    let audit = |world: &TrafficWorld, ms| {
        world.audit_profile_binding(&fresh, artifact.bytes(), expected, FormatLimits::HARD, ms)
    };
    audit(&first, 4).unwrap();
    audit(&other, 16).unwrap();
    // 只替换管理侧留存的对象。两份 LFPS 的标识、内容和派生表均相同。
    let copy = read(&rows);
    assert_eq!(copy.id(), set.id());
    assert!(!Arc::ptr_eq(&copy, &set));
    let original = std::mem::replace(
        &mut first.state.admin,
        crate::admin::state::AdministrativeState::new(4, &copy),
    );
    assert!(matches!(
        audit(&first, 4),
        Err(Audit::Binding(Error::ProfileSetInstance))
    ));
    first.state.admin = original;
    audit(&first, 4).unwrap();
    assert!(matches!(
        audit(&first, 16),
        Err(Audit::Binding(Error::Step(16, 4)))
    ));
    let independently_resolved = ResolvedVehicleProfiles::bind(&fresh, read(&rows)).unwrap();
    let class_table = first.profiles().classes().to_vec();
    for i in 0..2 {
        let id = set.profiles()[i].id();
        let mut damaged = class_table.clone();
        damaged[i] = ParticipantClassOrdinal::from_raw(7);
        assert!(
            matches!(first.state.binding.check_profile_tables(&fresh,&independently_resolved,&damaged),Err(Error::Vehicle("类别",v,0,7)) if v==id)
        );
        first.state.binding.stack_gaps_mm[i] += 1;
        assert!(
            matches!(audit(&first,4),Err(Audit::Binding(Error::Vehicle("叠放间距",v,want,got))) if v == id && want == valid_gaps[i] && got == want + 1)
        );
        first.state.binding.stack_gaps_mm[i] -= 1;
    }
    assert_eq!(
        first.state.binding.check_profile_tables(
            &fresh,
            &independently_resolved,
            &class_table[..1]
        ),
        Err(Error::Length("类别", 2, 1))
    );
    first.state.binding.stack_gaps_mm.swap(0, 1);
    assert!(matches!(
        audit(&first, 4),
        Err(Audit::Binding(Error::Vehicle("叠放间距", id, want, got)))
            if id == set.profiles()[0].id() && want == valid_gaps[0] && got == valid_gaps[1]
    ));
    first.state.binding.stack_gaps_mm.swap(0, 1);
    let saved = std::mem::replace(
        &mut first.state.binding.stack_gaps_mm,
        Box::new([valid_gaps[0]]),
    );
    assert!(matches!(
        audit(&first, 4),
        Err(Audit::Binding(Error::Length("叠放间距", 2, 1)))
    ));
    first.state.binding.stack_gaps_mm = saved;
    let valid = first.state.binding.profile_bounds;
    for field in [
        "follower_bumper_mm",
        "rest_reach_mm",
        "max_speed_mm_s",
        "max_accel_m_s2",
        "chain_body_mm",
    ] {
        let bounds = &mut first.state.binding.profile_bounds;
        match field {
            "follower_bumper_mm" => bounds.follower_bumper_mm += 1,
            "rest_reach_mm" => bounds.rest_reach_mm += 1,
            "max_speed_mm_s" => bounds.max_speed_mm_s += 1,
            "max_accel_m_s2" => {
                bounds.max_accel_m_s2 = f32::from_bits(bounds.max_accel_m_s2.to_bits() + 1)
            }
            _ => bounds.chain_body_mm += 1,
        }
        assert!(
            matches!(audit(&first,4),Err(Audit::Binding(Error::Bound(item,_,_))) if item==field)
        );
        first.state.binding.profile_bounds = valid;
    }
    first.state.binding.config = other.config();
    first
        .state
        .binding
        .stack_gaps_mm
        .clone_from(&other.state.binding.stack_gaps_mm);
    assert!(matches!(
        audit(&first, 4),
        Err(Audit::Binding(Error::Step(4, 16)))
    ));
    audit(&other, 16).unwrap();
}

fn with_idle_before_car() -> Arc<CheckedParticipantProfileSet> {
    let car = read(&[input("car")]).profiles()[0].id();
    let key = (0..100)
        .map(|n| format!("idle-{n}"))
        .find(|key| {
            derive_canonical_stable_id_v1(EntityKind::VehicleProfile, "fleet", key).unwrap()
                < car.into_untyped()
        })
        .unwrap();
    let mut idle = input(&key);
    idle.iidm.min_gap_meters = 30.;
    idle.iidm.max_acceleration_meters_per_second_squared = 8.;
    read(&[input("car"), idle])
}

#[test]
fn wider_search_keeps_follower_admission_identical_after_renumbering() {
    use crate::kernel::placement::{follower_candidates, reset_follower_candidates};
    use crate::{
        LeaveParkingTarget, ParkedVehicleSpawnInput, ParkingTarget, VirtualExitAnchorSelector,
    };

    const LENGTH: u32 = 1_600_000;
    const EXIT: u32 = 1_400_000;
    let mut network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
    network.roads.push(("plain", 0., metres(0, LENGTH)));
    network.parking.push(("plain", metres(0, EXIT)));
    let road = compile_module(module(network));
    let base = read(&[input("car")]);
    let expanded = with_idle_before_car();
    let id = base.profiles()[0].id();
    assert_ne!(base.ordinal(id), expanded.ordinal(id));
    let install = |set: &Arc<CheckedParticipantProfileSet>| {
        Scene::install_set(Arc::clone(&road), (), 100, 1, Arc::clone(set))
    };
    let reach = |set| {
        install(set)
            .world
            .state
            .binding
            .profile_bounds
            .follower_bumper_mm
    };
    let extra_gap = reach(&base) + 1;
    assert!(extra_gap < reach(&expanded));
    let trace = |set: &Arc<CheckedParticipantProfileSet>, gap: u32, candidates: u64| {
        let mut scene = install(set);
        let profile = set.ordinal(id).unwrap();
        let (candidate, _) = scene.input_on(&["plain"], profile.raw(), EXIT, 0);
        let route = candidate.route();
        let spawn =
            |at, speed| VehicleSpawnInput::new(profile, route, 0, at, speed).with_open_entrance();
        let finished = scene.world.spawn_vehicle(spawn(LENGTH - 1, 4_000)).unwrap();
        scene
            .until(10_000, |s| {
                s.world.vehicle(finished).unwrap().status() == VehicleStatus::Completed
            })
            .expect("完成车辆须仍可供替换");
        let parked = scene
            .world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(profile, route, 0, 0),
                ParkingTarget::VirtualPool(FACILITY),
            )
            .unwrap();
        let follower = scene
            .world
            .spawn_vehicle(spawn(EXIT - CAR_MM - gap, 4_000))
            .unwrap();
        let before = scene.world.capture_snapshot().unwrap();
        reset_follower_candidates();
        let spawned = scene.world.spawn_vehicle(candidate);
        assert_eq!(follower_candidates(), candidates);
        if let Ok(vehicle) = spawned {
            scene.world.despawn_vehicle(vehicle).unwrap();
        } else {
            assert_eq!(spawned, Err(SpawnError::UnsafeFollower { follower }));
            assert_eq!(before, scene.world.capture_snapshot().unwrap());
        }
        reset_follower_candidates();
        let replaced = scene.world.replace_completed_vehicle(finished, candidate);
        assert_eq!(follower_candidates(), candidates);
        if let Ok(record) = replaced {
            scene.world.despawn_vehicle(record.new).unwrap();
        } else {
            assert_eq!(replaced, Err(ReplaceError::UnsafeFollower { follower }));
            assert_eq!(before, scene.world.capture_snapshot().unwrap());
        }
        let before_leave = scene.world.capture_snapshot().unwrap();
        let left = scene.world.leave_parking(
            parked.vehicle,
            LeaveParkingTarget::VirtualPool {
                facility: FACILITY,
                route,
                exit_anchor: VirtualExitAnchorSelector::from_raw(0),
                exit_route_occurrence: 0,
            },
        );
        if left.is_err() {
            assert_eq!(left, Err(ParkingError::LeaveUnsafeFollower { follower }));
            assert_eq!(before_leave, scene.world.capture_snapshot().unwrap());
        }
        assert_eq!(spawned.is_ok(), replaced.is_ok());
        let committed = scene.digest();
        scene.step();
        (
            spawned,
            replaced,
            left,
            committed,
            scene.world.latest_transition_events().to_vec(),
            scene.digest(),
        )
    };
    // 后车 4 m/s，以 4 m/s² 制动，首拍 100 ms 走 380 mm，刹停共走 2,000 mm。
    // 两条准入边界还需加 2,000 mm 最小间距和 1 mm 余量。最后一组仅扩大后才搜到后车。
    for (gap, admit, leave) in [
        (2_380, false, false),
        (2_381, true, false),
        (4_000, true, false),
        (4_001, true, true),
        (extra_gap, true, true),
    ] {
        let expected = trace(&base, gap, u64::from(gap != extra_gap));
        assert_eq!(expected.0.is_ok(), admit, "gap={gap}");
        assert_eq!(expected.2.is_ok(), leave, "gap={gap}");
        assert_eq!(trace(&expanded, gap, 1), expected, "gap={gap}");
    }
}

#[test]
fn mixed_profiles_after_a_leading_hole_survive_cutover_and_cold_restore() {
    let network = || street(CLEAR_MM, FAR_MM, &[], &[CAR, SLOW]);
    let cars = [
        (CROSS, 0, 40_000, 0),
        (OWN, 1, 10_000, 0),
        (CROSS, 0, 10_000, 0),
        (OWN, 1, 100_000, 0),
    ];
    let (mut moved, revision) = revise(network(), retimed(network()), &cars);
    let mut direct = bench(retimed(network()), 100, 1, &cars);
    for scene in [&mut moved, &mut direct] {
        scene.world.despawn_vehicle(scene.cars[0].vehicle).unwrap();
        // 首个有效行用序号 1，中间的序号 0 须独立取值，末行再用序号 1。
        // 三车均从静止自由加速，一拍的速度只取决于各自的最大加速度。
        scene.step();
        assert_eq!([1, 2, 3].map(|i| scene.speed_mm_s(i)), [50, 150, 50]);
    }

    let transaction = moved.prepare(&revision).unwrap();
    let _ = transaction.commit(&mut moved.world).unwrap();
    let mut cold = reload(&moved, &moved.world.capture_snapshot().unwrap()).unwrap();
    for _ in 0..20 {
        moved.step();
        direct.step();
        cold.step();
        assert_eq!(moved.digest(), cold.digest());
        for i in 1..=3 {
            assert_eq!(moved.front_mm(i), direct.front_mm(i));
            assert_eq!(moved.speed_mm_s(i), direct.speed_mm_s(i));
        }
    }
}

#[test]
fn restore_binds_content_and_replay_also_binds_unused_profiles() {
    use crate::SnapshotRestoreError as Error;
    let road = revision();
    let base = read(&[input("car")]);
    let expanded = with_idle_before_car();
    let id = base.profiles()[0].id();
    assert_eq!(expanded.ordinal(id).unwrap().raw(), 1);
    let mut scene = Scene::install_set(Arc::clone(&road), (), 100, 1, Arc::clone(&base));
    let empty = scene.world.capture_snapshot().unwrap();
    assert!(empty.used_profiles().is_empty());
    scene.place((OWN, 0, STOP_MM, 0));
    scene.step();
    let saved = scene.world.capture_snapshot().unwrap();
    assert_eq!(
        saved.used_profiles(),
        &[(id, base.profiles()[0].content_digest())]
    );
    let trace = |world: &mut TrafficWorld| {
        (0..80)
            .map(|_| {
                world.step(TickInput::new(100)).unwrap();
                (
                    world.latest_transition_events().to_vec(),
                    crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let source = scene.world.committed_source().clone();
    let config = scene.world.config();
    let original_gap = scene.world.state.binding.stack_gaps_mm[0];
    let initial_trace = trace(&mut scene.world);
    drop(scene);
    let load = |snapshot: &crate::CapturedSnapshot, set: Arc<CheckedParticipantProfileSet>| {
        crate::restore_lfrs(
            &crate::encode_lfrs(snapshot),
            revision(),
            set,
            source.clone(),
            config,
            ExecutionConfig::new(std::num::NonZeroU32::MIN),
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        )
    };
    assert_eq!(
        load(&empty, Arc::clone(&expanded))
            .unwrap()
            .check_replay_profiles(),
        Err(Error::ReplayProfileSetMismatch)
    );
    load(&saved, Arc::clone(&base))
        .unwrap()
        .check_replay_profiles()
        .unwrap();
    let restored = load(&saved, Arc::clone(&expanded)).unwrap();
    assert_eq!(
        restored.check_replay_profiles(),
        Err(Error::ReplayProfileSetMismatch)
    );
    assert_eq!(
        restored.world().state.binding.stack_gaps_mm[1],
        original_gap
    );
    let shifted = restored.world().capture_snapshot().unwrap();
    assert_eq!(shifted.used_profiles(), saved.used_profiles());
    assert_ne!(shifted.profile_set_id(), saved.profile_set_id());
    assert_eq!(
        crate::deterministic_state_digest(&shifted).unwrap(),
        crate::deterministic_state_digest(&saved).unwrap()
    );
    let resumed_trace = trace(&mut restored.into_world());
    assert_eq!(initial_trace, resumed_trace);
    let back = load(&shifted, Arc::clone(&base)).unwrap();
    assert_eq!(back.world().capture_snapshot().unwrap(), saved);
    drop(back);
    let mut changed = input("car");
    changed.iidm.time_headway_seconds += 0.1;
    assert!(matches!(load(&saved,read(&[changed])),Err(Error::ChangedUsedProfile(v)) if v==id));
    assert!(
        matches!(load(&saved,read(&[input("other")])),Err(Error::MissingUsedProfile(v)) if v==id)
    );
    let mut missing = saved.clone();
    missing.used_profiles.clear();
    let mut duplicate = saved.clone();
    duplicate.used_profiles.push(saved.used_profiles[0]);
    let mut excess = saved.clone();
    let idle = &expanded.profiles()[0];
    excess
        .used_profiles
        .insert(0, (idle.id(), idle.content_digest()));
    for damaged in [&missing, &excess, &duplicate] {
        assert!(matches!(
            load(damaged, Arc::clone(&expanded)),
            Err(Error::InvalidUsedProfiles)
        ));
    }
}

#[test]
fn replay_requires_the_same_set_even_when_commands_leave_no_profile_in_either_snapshot() {
    use crate::SnapshotRestoreError;
    let set = with_idle_before_car();
    let mut scene = Scene::install_set(revision(), (), 100, 1, Arc::clone(&set));
    let unchanged_car = read(&[input("car")]);
    let before = scene.world.capture_snapshot().unwrap();
    let (attempt, _) = scene.input_on(OWN, 0, 10_000, 0);
    let vehicle = scene.world.spawn_vehicle(attempt).unwrap();
    assert_eq!(scene.world.spawn_vehicle(attempt), Err(SpawnError::Overlap));
    assert_eq!(
        scene.world.capture_snapshot().unwrap().used_profiles()[0].0,
        set.profiles()[0].id()
    );
    scene.world.despawn_vehicle(vehicle).unwrap();
    let (invalid, _) = scene.input_on(OWN, 2, 10_000, 0);
    assert!(scene.world.spawn_vehicle(invalid).is_err());
    let after = scene.world.capture_snapshot().unwrap();
    let source = scene.world.committed_source().clone();
    let config = scene.world.config();
    drop(scene);
    for point in [&before, &after] {
        assert!(point.used_profiles().is_empty());
        let load = |profiles| {
            crate::restore_lfrs(
                &crate::encode_lfrs(point),
                revision(),
                profiles,
                source.clone(),
                config,
                ExecutionConfig::new(std::num::NonZeroU32::MIN),
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
            )
            .unwrap()
        };
        load(Arc::clone(&set)).check_replay_profiles().unwrap();
        assert_eq!(
            load(Arc::clone(&unchanged_car)).check_replay_profiles(),
            Err(SnapshotRestoreError::ReplayProfileSetMismatch)
        );
    }
}
