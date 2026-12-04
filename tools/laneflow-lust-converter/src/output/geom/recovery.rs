//! 保持焊接点与端点切向的内部边几何恢复，使用与参考发射相同的规范坐标。

use super::*;
pub(in crate::output) mod arrival;
mod biarc;
mod chord_lengths;
pub(in crate::output) mod external;
mod internal_allocation;
mod internal_turn;
mod metric_chords;
pub(crate) mod quality;
mod ranked_turn;
mod retained;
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
            .ok_or_else(|| Error::SumoModel("budget_stopped: partitions".into()))
    }

    fn fit(&mut self, controls: &[Control], source: &[Vec3]) -> Result<quality::Fit> {
        quality::fit(controls, source, &mut self.fit)
            .ok_or_else(|| Error::SumoModel("budget_stopped: source fit".into()))
    }
}

impl Units {
    fn take(&mut self, n: u64) -> Option<()> {
        self.0 = self.0.checked_sub(n)?;
        Some(())
    }

    fn sample(&mut self, n: u64) -> Result<()> {
        self.take(n)
            .ok_or_else(|| Error::SumoModel("budget_stopped: sampling".into()))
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
    SourceTurn(source_turn::Parameters),
    SharedTurn(shared_turn::Parameters),
    MetricChords(metric_chords::Parameters),
    RankedTurn(ranked_turn::Parameters),
    InternalAllocation(internal_allocation::Parameters),
    ExternalFillet(external::Fillet),
    ExternalBearingMesh(external::BearingMesh),
    ExternalSourceCorners(external::SourceCorners),
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GeometryObservation {
    #[serde(skip_serializing_if = "Option::is_none")]
    handle_factors: Option<[f64; 2]>,
    #[serde(flatten)]
    method: Option<RecoveryMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_budget_stop: Option<Box<external::BudgetStop>>,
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

#[derive(Default)]
struct ProposalPool {
    programs: Vec<Proposal>,
    seen: std::collections::BTreeSet<Vec<[u32; 3]>>,
}

impl ProposalPool {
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

pub(in crate::output) fn candidates_for_profile(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
) -> Result<Vec<Candidate>> {
    short_candidates_for_profile(points, clamps, false, direction)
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
    if !(2..=MAX_SPANS + 1).contains(&points.len())
        || points.windows(2).any(|w| norm(sub(w[1], w[0])) <= 1e-9)
    {
        return Ok(Vec::new());
    }
    let spans = repair_spans(points)?;
    if spans.len() > MAX_SPANS {
        return Ok(Vec::new());
    }
    let reference = spans
        .iter()
        .enumerate()
        .map(|(i, s)| span_curve(i, s, clamps[0], clamps[1], &spans).map(controls))
        .collect::<Result<Vec<_>>>()?;
    let old_length = length_estimates(&reference);
    let mut budget = SearchBudget {
        partitions: Units(32_768),
        sampling: Units(32_000_000),
        fit: Units(32_000_000),
    };
    let old_fit = budget.fit(&reference, points)?;
    let (mut proposals, mut stopped) = search(
        &reference,
        points,
        clamps,
        old_length[0],
        external_lane,
        old_fit,
        &mut budget,
    )?;
    let mut compact_pending = !external_lane && direction == GeometryDirectionProfile::Compact5Deg;
    let mut compact = |limit: usize| {
        let mut pool = ProposalPool::default();
        let stop = internal_turn::search(
            points,
            clamps,
            old_length[0],
            old_fit,
            &mut budget,
            &mut pool,
            direction,
        )
        .err();
        pool.programs.truncate(limit);
        (pool.programs, stop)
    };
    if proposals.is_empty() && compact_pending {
        let (next, stop) = compact(POOL);
        proposals = next;
        stopped = combine_stops(stopped, stop);
        compact_pending = false;
    }
    if proposals.is_empty() {
        return stopped.map_or_else(|| Ok(Vec::new()), Err);
    }
    let reviewed = proposals.len();
    let review_limit = if compact_pending { POOL } else { reviewed };
    let mut review = Units(
        8_448
            * (points.len() - 1) as u64
            * (SCAN_STEPS * reference.len()) as u64
            * (2 + review_limit as u64),
    );
    let review_stopped = || Error::SumoModel("review_budget_stopped: source fit".into());
    let old = reference_points(&reference);
    let baseline = quality::review_fit(&line_controls(&old), points, &mut review)
        .ok_or_else(review_stopped)?;
    let source_arc = points
        .windows(2)
        .map(|w| norm(sub(w[1], w[0])))
        .sum::<f64>();
    let knots = (1..spans.len())
        .filter(|&i| spans[i - 1].arc_handle.is_some() || spans[i].arc_handle.is_some())
        .collect::<Vec<_>>();
    let mut qualify = |proposals: Vec<Proposal>| -> Result<Vec<Candidate>> {
        let mut candidates = Vec::new();
        for p in proposals {
            let authored = line_points(&p.repaired.program).expect("emitted line program");
            let canonical = authored
                .iter()
                .copied()
                .map(|p| quantize_vec3(p).map(f64::from))
                .collect::<Vec<_>>();
            let same = quality::review_fit(&line_controls(&canonical), points, &mut review)
                .ok_or_else(review_stopped)?;
            if !same.within(baseline) {
                continue;
            }
            let heading_chain = matches!(
                p.method,
                Some(
                    RecoveryMethod::HeadingChain(_)
                        | RecoveryMethod::SourceTurn(_)
                        | RecoveryMethod::SharedTurn(_)
                        | RecoveryMethod::MetricChords(_)
                        | RecoveryMethod::RankedTurn(_)
                        | RecoveryMethod::InternalAllocation(_)
                )
            );
            let authored_fit_m = if external_lane || heading_chain {
                let fit = quality::review_fit(&line_controls(&authored), points, &mut review)
                    .ok_or_else(review_stopped)?;
                if !fit.within(baseline) {
                    continue;
                }
                Some(fit)
            } else {
                None
            };
            let absolute = quality::polyline_fit(&canonical, points, &mut review)
                .ok_or_else(review_stopped)?;
            let new_length = if heading_chain {
                let length = authored.windows(2).map(|w| norm(sub(w[1], w[0]))).sum();
                [length; 2]
            } else {
                length_estimates(&p.controls)
            };
            let observation = GeometryObservation {
                handle_factors: (!heading_chain).then_some(p.factors),
                method: p.method,
                external_budget_stop: None,
                retained_reference_knot: p.kept_knot,
                crossed_fillet_knots: knots
                    .iter()
                    .copied()
                    .filter(|k| Some(*k) != p.kept_knot)
                    .collect(),
                source_shape_m: source_arc,
                reference_length_estimates_m: old_length,
                candidate_length_estimates_m: new_length,
                reference_fit_m: baseline,
                authored_fit_m,
                candidate_fit_m: same,
                absolute_fit_m: absolute,
                canonical_arc_m: p.repaired.quantized_arc_meters,
            };
            candidates.push(Candidate {
                repaired: p.repaired,
                observation,
            });
        }
        Ok(candidates)
    };
    let mut candidates = qualify(proposals)?;
    // 旧形状可能通过廉价初筛但未通过规范/来源双拟合。保留同一条边的三个
    // 搜索余额、同一份稠密参考、同一份后检余额，且两轮合计最多审查八项。
    if candidates.is_empty() && compact_pending && reviewed < POOL {
        let (next, stop) = compact(POOL - reviewed);
        stopped = combine_stops(stopped, stop);
        candidates = qualify(next)?;
    }
    if candidates.is_empty()
        && let Some(stop) = stopped
    {
        return Err(stop);
    }
    Ok(candidates)
}

fn combine_stops(previous: Option<Error>, current: Option<Error>) -> Option<Error> {
    match (previous, current) {
        (Some(previous), Some(current)) => Some(Error::SumoModel(format!("{previous}; {current}"))),
        (previous, current) => previous.or(current),
    }
}

fn search(
    reference: &[Control],
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    external_lane: bool,
    old_fit: quality::Fit,
    budget: &mut SearchBudget,
) -> Result<(Vec<Proposal>, Option<Error>)> {
    let first = &reference[0];
    let last = &reference[reference.len() - 1];
    let mut pool = ProposalPool::default();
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
                .ok_or_else(|| Error::SumoModel("budget_stopped: tangent scan".into()))?;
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
            GeometryDirectionProfile::Balanced2Deg,
        )?;
    }
    let retained = if pool.programs.is_empty() && !external_lane {
        source_turn::search(points, clamps, reference_arc, old_fit, budget, &mut pool)?
    } else {
        Vec::new()
    };
    let stopped = if pool.programs.is_empty() && !external_lane {
        shared_turn::search(points, clamps, reference_arc, old_fit, budget, &mut pool)?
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
    Ok((pool.programs, stopped))
}
