use std::{fmt, num::NonZeroU64};

use laneflow_static_network::{SharedNetworkRevision, vehicle::MeasurementBudget};

use crate::{
    Action, Baseline, Cancellation, CoverageRow, Execution, FullNetwork, Key, Limits, MotionReport,
    SearchSummary, Selection, Strategy, Trial, Update, Verdict, Witness, control, coverage, motion,
    reuse,
    scope::{self, Catalog},
};

/// 独立试算须按稳定键严格递增。关闭时不需要车型、轨迹或预算。
#[derive(Clone, Copy, Debug, Default)]
pub enum Request<'a> {
    #[default]
    Disabled,
    Trials(&'a [Trial<'a>]),
    /// 从当前候选展开基本覆盖，再逐工况核对完整运动。
    Full(&'a FullNetwork<'a>),
    /// 用稳定道路身份及车型载荷筛选完整行程，保留范围内的基本覆盖要求。
    Selected(&'a Selection<'a>),
}

/// 整份报告的处理条件。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Condition {
    #[default]
    ReportOnly,
    BlockOnFailure,
    RequirePass,
}

/// 仅表示当前附加检查的处理建议。独立试算没有路网基本覆盖证据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Continue,
    Warn,
    Confirm,
    Block,
}

/// 请求无效或整批不能交付。没有可供提交判断的部分报告。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidInput(Key),
    Binding(Key),
    Capability(Key),
    InvalidManifest,
    InvalidSelection,
    WrongBaseline,
    InvalidExclusion,
    Budget,
    Allocation,
    Cancelled,
    Stale,
    DisabledCondition,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(k) => write!(f, "工况输入无效 {k:?}"),
            Self::Binding(k) => write!(f, "工况与修订、走廊或框架不匹配 {k:?}"),
            Self::Capability(k) => write!(f, "主动调姿能力与工况不匹配 {k:?}"),
            Self::InvalidSelection => f.write_str("指定范围为空、重复、乱序或目标不存在"),
            Self::WrongBaseline => f.write_str("旧报告与明确指定的基线修订不匹配"),
            Self::InvalidManifest => f.write_str("行程、覆盖要求或试算清单无效"),
            Self::InvalidExclusion => f.write_str("排除须按本报告的缺口顺序逐项确认并说明理由"),
            Self::Budget => f.write_str("工况、工作或报告额度超限"),
            Self::Allocation => f.write_str("无法分配完整报告"),
            Self::Cancelled => f.write_str("本次分析已取消"),
            Self::Stale => f.write_str("报告已不属于当前候选和请求"),
            Self::DisabledCondition => f.write_str("关闭分析时只允许仅报告"),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportLimit {
    Rows,
    Bytes,
}

/// 所选策略实际核对的运动范围。试探未命中不能证明整个允许域不可达。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    FixedReference,
    ReferenceWitness,
    ControlledWitness,
    Excluded,
    Incomplete,
    WorkLimit,
    ReportLimit,
}

/// 每工况固定状态。明细超限时撤销该项全部证据，保留原因和实际用量。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrialReport {
    pub key: Key,
    pub search: Search,
    pub control: SearchSummary,
    pub reference: Verdict,
    pub selected: Verdict,
    /// 首次无法在真实路网上绑定的经过。其他工况已覆盖该边也不能为本工况补证。
    pub unbound_visit: Option<usize>,
    pub report_limit: Option<ReportLimit>,
    pub work: u32,
    start: usize,
    count: usize,
}

/// 在“已证失败时阻止提交”条件下，须逐项核对的继续理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmationReason {
    ReferenceViolation,
    ReferenceUnproven,
    ReportLimit(ReportLimit),
}

/// 原行绑定工况、策略与核对规则。相同内容的其他报告行不能替代它。
#[derive(Clone, Copy, Debug)]
pub struct Confirmation<'a> {
    /// 在当前报告中的下标，可直接查询 [`Report::motions`] 和 [`Report::execution`]。
    pub index: usize,
    pub row: &'a TrialReport,
    pub reason: ConfirmationReason,
}

impl PartialEq for Confirmation<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
            && std::ptr::eq(self.row, other.row)
            && self.reason == other.reason
    }
}

impl Eq for Confirmation<'_> {}

impl TrialReport {
    fn confirmation_reason(&self, strategy: Strategy<'_>) -> Option<ConfirmationReason> {
        if let Some(limit) = self.report_limit {
            return Some(ConfirmationReason::ReportLimit(limit));
        }
        if !matches!(strategy, Strategy::VariableBody(_)) || self.selected != Verdict::Unproven {
            return None;
        }
        match self.reference {
            Verdict::Fail => Some(ConfirmationReason::ReferenceViolation),
            Verdict::Unproven => Some(ConfirmationReason::ReferenceUnproven),
            Verdict::Pass => None,
        }
    }
}

/// 对当前报告中一项缺口的明确排除。范围由原行的车型载荷和覆盖要求确定。
#[derive(Clone, Copy, Debug)]
pub struct GapExclusion<'a> {
    pub row: &'a CoverageRow,
    pub rule_version: NonZeroU64,
    pub reason: &'a str,
}

/// 只适用于剩余范围的提交条件判断。保留匹配行和理由，不更改原报告或任何运动裁决。
#[derive(Debug)]
pub struct ReducedScope<'a> {
    decision: Decision,
    exclusions: &'a [GapExclusion<'a>],
}

impl<'a> ReducedScope<'a> {
    #[must_use]
    pub fn decision(&self) -> Decision {
        self.decision
    }
    #[must_use]
    pub fn exclusions(&self) -> &'a [GapExclusion<'a>] {
        self.exclusions
    }
}

/// 通过不可变借用绑定当前修订、清单、能力及版本。没有接收外部裁决或拼接报告的入口。
pub struct Report<'a> {
    pub(crate) network: &'a SharedNetworkRevision,
    pub(crate) request: Request<'a>,
    pub(crate) entries: Vec<TrialReport>,
    pub(crate) catalog: Catalog,
    pub(crate) execution: Vec<Execution>,
    pub(crate) update: Update,
    pub(crate) rule_version: u32,
    evidence: Vec<MotionReport<'a>>,
    coverage: Vec<CoverageRow>,
    pub(crate) reserved: Reservation,
}

impl fmt::Debug for Report<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Report")
            .field("revision", &self.network.network_revision())
            .field("entries", &self.entries)
            .field("evidence", &self.evidence)
            .finish_non_exhaustive()
    }
}

impl<'a> Report<'a> {
    /// 本版按稳定身份筛选行程并核实跨修订依赖及跨走廊实体。
    pub const RULE_VERSION: u32 = 4;

    #[must_use]
    pub fn rule_version(&self) -> u32 {
        self.rule_version
    }

    /// 区分冷算、因缺少依据而全量回退、完整基线上按受影响范围更新。
    #[must_use]
    pub fn update(&self) -> Update {
        self.update
    }

    /// 与 entries 同序，另列输入位置、变更依据和实际求证工作。
    #[must_use]
    pub fn execution(&self) -> &[Execution] {
        &self.execution
    }

    /// 全网和指定范围请求均产生覆盖行。行程已有对应项不表示所选策略已证通过。
    #[must_use]
    pub fn coverage(&self) -> &[CoverageRow] {
        &self.coverage
    }

    /// 借用原请求，保留各行程、车型与载荷的来源、适用域及未核对的条件。
    #[must_use]
    pub fn request(&self) -> Request<'a> {
        self.request
    }

    /// 工况按输入顺序返回。关闭时没有工况行。
    #[must_use]
    pub fn entries(&self) -> &[TrialReport] {
        &self.entries
    }

    /// 核对过的整程运动。首项为参考姿态，第二项（如有）为选中或最后一次核对的调姿运动。
    #[must_use]
    pub fn motions(&self, index: usize) -> Option<&[MotionReport<'a>]> {
        let row = self.entries.get(index)?;
        self.evidence.get(row.start..row.start + row.count)
    }

    /// 对原报告重作处理判断。独立试算始终缺少路网基本覆盖。
    ///
    /// # Errors
    /// 候选或清单换代以及关闭时请求阻止提交均拒绝。
    pub fn assess(
        &self,
        current: &SharedNetworkRevision,
        request: Request<'_>,
        condition: Condition,
    ) -> Result<Decision, Error> {
        self.evaluate(current, request, condition, &[])
    }

    /// 逐条确认仅从范围中排除覆盖缺口。按报告行序传入，未确认的缺口继续生效。
    ///
    /// # Errors
    /// 除原报告绑定检查外，拒绝空列表、重复、乱序、空理由、超限及来自另一份报告的行。
    pub fn assess_excluding<'r>(
        &'r self,
        current: &SharedNetworkRevision,
        request: Request<'_>,
        condition: Condition,
        exclusions: &'r [GapExclusion<'r>],
    ) -> Result<ReducedScope<'r>, Error> {
        if exclusions.is_empty() || !matches!(self.request, Request::Full(_) | Request::Selected(_))
        {
            return Err(Error::InvalidExclusion);
        }
        let decision = self.evaluate(current, request, condition, exclusions)?;
        Ok(ReducedScope {
            decision,
            exclusions,
        })
    }

    /// 按报告顺序列出需明确确认的工况。已证失败优先，即使确认全部工况也不能抵消失败。
    pub fn confirmations(&self) -> impl Iterator<Item = Confirmation<'_>> {
        let trials = match self.request {
            Request::Disabled => &[][..],
            Request::Trials(trials) => trials,
            Request::Full(plan) => plan.trials,
            Request::Selected(selection) => selection.plan.trials,
        };
        self.execution
            .iter()
            .zip(&self.entries)
            .enumerate()
            .filter_map(move |(index, (execution, row))| {
                let reason = row.confirmation_reason(trials[execution.input_index].strategy)?;
                Some(Confirmation { index, row, reason })
            })
    }

    fn remaining_gaps(&self, exclusions: &[GapExclusion<'_>]) -> Result<bool, Error> {
        let mut reservation = self.reserved;
        reservation.public::<GapExclusion<'_>>(exclusions.len())?;
        let mut pending = exclusions.iter().peekable();
        let mut gap = self.coverage.is_empty();
        for row in self.coverage.iter().filter(|r| r.is_gap()) {
            if let Some(e) = pending.next_if(|e| std::ptr::eq(e.row, row)) {
                reservation.add_bytes(e.reason.len())?;
                if e.reason.trim().is_empty() {
                    return Err(Error::InvalidExclusion);
                }
            } else {
                gap = true;
            }
        }
        if pending.next().is_some() {
            return Err(Error::InvalidExclusion);
        }
        Ok(gap)
    }

    fn evaluate(
        &self,
        current: &SharedNetworkRevision,
        request: Request<'_>,
        condition: Condition,
        exclusions: &[GapExclusion<'_>],
    ) -> Result<Decision, Error> {
        if !std::ptr::eq(self.network, current) {
            return Err(Error::Stale);
        }
        let (trials, gap) = match (self.request, request) {
            (Request::Disabled, Request::Disabled) => {
                if condition != Condition::ReportOnly {
                    return Err(Error::DisabledCondition);
                }
                return Ok(Decision::Continue);
            }
            (Request::Trials(a), Request::Trials(b)) if std::ptr::eq(a, b) => (a, true),
            (Request::Full(a), Request::Full(b)) if std::ptr::eq(a, b) => {
                (a.trials, self.remaining_gaps(exclusions)?)
            }
            (Request::Selected(a), Request::Selected(b)) if std::ptr::eq(a, b) => {
                (a.plan.trials, self.remaining_gaps(exclusions)?)
            }
            _ => return Err(Error::Stale),
        };
        let mut reasons = Reasons {
            gap,
            ..Reasons::default()
        };
        for (execution, row) in self.execution.iter().zip(&self.entries) {
            let trial = &trials[execution.input_index];
            reasons.failed |= row.selected == Verdict::Fail;
            reasons.uncertain |= row.selected == Verdict::Unproven;
            reasons.confirm |= row.confirmation_reason(trial.strategy).is_some();
        }
        Ok(reasons.decision(condition))
    }
}

#[derive(Default)]
struct Reasons {
    failed: bool,
    confirm: bool,
    uncertain: bool,
    gap: bool,
}
impl Reasons {
    fn decision(&self, condition: Condition) -> Decision {
        match condition {
            Condition::ReportOnly => Decision::Continue,
            _ if self.failed => Decision::Block,
            Condition::RequirePass if self.confirm || self.uncertain || self.gap => Decision::Block,
            _ if self.confirm => Decision::Confirm,
            _ if self.uncertain || self.gap => Decision::Warn,
            _ => Decision::Continue,
        }
    }
}

// 固定格式的一条运动包含轮迹、扫过、诊断和十三项余量。发布身份借用同一受检修订。
// 预留固定宽度，计入对齐。明细单独存放，状态行始终可以独立交付。
const MOTION_ROWS: u32 = 16;
const MOTION_BYTES: u32 = 4_096;
const STATUS_BYTES: u32 = 512;
const _: () = assert!(size_of::<MotionReport<'_>>() <= MOTION_BYTES as usize);
const _: () = assert!(size_of::<TrialReport>() <= STATUS_BYTES as usize);

#[derive(Default, Clone, Copy)]
pub(crate) struct Reservation {
    work: u64,
    rows: u64,
    bytes: u64,
    motions: usize,
}

impl Reservation {
    pub(crate) fn public<T>(&mut self, count: usize) -> Result<(), Error> {
        let bytes = count.checked_mul(size_of::<T>()).ok_or(Error::Budget)?;
        self.rows = self.rows.checked_add(count as u64).ok_or(Error::Budget)?;
        self.add_bytes(bytes)
    }

    fn add_bytes(&mut self, bytes: usize) -> Result<(), Error> {
        self.bytes = self.bytes.checked_add(bytes as u64).ok_or(Error::Budget)?;
        if self.rows > 4_194_304 || self.bytes > 512 << 20 {
            return Err(Error::Budget);
        }
        Ok(())
    }

    fn reserve(&mut self, limits: Limits, lanes: usize, attempts: usize) -> Result<(), Error> {
        if limits.work > Limits::MAX.work
            || !(1..=Limits::MAX.rows).contains(&limits.rows)
            || !(STATUS_BYTES..=Limits::MAX.bytes).contains(&limits.bytes)
        {
            return Err(Error::Budget);
        }
        // 每个目标含一条清单记录和借用的车道序列。先限序列再乘，防止大切片回绕。
        if lanes > 4_194_304 {
            return Err(Error::Budget);
        }
        let add = |a: u64, b: u64| a.checked_add(b).ok_or(Error::Budget);
        self.rows = add(self.rows, 1 + lanes as u64 + u64::from(limits.rows))?;
        self.bytes = add(
            self.bytes,
            size_of::<Trial<'_>>() as u64 + 8 * lanes as u64 + u64::from(limits.bytes),
        )?;
        self.work = add(self.work, u64::from(limits.work))?;
        if self.work > 1_073_741_824 || self.rows > 4_194_304 || self.bytes > 512 << 20 {
            return Err(Error::Budget);
        }
        self.motions += attempts
            .min(((limits.rows - 1) / MOTION_ROWS) as usize)
            .min(((limits.bytes - STATUS_BYTES) / MOTION_BYTES) as usize);
        Ok(())
    }
}

pub(crate) fn detail_limit(limits: Limits, count: u32, windows: u64) -> Option<ReportLimit> {
    let rows = u64::from(1 + count * MOTION_ROWS);
    let bytes = u64::from(STATUS_BYTES + count * MOTION_BYTES);
    if windows > u64::from(limits.rows).saturating_sub(rows) || rows > u64::from(limits.rows) {
        Some(ReportLimit::Rows)
    } else if bytes + windows * size_of::<crate::WindowStep<'_>>() as u64 > u64::from(limits.bytes)
    {
        Some(ReportLimit::Bytes)
    } else {
        None
    }
}

fn run<'a>(
    network: &'a SharedNetworkRevision,
    trial: &Trial<'_>,
    stop: &Cancellation,
    evidence: &mut Vec<MotionReport<'a>>,
) -> Result<TrialReport, Error> {
    let mut budget = MeasurementBudget::new(trial.limits.work, stop);
    let start = evidence.len();
    let mut row = TrialReport {
        key: trial.key,
        search: Search::ReportLimit,
        control: SearchSummary::default(),
        reference: Verdict::Unproven,
        selected: Verdict::Unproven,
        unbound_visit: None,
        report_limit: detail_limit(trial.limits, 1, 0),
        work: 0,
        start,
        count: 0,
    };
    if row.report_limit.is_some() {
        return Ok(row);
    }
    let limit_row =
        |mut row: TrialReport, error: motion::Stop, work: u32| -> Result<TrialReport, Error> {
            let motion::Stop::Report(limit) = error else {
                return Err(Error::Allocation);
            };
            row.search = Search::ReportLimit;
            row.report_limit = Some(limit);
            row.reference = Verdict::Unproven;
            row.selected = Verdict::Unproven;
            row.work = work;
            Ok(row)
        };
    let reference = match motion::verify(
        network,
        trial,
        Witness::reference(trial.track.trace.length_mm()),
        None,
        &mut budget,
        0,
    ) {
        Ok(r) => r,
        Err(e) => return limit_row(row, e, budget.used()),
    };
    row.reference = reference.verdict;
    row.selected = reference.verdict;
    row.search = Search::FixedReference;
    if let Strategy::VariableBody(active) = trial.strategy {
        let limit = detail_limit(trial.limits, 2, reference.reserved_windows());
        let outcome = control::search(
            network,
            trial,
            *active,
            &reference,
            &mut budget,
            limit.is_none(),
        );
        if let Some(e) = outcome.stop {
            return limit_row(row, e, budget.used());
        }
        row.control = outcome.summary;
        row.search = outcome.search;
        row.selected = outcome.verdict;
        if row.search == Search::ReportLimit {
            row.reference = Verdict::Unproven;
            row.report_limit = limit;
            row.control = SearchSummary::default();
        } else {
            evidence.push(reference);
            if let Some(motion) = outcome.evidence {
                evidence.push(motion);
            }
        }
    } else {
        evidence.push(reference);
    }
    row.count = evidence.len() - start;
    row.work = budget.used();
    Ok(row)
}

/// 串行核对全网或独立试算清单。先为全部工况预留额度，再执行任何几何求值。
/// 关闭分支只产生未执行的空报告，不枚举路网、车型或行程。
///
/// # Errors
/// 输入、绑定、预留、取消或整批交付失败时返回请求错误，不交付部分报告。
pub fn analyze<'a>(
    network: &'a SharedNetworkRevision,
    request: Request<'a>,
    stop: &Cancellation,
) -> Result<Report<'a>, Error> {
    execute(network, request, reuse::Source::Cold, stop)
}

/// 从新候选和完整目标重建覆盖，再按两侧读取和空间依赖更新。返回值只借用新候选与新清单。
/// 可以用 `Request::Full(plan)` 对结果重新判断提交条件。
///
/// # Errors
/// 明确指定的旧候选与报告不匹配时拒绝。其他错误与 [`analyze`] 相同。
pub fn analyze_affected<'a>(
    network: &'a SharedNetworkRevision,
    plan: &'a FullNetwork<'a>,
    baseline: Option<Baseline<'_>>,
    stop: &Cancellation,
) -> Result<Report<'a>, Error> {
    execute(
        network,
        Request::Full(plan),
        reuse::Source::Update(baseline),
        stop,
    )
}

fn execute<'a>(
    network: &'a SharedNetworkRevision,
    request: Request<'a>,
    source: reuse::Source<'_>,
    stop: &Cancellation,
) -> Result<Report<'a>, Error> {
    let check = || scope::check(stop);
    check()?;
    let mut report = Report {
        network,
        request,
        rule_version: Report::RULE_VERSION,
        update: Update::Cold,
        catalog: Catalog::default(),
        execution: Vec::new(),
        entries: Vec::new(),
        evidence: Vec::new(),
        coverage: Vec::new(),
        reserved: Reservation::default(),
    };
    let (trials, plan, selected) = match request {
        Request::Disabled => return Ok(report),
        Request::Trials(t) => (t, None, None),
        Request::Full(p) => (p.trials, Some(p), None),
        Request::Selected(filter) => (filter.plan.trials, Some(filter.plan), Some(filter)),
    };
    if trials.is_empty() {
        return Err(Error::InvalidManifest);
    }
    if trials.len() > 65_536 {
        return Err(Error::Budget);
    }
    let mut reservation = Reservation::default();
    if let Some(filter) = selected {
        filter.validate(network, stop, &mut reservation)?;
    }
    report.catalog = Catalog::build(network, stop, &mut reservation)?;
    reservation.public::<Option<usize>>(trials.len())?;
    reservation.public::<Execution>(trials.len())?;
    let mut slots = scope::storage(trials.len())?;
    report.execution = scope::storage(trials.len())?;
    let mut previous = None;
    for (index, trial) in trials.iter().enumerate() {
        check()?;
        if previous.is_some_and(|key| key >= trial.key) {
            return Err(Error::InvalidManifest);
        }
        previous = Some(trial.key);
        let attempts = if matches!(trial.strategy, Strategy::FixedReference) {
            1
        } else {
            2
        };
        let lanes = trial.track.traversable_lanes.len();
        // 先限制输入本身。筛掉的工况也须合法，但不预留其求证工作和明细。
        Reservation::default().reserve(trial.limits, lanes, attempts)?;
        if let Strategy::VariableBody(active) = trial.strategy {
            reservation.public::<crate::ActiveBody<'_>>(1)?;
            if let crate::Modes::Alternatives(list) = active.modes {
                reservation.public::<crate::Schedule<'_>>(list.len())?;
                for schedule in list {
                    check()?;
                    reservation.public::<crate::Phase>(schedule.phases.len())?;
                }
            }
        }
        trial.validate(network, stop)?;
        if let Some(filter) = selected
            && !filter.includes(network, &report.catalog, index, stop)?
        {
            slots.push(None);
            reservation.public::<Trial<'_>>(1)?;
            reservation.public::<laneflow_static_contract::AuthoringLaneOrdinal>(lanes)?;
            continue;
        }
        reservation.reserve(trial.limits, lanes, attempts)?;
        let envelope = report.catalog.envelope(trial);
        let foreign_obstacle = report.catalog.foreign(trial, envelope, stop)?;
        slots.push(Some(report.execution.len()));
        report.execution.push(Execution {
            input_index: index,
            action: Action::Cold,
            executed_work: 0,
            road: report.catalog.roads[trial.track.corridor.index()].id,
            envelope,
            foreign_obstacle,
        });
    }
    if report.execution.is_empty() {
        return Err(Error::InvalidSelection);
    }
    let unbound = if let Some(p) = plan {
        let bindings = coverage::inventory(network, p, selected, &slots, stop, &mut reservation)?;
        report.coverage = bindings.rows;
        bindings.unbound
    } else {
        Vec::new()
    };
    report.reserved = reservation;
    let baseline = reuse::prepare(&mut report, source, &unbound, stop)?;
    report.entries = scope::storage(report.execution.len())?;
    report.evidence = scope::storage(report.reserved.motions)?;
    for item in &mut report.execution {
        check()?;
        let i = item.input_index;
        if let Action::Reused { previous } = item.action {
            let old = baseline.ok_or(Error::WrongBaseline)?;
            let mut row = old.entries[previous];
            row.start = report.evidence.len();
            for motion in old.motions(previous).ok_or(Error::WrongBaseline)? {
                check()?;
                report
                    .evidence
                    .push(reuse::copy_motion(network, motion, stop)?);
            }
            report.entries.push(row);
            continue;
        }
        let mut trial = trials[i];
        if item.foreign_obstacle.is_some() {
            // 其他走廊的实体可能进入声明的空间。保留材料缺口及独立违规，不能据此放行。
            trial.surroundings = None;
        }
        let mut row = run(network, &trial, stop, &mut report.evidence)?;
        row.unbound_visit = unbound.get(i).copied().flatten();
        if row.unbound_visit.is_some() && row.selected == Verdict::Pass {
            row.selected = Verdict::Unproven;
        }
        item.executed_work = row.work;
        check()?;
        report.entries.push(row);
    }
    check()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_decision_rows_follow_priority_for_all_conditions() {
        use Decision::{Block, Confirm, Continue, Warn};
        let modes = [
            Condition::ReportOnly,
            Condition::BlockOnFailure,
            Condition::RequirePass,
        ];
        for (reasons, expected) in [
            (
                Reasons {
                    failed: true,
                    confirm: true,
                    gap: true,
                    uncertain: true,
                },
                [Continue, Block, Block],
            ),
            (
                Reasons {
                    confirm: true,
                    uncertain: true,
                    ..Reasons::default()
                },
                [Continue, Confirm, Block],
            ),
            (
                Reasons {
                    confirm: true,
                    ..Reasons::default()
                },
                [Continue, Confirm, Block],
            ),
            (
                Reasons {
                    uncertain: true,
                    ..Reasons::default()
                },
                [Continue, Warn, Block],
            ),
            (
                Reasons {
                    gap: true,
                    ..Reasons::default()
                },
                [Continue, Warn, Block],
            ),
            (Reasons::default(), [Continue; 3]),
        ] {
            assert_eq!(modes.map(|condition| reasons.decision(condition)), expected);
        }
    }

    #[test]
    fn reservation_checks_each_dimension_before_measurement() {
        let reserve = |n: usize, work: u32| {
            let mut r = Reservation::default();
            for _ in 0..n {
                r.reserve(
                    Limits {
                        work,
                        ..Limits::MAX
                    },
                    1,
                    2,
                )?;
            }
            Ok::<_, Error>(r.work)
        };
        assert_eq!(reserve(1_024, Limits::MAX.work), Ok(1_073_741_824));
        assert_eq!(reserve(1_025, Limits::MAX.work), Err(Error::Budget));
        assert_eq!(reserve(5_400, 198_841), Ok(1_073_741_400));
        assert_eq!(reserve(5_400, 198_842), Err(Error::Budget));
        for (row, byte) in [(1, 0), (0, 1)] {
            let mut r = Reservation {
                rows: 4_194_304 - 2 - u64::from(Limits::MAX.rows) + row,
                bytes: (512 << 20)
                    - size_of::<Trial<'_>>() as u64
                    - 8
                    - u64::from(Limits::MAX.bytes)
                    + byte,
                ..Reservation::default()
            };
            assert!(matches!(r.reserve(Limits::MAX, 1, 2), Err(Error::Budget)));
        }
        assert!(matches!(
            Reservation::default().reserve(Limits::MAX, usize::MAX, 2),
            Err(Error::Budget)
        ));
    }

    #[test]
    fn child_work_counter_observes_cancellation_and_does_not_restart() {
        let stop = Cancellation::default();
        let mut budget = MeasurementBudget::new(1_024, &stop);
        budget.charge().unwrap();
        stop.cancel();
        while budget.charge().is_ok() {
            assert!(budget.used() <= 256);
        }
        let used = budget.used();
        assert!(budget.charge().is_err());
        assert_eq!(budget.used(), used);
    }
}
