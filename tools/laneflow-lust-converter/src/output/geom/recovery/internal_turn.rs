//! 固定水平端点和端弦方向，在单向转弯中分配各条弦长。
//! 弦长由最短长度和额外延伸量组成。每组可行延伸量的向量和等于剩余端点位移。
use super::*;
use crate::ModelFault;

const MIN_LENGTH: f64 = 0.1017;
const MAX_ITERATIONS: usize = 18;
const REVIEWED_SHAPES: usize = 4;
const OFFSETS: [[f64; 2]; 10] = [
    [0.87, -0.87],
    [0., 0.],
    [-0.87, 0.87],
    [0.87, 0.87],
    [-0.87, -0.87],
    [0.45, -0.45],
    [0., -0.87],
    [0.87, 0.],
    [-0.87, 0.],
    [0., 0.87],
];

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    end_chord_offsets_degrees: [f64; 2],
    max_heading_increment_degrees: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deferred_reference_review: bool,
}

#[cfg(test)]
impl Parameters {
    pub(super) fn test_seed() -> Self {
        Self {
            end_chord_offsets_degrees: [0.; 2],
            max_heading_increment_degrees: 5.,
            deferred_reference_review: true,
        }
    }
}

#[derive(Clone, Copy)]
struct Extension {
    ends: [usize; 2],
    lengths: [f64; 2],
}
impl Extension {
    fn linear_cost(self, gradient: &[f64]) -> f64 {
        gradient[self.ends[0]] * self.lengths[0] + gradient[self.ends[1]] * self.lengths[1]
    }
    fn fill(self, lengths: &mut [f64]) {
        lengths.fill(MIN_LENGTH);
        for (index, length) in self.ends.into_iter().zip(self.lengths) {
            lengths[index] += length;
        }
    }
}
fn cross(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[2] - a[2] * b[0]
}
fn signed_turn(a: Vec3, b: Vec3) -> f64 {
    libm::atan2(cross(a, b), dot(a, b))
}
fn bearing(p: Vec3) -> f64 {
    libm::atan2(p[2], p[0])
}

struct Headings {
    direction: Vec<Vec3>,
    normal: Vec<Vec3>,
    support: Vec<f64>,
    extensions: Vec<Extension>,
}
impl Headings {
    fn new(
        points: &[Vec3],
        start: f64,
        turn: f64,
        gap: f64,
        budget: &mut SearchBudget,
    ) -> Result<Option<Self>> {
        let n = (turn.abs() / gap).ceil() as usize + 1;
        if turn.abs() >= std::f64::consts::PI || !(3..=MAX_PIECES as usize).contains(&n) {
            return Ok(None);
        }
        let chords = n as u64;
        // 每次线性最小化扫描所有可行弦对。预扣投影、弦对及每轮遍历弦长的工作。
        let units = (MAX_ITERATIONS as u64 + 1) * chords * (chords - 1) * 2
            + (MAX_ITERATIONS as u64 * 10 + points.len() as u64 + 12) * chords;
        budget.sampling.sample(units)?;
        let direction = (0..n)
            .map(|i| {
                let a = start + turn * i as f64 / (n - 1) as f64;
                [libm::cos(a), 0., libm::sin(a)]
            })
            .collect::<Vec<_>>();
        let mut remaining = sub(*points.last().unwrap(), points[0]);
        for &u in &direction {
            remaining = sub(remaining, scale(u, MIN_LENGTH));
        }
        let mut extensions = Vec::new();
        for (i, &a) in direction.iter().enumerate() {
            for (j, &b) in direction.iter().enumerate().skip(i + 1) {
                let den = cross(a, b);
                if den.abs() < 1e-12 {
                    continue;
                }
                let x = cross(remaining, b) / den;
                let y = cross(a, remaining) / den;
                if x >= 0. && y >= 0. {
                    extensions.push(Extension {
                        ends: [i, j],
                        lengths: [x, y],
                    });
                }
            }
        }
        if extensions.is_empty() {
            return Ok(None);
        }
        let normal = direction
            .iter()
            .map(|u| [-turn.signum() * u[2], 0., turn.signum() * u[0]])
            .collect::<Vec<_>>();
        let support = normal
            .iter()
            .map(|&v| {
                points
                    .iter()
                    .map(|&p| dot(v, sub(p, points[0])))
                    .fold(f64::INFINITY, f64::min)
            })
            .collect();
        Ok(Some(Self {
            direction,
            normal,
            support,
            extensions,
        }))
    }
    // 单向转弯时，各弦内法向上的最小投影位于该弦起点，且是此前弦长的线性函数。
    // 目标取来源折线在相同方向的最小投影。条件梯度每轮选一组双弦延伸量，
    // 求下降最大的混合比例。混合后的各弦仍满足最短长度，且仍闭合至原终点。
    fn polyline(&self, source: &[Vec3]) -> Vec<Vec3> {
        let n = self.direction.len();
        let mut lengths = vec![MIN_LENGTH; n];
        self.extensions
            .iter()
            .find(|e| e.ends == [0, n - 1])
            .unwrap_or(&self.extensions[self.extensions.len() / 2])
            .fill(&mut lengths);
        let mut err = vec![0.; n];
        let mut weights = vec![1. / n as f64; n];
        let mut gradient = vec![0.; n];
        let mut trial = vec![0.; n];
        for it in 0..MAX_ITERATIONS {
            let mut delta = [0.; 3];
            let mut worst = 0;
            for i in 0..n {
                err[i] = dot(delta, self.normal[i]) - self.support[i];
                if err[i].abs() > err[worst].abs() {
                    worst = i;
                }
                delta = add(delta, scale(self.direction[i], lengths[i]));
            }
            if it > 4 {
                // 在前五轮均方拟合后，同时给最大残差一个固定权重。
                weights.fill(1. / n as f64);
                weights[worst] += 0.1;
            }
            let mut suffix = [0.; 3];
            for i in (0..n).rev() {
                gradient[i] = dot(suffix, self.direction[i]);
                suffix = add(suffix, scale(self.normal[i], err[i] * weights[i]));
            }
            self.extensions
                .iter()
                .min_by(|a, b| {
                    a.linear_cost(&gradient)
                        .total_cmp(&b.linear_cost(&gradient))
                })
                .unwrap()
                .fill(&mut trial);
            delta = [0.; 3];
            let (mut numerator, mut denom) = (0., 0.);
            for i in 0..n {
                let height = dot(delta, self.normal[i]);
                numerator -= height * err[i] * weights[i];
                denom += height * height * weights[i];
                delta = add(delta, scale(self.direction[i], trial[i] - lengths[i]));
            }
            if numerator <= 1e-13 || denom <= 1e-13 {
                break;
            }
            let step = (numerator / denom).min(1.);
            for (l, end) in lengths.iter_mut().zip(&trial) {
                *l += step * (end - *l);
            }
        }
        let mut q = source[0];
        let mut points = vec![q];
        for (&u, &l) in self.direction[..n - 1].iter().zip(&lengths) {
            q = add(q, scale(u, l));
            points.push(q);
        }
        points.push(*source.last().unwrap());
        points
    }
}

pub(super) fn directed(a: &[Vec3], b: &[Vec3], samples: u32, budget: &mut Units) -> Result<f64> {
    budget
        .take((a.len() - 1) as u64 * (b.len() - 1) as u64 * u64::from(samples + 1))
        .ok_or_else(|| ModelFault::BudgetSourceFit.because("budget_stopped: source fit"))?;
    let mut worst = 0.0_f64;
    for window in a.windows(2) {
        for k in 0..=samples {
            let p = add(
                window[0],
                scale(sub(window[1], window[0]), f64::from(k) / f64::from(samples)),
            );
            let dist = b
                .windows(2)
                .map(|s| distance_to_chord(p, s[0], s[1]))
                .fold(f64::INFINITY, f64::min);
            worst = worst.max(dist);
        }
    }
    Ok(worst)
}
pub(super) fn search(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
    mut policy: ReviewPolicy<'_>,
) -> Result<()> {
    let direction = policy.direction();
    let [Some(entry), Some(exit)] = clamps else {
        return Ok(());
    };
    let y = points[0][1];
    if entry[1] != 0. || exit[1] != 0. || points.iter().any(|p| p[1] != y) {
        return Ok(());
    }
    let turn = signed_turn(entry, exit);
    let mut ranked = Vec::new();
    let steps: [f64; 3] = match direction {
        GeometryDirectionProfile::Compact5Deg => [4.85, 4.5, 4.0],
        GeometryDirectionProfile::Balanced2Deg => [1.91, 1.83, 1.72],
        GeometryDirectionProfile::Smooth1Deg => return Ok(()),
    };
    for offsets in OFFSETS {
        let offsets = offsets.map(|degrees| degrees * turn.signum());
        for gap in steps {
            budget.partition()?;
            let a = offsets[0].to_radians();
            let b = offsets[1].to_radians();
            let Some(headings) = Headings::new(
                points,
                bearing(entry) + a,
                turn + b - a,
                gap.to_radians(),
                budget,
            )?
            else {
                continue;
            };
            let pts = headings.polyline(points);
            let cs = line_controls(&pts);
            let Some(repaired) = attempt_for_profile(
                pts[0],
                cs.iter().map(|c| (c, 0., 1.)),
                clamps,
                &mut budget.sampling,
                direction,
            )?
            else {
                continue;
            };
            let f = directed(&pts, points, 3, &mut budget.fit)?;
            let r = directed(points, &pts, 6, &mut budget.fit)?;
            let score = (f / old.curve_to_source_estimate_m.max(1e-12))
                .max(r / old.source_to_curve_estimate_m.max(1e-12));
            let parameters = Parameters {
                end_chord_offsets_degrees: offsets,
                max_heading_increment_degrees: gap,
                deferred_reference_review: false,
            };
            ranked.push((score, parameters, repaired, cs));
            ranked.sort_by(|a, b| a.0.total_cmp(&b.0));
            ranked.truncate(REVIEWED_SHAPES);
        }
    }
    for (_, mut parameters, repaired, controls) in ranked {
        let fit = budget.fit(&controls, points)?;
        let preferred = fit.within(old);
        parameters.deferred_reference_review = !preferred;
        let proposal = Proposal {
            repaired,
            controls,
            factors: [0.; 2],
            method: Some(RecoveryMethod::HeadingChain(parameters)),
            kept_knot: None,
            score: fit.score(),
        };
        policy.submit(proposal, preferred, pool, reference_arc);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_heading_chain_can_qualify_against_the_dense_reference() {
        let source = [[0., 1., 0.], [4.4, 1., 0.36], [4.6, 1., 0.45]];
        let clamps = [0.9_f64, 25.5].map(|angle| {
            let (z, x) = libm::sincos(angle.to_radians());
            Some([x, 0., z])
        });
        let compact =
            candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg).unwrap();
        let candidate = compact.first().expect("稠密参考下合格的等转角链");
        let Some(RecoveryMethod::HeadingChain(p)) = candidate.observation.method else {
            panic!("expected heading chain");
        };
        assert!(p.deferred_reference_review);
        let obs = &candidate.observation;
        assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
        assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
    }

    #[test]
    fn a_horizontal_turn_recovers_only_in_the_internal_pool() {
        for sign in [-1.0, 1.0] {
            let source = [
                [0., 0.],
                [1.03, -2.61],
                [2.18, -4.34],
                [3.46, -5.20],
                [4.86, -5.19],
            ]
            .map(|[x, z]| [x, 2., sign * z]);
            let clamps = [
                unit([0.29829, 0., sign * -0.95448]),
                unit([0.98835, 0., sign * 0.15220]),
            ];
            assert!(short_candidates(&source, clamps, true).unwrap().is_empty());
            let pool = candidates(&source, clamps).unwrap();
            let candidate = pool.first().expect("fixed endpoints and both source fits");
            assert!(matches!(
                candidate.observation.method,
                Some(RecoveryMethod::HeadingChain(_))
            ));
            assert!(candidate.observation.handle_factors.is_none());
            let baseline = candidate.observation.reference_fit_m;
            assert!(
                candidate
                    .observation
                    .authored_fit_m
                    .unwrap()
                    .within(baseline)
            );
            assert!(candidate.observation.candidate_fit_m.within(baseline));
            let points = line_points(&candidate.repaired.program).unwrap();
            assert_eq!(points.first(), source.first());
            assert_eq!(points.last(), source.last());
            assert!(points.len() <= MAX_PIECES as usize + 1);
            assert!(points.iter().all(|p| p[1] == 2.));
        }
    }

    #[test]
    fn compact_chain_keeps_the_fixed_seams_and_authored_source_fit() {
        let source = [
            [0., 0.],
            [1.03, -2.61],
            [2.18, -4.34],
            [3.46, -5.20],
            [4.86, -5.19],
        ];
        let clamps = [unit([0.29829, 0., -0.95448]), unit([0.98835, 0., 0.15220])];
        let source = source.map(|[x, z]| [x * 0.45, 2., z * 0.45]);
        assert!(candidates(&source, clamps).unwrap_or_default().is_empty());
        let compact =
            candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg).unwrap();
        let candidate = &compact[0];
        let points = line_points(&candidate.repaired.program).unwrap();
        assert_eq!(points.first(), source.first());
        assert_eq!(points.last(), source.last());
        assert!(
            candidate
                .observation
                .authored_fit_m
                .unwrap()
                .within(candidate.observation.reference_fit_m)
        );
        assert!(
            candidate
                .observation
                .candidate_fit_m
                .within(candidate.observation.reference_fit_m)
        );
        let angles = points.windows(3).map(|w| {
            signed_turn(sub(w[1], w[0]), sub(w[2], w[1]))
                .abs()
                .to_degrees()
        });
        assert!(angles.clone().all(|a| a <= 5.0));
        assert!(angles.clone().any(|a| a > 2.0));
    }

    #[test]
    fn a_half_turn_or_insufficient_length_has_no_feasible_chord_allocation() {
        let mut budget = SearchBudget {
            partitions: Units(100),
            sampling: Units(32_000_000),
            fit: Units(0),
        };
        let source = [[0.; 3], [0.4, 0., 0.3]];
        for turn in [std::f64::consts::PI, 75.0_f64.to_radians()] {
            assert!(
                Headings::new(&source, 0., turn, 1.8_f64.to_radians(), &mut budget)
                    .unwrap()
                    .is_none()
            );
        }
        budget.sampling = Units(1);
        assert!(Headings::new(&source, 0., 0.5, 1.8_f64.to_radians(), &mut budget).is_err());
    }
}
