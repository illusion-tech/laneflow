//! 对已证原图分离、但每个放宽提案都与固定邻边重叠的外边构造退让点列。
use super::*;
use crate::output::proximity::{Separation, nearest_chords};

pub(in crate::output) struct Neighbor {
    radius: f64,
    source: Path,
    program: Path,
    cuts: Vec<f64>,
}

impl Neighbor {
    pub(in crate::output) fn new(
        spatial: &SpatialEdge,
        program: &re::RoadEditingCurveProgram,
        radius: f64,
        cuts: impl Iterator<Item = f64>,
    ) -> Option<Self> {
        let limit = Resource::CandidatePoints.limit();
        let cuts: Vec<_> = cuts.take(knot::MAX_CUTS + 1).collect();
        if cuts.len() > knot::MAX_CUTS
            || spatial.centerline.points.len() > limit
            || program.segments().len() >= limit - cuts.len()
        {
            return None;
        }
        Some(Self {
            radius,
            source: search::station_source(spatial)?.into_owned(),
            program: line_points(program)?,
            cuts,
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Reserve {
    pub(super) sampling: usize,
    pub(super) distance: usize,
    pub(super) index: usize,
}

impl Reserve {
    fn units(self, resource: Resource) -> usize {
        match resource {
            Resource::Sampling => self.sampling,
            Resource::Distance => self.distance,
            Resource::Index => self.index,
            _ => 0,
        }
    }

    pub(super) fn fits(self, budget: &Budget) -> bool {
        [Resource::Sampling, Resource::Distance, Resource::Index]
            .into_iter()
            .all(|resource| self.units(resource) <= budget.remaining(resource))
    }
}

struct Probe<'a> {
    budget: &'a mut Budget,
    reserve: Reserve,
}

impl Probe<'_> {
    fn take(&mut self, resource: Resource, requested: usize) -> Option<()> {
        // 可选探测仅扣除预留额度之外的费用。未执行的请求不会终止整边资格。
        let available = self
            .budget
            .remaining(resource)
            .saturating_sub(self.reserve.units(resource));
        (requested <= available).then_some(())?;
        self.budget.take(resource, requested)
    }
}

fn gaps(a: &[Vec3], b: &[Vec3], radius: f64, budget: &mut Probe<'_>) -> Option<Vec<Separation>> {
    let probes = 4 * a.len() * b.len();
    budget.take(Resource::Distance, probes)?;
    budget.take(Resource::Index, probes + 4 * (a.len() + b.len()))?;
    nearest_chords(a, b, radius)
}

pub(super) fn adjust(
    source: &[Vec3],
    deferred: &[search::Shape],
    fixed: Neighbor,
    budget: &mut Budget,
    reserve: Reserve,
) -> Option<search::Shape> {
    let radius = fixed.radius;
    budget.stage = "fixed neighbor clearance";
    let budget = &mut Probe { budget, reserve };
    let source_gaps = gaps(source, &fixed.source, radius, budget)?;
    if source_gaps.iter().any(|g| g.distance <= radius + 0.001) {
        return None;
    }
    budget.take(
        Resource::Sampling,
        8 * (fixed.program.len() + fixed.cuts.len()),
    )?;
    let mut published = Vec::new();
    if !matches!(
        knot::split_lines(&fixed.program, &fixed.cuts, |p| published.push(p)),
        knot::Clearance::Clear
    ) {
        return None;
    }
    for shape in deferred.iter() {
        // 即使切口和两端分别量化，未经调整的原提案仍会侵入对侧路幅。
        budget.take(Resource::Sampling, shape.points.len())?;
        let margin = 2. * station::with_rounding_bound(0., &shape.points);
        if !gaps(&shape.points, &published, radius, budget)?
            .iter()
            .any(|g| g.distance < radius - margin)
        {
            return None;
        }
    }
    let seed = deferred.first()?;
    let RecoveryMethod::ExternalSourceCorners(parameters) = seed.method else {
        return None;
    };
    budget.take(Resource::Attempts, 1)?;
    Some(search::Shape {
        points: offset(&seed.points, &published, radius, budget)?,
        method: RecoveryMethod::ExternalClearance(parameters),
        station_error_m: seed.station_error_m,
    })
}

#[derive(Clone, Copy)]
struct Knot {
    point: Vec3,
    block: usize,
    original: bool,
}

/// 连续短弦为同一平移块。长弦两端各保留 250 mm 支撑段，方向随原弦，
/// 中间每段不超过 9 m。首、末块固定，块内的短弦无需重新分配转角。
fn supports(seed: &[Vec3], budget: &mut Probe<'_>) -> Option<Vec<Knot>> {
    let mut block = 0;
    let mut knots = vec![Knot {
        point: *seed.first()?,
        block,
        original: true,
    }];
    for w in seed.windows(2) {
        let chord = sub(w[1], w[0]);
        let length = norm(chord);
        if length > 1. {
            let delta = scale(chord, 0.25 / length);
            let first = add(w[0], delta);
            let last = sub(w[1], delta);
            let steps = ((length - 0.5) / 9.).ceil() as usize;
            budget.take(
                Resource::CandidatePoints,
                knots.len().saturating_add(steps).saturating_add(2),
            )?;
            budget.take(Resource::Sampling, steps + 1)?;
            knots.push(Knot {
                point: first,
                block,
                original: false,
            });
            for i in 1..=steps {
                block += 1;
                let point = add(first, scale(sub(last, first), i as f64 / steps as f64));
                knots.push(Knot {
                    point,
                    block,
                    original: false,
                });
            }
        }
        budget.take(Resource::CandidatePoints, knots.len() + 1)?;
        budget.take(Resource::Sampling, 1)?;
        knots.push(Knot {
            point: w[1],
            block,
            original: true,
        });
    }
    (block >= 2).then_some(knots)
}

fn offset(seed: &[Vec3], fixed: &[Vec3], radius: f64, budget: &mut Probe<'_>) -> Option<Path> {
    let knots = supports(seed, budget)?;
    let last = knots.last()?.block;
    let mut shifts = vec![[0.; 3]; last + 1];
    let positions = |shifts: &[Vec3]| {
        knots
            .iter()
            .map(|k| add(k.point, shifts[k.block]))
            .collect::<Path>()
    };
    // 在最近点沿分离方向补足净距。线性插值权重给出两端所需的最小平方位移。
    // 第二次重新定位最近点。10 mm 为构造余量，最终资格依赖真实 LFCA。
    for _ in 0..2 {
        budget.take(Resource::Sampling, 4 * knots.len() + shifts.len())?;
        let near = gaps(&positions(&shifts), fixed, radius, budget)?;
        let old = shifts.clone();
        for (w, hit) in knots.windows(2).zip(near) {
            let (i, j) = (w[0].block, w[1].block);
            let ratio = if i == j { 0. } else { hit.fraction };
            let u = if i == 0 || i == last { 0. } else { 1. - ratio };
            let v = if j == last { 0. } else { ratio };
            if u + v == 0. || hit.distance <= 0. {
                continue;
            }
            let normal = scale(hit.delta, 1. / hit.distance);
            let moved = add(
                scale(sub(shifts[i], old[i]), u),
                scale(sub(shifts[j], old[j]), v),
            );
            let need = radius + 0.01 - hit.distance - dot(moved, normal);
            if need > 0. {
                let delta = scale(normal, need / (u * u + v * v));
                shifts[i] = add(shifts[i], scale(delta, u));
                shifts[j] = add(shifts[j], scale(delta, v));
            }
        }
        // 相邻过渡段各用约 2.24°，留出量化与两段反向偏转的余量。
        for w in knots.windows(2) {
            let (i, j) = (w[0].block, w[1].block);
            if i == j {
                continue;
            }
            let delta = sub(shifts[j], shifts[i]);
            let cap = 0.039 * norm(sub(w[1].point, w[0].point));
            let length = norm(delta);
            if length > cap {
                let share = if i == 0 || j == last { 1. } else { 0.5 };
                let correction = scale(delta, share * (1. - cap / length));
                if i > 0 {
                    shifts[i] = add(shifts[i], correction);
                }
                if j < last {
                    shifts[j] = sub(shifts[j], correction);
                }
            }
        }
    }
    budget.take(Resource::Sampling, knots.len())?;
    // 原折点全部保留。三点同量平移时，中间的辅助点仍在原直线上。
    let mut path = Vec::new();
    for (i, k) in knots.iter().enumerate() {
        let shift = shifts[k.block];
        if k.original || shifts[knots[i - 1].block] != shift || shifts[knots[i + 1].block] != shift
        {
            path.push(add(k.point, shift));
        }
    }
    Some(path)
}
