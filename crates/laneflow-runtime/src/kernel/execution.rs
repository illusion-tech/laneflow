//! 世界独占的持久资源；作用域之外没有交通状态借用。

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;

use laneflow_static_network::SharedNetworkRevision;

use super::state::WorldState;
use crate::{ExecutionConfig, ExecutionInitError, ExecutionPlanError, WorldGeneration};

const WORKER_STACK_BYTES: usize = 2 * 1_024 * 1_024;

#[cfg(test)]
#[path = "tests/execution_memory.rs"]
mod memory_tests;

/// 持有根对象的实际内存身份，不能只凭相同 NetworkRevisionId 复用。
pub(crate) struct ExecutionPlan {
    root: Arc<SharedNetworkRevision>,
    generation: WorldGeneration,
    ranges: Vec<Range<usize>>,
}

impl ExecutionPlan {
    pub(crate) fn prepare(
        state: &WorldState,
        config: ExecutionConfig,
        generation: WorldGeneration,
    ) -> Result<Self, ExecutionPlanError> {
        Self::prepare_for_root(
            &state.binding.revision,
            state.derived.active_order.len(),
            config,
            generation,
        )
    }

    pub(crate) fn prepare_for_root(
        root: &Arc<SharedNetworkRevision>,
        work_count: usize,
        config: ExecutionConfig,
        generation: WorldGeneration,
    ) -> Result<Self, ExecutionPlanError> {
        let count = usize::try_from(config.worker_count().get())
            .map_err(|_| ExecutionPlanError::SizeOverflow)?;
        count
            .checked_mul(size_of::<Range<usize>>())
            .filter(|bytes| *bytes <= isize::MAX as usize)
            .ok_or(ExecutionPlanError::SizeOverflow)?;
        #[cfg(test)]
        if PLAN_FAILURE.with(|fail| fail.get()) {
            return Err(ExecutionPlanError::ReservationFailed);
        }
        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(count)
            .map_err(|_| ExecutionPlanError::ReservationFailed)?;
        ranges.resize(count, 0..0);
        let mut plan = Self {
            root: Arc::clone(root),
            generation,
            ranges,
        };
        plan.refresh_workset(work_count);
        Ok(plan)
    }

    /// 每次操作重新划分当前顺序；计划不保存车辆引用或安装时的顺序。
    pub(crate) fn refresh_workset(&mut self, count: usize) {
        let workers = self.ranges.len();
        let quotient = count / workers;
        let remainder = count % workers;
        let mut start = 0;
        for (index, range) in self.ranges.iter_mut().enumerate() {
            let end = start + quotient + usize::from(index < remainder);
            *range = start..end;
            start = end;
        }
    }

    pub(crate) fn assert_binding(&self, state: &WorldState) {
        assert!(
            Arc::ptr_eq(&self.root, &state.binding.revision),
            "execution root binding"
        );
        assert_eq!(
            self.generation, state.binding.world_generation,
            "execution generation binding"
        );
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>() + self.ranges.capacity() * size_of::<Range<usize>>()
    }

    #[cfg(test)]
    pub(crate) fn work_len(&self) -> usize {
        self.ranges.last().map_or(0, |range| range.end)
    }
}

/// 候选是私有数据，不能独立获得执行资源或从公开 API 步进。
pub(crate) struct PreparedWorldState {
    pub(crate) state: WorldState,
    pub(crate) plan: ExecutionPlan,
}

impl std::ops::Deref for PreparedWorldState {
    type Target = WorldState;
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl std::ops::DerefMut for PreparedWorldState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

/// 字段析构顺序必须先关闭 Rayon registry，再等待实际 OS 线程退出。
pub(crate) struct PoolResources {
    pool: rayon_core::ThreadPool,
    _workers: WorkerJoins,
    /// 占用索引分段收集缓冲：只在多线程分发时需要，随池存活跨拍保留容量。
    occupancy_parts: std::sync::Mutex<Vec<super::occupancy::OccupancyPart>>,
    /// 协调器独占的 Conflict 收尾分段规划缓冲，随池存活跨拍保留容量。
    finalize_parts: std::sync::Mutex<Vec<super::conflict_tick::FinalizePart>>,
    /// 协调器并行归约后的稀疏下标（P2 预览消费、P5 到达/完成行）；
    /// Frontier 分类暂借作逐行位标记。各阶段不重叠使用，随池跨拍保留容量。
    sparse_indices: std::sync::Mutex<Vec<u32>>,
    /// Frontier 复用计算的输入与互斥输出；完整 join 后才规范插入。
    frontier_replay: std::sync::Mutex<super::entry_frontier::ReplayScratch>,
    /// 非入口 Gate 决定的分段输出；join 后按段序拼接，随池跨拍保留容量。
    non_entry_parts: std::sync::Mutex<Vec<super::waiting::NonEntryPart>>,
    /// 转移事件的分段输出；join 后按段序拼接，随池跨拍保留容量。
    transition_parts: std::sync::Mutex<Vec<super::transitions::TransitionPart>>,
    /// Frontier 让行目标的分段输出；join 后按段序拼接，随池跨拍保留容量。
    target_parts: std::sync::Mutex<Vec<super::entry_frontier::TargetPart>>,
}

#[cfg(feature = "execution-evidence")]
impl PoolResources {
    /// 协调器分段缓冲的保留字节（含各段内缓冲容量）；不在执行作用域内调用。
    fn coordinator_scratch_bytes(&self) -> u64 {
        fn held<T>(buffer: &std::sync::Mutex<T>, bytes: impl FnOnce(&T) -> u64) -> u64 {
            bytes(
                &buffer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        }
        fn parts<T>(parts: &Vec<T>, inner: impl Fn(&T) -> u64) -> u64 {
            (parts.capacity() * size_of::<T>()) as u64 + parts.iter().map(inner).sum::<u64>()
        }
        held(&self.occupancy_parts, |p| {
            parts(p, super::occupancy::OccupancyPart::retained_bytes)
        }) + held(&self.finalize_parts, |p| {
            parts(p, super::conflict_tick::FinalizePart::retained_bytes)
        }) + held(&self.sparse_indices, |p| {
            (p.capacity() * size_of::<u32>()) as u64
        }) + held(
            &self.frontier_replay,
            super::entry_frontier::ReplayScratch::retained_bytes,
        ) + held(&self.non_entry_parts, |p| {
            parts(p, super::waiting::NonEntryPart::retained_bytes)
        }) + held(&self.transition_parts, |p| {
            parts(p, super::transitions::TransitionPart::retained_bytes)
        }) + held(&self.target_parts, |p| {
            parts(p, super::entry_frontier::TargetPart::retained_bytes)
        })
    }
}

#[derive(Default)]
struct WorkerJoins(Vec<JoinHandle<()>>);

impl Drop for WorkerJoins {
    fn drop(&mut self) {
        for worker in self.0.drain(..) {
            let _ = worker.join();
        }
    }
}

pub(crate) enum ExecutionResources {
    Caller,
    /// 装箱：单线程世界只保留一个指针宽度，池和协调器缓冲只在多线程时分配。
    Pool(Box<PoolResources>),
}

/// 可失败保序分发的输出槽位：`Pending` 尚未计算；`Done` 已完成（载荷包含本阶段的
/// 错误）；`Skipped` 整块晚于已错位置、按完整 join 语义未执行。协调器按逻辑
/// 顺序消费，首错位置之前出现 `Pending`/`Skipped` 属完成前沿不变量违例。
#[derive(Clone)]
pub(crate) enum DispatchSlot<T> {
    Pending,
    Done(T),
    Skipped,
}

/// `try_for_each_chunk` 的调度统计；只度量本阶段谁执行，不改变交通语义。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DispatchStats {
    /// 实际启动执行的块数（不含整块跳过）。
    pub(crate) dispatched_chunks: usize,
    /// 全部槽位均完成（无中途首错返回）的块数。
    pub(crate) completed_chunks: usize,
    /// 因块起点晚于已错位置、任务在开始执行时跳过计算而整块跳过的块数。
    pub(crate) skipped_chunks: usize,
    /// 启动时已存在已错位置仍执行的块数（完整 join 的错误后多做工作）。
    pub(crate) extra_work_chunks: usize,
    /// 实际参与本调用的不同线程数（非同时运行峰值）。
    pub(crate) participating_threads: usize,
    /// 领取工作单元的次数（cfg(test)）：票据分发为成功领取票据数，物理列分发的
    /// 一张票据可以覆盖多个块；二分 `join` 分发为叶子块数。
    pub(crate) ticket_grabs: usize,
}

pub(crate) const MAX_WORKS_PER_TICKET: usize = 16;

/// #1278 完成顺序门的放行模式：只作用于每次池分发领取序前 `window` 个单元。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DispatchOrderMode {
    /// 窗口内逆序放行：后领取的窗口单元先计算。
    Reverse,
    /// 窗口内左移 `k` 位轮转放行（`1 <= k < window`）。
    Rotate(usize),
}

/// 完成顺序门作用的分发入口（P2/P3/P5 各一个入口函数）。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DispatchEntry {
    /// P2 预览：`try_for_each_work`。
    Preview,
    /// P3 候选：`try_for_each_chunk`。
    Candidate,
    /// P5 运动：`for_each_work`。
    Motion,
}

/// 完成顺序门等待的是线程调度事件而非性能；看门狗远超正常调度延迟，
/// 只在设定完成顺序的前提被违反（单元数少于窗口）时触发并使失败响亮可见。
#[cfg(test)]
const DISPATCH_ORDER_WATCHDOG: std::time::Duration = std::time::Duration::from_secs(60);

/// 一次池分发的门状态：`schedule[i]` 是第 `i` 个放行的领取序号，窗口外单元
/// （领取序号 ≥ 窗口长度）自然执行。窗口单元在放行前都由各自线程持有，
/// 且设定时断言 `window < 参与线程数`，领取序靠前的单元被领取完毕前始终
/// 有空闲线程继续领取，因此任意置换都结构上无死锁。
#[cfg(test)]
struct DispatchOrderCall {
    schedule: Vec<usize>,
    /// 开始序放行游标：窗口单元按放行表依次开始计算，计算之间可重叠。
    started: AtomicUsize,
    /// 完成序放行游标：单元计算或整块跳过完成后按放行表依次放行返回；
    /// 游标恰由完成者本人推进，`log` 因此记录的是被物理强制的完成序。
    done: AtomicUsize,
    claims: AtomicUsize,
    /// 按完成放行位下标记录领取序号；初始为哨兵，全部放行后恰为放行表。
    log: Mutex<Vec<usize>>,
}

#[cfg(test)]
impl DispatchOrderCall {
    /// 单元到达执行入口：领领取序号后，窗口内单元先等到自己的开始放行位；
    /// 放在已错位置检查之前，让换序同时改变跳过判定与副作用的出现先后。
    /// 返回的守卫在单元计算或跳过完成（含 panic 展开）时完成序放行并记录。
    fn enter(&self) -> Option<DispatchOrderHold<'_>> {
        let ordinal = self.claims.fetch_add(1, Ordering::Relaxed);
        let turn = self.schedule.iter().position(|&o| o == ordinal)?;
        self.wait_turn(&self.started, turn);
        Some(DispatchOrderHold {
            call: self,
            ordinal,
            turn,
        })
    }

    /// 等到游标推进到自己的放行位后前进一格。放行位更早的窗口单元必然
    /// 已领取（窗口=前 window 次领取）并由线程持有；单元数少于窗口已由
    /// 建门门槛挡下，其余滞留由看门狗终止。
    fn wait_turn(&self, cursor: &AtomicUsize, turn: usize) {
        let deadline = std::time::Instant::now() + DISPATCH_ORDER_WATCHDOG;
        loop {
            let at = cursor.load(Ordering::Acquire);
            if at == turn {
                cursor.store(at + 1, Ordering::Release);
                return;
            }
            if std::time::Instant::now() > deadline {
                panic!("dispatch order gate watchdog: turn {turn} not reached");
            }
            std::thread::yield_now();
        }
    }
}

/// 窗口单元的完成序放行守卫：Drop 时（正常返回、整块跳过或 panic 展开）
/// 等完成放行位，并按该位把领取序号记入放行日志。
#[cfg(test)]
struct DispatchOrderHold<'a> {
    call: &'a DispatchOrderCall,
    ordinal: usize,
    turn: usize,
}

#[cfg(test)]
impl Drop for DispatchOrderHold<'_> {
    fn drop(&mut self) {
        self.call.wait_turn(&self.call.done, self.turn);
        self.call
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)[self.turn] = self.ordinal;
    }
}

/// 完成顺序门的放行表：第 `i` 位放行的领取序号。
#[cfg(test)]
pub(crate) fn dispatch_order_schedule(mode: DispatchOrderMode, window: usize) -> Vec<usize> {
    assert!(window >= 2, "completion order window needs two units");
    match mode {
        DispatchOrderMode::Reverse => (0..window).rev().collect(),
        DispatchOrderMode::Rotate(k) => {
            assert!(k >= 1 && k < window, "rotation stays within window");
            (0..window).map(|ordinal| (ordinal + k) % window).collect()
        }
    }
}

/// 一次池分发的完成顺序证据：领取单元数、实际放行序与参与线程数。
#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DispatchOrderCallLog {
    pub(crate) entry: DispatchEntry,
    pub(crate) claimed: usize,
    pub(crate) released: Vec<usize>,
    pub(crate) participating_threads: usize,
}

/// 设定状态：模式、窗口与逐调用日志；随拍经 `carry_hooks` 搬到池协调线程。
#[cfg(test)]
struct DispatchOrderArm {
    mode: DispatchOrderMode,
    window: usize,
    calls: Mutex<Vec<DispatchOrderCallLog>>,
}

#[cfg(test)]
thread_local! {
    static DISPATCH_ORDER_ARM: std::cell::RefCell<Option<std::sync::Arc<DispatchOrderArm>>> =
        const { std::cell::RefCell::new(None) };
}

/// 复位完成顺序设定的守卫；Drop 后恢复自然调度。
#[cfg(test)]
pub(crate) struct DispatchOrderGuard;

#[cfg(test)]
impl Drop for DispatchOrderGuard {
    fn drop(&mut self) {
        DISPATCH_ORDER_ARM.with(|arm| *arm.borrow_mut() = None);
    }
}

/// 测试专用：为本线程后续整拍强制设定 P2/P3/P5 的池分发完成顺序（#1278）。
/// `threads` 是分发参与的池线程数；`window < threads` 保证窗口单元全部
/// 被领取前始终有空闲线程继续领取（结构上无死锁）。设定前须确认场景
/// 在每个被门作用阶段都有不少于窗口的单元数，否则门内看门狗会终止等待。
#[cfg(test)]
pub(crate) fn force_dispatch_completion_order(
    mode: DispatchOrderMode,
    window: usize,
    threads: usize,
) -> DispatchOrderGuard {
    assert!(
        window >= 2 && window < threads,
        "dispatch order window must be 2..threads"
    );
    DISPATCH_ORDER_ARM.with(|arm| {
        assert!(arm.borrow().is_none(), "one dispatch order arm at a time");
        *arm.borrow_mut() = Some(Arc::new(DispatchOrderArm {
            mode,
            window,
            calls: Mutex::new(Vec::new()),
        }));
    });
    DispatchOrderGuard
}

/// 取走自设定以来每次池分发的完成顺序证据；未设定时为空。
#[cfg(test)]
pub(crate) fn take_dispatch_order_calls() -> Vec<DispatchOrderCallLog> {
    DISPATCH_ORDER_ARM.with(|arm| {
        arm.borrow()
            .as_ref()
            .map(|arm| {
                std::mem::take(
                    &mut *arm
                        .calls
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                )
            })
            .unwrap_or_default()
    })
}

/// 分发入口（池协调线程）建门：未设定或本次调用单元数少于窗口时返回
/// `None`（单元不足窗口的调用不换序也不记录，避免放行位指向不存在的
/// 领取序号）。`units` 是本次调用的精确单元数（P3 为块数、P2 为迭代器
/// 下界、P5 为票据总块数）。
#[cfg(test)]
fn begin_dispatch_order_call(
    units: usize,
) -> Option<(Arc<DispatchOrderCall>, Arc<DispatchOrderArm>)> {
    DISPATCH_ORDER_ARM.with(|arm| {
        let arm = arm.borrow();
        let arm = arm.as_ref()?;
        if units < arm.window {
            return None;
        }
        let schedule = dispatch_order_schedule(arm.mode, arm.window);
        Some((
            Arc::new(DispatchOrderCall {
                schedule,
                started: AtomicUsize::new(0),
                done: AtomicUsize::new(0),
                claims: AtomicUsize::new(0),
                log: Mutex::new(vec![usize::MAX; arm.window]),
            }),
            Arc::clone(arm),
        ))
    })
}

/// 分发收尾（同线程）：记录本调用的领取、放行与参与线程数。
#[cfg(test)]
fn finish_dispatch_order_call(
    arm: &DispatchOrderArm,
    call: &DispatchOrderCall,
    entry: DispatchEntry,
    threads: usize,
) {
    arm.calls
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(DispatchOrderCallLog {
            entry,
            claimed: call.claims.load(Ordering::Relaxed),
            released: std::mem::take(
                &mut *call
                    .log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
            participating_threads: threads,
        });
}

/// 测试与 fixture 钩子（线程局部的注入开关与计数）随拍跨线程搬运：拍在池线程上
/// 运行，进池前把调用线程的取值搬到池线程，出池（含 panic）后再搬回调用
/// 线程，测试照旧在调用线程上设置与读取。生产构建不存在这层搬运。
#[cfg(any(test, feature = "placement-fixtures"))]
macro_rules! carry_hooks {
    ($name:ident: $($key:ident),+ $(,)?) => {
        /// 取出本模块钩子的当前线程取值，返回在目标线程上写回它们的闭包。
        pub(crate) fn $name() -> impl FnOnce() + Send {
            let carry = || {};
            $(
                let value = $crate::kernel::execution::HookCell::carry_out(&$key);
                let carry = move || {
                    carry();
                    $crate::kernel::execution::HookCell::carry_in(&$key, value);
                };
            )+
            carry
        }
    };
}
#[cfg(any(test, feature = "placement-fixtures"))]
pub(crate) use carry_hooks;

/// 可随拍搬运的线程局部钩子：`Cell` 复制取值，`RefCell` 移走取值。
#[cfg(any(test, feature = "placement-fixtures"))]
pub(crate) trait HookCell {
    type Value: Send;
    fn carry_out(&'static self) -> Self::Value;
    fn carry_in(&'static self, value: Self::Value);
}

#[cfg(any(test, feature = "placement-fixtures"))]
impl<T: Copy + Send + 'static> HookCell for std::thread::LocalKey<std::cell::Cell<T>> {
    type Value = T;
    fn carry_out(&'static self) -> T {
        self.with(std::cell::Cell::get)
    }
    fn carry_in(&'static self, value: T) {
        self.with(|cell| cell.set(value));
    }
}

#[cfg(any(test, feature = "placement-fixtures"))]
impl<T: Default + Send + 'static> HookCell for std::thread::LocalKey<std::cell::RefCell<T>> {
    type Value = T;
    fn carry_out(&'static self) -> T {
        self.with(std::cell::RefCell::take)
    }
    fn carry_in(&'static self, value: T) {
        self.with(|cell| *cell.borrow_mut() = value);
    }
}

/// 全部模块钩子的一次搬运：在源线程取值，返回在目标线程写回的闭包。
#[cfg(any(test, feature = "placement-fixtures"))]
fn carry_step_hooks() -> impl FnOnce() + Send {
    let fixtures = (
        crate::kernel::placement::carry_fixture_hooks(),
        crate::kernel::tick::carry_fixture_hooks(),
    );
    #[cfg(test)]
    let tests = (
        crate::admin::cutover_migration::carry_test_hooks(),
        crate::admin::cutover_transaction::carry_test_hooks(),
        crate::admin::migration_journal::carry_test_hooks(),
        crate::admin::snapshot::carry_test_hooks(),
        crate::facade::observation::carry_test_hooks(),
        crate::kernel::active_order::carry_test_hooks(),
        crate::kernel::conflict::carry_test_hooks(),
        crate::kernel::conflict_tick::carry_test_hooks(),
        crate::kernel::entry_frontier::carry_test_hooks(),
        crate::kernel::execution::carry_test_hooks(),
        crate::kernel::occupancy::carry_test_hooks(),
        crate::kernel::placement::carry_test_hooks(),
        crate::kernel::resource_rows::carry_test_hooks(),
        crate::kernel::spawn_overlap::carry_test_hooks(),
        crate::kernel::tables::carry_test_hooks(),
        crate::kernel::tick::carry_test_hooks(),
        crate::kernel::transitions::carry_test_hooks(),
        crate::kernel::vehicle_store::carry_test_hooks(),
        crate::kernel::waiting::carry_test_hooks(),
        crate::kernel::waiting::preview_stage::carry_test_hooks(),
        crate::kernel::world::carry_test_hooks(),
        crate::kernel::performance_profile::carry_test_hooks(),
        crate::kernel::stage_attribution::carry_test_hooks(),
        crate::kernel::motion_participation::carry_test_hooks(),
        crate::kernel::parking_command_research::carry_test_hooks(),
        crate::kernel::route_query_research::carry_test_hooks(),
        crate::kernel::sparse_cost_research::carry_test_hooks(),
        crate::kernel::eligibility_commit_research::carry_test_hooks(),
    );
    move || {
        let (placement, tick) = fixtures;
        placement();
        tick();
        #[cfg(test)]
        {
            let (
                h0,
                h1,
                h2,
                h3,
                h4,
                h5,
                h6,
                h7,
                h8,
                h9,
                h10,
                h11,
                h12,
                h13,
                h14,
                h15,
                h16,
                h17,
                h18,
                h19,
                h20,
                h21,
                h22,
                h23,
                h24,
                h25,
                h26,
                h27,
            ) = tests;
            h0();
            h1();
            h2();
            h3();
            h4();
            h5();
            h6();
            h7();
            h8();
            h9();
            h10();
            h11();
            h12();
            h13();
            h14();
            h15();
            h16();
            h17();
            h18();
            h19();
            h20();
            h21();
            h22();
            h23();
            h24();
            h25();
            h26();
            h27();
        }
    }
}

// 测试专用：最近一次 `try_for_each_chunk` 的调度统计；机制测量探针读取，
// 不改变语义。
#[cfg(test)]
thread_local! {
    static LAST_DISPATCH_STATS: std::cell::Cell<Option<DispatchStats>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: LAST_DISPATCH_STATS, DISPATCH_ORDER_ARM);

/// 测试专用：从池外提交到 Rayon 全局注入队列的任务数（`install`、池外分段并行与
/// scope 派生各占一格）。注入队列按固定容量分块分配，分配证据据此计入块数。
#[cfg(test)]
static COORDINATOR_INJECTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 测试专用：协调器分段并行的 broadcast 次数，每次对应一张 Rayon 内部作业表。
#[cfg(test)]
static COORDINATOR_BROADCASTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 测试专用：累计的协调器 broadcast 次数。
#[cfg(test)]
pub(crate) fn coordinator_broadcasts() -> u64 {
    COORDINATOR_BROADCASTS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
fn note_injections(count: usize) {
    if rayon_core::current_thread_index().is_none() {
        COORDINATOR_INJECTIONS.fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// 测试专用：累计的池外注入任务数。
#[cfg(test)]
pub(crate) fn coordinator_injections() -> u64 {
    COORDINATOR_INJECTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// 测试专用：记录最近一次分发统计（协调器线程）。
#[cfg(test)]
pub(crate) fn note_last_dispatch_stats(stats: DispatchStats) {
    LAST_DISPATCH_STATS.with(|cell| cell.set(Some(stats)));
}

/// 测试专用：读取最近一次分发统计；尚未分发过时为 `None`。
#[cfg(test)]
pub(crate) fn last_dispatch_stats() -> Option<DispatchStats> {
    LAST_DISPATCH_STATS.with(std::cell::Cell::get)
}

/// 单次分发调用内的廉价计数器；join 完成后汇总为 [`DispatchStats`]。
/// 只服务测试证据（cfg(test)）：生产构建不执行任何统计登记，返回默认值。
#[cfg(test)]
#[derive(Default)]
struct DispatchCounters {
    dispatched: AtomicUsize,
    completed: AtomicUsize,
    skipped: AtomicUsize,
    extra_work: AtomicUsize,
    ticket_grabs: AtomicUsize,
    threads: Mutex<Vec<std::thread::ThreadId>>,
}

#[cfg(test)]
impl DispatchCounters {
    fn note_thread(&self) {
        let id = std::thread::current().id();
        let mut threads = self.threads.lock().expect("dispatch stats threads");
        if !threads.contains(&id) {
            threads.push(id);
        }
    }

    fn note_ticket_grab(&self) {
        self.ticket_grabs.fetch_add(1, Ordering::Relaxed);
    }

    fn stats(&self) -> DispatchStats {
        DispatchStats {
            dispatched_chunks: self.dispatched.load(Ordering::Relaxed),
            completed_chunks: self.completed.load(Ordering::Relaxed),
            skipped_chunks: self.skipped.load(Ordering::Relaxed),
            extra_work_chunks: self.extra_work.load(Ordering::Relaxed),
            participating_threads: self.threads.lock().expect("dispatch stats threads").len(),
            ticket_grabs: self.ticket_grabs.load(Ordering::Relaxed),
        }
    }
}

/// 递减票据：剩余越少每次领得越少，尾部由多个线程分摊。只依赖已领数量，
/// 与线程时序无关。
pub(crate) fn guided_ticket(total: usize, claimed: usize, threads: usize, cap: usize) -> usize {
    total
        .saturating_sub(claimed)
        .div_ceil(threads.saturating_mul(2).max(1))
        .clamp(1, cap.max(1))
}

/// 互斥输出分块：按块边界二分，`join` 的右半留给空闲线程窃取。不唤醒、不等待
/// 用不上的线程，无共享队列锁；作业在栈上，不分配。
fn split_parts<T: Send, F: Fn(usize, &mut [T]) + Sync>(
    output: &mut [T],
    chunk_size: usize,
    compute: &F,
) {
    let chunks = output.len().div_ceil(chunk_size);
    if chunks <= 1 {
        if !output.is_empty() {
            compute(0, output);
        }
        return;
    }
    note_work();
    split_join(output, 0, chunks, chunk_size, compute);
}

std::thread_local! {
    /// 本线程正在执行的 `split_join` 层数；`run_awake` 据此识别嵌套调起。
    static SPLIT_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct SplitDepth;

impl SplitDepth {
    fn enter() -> Self {
        SPLIT_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for SplitDepth {
    fn drop(&mut self) {
        SPLIT_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// 测试专用：让可能被其他池线程执行的并行任务带上发起线程的完整求值 oracle 开关；
/// 否则执行者的线程本地开关取决于调度。
#[cfg(test)]
fn carry_oracle<R>(job: impl FnOnce() -> R) -> impl FnOnce() -> R {
    let full_scan = super::conflict_tick::full_conflict_scan_enabled();
    move || {
        let _full_scan = super::conflict_tick::inherit_full_conflict_scan(full_scan);
        job()
    }
}

/// `output` 恰好覆盖从 `first` 起的 `chunks` 个块（末块可短）；逐块调用一次 `leaf`。
fn split_join<T: Send, L: Fn(usize, &mut [T]) + Sync>(
    output: &mut [T],
    first: usize,
    chunks: usize,
    chunk_size: usize,
    leaf: &L,
) {
    let _depth = SplitDepth::enter();
    if chunks <= 1 {
        leaf(first, output);
        return;
    }
    let left = chunks / 2;
    let (head, tail) = output.split_at_mut(left * chunk_size);
    let stolen = || split_join(tail, first + left, chunks - left, chunk_size, leaf);
    #[cfg(test)]
    let stolen = carry_oracle(stolen);
    rayon_core::join(|| split_join(head, first, left, chunk_size, leaf), stolen);
}

/// 拍内并行段计数：派发方在压入任务前递增，`run_awake` 的清醒线程据此在
/// 新段开始后密集领取任务，长时间无新段则降低领取频率，少扰动协调线程。
/// 进程内共享；多个世界并发步进时只多几次空领取。
static WORK_EPOCH: AtomicUsize = AtomicUsize::new(0);

/// 清醒线程连续空领这么多轮后改为让出时间片。
const IDLE_SPINS_BEFORE_YIELD: u32 = 1_024;

fn note_work() {
    WORK_EPOCH.fetch_add(1, Ordering::Release);
}

/// 整拍在一次 `broadcast` 内运行：0 号池线程执行拍体，其余池线程在拍内保持
/// 清醒，自旋并经 `yield_now` 接手拍内各并行段派发的任务，省去每段唤醒已睡线程
/// 的开销（Windows 上约 0.1 ms/段）。代价是拍内串行空档里其余线程空转。拍体
/// 返回或展开时置位结束标志；`broadcast` 等全部线程退出后才返回，拍体的 panic
/// 随之传回调用线程。作业表由 Rayon 内部分配（执行配置 §3 豁免）。
fn run_awake<R: Send>(pool: &rayon_core::ThreadPool, run: impl FnOnce() -> R + Send) -> R {
    struct Finish<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for Finish<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let done = std::sync::atomic::AtomicBool::new(false);
    let run = std::sync::Mutex::new(Some(run));
    let result = std::sync::Mutex::new(None);
    #[cfg(test)]
    COORDINATOR_BROADCASTS.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    let full_scan = super::conflict_tick::full_conflict_scan_enabled();
    pool.broadcast(|context| {
        if context.index() == 0 {
            let _finish = Finish(&done);
            let run = run
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .expect("tick body runs once");
            let value = run();
            *result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
        } else {
            // 尚未进入清醒循环就窃取了 `join` 子树的线程，会在等待子树另一半时
            // 调起本作业；此时自旋到拍尾会让拍体永远等不到这棵子树。直接返回，
            // 本拍少一个清醒线程；测试 oracle 开关由各并行任务自带，不靠这里继承。
            if SPLIT_DEPTH.with(std::cell::Cell::get) > 0 {
                return;
            }
            #[cfg(test)]
            let _full_scan = super::conflict_tick::inherit_full_conflict_scan(full_scan);
            let mut seen = WORK_EPOCH.load(Ordering::Acquire);
            let mut idle = 0_u32;
            while !done.load(Ordering::Acquire) {
                let now = WORK_EPOCH.load(Ordering::Acquire);
                if now != seen {
                    seen = now;
                    idle = 0;
                }
                // 新段后连续空领 256 次内每轮都领，此后每 64 轮领一次。
                if (idle < 256 || idle.is_multiple_of(64))
                    && matches!(rayon_core::yield_now(), Some(rayon_core::Yield::Executed))
                {
                    idle = 0;
                    continue;
                }
                idle = idle.wrapping_add(1);
                if idle > IDLE_SPINS_BEFORE_YIELD {
                    // 久无新段时把时间片让给同核其他线程：机器超额订阅时不白占核心。
                    std::thread::yield_now();
                } else {
                    for _ in 0..8 {
                        std::hint::spin_loop();
                    }
                }
            }
        }
    });
    result
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expect("tick body returned")
}

/// 执行一个输出块：整块晚于已错位置标记 `Skipped` 不执行；否则逐个槽位计算。
/// `compute` 遇错时须把该槽逻辑下标 min-store 进共享原子并提前返回，
/// 已完成前缀槽位保持 `Done(_)`，同块后缀保持 `Pending`。
#[cfg_attr(
    test,
    expect(
        clippy::too_many_arguments,
        reason = "测试计数、完成顺序门与证据探针各占一个 cfg 参数"
    )
)]
fn run_dispatch_chunk<T, S, F>(
    compute: &F,
    view: super::phase::StepReadView<'_>,
    first_error: &AtomicUsize,
    #[cfg(test)] counters: &DispatchCounters,
    #[cfg(test)] order: Option<&Arc<DispatchOrderCall>>,
    #[cfg(feature = "execution-evidence")] probe: &super::execution_evidence::DispatchProbe,
    start: usize,
    chunk: &mut [DispatchSlot<T>],
    scratch: S,
) where
    F: Fn(super::phase::StepReadView<'_>, usize, &mut [DispatchSlot<T>], S) + Sync,
{
    #[cfg(test)]
    let _order_hold = order.map(|call| call.enter());
    #[cfg(test)]
    counters.note_thread();
    #[cfg(feature = "execution-evidence")]
    probe.note_output(size_of_val(chunk));
    let failed_at = first_error.load(Ordering::Relaxed);
    if start > failed_at {
        for slot in chunk.iter_mut() {
            *slot = DispatchSlot::Skipped;
        }
        #[cfg(test)]
        counters.skipped.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "execution-evidence")]
        probe.note_skipped();
        return;
    }
    #[cfg(feature = "execution-evidence")]
    if failed_at != usize::MAX {
        probe.note_extra_work();
    }
    #[cfg(test)]
    {
        if failed_at != usize::MAX {
            counters.extra_work.fetch_add(1, Ordering::Relaxed);
        }
        counters.dispatched.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(feature = "execution-evidence")]
    probe.block(|| compute(view, start, chunk, scratch));
    #[cfg(not(feature = "execution-evidence"))]
    compute(view, start, chunk, scratch);
    #[cfg(test)]
    if chunk
        .iter()
        .all(|slot| matches!(slot, DispatchSlot::Done(_)))
    {
        counters.completed.fetch_add(1, Ordering::Relaxed);
    }
}

impl ExecutionResources {
    fn start(config: ExecutionConfig) -> Result<Self, ExecutionInitError> {
        let threads = usize::try_from(config.worker_count().get())
            .map_err(|_| ExecutionInitError::ResourceReservationFailed)?;
        if threads == 1 {
            return Ok(Self::Caller);
        }
        let mut workers = WorkerJoins::default();
        workers
            .0
            .try_reserve_exact(threads)
            .map_err(|_| ExecutionInitError::ResourceReservationFailed)?;
        #[cfg(test)]
        let counters = WORKER_COUNTERS.with(std::sync::Arc::clone);
        // spawn_handler 的登记持有每个真实 JoinHandle；构建失败也由同一 guard 结算。
        let pool = rayon_core::ThreadPoolBuilder::new()
            .num_threads(threads)
            .stack_size(WORKER_STACK_BYTES)
            .spawn_handler(|thread| {
                #[cfg(test)]
                if START_FAILURE.with(|fail| fail.get() == Some(thread.index())) {
                    return Err(std::io::Error::other("injected worker start failure"));
                }
                #[cfg(test)]
                let counters = std::sync::Arc::clone(&counters);
                let worker = std::thread::Builder::new()
                    .name(format!("laneflow-{}", thread.index()))
                    .stack_size(WORKER_STACK_BYTES)
                    .spawn(move || {
                        #[cfg(test)]
                        let _activity = WorkerActivity::start(counters);
                        thread.run();
                    })?;
                workers.0.push(worker);
                Ok(())
            })
            .build()
            .map_err(|_| ExecutionInitError::WorkerStartFailed)?;
        Ok(Self::Pool(Box::new(PoolResources {
            pool,
            _workers: workers,
            occupancy_parts: std::sync::Mutex::new(Vec::new()),
            finalize_parts: std::sync::Mutex::new(Vec::new()),
            sparse_indices: std::sync::Mutex::new(Vec::new()),
            frontier_replay: std::sync::Mutex::new(Default::default()),
            non_entry_parts: std::sync::Mutex::new(Vec::new()),
            transition_parts: std::sync::Mutex::new(Vec::new()),
            target_parts: std::sync::Mutex::new(Vec::new()),
        })))
    }

    /// 协调线程计算首块，池内其他线程计算其余互斥输出。
    /// Rayon scope 会在传播任何 panic 前等待全部已分发任务。
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "#704 验证私有原语，#705 才接入交通独立计算")
    )]
    pub(crate) fn for_each_chunk<
        T: Send,
        F: Fn(super::phase::StepReadView<'_>, usize, &mut [T]) + Sync,
    >(
        &self,
        view: super::phase::StepReadView<'_>,
        output: &mut [T],
        chunk_size: usize,
        compute: F,
    ) {
        assert!(chunk_size > 0, "nonzero chunk size");
        match self {
            Self::Caller => {
                for (index, chunk) in output.chunks_mut(chunk_size).enumerate() {
                    compute(view, index, chunk);
                }
            }
            Self::Pool(resources) => {
                note_work();
                resources.pool.in_place_scope(|scope| {
                    let mut chunks = output.chunks_mut(chunk_size).enumerate();
                    let first = chunks.next();
                    for (index, chunk) in chunks {
                        let compute = &compute;
                        #[cfg(test)]
                        note_injections(1);
                        #[cfg(not(test))]
                        scope.spawn(move |_| compute(view, index, chunk));
                        #[cfg(test)]
                        {
                            let job = carry_oracle(move || compute(view, index, chunk));
                            scope.spawn(move |_| job());
                        }
                    }
                    if let Some((index, chunk)) = first {
                        compute(view, index, chunk);
                    }
                })
            }
        }
    }

    /// 协调器并行段是否值得启用。两遍算法会重算一遍：参与线程少于 4 个时
    /// 反而比串行慢（实测 2 线程整拍 +8%），因此至少 4 个池线程才并行。
    pub(crate) fn coordinator_parallel(&self) -> bool {
        self.dispatch_threads() >= 4
    }

    /// 在池内一次运行一个多遍并行段：段内各遍的 `for_each_part` 已在池线程上，
    /// 直接内联执行，不再经全局注入队列；每段只向池提交一次。
    pub(crate) fn install<R: Send>(&self, run: impl FnOnce() -> R + Send) -> R {
        match self {
            Self::Caller => run(),
            Self::Pool(resources) => {
                #[cfg(test)]
                note_injections(1);
                resources.pool.install(run)
            }
        }
    }

    /// 不读取交通视图的互斥分块：每块独占一段输出，完整 join 后返回。
    /// 在池内按块二分 `join`，空闲线程窃取另一半；作业在栈上，不分配。
    /// 拍内协调线程已在池上，直接参与计算。供派生索引重建这类协调器工作使用。
    pub(crate) fn for_each_part<T: Send, F: Fn(usize, &mut [T]) + Sync>(
        &self,
        output: &mut [T],
        chunk_size: usize,
        compute: F,
    ) {
        assert!(chunk_size > 0, "nonzero chunk size");
        // 分段输出可能是原位改写的常驻表，不计物化字节。
        #[cfg(feature = "execution-evidence")]
        let probe = super::execution_evidence::dispatch(matches!(self, Self::Caller));
        #[cfg(feature = "execution-evidence")]
        let compute = |index: usize, chunk: &mut [T]| probe.block(|| compute(index, chunk));
        match self {
            Self::Caller => {
                for (index, chunk) in output.chunks_mut(chunk_size).enumerate() {
                    compute(index, chunk);
                }
            }
            Self::Pool(resources) => {
                #[cfg(test)]
                note_injections(1);
                resources
                    .pool
                    .install(|| split_parts(output, chunk_size, &compute))
            }
        }
    }

    /// 协调器独占的 Conflict 收尾规划缓冲；`Caller` 不分段，返回空。
    pub(crate) fn finalize_parts(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, Vec<super::conflict_tick::FinalizePart>>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .finalize_parts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// 协调器独占的占用收集缓冲；`Caller` 不分段收集，返回空。
    pub(crate) fn occupancy_parts(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, Vec<super::occupancy::OccupancyPart>>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .occupancy_parts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// 协调器独占的稀疏下标缓冲；`Caller` 串行消费，返回空。
    pub(crate) fn sparse_indices(&self) -> Option<std::sync::MutexGuard<'_, Vec<u32>>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .sparse_indices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// 协调器独占的非入口决定分段缓冲；`Caller` 不分段，返回空。
    pub(crate) fn non_entry_parts(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, Vec<super::waiting::NonEntryPart>>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .non_entry_parts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// 协调器独占的转移事件分段缓冲；`Caller` 串行发射，返回空。
    pub(crate) fn transition_parts(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, Vec<super::transitions::TransitionPart>>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .transition_parts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// 协调器独占的让行目标分段缓冲；`Caller` 不分段，返回空。
    pub(crate) fn target_parts(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, Vec<super::entry_frontier::TargetPart>>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .target_parts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    pub(crate) fn frontier_replay(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, super::entry_frontier::ReplayScratch>> {
        match self {
            Self::Caller => None,
            Self::Pool(resources) => Some(
                resources
                    .frontier_replay
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// 本次分发最多参与的线程数：池线程数（拍内协调线程即其中之一）；`Caller` 为 1。
    pub(crate) fn dispatch_threads(&self) -> usize {
        match self {
            Self::Caller => 1,
            Self::Pool(resources) => resources.pool.current_num_threads(),
        }
    }

    /// 物理列块的互斥切片票据；不把物理位置当作规范首错顺序。
    /// 所有票据完整 join 后，由调用方按完整句柄对应的逻辑位置消费回报。
    ///
    /// 票据大小逐步递减（guided）：每次领取 `ceil(剩余 / (2 × 线程数))` 块，
    /// 上限 `works_per_ticket`、下限 1。`total_works` 只用于估计剩余量，
    /// 偏差只影响票据粒度，不影响覆盖与互斥。
    pub(crate) fn for_each_work<I, T, F>(
        &self,
        view: super::phase::StepReadView<'_>,
        work: I,
        works_per_ticket: usize,
        total_works: usize,
        compute: F,
    ) -> DispatchStats
    where
        I: Iterator<Item = (usize, T)> + Send,
        T: Send,
        F: Fn(super::phase::StepReadView<'_>, usize, T) + Sync,
    {
        assert!(
            (1..=MAX_WORKS_PER_TICKET).contains(&works_per_ticket),
            "bounded work ticket"
        );
        #[cfg(test)]
        let counters = DispatchCounters::default();
        #[cfg(test)]
        let order = if matches!(self, Self::Pool(_)) {
            begin_dispatch_order_call(total_works)
        } else {
            None
        };
        #[cfg(feature = "execution-evidence")]
        let probe = super::execution_evidence::dispatch(matches!(self, Self::Caller));
        let run = |(start, item)| {
            #[cfg(test)]
            let _order_hold = order.as_ref().and_then(|(call, _)| call.enter());
            #[cfg(test)]
            {
                counters.note_thread();
                counters.dispatched.fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "execution-evidence")]
            probe.block(|| compute(view, start, item));
            #[cfg(not(feature = "execution-evidence"))]
            compute(view, start, item);
            #[cfg(test)]
            counters.completed.fetch_add(1, Ordering::Relaxed);
        };
        match self {
            Self::Caller => {
                for item in work {
                    #[cfg(test)]
                    counters.note_ticket_grab();
                    run(item);
                }
            }
            Self::Pool(resources) => {
                let threads = resources.pool.current_num_threads();
                let tickets = std::sync::Mutex::new((work.fuse(), 0_usize));
                let drain = || loop {
                    // 一次领取多个互不重叠的存储块，离开锁后逐块求值；固定数组不分配。
                    let batch: [Option<(usize, T)>; MAX_WORKS_PER_TICKET] = {
                        let mut guard = tickets.lock().expect("physical motion tickets");
                        let (work, claimed) = &mut *guard;
                        let take = guided_ticket(total_works, *claimed, threads, works_per_ticket);
                        let batch = std::array::from_fn(|index| {
                            (index < take).then(|| work.next()).flatten()
                        });
                        *claimed = claimed.saturating_add(take);
                        batch
                    };
                    if batch[0].is_none() {
                        break;
                    }
                    #[cfg(test)]
                    counters.note_ticket_grab();
                    for ticket in batch.into_iter().flatten() {
                        run(ticket);
                    }
                };
                #[cfg(test)]
                note_injections(threads - 1);
                note_work();
                resources.pool.in_place_scope(|scope| {
                    for _ in 1..threads {
                        #[cfg(not(test))]
                        scope.spawn(|_| drain());
                        #[cfg(test)]
                        {
                            let job = carry_oracle(&drain);
                            scope.spawn(move |_| job());
                        }
                    }
                    drain();
                });
            }
        }
        #[cfg(test)]
        if let Some((call, arm)) = &order {
            finish_dispatch_order_call(
                arm,
                call,
                DispatchEntry::Motion,
                counters.stats().participating_threads,
            );
        }
        #[cfg(test)]
        {
            counters.stats()
        }
        #[cfg(not(test))]
        {
            DispatchStats::default()
        }
    }

    /// 可失败的保序分发：与 `for_each_chunk` 相同的互斥输出划分与完整 join，
    /// 但任务逐个槽位回报值或完整领域错误。`first_error` 由调用方以
    /// `usize::MAX` 初始化；任务遇错把该槽逻辑下标 min-store 进该原子；
    /// 更晚任务在开始执行时先查已错位置，整块晚于已错位置的输出整块标记
    /// `Skipped` 跳过计算。错误不取消其他已分发任务：`join` 在传播 panic
    /// 前等待两半都结束，领域错误也等完整 join 后由调用方按逻辑顺序消费
    /// 首错。块按边界二分，空闲线程窃取右半。统计只在测试构建登记；
    /// 生产构建返回默认值、无统计锁无统计分配（票据队列是分发本身的设施）。
    pub(crate) fn try_for_each_chunk<T, F>(
        &self,
        view: super::phase::StepReadView<'_>,
        output: &mut [DispatchSlot<T>],
        first_error: &AtomicUsize,
        chunk_size: usize,
        compute: F,
    ) -> DispatchStats
    where
        T: Send,
        F: Fn(super::phase::StepReadView<'_>, usize, &mut [DispatchSlot<T>]) + Sync,
    {
        assert!(chunk_size > 0, "nonzero chunk size");
        let Self::Pool(resources) = self else {
            return self.try_for_each_work(
                view,
                output
                    .chunks_mut(chunk_size)
                    .enumerate()
                    .map(|(index, chunk)| (index * chunk_size, (chunk, ()))),
                first_error,
                |view, start, chunk, ()| compute(view, start, chunk),
            );
        };
        #[cfg(test)]
        let counters = DispatchCounters::default();
        let chunks = output.len().div_ceil(chunk_size);
        if chunks == 0 {
            return DispatchStats::default();
        }
        #[cfg(feature = "execution-evidence")]
        let probe = super::execution_evidence::dispatch(false);
        #[cfg(test)]
        let order = begin_dispatch_order_call(chunks);
        note_work();
        resources.pool.install(|| {
            split_join(output, 0, chunks, chunk_size, &|index, chunk| {
                #[cfg(test)]
                counters.note_ticket_grab();
                run_dispatch_chunk(
                    &|view, start, chunk: &mut [DispatchSlot<T>], ()| compute(view, start, chunk),
                    view,
                    first_error,
                    #[cfg(test)]
                    &counters,
                    #[cfg(test)]
                    order.as_ref().map(|(call, _)| call),
                    #[cfg(feature = "execution-evidence")]
                    &probe,
                    index * chunk_size,
                    chunk,
                    (),
                );
            });
        });
        #[cfg(test)]
        if let Some((call, arm)) = &order {
            finish_dispatch_order_call(
                arm,
                call,
                DispatchEntry::Candidate,
                counters.stats().participating_threads,
            );
        }
        #[cfg(test)]
        {
            counters.stats()
        }
        #[cfg(not(test))]
        {
            DispatchStats::default()
        }
    }

    /// 把独占结果块与独占暂存配对分发；暂存不参与首错选择，全部借用在 join 后归还。
    pub(crate) fn try_for_each_work<'output, I, T, S, F>(
        &self,
        view: super::phase::StepReadView<'_>,
        work: I,
        first_error: &AtomicUsize,
        compute: F,
    ) -> DispatchStats
    where
        I: Iterator<Item = (usize, (&'output mut [DispatchSlot<T>], S))> + Send,
        T: Send + 'output,
        S: Send,
        F: Fn(super::phase::StepReadView<'_>, usize, &mut [DispatchSlot<T>], S) + Sync,
    {
        #[cfg(test)]
        let counters = DispatchCounters::default();
        // 调用方由精确切片构造工作迭代器，下界即单元数。
        #[cfg(test)]
        let order = begin_dispatch_order_call(work.size_hint().0);
        #[cfg(feature = "execution-evidence")]
        let probe = super::execution_evidence::dispatch(matches!(self, Self::Caller));
        match self {
            Self::Caller => {
                for (start, (chunk, scratch)) in work {
                    run_dispatch_chunk(
                        &compute,
                        view,
                        first_error,
                        #[cfg(test)]
                        &counters,
                        #[cfg(test)]
                        None,
                        #[cfg(feature = "execution-evidence")]
                        &probe,
                        start,
                        chunk,
                        scratch,
                    );
                }
            }
            Self::Pool(resources) => {
                // 票据式认领：spawn `worker−1` 个池任务，协调线程与池任务
                // 从共享票据取块直到取完——协调线程不再只算首块后在 scope
                // 末尾空等（机制测量：同场景整步 w2 −18%、w4 −8%、w8 −7%）。
                // 取到票据后仍先查已错位置，跳过语义与完整 join 不变。
                // 锁直接保护切片迭代器：不物化票据容器，热态分发无堆分配。
                let chunks = std::sync::Mutex::new(work.fuse());
                let auxiliaries = resources.pool.current_num_threads() - 1;
                #[cfg(test)]
                note_injections(auxiliaries);
                note_work();
                resources.pool.in_place_scope(|scope| {
                    let compute = &compute;
                    #[cfg(test)]
                    let counters = &counters;
                    #[cfg(test)]
                    let order = &order;
                    #[cfg(feature = "execution-evidence")]
                    let probe = &probe;
                    let chunks = &chunks;
                    macro_rules! claim_chunk {
                        () => {
                            chunks.lock().expect("dispatch ticket chunks").next()
                        };
                    }
                    #[cfg(test)]
                    let full_scan = super::conflict_tick::full_conflict_scan_enabled();
                    for _ in 0..auxiliaries {
                        scope.spawn(move |_| {
                            #[cfg(test)]
                            let _full_scan =
                                super::conflict_tick::inherit_full_conflict_scan(full_scan);
                            loop {
                                let Some((start, (chunk, scratch))) = claim_chunk!() else {
                                    break;
                                };
                                #[cfg(test)]
                                counters.note_ticket_grab();
                                run_dispatch_chunk(
                                    compute,
                                    view,
                                    first_error,
                                    #[cfg(test)]
                                    counters,
                                    #[cfg(test)]
                                    order.as_ref().map(|(call, _)| call),
                                    #[cfg(feature = "execution-evidence")]
                                    probe,
                                    start,
                                    chunk,
                                    scratch,
                                );
                            }
                        });
                    }
                    loop {
                        let Some((start, (chunk, scratch))) = claim_chunk!() else {
                            break;
                        };
                        #[cfg(test)]
                        counters.note_ticket_grab();
                        run_dispatch_chunk(
                            compute,
                            view,
                            first_error,
                            #[cfg(test)]
                            counters,
                            #[cfg(test)]
                            order.as_ref().map(|(call, _)| call),
                            #[cfg(feature = "execution-evidence")]
                            probe,
                            start,
                            chunk,
                            scratch,
                        );
                    }
                });
                #[cfg(test)]
                if let Some((call, arm)) = &order {
                    finish_dispatch_order_call(
                        arm,
                        call,
                        DispatchEntry::Preview,
                        counters.stats().participating_threads,
                    );
                }
            }
        }
        #[cfg(test)]
        {
            counters.stats()
        }
        #[cfg(not(test))]
        {
            DispatchStats::default()
        }
    }
}

pub(crate) struct WorldExecution {
    config: ExecutionConfig,
    resources: ExecutionResources,
    pub(crate) active_plan: ExecutionPlan,
    attempt_epoch: u64,
    usable: bool,
    /// 证据账本：首次进入执行作用域时创建，作用域内挂到协调线程上。
    #[cfg(feature = "execution-evidence")]
    evidence: Option<Box<super::execution_evidence::Ledger>>,
}

pub(crate) enum ExecutionPreparationError {
    Init(ExecutionInitError),
    Plan(ExecutionPlanError),
}

impl WorldExecution {
    pub(crate) fn prepare(
        config: ExecutionConfig,
        state: &WorldState,
    ) -> Result<Self, ExecutionPreparationError> {
        config
            .validate_supported()
            .map_err(ExecutionPreparationError::Init)?;
        let plan = ExecutionPlan::prepare(state, config, state.binding.world_generation)
            .map_err(ExecutionPreparationError::Plan)?;
        Self::start(config, plan).map_err(ExecutionPreparationError::Init)
    }

    fn start(
        config: ExecutionConfig,
        active_plan: ExecutionPlan,
    ) -> Result<Self, ExecutionInitError> {
        let resources = ExecutionResources::start(config)?;
        Ok(Self {
            config,
            resources,
            active_plan,
            attempt_epoch: 0,
            usable: true,
            #[cfg(feature = "execution-evidence")]
            evidence: None,
        })
    }

    pub(crate) const fn config(&self) -> ExecutionConfig {
        self.config
    }

    /// 执行资源能否在协调器上分段并行。
    pub(crate) fn coordinator_parallel(&self) -> bool {
        self.resources.coordinator_parallel()
    }

    pub(crate) const fn assert_usable(&self) {
        assert!(self.usable, "traffic world invalidated by execution panic");
    }

    /// 取走自上次以来的调度证据。
    #[cfg(feature = "execution-evidence")]
    pub(crate) fn take_evidence(&mut self) -> crate::ExecutionEvidence {
        self.evidence.as_deref_mut().map_or_else(
            || super::execution_evidence::Ledger::default().take(),
            super::execution_evidence::Ledger::take,
        )
    }

    /// 执行资源一侧的资源账：worker、线程栈、活动计划与协调器分段缓冲。
    #[cfg(feature = "execution-evidence")]
    pub(crate) fn resource_evidence(&self, state: &WorldState) -> crate::ResourceEvidence {
        let memory = state.retained_memory();
        let (pool_threads, coordinator_scratch_bytes) = match &self.resources {
            ExecutionResources::Caller => (0, 0),
            ExecutionResources::Pool(resources) => (
                resources.pool.current_num_threads(),
                resources.coordinator_scratch_bytes(),
            ),
        };
        crate::ResourceEvidence {
            workers: self.config.worker_count().get(),
            pool_threads: u32::try_from(pool_threads).unwrap_or(u32::MAX),
            worker_stack_requested_bytes: (pool_threads * WORKER_STACK_BYTES) as u64,
            shared_network_bytes: memory.shared_network,
            shared_profile_set_bytes: memory.shared_profile_set,
            binding_bytes: memory.partitions[0],
            committed_bytes: memory.partitions[1],
            derived_bytes: memory.partitions[2],
            workspace_bytes: memory.partitions[3],
            administrative_bytes: memory.partitions[4],
            active_plan_bytes: self.active_plan.retained_bytes() as u64,
            coordinator_scratch_bytes,
        }
    }

    /// 整个作用域在池内运行：每拍只跨池边界一次，拍内各并行段从池线程直接
    /// 派发，不再各自经全局注入队列往返并阻塞调用线程。调用线程只等待。
    pub(crate) fn run<R: Send>(
        &mut self,
        state: &mut WorldState,
        operation: impl FnOnce(&mut WorldState, &ExecutionResources) -> R + Send,
    ) -> R {
        self.assert_usable();
        // 先置为失效；只有作用域完整返回才恢复，包括可重试领域错误的返回。
        self.usable = false;
        self.attempt_epoch = self
            .attempt_epoch
            .checked_add(1)
            .expect("execution attempt epoch exhausted");
        #[cfg(feature = "execution-evidence")]
        let operation = {
            let evidence = &mut self.evidence;
            move |state: &mut WorldState, resources: &ExecutionResources| {
                super::execution_evidence::scoped(evidence, || operation(state, resources))
            }
        };
        match catch_unwind(AssertUnwindSafe(|| {
            self.active_plan.assert_binding(state);
            self.active_plan
                .refresh_workset(state.derived.active_order.len());
            let resources = &self.resources;
            match resources {
                ExecutionResources::Caller => operation(state, resources),
                ExecutionResources::Pool(pool) => {
                    #[cfg(any(test, feature = "placement-fixtures"))]
                    {
                        let hooks = carry_step_hooks();
                        let (result, hooks) = run_awake(&pool.pool, || {
                            hooks();
                            let result =
                                catch_unwind(AssertUnwindSafe(|| operation(state, resources)));
                            (result, carry_step_hooks())
                        });
                        hooks();
                        result.unwrap_or_else(|payload| resume_unwind(payload))
                    }
                    #[cfg(not(any(test, feature = "placement-fixtures")))]
                    run_awake(&pool.pool, || operation(state, resources))
                }
            }
        })) {
            Ok(result) => {
                self.usable = true;
                result
            }
            Err(payload) => resume_unwind(payload),
        }
    }

    #[cfg(test)]
    pub(crate) fn start_private(config: ExecutionConfig, state: &WorldState) -> Self {
        let plan = ExecutionPlan::prepare(state, config, state.binding.world_generation).unwrap();
        let execution = Self::start(config, plan).unwrap();
        // 计量与线程数断言从全部线程实际进入运行循环之后开始。
        if let ExecutionResources::Pool(resources) = &execution.resources {
            resources.pool.broadcast(|_| ());
        }
        execution
    }

    #[cfg(test)]
    pub(crate) fn thread_ids(&self) -> Vec<std::thread::ThreadId> {
        match &self.resources {
            ExecutionResources::Caller => Vec::new(),
            ExecutionResources::Pool(resources) => resources
                ._workers
                .0
                .iter()
                .map(|worker| worker.thread().id())
                .collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn resources(&self) -> &ExecutionResources {
        &self.resources
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static PLAN_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static START_FAILURE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// 池工作线程计数，按建池的测试线程分开记：并发测试各自建池，全局计数会
/// 读到别的测试仍存活的线程（断言失败后又毒化共享测试锁，连带一批失败）。
#[cfg(test)]
#[derive(Default)]
struct WorkerCounters {
    live: std::sync::atomic::AtomicUsize,
    started: std::sync::atomic::AtomicUsize,
}
#[cfg(test)]
thread_local! {
    static WORKER_COUNTERS: std::sync::Arc<WorkerCounters> = std::sync::Arc::default();
}
#[cfg(test)]
pub(crate) static RESOURCE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// 当前测试线程建的池里仍存活的工作线程数。
#[cfg(test)]
pub(crate) fn live_workers() -> usize {
    WORKER_COUNTERS.with(|counters| counters.live.load(std::sync::atomic::Ordering::SeqCst))
}
/// 当前测试线程建的池累计启动过的工作线程数。
#[cfg(test)]
pub(crate) fn worker_starts() -> usize {
    WORKER_COUNTERS.with(|counters| counters.started.load(std::sync::atomic::Ordering::SeqCst))
}
#[cfg(test)]
struct WorkerActivity(std::sync::Arc<WorkerCounters>);
#[cfg(test)]
impl WorkerActivity {
    fn start(counters: std::sync::Arc<WorkerCounters>) -> Self {
        counters
            .live
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        counters
            .started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counters)
    }
}
#[cfg(test)]
impl Drop for WorkerActivity {
    fn drop(&mut self) {
        self.0
            .live
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) fn with_plan_failure<R>(operation: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            PLAN_FAILURE.with(|flag| flag.set(self.0));
        }
    }
    let _reset = Reset(PLAN_FAILURE.with(|flag| flag.replace(true)));
    operation()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::cutover::tests::transaction_tests::{
        revision, source_for, world_with_vehicle,
    };
    use crate::{
        CutoverError, CutoverPreflightLimits, InstallError, LfcaOriginBinding, MigrationPolicyKind,
        NetworkRevisionCutoverDescriptor, SnapshotRestoreError, SnapshotRestoreLimits, TickInput,
        TrafficWorld,
    };
    use std::num::NonZeroU32;
    use std::sync::{
        Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    fn config(workers: u32) -> ExecutionConfig {
        ExecutionConfig::new(NonZeroU32::new(workers).unwrap())
    }

    /// 槽位语义快照：只区分未完成/成功值/完整领域错误/整块跳过，不比较错误内部细节。
    #[derive(Debug, Eq, PartialEq)]
    enum SlotOutcome {
        Pending,
        Done(u64),
        Failed,
        Skipped,
    }

    fn slot_outcomes(slots: &[DispatchSlot<Result<u64, crate::StepError>>]) -> Vec<SlotOutcome> {
        slots
            .iter()
            .map(|slot| match slot {
                DispatchSlot::Pending => SlotOutcome::Pending,
                DispatchSlot::Done(Ok(value)) => SlotOutcome::Done(*value),
                DispatchSlot::Done(Err(_)) => SlotOutcome::Failed,
                DispatchSlot::Skipped => SlotOutcome::Skipped,
            })
            .collect()
    }

    fn expected_done(slot_count: usize) -> Vec<SlotOutcome> {
        (0..slot_count)
            .map(|index| SlotOutcome::Done(4_500 + index as u64))
            .collect()
    }

    /// 构造在 `fail_at` 注入 `NonFiniteMotion` 并把该下标 min-store 进已错位置的
    /// compute；提前返回时同块后缀保持 `Pending`。逐块记录启动与结束，供调用方
    /// 在 join 完成后核对没有悬挂任务。
    fn fail_at_compute<'a>(
        first_error: &'a AtomicUsize,
        started: &'a Mutex<Vec<usize>>,
        finished: &'a Mutex<Vec<usize>>,
        fail_at: usize,
    ) -> impl Fn(
        crate::kernel::phase::StepReadView<'_>,
        usize,
        &mut [DispatchSlot<Result<u64, crate::StepError>>],
    ) + Sync
    + 'a {
        move |view, start, chunk| {
            started.lock().unwrap().push(start);
            let vehicle = view.derived.active_order[0];
            let progress = u64::from(view.vehicle_state(vehicle).unwrap().progress_mm);
            for (offset, slot) in chunk.iter_mut().enumerate() {
                let index = start + offset;
                if index == fail_at {
                    first_error.fetch_min(index, Ordering::SeqCst);
                    *slot = DispatchSlot::Done(Err(crate::StepError::NonFiniteMotion));
                    finished.lock().unwrap().push(start);
                    return;
                }
                *slot = DispatchSlot::Done(Ok(progress + index as u64));
            }
            finished.lock().unwrap().push(start);
        }
    }

    #[test]
    fn physical_work_tickets_cover_disjoint_tail_chunks_without_duplicate_execution() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        for workers in [1, 4] {
            let (mut world, _, _) = world_with_vehicle(true);
            world.execution = WorldExecution::start_private(config(workers), &world.state);
            for per_ticket in [1, 4, MAX_WORKS_PER_TICKET] {
                for count in [0, 1, 16, 17, 33] {
                    let mut output = vec![0_u32; count];
                    let visits: Vec<_> = (0..count).map(|_| AtomicUsize::new(0)).collect();
                    let stats = world.execution.run(&mut world.state, |state, resources| {
                        resources.for_each_work(
                            state.read_view(),
                            output.chunks_mut(1).enumerate(),
                            per_ticket,
                            count,
                            |view, start, row| {
                                assert!(view.vehicle_state(view.derived.active_order[0]).is_some());
                                visits[start].fetch_add(1, Ordering::Relaxed);
                                row[0] = start as u32 + 1;
                            },
                        )
                    });
                    assert_eq!(output, (1..=count as u32).collect::<Vec<_>>());
                    assert!(
                        visits
                            .iter()
                            .all(|visits| visits.load(Ordering::Relaxed) == 1)
                    );
                    assert_eq!(stats.dispatched_chunks, count);
                    assert_eq!(stats.completed_chunks, count);
                    // 递减票据的领取次数只由已领数量决定，可确定性复算。
                    let mut guided = 0;
                    let mut claimed = 0;
                    while claimed < count {
                        claimed += guided_ticket(count, claimed, workers as usize, per_ticket);
                        guided += 1;
                    }
                    assert_eq!(
                        stats.ticket_grabs,
                        if workers == 1 { count } else { guided }
                    );
                }
            }
        }
    }

    #[test]
    fn caller_and_pool_try_dispatch_agree_slot_wise_and_on_semantic_stats() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let slot_count = 9;
        let run = |workers: u32| {
            let (mut world, _, _) = world_with_vehicle(true);
            world.execution = WorldExecution::start_private(config(workers), &world.state);
            let mut output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
                vec![DispatchSlot::Pending; slot_count];
            let first_error = AtomicUsize::new(usize::MAX);
            let barrier = Barrier::new(2);
            let sync_passes = AtomicUsize::new(0);
            let pool_run = workers > 1;
            let stats = world.execution.run(&mut world.state, |state, resources| {
                resources.try_for_each_chunk(
                    state.read_view(),
                    &mut output,
                    &first_error,
                    2,
                    |view, start, chunk| {
                        // 票据认领下单线程可能取完全部块；池运行仅前两次块
                        // 计算用双人屏障强制调用线程与池任务真实会合（恰好
                        // 两名等待者，不会死锁），重叠证据不依赖调度运气。
                        if pool_run && sync_passes.fetch_add(1, Ordering::SeqCst) < 2 {
                            barrier.wait();
                        }
                        let vehicle = view.derived.active_order[0];
                        let progress = u64::from(view.vehicle_state(vehicle).unwrap().progress_mm);
                        for (offset, slot) in chunk.iter_mut().enumerate() {
                            *slot = DispatchSlot::Done(Ok(progress + (start + offset) as u64));
                        }
                    },
                )
            });
            let outcomes = slot_outcomes(&output);
            drop(world);
            (outcomes, stats)
        };
        let (caller_slots, caller_stats) = run(1);
        let (pool_slots, pool_stats) = run(4);
        assert_eq!(caller_slots, expected_done(slot_count));
        assert_eq!(caller_slots, pool_slots);
        assert_eq!(caller_stats.dispatched_chunks, pool_stats.dispatched_chunks);
        assert_eq!(caller_stats.completed_chunks, pool_stats.completed_chunks);
        assert_eq!(caller_stats.skipped_chunks, pool_stats.skipped_chunks);
        assert_eq!(caller_stats.extra_work_chunks, pool_stats.extra_work_chunks);
        assert_eq!(caller_stats.dispatched_chunks, 5);
        assert_eq!(caller_stats.completed_chunks, 5);
        assert_eq!(caller_stats.skipped_chunks, 0);
        assert_eq!(caller_stats.extra_work_chunks, 0);
        assert_eq!(caller_stats.participating_threads, 1);
        assert!(pool_stats.participating_threads >= 2);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn try_dispatch_skips_later_chunks_and_counts_extra_work_after_join() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let fail_at = 6_usize;
        let first_error = AtomicUsize::new(usize::MAX);
        let started = Mutex::new(Vec::new());
        let finished = Mutex::new(Vec::new());
        let mut expected = expected_done(16);
        expected[fail_at] = SlotOutcome::Failed;
        expected[fail_at + 1] = SlotOutcome::Pending;
        for slot in &mut expected[8..] {
            *slot = SlotOutcome::Skipped;
        }
        let (mut caller_world, _, _) = world_with_vehicle(true);
        caller_world.execution = WorldExecution::start_private(config(1), &caller_world.state);
        let mut caller_output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
            vec![DispatchSlot::Pending; 16];
        let caller_stats =
            caller_world
                .execution
                .run(&mut caller_world.state, |state, resources| {
                    resources.try_for_each_chunk(
                        state.read_view(),
                        &mut caller_output,
                        &first_error,
                        4,
                        fail_at_compute(&first_error, &started, &finished, fail_at),
                    )
                });
        assert_eq!(slot_outcomes(&caller_output), expected);
        assert_eq!(first_error.load(Ordering::SeqCst), fail_at);
        assert_eq!(*started.lock().unwrap(), vec![0, 4]);
        assert_eq!(*finished.lock().unwrap(), vec![0, 4]);
        assert_eq!(caller_stats.dispatched_chunks, 2);
        assert_eq!(caller_stats.completed_chunks, 1);
        assert_eq!(caller_stats.skipped_chunks, 2);
        assert_eq!(caller_stats.extra_work_chunks, 0);
        assert_eq!(caller_stats.participating_threads, 1);

        // 复用已错位置（仍为 6）：池内起点晚于 6 的块确定整块跳过且 compute 未执行，
        // 起点更早的两块以错误后多做工作执行，完整 join 后 started == finished。
        let (mut pool_world, _, _) = world_with_vehicle(true);
        pool_world.execution = WorldExecution::start_private(config(4), &pool_world.state);
        let mut pool_output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
            vec![DispatchSlot::Pending; 16];
        let pool_stats = pool_world
            .execution
            .run(&mut pool_world.state, |state, resources| {
                resources.try_for_each_chunk(
                    state.read_view(),
                    &mut pool_output,
                    &first_error,
                    4,
                    fail_at_compute(&first_error, &started, &finished, fail_at),
                )
            });
        assert_eq!(slot_outcomes(&pool_output), expected);
        assert_eq!(first_error.load(Ordering::SeqCst), fail_at);
        let mut started_starts = started.into_inner().unwrap();
        started_starts.sort_unstable();
        assert_eq!(started_starts, vec![0, 0, 4, 4]);
        let mut finished_starts = finished.into_inner().unwrap();
        finished_starts.sort_unstable();
        assert_eq!(finished_starts, started_starts);
        assert_eq!(pool_stats.dispatched_chunks, 2);
        assert_eq!(pool_stats.completed_chunks, 1);
        assert_eq!(pool_stats.skipped_chunks, 2);
        assert_eq!(pool_stats.extra_work_chunks, 2);
        drop(caller_world);
        drop(pool_world);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn try_dispatch_covers_chunk_counts_around_threads_and_edge_outputs() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        for workers in [1, 4] {
            let (mut world, _, _) = world_with_vehicle(true);
            world.execution = WorldExecution::start_private(config(workers), &world.state);
            for (slot_count, chunk_size) in [
                (0_usize, 1_usize),
                (1, 1),
                (1, 4),
                (4, 4),
                (4, 2),
                (17, 2),
                (16, 4),
            ] {
                let mut output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
                    vec![DispatchSlot::Pending; slot_count];
                let first_error = AtomicUsize::new(usize::MAX);
                let stats = world.execution.run(&mut world.state, |state, resources| {
                    resources.try_for_each_chunk(
                        state.read_view(),
                        &mut output,
                        &first_error,
                        chunk_size,
                        |view, start, chunk| {
                            let vehicle = view.derived.active_order[0];
                            let progress =
                                u64::from(view.vehicle_state(vehicle).unwrap().progress_mm);
                            for (offset, slot) in chunk.iter_mut().enumerate() {
                                *slot = DispatchSlot::Done(Ok(progress + (start + offset) as u64));
                            }
                        },
                    )
                });
                let expected_chunks = slot_count.div_ceil(chunk_size);
                let context = format!("workers {workers}, slots {slot_count}, chunk {chunk_size}");
                assert_eq!(
                    slot_outcomes(&output),
                    expected_done(slot_count),
                    "{context}"
                );
                assert_eq!(stats.dispatched_chunks, expected_chunks, "{context}");
                assert_eq!(stats.completed_chunks, expected_chunks, "{context}");
                assert_eq!(stats.skipped_chunks, 0, "{context}");
                assert_eq!(stats.extra_work_chunks, 0, "{context}");
                assert!(stats.participating_threads <= workers as usize, "{context}");
                assert!(
                    stats.participating_threads >= usize::from(slot_count > 0),
                    "{context}"
                );
            }
            drop(world);
        }
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn try_dispatch_runs_chunks_on_overlapping_real_threads() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (mut world, _, _) = world_with_vehicle(true);
        world.execution = WorldExecution::start_private(config(4), &world.state);
        let ids = world.execution.thread_ids();
        // 前 4 块用屏障强制池内协调线程与 3 个 worker 同拍重叠；后 4 块不加门，
        // 避免协调线程算完首块后在 scope join 等待、第二波永远凑不齐 4 方而死锁。
        let overlap = Barrier::new(4);
        let visited = Mutex::new(Vec::new());
        let mut output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
            vec![DispatchSlot::Pending; 8];
        let first_error = AtomicUsize::new(usize::MAX);
        let stats = world.execution.run(&mut world.state, |state, resources| {
            resources.try_for_each_chunk(
                state.read_view(),
                &mut output,
                &first_error,
                1,
                |view, index, chunk| {
                    if index < 4 {
                        overlap.wait();
                    }
                    visited.lock().unwrap().push(std::thread::current().id());
                    let vehicle = view.derived.active_order[0];
                    let progress = u64::from(view.vehicle_state(vehicle).unwrap().progress_mm);
                    chunk[0] = DispatchSlot::Done(Ok(progress + index as u64));
                },
            )
        });
        assert_eq!(slot_outcomes(&output), expected_done(8));
        assert!(stats.participating_threads >= 2);
        assert!(stats.participating_threads <= world.execution.resources.dispatch_threads());
        let visited: std::collections::HashSet<_> =
            visited.into_inner().unwrap().into_iter().collect();
        // 拍在池内运行：调用线程只等待，全部计算落在池线程上。
        assert!(!visited.contains(&std::thread::current().id()));
        assert!(ids.iter().all(|id| visited.contains(id)));
        drop(world);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn try_dispatch_error_keeps_done_prefix_and_pending_suffix_within_chunk() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let fail_at = 2_usize;
        let first_error = AtomicUsize::new(usize::MAX);
        let started = Mutex::new(Vec::new());
        let finished = Mutex::new(Vec::new());
        let (mut caller_world, _, _) = world_with_vehicle(true);
        caller_world.execution = WorldExecution::start_private(config(1), &caller_world.state);
        let mut caller_output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
            vec![DispatchSlot::Pending; 6];
        let caller_stats =
            caller_world
                .execution
                .run(&mut caller_world.state, |state, resources| {
                    resources.try_for_each_chunk(
                        state.read_view(),
                        &mut caller_output,
                        &first_error,
                        6,
                        fail_at_compute(&first_error, &started, &finished, fail_at),
                    )
                });
        let mut expected = expected_done(6);
        expected[fail_at] = SlotOutcome::Failed;
        for slot in &mut expected[fail_at + 1..] {
            *slot = SlotOutcome::Pending;
        }
        assert_eq!(slot_outcomes(&caller_output), expected);
        assert_eq!(caller_stats.dispatched_chunks, 1);
        assert_eq!(caller_stats.completed_chunks, 0);
        assert_eq!(caller_stats.skipped_chunks, 0);
        assert_eq!(caller_stats.extra_work_chunks, 0);

        // 已错位置 2 已存在：池内同块后缀保持 Pending，起点更晚的整块跳过。
        let (mut pool_world, _, _) = world_with_vehicle(true);
        pool_world.execution = WorldExecution::start_private(config(4), &pool_world.state);
        let mut pool_output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
            vec![DispatchSlot::Pending; 8];
        let pool_stats = pool_world
            .execution
            .run(&mut pool_world.state, |state, resources| {
                resources.try_for_each_chunk(
                    state.read_view(),
                    &mut pool_output,
                    &first_error,
                    2,
                    fail_at_compute(&first_error, &started, &finished, fail_at),
                )
            });
        let mut expected = expected_done(8);
        expected[fail_at] = SlotOutcome::Failed;
        expected[fail_at + 1] = SlotOutcome::Pending;
        for slot in &mut expected[4..] {
            *slot = SlotOutcome::Skipped;
        }
        assert_eq!(slot_outcomes(&pool_output), expected);
        assert_eq!(first_error.load(Ordering::SeqCst), fail_at);
        assert_eq!(pool_stats.dispatched_chunks, 2);
        assert_eq!(pool_stats.completed_chunks, 1);
        assert_eq!(pool_stats.skipped_chunks, 2);
        assert_eq!(pool_stats.extra_work_chunks, 2);
        let mut started_starts = started.into_inner().unwrap();
        started_starts.sort_unstable();
        assert_eq!(started_starts, vec![0, 0, 2]);
        let mut finished_starts = finished.into_inner().unwrap();
        finished_starts.sort_unstable();
        assert_eq!(finished_starts, started_starts);
        drop(caller_world);
        drop(pool_world);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn try_dispatch_concurrent_errors_min_store_earliest_position() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (mut world, _, _) = world_with_vehicle(true);
        world.execution = WorldExecution::start_private(config(4), &world.state);
        // 三个并发错误的完成置换：14 先存、11 后存、6 最后存，最早已错位置必须收束到 6。
        let stored_14 = Barrier::new(2);
        let stored_11 = Barrier::new(2);
        let first_error = AtomicUsize::new(usize::MAX);
        let mut output: Vec<DispatchSlot<Result<u64, crate::StepError>>> =
            vec![DispatchSlot::Pending; 16];
        let stats = world.execution.run(&mut world.state, |state, resources| {
            resources.try_for_each_chunk(
                state.read_view(),
                &mut output,
                &first_error,
                4,
                |view, start, chunk| {
                    let fail_at = match start {
                        4 => Some(6_usize),
                        8 => Some(11),
                        12 => Some(14),
                        _ => None,
                    };
                    if start == 4 {
                        stored_11.wait();
                    } else if start == 8 {
                        stored_14.wait();
                    }
                    let vehicle = view.derived.active_order[0];
                    let progress = u64::from(view.vehicle_state(vehicle).unwrap().progress_mm);
                    for (offset, slot) in chunk.iter_mut().enumerate() {
                        let index = start + offset;
                        if Some(index) == fail_at {
                            first_error.fetch_min(index, Ordering::SeqCst);
                            if start == 8 {
                                stored_11.wait();
                            } else if start == 12 {
                                stored_14.wait();
                            }
                            *slot = DispatchSlot::Done(Err(crate::StepError::NonFiniteMotion));
                            return;
                        }
                        *slot = DispatchSlot::Done(Ok(progress + index as u64));
                    }
                },
            )
        });
        assert_eq!(first_error.load(Ordering::SeqCst), 6);
        let mut expected = expected_done(16);
        expected[6] = SlotOutcome::Failed;
        expected[7] = SlotOutcome::Pending;
        expected[11] = SlotOutcome::Failed;
        expected[14] = SlotOutcome::Failed;
        expected[15] = SlotOutcome::Pending;
        assert_eq!(slot_outcomes(&output), expected);
        assert_eq!(stats.dispatched_chunks, 4);
        // completed 计全部槽位均到达 Done 的块：首块全 Ok，块 8..12 末槽 Done(Err)。
        assert_eq!(stats.completed_chunks, 2);
        assert_eq!(stats.skipped_chunks, 0);
        drop(world);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn partial_start_and_drop_join_real_threads_and_worker_one_stays_inline() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let started = worker_starts();
        drop(ExecutionResources::start(config(1)).unwrap());
        assert_eq!(worker_starts(), started);
        START_FAILURE.with(|fail| fail.set(Some(2)));
        let failed = ExecutionResources::start(config(5));
        START_FAILURE.with(|fail| fail.set(None));
        assert!(matches!(failed, Err(ExecutionInitError::WorkerStartFailed)));
        assert_eq!(worker_starts() - started, 2);
        assert_eq!(live_workers(), 0);
        let resources = ExecutionResources::start(config(4)).unwrap();
        drop(resources);
        assert_eq!(worker_starts() - started, 6);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn persistent_workers_borrow_real_views_and_return_exclusive_outputs() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (mut world, _, _) = world_with_vehicle(true);
        world.execution = WorldExecution::start_private(config(4), &world.state);
        let ids = world.execution.thread_ids();
        let mut output = [0_u64; 4];
        for _ in 0..2 {
            let barrier = Barrier::new(4);
            let visited = Mutex::new(Vec::new());
            world.execution.run(&mut world.state, |state, resources| {
                resources.for_each_chunk(
                    state.read_view(),
                    &mut output,
                    1,
                    |view, index, chunk| {
                        barrier.wait();
                        let vehicle = view.committed.live_order[0];
                        chunk[0] = u64::from(view.vehicle_state(vehicle).unwrap().progress_mm)
                            + index as u64;
                        visited.lock().unwrap().push(std::thread::current().id());
                    },
                );
            });
            let visited: std::collections::HashSet<_> =
                visited.into_inner().unwrap().into_iter().collect();
            assert_eq!(visited.len(), 4);
            assert!(!visited.contains(&std::thread::current().id()));
            assert!(ids.iter().all(|id| visited.contains(id)));
            assert_eq!(output, [4_500, 4_501, 4_502, 4_503]);
        }
        assert_eq!(world.execution.attempt_epoch, 2);
        assert_eq!(world.execution.thread_ids(), ids);
        drop(world);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn panic_joins_all_tasks_invalidates_world_and_drop_joins_workers() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        for panic_index in [0, 2] {
            let (mut world, route, _) = world_with_vehicle(true);
            world.execution = WorldExecution::start_private(config(4), &world.state);
            let completed = AtomicUsize::new(0);
            let barrier = Barrier::new(4);
            let result = catch_unwind(AssertUnwindSafe(|| {
                world.execution.run(&mut world.state, |state, resources| {
                    let mut output = [0; 4];
                    resources.for_each_chunk(state.read_view(), &mut output, 1, |_, index, _| {
                        barrier.wait();
                        assert_ne!(index, panic_index, "injected execution panic");
                        completed.fetch_add(1, Ordering::SeqCst);
                    });
                });
            }));
            assert!(result.is_err());
            assert_eq!(completed.load(Ordering::SeqCst), 3);
            assert!(!world.execution.usable);
            assert!(catch_unwind(AssertUnwindSafe(|| world.step(TickInput::new(100)))).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| world.remove_route(route))).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| world.capture_snapshot())).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| world.world_binding())).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| world.execution_config())).is_err());
            drop(world);
            assert_eq!(live_workers(), 0);
        }
    }

    #[test]
    fn panic_drains_submitted_tasks_waiting_in_private_queue() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (mut world, _, _) = world_with_vehicle(true);
        world.execution = WorldExecution::start_private(config(2), &world.state);
        let first_pair = Barrier::new(2);
        let release_on_unwind = Mutex::new(());
        let started = AtomicUsize::new(0);
        let auxiliary_started = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        let queued_at_panic = AtomicUsize::new(0);
        let mut output = [usize::MAX; 16];
        let result = catch_unwind(AssertUnwindSafe(|| {
            world.execution.run(&mut world.state, |state, resources| {
                resources.for_each_chunk(state.read_view(), &mut output, 1, |_, index, chunk| {
                    started.fetch_add(1, Ordering::SeqCst);
                    if index == 0 {
                        let _until_unwind = release_on_unwind.lock().unwrap();
                        first_pair.wait();
                        queued_at_panic
                            .store(16 - started.load(Ordering::SeqCst), Ordering::SeqCst);
                        panic!("queued-task panic");
                    }
                    if auxiliary_started.fetch_add(1, Ordering::SeqCst) == 0 {
                        first_pair.wait();
                        // 仅首个辅助任务参与握手；调用线程 unwind 才释放其余队列。
                        drop(
                            release_on_unwind
                                .lock()
                                .unwrap_or_else(|error| error.into_inner()),
                        );
                    }
                    chunk[0] = index;
                    completed.fetch_add(1, Ordering::SeqCst);
                });
            });
        }));
        assert!(result.is_err());
        assert_eq!(queued_at_panic.load(Ordering::SeqCst), 14);
        assert_eq!(started.load(Ordering::SeqCst), output.len());
        assert_eq!(completed.load(Ordering::SeqCst), output.len() - 1);
        assert_eq!(output[0], usize::MAX);
        assert!(
            output
                .iter()
                .enumerate()
                .skip(1)
                .all(|(index, value)| *value == index)
        );
        assert!(catch_unwind(AssertUnwindSafe(|| world.execution_config())).is_err());
        let settled_output = output;
        drop(world);
        assert_eq!(live_workers(), 0);
        assert_eq!(output, settled_output);
        assert_eq!(completed.load(Ordering::SeqCst), 15);
    }

    #[test]
    fn workset_ranges_cover_empty_uneven_growing_and_shrinking_inputs() {
        let (world, _, _) = world_with_vehicle(true);
        for workers in [1, 2, 3, 4, 8] {
            let mut plan =
                ExecutionPlan::prepare(&world.state, config(workers), world.world_generation())
                    .unwrap();
            for count in [0, 1, 2, 3, 7, 8, 17, 4, 1, 0, usize::MAX, 0] {
                plan.refresh_workset(count);
                assert_eq!(plan.ranges.len(), workers as usize);
                let mut end = 0;
                let mut smallest = usize::MAX;
                let mut largest = 0;
                for range in &plan.ranges {
                    assert_eq!(range.start, end);
                    assert!(range.start <= range.end && range.end <= count);
                    let length = range.end - range.start;
                    smallest = smallest.min(length);
                    largest = largest.max(length);
                    end = range.end;
                }
                assert_eq!(end, count);
                assert!(largest - smallest <= 1);
                if count <= 17 {
                    let mut visits = vec![0; count];
                    for range in &plan.ranges {
                        for index in range.clone() {
                            *visits.get_mut(index).unwrap() += 1;
                        }
                    }
                    assert!(visits.iter().all(|count| *count == 1));
                }
            }
        }
    }

    #[test]
    fn unchanged_workset_length_reads_current_vehicle_order() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (mut world, route, first) = world_with_vehicle(true);
        let edge = world.route_edges(route).unwrap()[0];
        let second_progress = world.traffic().lane_lengths_millimetres()[edge.index()];
        let second = world
            .spawn_vehicle(
                crate::VehicleSpawnInput::new(
                    laneflow_static_contract::VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    second_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .unwrap();
        world.execution = WorldExecution::start_private(config(2), &world.state);
        let ranges = world.execution.active_plan.ranges.clone();
        for expected in [
            [Some((first, 4_500)), Some((second, second_progress))],
            [Some((second, second_progress)), Some((first, 4_500))],
        ] {
            let mut output = [None; 2];
            world.execution.run(&mut world.state, |state, resources| {
                resources.for_each_chunk(
                    state.read_view(),
                    &mut output,
                    1,
                    |view, index, chunk| {
                        let handle = view.derived.active_order[index];
                        chunk[0] = Some((handle, view.vehicle_state(handle).unwrap().progress_mm));
                    },
                );
            });
            assert_eq!(world.execution.active_plan.ranges, ranges);
            assert_eq!(output, expected);
            world.state.committed.live_order.reverse();
            world.state.rebuild_active_order();
        }
        drop(world);
        assert_eq!(live_workers(), 0);
    }

    #[test]
    fn retry_on_same_committed_tick_uses_a_new_attempt_and_keeps_world_usable() {
        let (mut world, _, _) = world_with_vehicle(true);
        let tick = world.tick_index();
        let before = crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                world.step(TickInput::new(101)),
                Err(crate::StepError::DeltaMismatch { .. })
            ));
            assert_eq!(world.tick_index(), tick);
            assert_eq!(
                before,
                crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap()
            );
        }
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(world.tick_index(), tick + 1);
        assert_eq!(world.execution.attempt_epoch, 3);
    }

    #[test]
    fn plan_failure_is_after_traffic_validation_and_before_resource_start() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (world, _, _) = world_with_vehicle(true);
        let started = worker_starts();
        let install = |execution| {
            TrafficWorld::install(crate::WorldInstallInput {
                profiles: world.profiles().profile_set().clone(),
                revision: world.revision(),
                config: world.config(),
                execution,
                source: world.committed_source().clone(),
                world_id: world.world_id(),
                policy_selection: world.policy_selection(),
            })
        };
        assert!(matches!(
            with_plan_failure(|| install(config(1))),
            Err(InstallError::ExecutionPlan(
                ExecutionPlanError::ReservationFailed
            ))
        ));
        // 能力校验先于计划准备：超上限数量仍被拒，不触发计划注入。
        assert!(matches!(
            with_plan_failure(|| install(config(17))),
            Err(InstallError::ExecutionInit(
                ExecutionInitError::UnsupportedWorkerCount {
                    requested: 17,
                    max_supported: 16,
                }
            ))
        ));
        let bytes = crate::encode_lfrs(&world.capture_snapshot().unwrap());
        let restore = |bytes: &[u8]| {
            crate::restore_lfrs(
                bytes,
                world.revision(),
                world.profiles().profile_set().clone(),
                world.committed_source().clone(),
                world.config(),
                config(1),
                SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
            )
        };
        assert!(matches!(
            with_plan_failure(|| restore(&bytes)),
            Err(SnapshotRestoreError::ExecutionPlan(
                ExecutionPlanError::ReservationFailed
            ))
        ));
        assert!(!matches!(
            with_plan_failure(|| restore(&bytes[..8])),
            Err(SnapshotRestoreError::ExecutionPlan(_))
        ));
        let restored = restore(&bytes).unwrap();
        restored
            .world()
            .execution
            .active_plan
            .assert_binding(&restored.world().state);
        assert_eq!(restored.world().execution.active_plan.ranges.len(), 1);
        assert_eq!(restored.world().execution.active_plan.ranges[0], 0..1);
        assert_eq!(worker_starts(), started);
    }

    #[test]
    fn same_revision_plan_failure_preserves_root_plan_resources_and_then_promotes() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let (mut world, _, _) = world_with_vehicle(true);
        world.execution = WorldExecution::start_private(config(3), &world.state);
        let ids = world.execution.thread_ids();
        let before_root = world.revision();
        let before_generation = world.world_generation();
        let before = crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        let target = revision(false);
        let descriptor = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*before_root.canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(*target.canonical_origin()),
            None,
            MigrationPolicyKind::SameRevisionRestore,
            world.world_binding(),
        );
        let source = source_for(*target.canonical_origin(), "fixture://execution-plan");
        let result = with_plan_failure(|| {
            world.cutover_same_revision(
                Arc::clone(&target),
                source.clone(),
                &descriptor,
                &CutoverPreflightLimits::new(1_048_576),
            )
        });
        assert_eq!(
            result.unwrap_err(),
            CutoverError::ExecutionPlan(ExecutionPlanError::ReservationFailed)
        );
        assert!(Arc::ptr_eq(&world.revision(), &before_root));
        assert_eq!(world.world_generation(), before_generation);
        assert_eq!(
            before,
            crate::deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap()
        );
        world.execution.active_plan.assert_binding(&world.state);
        let _events = world
            .cutover_same_revision(
                Arc::clone(&target),
                source,
                &descriptor,
                &CutoverPreflightLimits::new(1_048_576),
            )
            .unwrap();
        assert_eq!(world.execution.thread_ids(), ids);
        world.execution.active_plan.assert_binding(&world.state);
        world.step(TickInput::new(100)).unwrap();
        assert!(Arc::ptr_eq(&world.execution.active_plan.root, &target));
    }
}
