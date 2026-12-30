//! 基于完整 LFRE → LFCA → 共享路网的两流路口。只在测试中模拟受信工具签发。
use super::cross_edge_gap::Bench;
use super::*;
use crate::{BorrowedTurnEvidence, ClearanceError, InstallError};
use laneflow_static_contract::{BorrowedSteering, ManeuverPathOrdinal, PortableObjectKind};
use laneflow_static_network::borrowed_turn_fixtures::STEERING;

#[path = "clearance_windows/gate_policy.rs"]
mod gate_policy;

#[path = "clearance_windows/deadline.rs"]
mod deadline;

const BORROWED: &[&str] = &["loan-in", "loan-out"];
const ORDINARY: &[&str] = &["main-in", "main-out"];
const DT: u64 = 100;

#[path = "clearance_windows/route_binding.rs"]
mod route_binding;

#[path = "clearance_windows/resources.rs"]
mod resources;

struct Plan {
    revision: Arc<SharedNetworkRevision>,
    source: Vec<u8>,
    lfca: Vec<u8>,
    diff: Vec<u8>,
}

impl Plan {
    fn new(base: Option<&Self>, red: u64, offset: u64, yields: bool) -> Self {
        Self::build(base, red, offset, yields, |_| {})
    }
    fn build(
        base: Option<&Self>,
        red: u64,
        offset: u64,
        yields: bool,
        customize: impl FnOnce(&mut Network),
    ) -> Self {
        let phases = [
            ("go", SignalAspect::Green, 5_000),
            ("amber", SignalAspect::Yellow, 1_000),
            ("red", SignalAspect::Red, red),
        ];
        Self::with_phases(base, &phases, offset, yields, customize)
    }

    fn with_phases(
        base: Option<&Self>,
        phases: &[(&str, SignalAspect, u64)],
        offset: u64,
        yields: bool,
        customize: impl FnOnce(&mut Network),
    ) -> Self {
        let mut network = Network {
            roads: vec![
                ("loan-in", -30., 0.),
                ("loan-out", 0., 40.),
                ("main-in", -30., 0.),
                ("main-out", 0., 40.),
            ],
            links: vec![("loan-in", "loan-out"), ("main-in", "main-out")],
            turns: vec![],
            paths: vec![
                Path {
                    red: true,
                    ..path("loan-path", BORROWED, &[0])
                },
                Path {
                    red: true,
                    ..path("main-path", ORDINARY, &[0])
                },
            ],
            streams: vec![
                stream(
                    "loan",
                    "loan-path",
                    "joint",
                    ((1, 0.5), (1, 4.)),
                    if yields { &["main"] } else { &[] },
                ),
                stream("main", "main-path", "joint", ((1, 0.5), (1, 4.)), &[]),
            ],
            gap_ms: (500, 500),
            profiles: vec![CAR],
            parking: vec![],
            curves: vec![],
        };
        network.streams[0].borrowed = true;
        customize(&mut network);
        let module = module_with_options(
            network,
            ModuleOptions {
                with_idle: true,
                offset_ms: offset,
                phases,
                proof: Some(lfre::PassageProof::pending("isolated-turn-sweep", 1).unwrap()),
                ..ModuleOptions::default()
            },
        );
        let limits = CompileProfile::single_network_10k_stable_entities();
        let mut source = lfre::RoadEditingSourceWriter::new(&limits)
            .write(module)
            .unwrap();
        source
            .bind_verified_passages("held-approach.lfre", &limits)
            .unwrap();
        let source = source.as_bytes().to_vec();
        let base = base.map_or(PortableDiffBase::Genesis, |previous| {
            PortableDiffBase::Artifact(
                laneflow_format::preflight_object_values(
                    &previous.lfca,
                    PortableObjectKind::CanonicalArtifact,
                    FormatLimits::HARD,
                )
                .unwrap(),
            )
        });
        let (revision, lfca, diff) =
            build_artifacts(&source, limits, base, SpatialBuildOption::RetainAvailable);
        Self {
            revision,
            source,
            lfca,
            diff,
        }
    }

    fn rebuilt_root(&self) -> Arc<SharedNetworkRevision> {
        let root = build_shared_network_revision(
            laneflow_format::check_canonical_network_input(
                self.lfca.as_slice(),
                FormatLimits::HARD,
            )
            .unwrap(),
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        assert_eq!(root.canonical_origin(), self.revision.canonical_origin());
        root
    }

    fn path(&self, entrance: &str) -> ManeuverPathOrdinal {
        let entry = self
            .revision
            .identity()
            .ordinal(LaneEdgeId::from_untyped(
                derive_canonical_stable_id_v1(EntityKind::LaneEdge, NAMESPACE, entrance).unwrap(),
            ))
            .unwrap();
        let paths = self.revision.traffic().maneuvers();
        (0..paths.maneuver_path_count())
            .map(ManeuverPathOrdinal::from_raw)
            .find(|&p| paths.maneuver_path(p).unwrap().edges()[0] == entry)
            .unwrap()
    }

    fn input(&self) -> WorldInstallInput {
        let origin = self.revision.canonical_origin();
        let policy = RightOfWayPolicySetId::from_untyped(
            derive_canonical_stable_id_v1(
                EntityKind::RightOfWayPolicySet,
                NAMESPACE,
                "held-policy",
            )
            .unwrap(),
        );
        WorldInstallInput {
            revision: self.revision.clone(),
            profiles: checked_profiles(&[CAR]),
            config: config(DT),
            execution: ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: CommittedNetworkSource::Published {
                reference: PublishedLfcaReference::new(
                    "fixture://timing",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .unwrap(),
            },
            world_id: WorldId::new(1914),
            policy_selection: WorldPolicySelection::Pinned(PolicyPin { policy }),
        }
    }

    fn certified(&self, clear: u64) -> WorldInstallInput {
        let mut input = self.input();
        let proof = BorrowedTurnEvidence::fixture(&input, &self.source, clear);
        input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
        input
    }

    fn scene(&self, clear: u64) -> Bench {
        Scene {
            world: TrafficWorld::install(self.certified(clear)).unwrap(),
            layout: (),
            cars: Vec::new(),
        }
    }
}

#[test]
fn clearance_budget_covers_ordinary_phases_and_idle_profiles() {
    let plan = Plan::new(None, 4_000, 75, true);
    // 最后一次授权在黄灯结束前 25 ms，最晚越门在黄灯结束后 75 ms。
    let audit = |input| {
        TrafficWorld::install(input)
            .unwrap()
            .verify_clearance_timing()
    };
    audit(plan.certified(3_925)).unwrap();
    assert!(matches!(
        audit(plan.certified(3_926)),
        Err(ClearanceError::Budget {
            shortfall_ms: 1,
            ..
        })
    ));
    let ordinary = plan
        .revision
        .traffic()
        .maneuvers()
        .maneuver_path(plan.path(ORDINARY[0]))
        .unwrap()
        .maneuver_gates()[0];
    let gate = plan
        .revision
        .identity()
        .stable_id(ordinary)
        .unwrap()
        .into_untyped();
    let mut input = plan.input();
    let mut proof = BorrowedTurnEvidence::fixture(&input, &plan.source, 3_000);
    proof.omit_ordinary_gate(gate);
    input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
    assert!(matches!(audit(input), Err(ClearanceError::Missing{gate,..}) if gate==ordinary));
    let mut input = plan.certified(3_000);
    input.profiles = checked_profiles(&[CAR, CAR]);
    assert!(matches!(audit(input), Err(ClearanceError::Missing { .. })));
    let mut input = plan.input();
    input.profiles = checked_profiles(&[CAR, CAR]);
    let proof = BorrowedTurnEvidence::fixture(&input, &plan.source, 3_000);
    input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
    audit(input).unwrap();
}

#[test]
fn clearance_rejects_untrusted_premises_and_unordered_flows() {
    let plan = Plan::new(None, 4_000, 0, true);
    for (edit, geometric) in [
        (
            BorrowedTurnEvidence::assume_empty_exit as fn(&mut BorrowedTurnEvidence),
            false,
        ),
        (BorrowedTurnEvidence::change_geometry_binding, true),
    ] {
        let mut input = plan.input();
        let mut proof = BorrowedTurnEvidence::fixture(&input, &plan.source, 3_000);
        edit(&mut proof);
        input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
        let installed = TrafficWorld::install(input);
        if geometric {
            assert!(matches!(
                installed,
                Err(InstallError::Clearance(ClearanceError::Source))
            ));
        } else {
            assert!(matches!(
                installed.unwrap().verify_clearance_timing(),
                Err(ClearanceError::Missing { .. })
            ));
        }
    }
    let other = Plan::new(None, 4_000, 0, false);
    assert!(matches!(
        TrafficWorld::install(other.certified(3_000)),
        Err(InstallError::Clearance(ClearanceError::Policy))
    ));
}

#[test]
fn clearance_proofs_do_not_decide_motion_and_restore_preserves_authority() {
    let plan = Plan::new(None, 4_000, 0, true);
    for route in [BORROWED, ORDINARY] {
        let (mut a, mut b) = (plan.scene(3_000), plan.scene(4_000));
        let control = Plan::build(None, 4_000, 0, true, |n| n.streams[0].borrowed = false);
        assert_ne!(
            plan.revision.network_revision(),
            control.revision.network_revision()
        );
        let mut plain: Bench = Scene {
            world: TrafficWorld::install(control.input()).unwrap(),
            layout: (),
            cars: Vec::new(),
        };
        for scene in [&mut a, &mut b, &mut plain] {
            scene.place((route, 0, 29_500, 8_000));
        }
        let mut held = false;
        for _ in 0..28 {
            a.step();
            b.step();
            plain.step();
            assert_eq!(
                a.world.latest_conflict_decisions(),
                plain.world.latest_conflict_decisions()
            );
            assert_eq!(
                a.world.latest_transition_events(),
                plain.world.latest_transition_events()
            );
            assert_eq!(
                a.world.latest_conflict_decisions(),
                b.world.latest_conflict_decisions()
            );
            assert_eq!(
                a.world.latest_transition_events(),
                b.world.latest_transition_events()
            );
            assert_eq!(a.world.event_cursor(), b.world.event_cursor());
            let mut snapshot = a.world.capture_snapshot().unwrap();
            assert_eq!(snapshot, b.world.capture_snapshot().unwrap());
            let digest = crate::deterministic_state_digest(&snapshot).unwrap();
            assert_eq!(
                digest,
                a.world
                    .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
                    .unwrap()
            );
            assert_eq!(
                digest,
                b.world
                    .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
                    .unwrap()
            );
            let record = a.world.state.clearance_windows(a.cars[0].vehicle);
            assert_eq!(a.holds(0), record.is_some());
            if let Some(record) = record {
                assert_eq!(record.original.deadline_ms, 10_000);
                assert!(record.tightest.is_none());
                if !held {
                    let restored = cross_edge_gap::reload(&a, &snapshot).unwrap();
                    assert_eq!(
                        digest,
                        restored
                            .world
                            .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
                            .unwrap()
                    );
                    held = true;
                }
            }
            // 去除因声明而不同的路网身份和新增的窗口，其余逐拍状态必须完全一致。
            if let Some(authority) = snapshot.vehicles[0].conflict_reservation.as_mut() {
                authority.set_clearance_windows(None).unwrap();
            }
            let ordinary = plain.world.capture_snapshot().unwrap();
            snapshot.origin = ordinary.origin;
            snapshot.source = ordinary.source.clone();
            assert_eq!(snapshot, ordinary);
        }
        assert!(held && !a.holds(0));
    }
}

#[test]
fn clearance_provisional_grant_creates_a_window_only_on_actual_crossing() {
    let plan = Plan::new(None, 4_000, 0, true);
    let mut staged = plan.scene(3_000);
    staged.place((ORDINARY, 0, 29_500, 8_000));
    let car = staged.cars[0].vehicle;
    let state = &mut staged.world.state;
    state.prepare_waiting_step(0.1).unwrap();
    state.prepare_conflict_step(0.1, 1, None).unwrap();
    assert!(
        state
            .workspace
            .conflict_grants
            .iter()
            .any(|grant| grant.vehicle == car && grant.reservation.is_some())
    );
    // 已授予。单独让最终运动投影停在门线上，经过真实定稿和提交路径。
    let mut projected = state.vehicle_state(car).unwrap();
    projected.progress_mm = 30_000;
    projected.speed_mm_s = 0;
    projected.carry_um = 0;
    let mut updates = [(car.index() as usize, projected)];
    state.finalize_waiting_step(&mut updates).unwrap();
    state.finalize_conflict_step(&mut updates).unwrap();
    assert_eq!(state.committed.conflict.windows.retained_logical_bytes(), 0);
    let updates = crate::kernel::motion_updates::MotionUpdates::from_states(
        &updates,
        &state.committed.vehicles,
    );
    state
        .committed_mut()
        .commit_conflict_transitions(&updates, DT);
    assert!(state.conflict_reservation(car).is_none() && state.clearance_windows(car).is_none());

    // 自然行驶时首拍尚未到线，下一拍才越门。时刻必须来自第二拍。
    let mut scene = plan.scene(3_000);
    scene.place((ORDINARY, 0, 29_192, 8_000));
    let car = scene.cars[0].vehicle;
    scene.step();
    assert!(scene.world.latest_conflict_decisions().is_empty());
    assert!(!scene.holds(0) && scene.world.state.clearance_windows(car).is_none());
    scene.step();
    assert_eq!(
        scene
            .world
            .conflict_reservation(car)
            .unwrap()
            .acquired_tick(),
        2
    );
    assert_eq!(
        scene
            .world
            .state
            .clearance_windows(car)
            .unwrap()
            .original
            .yellow_start_ms,
        4_900
    );
}

fn restore(
    scene: &Bench,
    snapshot: &crate::CapturedSnapshot,
    source: CommittedNetworkSource,
) -> Result<Bench, crate::SnapshotRestoreError> {
    let fresh = crate::restore_lfrs(
        &crate::encode_lfrs(snapshot),
        scene.world.revision(),
        scene.world.profiles().profile_set().clone(),
        source,
        scene.world.config(),
        ExecutionConfig::new(std::num::NonZeroU32::MIN),
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )?;
    Ok(Scene {
        world: fresh.into_world(),
        layout: (),
        cars: Vec::new(),
    })
}

#[test]
fn clearance_source_delivery_is_bound_to_all_artifact_fields_and_replay_input() {
    use crate::{EditableDiffBase, RoadEditingState, RoadEditingStateModule};
    use laneflow_static_contract::{ExactByteLength, Sha256Digest};
    let plan = Plan::new(None, 4_000, 0, true);
    let origin = *plan.revision.canonical_origin();
    let state = |bytes: Vec<u8>| {
        RoadEditingState::try_new(vec![RoadEditingStateModule::new(
            "held-approach.lfre".into(),
            bytes,
        )])
        .unwrap()
    };
    let editable = |bytes| CommittedNetworkSource::Editable {
        state: state(bytes),
        diff_base: EditableDiffBase::try_new(plan.lfca.clone(), origin).unwrap(),
    };
    let mut input = plan.input();
    input.source = editable(plan.source.clone());
    let proof = Arc::new(BorrowedTurnEvidence::fixture(&input, &plan.source, 3_000));
    input.source = input.source.with_borrowed_turn_evidence(proof.clone());
    TrafficWorld::install(input).unwrap();
    let mut stale = plan.input();
    let mut changed = plan.source.clone();
    changed.push(0);
    stale.source = editable(changed).with_borrowed_turn_evidence(proof);
    assert!(matches!(
        TrafficWorld::install(stale),
        Err(InstallError::Clearance(ClearanceError::Source))
    ));
    let valid = Arc::new(BorrowedTurnEvidence::fixture(
        &plan.input(),
        &plan.source,
        3_000,
    ));
    let digest = origin.canonical_artifact_digest();
    let length = origin.canonical_artifact_byte_length();
    for (key, hash, len) in [
        ("different-key", digest, length),
        (
            "fixture://timing",
            Sha256Digest::from_bytes([0; 32]),
            length,
        ),
        ("fixture://timing", digest, ExactByteLength::new(1)),
    ] {
        let mut input = plan.input();
        input.source = CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(key, hash, len, origin.network_revision())
                .unwrap(),
        }
        .with_borrowed_turn_evidence(valid.clone());
        assert!(matches!(
            TrafficWorld::install(input),
            Err(InstallError::Clearance(ClearanceError::Source))
        ));
    }
    let other = Plan::new(Some(&plan), 4_100, 0, true);
    let mut input = other.input();
    input.source = input.source.with_borrowed_turn_evidence(valid);
    assert!(matches!(
        TrafficWorld::install(input),
        Err(InstallError::Clearance(ClearanceError::Source))
    ));
}

#[test]
fn clearance_cold_restore_needs_the_same_gate_and_current_window() {
    let plan = Plan::new(None, 4_000, 0, true);
    let mut scene = plan.scene(3_000);
    scene.place((ORDINARY, 0, 29_500, 8_000));
    scene.step();
    assert!(scene.holds(0));
    let snapshot = scene.world.capture_snapshot().unwrap();
    for erase in [true, false] {
        let mut bad = scene.world.capture_snapshot().unwrap();
        let binding = bad.vehicles[0].conflict_reservation.as_mut().unwrap();
        let mut windows = binding.clearance_windows().unwrap();
        windows.original.yellow_start_ms -= 1;
        binding
            .set_clearance_windows((!erase).then_some(windows))
            .unwrap();
        assert!(matches!(
            restore(&scene, &bad, scene.world.committed_source().clone()),
            Err(crate::SnapshotRestoreError::InvalidConflictAuthority { .. })
        ));
    }
    assert!(restore(&scene, &snapshot, plan.input().source).is_err());
    let restored = restore(&scene, &snapshot, plan.certified(4_001).source).unwrap();
    assert!(matches!(
        restored.world.verify_clearance_timing(),
        Err(ClearanceError::Budget {
            shortfall_ms: 1,
            ..
        })
    ));
    assert_eq!(scene.world.capture_snapshot().unwrap(), snapshot);
}

fn begin(
    scene: &mut Bench,
    plan: &Plan,
    allowance: u64,
) -> Result<crate::CutoverTransaction<'static>, crate::CutoverError> {
    begin_with_source(scene, plan, plan.certified(allowance).source)
}

fn begin_with_source(
    scene: &mut Bench,
    plan: &Plan,
    source: CommittedNetworkSource,
) -> Result<crate::CutoverTransaction<'static>, crate::CutoverError> {
    use laneflow_static_contract::{ExactByteLength, SEMANTIC_DIFF_FORMAT_VERSION, Sha256Digest};
    use sha2::Digest;
    let descriptor = crate::NetworkRevisionCutoverDescriptor::new(
        crate::LfcaOriginBinding::from_canonical_origin(*scene.world.revision().canonical_origin()),
        crate::LfcaOriginBinding::from_canonical_origin(*plan.revision.canonical_origin()),
        Some(crate::SemanticDiffOriginBinding::new(
            SEMANTIC_DIFF_FORMAT_VERSION,
            Sha256Digest::from_bytes(sha2::Sha256::digest(&plan.diff).into()),
            ExactByteLength::new(plan.diff.len() as u64),
        )),
        crate::MigrationPolicyKind::CrossRevisionDirect,
        scene.world.world_binding(),
    );
    scene.world.prepare_cross_revision_cutover(
        plan.revision.clone(),
        source,
        &descriptor,
        &plan.diff,
        &crate::CutoverPreflightLimits::new(1 << 20),
        &crate::CutoverTransactionLimits::default(),
    )
}

#[test]
fn clearance_catch_up_and_two_switches_never_relax_an_earlier_promise() {
    let a = Plan::new(None, 8_000, 0, true);
    let b = Plan::new(Some(&a), 4_000, 0, true);
    let c = Plan::new(Some(&b), 10_000, 0, true);
    let mut scene = a.scene(3_000);
    scene.place((ORDINARY, 0, 29_500, 8_000));
    let car = scene.cars[0].vehicle;
    let mut transaction = begin(&mut scene, &b, 3_000).unwrap();
    scene.step();
    let first = scene.world.state.clearance_windows(car).unwrap();
    assert_eq!(first.original.deadline_ms, 14_000);
    transaction.pump(&mut scene.world).unwrap();
    let _published = transaction.commit(&mut scene.world).unwrap();
    let tight = scene.world.state.clearance_windows(car).unwrap();
    assert_eq!(tight.original, first.original);
    assert_eq!(tight.tightest.unwrap().deadline_ms, 10_000);
    let snapshot = scene.world.capture_snapshot().unwrap();
    let mut scene = cross_edge_gap::reload(&scene, &snapshot).unwrap();
    let car = scene.world.state.committed.live_order[0];
    assert_eq!(scene.world.state.clearance_windows(car), Some(tight));

    let mut transaction = begin(&mut scene, &c, 3_000).unwrap();
    scene.step();
    transaction.pump(&mut scene.world).unwrap();
    // 候选丢失 B 的历史仍可能与 C 自洽。源侧投影须发现该差异。
    transaction.forget_tightest_for_test(car);
    let before = scene.world.capture_snapshot().unwrap();
    assert_eq!(
        transaction.commit(&mut scene.world).unwrap_err(),
        crate::CutoverError::ConflictRevalidationFailed
    );
    assert_eq!(scene.world.capture_snapshot().unwrap(), before);
    let transaction = begin(&mut scene, &c, 3_000).unwrap();
    let _published = transaction.commit(&mut scene.world).unwrap();
    assert_eq!(scene.world.state.clearance_windows(car), Some(tight));
    let snapshot = scene.world.capture_snapshot().unwrap();
    let loaded = cross_edge_gap::reload(&scene, &snapshot).unwrap();
    assert_eq!(loaded.world.state.clearance_windows(car), Some(tight));
    for _ in 0..24 {
        scene.step();
    }
    assert!(scene.world.state.clearance_windows(car).is_none());
}

#[test]
fn two_plan_changes_keep_the_earliest_deadline_through_cold_restarts() {
    for (first, second) in [(14_000, 16_000), (16_000, 14_000)] {
        let a = Plan::new(None, first - 6_000, 0, true);
        let b = Plan::new(Some(&a), second - 6_000, 0, true);
        let c = Plan::new(Some(&b), 9_000, 0, true);
        let mut scene = a.scene(3_000);
        scene.place((BORROWED, 0, 29_500, 8_000));
        let mut resumed = None;
        for plan in [&b, &c] {
            let mut migration = begin(&mut scene, plan, 3_000).unwrap();
            scene.step();
            migration.pump(&mut scene.world).unwrap();
            let _events = migration.commit(&mut scene.world).unwrap();
            let handle = scene.world.state.committed.live_order[0];
            let windows = scene.world.state.clearance_windows(handle).unwrap();
            assert_eq!(windows.original.deadline_ms, first);
            assert_eq!(
                windows.tightest.unwrap_or(windows.original).deadline_ms,
                14_000
            );
            let snapshot = scene.world.capture_snapshot().unwrap();
            let mut cold = restore(&scene, &snapshot, plan.certified(3_000).source).unwrap();
            assert_eq!(cold.world.capture_snapshot().unwrap(), snapshot);
            if let Some(mut earlier) = resumed.take() {
                let mut second_change = begin(&mut earlier, plan, 3_000).unwrap();
                earlier.step();
                second_change.pump(&mut earlier.world).unwrap();
                let _events = second_change.commit(&mut earlier.world).unwrap();
                assert_eq!(earlier.world.capture_snapshot().unwrap(), snapshot);
                for _ in 0..24 {
                    scene.step();
                    earlier.step();
                    cold.step();
                    let state = scene.world.capture_snapshot().unwrap();
                    for candidate in [&earlier, &cold] {
                        assert_eq!(candidate.world.capture_snapshot().unwrap(), state);
                        assert_eq!(
                            candidate.world.latest_conflict_decisions(),
                            scene.world.latest_conflict_decisions()
                        );
                        assert_eq!(
                            candidate.world.latest_transition_events(),
                            scene.world.latest_transition_events()
                        );
                    }
                }
                assert!(scene.world.state.clearance_windows(handle).is_none());
                assert!(scene.world.conflict_reservation(handle).is_none());
            }
            resumed = Some(cold);
        }
    }
}

#[test]
fn clearance_same_revision_rechecks_geometry_and_keeps_the_window_when_time_is_short() {
    let plan = Plan::new(None, 4_000, 0, true);
    let mut scene = plan.scene(3_000);
    scene.place((BORROWED, 0, 29_500, 8_000));
    scene.step();
    let car = scene.cars[0].vehicle;
    let saved = scene.world.state.clearance_windows(car).unwrap();
    let snapshot = scene.world.capture_snapshot().unwrap();
    assert_eq!(snapshot.source(), &plan.input().source);
    let origin = crate::LfcaOriginBinding::from_canonical_origin(*plan.revision.canonical_origin());
    let descriptor = crate::NetworkRevisionCutoverDescriptor::new(
        origin,
        origin,
        None,
        crate::MigrationPolicyKind::SameRevisionRestore,
        scene.world.world_binding(),
    );
    let limits = crate::CutoverPreflightLimits::new(1 << 20);
    {
        assert!(
            scene
                .world
                .cutover_same_revision(
                    plan.revision.clone(),
                    plan.input().source,
                    &descriptor,
                    &limits
                )
                .is_err()
        );
        assert_eq!(snapshot, scene.world.capture_snapshot().unwrap());
    }
    let _events = scene
        .world
        .cutover_same_revision(
            plan.revision.clone(),
            plan.certified(4_001).source,
            &descriptor,
            &limits,
        )
        .unwrap();
    assert_eq!(scene.world.state.clearance_windows(car), Some(saved));
    assert!(matches!(
        scene.world.verify_clearance_timing(),
        Err(ClearanceError::Budget {
            shortfall_ms: 1,
            ..
        })
    ));
}

#[test]
fn losing_a_window_remains_fatal_but_short_timing_only_fails_the_audit() {
    let a = Plan::new(None, 4_000, 0, true);
    let red = Plan::new(Some(&a), 4_000, 6_500, true);
    let loose = Plan::new(Some(&a), 15_000, 0, true);
    let mut scene = a.scene(3_000);
    scene.place((ORDINARY, 0, 29_500, 8_000));
    scene.step();
    let snapshot = scene.world.capture_snapshot().unwrap();
    assert!(begin(&mut scene, &red, 3_000).is_err());
    assert_eq!(scene.world.capture_snapshot().unwrap(), snapshot);
    for allowance in [11_000, 15_001] {
        let mut branch = restore(&scene, &snapshot, a.certified(3_000).source).unwrap();
        let tx = begin(&mut branch, &loose, allowance).unwrap();
        let _events = tx.commit(&mut branch.world).unwrap();
        assert!(matches!(
            branch.world.verify_clearance_timing(),
            Err(ClearanceError::Budget { .. } | ClearanceError::Deadline(_))
        ));
        assert_eq!(
            branch
                .world
                .state
                .clearance_windows(branch.world.state.committed.live_order[0])
                .unwrap()
                .original
                .deadline_ms,
            10_000
        );
    }
}

#[test]
fn audits_after_cutover_check_actual_remaining_distance_and_time_without_blocking_motion() {
    let a = Plan::new(None, 4_000, 4_900, true);
    let b = Plan::new(Some(&a), 5_000, 4_900, true);
    let mut scene = a.scene(4_000);
    let (input, stations) = scene.input_on(ORDINARY, 0, 19_000, 10_000);
    let vehicle = scene.world.spawn_vehicle(input).unwrap();
    scene.cars.push(Placed { vehicle, stations });
    for _ in 0..12 {
        scene.step();
    }
    let snapshot = scene.world.capture_snapshot().unwrap();
    let remaining = u64::from(30_000 + 4_000 + CAR_MM - scene.front_mm(0));
    let source = |plan: &Plan, clear, mm, ms| {
        let input = plan.input();
        let mut evidence = BorrowedTurnEvidence::fixture(&input, &plan.source, clear);
        // 隔离工具按路程签发多档上界。不能从实际速度推算下一拍能前行多少。
        let ranges: Vec<_> = (0..=6)
            .rev()
            .map(|i| (mm - i * 1_000_u64, ms - i * DT))
            .collect();
        evidence.certify_continuation(&ranges);
        input.source.with_borrowed_turn_evidence(Arc::new(evidence))
    };
    let target = |mm, ms| source(&b, 4_000, mm, ms);
    // 原期限为 5100 ms，接管时只剩 3900 ms。目标不能扣掉前一方案下经过的 100 ms。
    for proof in [
        b.certified(4_000).source,
        target(remaining - 1, 3_900),
        target(remaining, 3_901),
    ] {
        let mut branch = restore(&scene, &snapshot, a.certified(4_000).source).unwrap();
        let tx = begin_with_source(&mut branch, &b, proof).unwrap();
        let _events = tx.commit(&mut branch.world).unwrap();
        assert!(
            matches!(branch.world.verify_clearance_timing(),Err(ClearanceError::Deadline(owner)) if owner == branch.world.state.committed.live_order[0])
        );
        assert_eq!(scene.world.capture_snapshot().unwrap(), snapshot);
    }
    let proof = target(remaining, 3_900);
    let txn = begin_with_source(&mut scene, &b, proof.clone()).unwrap();
    let _events = txn.commit(&mut scene.world).unwrap();
    let snapshot = scene.world.capture_snapshot().unwrap();
    scene.world.verify_clearance_timing().unwrap();
    let insufficient = restore(&scene, &snapshot, target(remaining - 1, 3_900)).unwrap();
    assert!(matches!(
        insufficient.world.verify_clearance_timing(),
        Err(ClearanceError::Deadline(_))
    ));
    let mut back = restore(&scene, &snapshot, proof.clone()).unwrap();
    // 单档在第 12 拍恰够，到第 13 拍就不足。持续恢复需要能随进度收紧的依据。
    let one = b.certified(3_900).source;
    let mut cold = restore(&scene, &snapshot, one.clone()).unwrap();
    for tick in 12..19 {
        assert!(scene.holds(0));
        check_resume(&mut scene, &b, proof.clone());
        scene.step();
        cold.step();
        let mut replayed = cold.world.capture_snapshot().unwrap();
        if tick == 12 {
            let replay = restore(&cold, &replayed, one.clone()).unwrap();
            assert!(matches!(
                replay.world.verify_clearance_timing(),
                Err(ClearanceError::Deadline(_))
            ));
        }
        // 冷恢复分支连续行驶至车尾清空。另一分支每拍多发一次换根事件。
        replayed.event_cursor += tick - 11;
        assert_eq!(scene.world.capture_snapshot().unwrap(), replayed);
    }
    assert!(!scene.holds(0));

    // B 未收紧原期限，A→B→A 不会留下 B 的窗口。重新进入 A 时独立核对原承诺。
    back.step();
    let again = Plan::new(Some(&b), 4_000, 4_900, true);
    assert_eq!(
        again.revision.network_revision(),
        a.revision.network_revision()
    );
    let before = back.world.capture_snapshot().unwrap();
    for clear in [3_000, 4_000] {
        // 3000 ms 会让当前进度超出重新声明的原承诺，4000 ms 的单档无法覆盖剩余预算。
        let invalid = if clear == 3_000 {
            source(&again, clear, remaining, 3_900)
        } else {
            again.certified(clear).source
        };
        let mut branch = restore(&back, &before, proof.clone()).unwrap();
        let tx = begin_with_source(&mut branch, &again, invalid).unwrap();
        let _events = tx.commit(&mut branch.world).unwrap();
        assert!(matches!(
            branch.world.verify_clearance_timing(),
            Err(ClearanceError::Deadline(_))
        ));
        assert_eq!(back.world.capture_snapshot().unwrap(), before);
    }
    let proof = source(&again, 4_000, remaining, 3_900);
    let txn = begin_with_source(&mut back, &again, proof.clone()).unwrap();
    let _events = txn.commit(&mut back.world).unwrap();
    back.world.verify_clearance_timing().unwrap();
    for _ in 13..19 {
        check_resume(&mut back, &again, proof.clone());
        back.step();
    }
    assert!(
        back.world.capture_snapshot().unwrap().vehicles[0]
            .conflict_reservation
            .is_none()
    );
}

fn check_resume(scene: &mut Bench, plan: &Plan, source: CommittedNetworkSource) {
    let mut expected = scene.world.capture_snapshot().unwrap();
    let restored = restore(scene, &expected, source.clone()).unwrap();
    assert_eq!(restored.world.capture_snapshot().unwrap(), expected);
    let origin = crate::LfcaOriginBinding::from_canonical_origin(*plan.revision.canonical_origin());
    let descriptor = crate::NetworkRevisionCutoverDescriptor::new(
        origin,
        origin,
        None,
        crate::MigrationPolicyKind::SameRevisionRestore,
        scene.world.world_binding(),
    );
    let _events = scene
        .world
        .cutover_same_revision(
            plan.rebuilt_root(),
            source,
            &descriptor,
            &crate::CutoverPreflightLimits::new(1 << 20),
        )
        .unwrap();
    // 只推进换根事件，车辆、预约与窗口保持不变。
    expected.event_cursor += 1;
    assert_eq!(scene.world.capture_snapshot().unwrap(), expected);
}

#[test]
fn clearance_same_tick_crossing_and_tail_clear_leave_no_record() {
    let plan = Plan::new(None, 4_000, 0, true);
    let mut input = plan.input();
    input.config = config(1_000);
    let proof = BorrowedTurnEvidence::fixture(&input, &plan.source, 3_000);
    input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
    let mut scene: Bench = Scene {
        world: TrafficWorld::install(input).unwrap(),
        layout: (),
        cars: Vec::new(),
    };
    scene.place((ORDINARY, 0, 29_500, 12_000));
    let car = scene.cars[0].vehicle;
    scene.step();
    assert!(scene.front_mm(0) >= 30_000 + 4_000 + CAR_MM);
    assert!(!scene.world.latest_conflict_decisions().is_empty());
    assert!(!scene.holds(0));
    assert!(scene.world.state.clearance_windows(car).is_none());
    let snapshot = scene.world.capture_snapshot().unwrap();
    cross_edge_gap::reload(&scene, &snapshot).unwrap();
}

#[test]
fn clearance_actual_tick_at_another_occurrence_of_the_phase_is_not_the_first_cycle() {
    let plan = Plan::new(None, 4_000, 25, true);
    let mut scene = plan.scene(3_000);
    for _ in 0..100 {
        scene.step();
    }
    scene.place((ORDINARY, 0, 29_500, 8_000));
    scene.step();
    let car = scene.cars[0].vehicle;
    assert_eq!(
        scene
            .world
            .conflict_reservation(car)
            .unwrap()
            .acquired_tick(),
        101
    );
    let saved = scene.world.state.clearance_windows(car).unwrap();
    assert_eq!(
        (
            saved.original.yellow_start_ms,
            saved.original.yellow_end_ms,
            saved.original.deadline_ms
        ),
        (4_975, 5_975, 19_975)
    );

    // 历史期限在下一拍拍末。到期记录一次，仍持有通行段时不能回收预约。
    let mut earlier = saved.original;
    earlier.revision = laneflow_static_contract::NetworkRevisionId::from_digest(
        laneflow_static_contract::Sha256Digest::from_bytes([7; 32]),
    );
    earlier.yellow_start_ms = -100;
    earlier.yellow_end_ms = 100;
    earlier.deadline_ms = 10_200;
    let mut history = saved;
    history.tightest = Some(earlier);
    let table = &mut scene.world.state.committed.conflict.windows;
    table.remove(car);
    table.insert_reserved(car, history);
    assert!(scene.world.clearance_overrun(car).is_none());
    scene.step();
    let overdue = scene.world.clearance_overrun(car).unwrap();
    assert_eq!(overdue.acquired_tick, 101);
    assert_eq!(overdue.deadline_ms, 10_200);
    assert_eq!(
        scene.world.latest_clearance_events()[0].observation,
        overdue
    );
    assert_eq!(scene.world.state.clearance_windows(car), Some(history));
    scene.step();
    assert!(scene.world.latest_clearance_events().is_empty());
    assert!(scene.holds(0));
}

#[test]
fn trimming_the_approach_does_not_erase_the_protected_exit() {
    let plan = Plan::new(None, 4_000, 0, true);
    for route in [BORROWED, ORDINARY] {
        for (path, start) in [(route, 30_000), (&route[1..], 0)] {
            let mut scene = plan.scene(3_000);
            for front in [5_500, 8_499] {
                let (input, _) = scene.input_on(path, 0, start + front, 0);
                let before = scene.world.capture_snapshot().unwrap();
                let error = scene.world.spawn_vehicle(input).unwrap_err();
                if start == 0 {
                    assert!(matches!(
                        error,
                        crate::SpawnError::VehicleDesign(
                            crate::VehicleDesignError::MissingApproach(_)
                        )
                    ));
                } else {
                    assert_eq!(error, crate::SpawnError::ConflictAuthorityRequired);
                }
                assert_eq!(scene.world.capture_snapshot().unwrap(), before);
            }
            let (input, _) = scene.input_on(path, 0, start + 8_500, 0);
            scene.world.spawn_vehicle(input).unwrap();
            let mut snapshot = scene.world.capture_snapshot().unwrap();
            let reload = |snap: &crate::CapturedSnapshot| {
                restore(&scene, snap, scene.world.committed_source().clone())
            };
            reload(&snapshot).unwrap();
            snapshot.vehicles[0].progress_mm -= 1;
            assert!(reload(&snapshot).is_err());
        }
    }
}

#[test]
fn short_outlet_keeps_its_protection_on_a_later_route_start() {
    let plan = Plan::build(None, 4_000, 0, true, |network| {
        network.roads[1].2 = 2.;
        network.streams[0].exit = (1, 1.5);
        network
            .roads
            .extend([("after", 2., 40.), ("other", -20., 2.)]);
        network
            .links
            .extend([("loan-out", "after"), ("other", "after")]);
    });
    // 首边已是出口的后继。车尾走到出口 1500 mm 对应后继上的车头 4000 mm。
    let mut scene = plan.scene(3_000);
    let (input, _) = scene.input_on(&["after"], 0, 4_500, 0);
    scene.world.spawn_vehicle(input).unwrap();
    let mut snap = scene.world.capture_snapshot().unwrap();
    for (front, valid) in [(1_000, false), (3_999, false), (4_000, true), (4_500, true)] {
        snap.vehicles[0].progress_mm = front;
        let reload = restore(&scene, &snap, scene.world.committed_source().clone());
        assert_eq!(
            reload.is_ok(),
            valid,
            "front {front}, {:?}",
            reload.as_ref().map(|_| ())
        );
    }
    // 当前出口有两个上游。给出来路时不能把另一条机动的保护范围套在普通来车上。
    let mut known = plan.scene(3_000);
    let (input, _) = known.input_on(&["other", "after"], 0, 23_000, 0);
    known.world.spawn_vehicle(input).unwrap();
    let snap = known.world.capture_snapshot().unwrap();
    restore(&known, &snap, known.world.committed_source().clone()).unwrap();
}

#[test]
fn rebuilding_the_same_artifact_cannot_discard_its_borrowed_turns() {
    let plan = Plan::new(None, 4_000, 0, true);
    let mut scene = plan.scene(4_000);
    let root = plan.rebuilt_root();
    assert!(!Arc::ptr_eq(&root, &plan.revision));
    for empty in [true, false] {
        if !empty {
            scene.place((BORROWED, 0, 21_000, 8_000));
        }
        let snapshot = crate::encode_lfrs(&scene.world.capture_snapshot().unwrap());
        let reload = |source| {
            crate::restore_lfrs(
                &snapshot,
                root.clone(),
                scene.world.profiles().profile_set().clone(),
                source,
                scene.world.config(),
                ExecutionConfig::new(std::num::NonZeroU32::MIN),
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
            )
        };
        assert!(reload(plan.input().source).is_err());
        reload(scene.world.committed_source().clone()).unwrap();
    }
}

#[test]
fn clearance_needs_evidence_even_without_an_active_window() {
    let plan = Plan::new(None, 4_000, 0, true);
    assert!(matches!(
        TrafficWorld::install(plan.input()),
        Err(InstallError::Clearance(ClearanceError::Source))
    ));
    let mut scene = plan.scene(4_000);
    let check = |scene: &Bench| {
        let snap = scene.world.capture_snapshot().unwrap();
        restore(scene, &snap, scene.world.committed_source().clone()).unwrap();
        assert!(restore(scene, &snap, plan.input().source).is_err());
    };
    check(&scene);
    let (input, stations) = scene.input_on(BORROWED, 0, 21_000, 8_000);
    let vehicle = scene.world.spawn_vehicle(input).unwrap();
    scene.cars.push(Placed { vehicle, stations });
    check(&scene);
    for _ in 0..11 {
        scene.step();
    }
    assert!(scene.world.state.clearance_windows(vehicle).is_some());
    for _ in 0..14 {
        scene.step();
    }
    assert!(!scene.holds(0));
    check(&scene);
}

#[test]
fn clearance_evidence_must_cover_exactly_the_declared_paths_and_steering() {
    let plan = Plan::new(None, 4_000, 0, true);
    let loan = plan.path(BORROWED[0]);
    let main = plan.path(ORDINARY[0]);
    for mut delivered in [
        vec![(loan, STEERING), (main, STEERING)],
        vec![(main, STEERING)],
        vec![(
            loan,
            BorrowedSteering {
                verified_speed_mm_s: 90_000,
                ..STEERING
            },
        )],
    ] {
        delivered.sort_by_key(|(id, _)| *id);
        let mut input = plan.input();
        let proof = BorrowedTurnEvidence::fixture_for(&input, &plan.source, 3_000, &delivered);
        input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
        assert!(matches!(
            TrafficWorld::install(input),
            Err(InstallError::Clearance(ClearanceError::Source))
        ));
    }
    let ordinary = Plan::build(None, 4_000, 0, true, |n| n.streams[0].borrowed = false);
    let mut input = ordinary.input();
    let proof = BorrowedTurnEvidence::fixture_for(
        &input,
        &ordinary.source,
        3_000,
        &[(ordinary.path(BORROWED[0]), STEERING)],
    );
    input.source = input.source.with_borrowed_turn_evidence(Arc::new(proof));
    assert!(matches!(
        TrafficWorld::install(input),
        Err(InstallError::Clearance(ClearanceError::Source))
    ));
}

#[test]
fn empty_snapshot_on_two_borrowed_paths_rejects_partial_evidence() {
    // 两条借道路径同级、互不让行。只签发其中一条路径的有效证明。
    let plan = Plan::build(None, 4_000, 0, false, |n| n.streams[1].borrowed = true);
    let input = plan.input();
    let proof = BorrowedTurnEvidence::fixture_for(
        &input,
        &plan.source,
        3_000,
        &[(plan.path(BORROWED[0]), STEERING)],
    );
    let partial = input.source.with_borrowed_turn_evidence(Arc::new(proof));
    let scene = plan.scene(3_000);
    let snap = scene.world.capture_snapshot().unwrap();
    restore(&scene, &snap, scene.world.committed_source().clone()).unwrap();
    assert!(matches!(
        restore(&scene, &snap, partial),
        Err(crate::SnapshotRestoreError::Install(
            InstallError::Clearance(ClearanceError::Source)
        ))
    ));
}

#[test]
fn historical_durations_are_whole_ticks_even_with_a_controller_offset() {
    let a = Plan::new(None, 8_000, 25, true);
    let b = Plan::new(Some(&a), 4_000, 25, true);
    let c = Plan::new(Some(&b), 10_000, 25, true);
    let mut scene = a.scene(3_000);
    let (input, stations) = scene.input_on(ORDINARY, 0, 21_000, 8_000);
    let vehicle = scene.world.spawn_vehicle(input).unwrap();
    scene.cars.push(Placed { vehicle, stations });
    for _ in 0..11 {
        scene.step();
    }
    assert!(scene.holds(0));
    for target in [&b, &c] {
        let txn = begin(&mut scene, target, 3_000).unwrap();
        let _events = txn.commit(&mut scene.world).unwrap();
    }
    let mut snap = scene.world.capture_snapshot().unwrap();
    let original = scene.world.state.clearance_windows(vehicle).unwrap();
    assert_eq!(original.tightest.unwrap().deadline_ms, 9975);
    let can_restore = |snap: &crate::CapturedSnapshot| {
        restore(&scene, snap, scene.world.committed_source().clone()).is_ok()
    };
    assert!(can_restore(&snap));
    for (delta_start, delta_deadline) in [(1, 0), (0, 25), (-9_007_199_254_741_000_i64, 0)] {
        let mut windows = original;
        let tight = windows.tightest.as_mut().unwrap();
        tight.yellow_start_ms += delta_start;
        tight.deadline_ms += delta_deadline;
        snap.vehicles[0]
            .conflict_reservation
            .as_mut()
            .unwrap()
            .set_clearance_windows(Some(windows))
            .unwrap();
        assert!(!can_restore(&snap));
    }
}

#[test]
fn late_crossing_keeps_its_budget_until_the_tail_clears() {
    let plan = Plan::new(None, 4_000, 4_900, true);
    let mut scene = plan.scene(4_000);
    let (input, stations) = scene.input_on(ORDINARY, 0, 19_000, 10_000);
    let vehicle = scene.world.spawn_vehicle(input).unwrap();
    scene.cars.push(Placed { vehicle, stations });
    for _ in 0..11 {
        scene.step();
    }
    assert_eq!(
        scene
            .world
            .conflict_reservation(vehicle)
            .unwrap()
            .acquired_tick(),
        11
    );
    let saved = scene.world.state.clearance_windows(vehicle).unwrap();
    assert_eq!(saved.original.deadline_ms, 5_100);
    for _ in 11..19 {
        let snap = scene.world.capture_snapshot().unwrap();
        assert_eq!(scene.world.state.clearance_windows(vehicle), Some(saved));
        let restored = restore(&scene, &snap, plan.certified(3_000).source).unwrap();
        assert_eq!(restored.world.capture_snapshot().unwrap(), snap);
        check_resume(&mut scene, &plan, plan.certified(4_000).source);
        scene.step();
    }
    assert!(!scene.holds(0));
    assert!(scene.world.state.clearance_windows(vehicle).is_none());
}

#[test]
fn borrowed_route_upstream_seams_use_the_entered_edge_speed_limit() {
    let plan = Plan::build(None, 4_000, 0, true, |network| {
        network.roads.extend([("A", -51., -40.), ("B", -40., -30.)]);
        network.links.extend([("A", "B"), ("B", "loan-in")]);
    });
    let mut scene = plan.scene(3_000);
    let route = &["A", "B", "loan-in", "loan-out"];
    let (input, _) = scene.input_on(route, 0, 11_000, 10_000);
    scene.world.spawn_vehicle(input).unwrap();
    let mut snap = scene.world.capture_snapshot().unwrap();
    // A→B 降速，B→进口升速。两种坐标都必须遵守实际进入边的限速。
    for (hop, len, limit) in [(0, 11_000, 10_000), (1, 10_000, 30_000)] {
        for (index, progress) in [(hop, len), (hop + 1, 0)] {
            for speed in [limit, limit + 1] {
                snap.vehicles[0].route_edge_index = index;
                snap.vehicles[0].progress_mm = progress;
                snap.vehicles[0].speed_mm_s = speed;
                let reload = restore(&scene, &snap, scene.world.committed_source().clone());
                assert_eq!(
                    reload.is_ok(),
                    speed == limit,
                    "hop {index} at {progress}, speed {speed}: {:?}",
                    reload.as_ref().map(|_| ())
                );
            }
        }
    }
}

#[test]
fn borrowed_gap_profile_is_dedicated_across_zones_even_with_equal_values() {
    for key in ["gap", "ordinary-gap"] {
        let plan = Plan::build(None, 4_000, 0, true, |network| {
            network.roads.extend([
                ("u-in", -30., 0.),
                ("u-out", 0., 40.),
                ("v-in", -30., 0.),
                ("v-out", 0., 40.),
            ]);
            network.links.extend([("u-in", "u-out"), ("v-in", "v-out")]);
            network.paths.extend([
                path("u-path", &["u-in", "u-out"], &[0]),
                path("v-path", &["v-in", "v-out"], &[0]),
            ]);
            network.streams.extend([
                stream("u", "u-path", "far", ((1, 0.5), (1, 4.)), &["v"]),
                stream("v", "v-path", "far", ((1, 0.5), (1, 4.)), &[]),
            ]);
            network.streams[2].gap_profile = key;
        });
        let result = TrafficWorld::install(plan.certified(3_000));
        if key == "gap" {
            assert!(matches!(
                result,
                Err(InstallError::Clearance(ClearanceError::Policy))
            ));
        } else {
            result.unwrap();
        }
    }
}
