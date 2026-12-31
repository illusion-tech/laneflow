#[cfg(test)]
thread_local! {
    pub(super) static WAITING_RESERVATIONS_BEFORE_FAILURE: core::cell::Cell<Option<usize>> =
        const { core::cell::Cell::new(None) };
    pub(super) static NON_ENTRY_GENERATION_VISITS: core::cell::Cell<usize> =
        const { core::cell::Cell::new(0) };
    pub(super) static NON_ENTRY_DISCOVERY_VISITS: core::cell::Cell<usize> =
        const { core::cell::Cell::new(0) };
    pub(super) static NON_ENTRY_PARALLEL_VISITS: core::cell::Cell<usize> =
        const { core::cell::Cell::new(0) };
    pub(super) static WAITING_LOOKUP_VISITS: core::cell::Cell<[usize; 4]> =
        const { core::cell::Cell::new([0; 4]) };
    pub(super) static WAITING_WORK_COUNTS: core::cell::Cell<WaitingWorkCounts> =
        const { core::cell::Cell::new(WaitingWorkCounts {
            checked_zones: 0, staged_zones: 0, journal_zones: 0,
            committed_zones: 0, member_vehicles: 0,
        }) };
    /// 可选并行暂存预留失败的注入开关；协调器线程本地，启用时强制走融合回退。
    pub(super) static PREVIEW_SLOT_RESERVE_FAILURE: core::cell::Cell<bool> =
        const { core::cell::Cell::new(false) };
    /// 缺失槽位注入：join 完成后把该 Active 位置的槽位改写为 `Pending`。
    pub(super) static PREVIEW_SLOT_GAP: core::cell::Cell<Option<usize>> =
        const { core::cell::Cell::new(None) };
    /// 输入表预留注入：下一次发现循环的 checked 预留强制失败。
    pub(super) static PREVIEW_INPUT_RESERVE_FAILURE: core::cell::Cell<bool> =
        const { core::cell::Cell::new(false) };
    pub(super) static PREVIEW_PATH_COUNTS: core::cell::Cell<WaitingPreviewPathCounts> =
        const { core::cell::Cell::new(WaitingPreviewPathCounts {
            dispatched: 0, fused: 0, slot_fallback: 0,
        }) };
}

/// 测试专用：车型检查、机动定位、Waiting 成员查询、后续出现记录访问。
#[cfg(test)]
pub(super) fn count_waiting_lookup(index: usize) {
    WAITING_LOOKUP_VISITS.with(|counts| {
        let mut value = counts.get();
        value[index] += 1;
        counts.set(value);
    });
}

/// 测试专用访问计数，不进入生产世界布局或持久状态。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WaitingWorkCounts {
    pub(crate) checked_zones: usize,
    pub(crate) staged_zones: usize,
    pub(crate) journal_zones: usize,
    pub(crate) committed_zones: usize,
    pub(crate) member_vehicles: usize,
}

#[cfg(test)]
pub(crate) fn count_waiting_work(update: impl FnOnce(&mut WaitingWorkCounts)) {
    WAITING_WORK_COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

#[cfg(test)]
pub(super) struct WaitingReservationFailpointReset(Option<usize>);

#[cfg(test)]
impl Drop for WaitingReservationFailpointReset {
    fn drop(&mut self) {
        WAITING_RESERVATIONS_BEFORE_FAILURE.with(|remaining| remaining.set(self.0));
    }
}

#[cfg(test)]
pub(super) fn fail_waiting_reservation_after(successes: usize) -> WaitingReservationFailpointReset {
    let previous =
        WAITING_RESERVATIONS_BEFORE_FAILURE.with(|remaining| remaining.replace(Some(successes)));
    WaitingReservationFailpointReset(previous)
}

#[cfg(test)]
pub(super) fn waiting_reservation_injected_failure() -> bool {
    WAITING_RESERVATIONS_BEFORE_FAILURE.with(|remaining| match remaining.get() {
        Some(0) => true,
        Some(value) => {
            remaining.set(Some(value - 1));
            false
        }
        None => false,
    })
}

/// P2 逐车预览的故障注入面（#705 验收）。错误/panic 注入在任务线程内被读取，
/// 必须用进程级静态量并按下标启用；协调器侧钩子（暂存回退、缺失槽位、路径
/// 计数）保持线程本地。注入按「世界身份 + live 序」定位，各测试使用互不相同的
/// 世界身份，避免并行测试互相观测到对方的注入启用状态。
#[cfg(test)]
pub(super) mod preview_injection {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    pub(super) const DISABLED_WORLD: u64 = u64::MAX;

    pub(super) static NONFINITE_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);
    pub(super) static NONFINITE_POSITIONS: AtomicU64 = AtomicU64::new(0);
    pub(super) static INVARIANT_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);
    pub(super) static INVARIANT_POSITIONS: AtomicU64 = AtomicU64::new(0);
    pub(super) static PANIC_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);
    pub(super) static PANIC_POSITION: AtomicUsize = AtomicUsize::new(usize::MAX);

    pub(super) fn position_mask(positions: &[usize]) -> u64 {
        positions.iter().fold(0_u64, |mask, position| {
            assert!(
                *position < u64::BITS as usize,
                "preview injection position fits mask"
            );
            mask | (1_u64 << position)
        })
    }

    pub(super) fn snapshot() -> (u64, u64, u64, u64, u64, usize) {
        (
            NONFINITE_WORLD.load(Ordering::SeqCst),
            NONFINITE_POSITIONS.load(Ordering::SeqCst),
            INVARIANT_WORLD.load(Ordering::SeqCst),
            INVARIANT_POSITIONS.load(Ordering::SeqCst),
            PANIC_WORLD.load(Ordering::SeqCst),
            PANIC_POSITION.load(Ordering::SeqCst),
        )
    }

    pub(super) fn restore(state: (u64, u64, u64, u64, u64, usize)) {
        NONFINITE_WORLD.store(state.0, Ordering::SeqCst);
        NONFINITE_POSITIONS.store(state.1, Ordering::SeqCst);
        INVARIANT_WORLD.store(state.2, Ordering::SeqCst);
        INVARIANT_POSITIONS.store(state.3, Ordering::SeqCst);
        PANIC_WORLD.store(state.4, Ordering::SeqCst);
        PANIC_POSITION.store(state.5, Ordering::SeqCst);
    }
}

/// 恢复全部 P2 注入先前值；测试 panic 路径时也保证复位。
#[cfg(test)]
pub(crate) struct PreviewInjectionGuard {
    state: (u64, u64, u64, u64, u64, usize),
}

#[cfg(test)]
impl Drop for PreviewInjectionGuard {
    fn drop(&mut self) {
        preview_injection::restore(self.state);
    }
}

/// 按逻辑位置（live 序）启用预览错误注入；`nonfinite`/`invariant` 分别在该
/// 位置强制 `NonFiniteMotion`/`WaitingInvariantViolation`。
#[cfg(test)]
pub(crate) fn inject_preview_errors(
    world_id: crate::WorldId,
    nonfinite: &[usize],
    invariant: &[usize],
) -> PreviewInjectionGuard {
    use std::sync::atomic::Ordering;
    let guard = PreviewInjectionGuard {
        state: preview_injection::snapshot(),
    };
    preview_injection::NONFINITE_WORLD.store(world_id.get(), Ordering::SeqCst);
    preview_injection::NONFINITE_POSITIONS.store(
        preview_injection::position_mask(nonfinite),
        Ordering::SeqCst,
    );
    preview_injection::INVARIANT_WORLD.store(world_id.get(), Ordering::SeqCst);
    preview_injection::INVARIANT_POSITIONS.store(
        preview_injection::position_mask(invariant),
        Ordering::SeqCst,
    );
    guard
}

/// 在指定逻辑位置（live 序）启用 P2 计算 panic 注入。
#[cfg(test)]
pub(super) fn inject_preview_panic(
    world_id: crate::WorldId,
    position: usize,
) -> PreviewInjectionGuard {
    use std::sync::atomic::Ordering;
    let guard = PreviewInjectionGuard {
        state: preview_injection::snapshot(),
    };
    preview_injection::PANIC_WORLD.store(world_id.get(), Ordering::SeqCst);
    preview_injection::PANIC_POSITION.store(position, Ordering::SeqCst);
    guard
}

/// P2 逐车原语内的错误注入检查：命中返回须在原逻辑位置公开的本阶段错误。
#[cfg(test)]
pub(crate) fn injected_preview_error(
    world_id: crate::WorldId,
    update_sequence: usize,
) -> Option<crate::kernel::tick::PreviewError> {
    use std::sync::atomic::Ordering;
    let position = u64::try_from(update_sequence).ok()?;
    if position >= u64::BITS as u64 {
        return None;
    }
    let bit = 1_u64 << position;
    if preview_injection::NONFINITE_WORLD.load(Ordering::SeqCst) == world_id.get()
        && preview_injection::NONFINITE_POSITIONS.load(Ordering::SeqCst) & bit != 0
    {
        return Some(crate::kernel::tick::PreviewError::NonFiniteMotion);
    }
    if preview_injection::INVARIANT_WORLD.load(Ordering::SeqCst) == world_id.get()
        && preview_injection::INVARIANT_POSITIONS.load(Ordering::SeqCst) & bit != 0
    {
        return Some(crate::kernel::conflict_tick::GateInvariant::Waiting.into());
    }
    None
}

/// P2 逐车原语内的 panic 注入检查；panic 不按 `StepError` 映射，由执行器
/// 完整 join 后向世界宿主传播。
#[cfg(test)]
pub(crate) fn injected_preview_panics(world_id: crate::WorldId, update_sequence: usize) -> bool {
    use std::sync::atomic::Ordering;
    preview_injection::PANIC_WORLD.load(Ordering::SeqCst) == world_id.get()
        && preview_injection::PANIC_POSITION.load(Ordering::SeqCst) == update_sequence
}

/// 测试专用：P2 本阶段谁执行的计数证据；只读，不改变语义。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WaitingPreviewPathCounts {
    pub(crate) dispatched: usize,
    pub(crate) fused: usize,
    pub(crate) slot_fallback: usize,
}

#[cfg(test)]
pub(crate) fn preview_path_counts() -> WaitingPreviewPathCounts {
    PREVIEW_PATH_COUNTS.with(|counts| counts.get())
}

#[cfg(test)]
pub(super) fn count_preview_path(update: impl FnOnce(&mut WaitingPreviewPathCounts)) {
    PREVIEW_PATH_COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

/// P2 第一遍诊断子段（cfg(test)，#705 机制测量）。线程本地槽只承载协调器
/// 侧墙钟：前置检查与输入准备 / 融合循环墙钟 / 分发作用域墙钟（含并行
/// 计算，不与任务时间合计相加） / 规范消费 / 后续 Waiting 组装。分发的
/// 块计算耗时由任务写进块级诊断记录槽（waiting.rs 分发函数内，按块对齐、
/// 独占写入），join 后由协调器汇总进 CHUNK_* 累计，辅助线程不被漏记。
/// 只在探针启用时打开，不影响生产路径与 #583 阶段协议测试。
#[cfg(test)]
pub(crate) mod preview_stage {
    use std::cell::Cell;
    use std::time::Instant;

    /// 前置检查与输入准备（协调器：成员校验、scratch 预留、输入发现）。
    pub(crate) const PREAMBLE: usize = 0;
    /// 融合循环墙钟（仅融合路径；包住逐车 staging，与分发块计算边界不同）。
    pub(crate) const FUSED_LOOP: usize = 1;
    /// 分发作用域墙钟（分发到 join 返回，含并行计算；不是纯调度开销）。
    pub(crate) const DISPATCH_SCOPE: usize = 2;
    /// 规范消费（协调器按 Active 顺序写共享暂存）。
    pub(crate) const CONSUME: usize = 3;
    /// 后续 Waiting 组装（第二遍决策、排序与暂存）。
    pub(crate) const ASSEMBLY: usize = 4;
    pub(crate) const STAGE_COUNT: usize = 5;

    thread_local! {
        static ENABLED: Cell<bool> = const { Cell::new(false) };
        static NANOS: Cell<[u128; STAGE_COUNT]> = const { Cell::new([0; STAGE_COUNT]) };
        static CHUNK_TOTAL_NANOS: Cell<u128> = const { Cell::new(0) };
        static CHUNK_MAX_NANOS: Cell<u128> = const { Cell::new(0) };
    }
    crate::kernel::execution::carry_hooks!(carry_test_hooks: ENABLED, NANOS, CHUNK_TOTAL_NANOS, CHUNK_MAX_NANOS);

    pub(crate) struct Span(Option<(usize, Instant)>);

    pub(crate) fn begin(index: usize) -> Span {
        Span(ENABLED.with(|enabled| enabled.get().then(|| (index, Instant::now()))))
    }

    impl Drop for Span {
        fn drop(&mut self) {
            if let Some((index, started)) = self.0 {
                let elapsed = started.elapsed().as_nanos();
                NANOS.with(|nanos| {
                    let mut next = nanos.get();
                    next[index] += elapsed;
                    nanos.set(next);
                });
            }
        }
    }

    pub(crate) fn enabled() -> bool {
        ENABLED.with(Cell::get)
    }

    /// 协调器在 join 后汇总本拍块级记录：全部块计算时间合计与单拍最长块。
    pub(crate) fn note_chunk_batch(total_nanos: u128, max_nanos: u128) {
        if !enabled() {
            return;
        }
        CHUNK_TOTAL_NANOS.with(|total| total.set(total.get() + total_nanos));
        CHUNK_MAX_NANOS.with(|max| {
            if max_nanos > max.get() {
                max.set(max_nanos);
            }
        });
    }

    pub(crate) fn set_enabled(enabled: bool) {
        ENABLED.with(|cell| cell.set(enabled));
    }

    pub(crate) fn take() -> ([u128; STAGE_COUNT], u128, u128) {
        (
            NANOS.with(|nanos| nanos.take()),
            CHUNK_TOTAL_NANOS.with(|total| total.take()),
            CHUNK_MAX_NANOS.with(|max| max.take()),
        )
    }
}

/// 分块粒度倍数（cfg(test) 探针旋钮，默认 2）：块数 =
/// `dispatch_threads × 倍数`，与 `workload` 取较小者；语义中立。
#[cfg(test)]
pub(super) fn preview_chunk_multiplier() -> usize {
    PREVIEW_CHUNK_MULTIPLIER.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn set_preview_chunk_multiplier(multiplier: usize) {
    PREVIEW_CHUNK_MULTIPLIER.with(|cell| cell.set(multiplier.max(1)));
}

#[cfg(test)]
thread_local! {
    pub(super) static PREVIEW_CHUNK_MULTIPLIER: core::cell::Cell<usize> = const { core::cell::Cell::new(8) };
}

/// 测试专用：生产分发阈值为保守的 1_024；小场景测试经该守卫强制走真实
/// 分发（不改变语义，等价验收已有全套对拍）。
#[cfg(test)]
pub(super) fn preview_dispatch_forced() -> bool {
    PREVIEW_FORCE_DISPATCH.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) struct ForcePreviewDispatchGuard(bool);

#[cfg(test)]
impl Drop for ForcePreviewDispatchGuard {
    fn drop(&mut self) {
        PREVIEW_FORCE_DISPATCH.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P2 真实分发（工作集非空时），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_preview_dispatch() -> ForcePreviewDispatchGuard {
    ForcePreviewDispatchGuard(PREVIEW_FORCE_DISPATCH.with(|forced| forced.replace(true)))
}

#[cfg(test)]
thread_local! {
    pub(super) static PREVIEW_FORCE_DISPATCH: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    pub(super) static PREVIEW_FORCE_FUSE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: WAITING_RESERVATIONS_BEFORE_FAILURE, NON_ENTRY_GENERATION_VISITS, NON_ENTRY_DISCOVERY_VISITS, NON_ENTRY_PARALLEL_VISITS, WAITING_LOOKUP_VISITS, WAITING_WORK_COUNTS, PREVIEW_SLOT_RESERVE_FAILURE, PREVIEW_SLOT_GAP, PREVIEW_INPUT_RESERVE_FAILURE, PREVIEW_PATH_COUNTS, PREVIEW_CHUNK_MULTIPLIER, PREVIEW_FORCE_DISPATCH, PREVIEW_FORCE_FUSE);

#[cfg(test)]
pub(super) fn preview_dispatch_fuse_forced() -> bool {
    PREVIEW_FORCE_FUSE.with(core::cell::Cell::get)
}

#[cfg(not(test))]
pub(super) fn preview_dispatch_fuse_forced() -> bool {
    false
}

#[cfg(test)]
pub(crate) struct ForcePreviewFuseGuard(bool);

#[cfg(test)]
impl Drop for ForcePreviewFuseGuard {
    fn drop(&mut self) {
        PREVIEW_FORCE_FUSE.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P2 保持融合（即使 Pool 执行器与工作集在阈值
/// 之上；#706 增量 E 组合矩阵的融合侧入口，fuse 优先于 force）。
#[cfg(test)]
pub(crate) fn force_preview_fuse() -> ForcePreviewFuseGuard {
    ForcePreviewFuseGuard(PREVIEW_FORCE_FUSE.with(|forced| forced.replace(true)))
}

#[cfg(test)]
pub(super) fn preview_slot_reserve_injected_failure() -> bool {
    PREVIEW_SLOT_RESERVE_FAILURE.with(|failure| failure.get())
}

#[cfg(test)]
pub(super) fn preview_slot_gap_position() -> Option<usize> {
    PREVIEW_SLOT_GAP.with(|gap| gap.get())
}

#[cfg(test)]
pub(super) struct PreviewSlotReserveFailureGuard(bool);

#[cfg(test)]
impl Drop for PreviewSlotReserveFailureGuard {
    fn drop(&mut self) {
        PREVIEW_SLOT_RESERVE_FAILURE.with(|failure| failure.set(self.0));
    }
}

/// 测试专用：下一次分发暂存预留强制失败，验证可选工作区回退。
#[cfg(test)]
pub(super) fn fail_preview_slot_reserve() -> PreviewSlotReserveFailureGuard {
    PreviewSlotReserveFailureGuard(
        PREVIEW_SLOT_RESERVE_FAILURE.with(|failure| failure.replace(true)),
    )
}

#[cfg(test)]
pub(super) fn preview_input_reserve_injected_failure() -> bool {
    PREVIEW_INPUT_RESERVE_FAILURE.with(|failure| failure.get())
}

#[cfg(test)]
pub(super) struct PreviewInputReserveFailureGuard(bool);

#[cfg(test)]
impl Drop for PreviewInputReserveFailureGuard {
    fn drop(&mut self) {
        PREVIEW_INPUT_RESERVE_FAILURE.with(|failure| failure.set(self.0));
    }
}

/// 测试专用：下一次输入发现循环的 checked 预留强制失败，验证输入表
/// 冷态/增长预留失败回退融合。
#[cfg(test)]
pub(super) fn fail_preview_input_reserve() -> PreviewInputReserveFailureGuard {
    PreviewInputReserveFailureGuard(
        PREVIEW_INPUT_RESERVE_FAILURE.with(|failure| failure.replace(true)),
    )
}

#[cfg(test)]
pub(super) struct PreviewSlotGapGuard(Option<usize>);

#[cfg(test)]
impl Drop for PreviewSlotGapGuard {
    fn drop(&mut self) {
        PREVIEW_SLOT_GAP.with(|gap| gap.set(self.0));
    }
}

/// 测试专用：join 完成后把指定 Active 位置的槽位改写为 `Pending`，
/// 验证完成前沿不变量在首错之前的检出。
#[cfg(test)]
pub(super) fn drop_preview_slot_at(position: usize) -> PreviewSlotGapGuard {
    PreviewSlotGapGuard(PREVIEW_SLOT_GAP.with(|gap| gap.replace(Some(position))))
}
