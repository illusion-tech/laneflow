//! 所有短边候选共用一次稠密来源基准与同一份资格预算。
use super::*;
use crate::ModelFault;
use crate::output::source_shape::{self, Deviation, MAX_ANCHOR_M, MAX_DEVIATION_M};

mod endpoint;
pub(super) use endpoint::BranchRetry;
pub(in crate::output) use endpoint::EndpointRetry;

#[cfg(test)]
thread_local! {
    static REVIEWS: std::cell::RefCell<Option<ReviewEvents>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(in crate::output) struct ReviewEvents {
    pub(in crate::output) independent: Vec<[Vec3; 2]>,
    pub(in crate::output) shape: usize,
}

#[cfg(test)]
pub(in crate::output) fn observe_reviews<T>(run: impl FnOnce() -> T) -> (T, ReviewEvents) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REVIEWS.with(|reviews| *reviews.borrow_mut() = None);
        }
    }
    REVIEWS.with(|reviews| {
        assert!(
            reviews
                .borrow_mut()
                .replace(ReviewEvents::default())
                .is_none()
        );
    });
    let _reset = Reset;
    let result = run();
    let reviews = REVIEWS.with(|reviews| reviews.borrow_mut().take().unwrap());
    (result, reviews)
}

fn review_stopped() -> Error {
    ModelFault::ReviewBudgetSourceFit.because("review_budget_stopped: source fit")
}

struct Checked {
    p: Proposal,
    authored: Vec<Vec3>,
    canonical: Vec<Vec3>,
    same: quality::Fit,
    authored_fit: Option<quality::Fit>,
    heading_chain: bool,
}

pub(super) struct Review<'a> {
    source: &'a [Vec3],
    reference: &'a [Control],
    lengths: [f64; 2],
    knots: Vec<usize>,
    source_arc: f64,
    external_lane: bool,
    budget: Units,
    baseline: Option<quality::Fit>,
    deferred: Option<Vec<Checked>>,
    postponed: Vec<Proposal>,
    stopped: Option<Error>,
    remaining: usize,
    #[cfg(test)]
    independent: bool,
}

/// 将已有稠密参考、复核结果和余额一同移入后续资格，无须重建参考或重领名额。
pub(super) struct Balance {
    source: Vec<Vec3>,
    lengths: [f64; 2],
    source_arc: f64,
    knots: Vec<usize>,
    baseline: Option<quality::Fit>,
    deferred: Option<Vec<Checked>>,
    postponed: Vec<Proposal>,
    stopped: Option<Error>,
    remaining: usize,
    budget: Units,
    #[cfg(test)]
    independent: bool,
}

impl Balance {
    fn resume<'a>(self, source: &'a [Vec3], reference: &'a [Control]) -> Review<'a> {
        Review {
            source,
            reference,
            lengths: self.lengths,
            source_arc: self.source_arc,
            knots: self.knots,
            external_lane: false,
            budget: self.budget,
            baseline: self.baseline,
            deferred: self.deferred,
            postponed: self.postponed,
            stopped: self.stopped,
            remaining: self.remaining,
            #[cfg(test)]
            independent: self.independent,
        }
    }
}

pub(super) struct ShapeRetry {
    reference: Vec<Control>,
    balance: Balance,
    sparse: Vec<Proposal>,
    sampling: Units,
    direction: GeometryDirectionProfile,
    clamps: [Option<Vec3>; 2],
}

impl ShapeRetry {
    pub(super) fn new(
        reference: Vec<Control>,
        balance: Balance,
        sparse: Vec<Proposal>,
        sampling: Units,
        direction: GeometryDirectionProfile,
        clamps: [Option<Vec3>; 2],
    ) -> Self {
        Self {
            reference,
            balance,
            sparse,
            sampling,
            direction,
            clamps,
        }
    }

    pub(super) fn complete(mut self, strict: Result<Vec<Candidate>>) -> Result<Vec<Candidate>> {
        let source = std::mem::take(&mut self.balance.source);
        let mut review = self.balance.resume(&source, &self.reference);
        review.supplement(
            strict,
            self.sparse,
            &mut self.sampling,
            self.direction,
            self.clamps,
        )
    }
}

impl<'a> Review<'a> {
    pub(super) fn into_balance(self) -> Balance {
        debug_assert!(!self.external_lane);
        Balance {
            source: self.source.to_vec(),
            lengths: self.lengths,
            source_arc: self.source_arc,
            knots: self.knots,
            baseline: self.baseline,
            deferred: self.deferred,
            postponed: self.postponed,
            stopped: self.stopped,
            remaining: self.remaining,
            budget: self.budget,
            #[cfg(test)]
            independent: self.independent,
        }
    }

    pub(super) fn has_slots(&self) -> bool {
        self.remaining > 0
    }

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
            deferred: None,
            postponed: Vec::new(),
            stopped: None,
            remaining: POOL,
            #[cfg(test)]
            independent: false,
        }
    }

    pub(super) fn retain_shape_rejects(&mut self) {
        assert!(!self.external_lane);
        self.deferred = Some(Vec::new());
    }

    #[cfg(test)]
    pub(super) fn track_independent(&mut self) {
        self.independent = true;
    }

    pub(super) fn select(
        &mut self,
        batches: impl IntoIterator<Item = (Vec<Proposal>, Option<Error>)>,
        compact: bool,
    ) -> Result<Vec<Candidate>> {
        let mut stopped = None;
        let mut postponed = Vec::new();
        for (proposals, stop) in batches {
            stopped = combine_stops(stopped, stop);
            if compact && self.heading_batch_exceeds_reference(&proposals)? {
                if self.deferred.is_some() {
                    postponed.extend(
                        proposals
                            .into_iter()
                            .take(self.remaining.saturating_sub(postponed.len())),
                    );
                }
                continue;
            }
            let mut candidates = Vec::new();
            for p in proposals.into_iter().take(self.remaining) {
                self.remaining -= 1;
                match self.qualify(p) {
                    Ok(Some(c)) => candidates.push(c),
                    Ok(None) => {}
                    Err(error) if compact && !candidates.is_empty() => {
                        stopped = combine_stops(stopped, Some(error));
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
            if !candidates.is_empty() {
                self.stopped = stopped;
                return Ok(candidates);
            }
            if self.remaining == 0 {
                break;
            }
        }
        // 顶点反证已排除严格拟合。等实际进入可选恢复，再用余额审查该批点列。
        self.postponed = postponed;
        stopped.map_or_else(|| Ok(Vec::new()), Err)
    }

    /// 只用原批次严格通过后的余额。备选不进入 500 mm 队列。
    pub(super) fn append_branches(
        &mut self,
        items: &mut Vec<Candidate>,
        emit: impl FnOnce() -> (Vec<Proposal>, Option<Error>),
    ) {
        if items.is_empty() || !self.has_slots() {
            return;
        }
        self.deferred = None;
        let (extra, mut stop) = emit();
        for p in extra.into_iter().take(self.remaining) {
            self.remaining -= 1;
            match self.qualify(p) {
                Ok(Some(c)) => items.push(c),
                Ok(None) => {}
                Err(error) => {
                    stop = combine_stops(stop, Some(error));
                    break;
                }
            }
        }
        if let Some(error) = stop {
            for item in items {
                item.observation.shape_budget_stop = Some(error.to_string());
            }
        }
    }

    /// 只在等角弦链将耗尽剩余名额、且每项都有超界规范顶点时推迟整批。
    /// 每个顶点也是稠密资格求值的端点，其最近来源距离是正向拟合的下界。
    fn heading_batch_exceeds_reference(&mut self, proposals: &[Proposal]) -> Result<bool> {
        let Some(reference) = self.baseline else {
            return Ok(false);
        };
        if self.source.len() < 3 || proposals.len() < self.remaining {
            return Ok(false);
        }
        for p in proposals.iter().take(self.remaining) {
            if !matches!(p.method, Some(RecoveryMethod::HeadingChain(_))) {
                return Ok(false);
            }
            let points = line_points(&p.repaired.program).expect("emitted line program");
            let mut outside = false;
            for point in points {
                let vertex = quantize_vec3(point).map(f64::from);
                self.budget
                    .take((self.source.len() - 1) as u64)
                    .ok_or_else(review_stopped)?;
                if self.source.windows(2).all(|w| {
                    distance_to_chord(vertex, w[0], w[1]) > reference.curve_to_source_estimate_m
                }) {
                    outside = true;
                    break;
                }
            }
            if !outside {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn baseline(&mut self) -> Result<quality::Fit> {
        if let Some(fit) = self.baseline {
            return Ok(fit);
        }
        let old = reference_points(self.reference);
        let fit = quality::review_fit(&line_controls(&old), self.source, &mut self.budget)
            .ok_or_else(review_stopped)?;
        self.baseline = Some(fit);
        Ok(fit)
    }

    fn assess(&mut self, p: Proposal) -> Result<Checked> {
        #[cfg(test)]
        if self.independent {
            REVIEWS.with(|reviews| {
                if let Some(reviews) = reviews.borrow_mut().as_mut() {
                    reviews
                        .independent
                        .push([self.source[0], self.source[self.source.len() - 1]]);
                }
            });
        }
        let baseline = self.baseline()?;
        let authored = line_points(&p.repaired.program).expect("emitted line program");
        let canonical = authored
            .iter()
            .copied()
            .map(|p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>();
        let same = quality::review_fit(&line_controls(&canonical), self.source, &mut self.budget)
            .ok_or_else(review_stopped)?;
        let heading_chain = matches!(
            p.method,
            Some(
                RecoveryMethod::HeadingChain(_)
                    | RecoveryMethod::HeadingEndpoint { .. }
                    | RecoveryMethod::BalancedTurn(_)
                    | RecoveryMethod::SourceTurn(_)
                    | RecoveryMethod::SharedTurn(_)
                    | RecoveryMethod::PairedTurn(_)
                    | RecoveryMethod::MetricChords(_)
                    | RecoveryMethod::RankedTurn(_)
                    | RecoveryMethod::InternalAllocation(_)
                    | RecoveryMethod::EndCompensation(_)
            )
        );
        let authored_fit = if same.within(baseline) && (self.external_lane || heading_chain) {
            let fit = quality::review_fit(&line_controls(&authored), self.source, &mut self.budget)
                .ok_or_else(review_stopped)?;
            Some(fit)
        } else {
            None
        };
        Ok(Checked {
            p,
            authored,
            canonical,
            same,
            authored_fit,
            heading_chain,
        })
    }

    fn qualify(&mut self, p: Proposal) -> Result<Option<Candidate>> {
        let checked = self.assess(p)?;
        let baseline = self.baseline.expect("assessed reference");
        if !checked.same.within(baseline)
            || checked
                .authored_fit
                .is_some_and(|fit| !fit.within(baseline))
        {
            if let Some(queue) = &mut self.deferred {
                queue.push(checked);
            }
            return Ok(None);
        }
        self.complete(checked, None).map(Some)
    }

    fn complete(&mut self, checked: Checked, deviation: Option<Deviation>) -> Result<Candidate> {
        let Checked {
            p,
            authored,
            canonical,
            same,
            authored_fit,
            heading_chain,
        } = checked;
        let absolute = quality::polyline_fit(&canonical, self.source, &mut self.budget)
            .ok_or_else(review_stopped)?;
        let new_length = if heading_chain {
            let length = authored.windows(2).map(|w| norm(sub(w[1], w[0]))).sum();
            [length; 2]
        } else {
            length_estimates(&p.controls)
        };
        let observation = GeometryObservation {
            strict_branch: false,
            arrival_knot_edits: Vec::new(),
            handle_factors: (!heading_chain).then_some(p.factors),
            method: p.method,
            external_budget_stop: None,
            source_deviation: deviation.map(Box::new),
            shape_budget_stop: None,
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
            reference_fit_m: self.baseline.expect("qualified reference"),
            authored_fit_m: authored_fit,
            candidate_fit_m: same,
            absolute_fit_m: absolute,
            canonical_arc_m: p.repaired.quantized_arc_meters,
        };
        Ok(Candidate {
            repaired: p.repaired,
            observation,
        })
    }

    /// 原搜索和资格结束后才可扣款。先用已有资格名额与距离结果补齐未执行的检查。
    /// 仍无合格项时，才为稀疏筛掉的已发射弦链动用剩余资格与原距离额度。
    pub(super) fn supplement(
        &mut self,
        strict: Result<Vec<Candidate>>,
        mut sparse: Vec<Proposal>,
        sampling: &mut Units,
        direction: GeometryDirectionProfile,
        clamps: [Option<Vec3>; 2],
    ) -> Result<Vec<Candidate>> {
        let mut stopped = match strict {
            Ok(items) if !items.is_empty() => return Ok(items),
            Ok(_) => self.stopped.take(),
            Err(error) => Some(error),
        };
        for proposal in std::mem::take(&mut self.postponed)
            .into_iter()
            .take(self.remaining)
        {
            self.remaining -= 1;
            if let Err(error) = self.qualify(proposal) {
                stopped = Some(error);
                break;
            }
        }
        let mut added = Vec::new();
        for item in self.deferred.take().expect("explicit shape recovery") {
            match self.qualify_shape(item, sampling, direction, clamps) {
                Ok(Some(candidate)) => added.push(candidate),
                Ok(None) => {}
                Err(error) => {
                    stopped = combine_stops(stopped, Some(error));
                    sparse.clear();
                    break;
                }
            }
        }
        if added.is_empty() && !sparse.is_empty() {
            let slots_exhausted = || {
                ModelFault::ReviewBudgetCandidateSlots
                    .because("review_budget_stopped: internal candidate slots")
            };
            if self.remaining == 0 {
                return Err(combine_stops(stopped, Some(slots_exhausted())).unwrap());
            }
            let mut pool = ProposalPool::default();
            for p in sparse {
                // 点列、规范键、与已见键的逐点比较，以及最多八项的排序。
                let work = (2 + pool.seen.len()) * (1 + p.controls.len()) + POOL * POOL;
                if let Err(error) = sampling.sample(work as u64) {
                    stopped = combine_stops(stopped, Some(error));
                    break;
                }
                pool.insert(p, self.lengths[0]);
            }
            let more = pool.seen.len() > self.remaining;
            for p in pool.programs.into_iter().take(self.remaining) {
                self.remaining -= 1;
                // 即使碰巧通过原稠密拟合，也始终标记显式恢复并检查连续偏差。
                match self
                    .assess(p)
                    .and_then(|item| self.qualify_shape(item, sampling, direction, clamps))
                {
                    Ok(Some(candidate)) => added.push(candidate),
                    Ok(None) => {}
                    Err(error) => {
                        stopped = combine_stops(stopped, Some(error));
                        break;
                    }
                }
            }
            if more && self.remaining == 0 {
                stopped = combine_stops(stopped, Some(slots_exhausted()));
            }
        }
        if added.is_empty() {
            return stopped.map_or_else(|| Ok(Vec::new()), Err);
        }
        added.sort_by(|a, b| a.0.total_cmp(&b.0));
        let stop = stopped.map(|e| e.to_string());
        let mut selected = Vec::with_capacity(added.len());
        for (_, mut candidate) in added {
            candidate.observation.shape_budget_stop.clone_from(&stop);
            selected.push(candidate);
        }
        Ok(selected)
    }

    fn qualify_shape(
        &mut self,
        mut item: Checked,
        sampling: &mut Units,
        direction: GeometryDirectionProfile,
        clamps: [Option<Vec3>; 2],
    ) -> Result<Option<(f64, Candidate)>> {
        #[cfg(test)]
        REVIEWS.with(|reviews| {
            if let Some(reviews) = reviews.borrow_mut().as_mut() {
                reviews.shape += 1;
            }
        });
        let pts = &item.authored;
        if pts.first() != self.source.first() || pts.last() != self.source.last() {
            return Ok(None);
        }
        // 规范弦长、转角和钳制已由发射器验证。旧严格提案也须满足
        // 所选档位的送编转角和两端方向。
        sampling.sample(pts.len() as u64 + 2)?;
        let ends = [
            sub(pts[1], pts[0]),
            sub(pts[pts.len() - 1], pts[pts.len() - 2]),
        ];
        if !pts
            .windows(3)
            .all(|w| re::accepts_line_join(direction, sub(w[1], w[0]), sub(w[2], w[1])))
            || !ends.into_iter().zip(clamps).all(|(d, c)| {
                c.is_none_or(|c| {
                    unit(d).is_some_and(|d| angle_rad(d, c).to_degrees() <= END_CLAMP_DEGREES)
                })
            })
        {
            return Ok(None);
        }
        // 每次连续证明建两份站位表，再归并折点。测长加点对求距至多
        // 2(n+m) 次。采样另含建表、归一化和每个区间两次插值与方向判断。
        let work = (pts.len() + self.source.len()) as u64;
        let mut prove = |points: &[Vec3]| -> Result<Option<Deviation>> {
            sampling.sample(8 * work)?;
            self.budget.take(2 * work).ok_or_else(review_stopped)?;
            Ok(source_shape::measure(self.source, points, &[])
                .ok()
                .filter(|d| d.upper_m <= MAX_DEVIATION_M && d.anchor_upper_m <= MAX_ANCHOR_M))
        };
        let Some(authored) = prove(pts)? else {
            return Ok(None);
        };
        let Some(canonical) = prove(&item.canonical)? else {
            return Ok(None);
        };
        if item.authored_fit.is_none() {
            item.authored_fit = Some(
                quality::review_fit(&line_controls(pts), self.source, &mut self.budget)
                    .ok_or_else(review_stopped)?,
            );
        }
        sampling.sample(if item.heading_chain {
            pts.len() as u64
        } else {
            4096 * item.p.controls.len() as u64
        })?;
        let maximum = canonical.upper_m.max(authored.upper_m);
        Ok(Some((maximum, self.complete(item, Some(authored))?)))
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

    #[test]
    fn postponed_batches_preserve_the_first_candidate_with_one_slot() {
        let source = [[0.; 3], [25., 0., 0.], [50., 0., 0.]];
        let reference = line_controls(&source);
        let spans = repair_spans(&source).unwrap();
        let mut review = Review::new(&source, &reference, [50.; 2], &spans, false, POOL);
        review.retain_shape_rejects();
        review.assess(proposal(source[1])).unwrap();
        review.remaining = 1;
        let heading = |deviation| {
            let mut item = proposal([25., 0., deviation]);
            item.method = Some(RecoveryMethod::HeadingChain(
                internal_turn::Parameters::test_seed(),
            ));
            item
        };
        let strict = review.select(
            [(vec![heading(0.3)], None), (vec![heading(0.65)], None)],
            true,
        );
        assert!(strict.as_ref().unwrap().is_empty());
        assert!(review.deferred.as_ref().unwrap().is_empty());
        assert_eq!(review.remaining, 1);
        assert_eq!(review.postponed.len(), 1);
        let relaxed = review
            .supplement(
                strict,
                Vec::new(),
                &mut Units(1_000_000),
                GeometryDirectionProfile::Compact5Deg,
                [None; 2],
            )
            .unwrap();
        assert_eq!(relaxed.len(), 1);
        assert_eq!(review.remaining, 0);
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

    #[test]
    fn branch_review_needs_an_original_winner_and_never_defers_rejects() {
        let source = [[0.; 3], [50., 0., 0.]];
        let reference = line_controls(&source);
        let spans = repair_spans(&source).unwrap();
        let mut review = Review::new(&source, &reference, [50.; 2], &spans, false, POOL);
        review.retain_shape_rejects();
        let outside = || proposal([25., 0., 0.3]);
        let mut items = review.select([(vec![outside()], None)], true).unwrap();
        assert!(items.is_empty());
        review.append_branches(&mut items, || panic!("no original winner"));
        assert_eq!(review.remaining, POOL - 1);
        assert_eq!(review.deferred.as_ref().unwrap().len(), 1);

        let inside = proposal([25., 0., 0.]);
        let mut items = review.select([(vec![inside], None)], true).unwrap();
        assert_eq!(items.len(), 1);
        review.append_branches(&mut items, || (vec![outside()], None));
        assert_eq!(items.len(), 1);
        assert!(review.deferred.is_none());
        assert_eq!(review.remaining, POOL - 3);
        review.budget = Units(0);
        review.append_branches(&mut items, || (vec![outside()], None));
        assert_eq!(items.len(), 1);
        assert!(
            items[0]
                .observation
                .shape_budget_stop
                .as_ref()
                .unwrap()
                .contains("review_budget_stopped")
        );
        review.remaining = 0;
        review.append_branches(&mut items, || panic!("no slots"));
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

    fn expanded(
        batches: impl IntoIterator<Item = (Vec<Proposal>, Option<Error>)>,
        sampling: u64,
        direction: GeometryDirectionProfile,
    ) -> Result<Vec<Candidate>> {
        let source = [[0.; 3], [50., 0., 0.]];
        let mut reference = line_controls(&source);
        reference[0][1][2] = 0.25;
        reference[0][2][2] = 0.25;
        let spans = repair_spans(&source).unwrap();
        let mut review = Review::new(&source, &reference, [50.; 2], &spans, false, POOL);
        review.retain_shape_rejects();
        let strict = review.select(batches, direction == GeometryDirectionProfile::Compact5Deg);
        review.supplement(
            strict,
            Vec::new(),
            &mut Units(sampling),
            direction,
            [None; 2],
        )
    }

    #[test]
    fn shape_completion_reuses_all_eight_dense_reviews_without_new_slots() {
        let source = [[0.; 3], [50., 0., 0.]];
        let reference = line_controls(&source);
        let spans = repair_spans(&source).unwrap();
        let (pool, reviews) = observe_reviews(|| {
            let mut review = Review::new(&source, &reference, [50.; 2], &spans, false, POOL);
            review.track_independent();
            review.retain_shape_rejects();
            let proposals = (0..POOL)
                .map(|index| proposal([25., 0., 0.28 + 0.025 * index as f64]))
                .collect();
            let strict = review.select([(proposals, None)], true);
            assert!(strict.as_ref().unwrap().is_empty());
            assert_eq!(review.remaining, 0);
            review
                .supplement(
                    strict,
                    Vec::new(),
                    &mut Units(1_000_000),
                    GeometryDirectionProfile::Compact5Deg,
                    [None; 2],
                )
                .unwrap()
        });
        assert_eq!(reviews.independent.len(), POOL);
        assert_eq!(reviews.shape, POOL);
        assert_eq!(pool.len(), POOL);
        assert!(
            pool.iter()
                .all(|c| c.observation.source_deviation.is_some())
        );
    }

    #[test]
    fn strict_winners_skip_shape_recovery() {
        let batches = || {
            [
                (
                    vec![proposal([25., 0., 0.38]), proposal([25., 0., 0.65])],
                    None,
                ),
                (
                    vec![proposal([30., 0., 0.]), proposal([25., 0., 0.33])],
                    None,
                ),
            ]
        };
        let original = qualified_groups(batches()).unwrap();
        assert_eq!(original.len(), 1);
        let candidates =
            expanded(batches(), 100_000, GeometryDirectionProfile::Compact5Deg).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(original[0].observation, candidates[0].observation);
        let report = serde_json::to_value(&candidates[0].observation).unwrap();
        assert!(report.get("sourceDeviation").is_none());
        assert!(report.get("shapeBudgetStop").is_none());
    }

    #[test]
    fn shape_recovery_ranks_deferred_items_when_strict_is_empty() {
        let candidates = expanded(
            [(
                vec![proposal([25., 0., 0.38]), proposal([25., 0., 0.33])],
                None,
            )],
            100_000,
            GeometryDirectionProfile::Compact5Deg,
        )
        .unwrap();
        assert_eq!(candidates.len(), 2);
        for (c, bend) in candidates.iter().zip([0.33, 0.38]) {
            let evidence = &c.observation;
            let bound = evidence.source_deviation.as_ref().unwrap();
            assert!((bend..bend + 1e-7).contains(&bound.upper_m));
            assert_eq!(bound.source_fraction, 0.5);
            assert!(!evidence.candidate_fit_m.within(evidence.reference_fit_m));
            assert!(evidence.authored_fit_m.is_some());
        }
    }

    #[test]
    fn shape_recovery_cannot_borrow_slots_or_restart_sampling() {
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let batches = || {
            let items = (0..POOL)
                .map(|i| proposal([25., 0., 0.3 + i as f64 * 0.01]))
                .collect();
            std::iter::once((items, None))
                .chain(std::iter::once_with(|| panic!("all slots already charged")))
        };
        let first = expanded(batches(), 10_000, direction).unwrap();
        assert_eq!(first.len(), 1);
        assert!(
            first[0]
                .observation
                .shape_budget_stop
                .as_ref()
                .unwrap()
                .contains("sampling")
        );
        assert_eq!(
            expanded(batches(), 0, direction)
                .unwrap_err()
                .model_fault()
                .map(|(fault, _)| fault),
            Some(crate::ModelFault::BudgetSampling)
        );
        let strict = expanded(
            [(
                vec![proposal([25., 0., 0.3]), proposal([25., 0., 0.])],
                None,
            )],
            0,
            direction,
        )
        .unwrap();
        assert_eq!(strict.len(), 1);
        assert!(strict[0].observation.source_deviation.is_none());
    }

    #[test]
    fn shape_recovery_rejects_an_authored_turn_outside_the_selected_profile() {
        let proposals = || [(vec![proposal([25., 0., 0.48])], None)];
        for (direction, expected) in [
            (GeometryDirectionProfile::Balanced2Deg, 0),
            (GeometryDirectionProfile::Compact5Deg, 1),
        ] {
            assert_eq!(
                expanded(proposals(), 10_000, direction).unwrap().len(),
                expected
            );
        }
    }

    #[test]
    fn sparse_rejects_need_an_empty_pool_and_an_unused_review_slot() {
        let direction = GeometryDirectionProfile::Compact5Deg;
        let source = [[0.; 3], [50., 0., 0.]];
        let mut reference = line_controls(&source);
        reference[0][1][2] = 0.25;
        reference[0][2][2] = 0.25;
        let spans = repair_spans(&source).unwrap();
        let run = |original: Vec<Proposal>| {
            let mut unvisited = ProposalPool {
                sparse_rejects: Some(Vec::new()),
                ..ProposalPool::default()
            };
            for _ in 0..2 {
                ReviewPolicy::Balanced.submit(
                    proposal([25., 0., 0.35]),
                    false,
                    &mut unvisited,
                    50.,
                );
            }
            assert!(unvisited.programs.is_empty());
            let mut review = Review::new(&source, &reference, [50.; 2], &spans, false, POOL);
            review.retain_shape_rejects();
            let strict = review.select([(original, None)], true);
            review.supplement(
                strict,
                unvisited.sparse_rejects.unwrap(),
                &mut Units(100_000),
                direction,
                [None; 2],
            )
        };
        let empty = run(Vec::new()).unwrap();
        assert_eq!(empty.len(), 1);
        assert!(empty[0].observation.source_deviation.is_some());
        let strict = run(vec![proposal([25., 0., 0.])]).unwrap();
        assert_eq!(strict.len(), 1);
        assert!(strict[0].observation.source_deviation.is_none());
        let rejected = || proposal([25., 0., 0.95]);
        assert_eq!(
            run(std::iter::repeat_with(rejected).take(7).collect())
                .unwrap()
                .len(),
            1
        );
        let error = run(std::iter::repeat_with(rejected).take(8).collect()).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::ReviewBudgetCandidateSlots),
            "{error}"
        );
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
