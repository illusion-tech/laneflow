//! 原有候选为空时，将规范弦的长度、转角和端向偏差纳入支撑线候选的排序。
use super::*;
use crate::ModelFault;
use source_turn::{Frame, bearing, coarse_fit_ratio, wrapped};

mod parameters;
#[cfg(test)]
mod tests;
use parameters::Grid;
pub(super) use parameters::Parameters;

const SHORTLIST: usize = 12;
const PER_GRID: usize = 4;

struct Ranked {
    score: f64,
    points: Vec<Vec3>,
    parameters: Parameters,
    needs_rounding: bool,
}

fn rank(list: &mut Vec<Ranked>, limit: usize, item: Ranked) {
    if !item.score.is_finite() {
        return;
    }
    let index = list.partition_point(|other| other.score < item.score);
    if index < limit
        && list
            .get(index)
            .is_none_or(|other| other.score != item.score)
    {
        if list.len() == limit {
            list.pop();
        }
        list.insert(index, item);
    }
}

struct Turn<'a> {
    source: &'a [Vec3],
    clamps: [Vec3; 2],
    start: f64,
    turn: f64,
    fit: quality::Fit,
}

impl Turn<'_> {
    fn polyline(&self, p: Parameters, sampling: &mut Units) -> Result<Option<Vec<Vec3>>> {
        let sign = self.turn.signum();
        let [a, b] = p
            .turn_relative_end_offsets_degrees
            .map(|v| v.to_radians() * sign);
        let adjusted = wrapped(self.turn + b - a);
        if adjusted * self.turn <= 0. {
            return Ok(None);
        }
        let Some(mut angles) = source_turn::directions(
            self.source,
            self.start + a,
            adjusted,
            p.max_heading_increment_degrees.to_radians(),
            p.source_directions,
        ) else {
            return Ok(None);
        };
        if p.heading_modulation != 0. {
            let start = angles[0];
            let span = angles[angles.len() - 1] - start;
            // 固定两个端向，只在弯内重新分配方向样点；反向的采样序列不作支撑线。
            for heading in &mut angles {
                let fraction = (*heading - start) / span;
                *heading += span
                    * p.heading_modulation
                    * libm::sin((fraction - p.phase_turns) * std::f64::consts::TAU)
                    * libm::sin(fraction * std::f64::consts::PI);
            }
            if angles
                .windows(2)
                .any(|pair| sign * (pair[1] - pair[0]) <= 0.)
            {
                return Ok(None);
            }
        }
        // 每方向的来源投影、七次上包络、展开点列、规范检查和保留集操作。
        sampling.sample(angles.len() as u64 * (self.source.len() as u64 + 115) + 32)?;
        let allowance = self
            .fit
            .curve_to_source_estimate_m
            .max(self.fit.source_to_curve_estimate_m)
            .max(0.001);
        Ok(Frame::new(self.source, &angles, sign)
            .and_then(|frame| frame.polyline(self.source, p.minimum_chord_m, allowance)))
    }

    fn penalty(&self, points: &[Vec3]) -> Option<f64> {
        let mut previous = self.start;
        let mut shortest = f64::INFINITY;
        let mut excess = 0.0_f64;
        for (i, pair) in points.windows(2).enumerate() {
            let a = quantize_vec3(pair[0]);
            let b = quantize_vec3(pair[1]);
            let meters = f64::from(quantized_chord_meters(a, b));
            let heading = bearing(sub(b.map(f64::from), a.map(f64::from)));
            if !meters.is_finite() || !heading.is_finite() {
                return None;
            }
            shortest = shortest.min(meters);
            let limit = if i == 0 { 0.949 } else { 1.949 };
            excess = excess.max(wrapped(heading - previous).abs().to_degrees() - limit);
            previous = heading;
        }
        excess = excess.max(
            wrapped(bearing(self.clamps[1]) - previous)
                .abs()
                .to_degrees()
                - 0.949,
        );
        Some(excess + (0.100001 - shortest).max(0.) * 350.)
    }

    fn screen(
        &self,
        grid: Grid,
        budget: &mut SearchBudget,
        ready: &mut Vec<Ranked>,
    ) -> Result<bool> {
        let mut shortlist = Vec::with_capacity(SHORTLIST);
        let mut best_parameters = None;
        let mut best_score = f64::INFINITY;
        for index in 0..grid.size() {
            budget.partition()?;
            // 先为生成参数、枚举来源方向和相位调整预扣，再建立点列。
            budget
                .sampling
                .sample(3 * self.source.len() as u64 + 2 * u64::from(MAX_PIECES) + 32)?;
            let parameters = grid.parameters(index, best_parameters);
            let Some(points) = self.polyline(parameters, &mut budget.sampling)? else {
                continue;
            };
            let fit = coarse_fit_ratio(&points, self.source, self.fit, &mut budget.fit)?;
            let Some(penalty) = self.penalty(&points) else {
                continue;
            };
            if penalty == 0. {
                rank(
                    ready,
                    PER_GRID,
                    Ranked {
                        score: fit,
                        points: points.clone(),
                        parameters,
                        needs_rounding: false,
                    },
                );
            }
            if penalty < 0.55 && fit < 1.2 {
                rank(
                    &mut shortlist,
                    SHORTLIST,
                    Ranked {
                        score: fit + 0.56 * penalty,
                        points,
                        parameters,
                        needs_rounding: penalty > 0.,
                    },
                );
            }
            let score = fit + 0.55 * penalty;
            if score < best_score {
                best_score = score;
                best_parameters = Some(parameters);
            }
        }

        let mut transitions = metric_chords::TRANSITIONS;
        let mut stopped = false;
        for item in shortlist.into_iter().filter(|item| item.needs_rounding) {
            if stopped {
                break;
            }
            let Some(points) = turn_rounding::metric_path(
                &item.points,
                self.clamps,
                &mut budget.sampling,
                &mut transitions,
                &mut stopped,
            )?
            else {
                continue;
            };
            budget
                .sampling
                .sample(points.len() as u64 + PER_GRID as u64)?;
            let score = coarse_fit_ratio(&points, self.source, self.fit, &mut budget.fit)?;
            let mut parameters = item.parameters;
            parameters.metric_coordinates = true;
            rank(
                ready,
                PER_GRID,
                Ranked {
                    score,
                    points,
                    parameters,
                    needs_rounding: false,
                },
            );
        }
        Ok(stopped)
    }

    fn qualify(
        &self,
        candidate: Ranked,
        reference_arc: f64,
        budget: &mut SearchBudget,
        pool: &mut ProposalPool,
    ) -> Result<()> {
        if candidate.score > 1.12 {
            return Ok(());
        }
        // 包含控制点列、规范键的构造和与最多八个既有程序的比较；发射和拟合另行逐项扣减。
        budget
            .sampling
            .sample((16 + POOL as u64) * candidate.points.len() as u64 + 32)?;
        let controls = line_controls(&candidate.points);
        let Some(repaired) = attempt(
            self.source[0],
            controls.iter().map(|c| (c, 0., 1.)),
            self.clamps.map(Some),
            &mut budget.sampling,
        )?
        else {
            return Ok(());
        };
        let fit = budget.fit(&controls, self.source)?;
        if fit.within(self.fit) {
            pool.insert(
                Proposal {
                    repaired,
                    controls,
                    kept_knot: None,
                    score: fit.score(),
                    factors: [0.; 2],
                    method: Some(RecoveryMethod::RankedTurn(candidate.parameters)),
                },
                reference_arc,
            );
        }
        Ok(())
    }
}

pub(super) fn search(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    fit: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Option<Error> {
    let [Some(entry), Some(exit)] = clamps else {
        return None;
    };
    if source.len() < 3
        || entry[1] != 0.
        || exit[1] != 0.
        || source.iter().any(|p| p[1] != source[0][1])
    {
        return None;
    }
    let start = bearing(entry);
    let turn = Turn {
        source,
        clamps: [entry, exit],
        start,
        turn: wrapped(bearing(exit) - start),
        fit,
    };
    let mut ready = Vec::with_capacity(2 * PER_GRID);
    let mut stop = None;
    let mut transition_limit = false;
    for grid in [Grid::Fixed, Grid::Adaptive] {
        let mut retained = Vec::with_capacity(PER_GRID);
        let result = turn.screen(grid, budget, &mut retained);
        ready.append(&mut retained);
        match result {
            Ok(exhausted) => transition_limit |= exhausted,
            Err(error) => {
                stop = Some(error);
                break;
            }
        }
    }
    // 枚举或局部跃迁限额停止后，所有已保留项仍可使用剩余额度完成资格。
    for candidate in ready {
        if let Err(error) = turn.qualify(candidate, reference_arc, budget, pool) {
            // 一次预扣失败不会消耗余量，较短的后继程序仍可能完成复核。
            stop = Some(error);
        }
    }
    stop.or_else(|| {
        transition_limit.then(|| {
            ModelFault::BudgetRankedTurn.because("budget_stopped: ranked turn metric transitions")
        })
    })
}
