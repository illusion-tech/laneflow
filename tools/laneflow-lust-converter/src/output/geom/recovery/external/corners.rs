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
    libm::hypot(v[0], v[2])
}
fn normalized(v: Vec3) -> Vec3 {
    scale(v, 1. / length(v))
}
fn cross(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[2] - a[2] * b[0]
}
fn angle(a: Vec3, b: Vec3) -> f64 {
    libm::atan2(cross(a, b), dot(a, b))
}
fn normal(v: Vec3) -> Vec3 {
    [-v[2], 0., v[0]]
}
fn rotated(v: Vec3, radians: f64) -> Vec3 {
    let (s, c) = libm::sincos(radians);
    add(scale(v, c), scale(normal(v), s))
}

pub(super) struct SearchMode<'a> {
    pub(super) shape_recovery: Option<ShapeRecovery<'a>>,
    direction: GeometryDirectionProfile,
    allowance: budget::CornerAllowance,
    arrivals: Vec<f64>,
    /// 这次搜索可以逐项核验资格的点列数。
    pub(super) slots: usize,
}

/// 一次折角搜索用掉的资格名额，和没有核验的 500 mm 来源偏差的点列。
#[derive(Default)]
pub(super) struct Filled {
    pub(super) reviewed: usize,
    pub(super) deferred: Deferred,
}

/// 已有原拟合合格项，所以没有核验的 500 mm 来源偏差的点列，按偏差由小到大排列。
#[derive(Default)]
pub(super) struct Deferred {
    proposals: Vec<search::Shape>,
    /// 已经付费构造的稠密参考。
    original: Option<Reference>,
}

impl SearchMode<'_> {
    pub(super) fn original(direction: GeometryDirectionProfile, budget: &Budget) -> Self {
        Self {
            shape_recovery: None,
            direction,
            allowance: budget.corner_allowance(),
            arrivals: Vec::new(),
            slots: POOL,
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
    pool: &[Entry],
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
    for Entry {
        seed: candidate, ..
    } in pool
    {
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

/// 逐项核验折角点列的单边资格。稠密参考在第一次需要时构造，各点列共用。
pub(super) struct Review<'a> {
    pub(super) source: &'a [Vec3],
    pub(super) clamps: [Option<Vec3>; 2],
    pub(super) declared: &'a [Vec3],
    pub(super) direction: GeometryDirectionProfile,
    pub(super) recovery: Option<ShapeRecovery<'a>>,
    pub(super) placed: (Placement<'a>, GeometryDirectionProfile),
    pub(super) original: Option<Reference>,
}

impl Review<'_> {
    /// 外层为 `None` 时核验无法继续；内层为 `None` 时这份点列不合格。
    fn candidate(
        &mut self,
        proposal: &search::Shape,
        relaxed: bool,
        budget: &mut Budget,
    ) -> Option<Option<Entry>> {
        budget.take(Resource::CandidatePoints, proposal.points.len())?;
        budget.stage = "source corner station";
        let Some(Some(error)) = station::error(&proposal.points, self.declared, budget) else {
            return Some(None);
        };
        let proof = if relaxed {
            if error > source_shape::MAX_DEVIATION_M {
                return Some(None);
            }
            let ShapeRecovery { anchors, .. } = self.recovery?;
            let Some(deviation) = shape_proof(
                &proposal.points,
                self.declared,
                anchors,
                self.direction,
                budget,
            ) else {
                return Some(None);
            };
            Some(deviation)
        } else {
            if error > GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters() {
                return Some(None);
            }
            None
        };
        if self.original.is_none() {
            self.original = reference(self.source, self.clamps, budget);
        }
        Some(qualify(
            proposal,
            self.source,
            self.clamps,
            self.original.as_ref()?,
            budget,
            self.placed,
            (self.direction, proof),
        ))
    }
}

pub(super) fn fill(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    declared: &[Vec3],
    budget: &mut Budget,
    pool: &mut Vec<Entry>,
    placed: (Placement<'_>, GeometryDirectionProfile),
    mode: SearchMode<'_>,
) -> Filled {
    let source = &spatial.centerline.points;
    let direction = mode.direction;
    let recovery = mode.shape_recovery;
    let slots = mode.slots;
    let proposals = if pool.is_empty() {
        optimize::Search::new(budget, Limits::new(direction), mode, source.len())
            .proposals(source, clamps, declared)
    } else {
        adjust_retained(pool, source, clamps, declared, budget, mode).map(|v| (v, Vec::new()))
    };
    let Some((proposals, deferred)) = proposals else {
        return Filled::default();
    };
    if proposals.is_empty() && deferred.is_empty() {
        return Filled::default();
    }
    let retained = std::mem::take(pool);
    let limit = if retained.is_empty() {
        slots
    } else {
        retained.len()
    };
    let clearance = recovery
        .filter(|_| {
            proposals.is_empty()
                && retained.is_empty()
                && !deferred.is_empty()
                && direction == GeometryDirectionProfile::Compact5Deg
        })
        .and_then(|recovery| (recovery.neighbor)().map(|fixed| (recovery, fixed)));
    let mut review = Review {
        source,
        clamps,
        declared,
        direction,
        recovery,
        placed,
        original: None,
    };
    if clearance.is_some() {
        // 原点列与退让点列共用同一份稠密参考，探测前先付实际构造费用。
        review.original = reference(source, clamps, budget);
        if review.original.is_none() {
            return Filled::default();
        }
    }

    if let Some((recovery, fixed)) = clearance {
        fill_clear_of(fixed, recovery, &deferred, slots, &mut review, budget, pool);
        return Filled {
            reviewed: slots.min(deferred.len()),
            deferred: Deferred::default(),
        };
    }

    // 初筛有结果仍可能在独立资格时全部失败。只用未花费的名额补审，且不得
    // 用较大来源偏差覆盖任何原合格项。
    let mut filled = Filled::default();
    for proposal in proposals.iter().take(slots) {
        filled.reviewed += 1;
        let Some(candidate) = review.candidate(proposal, false, budget) else {
            break;
        };
        // 替换原池时只用定稿后合格的项。空池时没有定稿的项也留下，供后面的到达调整使用。
        pool.extend(candidate.filter(|entry| retained.is_empty() || entry.settled.is_some()));
        if pool.len() == limit || budget.stopped.is_some() {
            break;
        }
    }
    filled.deferred = Deferred {
        proposals: deferred,
        original: review.original.take(),
    };
    if pool.is_empty() && retained.is_empty() {
        filled.reviewed += std::mem::take(&mut filled.deferred).fill(
            review,
            slots - filled.reviewed,
            budget,
            pool,
        );
    }
    // 同一笛卡尔积：替换后的项数不变，余下槽位按原顺序补齐。先让出没有定稿的项。
    let mut kept = retained;
    for _ in 0..pool.len() {
        let unsettled = kept.iter().rposition(|entry| entry.settled.is_none());
        if let Some(out) = unsettled.or(kept.len().checked_sub(1)) {
            kept.remove(out);
        }
    }
    pool.extend(kept);
    filled
}

impl Deferred {
    /// 没有原拟合合格项时，用余下的名额和额度核验这些点列。返回用掉的名额。
    pub(super) fn fill(
        self,
        mut review: Review<'_>,
        slots: usize,
        budget: &mut Budget,
        pool: &mut Vec<Entry>,
    ) -> usize {
        review.original = review.original.or(self.original);
        let mut reviewed = 0;
        for proposal in self.proposals.iter().take(slots) {
            if budget.stopped.is_some() {
                break;
            }
            reviewed += 1;
            let Some(candidate) = review.candidate(proposal, true, budget) else {
                break;
            };
            pool.extend(candidate);
        }
        reviewed
    }
}

/// 较大偏差的点列都侵入同一固定邻边时，把首项改为绕开邻边的点列。
fn fill_clear_of(
    fixed: Neighbor,
    recovery: ShapeRecovery<'_>,
    deferred: &[search::Shape],
    slots: usize,
    review: &mut Review<'_>,
    budget: &mut Budget,
    pool: &mut Vec<Entry>,
) {
    // 原提案先逐项完成资格并扣除实际费用，留一个名额尝试退让。
    let mut first_qualified = false;
    for (i, proposal) in deferred.iter().take(slots - 1).enumerate() {
        let Some(candidate) = review.candidate(proposal, true, budget) else {
            return;
        };
        first_qualified |= i == 0 && candidate.is_some();
        pool.extend(candidate);
        if budget.stopped.is_some() {
            return;
        }
    }

    // 尚未复核的末项在可选探测期间保留自己的额度。
    let last = deferred.get(slots - 1);
    let reserve = last.map_or_else(lateral::Reserve::default, |proposal| {
        review_reserve(
            proposal,
            review.source.len(),
            review.declared.len(),
            recovery.anchors.len(),
        )
    });
    if let Some(adjusted) = lateral::adjust(review.declared, deferred, fixed, budget, reserve) {
        // 只有全部原提案都已被证明侵入固定邻边，才用这个资格名额尝试退让。
        if let Some(candidate) =
            budget.optional(|budget| review.candidate(&adjusted, true, budget).flatten())
        {
            if first_qualified {
                pool[0] = candidate;
            } else {
                pool.insert(0, candidate);
            }
        }
    } else if let Some(Some(candidate)) =
        last.and_then(|proposal| review.candidate(proposal, true, budget))
    {
        pool.push(candidate);
    }
}

fn review_reserve(
    proposal: &search::Shape,
    source_points: usize,
    declared_points: usize,
    anchors: usize,
) -> lateral::Reserve {
    let spans = source_points - 1;
    let points = proposal.points.len();
    let n = points + declared_points;
    let curves = points - 1;
    let (fit_distance, fit_index) = fit::work_bound(curves, spans);
    // 站位、连续来源证明和发射。候选两向拟合还核对规范点列与送编点列。
    lateral::Reserve {
        sampling: 3 * n + 24 * (n + anchors) + 4 * points,
        distance: fit_distance
            .saturating_mul(2)
            .saturating_add(8 * (n + anchors) + 4 * quality::STEPS * curves * spans),
        index: 2 * fit_index,
    }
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
