use super::*;
use crate::admin::cutover_migration::tests::{
    conflict_scale_revision, conflict_scale_world, conflict_scale_world_with_identity,
};
use crate::kernel::conflict::conflict_work_counts;
use crate::kernel::conflict_tick::{
    ConflictPathCounts, conflict_path_counts, drop_conflict_slot_at, enable_conflict_diagnostics,
    fail_conflict_cell_work_reserve, fail_conflict_cells_reserve,
    fail_conflict_downstream_pool_reserve, fail_conflict_downstream_work_reserve,
    fail_conflict_input_reserve, fail_conflict_slot_reserve, force_conflict_dispatch,
    force_conflict_fuse, inject_conflict_invariant_downstream, inject_conflict_nonfinite,
    last_conflict_dispatch_stats,
};

// ------------------------------------------------------------------
// #706 增量 D：P3 候选求值真实分发（多段报告 + 协调器保序规范消费 +
// F1/F2/F3b/F4 真实预留原位）。逐车计算在冻结三腿视图上按串行同序
// 求值；协调器按 live×gate 发现序消费（checkpoint-map §5）。
// fixture：multi_gate（16 候选位置，空区间 Waiting 门）覆盖 None/Staged/
// 纯 Waiting 与首错矩阵；conflict_scale（单车到达真冲突区，cells/
// downstream 非空 Computed 候选）覆盖 F1/F2/F3b/F4 与同车段序。
// ------------------------------------------------------------------

/// P3 工作区语义池字节级记录：候选（含 cells/downstream 区间偏移）、
/// 两个全池与 eligibility/motion plan 表。私有暂存容量、输入表与槽位
/// 不在等价范围内（#705 §1 同口径）。
fn conflict_workspace_record(world: &mut TrafficWorld) -> String {
    let step = world.state.step_workspace();
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        step.workspace.conflict_candidates,
        step.workspace.conflict_candidate_cells,
        step.workspace.conflict_candidate_downstream,
        step.workspace.conflict_next_eligibility,
        step.workspace.conflict_motion_by_vehicle,
        // R1：两个工作缓冲的长度纳入对拍（只属当前候选、不累积）。
        step.workspace.conflict_cell_work.len(),
        step.workspace.conflict_downstream_work.len(),
    )
}

/// 核心反例（checkpoint-map §5 D4-1）：候选车 cells 段已物化成功（F2
/// 位到达），且同车更晚 downstream 检查注入 ConflictInvariantViolation；
/// F2 真实预留原位先于 downstream 检查 ⇒ 公开
/// `ConflictScratchAllocFailed` 而非 downstream 的 CIV。预演测试证明
/// downstream 注入确实命中；失败拍状态不变；清注入同 tick 重试与
/// fresh 世界同拍一致。
#[test]
fn earlier_f2_failure_beats_later_downstream_invariant() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    // #792：启用注入的测试世界独占身份（708_xxx 保留区间）。
    const INJECT_WORLD_ID: u64 = 708_010;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let mut probe =
        conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
    install_execution(&mut probe, 4);
    let probe_id = probe.state.binding.world_id;
    let guard = inject_conflict_invariant_downstream(probe_id, &[0]);
    let result = probe.step(TickInput::new(4));
    drop(guard);
    assert_eq!(
        result,
        Err(crate::StepError::ConflictInvariantViolation),
        "downstream CIV 注入必须命中（预演测试）"
    );

    let mut fresh =
        conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
    install_execution(&mut fresh, 4);
    let fresh_outcome = fresh.step(TickInput::new(4)).unwrap();
    let fresh_snapshot = fresh.capture_snapshot().unwrap();
    let fresh_workspace = conflict_workspace_record(&mut fresh);

    let mut world =
        conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
    install_execution(&mut world, 4);
    let world_id = world.state.binding.world_id;
    let before = world.capture_snapshot().unwrap();
    let cells_guard = fail_conflict_cells_reserve(world_id);
    let downstream_guard = inject_conflict_invariant_downstream(world_id, &[0]);
    let result = world.step(TickInput::new(4));
    drop(cells_guard);
    drop(downstream_guard);
    assert_eq!(
        result,
        Err(crate::StepError::ConflictScratchAllocFailed),
        "F2 真实预留失败必须先于同车更晚 downstream CIV 公开"
    );
    assert_eq!(world.capture_snapshot().unwrap(), before);
    let retry = world.step(TickInput::new(4)).unwrap();
    assert_eq!(retry, fresh_outcome, "同 tick 重试必须等于 fresh 首拍");
    assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);
    assert_eq!(
        conflict_workspace_record(&mut world),
        fresh_workspace,
        "重试后的工作区语义池必须与 fresh 一致"
    );
}

/// 核心反例（checkpoint-map §5 D4-2）：F1（cell 工作区真实预留）先于
/// 同车任何更晚领域错误——注入 F1 失败 + 同车 downstream CIV ⇒ 公开
/// `ConflictScratchAllocFailed`。同 D4-1 的失败拍不变 + 同 tick 重试
/// 规范。
#[test]
fn earlier_f1_failure_beats_later_downstream_invariant() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    // #792：启用注入的测试世界独占身份（708_xxx 保留区间）。
    const INJECT_WORLD_ID: u64 = 708_011;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let mut fresh =
        conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
    install_execution(&mut fresh, 4);
    let fresh_outcome = fresh.step(TickInput::new(4)).unwrap();
    let fresh_snapshot = fresh.capture_snapshot().unwrap();

    let mut world =
        conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
    install_execution(&mut world, 4);
    let world_id = world.state.binding.world_id;
    let before = world.capture_snapshot().unwrap();
    let cell_work_guard = fail_conflict_cell_work_reserve(world_id);
    let downstream_guard = inject_conflict_invariant_downstream(world_id, &[0]);
    let result = world.step(TickInput::new(4));
    drop(cell_work_guard);
    drop(downstream_guard);
    assert_eq!(
        result,
        Err(crate::StepError::ConflictScratchAllocFailed),
        "F1 真实预留失败必须先于同车更晚 downstream CIV 公开"
    );
    assert_eq!(world.capture_snapshot().unwrap(), before);
    let retry = world.step(TickInput::new(4)).unwrap();
    assert_eq!(retry, fresh_outcome, "同 tick 重试必须等于 fresh 首拍");
    assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);
}

/// 首错矩阵：NonFiniteMotion 注入位置 × worker 1/2/4 公开同一首错；
/// 失败拍状态不变；重试拍等于 w1 参考；融合/分发/回退互斥计数。
/// 表述注记（R5）：可用 fixture 每拍至多一个 Computed 候选，per-position
/// 双错误类别（如 NonFinite × downstream CIV）矩阵受 fixture 限制未建，
/// 消费序先于完成序的性质由 F1/F2/F4/F3b 位序反例覆盖。
#[test]
fn conflict_first_error_is_stable_across_workers_and_positions() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_220;
    let _force = force_conflict_dispatch();
    let counts_before = conflict_path_counts();
    let mut reference: Option<crate::StepOutcome> = None;
    for &position in &[0_usize, 8, 15] {
        for &workers in &[1_u32, 2, 4] {
            let mut world = multi_gate_world_with_id(16, WORLD_ID);
            install_execution(&mut world, workers);
            let before = world.capture_snapshot().unwrap();
            let guard = inject_conflict_nonfinite(crate::WorldId::new(WORLD_ID), &[position]);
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
    let counts = conflict_path_counts();
    let delta = ConflictPathCounts {
        dispatched: counts.dispatched - counts_before.dispatched,
        fused: counts.fused - counts_before.fused,
        slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
    };
    // 每组 (position, workers) 测试 = 失败拍 + 重试拍 = 2 拍。
    assert_eq!(
        delta,
        ConflictPathCounts {
            dispatched: 2 * 3 * 2,
            fused: 2 * 3,
            slot_fallback: 0,
        },
        "融合/分发/回退互斥计数: {delta:?}"
    );
}

/// 可选暂存回退：输入表（冷态首拍）与结果槽位（热态）预留注入失败都
/// 退回融合路径，逐拍输出与 w1 融合参考一致，不新增领域错误；回退
/// 计数与分发计数互斥。
#[test]
fn conflict_scratch_reserve_failure_falls_back_to_fused() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_230;
    let _force = force_conflict_dispatch();
    let mut reference = multi_gate_world_with_id(16, WORLD_ID);
    let outcome = reference.step(TickInput::new(100)).unwrap();
    let expected = (
        motion_tick_record(&reference, &outcome),
        conflict_workspace_record(&mut reference),
    );
    let counts_before = conflict_path_counts();
    // 两种预留失败各用近门首拍，防止注入落在过门后的空工作集。
    for input_failure in [true, false] {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, 4);
        let _input =
            input_failure.then(|| fail_conflict_input_reserve(crate::WorldId::new(WORLD_ID)));
        let _slot =
            (!input_failure).then(|| fail_conflict_slot_reserve(crate::WorldId::new(WORLD_ID)));
        let outcome = world.step(TickInput::new(100)).unwrap();
        assert_eq!(
            (
                motion_tick_record(&world, &outcome),
                conflict_workspace_record(&mut world)
            ),
            expected
        );
    }
    let counts = conflict_path_counts();
    assert_eq!(
        (
            counts.dispatched - counts_before.dispatched,
            counts.fused - counts_before.fused,
            counts.slot_fallback - counts_before.slot_fallback
        ),
        (0, 0, 2)
    );
}

/// 完成前沿不变量：join 后首错之前出现缺失槽位检出
/// `ConflictInvariantViolation` 而非当成功；缺失槽位晚于首错时不改变
/// 公开首错。
#[test]
fn missing_conflict_slot_before_first_error_is_detected() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_240;
    let _force = force_conflict_dispatch();
    for (gap, expected) in [
        (3_usize, crate::StepError::ConflictInvariantViolation),
        (15, crate::StepError::NonFiniteMotion),
    ] {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, 4);
        let before = world.capture_snapshot().unwrap();
        let gap_guard = drop_conflict_slot_at(gap);
        let error_guard = inject_conflict_nonfinite(crate::WorldId::new(WORLD_ID), &[12]);
        let result = world.step(TickInput::new(100));
        drop(gap_guard);
        drop(error_guard);
        assert_eq!(result, Err(expected), "gap={gap}");
        assert_eq!(world.capture_snapshot().unwrap(), before);
        world.step(TickInput::new(100)).unwrap();
    }
}

/// 多线程参与（R5 表述修正：participating_threads 度量的是出现过的
/// 线程数，不等于同时执行的重叠；真实并发重叠由 execution.rs 屏障
/// 测试覆盖）：600 条独立路线的近门车、worker=4、4 个新世界首拍强制分发，每拍
/// 8 块全部完成且参与线程 > 1；P3 调度统计按阶段独立登记。
#[test]
fn conflict_dispatch_multi_thread_participation() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let mut peak_threads = 1_usize;
    for _ in 0..4 {
        let mut world = multi_gate_world(600);
        install_execution(&mut world, 4);
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(world.state.workspace.conflict_inputs.len(), 600);
        let stats = last_conflict_dispatch_stats().expect("P3 分发统计");
        assert_eq!(stats.dispatched_chunks, 8);
        assert_eq!(stats.completed_chunks, 8);
        assert_eq!(stats.ticket_grabs, 8);
        peak_threads = peak_threads.max(stats.participating_threads);
    }
    assert!(
        peak_threads >= 2,
        "必须观察到真实多线程参与，peak={peak_threads}"
    );
}

/// 小场景强制分发等价：multi-gate 16 车（含 Granted 候选、staged
/// 决定、旧 reservation 跳过的 Active 紧凑位语义）worker 2/4 的逐拍
/// 公开记录与工作区语义池字节级记录同 worker=1 融合参考一致。
#[test]
fn conflict_dispatch_matches_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_260;
    let _force = force_conflict_dispatch();
    let before = conflict_path_counts();
    let run = |workers: u32| {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, workers);
        let mut records = Vec::new();
        for _ in 0..6 {
            let outcome = world.step(TickInput::new(100)).unwrap();
            records.push((
                motion_tick_record(&world, &outcome),
                conflict_workspace_record(&mut world),
            ));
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
    let counts = conflict_path_counts();
    // 每组运行配置仅首拍有近门候选，后五拍为空；w1 始终融合。
    assert_eq!(
        (
            counts.dispatched - before.dispatched,
            counts.fused - before.fused
        ),
        (4, 26)
    );
}

/// Computed 候选等价：conflict_scale 首拍单车到达真冲突区（cells/
/// downstream 非空、Granted 组合资源），worker 2/4 的逐拍记录与工作区
/// 语义池同 worker=1 融合参考一致。
#[test]
fn conflict_computed_candidate_matches_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let run = |workers: u32| {
        let mut world = conflict_scale_world(Arc::clone(&revision), 16);
        install_execution(&mut world, workers);
        let mut records = Vec::new();
        for _ in 0..4 {
            let outcome = world.step(TickInput::new(4)).unwrap();
            records.push((
                motion_tick_record(&world, &outcome),
                conflict_workspace_record(&mut world),
            ));
        }
        records
    };
    let reference = run(1);
    for workers in [2_u32, 4, 8, 16] {
        assert_eq!(
            run(workers),
            reference,
            "workers={workers} Computed 候选必须与融合参考一致"
        );
    }
}

/// 停车 + 下游净空小场景强制分发等价：两车同一路线（前车紧邻车位
/// 入口、已预约），downstream 边界 NoGrant 折入 preflight 与零候选
/// 车辆路径都在分发路径下与融合逐拍一致。
#[test]
fn conflict_parking_scenario_matches_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_270;
    let _force = force_conflict_dispatch();
    let run = |workers: u32| {
        let mut world = parking_arrival_world(workers, WORLD_ID);
        let mut records = Vec::new();
        for _ in 0..3 {
            let outcome = world.step(TickInput::new(100)).unwrap();
            records.push((
                motion_tick_record(&world, &outcome),
                conflict_workspace_record(&mut world),
            ));
        }
        records
    };
    let reference = run(1);
    for workers in [2_u32, 4, 8, 16] {
        assert_eq!(
            run(workers),
            reference,
            "workers={workers} 停车场景必须与融合参考一致"
        );
    }
}

/// F3b/F4 真实预留失败：downstream 工作区（F4）与 candidate_downstream
/// 池（F3b）注入失败都映射 `ConflictScratchAllocFailed`，且先于同车更晚
/// 领域错误；失败拍状态不变。
#[test]
fn downstream_reserve_failures_map_to_scratch_alloc_failed() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();
    for arm in 0..2 {
        let mut world = conflict_scale_world(Arc::clone(&revision), 16);
        install_execution(&mut world, 4);
        let before = world.capture_snapshot().unwrap();
        let guard = if arm == 0 {
            fail_conflict_downstream_work_reserve(world.state.binding.world_id)
        } else {
            fail_conflict_downstream_pool_reserve(world.state.binding.world_id)
        };
        let result = world.step(TickInput::new(4));
        drop(guard);
        assert_eq!(
            result,
            Err(crate::StepError::ConflictScratchAllocFailed),
            "arm={arm}"
        );
        assert_eq!(world.capture_snapshot().unwrap(), before);
        world.step(TickInput::new(4)).unwrap();
    }
}

/// 工作计数口径：w1 融合与 w4 强制分发的 ConflictWorkCounts 逐字段
/// 一致（任务线程增量经块级记录汇总；诊断开启只改记录，不改语义）。
/// conflict_scale 的 P3 段内产出：cells 循环 visited_passages 与
/// yield target 求值。
#[test]
fn conflict_counters_match_between_fused_and_dispatched() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let _diagnostics = enable_conflict_diagnostics();
    let revision = conflict_scale_revision();
    let run = |workers: u32| {
        let mut world = conflict_scale_world(Arc::clone(&revision), 16);
        install_execution(&mut world, workers);
        let before = conflict_work_counts();
        for _ in 0..6 {
            world.step(TickInput::new(4)).unwrap();
        }
        let after = conflict_work_counts();
        after.wrapping_sub(before)
    };
    let fused = run(1);
    let dispatched = run(4);
    assert_eq!(
        dispatched, fused,
        "分发路径计数必须经块级记录汇总后与融合一致: fused={fused:?} dispatched={dispatched:?}"
    );
    assert!(
        fused.visited_passages > 0 && fused.yield_queries > 0,
        "场景必须覆盖 P3 段内计数: {fused:?}"
    );
}

/// E2 生命周期组合（#705 parallel_preview_equivalence 模式扩展到 P3/P5
/// 分发）：Parked 夹入 live 序列、Completed 保留中部、同槽位新代次
/// respawn——三个生命周期场景下 P2/P5 真实分发，P3 筛为空，
/// 逐拍公开记录与工作区语义池同 w1 全融合参照一致。
/// P3 非空生命周期身份由 gate_scope 测试覆盖。
#[test]
fn mixed_lifecycle_empty_conflict_workset_matches_fused_reference() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    use crate::kernel::tick::{MotionPathCounts, force_motion_dispatch, motion_path_counts};
    use crate::kernel::waiting::{
        WaitingPreviewPathCounts, force_preview_dispatch, preview_path_counts,
    };
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_310;
    const PROFILE: VehicleProfileOrdinal = VehicleProfileOrdinal::from_raw(0);
    let _force_preview = force_preview_dispatch();
    let _force_conflict = force_conflict_dispatch();
    let _force_motion = force_motion_dispatch();

    let step_pair = |reference: &mut TrafficWorld, parallel: &mut TrafficWorld| {
        let preview_before = preview_path_counts();
        let conflict_before = conflict_path_counts();
        let motion_before = motion_path_counts();
        let parallel_outcome = parallel.step(TickInput::new(100)).unwrap();
        let reference_outcome = reference.step(TickInput::new(100)).unwrap();
        assert_eq!(
            (
                motion_tick_record(parallel, &parallel_outcome),
                conflict_workspace_record(parallel)
            ),
            (
                motion_tick_record(reference, &reference_outcome),
                conflict_workspace_record(reference)
            ),
            "混合生命周期全分发必须等于全融合参照"
        );
        let preview_delta = WaitingPreviewPathCounts {
            dispatched: preview_path_counts().dispatched - preview_before.dispatched,
            fused: preview_path_counts().fused - preview_before.fused,
            slot_fallback: preview_path_counts().slot_fallback - preview_before.slot_fallback,
        };
        let conflict_delta = ConflictPathCounts {
            dispatched: conflict_path_counts().dispatched - conflict_before.dispatched,
            fused: conflict_path_counts().fused - conflict_before.fused,
            slot_fallback: conflict_path_counts().slot_fallback - conflict_before.slot_fallback,
        };
        let motion_delta = MotionPathCounts {
            dispatched: motion_path_counts().dispatched - motion_before.dispatched,
            fused: motion_path_counts().fused - motion_before.fused,
            slot_fallback: motion_path_counts().slot_fallback - motion_before.slot_fallback,
        };
        assert_eq!(
            (preview_delta.dispatched, preview_delta.slot_fallback),
            (1, 0),
            "P2 必须真实分发"
        );
        assert_eq!(
            (
                conflict_delta.dispatched,
                conflict_delta.fused,
                conflict_delta.slot_fallback
            ),
            (0, 2, 0),
            "本 fixture 无可达 Gate，P3 工作集为空"
        );
        assert_eq!(
            (motion_delta.dispatched, motion_delta.slot_fallback),
            (1, 0),
            "P5 必须真实分发"
        );
    };

    // 场景 A：Active→Parked 转换拍后连续步进（Parked 夹入 live 序列，
    // Active 紧凑位 ≠ 逻辑 update_sequence）。
    let (mut reference, route, space, entry_progress) = parking_route_world(1, WORLD_ID);
    let (mut parallel, _, _, _) = parking_route_world(4, WORLD_ID);
    let target = crate::ParkingTarget::ExplicitSpace(space);
    let reserve = crate::ReserveParkingTarget::ExplicitSpace {
        space,
        entry_route_occurrence: 0,
    };
    for world in [&mut reference, &mut parallel] {
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(PROFILE, route, 0, 12_000, 0).with_open_entrance(),
            )
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(PROFILE, route, 0, entry_progress, 0).with_open_entrance(),
            )
            .unwrap();
        for index in 0..8_u32 {
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(PROFILE, route, 0, 20_000 + index * 8_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
        }
        let parker = world.live_vehicles()[1];
        world.reserve_parking(parker, reserve).expect("reserve");
    }
    let parker = reference.live_vehicles()[1];
    reference.park_vehicle(parker, target).expect("park");
    parallel.park_vehicle(parker, target).expect("park");
    for _ in 0..6 {
        step_pair(&mut reference, &mut parallel);
    }

    // 场景 B：Completed 产生拍（近终点车）+ 同槽位新代次 spawn 拍。
    let (mut reference, route, _, _) = parking_route_world(1, WORLD_ID);
    let (mut parallel, _, _, _) = parking_route_world(4, WORLD_ID);
    let edges = reference.route_edges(route).unwrap().to_vec();
    let speed_limit = reference
        .traffic()
        .lane_speed_limits_millimetres_per_second()[edges[0].index()];
    let exit_length = reference.traffic().lane_lengths_millimetres()[edges[1].index()];
    for world in [&mut reference, &mut parallel] {
        for index in 0..5_u32 {
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(PROFILE, route, 0, 12_000 + index * 8_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
        }
        world
            .state
            .place_existing_active_vehicle(
                VehicleSpawnInput::new(PROFILE, route, 1, exit_length - 500, speed_limit)
                    .with_open_entrance(),
            )
            .unwrap();
        for index in 5..10_u32 {
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(PROFILE, route, 0, 12_000 + index * 8_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
        }
    }
    let finisher = reference.live_vehicles()[5];
    let mut completed = false;
    for _ in 0..6 {
        step_pair(&mut reference, &mut parallel);
        completed = completed
            || reference
                .vehicle(finisher)
                .is_some_and(|state| state.status() == crate::VehicleStatus::Completed);
        if completed {
            break;
        }
    }
    assert!(completed, "近终点车必须在脚本内到达路线终点");
    step_pair(&mut reference, &mut parallel);
    let stale = reference.live_vehicles()[3];
    let respawn = VehicleSpawnInput::new(PROFILE, route, 0, 0, 0).with_open_entrance();
    for world in [&mut reference, &mut parallel] {
        world.despawn_vehicle(stale).expect("despawn");
    }
    let reference_new = reference.spawn_vehicle(respawn).unwrap();
    let parallel_new = parallel.spawn_vehicle(respawn).unwrap();
    assert_eq!(reference_new, parallel_new);
    assert_eq!(reference_new.index(), stale.index(), "同槽位复用");
    assert_ne!(reference_new, stale, "新代次");
    for _ in 0..3 {
        step_pair(&mut reference, &mut parallel);
    }
}

/// R1：消费侧工作缓冲不跨候选/跨拍累积——预热后容量有界不随拍数
/// 增长（旧实现 reserve 把已有 len 计入需求 → 每拍额外增长）。
#[test]
fn conflict_scratch_buffers_do_not_accumulate_across_ticks() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();
    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    install_execution(&mut world, 4);
    let mut capacities = Vec::new();
    for _ in 0..6 {
        world.step(TickInput::new(4)).unwrap();
        let step = world.state.step_workspace();
        capacities.push((
            step.workspace.conflict_cell_work.capacity(),
            step.workspace.conflict_downstream_work.capacity(),
            step.workspace.conflict_cell_work.len(),
            step.workspace.conflict_downstream_work.len(),
        ));
    }
    assert!(
        capacities[2..].iter().all(|&entry| entry == capacities[2]),
        "预热后工作缓冲容量必须稳定（不随拍数增长）: {capacities:?}"
    );
    assert!(
        capacities.iter().all(|&(_, _, cells, downstream)| {
            // 每拍至多一个候选：cell 工作区长度上界为 passage 数（本 fixture 1），
            // downstream 工作区长度上界为 claims 数（小常数）——绝不累积。
            cells <= 4 && downstream <= 8
        }),
        "工作缓冲长度只属当前候选: {capacities:?}"
    );
}

/// R2+R4：F4 预留注入仅在真实必要增长时触发，且融合与分发两条路径
/// 在同一逻辑检查点对拍——冷态（需增长）+ 注入已启用 →
/// ConflictScratchAllocFailed；热态（余量足够）+ 注入已启用 → 不得制造
/// 错误；清注入同 tick 重试 == fresh。
#[test]
fn f4_reserve_injection_gated_by_real_growth_on_both_paths() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    // #792：启用注入的测试世界独占身份（708_xxx 保留区间）。
    const INJECT_WORLD_ID: u64 = 708_013;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();
    for workers in [1_u32, 4] {
        let mut fresh =
            conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
        install_execution(&mut fresh, workers);
        let fresh_outcome = fresh.step(TickInput::new(4)).unwrap();
        let fresh_snapshot = fresh.capture_snapshot().unwrap();

        // 冷态 + 注入已启用：F4 真实增长失败（F4 义务先于 F4 后检查公开）。
        let mut world =
            conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
        install_execution(&mut world, workers);
        let before = world.capture_snapshot().unwrap();
        let guard = fail_conflict_downstream_work_reserve(world.state.binding.world_id);
        let result = world.step(TickInput::new(4));
        drop(guard);
        assert_eq!(
            result,
            Err(crate::StepError::ConflictScratchAllocFailed),
            "workers={workers} 冷态 F4 需真实增长，已启用的注入必须先于 F4 后检查"
        );
        assert_eq!(world.capture_snapshot().unwrap(), before);
        let retry = world.step(TickInput::new(4)).unwrap();
        assert_eq!(retry, fresh_outcome, "workers={workers} 重试必须等于 fresh");
        assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);

        // 热态 + 注入已启用：余量足够不得伪造预留失败（W4：探针先清空；
        // 候选周期内 F4 稀疏，保持注入启用步进 12 拍全程不得公开错误，
        // 且探针 fired 计数必须为零（余量足够+注入已启用 ⇒ 永不伪造失败）。
        crate::kernel::conflict_tick::reset_conflict_reserve_probe_log();
        let guard = fail_conflict_downstream_work_reserve(world.state.binding.world_id);
        for _ in 0..12 {
            world.step(TickInput::new(4)).unwrap();
        }
        drop(guard);
        let log = crate::kernel::conflict_tick::conflict_reserve_probe_log();
        assert_eq!(
            log.fired, 0,
            "余量足够+注入已启用：任何 F 位都不得触发注入: {log:?}"
        );
    }
}

/// R4+W4：预留探针记录逻辑检查点的可达性、真实需求与余量。每个
/// case 测前清空日志；按 last + 各点位命中数双重断言：普通拍全点位
/// 按序到达且 injected=false；启用 F1 注入的冷态拍失败后 CellWork 之后
/// 的点位本次命中数为零（不可达）。
#[test]
fn reserve_probe_records_site_reachability_and_growth() {
    use crate::kernel::conflict_tick::{
        ConflictReserveSite, conflict_reserve_probe_log, fail_conflict_cell_work_reserve,
        reset_conflict_reserve_probe_log,
    };
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    // #792：启用注入的测试世界独占身份（708_xxx 保留区间）。
    const INJECT_WORLD_ID: u64 = 708_014;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = force_conflict_dispatch();
    let revision = conflict_scale_revision();

    let mut world =
        conflict_scale_world_with_identity(Arc::clone(&revision), 16, 1, INJECT_WORLD_ID);
    install_execution(&mut world, 4);
    reset_conflict_reserve_probe_log();
    world.step(TickInput::new(4)).unwrap();
    let log = conflict_reserve_probe_log();
    let probe = log.last.expect("F 位探针");
    assert_eq!(probe.site, ConflictReserveSite::DownstreamPool);
    assert!(!probe.injected, "普通拍不得触发注入: {probe:?}");
    assert!(probe.required >= 1, "探针须记录真实需求（≥1）: {probe:?}");
    assert!(
        log.hits.iter().all(|&hits| hits >= 1),
        "普通拍四个 F 位必须全部到达: {log:?}"
    );

    let mut world = conflict_scale_world(Arc::clone(&revision), 16);
    install_execution(&mut world, 4);
    reset_conflict_reserve_probe_log();
    let guard = fail_conflict_cell_work_reserve(world.state.binding.world_id);
    let result = world.step(TickInput::new(4));
    drop(guard);
    assert_eq!(result, Err(crate::StepError::ConflictScratchAllocFailed));
    let log = conflict_reserve_probe_log();
    let probe = log.last.expect("F 位探针");
    assert_eq!(
        probe.site,
        ConflictReserveSite::CellWork,
        "F1 失败后探针停在 CellWork"
    );
    assert!(
        probe.injected,
        "冷态 F1 真实增长 + 注入已启用必须触发: {probe:?}"
    );
    assert_eq!(
        log.hits[1..],
        [0, 0, 0],
        "F1 失败后 F2/F4/F3b 本次访问次数必须为零（不可达）: {log:?}"
    );
}

/// R4（P5）：到达预留注入仅真实必要增长时触发——到达拍（观察 Vec 空、
/// 首次增长）+ 注入已启用 → 先公开 ParkingObservationAllocFailed，清注入重试
/// 与 fresh 一致；其后的无到达拍 + 注入已启用 → 余量足够/未达检查点，不得
/// 制造错误。（fixture 入口前空间只容一车排队，同拍多到达用每拍观察 Vec
/// 重新开始的连续到达拍覆盖。）
#[test]
fn parking_arrival_injection_requires_growth_per_step() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    use crate::kernel::tick::{fail_motion_arrival_reserve, motion_path_counts};
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_320;
    let _force = force_motion_dispatch();
    let counts_before = motion_path_counts();

    let (mut fresh, route, space, entry_progress) = parking_route_world(4, WORLD_ID);
    let reserve = crate::ReserveParkingTarget::ExplicitSpace {
        space,
        entry_route_occurrence: 0,
    };
    let a = fresh
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                0,
                entry_progress - 1,
                10_000,
            )
            .with_open_entrance(),
        )
        .unwrap();
    fresh.reserve_parking(a, reserve).unwrap();
    let fresh_outcome = fresh.step(TickInput::new(100)).unwrap();
    assert_eq!(fresh_outcome.parking_arrivals().len(), 1, "到达拍兑现");
    let fresh_snapshot = fresh.capture_snapshot().unwrap();

    let (mut world, route, _, entry_progress) = parking_route_world(4, WORLD_ID);
    let a = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                0,
                entry_progress - 1,
                10_000,
            )
            .with_open_entrance(),
        )
        .unwrap();
    world.reserve_parking(a, reserve).unwrap();
    let guard = fail_motion_arrival_reserve(world.state.binding.world_id);
    let result = world.step(TickInput::new(100));
    drop(guard);
    assert_eq!(
        result,
        Err(crate::StepError::ParkingObservationAllocFailed),
        "到达拍观察 Vec 首次增长 + 注入已启用必须先公开到达预留失败"
    );
    let retry = world.step(TickInput::new(100)).unwrap();
    assert_eq!(retry, fresh_outcome, "清注入重试必须等于 fresh 首拍");
    assert_eq!(world.capture_snapshot().unwrap(), fresh_snapshot);
    // 无到达拍 + 注入已启用：不得制造错误。
    let guard = fail_motion_arrival_reserve(world.state.binding.world_id);
    world.step(TickInput::new(100)).unwrap();
    world.step(TickInput::new(100)).unwrap();
    drop(guard);
    let counts = motion_path_counts();
    assert!(
        counts.dispatched - counts_before.dispatched >= 5,
        "全程真实分发: {counts:?}"
    );
}

/// E1 组合矩阵（审阅者 §8.3）：P2/P3/P5 七个分发/融合组合 + 全融合
/// 参照，multi-gate 16 车 w4、每组配置运行 4 拍。被要求分发的相位以各自路径
/// 计数确认真实分发（与 fused/slot_fallback 互斥），融合相位计 fused；
/// 全部组合的公开记录 + 工作区语义池逐拍一致（分发不改变语义），且
/// 失败注入语义在全分发组合下不回归（矩阵外由 D4/首错测试覆盖）。
#[test]
fn phase_combination_matrix_matches_across_all_arms() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    const WORLD_ID: u64 = 706_300;
    use crate::kernel::tick::{
        MotionPathCounts, force_motion_dispatch, force_motion_fuse, motion_path_counts,
    };
    use crate::kernel::waiting::{
        WaitingPreviewPathCounts, force_preview_dispatch, force_preview_fuse, preview_path_counts,
    };
    // (P2, P3, P5)：true = 强制分发，false = 强制融合（fuse 优先）。
    let arms: [(bool, bool, bool); 8] = [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, false),
        (true, false, true),
        (false, true, true),
        (true, true, true),
    ];
    let mut reference: Option<Vec<(String, String)>> = None;
    for &(p2, p3, p5) in &arms {
        let mut world = multi_gate_world_with_id(16, WORLD_ID);
        install_execution(&mut world, 4);
        let _p2_dispatch = p2.then(force_preview_dispatch);
        let _p2_fuse = (!p2).then(force_preview_fuse);
        let _p3_dispatch = p3.then(force_conflict_dispatch);
        let _p3_fuse = (!p3).then(force_conflict_fuse);
        let _p5_dispatch = p5.then(force_motion_dispatch);
        let _p5_fuse = (!p5).then(force_motion_fuse);
        let preview_arm_before = preview_path_counts();
        let conflict_arm_before = conflict_path_counts();
        let motion_arm_before = motion_path_counts();
        let mut records = Vec::new();
        for _ in 0..4 {
            let outcome = world.step(TickInput::new(100)).unwrap();
            records.push((
                motion_tick_record(&world, &outcome),
                conflict_workspace_record(&mut world),
            ));
        }
        if let Some(reference) = &reference {
            assert_eq!(
                &records, reference,
                "arm=({p2},{p3},{p5}) 必须与全融合参照逐拍一致"
            );
        } else {
            reference = Some(records);
        }
        let preview_delta = WaitingPreviewPathCounts {
            dispatched: preview_path_counts().dispatched - preview_arm_before.dispatched,
            fused: preview_path_counts().fused - preview_arm_before.fused,
            slot_fallback: preview_path_counts().slot_fallback - preview_arm_before.slot_fallback,
        };
        let conflict_delta = ConflictPathCounts {
            dispatched: conflict_path_counts().dispatched - conflict_arm_before.dispatched,
            fused: conflict_path_counts().fused - conflict_arm_before.fused,
            slot_fallback: conflict_path_counts().slot_fallback - conflict_arm_before.slot_fallback,
        };
        let motion_delta = MotionPathCounts {
            dispatched: motion_path_counts().dispatched - motion_arm_before.dispatched,
            fused: motion_path_counts().fused - motion_arm_before.fused,
            slot_fallback: motion_path_counts().slot_fallback - motion_arm_before.slot_fallback,
        };
        let expect = |on: bool| {
            if on { (4, 0, 0) } else { (0, 4, 0) }
        };
        let (pd, pf, pb) = expect(p2);
        assert_eq!(
            (
                preview_delta.dispatched,
                preview_delta.fused,
                preview_delta.slot_fallback
            ),
            (pd, pf, pb),
            "P2 arm=({p2},{p3},{p5}) 路径计数"
        );
        // P3 首拍近门分发，其余三拍无未来 Gate。
        let (cd, cf, cb) = if p3 { (1, 3, 0) } else { (0, 4, 0) };
        assert_eq!(
            (
                conflict_delta.dispatched,
                conflict_delta.fused,
                conflict_delta.slot_fallback
            ),
            (cd, cf, cb),
            "P3 arm=({p2},{p3},{p5}) 路径计数"
        );
        let (md, mf, mb) = expect(p5);
        assert_eq!(
            (
                motion_delta.dispatched,
                motion_delta.fused,
                motion_delta.slot_fallback
            ),
            (md, mf, mb),
            "P5 arm=({p2},{p3},{p5}) 路径计数"
        );
    }
}

/// P2 计算 panic 端到端：panic 不按 `StepError` 映射；世界永久失效，
/// 交通步进、快照与管理/配置查询全部拒绝；注入与断言沿用 execution.rs
/// panic 测试的模式（#705 验收：执行器异常）。
#[test]
fn preview_panic_invalidates_world_and_rejects_queries() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_600;
    let mut world = multi_gate_world_with_id(16, WORLD_ID);
    install_execution(&mut world, 4);
    // 位置 15 位于调用线程首块之外的末尾块：panic 发生在池线程上，
    // 执行器须先完整 join 再向世界宿主传播。
    let guard = inject_preview_panic(crate::WorldId::new(WORLD_ID), 15);
    let result = catch_unwind(AssertUnwindSafe(|| world.step(TickInput::new(100))));
    drop(guard);
    assert!(result.is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| world.execution.assert_usable())).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| world.step(TickInput::new(100)))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| world.capture_snapshot())).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| world.world_binding())).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| world.execution_config())).is_err());
}

fn active_vehicle_count(world: &TrafficWorld) -> usize {
    world
        .live_vehicles()
        .iter()
        .filter(|vehicle| {
            world
                .vehicle(**vehicle)
                .is_some_and(|state| state.status() == crate::VehicleStatus::Active)
        })
        .count()
}

/// Active 投影紧凑位置与逻辑 live 序错位的结构证据：live 序列中夹有非
/// Active 成员时两者长度不同。
fn assert_active_projection_is_mixed(world: &TrafficWorld) {
    assert!(
        world.state.derived.active_order.len() < world.state.committed.live_order.len(),
        "live 序列必须夹有非 Active 成员（Active 紧凑位置 ≠ 逻辑 update_sequence）"
    );
}

/// 步进一对世界并分别归因路径计数：两世界该拍 Active 必须 ≥ 8（分发阈值
/// 之上），多 worker 世界必须走真实分发（dispatched +1、融合/回退 +0），
/// worker=1 参考必须走融合；随后验证两世界公开输出逐字节一致。
fn step_pair_dispatched(reference: &mut TrafficWorld, parallel: &mut TrafficWorld) {
    assert!(
        active_vehicle_count(reference) >= 8 && active_vehicle_count(parallel) >= 8,
        "关键拍必须保持 Active ≥ 8（分发阈值之上）"
    );
    let counts_before = preview_path_counts();
    parallel.step(TickInput::new(100)).unwrap();
    let counts_parallel = preview_path_counts();
    reference.step(TickInput::new(100)).unwrap();
    let counts_reference = preview_path_counts();
    let parallel_delta = WaitingPreviewPathCounts {
        dispatched: counts_parallel.dispatched - counts_before.dispatched,
        fused: counts_parallel.fused - counts_before.fused,
        slot_fallback: counts_parallel.slot_fallback - counts_before.slot_fallback,
    };
    assert_eq!(
        parallel_delta,
        WaitingPreviewPathCounts {
            dispatched: 1,
            fused: 0,
            slot_fallback: 0,
        },
        "多 worker 世界在该拍必须走真实分发，而非融合或回退"
    );
    let reference_delta = WaitingPreviewPathCounts {
        dispatched: counts_reference.dispatched - counts_parallel.dispatched,
        fused: counts_reference.fused - counts_parallel.fused,
        slot_fallback: counts_reference.slot_fallback - counts_parallel.slot_fallback,
    };
    assert_eq!(
        reference_delta,
        WaitingPreviewPathCounts {
            dispatched: 0,
            fused: 1,
            slot_fallback: 0,
        },
        "worker=1 参考世界必须走融合路径"
    );
    assert_public_outputs_match(parallel, reference);
}

/// 混合生命周期下的分发内部确认：live 序列夹有 Parked/Completed 成员
/// （Active 紧凑位置 ≠ 逻辑 update_sequence）时，路径计数必须证明多
/// worker 世界走真实分发而非融合/回退，且与 worker=1 参考世界逐步公开
/// 输出一致。覆盖 Active→Parked 转换拍、Completed 产生拍、同槽位新代次
/// spawn 拍（#705 审阅缺陷 4 的内部确认半边）。生产分发阈值为保守
/// 1_024，小场景经强制入口分发。
#[test]
fn mixed_lifecycle_ticks_take_real_dispatch() {
    use crate::kernel::execution::RESOURCE_TEST_LOCK;
    let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
    let _force = super::force_preview_dispatch();
    const WORLD_ID: u64 = 705_700;
    const PROFILE: VehicleProfileOrdinal = VehicleProfileOrdinal::from_raw(0);

    // 场景 A：Active→Parked 转换拍。跟车间距 8 m，停车者被跟随者夹在
    // live 序列中间；park 命令后它保持 live 但离开 Active 投影。
    let (mut reference, route, space, entry_progress) = parking_route_world(1, WORLD_ID);
    let (mut parallel, _, _, _) = parking_route_world(4, WORLD_ID);
    let target = crate::ParkingTarget::ExplicitSpace(space);
    let reserve = crate::ReserveParkingTarget::ExplicitSpace {
        space,
        entry_route_occurrence: 0,
    };
    for world in [&mut reference, &mut parallel] {
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(PROFILE, route, 0, 12_000, 0).with_open_entrance(),
            )
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(PROFILE, route, 0, entry_progress, 0).with_open_entrance(),
            )
            .unwrap();
        for index in 0..8_u32 {
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(PROFILE, route, 0, 20_000 + index * 8_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
        }
        let parker = world.live_vehicles()[1];
        world.reserve_parking(parker, reserve).expect("reserve");
        assert!(world.parking_arrived(parker, target));
    }
    let parker = reference.live_vehicles()[1];
    assert_eq!(parker, parallel.live_vehicles()[1]);
    assert!(active_vehicle_count(&reference) >= 8);
    assert!(active_vehicle_count(&parallel) >= 8);
    // 转换拍：park 命令立即生效，此后每拍的 live 序列中都夹有 Parked 成员，
    // 而 Active 数保持 ≥ 8。
    reference.park_vehicle(parker, target).expect("park");
    parallel.park_vehicle(parker, target).expect("park");
    for world in [&reference, &parallel] {
        assert_eq!(
            world.vehicle(parker).expect("parker").status(),
            crate::VehicleStatus::Parked
        );
        assert!(active_vehicle_count(world) >= 8);
        assert_active_projection_is_mixed(world);
    }
    for _ in 0..6 {
        step_pair_dispatched(&mut reference, &mut parallel);
    }

    // 场景 B/C：Completed 产生拍与同槽位新代次 spawn 拍。近终点车在序列
    // 中部先 Completed 并保留在 live 序中；随后 despawn 一辆中部跟随者并
    // 在同位置重新 spawn，新句柄同槽位、新代次、立即 Active。
    let (mut reference, route, _, _) = parking_route_world(1, WORLD_ID);
    let (mut parallel, _, _, _) = parking_route_world(4, WORLD_ID);
    let edges = reference.route_edges(route).unwrap().to_vec();
    let speed_limit = reference
        .traffic()
        .lane_speed_limits_millimetres_per_second()[edges[0].index()];
    let exit_length = reference.traffic().lane_lengths_millimetres()[edges[1].index()];
    for world in [&mut reference, &mut parallel] {
        for index in 0..5_u32 {
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(PROFILE, route, 0, 12_000 + index * 8_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
        }
        world
            .state
            .place_existing_active_vehicle(
                VehicleSpawnInput::new(PROFILE, route, 1, exit_length - 500, speed_limit)
                    .with_open_entrance(),
            )
            .unwrap();
        for index in 5..10_u32 {
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(PROFILE, route, 0, 12_000 + index * 8_000, 0)
                        .with_open_entrance(),
                )
                .unwrap();
        }
    }
    let finisher = reference.live_vehicles()[5];
    assert_eq!(finisher, parallel.live_vehicles()[5]);
    let mut completed = false;
    for _ in 0..6 {
        step_pair_dispatched(&mut reference, &mut parallel);
        completed = completed
            || reference
                .vehicle(finisher)
                .is_some_and(|state| state.status() == crate::VehicleStatus::Completed);
        if completed {
            break;
        }
    }
    assert!(completed, "近终点车必须在脚本内到达路线终点");
    // Completed 产生拍之后：保留在 live 序列中部，Active 投影错位。
    for world in [&reference, &parallel] {
        assert_eq!(world.live_vehicles()[5], finisher);
        assert_eq!(
            world.vehicle(finisher).expect("finisher").status(),
            crate::VehicleStatus::Completed
        );
        assert!(active_vehicle_count(world) >= 8);
        assert_active_projection_is_mixed(world);
    }
    step_pair_dispatched(&mut reference, &mut parallel);
    // 同槽位新代次 spawn 拍：despawn 中部跟随者后同位置重新 spawn。
    let stale = reference.live_vehicles()[3];
    assert_eq!(stale, parallel.live_vehicles()[3]);
    let respawn = VehicleSpawnInput::new(PROFILE, route, 0, 0, 0).with_open_entrance();
    for world in [&mut reference, &mut parallel] {
        world.despawn_vehicle(stale).expect("despawn");
    }
    let reference_new = reference.spawn_vehicle(respawn).unwrap();
    let parallel_new = parallel.spawn_vehicle(respawn).unwrap();
    assert_eq!(reference_new, parallel_new);
    assert_eq!(reference_new.index(), stale.index(), "同槽位复用");
    assert_ne!(reference_new, stale, "新代次");
    for world in [&reference, &parallel] {
        assert_eq!(
            world.vehicle(reference_new).expect("respawned").status(),
            crate::VehicleStatus::Active
        );
        assert!(active_vehicle_count(world) >= 8);
        assert_active_projection_is_mixed(world);
    }
    for _ in 0..3 {
        step_pair_dispatched(&mut reference, &mut parallel);
    }
}

#[test]
fn idle_waiting_zone_does_not_recompute_the_application_preview() {
    // R7-2 复审修锚：Waiting 计划创建的「自身排除」复核只在本次待
    // 申请门确为最近拍初停止时才重算完整预览——空区/窗外区不是停止
    // 目标，不得重复完整运动与前视计算（评审计数反例：远端空
    // Waiting 使 horizon/运动计算翻倍而结果不变）。满载侧的正确性
    // 由 waiting_capacity_denial（可观察拒绝理由）覆盖。
    let (mut world, route, _occurrence) = waiting_world();
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 0, 10_000)
                .with_open_entrance(),
        )
        .unwrap();
    let view = world.state.read_view();
    let preview: crate::kernel::vehicle_store::MotionValue = world.vehicle(vehicle).unwrap().into();
    let (horizon_before, motion_before) = crate::kernel::tick::motion_diagnostic_counts();
    let plan = super::waiting_plan_for_preview(view, 0, preview, 0.1).unwrap();
    let (horizon_after, motion_after) = crate::kernel::tick::motion_diagnostic_counts();
    assert!(plan.is_none(), "空区未过门：无 Waiting 计划");
    assert_eq!(
        motion_after - motion_before,
        0,
        "空区不是停止目标：不得重复完整运动计算"
    );
    assert_eq!(horizon_after - horizon_before, 0, "不得重复前视计算");
}
