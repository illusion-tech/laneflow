//! 用等长、等转角的弦重拟合一个缺口；两侧仍沿用原曲线的可达弦链。
use super::*;

fn subcurve(c: &Control, lo: f64, hi: f64) -> Option<Control> {
    let [_, p, q, _] = restricted([c[0], c[1], c[2], c[3]], lo, hi);
    let a = point(c, lo);
    let b = point(c, hi);
    Some([a, p, q, b, unit(sub(p, a))?, unit(sub(b, q))?])
}

// 拟合使用与实际折线同端点的三次曲线。内部顶点取相邻弦的角平分方向。
fn middle_controls(points: &[Vec3], ends: [Vec3; 2]) -> Option<Vec<Control>> {
    let directions = points
        .windows(2)
        .map(|p| unit(sub(p[1], p[0])))
        .collect::<Option<Vec<_>>>()?;
    let mut tangents = Vec::with_capacity(points.len());
    tangents.push(ends[0]);
    for d in directions.windows(2) {
        tangents.push(unit(add(d[0], d[1]))?);
    }
    tangents.push(ends[1]);
    Some(
        points
            .windows(2)
            .zip(tangents.windows(2))
            .map(|(p, d)| {
                let h = norm(sub(p[1], p[0])) / 3.0;
                [
                    p[0],
                    add(p[0], scale(d[0], h)),
                    sub(p[1], scale(d[1], h)),
                    p[1],
                    d[0],
                    d[1],
                ]
            })
            .collect(),
    )
}

struct Interval<'a> {
    gap: &'a Gap,
    curves: &'a [Control; 2],
    clamps: [Option<Vec3>; 2],
    bounds: [usize; 2],
    local: Control,
    axis: Vec3,
    lateral: Vec3,
    length: f64,
}

impl Interval<'_> {
    // 接点连线是所有弦方向的对称轴。弦数和相邻转角决定单弦在该轴上的投影。
    fn equal_chords(&self, n: usize, step: f64, work: &mut Units) -> Result<Option<Vec<Vec3>>> {
        let half = (n - 1) as f64 * 0.5;
        work.sample(n as u64 + 1)?;
        let headings = (0..n)
            .map(|k| libm::sincos((k as f64 - half) * step))
            .collect::<Vec<_>>();
        let chord = self.length / headings.iter().map(|(_, cos)| cos).sum::<f64>();
        if chord <= f64::from(QUANTIZED_MIN_SEGMENT_METERS) {
            return Ok(None);
        }
        work.sample(n as u64)?;
        let mut points = Vec::with_capacity(n + 1);
        points.push(self.local[0]);
        let mut pos = quantize_vec3(self.local[0]).map(f64::from);
        for &(sin, cos) in &headings[..n - 1] {
            pos = add(
                pos,
                scale(add(scale(self.axis, cos), scale(self.lateral, sin)), chord),
            );
            points.push(pos);
        }
        points.push(self.local[3]);
        Ok(Some(points))
    }

    fn assemble(
        &self,
        nodes: [usize; 2],
        points: &[Vec3],
        step: f64,
        budget: &mut SearchBudget,
    ) -> Result<Option<Refit>> {
        let [front, back] = &self.gap.paths;
        let mut previous = front.nodes[nodes[0]].chord.direction;
        budget.sampling.sample(points.len() as u64)?;
        for pair in points.windows(2) {
            let a = quantize_vec3(pair[0]);
            let b = quantize_vec3(pair[1]);
            if quantized_chord_meters(a, b) <= QUANTIZED_MIN_SEGMENT_METERS {
                return Ok(None);
            }
            let dir =
                unit(sub(b.map(f64::from), a.map(f64::from))).expect("positive quantized chord");
            if angle_rad(previous, dir) > WELD_MAX_TURN_RAD {
                return Ok(None);
            }
            previous = dir;
        }
        if angle_rad(previous, back.nodes[nodes[1]].chord.direction) > WELD_MAX_TURN_RAD {
            return Ok(None);
        }

        let prefix = path_to_origin(&front.nodes, nodes[0], front.origin, &mut budget.sampling)?;
        let suffix = path_to_origin(&back.nodes, nodes[1], back.origin, &mut budget.sampling)?;
        let side = usize::from(self.bounds[0] >= HALF_STEPS);
        let n = points.len() - 1;
        let mut counts = [0; 2];
        counts[side] = n;
        for p in prefix.windows(2).chain(suffix.windows(2)) {
            counts[usize::from(p[0] >= HALF_STEPS)] += 1;
        }
        if counts.into_iter().any(|v| v > MAX_PIECES as usize) {
            return Ok(None);
        }

        budget.sampling.sample((4 * n) as u64)?;
        let Some(middle) = middle_controls(points, [self.local[4], self.local[5]]) else {
            return Ok(None);
        };
        let legs = prefix
            .windows(2)
            .map(|p| interval(self.curves, p[0], p[1]))
            .chain(middle.iter().map(|c| (c, 0.0, 1.0)))
            .chain(suffix.windows(2).map(|p| interval(self.curves, p[0], p[1])));
        let Some(repaired) = attempt(self.curves[0][0], legs, self.clamps, &mut budget.sampling)?
        else {
            return Ok(None);
        };

        let (old, lo, hi) = interval(self.curves, self.bounds[0], self.bounds[1]);
        let mut controls = Vec::with_capacity(n + 3);
        if side == 1 {
            controls.push(self.curves[0]);
        }
        if lo > 0.0 {
            let Some(c) = subcurve(old, 0.0, lo) else {
                return Ok(None);
            };
            controls.push(c);
        }
        controls.extend(middle);
        if hi < 1.0 {
            let Some(c) = subcurve(old, hi, 1.0) else {
                return Ok(None);
            };
            controls.push(c);
        }
        if side == 0 {
            controls.push(self.curves[1]);
        }
        let sample = LocalSampling {
            frontiers: self.gap.frontiers,
            interval: self.bounds,
            segments: n,
        };
        Ok(Some(Refit {
            repaired,
            controls,
            evidence: RecoveryMethod::LocalRefit {
                sample,
                turn_radians: step,
            },
        }))
    }

    fn headings(&self, side: usize, work: &mut Units) -> Result<Vec<(usize, f64)>> {
        let paths = &self.gap.paths[side];
        let ids = &paths.by_end[self.bounds[side]];
        work.sample(ids.len() as u64)?;
        let mut headings = ids
            .iter()
            .map(|&i| {
                let d = paths.nodes[i].chord.direction;
                (i, libm::atan2(dot(d, self.lateral), dot(d, self.axis)))
            })
            .collect::<Vec<_>>();
        headings.sort_by(|a, b| {
            if side == 0 {
                b.1.total_cmp(&a.1)
            } else {
                a.1.total_cmp(&b.1)
            }
        });
        headings.truncate(3);
        Ok(headings)
    }

    fn fit_directions(
        &self,
        nodes: [usize; 2],
        begin: f64,
        end: f64,
        budget: &mut SearchBudget,
    ) -> Result<Option<Refit>> {
        if !(0.0..std::f64::consts::FRAC_PI_2).contains(&(end - begin)) {
            return Ok(None);
        }
        let count = self.gap.segment_estimate(self.bounds[0], self.bounds[1]);
        let turn = WELD_MAX_TURN_RAD;
        for n in (count.saturating_sub(1).max(2)..=count.saturating_add(1).min(MAX_PIECES as usize))
            .rev()
        {
            budget.sampling.sample(1)?;
            let half = (n - 1) as f64 * 0.5;
            // 首末弦的方向为 ±half × step，两处接缝均受同一转角上限约束。
            let low = (-begin - turn).max(end - turn).max(0.0) / half;
            let high = ((-begin + turn).min(end + turn) / half).min(turn);
            if low > high {
                continue;
            }
            let target = ((end - begin) / (n + 1) as f64).clamp(low, high);
            let trials = [
                target,
                (low + high) * 0.5,
                low + (high - low) * 0.25,
                low + (high - low) * 0.75,
                low,
                high,
            ];
            for (k, &step) in trials.iter().enumerate() {
                if trials[..k].contains(&step) {
                    continue;
                }
                if let Some(points) = self.equal_chords(n, step, &mut budget.sampling)? {
                    budget.partition()?;
                    if let Some(result) = self.assemble(nodes, &points, step, budget)? {
                        return Ok(Some(result));
                    }
                }
            }
        }
        Ok(None)
    }
}

pub(super) fn symmetric(
    gap: &Gap,
    curves: &[Control; 2],
    clamps: [Option<Vec3>; 2],
    bounds: [usize; 2],
    budget: &mut SearchBudget,
) -> Result<Option<Refit>> {
    let (old, lo, hi) = interval(curves, bounds[0], bounds[1]);
    let Some(local) = subcurve(old, lo, hi) else {
        return Ok(None);
    };
    let span = sub(
        quantize_vec3(local[3]).map(f64::from),
        quantize_vec3(local[0]).map(f64::from),
    );
    let Some(axis) = unit(span) else {
        return Ok(None);
    };
    let difference = sub(local[5], local[4]);
    let Some(lateral) = unit(sub(difference, scale(axis, dot(difference, axis)))) else {
        return Ok(None);
    };
    let part = Interval {
        gap,
        curves,
        clamps,
        bounds,
        local,
        axis,
        lateral,
        length: norm(span),
    };
    let forward = part.headings(0, &mut budget.sampling)?;
    let backward = part.headings(1, &mut budget.sampling)?;
    for &(li, begin) in &forward {
        for &(ri, end) in &backward {
            if let Some(witness) = part.fit_directions([li, ri], begin, end, budget)? {
                return Ok(Some(witness));
            }
        }
    }
    Ok(None)
}
