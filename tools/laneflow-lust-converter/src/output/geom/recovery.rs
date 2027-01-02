//! 保持焊接点与端点切向的内部边几何恢复，使用与参考发射相同的规范坐标。

use super::*;
use crate::ModelFault;
pub(in crate::output) mod arrival;
mod balanced_turn;
mod biarc;
mod chord_lengths;
mod end_compensation;
pub(in crate::output) mod external;
mod internal_allocation;
mod internal_turn;
mod knot;
pub(in crate::output) use knot::align_cap;
mod metric_chords;
pub(in crate::output) mod paired;
pub(crate) mod quality;
mod ranked_turn;
mod retained;
mod review;
pub(in crate::output) use review::EndpointRetry;
#[cfg(test)]
pub(in crate::output) use review::observe_reviews;
mod shared_turn;
mod source_turn;
mod turn_rounding;

pub(super) const SCAN_STEPS: usize = 512;

pub(super) fn scan(span: &BezierSpan) -> (Option<Vec<f64>>, u64) {
    let Some(mut prev) = unit(cubic_tangent_at(span.a, span.c1, span.c2, span.b, 0.0)) else {
        return (None, 1);
    };
    let mut cumulative = vec![0.0; SCAN_STEPS + 1];
    for k in 1..=SCAN_STEPS {
        let dir = unit(cubic_tangent_at(
            span.a,
            span.c1,
            span.c2,
            span.b,
            k as f64 / SCAN_STEPS as f64,
        ))
        .unwrap_or(prev);
        cumulative[k] = cumulative[k - 1] + angle_rad(prev, dir);
        prev = dir;
    }
    if cumulative[SCAN_STEPS] <= 1e-12 {
        (None, 513)
    } else {
        (Some(cumulative), 513)
    }
}

pub(super) fn split_params(cumulative: &[f64], n: u32) -> Vec<f64> {
    let mut params = vec![0.0; n as usize + 1];
    *params.last_mut().unwrap() = 1.0;
    let mut scan = 0;
    for (k, slot) in params.iter_mut().enumerate().take(n as usize).skip(1) {
        let target = cumulative[SCAN_STEPS] * k as f64 / n as f64;
        while scan + 1 < cumulative.len() && cumulative[scan + 1] < target {
            scan += 1;
        }
        let t = if cumulative[scan + 1] > cumulative[scan] {
            let f = (target - cumulative[scan]) / (cumulative[scan + 1] - cumulative[scan]);
            (scan as f64 + f) / SCAN_STEPS as f64
        } else {
            scan as f64 / SCAN_STEPS as f64
        };
        *slot = t.clamp(0.0, 1.0);
    }
    params
}

pub(super) fn split(c: [Vec3; 4], t: f64) -> ([Vec3; 4], [Vec3; 4]) {
    let lerp = |p, q| add(p, scale(sub(q, p), t));
    let p01 = lerp(c[0], c[1]);
    let p12 = lerp(c[1], c[2]);
    let p23 = lerp(c[2], c[3]);
    let p012 = lerp(p01, p12);
    let p123 = lerp(p12, p23);
    let p = lerp(p012, p123);
    ([c[0], p01, p012, p], [p, p123, p23, c[3]])
}

pub(super) fn restricted(c: [Vec3; 4], a: f64, b: f64) -> [Vec3; 4] {
    let left = if b == 1.0 { c } else { split(c, b).0 };
    if a == 0.0 { left } else { split(left, a / b).1 }
}

pub(super) fn distance_to_chord(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let d = sub(b, a);
    let t = (dot(sub(p, a), d) / dot(d, d)).clamp(0.0, 1.0);
    norm(sub(p, add(a, scale(d, t))))
}

const MAX_SPANS: usize = 6;
const MAX_PIECES: u32 = 96;
const FACTORS: [f64; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0];
const POOL: usize = 8;
/// 候选名单的得分档宽为 2⁻³⁰。
const SCORE_BUCKETS_PER_UNIT: f64 = (1_u64 << 30) as f64;
const CHORD_ERROR_METERS: f64 = 0.01;
const END_CLAMP_DEGREES: f64 = 0.95;
type Control = [Vec3; 6];

struct Units(u64);

struct SearchBudget {
    partitions: Units,
    sampling: Units,
    fit: Units,
}

impl SearchBudget {
    fn partition(&mut self) -> Result<()> {
        self.partitions
            .take(1)
            .ok_or_else(|| ModelFault::BudgetPartitions.because("budget_stopped: partitions"))
    }

    fn fit(&mut self, controls: &[Control], source: &[Vec3]) -> Result<quality::Fit> {
        quality::fit(controls, source, &mut self.fit)
            .ok_or_else(|| ModelFault::BudgetSourceFit.because("budget_stopped: source fit"))
    }
}

impl Units {
    fn take(&mut self, n: u64) -> Option<()> {
        self.0 = self.0.checked_sub(n)?;
        Some(())
    }

    fn sample(&mut self, n: u64) -> Result<()> {
        self.take(n)
            .ok_or_else(|| ModelFault::BudgetSampling.because("budget_stopped: sampling"))
    }
}

impl quality::DistanceBudget for Units {
    fn charge(&mut self, n: u64) -> bool {
        self.take(n).is_some()
    }
}

#[derive(Clone, Debug)]
pub(in crate::output) struct Candidate {
    pub(in crate::output) repaired: RepairedCurve,
    pub(in crate::output) observation: GeometryObservation,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum RecoveryMethod {
    LocalSampling(retained::LocalSampling),
    LocalRefit {
        #[serde(flatten)]
        sample: retained::LocalSampling,
        #[serde(rename = "turnRadians")]
        turn_radians: f64,
    },
    TangentBiarc(biarc::Parameters),
    HeadingChain(internal_turn::Parameters),
    HeadingEndpoint {
        seed: internal_turn::Parameters,
        side: usize,
        degrees: f64,
    },
    BalancedTurn(balanced_turn::Parameters),
    SourceTurn(source_turn::Parameters),
    SharedTurn(shared_turn::Parameters),
    PairedTurn(paired::Parameters),
    MetricChords(metric_chords::Parameters),
    RankedTurn(ranked_turn::Parameters),
    InternalAllocation(internal_allocation::Parameters),
    EndCompensation(end_compensation::Parameters),
    ExternalFillet(external::Fillet),
    ExternalBearingMesh(external::BearingMesh),
    ExternalSourceCorners(external::SourceCorners),
    ExternalClearance(external::SourceCorners),
    ExternalArrival {
        seed: usize,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GeometryObservation {
    /// 初选有分支交会变化，仅从原严格池改选的内边。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(in crate::output) strict_branch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle_factors: Option<[f64; 2]>,
    #[serde(flatten)]
    method: Option<RecoveryMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_budget_stop: Option<Box<external::BudgetStop>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    arrival_knot_edits: Vec<knot::Edit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::output) source_deviation: Option<Box<crate::output::source_shape::Deviation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shape_budget_stop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retained_reference_knot: Option<usize>,
    crossed_fillet_knots: Vec<usize>,
    source_shape_m: f64,
    reference_length_estimates_m: [f64; 2],
    candidate_length_estimates_m: [f64; 2],
    reference_fit_m: quality::Fit,
    #[serde(skip_serializing_if = "Option::is_none")]
    authored_fit_m: Option<quality::Fit>,
    candidate_fit_m: quality::Fit,
    absolute_fit_m: quality::Fit,
    canonical_arc_m: f64,
}

fn controls(curve: SpanCurve) -> Control {
    match curve {
        SpanCurve::Line(a, b, d) => [
            a,
            add(a, scale(sub(b, a), 1.0 / 3.0)),
            add(a, scale(sub(b, a), 2.0 / 3.0)),
            b,
            d,
            d,
        ],
        SpanCurve::Cubic(s) => [s.a, s.c1, s.c2, s.b, s.dir_a, s.dir_b],
    }
}

fn line_controls(points: &[Vec3]) -> Vec<Control> {
    points
        .windows(2)
        .map(|w| controls(SpanCurve::Line(w[0], w[1], [0.0; 3])))
        .collect()
}

fn point(c: &Control, t: f64) -> Vec3 {
    if t == 0.0 {
        c[0]
    } else if t == 1.0 {
        c[3]
    } else {
        cubic_at(c[0], c[1], c[2], c[3], t)
    }
}

fn reference_points(curves: &[Control]) -> Vec<Vec3> {
    let mut points = Vec::with_capacity(SCAN_STEPS * curves.len() + 1);
    for c in curves {
        for k in 0..=SCAN_STEPS {
            let p = quantize_vec3(point(c, k as f64 / SCAN_STEPS as f64)).map(f64::from);
            if points.last() != Some(&p) {
                points.push(p);
            }
        }
    }
    points
}

pub(super) fn length_estimates(curves: &[Control]) -> [f64; 2] {
    let mut length = [0.0; 2];
    for c in curves {
        for k in 0..4_096 {
            let part = restricted(
                [c[0], c[1], c[2], c[3]],
                f64::from(k) / 4_096.0,
                f64::from(k + 1) / 4_096.0,
            );
            length[0] += norm(sub(part[3], part[0]));
            length[1] += part.windows(2).map(|w| norm(sub(w[1], w[0]))).sum::<f64>();
        }
    }
    length
}

pub(in crate::output) fn line_points(program: &re::RoadEditingCurveProgram) -> Option<Vec<Vec3>> {
    let coords = |p: re::RoadEditingPoint3| [p.x(), p.y(), p.z()];
    std::iter::once(Some(coords(program.start())))
        .chain(program.segments().iter().map(|s| match s.geometry() {
            re::RoadEditingCurveSegmentGeometry::Line { end } if s.canvas_selection().is_none() => {
                Some(coords(end))
            }
            _ => None,
        }))
        .collect()
}

fn attempt<'a>(
    start: Vec3,
    chords: impl Iterator<Item = (&'a Control, f64, f64)>,
    clamps: [Option<Vec3>; 2],
    sampling: &mut Units,
) -> Result<Option<RepairedCurve>> {
    attempt_for_profile(
        start,
        chords,
        clamps,
        sampling,
        GeometryDirectionProfile::Balanced2Deg,
    )
}

fn attempt_for_profile<'a>(
    start: Vec3,
    chords: impl Iterator<Item = (&'a Control, f64, f64)>,
    clamps: [Option<Vec3>; 2],
    sampling: &mut Units,
    direction: GeometryDirectionProfile,
) -> Result<Option<RepairedCurve>> {
    let mut sink = EmissionSink::new(start);
    let mut first_dir = None;
    let mut authored = None;
    for (c, lo, hi) in chords {
        sampling.sample(7)?;
        let from = point(c, lo);
        let a = quantize_vec3(from).map(f64::from);
        let end = point(c, hi);
        if direction == GeometryDirectionProfile::Compact5Deg {
            sampling.sample(1)?;
            let chord = sub(end, from);
            if authored.is_some_and(|last| !re::accepts_line_join(direction, last, chord)) {
                return Ok(None);
            }
            authored = Some(chord);
        }
        let b = quantize_vec3(end).map(f64::from);
        if quality::chord_error(restricted([c[0], c[1], c[2], c[3]], lo, hi), a, b)
            > CHORD_ERROR_METERS
            || sink.push_for_profile(end, direction).is_err()
        {
            return Ok(None);
        }
        if first_dir.is_none() {
            first_dir = sink.prev_dir;
        }
    }
    if [first_dir, sink.prev_dir]
        .into_iter()
        .zip(clamps)
        .any(|(dir, clamp)| {
            dir.zip(clamp)
                .is_some_and(|(d, c)| angle_rad(d, c).to_degrees() > END_CLAMP_DEGREES)
        })
    {
        return Ok(None);
    }
    Ok(Some(RepairedCurve {
        program: re::RoadEditingCurveProgram::try_new(point3(start)?, sink.segments)?,
        quantized_arc_meters: sink.total_arc_meters,
    }))
}

struct Proposal {
    repaired: RepairedCurve,
    method: Option<RecoveryMethod>,
    controls: Vec<Control>,
    kept_knot: Option<usize>,
    factors: [f64; 2],
    score: [f64; 2],
}

/// 新候选在按得分升序排列、至多 `limit` 项的名单中的插入位置；落到名单之外，或得分与已有项
/// 同档时为 `None`。
///
/// 只改端偏角、角增量或预留弦长的候选常共用最差拟合处，得分相等或只差末位。同一档只留最先
/// 枚举的一项，有限的名额才能覆盖不同的形状；点列相同的候选得分相同，也由此排除。末位差异
/// 只在得分跨过档界时改变取舍。
fn ranked_slot<T>(
    list: &[T],
    score: impl Fn(&T) -> f64,
    candidate: f64,
    limit: usize,
) -> Option<usize> {
    let bucket = |s: f64| (s * SCORE_BUCKETS_PER_UNIT).round();
    let index = list.partition_point(|item| score(item) < candidate);
    // 档号随得分单调，同档的项只可能紧挨插入位置。
    let same = |i: usize| {
        list.get(i)
            .is_some_and(|item| bucket(score(item)) == bucket(candidate))
    };
    (index < limit && !same(index) && !index.checked_sub(1).is_some_and(same)).then_some(index)
}

#[derive(Default)]
struct ProposalPool {
    programs: Vec<Proposal>,
    seen: std::collections::BTreeSet<Vec<[u32; 3]>>,
    /// 同一机动的外边须使用较大来源偏差时，本内边受检的分流、合流端。
    branch_candidates: shared_turn::Alternatives,
    /// 仅显式恢复时保留已发射但超出稀疏拟合上限的弦链。
    sparse_rejects: Option<Vec<Proposal>>,
}

impl ProposalPool {
    fn retain_rejected(&mut self, p: Proposal) {
        // 严格等角、共享点各至多四项。两点补偿原解与邻点解各至多八项。
        if let Some(rejects) = &mut self.sparse_rejects
            && rejects.len() < 3 * POOL
        {
            rejects.push(p);
        }
    }

    fn insert(&mut self, candidate: Proposal, reference_arc: f64) {
        let key = line_points(&candidate.repaired.program)
            .expect("emitted line program")
            .into_iter()
            .map(|p| quantize_vec3(p).map(f32::to_bits))
            .collect();
        if self.seen.insert(key) {
            self.programs.push(candidate);
            self.programs.sort_by(|a, b| {
                a.score[0]
                    .total_cmp(&b.score[0])
                    .then_with(|| a.score[1].total_cmp(&b.score[1]))
                    .then_with(|| {
                        (a.repaired.quantized_arc_meters - reference_arc)
                            .abs()
                            .total_cmp(&(b.repaired.quantized_arc_meters - reference_arc).abs())
                    })
            });
            self.programs.truncate(POOL);
        }
    }
}

fn joined(first: &Control, last: &Control, factors: [f64; 2]) -> Control {
    let handle = norm(sub(last[3], first[0])) / 3.0;
    [
        first[0],
        add(first[0], scale(first[4], handle * factors[0])),
        sub(last[3], scale(last[5], handle * factors[1])),
        last[3],
        first[4],
        last[5],
    ]
}

fn forward_controls(c: &Control) -> bool {
    let axis = sub(c[3], c[0]);
    c[..4].windows(2).all(|w| dot(sub(w[1], w[0]), axis) >= 0.0)
}

/// 单失败内部边先尝试整段合并，再尝试保留一个来源弯点。两端保持原参考的位置与方向。
#[cfg(test)]
pub(in crate::output) fn candidates(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
) -> Result<Vec<Candidate>> {
    short_candidates(points, clamps, false)
}

#[cfg(test)]
pub(in crate::output) fn candidates_for_profile(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
) -> Result<Vec<Candidate>> {
    short_candidates_for_profile(points, clamps, false, direction)
}

/// shape 启用可选来源拟合，并指明同一机动中需复核分合流的端点。
/// 只有原候选及可选拟合均为空时，才向分量查询最后一轮的资格。
pub(in crate::output) fn internal_candidates(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
    shape: Option<[bool; 2]>,
    can_balance: impl FnOnce() -> bool,
    retries: &mut Option<EndpointRetry>,
) -> Result<Vec<Candidate>> {
    select_short_candidates(
        points,
        clamps,
        false,
        direction,
        shape.map_or(ShapeReview::Strict, ShapeReview::Expanded),
        can_balance,
        retries,
    )
}

enum ShapeReview<'a> {
    Strict,
    Expanded([bool; 2]),
    Prepare(&'a mut Option<InternalRetry>),
}

enum InternalRetry {
    Shape(review::ShapeRetry),
    Branch(review::BranchRetry),
}

pub(in crate::output) struct InternalPool {
    candidates: Result<Vec<Candidate>>,
    retry: Option<InternalRetry>,
}

impl InternalPool {
    pub(in crate::output) fn prepare(
        points: &[Vec3],
        clamps: [Option<Vec3>; 2],
        direction: GeometryDirectionProfile,
        allow_shape: bool,
    ) -> Self {
        let mut retry = None;
        let shape = if allow_shape {
            ShapeReview::Prepare(&mut retry)
        } else {
            ShapeReview::Strict
        };
        let candidates =
            select_short_candidates(points, clamps, false, direction, shape, || false, &mut None);
        Self { candidates, retry }
    }

    pub(in crate::output) fn strict_candidates(&self) -> Vec<Candidate> {
        // 原候选若为空，严格轮仍可尝试配对。完整池的停止原因留给后续轮。
        self.candidates
            .iter()
            .flatten()
            .filter(|c| c.observation.source_deviation.is_none())
            .cloned()
            .collect()
    }

    pub(in crate::output) fn complete(self, shape: Option<[bool; 2]>) -> Result<Vec<Candidate>> {
        match self.retry.zip(shape) {
            Some((InternalRetry::Shape(retry), _)) => retry.complete(self.candidates),
            Some((InternalRetry::Branch(retry), sides)) if sides.contains(&true) => {
                let mut candidates = self.candidates?;
                retry.append(sides, &mut candidates);
                Ok(candidates)
            }
            _ => self.candidates,
        }
    }
}

fn short_candidates(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    external_lane: bool,
) -> Result<Vec<Candidate>> {
    short_candidates_for_profile(
        points,
        clamps,
        external_lane,
        GeometryDirectionProfile::Balanced2Deg,
    )
}

fn short_candidates_for_profile(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    external_lane: bool,
    direction: GeometryDirectionProfile,
) -> Result<Vec<Candidate>> {
    select_short_candidates(
        points,
        clamps,
        external_lane,
        direction,
        ShapeReview::Strict,
        || false,
        &mut None,
    )
}

fn short_reference(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    compact: bool,
    corners: Corners,
) -> Result<Option<(Vec<Span>, Vec<Control>)>> {
    if !(2..=MAX_SPANS + 1).contains(&points.len())
        || points.windows(2).any(|w| norm(sub(w[1], w[0])) <= 1e-9)
    {
        return Ok(None);
    }
    let source_spans = points.len() - 1;
    // 每个内部折点至多增加一个倒角段。稠密资格的距离预算正比于
    // 来源弦数与参考段数之积，紧凑档仍以原来的 6 × 6 为上限。
    let reference_limit = if compact {
        (2 * source_spans - 1).min(MAX_SPANS * MAX_SPANS / source_spans)
    } else {
        MAX_SPANS
    };
    let spans = repair_spans(points, corners)?;
    if spans.len() > reference_limit {
        return Ok(None);
    }
    let reference = spans
        .iter()
        .enumerate()
        .map(|(i, s)| span_curve(i, s, clamps[0], clamps[1], &spans).map(controls))
        .collect::<Result<Vec<_>>>()?;
    Ok(Some((spans, reference)))
}

fn select_short_candidates(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    external_lane: bool,
    direction: GeometryDirectionProfile,
    shape: ShapeReview<'_>,
    can_balance: impl FnOnce() -> bool,
    retries: &mut Option<EndpointRetry>,
) -> Result<Vec<Candidate>> {
    *retries = None;
    let compact = !external_lane && direction == GeometryDirectionProfile::Compact5Deg;
    let corners = Corners::of(external_lane);
    let Some((spans, reference)) = short_reference(points, clamps, compact, corners)? else {
        return Ok(Vec::new());
    };
    let old_length = length_estimates(&reference);
    let mut budget = SearchBudget {
        partitions: Units(32_768),
        sampling: Units(32_000_000),
        fit: Units(32_000_000),
    };
    let old_fit = budget.fit(&reference, points)?;
    let recover_shape = !matches!(shape, ShapeReview::Strict);
    let initial = ProposalPool {
        sparse_rejects: recover_shape.then(Vec::new),
        branch_candidates: shared_turn::Alternatives::new(if compact {
            match shape {
                ShapeReview::Strict => [false; 2],
                ShapeReview::Expanded(sides) => sides,
                ShapeReview::Prepare(_) => [true; 2],
            }
        } else {
            [false; 2]
        }),
        ..ProposalPool::default()
    };
    let (selected, strict_stop, mut transitions_left) = search(
        &reference,
        points,
        clamps,
        (old_length[0], old_fit),
        external_lane,
        initial,
        &mut budget,
    )?;
    let strict = selected.programs;
    let mut sparse_rejects = selected.sparse_rejects;
    let mut branches = (!selected.branch_candidates.is_empty()
        && matches!(
            strict.first().and_then(|p| p.method.as_ref()),
            Some(RecoveryMethod::SharedTurn(_))
        ))
    .then_some((selected.branch_candidates, selected.seen));
    let count = if compact { POOL } else { strict.len() };
    let mut review =
        review::Review::new(points, &reference, old_length, &spans, external_lane, count);
    #[cfg(test)]
    if !external_lane {
        review.track_independent();
    }
    if recover_shape {
        review.retain_shape_rejects();
    }
    // 惰性搜索：先选原有资格程序。紧凑档候选共用该边剩余的三域额度；
    // 所有阶段合计审查至多八项，局部耗尽仍允许后检已保留的候选。
    let mut deferred_shared = Vec::new();
    let mut deferred_heading = Vec::new();
    let mut offered = strict.len();
    let additional = [
        CompactFamily::HeadingChain,
        CompactFamily::SharedTurn,
        CompactFamily::EndCompensation,
        CompactFamily::DenseSharedTurn,
        CompactFamily::DenseHeadingChain,
        CompactFamily::RoundedEnds,
        CompactFamily::SourceGrid,
    ]
    .into_iter()
    .take_while(|_| compact)
    .map(|family| {
        // 原批次无严格合格项。后续各轮保留全部余额，不再比较分支端向。
        branches = None;
        let mut pool = ProposalPool::default();
        let stop = match family {
            CompactFamily::HeadingChain => internal_turn::search(
                points,
                clamps,
                old_length[0],
                old_fit,
                &mut budget,
                &mut pool,
                ReviewPolicy::Compact {
                    retained: &mut deferred_heading,
                },
            )
            .err(),
            CompactFamily::SharedTurn => shared_turn::search(
                points,
                clamps,
                old_length[0],
                old_fit,
                &mut budget,
                &mut pool,
                ReviewPolicy::Compact {
                    retained: &mut deferred_shared,
                },
            )
            .unwrap_or_else(Some),
            CompactFamily::EndCompensation | CompactFamily::RoundedEnds => {
                pool.sparse_rejects = sparse_rejects.take();
                let stop = end_compensation::search(
                    points,
                    clamps,
                    old_length[0],
                    old_fit,
                    &mut budget,
                    &mut pool,
                    matches!(family, CompactFamily::RoundedEnds).then_some(transitions_left),
                )
                .err();
                sparse_rejects = pool.sparse_rejects.take();
                stop
            }
            CompactFamily::SourceGrid => {
                if points.len() < 3 {
                    return (vec![], None);
                }
                source_turn::search(
                    points,
                    clamps,
                    old_length[0],
                    old_fit,
                    &mut budget,
                    &mut pool,
                    source_turn::Rounding {
                        direction,
                        tight: offered >= POOL,
                        transitions_left: &mut transitions_left,
                    },
                )
                .err()
            }
            CompactFamily::DenseSharedTurn | CompactFamily::DenseHeadingChain => {
                let deferred = if matches!(family, CompactFamily::DenseSharedTurn) {
                    &mut deferred_shared
                } else {
                    &mut deferred_heading
                };
                let mut stopped = None;
                for p in deferred.drain(..) {
                    // 规范点列的构造、至多三条已保留点列的去重比较与排序。
                    if let Err(e) = budget
                        .sampling
                        .sample((5 * (p.controls.len() + 1) + 8) as u64)
                    {
                        stopped = Some(e);
                        break;
                    }
                    pool.insert(p, old_length[0]);
                }
                stopped
            }
        };
        offered += pool.programs.len();
        (pool.programs, stop)
    });
    let mut strict = review.select(
        std::iter::once((strict, strict_stop)).chain(additional),
        compact,
    );
    if let ShapeReview::Prepare(retry) = shape {
        // 严格配对试编仍可使用原候选。只有转入显式恢复后才核对来源偏差。
        if strict.as_ref().is_ok_and(|items| !items.is_empty()) {
            if let Some((alternatives, seen)) = branches
                && review.has_slots()
            {
                let balance = review.into_balance();
                *retry = Some(InternalRetry::Branch(review::BranchRetry::new(
                    reference,
                    balance,
                    budget,
                    clamps,
                    old_fit,
                    (alternatives, seen),
                )));
            }
        } else if let Some(sparse) = sparse_rejects {
            let balance = review.into_balance();
            *retry = Some(InternalRetry::Shape(review::ShapeRetry::new(
                reference,
                balance,
                sparse,
                budget.sampling,
                direction,
                clamps,
            )));
        }
        return strict;
    }
    if let (Some((alternatives, seen)), Ok(items)) = (branches, &mut strict)
        && !items.is_empty()
        && review.has_slots()
    {
        let extra = alternatives.emit(points, clamps, old_fit, &mut budget, items, seen);
        review.append_branches(items, || extra);
    }
    let original = if let Some(rejected) = sparse_rejects {
        review.supplement(strict, rejected, &mut budget.sampling, direction, clamps)
    } else {
        strict
    }?;
    // 原候选（含显式资格）优先，停止原因直接上行，不能当作空池。
    if !original.is_empty() {
        if compact
            && recover_shape
            && review.has_slots()
            && original
                .iter()
                .all(|c| c.observation.source_deviation.is_some())
            && original
                .iter()
                .any(|c| matches!(c.observation.method, Some(RecoveryMethod::HeadingChain(_))))
        {
            let balance = review.into_balance();
            *retries = Some(EndpointRetry::new(reference, balance, budget, clamps));
        }
        return Ok(original);
    }
    if !compact || points.len() < 3 || !review.has_slots() || !can_balance() {
        return Ok(original);
    }
    balanced_candidates(points, clamps, &mut budget, &mut review, recover_shape)
}

fn balanced_candidates(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    budget: &mut SearchBudget,
    review: &mut review::Review<'_>,
    recover_shape: bool,
) -> Result<Vec<Candidate>> {
    let mut pool = ProposalPool::default();
    let stopped = balanced_turn::search(points, clamps, budget, &mut pool).err();
    let reason = stopped.as_ref().map(ToString::to_string);
    if recover_shape {
        review.retain_shape_rejects();
    }
    // 构造停止后仍用本边剩余的稠密资格额度复核。没有赢家时保留原停止原因。
    let mut selected = review.select([(pool.programs, stopped)], false);
    if let (Some(reason), Ok(items)) = (reason, &mut selected) {
        for item in items {
            item.observation.shape_budget_stop = Some(reason.clone());
        }
    }
    if recover_shape {
        review.supplement(
            selected,
            Vec::new(),
            &mut budget.sampling,
            GeometryDirectionProfile::Compact5Deg,
            clamps,
        )
    } else {
        selected
    }
}

enum CompactFamily {
    HeadingChain,
    SharedTurn,
    EndCompensation,
    DenseSharedTurn,
    DenseHeadingChain,
    RoundedEnds,
    SourceGrid,
}

enum ReviewPolicy<'a> {
    Balanced,
    Compact { retained: &'a mut Vec<Proposal> },
}

impl ReviewPolicy<'_> {
    fn direction(&self) -> GeometryDirectionProfile {
        match self {
            Self::Balanced => GeometryDirectionProfile::Balanced2Deg,
            Self::Compact { .. } => GeometryDirectionProfile::Compact5Deg,
        }
    }

    fn submit(
        &mut self,
        proposal: Proposal,
        preferred: bool,
        pool: &mut ProposalPool,
        reference_arc: f64,
    ) {
        if preferred {
            pool.insert(proposal, reference_arc);
        } else if let Self::Compact { retained } = self {
            retained.push(proposal);
        } else {
            pool.retain_rejected(proposal);
        }
    }
}

fn combine_stops(previous: Option<Error>, current: Option<Error>) -> Option<Error> {
    match (previous, current) {
        (Some(previous), Some(current)) => {
            Some(ModelFault::BudgetStopsCombined.because(format!("{previous}; {current}")))
        }
        (previous, current) => previous.or(current),
    }
}

fn search(
    reference: &[Control],
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    (reference_arc, old_fit): (f64, quality::Fit),
    external_lane: bool,
    mut pool: ProposalPool,
    budget: &mut SearchBudget,
) -> Result<(ProposalPool, Option<Error>, u64)> {
    let first = &reference[0];
    let last = &reference[reference.len() - 1];
    for start in FACTORS {
        for end in FACTORS {
            let c = joined(first, last, [start, end]);
            if !forward_controls(&c) {
                continue;
            }
            let fit = budget.fit(&[c], points)?;
            if !fit.within(old_fit) {
                continue;
            }
            budget
                .sampling
                .take((SCAN_STEPS + 1) as u64)
                .ok_or_else(|| {
                    ModelFault::BudgetTangentScan.because("budget_stopped: tangent scan")
                })?;
            let (table, _) = scan(&BezierSpan {
                a: c[0],
                c1: c[1],
                c2: c[2],
                b: c[3],
                dir_a: c[4],
                dir_b: c[5],
            });
            for angle in [false, true] {
                for n in 2..=MAX_PIECES {
                    budget.partition()?;
                    let params = if angle {
                        let Some(t) = &table else {
                            break;
                        };
                        split_params(t, n)
                    } else {
                        (0..=n).map(|i| f64::from(i) / f64::from(n)).collect()
                    };
                    let chords = params.windows(2).map(|w| (&c, w[0], w[1]));
                    if let Some(repaired) = attempt(c[0], chords, clamps, &mut budget.sampling)? {
                        pool.insert(
                            Proposal {
                                repaired,
                                method: None,
                                controls: vec![c],
                                kept_knot: None,
                                factors: [start, end],
                                score: fit.score(),
                            },
                            reference_arc,
                        );
                        break;
                    }
                }
            }
        }
    }
    if pool.programs.is_empty() {
        retained::search(
            reference,
            points,
            clamps,
            reference_arc,
            old_fit,
            budget,
            &mut pool,
        )?;
    }
    if pool.programs.is_empty() {
        biarc::search(
            reference,
            points,
            clamps,
            reference_arc,
            old_fit,
            budget,
            &mut pool,
        )?;
    }
    if pool.programs.is_empty() && !external_lane {
        internal_turn::search(
            points,
            clamps,
            reference_arc,
            old_fit,
            budget,
            &mut pool,
            ReviewPolicy::Balanced,
        )?;
    }
    let mut transitions_left = source_turn::ROUNDING_TRANSITIONS;
    let retained = if pool.programs.is_empty() && !external_lane {
        source_turn::search(
            points,
            clamps,
            reference_arc,
            old_fit,
            budget,
            &mut pool,
            source_turn::Rounding {
                direction: GeometryDirectionProfile::Balanced2Deg,
                tight: false,
                transitions_left: &mut transitions_left,
            },
        )?
    } else {
        Vec::new()
    };
    let stopped = if pool.programs.is_empty() && !external_lane {
        shared_turn::search(
            points,
            clamps,
            reference_arc,
            old_fit,
            budget,
            &mut pool,
            ReviewPolicy::Balanced,
        )?
    } else {
        None
    };
    let stopped = if pool.programs.is_empty() && !retained.is_empty() {
        let metric_stop = metric_chords::search(
            points,
            clamps,
            reference_arc,
            old_fit,
            retained,
            budget,
            &mut pool,
        )?;
        combine_stops(stopped, metric_stop)
    } else {
        stopped
    };
    let stopped = if pool.programs.is_empty() && !external_lane {
        let allocation_stop =
            internal_allocation::search(points, clamps, reference_arc, old_fit, budget, &mut pool)?;
        combine_stops(stopped, allocation_stop)
    } else {
        stopped
    };
    let stopped = if pool.programs.is_empty() && !external_lane {
        let ranked_stop =
            ranked_turn::search(points, clamps, reference_arc, old_fit, budget, &mut pool);
        combine_stops(stopped, ranked_stop)
    } else {
        stopped
    };
    Ok((pool, stopped, transitions_left))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f64 = 1.0 / SCORE_BUCKETS_PER_UNIT;

    /// 恢复搜索复用一次扫描求多种片数的切分参数，须与采样逐次重扫的结果逐位相同。
    #[test]
    fn reused_scan_matches_the_sampler_split_parameters_bit_for_bit() {
        let bits = |params: Vec<f64>| params.into_iter().map(f64::to_bits).collect::<Vec<_>>();
        for [a, c1, c2, b] in [
            [[0.0; 3], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
            [
                [7_300.0, 0.0, 0.0],
                [7_300.2, 0.3, 0.0],
                [7_301.0, 0.8, 0.0],
                [7_301.1, 0.0, 0.0],
            ],
            // 两端控制点重合，端点处没有切向。
            [[0.0; 3], [0.0; 3], [1.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        ] {
            let span = BezierSpan {
                a,
                c1,
                c2,
                b,
                dir_a: [1.0, 0.0, 0.0],
                dir_b: [1.0, 0.0, 0.0],
            };
            let (table, _) = scan(&span);
            for n in [2, 7, 32, 257, 2_048] {
                assert_eq!(
                    table.as_deref().map(|table| bits(split_params(table, n))),
                    tangent_angle_split_params(&span, n).map(bits),
                    "{n} pieces"
                );
            }
        }
    }

    #[test]
    fn ranked_slot_keeps_one_candidate_per_score_bucket() {
        let list = [0.25, 0.5, 0.75];
        let slot = |candidate| ranked_slot(&list, |s| *s, candidate, 4);
        // 恰好相等或只差末位的候选落在已有项的档内，不再入选。
        assert_eq!(slot(0.5), None);
        assert_eq!(slot(0.5 + 1e-12), None);
        assert_eq!(slot(0.5 - 1e-12), None);
        // 相邻档各自保留，按得分插入。
        assert_eq!(slot(0.5 - STEP), Some(1));
        assert_eq!(slot(0.5 + STEP), Some(2));
        assert_eq!(slot(0.125), Some(0));
        assert_eq!(slot(0.875), Some(3));
    }

    #[test]
    fn ranked_slot_respects_the_list_limit() {
        let list = [0.25, 0.5];
        assert_eq!(ranked_slot(&list, |s| *s, 0.75, 2), None);
        assert_eq!(ranked_slot(&list, |s| *s, 0.375, 2), Some(1));
        let empty: [f64; 0] = [];
        assert_eq!(ranked_slot(&empty, |s| *s, 0.5, 0), None);
        assert_eq!(ranked_slot(&empty, |s| *s, 0.5, 1), Some(0));
    }
}
