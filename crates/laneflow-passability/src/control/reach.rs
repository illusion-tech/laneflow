mod lift;

use super::*;
use crate::input::MAX_PHASES;
use crate::windows::Plan;

type R = [f64; 2];

fn intersection(a: R, b: R) -> R {
    [a[0].max(b[0]), a[1].min(b[1])]
}
fn valid(a: R) -> bool {
    a[0] <= a[1]
}
fn step(r: R, cap: f64) -> R {
    if cap.is_infinite() {
        return [f64::NEG_INFINITY, f64::INFINITY];
    }
    [add(r[0], -cap)[0], add(r[1], cap)[1]]
}

#[derive(Clone, Copy)]
pub(super) struct Chain {
    pub len: usize,
    pub plan: Option<Plan>,
    pub ends: [u64; MAX_PHASES + 1],
    pub outer: [Domain; MAX_PHASES + 1],
    phases: [Domain; MAX_PHASES],
    // 内界只用于生成候选，不能用于证明不可达。
    safe: [State; MAX_PHASES],
    caps: [State; MAX_PHASES],
}

impl Chain {
    pub fn new(active: ActiveBody<'_>, index: usize, length: u64) -> Self {
        let mut result = Self {
            len: 1,
            plan: None,
            ends: [0; MAX_PHASES + 1],
            outer: [active.domain; MAX_PHASES + 1],
            phases: [active.domain; MAX_PHASES],
            safe: [[0.; 3]; MAX_PHASES],
            caps: [[0.; 3]; MAX_PHASES],
        };
        // 只要每个阶段都能保留中间状态，就在各阶段内再加一个可调节点。
        // 额外节点只增加构造机会，不把线性插值当成排除任意连续轨迹的前提。
        let with_midpoints = match active.modes {
            Modes::Single => true,
            Modes::Alternatives(list) => list[index].phases.len() <= MAX_PHASES / 2,
        };
        let mut push = |phase: Phase| {
            let start = result.ends[result.len - 1];
            if with_midpoints && phase.end_mm - start > 1 {
                let i = result.len;
                result.ends[i] = start + (phase.end_mm - start) / 2;
                result.phases[i - 1] = phase.domain;
                result.len += 1;
            }
            let i = result.len;
            result.ends[i] = phase.end_mm;
            result.phases[i - 1] = phase.domain;
            result.len += 1;
        };
        match active.modes {
            Modes::Single => push(Phase {
                end_mm: length,
                domain: active.domain,
            }),
            Modes::Alternatives(list) => {
                for phase in list[index].phases {
                    push(*phase);
                }
            }
        }
        result
    }

    pub fn interior(
        &self,
        active: ActiveBody<'_>,
        index: usize,
        reference: &MotionReport<'_>,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Option<Witness>, Failure> {
        let mut heights = active.domain[0];
        for domain in &self.outer[..self.len] {
            budget.charge()?;
            if domain[1..].iter().any(|&[lo, hi]| lo > 0. || hi < 0.) {
                return Ok(None);
            }
            heights = intersection(heights, domain[0]);
        }
        for m in reference.minima.iter().flatten() {
            budget.charge()?;
            let upper = m.metres[1];
            match m.constraint {
                crate::Constraint::Ground(_) => heights[0] = heights[0].max((-upper).next_up()),
                crate::Constraint::Compression(_) => heights[0] = heights[0].max(-upper),
                crate::Constraint::Droop(_) => heights[1] = heights[1].min(upper),
                _ => (),
            }
        }
        if !valid(heights) {
            return Ok(None);
        }
        let mut result = Witness::reference(self.ends[self.len - 1]);
        result.len = self.len;
        result.schedule = Some(index);
        result.rates = active.rates;
        let height = heights[0].midpoint(heights[1]);
        for k in 0..self.len {
            result.knots[k] = Knot {
                at_mm: self.ends[k],
                state: [height, 0., 0.],
            };
        }
        Ok(Some(result))
    }

    fn allowed(&self, k: usize, active: ActiveBody<'_>) -> Domain {
        let incoming = if k == 0 {
            active.entry
        } else {
            self.phases[k - 1]
        };
        let outgoing = if k + 1 == self.len {
            active.exit
        } else {
            self.phases[k]
        };
        std::array::from_fn(|i| intersection(incoming[i], outgoing[i]))
    }

    pub fn accepts(&self, k: usize, x: State, active: ActiveBody<'_>) -> bool {
        self.allowed(k, active)
            .into_iter()
            .zip(x)
            .all(|([lo, hi], v)| lo <= v && v <= hi)
    }

    pub fn permits_zero(
        &self,
        active: ActiveBody<'_>,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<bool, Failure> {
        for k in 0..self.len {
            budget.charge()?;
            if !self.accepts(k, [0.; 3], active) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn only_zero(&self, active: ActiveBody<'_>) -> bool {
        self.outer[..self.len].iter().all(|r| *r == [[0.; 2]; 3])
            && (self.ends[self.len - 1] == 0
                || (0..3).all(|i| {
                    active.rates[i] == 0.
                        || self.phases[..self.len - 1].iter().all(|p| p[i] == [0.; 2])
                }))
    }

    pub fn propagate(
        &mut self,
        active: ActiveBody<'_>,
        net: &SharedNetworkRevision,
        t: &Trial<'_>,
        reference: &MotionReport<'_>,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Option<Exclusion>, Failure> {
        self.plan = reference
            .windows
            .as_ref()
            .and_then(|w| Plan::new(t, w.mode));
        for k in 0..self.len {
            budget.charge()?;
            self.outer[k] = self.allowed(k, active);
            if !self.outer[k].into_iter().all(valid) {
                return Ok(Some(Exclusion::Boundary { knot: k as u8 }));
            }
            if k == 0 {
                continue;
            }
            let [lo, hi] = [self.ends[k - 1], self.ends[k]];
            let factors = if lo == hi {
                [0.; 2]
            } else if let Some(plan) = self.plan {
                // 每个主体只计相交的参数段。跨缝补查不会增加可用的行驶时间。
                let mut at = lo;
                let mut result = [f64::INFINITY, 0_f64];
                while at < hi {
                    let window = plan.main_at(at);
                    let end = hi.min(window.travel_mm[1]);
                    let range = [at * 1_000_000, end * 1_000_000];
                    let (part, audit) = budget.in_window(&t.track, window, |b| {
                        factors(net, t, active.rates[0], range, b, 0)
                    })?;
                    let bounds = part?;
                    if audit.conflict.is_some() {
                        result = [0., f64::INFINITY];
                        break;
                    }
                    result = [result[0].min(bounds[0]), result[1].max(bounds[1])];
                    at = end;
                }
                result
            } else {
                factors(
                    net,
                    t,
                    active.rates[0],
                    [lo * 1_000_000, hi * 1_000_000],
                    budget,
                    0,
                )?
            };
            let len = (hi - lo) as f64 / 1_000.;
            for (i, rate) in active.rates.into_iter().enumerate() {
                budget.charge()?;
                if rate > 0. && hi > lo {
                    self.caps[k - 1][i] = ((len.next_up() * factors[1]).next_up() * rate).next_up();
                    self.safe[k - 1][i] = ((len.next_down() * factors[0]).next_down() * rate)
                        .next_down()
                        .max(0.);
                }
            }
        }
        self.tighten(budget)
    }

    pub fn tighten(
        &mut self,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Option<Exclusion>, Failure> {
        for k in 1..self.len {
            for i in 0..3 {
                budget.charge()?;
                let domain = step(self.outer[k - 1][i], self.caps[k - 1][i]);
                self.outer[k][i] = intersection(self.outer[k][i], domain);
                if !valid(self.outer[k][i]) {
                    return Ok(Some(Exclusion::Rate { knot: k as u8 }));
                }
            }
        }
        // 先从全部合法入口前推，再与可到达出口的域相交。不能逐接缝重选入口。
        for k in (1..self.len).rev() {
            for i in 0..3 {
                budget.charge()?;
                let r = step(self.outer[k][i], self.caps[k - 1][i]);
                self.outer[k - 1][i] = intersection(self.outer[k - 1][i], r);
                if !valid(self.outer[k - 1][i]) {
                    return Ok(Some(Exclusion::Rate { knot: k as u8 }));
                }
            }
        }
        Ok(None)
    }

    // 选取对车身位移影响最大的未决分量。决策只影响遍历次序，
    // 两个闭子域合起来仍包含父域上的全部控制序列。
    pub fn split(
        &self,
        body: BodyEnvelope,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Option<[Self; 2]>, Failure> {
        let weights = [
            1.,
            body.front_from_rear_m.max(body.rear_overhang_m),
            body.half_width_m,
        ];
        let mut widest = 0.;
        let mut selected = None;
        for (k, domain) in self.outer[..self.len].iter().enumerate() {
            for (axis, weight) in weights.into_iter().enumerate() {
                budget.charge()?;
                let [a, b] = domain[axis];
                let width = (b - a) * weight;
                let mid = a.midpoint(b);
                if a < mid && mid < b && width > widest {
                    widest = width;
                    selected = Some((k, axis, mid));
                }
            }
        }
        let Some((k, axis, mid)) = selected else {
            return Ok(None);
        };
        budget.charge()?;
        let mut low = *self;
        let mut high = *self;
        low.outer[k][axis][1] = mid;
        high.outer[k][axis][0] = mid;
        Ok(Some([low, high]))
    }

    pub fn impossible_at_knot(
        &self,
        net: &SharedNetworkRevision,
        t: &Trial<'_>,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<bool, Failure> {
        for k in 0..self.len {
            budget.charge()?;
            if k > 0 && self.ends[k] == self.ends[k - 1] {
                continue;
            }
            match violation(net, t, self.ends[k], self.outer[k], self.plan, budget) {
                Ok(true) => return Ok(true),
                Err(Failure::WorkLimit) => return Err(Failure::WorkLimit),
                _ => (),
            }
        }
        Ok(false)
    }

    pub fn propose(
        &self,
        active: ActiveBody<'_>,
        index: usize,
        choice: Proposal,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Option<Witness>, Failure> {
        let mut w = Witness::reference(self.ends[self.len - 1]);
        w.rates = active.rates;
        w.schedule = Some(index);
        w.len = self.len;
        let mut possible = self.outer;
        for k in (1..self.len).rev() {
            budget.charge()?;
            for i in 0..3 {
                let cap = if choice.constant {
                    0.
                } else {
                    self.safe[k - 1][i]
                };
                let clipped = intersection(possible[k - 1][i], step(possible[k][i], cap));
                if !valid(clipped) {
                    return Ok(None);
                }
                possible[k - 1][i] = clipped;
            }
        }
        for (k, ranges) in possible.iter().enumerate().take(self.len) {
            budget.charge()?;
            let mut point = [0.; 3];
            for i in 0..3 {
                let range = if k == 0 {
                    ranges[i]
                } else {
                    let cap = if choice.constant {
                        0.
                    } else {
                        self.safe[k - 1][i]
                    };
                    intersection(ranges[i], step([w.knots[k - 1].state[i]; 2], cap))
                };
                if !valid(range) {
                    return Ok(None);
                }
                point[i] = choice.pick(range, i);
            }
            w.knots[k] = Knot {
                at_mm: self.ends[k],
                state: point,
            };
        }
        Ok(Some(w))
    }
}

// 向下界定构造用的水平行程，向上界定所有合法调整的时间。
// 算不出界时放宽必要条件，后续仍须按区间导数核实真实速率。
fn factors(
    net: &SharedNetworkRevision,
    t: &Trial<'_>,
    lift_rate: f64,
    range: [u64; 2],
    budget: &mut MeasurementBudget<'_>,
    depth: u8,
) -> Result<R, Failure> {
    let unavailable = [0., f64::INFINITY];
    let split = match budget.section(net, &t.track, range) {
        Ok(section) => match section.control_factors(t.steering.speed_m_s, lift_rate) {
            Ok(bounds) => return Ok(bounds),
            Err(Failure::Pose | Failure::TravelResolution) => None,
            Err(_) => return Ok(unavailable),
        },
        Err(SectionError::SplitAt(cut)) => Some(cut),
        Err(SectionError::Geometry(Failure::WorkLimit)) => return Err(Failure::WorkLimit),
        Err(SectionError::Geometry(Failure::Pose | Failure::Projection)) => None,
        Err(_) => return Ok(unavailable),
    };
    // 只细分窗口内的导数包络，不变更求根域。任何未核清的子段都使外包退回无穷。
    if depth >= 24 || (split.is_none() && (depth >= 8 || range[1] - range[0] <= 1)) {
        return Ok(unavailable);
    }
    budget.charge()?;
    let cut = split.unwrap_or_else(|| range[0] + (range[1] - range[0]) / 2);
    let a = factors(net, t, lift_rate, [range[0], cut], budget, depth + 1)?;
    if a == unavailable {
        return Ok(a);
    }
    let b = factors(net, t, lift_rate, [cut, range[1]], budget, depth + 1)?;
    Ok([a[0].min(b[0]), a[1].max(b[1])])
}

#[derive(Clone, Copy)]
pub(super) enum Sample {
    High,
    Middle,
    Low,
}

#[derive(Clone, Copy)]
pub(super) struct Proposal {
    pub constant: bool,
    pub sample: Sample,
}

impl Proposal {
    fn pick(self, [lo, hi]: R, axis: usize) -> f64 {
        match self.sample {
            Sample::Middle => lo.midpoint(hi),
            _ if axis > 0 => 0_f64.clamp(lo, hi),
            Sample::High => hi,
            Sample::Low => lo,
        }
    }
}

pub(super) enum ExclusionResult {
    All(u16),
    Open,
}

const DEPTH: usize = 5;
pub(super) type Pending = [(Domain, usize); DEPTH + 1];

/// 对一个必经位置的整域作区间排除。每次在父域内部切开，两个闭子域都须排除。
/// 任一求界不足、到达分辨率或分支未穷尽，都不能据此判失败。
pub(super) fn exclude(
    net: &SharedNetworkRevision,
    t: &Trial<'_>,
    at_mm: u64,
    domain: Domain,
    plan: Option<Plan>,
    budget: &mut MeasurementBudget<'_>,
) -> Result<ExclusionResult, Failure> {
    let mut pending: Pending = [(domain, 0); DEPTH + 1];
    let mut count = 1;
    let mut leaves = 0;
    while count > 0 {
        budget.charge()?;
        count -= 1;
        let (ranges, depth) = pending[count];
        match violation(net, t, at_mm, ranges, plan, budget) {
            Ok(true) => {
                leaves += 1;
                continue;
            }
            Err(Failure::WorkLimit) => return Err(Failure::WorkLimit),
            Err(_) => return Ok(ExclusionResult::Open),
            Ok(false) => (),
        }
        if depth == DEPTH {
            return Ok(ExclusionResult::Open);
        }
        let mut width = 0.;
        let mut axis = None;
        for (i, [lo, hi]) in ranges.into_iter().enumerate() {
            let m = lo.midpoint(hi);
            if lo < m && m < hi && hi - lo > width {
                axis = Some((i, m));
                width = hi - lo;
            }
        }
        let Some((i, m)) = axis else {
            return Ok(ExclusionResult::Open);
        };
        budget.charge()?;
        let mut low = ranges;
        let mut high = ranges;
        low[i][1] = m;
        high[i][0] = m;
        pending[count] = (high, depth + 1);
        pending[count + 1] = (low, depth + 1);
        count += 2;
    }
    Ok(ExclusionResult::All(leaves))
}

fn violation(
    net: &SharedNetworkRevision,
    t: &Trial<'_>,
    at: u64,
    domain: Domain,
    plan: Option<Plan>,
    budget: &mut MeasurementBudget<'_>,
) -> Result<bool, Failure> {
    let Some(plan) = plan else {
        return at_point(net, t, at, domain, budget);
    };
    let (proof, audit) = budget.in_window(&t.track, plan.main_at(at), |b| {
        at_point(net, t, at, domain, b)
    })?;
    Ok(proof? && audit.conflict.is_none())
}

fn at_point(
    net: &SharedNetworkRevision,
    t: &Trial<'_>,
    at: u64,
    domain: Domain,
    budget: &mut MeasurementBudget<'_>,
) -> Result<bool, Failure> {
    let travel_nm = [at * 1_000_000; 2];
    let section = budget
        .section(net, &t.track, travel_nm)
        .map_err(|e| match e {
            SectionError::Geometry(reason) => reason,
            SectionError::SplitAt(_) => Failure::SteeringSeam,
        })?
        .adjustment_box(domain, budget)?;
    let wheelbase = t.track.axles.wheelbase_m;
    let width = [-t.body.half_width_m, t.body.half_width_m];
    let parts = [
        None,
        Some([[wheelbase, t.body.front_from_rear_m], width]),
        Some([[0., wheelbase], width]),
        Some([[-t.body.rear_overhang_m, 0.], width]),
    ];
    let mut opposing = lift::Bounds::default();
    for (i, patch_m) in parts.into_iter().enumerate() {
        let leaf = Leaf::measure(
            &section,
            t,
            i.saturating_sub(1),
            Location { travel_nm, patch_m },
            budget,
        )?;
        for (j, value) in leaf.values.iter().enumerate() {
            let Some(m) = value else { continue };
            budget.charge()?;
            if m.constraint.classify(m.metres) == Verdict::Fail {
                return Ok(true);
            }
            if domain[0][0] < domain[0][1] && domain[1..] == [[0.; 2]; 2] {
                opposing.include(m.constraint, [leaf.centre_lower[j], m.metres[1]]);
            }
        }
    }
    opposing.excludes(domain[0], budget)
}
