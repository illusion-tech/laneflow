//! 在发布工具退出后的独立进程中恢复。传输内容只有发布清单中的精确身份、
//! LFCA、借道几何结果、LFPS、LFRS 和用于逐拍核对的期望摘要。
use super::*;
use crate::{EditableDiffBase, RoadEditingState, RoadEditingStateModule};
use laneflow_static_contract::{ExactByteLength, Sha256Digest};
use std::io::{Read, Write};

fn no_timing(mut setup: WorldInstallInput, geometry: fixtures::FixtureProof) -> WorldInstallInput {
    let evidence = BorrowedTurnEvidence::with_geometry(&setup, geometry, |_| None);
    setup.source = setup.source.with_borrowed_turn_evidence(Arc::new(evidence));
    setup
}

fn digest(world: &TrafficWorld) -> [u8; 32] {
    world
        .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
        .unwrap()
        .into_bytes()
}

fn child() {
    let mut pipe = std::io::stdin().lock();
    let mut next = || {
        let mut length = [0; 8];
        pipe.read_exact(&mut length).unwrap();
        let n = usize::try_from(u64::from_le_bytes(length)).unwrap();
        assert!(n <= 1 << 20);
        let mut bytes = vec![0; n];
        pipe.read_exact(&mut bytes).unwrap();
        bytes
    };
    let manifest = next();
    let identity = |offset: usize| FileIdentity {
        length: ExactByteLength::new(u64::from_le_bytes(
            manifest[offset..offset + 8].try_into().unwrap(),
        )),
        digest: Sha256Digest::from_bytes(manifest[offset + 8..offset + 40].try_into().unwrap()),
    };
    let network = next();
    let data = next();
    let (root, geometry) = fixtures::build_published(
        &network,
        identity(0),
        fixtures::GeometryInput {
            bytes: &data,
            expected: identity(40),
            byte_limit: MAX_BYTES,
        },
        laneflow_format::FormatLimits::HARD,
        build_options(),
    )
    .unwrap();
    drop((network, data));
    let fleet = test_profiles::read(&next());
    let setup = no_timing(published_input(root, fleet, 3, STEP), geometry);
    let mut world = crate::restore_lfrs(
        &next(),
        setup.revision,
        setup.profiles,
        setup.source,
        setup.config,
        setup.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .unwrap()
    .into_world();
    assert!(
        !world
            .state
            .conflict_read()
            .committed_reservations()
            .is_empty()
    );
    let states = next();
    assert!(states.len() >= 64 && states.len().is_multiple_of(32));
    for (i, expected) in states.as_chunks::<32>().0.iter().enumerate() {
        if i != 0 {
            world.step(TickInput::new(STEP)).unwrap();
        }
        assert_eq!(digest(&world).as_slice(), expected, "冷读后第 {i} 拍");
    }
    assert!(
        world
            .state
            .conflict_read()
            .committed_reservations()
            .is_empty()
    );
    assert!(world.state.conflict_read().duties().is_empty());
    println!("cold-read-ok {}", states.len() / 32);
}

#[test]
fn cold_read_recovers_a_committed_turn_without_the_compiler() {
    const CHILD: &str = "LFRT_BORROWED_GEOMETRY_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return child();
    }

    let trial = compile(&revisions::timed_source(14_000));
    let network = trial.objects().artifacts[0].to_vec();
    let record = trial.geometry_record(MAX_BYTES).unwrap();
    let mut manifest = Vec::new();
    for file in [&network, &record] {
        let identity = FileIdentity::of(file);
        manifest.extend_from_slice(&identity.length.get().to_le_bytes());
        manifest.extend_from_slice(identity.digest.as_bytes());
    }
    let mut car = test_profiles::car("car", "motor");
    car.iidm.max_acceleration_meters_per_second_squared = 4.5;
    let fleet = laneflow_compiler::profile_set::compile_profile_set(
        MODULE,
        &[car],
        laneflow_format::FormatLimits::HARD,
    )
    .unwrap();
    let mut world =
        TrafficWorld::install(input(&trial, test_profiles::read(fleet.bytes()), 1)).unwrap();
    let route = register(&mut world, &trial)[0];
    let vehicle = spawn(&mut world, route, 0, 35_990, 4_000);
    drop(trial);
    world.step(TickInput::new(STEP)).unwrap();
    assert!(world.conflict_reservation(vehicle).is_some());
    let saved = crate::encode_lfrs(&world.capture_snapshot().unwrap());
    let mut states = digest(&world).to_vec();
    for _ in 0..400 {
        world.step(TickInput::new(STEP)).unwrap();
        states.extend_from_slice(&digest(&world));
        if world.vehicle(vehicle).unwrap().status() == VehicleStatus::Completed {
            break;
        }
    }
    assert_eq!(
        world.vehicle(vehicle).unwrap().status(),
        VehicleStatus::Completed
    );
    drop(world);

    let mut process = std::process::Command::new(std::env::current_exe().unwrap())
        .env(CHILD, "1")
        .arg("borrowed_driving::delivery::cold_read_recovers_a_committed_turn_without_the_compiler")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    for bytes in [
        manifest.as_slice(),
        &network,
        &record,
        fleet.bytes(),
        &saved,
        &states,
    ] {
        input
            .write_all(&(bytes.len() as u64).to_le_bytes())
            .unwrap();
        input.write_all(bytes).unwrap();
    }
    drop(input);
    let output = process.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && log.contains(&format!("cold-read-ok {}", states.len() / 32)),
        "{log}"
    );
    eprintln!(
        "冷读对拍 {} 个状态，几何结果 {} 字节，LFCA {} 字节",
        states.len() / 32,
        record.len(),
        network.len()
    );
}

// 读取存档只取回作者输入与 LFRE。LFCA、几何结果和差异基线均由本次编制取得。
fn state(trial: &Trial) -> RoadEditingState {
    let docs = trial.objects();
    let mut modules = vec![RoadEditingStateModule::new(
        turn::DOCUMENT.into(),
        docs.main.to_vec(),
    )];
    if let Some(bytes) = docs.corridor {
        modules.push(RoadEditingStateModule::new(
            turn::CORRIDOR.into(),
            bytes.to_vec(),
        ));
    }
    RoadEditingState::try_new(modules).unwrap()
}

fn replay_saved(j: &Junction, state: &RoadEditingState) -> Result<Trial, turn::Failure> {
    turn::replay_modules(
        j,
        state
            .modules()
            .iter()
            .map(|m| (m.source_document_key(), m.source_bytes())),
        &CompileProfile::single_network_1m_stable_entities(),
        u64::MAX,
    )
}

fn editable(t: &Trial, state: RoadEditingState, workers: u32) -> WorldInstallInput {
    let docs = t.objects();
    let built = rebuild_with_sources(t, docs).unwrap();
    assert_eq!(state, self::state(t));
    let diff_base =
        EditableDiffBase::try_new(docs.artifacts[0].to_vec(), *built.root.canonical_origin())
            .unwrap();
    let mut setup = published_input(built.root, revisions::vehicles(), workers, STEP);
    setup.source = CommittedNetworkSource::Editable { state, diff_base };
    no_timing(setup, built.proof)
}

#[test]
fn editable_restore_rebuilds_geometry_and_diff_base_from_the_author_and_lfre_only() {
    let j = revisions::timed_source(14_000);
    let t = compile(&j);
    let saved = state(&t);
    let mut world = TrafficWorld::install(editable(&t, saved.clone(), 1)).unwrap();
    let route = register(&mut world, &t)[0];
    let car = spawn(&mut world, route, 0, 35_990, 4_000);
    drop(t);
    world.step(TickInput::new(STEP)).unwrap();
    assert!(world.conflict_reservation(car).is_some());
    let snapshot = world.capture_snapshot().unwrap();
    let rebuilt = replay_saved(&j, &saved).unwrap();
    let mut resumed = matrix::resume_input(&snapshot, editable(&rebuilt, saved.clone(), 3));
    let CommittedNetworkSource::Editable { diff_base, .. } = resumed.committed_source() else {
        panic!("丢失可编辑来源")
    };
    assert_eq!(diff_base.lfca_bytes(), rebuilt.objects().artifacts[0]);
    let mut wrong = j.clone();
    wrong.pavement.max[1] -= 1;
    assert!(matches!(
        replay_saved(&wrong, &saved),
        Err(turn::Failure::Stale)
    ));
    for _ in 0..400 {
        world.step(TickInput::new(STEP)).unwrap();
        resumed.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&world, &resumed);
        if world.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            assert!(
                resumed
                    .state
                    .conflict_read()
                    .committed_reservations()
                    .is_empty()
            );
            return;
        }
    }
    panic!("编辑来源重建后车辆没有完成");
}

#[test]
fn committed_vehicle_changes_source_and_revision_without_resetting_its_window() {
    let [a, b, c] = [16_000, 14_000, 15_000].map(revisions::timed_source);
    let start = compile(&a);
    let saved = state(&start);
    let same = replay_saved(&a, &saved).unwrap();
    let published = compile(&b);
    let saved_c = state(&compile(&c));
    let last = replay_saved(&c, &saved_c).unwrap();
    let mut world = TrafficWorld::install(input(&start, revisions::vehicles(), 1)).unwrap();
    let route = register(&mut world, &start)[0];
    let car = spawn(&mut world, route, 0, 35_990, 4_000);
    world.step(TickInput::new(STEP)).unwrap();
    let window = world.state.clearance_windows(car).unwrap();
    assert_eq!(window.original.deadline_ms, 16_000);
    let target = editable(&same, saved.clone(), 1);
    let descriptor = crate::NetworkRevisionCutoverDescriptor::new(
        crate::LfcaOriginBinding::from_canonical_origin(*world.revision().canonical_origin()),
        crate::LfcaOriginBinding::from_canonical_origin(*target.revision.canonical_origin()),
        None,
        crate::MigrationPolicyKind::SameRevisionRestore,
        world.world_binding(),
    );
    let _events = world
        .cutover_same_revision(
            target.revision,
            target.source,
            &descriptor,
            &crate::CutoverPreflightLimits::new(1 << 20),
        )
        .unwrap();
    assert!(matches!(
        world.committed_source(),
        CommittedNetworkSource::Editable { .. }
    ));
    assert_eq!(world.state.clearance_windows(car), Some(window));
    assert!(world.conflict_reservation(car).is_some());
    let mut cold = matrix::resume_input(
        &world.capture_snapshot().unwrap(),
        editable(&same, saved, 3),
    );
    for (from, to, use_editor) in [(&same, &published, false), (&published, &last, true)] {
        let diff = to.diff_from(from).unwrap();
        let setup = |workers| {
            if use_editor {
                editable(to, saved_c.clone(), workers)
            } else {
                input(to, revisions::vehicles(), workers)
            }
        };
        for w in [&mut world, &mut cold] {
            let mut tx = revisions::prepare_input(w, setup(1), &diff).unwrap();
            w.step(TickInput::new(STEP)).unwrap();
            tx.pump(w).unwrap();
            let _events = tx.commit(w).unwrap();
            assert_eq!(
                matches!(
                    w.committed_source(),
                    CommittedNetworkSource::Editable { .. }
                ),
                use_editor
            );
            let handle = w.state.committed.live_order[0];
            assert!(w.conflict_reservation(handle).is_some());
            let windows = w.state.clearance_windows(handle).unwrap();
            assert_eq!(windows.original, window.original);
            assert_eq!(windows.deadline(), 14_000);
        }
        let snapshot = matrix::equal(&world, &cold);
        cold = matrix::resume_input(&snapshot, setup(3));
    }
    for tick in 4..=400 {
        for w in [&mut world, &mut cold] {
            w.step(TickInput::new(STEP)).unwrap();
        }
        matrix::equal(&world, &cold);
        let vehicle = world.vehicle(car).unwrap();
        let occupied = front(&last, 0, vehicle) - 4_500 < last.paths()[0].clear_mm;
        assert_eq!(world.conflict_reservation(car).is_some(), occupied);
        assert_eq!(world.state.clearance_windows(car).is_some(), occupied);
        if vehicle.status() == VehicleStatus::Completed {
            assert!(!occupied && world.state.conflict_read().duties().is_empty());
            eprintln!(
                "同版换来源、两次跨版和三次冷恢复，原期限 16000，最紧期限 14000，第 {tick} 拍行驶完成"
            );
            return;
        }
    }
    panic!("切换来源后车辆未完成");
}

#[test]
fn both_modules_are_mandatory_and_cannot_be_replaced_by_a_similar_published_map() {
    let j = windows::facility(30_000, false);
    let t = compile(&j);
    let saved = state(&t);
    assert_eq!(saved.module_count(), 2);
    let replayed = replay_saved(&j, &saved).unwrap();
    assert_eq!(replayed.objects(), t.objects());
    let (_, published) = rebuild(&t);
    let editable = rebuild_with_sources(&replayed, replayed.objects()).unwrap();
    assert_eq!(published.binding(), editable.proof.binding());
    let a = t.objects();
    let limits = CompileProfile::single_network_1m_stable_entities();
    let main = (turn::DOCUMENT, a.main);
    let corridor = (turn::CORRIDOR, a.corridor.unwrap());
    for modules in [
        vec![],
        vec![main],
        vec![corridor],
        vec![main, main],
        vec![main, corridor, corridor],
        vec![main, ("wrong", corridor.1)],
        vec![(main.0, corridor.1), (corridor.0, main.1)],
    ] {
        assert!(matches!(
            turn::replay_modules(&j, modules, &limits, u64::MAX),
            Err(turn::Failure::Stale)
        ));
    }
    let changed = windows::facility(40_000, false);
    assert!(matches!(
        replay_saved(&changed, &saved),
        Err(turn::Failure::Stale)
    ));
}

#[test]
fn the_asset_key_and_editable_origin_cannot_be_swapped_even_without_cars() {
    let j = revisions::timed_source(14_000);
    let t = compile(&j);
    let mut a = input(&t, revisions::vehicles(), 1);
    let mut b = editable(&t, state(&t), 1);
    let CommittedNetworkSource::Published { reference } = &a.source else {
        unreachable!()
    };
    let wrong = CommittedNetworkSource::Published {
        reference: PublishedLfcaReference::new(
            "fixture://different",
            reference.canonical_artifact_digest(),
            reference.canonical_artifact_byte_length(),
            reference.network_revision(),
        )
        .unwrap(),
    };
    let CommittedNetworkSource::Editable { diff_base, .. } = &b.source else {
        unreachable!()
    };
    let changed = CommittedNetworkSource::Editable {
        state: state(&compile(&revisions::timed_source(16_000))),
        diff_base: diff_base.clone(),
    };
    let CommittedNetworkSource::Published { reference } = a.source else {
        unreachable!()
    };
    a.source = wrong.with_borrowed_turn_evidence(reference.turn_evidence.clone().unwrap());
    b.source = changed;
    for setup in [a, b] {
        assert!(matches!(
            TrafficWorld::install(setup),
            Err(crate::InstallError::Clearance(
                crate::ClearanceError::Source
            ))
        ));
    }
}
