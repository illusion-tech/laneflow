use super::*;
use shape::{Layout, Shape};

struct Seed {
    score: f64,
    shape: Shape,
}

struct Grid {
    margins: &'static [f64],
    chords: &'static [f64],
    ends: &'static [Ends],
    offsets: &'static [f64],
    centered_steps: bool,
}

const FULL: Grid = Grid {
    margins: &[0.075, 0.12, 0.24, 0.40, 0.68],
    chords: &[0.10065, 0.1013, 0.1025, 0.108],
    ends: &ENDS,
    offsets: &[0., 0.4, 0.65, 0.85, 1., 1.15],
    centered_steps: false,
};

const BOTH_CHORDS: Grid = Grid {
    margins: &[0.075],
    chords: &[0.1025],
    ends: &[Ends::BothChords],
    offsets: &[0.],
    centered_steps: false,
};

// 保持折角内部的弦长，平移整组弦来调整两侧连接弦。
const FIXED_CHORD: Grid = Grid {
    margins: &[0.24, 0.40],
    chords: &[0.1013],
    ends: &[Ends::Gradual, Ends::Tight, Ends::ReturnToSource],
    offsets: &[0.4, 1.],
    centered_steps: true,
};

// 大转角的弦链整体向外平移约半个倒角深度，平衡顶点内切和两侧外移。
const TIGHT_CHORD: Grid = Grid {
    margins: &[0.14, 0.09, 0.19],
    chords: &[0.10055],
    offsets: &[0.52, 0.48, 0.58],
    ..FIXED_CHORD
};

pub(super) struct Search<'a> {
    limits: Limits,
    grid: &'static Grid,
    budget: &'a mut Budget,
    local: budget::CornerAllowance,
    pool: Vec<search::Shape>,
    deferred: Option<Vec<search::Shape>>,
    evaluations: usize,
    hard_corners: usize,
    arrivals: Vec<f64>,
    reserved: Option<budget::CornerAllowance>,
    checked_arrivals: bool,
    points: Path,
    times: Vec<f64>,
}

impl<'a> Search<'a> {
    pub fn new(
        budget: &'a mut Budget,
        limits: Limits,
        mode: SearchMode<'_>,
        points: usize,
    ) -> Self {
        let mut local = if limits.direction == GeometryDirectionProfile::Compact5Deg {
            budget.compact_allowance(mode.allowance, points)
        } else {
            mode.allowance
        };
        let reserved = (!mode.arrivals.is_empty()).then(|| local.reserve_third());
        Self {
            limits,
            grid: &FULL,
            local,
            arrivals: mode.arrivals,
            reserved,
            checked_arrivals: false,
            budget,
            pool: Vec::new(),
            deferred: mode.shape_recovery.map(|_| Vec::new()),
            evaluations: 0,
            hard_corners: 0,
            points: vec![],
            times: vec![],
        }
    }
    fn check_arrivals(&mut self) {
        if !self.checked_arrivals && self.reserved.is_some() {
            self.checked_arrivals = true;
            // 门槛检查从整边剩余额度扣除，未触发时完整归还旧搜索的局部份额。
            let mut check = self
                .budget
                .outside_corner_search(&self.local, self.reserved.as_ref());
            if !arrival::all_blocked(
                &self.pool,
                &self.arrivals,
                self.limits,
                self.budget,
                &mut check,
            ) && let Some(reserved) = self.reserved.take()
            {
                self.local.restore(reserved);
            }
        }
    }
    fn charge(&mut self, stage: &'static str, cost: [usize; 3]) -> Option<()> {
        if self.reserved.is_some() && !self.checked_arrivals && self.local.near_stop(cost) {
            self.check_arrivals();
        }
        self.local.take(self.budget, stage, cost)
    }
    fn evaluate(&mut self, s: &Shape, ctx: &Context<'_>) -> Option<f64> {
        let n = ctx.source.len();
        let p = s.size;
        // 展开点列、归一站位、两根单调游标和实际规范转角均按访问上界预扣。
        self.charge(
            "source corner assessment",
            [1, 14 * (p + n) + 16, 7 * (p + n) + 8],
        )?;
        self.evaluations += 1;
        s.points(&mut self.points);
        let Some(score) = evaluate::score(
            &self.points,
            &mut self.times,
            ctx.reference,
            ctx.clamps,
            self.limits,
        ) else {
            return Some(f64::INFINITY);
        };
        // 只转交已经展开的点列所有权，不再扫描、复制或减少原搜索的余额。
        // 同误差取最早的一项。未通过原始方向、真实切点与连续偏差复核前不可选用。
        if score.shape_only
            && let Some(deferred) = &mut self.deferred
        {
            let i = deferred.partition_point(|p| p.station_error_m < score.station_m);
            if i < POOL
                && !deferred
                    .get(i)
                    .is_some_and(|p| p.station_error_m == score.station_m)
            {
                let spare = if deferred.len() == POOL {
                    deferred.pop()?.points
                } else {
                    Vec::new()
                };
                let mut params = s.parameters;
                params.evaluation = self.evaluations;
                deferred.insert(
                    i,
                    search::Shape {
                        points: std::mem::replace(&mut self.points, spare),
                        station_error_m: score.station_m,
                        method: RecoveryMethod::ExternalSourceCorners(params),
                    },
                );
            }
        }
        let competitive = score.eligible
            && (self.pool.len() < POOL
                || self
                    .pool
                    .last()
                    .is_some_and(|v| score.station_m < v.station_error_m));
        if competitive && self.reserved.is_some() && !self.local.covers_authored_joins(p) {
            // 逐接缝扣费在 charge 之外；长点列也须先给原搜索恢复额度的机会。
            self.check_arrivals();
        }
        if competitive
            && authored_joins_fit(
                &self.points,
                self.limits.direction,
                self.budget,
                &mut self.local,
            )?
        {
            // 只比较同长点列；另预留复制点列、正式资格交接和最多八项的稳定排序。
            let equal_size = self.pool.iter().filter(|v| v.points.len() == p).count();
            self.charge(
                "source corner deduplication",
                [0, p * (equal_size + 2) + 17, 0],
            )?;
            if !self.pool.iter().any(|v| v.points == self.points) {
                let mut params = s.parameters;
                params.evaluation = self.evaluations;
                let index = self
                    .pool
                    .partition_point(|v| v.station_error_m <= score.station_m);
                if self.pool.len() == POOL {
                    self.pool.pop();
                }
                self.pool.insert(
                    index,
                    search::Shape {
                        points: self.points.clone(),
                        station_error_m: score.station_m,
                        method: RecoveryMethod::ExternalSourceCorners(params),
                    },
                );
            }
        }
        if self.grid.centered_steps {
            // 仅平移时优先减小两侧接缝的违约量，接近站位上限时同时惩罚位置误差。
            let target = GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters();
            Some(
                0.1 * score.objective
                    + 0.3 * score.penalty
                    + (score.station_m - (target - 0.002)).max(0.),
            )
        } else {
            Some(score.objective)
        }
    }

    fn initial(&mut self, ctx: &Context<'_>, seeds: &mut Vec<Seed>) -> Option<()> {
        let n = ctx.source.len();
        for &margin in self.grid.margins {
            let step = self.limits.direction_degrees() - margin;
            // 同一端部策略和角步长的点数、两端弦列对全部弦长和偏移系数通用。
            let mut layouts = Vec::with_capacity(self.grid.ends.len());
            for &ends in self.grid.ends {
                self.charge("source corner count", [1, 12 * n + 400, 8 * n + 200])?;
                let params = Parameters {
                    turn_step_degrees: step,
                    chord_m: 0.,
                    ends,
                    initial_offset_depth_ratio: 0.,
                    evaluation: 0,
                    centered_steps: self.grid.centered_steps,
                    arrival_adjustment: None,
                };
                layouts.push(
                    Layout::new(ctx.source, ctx.clamps, params, self.limits)
                        .filter(|layout| self.budget.corner_points_fit(layout.size)),
                );
            }
            for &chord_m in self.grid.chords {
                for (&ends, layout) in self.grid.ends.iter().zip(&layouts) {
                    let Some(layout) = layout else {
                        continue;
                    };
                    self.hard_corners = layout.hard_corners;
                    let mut template = None;
                    for &offset in self.grid.offsets {
                        let p = layout.size;
                        self.charge(
                            "source corner construction",
                            [1, 10 * n + 7 * p + 16, 6 * n + 4 * p + 8],
                        )?;
                        let params = Parameters {
                            turn_step_degrees: step,
                            chord_m,
                            ends,
                            initial_offset_depth_ratio: offset,
                            evaluation: 0,
                            centered_steps: self.grid.centered_steps,
                            arrival_adjustment: None,
                        };
                        // 各偏移复用同一批局部弦，仅进入三个优化起点时复制形状。
                        let shape =
                            template.get_or_insert_with(|| Shape::new(ctx.source, layout, params));
                        shape.place(ctx.source, ctx.clamps, params);
                        let score = self.evaluate(shape, ctx)?;
                        if score.is_finite()
                            && (seeds.len() < 3 || seeds.last().is_some_and(|v| score < v.score))
                        {
                            let pos = seeds.partition_point(|v| v.score <= score);
                            if seeds.len() == 3 {
                                seeds.pop();
                            }
                            seeds.insert(
                                pos,
                                Seed {
                                    score,
                                    shape: shape.clone(),
                                },
                            );
                        }
                    }
                }
            }
        }
        Some(())
    }
    fn improve(&mut self, seed: &mut Seed, k: usize, shift: f64, ctx: &Context<'_>) -> Option<()> {
        let shape = &mut seed.shape;
        let initial = shape.bends[k].offset;
        let axis = shape.bends[k].axis;
        let mut best = initial;
        for direction in [axis, normal(axis)] {
            for sign in [-1., 1.] {
                self.charge("source corner offset trial", [1, 4, 1])?;
                let trial = add(initial, scale(direction, shift * sign));
                if length(trial) > 0.35 + shape.bends[k].depth {
                    continue;
                }
                shape.bends[k].offset = trial;
                let score = self.evaluate(shape, ctx)?;
                if score + 1e-9 < seed.score {
                    seed.score = score;
                    best = trial;
                }
            }
        }
        shape.bends[k].offset = best;
        if !self.grid.centered_steps && shape.bends[k].depth > 0. {
            let initial = shape.bends[k].scale;
            let mut best = initial;
            for factor in [0.96, 1.04, 0.999, 1.004] {
                self.charge("source corner scale trial", [1, 3, 0])?;
                let trial = initial * factor;
                if !(0.85..=2.5).contains(&trial) {
                    continue;
                }
                shape.bends[k].scale = trial;
                let score = self.evaluate(shape, ctx)?;
                if score + 1e-9 < seed.score {
                    seed.score = score;
                    best = trial;
                }
            }
            shape.bends[k].scale = best;
        }
        Some(())
    }
    fn run(&mut self, ctx: &Context<'_>) -> Option<()> {
        let mut seeds = Vec::with_capacity(3);
        self.initial(ctx, &mut seeds)?;
        if ctx.source.len() > 70 {
            return Some(());
        }
        for mut seed in seeds {
            let count = seed.shape.bends.len();
            for shift in [0.04, 0.02, 0.01, 0.005, 0.0025, 0.0012] {
                for reverse in [false, true] {
                    for i in 0..count {
                        let k = if reverse { count - 1 - i } else { i };
                        self.improve(&mut seed, k, shift, ctx)?;
                    }
                }
            }
        }
        Some(())
    }
    pub fn proposals(
        mut self,
        source: &[Vec3],
        clamps: [Option<Vec3>; 2],
        declared: &[Vec3],
    ) -> Option<(Vec<search::Shape>, Vec<search::Shape>)> {
        let n = source.len();
        self.charge("source corner original geometry", [0, 6 * n + 8, 4 * n + 8])?;
        let reference = evaluate::Reference::new(declared)?;
        let ctx = Context {
            source,
            clamps,
            reference: &reference,
        };
        // 局部预算停止时已保留的程序仍进入独立资格。
        self.run(&ctx);
        if n == 2
            && self.limits.direction == GeometryDirectionProfile::Compact5Deg
            && clamps.iter().all(Option::is_some)
            && self.pool.is_empty()
            && self.budget.stopped.is_none()
        {
            self.grid = &BOTH_CHORDS;
            let deferred = self.deferred.take();
            self.run(&ctx);
            self.deferred = deferred;
        }
        if self.limits.direction == GeometryDirectionProfile::Compact5Deg && (3..=70).contains(&n) {
            // 原池为空，用整边余额重新分配预筛和资格份额。旧消耗与停止诊断都保留。
            for (last, grid) in [(false, &FIXED_CHORD), (true, &TIGHT_CHORD)] {
                if !self.pool.is_empty() || self.budget.stopped.is_some() {
                    break;
                }
                self.grid = grid;
                self.local = if last {
                    let Some(allowance) = self.budget.final_corner_allowance(source) else {
                        break;
                    };
                    allowance
                } else {
                    self.budget.compact_retry_allowance(n, self.hard_corners)
                };
                self.reserved = (!self.arrivals.is_empty()).then(|| self.local.reserve_third());
                self.checked_arrivals = false;
                // 最后一轮只争取原站位上限内的点列。已有可选提案保留原次序。
                let deferred = if last { self.deferred.take() } else { None };
                self.run(&ctx);
                if last {
                    self.deferred = deferred;
                }
            }
        }
        if let Some(mut reserved) = self.reserved.take()
            && arrival::all_blocked(
                &self.pool,
                &self.arrivals,
                self.limits,
                self.budget,
                &mut reserved,
            )
        {
            let mut adjusted = arrival::proposals(
                &self.pool,
                &self.arrivals,
                &ctx,
                self.limits,
                self.budget,
                &mut reserved,
            );
            if !adjusted.is_empty() {
                adjusted.extend(self.pool.into_iter().take(POOL - adjusted.len()));
                self.pool = adjusted;
            }
        }
        Some((self.pool, self.deferred.unwrap_or_default()))
    }
}
