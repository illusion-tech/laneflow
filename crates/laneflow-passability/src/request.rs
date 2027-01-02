use std::{
    fmt,
    num::{NonZeroU64, NonZeroUsize},
};

mod execution;
use execution::Group;

use laneflow_static_network::{SharedNetworkRevision, vehicle::MeasurementBudget};

use crate::{
    Action, Baseline, Cancellation, CoverageRow, Execution, FullNetwork, Key, MotionReport,
    RequestLimits, Resource, SearchSummary, Selection, Strategy, Trial, Update, Verdict, Witness,
    budget::{Reservation, detail_limit},
    control, coverage, motion, reuse,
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
    HypotheticalVehicle(Key),
    Binding(Key),
    Capability(Key),
    InvalidManifest,
    InvalidSelection,
    WrongBaseline,
    InvalidExclusion,
    Budget(Resource),
    Worker,
    Allocation,
    Cancelled,
    Stale,
    DisabledCondition,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HypotheticalVehicle(k) => write!(f, "假设车型仅能独立试算 {k:?}"),
            Self::InvalidInput(k) => write!(f, "工况输入无效 {k:?}"),
            Self::Binding(k) => write!(f, "工况与修订、走廊或框架不匹配 {k:?}"),
            Self::Capability(k) => write!(f, "主动调姿能力与工况不匹配 {k:?}"),
            Self::InvalidSelection => f.write_str("指定范围为空、重复、乱序或目标不存在"),
            Self::WrongBaseline => f.write_str("旧报告与明确指定的基线修订不匹配"),
            Self::InvalidManifest => f.write_str("行程、覆盖要求或试算清单无效"),
            Self::InvalidExclusion => f.write_str("排除须按本报告的缺口顺序逐项确认并说明理由"),
            Self::Budget(resource) => write!(f, "预检未通过，{resource}不符合额度要求"),
            Self::Worker => f.write_str("未能完成全部求证线程"),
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
    /// 无法容纳所选策略的待处理栈，未开始求证。
    ScratchLimit,
    /// 经过缺少同一走廊的路面依据。整条运动没有开始求证。
    SurfaceUnavailable,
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
    /// 不能用本工况路面求高的第一段。更早的车道或站位错配另见 unbound_visit。
    pub surface_issue: Option<crate::SurfaceIssue>,
    pub report_limit: Option<ReportLimit>,
    /// 等价冷算用量，含其他走廊护栏的行程求界、参考运动、调姿搜索和复核。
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
    evidence: Vec<Group<'a>>,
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
    /// 筛选、外包或连续核对规则变更时，旧版证据须重算。
    pub const RULE_VERSION: u32 = 10;

    /// 预留的逻辑上界。暂存为全部同时执行的组共用的上界，不等于进程驻留内存。
    #[must_use]
    pub fn reservation(&self) -> RequestLimits {
        self.reserved.used
    }

    /// 实际分配的执行组数，含调用线程。关闭时为零。
    #[must_use]
    pub fn workers(&self) -> usize {
        self.evidence.len()
    }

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
        if row.count == 0 {
            return Some(&[]);
        }
        let group = self.evidence.iter().rev().find(|g| g.start <= row.start)?;
        let start = row.start - group.start;
        group.motions.get(start..start + row.count)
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
        self.assess_with(current, request, condition, &[], &Cancellation::default())
            .map(|s| s.decision())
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
        if exclusions.is_empty() {
            return Err(Error::InvalidExclusion);
        }
        self.assess_with(
            current,
            request,
            condition,
            exclusions,
            &Cancellation::default(),
        )
    }

    /// 在同一取消信号下重新核对提交条件，允许没有排除项。扫描清单、报告及理由时都可停止。
    ///
    /// # Errors
    /// 取消、过期、条件非法或有不属于本次报告的排除项时拒绝，不能沿用旧判断。
    pub fn assess_with<'r>(
        &'r self,
        current: &SharedNetworkRevision,
        request: Request<'_>,
        condition: Condition,
        exclusions: &'r [GapExclusion<'r>],
        stop: &Cancellation,
    ) -> Result<ReducedScope<'r>, Error> {
        scope::check(stop)?;
        if !exclusions.is_empty()
            && !matches!(self.request, Request::Full(_) | Request::Selected(_))
        {
            return Err(Error::InvalidExclusion);
        }
        let decision = self.evaluate(current, request, condition, exclusions, stop)?;
        scope::check(stop)?;
        Ok(ReducedScope {
            decision,
            exclusions,
        })
    }

    /// 按报告顺序列出需明确确认的工况。已证失败优先，即使确认全部工况也不能抵消失败。
    pub fn confirmations(&self) -> impl Iterator<Item = Confirmation<'_>> {
        self.confirmation_rows().flatten()
    }

    /// 按整份清单的次序复核原行和原因。没有待确认项的行也要检查取消。
    ///
    /// # Errors
    /// 扫描前、扫描中或交付前取消时返回 [Error::Cancelled]。
    pub fn confirmations_match(
        &self,
        given: &[Confirmation<'_>],
        stop: &Cancellation,
    ) -> Result<bool, Error> {
        let mut given = given.iter();
        for row in self.confirmation_rows() {
            scope::check(stop)?;
            if let Some(required) = row
                && given.next() != Some(&required)
            {
                return Ok(false);
            }
        }
        scope::check(stop)?;
        Ok(given.next().is_none())
    }

    fn confirmation_rows(&self) -> impl Iterator<Item = Option<Confirmation<'_>>> {
        let trials = match self.request {
            Request::Disabled => &[][..],
            Request::Trials(trials) => trials,
            Request::Full(plan) => plan.trials,
            Request::Selected(selection) => selection.plan.trials,
        };
        self.execution.iter().zip(&self.entries).enumerate().map(
            move |(index, (execution, row))| {
                let reason = row.confirmation_reason(trials[execution.input_index].strategy)?;
                Some(Confirmation { index, row, reason })
            },
        )
    }

    fn remaining_gaps(
        &self,
        exclusions: &[GapExclusion<'_>],
        stop: &Cancellation,
    ) -> Result<bool, Error> {
        let mut reservation = self.reserved;
        reservation.public::<GapExclusion<'_>>(exclusions.len())?;
        let mut pending = exclusions.iter().peekable();
        let mut gap = self.coverage.is_empty();
        for row in &self.coverage {
            scope::check(stop)?;
            if !row.is_gap() {
                continue;
            }
            if let Some(e) = pending.next_if(|e| std::ptr::eq(e.row, row)) {
                reservation.add(0, e.reason.len() as u64)?;
                if !has_reason(e.reason, || scope::check(stop))? {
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
        stop: &Cancellation,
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
                (a.trials, self.remaining_gaps(exclusions, stop)?)
            }
            (Request::Selected(a), Request::Selected(b)) if std::ptr::eq(a, b) => {
                (a.plan.trials, self.remaining_gaps(exclusions, stop)?)
            }
            _ => return Err(Error::Stale),
        };
        let mut reasons = Reasons {
            gap,
            ..Reasons::default()
        };
        for (execution, row) in self.execution.iter().zip(&self.entries) {
            scope::check(stop)?;
            let trial = &trials[execution.input_index];
            reasons.failed |= row.selected == Verdict::Fail;
            reasons.uncertain |= row.selected == Verdict::Unproven;
            reasons.confirm |= row.confirmation_reason(trial.strategy).is_some();
        }
        Ok(reasons.decision(condition))
    }
}

// 理由可占剩余公共字节额度。避免 trim 一次扫过整个长串，按 UTF-8 边界切开。
fn has_reason(mut text: &str, mut poll: impl FnMut() -> Result<(), Error>) -> Result<bool, Error> {
    while !text.is_empty() {
        poll()?;
        let (piece, rest) = text.split_at(text.floor_char_boundary(32 * 1024));
        if !piece.trim().is_empty() {
            return Ok(true);
        }
        text = rest;
    }
    Ok(false)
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

fn status(trial: &Trial<'_>) -> TrialReport {
    TrialReport {
        key: trial.key,
        search: Search::ReportLimit,
        control: SearchSummary::default(),
        reference: Verdict::Unproven,
        selected: Verdict::Unproven,
        unbound_visit: None,
        surface_issue: None,
        report_limit: detail_limit(trial.limits, 1, 0),
        work: 0,
        start: 0,
        count: 0,
    }
}

fn run<'a>(
    network: &'a SharedNetworkRevision,
    catalog: &Catalog,
    item: &mut Execution,
    mut trial: Trial<'_>,
    mut row: TrialReport,
    stop: &Cancellation,
    evidence: &mut Vec<MotionReport<'a>>,
) -> Result<TrialReport, Error> {
    row.start = evidence.len();
    if row.surface_issue.is_some() {
        row.search = Search::SurfaceUnavailable;
        row.report_limit = None;
        return Ok(row);
    }
    if row.report_limit.is_some() {
        return Ok(row);
    }
    if trial.limits.scratch_bytes < trial.strategy.scratch_bytes() {
        row.search = Search::ScratchLimit;
        return Ok(row);
    }
    let mut budget = MeasurementBudget::new(trial.limits.work, stop);
    item.foreign_obstacle = catalog.foreign(network, &trial, item.envelope, stop, &mut budget)?;
    if item.foreign_obstacle.is_some() {
        // 无法排除其他走廊实体时，保留材料缺口及独立违规。
        trial.surroundings = None;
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
        &trial,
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
            &trial,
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
    row.count = evidence.len() - row.start;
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
    prepare(network, request, RequestLimits::MAX, stop)?.run(NonZeroUsize::MIN)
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
    prepare(network, Request::Full(plan), RequestLimits::MAX, stop)?
        .run_affected(baseline, NonZeroUsize::MIN)
}

/// 已完成清单核对、筛选和全请求预留的单次分析。不能更换候选或目标。
pub struct Prepared<'a, 's> {
    report: Report<'a>,
    bindings: Vec<coverage::Binding>,
    stop: &'s Cancellation,
}

impl<'a> Prepared<'a, '_> {
    /// 串行所需的预留量。并发时按请求内可容纳的份数排队，不再增加工作或报告额度。
    #[must_use]
    pub fn reservation(&self) -> RequestLimits {
        self.report.reservation()
    }

    /// 从同一份已核对清单执行，线程数含调用线程。
    ///
    /// # Errors
    /// 取消、分配或执行失败时不交付部分报告。
    pub fn run(self, workers: NonZeroUsize) -> Result<Report<'a>, Error> {
        execution::execute(self, reuse::Source::Cold, workers)
    }

    /// 对全量新清单核对旧证据并重新绑定。缺少基线时退回全量。
    ///
    /// # Errors
    /// 非全量清单、错误基线、取消或执行失败时拒绝。
    pub fn run_affected(
        self,
        baseline: Option<Baseline<'_>>,
        workers: NonZeroUsize,
    ) -> Result<Report<'a>, Error> {
        if !matches!(self.report.request, Request::Full(_)) {
            return Err(Error::InvalidManifest);
        }
        execution::execute(self, reuse::Source::Update(baseline), workers)
    }
}

/// 在任何工况求证前核对整份请求。关闭时不访问清单，也无需预留工作和报告。
///
/// # Errors
/// 超出硬上限、输入无效、无法预留、取消或分配失败时拒绝整份请求。
pub fn prepare<'a, 's>(
    network: &'a SharedNetworkRevision,
    request: Request<'a>,
    limits: RequestLimits,
    stop: &'s Cancellation,
) -> Result<Prepared<'a, 's>, Error> {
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
        Request::Disabled => {
            return Ok(Prepared {
                report,
                bindings: Vec::new(),
                stop,
            });
        }
        Request::Trials(t) => (t, None, None),
        Request::Full(p) => (p.trials, Some(p), None),
        Request::Selected(filter) => (filter.plan.trials, Some(filter.plan), Some(filter)),
    };
    if trials.is_empty() {
        return Err(Error::InvalidManifest);
    }
    let mut reservation = Reservation::new(limits, trials.len())?;
    let selected = selected
        .map(|s| s.compile(network, stop, &mut reservation))
        .transpose()?;
    let selected = selected.as_ref();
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
        if plan.is_some() && trial.basis == crate::VehicleBasis::Hypothetical {
            return Err(Error::HypotheticalVehicle(trial.key));
        }
        let lanes = trial.track.traversable_lanes.len();
        // 先限制输入本身。筛掉的工况也须合法，但不预留其求证工作和明细。
        Reservation::validate(trial.limits, lanes)?;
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
        reservation.reserve(trial.limits, lanes)?;
        let envelope = report.catalog.envelope(trial);
        slots.push(Some(report.execution.len()));
        report.execution.push(Execution {
            input_index: index,
            action: Action::Cold,
            executed_work: 0,
            road: report.catalog.roads[trial.track.corridor.index()].id,
            envelope,
            foreign_obstacle: None,
        });
    }
    if report.execution.is_empty() {
        return Err(Error::InvalidSelection);
    }
    execution::reserve_groups(&mut reservation, report.execution.len())?;
    let bindings = if let Some(p) = plan {
        let bindings = coverage::inventory(network, p, selected, &slots, stop, &mut reservation)?;
        report.coverage = bindings.rows;
        bindings.visits
    } else {
        Vec::new()
    };
    report.reserved = reservation;
    check()?;
    Ok(Prepared {
        report,
        bindings,
        stop,
    })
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
    fn scanning_a_reason_observes_cancellation_inside_a_long_utf8_string() {
        // 全角空格跨 32 KiB 的边界。不能在首块空白后草率拒绝或在多字节字符内切开。
        let mut reason = "　".repeat(50_000);
        assert!(!has_reason(&reason, || Ok(())).unwrap());
        reason.push('路');
        assert!(has_reason(&reason, || Ok(())).unwrap());
        let stop = Cancellation::default();
        let mut polls = 0;
        let result = has_reason(&reason, || {
            polls += 1;
            if polls == 2 {
                stop.cancel();
            }
            scope::check(&stop)
        });
        assert_eq!(polls, 2);
        assert_eq!(result, Err(Error::Cancelled));
    }

    #[test]
    fn child_work_counter_observes_cancellation_and_does_not_restart() {
        for before in 0..=256 {
            let stop = Cancellation::default();
            let mut budget = MeasurementBudget::new(1_024, &stop);
            for _ in 0..before {
                budget.charge().unwrap();
            }
            stop.cancel();
            while budget.charge().is_ok() {
                assert!(budget.used() - before <= 256);
            }
            let used = budget.used();
            assert!(budget.charge().is_err());
            assert_eq!(budget.used(), used);
        }
    }
}
