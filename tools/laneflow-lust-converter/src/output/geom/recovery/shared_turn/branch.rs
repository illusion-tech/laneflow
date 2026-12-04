//! 共入口或出口的内边可能需要另一种端弦方向才能保持来源侧序。
//! 等原批次严格通过后才筛查落选点列。是否真能避免额外交会由整机动读回决定。
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(in crate::output::geom::recovery) struct Alternatives {
    enabled: [bool; 2],
    discarded: Vec<Ranked<Parameters>>,
    pub(super) stopped: Option<Stop>,
}

impl Alternatives {
    pub(in crate::output::geom::recovery) fn new(enabled: [bool; 2]) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub(super) fn retain(&mut self, shape: Ranked<Parameters>) {
        // 每来源段至多 3×3×5 个接点配置，每侧至多两条半链。
        // 直接移走本来要丢弃的点列，不复制，也不占用原搜索的任何额度。
        if self.enabled.contains(&true) {
            self.discarded.push(shape);
        }
    }

    pub(in crate::output::geom::recovery) fn is_empty(&self) -> bool {
        self.discarded.is_empty()
    }

    pub(in crate::output::geom::recovery) fn with_sides(mut self, sides: [bool; 2]) -> Self {
        self.enabled = sides;
        self
    }

    fn closest(
        &self,
        end: usize,
        source: &[Vec3],
        seen: &BTreeSet<Vec<[u32; 3]>>,
        budget: &mut Units,
    ) -> Result<Option<&Ranked<Parameters>>> {
        // 每个端弦计取点、规范化、求向和比较。无法看完该端则不提供该项。
        budget.sample(7 * (1 + seen.len() + self.discarded.len()) as u64)?;
        let [a, b] = chord(source, end);
        let target = bearing(sub(b, a));
        let error = |[x, y]: [Vec3; 2]| wrapped(bearing(sub(y, x)) - target).abs();
        let original = seen
            .iter()
            .map(|key| error(chord(key, end).map(|p| p.map(|v| f64::from(f32::from_bits(v))))))
            .fold(f64::INFINITY, f64::min);
        let mut best: Option<(f64, &Ranked<Parameters>)> = None;
        for shape in &self.discarded {
            let points = chord(&shape.points, end).map(|p| quantize_vec3(p).map(f64::from));
            let angle = error(points);
            if angle < original
                && best.is_none_or(|(v, old)| angle < v || (angle == v && shape.score < old.score))
            {
                best = Some((angle, shape));
            }
        }
        Ok(best.map(|(_, shape)| shape))
    }

    pub(in crate::output::geom::recovery) fn emit(
        self,
        points: &[Vec3],
        clamps: [Option<Vec3>; 2],
        old: quality::Fit,
        budget: &mut SearchBudget,
        mut seen: BTreeSet<Vec<[u32; 3]>>,
    ) -> (Vec<Proposal>, Option<Error>) {
        let mut extra = Vec::new();
        if self.is_empty() {
            return (extra, None);
        }
        for (end, enabled) in self.enabled.into_iter().enumerate() {
            if !enabled {
                continue;
            }
            let shape = match self.closest(end, points, &seen, &mut budget.sampling) {
                Ok(Some(shape)) => shape,
                Ok(None) => continue,
                Err(err) => return (extra, Some(err)),
            };
            let work = (seen.len() + 2) * shape.points.len();
            if let Err(err) = budget.sampling.sample(work as u64) {
                return (extra, Some(err));
            }
            let key = shape
                .points
                .iter()
                .map(|&p| quantize_vec3(p).map(f32::to_bits))
                .collect();
            if !seen.insert(key) {
                continue;
            }
            match shape.proposal(points, clamps, old, budget, self.stopped) {
                Ok(Some((proposal, true))) => extra.push(proposal),
                Ok(_) => {}
                Err(err) => return (extra, Some(err)),
            }
        }
        (extra, None)
    }
}

fn chord<T: Copy>(points: &[T], end: usize) -> [T; 2] {
    let i = if end == 0 { 0 } else { points.len() - 2 };
    [points[i], points[i + 1]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_alternative_follows_original_candidates_and_keeps_strict_fits() {
        let source = [
            [1130.85, 0., 1157.42],
            [1130.12, 0., 1155.7],
            [1129.98, 0., 1154.36],
            [1129.84, 0., 1153.03],
            [1129.10, 0., 1151.32],
        ];
        let clamps = [
            Some([-0.4517856020203612, 0., -0.8921265436063989]),
            Some([-0.536432091661486, 0., -0.8439434880581064]),
        ];
        let pool = |end| {
            internal_candidates(
                &source,
                clamps,
                GeometryDirectionProfile::Compact5Deg,
                Some([false, end]),
                || false,
                &mut None,
            )
            .unwrap()
        };
        let original = pool(false);
        let extended = pool(true);
        assert_eq!(original.len(), RANKED);
        assert_eq!(extended.len(), RANKED + 1);
        let canonical = |p| quantize_vec3(p).map(f64::from);
        let tip = canonical(source[4]);
        let peer = sub(canonical([1129.1532, 0., 1151.4066]), tip);
        let side = |c: &Candidate| {
            let points = line_points(&c.repaired.program).unwrap();
            let ray = sub(canonical(points[points.len() - 2]), tip);
            ray[0] * peer[2] - ray[2] * peer[0]
        };
        for (a, b) in original.iter().zip(&extended) {
            assert_eq!(a.observation, b.observation);
            assert_eq!(
                line_points(&a.repaired.program),
                line_points(&b.repaired.program)
            );
            assert!(side(b) > 0.);
        }
        let extra = extended.last().unwrap();
        assert!(side(extra) < 0.);
        let fit = &extra.observation;
        assert!(fit.source_deviation.is_none());
        assert!(fit.candidate_fit_m.within(fit.reference_fit_m));
        assert!(fit.authored_fit_m.unwrap().within(fit.reference_fit_m));
    }

    #[test]
    fn rejected_alternatives_cannot_hide_sampling_or_fit_stops() {
        let points = [[0.; 3], [1., 0., 0.]];
        let branch = |enabled| {
            let mut ends = Alternatives::new([enabled; 2]);
            ends.retain(Ranked {
                points: points.to_vec(),
                score: 1.,
                method: Parameters {
                    source_span: 0,
                    span_fraction: 0.5,
                    normal_shift_ratio: 0.,
                    tangent_offset_degrees: 0.,
                    halves: [Half::Straight; 2],
                    direction: GeometryDirectionProfile::Balanced2Deg,
                    budget_stop: None,
                    deferred_reference_review: false,
                },
            });
            ends
        };
        assert!(branch(false).is_empty());
        let emit = |sampling, fit| {
            let mut budget = SearchBudget {
                partitions: Units(0),
                sampling: Units(sampling),
                fit: Units(fit),
            };
            let old = quality::Fit {
                curve_to_source_estimate_m: 0.1,
                source_to_curve_estimate_m: 0.1,
            };
            branch(true).emit(
                &points,
                [Some([1., 0., 0.]); 2],
                old,
                &mut budget,
                BTreeSet::new(),
            )
        };
        for (sampling, fit, why) in [(0, u64::MAX, "sampling"), (u64::MAX, 0, "source fit")] {
            let (items, stop) = emit(sampling, fit);
            assert!(items.is_empty());
            assert!(stop.unwrap().to_string().contains(why));
        }
        // 首端恰可比较、去重、发射。另一端停止时仍保留先前合格项。
        let (items, stop) = emit(14 + 4 + 7, u64::MAX);
        assert_eq!(items.len(), 1);
        assert!(stop.unwrap().to_string().contains("sampling"));
        let (items, stop) = emit(u64::MAX, u64::MAX);
        assert_eq!(items.len(), 1);
        assert!(stop.is_none());
    }
}
