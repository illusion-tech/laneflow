use super::*;

#[test]
fn small_steps_select_occupancy_and_dispatch_by_their_own_worksets() {
    use crate::kernel::occupancy::take_parallel_occupancy_rebuilds;

    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let revision = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::IdleZones(256));
    // 固定容量，改变实际车数。占用收集、P3 和 P2 的分发门槛彼此独立。
    for count in [64, 127, 128, 255, 256] {
        let (mut serial, _) = install_multi_gate(&revision, 256, count, 82);
        let (mut pool, _) = install_multi_gate(&revision, 256, count, 82);
        install_execution(&mut pool, 4);
        serial.step(TickInput::new(100)).unwrap();
        take_parallel_occupancy_rebuilds();
        pool.step(TickInput::new(100)).unwrap();
        assert_eq!(take_parallel_occupancy_rebuilds(), u64::from(count >= 128));
        assert_public_outputs_match(&serial, &pool);

        let scratch = &pool.state.workspace;
        assert_eq!(scratch.waiting_preview_inputs.capacity(), 0);
        if count < 256 {
            assert_eq!(scratch.conflict_inputs.capacity(), 0);
        } else {
            assert_eq!(scratch.conflict_inputs.len(), count);
        }

        serial.step(TickInput::new(100)).unwrap();
        pool.step(TickInput::new(100)).unwrap();
        assert_public_outputs_match(&serial, &pool);
    }
}

#[test]
fn parallel_non_entry_decisions_use_formal_sequence_even_without_motion_cache() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    // 运动缓存完整、缺失和截断时均由收尾提供序号。
    let run = |workers: u32, cache_limit: Option<usize>| {
        let _cache = cache_limit.map(crate::kernel::tick::transaction_tests::CacheLimitGuard::set);
        let mut world = multi_gate_world(17);
        install_execution(&mut world, workers);
        let mut outputs = Vec::new();
        let mut non_entry = 0;
        for _ in 0..64 {
            NON_ENTRY_GENERATION_VISITS.set(0);
            NON_ENTRY_PARALLEL_VISITS.set(0);
            NON_ENTRY_DISCOVERY_VISITS.set(0);
            world.step(TickInput::new(100)).unwrap();
            let decisions = world.latest_waiting_decisions().to_vec();
            let generated = decisions
                .iter()
                .filter(|decision| decision.zone().is_none())
                .count();
            assert_eq!(NON_ENTRY_GENERATION_VISITS.get(), generated);
            assert_eq!(NON_ENTRY_DISCOVERY_VISITS.get() != 0, generated != 0);
            assert_eq!(
                NON_ENTRY_PARALLEL_VISITS.get(),
                if workers > 1 { generated } else { 0 }
            );
            non_entry += generated;
            outputs.push((decisions, world.latest_transition_events().to_vec()));
        }
        (outputs, non_entry)
    };
    let (reference, non_entry) = run(1, None);
    assert!(non_entry > 0, "fixture produces non-entry decisions");
    assert_eq!(run(4, None).0, reference);
    assert_eq!(run(4, Some(0)).0, reference);
    assert_eq!(run(4, Some(3)).0, reference);
}

#[test]
fn sparse_basis_payloads_merge_canonically_and_reuse_attempt_buffers() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    use crate::kernel::state::vec_bytes;

    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    let mut reference = None;
    for workers in [1, 4] {
        let mut world = multi_gate_world(17);
        install_execution(&mut world, workers);
        world.state.rebuild_occupancy_index().unwrap();
        world
            .state
            .step_workspace()
            .prepare_waiting_step(0.1, Some(world.execution.resources()))
            .unwrap();
        let signature = format!(
            "{:?}/{:?}/{:?}",
            world.state.workspace.motion_cache,
            world.state.workspace.motion_bases,
            world.state.workspace.next_states
        );
        if let Some(reference) = &reference {
            assert_eq!(&signature, reference, "canonical sparse basis indices");
        } else {
            reference = Some(signature.clone());
        }

        let workspace = &mut world.state.workspace;
        assert!(!workspace.motion_bases.is_empty());
        let retained = workspace.retained_logical_bytes();
        let bases = std::mem::take(&mut workspace.motion_bases);
        assert_eq!(
            retained - workspace.retained_logical_bytes(),
            vec_bytes(&bases)
        );
        workspace.motion_bases = bases;
        let retained = workspace.retained_logical_bytes();
        let chunks = std::mem::take(&mut workspace.waiting_preview_bases);
        assert_eq!(
            retained - workspace.retained_logical_bytes(),
            vec_bytes(&chunks) + chunks.iter().map(vec_bytes).sum::<u64>()
        );
        if workers > 1 {
            assert!(chunks.iter().any(|chunk| chunk.capacity() > 0));
        }
        workspace.waiting_preview_bases = chunks;
        let basis_capacity = workspace.motion_bases.capacity();
        let chunk_capacities: Vec<_> = workspace
            .waiting_preview_bases
            .iter()
            .map(Vec::capacity)
            .collect();
        workspace.clear_motion_cache();
        assert!(workspace.motion_cache.is_empty());
        assert!(workspace.motion_bases.is_empty());
        assert!(workspace.waiting_preview_bases.iter().all(Vec::is_empty));

        world
            .state
            .step_workspace()
            .prepare_waiting_step(0.1, Some(world.execution.resources()))
            .unwrap();
        assert_eq!(
            format!(
                "{:?}/{:?}/{:?}",
                world.state.workspace.motion_cache,
                world.state.workspace.motion_bases,
                world.state.workspace.next_states
            ),
            signature,
            "new attempt rebuilds all indices"
        );
        assert_eq!(
            world.state.workspace.motion_bases.capacity(),
            basis_capacity
        );
        assert_eq!(
            world
                .state
                .workspace
                .waiting_preview_bases
                .iter()
                .map(Vec::capacity)
                .collect::<Vec<_>>(),
            chunk_capacities
        );
    }
}

/// 首错不变量：worker 1/2/4/8/16 × 错误位置（首/中/尾车辆与块首/块尾边界）
/// 公开同一个 `NonFiniteMotion`，失败后世界状态与失败前完全一致、与 worker 数
/// 无关；同 tick 重试与无故障 fresh 首拍一致；路径计数证明该拍的执行路径
/// （#705 验收：首错与交错、retry/fresh replay）。
#[test]
fn preview_first_error_is_stable_across_workers_and_positions() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    // 生产分发阈值为保守 1_024；16 车世界经强制入口走真实分发。
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_100;
    const ACTIVE: usize = 16;
    // 0/8/15 是首/中/尾车辆且对 w=2/4/8/16 都是块边界位置；14 是 w=4 的
    // 块首；5 是 w=2/4 的块内位置：覆盖错误落在块首、块尾与块内。
    for &position in &[0_usize, 5, 8, 14, 15] {
        let mut failed_reference: Option<crate::CapturedSnapshot> = None;
        for &workers in &[1_u32, 2, 4, 8, 16] {
            let mut fresh = multi_gate_world_with_id(ACTIVE, WORLD_ID);
            install_execution(&mut fresh, workers);
            fresh.step(TickInput::new(100)).unwrap();
            let fresh_snapshot = fresh.capture_snapshot().unwrap();

            let mut world = multi_gate_world_with_id(ACTIVE, WORLD_ID);
            install_execution(&mut world, workers);
            let counts_before = preview_path_counts();
            let before = world.capture_snapshot().unwrap();
            let guard = inject_preview_errors(crate::WorldId::new(WORLD_ID), &[position], &[]);
            let result = world.step(TickInput::new(100));
            drop(guard);
            assert_eq!(
                result,
                Err(crate::StepError::NonFiniteMotion),
                "workers={workers} position={position}"
            );
            let after = world.capture_snapshot().unwrap();
            assert_eq!(after, before, "failed step must keep committed state");
            if let Some(reference) = &failed_reference {
                assert_eq!(
                    after, *reference,
                    "failed state must not depend on worker count"
                );
            }
            failed_reference = Some(after);

            world.step(TickInput::new(100)).unwrap();
            assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);
            assert_eq!(
                world.latest_waiting_decisions(),
                fresh.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_transition_events(),
                fresh.latest_transition_events()
            );

            let counts = preview_path_counts();
            let delta = WaitingPreviewPathCounts {
                dispatched: counts.dispatched - counts_before.dispatched,
                fused: counts.fused - counts_before.fused,
                slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
            };
            if workers == 1 {
                assert_eq!(
                    delta,
                    WaitingPreviewPathCounts {
                        dispatched: 0,
                        fused: 2,
                        slot_fallback: 0,
                    },
                    "worker=1 必须走融合路径"
                );
            } else {
                assert_eq!(
                    delta,
                    WaitingPreviewPathCounts {
                        dispatched: 2,
                        fused: 0,
                        slot_fallback: 0,
                    },
                    "workers={workers} 必须走真实分发"
                );
            }
        }
    }
}

/// 较晚错误绝不覆盖较早义务：两个不同 kind 的注入错误共存时，公开首错
/// 由较小逻辑位置决定，与 kind、worker 数无关（#705 验收：首错与交错）。
#[test]
fn earlier_preview_error_never_overridden_by_later() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_200;
    // (NonFiniteMotion 位置, WaitingInvariantViolation 位置, 期望公开首错)。
    for (nonfinite, invariant, expected) in [
        (
            &[4_usize][..],
            &[12_usize][..],
            crate::StepError::NonFiniteMotion,
        ),
        (
            &[12][..],
            &[4][..],
            crate::StepError::WaitingInvariantViolation,
        ),
    ] {
        for &workers in &[1_u32, 4] {
            let mut world = multi_gate_world_with_id(16, WORLD_ID);
            install_execution(&mut world, workers);
            let before = world.capture_snapshot().unwrap();
            let guard = inject_preview_errors(crate::WorldId::new(WORLD_ID), nonfinite, invariant);
            let result = world.step(TickInput::new(100));
            drop(guard);
            assert_eq!(
                result,
                Err(expected),
                "workers={workers} nonfinite={nonfinite:?} invariant={invariant:?}"
            );
            assert_eq!(world.capture_snapshot().unwrap(), before);
        }
    }
}

/// 可选并行暂存预留失败回退融合：冷（首拍）与热（容量已建立）暂存都被
/// 强制回退，输出与无故障融合逐字节一致且全部成功，不新增领域错误；
/// 计数证明分发路径与回退确实发生（#705 验收：可选 scratch 回退）。
#[test]
fn preview_slot_reserve_failure_falls_back_to_fused() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_300;
    let mut reference = multi_gate_world_with_id(16, WORLD_ID);
    install_execution(&mut reference, 1);
    let mut warm = multi_gate_world_with_id(16, WORLD_ID);
    install_execution(&mut warm, 4);
    let mut cold = multi_gate_world_with_id(16, WORLD_ID);
    install_execution(&mut cold, 4);
    for tick in 1..=6 {
        reference.step(TickInput::new(100)).unwrap();
        if tick <= 2 {
            // 先无故障分发，建立并行暂存容量（热回退的前置条件）。
            warm.step(TickInput::new(100)).unwrap();
            let guard = fail_preview_slot_reserve();
            cold.step(TickInput::new(100)).unwrap();
            drop(guard);
        } else {
            let guard = fail_preview_slot_reserve();
            warm.step(TickInput::new(100)).unwrap();
            cold.step(TickInput::new(100)).unwrap();
            drop(guard);
        }
        assert_public_outputs_match(&warm, &reference);
        assert_public_outputs_match(&cold, &reference);
    }
    assert_eq!(
        preview_path_counts(),
        WaitingPreviewPathCounts {
            // warm/cold 各 6 拍全部进入分发路径。
            dispatched: 12,
            // reference（worker=1）6 拍全融合；回退拍在分发路径内另行计数。
            fused: 6,
            // cold 6 拍 + warm 后 4 拍。
            slot_fallback: 10,
        }
    );
}

/// 空集/单车/小工作集/增长/收缩工作集：多 worker 世界与融合参考逐步
/// 公开输出一致；小工作集天然融合，增长相位经强制分发入口证明真实
/// 分发与融合都被执行（#705 验收：工作集形状与生命周期变化）。
#[test]
fn preview_workset_shapes_match_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 705_400;
    let step_pair = |reference: &mut TrafficWorld, parallel: &mut TrafficWorld| {
        reference.step(TickInput::new(100)).unwrap();
        parallel.step(TickInput::new(100)).unwrap();
        assert_public_outputs_match(parallel, reference);
    };

    // 空集：路线全部注册但不生成任何车辆。
    let (mut reference, _) = multi_gate_world_partial(12, 0, WORLD_ID);
    let (mut parallel, _) = multi_gate_world_partial(12, 0, WORLD_ID);
    install_execution(&mut parallel, 4);
    step_pair(&mut reference, &mut parallel);
    step_pair(&mut reference, &mut parallel);

    // 单车与阈值下工作集（低于 8 Active：多 worker 也走融合）。
    for spawned in [1_usize, 7] {
        let (mut reference, _) = multi_gate_world_partial(spawned, spawned, WORLD_ID);
        let (mut parallel, _) = multi_gate_world_partial(spawned, spawned, WORLD_ID);
        install_execution(&mut parallel, 4);
        step_pair(&mut reference, &mut parallel);
        step_pair(&mut reference, &mut parallel);
    }
    assert_eq!(
        preview_path_counts(),
        WaitingPreviewPathCounts {
            dispatched: 0,
            // 每个 step_pair 是两个世界各一拍；全部低于分发阈值。
            fused: 12,
            slot_fallback: 0,
        },
        "空集/单车/阈值下不允许真实分发"
    );

    // 增长：7 → 12，仍远低于生产阈值 1_024；经强制分发入口走真实分发。
    let (mut reference, reference_routes) = multi_gate_world_partial(12, 7, WORLD_ID);
    let (mut parallel, parallel_routes) = multi_gate_world_partial(12, 7, WORLD_ID);
    install_execution(&mut parallel, 4);
    step_pair(&mut reference, &mut parallel);
    step_pair(&mut reference, &mut parallel);
    for (reference_route, parallel_route) in reference_routes.iter().zip(&parallel_routes).skip(7) {
        spawn_idle_zone_vehicle(&mut reference, *reference_route);
        spawn_idle_zone_vehicle(&mut parallel, *parallel_route);
    }
    assert_eq!(parallel.live_vehicles().len(), 12);
    let counts_before = preview_path_counts();
    {
        let _force = super::force_preview_dispatch();
        step_pair(&mut reference, &mut parallel);
        step_pair(&mut reference, &mut parallel);
    }
    let growth_counts = preview_path_counts();
    assert!(
        growth_counts.dispatched - counts_before.dispatched >= 2,
        "强制入口下多 worker 世界必须走真实分发"
    );
    // 只有参考世界（worker=1）贡献融合计数：多 worker 世界不允许回退融合。
    assert_eq!(growth_counts.fused, counts_before.fused + 2);

    // 收缩：12 → 4，回到阈值下；再清空到空集。
    let despawned = parallel.live_vehicles()[..8].to_vec();
    for vehicle in &despawned {
        reference.despawn_vehicle(*vehicle).unwrap();
        parallel.despawn_vehicle(*vehicle).unwrap();
    }
    assert_eq!(parallel.live_vehicles().len(), 4);
    let counts_before = preview_path_counts();
    step_pair(&mut reference, &mut parallel);
    let shrink_counts = preview_path_counts();
    assert_eq!(
        shrink_counts.dispatched, counts_before.dispatched,
        "<8 Active 必须回到融合路径"
    );
    // 参考世界每拍都计融合；多 worker 世界这一拍也回到融合。
    assert_eq!(shrink_counts.fused, counts_before.fused + 2);
    for vehicle in parallel.live_vehicles().to_vec() {
        reference.despawn_vehicle(vehicle).unwrap();
        parallel.despawn_vehicle(vehicle).unwrap();
    }
    step_pair(&mut reference, &mut parallel);
}

/// 完成前沿不变量：缺失槽位出现在首错之前时检出
/// `WaitingInvariantViolation` 而非当成功；缺失槽位晚于首错时不改变
/// 公开首错（#705 验收：缺失槽位、首错次序）。
#[test]
fn missing_preview_slot_before_first_error_is_invariant_violation() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_500;
    // (workers, 缺失槽位位置, NonFiniteMotion 注入位置, 期望公开首错)。
    for (workers, gap, nonfinite, expected) in [
        (
            4_u32,
            5_usize,
            &[][..],
            crate::StepError::WaitingInvariantViolation,
        ),
        (4, 5, &[12][..], crate::StepError::WaitingInvariantViolation),
        (4, 12, &[5][..], crate::StepError::NonFiniteMotion),
        (2, 5, &[12][..], crate::StepError::WaitingInvariantViolation),
        (
            16,
            5,
            &[12][..],
            crate::StepError::WaitingInvariantViolation,
        ),
    ] {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, workers);
        let before = world.capture_snapshot().unwrap();
        let gap_guard = drop_preview_slot_at(gap);
        let injection_guard = inject_preview_errors(crate::WorldId::new(WORLD_ID), nonfinite, &[]);
        let result = world.step(TickInput::new(100));
        drop(gap_guard);
        drop(injection_guard);
        assert_eq!(
            result,
            Err(expected),
            "workers={workers} gap={gap} nonfinite={nonfinite:?}"
        );
        assert_eq!(world.capture_snapshot().unwrap(), before);
    }
}

/// 首错交错反例（#717 审阅）：live 序 4 预览 `NonFiniteMotion` 与 live 序
/// 12 身份失败共存时，串行逐车交错先报位置 4 的预览错误。流式融合与
/// worker 2/4 分发都必须公开同一个首错，失败后暂存与公开状态一致；
/// 仅身份错误时所有路径都公开 `WaitingInvariantViolation`。
#[test]
fn preview_error_before_identity_failure_keeps_serial_first_error() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_750;
    const IDENTITY_POSITION: usize = 12;
    let corrupt_live_identity = |world: &mut TrafficWorld| -> crate::VehicleState {
        let handle = world.state.committed.live_order[IDENTITY_POSITION];
        world
            .state
            .committed
            .vehicles
            .slot_mut(handle.index() as usize)
            .state
            .take()
            .expect("vehicle state present")
    };
    let restore_live_identity = |world: &mut TrafficWorld, state: crate::VehicleState| {
        let handle = world.state.committed.live_order[IDENTITY_POSITION];
        world
            .state
            .committed
            .vehicles
            .slot_mut(handle.index() as usize)
            .state = Some(state);
    };
    let staging = |world: &TrafficWorld| {
        (
            format!("{:?}", world.state.workspace.motion_cache),
            world.state.workspace.next_states.clone(),
        )
    };
    // (注入预览错误位置, 期望公开首错)。
    for (injected, expected) in [
        (&[4_usize][..], crate::StepError::NonFiniteMotion),
        (&[][..], crate::StepError::WaitingInvariantViolation),
    ] {
        let mut reference = multi_gate_world_with_id(16, WORLD_ID);
        let before = reference.capture_snapshot().unwrap();
        let evicted = corrupt_live_identity(&mut reference);
        let injection = inject_preview_errors(crate::WorldId::new(WORLD_ID), injected, &[]);
        let reference_result = reference
            .state
            .step_workspace()
            .prepare_waiting_step(0.1, Some(reference.execution.resources()));
        drop(injection);
        assert_eq!(reference_result, Err(expected), "融合参考首错");
        let reference_staging = staging(&reference);
        restore_live_identity(&mut reference, evicted);
        assert_eq!(reference.capture_snapshot().unwrap(), before);
        for workers in [2_u32, 4] {
            let mut world = multi_gate_world_with_id(16, WORLD_ID);
            install_execution(&mut world, workers);
            let before = world.capture_snapshot().unwrap();
            let evicted = corrupt_live_identity(&mut world);
            let injection = inject_preview_errors(crate::WorldId::new(WORLD_ID), injected, &[]);
            let result = world
                .state
                .step_workspace()
                .prepare_waiting_step(0.1, Some(world.execution.resources()));
            drop(injection);
            assert_eq!(
                result,
                Err(expected),
                "workers={workers} injected={injected:?}"
            );
            assert_eq!(
                staging(&world),
                reference_staging,
                "workers={workers} 失败后暂存与融合参考一致"
            );
            restore_live_identity(&mut world, evicted);
            assert_eq!(world.capture_snapshot().unwrap(), before);
        }
    }
}

/// 输入表预留失败（#717 审阅）：冷态（首拍）与增长（热暂存容量不足）都
/// 强制回退流式融合，输出与融合参考逐步一致，不新增领域错误；无注入的
/// 增长拍恢复真实分发。
#[test]
fn preview_input_reserve_failure_falls_back_to_fused() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_800;
    let (mut reference, reference_routes) = multi_gate_world_partial(16, 8, WORLD_ID);
    let (mut parallel, parallel_routes) = multi_gate_world_partial(16, 8, WORLD_ID);
    install_execution(&mut parallel, 4);
    let step_pair = |reference: &mut TrafficWorld, parallel: &mut TrafficWorld| {
        reference.step(TickInput::new(100)).unwrap();
        parallel.step(TickInput::new(100)).unwrap();
        assert_public_outputs_match(parallel, reference);
    };

    // 冷态：首拍输入表 checked 预留失败 → 融合。
    {
        let _guard = fail_preview_input_reserve();
        step_pair(&mut reference, &mut parallel);
    }
    // 热态分发，建立输入表容量（8 Active）。
    step_pair(&mut reference, &mut parallel);
    step_pair(&mut reference, &mut parallel);
    // 增长：补到 16 Active，输入预留必须真实增长；注入失败 → 融合。
    for (reference_route, parallel_route) in reference_routes.iter().zip(&parallel_routes).skip(8) {
        spawn_idle_zone_vehicle(&mut reference, *reference_route);
        spawn_idle_zone_vehicle(&mut parallel, *parallel_route);
    }
    {
        let _guard = fail_preview_input_reserve();
        step_pair(&mut reference, &mut parallel);
    }
    // 无注入增长拍：预留成功，真实分发恢复。
    step_pair(&mut reference, &mut parallel);
    assert_eq!(
        preview_path_counts(),
        WaitingPreviewPathCounts {
            // parallel 的第 2/3/5 拍。
            dispatched: 3,
            // reference 5 拍全融合 + parallel 冷态/增长两拍回退。
            fused: 7,
            slot_fallback: 2,
        }
    );
}

/// 逐步对拍记录：digest、最新 Waiting 决策与统一事件、tick/时间游标。
fn dispatch_tick_record(world: &TrafficWorld) -> String {
    let snapshot = world.capture_snapshot().unwrap();
    format!(
        "{:?}|{:?}|{:?}|{:?}",
        crate::deterministic_state_digest(&snapshot).unwrap(),
        world.latest_waiting_decisions(),
        world.latest_transition_events(),
        (world.tick_index(), world.time_ms()),
    )
}

/// fresh restore 后首拍（#705 审阅：小场景关键组合移入 lib）：恢复前后
/// 逐步 digest/决策/事件与 worker=1 参考一致；多 worker 配置下的运行经强制分发在
/// 每拍真实走 P2 分发（`WaitingPreviewPathCounts` 证明），worker=1 走融合。
#[test]
fn dispatch_matches_after_fresh_restore_first_tick() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_760;
    const PRE_TICKS: usize = 4;
    const POST_TICKS: usize = 6;
    let mut reference: Option<Vec<String>> = None;
    for &workers in &[1_u32, 2, 4] {
        let counts_before = preview_path_counts();
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, workers);
        let mut records = Vec::with_capacity(PRE_TICKS + POST_TICKS);
        for _ in 0..PRE_TICKS {
            world.step(TickInput::new(100)).unwrap();
            records.push(dispatch_tick_record(&world));
        }
        let bytes = crate::encode_lfrs(&world.capture_snapshot().unwrap());
        let mut restored = crate::restore_lfrs(
            &bytes,
            world.revision(),
            world.profiles().profile_set().clone(),
            world.committed_source().clone(),
            world.config(),
            exec_config(workers),
            crate::SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4_096),
        )
        .unwrap()
        .into_world();
        for _ in 0..POST_TICKS {
            restored.step(TickInput::new(100)).unwrap();
            records.push(dispatch_tick_record(&restored));
        }
        let counts = preview_path_counts();
        let delta = WaitingPreviewPathCounts {
            dispatched: counts.dispatched - counts_before.dispatched,
            fused: counts.fused - counts_before.fused,
            slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
        };
        if workers == 1 {
            assert_eq!(
                delta,
                WaitingPreviewPathCounts {
                    dispatched: 0,
                    fused: PRE_TICKS + POST_TICKS,
                    slot_fallback: 0,
                },
                "worker=1 必须全融合"
            );
        } else {
            assert_eq!(
                delta,
                WaitingPreviewPathCounts {
                    dispatched: PRE_TICKS + POST_TICKS,
                    fused: 0,
                    slot_fallback: 0,
                },
                "workers={workers} 必须每拍真实分发"
            );
        }
        if let Some(reference) = &reference {
            assert_eq!(records, *reference, "workers={workers} restore 后对拍发散");
        } else {
            reference = Some(records);
        }
    }
}

/// 同修订切换后首拍（#705 审阅：小场景关键组合移入 lib）：同一制品构建
/// 两个等价根对象，换根重编译全部路线后继续步进；切换后逐步 digest/决策/
/// 事件与 worker=1 参考一致，多 worker 配置下的运行经强制分发每拍真实走 P2 分发。
#[test]
fn dispatch_matches_after_same_revision_cutover_first_tick() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_770;
    const PRE_TICKS: usize = 4;
    const POST_TICKS: usize = 6;
    let base = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::IdleZones(16));
    let republished = waiting_scale_revision_with_layout(8.0, 1, ScaleLayout::IdleZones(16));
    let mut reference: Option<Vec<String>> = None;
    for &workers in &[1_u32, 2, 4] {
        let counts_before = preview_path_counts();
        let (mut world, _routes) = install_multi_gate(&base, 16, 16, WORLD_ID);
        install_execution(&mut world, workers);
        let mut records = Vec::with_capacity(PRE_TICKS + POST_TICKS);
        for _ in 0..PRE_TICKS {
            world.step(TickInput::new(100)).unwrap();
            records.push(dispatch_tick_record(&world));
        }
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*world.revision().canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(*republished.canonical_origin()),
            None,
            MigrationPolicyKind::SameRevisionRestore,
            world.world_binding(),
        );
        let origin = republished.canonical_origin();
        let _events = world
            .cutover_same_revision(
                Arc::clone(&republished),
                CommittedNetworkSource::Published {
                    reference: PublishedLfcaReference::new(
                        "fixture://multi-gate-republished",
                        origin.canonical_artifact_digest(),
                        origin.canonical_artifact_byte_length(),
                        origin.network_revision(),
                    )
                    .unwrap(),
                },
                &descriptor,
                &CutoverPreflightLimits::new(1_048_576),
            )
            .unwrap();
        for _ in 0..POST_TICKS {
            world.step(TickInput::new(100)).unwrap();
            records.push(dispatch_tick_record(&world));
        }
        let counts = preview_path_counts();
        let delta = WaitingPreviewPathCounts {
            dispatched: counts.dispatched - counts_before.dispatched,
            fused: counts.fused - counts_before.fused,
            slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
        };
        if workers == 1 {
            assert_eq!(
                delta,
                WaitingPreviewPathCounts {
                    dispatched: 0,
                    fused: PRE_TICKS + POST_TICKS,
                    slot_fallback: 0,
                },
                "worker=1 必须全融合"
            );
        } else {
            assert_eq!(
                delta,
                WaitingPreviewPathCounts {
                    dispatched: PRE_TICKS + POST_TICKS,
                    fused: 0,
                    slot_fallback: 0,
                },
                "workers={workers} 必须每拍真实分发"
            );
        }
        if let Some(reference) = &reference {
            assert_eq!(
                records, *reference,
                "workers={workers} 同修订切换后对拍发散"
            );
        } else {
            reference = Some(records);
        }
    }
}

// ------------------------------------------------------------------
// #706 增量 C：P5 最终运动真实分发（worker 投机 + 协调器保序规范消费）。
// 逐车单元在任务内按原顺序求值；协调器按 Active 序消费：该车失败在此处
// 返回、到达观察在此处真实预留、然后 updates 接纳（checkpoint-map §4）。
// ------------------------------------------------------------------

/// 前车首次到达不需要增长，注入不能掩盖后车已发生的运动错误。
#[test]
fn inline_arrival_does_not_mask_later_motion_error() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_100;
    let _force = force_motion_dispatch();
    let counts_before = motion_path_counts();
    let mut fresh = parking_arrival_world(4, WORLD_ID);
    let fresh_outcome = fresh.step(TickInput::new(100)).unwrap();
    assert_eq!(
        fresh_outcome.parking_arrivals().len(),
        1,
        "fresh 首拍 A 必须首次到达"
    );
    let fresh_snapshot = fresh.capture_snapshot().unwrap();

    let mut world = parking_arrival_world(4, WORLD_ID);
    let before = world.capture_snapshot().unwrap();
    let reserve_guard = fail_motion_arrival_reserve(crate::WorldId::new(WORLD_ID));
    let nonfinite_guard = inject_motion_nonfinite(crate::WorldId::new(WORLD_ID), &[1]);
    let result = world.step(TickInput::new(100));
    drop(reserve_guard);
    drop(nonfinite_guard);
    assert_eq!(result, Err(crate::StepError::NonFiniteMotion));
    assert_eq!(world.capture_snapshot().unwrap(), before);
    let retry = world.step(TickInput::new(100)).unwrap();
    assert_eq!(retry, fresh_outcome, "同 tick 重试必须等于 fresh 首拍");
    assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);
    let counts = motion_path_counts();
    assert_eq!(
        counts.dispatched - counts_before.dispatched,
        3,
        "fresh + 失败 + 重试拍全部真实分发: {counts:?}"
    );
    assert_eq!(
        counts.fused - counts_before.fused,
        0,
        "本场景不允许融合计数: {counts:?}"
    );
}

/// 首错稳定：NonFiniteMotion 注入首/中/尾 Active 位置 × worker 1/2/4：
/// 公开同一个错误、失败后已提交状态与失败前一致、清注入重试与 w1 参考
/// 首拍一致；路径计数在各运行配置内互斥（worker=1 融合、>1 分发）。
#[test]
fn motion_first_error_is_stable_across_workers_and_positions() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_110;
    let _force = force_motion_dispatch();
    let counts_before = motion_path_counts();
    let mut reference: Option<crate::StepOutcome> = None;
    for &position in &[0_usize, 8, 15] {
        for &workers in &[1_u32, 2, 4] {
            let mut world = multi_gate_world_with_id(16, WORLD_ID);
            install_execution(&mut world, workers);
            let before = world.capture_snapshot().unwrap();
            let guard = inject_motion_nonfinite(crate::WorldId::new(WORLD_ID), &[position]);
            let result = world.step(TickInput::new(100));
            drop(guard);
            assert_eq!(
                result,
                Err(crate::StepError::NonFiniteMotion),
                "position={position} workers={workers}"
            );
            assert_eq!(world.capture_snapshot().unwrap(), before);
            let retry = world.step(TickInput::new(100)).unwrap();
            if workers == 1 {
                reference = Some(retry);
            } else {
                assert_eq!(
                    retry,
                    reference.clone().unwrap(),
                    "position={position} workers={workers} 重试必须等于 w1 参考"
                );
            }
        }
    }
    let counts = motion_path_counts();
    let delta = MotionPathCounts {
        dispatched: counts.dispatched - counts_before.dispatched,
        fused: counts.fused - counts_before.fused,
        slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
    };
    // 每组 (position, workers) 测试 = 失败拍 + 重试拍 = 2 拍。
    assert_eq!(
        delta,
        MotionPathCounts {
            dispatched: 2 * 3 * 2,
            fused: 2 * 3,
            slot_fallback: 0,
        },
        "融合/分发/回退互斥计数: {delta:?}"
    );
}

/// 跨块多错误：两个注入位置（worker=4、块大小 2）无论先写哪个位置，
/// 公开的都是 Active 序较小位置的同一个 NonFiniteMotion 首错、失败拍
/// 状态不变。表述修正（R5）：两位移映射同一错误枚举，本测试证明的是
/// 「书写顺序不影响公开首错」而非完成序区分；完成序的区分由
/// conflict_first_error 的双错误类别测试分组（NonFinite × downstream CIV）
/// 覆盖。
#[test]
fn motion_canonical_first_error_across_chunk_boundaries() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_120;
    let _force = force_motion_dispatch();
    for positions in [&[3_usize, 11][..], &[11, 3]] {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, 4);
        let before = world.capture_snapshot().unwrap();
        let guard = inject_motion_nonfinite(crate::WorldId::new(WORLD_ID), positions);
        let result = world.step(TickInput::new(100));
        drop(guard);
        assert_eq!(result, Err(crate::StepError::NonFiniteMotion));
        assert_eq!(world.capture_snapshot().unwrap(), before);
        world.step(TickInput::new(100)).unwrap();
    }
}

/// 逐车计算保留两种失败，串行、跨调度块及跨物理块消费都只公开规范序中的首错。
#[test]
fn motion_mixed_errors_follow_rank_and_retry_matches_a_clean_tick() {
    use crate::StepError;
    use crate::kernel::motion_updates::MotionRowError;
    use crate::kernel::tick::{STEP_FAILPOINT, StepFailpoint};
    use crate::kernel::vehicle_store::BLOCK_ROWS;

    const WORLD_ID: u64 = 706_121;
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_motion_dispatch();
    for (count, waiting, nonfinite, first) in [
        (16, 2, 13, StepError::WaitingInvariantViolation),
        (16, 13, 2, StepError::NonFiniteMotion),
        (BLOCK_ROWS + 1, BLOCK_ROWS, 2, StepError::NonFiniteMotion),
    ] {
        let pristine = multi_gate_world_with_id(count, WORLD_ID);
        let mut reference = multi_gate_world_with_id(count, WORLD_ID);
        let expected = reference.step(TickInput::new(100)).unwrap();
        for workers in [1, 2, 4] {
            let mut world = multi_gate_world_with_id(count, WORLD_ID);
            install_execution(&mut world, workers);
            let guard = inject_motion_nonfinite(crate::WorldId::new(WORLD_ID), &[nonfinite]);
            STEP_FAILPOINT.set(Some(StepFailpoint::InvalidWaitingStop(waiting)));
            let result = world.step(TickInput::new(100));
            drop(guard);
            assert_eq!(result, Err(first), "waiting={waiting} workers={workers}");
            let reports = &world.state.workspace.motion_next.reports;
            for (rank, error) in [
                (waiting, MotionRowError::WaitingInvariantViolation),
                (nonfinite, MotionRowError::NonFiniteMotion),
            ] {
                let report = reports
                    .iter()
                    .find(|row| row.canonical_rank as usize == rank + 1)
                    .unwrap();
                assert_eq!(report.error, Some(error));
            }
            assert_eq!(
                world.state.committed.observation_state_sequence,
                pristine.state.committed.observation_state_sequence
            );
            assert_public_outputs_match(&world, &pristine);
            assert_eq!(world.step(TickInput::new(100)).unwrap(), expected);
            assert_eq!(
                world.state.committed.observation_state_sequence,
                reference.state.committed.observation_state_sequence
            );
            assert_public_outputs_match(&world, &reference);
        }
    }
}

/// 可选暂存回退：结果槽位的首次尝试与容量已建立后的预留注入失败都退回
/// 融合路径，逐拍输出与 w1 融合参考一致，不新增领域错误；回退计数与
/// 分发计数互斥。
#[test]
fn motion_scratch_reserve_failure_falls_back_to_fused() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_130;
    let _force = force_motion_dispatch();
    let run = |workers: u32, inject: Option<fn() -> crate::kernel::tick::MotionBoolGuard>| {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, workers);
        let mut records = Vec::new();
        for tick in 0..4 {
            let _guard = inject.map(|arm| arm());
            let outcome = world.step(TickInput::new(100)).unwrap();
            records.push(motion_tick_record(&world, &outcome));
            assert_eq!(tick + 1, world.tick_index() as usize);
        }
        records
    };
    let reference = run(1, None);
    // 首次尝试与容量已建立后各注入一次槽位预留失败。
    let counts_before = motion_path_counts();
    let mut world = multi_gate_world_with_id(16, WORLD_ID);
    install_execution(&mut world, 4);
    let mut records = Vec::new();
    {
        let _guard = fail_motion_slot_reserve(world.state.binding.world_id);
        let outcome = world.step(TickInput::new(100)).unwrap();
        records.push(motion_tick_record(&world, &outcome));
    }
    for _ in 0..2 {
        let outcome = world.step(TickInput::new(100)).unwrap();
        records.push(motion_tick_record(&world, &outcome));
    }
    {
        let _guard = fail_motion_slot_reserve(world.state.binding.world_id);
        let outcome = world.step(TickInput::new(100)).unwrap();
        records.push(motion_tick_record(&world, &outcome));
    }
    assert_eq!(records, reference, "回退拍输出必须等于融合参考");
    let counts = motion_path_counts();
    let delta = MotionPathCounts {
        dispatched: counts.dispatched - counts_before.dispatched,
        fused: counts.fused - counts_before.fused,
        slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
    };
    assert_eq!(
        delta,
        MotionPathCounts {
            dispatched: 2,
            fused: 0,
            slot_fallback: 2,
        },
        "回退与分发互斥: {delta:?}"
    );
    let _ = run;
}

/// 完成前沿不变量：join 后首错之前出现缺失槽位检出
/// `ConflictInvariantViolation` 而非当成功；缺失槽位晚于首错时不改变
/// 公开首错。
#[test]
fn missing_motion_slot_before_first_error_is_detected() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_140;
    let _force = force_motion_dispatch();
    for (gap, expected) in [
        (5_usize, crate::StepError::ConflictInvariantViolation),
        (15, crate::StepError::NonFiniteMotion),
    ] {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, 4);
        let before = world.capture_snapshot().unwrap();
        let gap_guard = drop_motion_slot_at(gap);
        let error_guard = inject_motion_nonfinite(crate::WorldId::new(WORLD_ID), &[12]);
        let result = world.step(TickInput::new(100));
        drop(gap_guard);
        drop(error_guard);
        assert_eq!(result, Err(expected), "gap={gap}");
        assert_eq!(world.capture_snapshot().unwrap(), before);
        world.step(TickInput::new(100)).unwrap();
    }
}

/// #787 短工作块可由单线程取完。每拍在真实 Motion 入口构造有界会合，
/// 独立核对线程身份与分发统计；既不依赖自然调度，也不把该测试当吞吐证据。
#[test]
fn motion_dispatch_multi_thread_participation() {
    check_motion_dispatch_threads(Some(std::time::Duration::from_secs(5)));
}

#[test]
fn motion_dispatch_natural_thread_ids_match_stats() {
    check_motion_dispatch_threads(None);
}

fn check_motion_dispatch_threads(timeout: Option<std::time::Duration>) {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_150;
    let _force = force_motion_dispatch();
    let mut world = multi_gate_world_with_id(64, WORLD_ID);
    install_execution(&mut world, 4);
    for _ in 0..16 {
        let probe = crate::kernel::motion_participation::Guard::start(timeout);
        world.step(TickInput::new(100)).unwrap();
        let observation = probe.observation();
        assert!(!observation.timed_out, "Motion chunk rendezvous timed out");
        let threads: std::collections::HashSet<_> =
            observation.entries.iter().map(|entry| entry.1).collect();
        if timeout.is_some() {
            assert!(threads.len() >= 2, "Motion needs real concurrent threads");
        }
        let mut starts: Vec<_> = observation.entries.iter().map(|entry| entry.0).collect();
        starts.sort_unstable();
        assert_eq!(starts, (0..64).step_by(8).collect::<Vec<_>>());
        let stats = last_motion_dispatch_stats().expect("分发统计");
        assert_eq!(stats.dispatched_chunks, 8);
        assert_eq!(stats.completed_chunks, 8);
        assert_eq!(stats.ticket_grabs, 8);
        assert_eq!(stats.participating_threads, threads.len());
        eprintln!(
            "Motion synchronized={} threads={threads:?} stats={stats:?}",
            timeout.is_some(),
        );
    }
}

/// 小场景强制分发等价：multi-gate（Waiting 密集）worker 2/4 逐拍
/// digest/决策/事件/结局与 worker=1 融合参考一致。
#[test]
fn motion_dispatch_matches_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_160;
    let _force = force_motion_dispatch();
    let run = |workers: u32| {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, workers);
        let mut records = Vec::new();
        for _ in 0..6 {
            let outcome = world.step(TickInput::new(100)).unwrap();
            records.push(motion_tick_record(&world, &outcome));
        }
        records
    };
    let reference = run(1);
    for workers in [2_u32, 4, 8, 16] {
        assert_eq!(
            run(workers),
            reference,
            "workers={workers} 必须与融合参考逐拍一致"
        );
    }
    let counts = motion_path_counts();
    eprintln!("DEBUG counts={counts:?}");
    assert!(counts.dispatched >= 12 && counts.fused >= 6);
}

/// 停车到达场景强制分发等价：worker 2/4 的逐拍记录（含
/// `parking_arrivals`）与 worker=1 融合参考一致。
#[test]
fn motion_parking_arrival_matches_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_170;
    let _force = force_motion_dispatch();
    let run = |workers: u32| {
        let mut world = parking_arrival_world(workers, WORLD_ID);
        let mut records = Vec::new();
        for _ in 0..3 {
            let outcome = world.step(TickInput::new(100)).unwrap();
            records.push(motion_tick_record(&world, &outcome));
        }
        records
    };
    let reference = run(1);
    for workers in [2_u32, 4, 8, 16] {
        assert_eq!(
            run(workers),
            reference,
            "workers={workers} 停车到达必须与融合参考一致"
        );
    }
}

/// 缓存与重算计数口径：w1 融合与 w4 强制分发的 cache hit/miss 与
/// 运动内核/horizon 重算计数总计一致（任务线程增量经块级记录汇总）。
#[test]
fn motion_counters_match_between_fused_and_dispatched() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_180;
    let _force = force_motion_dispatch();
    let _diagnostics = crate::kernel::tick::enable_motion_diagnostics();
    let run = |workers: u32| {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, workers);
        let cache_before = motion_cache_use();
        let diag_before = motion_diagnostic_counts();
        for _ in 0..6 {
            world.step(TickInput::new(100)).unwrap();
        }
        let cache = motion_cache_use();
        let diag = motion_diagnostic_counts();
        (
            cache.hits - cache_before.hits,
            cache.misses - cache_before.misses,
            diag.0 - diag_before.0,
            diag.1 - diag_before.1,
        )
    };
    let fused = run(1);
    let dispatched = run(4);
    assert_eq!(
        dispatched, fused,
        "分发路径计数必须经块级记录汇总后与融合一致: fused={fused:?} dispatched={dispatched:?}"
    );
    assert!(fused.0 + fused.1 > 0, "场景必须覆盖复用判定");
}
