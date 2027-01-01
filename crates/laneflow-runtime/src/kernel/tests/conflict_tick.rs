use std::sync::Arc;
use std::time::Instant;

/// 与 waiting::tests::install_execution 同义的本地副本（避免跨测试
/// 模块引用私有助手）。
fn install_execution(world: &mut TrafficWorld, workers: u32) {
    world.execution = crate::kernel::execution::WorldExecution::start_private(
        crate::ExecutionConfig::new(std::num::NonZeroU32::new(workers).unwrap()),
        &world.state,
    );
}

use super::*;

use crate::TickInput;
use crate::admin::cutover_migration::tests::{
    conflict_scale_revision, conflict_scale_world, conflict_scale_world_with_identity,
};
use crate::kernel::conflict::{
    ApproachFrontierCell, conflict_work_counts, reset_conflict_work_counts,
};

#[test]
fn preview_and_candidate_slots_keep_local_causes_until_consumption() {
    use crate::kernel::execution::DispatchSlot;
    use crate::kernel::tick::{PreviewError, WaitingPreviewSlot};
    use std::mem::size_of;

    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    type PreviewSlot = DispatchSlot<Result<WaitingPreviewSlot, PreviewError>>;
    let _: &[PreviewSlot] = &world.state.workspace.waiting_preview_slots;
    let _: &[DispatchSlot<CandidateReport>] = &world.state.workspace.conflict_slots;
    let vehicle = world.live_vehicles()[0];
    let state = world.state.vehicle_state(vehicle).unwrap();
    let mut step = world.state.step_workspace();
    step.workspace.conflict_inputs.push((vehicle, 0, 0, state));
    for (local, public) in [
        (
            PreviewError::Invariant(GateInvariant::Waiting),
            crate::StepError::WaitingInvariantViolation,
        ),
        (
            PreviewError::Invariant(GateInvariant::Conflict),
            crate::StepError::ConflictInvariantViolation,
        ),
        (
            PreviewError::NonFiniteMotion,
            crate::StepError::NonFiniteMotion,
        ),
    ] {
        assert_eq!(crate::StepError::from(local), public);

        let scratch = CandidateScratch {
            cells: Vec::with_capacity(3),
            claims: Vec::with_capacity(2),
        };
        let retained = scratch.cells.capacity() * size_of::<crate::ConflictPassageAddress>()
            + scratch.claims.capacity() * size_of::<crate::DownstreamInterval>();
        let buffers = (scratch.cells.as_ptr(), scratch.claims.as_ptr());
        let report = CandidateReport::Failed {
            cache: CacheUpdates::default(),
            error: local,
            scratch,
        };
        assert_eq!(report.retained_logical_bytes(), retained);
        let mut slots = [DispatchSlot::Done(report)];
        assert_eq!(step.consume_conflict_slots(&mut slots, 1), Err(public));
        let [DispatchSlot::Done(spent @ CandidateReport::Spent(_))] = slots else {
            panic!("失败报告消费后必须归还暂存");
        };
        assert_eq!(spent.retained_logical_bytes(), retained);
        let returned = spent.into_scratch();
        assert_eq!((returned.cells.as_ptr(), returned.claims.as_ptr()), buffers);
    }
    assert_eq!(size_of::<PreviewError>(), 1);
    eprintln!(
        "dispatch-layout preview-error={} preview-slot={} candidate={} candidate-slot={} public-error={}",
        size_of::<PreviewError>(),
        size_of::<PreviewSlot>(),
        size_of::<CandidateReport>(),
        size_of::<DispatchSlot<CandidateReport>>(),
        size_of::<crate::StepError>()
    );
}

#[test]
fn gate_cache_requires_full_identity_position_and_present_result() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(2);
    world.state.rebuild_occupancy_index().unwrap();
    world.state.prepare_waiting_step(0.1).unwrap();
    let read = world.state.read_view();
    let vehicle = world.live_vehicles()[0];
    let state = read.vehicle_state(vehicle).unwrap();
    assert!(gate_may_be_reached(read, &state, 0.1));
    let mut cache = world.state.workspace.motion_cache.clone();
    let sequence = cache[0].update_sequence;
    assert_eq!(cache[0].gate_reachable, Some(true));
    // 故意毒化为不可达：匹配时消费；任一身份条件失败必须重新保守求值。
    cache[0].gate_reachable = Some(false);
    let query = |entries: &[crate::kernel::tick::MotionCacheEntry], sequence, index| {
        cached_gate_may_be_reached(read, entries, &state, sequence, index, 0.1)
    };
    assert!(!query(&cache, sequence, 0));
    assert!(query(&cache, sequence + 1, 0));
    assert!(query(&cache, sequence, 1));
    assert!(query(&[], sequence, 0));
    cache[0].vehicle = VehicleHandle::new(vehicle.index(), vehicle.generation() + 1);
    assert!(query(&cache, sequence, 0));
    cache[0].vehicle = vehicle;
    cache[0].gate_reachable = None;
    assert!(query(&cache, sequence, 0));
    eprintln!(
        "p3-cache-layout motion={} waiting={} waiting-slot={} conflict-slot={}",
        std::mem::size_of::<crate::kernel::tick::MotionCacheEntry>(),
        std::mem::size_of::<crate::kernel::tick::WaitingPreviewEntry>(),
        std::mem::size_of::<
            crate::kernel::execution::DispatchSlot<crate::kernel::tick::WaitingPreviewResult>,
        >(),
        std::mem::size_of::<crate::kernel::execution::DispatchSlot<CandidateReport>>(),
    );
}

#[test]
fn gate_cache_keeps_zero_boundary_lookback_and_reads_changed_route() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    let old = world.live_vehicles()[0];
    let mut state = world.state.vehicle_state(old).unwrap();
    let gate = world.state.compiled_route(state.route).unwrap().gate_hops[0];
    state.route_edge_index = gate + 1;
    state.progress_mm = 0;
    state.carry_um = 0;
    world
        .state
        .committed
        .vehicles
        .slot_mut(old.index() as usize)
        .state = Some(state);
    let read = world.state.read_view();
    let entry = read.waiting_preview_entry(old, 0, 0.1, true).unwrap();
    assert_eq!(entry.gate_reachable, Some(true));
    assert_eq!(
        read.waiting_preview_entry(old, 0, 0.1, false)
            .unwrap()
            .gate_reachable,
        None
    );

    // 前一拍的逻辑条目不能随槽位或路线变化复活。
    let edges = world.route_edges(state.route).unwrap().to_vec();
    let progress = world.traffic().lane_lengths_millimetres()[edges[0].index()] - 1;
    world.despawn_vehicle(old).unwrap();
    world.remove_route(state.route).unwrap();
    let route = world
        .register_route(crate::RouteRegisterInput::new(edges))
        .unwrap();
    let new = world
        .spawn_vehicle(
            crate::VehicleSpawnInput::new(state.profile, route, 0, progress, 10_000)
                .with_open_entrance(),
        )
        .unwrap();
    assert_eq!(old.index(), new.index());
    assert_ne!(old, new);
    assert_ne!(state.route, route);
    world.state.rebuild_occupancy_index().unwrap();
    world.state.prepare_waiting_step(0.1).unwrap();
    let cached = world.state.workspace.motion_cache[0];
    assert_eq!(cached.vehicle, new);
    assert_eq!(cached.gate_reachable, Some(true));
    world.step(TickInput::new(100)).unwrap();
    assert!(world.state.workspace.motion_cache.is_empty());
}

#[test]
fn gate_scope_retains_boundaries_and_unknown_motion() {
    let world = crate::kernel::waiting::tests::multi_gate_world(1);
    let vehicle = world.state.committed.live_order[0];
    let read = world.state.read_view();
    let mut state = read.vehicle_state(vehicle).unwrap();
    let route = read.compiled_route(state.route).unwrap();
    let gate = route.gate_hops[0];
    let length = world.traffic().lane_lengths_millimetres()[route.edges[gate as usize].index()];
    state.route_edge_index = gate;
    state.speed_mm_s = 0;
    state.progress_mm = length - 1;
    assert!(gate_may_be_reached(read, &state, 0.1));
    state.progress_mm = 0;
    assert!(!gate_may_be_reached(read, &state, 0.1));
    state.speed_mm_s = 100_001;
    assert!(gate_may_be_reached(read, &state, 0.1));
    state.speed_mm_s = 0;
    assert!(gate_may_be_reached(read, &state, f32::NAN));
    assert!(gate_may_be_reached(read, &state, 0.001));
    state.route_edge_index = gate + 1;
    assert!(gate_may_be_reached(read, &state, 0.1));
    state.route_edge_index = route.edges.len() as u32 - 1;
    state.progress_mm = 1;
    assert!(!gate_may_be_reached(read, &state, 0.1));
}

#[test]
fn gate_scope_uses_current_vehicle_generation() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    let old = world.state.committed.live_order[0];
    let state = world.state.vehicle_state(old).unwrap();
    world.despawn_vehicle(old).unwrap();
    let new = world
        .spawn_vehicle(
            crate::VehicleSpawnInput::new(
                state.profile,
                state.route,
                state.route_edge_index,
                state.progress_mm,
                state.speed_mm_s,
            )
            .with_open_entrance(),
        )
        .unwrap();
    assert_eq!(old.index(), new.index());
    assert_ne!(old, new);
    let read = world.state.read_view();
    assert!(read.vehicle_state(old).is_none());
    assert!(gate_may_be_reached(
        read,
        &read.vehicle_state(new).unwrap(),
        0.1
    ));
    world.step(TickInput::new(100)).unwrap();
}

/// #792：故障注入按世界身份隔离，启用注入的测试世界必须独占身份；
/// 本区间（708_xxx）保留给启用注入的测试，禁止与其它测试共用。
const GATE_SCOPE_INJECT_WORLD: u64 = 708_001;
const P2_EXCLUDED_INJECT_WORLD: u64 = 708_002;
const ALLOCATION_EVIDENCE_INJECT_WORLD: u64 = 708_003;
const SCRATCH_SURVIVES_INJECT_WORLD: u64 = 708_004;
const F4_INJECT_WORLD: u64 = 708_005;
const UNSUFFIX_RECOVER_INJECT_WORLD: u64 = 708_006;

#[test]
fn cache_scan_discovery_falls_back_to_live_order_when_rows_disagree() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    let discover = |swap: bool| {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(32);
        install_execution(&mut world, 4);
        world.state.rebuild_occupancy_index().unwrap();
        world.state.prepare_waiting_step(0.1).unwrap();
        assert_eq!(
            world.state.workspace.motion_cache.len(),
            world.state.derived.active_order.len(),
            "cache covers every Active vehicle"
        );
        if swap {
            // 缓存行不再按 live 序递增：按缓存行扫描必须整体改走 live 序。
            world.state.workspace.motion_cache.swap(1, 2);
        }
        world
            .state
            .prepare_conflict_step(0.1, 1, Some(world.execution.resources()))
            .unwrap();
        world
            .state
            .workspace
            .conflict_inputs
            .iter()
            .map(|input| (input.0, input.1, input.2))
            .collect::<Vec<_>>()
    };
    let expected = discover(false);
    assert!(!expected.is_empty());
    assert_eq!(discover(true), expected);
}

#[test]
fn gate_scope_sparse_inputs_match_full_scan_with_retry_and_reuse() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    fn fixture(workers: u32) -> TrafficWorld {
        let mut world =
            crate::kernel::waiting::tests::multi_gate_world_with_id(32, GATE_SCOPE_INJECT_WORLD);
        for index in 0..world.state.committed.vehicles.len() {
            let mut slot = world.state.committed.vehicles.slot_mut(index);
            if index % 2 == 0 {
                slot.state.as_mut().unwrap().progress_mm = 0;
            }
        }
        world.state.rebuild_occupancy_index().unwrap();
        let old = world.live_vehicles()[3];
        let state = world.state.vehicle_state(old).unwrap();
        world.despawn_vehicle(old).unwrap();
        let new = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    state.profile,
                    state.route,
                    state.route_edge_index,
                    state.progress_mm,
                    state.speed_mm_s,
                )
                .with_open_entrance(),
            )
            .unwrap();
        assert_eq!(old.index(), new.index());
        assert_ne!(old, new);
        install_execution(&mut world, workers);
        world
    }
    for (workers, limit) in [1, 2, 4, 8, 16]
        .into_iter()
        .flat_map(|workers| [0, 7, usize::MAX].map(|limit| (workers, limit)))
    {
        let _cache = crate::kernel::tick::transaction_tests::CacheLimitGuard::set(limit);
        let mut reference = fixture(1);
        let mut world = fixture(workers);
        let before = world.capture_snapshot().unwrap();
        {
            // 过滤后的末位：跨越多个远门缓存位且包含同槽新代次。
            let _failure = super::inject_conflict_nonfinite(world.state.binding.world_id, &[15]);
            assert_eq!(
                world.step(TickInput::new(100)),
                Err(StepError::NonFiniteMotion)
            );
        }
        assert_eq!(world.capture_snapshot().unwrap(), before);
        for tick in 0..64 {
            let expected = {
                let _full = super::full_conflict_scan();
                reference.step(TickInput::new(100)).unwrap()
            };
            let actual = world.step(TickInput::new(100)).unwrap();
            assert_eq!(actual, expected, "workers={workers} tick={tick}");
            assert_eq!(
                world.capture_snapshot().unwrap(),
                reference.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                reference.latest_conflict_decisions()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                reference.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_transition_events(),
                reference.latest_transition_events()
            );
            if tick == 0 && workers > 1 {
                let inputs = &world.state.workspace.conflict_inputs;
                assert_eq!(inputs.len(), 16);
                assert!(
                    inputs
                        .iter()
                        .enumerate()
                        .any(|(index, input)| index != input.2)
                );
                assert!(
                    inputs
                        .iter()
                        .all(|input| world.state.vehicle_state(input.0).is_some())
                );
            }
        }
    }
}

#[test]
fn p2_cached_scope_preserves_horizon_and_full_fallback_near_boundaries() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    let vehicle = world.live_vehicles()[0];
    let original = world.state.vehicle_state(vehicle).unwrap();
    let route = world.state.compiled_route(original.route).unwrap();
    let gate = route.gate_hops[0];
    let length = world.traffic().lane_lengths_millimetres()[route.edges[gate as usize].index()];
    let mut skipped = 0;
    let mut retained = 0;
    for (distance, speed, carry) in [(1, 0, 0), (50, 0, 999), (1_000, 0, 0), (1_000, 100_001, 0)] {
        world
            .state
            .committed
            .vehicles
            .slot_mut(vehicle.index() as usize)
            .state = Some(crate::VehicleState {
            route_edge_index: gate,
            progress_mm: length - distance,
            speed_mm_s: speed,
            carry_um: carry,
            ..original
        });
        world.state.rebuild_occupancy_index().unwrap();
        let view = world.state.read_view();
        let full = view.waiting_preview_entry(vehicle, 0, 0.1, false).unwrap();
        let cached = view.waiting_preview_entry(vehicle, 0, 0.1, true).unwrap();
        assert_eq!(cached.horizon, full.horizon);
        assert!(full.preview.is_some(), "fixture must enter full preview");
        if cached.gate_reachable == Some(false) {
            assert!(cached.preview.is_none());
            skipped += 1;
        } else {
            assert_eq!(cached.preview.unwrap().next, full.preview.unwrap().next);
            retained += 1;
        }
    }
    assert!(
        skipped > 0 && retained > 0,
        "exercise exclusion and fallback"
    );
}

#[test]
fn p2_excluded_preview_still_fails_atomically_in_p5_and_retries() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let _p2 = crate::kernel::waiting::force_preview_dispatch();
    let _p5 = crate::kernel::tick::force_motion_dispatch();
    fn fixture(workers: u32) -> TrafficWorld {
        let mut world =
            crate::kernel::waiting::tests::multi_gate_world_with_id(16, P2_EXCLUDED_INJECT_WORLD);
        let owner = world.live_vehicles()[0];
        let state = world.state.vehicle_state(owner).unwrap();
        let route = world.state.compiled_route(state.route).unwrap();
        let gate = route.gate_hops[0];
        let length = world.traffic().lane_lengths_millimetres()[route.edges[gate as usize].index()];
        world
            .state
            .committed
            .vehicles
            .slot_mut(owner.index() as usize)
            .state = Some(crate::VehicleState {
            route_edge_index: gate,
            progress_mm: length - 1_000,
            speed_mm_s: 0,
            ..state
        });
        world.state.rebuild_occupancy_index().unwrap();
        let entry = world
            .state
            .read_view()
            .waiting_preview_entry(owner, 0, 0.1, true)
            .unwrap();
        assert_eq!(entry.gate_reachable, Some(false));
        assert!(entry.horizon.is_some() && entry.preview.is_none());
        install_execution(&mut world, workers);
        world
    }
    for workers in [1, 2, 4, 8, 16] {
        let mut world = fixture(workers);
        let mut fresh = fixture(workers);
        let before = world.capture_snapshot().unwrap();
        {
            let _failure =
                crate::kernel::tick::inject_motion_nonfinite(world.state.binding.world_id, &[0]);
            assert_eq!(
                world.step(TickInput::new(100)),
                Err(StepError::NonFiniteMotion)
            );
        }
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert!(world.state.workspace.motion_cache.is_empty());
        for _ in 0..8 {
            assert_eq!(
                world.step(TickInput::new(100)).unwrap(),
                fresh.step(TickInput::new(100)).unwrap()
            );
            assert_eq!(
                world.capture_snapshot().unwrap(),
                fresh.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.latest_transition_events(),
                fresh.latest_transition_events()
            );
            assert!(world.state.workspace.motion_cache.is_empty());
        }
    }
}

#[test]
fn p2_scope_matches_uncached_reference_through_waiting_hold_and_release() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = crate::kernel::waiting::force_preview_dispatch();
    for workers in [1, 2, 4, 8, 16] {
        let mut reference = crate::kernel::waiting::tests::multi_gate_world(16);
        let mut world = crate::kernel::waiting::tests::multi_gate_world(16);
        install_execution(&mut world, workers);
        let owner = world.live_vehicles()[0];
        let mut held = false;
        let mut released = false;
        for tick in 0..512 {
            let expected = {
                let _cache = crate::kernel::tick::transaction_tests::CacheLimitGuard::set(0);
                reference.step(TickInput::new(100)).unwrap()
            };
            assert_eq!(world.step(TickInput::new(100)).unwrap(), expected);
            assert_eq!(
                world.capture_snapshot().unwrap(),
                reference.capture_snapshot().unwrap(),
                "workers={workers} tick={tick}"
            );
            assert_eq!(
                world.latest_transition_events(),
                reference.latest_transition_events()
            );
            if world.vehicle(owner).unwrap().waiting_membership().is_some() {
                held = true;
            } else if held {
                released = true;
                break;
            }
        }
        assert!(held && released, "real waiting lifecycle must complete");
    }
}

#[test]
fn finalize_dispatch_visits_each_assigned_slot_exactly_once_before_returning() {
    use super::schedule::FINALIZE_MAX_PARTS;
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let mut world = conflict_scale_world(conflict_scale_revision(), 32);
    for workers in [1, 4, 16] {
        install_execution(&mut world, workers);
        let resources = world.execution.resources();
        for wanted in 0..=FINALIZE_MAX_PARTS {
            let mut slots = [None; FINALIZE_MAX_PARTS];
            resources.for_each_part(&mut slots[..wanted], 1, |part, output| {
                assert_eq!(output.len(), 1);
                assert!(output[0].replace(part).is_none());
            });
            for (index, slot) in slots.iter().enumerate() {
                assert_eq!(*slot, (index < wanted).then_some(index));
            }
        }
    }
}

#[test]
fn private_finalize_growth_failure_retries_only_the_resource_rows_before_publication() {
    use super::schedule::{FINALIZE_MAX_PARTS, FinalizePart, FinalizeSummary};
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let revision = conflict_scale_revision();
    let mut reference = conflict_scale_world(Arc::clone(&revision), 32);
    let mut world = conflict_scale_world(revision, 32);
    install_execution(&mut world, 4);
    {
        let mut parts = world.execution.resources().finalize_parts().unwrap();
        parts.resize_with(FINALIZE_MAX_PARTS, FinalizePart::default);
        for part in parts.iter_mut() {
            // 模拟复用带有上拍成功标记的缓冲。拒绝增长的段必须显式覆盖它。
            part.summary = Some(FinalizeSummary {
                reservation_passages: usize::MAX,
                may_emit_non_entry: true,
            });
            part.deny_growth = true;
        }
    }
    let mut fallback_tick = None;
    for tick in 0..4096 {
        let expected = reference.step(TickInput::new(4)).unwrap();
        assert_eq!(world.step(TickInput::new(4)).unwrap(), expected);
        assert_eq!(
            world.capture_snapshot().unwrap(),
            reference.capture_snapshot().unwrap()
        );
        assert_eq!(
            world.latest_conflict_decisions(),
            reference.latest_conflict_decisions()
        );
        assert_eq!(
            world.latest_transition_events(),
            reference.latest_transition_events()
        );
        let mut parts = world.execution.resources().finalize_parts().unwrap();
        if let Some(previous) = fallback_tick {
            if tick >= previous + 2 {
                return;
            }
        } else {
            assert!(
                parts
                    .iter()
                    .all(|part| part.decisions.capacity() == 0 && part.transitions.capacity() == 0)
            );
            if parts.iter().any(|part| !part.deny_growth) {
                for part in parts.iter().filter(|part| !part.deny_growth) {
                    assert!(part.summary.is_none());
                }
                fallback_tick = Some(tick);
                for part in parts.iter_mut() {
                    part.deny_growth = false;
                }
            }
        }
    }
    panic!("fixture must exercise a private output growth followed by two more steps");
}

#[test]
fn gate_scope_resource_lifecycle_matches_full_scan() {
    use crate::kernel::conflict::{conflict_work_counts, reset_conflict_work_counts};

    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    let revision = conflict_scale_revision();
    for workers in [1, 2, 4, 8, 16] {
        let mut reference = conflict_scale_world(Arc::clone(&revision), 32);
        let mut world = conflict_scale_world(Arc::clone(&revision), 32);
        install_execution(&mut world, workers);
        let leader = world.live_vehicles()[0];
        let mut held = false;
        let mut cleared = false;
        // 目标是见证一次完整释放，最多推进 16.384 秒仿真时间。
        for tick in 0..4_096 {
            let expected = {
                let _cache = crate::kernel::tick::transaction_tests::CacheLimitGuard::set(0);
                let _full = super::full_conflict_scan();
                reference.step(TickInput::new(4)).unwrap()
            };
            reset_conflict_work_counts();
            assert_eq!(world.step(TickInput::new(4)).unwrap(), expected);
            // 线程本地计数只在串行执行时覆盖整个批次。
            if workers == 1 {
                let scanned = conflict_work_counts().reservation_rows_scanned;
                if tick == 0 {
                    assert_eq!(scanned, 0);
                } else if held {
                    assert!(scanned > 0);
                }
            }
            assert_eq!(
                world.capture_snapshot().unwrap(),
                reference.capture_snapshot().unwrap(),
                "workers={workers} tick={tick}"
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                reference.latest_conflict_decisions()
            );
            assert_eq!(
                world.latest_transition_events(),
                reference.latest_transition_events()
            );
            if world.conflict_reservation(leader).is_some() {
                held = true;
            } else if held {
                cleared = true;
                break;
            }
        }
        assert!(
            held && cleared,
            "必须实际覆盖资源取得、跨拍持有和清空: held={held} cleared={cleared} leader={:?}",
            world.vehicle(leader)
        );
    }
}

#[test]
fn rejected_waiting_bundle_has_no_claim_counter_or_granted_output() {
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    assert_eq!(
        world
            .state
            .workspace
            .conflict_schedule
            .retained_logical_bytes(),
        0
    );
    world.state.rebuild_occupancy_index().unwrap();
    world.state.prepare_waiting_step(0.1).unwrap();
    world
        .state
        .prepare_conflict_candidates(0.1, 1, None)
        .unwrap();
    assert_eq!(world.state.workspace.conflict_candidates.len(), 1);
    // 单独验证组合仲裁拒绝与 Waiting 发布的接缝；SCC 本身由 arbiter 测试覆盖。
    world.state.workspace.conflict_candidates[0].preflight_no_grant =
        Some(ConflictNoGrantReason::WaitingCycle);
    world.state.acquire_conflict_candidates(1).unwrap();
    assert!(
        world
            .state
            .workspace
            .conflict_schedule
            .retained_logical_bytes()
            > 0
    );
    assert!(world.state.workspace.waiting_claims.is_empty());
    let candidate = world.state.workspace.conflict_candidates[0];
    let old = world.vehicle(candidate.vehicle).unwrap();
    let phase = world.state.step_workspace();
    let next = phase
        .read_view()
        .advance_active_vehicle_with_waiting_stop(
            old,
            0.1,
            phase.waiting_stop_for(&old).unwrap(),
            phase.conflict_stop_for(&old).unwrap(),
        )
        .unwrap();
    let mut updates = [(candidate.vehicle.index() as usize, next)];
    world.state.finalize_waiting_step(&mut updates).unwrap();
    world.state.finalize_conflict_step(&mut updates).unwrap();
    world.state.finalize_waiting_outputs(&updates, 1).unwrap();
    assert_eq!(
        world.state.workspace.waiting_staged_decisions[0].outcome(),
        crate::WaitingDecisionOutcome::NoGrant(crate::WaitingNoGrantReason::CombinedResource(
            ConflictNoGrantReason::WaitingCycle
        ))
    );
    assert!(updates[0].1.waiting_membership.is_none());
    assert!(world.state.workspace.staged_transition_events.is_empty());
    assert!(
        world
            .state
            .committed
            .waiting_zones
            .iter()
            .all(|zone| zone.next_admission_sequence == 0)
    );
}

fn percentile_samples(world: &mut TrafficWorld) -> (u128, u128) {
    let mut samples = Vec::with_capacity(21);
    for sample in 0..24 {
        let started = Instant::now();
        world
            .step(TickInput::new(
                world.state.binding.config.fixed_delta_time_ms(),
            ))
            .expect("Conflict scale tick");
        if sample >= 3 {
            samples.push(started.elapsed().as_nanos());
        }
    }
    samples.sort_unstable();
    (samples[10], samples[19])
}

fn arbitration_samples(world: &mut TrafficWorld) -> (u128, u128) {
    let mut samples = Vec::with_capacity(21);
    for sample in 0..24 {
        let started = Instant::now();
        world
            .state
            .prepare_conflict_step(0.004, world.tick_index() + 1, None)
            .expect("Conflict arbitration sample");
        if sample >= 3 {
            samples.push(started.elapsed().as_nanos());
        }
    }
    samples.sort_unstable();
    (samples[10], samples[19])
}

#[test]
fn eta_preparation_count_does_not_grow_with_passages() {
    use laneflow_static_contract::{EntityKind, ParticipantStreamOrdinal, RightOfWayPolicySetId};
    for multiple_passages in [false, true] {
        let revision = crate::admin::cutover_migration::tests::conflict_frontier_revision(
            multiple_passages,
            false,
        );
        let stream = (0..3)
            .filter_map(|raw| {
                revision
                    .conflict()
                    .participant_stream(ParticipantStreamOrdinal::from_raw(raw))
            })
            .max_by_key(|stream| stream.passages().len())
            .unwrap();
        let edges = revision
            .traffic()
            .maneuvers()
            .maneuver_path(stream.maneuver_path())
            .unwrap()
            .edges()
            .to_vec();
        let entry_length = revision.traffic().lane_lengths_millimetres()[edges[0].index()];
        let origin = *revision.canonical_origin();
        let policy = RightOfWayPolicySetId::from_untyped(
            laneflow_compiler::derive_canonical_stable_id_v1(
                EntityKind::RightOfWayPolicySet,
                "city/runtime-live-conflict-cutover",
                "policy",
            )
            .unwrap(),
        );
        let mut world = TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::conflict(
                "city/runtime-live-conflict-cutover",
            ),
            revision,
            config: crate::WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 1,
                route_capacity: 1,
                route_edge_occurrence_capacity: 3,
                route_conflict_occurrence_capacity: 3,
                fixed_delta_time_ms: 4,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: crate::CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://eta-count",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .unwrap(),
            },
            world_id: WorldId::new(676),
            policy_selection: crate::WorldPolicySelection::Pinned(crate::PolicyPin { policy }),
        })
        .unwrap();
        let route = world
            .register_route(crate::RouteRegisterInput::new(edges))
            .unwrap();
        let vehicle = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    entry_length - 1,
                    10_000,
                )
                .with_open_entrance(),
            )
            .unwrap();
        reset_conflict_work_counts();
        world
            .state
            .step_workspace()
            .rebuild_conflict_frontier(None)
            .unwrap();
        let counts = conflict_work_counts();
        assert_eq!(counts.eta_preparations, 1);
        assert_eq!(
            counts.eta_distance_evaluations,
            if multiple_passages { 3 } else { 1 }
        );
        // 仅把 cursor 移至没有 future entry 的出口，隔离 frontier 准备的跳过条件。
        let mut vehicle_slot = world
            .state
            .committed
            .vehicles
            .slot_mut(vehicle.index() as usize);
        let state = vehicle_slot.state.as_mut().unwrap();
        state.route_edge_index = 2;
        state.progress_mm = 10_000;
        reset_conflict_work_counts();
        drop(vehicle_slot);
        world
            .state
            .step_workspace()
            .rebuild_conflict_frontier(None)
            .unwrap();
        assert_eq!(conflict_work_counts().eta_preparations, 0);
    }
}

#[test]
fn eta_preparation_is_per_vehicle_and_skips_routes_without_future_conflicts() {
    let revision = conflict_scale_revision();
    for vehicles in [1, 4, 16, 64] {
        let mut world = conflict_scale_world(Arc::clone(&revision), vehicles);
        reset_conflict_work_counts();
        world
            .state
            .step_workspace()
            .rebuild_conflict_frontier(None)
            .unwrap();
        let counts = conflict_work_counts();
        assert_eq!(counts.eta_preparations, vehicles as usize, "{counts:?}");
        assert_eq!(
            counts.eta_distance_evaluations, vehicles as usize,
            "{counts:?}"
        );
        for handle in world.live_vehicles().to_vec() {
            world.despawn_vehicle(handle).unwrap();
        }
        reset_conflict_work_counts();
        world
            .state
            .step_workspace()
            .rebuild_conflict_frontier(None)
            .unwrap();
        assert_eq!(conflict_work_counts().eta_preparations, 0);
    }
}
/// R3-3c：真 Conflict fixture（conflict_scale，非空 cells/downstream 候选）
/// 的分配器证据。测量在独占子进程内进行（lib 测试二进制共享
/// INSTRUMENTED_SYSTEM 全局计数分配器，父进程并行测试会污染计数）：
/// 稳态多拍分发无每候选堆分配增长（段暂存跨拍复用），失败后未消费
/// 报告的清理无泄漏性增长；预算口径与 preview_dispatch_allocation_
/// evidence 一致（Rayon scope 任务节点 = 拍数 × 阶段数 × worker）。
#[test]
fn conflict_dispatch_allocation_evidence_process() {
    if std::env::var_os("LFRT_CONFLICT_ALLOC_EVIDENCE").is_some() {
        run_conflict_dispatch_allocation_evidence();
        return;
    }
    let executable = std::env::current_exe().expect("current test executable");
    let status = std::process::Command::new(executable)
        .env("LFRT_CONFLICT_ALLOC_EVIDENCE", "1")
        .arg("kernel::conflict_tick::tests::conflict_dispatch_allocation_evidence_process")
        .arg("--exact")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .status()
        .expect("spawn evidence child process");
    assert!(status.success(), "分配证据子进程必须成功退出");
}

fn run_conflict_dispatch_allocation_evidence() {
    let _oracle = super::full_conflict_scan();
    use crate::admin::cutover_migration::tests::{
        conflict_scale_revision, conflict_scale_world_with_identity,
    };
    use stats_alloc::{INSTRUMENTED_SYSTEM, Region};

    const WORKERS: u32 = 4;
    // 完整求值 oracle 保留全部 Active，验证底层分发器与暂存分配。
    // 筛选后实际工作集由 gate_scope 和分发参与测试另行验证。
    let revision = conflict_scale_revision();
    let mut world = conflict_scale_world_with_identity(
        Arc::clone(&revision),
        1_200,
        1,
        ALLOCATION_EVIDENCE_INJECT_WORLD,
    );
    world.execution = crate::kernel::execution::WorldExecution::start_private(
        crate::ExecutionConfig::new(std::num::NonZeroU32::new(WORKERS).unwrap()),
        &world.state,
    );
    // 预热覆盖完整 reservation 周期（领头车跨区持有 reservation 再
    // 清空、后继车接任候选），让输入/槽位/暂存容量到达稳态峰值。
    for _ in 0..24 {
        world.step(TickInput::new(4)).expect("warmup step");
    }
    let counts_before = crate::kernel::conflict::conflict_work_counts();

    // 三个稳态窗（8/8/24 拍）。实测形态：每拍 12 次分配 = 3 相位 × 4
    // worker 的 Rayon scope 任务节点（执行配置 §3 豁免），另加 Rayon 全局
    // 注入队列的块分配：池外每次 install、分段并行或 scope 派生各占一格，
    // 队列按 INJECTOR_BLOCK_SLOTS 格一块分配；块数只随进池次数线性增长、
    // 与候选数无关，窗口边界可能多跨一块。稳态零
    // LaneFlow 自有分配；领头车 reservation 周期使发现位 0 在
    // None ↔ Computed 间交替，该槽位每周期一次性首物化段 Vec
    // （+1/窗，交替时上拍 None 报告无容量可回收）。证据口径：
    // ① 窗 A ≤ 节点预算 + 有界首触松弛；② 窗 B ≤ 窗 A（窗口间不增长，
    // 无每候选每拍增长、无泄漏）；③ 长窗 C（24 拍）≤ 节点预算 + 同一
    // 常数松弛（亚线性 ⇒ 非逐拍/逐候选）。
    // W1 实证：稳态窗 LaneFlow 自有分配 = 0 上界按「窗 B ≤ 窗 A、长窗
    // 亚线性、reallocations=0」刻画；实测每 ~8 拍存在 1 次有界分配
    // （W1 前后同值，已定位为非暂存链来源——段暂存复用由
    // conflict_scratch_reuse_* 测试直接见证容量），归因留待 #707
    // （dhat 剖析），此处如实登记为有界非泄漏形态。
    // crossbeam Injector 的每块格数（BLOCK_CAP）；跨窗口最多多出一块。
    const INJECTOR_BLOCK_SLOTS: u64 = 63;
    let injector_blocks =
        |injections: u64| (injections.div_ceil(INJECTOR_BLOCK_SLOTS) + 1) as usize;
    let injections_before = crate::kernel::execution::coordinator_injections();
    let broadcasts_before = crate::kernel::execution::coordinator_broadcasts();
    let region = Region::new(&INSTRUMENTED_SYSTEM);
    let mut ticks = 0_u32;
    for _ in 0..8 {
        world.step(TickInput::new(4)).expect("steady window A step");
        ticks += 1;
    }
    let stats = region.change();
    let injections_a = crate::kernel::execution::coordinator_injections() - injections_before;
    let broadcasts_a = crate::kernel::execution::coordinator_broadcasts() - broadcasts_before;
    let region_b = Region::new(&INSTRUMENTED_SYSTEM);
    for _ in 0..8 {
        world.step(TickInput::new(4)).expect("steady window B step");
    }
    let stats_b = region_b.change();
    let region_c = Region::new(&INSTRUMENTED_SYSTEM);
    let injections_before_c = crate::kernel::execution::coordinator_injections();
    let broadcasts_before_c = crate::kernel::execution::coordinator_broadcasts();
    for _ in 0..24 {
        world.step(TickInput::new(4)).expect("steady window C step");
    }
    let stats_c = region_c.change();
    let injections_c = crate::kernel::execution::coordinator_injections() - injections_before_c;
    let broadcasts_c = crate::kernel::execution::coordinator_broadcasts() - broadcasts_before_c;
    let visited = crate::kernel::conflict::conflict_work_counts().visited_passages
        - counts_before.visited_passages;
    assert!(
        world.state.derived.active_order.len() > 100,
        "分配证据必须跑在仍有活动车辆的冲突规模上，visited_passages={visited}"
    );
    // 协调器分段并行每次 broadcast 由 Rayon 分配一张固定大小的作业表（§3 豁免）。
    let node_budget =
        (ticks * 3 * WORKERS) as usize + injector_blocks(injections_a) + broadcasts_a as usize;
    assert!(
        stats.allocations <= node_budget + 8,
        "窗 A LaneFlow 分配超出节点预算+首触松弛: allocations={} budget={node_budget}",
        stats.allocations,
    );
    assert_eq!(stats.reallocations, 0, "窗 A 不得再分配: {stats:?}");
    // 两窗进池次数相同；注入队列块边界可能让窗 B 多跨一块。
    assert!(
        stats_b.allocations <= stats.allocations + 1,
        "窗 B 不得增长（无每候选每拍增长/无泄漏）: A={} B={}",
        stats.allocations,
        stats_b.allocations,
    );
    assert_eq!(stats_b.reallocations, 0, "窗 B 不得再分配");
    let node_budget_c =
        (24 * 3 * WORKERS) as usize + injector_blocks(injections_c) + broadcasts_c as usize;
    assert!(
        stats_c.allocations <= node_budget_c + 8,
        "长窗 C 必须亚线性（非逐拍/逐候选）: allocations={} budget={node_budget_c}",
        stats_c.allocations,
    );
    assert_eq!(stats_c.reallocations, 0, "窗 C 不得再分配");
    assert_eq!(stats.reallocations, 0, "稳态拍不得再分配: {:?}", stats);

    // 失败清理窗：注入首错（未消费报告滞留）→ 清注入重试 → 继续稳态；
    // 回收清理路径不得引入泄漏性分配增长。
    let world_id = world.state.binding.world_id;
    let broadcasts_before_failure = crate::kernel::execution::coordinator_broadcasts();
    let region = Region::new(&INSTRUMENTED_SYSTEM);
    {
        let _guard = super::inject_conflict_nonfinite(world_id, &[0]);
        assert!(
            world.step(TickInput::new(4)).is_err(),
            "注入首错必须公开失败"
        );
    }
    world.step(TickInput::new(4)).expect("clean retry");
    for _ in 0..4 {
        world.step(TickInput::new(4)).expect("post-failure step");
    }
    let failure_stats = region.change();
    let broadcasts_failure =
        crate::kernel::execution::coordinator_broadcasts() - broadcasts_before_failure;
    assert!(
        failure_stats.allocations <= (6 * 3 * WORKERS) as usize + broadcasts_failure as usize,
        "失败清理窗分配超预算: allocations={}",
        failure_stats.allocations
    );
    assert_eq!(failure_stats.reallocations, 0, "失败清理窗不得再分配");
    eprintln!(
        "conflict-alloc-evidence vehicles=1200 workers={WORKERS} \
             window_a_ticks={ticks} window_a_allocations={allocations} \
             window_b_allocations={b_allocations} window_c_allocations={c_allocations} \
             window_c_reallocations={c_reallocations} visited_passages={visited} \
             failure_window_allocations={failure_allocations} \
             failure_window_reallocations={failure_reallocations}",
        allocations = stats.allocations,
        b_allocations = stats_b.allocations,
        c_allocations = stats_c.allocations,
        c_reallocations = stats_c.reallocations,
        visited = visited,
        failure_allocations = failure_stats.allocations,
        failure_reallocations = failure_stats.reallocations,
    );
}

/// W1：段暂存容量复用的直接见证——非空 cells/downstream 候选在两次
/// 成功消费之间 backing 保留（Spent 归还 + 下拍任务原位复用），
/// Computed → None/Staged → Computed 交替路径不丢容量，消费失败后
/// retry 也不丢。旧实现（消费后槽位 Skipped、backing 全消失）下
/// 本测试的容量断言必失败。
#[test]
fn conflict_scratch_capacity_reused_across_successful_consumption() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    install_execution(&mut world, 4);

    fn nonzero_caps(world: &mut TrafficWorld) -> Vec<(usize, usize)> {
        let step = world.state.step_workspace();
        let mut caps: Vec<(usize, usize)> = step
            .workspace
            .conflict_slots
            .iter()
            .map(|slot| match slot {
                crate::kernel::execution::DispatchSlot::Done(report) => {
                    report.retained_logical_bytes();
                    match report {
                        CandidateReport::Resource { scratch, .. }
                        | CandidateReport::Spent(scratch) => {
                            (scratch.cells.capacity(), scratch.claims.capacity())
                        }
                        _ => (0, 0),
                    }
                }
                _ => (0, 0),
            })
            .filter(|&(cells, claims)| cells > 0 || claims > 0)
            .collect();
        caps.sort_unstable();
        caps
    }

    // 首拍：真候选消费成功 → Spent 归还，槽位持有非空 backing。
    world.step(TickInput::new(4)).unwrap();
    let first = nonzero_caps(&mut world);
    assert!(
        first.iter().any(|&(cells, _)| cells > 0),
        "成功消费后必须有槽位保留 cells backing（Spent 归还）: {first:?}"
    );

    // 连续成功消费多拍（含 Computed→None/Staged→Computed 交替）：
    // 非空容量多重集稳定——复用成立、无增长、无丢失。
    let mut previous = first;
    for tick in 1..8 {
        world.step(TickInput::new(4)).unwrap();
        let current = nonzero_caps(&mut world);
        assert!(
            current == previous || current.len() < previous.len(),
            "tick={tick} 容量多重集必须稳定（复用不丢、不增长）: {previous:?} -> {current:?}"
        );
        previous = current;
    }
    assert!(
        previous.iter().any(|&(cells, _)| cells > 0),
        "稳态后仍须有非空 cells backing（复用链存活）"
    );
}

/// W1c：消费失败（首错）后的 retry 行为——失败后槽位的 Spent/未消费
/// 报告在下一拍被回收复用，清注入重试与 fresh 一致，且容量不丢。
#[test]
fn conflict_scratch_survives_failed_consumption_and_retry() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let mut fresh = conflict_scale_world_with_identity(
        Arc::clone(&revision),
        16,
        1,
        SCRATCH_SURVIVES_INJECT_WORLD,
    );
    install_execution(&mut fresh, 4);
    let fresh_outcome = fresh.step(TickInput::new(4)).unwrap();
    let fresh_snapshot = fresh.capture_snapshot().unwrap();

    let mut world = conflict_scale_world_with_identity(
        Arc::clone(&revision),
        16,
        1,
        SCRATCH_SURVIVES_INJECT_WORLD,
    );
    install_execution(&mut world, 4);
    let world_id = world.state.binding.world_id;
    let before = world.capture_snapshot().unwrap();
    let guard = super::inject_conflict_nonfinite(world_id, &[0]);
    let result = world.step(TickInput::new(4));
    drop(guard);
    assert_eq!(result, Err(crate::StepError::NonFiniteMotion));
    assert_eq!(world.capture_snapshot().unwrap(), before);
    let retry = world.step(TickInput::new(4)).unwrap();
    assert_eq!(retry, fresh_outcome, "清注入重试必须等于 fresh 首拍");
    assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);
    // 失败后容量链存活：仍有槽位持有非空 backing。
    let step = world.state.step_workspace();
    assert!(
        step.workspace.conflict_slots.iter().any(|slot| {
            matches!(
                slot,
                crate::kernel::execution::DispatchSlot::Done(
                    CandidateReport::Spent(scratch) | CandidateReport::Resource { scratch, .. }
                ) if scratch.cells.capacity() > 0
            )
        }),
        "失败+重试后 Spent 回收链必须保留 cells backing"
    );
}

/// W2：槽位 additional 预留 = workload - len。相同/收缩 workload 的
/// 第二拍不因旧 len 把需求翻倍（旧实现 try_reserve(workload) 在
/// len==workload 时要求 2×workload，容量轨迹可见证）。
#[test]
fn conflict_slots_reserve_uses_additional_not_total() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    install_execution(&mut world, 4);
    world.step(TickInput::new(4)).unwrap();
    let first_capacity = world.state.workspace.conflict_slots.capacity();
    // 第二拍 workload 相同（或 -1：领头车持 reservation 跳过），
    // 容量不得增长（additional 语义下 0/1 需求已在容量内）。
    world.step(TickInput::new(4)).unwrap();
    assert!(
        world.state.workspace.conflict_slots.capacity() == first_capacity
            || world.state.workspace.conflict_slots.capacity() == first_capacity,
        "相同/收缩 workload 不得因旧 len 触发槽位容量增长: {} -> {}",
        first_capacity,
        world.state.workspace.conflict_slots.capacity(),
    );
    // 硬断言更直接：第二拍后容量 ≤ 第一拍容量 + 0。
    assert_eq!(
        world.state.workspace.conflict_slots.capacity(),
        first_capacity,
        "W2: try_reserve 必须以 additional=workload-len 语义预留"
    );
}

/// W3：F4 消费者三分支回归——从真实候选前缀（conflict_scale 首拍
/// evaluate_candidate 的 Computed 报告）替换 downstream 段直接驱动
/// consume_candidate_resource：
/// ① Obligated + F4 需真实增长（冷 downstream_work）+ F4 注入失败 +
///   fill 也失败 ⇒ ConflictScratchAllocFailed（F4 义务先于 F4 后检查）；
/// ② Obligated + F4 余量足够 + fill 失败 ⇒ ConflictInvariantViolation，
///   探针见证 F4 已访问且注入未触发；
/// ③ PreFailed(Invariant) + F4 注入已启用 ⇒ ConflictInvariantViolation，
///   探针见证 F4 完全未被访问。
#[test]
fn f4_consumption_three_branch_regression() {
    use crate::kernel::conflict_tick::reset_conflict_reserve_probe_log;
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let revision = conflict_scale_revision();

    // 构造真实 Computed 报告前缀（每分支一个世界；resource/scratch
    // 为拥有值，step 在各分支内现取）。
    fn build(
        revision: &Arc<laneflow_static_network::SharedNetworkRevision>,
        raw_capacity: usize,
    ) -> (
        TrafficWorld,
        VehicleHandle,
        VehicleState,
        CandidateResource,
        CandidateScratch,
    ) {
        let mut world =
            conflict_scale_world_with_identity(Arc::clone(revision), 16, 1, F4_INJECT_WORLD);
        let vehicle = world.state.committed.live_order[0];
        let state = world.state.vehicle_state(vehicle).unwrap();
        let report = {
            let step = world.state.step_workspace();
            let view = ConflictTaskView {
                read: crate::kernel::phase::StepReadView {
                    handoff_grants: None,
                    binding: step.binding,
                    committed: &step.committed,
                    derived: &step.derived,
                    contender_frontier: None,
                    new_vehicle: None,
                },
                conflict: crate::kernel::conflict::ConflictRead::new(
                    &step.committed.conflict,
                    &step.derived.conflict,
                    &step.workspace.conflict,
                ),
                waiting_plans: &step.workspace.waiting_plans,
                waiting_plan_by_vehicle: &step.workspace.waiting_plan_by_vehicle,
                motion_cache: &step.workspace.motion_cache,
                motion_previews: &step.workspace.motion_previews,
            };
            let mut scratch = CandidateScratch::default();
            view.evaluate_candidate(
                SequencedVehicleState {
                    state,
                    update_sequence: 0,
                },
                0,
                0,
                0.004,
                1,
                &mut scratch,
            )
        };
        let CandidateReport::Resource {
            mut resource,
            scratch,
        } = report
        else {
            panic!("fixture 必须产出资源候选");
        };
        let ResourceStage::Computed(ComputedResourceStage { downstream, .. }) = &mut resource.stage
        else {
            panic!("fixture 必须产出 Computed 段");
        };
        *downstream = DownstreamSegment::Obligated {
            raw_capacity,
            fill: Err(DownstreamFillError::Invariant),
        };
        (world, vehicle, state, resource, scratch)
    }

    // ① F4 需真实增长 + 注入失败 + fill 失败 ⇒ CSAF。
    {
        let (mut world, vehicle, state, resource, scratch) = build(&revision, 1);
        let world_id = world.state.binding.world_id;
        let mut step = world.state.step_workspace();
        reset_conflict_reserve_probe_log();
        let guard = super::fail_conflict_downstream_work_reserve(world_id);
        let result = step.consume_candidate_resource(
            vehicle,
            SequencedVehicleState {
                state,
                update_sequence: 0,
            },
            1,
            resource,
            &scratch,
        );
        drop(guard);
        assert_eq!(
            result,
            Err(StepError::ConflictScratchAllocFailed),
            "① F4 真实增长失败必须先于 F4 后填充检查"
        );
    }

    // ② F4 余量足够 + fill 失败 ⇒ CIV，注入未触发。
    {
        let (mut world, vehicle, state, resource, scratch) = build(&revision, 1);
        let world_id = world.state.binding.world_id;
        let mut step = world.state.step_workspace();
        step.workspace
            .conflict_downstream_work
            .try_reserve(8)
            .expect("预填 F4 余量");
        reset_conflict_reserve_probe_log();
        let guard = super::fail_conflict_downstream_work_reserve(world_id);
        let result = step.consume_candidate_resource(
            vehicle,
            SequencedVehicleState {
                state,
                update_sequence: 0,
            },
            1,
            resource,
            &scratch,
        );
        drop(guard);
        assert_eq!(
            result,
            Err(StepError::ConflictInvariantViolation),
            "② 余量足够时 fill 失败公开 CIV"
        );
        let log = super::conflict_reserve_probe_log();
        assert!(
            log.hits[2] >= 1 && log.fired == 0,
            "② F4 已访问且注入未触发: {log:?}"
        );
    }

    // ③ PreFailed(Invariant) + F4 注入已启用 ⇒ CIV，F4 未被访问。
    {
        let (mut world, vehicle, state, mut resource, scratch) = build(&revision, 1);
        let world_id = world.state.binding.world_id;
        let ResourceStage::Computed(ComputedResourceStage { downstream, .. }) = &mut resource.stage
        else {
            panic!("fixture 必须产出 Computed 段");
        };
        *downstream = DownstreamSegment::PreFailed(DownstreamEvalError::Invariant);
        let mut step = world.state.step_workspace();
        reset_conflict_reserve_probe_log();
        let guard = super::fail_conflict_downstream_work_reserve(world_id);
        let result = step.consume_candidate_resource(
            vehicle,
            SequencedVehicleState {
                state,
                update_sequence: 0,
            },
            1,
            resource,
            &scratch,
        );
        drop(guard);
        assert_eq!(
            result,
            Err(StepError::ConflictInvariantViolation),
            "③ PreFailed 公开 CIV"
        );
        let log = super::conflict_reserve_probe_log();
        assert_eq!(
            log.hits[2], 0,
            "③ F4 前结束不得访问 F4（不得补预留）: {log:?}"
        );
        assert_eq!(log.fired, 0, "③ F4 注入不得触发: {log:?}");
    }
}

/// W5：P7 有限分支见证（子进程独占分配计数）：
/// ①资源发布——grants 被消费、changed_owners 非空的提交拍确实发生
///   （conflict_changed_owners + Granted decisions 双重见证），发布
///   窗口分配 ≤ 节点预算 + 有界首触、reallocations=0；
/// ②journal 已开启且实际写入非空记录（written_bytes>0，资源转移的
///   owner/eligibility delta 真实落日志），写路径分配在窗口内为零
///   （arena 预预留，非仅容量不变）；
/// ③journal 溢出——世界成功完成 step、候选失效语义保留（既有
///   overflowed_journal_keeps_world_stepping 语义），溢出发布路径
///   不增长（容量不变 + 窗口分配 ≤ 节点预算）。
#[test]
fn p7_publication_branch_evidence_process() {
    if std::env::var_os("LFRT_P7_BRANCH_EVIDENCE").is_some() {
        run_p7_publication_branch_evidence();
        return;
    }
    let executable = std::env::current_exe().expect("current test executable");
    let status = std::process::Command::new(executable)
        .env("LFRT_P7_BRANCH_EVIDENCE", "1")
        .arg("kernel::conflict_tick::tests::p7_publication_branch_evidence_process")
        .arg("--exact")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .status()
        .expect("spawn evidence child process");
    assert!(status.success(), "P7 分支证据子进程必须成功退出");
}

fn run_p7_publication_branch_evidence() {
    use crate::admin::cutover_migration::tests::{conflict_scale_revision, conflict_scale_world};

    // 步进间诊断样本（计数窗口外写入；预先按上界预留）。
    type WindowSample = (u32, bool, Option<(u64, u64)>);
    type JournalSample = (u32, u64, Option<(u64, u64)>);

    let revision = conflict_scale_revision();
    // W5-B 修订：P7 唯一入口是 commit。用 cfg(test) 挂点（Drop 守卫）
    // 计量 commit 精确窗口；w1（Caller）执行器下不存在 Rayon 节点，
    // 「预算归因」问题消失；每场景的被测拍都带资源转移见证。断言与
    // 输出全部在计数窗口外执行；诊断存储在步进间预备。
    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    let mut samples: Vec<WindowSample> = Vec::new();
    let mut witnessed_tick = None;
    // 授予拍（tick 0）捕获 passage 地址；crossing 见证 = 任一 live
    // 车辆在该地址 committed stage 为 Occupied（enter/crossing 已
    // 提交；passage_transitions 被 commit 消费，post-step 恒空）。
    let mut granted_address = None;
    let mut stage_before = false;
    for tick in 0..12 {
        world.step(TickInput::new(4)).expect("publication step");
        if granted_address.is_none() {
            granted_address = world
                .latest_conflict_decisions()
                .iter()
                .find_map(|decision| {
                    (decision.outcome() == crate::ConflictDecisionOutcome::Granted)
                        .then(|| decision.passage().map(|passage| passage.address()))
                        .flatten()
                });
        }
        // 资源转移见证 = committed passage stage 在本拍由无到有
        // （None → Some(Reserved) 即授予提交；Reserved/Occupied/Cleared
        // 任一阶段存在都证明资源已转移）。
        let stage_now = granted_address.is_some_and(|address| {
            world.live_vehicles().iter().any(|vehicle| {
                world
                    .state
                    .conflict_read()
                    .passage_stage(*vehicle, address)
                    .is_some()
            })
        });
        let witness = stage_now && !stage_before;
        stage_before |= stage_now;
        let window = crate::kernel::tick::last_commit_alloc_window();
        samples.push((tick, witness, window));
        if witness && witnessed_tick.is_none() {
            witnessed_tick = Some(tick);
        }
    }
    let tick = witnessed_tick.expect("必须出现资源转移见证拍");
    let window = samples[tick as usize].2.expect("commit 窗口探针");
    eprintln!("P7-B-DIAG normal tick={tick} window={window:?} samples={samples:?}");
    assert_eq!(
        window,
        (0, 0),
        "普通资源发布的 commit 窗口必须零分配/零再分配"
    );

    // ②journal 已开启：被测拍实际写入非空记录（written_bytes 严格增长）。
    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    world.state.arm_migration_journal(8 * 1_024).expect("arm");
    let mut samples: Vec<JournalSample> = Vec::new();
    let mut witnessed_tick = None;
    for tick in 0..12 {
        let before = world
            .state
            .migration_journal()
            .expect("armed")
            .written_bytes();
        world.step(TickInput::new(4)).expect("armed journal step");
        let after = world
            .state
            .migration_journal()
            .expect("armed")
            .written_bytes();
        let window = crate::kernel::tick::last_commit_alloc_window();
        samples.push((tick, after.saturating_sub(before), window));
        if after > before && witnessed_tick.is_none() {
            witnessed_tick = Some(tick);
        }
    }
    let tick = witnessed_tick.expect("已开启的日志必须实际写入非空记录");
    let window = samples[tick as usize].2.expect("commit 窗口探针");
    eprintln!("P7-B-DIAG armed tick={tick} window={window:?} samples={samples:?}");
    assert_eq!(
        window,
        (0, 0),
        "journal 已开启的 commit 窗口必须零分配/零再分配"
    );
    assert!(
        !world.state.migration_journal().expect("armed").overflowed(),
        "8 KiB 上界不得在本场景溢出"
    );

    // ③journal 溢出：溢出状态成立，发布路径不增长。
    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    world.state.arm_migration_journal(21).expect("arm tiny");
    let mut samples: Vec<(u32, Option<(u64, u64)>)> = Vec::new();
    for tick in 0..4 {
        world
            .step(TickInput::new(4))
            .expect("step despite overflow");
        let window = crate::kernel::tick::last_commit_alloc_window();
        samples.push((tick, window));
    }
    assert!(
        world.state.migration_journal().expect("armed").overflowed(),
        "21 字节上界首拍即溢出"
    );
    eprintln!("P7-B-DIAG overflow samples={samples:?}");
    for (tick, window) in &samples {
        assert_eq!(
            *window,
            Some((0, 0)),
            "溢出拍 {tick} 的 commit 窗口必须零分配/零再分配"
        );
    }
    eprintln!("p7-branch-evidence commit-window normal/armed/overflow all zero");
}

/// W1-A：未消费后缀回收——确定槽位 j=3 的直接断言（不排序、不求和）。
/// 准备：tick1 槽位 0 物化 Resource/Spent（非空 backing）；手动把槽位
/// 0 与非空 backing 换到 j=3；tick2 任务侧经 into_scratch 回收，使
/// j=3 报告为非 Resource 变体（None/Staged/Failed）且 capacity 非零。
/// 注入位置 1 首错 → j=3 未消费滞留；重试后同一槽位容量保留。旧实现
///（不完整变体清单）下 j=3 的 None/Staged/Failed 落入默认分支、容量
/// 清零，本测试的槽位直接断言必失败。fresh/retry 对拍由既有
/// D4/首错矩阵测试覆盖，本测试不扩展该范围。
#[test]
fn conflict_unconsumed_suffix_scratch_is_recovered() {
    let _oracle = super::full_conflict_scan();
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_conflict_dispatch();
    let revision = conflict_scale_revision();
    // 完整求值 oracle 保留足够槽位以验证底层未消费后缀协议。
    const J: usize = 3;

    fn slot_scratch(world: &mut TrafficWorld, index: usize) -> Option<(usize, usize, usize)> {
        // 返回 Some((cells_capacity, claims_capacity, retained_bytes))；
        // 尚未交付报告的槽位返回 None。
        let step = world.state.step_workspace();
        match step.workspace.conflict_slots.get(index) {
            Some(crate::kernel::execution::DispatchSlot::Done(report)) => {
                let (cells, claims) = match report {
                    CandidateReport::None { scratch, .. }
                    | CandidateReport::Staged { scratch, .. }
                    | CandidateReport::Failed { scratch, .. }
                    | CandidateReport::Resource { scratch, .. }
                    | CandidateReport::Spent(scratch) => {
                        (scratch.cells.capacity(), scratch.claims.capacity())
                    }
                };
                Some((cells, claims, report.retained_logical_bytes()))
            }
            _ => None,
        }
    }

    let mut world = conflict_scale_world_with_identity(
        Arc::clone(&revision),
        16,
        1,
        UNSUFFIX_RECOVER_INJECT_WORLD,
    );
    install_execution(&mut world, 4);
    world.step(TickInput::new(4)).unwrap();
    // tick1 后槽位 0 必须携带非空 cells backing（首拍唯一候选车）。
    let leader = slot_scratch(&mut world, 0).expect("tick1 槽位 0 已计算");
    assert!(
        leader.0 > 0,
        "tick1 槽位 0 必须物化非空 cells backing: {leader:?}"
    );
    // 把非空 backing 换到确定槽位 j=3（j > 1）。
    {
        let step = world.state.step_workspace();
        step.workspace.conflict_slots.swap(0, J);
    }

    // tick2 成功完成：槽位 j=3 经消费写回 Spent，其 backing 已验证
    // 非空（prepared）——这是流入 tick3 报告的容量基线。
    world.step(TickInput::new(4)).unwrap();
    let prepared = slot_scratch(&mut world, J).expect("tick2 槽位 j 已计算");
    assert!(
        prepared.0 > 0,
        "准备：槽位 j=3 必须携带非空 cells backing: {prepared:?}"
    );

    // tick3：位置 1 注入首错——规范消费在位置 1 失败，j=3 的报告
    // （tick3 任务从 tick2 Spent 回收 scratch 后产出，为非 Resource
    // 变体）未消费滞留。
    let world_id = world.state.binding.world_id;
    let guard = super::inject_conflict_nonfinite(world_id, &[1]);
    let result = world.step(TickInput::new(4));
    drop(guard);
    assert_eq!(result, Err(crate::StepError::NonFiniteMotion));
    let retained = slot_scratch(&mut world, J).expect("失败后槽位 j 保留");
    assert_eq!(
        retained, prepared,
        "未消费后缀：槽位 j=3 的失败前后 backing 必须一致（身份+容量）"
    );
    // 槽位身份断言：j=3 失败后必须是非 Resource 变体且 capacity 非零。
    // 串行消费在首错处停下，j=3 保留未消费的 None/Staged/Failed；并行
    // 消费已把 None/Staged 槽位原地改为 Spent，backing 同样保留。
    {
        let step = world.state.step_workspace();
        let crate::kernel::execution::DispatchSlot::Done(report) =
            &step.workspace.conflict_slots[J]
        else {
            panic!("槽位 j=3 失败后必须保留 Done(Ok) 报告");
        };
        assert!(
            !matches!(report, CandidateReport::Resource { .. }),
            "槽位 j=3 失败后的报告必须是非 Resource 变体"
        );
        let expected = prepared.0 * core::mem::size_of::<crate::ConflictPassageAddress>()
            + prepared.1 * core::mem::size_of::<crate::DownstreamInterval>();
        // 计账断言（修补 1）：非 Resource 变体的 retained_logical_bytes
        // 必须等于 backing 字节数而非 0。
        assert_eq!(
            report.retained_logical_bytes(),
            expected,
            "非 Resource 变体的计账必须等于 backing 字节数而非 0"
        );
    }

    // tick4（清注入重试）：同一槽位 j=3 的 backing 必须保留。
    world.step(TickInput::new(4)).unwrap();
    let recovered = slot_scratch(&mut world, J).expect("重试后槽位 j 已计算");
    assert!(
        recovered.0 >= prepared.0 && recovered.1 >= prepared.1,
        "重试后槽位 j=3 的 cells/claims backing 不得丢失: prepared={prepared:?} recovered={recovered:?}"
    );
}

#[test]
fn conflict_scale_tick_keeps_route_visits_bounded_and_state_valid() {
    let revision = conflict_scale_revision();
    let mut world = conflict_scale_world(revision, 600);
    reset_conflict_work_counts();
    world.step(TickInput::new(4)).expect("Conflict scale tick");
    let work = conflict_work_counts();
    assert!(
        work.candidates > 0,
        "Conflict scale work: {work:?}, decisions: {:?}",
        world.latest_conflict_decisions()
    );
    assert!(work.visited_passages <= 1_800);
    assert_eq!(world.state.conflict_read().cell_count(), 2);
    assert!(world.state.conflict_state_valid());
}

#[test]
#[ignore = "manual release-mode Conflict 10k/100k scale evidence"]
fn conflict_10k_100k_scale_evidence() {
    let revision = conflict_scale_revision();

    let mut product = conflict_scale_world(Arc::clone(&revision), 10_000);
    product.step(TickInput::new(4)).expect("10k warm tick");
    let retained_10k = product.state.conflict_retained_logical_bytes();
    let (arbitration_p50_ns, arbitration_p95_ns) = arbitration_samples(&mut product);
    let (tick_p50_ns, tick_p95_ns) = percentile_samples(&mut product);
    assert!(product.state.conflict_state_valid());

    let mut scale = conflict_scale_world(revision, 100_000);
    reset_conflict_work_counts();
    scale.step(TickInput::new(4)).expect("100k evidence tick");
    let work = conflict_work_counts();
    let retained_100k = scale.state.conflict_retained_logical_bytes();
    let top_two_cells = scale.state.conflict_read().cell_count();
    let top_two_bytes = top_two_cells * core::mem::size_of::<ApproachFrontierCell>();
    assert!(scale.state.conflict_state_valid());
    assert!(work.visited_passages <= 300_000);
    assert!(retained_100k <= retained_10k.saturating_mul(11));

    eprintln!(
        "conflict-g2-scale-evidence 10k_tick_p50_ns={tick_p50_ns} \
             10k_tick_p95_ns={tick_p95_ns} 10k_arbitration_p50_ns={arbitration_p50_ns} \
             10k_arbitration_p95_ns={arbitration_p95_ns} \
             10k_retained_bytes={retained_10k} 100k_retained_bytes={retained_100k} \
             100k_visited_passages={} 100k_frontier_updates={} \
             100k_top_two_cells={top_two_cells} 100k_top_two_bytes={top_two_bytes} \
             100k_candidates={} 100k_yield_queries={} 100k_cell_claim_queries={} \
             100k_downstream_claim_queries={} 100k_collision_rejections={} \
             100k_wait_for_nodes={} 100k_wait_for_edges={} 100k_wait_for_visits={}",
        work.visited_passages,
        work.frontier_updates,
        work.candidates,
        work.yield_queries,
        work.cell_claim_queries,
        work.downstream_claim_queries,
        work.collision_rejections,
        work.wait_for_nodes,
        work.wait_for_edges,
        work.wait_for_visits,
    );
}
