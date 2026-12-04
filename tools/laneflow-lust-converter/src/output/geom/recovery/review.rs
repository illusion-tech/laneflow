//! 所有短边候选共用一次稠密来源基准与同一份资格预算。
use super::*;

pub(super) struct Review<'a> {
    source: &'a [Vec3],
    reference: &'a [Control],
    lengths: [f64; 2],
    knots: Vec<usize>,
    source_arc: f64,
    external_lane: bool,
    budget: Units,
    baseline: Option<quality::Fit>,
}

impl<'a> Review<'a> {
    pub(super) fn new(
        points: &'a [Vec3],
        reference: &'a [Control],
        old_length: [f64; 2],
        spans: &[Span],
        external_lane: bool,
        count: usize,
    ) -> Self {
        Self {
            source: points,
            reference,
            lengths: old_length,
            external_lane,
            source_arc: points.windows(2).map(|w| norm(sub(w[1], w[0]))).sum(),
            knots: (1..spans.len())
                .filter(|&i| spans[i - 1].arc_handle.is_some() || spans[i].arc_handle.is_some())
                .collect(),
            budget: Units(
                8_448
                    * (points.len() - 1) as u64
                    * (SCAN_STEPS * reference.len()) as u64
                    * (2 + count as u64),
            ),
            baseline: None,
        }
    }

    pub(super) fn select(
        &mut self,
        batches: impl IntoIterator<Item = (Vec<Proposal>, Option<Error>)>,
        compact: bool,
    ) -> Result<Vec<Candidate>> {
        let mut stopped = None;
        let mut remaining = POOL;
        for (proposals, stop) in batches {
            stopped = combine_stops(stopped, stop);
            let mut candidates = Vec::new();
            for p in proposals.into_iter().take(remaining) {
                remaining -= 1;
                match self.qualify(p) {
                    Ok(Some(c)) => candidates.push(c),
                    Ok(None) => {}
                    Err(_) if compact && !candidates.is_empty() => return Ok(candidates),
                    Err(error) => return Err(error),
                }
            }
            if !candidates.is_empty() {
                return Ok(candidates);
            }
            if remaining == 0 {
                break;
            }
        }
        stopped.map_or_else(|| Ok(Vec::new()), Err)
    }

    fn qualify(&mut self, p: Proposal) -> Result<Option<Candidate>> {
        let review_stopped = || Error::SumoModel("review_budget_stopped: source fit".into());
        let baseline = match self.baseline {
            Some(fit) => fit,
            None => {
                let old = reference_points(self.reference);
                let fit = quality::review_fit(&line_controls(&old), self.source, &mut self.budget)
                    .ok_or_else(review_stopped)?;
                self.baseline = Some(fit);
                fit
            }
        };
        let authored = line_points(&p.repaired.program).expect("emitted line program");
        let canonical = authored
            .iter()
            .copied()
            .map(|p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>();
        let same = quality::review_fit(&line_controls(&canonical), self.source, &mut self.budget)
            .ok_or_else(review_stopped)?;
        if !same.within(baseline) {
            return Ok(None);
        }
        let heading_chain = matches!(
            p.method,
            Some(
                RecoveryMethod::HeadingChain(_)
                    | RecoveryMethod::SourceTurn(_)
                    | RecoveryMethod::SharedTurn(_)
                    | RecoveryMethod::MetricChords(_)
                    | RecoveryMethod::RankedTurn(_)
                    | RecoveryMethod::InternalAllocation(_)
                    | RecoveryMethod::EndCompensation(_)
            )
        );
        let authored_fit_m = if self.external_lane || heading_chain {
            let fit = quality::review_fit(&line_controls(&authored), self.source, &mut self.budget)
                .ok_or_else(review_stopped)?;
            if !fit.within(baseline) {
                return Ok(None);
            }
            Some(fit)
        } else {
            None
        };
        let absolute = quality::polyline_fit(&canonical, self.source, &mut self.budget)
            .ok_or_else(review_stopped)?;
        let new_length = if heading_chain {
            let length = authored.windows(2).map(|w| norm(sub(w[1], w[0]))).sum();
            [length; 2]
        } else {
            length_estimates(&p.controls)
        };
        let observation = GeometryObservation {
            handle_factors: (!heading_chain).then_some(p.factors),
            method: p.method,
            external_budget_stop: None,
            retained_reference_knot: p.kept_knot,
            crossed_fillet_knots: self
                .knots
                .iter()
                .copied()
                .filter(|k| Some(*k) != p.kept_knot)
                .collect(),
            source_shape_m: self.source_arc,
            reference_length_estimates_m: self.lengths,
            candidate_length_estimates_m: new_length,
            reference_fit_m: baseline,
            authored_fit_m,
            candidate_fit_m: same,
            absolute_fit_m: absolute,
            canonical_arc_m: p.repaired.quantized_arc_meters,
        };
        Ok(Some(Candidate {
            repaired: p.repaired,
            observation,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_reference_span_limit_tracks_the_original_distance_budget() {
        let mut source = [
            [0., 2., 0.],
            [-0.875, 2., -0.575],
            [-1.75, 2., -1.15],
            [-3., 2., -1.25],
            [-3.68, 2., -0.3],
            [-3.85, 2., 1.7],
        ];
        let clamps = [unit([-0.77, 0., -0.64]), Some([0., 0., 1.])];
        let compact = GeometryDirectionProfile::Compact5Deg;
        assert_eq!(repair_spans(&source).unwrap().len(), 7);
        assert!(candidates(&source, clamps).unwrap().is_empty());
        assert!(
            short_candidates_for_profile(&source, clamps, true, compact)
                .unwrap()
                .is_empty()
        );
        let accepted = candidates_for_profile(&source, clamps, compact).unwrap();
        let item = accepted.first().expect("5 × 7 未超过原距离预算");
        let fit = item.observation.reference_fit_m;
        assert!(item.observation.authored_fit_m.unwrap().within(fit));
        assert!(item.observation.candidate_fit_m.within(fit));

        source[2][2] = -1.21;
        assert_eq!(repair_spans(&source).unwrap().len(), 8);
        assert!(
            candidates_for_profile(&source, clamps, compact)
                .unwrap()
                .is_empty()
        );
    }

    fn proposal(mid: Vec3) -> Proposal {
        let pts = [[0.; 3], mid, [50., 0., 0.]];
        let controls = line_controls(&pts);
        let repaired = attempt_for_profile(
            pts[0],
            controls.iter().map(|c| (c, 0., 1.)),
            [None; 2],
            &mut Units(1_000),
            GeometryDirectionProfile::Compact5Deg,
        )
        .unwrap()
        .expect("emittable compact program");
        Proposal {
            repaired,
            controls,
            method: None,
            kept_knot: None,
            factors: [1.; 2],
            score: [0.; 2],
        }
    }

    fn qualified_groups(
        batches: impl IntoIterator<Item = (Vec<Proposal>, Option<Error>)>,
    ) -> Result<Vec<Candidate>> {
        let source = [[0.; 3], [50., 0., 0.]];
        let mut reference = line_controls(&source);
        reference[0][1][2] = 0.25;
        reference[0][2][2] = 0.25;
        let spans = repair_spans(&source).unwrap();
        Review::new(&source, &reference, [50.; 2], &spans, false, POOL).select(batches, true)
    }

    #[test]
    fn exhausted_review_slots_leave_the_deferred_family_unvisited() {
        let rejected = || proposal([25., 0., 0.95]);
        let later = || (vec![proposal([25., 0., 0.])], None);
        let eight = std::iter::repeat_with(rejected).take(POOL).collect();
        let run = std::iter::once((eight, None))
            .chain(std::iter::once_with(|| panic!("no review slot remains")));
        assert!(qualified_groups(run).unwrap().is_empty());
        let seven = std::iter::repeat_with(rejected).take(POOL - 1).collect();
        let with_space = std::iter::once((seven, None)).chain(std::iter::once_with(later));
        assert_eq!(qualified_groups(with_space).unwrap().len(), 1);
    }

    #[test]
    fn earlier_qualified_programs_keep_their_order_before_deferred_review() {
        let first = [30., 0., 0.];
        let second = [20., 0., 0.];
        let original = vec![proposal(first), proposal(second)];
        let later = std::iter::once_with(|| panic!("an earlier family already qualified"));
        let selected = qualified_groups(std::iter::once((original, None)).chain(later)).unwrap();
        let mids: Vec<_> = selected
            .iter()
            .map(|c| line_points(&c.repaired.program).unwrap()[1])
            .collect();
        assert_eq!(mids, [first, second]);
    }
}
