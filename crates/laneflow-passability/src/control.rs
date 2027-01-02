//! 以整条原始轨迹为时间轴。搜索只能提交一条运动，最终几何结论一律由公共核对器重建。
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{
        AdjustmentSpan, BodyEnvelope, Failure, MeasurementBudget, SectionError, TrackOutcome,
    },
};

use crate::{
    ActiveBody, Domain, Location, Modes, MotionReport, Phase, Search, State, Trial, Verdict,
    input::{MAX_PHASES, MAX_SCHEDULES},
    margin::{Leaf, add},
    motion,
};

mod reach;
mod review;

const SEARCH_DEPTH: usize = 24;
use reach::{Chain, ExclusionResult, Proposal, Sample};

type Remaining = [Option<Chain>; MAX_SCHEDULES];
type Branches = [(Chain, usize); SEARCH_DEPTH + 1];
// 搜索和排除复核不同时占有分支栈。按最大模式数预留，不能靠少查一支节省空间。
pub(crate) const SCRATCH_BYTES: usize =
    size_of::<Remaining>() + size_of::<Branches>() + size_of::<reach::Pending>();

/// 同一后轴轨迹上的控制节点。相邻两段共用这一个绝对位置上的调整量。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Knot {
    pub at_mm: u64,
    pub state: State,
}

/// 连续分段线性见证，升降和两个方向的倾斜对全车共同生效。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Witness {
    knots: [Knot; MAX_PHASES + 1],
    len: usize,
    rates: State,
    schedule: Option<usize>,
}

impl Witness {
    pub(crate) fn reference(end: u64) -> Self {
        let mut knots = [Knot::default(); MAX_PHASES + 1];
        knots[1].at_mm = end;
        Self {
            knots,
            len: 2,
            rates: [0.; 3],
            schedule: None,
        }
    }

    #[must_use]
    pub fn knots(&self) -> &[Knot] {
        &self.knots[..self.len]
    }

    /// 选定的整程模式序列下标。参考运动没有指定序列。
    #[must_use]
    pub fn schedule(&self) -> Option<usize> {
        self.schedule
    }

    pub(crate) fn is_reference(&self) -> bool {
        self.schedule.is_none()
    }

    pub(crate) fn span(&self, [a, b]: [u64; 2]) -> Result<AdjustmentSpan, u64> {
        for pair in self.knots().windows(2) {
            let start = pair[0].at_mm * 1_000_000;
            let end = pair[1].at_mm * 1_000_000;
            if start <= a && b <= end {
                return Ok(AdjustmentSpan {
                    range_nm: [start, end],
                    from: pair[0].state,
                    to: pair[1].state,
                    rates: self.rates,
                });
            }
            if a < end && end < b {
                return Err(end);
            }
        }
        Err(a)
    }

    pub(crate) fn displacement(&self, body: BodyEnvelope) -> f64 {
        self.knots()
            .iter()
            .map(|k| Self::state_bound(k.state, body))
            .fold(0., f64::max)
    }

    pub(crate) fn state_bound(state: State, body: BodyEnvelope) -> f64 {
        // 单位化前的前向和法向长度均至少为 1，故它们的变化分别不超过
        // |纵坡增量|、|纵坡增量|+|横坡增量|。左向是二者叉乘，差不超过两界之和。
        let mul = |a: f64, b: f64| {
            if a == 0. || b == 0. {
                0.
            } else {
                (a * b).next_up()
            }
        };
        let sum = |a, b| add(a, b)[1];
        let longitudinal = body.rear_overhang_m.max(body.front_from_rear_m);
        let height = body.heights_m[0].abs().max(body.heights_m[1].abs());
        let [lift, pitch, roll] = state.map(f64::abs);
        let normal = sum(pitch, roll);
        let side = sum(pitch, normal);
        sum(
            sum(lift, mul(longitudinal, pitch)),
            sum(mul(body.half_width_m, side), mul(height, normal)),
        )
    }
}

/// 每条已排除模式序列的可复算原因。只对同一候选、能力声明和核对规则版本有效。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exclusion {
    /// 联合控制域和速率把整程锁定为参考运动，违规位置见参考运动报告。
    SoleReference,
    /// 相邻阶段在共端没有共同状态，或入口、出口与模式不相容。
    Boundary { knot: u8 },
    /// 从全部入口传播的外包与后续状态无交集。
    Rate { knot: u8 },
    /// 在一个必经位置，所有闭子域都存在独立的违规见证。
    Domain { knot: u8, leaves: u16 },
    /// 联合节点域细分后，每个子域均被速率外包或必经点的几何反例排除。
    Disconnected { leaves: u32 },
}

/// 记录搜索与复核成本。每个序号只对应输入中同序的一条完整模式序列。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchSummary {
    /// 含最终排除复核，不含已单列的参考运动。
    pub work: u32,
    /// 从原始能力声明重算所有模式排除所用的工作，已计入 work。
    pub review_work: u32,
    pub attempts: u32,
    pub branches: u32,
    pub selected_schedule: Option<usize>,
    pub exclusions: [Option<Exclusion>; MAX_SCHEDULES],
}

pub(crate) struct Outcome<'a> {
    pub summary: SearchSummary,
    pub evidence: Option<MotionReport<'a>>,
    pub verdict: Verdict,
    pub search: Search,
    pub stop: Option<motion::Stop>,
}

struct Solver<'a, 'b, 'c> {
    net: &'a SharedNetworkRevision,
    trial: &'b Trial<'b>,
    active: ActiveBody<'b>,
    budget: &'b mut MeasurementBudget<'c>,
    out: Outcome<'a>,
    prior_windows: u64,
    room: bool,
}

impl Solver<'_, '_, '_> {
    fn solve(&mut self, reference: &MotionReport<'_>) -> Result<(), Failure> {
        let length = self.trial.track.trace.length_mm();
        let schedules = self.active.schedules();
        let mut remaining: Remaining = [None; MAX_SCHEDULES];
        // 先核实全部模式中的零调整。不能让排在前面的非零试探占去第二条运动的空间。
        if reference.verdict == Verdict::Pass {
            for index in 0..schedules {
                self.budget.charge()?;
                if Chain::new(self.active, index, length).permits_zero(self.active, self.budget)? {
                    self.out.search = Search::ReferenceWitness;
                    self.out.summary.selected_schedule = Some(index);
                    self.out.verdict = Verdict::Pass;
                    return Ok(());
                }
            }
        }
        let continuous = matches!(reference.geometry.tracks.outcome, TrackOutcome::Covered(_));
        for (index, pending) in remaining.iter_mut().enumerate().take(schedules) {
            self.budget.charge()?;
            let mut chain = Chain::new(self.active, index, length);
            let proof =
                chain.propagate(self.active, self.net, self.trial, reference, self.budget)?;
            if let Some(reason) = proof {
                if length > 0 && continuous {
                    self.out.summary.exclusions[index] = Some(reason);
                }
                continue;
            }
            if chain.only_zero(self.active) {
                if reference.verdict == Verdict::Fail {
                    self.out.summary.exclusions[index] = Some(Exclusion::SoleReference);
                }
                continue;
            }
            if !self.room {
                self.out.search = Search::ReportLimit;
                return Ok(());
            }
            // 先尝试全程共同状态，再尝试各节点允许域中的连续路径。
            if self.attempt(
                &chain,
                index,
                Proposal {
                    constant: true,
                    sample: Sample::High,
                },
            )? {
                return Ok(());
            }
            // 参考运动在车底取等处可能很难细分。先由车底和轮端的见证界给出
            // 同时满足全部必要不等式的内部高度建议，仍须完整重算几何。
            if self.active.protected.is_some()
                && let Some(witness) = chain.interior(self.active, index, reference, self.budget)?
                && self.test(index, witness)?
            {
                return Ok(());
            }
            let mut excluded = false;
            for k in 0..chain.len {
                if length > 0 && !continuous {
                    break;
                }
                let at = chain.ends[k];
                let domain = chain.outer[k];
                match reach::exclude(self.net, self.trial, at, domain, chain.plan, self.budget)? {
                    ExclusionResult::All(leaves) => {
                        self.out.summary.exclusions[index] = Some(Exclusion::Domain {
                            knot: k as u8,
                            leaves,
                        });
                        excluded = true;
                        break;
                    }
                    ExclusionResult::Open => (),
                }
            }
            if excluded {
                continue;
            }
            if self.active.protected.is_none() {
                continue;
            }
            for (constant, sample) in [
                (true, Sample::Middle),
                (true, Sample::Low),
                (false, Sample::Middle),
                (false, Sample::High),
                (false, Sample::Low),
            ] {
                if self.attempt(&chain, index, Proposal { constant, sample })? {
                    return Ok(());
                }
            }
            *pending = Some(chain);
        }
        // 所有序列都先获得一次直接求解机会，再处理仍未决的联合连续域。
        for (index, pending) in remaining.into_iter().enumerate().take(schedules) {
            if let Some(chain) = pending
                && self.explore(chain, index, reference)?
            {
                return Ok(());
            }
        }
        if self.out.summary.exclusions[..schedules]
            .iter()
            .all(Option::is_some)
        {
            // 交回原始请求重新核对。漏掉任一分支或复核耗尽，均撤销全部失败依据。
            let claims = std::mem::take(&mut self.out.summary.exclusions);
            let before = self.budget.used();
            let checked = review::verify(
                self.net,
                self.trial,
                self.active,
                reference,
                &claims,
                self.budget,
            );
            self.out.summary.review_work = self.budget.used() - before;
            if checked? {
                self.out.summary.exclusions = claims;
                self.out.verdict = Verdict::Fail;
                self.out.search = Search::Excluded;
            }
        }
        Ok(())
    }

    fn explore(
        &mut self,
        root: Chain,
        index: usize,
        reference: &MotionReport<'_>,
    ) -> Result<bool, Failure> {
        // 只暂存右分支。达到深度限制的非空子域保留未证，任何未查状态都禁止整域排除。
        let mut stack: Branches = [(root, 0); SEARCH_DEPTH + 1];
        let mut count = 1;
        let mut open = false;
        let mut leaves = 0;
        while count > 0 {
            count -= 1;
            let (mut chain, depth) = stack[count];
            self.budget.charge()?;
            self.out.summary.branches += 1;
            if chain.tighten(self.budget)?.is_some()
                || chain.impossible_at_knot(self.net, self.trial, self.budget)?
            {
                leaves += 1;
                continue;
            }
            if depth > 0 {
                for constant in [true, false] {
                    if self.attempt(
                        &chain,
                        index,
                        Proposal {
                            constant,
                            sample: Sample::Middle,
                        },
                    )? {
                        return Ok(true);
                    }
                }
            }
            if depth < SEARCH_DEPTH
                && let Some([low, high]) = chain.split(self.trial.body, self.budget)?
            {
                stack[count] = (high, depth + 1);
                stack[count + 1] = (low, depth + 1);
                count += 2;
            } else {
                open = true;
            }
        }
        if !open
            && leaves > 0
            && matches!(reference.geometry.tracks.outcome, TrackOutcome::Covered(_))
        {
            self.out.summary.exclusions[index] = Some(Exclusion::Disconnected { leaves });
        }
        Ok(false)
    }

    fn attempt(&mut self, chain: &Chain, index: usize, choice: Proposal) -> Result<bool, Failure> {
        let Some(witness) = chain.propose(self.active, index, choice, self.budget)? else {
            return Ok(false);
        };
        self.test(index, witness)
    }

    fn test(&mut self, index: usize, witness: Witness) -> Result<bool, Failure> {
        if witness.schedule != Some(index)
            || witness.len > witness.knots.len()
            || witness.knots().iter().all(|k| k.state == [0.; 3])
        {
            return Ok(false);
        }
        if self
            .out
            .evidence
            .as_ref()
            .is_some_and(|m| m.witness == witness)
        {
            return Ok(false);
        }
        // 从原能力声明重新展开阶段和边界，不能以搜索时已经收窄的域充当通过依据。
        if !verify_witness(
            self.active,
            self.trial.track.trace.length_mm(),
            &witness,
            self.budget,
        )? {
            return Ok(false);
        }
        self.out.summary.attempts += 1;
        // 仅留最后一次调姿的证据。先释放旧窗口，避免两次试探的明细同时占用报告空间。
        self.out.evidence = None;
        let attempt = match motion::verify(
            self.net,
            self.trial,
            witness,
            self.active.protected,
            self.budget,
            self.prior_windows,
        ) {
            Ok(m) => m,
            Err(stop) => {
                self.out.stop = Some(stop);
                return Ok(true);
            }
        };
        let pass = attempt.verdict == Verdict::Pass;
        if pass {
            self.out.verdict = Verdict::Pass;
            self.out.search = Search::ControlledWitness;
            self.out.summary.selected_schedule = Some(index);
        }
        self.out.evidence = Some(attempt);
        Ok(pass)
    }
}

fn verify_witness(
    active: ActiveBody<'_>,
    length: u64,
    w: &Witness,
    budget: &mut MeasurementBudget<'_>,
) -> Result<bool, Failure> {
    let Some(index) = w.schedule else {
        return Ok(false);
    };
    if index >= active.schedules() || w.rates != active.rates {
        return Ok(false);
    }
    if !(2..=w.knots.len()).contains(&w.len) || (length == 0 && w.len != 2) {
        return Ok(false);
    }
    let within = |state: State, domain: Domain| {
        state
            .into_iter()
            .zip(domain)
            .all(|(v, [lo, hi])| lo <= v && v <= hi)
    };
    let first = w.knots[0];
    let last = w.knots[w.len - 1];
    if first.at_mm != 0
        || last.at_mm != length
        || !within(first.state, active.entry)
        || !within(last.state, active.exit)
    {
        return Ok(false);
    }
    // 直接从原始阶段读取约束。搜索可在阶段内增加节点，不能省略阶段边界。
    // 每个闭盒是凸集，两个端点都在域内即可覆盖整条线性插值段。
    let single = [Phase {
        end_mm: length,
        domain: active.domain,
    }];
    let phases = match active.modes {
        Modes::Single => &single[..],
        Modes::Alternatives(list) => list[index].phases,
    };
    let mut phase = 0;
    for pair in w.knots().windows(2) {
        budget.charge()?;
        let Some(current) = phases.get(phase) else {
            return Ok(false);
        };
        let (a, b) = (pair[0], pair[1]);
        if (length > 0 && a.at_mm >= b.at_mm)
            || b.at_mm > current.end_mm
            || !within(a.state, current.domain)
            || !within(b.state, current.domain)
            || (0..3).any(|i| (length == 0 || active.rates[i] == 0.) && a.state[i] != b.state[i])
        {
            return Ok(false);
        }
        if b.at_mm == current.end_mm {
            phase += 1;
        }
    }
    Ok(phase == phases.len())
}

pub(crate) fn search<'a>(
    net: &'a SharedNetworkRevision,
    trial: &Trial<'_>,
    active: ActiveBody<'_>,
    reference: &MotionReport<'_>,
    budget: &mut MeasurementBudget<'_>,
    room: bool,
) -> Outcome<'a> {
    let before = budget.used();
    let mut solver = Solver {
        net,
        trial,
        active,
        budget,
        room,
        prior_windows: reference.reserved_windows(),
        out: Outcome {
            stop: None,
            summary: SearchSummary::default(),
            evidence: None,
            verdict: Verdict::Unproven,
            search: Search::Incomplete,
        },
    };
    if solver.solve(reference).is_err() {
        solver.out.search = Search::WorkLimit;
        solver.out.verdict = Verdict::Unproven;
    }
    solver.out.summary.work = solver.budget.used() - before;
    solver.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cancellation, Schedule};
    use std::num::NonZeroU64;

    #[test]
    fn verifier_rebuilds_every_phase_boundary_before_using_the_geometry() {
        let domain = [[0., 0.01], [0.; 2], [0.; 2]];
        let high = [[0.01; 2], [0.; 2], [0.; 2]];
        let stop = Cancellation::default();
        let mut budget = MeasurementBudget::new(1000, &stop);
        let phases = [
            Phase {
                end_mm: 500,
                domain: high,
            },
            Phase {
                end_mm: 1000,
                domain,
            },
        ];
        let modes = [Schedule {
            id: NonZeroU64::MIN,
            phases: &phases,
        }];
        let active = ActiveBody {
            model: 1,
            load: 1,
            source: NonZeroU64::MIN,
            speed_m_s: [0., 10.],
            domain,
            rates: [0.; 3],
            entry: domain,
            exit: domain,
            modes: Modes::Alternatives(&modes),
            protected: None,
        };
        let mut original = Witness::reference(1000);
        original.len = 3;
        original.schedule = Some(0);
        for (k, t) in original.knots.iter_mut().zip([0, 500, 1000]) {
            *k = Knot {
                at_mm: t,
                state: [0.01, 0., 0.],
            };
        }
        let mut valid = |w: &Witness| verify_witness(active, 1000, w, &mut budget).unwrap();
        assert!(valid(&original));
        for len in [0, 1, 2, usize::MAX] {
            assert!(!valid(&Witness { len, ..original }));
        }
        let mut invalid = original;
        invalid.knots[1].state[0] = f64::NAN;
        assert!(!valid(&invalid));
        invalid = original;
        invalid.knots[1].at_mm = 0;
        assert!(!valid(&invalid));
        assert!(!valid(&Witness {
            schedule: Some(1),
            ..original
        }));
        assert!(!valid(&Witness {
            rates: [0.01, 0., 0.],
            ..original
        }));
        let mut boundary = original;
        boundary.knots[1].at_mm += 1;
        assert!(!valid(&boundary));
        let mut jump = original;
        jump.knots[2].state = [0.; 3];
        assert!(!valid(&jump));
        let mut wrong_mode = original;
        for k in &mut wrong_mode.knots {
            k.state = [0.; 3];
        }
        assert!(!valid(&wrong_mode));
    }
}
