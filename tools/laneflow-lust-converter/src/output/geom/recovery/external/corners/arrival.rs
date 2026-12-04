//! 真实到达点切开很短的弦时，在原折角两侧固定支撑线之间给切点留出长度。
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output::geom::recovery::external) struct Adjustment {
    source_station_fraction: f64,
    first_knot: u16,
    last_knot: u16,
    chord: u16,
    scale: f64,
    shift_m: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    chord_only: bool,
}

struct Stations(Vec<f64>);

impl Stations {
    fn new(points: &[Vec3]) -> Self {
        let mut arc = 0.;
        let mut stations = Vec::with_capacity(points.len());
        stations.push(arc);
        for pair in points.windows(2) {
            arc += length(sub(pair[1], pair[0]));
            stations.push(arc);
        }
        Self(stations)
    }

    fn position(&self, fraction: f64) -> f64 {
        self.0[self.0.len() - 1] * fraction
    }

    fn chord(&self, position: f64) -> usize {
        self.0
            .partition_point(|&s| s < position)
            .clamp(1, self.0.len() - 1)
            - 1
    }

    fn clearance(&self, fraction: f64) -> f64 {
        let position = self.position(fraction);
        let chord = self.chord(position);
        (position - self.0[chord]).min(self.0[chord + 1] - position)
    }

    fn safe(&self, fraction: f64, limits: Limits) -> bool {
        let gap = self.clearance(fraction);
        gap.abs() < 1e-9 || gap > limits.min_chord_m + 0.0007
    }
}

pub(super) fn all_blocked(
    seeds: &[search::Shape],
    arrivals: &[f64],
    limits: Limits,
    budget: &mut Budget,
    local: &mut budget::CornerAllowance,
) -> bool {
    if seeds.is_empty() || arrivals.is_empty() {
        return false;
    }
    let points = seeds.iter().map(|s| s.points.len()).sum::<usize>();
    let requests = arrivals.len() * seeds.len();
    if local
        .take(
            budget,
            "arrival chord clearance",
            [0, 8 * points + 22 * requests + 20, 3 * points],
        )
        .is_none()
    {
        return false;
    }
    seeds.iter().all(|s| {
        let stations = Stations::new(&s.points);
        // 给 f32 位置取整和毫米站位留余量，原有顶点附近的切点不触发重排。
        let radius = s.points.iter().copied().map(length).fold(0., f64::max);
        let rounding = 4. * radius * f64::from(f32::EPSILON) + 0.001;
        arrivals.iter().any(|&fraction| {
            let gap = stations.clearance(fraction);
            rounding < gap && gap < limits.min_chord_m - rounding
        })
    })
}

struct Neighborhood {
    first: usize,
    last: usize,
    center: Vec3,
    axis: Vec3,
}

impl Neighborhood {
    fn new(points: &[Vec3], stations: &Stations, position: f64, limits: Limits) -> Option<Self> {
        let chord = stations.chord(position);
        let s = &stations.0;
        let nearest = if position - s[chord] < s[chord + 1] - position {
            chord
        } else {
            chord + 1
        };
        if nearest == 0 || nearest + 1 == points.len() {
            return None;
        }
        let (mut first, mut last) = (nearest, nearest);
        while first > 1 && s[first] - s[first - 1] <= 6. * limits.min_chord_m {
            first -= 1;
        }
        while last + 2 < points.len() && s[last + 1] - s[last] <= 6. * limits.min_chord_m {
            last += 1;
        }
        let incoming = normalized(sub(points[first], points[first - 1]));
        let outgoing = normalized(sub(points[last + 1], points[last]));
        let axis = add(incoming, outgoing);
        if length(axis) < 1e-9 {
            return None;
        }
        let span = sub(points[last], points[first]);
        let mut center = scale(add(points[first], points[last]), 0.5);
        let denominator = cross(incoming, outgoing);
        if denominator.abs() > 1e-7 {
            let intersection = add(
                points[first],
                scale(incoming, cross(span, outgoing) / denominator),
            );
            if length(sub(intersection, center)) < 3. * length(span).max(0.3) {
                center = intersection;
            }
        }
        Some(Self {
            first,
            last,
            center,
            axis: normalized(axis),
        })
    }

    fn place(&self, points: &[Vec3], factor: f64, shift: f64, target: Option<usize>) -> Path {
        let mut result = points.to_vec();
        let translation = scale(self.axis, shift);
        if let Some(chord) = target {
            // 将局部弦列在目标弦两侧等量移开，其余内部弦的方向和长度保持原值。
            let extension = scale(sub(points[chord + 1], points[chord]), (factor - 1.) * 0.5);
            let left = sub(translation, extension);
            let right = add(translation, extension);
            for point in &mut result[self.first..=chord] {
                *point = add(*point, left);
            }
            for point in &mut result[chord + 1..=self.last] {
                *point = add(*point, right);
            }
            return result;
        }
        for point in &mut result[self.first..=self.last] {
            *point = add(
                add(self.center, scale(sub(*point, self.center), factor)),
                translation,
            );
        }
        result
    }

    fn align(
        &self,
        points: &[Vec3],
        fraction: f64,
        chord: usize,
        factor: f64,
        chord_only: bool,
    ) -> Option<(Path, Adjustment)> {
        let target = chord_only.then_some(chord);
        let gap = |shift| {
            let stations = Stations::new(&self.place(points, factor, shift, target));
            (stations.0[chord] + stations.0[chord + 1]) * 0.5 - stations.position(fraction)
        };
        // 每步都重算完整程序的弧长，同一来源比例对应的切点随程序变化。
        let initial = gap(0.);
        let slope = (gap(0.01) - initial) / 0.01;
        if !slope.is_finite() || slope.abs() < 0.1 {
            return None;
        }
        let mut shift = -initial / slope;
        if !(-0.4..=0.4).contains(&shift) {
            return None;
        }
        shift -= gap(shift) / slope;
        if !(-0.4..=0.4).contains(&shift) {
            return None;
        }
        Some((
            self.place(points, factor, shift, target),
            Adjustment {
                source_station_fraction: fraction,
                first_knot: u16::try_from(self.first).ok()?,
                last_knot: u16::try_from(self.last).ok()?,
                chord: u16::try_from(chord).ok()?,
                scale: factor,
                shift_m: shift,
                chord_only,
            },
        ))
    }
}

struct Search<'a> {
    arrivals: &'a [f64],
    limits: Limits,
    budget: &'a mut Budget,
    local: &'a mut budget::CornerAllowance,
    retained: Vec<search::Shape>,
    times: Vec<f64>,
}

impl Search<'_> {
    fn adjust(&mut self, seed: &search::Shape, ctx: &Context<'_>, chord_only: bool) -> Option<()> {
        let points = &seed.points;
        let n = points.len();
        let requests = self.arrivals.len();
        if n < 4 {
            return Some(());
        }
        self.local.take(
            self.budget,
            "arrival corner neighborhood",
            [1, 18 * n + 42 * requests + 24, 7 * n + 12],
        )?;
        let stations = Stations::new(points);
        let mut blocked = self
            .arrivals
            .iter()
            .copied()
            .filter(|&u| !stations.safe(u, self.limits));
        let Some(fraction) = blocked.next() else {
            return Some(());
        };
        if blocked.next().is_some() {
            return Some(());
        }
        let position = stations.position(fraction);
        let Some(run) = Neighborhood::new(points, &stations, position, self.limits) else {
            return Some(());
        };
        let current = stations.chord(position);
        let neighbors = [
            Some(current),
            current.checked_sub(1),
            (current + 2 < n).then_some(current + 1),
        ];
        for chord in neighbors
            .into_iter()
            .flatten()
            .filter(|&i| i <= run.last && i + 1 >= run.first)
        {
            if chord_only && (chord < run.first || chord >= run.last) {
                continue;
            }
            let original_length = stations.0[chord + 1] - stations.0[chord];
            for margin in [0.001, 0.004, 0.010] {
                let factor = (2. * (self.limits.min_chord_m + margin) / original_length).max(1.);
                if factor > 4. {
                    continue;
                }
                // 四次构造，三次全弧长测量；成功后才能进入全站位与方向检查。
                self.local.take(
                    self.budget,
                    "arrival chord placement",
                    [1, 28 * n + 32, 9 * n + 20],
                )?;
                if let Some((trial, adjustment)) =
                    run.align(points, fraction, chord, factor, chord_only)
                {
                    let mut method = seed.method;
                    match &mut method {
                        RecoveryMethod::ExternalSourceCorners(p) => {
                            p.arrival_adjustment = Some(adjustment)
                        }
                        RecoveryMethod::ExternalFillet(p) => {
                            p.arrival_adjustment = Some(adjustment)
                        }
                        _ => return Some(()),
                    }
                    self.retain(trial, method, ctx)?;
                }
            }
        }
        Some(())
    }

    fn retain(&mut self, points: Path, method: RecoveryMethod, ctx: &Context<'_>) -> Option<()> {
        let n = points.len();
        self.local.take(
            self.budget,
            "arrival chord screening",
            [1, 5 * n + 19 * self.arrivals.len(), 2 * n],
        )?;
        let stations = Stations::new(&points);
        if !self.arrivals.iter().all(|&u| stations.safe(u, self.limits)) {
            return Some(());
        }
        let size = n + ctx.source.len();
        self.local.take(
            self.budget,
            "arrival corner assessment",
            [1, 14 * size + 16, 7 * size + 8],
        )?;
        let Some(score) = evaluate::score(
            &points,
            &mut self.times,
            ctx.reference,
            ctx.clamps,
            self.limits,
        ) else {
            return Some(());
        };
        if score.eligible
            && authored_joins_fit(&points, self.limits.direction, self.budget, self.local)?
        {
            self.local.take(
                self.budget,
                "arrival corner deduplication",
                [0, n * (self.retained.len() + 2) + 17, 0],
            )?;
            let index = self
                .retained
                .partition_point(|s| s.station_error_m <= score.station_m);
            if index < POOL && !self.retained.iter().any(|s| s.points == points) {
                if self.retained.len() == POOL {
                    self.retained.pop();
                }
                self.retained.insert(
                    index,
                    search::Shape {
                        points,
                        station_error_m: score.station_m,
                        method,
                    },
                );
            }
        }
        Some(())
    }
}

pub(super) fn proposals(
    seeds: &[search::Shape],
    arrivals: &[f64],
    ctx: &Context<'_>,
    limits: Limits,
    budget: &mut Budget,
    local: &mut budget::CornerAllowance,
) -> Vec<search::Shape> {
    let mut search = Search {
        arrivals,
        limits,
        budget,
        local,
        retained: Vec::with_capacity(POOL),
        times: Vec::new(),
    };
    // 整簇伸缩优先；未保留任何程序时，用剩余局部额度尝试只伸长目标弦。
    for chord_only in [false, true] {
        for seed in seeds {
            if search.adjust(seed, ctx, chord_only).is_none() || search.retained.len() == POOL {
                break;
            }
        }
        if !search.retained.is_empty() {
            break;
        }
    }
    search.retained
}
