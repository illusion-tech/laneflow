//! 保持焊接点与端点切向的内部边整段合并，使用与参考发射相同的规范坐标。

use super::*;
pub(crate) mod quality;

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
type Control = [Vec3; 6];

struct Units(u64);

impl Units {
    fn take(&mut self, n: u64) -> Option<()> {
        self.0 = self.0.checked_sub(n)?;
        Some(())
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

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GeometryObservation {
    handle_factors: [f64; 2],
    crossed_fillet_knots: Vec<usize>,
    source_shape_m: f64,
    reference_length_estimates_m: [f64; 2],
    candidate_length_estimates_m: [f64; 2],
    reference_fit_m: quality::Fit,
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

fn attempt(
    c: &Control,
    params: &[f64],
    clamps: [Option<Vec3>; 2],
    sampling: &mut Units,
) -> Result<Option<RepairedCurve>> {
    let mut sink = EmissionSink::new(c[0]);
    let mut first_dir = None;
    for w in params.windows(2) {
        sampling
            .take(7)
            .ok_or_else(|| Error::SumoModel("budget_stopped: sampling".into()))?;
        let a = quantize_vec3(point(c, w[0])).map(f64::from);
        let end = point(c, w[1]);
        let b = quantize_vec3(end).map(f64::from);
        if quality::chord_error(restricted([c[0], c[1], c[2], c[3]], w[0], w[1]), a, b) > 0.01
            || sink.push(end).is_err()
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
                .is_some_and(|(d, c)| angle_rad(d, c).to_degrees() > 0.95)
        })
    {
        return Ok(None);
    }
    Ok(Some(RepairedCurve {
        program: re::RoadEditingCurveProgram::try_new(point3(c[0])?, sink.segments)?,
        quantized_arc_meters: sink.total_arc_meters,
    }))
}

struct Proposal {
    repaired: RepairedCurve,
    control: Control,
    factors: [f64; 2],
    score: [f64; 2],
}

/// 单失败内部边的整段合并族。两端保留原参考的位置与方向，所有新弦仍经发射器预检。
pub(in crate::output) fn candidates(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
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
    let proposals = search(&reference, points, clamps, old_length[0])?;
    if proposals.is_empty() {
        return Ok(Vec::new());
    }
    let mut review = Units(
        8_448
            * (points.len() - 1) as u64
            * (SCAN_STEPS * reference.len()) as u64
            * (2 + proposals.len() as u64),
    );
    let review_stopped = || Error::SumoModel("review_budget_stopped: source fit".into());
    let old = reference_points(&reference);
    let baseline =
        quality::fit(&line_controls(&old), points, &mut review).ok_or_else(review_stopped)?;
    let source_arc = points
        .windows(2)
        .map(|w| norm(sub(w[1], w[0])))
        .sum::<f64>();
    let knots = (1..spans.len())
        .filter(|&i| spans[i - 1].arc_handle.is_some() || spans[i].arc_handle.is_some())
        .collect::<Vec<_>>();
    let mut candidates = Vec::new();
    for p in proposals {
        let canonical = line_points(&p.repaired.program)
            .expect("emitted line program")
            .into_iter()
            .map(|p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>();
        let same = quality::fit(&line_controls(&canonical), points, &mut review)
            .ok_or_else(review_stopped)?;
        if !same.within(baseline) {
            continue;
        }
        let absolute =
            quality::polyline_fit(&canonical, points, &mut review).ok_or_else(review_stopped)?;
        let new_length = length_estimates(&[p.control]);
        let observation = GeometryObservation {
            handle_factors: p.factors,
            crossed_fillet_knots: knots.clone(),
            source_shape_m: source_arc,
            reference_length_estimates_m: old_length,
            candidate_length_estimates_m: new_length,
            reference_fit_m: baseline,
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
}

fn search(
    reference: &[Control],
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
) -> Result<Vec<Proposal>> {
    let mut partitions = Units(32_768);
    let mut sampling = Units(32_000_000);
    let mut search_fit = Units(32_000_000);
    let search_stopped = || Error::SumoModel("budget_stopped: source fit".into());
    let old_fit = quality::fit(reference, points, &mut search_fit).ok_or_else(search_stopped)?;
    let first = reference[0];
    let last = reference[reference.len() - 1];
    let chord = sub(last[3], first[0]);
    let handle = norm(chord) / 3.0;
    let mut proposals = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for start in FACTORS {
        for end in FACTORS {
            let c = [
                first[0],
                add(first[0], scale(first[4], handle * start)),
                sub(last[3], scale(last[5], handle * end)),
                last[3],
                first[4],
                last[5],
            ];
            if c[..4].windows(2).any(|w| dot(sub(w[1], w[0]), chord) < 0.0) {
                continue;
            }
            let fit = quality::fit(&[c], points, &mut search_fit).ok_or_else(search_stopped)?;
            if !fit.within(old_fit) {
                continue;
            }
            sampling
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
                    partitions
                        .take(1)
                        .ok_or_else(|| Error::SumoModel("budget_stopped: partitions".into()))?;
                    let params = if angle {
                        let Some(t) = &table else {
                            break;
                        };
                        split_params(t, n)
                    } else {
                        (0..=n).map(|i| f64::from(i) / f64::from(n)).collect()
                    };
                    if let Some(repaired) = attempt(&c, &params, clamps, &mut sampling)? {
                        let key = line_points(&repaired.program)
                            .expect("emitted line program")
                            .into_iter()
                            .map(|p| quantize_vec3(p).map(f32::to_bits))
                            .collect::<Vec<_>>();
                        if seen.insert(key) {
                            proposals.push(Proposal {
                                repaired,
                                control: c,
                                factors: [start, end],
                                score: fit.score(),
                            });
                            proposals.sort_by(|a, b| {
                                a.score[0]
                                    .total_cmp(&b.score[0])
                                    .then_with(|| a.score[1].total_cmp(&b.score[1]))
                                    .then_with(|| {
                                        (a.repaired.quantized_arc_meters - reference_arc)
                                            .abs()
                                            .total_cmp(
                                                &(b.repaired.quantized_arc_meters - reference_arc)
                                                    .abs(),
                                            )
                                    })
                            });
                            proposals.truncate(POOL);
                        }
                        break;
                    }
                }
            }
        }
    }
    Ok(proposals)
}
