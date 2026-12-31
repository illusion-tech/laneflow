use std::fmt;

use laneflow_static_network::{SharedNetworkRevision, vehicle::MeasurementBudget};

use crate::{Cancellation, Key, Limits, MotionReport, Strategy, Trial, Verdict, motion};

/// 独立试算须按稳定键严格递增。关闭时不需要车型、轨迹或预算。
#[derive(Clone, Copy, Debug, Default)]
pub enum Request<'a> {
    #[default]
    Disabled,
    Trials(&'a [Trial<'a>]),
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
            Self::InvalidManifest => f.write_str("试算清单为空、重复或未按稳定键排序"),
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

/// 所选策略实际核对的运动范围。未找到一条合格的恒定升降运动不能排除变高度解。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    FixedReference,
    ReferenceWitness,
    Locked,
    ConstantHeave,
    NoCommonHeight,
    NoOtherConstantHeight,
    WorkLimit,
    ReportLimit,
}

/// 每工况固定状态。明细超限时撤销该项全部证据，保留原因和实际用量。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrialReport {
    pub key: Key,
    pub search: Search,
    pub reference: Verdict,
    pub selected: Verdict,
    pub report_limit: Option<ReportLimit>,
    pub work: u32,
    start: usize,
    count: usize,
}

/// 通过不可变借用绑定当前修订、清单、能力及版本。没有接收外部裁决或拼接报告的入口。
pub struct Report<'a> {
    network: &'a SharedNetworkRevision,
    request: Request<'a>,
    entries: Vec<TrialReport>,
    evidence: Vec<MotionReport<'a>>,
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
    /// 本版只核对单走廊、恒定车速和三段全宽平底。每次修改搜索、求界或计数规则须重新定版。
    pub const RULE_VERSION: u32 = 1;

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

    /// 核对过的整程运动。首项为参考姿态，第二项（如有）为主动升降试探。
    #[must_use]
    pub fn motions(&self, index: usize) -> Option<&[MotionReport<'a>]> {
        let row = self.entries.get(index)?;
        self.evidence.get(row.start..row.start + row.count)
    }

    /// 对原报告重作处理判断。试算暂不具备路网基本覆盖，严格模式不能据此提交。
    ///
    /// # Errors
    /// 候选或清单换代以及关闭时请求阻止提交均拒绝。
    pub fn assess(
        &self,
        current: &SharedNetworkRevision,
        request: Request<'_>,
        condition: Condition,
    ) -> Result<Decision, Error> {
        if !std::ptr::eq(self.network, current) {
            return Err(Error::Stale);
        }
        match (self.request, request) {
            (Request::Disabled, Request::Disabled) => {
                if condition != Condition::ReportOnly {
                    return Err(Error::DisabledCondition);
                }
                Ok(Decision::Continue)
            }
            (Request::Trials(a), Request::Trials(b)) if std::ptr::eq(a, b) => {
                let mut reasons = Reasons {
                    gap: true,
                    ..Reasons::default()
                };
                for (trial, row) in a.iter().zip(&self.entries) {
                    reasons.failed |= row.selected == Verdict::Fail;
                    reasons.uncertain |= row.selected == Verdict::Unproven;
                    reasons.confirm |= row.report_limit.is_some()
                        || (matches!(trial.strategy, Strategy::VariableBody(_))
                            && row.selected == Verdict::Unproven
                            && row.reference != Verdict::Pass);
                }
                Ok(reasons.decision(condition))
            }
            _ => Err(Error::Stale),
        }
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

#[derive(Default)]
struct Reservation {
    work: u64,
    rows: u64,
    bytes: u64,
    motions: usize,
}

impl Reservation {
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

fn detail_limit(limits: Limits, count: u32) -> Option<ReportLimit> {
    if 1 + count * MOTION_ROWS > limits.rows {
        Some(ReportLimit::Rows)
    } else if STATUS_BYTES + count * MOTION_BYTES > limits.bytes {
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
) -> TrialReport {
    let mut budget = MeasurementBudget::new(trial.limits.work, stop);
    let start = evidence.len();
    let mut row = TrialReport {
        key: trial.key,
        search: Search::ReportLimit,
        reference: Verdict::Unproven,
        selected: Verdict::Unproven,
        report_limit: detail_limit(trial.limits, 1),
        work: 0,
        start,
        count: 0,
    };
    if row.report_limit.is_some() {
        return row;
    }
    let reference = motion::verify(network, trial, 0., None, &mut budget);
    row.reference = reference.verdict;
    row.selected = reference.verdict;
    row.search = Search::FixedReference;
    evidence.push(reference);
    if let Strategy::VariableBody(active) = trial.strategy {
        let low = active.entry_m[0].max(active.exit_m[0]);
        let high = active.entry_m[1].min(active.exit_m[1]);
        let zero = low <= 0. && 0. <= high;
        let locked =
            active.heights_m[0] == active.heights_m[1] || (active.rate_m_s == 0. && low == high);
        row.selected = Verdict::Unproven;
        row.search = if budget.charge().is_err() {
            Search::WorkLimit
        } else if zero && locked {
            row.selected = row.reference;
            Search::Locked
        } else if zero && row.reference == Verdict::Pass {
            row.selected = Verdict::Pass;
            Search::ReferenceWitness
        } else if low > high {
            Search::NoCommonHeight
        } else if low == 0. && high == 0. {
            Search::NoOtherConstantHeight
        } else if let Some(limit) = detail_limit(trial.limits, 2) {
            evidence.truncate(start);
            row.reference = Verdict::Unproven;
            row.report_limit = Some(limit);
            Search::ReportLimit
        } else {
            let lift = if high != 0. { high } else { low };
            let attempt = motion::verify(network, trial, lift, active.protected, &mut budget);
            if attempt.verdict == Verdict::Pass || locked {
                row.selected = attempt.verdict;
            }
            evidence.push(attempt);
            if locked {
                Search::Locked
            } else {
                Search::ConstantHeave
            }
        };
    }
    row.count = evidence.len() - start;
    row.work = budget.used();
    row
}

/// 串行核对独立试算清单。先为全部工况预留额度，再执行任何几何求值。
/// 关闭分支只产生未执行的空报告，不枚举路网、车型或行程。
///
/// # Errors
/// 输入、绑定、预留、取消或整批交付失败时返回请求错误，不交付部分报告。
pub fn analyze<'a>(
    network: &'a SharedNetworkRevision,
    request: Request<'a>,
    stop: &Cancellation,
) -> Result<Report<'a>, Error> {
    let check = || {
        if stop.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    check()?;
    let mut report = Report {
        network,
        request,
        entries: Vec::new(),
        evidence: Vec::new(),
    };
    let Request::Trials(trials) = request else {
        return Ok(report);
    };
    if trials.is_empty() {
        return Err(Error::InvalidManifest);
    }
    if trials.len() > 65_536 {
        return Err(Error::Budget);
    }
    let mut reservation = Reservation::default();
    let mut previous = None;
    for trial in trials {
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
        reservation.reserve(trial.limits, trial.track.traversable_lanes.len(), attempts)?;
    }
    for trial in trials {
        check()?;
        trial.validate(network, stop)?;
    }
    report
        .entries
        .try_reserve_exact(trials.len())
        .map_err(|_| Error::Allocation)?;
    report
        .evidence
        .try_reserve_exact(reservation.motions)
        .map_err(|_| Error::Allocation)?;
    for trial in trials {
        check()?;
        let row = run(network, trial, stop, &mut report.evidence);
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
