//! 原发射失败的独立水平外部车道。来源、端点方向和真实站位由完整路网提供。
use super::*;
use crate::output::{model::SpatialEdge, source_shape};
use laneflow_compiler::GeometryAccuracyProfile;
use serde::Serialize;

mod bearing_mesh;
mod budget;
mod corners;
mod fit;
mod lateral;
mod search;
mod shapes;
mod station;
#[cfg(test)]
mod tests;

pub(in crate::output) use budget::BudgetStop;
#[cfg(test)]
pub(in crate::output) use budget::observe_sampling;
use budget::{Budget, Resource, stage};
pub(super) use corners::Parameters as SourceCorners;
pub(in crate::output) use lateral::Neighbor;
use quality::Fit;
type Path = Vec<Vec3>;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BearingMesh {
    max_step_degrees: f64,
    minimum_chord_m: f64,
    clamp_allowance_degrees: f64,
    intermediate_weight: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    boundary_compensation_factor: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Fillet {
    #[serde(flatten)]
    radius: Radius,
    start_chords: usize,
    end_chords: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    arrival_adjustment: Option<corners::Adjustment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Radius {
    Minimum { radius_m: f64 },
    SourceAngle { step_degrees: f64, chord_m: f64 },
}

/// 严格候选在车道上的位置判定，由持有来源折线和到达请求的调用方提供。
#[derive(Clone, Copy)]
pub(in crate::output) struct Placement<'a> {
    /// 一份程序的位置资格。合格时返回全部到达切点的站位，与切点登记用同一套对应关系；
    /// 车道没有到达请求时为空。
    pub(in crate::output) locate: &'a dyn Fn(&RepairedCurve) -> Option<Vec<f64>>,
    /// 只计算到达切点的站位，定稿时移动折点之后使用。
    pub(in crate::output) stations: &'a dyn Fn(&re::RoadEditingCurveProgram) -> Option<Vec<f64>>,
}

#[cfg(test)]
impl Placement<'static> {
    /// 没有到达请求，任何程序的位置都合格。
    pub(in crate::output) const ANYWHERE: Self = Self {
        locate: &|_| Some(Vec::new()),
        stations: &|_| None,
    };
    /// 任何程序的位置都不合格。
    const NOWHERE: Self = Self {
        locate: &|_| None,
        stations: &|_| None,
    };
}

/// 候选池的一项。
struct Entry {
    /// 已取得单边资格、尚未按到达站位调整的候选。生成器自己的到达调整从它出发。
    seed: Candidate,
    /// 定稿后的候选。切点不合法、调整后不合格或额度不足以定稿时没有，不入选。
    settled: Option<Candidate>,
}

pub(in crate::output) struct Pool {
    pub(in crate::output) candidates: Vec<Candidate>,
    pub(in crate::output) stopped: Option<BudgetStop>,
}

struct Reference {
    fit: Fit,
    lengths: [f64; 2],
    source_arc: f64,
}

const REFERENCE_SAMPLES_PER_SPAN: usize = SCAN_STEPS + 4096;

fn mapping_samples(points: usize) -> usize {
    points * (16 + 8 * points.next_power_of_two().ilog2() as usize)
}

/// 一次站位映射的费用。每次映射之前都先扣除。
fn charge_mapping(points: usize, source: &[Vec3], budget: &mut Budget) -> Option<()> {
    budget.stage = stage::STATION_MAPPING;
    budget.take(Resource::Sampling, mapping_samples(points + source.len()))
}

/// 扣费后核验一份程序的位置资格。合格时返回全部到达切点的站位。
fn locate(
    repaired: &RepairedCurve,
    source: &[Vec3],
    placement: Placement<'_>,
    budget: &mut Budget,
) -> Option<Vec<f64>> {
    charge_mapping(repaired.program.segments().len() + 1, source, budget)?;
    (placement.locate)(repaired)
}

fn reference(points: &[Vec3], clamps: [Option<Vec3>; 2], budget: &mut Budget) -> Option<Reference> {
    budget.stage = "source reference";
    budget.take(Resource::Sampling, points.len() * 4)?;
    let spans = repair_spans(points, Corners::Rounded).ok()?;
    budget.take(Resource::ReferenceChords, spans.len() * SCAN_STEPS)?;
    budget.take(Resource::Sampling, spans.len() * REFERENCE_SAMPLES_PER_SPAN)?;
    let curves = spans
        .iter()
        .enumerate()
        .map(|(i, s)| span_curve(i, s, clamps[0], clamps[1], &spans).map(controls))
        .collect::<Result<Vec<_>>>()
        .ok()?;
    let fit = fit::indexed_fit(&line_controls(&reference_points(&curves)), points, budget)?;
    Some(Reference {
        fit,
        lengths: length_estimates(&curves),
        source_arc: arc(points),
    })
}

fn arc(points: &[Vec3]) -> f64 {
    points.windows(2).map(|w| norm(sub(w[1], w[0]))).sum()
}

/// 一份点列通过资格核验后的程序和测量值。
struct Measured {
    repaired: RepairedCurve,
    /// 全部到达切点的站位。只在 `strict` 时计算。
    stations: Vec<f64>,
    authored_fit_m: Fit,
    candidate_fit_m: Fit,
    absolute_fit_m: Fit,
}

/// 核验一份点列能否发射、端向和来源拟合是否合格。`strict` 为假时拟合只记录，不作上限。
fn measure(
    points: &[Vec3],
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference: &Reference,
    budget: &mut Budget,
    placement: Placement<'_>,
    (direction, strict): (GeometryDirectionProfile, bool),
) -> Option<Measured> {
    budget.stage = "emission";
    budget.take(Resource::Sampling, points.len() * 4)?;
    if points.first() != source.first() || points.last() != source.last() {
        return None;
    }
    let mut sink = EmissionSink::new(points[0]);
    let mut first = None;
    for &point in &points[1..] {
        sink.push_for_profile(point, direction).ok()?;
        first = first.or(sink.prev_dir);
    }
    if [first, sink.prev_dir]
        .into_iter()
        .zip(clamps)
        .any(|(dir, clamp)| {
            dir.zip(clamp)
                .is_some_and(|(a, b)| angle_rad(a, b).to_degrees() > END_CLAMP_DEGREES)
        })
    {
        return None;
    }
    let canonical = points
        .iter()
        .copied()
        .map(shapes::quant)
        .collect::<Vec<_>>();
    budget.stage = "canonical fit";
    let candidate_fit_m = fit::indexed_fit(&line_controls(&canonical), source, budget)?;
    if strict && !candidate_fit_m.within(reference.fit) {
        return None;
    }
    budget.stage = "authored fit";
    let authored_fit_m = fit::indexed_fit(&line_controls(points), source, budget)?;
    if strict && !authored_fit_m.within(reference.fit) {
        return None;
    }
    budget.stage = "absolute fit";
    let distances = 4 * quality::STEPS * (canonical.len() - 1) * (source.len() - 1);
    budget.take(Resource::Distance, distances)?;
    let absolute_fit_m = quality::polyline_fit(&canonical, source, &mut Units(distances as u64))?;
    let repaired = RepairedCurve {
        program: re::RoadEditingCurveProgram::try_new(point3(points[0]).ok()?, sink.segments)
            .ok()?,
        quantized_arc_meters: sink.total_arc_meters,
    };
    // 连续偏差证明已计入沿线和切点费用。仅在实际执行原站位映射时扣费。
    let stations = if strict {
        locate(&repaired, source, placement, budget)?
    } else {
        Vec::new()
    };
    Some(Measured {
        repaired,
        stations,
        authored_fit_m,
        candidate_fit_m,
        absolute_fit_m,
    })
}

/// 核验一份点列的单边资格并随即定稿。`direction` 是构造这份点列用的方向档，`emitted` 是
/// 这条车道发射用的方向档。
fn qualify(
    shape: &search::Shape,
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference: &Reference,
    budget: &mut Budget,
    (placement, emitted): (Placement<'_>, GeometryDirectionProfile),
    (direction, source_deviation): (GeometryDirectionProfile, Option<source_shape::Deviation>),
) -> Option<Entry> {
    let points = &shape.points;
    let strict = source_deviation.is_none();
    let Measured {
        repaired,
        stations,
        authored_fit_m,
        candidate_fit_m,
        absolute_fit_m,
    } = measure(
        points,
        source,
        clamps,
        reference,
        budget,
        placement,
        (direction, strict),
    )?;
    let observation = GeometryObservation {
        strict_branch: false,
        arrival_knot_edits: Vec::new(),
        source_deviation: source_deviation.map(Box::new),
        shape_budget_stop: None,
        handle_factors: None,
        method: Some(shape.method),
        external_budget_stop: None,
        retained_reference_knot: None,
        crossed_fillet_knots: vec![],
        source_shape_m: reference.source_arc,
        reference_length_estimates_m: reference.lengths,
        candidate_length_estimates_m: [arc(points); 2],
        reference_fit_m: reference.fit,
        authored_fit_m: Some(authored_fit_m),
        candidate_fit_m,
        absolute_fit_m,
        canonical_arc_m: repaired.quantized_arc_meters,
    };
    let seed = Candidate {
        repaired,
        observation,
    };
    // 500 mm 来源偏差的候选有自己的配对和切点处理，不在这里改动。
    let settled = if strict {
        settle(&seed, stations, source, clamps, emitted, placement, budget)
    } else {
        Some(seed.clone())
    };
    Some(Entry { seed, settled })
}

fn fill(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    stations: &[Vec3],
    budget: &mut Budget,
    pool: &mut Vec<Entry>,
    placed: (Placement<'_>, GeometryDirectionProfile),
) {
    let Some(ends) = search::prepare(spatial, clamps, stations, budget) else {
        return;
    };
    let points = &spatial.centerline.points;
    let minimum = [2.95, 3.1, 3.3, 3.8, 4.5, 6.].map(|radius_m| Radius::Minimum { radius_m });
    // 由各来源折角、分段数和目标弦长决定半径，两侧相切距离相同。
    let by_angle =
        [(1.78, 0.103), (1.64, 0.1012)].map(|(step_degrees, chord_m)| Radius::SourceAngle {
            step_degrees,
            chord_m,
        });
    let mut original = None;
    enum Family<'a> {
        Fillets(&'a [Radius], &'static str),
        BearingMesh(Option<f64>),
    }
    for family in [
        Family::Fillets(&minimum, "source fillets"),
        Family::Fillets(&by_angle, "source-angle fillets"),
        Family::BearingMesh(None),
        Family::BearingMesh(Some(0.2)),
        Family::BearingMesh(Some(0.5)),
    ] {
        let proposals = match family {
            Family::Fillets(rules, stage) => {
                search::proposals(points, clamps, &ends, rules, stage, budget)
            }
            Family::BearingMesh(factor) => {
                if factor.is_some() && budget.reported_stop().is_some() {
                    return;
                }
                bearing_mesh::proposals(points, clamps, ends.stations, factor, budget)
            }
        };
        let Some(proposals) = proposals else { return };
        if !proposals.is_empty() {
            if original.is_none() {
                original = reference(points, clamps, budget);
            }
            let Some(reference) = &original else { return };
            for proposal in proposals {
                if let Some(entry) = qualify(
                    &proposal,
                    points,
                    clamps,
                    reference,
                    budget,
                    placed,
                    (GeometryDirectionProfile::Balanced2Deg, None),
                ) {
                    pool.push(entry);
                }
                if pool.len() == POOL || budget.stopped.is_some() {
                    return;
                }
            }
        }
        if !pool.is_empty() {
            return;
        }
    }
}

#[cfg(test)]
pub(in crate::output) fn candidates(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    station: impl Fn(&RepairedCurve) -> bool,
) -> Result<Pool> {
    candidates_for_profile(
        spatial,
        clamps,
        GeometryDirectionProfile::Balanced2Deg,
        std::iter::empty(),
        Placement {
            locate: &|curve| station(curve).then(Vec::new),
            stations: &|_| None,
        },
    )
}

/// 搜索一条外部车道的候选。每个严格候选取得单边资格后，随即按实际的到达切点定稿，
/// 再核验下一个；费用都计入这条边的额度。
pub(in crate::output) fn candidates_for_profile(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
    arrival_fractions: impl Iterator<Item = f64>,
    placement: Placement<'_>,
) -> Result<Pool> {
    options(
        spatial,
        clamps,
        direction,
        arrival_fractions,
        placement,
        None,
    )
}

#[derive(Clone, Copy)]
struct ShapeRecovery<'a> {
    anchors: &'a [[f64; 2]],
    neighbor: &'a dyn Fn() -> Option<Neighbor>,
}

pub(in crate::output) fn candidates_with_shape_recovery(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
    arrival_fractions: impl Iterator<Item = f64>,
    placement: Placement<'_>,
    neighbor: &dyn Fn() -> Option<Neighbor>,
) -> Result<Pool> {
    let cuts: Vec<_> = arrival_fractions.map(|u| [u, u]).collect();
    options(
        spatial,
        clamps,
        direction,
        cuts.iter().map(|u| u[0]),
        placement,
        Some(ShapeRecovery {
            anchors: &cuts,
            neighbor,
        }),
    )
}

fn options(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
    arrival_fractions: impl Iterator<Item = f64>,
    placement: Placement<'_>,
    shape_recovery: Option<ShapeRecovery<'_>>,
) -> Result<Pool> {
    let placed = (placement, direction);
    let cuts: Vec<_> = if direction == GeometryDirectionProfile::Compact5Deg {
        arrival_fractions.take(knot::MAX_CUTS + 1).collect()
    } else {
        Vec::new()
    };
    let mut budget = Budget::default();
    budget.stage = "source input";
    let points = &spatial.centerline.points;
    let mut pool = Vec::new();
    // 补试 500 mm 来源偏差之前已用掉的名额：各构造取得单边资格的候选，加上所选方向档的
    // 折角搜索核验过的点列，没有取得资格的也算。显式 5° 时先做的那一轮 2° 折角搜索另有
    // 自己的八个名额，其中没有取得资格的不计入；调整已有候选也不另占名额。
    let mut reviewed = 0;
    // 没有核验的 500 mm 点列。为 `None` 时，所选方向档的折角还没有搜索过。
    let mut deferred = None;
    let finite = |p: Vec3| p.into_iter().all(|v| (v as f32).is_finite());
    if points.len() >= 2
        && budget
            .take(Resource::SourceSpans, points.len() - 1)
            .is_some()
        && points.iter().all(|&p| finite(p) && p[1] == points[0][1])
        && points.windows(2).all(|w| norm(sub(w[1], w[0])) > 1e-9)
        && spatial
            .source_end_before_weld
            .is_none_or(|p| finite(p) && p[1] == points[0][1])
        && clamps
            .into_iter()
            .flatten()
            .all(|c| finite(c) && c[1] == 0. && (norm(c) - 1.).abs() < 1e-9)
    {
        // 短边搜索的资源耗尽后，独立圆角候选仍使用自己的预算。
        let short_error = match short_entries(points, clamps, placed, &mut budget) {
            Ok(entries) => {
                pool = entries;
                None
            }
            Err(error) => Some(error),
        };
        reviewed = pool.len();
        if pool.len() < POOL
            && let Some(stations) = search::station_source(spatial)
        {
            fill(spatial, clamps, &stations, &mut budget, &mut pool, placed);
            reviewed = pool.len();
            if pool.is_empty() && budget.reported_stop().is_none() {
                let mut mode =
                    corners::SearchMode::original(GeometryDirectionProfile::Balanced2Deg, &budget);
                mode.shape_recovery =
                    shape_recovery.filter(|_| direction == GeometryDirectionProfile::Balanced2Deg);
                let relaxes = mode.shape_recovery.is_some();
                let filled = corners::fill(
                    spatial,
                    clamps,
                    &stations,
                    &mut budget,
                    &mut pool,
                    placed,
                    mode,
                );
                if relaxes {
                    (reviewed, deferred) = (filled.reviewed, Some(filled.deferred));
                } else {
                    reviewed = pool.len();
                }
            }
            if budget.stopped.is_none()
                && direction == GeometryDirectionProfile::Compact5Deg
                && pool.iter().all(|entry| {
                    matches!(
                        entry.seed.observation.method,
                        Some(
                            RecoveryMethod::ExternalFillet(_)
                                | RecoveryMethod::ExternalSourceCorners(_)
                        )
                    )
                })
            {
                // 空池搜索紧凑折角。原池非空时仅处理整池被真实切点阻塞的圆角。
                let mut mode =
                    corners::SearchMode::with_arrivals(cuts.iter().copied(), &mut budget);
                mode.shape_recovery = shape_recovery;
                let searched = pool.is_empty();
                let filled = corners::fill(
                    spatial,
                    clamps,
                    &stations,
                    &mut budget,
                    &mut pool,
                    placed,
                    mode,
                );
                if searched {
                    reviewed = filled.reviewed;
                    deferred = Some(filled.deferred);
                }
            }
        }
        if pool.is_empty()
            && budget.reported_stop().is_none()
            && let Some(error) = short_error
        {
            #[cfg(test)]
            budget.record_sampling(&spatial.traffic_edge_id);
            return Err(error);
        }
    }
    let retry = !pool.is_empty();
    let adjusted = (retry && (1..=knot::MAX_CUTS).contains(&cuts.len()))
        .then(|| adjust_arrivals(&pool, points, clamps, &cuts, placed, &mut budget))
        .flatten();
    let mut pool: Vec<_> = adjusted.into_iter().chain(finish(pool)).collect();
    pool.truncate(POOL);
    // 定稿后没有原拟合合格项，才补试 500 mm 来源偏差。额度和资格名额都接着原来的用。
    if let Some(recovery) = shape_recovery.filter(|_| retry && pool.is_empty())
        && let Some(declared) = search::station_source(spatial)
    {
        let mut trial = Vec::new();
        if deferred.is_none() && budget.stopped.is_none() && reviewed < POOL {
            // 原拟合候选来自别的构造方式，折角还没有搜索过。
            let mut mode = if direction == GeometryDirectionProfile::Compact5Deg {
                corners::SearchMode::with_arrivals(cuts.iter().copied(), &mut budget)
            } else {
                corners::SearchMode::original(direction, &budget)
            };
            mode.shape_recovery = Some(recovery);
            mode.slots = POOL - reviewed;
            let filled = corners::fill(
                spatial,
                clamps,
                &declared,
                &mut budget,
                &mut trial,
                placed,
                mode,
            );
            reviewed += filled.reviewed;
            deferred = Some(filled.deferred);
            pool = finish(std::mem::take(&mut trial));
        }
        if pool.is_empty()
            && let Some(deferred) = deferred
        {
            let review = corners::Review {
                source: points,
                clamps,
                declared: &declared,
                direction,
                recovery: Some(recovery),
                placed,
                original: None,
            };
            deferred.fill(
                review,
                POOL.saturating_sub(reviewed),
                &mut budget,
                &mut trial,
            );
            pool = finish(trial);
        }
    }
    #[cfg(test)]
    budget.record_sampling(&spatial.traffic_edge_id);
    let stopped = budget.reported_stop();
    if let Some(stop) = stopped {
        for candidate in &mut pool {
            candidate.observation.external_budget_stop = Some(Box::new(stop));
        }
    }
    Ok(Pool {
        candidates: pool,
        stopped,
    })
}

/// 短边搜索的合格候选。搜索用它自己的预算，位置资格和定稿计入这条边的额度。
fn short_entries(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    (placement, direction): (Placement<'_>, GeometryDirectionProfile),
    budget: &mut Budget,
) -> Result<Vec<Entry>> {
    let found = short_candidates(source, clamps, true)?;
    Ok(found
        .into_iter()
        .filter_map(|seed| {
            let stations = locate(&seed.repaired, source, placement, budget)?;
            let settled = settle(
                &seed, stations, source, clamps, direction, placement, budget,
            );
            Some(Entry { seed, settled })
        })
        .collect())
}

/// 候选池里定稿后合格的候选，保持原顺序。
fn finish(pool: Vec<Entry>) -> Vec<Candidate> {
    pool.into_iter().filter_map(|entry| entry.settled).collect()
}

/// 按到达站位给一个严格候选定稿，所有候选生成方式共用。`stations` 是它的位置资格核验
/// 得出的切点站位，不再重算。
///
/// 到达站位紧邻折点时，按发射规则的同一项调整把站位设为折点
/// （[`super::arrival::station_knots`]）；每个到达切点切出的线段都须长于规范下限。移动
/// 折点之后每次计算站位之前先扣费，额度不足时不移动，按原来的切点判断。
fn settle(
    seed: &Candidate,
    stations: Vec<f64>,
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
    placement: Placement<'_>,
    budget: &mut Budget,
) -> Option<Candidate> {
    use super::arrival::{cuts_clear, station_knots};
    let program = &seed.repaired.program;
    if stations.is_empty() {
        return Some(seed.clone());
    }
    let mut known = Some(stations.clone());
    let mut latest = None;
    let adjusted = station_knots(program, direction, |program| {
        if let Some(stations) = known.take() {
            return Some(stations);
        }
        charge_mapping(program.segments().len() + 1, source, budget)?;
        let stations = (placement.stations)(program)?;
        latest = Some(stations.clone());
        Some(stations)
    })
    .ok()?;
    match adjusted {
        Some(settled) => {
            cuts_clear(&settled.program, &latest?).then_some(())?;
            remeasure(seed, &settled, source, clamps, direction, placement, budget)
        }
        None => cuts_clear(program, &stations).then(|| seed.clone()),
    }
}

/// 定稿改动了点列的候选，按原来的参考重新核验拟合，并把测量记录换成定稿后的数值。
/// 费用计入同一条边的额度；不合格或额度不足时返回 `None`，候选不入选。
fn remeasure(
    seed: &Candidate,
    settled: &RepairedCurve,
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    direction: GeometryDirectionProfile,
    placement: Placement<'_>,
    budget: &mut Budget,
) -> Option<Candidate> {
    let points = line_points(&settled.program)?;
    let mut evidence = seed.observation.clone();
    let reference = Reference {
        fit: evidence.reference_fit_m,
        lengths: evidence.reference_length_estimates_m,
        source_arc: evidence.source_shape_m,
    };
    let measured = measure(
        &points,
        source,
        clamps,
        &reference,
        budget,
        placement,
        (direction, true),
    )?;
    evidence.candidate_length_estimates_m = [arc(&points); 2];
    evidence.authored_fit_m = Some(measured.authored_fit_m);
    evidence.candidate_fit_m = measured.candidate_fit_m;
    evidence.absolute_fit_m = measured.absolute_fit_m;
    evidence.canonical_arc_m = measured.repaired.quantized_arc_meters;
    Some(Candidate {
        repaired: measured.repaired,
        observation: evidence,
    })
}

/// 整池都被真实到达切点阻塞时，逐项调整各候选附近的折点。返回首个定稿后合格的候选；
/// 调整后没有定稿的不算成功，继续试下一种。
fn adjust_arrivals(
    pool: &[Entry],
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    cuts: &[f64],
    placed: (Placement<'_>, GeometryDirectionProfile),
    budget: &mut Budget,
) -> Option<Candidate> {
    if cuts.iter().any(|&u| !u.is_finite() || u <= 0. || u >= 1.) {
        return None;
    }
    // 原拟合规则有候选时，赋值阶段只使用这部分池。全部被真实到达点阻塞才尝试调整。
    let mut seeds = Vec::with_capacity(pool.len());
    budget.stage = "arrival knot clearance";
    for (
        seed,
        Entry {
            seed: candidate, ..
        },
    ) in pool.iter().enumerate()
    {
        if candidate.observation.source_deviation.is_some() {
            continue;
        }
        let n = candidate.repaired.program.segments().len() + 1;
        budget.take(Resource::Sampling, 16 * n + 22 * cuts.len())?;
        budget.take(Resource::Distance, 4 * n)?;
        let points = line_points(&candidate.repaired.program)?;
        match knot::estimate(&points, cuts) {
            knot::Gap::Clear => return None,
            knot::Gap::Blocked => {}
            knot::Gap::Borderline => {
                budget.take(Resource::Sampling, 16 * n + 22 * cuts.len())?;
                budget.take(Resource::Distance, 4 * n + 2 * cuts.len())?;
                if !matches!(knot::clearance(&points, cuts), knot::Clearance::Short(..)) {
                    return None;
                }
            }
        }
        seeds.push((seed, points));
    }
    use knot::Action;
    // 所有原调整均失败后，才让靠近端弦的短弦组沿支撑弦平移。
    for actions in [
        &[Action::Remove, Action::AlignRun, Action::AlignKnot][..],
        &[Action::AlignTerminalRun][..],
    ] {
        for (seed, points) in &seeds {
            let evidence = &pool[*seed].seed.observation;
            let reference = Reference {
                fit: evidence.reference_fit_m,
                lengths: evidence.reference_length_estimates_m,
                source_arc: evidence.source_shape_m,
            };
            for &action in actions {
                budget.stage = stage::KNOT_ADJUSTMENT;
                budget.take(Resource::Attempts, 1)?;
                let charge = |samples, distances| {
                    budget.take(Resource::Distance, distances)?;
                    budget.take(Resource::Sampling, samples)
                };
                let Some((points, edits)) = knot::adjust(points, cuts, action, 1, charge) else {
                    continue;
                };
                // 切点调整可能跨过原折点。规范弦合格时，送编的原始 f64 弦仍须通过。
                let direction = GeometryDirectionProfile::Compact5Deg;
                budget.take(Resource::Sampling, points.len())?;
                if !points
                    .windows(3)
                    .all(|w| re::accepts_line_join(direction, sub(w[1], w[0]), sub(w[2], w[1])))
                {
                    continue;
                }
                budget.take(Resource::Sampling, 16 * points.len() + 22 * cuts.len())?;
                budget.take(Resource::Distance, 4 * points.len() + 2 * cuts.len())?;
                if !matches!(knot::clearance(&points, cuts), knot::Clearance::Clear) {
                    continue;
                }
                let shape = search::Shape {
                    points,
                    method: RecoveryMethod::ExternalArrival { seed: *seed },
                    station_error_m: 0.,
                };
                let entry = qualify(
                    &shape,
                    source,
                    clamps,
                    &reference,
                    budget,
                    placed,
                    (direction, None),
                );
                if let Some(mut settled) = entry.and_then(|entry| entry.settled) {
                    settled.observation.arrival_knot_edits = edits;
                    return Some(settled);
                }
            }
        }
    }
    None
}
