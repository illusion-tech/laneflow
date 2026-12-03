//! 固定曲线上的双向弦链。两端沿用已可达的程序，只在中间一段引入网格外取点。

use super::*;
mod refit;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output::geom::recovery) enum LocalGeometry {
    LocalSampling(LocalSampling),
    LocalRefit {
        #[serde(flatten)]
        sample: LocalSampling,
        #[serde(rename = "turnRadians")]
        turn_radians: f64,
    },
}

pub(super) struct Refit {
    pub(super) repaired: RepairedCurve,
    pub(super) controls: Vec<Control>,
    pub(super) evidence: LocalGeometry,
}

const MAX_BACKOFF: usize = HALF_STEPS / 8;
const JOIN_MARGIN_METERS: f64 = 2.0 * QUANTIZED_MIN_SEGMENT_METERS as f64;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output::geom::recovery) struct LocalSampling {
    frontiers: [usize; 2],
    interval: [usize; 2],
    segments: usize,
}

struct Paths {
    nodes: Vec<Prefix>,
    by_end: Vec<Vec<usize>>,
    origin: usize,
}

impl Paths {
    fn from_graph(
        graph: Vec<Vec<Chord>>,
        origin: usize,
        clamp: Option<Vec3>,
        work: &mut Units,
    ) -> Result<Self> {
        let nodes = reachable(graph, origin, clamp, work)?;
        work.sample(nodes.len() as u64)?;
        let mut by_end = vec![Vec::new(); LAST + 1];
        for (i, node) in nodes.iter().enumerate() {
            by_end[node.chord.end].push(i);
        }
        Ok(Self {
            nodes,
            by_end,
            origin,
        })
    }

    fn connect(&self, end: usize, direction: Vec3, work: &mut Units) -> Result<Option<Vec<usize>>> {
        let choices = &self.by_end[end];
        work.sample(choices.len() as u64)?;
        let best = choices
            .iter()
            .map(|&i| (i, angle_rad(self.nodes[i].chord.direction, direction)))
            .filter(|&(_, turn)| turn <= WELD_MAX_TURN_RAD)
            .min_by(|(i, a), (j, b)| {
                a.total_cmp(b)
                    .then_with(|| self.nodes[*i].depth.cmp(&self.nodes[*j].depth))
                    .then(i.cmp(j))
            });
        best.map(|(i, _)| path_to_origin(&self.nodes, i, self.origin, work))
            .transpose()
    }
}

fn stations(curves: &[Control; 2], work: &mut Units) -> Result<Vec<f64>> {
    work.sample((LAST + 1) as u64)?;
    let mut lengths = Vec::with_capacity(LAST + 1);
    lengths.push(0.0);
    let mut previous = grid_point(curves, 0).map(f64::from);
    for i in 1..=LAST {
        let next = grid_point(curves, i).map(f64::from);
        lengths.push(lengths[i - 1] + norm(sub(next, previous)));
        previous = next;
    }
    Ok(lengths)
}

fn direction(c: &Control, lo: f64, hi: f64) -> Option<Vec3> {
    let a = quantize_vec3(point(c, lo));
    let b = quantize_vec3(point(c, hi));
    if quantized_chord_meters(a, b) <= QUANTIZED_MIN_SEGMENT_METERS {
        return None;
    }
    unit(sub(b.map(f64::from), a.map(f64::from)))
}

fn try_interval(
    curves: &[Control; 2],
    clamps: [Option<Vec3>; 2],
    paths: [&Paths; 2],
    sample: LocalSampling,
    budget: &mut SearchBudget,
) -> Result<Option<RepairedCurve>> {
    let [left, right] = sample.interval;
    let (c, lo, hi) = interval(curves, left, right);
    budget.partition()?;
    budget.sampling.sample(4)?;
    let n = sample.segments;
    let t = |i| {
        if i == n {
            hi
        } else {
            lo + (hi - lo) * i as f64 / n as f64
        }
    };
    let Some(first) = direction(c, lo, t(1)) else {
        return Ok(None);
    };
    let Some(last) = direction(c, t(n - 1), hi) else {
        return Ok(None);
    };
    let Some(prefix) = paths[0].connect(left, first, &mut budget.sampling)? else {
        return Ok(None);
    };
    let Some(suffix) = paths[1].connect(right, last, &mut budget.sampling)? else {
        return Ok(None);
    };
    let mut pieces_per_half = [0; 2];
    pieces_per_half[usize::from(left >= HALF_STEPS)] = n;
    for w in prefix.windows(2).chain(suffix.windows(2)) {
        pieces_per_half[usize::from(w[0] >= HALF_STEPS)] += 1;
    }
    if pieces_per_half
        .into_iter()
        .any(|count| count > MAX_PIECES as usize)
    {
        return Ok(None);
    }
    let chords = prefix
        .windows(2)
        .map(|w| interval(curves, w[0], w[1]))
        .chain((0..n).map(|i| (c, t(i), t(i + 1))))
        .chain(suffix.windows(2).map(|w| interval(curves, w[0], w[1])));
    attempt(curves[0][0], chords, clamps, &mut budget.sampling)
}

pub(super) struct Gap {
    paths: [Paths; 2],
    frontiers: [usize; 2],
    stations: Vec<f64>,
}

impl Gap {
    pub(super) fn prepare(
        curves: &[Control; 2],
        clamps: [Option<Vec3>; 2],
        work: &mut Units,
    ) -> Result<Option<Self>> {
        let graph = legal_chords(curves, work)?;
        let mut reverse = vec![Vec::new(); LAST + 1];
        // 反向遍历只交换邻接关系。每条弦的方向仍按车辆从入口驶向出口计算。
        for (i, edges) in graph.iter().enumerate() {
            work.sample(edges.len() as u64)?;
            for edge in edges {
                reverse[edge.end].push(Chord {
                    end: i,
                    direction: edge.direction,
                });
            }
        }
        let entry = Paths::from_graph(graph, 0, clamps[0], work)?;
        let exit = Paths::from_graph(reverse, LAST, clamps[1], work)?;
        let (Some(f), Some(b)) = (
            entry.by_end.iter().rposition(|v| !v.is_empty()),
            exit.by_end.iter().position(|v| !v.is_empty()),
        ) else {
            return Ok(None);
        };
        if f >= b || (f < HALF_STEPS && b > HALF_STEPS) {
            return Ok(None);
        }
        Ok(Some(Self {
            paths: [entry, exit],
            frontiers: [f, b],
            stations: stations(curves, work)?,
        }))
    }

    pub(super) fn states(&self) -> usize {
        self.paths.iter().map(|p| p.nodes.len()).sum()
    }

    fn interval_at(&self, before: usize, after: usize) -> Option<[usize; 2]> {
        let [f, b] = self.frontiers;
        let left = f.checked_sub(before)?;
        let right = b + after;
        (left > 0
            && right < LAST
            && !(left < HALF_STEPS && right > HALF_STEPS)
            && !self.paths[0].by_end[left].is_empty()
            && !self.paths[1].by_end[right].is_empty()
            && self.stations[f] - self.stations[left] <= JOIN_MARGIN_METERS
            && self.stations[right] - self.stations[b] <= JOIN_MARGIN_METERS)
            .then_some([left, right])
    }

    pub(super) fn resample(
        &self,
        curves: &[Control; 2],
        clamps: [Option<Vec3>; 2],
        budget: &mut SearchBudget,
    ) -> Result<Option<(RepairedCurve, LocalSampling)>> {
        // 按向外移动的网格步数递增，优先保留更长的原弦链。保留的来源弯点始终落在程序中。
        for backoff in 0..=MAX_BACKOFF {
            for back in 0..=backoff {
                budget.sampling.sample(1)?;
                let Some([left, right]) = self.interval_at(back, backoff - back) else {
                    continue;
                };
                let estimate = self.segment_estimate(left, right);
                let largest = estimate.saturating_add(1).min(MAX_PIECES as usize);
                let smallest = estimate.saturating_sub(1).max(1);
                for segments in (smallest..=largest).rev() {
                    let sample = LocalSampling {
                        frontiers: self.frontiers,
                        interval: [left, right],
                        segments,
                    };
                    if let Some(repaired) = try_interval(
                        curves,
                        clamps,
                        [&self.paths[0], &self.paths[1]],
                        sample,
                        budget,
                    )? {
                        return Ok(Some((repaired, sample)));
                    }
                }
            }
        }
        Ok(None)
    }

    fn segment_estimate(&self, left: usize, right: usize) -> usize {
        ((self.stations[right] - self.stations[left]) / f64::from(QUANTIZED_MIN_SEGMENT_METERS))
            .floor() as usize
    }

    pub(super) fn refit(
        &self,
        curves: &[Control; 2],
        clamps: [Option<Vec3>; 2],
        budget: &mut SearchBudget,
    ) -> Result<Vec<Refit>> {
        let mut candidates = Vec::new();
        for total in 0..=MAX_BACKOFF / 2 {
            for before in 0..=total {
                budget.sampling.sample(1)?;
                let Some(bounds) = self.interval_at(before, total - before) else {
                    continue;
                };
                if let Some(candidate) = refit::symmetric(self, curves, clamps, bounds, budget)? {
                    candidates.push(candidate);
                }
            }
            if !candidates.is_empty() {
                break;
            }
        }
        Ok(candidates)
    }
}
