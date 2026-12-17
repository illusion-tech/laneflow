//! 连续两条缺失内边共享一个方向目标。来源参考始终使用原钳制。
use super::*;
use crate::ModelFault;
use crate::output::source_shape;
use source_turn::{bearing, wrapped};

mod ramp;

// 单独一份双边窗口，两侧、各个角度和辅助点共同扣款。
const PARTITIONS: u64 = 4096;
const SAMPLING: u64 = 8_000_000;
const MAX_ROTATION: f64 = 5.0;
const PROFILE: GeometryDirectionProfile = GeometryDirectionProfile::Compact5Deg;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    seam_at_start: bool,
    original_clamps: [Vec3; 2],
    rotation_degrees: f64,
    canonical_offset_degrees: f64,
    station_deviation_m: f64,
    pair_index: usize,
    partitions: u64,
    samples: u64,
    reviews: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped: Option<&'static str>,
}

fn direction(radians: f64) -> Vec3 {
    [libm::cos(radians), 0., libm::sin(radians)]
}

fn ends(points: &[Vec3]) -> Option<[Vec3; 2]> {
    let first = points.first_chunk::<2>()?;
    let last = points.last_chunk::<2>()?;
    Some([unit(sub(first[1], first[0]))?, unit(sub(last[1], last[0]))?])
}

impl Parameters {
    fn targets(self) -> [Vec3; 2] {
        let mut dest = self.original_clamps;
        let k = usize::from(!self.seam_at_start);
        dest[k] = direction(bearing(dest[k]) + self.rotation_degrees.to_radians());
        dest
    }

    fn offset(self, points: &[Vec3]) -> Option<f64> {
        let dirs = ends(points)?;
        let k = usize::from(!self.seam_at_start);
        if !dirs
            .into_iter()
            .zip(self.targets())
            .all(|(a, b)| angle_rad(a, b).to_degrees() <= END_CLAMP_DEGREES)
        {
            return None;
        }
        let angle = angle_rad(dirs[k], self.original_clamps[k]).to_degrees();
        (angle <= MAX_ROTATION).then_some(angle)
    }
}

pub(in crate::output) fn is_paired(observation: &GeometryObservation) -> bool {
    matches!(observation.method, Some(RecoveryMethod::PairedTurn(_)))
}

pub(in crate::output) fn matched(a: &GeometryObservation, b: &GeometryObservation) -> bool {
    let (Some(RecoveryMethod::PairedTurn(left)), Some(RecoveryMethod::PairedTurn(right))) =
        (a.method, b.method)
    else {
        return false;
    };
    !left.seam_at_start
        && right.seam_at_start
        && left.pair_index == right.pair_index
        && left.original_clamps[1] == right.original_clamps[0]
        && left.rotation_degrees == right.rotation_degrees
        && a.source_deviation.is_none()
        && b.source_deviation.is_none()
}

pub(in crate::output) fn check(observation: &GeometryObservation, published: &[Vec3]) -> bool {
    matches!(observation.method, Some(RecoveryMethod::PairedTurn(p)) if p.offset(published).is_some())
}

pub(in crate::output) fn join_degrees(a: &[Vec3], b: &[Vec3]) -> Option<f64> {
    let angle = angle_rad(ends(a)?[1], ends(b)?[0]).to_degrees();
    (a.last() == b.first() && angle <= MAX_ROTATION).then_some(angle)
}

fn check_join(a: &[Vec3], b: &[Vec3]) -> bool {
    join_degrees(a, b).is_some()
}

struct Window {
    partitions: Units,
    sampling: Units,
    reviews: usize,
}

struct Half<'a> {
    source: &'a [Vec3],
    clamps: [Vec3; 2],
    seam_at_start: bool,
    review: review::Review<'a>,
}

impl Half<'_> {
    fn offer(&mut self, rotation: f64, spread: f64, work: &mut Window) -> Result<Option<Proposal>> {
        let baseline = self.review.baseline()?;
        let allowance = baseline
            .curve_to_source_estimate_m
            .min(source_shape::MAX_DEVIATION_M);
        let mut params = Parameters {
            seam_at_start: self.seam_at_start,
            original_clamps: self.clamps,
            rotation_degrees: rotation,
            canonical_offset_degrees: 0.,
            station_deviation_m: 0.,
            pair_index: 0,
            partitions: 0,
            samples: 0,
            reviews: 0,
            stopped: None,
        };
        let targets = params.targets();
        let mut headings = targets.map(bearing);
        headings[usize::from(self.seam_at_start)] += spread.to_radians();
        let mut best: Option<Proposal> = None;
        ramp::paths(
            self.source,
            headings,
            allowance,
            work,
            |points, sampling| {
                // 两次同站位归并扫线、顶点反证、构造规范点列与候选排序。
                sampling.sample(
                    (32 * (self.source.len() + points.len()) + self.source.len() * points.len())
                        as u64,
                )?;
                let canonical = canonical(&points);
                let Some(offset) = params.offset(&canonical) else {
                    return Ok(());
                };
                if canonical.iter().any(|&point| {
                    self.source.windows(2).all(|w| {
                        distance_to_chord(point, w[0], w[1]) > baseline.curve_to_source_estimate_m
                    })
                }) {
                    return Ok(());
                }
                let (Ok(authored), Ok(quantized)) = (
                    source_shape::measure(self.source, &points, &[]),
                    source_shape::measure(self.source, &canonical, &[]),
                ) else {
                    return Ok(());
                };
                let delta = authored.upper_m.max(quantized.upper_m);
                if delta > source_shape::MAX_DEVIATION_M
                    || best.as_ref().is_some_and(|p| delta >= p.score[0])
                {
                    return Ok(());
                }
                let controls = line_controls(&points);
                let Some(repaired) = attempt_for_profile(
                    points[0],
                    controls.iter().map(|c| (c, 0., 1.)),
                    targets.map(Some),
                    sampling,
                    PROFILE,
                )?
                else {
                    return Ok(());
                };
                params.canonical_offset_degrees = offset;
                params.station_deviation_m = delta;
                best = Some(Proposal {
                    repaired,
                    method: Some(RecoveryMethod::PairedTurn(params)),
                    controls,
                    kept_knot: None,
                    factors: [1.; 2],
                    score: [delta, 0.],
                });
                Ok(())
            },
        )?;
        Ok(best)
    }
}

fn canonical(points: &[Vec3]) -> Vec<Vec3> {
    points
        .iter()
        .map(|&p| quantize_vec3(p).map(f64::from))
        .collect()
}

fn search(
    halves: &mut [Half<'_>; 2],
    work: &mut Window,
    result: &mut Vec<[Candidate; 2]>,
) -> Result<()> {
    // 先尝试保留接缝方向。分合流只在原端向容差内尝试两侧的相反偏置。
    for spread in [0., 0.75, -0.75] {
        for rotation in [0., -0.8, 0.8, -3., 3., -4.8, 4.8] {
            let Some(a) = halves[0].offer(rotation, spread, work)? else {
                continue;
            };
            let Some(b) = halves[1].offer(rotation, -spread, work)? else {
                continue;
            };
            if work.reviews == POOL {
                return Err(
                    ModelFault::PairedBudgetReviews.because("paired_budget_stopped: reviews")
                );
            }
            work.reviews += 1;
            let mut first = halves[0].review.select([(vec![a], None)], true)?;
            let mut second = halves[1].review.select([(vec![b], None)], true)?;
            if let (Some(a), Some(b)) = (first.pop(), second.pop()) {
                let (Some(left), Some(right)) = (
                    line_points(&a.repaired.program),
                    line_points(&b.repaired.program),
                ) else {
                    continue;
                };
                if check_join(&left, &right) && check_join(&canonical(&left), &canonical(&right)) {
                    result.push([a, b]);
                }
            }
        }
    }
    Ok(())
}

pub(in crate::output) fn candidates(
    source: [&[Vec3]; 2],
    clamps: [[Option<Vec3>; 2]; 2],
) -> Result<Vec<[Candidate; 2]>> {
    let [[Some(entry), Some(left)], [Some(right), Some(exit)]] = clamps else {
        return Ok(vec![]);
    };
    let [a, b] = source;
    let Some((a_dirs, b_dirs)) = ends(a).zip(ends(b)) else {
        return Ok(vec![]);
    };
    if a.last() != b.first()
        || left != right
        || unit(add(a_dirs[1], b_dirs[0])) != Some(left)
        || [entry, left, exit].iter().any(|p| p[1] != 0.)
        || source
            .iter()
            .any(|s| s.len() > MAX_SPANS + 1 || s.iter().any(|p| p[1] != a[0][1]))
    {
        return Ok(vec![]);
    }
    let [Some(first), Some(second)] = [
        short_reference(a, clamps[0], true, Corners::Smoothed)?,
        short_reference(b, clamps[1], true, Corners::Smoothed)?,
    ] else {
        return Ok(vec![]);
    };
    let refs = [first, second];
    let mut halves = [0, 1].map(|i| {
        let (spans, reference) = &refs[i];
        Half {
            source: source[i],
            clamps: clamps[i].map(Option::unwrap),
            seam_at_start: i == 1,
            review: review::Review::new(
                source[i],
                reference,
                length_estimates(reference),
                spans,
                false,
                POOL,
            ),
        }
    });
    let mut work = Window {
        partitions: Units(PARTITIONS),
        sampling: Units(SAMPLING),
        reviews: 0,
    };
    let mut result = vec![];
    let stopped = match search(&mut halves, &mut work, &mut result) {
        Ok(()) => None,
        Err(e) if result.is_empty() => return Err(e),
        Err(Error::Model {
            fault: ModelFault::PairedBudgetReviews,
            ..
        }) => Some("reviews"),
        Err(Error::Model {
            fault: ModelFault::PairedBudgetPartitions,
            ..
        }) => Some("partitions"),
        Err(Error::Model {
            fault: ModelFault::BudgetSampling,
            ..
        }) => Some("sampling"),
        Err(Error::Model {
            fault: ModelFault::ReviewBudgetSourceFit,
            ..
        }) => Some("source fit"),
        Err(e) => return Err(e),
    };
    for (i, pair) in result.iter_mut().enumerate() {
        for candidate in pair {
            if let Some(RecoveryMethod::PairedTurn(params)) = &mut candidate.observation.method {
                params.pair_index = i;
                params.partitions = PARTITIONS - work.partitions.0;
                params.samples = SAMPLING - work.sampling.0;
                params.reviews = work.reviews;
                params.stopped = stopped;
            }
        }
    }
    Ok(result)
}

#[test]
fn paired_review_freezes_the_reference_and_checks_the_published_join() {
    let a = [
        [0.; 3],
        [0.34, 0., -2.77],
        [1.51, 0., -4.79],
        [1.6, 0., -4.84],
    ];
    let b = [a[3], [3.49, 0., -6.05], [6.30, 0., -6.57]];
    let seam = unit(add(ends(&a).unwrap()[1], ends(&b).unwrap()[0]));
    let clamps = [
        [Some(direction(-89.13_f64.to_radians())), seam],
        [seam, Some(direction(-2.50_f64.to_radians()))],
    ];
    let pool = candidates([&a, &b], clamps).unwrap();
    assert!(!pool.is_empty());
    let reference = pool[0].each_ref().map(|c| c.observation.reference_fit_m);
    let mut shifted = pool[0][1].observation.clone();
    let Some(RecoveryMethod::PairedTurn(p)) = shifted.method.as_mut() else {
        panic!("paired observation");
    };
    // 已量化的首弦即使离新目标不到 0.95°，也不能偏离原方向逾 5°。
    p.rotation_degrees = 4.8;
    let make_turn = |delta: f64| {
        let lead = direction(bearing(seam.unwrap()) + delta.to_radians());
        [[0.; 3], lead, add(lead, clamps[1][1].unwrap())]
    };
    assert!(check(&shifted, &canonical(&make_turn(4.999))));
    assert!(!check(&shifted, &canonical(&make_turn(5.001))));
    let mut different_pair = pool[0][1].observation.clone();
    let Some(RecoveryMethod::PairedTurn(p)) = different_pair.method.as_mut() else {
        panic!("paired observation");
    };
    p.pair_index = POOL;
    assert!(!matched(&pool[0][0].observation, &different_pair));
    for pair in pool {
        assert!(matched(&pair[0].observation, &pair[1].observation));
        assert!(!matched(&pair[1].observation, &pair[0].observation));
        let paths = pair
            .each_ref()
            .map(|c| canonical(&line_points(&c.repaired.program).unwrap()));
        assert!(check_join(&paths[0], &paths[1]));
        for i in [0, 1] {
            let report = &pair[i].observation;
            assert!(is_paired(report) && check(report, &paths[i]));
            assert_eq!(report.reference_fit_m, reference[i]);
            assert!(report.candidate_fit_m.within(reference[i]));
            assert!(report.authored_fit_m.unwrap().within(reference[i]));
        }
        let mut moved = paths[1].clone();
        moved[0][0] += 0.001;
        assert!(!check_join(&paths[0], &moved));
    }
    let false_target = Some(direction(bearing(seam.unwrap()) - 0.01));
    assert!(
        candidates(
            [&a, &b],
            [[clamps[0][0], false_target], [false_target, clamps[1][1]]]
        )
        .unwrap()
        .is_empty()
    );
    let origin = [0.; 3];
    let straight = [[-1., 0., 0.], origin];
    assert!(!check_join(
        &straight,
        &[origin, direction(5.001_f64.to_radians())]
    ));
    assert!(check_join(
        &straight,
        &[origin, direction(4.999_f64.to_radians())]
    ));
}
