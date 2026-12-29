#[cfg(test)]
use super::*;
#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::kernel) enum StepFailpoint {
    AfterGrants,
    AfterTransitions,
    AllocationAfterGrants,
    InvalidWaitingStop(usize),
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BarrierQueryCounts {
    pub(crate) conflict_scans: u32,
    pub(crate) waiting_entry_scans: u32,
    pub(crate) signal_gates: u32,
    pub(crate) hard_room_permissions: u32,
}

#[cfg(test)]
std::thread_local! {
    pub(in crate::kernel) static STEP_FAILPOINT: std::cell::Cell<Option<StepFailpoint>> = const { std::cell::Cell::new(None) };
    pub(super) static MOTION_CACHE_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    pub(super) static HORIZON_CALCULATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static MOTION_CALCULATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static MOTION_CACHE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static MOTION_CACHE_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static BARRIER_QUERIES: std::cell::Cell<BarrierQueryCounts> = const {
        std::cell::Cell::new(BarrierQueryCounts {
            conflict_scans: 0,
            waiting_entry_scans: 0,
            signal_gates: 0,
            hard_room_permissions: 0,
        })
    };
}

#[cfg(test)]
pub(crate) fn reset_barrier_query_counts() {
    BARRIER_QUERIES.with(|counts| counts.set(BarrierQueryCounts::default()));
}

#[cfg(test)]
pub(crate) fn barrier_query_counts() -> BarrierQueryCounts {
    BARRIER_QUERIES.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn note_barrier_query(update: impl FnOnce(&mut BarrierQueryCounts)) {
    BARRIER_QUERIES.with(|counts| {
        let mut current = counts.get();
        update(&mut current);
        counts.set(current);
    });
}

#[cfg(test)]
pub(crate) fn motion_cache_limit() -> usize {
    MOTION_CACHE_LIMIT.get()
}

/// 测试专用：MotionPreview 缓存复用/重算计数；机制测量探针读取，不改变语义。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MotionCacheUse {
    pub(crate) hits: usize,
    pub(crate) misses: usize,
}

#[cfg(test)]
pub(crate) fn motion_cache_use() -> MotionCacheUse {
    MotionCacheUse {
        hits: MOTION_CACHE_HITS.with(std::cell::Cell::get),
        misses: MOTION_CACHE_MISSES.with(std::cell::Cell::get),
    }
}

#[cfg(test)]
pub(super) fn note_motion_cache_use(hit: bool) {
    if hit {
        MOTION_CACHE_HITS.with(|value| value.set(value.get() + 1));
    } else {
        MOTION_CACHE_MISSES.with(|value| value.set(value.get() + 1));
    }
}

// W5-B：P7（commit）分配窗口的 cfg(test) 诊断挂点。生产调用链与签名
// 不变；发布构建零开销零语义变化。Drop 守卫保证单出口正确计量；
// 计数器的读取/存储无堆分配（TLS Cell + 全局计数器读），测试代码的
// 断言与输出全部在窗口外执行。
#[cfg(test)]
thread_local! {
    pub(super) static COMMIT_ALLOC_WINDOW: core::cell::Cell<Option<(u64, u64)>> =
        const { core::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) struct CommitAllocWindowGuard {
    pub(super) allocations: u64,
    pub(super) reallocations: u64,
}

#[cfg(test)]
impl Drop for CommitAllocWindowGuard {
    fn drop(&mut self) {
        let stats = stats_alloc::INSTRUMENTED_SYSTEM.stats();
        COMMIT_ALLOC_WINDOW.with(|window| {
            window.set(Some((
                stats
                    .allocations
                    .try_into()
                    .unwrap_or(u64::MAX)
                    .wrapping_sub(self.allocations),
                stats
                    .reallocations
                    .try_into()
                    .unwrap_or(u64::MAX)
                    .wrapping_sub(self.reallocations),
            )));
        });
    }
}

/// 测试专用：读取最近一次 commit 的（allocations, reallocations）窗口。
#[cfg(test)]
pub(crate) fn last_commit_alloc_window() -> Option<(u64, u64)> {
    COMMIT_ALLOC_WINDOW.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn begin_commit_alloc_window() -> CommitAllocWindowGuard {
    let stats = stats_alloc::INSTRUMENTED_SYSTEM.stats();
    CommitAllocWindowGuard {
        allocations: stats.allocations.try_into().unwrap_or(u64::MAX),
        reallocations: stats.reallocations.try_into().unwrap_or(u64::MAX),
    }
}

/// 测试专用：P5 本阶段谁执行的计数证据（与 P2 的 WaitingPreviewPathCounts
/// 相互独立，按阶段自己的口径断言；融合/分发/回退互斥）。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MotionPathCounts {
    pub(crate) dispatched: usize,
    pub(crate) fused: usize,
    pub(crate) slot_fallback: usize,
}

#[cfg(test)]
pub(crate) fn motion_path_counts() -> MotionPathCounts {
    MOTION_PATH_COUNTS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn count_motion_path(update: impl FnOnce(&mut MotionPathCounts)) {
    MOTION_PATH_COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

#[cfg(test)]
thread_local! {
    pub(super) static MOTION_PATH_COUNTS: std::cell::Cell<MotionPathCounts> = const { std::cell::Cell::new(MotionPathCounts { dispatched: 0, fused: 0, slot_fallback: 0 }) };
    pub(super) static BEFORE_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> = const { std::cell::RefCell::new(None) };
    /// 生产分发阈值为保守 1_024；小场景测试经该守卫强制 P5 真实分发。
    pub(super) static MOTION_FORCE_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 组合矩阵融合侧入口：强制 P5 保持融合（fuse 优先于 force）。
    pub(super) static MOTION_FORCE_FUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// join 完成后把槽位改写为缺失的注入位置（完成前沿检出测试）。
    pub(super) static MOTION_SLOT_GAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// 块级计数诊断开关：开启时分发路径按块记录并汇总四计数；
    /// 关闭时热态分发无 LaneFlow 自有分配（分配证据预算口径）。
    pub(super) static MOTION_DIAGNOSTICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static LAST_MOTION_DISPATCH_STATS: std::cell::Cell<Option<crate::kernel::execution::DispatchStats>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: STEP_FAILPOINT, MOTION_CACHE_LIMIT, HORIZON_CALCULATIONS, MOTION_CALCULATIONS, MOTION_CACHE_HITS, MOTION_CACHE_MISSES, BARRIER_QUERIES, COMMIT_ALLOC_WINDOW, MOTION_PATH_COUNTS, MOTION_FORCE_DISPATCH, MOTION_FORCE_FUSE, MOTION_SLOT_GAP, MOTION_DIAGNOSTICS, LAST_MOTION_DISPATCH_STATS, BEFORE_COMMIT);

/// #963：只在成功准备一拍后暂停一次；生产构建没有同步点或调用方停止协议。
#[cfg(test)]
pub(crate) fn before_next_commit(callback: impl FnOnce() + Send + 'static) {
    BEFORE_COMMIT.with(|slot| {
        assert!(slot.borrow_mut().replace(Box::new(callback)).is_none());
    });
}

#[cfg(test)]
pub(super) fn motion_dispatch_forced() -> bool {
    MOTION_FORCE_DISPATCH.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn motion_dispatch_fuse_forced() -> bool {
    MOTION_FORCE_FUSE.with(std::cell::Cell::get)
}

#[cfg(not(test))]
pub(super) fn motion_dispatch_fuse_forced() -> bool {
    false
}

#[cfg(test)]
pub(crate) struct ForceMotionFuseGuard(bool);

#[cfg(test)]
impl Drop for ForceMotionFuseGuard {
    fn drop(&mut self) {
        MOTION_FORCE_FUSE.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P5 保持融合（#706 增量 E 组合矩阵融合侧入口，
/// fuse 优先于 force），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_motion_fuse() -> ForceMotionFuseGuard {
    ForceMotionFuseGuard(MOTION_FORCE_FUSE.with(|forced| forced.replace(true)))
}

#[cfg(test)]
pub(crate) struct ForceMotionDispatchGuard(bool);

#[cfg(test)]
impl Drop for ForceMotionDispatchGuard {
    fn drop(&mut self) {
        MOTION_FORCE_DISPATCH.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P5 真实分发（工作集非空时），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_motion_dispatch() -> ForceMotionDispatchGuard {
    ForceMotionDispatchGuard(MOTION_FORCE_DISPATCH.with(|forced| forced.replace(true)))
}

/// 测试专用：最近一次 P5 分发的调度统计（与 P2 的统计槽位按阶段分离）。
#[cfg(test)]
pub(crate) fn last_motion_dispatch_stats() -> Option<crate::kernel::execution::DispatchStats> {
    LAST_MOTION_DISPATCH_STATS.with(std::cell::Cell::get)
}

/// 块级计数诊断开关的复位守卫。
#[cfg(test)]
pub(crate) struct MotionDiagnosticsGuard(bool);

#[cfg(test)]
impl Drop for MotionDiagnosticsGuard {
    fn drop(&mut self) {
        MOTION_DIAGNOSTICS.with(|flag| flag.set(self.0));
    }
}

/// 测试专用：开启 P5 分发路径的块级计数诊断（计数对拍类测试使用；
/// 分配证据测试保持关闭以守住零 LaneFlow 自有分配预算）。
#[cfg(test)]
pub(crate) fn enable_motion_diagnostics() -> MotionDiagnosticsGuard {
    MotionDiagnosticsGuard(MOTION_DIAGNOSTICS.with(|flag| flag.replace(true)))
}

/// 测试专用：horizon/运动内核重算计数（分发路径经块级记录汇总后的总值）。
#[cfg(test)]
pub(crate) fn motion_diagnostic_counts() -> (usize, usize) {
    (
        HORIZON_CALCULATIONS.with(std::cell::Cell::get),
        MOTION_CALCULATIONS.with(std::cell::Cell::get),
    )
}

/// 线程本地四计数快照；分发 join 后按块级记录汇总回协调器线程。
#[cfg(test)]
#[derive(Clone, Copy, Default)]
pub(super) struct MotionTlsSnapshot {
    horizon: usize,
    pub(super) motion: usize,
    hits: usize,
    misses: usize,
}

#[cfg(test)]
pub(super) fn motion_tls_snapshot() -> MotionTlsSnapshot {
    MotionTlsSnapshot {
        horizon: HORIZON_CALCULATIONS.with(std::cell::Cell::get),
        motion: MOTION_CALCULATIONS.with(std::cell::Cell::get),
        hits: MOTION_CACHE_HITS.with(std::cell::Cell::get),
        misses: MOTION_CACHE_MISSES.with(std::cell::Cell::get),
    }
}

/// 块级诊断记录：一个执行块的四计数增量（任务写本块独占槽，join 后
/// 由协调器汇总进线程本地计数器，使分发路径读到的总值与融合一致）。
#[cfg(test)]
#[derive(Default)]
pub(super) struct MotionWorkChunkRecord {
    horizon: std::sync::atomic::AtomicU64,
    pub(super) motion: std::sync::atomic::AtomicU64,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
impl MotionWorkChunkRecord {
    pub(super) fn store_deltas(&self, before: MotionTlsSnapshot) {
        use std::sync::atomic::Ordering;
        let after = motion_tls_snapshot();
        self.horizon.store(
            after.horizon.wrapping_sub(before.horizon) as u64,
            Ordering::Relaxed,
        );
        self.motion.store(
            after.motion.wrapping_sub(before.motion) as u64,
            Ordering::Relaxed,
        );
        self.hits.store(
            after.hits.wrapping_sub(before.hits) as u64,
            Ordering::Relaxed,
        );
        self.misses.store(
            after.misses.wrapping_sub(before.misses) as u64,
            Ordering::Relaxed,
        );
    }
}

/// 汇总：协调器线程计数器 = 分发前基线 + 全部块增量（调用线程自己的块
/// 增量经记录回灌，不重复计）。
#[cfg(test)]
pub(super) fn aggregate_motion_tls(baseline: MotionTlsSnapshot, records: &[MotionWorkChunkRecord]) {
    use std::sync::atomic::Ordering;
    let mut sums = MotionTlsSnapshot::default();
    for record in records {
        sums.horizon += record.horizon.load(Ordering::Relaxed) as usize;
        sums.motion += record.motion.load(Ordering::Relaxed) as usize;
        sums.hits += record.hits.load(Ordering::Relaxed) as usize;
        sums.misses += record.misses.load(Ordering::Relaxed) as usize;
    }
    HORIZON_CALCULATIONS.with(|v| v.set(baseline.horizon + sums.horizon));
    MOTION_CALCULATIONS.with(|v| v.set(baseline.motion + sums.motion));
    MOTION_CACHE_HITS.with(|v| v.set(baseline.hits + sums.hits));
    MOTION_CACHE_MISSES.with(|v| v.set(baseline.misses + sums.misses));
}

/// 只恢复 NonFinite 两个字段的复位守卫：与到达/预留类注入可任意组合
///（全量快照恢复会被后创建的兄弟注入覆盖）。
#[cfg(test)]
pub(crate) struct MotionNonfiniteGuard(u64, u64);

#[cfg(test)]
impl Drop for MotionNonfiniteGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        motion_injection::NONFINITE_WORLD.store(self.0, Ordering::SeqCst);
        motion_injection::NONFINITE_POSITIONS.store(self.1, Ordering::SeqCst);
    }
}

/// 测试专用：按 Active 紧凑位置启用 P5 逐车 NonFiniteMotion 注入。
#[cfg(test)]
pub(crate) fn inject_motion_nonfinite(
    world_id: crate::WorldId,
    positions: &[usize],
) -> MotionNonfiniteGuard {
    use std::sync::atomic::Ordering;
    MotionNonfiniteGuard(
        motion_injection::NONFINITE_WORLD.swap(world_id.get(), Ordering::SeqCst),
        motion_injection::NONFINITE_POSITIONS
            .swap(motion_injection::position_mask(positions), Ordering::SeqCst),
    )
}

/// 目标世界注入原子量的复位守卫。
#[cfg(test)]
pub(crate) struct MotionBoolGuard(&'static std::sync::atomic::AtomicU64, u64);

#[cfg(test)]
impl Drop for MotionBoolGuard {
    fn drop(&mut self) {
        self.0.store(self.1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(super) fn swap_motion_world(
    flag: &'static std::sync::atomic::AtomicU64,
    world_id: crate::WorldId,
) -> MotionBoolGuard {
    MotionBoolGuard(
        flag,
        flag.swap(world_id.get(), std::sync::atomic::Ordering::SeqCst),
    )
}

/// 测试专用：令目标世界下一次到达观察真实预留强制失败（#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_motion_arrival_reserve(world_id: crate::WorldId) -> MotionBoolGuard {
    swap_motion_world(&motion_injection::ARRIVAL_RESERVE_FAILURE_WORLD, world_id)
}

/// 测试专用：令目标世界下一次结果槽位预留强制失败（冷态/增长回退测试，#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_motion_slot_reserve(world_id: crate::WorldId) -> MotionBoolGuard {
    swap_motion_world(&motion_injection::SLOT_RESERVE_FAILURE_WORLD, world_id)
}

#[cfg(test)]
pub(crate) struct MotionSlotGapGuard(Option<usize>);

#[cfg(test)]
impl Drop for MotionSlotGapGuard {
    fn drop(&mut self) {
        MOTION_SLOT_GAP.with(|gap| gap.set(self.0));
    }
}

/// 测试专用：join 完成后把指定 Active 位置的槽位改写为 `Pending`，
/// 验证完成前沿不变量在首错之前的检出。
#[cfg(test)]
pub(crate) fn drop_motion_slot_at(position: usize) -> MotionSlotGapGuard {
    MotionSlotGapGuard(MOTION_SLOT_GAP.with(|gap| gap.replace(Some(position))))
}

#[cfg(test)]
pub(super) fn injected_step_failure(point: StepFailpoint) -> Result<(), StepError> {
    STEP_FAILPOINT.with(|failpoint| {
        if point == StepFailpoint::AfterGrants
            && failpoint.get() == Some(StepFailpoint::AllocationAfterGrants)
        {
            failpoint.set(None);
            crate::kernel::conflict::set_allocation_failpoint(Some(0));
            return Ok(());
        }
        if failpoint.get() == Some(point) {
            failpoint.set(None);
            Err(StepError::ParkingObservationAllocFailed)
        } else {
            Ok(())
        }
    })
}

/// P5 任务侧错误/失败注入（进程级原子量，按世界身份 + Active 紧凑位置
/// 启用；与 P2 的 preview_injection 相互独立，P2 融合首遍不会消费）。
#[cfg(test)]
pub(super) mod motion_injection {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(in crate::kernel::tick) const DISABLED_WORLD: u64 = u64::MAX;

    pub(in crate::kernel::tick) static NONFINITE_WORLD: AtomicU64 = AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::tick) static NONFINITE_POSITIONS: AtomicU64 = AtomicU64::new(0);
    pub(in crate::kernel::tick) static ARRIVAL_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::tick) static SLOT_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);

    pub(in crate::kernel::tick) fn position_mask(positions: &[usize]) -> u64 {
        positions.iter().fold(0_u64, |mask, position| {
            assert!(
                *position < u64::BITS as usize,
                "motion injection position fits mask"
            );
            mask | (1_u64 << position)
        })
    }

    pub(in crate::kernel::tick) fn nonfinite_injected(
        world_id: crate::WorldId,
        active_position: usize,
    ) -> bool {
        NONFINITE_WORLD.load(Ordering::SeqCst) == world_id.get()
            && active_position < u64::BITS as usize
            && NONFINITE_POSITIONS.load(Ordering::SeqCst) & (1_u64 << active_position) != 0
    }

    pub(in crate::kernel::tick) fn arrival_reserve_injected(world_id: crate::WorldId) -> bool {
        ARRIVAL_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(in crate::kernel::tick) fn slot_reserve_injected(world_id: crate::WorldId) -> bool {
        SLOT_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }
}
