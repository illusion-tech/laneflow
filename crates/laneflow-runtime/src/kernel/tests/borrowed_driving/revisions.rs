//! 直接用相邻两份编制结果生成差异。切换经过实际预检、追赶和提交。
use super::*;
use laneflow_static_contract::{ExactByteLength, SEMANTIC_DIFF_FORMAT_VERSION, Sha256Digest};
use sha2::Digest;

pub(super) fn vehicles() -> test_profiles::Profiles {
    let mut car = test_profiles::car("car", "motor");
    car.iidm.max_acceleration_meters_per_second_squared = 4.5;
    test_profiles::compile(MODULE, &[car])
}

fn timed(deadline: u32) -> Trial {
    compile(&timed_source(deadline))
}

pub(super) fn timed_source(deadline: u32) -> Junction {
    let mut j = junction();
    let base = compile(&j);
    let mut plan = matrix::signal();
    plan.controllers[0].phases_ms = [500, 500, deadline - 1000];
    for (claim, path) in plan.clearance.iter_mut().zip(base.paths()) {
        claim.entry_ms = 500;
        claim.distance_mm = u32::try_from(path.clear_mm).unwrap() + path.max_length_mm;
        claim.lost_steps = 15;
        claim.progress_mm = 450;
        claim.clear_ms =
            STEP as u32 * (claim.lost_steps + claim.distance_mm.div_ceil(claim.progress_mm));
    }
    j.signal = Some(plan);
    j
}

fn prepare(
    w: &mut TrafficWorld,
    next: &Trial,
    diff: &[u8],
) -> Result<crate::CutoverTransaction<'static>, crate::CutoverError> {
    prepare_input(w, input(next, vehicles(), 1), diff)
}

pub(super) fn prepare_input(
    w: &mut TrafficWorld,
    target: WorldInstallInput,
    diff: &[u8],
) -> Result<crate::CutoverTransaction<'static>, crate::CutoverError> {
    prepare_sources(w, target, diff, None)
}

pub(super) fn prepare_sources<'a>(
    w: &mut TrafficWorld,
    target: WorldInstallInput,
    diff: &[u8],
    sources: Option<(
        &'a laneflow_static_network::vehicle::HandoffSourceEvidence<'a>,
        &'a laneflow_static_network::vehicle::HandoffSourceEvidence<'a>,
    )>,
) -> Result<crate::CutoverTransaction<'a>, crate::CutoverError> {
    let descriptor = crate::NetworkRevisionCutoverDescriptor::new(
        crate::LfcaOriginBinding::from_canonical_origin(*w.revision().canonical_origin()),
        crate::LfcaOriginBinding::from_canonical_origin(*target.revision.canonical_origin()),
        Some(crate::SemanticDiffOriginBinding::new(
            SEMANTIC_DIFF_FORMAT_VERSION,
            Sha256Digest::from_bytes(sha2::Sha256::digest(diff).into()),
            ExactByteLength::new(diff.len() as u64),
        )),
        crate::MigrationPolicyKind::CrossRevisionDirect,
        w.world_binding(),
    );
    w.prepare_cross_revision_cutover_with_sources(
        target.revision,
        target.source,
        &descriptor,
        diff,
        &crate::CutoverPreflightLimits::new(1 << 20),
        &crate::CutoverTransactionLimits::default(),
        sources,
    )
}

fn change(w: &mut TrafficWorld, next: &Trial, diff: &[u8]) {
    let mut tx = prepare(w, next, diff).unwrap();
    w.step(TickInput::new(STEP)).unwrap();
    tx.pump(w).unwrap();
    let _events = tx.commit(w).unwrap();
}

fn crossing() -> Junction {
    let mut j = matrix::shared(true);
    j.pavement.min[0] = -130_000;
    j.roads[2].boundary_mm[1] = 3_500;
    for r in &mut j.roads[1..] {
        r.outside_mm = 80_000;
    }
    j.accesses.push(turn::Access {
        sides: vec![(2, 15_000, 70_000), (1, 15_000, 70_000)],
        trace: Rectangle {
            min: [-100_000, -100],
            max: [-45_000, 3_600],
        },
        parking: false,
    });
    j.crossing = Some(0);
    j
}

pub(super) fn handoff_input(mut setup: WorldInstallInput) -> WorldInstallInput {
    setup.config = setup
        .config
        .with_handoff_driving(crate::HandoffDrivingConfig {
            curve: crate::ClearanceSpeedCurve::try_new(vec![
                crate::ClearanceSpeedPoint {
                    clearance_mm: 0,
                    speed_mm_s: 1_000,
                },
                crate::ClearanceSpeedPoint {
                    clearance_mm: 100,
                    speed_mm_s: 100_000,
                },
            ])
            .unwrap(),
            max_span_mm: NonZeroU32::new(3000).unwrap(),
            travel_tolerance_mm: NonZeroU32::new(5).unwrap(),
        });
    setup
}

#[test]
fn a_real_handoff_blocks_cutover_and_a_registered_window_needs_sources() {
    use crate::{RouteHandoffOccurrence, RouteHandoffRequest};
    use laneflow_static_network::{BoundaryOwner, vehicle::GeometryWorkLimits};
    let mut j = crossing();
    let t = compile(&j);
    j.paths[0].speed_mm_s -= 100;
    let next = compile(&j);
    let diff = next.diff_from(&t).unwrap();
    let setup = handoff_input(input(&t, vehicles(), 1));
    let mut w = TrafficWorld::install(setup).unwrap();
    let root = w.revision();
    let relations = root.traffic().relations();
    let mut edges = t.paths()[1]
        .route_edges()
        .iter()
        .map(|&id| root.identity().ordinal(id).unwrap())
        .collect::<Vec<_>>();
    let source_index = edges.len() as u32 - 1;
    let lane = relations
        .lane_edge_authoring_lane(*edges.last().unwrap())
        .unwrap();
    let section = relations.authoring_section(lane).unwrap();
    let window = RouteHandoffOccurrence {
        revision: root.network_revision(),
        source_index,
        owner: BoundaryOwner::Section(section),
        left_index: 0,
        stations_mm: [16_000, 69_000],
    };
    edges.push(
        root.identity()
            .ordinal(*t.paths()[0].route_edges().last().unwrap())
            .unwrap(),
    );
    let route = w
        .register_route(RouteRegisterInput::new(edges).with_handoffs(vec![window]))
        .unwrap();
    let car = w
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                source_index,
                23_750,
                1_000,
            )
            .with_open_entrance(),
        )
        .unwrap();
    let request = RouteHandoffRequest {
        vehicle: car,
        route,
        revision: window.revision,
        source_index,
        station_window_mm: [15_000, 70_000],
        rear_stations_mm: [20_000, 50_000],
        speed_m_s: 1.,
        limits: GeometryWorkLimits::STANDARD,
    };
    w.step_with_route_handoffs(TickInput::new(STEP), &[request])
        .unwrap();
    assert!(w.vehicle_route_handoffs(car).next().is_some());
    let snapshot = w.capture_snapshot().unwrap();
    let cursor = w.event_cursor();
    let before = w.world_binding();
    let change = prepare(&mut w, &next, &diff).and_then(|tx| tx.commit(&mut w).map(drop));
    assert!(
        matches!(change, Err(crate::CutoverError::ActiveHandoff)),
        "{change:?}"
    );
    assert_eq!(w.capture_snapshot().unwrap(), snapshot);
    assert_eq!(w.event_cursor(), cursor);
    assert_eq!(w.world_binding(), before);
    let fresh = input(&t, vehicles(), 3);
    let mut cold = crate::restore_lfrs(
        &crate::encode_lfrs(&snapshot),
        fresh.revision,
        fresh.profiles,
        fresh.source,
        w.config(),
        fresh.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .unwrap()
    .into_world();
    let mut checked_front = false;
    for _ in 0..500 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        let Some(active) = w.vehicle_route_handoffs(car).next() else {
            break;
        };
        if active.front_handed_off && !checked_front {
            let snap = w.capture_snapshot().unwrap();
            assert!(matches!(
                prepare(&mut w, &next, &diff),
                Err(crate::CutoverError::ActiveHandoff)
            ));
            assert_eq!(snap, w.capture_snapshot().unwrap());
            checked_front = true;
        }
    }
    assert!(checked_front && w.vehicle_route_handoffs(car).next().is_none());
    assert_eq!(w.vehicle(car).unwrap().route_edge_index(), source_index + 1);
    // 横移已经清尾，仍有登记窗口。没有来源对应关系，不能凭边名复用窗口。
    let snap = w.capture_snapshot().unwrap();
    assert!(matches!(
        prepare(&mut w, &next, &diff),
        Err(crate::CutoverError::RouteRevalidationFailed)
    ));
    assert_eq!(snap, w.capture_snapshot().unwrap());
    for _ in 0..300 {
        if w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            break;
        }
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
    }
    assert_eq!(w.vehicle(car).unwrap().status(), VehicleStatus::Completed);
    let replacement = register(&mut w, &t)[0];
    w.replace_completed_vehicle(
        car,
        VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), replacement, 0, 8_000, 0)
            .with_open_entrance(),
    )
    .unwrap();
    w.remove_route(route).unwrap();
    let _events = prepare(&mut w, &next, &diff)
        .unwrap()
        .commit(&mut w)
        .unwrap();
    assert_ne!(w.world_binding(), before);
}

#[test]
fn a_release_during_catchup_does_not_restore_an_obsolete_window() {
    let a = timed(14_000);
    let b = timed(16_000);
    let diff = b.diff_from(&a).unwrap();
    let mut w = TrafficWorld::install(input(&a, vehicles(), 1)).unwrap();
    let route = register(&mut w, &a)[0];
    let car = spawn(&mut w, route, 0, 35_990, 4_000);
    w.step(TickInput::new(STEP)).unwrap();
    assert!(w.state.clearance_windows(car).is_some());
    let mut tx = prepare(&mut w, &b, &diff).unwrap();
    for _ in 0..140 {
        w.step(TickInput::new(STEP)).unwrap();
        if w.conflict_reservation(car).is_none() {
            break;
        }
    }
    assert!(w.state.clearance_windows(car).is_none());
    assert_eq!(w.vehicle(car).unwrap().status(), VehicleStatus::Active);
    tx.pump(&mut w).unwrap();
    let _events = tx.commit(&mut w).unwrap();
    assert!(w.conflict_reservation(car).is_none());
    assert!(w.state.clearance_windows(car).is_none());
    let mut cold = matrix::resume_with(&b, &w.capture_snapshot().unwrap(), vehicles());
    for _ in 0..250 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            return;
        }
    }
    panic!("vehicle did not finish after cutover");
}

#[test]
fn changing_a_real_plan_before_or_after_expiry_never_restarts_the_window() {
    let a = timed(14_000);
    let mut j = junction();
    let mut short = matrix::signal();
    short.controllers[0].phases_ms = [200, 200, 200];
    short.clearance.clear();
    j.signal = Some(short);
    let b = compile(&j);
    let c = timed(16_000);
    let ab = b.diff_from(&a).unwrap();
    let bc = c.diff_from(&b).unwrap();
    for at in [4, 8] {
        let mut w = TrafficWorld::install(input(&a, vehicles(), 1)).unwrap();
        let route = register(&mut w, &a)[0];
        let h = spawn(&mut w, route, 0, 35_990, 4_000);
        for _ in 1..at {
            w.step(TickInput::new(STEP)).unwrap();
        }
        assert_eq!(w.state.clearance_windows(h).unwrap().deadline(), 14_000);
        change(&mut w, &b, &ab);
        let mut cold = matrix::resume_with(&b, &w.capture_snapshot().unwrap(), vehicles());
        for world in [&w, &cold] {
            assert!(world.latest_clearance_events().is_empty());
            assert_eq!(world.clearance_overrun(h).is_some(), at > 6);
            assert_eq!(world.state.clearance_windows(h).unwrap().deadline(), 600);
            assert!(world.conflict_reservation(h).is_some());
        }
        // 再换成长周期，仍按首次越门和中间方案的短期限观测。
        change(&mut w, &c, &bc);
        change(&mut cold, &c, &bc);
        matrix::equal(&w, &cold);
        let mut restored = matrix::resume_with(&c, &w.capture_snapshot().unwrap(), vehicles());
        let expected = |tick| crate::ClearanceObservation {
            vehicle: h,
            acquired_tick: 1,
            deadline_ms: 600,
            observed_at_ms: tick * STEP,
        };
        assert_eq!(
            restored.clearance_overrun(h),
            (at > 6).then(|| expected(at + 1))
        );
        let mut release = None;
        for tick in at + 2..=400 {
            for world in [&mut w, &mut cold, &mut restored] {
                world.step(TickInput::new(STEP)).unwrap();
            }
            matrix::equal(&w, &cold);
            matrix::equal(&w, &restored);
            let v = w.vehicle(h).unwrap();
            let held = front(&c, 0, v) - 4_500 < c.paths()[0].clear_mm;
            assert_eq!(w.conflict_reservation(h).is_some(), held);
            assert_eq!(
                w.clearance_overrun(h),
                (held && tick >= 6).then(|| expected(tick))
            );
            let kind = if tick == 6 {
                Some(crate::ClearanceEventKind::Overdue)
            } else if !held && release.is_none() {
                release = Some(tick);
                Some(crate::ClearanceEventKind::ClearedLate)
            } else {
                None
            };
            assert_eq!(
                w.latest_clearance_events(),
                kind.map(|kind| crate::ClearanceEvent {
                    kind,
                    observation: expected(tick)
                })
                .as_slice()
            );
            if v.status() == VehicleStatus::Completed {
                break;
            }
        }
        assert_eq!(w.vehicle(h).unwrap().status(), VehicleStatus::Completed);
        assert!(w.state.conflict_read().committed_reservations().is_empty());
        assert!(w.state.conflict_read().duties().is_empty());
        eprintln!("retime at={at} deadline=600 release={}", release.unwrap());
    }
}

#[test]
fn two_real_signal_revisions_survive_cutover_and_recovery() {
    let plans = [14_000, 16_000, 15_000].map(timed);
    for (a, b, first) in [(0, 1, 14_000), (1, 0, 16_000)] {
        let mut w = TrafficWorld::install(input(&plans[a], vehicles(), 1)).unwrap();
        let r = register(&mut w, &plans[a])[0];
        spawn(&mut w, r, 0, 35_990, 4_000);
        let mut alternate = None;
        for (from, to) in [(a, b), (b, 2)] {
            let target = &plans[to];
            let diff = target.diff_from(&plans[from]).unwrap();
            let before = w.capture_snapshot().unwrap();
            let cursor = w.event_cursor();
            assert!(prepare(&mut w, target, target.objects().artifacts[2]).is_err());
            assert_eq!(w.capture_snapshot().unwrap(), before);
            assert_eq!(w.event_cursor(), cursor);
            change(&mut w, target, &diff);
            let handle = w.state.committed.live_order[0];
            let saved = w.state.clearance_windows(handle).unwrap();
            assert_eq!(saved.original.deadline_ms, first);
            assert_eq!(saved.tightest.unwrap_or(saved.original).deadline_ms, 14_000);
            let snap = w.capture_snapshot().unwrap();
            let mut cold = matrix::resume_with(target, &snap, vehicles());
            if let Some(mut old) = alternate.take() {
                change(&mut old, target, &diff);
                matrix::equal(&w, &old);
                let mut released = false;
                for tick in 3..=400 {
                    for world in [&mut w, &mut old, &mut cold] {
                        world.step(TickInput::new(STEP)).unwrap();
                    }
                    matrix::equal(&w, &old);
                    matrix::equal(&w, &cold);
                    let v = w.vehicle(handle).unwrap();
                    let tail = front(target, 0, v) - 4_500;
                    assert_eq!(
                        w.conflict_reservation(handle).is_some(),
                        tail < target.paths()[0].clear_mm
                    );
                    if !released && w.conflict_reservation(handle).is_none() {
                        assert!(tick <= 140 && w.state.clearance_windows(handle).is_none());
                        eprintln!("cutover first={first} tightest=14000 release={tick}");
                        released = true;
                    }
                    if v.status() == VehicleStatus::Completed {
                        break;
                    }
                }
                assert!(released);
                assert_eq!(
                    w.vehicle(handle).unwrap().status(),
                    VehicleStatus::Completed
                );
            }
            alternate = Some(cold);
        }
    }
}

#[test]
fn a_loaded_asset_can_reuse_its_proof_across_worlds_but_a_snapshot_cannot_issue_one() {
    let trial = timed(14_000);
    let setup = input(&trial, vehicles(), 1);
    let source = setup.source.clone();
    let revision = setup.revision.clone();
    let fleet = setup.profiles.clone();
    let mut uninterrupted = TrafficWorld::install(setup).unwrap();
    let route = register(&mut uninterrupted, &trial)[0];
    let car = spawn(&mut uninterrupted, route, 0, 35_990, 4_000);
    drop(trial);
    uninterrupted.step(TickInput::new(STEP)).unwrap();
    assert!(uninterrupted.conflict_reservation(car).is_some());
    let saved = uninterrupted.capture_snapshot().unwrap();
    let encoded = crate::encode_lfrs(&saved);
    let restore = |provided| {
        crate::restore_lfrs(
            &encoded,
            revision.clone(),
            fleet.clone(),
            provided,
            config(STEP),
            execution(3),
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        )
    };
    // 只在宿主仍持有同版已核对依据时复用。快照自身不能补发证明。
    assert!(matches!(
        restore(saved.source().clone()),
        Err(crate::SnapshotRestoreError::Install(
            crate::InstallError::Clearance(crate::ClearanceError::Source)
        ))
    ));
    let mut resumed = restore(source).unwrap().into_world();
    matrix::equal_state(&uninterrupted, &resumed);
    for _ in 0..400 {
        uninterrupted.step(TickInput::new(STEP)).unwrap();
        resumed.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&uninterrupted, &resumed);
        if uninterrupted.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            assert!(
                resumed
                    .state
                    .conflict_read()
                    .committed_reservations()
                    .is_empty()
            );
            assert!(resumed.state.conflict_read().duties().is_empty());
            return;
        }
    }
    panic!("复用同一份已加载依据后未完成");
}

#[test]
fn each_world_entry_requires_the_replayed_proof_for_its_own_revision() {
    use crate::{ClearanceError, CutoverError, InstallError, SnapshotRestoreError};
    // 几何、门、资产名和策略相同，只有相位时长不同。每次只拿走依据或错交邻版依据，
    // 保留目标制品自身的摘要、长度、修订、差异和快照，避免由外层身份检查提前拒绝。
    let a = timed(14_000);
    let b = timed(16_000);
    let diff = b.diff_from(&a).unwrap();
    let mut w = TrafficWorld::install(input(&a, vehicles(), 1)).unwrap();
    let r = register(&mut w, &a)[0];
    let car = spawn(&mut w, r, 0, 35_990, 4_000);
    w.step(TickInput::new(STEP)).unwrap();
    let window = w.state.clearance_windows(car).unwrap();
    let before = w.capture_snapshot().unwrap();
    let bytes = crate::encode_lfrs(&before);
    let binding = w.world_binding();
    let origin = crate::LfcaOriginBinding::from_canonical_origin(*w.revision().canonical_origin());
    let descriptor = crate::NetworkRevisionCutoverDescriptor::new(
        origin,
        origin,
        None,
        crate::MigrationPolicyKind::SameRevisionRestore,
        binding,
    );
    let decisions = w.latest_conflict_decisions().to_vec();
    assert!(!decisions.is_empty());
    let cursor = w.event_cursor();
    let invalid = || InstallError::Clearance(ClearanceError::Source);
    for swap in [false, true] {
        let wrong = |target, other| {
            let mut setup = input(target, vehicles(), 1);
            let CommittedNetworkSource::Published { reference } = &mut setup.source else {
                unreachable!()
            };
            reference.turn_evidence = if swap {
                let CommittedNetworkSource::Published { reference } =
                    input(other, vehicles(), 1).source
                else {
                    unreachable!()
                };
                Some(reference.turn_evidence.unwrap())
            } else {
                None
            };
            setup
        };
        assert_eq!(TrafficWorld::install(wrong(&a, &b)).err(), Some(invalid()));
        let fresh = wrong(&a, &b);
        if !swap {
            assert_eq!(before.source(), &fresh.source);
        }
        assert_eq!(
            crate::restore_lfrs(
                &bytes,
                fresh.revision.clone(),
                fresh.profiles,
                fresh.source.clone(),
                fresh.config,
                fresh.execution,
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
            )
            .err(),
            Some(SnapshotRestoreError::Install(invalid()))
        );
        assert_eq!(
            w.cutover_same_revision(
                fresh.revision,
                fresh.source,
                &descriptor,
                &crate::CutoverPreflightLimits::new(1 << 20)
            )
            .err(),
            Some(CutoverError::PolicyInstall(invalid()))
        );
        assert_eq!(
            prepare_input(&mut w, wrong(&b, &a), &diff).err(),
            Some(CutoverError::PolicyInstall(invalid()))
        );
        assert_eq!(w.capture_snapshot().unwrap(), before);
        assert_eq!(w.world_binding(), binding);
        assert_eq!(w.latest_conflict_decisions(), decisions);
        assert_eq!(w.event_cursor(), cursor);
    }
    let fresh = input(&a, vehicles(), 1);
    let _events = w
        .cutover_same_revision(
            fresh.revision,
            fresh.source,
            &descriptor,
            &crate::CutoverPreflightLimits::new(1 << 20),
        )
        .unwrap();
    assert_eq!(w.state.clearance_windows(car), Some(window));
    // 同版重绑也会发布事件。两条执行从相同的已提交游标开始。
    let mut cold = matrix::resume_with(&a, &w.capture_snapshot().unwrap(), vehicles());
    for world in [&mut w, &mut cold] {
        change(world, &b, &diff);
    }
    assert_eq!(
        w.state.clearance_windows(car).unwrap().original,
        window.original
    );
    matrix::equal(&w, &cold);
    for _ in 0..400 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if w.vehicle(car).unwrap().status() == VehicleStatus::Completed {
            assert!(w.conflict_reservation(car).is_none());
            assert!(w.state.clearance_windows(car).is_none());
            return;
        }
    }
    panic!("换版后车辆未完成");
}
