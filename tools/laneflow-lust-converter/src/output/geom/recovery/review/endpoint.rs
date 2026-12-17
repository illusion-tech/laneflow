//! 两条分支的等角弦链可能用了几乎相同的端向。只移动一个辅助点，
//! 让靠近钳制边界的端弦向来源方向多转一点。仍须由同件读回验证分支。
use super::*;
use crate::ModelFault;
use source_turn::{bearing, wrapped};
use std::collections::BTreeSet;

// 为规范坐标量化预留 0.05°。这个余量仅用于构造，实际仍核查两份几何。
const RESERVE: f64 = 0.05;
const TARGET: f64 = END_CLAMP_DEGREES - RESERVE;
const MAX_SHIFT_M: f64 = 0.005;

fn within_shift(before: Vec3, after: Vec3) -> bool {
    let [a, b] = [before, after].map(|p| quantize_vec3(p).map(f64::from));
    a != b && norm(sub(a, b)) <= MAX_SHIFT_M && norm(sub(before, after)) <= MAX_SHIFT_M
}

pub(in crate::output::geom::recovery) struct BranchRetry {
    reference: Vec<Control>,
    balance: Balance,
    search: SearchBudget,
    clamps: [Option<Vec3>; 2],
    old: quality::Fit,
    branches: (shared_turn::Alternatives, BTreeSet<Vec<[u32; 3]>>),
}

impl BranchRetry {
    pub(in crate::output::geom::recovery) fn new(
        reference: Vec<Control>,
        balance: Balance,
        search: SearchBudget,
        clamps: [Option<Vec3>; 2],
        old: quality::Fit,
        branches: (shared_turn::Alternatives, BTreeSet<Vec<[u32; 3]>>),
    ) -> Self {
        Self {
            reference,
            balance,
            search,
            clamps,
            old,
            branches,
        }
    }

    pub(in crate::output::geom::recovery) fn append(
        mut self,
        sides: [bool; 2],
        items: &mut Vec<Candidate>,
    ) {
        let source = std::mem::take(&mut self.balance.source);
        let mut review = self.balance.resume(&source, &self.reference);
        let (alternatives, seen) = self.branches;
        let extra = alternatives.with_sides(sides).emit(
            &source,
            self.clamps,
            self.old,
            &mut self.search,
            items,
            seen,
        );
        review.append_branches(items, || extra);
    }
}

pub(in crate::output) struct EndpointRetry {
    reference: Vec<Control>,
    balance: Balance,
    search: SearchBudget,
    clamps: [Option<Vec3>; 2],
}

impl EndpointRetry {
    pub(in crate::output::geom::recovery) fn new(
        reference: Vec<Control>,
        balance: Balance,
        search: SearchBudget,
        clamps: [Option<Vec3>; 2],
    ) -> Self {
        Self {
            reference,
            balance,
            search,
            clamps,
        }
    }

    /// 仅在原池失败后消耗此余额。每个指定端点至多保留一项，旧项不参与重排。
    pub(in crate::output) fn candidates(
        mut self,
        source: &[Vec3],
        clamps: [Option<Vec3>; 2],
        sides: [bool; 2],
        originals: &[Candidate],
    ) -> (Vec<Candidate>, Option<Error>) {
        let b = self.balance;
        let mut out = Vec::new();
        if source != b.source
            || clamps != self.clamps
            || originals
                .iter()
                .any(|c| c.observation.source_deviation.is_none())
        {
            return (
                out,
                Some(
                    ModelFault::HeadingEndpointChanged
                        .because("heading endpoint source or eligibility changed"),
                ),
            );
        }
        let mut review = b.resume(source, &self.reference);
        let mut stop = None;
        'ends: for (side, enabled) in sides.into_iter().enumerate() {
            if !enabled {
                continue;
            }
            for seed in originals {
                if !review.has_slots() {
                    stop = Some(
                        ModelFault::ReviewBudgetCandidateSlots
                            .because("review_budget_stopped: internal candidate slots"),
                    );
                    break 'ends;
                }
                match review.endpoint(seed, &mut self.search, clamps, side) {
                    Ok(Some(candidate)) => {
                        out.push(candidate);
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        stop = Some(error);
                        break 'ends;
                    }
                }
            }
        }
        if let Some(error) = &stop {
            for item in &mut out {
                let reasons = &mut item.observation.shape_budget_stop;
                *reasons = Some(match reasons.take() {
                    Some(previous) => format!("{previous} / {error}"),
                    None => error.to_string(),
                });
            }
        }
        (out, stop)
    }
}

impl Review<'_> {
    fn endpoint(
        &mut self,
        candidate: &Candidate,
        budget: &mut SearchBudget,
        clamps: [Option<Vec3>; 2],
        side: usize,
    ) -> Result<Option<Candidate>> {
        let obs = &candidate.observation;
        let (Some(RecoveryMethod::HeadingChain(seed)), Some(clamp)) = (obs.method, clamps[side])
        else {
            return Ok(None);
        };
        if obs.source_deviation.is_none() {
            return Ok(None);
        }
        let program = &candidate.repaired.program;
        budget
            .sampling
            .sample(8 * (program.segments().len() + 1 + self.source.len()) as u64)?;
        let mut points = line_points(program).expect("qualified line program");
        if points.len() < 4 {
            return Ok(None);
        }
        // 两端均取从端点指向链内的射线，只变动相邻辅助点。另一端弦保持原样。
        let (end, index, source_index, axis) = if side == 0 {
            (points[0], 1, 1, bearing(clamp))
        } else {
            (
                points[points.len() - 1],
                points.len() - 2,
                self.source.len() - 2,
                bearing(scale(clamp, -1.)),
            )
        };
        let ray = sub(points[index], end);
        let source = wrapped(bearing(sub(self.source[source_index], end)) - axis).to_degrees();
        let actual = wrapped(bearing(ray) - axis).to_degrees() * source.signum();
        if source.abs() <= TARGET || !(TARGET - 2. * RESERVE..TARGET).contains(&actual) {
            return Ok(None);
        }
        budget.partition()?;
        budget.sampling.sample(64 * points.len() as u64)?;
        let degrees = source.signum() * TARGET;
        let angle = axis + degrees.to_radians();
        let adjacent = add(
            end,
            scale([libm::cos(angle), 0., libm::sin(angle)], norm(ray)),
        );
        if !within_shift(points[index], adjacent) {
            return Ok(None);
        }
        points[index] = adjacent;
        let controls = line_controls(&points);
        let profile = GeometryDirectionProfile::Compact5Deg;
        let Some(repaired) = attempt_for_profile(
            points[0],
            controls.iter().map(|c| (c, 0., 1.)),
            clamps,
            &mut budget.sampling,
            profile,
        )?
        else {
            return Ok(None);
        };
        self.remaining -= 1;
        let reviewed = self.assess(Proposal {
            repaired,
            method: Some(RecoveryMethod::HeadingEndpoint {
                seed,
                side,
                degrees,
            }),
            controls,
            factors: [1.; 2],
            kept_knot: None,
            score: [0.; 2],
        })?;
        Ok(self
            .qualify_shape(reviewed, &mut budget.sampling, profile, clamps)?
            .map(|(_, mut c)| {
                c.observation
                    .shape_budget_stop
                    .clone_from(&obs.shape_budget_stop);
                c
            }))
    }
}

#[cfg(test)]
mod tests;
