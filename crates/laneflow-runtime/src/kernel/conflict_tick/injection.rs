#[cfg(test)]
use super::*;
/// P3 本阶段谁执行的计数证据（融合/分发/回退互斥）。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConflictPathCounts {
    pub(crate) dispatched: usize,
    pub(crate) fused: usize,
    pub(crate) slot_fallback: usize,
}

#[cfg(test)]
pub(crate) fn conflict_path_counts() -> ConflictPathCounts {
    CONFLICT_PATH_COUNTS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn count_conflict_path(update: impl FnOnce(&mut ConflictPathCounts)) {
    CONFLICT_PATH_COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

#[cfg(test)]
thread_local! {
    pub(super) static CONFLICT_PATH_COUNTS: std::cell::Cell<ConflictPathCounts> = const { std::cell::Cell::new(ConflictPathCounts { dispatched: 0, fused: 0, slot_fallback: 0 }) };
    pub(super) static CONFLICT_FULL_SCAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static CONFLICT_FORCE_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 组合矩阵融合侧入口：强制 P3 保持融合（fuse 优先于 force）。
    pub(super) static CONFLICT_FORCE_FUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static CONFLICT_SLOT_GAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(super) static CONFLICT_WORK_DIAGNOSTICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static LAST_CONFLICT_DISPATCH_STATS: std::cell::Cell<Option<crate::kernel::execution::DispatchStats>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn conflict_dispatch_forced() -> bool {
    CONFLICT_FORCE_DISPATCH.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn conflict_dispatch_fuse_forced() -> bool {
    CONFLICT_FORCE_FUSE.with(std::cell::Cell::get)
}

#[cfg(not(test))]
pub(super) fn conflict_dispatch_fuse_forced() -> bool {
    false
}

#[cfg(test)]
pub(crate) struct ForceConflictFuseGuard(bool);

#[cfg(test)]
impl Drop for ForceConflictFuseGuard {
    fn drop(&mut self) {
        CONFLICT_FORCE_FUSE.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P3 保持融合（#706 增量 E 组合矩阵融合侧入口，
/// fuse 优先于 force），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_conflict_fuse() -> ForceConflictFuseGuard {
    ForceConflictFuseGuard(CONFLICT_FORCE_FUSE.with(|forced| forced.replace(true)))
}

/// 测试 oracle：禁用可达性排除，完整求值以检验筛选等价和底层槽位协议。
#[cfg(test)]
pub(crate) struct FullConflictScanGuard(bool);
#[cfg(test)]
impl Drop for FullConflictScanGuard {
    fn drop(&mut self) {
        CONFLICT_FULL_SCAN.with(|flag| flag.set(self.0));
    }
}
#[cfg(test)]
pub(super) fn full_conflict_scan() -> FullConflictScanGuard {
    FullConflictScanGuard(CONFLICT_FULL_SCAN.with(|flag| flag.replace(true)))
}

/// 当前线程是否开着完整求值 oracle。
#[cfg(test)]
pub(crate) fn full_conflict_scan_enabled() -> bool {
    CONFLICT_FULL_SCAN.with(std::cell::Cell::get)
}

/// 拍内清醒线程继承协调线程的 oracle 开关，退出时恢复原值；否则同一拍的
/// 预览可达性会随领到块的线程不同而不同。
#[cfg(test)]
pub(crate) fn inherit_full_conflict_scan(enabled: bool) -> FullConflictScanGuard {
    FullConflictScanGuard(CONFLICT_FULL_SCAN.with(|flag| flag.replace(enabled)))
}

#[cfg(test)]
pub(crate) struct ForceConflictDispatchGuard(bool);

#[cfg(test)]
impl Drop for ForceConflictDispatchGuard {
    fn drop(&mut self) {
        CONFLICT_FORCE_DISPATCH.with(|forced| forced.set(self.0));
    }
}

/// 测试专用：本拍起强制 P3 真实分发（工作集非空时），返回复位守卫。
#[cfg(test)]
pub(crate) fn force_conflict_dispatch() -> ForceConflictDispatchGuard {
    ForceConflictDispatchGuard(CONFLICT_FORCE_DISPATCH.with(|forced| forced.replace(true)))
}

/// 测试专用：最近一次 P3 分发的调度统计（按阶段独立）。
#[cfg(test)]
pub(crate) fn last_conflict_dispatch_stats() -> Option<crate::kernel::execution::DispatchStats> {
    LAST_CONFLICT_DISPATCH_STATS.with(std::cell::Cell::get)
}

/// 测试专用：P3 工作计数诊断开关（计数对拍测试开启；分配证据类关闭）。
#[cfg(test)]
pub(crate) struct ConflictDiagnosticsGuard(bool);

#[cfg(test)]
impl Drop for ConflictDiagnosticsGuard {
    fn drop(&mut self) {
        CONFLICT_WORK_DIAGNOSTICS.with(|flag| flag.set(self.0));
    }
}

#[cfg(test)]
pub(crate) fn enable_conflict_diagnostics() -> ConflictDiagnosticsGuard {
    ConflictDiagnosticsGuard(CONFLICT_WORK_DIAGNOSTICS.with(|flag| flag.replace(true)))
}

/// 线程本地 ConflictWorkCounts 快照；P3 分发 join 后按块级记录汇总回
/// 协调器线程（与 P5 的 MotionTlsSnapshot 同机制）。
#[cfg(test)]
pub(super) type ConflictTlsSnapshot = crate::kernel::conflict::ConflictWorkCounts;

#[cfg(test)]
pub(super) fn conflict_tls_snapshot() -> ConflictTlsSnapshot {
    crate::kernel::conflict::conflict_work_counts()
}

/// 块级诊断记录：一个执行块的 ConflictWorkCounts 增量（任务写本块独占
/// 槽，join 后由协调器汇总进线程本地计数器）。
#[cfg(test)]
#[derive(Default)]
pub(super) struct ConflictWorkChunkRecord {
    pub(super) delta: std::sync::Mutex<crate::kernel::conflict::ConflictWorkCounts>,
}

#[cfg(test)]
impl ConflictWorkChunkRecord {
    pub(super) fn store_deltas(&self, before: ConflictTlsSnapshot) {
        let after = conflict_tls_snapshot();
        *self.delta.lock().expect("conflict chunk record delta") = after.wrapping_sub(before);
    }
}

/// 汇总：协调器线程计数器 = 分发前基线 + 全部块增量（调用线程自己的块
/// 增量经记录回灌，不重复计）。
#[cfg(test)]
pub(super) fn aggregate_conflict_tls(
    baseline: ConflictTlsSnapshot,
    records: &[ConflictWorkChunkRecord],
) {
    let mut sum = baseline;
    for record in records {
        sum = sum.wrapping_add(*record.delta.lock().expect("conflict chunk record delta"));
    }
    crate::kernel::conflict::set_conflict_work_counts(sum);
}

/// R4 预留探针：记录 F 位逻辑检查点是否到达、真实需求与余量、注入是否
/// 因「真实必要增长」触发。后续点位因更早失败不可达时，探针停留在更早
/// 点位（last-write-wins）。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConflictReserveSite {
    CellWork,
    CandidateCells,
    DownstreamWork,
    DownstreamPool,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConflictReserveProbe {
    pub(crate) site: ConflictReserveSite,
    pub(crate) required: usize,
    /// 记录时的余量与容量（诊断留档；当前断言只读 required/injected）。
    #[expect(dead_code)]
    pub(crate) len: usize,
    #[expect(dead_code)]
    pub(crate) capacity: usize,
    pub(crate) injected: bool,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ConflictProbeLog {
    /// 最近一次访问（last-write-wins）。
    pub(crate) last: Option<ConflictReserveProbe>,
    /// 自上次清空以来各点位的访问次数（W4：「更早失败使后续不可达」
    /// 按命中数为零断言，「本次确实访问/未触发注入」按 last + hits 双重断言）。
    pub(crate) hits: [u64; 4],
    /// 自上次清空以来注入真实触发的累计次数（「余量足够+已启用不得
    /// 制造错误」按全程 fired==0 断言，与 F 位到达频率解耦）。
    pub(crate) fired: u64,
}

#[cfg(test)]
thread_local! {
    pub(super) static CONFLICT_RESERVE_PROBE: std::cell::Cell<ConflictProbeLog> =
        const { std::cell::Cell::new(ConflictProbeLog {
            last: None,
            hits: [0; 4],
            fired: 0,
        }) };
}
#[cfg(test)]
use super::gate_batch::GATE_GROWTH;
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: CONFLICT_PATH_COUNTS, CONFLICT_FULL_SCAN, CONFLICT_FORCE_DISPATCH, CONFLICT_FORCE_FUSE, CONFLICT_SLOT_GAP, CONFLICT_WORK_DIAGNOSTICS, LAST_CONFLICT_DISPATCH_STATS, CONFLICT_RESERVE_PROBE, GATE_GROWTH);

/// 记录一次 F 位检查点访问；当且仅当真实必要增长且注入已启用时返回
/// true（调用方映射 ConflictScratchAllocFailed）。
#[cfg(test)]
pub(super) fn conflict_reserve_probe(
    site: ConflictReserveSite,
    additional: usize,
    len: usize,
    capacity: usize,
    injected: bool,
) -> bool {
    let growth_needed = additional > capacity.saturating_sub(len);
    CONFLICT_RESERVE_PROBE.with(|probe| {
        let mut log = probe.get();
        log.last = Some(ConflictReserveProbe {
            site,
            required: additional,
            len,
            capacity,
            injected: injected && growth_needed,
        });
        log.hits[match site {
            ConflictReserveSite::CellWork => 0,
            ConflictReserveSite::CandidateCells => 1,
            ConflictReserveSite::DownstreamWork => 2,
            ConflictReserveSite::DownstreamPool => 3,
        }] += 1;
        if growth_needed && injected {
            log.fired += 1;
        }
        probe.set(log);
    });
    growth_needed && injected
}

/// 测试专用：读取探针日志（last + 各点位命中数）。
#[cfg(test)]
pub(crate) fn conflict_reserve_probe_log() -> ConflictProbeLog {
    CONFLICT_RESERVE_PROBE.with(std::cell::Cell::get)
}

/// 测试专用：清空探针日志（每个 case 测前调用，避免读到旧记录）。
#[cfg(test)]
pub(crate) fn reset_conflict_reserve_probe_log() {
    CONFLICT_RESERVE_PROBE.with(|probe| {
        probe.set(ConflictProbeLog {
            last: None,
            hits: [0; 4],
            fired: 0,
        });
    });
}

#[cfg(test)]
pub(super) fn swap_conflict_world(
    flag: &'static std::sync::atomic::AtomicU64,
    world_id: WorldId,
) -> ConflictBoolGuard {
    ConflictBoolGuard(
        flag,
        flag.swap(world_id.get(), std::sync::atomic::Ordering::SeqCst),
    )
}

#[cfg(test)]
pub(crate) struct ConflictBoolGuard(&'static std::sync::atomic::AtomicU64, u64);

#[cfg(test)]
impl Drop for ConflictBoolGuard {
    fn drop(&mut self) {
        self.0.store(self.1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) struct ConflictNonfiniteGuard(u64, u64);

#[cfg(test)]
impl Drop for ConflictNonfiniteGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        conflict_injection::NONFINITE_WORLD.store(self.0, Ordering::SeqCst);
        conflict_injection::NONFINITE_POSITIONS.store(self.1, Ordering::SeqCst);
    }
}

/// 测试专用：按发现序位启用 P3 逐车 NonFiniteMotion 注入（horizon/预览
/// 重算同原语位）。
#[cfg(test)]
pub(crate) fn inject_conflict_nonfinite(
    world_id: WorldId,
    positions: &[usize],
) -> ConflictNonfiniteGuard {
    use std::sync::atomic::Ordering;
    ConflictNonfiniteGuard(
        conflict_injection::NONFINITE_WORLD.swap(world_id.get(), Ordering::SeqCst),
        conflict_injection::NONFINITE_POSITIONS.swap(
            conflict_injection::position_mask(positions),
            Ordering::SeqCst,
        ),
    )
}

#[cfg(test)]
pub(crate) struct ConflictInvariantGuard(u64, u64);

#[cfg(test)]
impl Drop for ConflictInvariantGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        conflict_injection::INVARIANT_DOWNSTREAM_WORLD.store(self.0, Ordering::SeqCst);
        conflict_injection::INVARIANT_DOWNSTREAM_POSITIONS.store(self.1, Ordering::SeqCst);
    }
}

/// 测试专用：按发现序位启用「同车更晚 downstream 检查 ConflictInvariantViolation」
/// 注入（D4 核心反例的下游侧）。
#[cfg(test)]
pub(crate) fn inject_conflict_invariant_downstream(
    world_id: WorldId,
    positions: &[usize],
) -> ConflictInvariantGuard {
    use std::sync::atomic::Ordering;
    ConflictInvariantGuard(
        conflict_injection::INVARIANT_DOWNSTREAM_WORLD.swap(world_id.get(), Ordering::SeqCst),
        conflict_injection::INVARIANT_DOWNSTREAM_POSITIONS.swap(
            conflict_injection::position_mask(positions),
            Ordering::SeqCst,
        ),
    )
}

/// 测试专用：令目标世界下一次 cell 工作区真实预留（F1 位）强制失败（#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_conflict_cell_work_reserve(world_id: WorldId) -> ConflictBoolGuard {
    swap_conflict_world(
        &conflict_injection::CELL_WORK_RESERVE_FAILURE_WORLD,
        world_id,
    )
}

/// 测试专用：令目标世界下一次 candidate_cells 真实预留（F2 位）强制失败（#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_conflict_cells_reserve(world_id: WorldId) -> ConflictBoolGuard {
    swap_conflict_world(&conflict_injection::CELLS_RESERVE_FAILURE_WORLD, world_id)
}

/// 测试专用：令目标世界下一次 downstream 工作区真实预留（F4 位）强制失败（#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_conflict_downstream_work_reserve(world_id: WorldId) -> ConflictBoolGuard {
    swap_conflict_world(
        &conflict_injection::DOWNSTREAM_WORK_RESERVE_FAILURE_WORLD,
        world_id,
    )
}

/// 测试专用：令目标世界下一次 candidate_downstream 真实预留（F3b 位）强制失败（#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_conflict_downstream_pool_reserve(world_id: WorldId) -> ConflictBoolGuard {
    swap_conflict_world(
        &conflict_injection::DOWNSTREAM_POOL_RESERVE_FAILURE_WORLD,
        world_id,
    )
}

/// 测试专用：令目标世界下一次 P3 输入表预留强制失败（冷态回退，#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_conflict_input_reserve(world_id: WorldId) -> ConflictBoolGuard {
    swap_conflict_world(&conflict_injection::INPUT_RESERVE_FAILURE_WORLD, world_id)
}

/// 测试专用：令目标世界下一次 P3 槽位预留强制失败（热态回退，#792 按目标世界隔离）。
#[cfg(test)]
pub(crate) fn fail_conflict_slot_reserve(world_id: WorldId) -> ConflictBoolGuard {
    swap_conflict_world(&conflict_injection::SLOT_RESERVE_FAILURE_WORLD, world_id)
}

#[cfg(test)]
pub(crate) struct ConflictSlotGapGuard(Option<usize>);

#[cfg(test)]
impl Drop for ConflictSlotGapGuard {
    fn drop(&mut self) {
        CONFLICT_SLOT_GAP.with(|gap| gap.set(self.0));
    }
}

/// 测试专用：join 后把指定发现序位的槽位改写为 `Pending`（完成前沿检出）。
#[cfg(test)]
pub(crate) fn drop_conflict_slot_at(position: usize) -> ConflictSlotGapGuard {
    ConflictSlotGapGuard(CONFLICT_SLOT_GAP.with(|gap| gap.replace(Some(position))))
}

/// P3 任务侧注入（进程级原子量，按世界身份 + 发现序位启用；与 P2/P5
/// 注入面相互独立）。
#[cfg(test)]
pub(super) mod conflict_injection {
    use crate::WorldId;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(in crate::kernel::conflict_tick) const DISABLED_WORLD: u64 = u64::MAX;

    pub(in crate::kernel::conflict_tick) static NONFINITE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static NONFINITE_POSITIONS: AtomicU64 = AtomicU64::new(0);
    pub(in crate::kernel::conflict_tick) static INVARIANT_DOWNSTREAM_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static INVARIANT_DOWNSTREAM_POSITIONS: AtomicU64 =
        AtomicU64::new(0);
    pub(in crate::kernel::conflict_tick) static CELLS_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static CELL_WORK_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static DOWNSTREAM_WORK_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static DOWNSTREAM_POOL_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static INPUT_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);
    pub(in crate::kernel::conflict_tick) static SLOT_RESERVE_FAILURE_WORLD: AtomicU64 =
        AtomicU64::new(DISABLED_WORLD);

    pub(in crate::kernel::conflict_tick) fn position_mask(positions: &[usize]) -> u64 {
        positions.iter().fold(0_u64, |mask, position| {
            assert!(
                *position < u64::BITS as usize,
                "conflict injection position fits mask"
            );
            mask | (1_u64 << position)
        })
    }

    pub(in crate::kernel::conflict_tick) fn nonfinite_injected(
        world_id: WorldId,
        position: usize,
    ) -> bool {
        NONFINITE_WORLD.load(Ordering::SeqCst) == world_id.get()
            && position < u64::BITS as usize
            && NONFINITE_POSITIONS.load(Ordering::SeqCst) & (1_u64 << position) != 0
    }

    pub(in crate::kernel::conflict_tick) fn invariant_downstream_injected(
        world_id: WorldId,
        position: usize,
    ) -> bool {
        INVARIANT_DOWNSTREAM_WORLD.load(Ordering::SeqCst) == world_id.get()
            && position < u64::BITS as usize
            && INVARIANT_DOWNSTREAM_POSITIONS.load(Ordering::SeqCst) & (1_u64 << position) != 0
    }

    pub(in crate::kernel::conflict_tick) fn input_reserve_injected(world_id: WorldId) -> bool {
        INPUT_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(in crate::kernel::conflict_tick) fn slot_reserve_injected(world_id: WorldId) -> bool {
        SLOT_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(in crate::kernel::conflict_tick) fn cell_work_reserve_injected(world_id: WorldId) -> bool {
        CELL_WORK_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(in crate::kernel::conflict_tick) fn cells_reserve_injected(world_id: WorldId) -> bool {
        CELLS_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(in crate::kernel::conflict_tick) fn downstream_work_reserve_injected(
        world_id: WorldId,
    ) -> bool {
        DOWNSTREAM_WORK_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }

    pub(in crate::kernel::conflict_tick) fn downstream_pool_reserve_injected(
        world_id: WorldId,
    ) -> bool {
        DOWNSTREAM_POOL_RESERVE_FAILURE_WORLD.load(Ordering::SeqCst) == world_id.get()
    }
}
