//! 在固定端点之间用等长弦展开来源折角，再调整各折角的偏移和尺度。
use super::*;

mod arrival;
mod evaluate;
mod optimize;
mod shape;
#[cfg(test)]
mod tests;

pub(super) use arrival::Adjustment;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output::geom::recovery) struct Parameters {
    turn_step_degrees: f64,
    chord_m: f64,
    ends: Ends,
    initial_offset_depth_ratio: f64,
    evaluation: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    centered_steps: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    arrival_adjustment: Option<arrival::Adjustment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Ends {
    Gradual,
    Tight,
    ReturnToSource,
    ProjectNear,
    Project,
}
const ENDS: [Ends; 5] = [
    Ends::Gradual,
    Ends::Tight,
    Ends::ReturnToSource,
    Ends::ProjectNear,
    Ends::Project,
];

#[derive(Clone, Copy)]
struct Limits {
    direction: GeometryDirectionProfile,
    min_chord_m: f64,
}
struct Context<'a> {
    source: &'a [Vec3],
    clamps: [Option<Vec3>; 2],
    reference: &'a evaluate::Reference<'a>,
}
impl Limits {
    fn new(direction: GeometryDirectionProfile) -> Self {
        Self {
            direction,
            min_chord_m: f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS),
        }
    }

    fn direction_degrees(self) -> f64 {
        self.direction.max_runtime_direction_jump_degrees()
    }
}

fn authored_joins_fit(
    points: &[Vec3],
    direction: GeometryDirectionProfile,
    budget: &mut Budget,
    local: &mut budget::CornerAllowance,
) -> Option<bool> {
    for triple in points.windows(3) {
        local.take(budget, "authored line joins", [0, 1, 0])?;
        let incoming = sub(triple[1], triple[0]);
        let outgoing = sub(triple[2], triple[1]);
        if !re::accepts_line_join(direction, incoming, outgoing) {
            return Some(false);
        }
    }
    Some(true)
}

fn length(v: Vec3) -> f64 {
    v[0].hypot(v[2])
}
fn normalized(v: Vec3) -> Vec3 {
    scale(v, 1. / length(v))
}
fn cross(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[2] - a[2] * b[0]
}
fn angle(a: Vec3, b: Vec3) -> f64 {
    cross(a, b).atan2(dot(a, b))
}
fn normal(v: Vec3) -> Vec3 {
    [-v[2], 0., v[0]]
}
fn rotated(v: Vec3, radians: f64) -> Vec3 {
    let (s, c) = radians.sin_cos();
    add(scale(v, c), scale(normal(v), s))
}

pub(super) struct SearchMode<'a> {
    pub(super) shape_recovery: Option<ShapeRecovery<'a>>,
    direction: GeometryDirectionProfile,
    allowance: budget::CornerAllowance,
    arrivals: Vec<f64>,
}

impl SearchMode<'_> {
    pub(super) fn original(direction: GeometryDirectionProfile, budget: &Budget) -> Self {
        Self {
            shape_recovery: None,
            direction,
            allowance: budget.corner_allowance(),
            arrivals: Vec::new(),
        }
    }

    pub(super) fn with_arrivals(
        mut fractions: impl Iterator<Item = f64>,
        budget: &mut Budget,
    ) -> Self {
        let mut mode = Self::original(GeometryDirectionProfile::Compact5Deg, budget);
        if let Some(first) = fractions.next() {
            // 固定花费覆盖最多 17 个有序请求。超过局部模型上限则沿用原候选。
            let mut lookup = budget.outside_corner_search(&mode.allowance, None);
            if lookup
                .take(budget, "arrival station requests", [0, 64, 0])
                .is_some()
            {
                let requests = std::iter::once(first)
                    .chain(fractions)
                    .take(17)
                    .collect::<Vec<_>>();
                if requests.len() <= 16 && requests.iter().all(|&u| u > 0. && u < 1.) {
                    mode.arrivals = requests;
                }
            }
        }
        mode
    }
}

fn adjust_retained(
    pool: &[Candidate],
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    declared: &[Vec3],
    budget: &mut Budget,
    mode: SearchMode<'_>,
) -> Option<Vec<search::Shape>> {
    let cuts = &mode.arrivals;
    if cuts.is_empty() {
        return None;
    }
    // 严格档已完成资格。用同一条边剩下的额度解码原程序，保留完整来源构造参数。
    let mut local = mode.allowance;
    let limits = Limits::new(mode.direction);
    let mut seeds = Vec::with_capacity(pool.len());
    for candidate in pool {
        let program = &candidate.repaired.program;
        let count = program.segments().len() + 1;
        local.take(budget, "arrival original program", [0, 2 * count + 2, 0])?;
        seeds.push(search::Shape {
            points: line_points(program)?,
            method: candidate.observation.method?,
            station_error_m: 0.,
        });
    }
    if !arrival::all_blocked(&seeds, cuts, limits, budget, &mut local) {
        return None;
    }
    let n = source.len();
    local.take(budget, "arrival original source", [0, 6 * n + 8, 4 * n + 8])?;
    let reference = evaluate::Reference::new(declared)?;
    let ctx = Context {
        source,
        clamps,
        reference: &reference,
    };
    Some(arrival::proposals(
        &seeds, cuts, &ctx, limits, budget, &mut local,
    ))
}

pub(super) fn fill(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    declared: &[Vec3],
    budget: &mut Budget,
    pool: &mut Vec<Candidate>,
    station: &impl Fn(&RepairedCurve) -> bool,
    mode: SearchMode<'_>,
) {
    let source = &spatial.centerline.points;
    let direction = mode.direction;
    let recovery = mode.shape_recovery;
    let proposals = if pool.is_empty() {
        optimize::Search::new(budget, Limits::new(direction), mode, source.len())
            .proposals(source, clamps, declared)
    } else {
        adjust_retained(pool, source, clamps, declared, budget, mode).map(|v| (v, Vec::new()))
    };
    let Some((proposals, mut deferred)) = proposals else {
        return;
    };
    if proposals.is_empty() && deferred.is_empty() {
        return;
    }
    let retained = std::mem::take(pool);
    let limit = if retained.is_empty() {
        POOL
    } else {
        retained.len()
    };
    let mut original = None;
    // 初筛有结果仍可能在独立资格时全部失败。只用未花费的名额补审，且不得
    // 用较大来源偏差覆盖任何原合格项。
    let original_count = proposals.len();
    if original_count == 0
        && retained.is_empty()
        && !deferred.is_empty()
        && direction == GeometryDirectionProfile::Compact5Deg
        && let Some(recovery) = recovery
        && let Some(fixed) = (recovery.neighbor)()
    {
        // 参考由两种点列共用。先扣除实际费用，再给初筛点列保留独立资格。
        original = reference(source, clamps, budget);
        if original.is_none() {
            return;
        }
        let reserve = |points: &[search::Shape]| {
            review_reserve(points, source.len(), declared.len(), recovery.anchors.len())
        };
        let required = reserve(&deferred);
        if required.fits(budget)
            && let Some(adjusted) = lateral::adjust(declared, &deferred, fixed, budget, required)
        {
            let seed = std::mem::replace(&mut deferred[0], adjusted);
            if !reserve(&deferred).fits(budget) {
                deferred[0] = seed;
            }
        }
    }
    for (i, proposal) in proposals.into_iter().chain(deferred).take(POOL).enumerate() {
        let relaxed = i >= original_count;
        if relaxed && i == original_count && (!pool.is_empty() || !retained.is_empty()) {
            break;
        }
        if budget
            .take(Resource::CandidatePoints, proposal.points.len())
            .is_none()
        {
            break;
        }
        budget.stage = "source corner station";
        let Some(Some(error)) = station::error(&proposal.points, declared, budget) else {
            continue;
        };
        let proof = if relaxed {
            if error > source_shape::MAX_DEVIATION_M {
                continue;
            }
            let Some(ShapeRecovery { anchors, .. }) = recovery else {
                return;
            };
            let Some(deviation) =
                shape_proof(&proposal.points, declared, anchors, direction, budget)
            else {
                continue;
            };
            Some(deviation)
        } else {
            if error > GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters() {
                continue;
            }
            None
        };
        if original.is_none() {
            original = reference(source, clamps, budget);
        }
        let Some(reference) = &original else {
            break;
        };
        if let Some(candidate) = qualify(
            proposal,
            source,
            clamps,
            reference,
            budget,
            station,
            (direction, proof),
        ) {
            pool.push(candidate);
        }
        if pool.len() == limit || budget.stopped.is_some() {
            break;
        }
    }
    // 同一笛卡尔积：仅用已经独立复核的程序替换，余下槽位按原顺序补齐。
    pool.extend(retained.into_iter().take(limit - pool.len()));
}

fn review_reserve(
    deferred: &[search::Shape],
    source_points: usize,
    declared_points: usize,
    anchors: usize,
) -> lateral::Reserve {
    let mut reserve = lateral::Reserve::default();
    let spans = source_points - 1;
    for proposal in deferred {
        let points = proposal.points.len();
        let n = points + declared_points;
        let curves = points - 1;
        let (fit_distance, fit_index) = fit::work_bound(curves, spans);
        // 站位、连续来源证明和发射。候选两向拟合还核对规范点列与送编点列。
        reserve.sampling += 3 * n + 24 * (n + anchors) + 4 * points;
        reserve.distance = reserve
            .distance
            .saturating_add(fit_distance.saturating_mul(2))
            .saturating_add(8 * (n + anchors) + 4 * quality::STEPS * curves * spans);
        reserve.index += 2 * fit_index;
    }
    reserve
}

fn shape_proof(
    points: &[Vec3],
    declared: &[Vec3],
    anchors: &[[f64; 2]],
    direction: GeometryDirectionProfile,
    budget: &mut Budget,
) -> Option<source_shape::Deviation> {
    let n = points.len() + declared.len() + anchors.len();
    budget.stage = "continuous source shape";
    budget.take(Resource::Sampling, n.saturating_mul(24))?;
    budget.take(Resource::Distance, n.saturating_mul(8))?;
    if !points
        .windows(3)
        .all(|w| re::accepts_line_join(direction, sub(w[1], w[0]), sub(w[2], w[1])))
    {
        return None;
    }
    let canonical: Vec<_> = points.iter().copied().map(shapes::quant).collect();
    let proof = source_shape::measure(declared, points, anchors).ok()?;
    let emitted = source_shape::measure(declared, &canonical, &[]).ok()?;
    (station::with_rounding_bound(proof.upper_m, points) <= source_shape::MAX_DEVIATION_M
        && emitted.upper_m + 0.0005 <= source_shape::MAX_DEVIATION_M
        && station::with_rounding_bound(proof.anchor_upper_m, points) <= source_shape::MAX_ANCHOR_M)
        .then_some(proof)
}
