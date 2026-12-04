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

    pub(super) fn qualify(&mut self, p: Proposal) -> Result<Option<Candidate>> {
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
