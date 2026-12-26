//! 路口连续曲率连接的有界候选构造与规范离散。

use laneflow_compiler::{GeometryDirectionProfile, road_editing as re};
use laneflow_static_contract::millimetres_from_si;

use super::{
    QUANTIZED_MIN_SEGMENT_METERS, SAMPLE_MAX_PIECES, SAMPLE_MAX_SAGITTA_METERS, Vec3, add, dot,
    norm, quantize_vec3, quantized_chord_meters, scale, sub, unit,
};

const MAX_ARC_SAMPLES: usize = 8_192;
/// 同时覆盖短端柄、均衡端柄和较长的曲率渐变区，单位为端点弦长。
const HANDLES: &[(f64, f64)] = &[
    (1.0 / 5.0, 2.0 / 5.0),
    (1.0 / 4.0, 9.0 / 32.0),
    (1.0 / 8.0, 9.0 / 64.0),
    (2.0 / 9.0, 8.0 / 27.0),
    (1.0 / 6.0, 1.0 / 3.0),
    (1.0 / 8.0, 1.0 / 8.0),
    (1.0 / 5.0, 3.0 / 10.0),
    (1.0 / 3.0, 4.0 / 9.0),
    (1.0 / 2.0, 2.0 / 3.0),
    (1.0 / 4.0, 1.0 / 4.0),
    (3.0 / 8.0, 3.0 / 4.0),
    (2.0 / 3.0, 1.0),
    // 横移长度有限时，中段接近直线才能把偏角压到最小。
    (1.0 / 10.0, 1.0 / 10.0),
    (1.0 / 16.0, 1.0 / 16.0),
];
const CHORD_TARGETS_METERS: [f64; 6] = [0.15, 0.13, 0.11, 0.18, 0.21, 0.24];

/// 转弯连接最小半径的目标。
pub(crate) const TARGET_RADIUS_METERS: f64 = 6.0;
/// 进出方向相差小于这个角度的机动归为直行。
pub(crate) const STRAIGHT_DEGREES: f64 = 30.0;
/// 沿连接通过时允许的侧向加速度，与 SUMO 限制路口内车速的缺省值相同。
const LATERAL_ACCELERATION: f64 = 5.5;
/// 来回拐的上限。
pub(crate) const WEAVE_LIMIT_DEGREES: f64 = 10.0;
/// 按 [`WEAVE_LIMIT_DEGREES`] 取不到连接的机动放宽到的上限，这时最小半径还须不小于
/// [`TARGET_RADIUS_METERS`]。
pub(crate) const RELAXED_WEAVE_LIMIT_DEGREES: f64 = 20.0;
/// 高速公路出入口的渐变段连同路口内的部分至少应有的长度。
pub(crate) const MOTORWAY_TAPER_METERS: f64 = 80.0;
/// 弯道两端各三个控制点中，中间一个和内侧一个离接点的距离占切线长的比例。内侧一个随转角
/// 的平方减小，使各种转角的最小半径都接近同一切线长的圆弧。
const OUTER_HANDLE: f64 = 0.15;
const INNER_HANDLE: [f64; 2] = [0.75, 0.061];
/// 同一切线长下，两端曲率从零渐变的弯道在转角不超过 150° 时，最小半径不小于圆弧半径的
/// 这个倍数。
const EASED_RADIUS_SHARE: f64 = 0.885;
/// 达不到 [`TARGET_RADIUS_METERS`] 时依次放宽到的最小半径。
const REDUCED_RADII_METERS: [f64; 8] = [5.5, 5.0, 4.5, 4.0, 3.5, 3.0, 2.5, 2.0];
/// 目标大于 [`TARGET_RADIUS_METERS`] 时，降到它之前每一级至少保留上一级的这个比例。
const RADIUS_STEP_SHARE: f64 = 0.75;
/// 转角小于这个值按近似直行处理，大于 160° 时两端切线交不出可用的转角。
const CORNER_TURN_RADIANS: std::ops::RangeInclusive<f64> = 0.17..=2.8;
/// 弯道与接点之间不足这个长度时，弯道直接接到接点，不另留直行段。
const MIN_LEAD_METERS: f64 = 0.5;
/// 按实测求所需切线长时，在目标半径之上留的余量，也是切线长的求解精度。接点落位和坐标
/// 换算的误差都远小于它。
const MEASURED_MARGIN_METERS: f64 = 1e-3;
/// 弯道离散的弦不超过 0.36 m（0.24 m 的目标只分一段时的上限），弯道两端的直行段至少
/// 0.5 m。测量半径时，比这个值长的弦就是直行段。
const STRAIGHT_CHORD_METERS: f64 = 0.4;
/// 测量半径时，直行段按不超过这个长度等分，与弯道离散的首选弦长相同。
const MEASURED_PIECE_METERS: f64 = 0.15;

/// 按 `speed` 通过时，侧向加速度恰好到限值的半径。
fn lateral_radius(speed: f64) -> f64 {
    speed * speed / LATERAL_ACCELERATION
}

fn metres_per_second(millimetres: u32) -> f64 {
    f64::from(millimetres) / 1_000.0
}

/// 一条机动最小半径的目标，和依次尝试的最小半径范围。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RadiusGoal {
    /// 达不到目标时逐级降低，范围内先取该对接点允许的最大值。第一级从目标起，没有上限。
    steps: Vec<[f64; 2]>,
}

impl RadiusGoal {
    /// 转弯的目标。
    pub(crate) fn turn() -> Self {
        Self::at_least(TARGET_RADIUS_METERS)
    }

    /// 直行的目标：按来源限速 `limit` 通过时侧向加速度不超过限值，并且不小于转弯的目标。限速取
    /// 编译器发布的整毫米每秒值，与 [`ConnectionShape::limit_speed`] 相同，达到目标的直行才不降速。
    pub(crate) fn straight(limit: f64) -> Self {
        let speed = millimetres_from_si(limit).map_or(limit, metres_per_second);
        Self::at_least(lateral_radius(speed).max(TARGET_RADIUS_METERS))
    }

    fn at_least(target_m: f64) -> Self {
        let excess = target_m / TARGET_RADIUS_METERS;
        let count = (libm::log(excess) / -libm::log(RADIUS_STEP_SHARE)).ceil();
        let gentle = (1..count as usize)
            .map(|step| target_m * libm::pow(excess, -(step as f64) / count))
            .chain((count > 0.0).then_some(TARGET_RADIUS_METERS));
        let lows: Vec<_> = std::iter::once(target_m)
            .chain(gentle)
            .chain(REDUCED_RADII_METERS)
            .collect();
        let highs = std::iter::once(f64::INFINITY).chain(lows.iter().copied());
        Self {
            steps: lows
                .iter()
                .copied()
                .zip(highs)
                .map(|(low, high)| [low, high])
                .collect(),
        }
    }

    pub(crate) fn metres(&self) -> f64 {
        self.steps[0][0]
    }

    pub(crate) fn steps(&self) -> &[[f64; 2]] {
        &self.steps
    }

    pub(crate) fn is_met(&self, shape: &ConnectionShape) -> bool {
        shape.min_radius_m >= self.metres()
    }
}

/// 外部车道的接续约束。接点处车道是直的，曲率为零。
#[derive(Clone, Copy)]
pub(crate) struct Anchor {
    pub(crate) point: Vec3,
    pub(crate) tangent: Vec3,
}

impl Anchor {
    fn normalized(mut self) -> Option<Self> {
        if !self.point.into_iter().all(f64::is_finite) {
            return None;
        }
        self.tangent = unit(self.tangent)?;
        Some(self)
    }

    fn controls(self, near: f64, far: f64, reverse: bool) -> [Vec3; 3] {
        let tangent = if reverse {
            scale(self.tangent, -1.0)
        } else {
            self.tangent
        };
        [
            self.point,
            add(self.point, scale(tangent, near)),
            add(self.point, scale(tangent, far)),
        ]
    }
}

/// 入口方向与出口方向延长线的交点。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Corner {
    /// 沿入口方向从起点到交点的距离。交点在起点后方时为负。
    pub(crate) before_m: f64,
    /// 沿出口方向从交点到终点的距离。交点在终点前方时为负。
    pub(crate) after_m: f64,
    pub(crate) turn_rad: f64,
}

impl Corner {
    /// 两端方向接近平行、接近掉头或不在同一水平面上时没有转角。
    pub(crate) fn between(start: Anchor, finish: Anchor) -> Option<Self> {
        let (start, finish) = (start.normalized()?, finish.normalized()?);
        let (u, v) = (start.tangent, finish.tangent);
        if u[1] != 0.0 || v[1] != 0.0 || start.point[1] != finish.point[1] {
            return None;
        }
        let turn_rad = libm::acos(dot(u, v).clamp(-1.0, 1.0));
        if !CORNER_TURN_RADIANS.contains(&turn_rad) {
            return None;
        }
        let gap = sub(finish.point, start.point);
        let cross = |a: Vec3, b: Vec3| a[0] * b[2] - a[2] * b[0];
        let det = cross(u, v);
        Some(Self {
            before_m: cross(gap, v) / det,
            after_m: cross(u, gap) / det,
            turn_rad,
        })
    }

    /// 该转角取得给定最小半径所需的切线长，按各种转角都成立的比例估算，不会偏短。
    pub(crate) fn tangent_length(self, radius_m: f64) -> f64 {
        radius_m * libm::tan(self.turn_rad / 2.0) / EASED_RADIUS_SHARE
    }

    /// 该转角的弯道实测取得给定最小半径所需的切线长，两端等长。
    /// [`Self::tangent_length`] 的估算对多数转角偏长，照它定接点会多占原车道；这里按这个
    /// 转角构造弯道来量，求出够用的最短长度。量不到目标时取估算值。
    pub(crate) fn measured_tangent_length(
        self,
        radius_m: f64,
        [start, finish]: [Anchor; 2],
        direction: GeometryDirectionProfile,
    ) -> f64 {
        let estimate = self.tangent_length(radius_m);
        let (Some(start), Some(finish)) = (start.normalized(), finish.normalized()) else {
            return estimate;
        };
        let apex = add(start.point, scale(start.tangent, self.before_m));
        let reaches = |length: f64| {
            let corner = Self {
                before_m: length,
                after_m: length,
                ..self
            };
            let from = Anchor {
                point: add(apex, scale(start.tangent, -length)),
                ..start
            };
            let to = Anchor {
                point: add(apex, scale(finish.tangent, length)),
                ..finish
            };
            let radius = corner.radius_limit();
            let floor = radius_m + MEASURED_MARGIN_METERS;
            turn_at_corner(from, to, corner, radius, direction, floor, &mut |_, _| true).is_some()
        };
        if !reaches(estimate) {
            return estimate;
        }
        // 同一切线长的圆弧半径是弯道最小半径的上限，比它更短的切线长一定不够。
        let (mut short, mut long) = (estimate * EASED_RADIUS_SHARE, estimate);
        while long - short > MEASURED_MARGIN_METERS {
            let middle = (short + long) / 2.0;
            if reaches(middle) {
                long = middle;
            } else {
                short = middle;
            }
        }
        long
    }

    /// 两端切线长允许的最大的最小半径。
    fn radius_limit(self) -> f64 {
        self.before_m.min(self.after_m) * EASED_RADIUS_SHARE / libm::tan(self.turn_rad / 2.0)
    }
}

/// 保留连续曲线，供调用方复核候选的车身扫掠和机动关系。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Curve {
    controls: [Vec3; 6],
}

impl Curve {
    /// 在闭区间 $[0, 1]$ 内取曲线位置。
    pub(crate) fn at(self, t: f64) -> Vec3 {
        evaluate(self.controls, t)
    }

    pub(crate) fn controls(self) -> [Vec3; 6] {
        self.controls
    }

    /// 在等分参数处取点估计形状，用于给候选排序。这些点都在曲线上，长弦也不是直线，不再
    /// 等分。
    fn shape(self, ends: [Vec3; 2]) -> ConnectionShape {
        const PIECES: usize = 48;
        let points: Vec<_> = (0..=PIECES)
            .map(|i| self.at(i as f64 / PIECES as f64))
            .collect();
        ConnectionShape::from_chords(&points, ends, f64::INFINITY)
    }
}

/// 连接中心线的转弯缓急。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ConnectionShape {
    /// 约 1 m 长度内的平均转弯半径的最小值。没有转弯时为无穷大。
    pub(crate) min_radius_m: f64,
    /// 来回拐：从入口车道到出口车道各处转角的绝对值之和，减去两条车道方向之差的绝对值。
    /// 方向之差取两端切向的夹角，在 0 到 π 之间；连接朝一侧转过半圈以上时，多转的部分
    /// 计入来回拐。
    pub(crate) weave_rad: f64,
}

impl ConnectionShape {
    /// 来回拐，单位千分之一度，向上取整。比较来回拐的大小按这个精度，与报告一致，不受计算
    /// 中的舍入影响。
    pub(crate) fn weave_millidegrees(&self) -> u32 {
        (self.weave_rad.to_degrees() * 1_000.0 - 1e-6).ceil() as u32
    }

    /// 来回拐是否在上限以内。`relaxed` 时上限放宽到 [`RELAXED_WEAVE_LIMIT_DEGREES`]，超过通常
    /// 上限的还须达到 [`TARGET_RADIUS_METERS`]。
    pub(crate) fn within_weave_limit(&self, relaxed: bool) -> bool {
        self.weave_rad <= WEAVE_LIMIT_DEGREES.to_radians()
            || relaxed
                && self.weave_rad <= RELAXED_WEAVE_LIMIT_DEGREES.to_radians()
                && self.min_radius_m >= TARGET_RADIUS_METERS
    }

    /// 限速 `limit` 的连接按本形状应取的限速：先取编译器发布的整毫米每秒值，转得最急处的侧向
    /// 加速度超过限值时，再降到不超过它的最大整毫米每秒值。
    pub(crate) fn limit_speed(&self, limit: f64) -> f64 {
        let Some(published) = millimetres_from_si(limit) else {
            return limit;
        };
        // 开方有舍入误差，只用来确定从哪里找起。是否超过限值与直行的目标用同一个算式判断。
        let highest = (LATERAL_ACCELERATION * self.min_radius_m).sqrt() * 1_000.0;
        (0..=published.min(highest.ceil() as u32))
            .rev()
            .map(metres_per_second)
            .find(|&speed| lateral_radius(speed) <= self.min_radius_m)
            .unwrap_or(limit)
    }

    /// `ends` 是两端车道在接点处的方向。首弦和末弦相对它们的转角同样计入。
    ///
    /// 窗口的两端取在弦的中点上。直行段只有一条弦，按整条计时窗口会越过它的大半，弯道
    /// 的转角被摊到几米甚至十几米上；这里把直行段按 [`MEASURED_PIECE_METERS`] 等分后计入，
    /// 窗口不会越过直行段超过一段。发布的点列不变。
    pub(crate) fn measure(points: &[Vec3], ends: [Vec3; 2]) -> Self {
        Self::from_chords(points, ends, STRAIGHT_CHORD_METERS)
    }

    /// 长于 `straight_m` 的弦当作直线等分。
    fn from_chords(points: &[Vec3], [entry, exit]: [Vec3; 2], straight_m: f64) -> Self {
        const WINDOW_METERS: f64 = 1.0;
        let chords = points
            .windows(2)
            .map(|pair| sub(pair[1], pair[0]))
            .filter(|chord| norm(*chord) > 0.0);
        // 各弦中点的里程，和从入口车道累计的有向转角。等分的弦每段各占一项，两端车道
        // 各占一项，里程在接点处。
        let (mut middle, mut heading) = (vec![0.0], vec![0.0]);
        let (mut along, mut turned, mut absolute) = (0.0, 0.0_f64, 0.0);
        let mut from = entry;
        let mut turn_to = |to: Vec3| {
            let cross = from[0] * to[2] - from[2] * to[0];
            let turn = libm::atan2(cross, dot(from, to));
            turned += turn;
            absolute += turn.abs();
            from = to;
            turned
        };
        for chord in chords {
            let length = norm(chord);
            let facing = turn_to(chord);
            let pieces = if length > straight_m {
                (length / MEASURED_PIECE_METERS).ceil()
            } else {
                1.0
            };
            let piece = length / pieces;
            for index in 0..pieces as usize {
                middle.push(along + (index as f64 + 0.5) * piece);
                heading.push(facing);
            }
            along += length;
        }
        middle.push(along);
        heading.push(turn_to(exit));
        let mut min_radius_m = f64::INFINITY;
        let mut far = 0;
        for near in 0..middle.len() {
            while far + 1 < middle.len() && middle[far] - middle[near] < WINDOW_METERS {
                far += 1;
            }
            // 末尾不足一个窗口的部分已含在前一个窗口里。整条不足一个窗口时按全长计。
            if near > 0 && middle[far] - middle[near] < WINDOW_METERS {
                break;
            }
            let turn = (heading[far] - heading[near]).abs();
            if turn > 0.0 {
                min_radius_m = min_radius_m.min((middle[far] - middle[near]) / turn);
            }
        }
        // 半径窗口用累计的转角。两端方向之差是累计转角折回 −π 到 π 之间的值，即两端切向的
        // 夹角；直接用累计值，转过半圈以上的绕行会被算成没有来回拐。不到半圈时两者相同。
        let between = turned - std::f64::consts::TAU * (turned / std::f64::consts::TAU).round();
        Self {
            min_radius_m,
            weave_rad: (absolute - between.abs()).max(0.0),
        }
    }
}

/// 一条连接：各段设计曲线的控制点，以及通过原点列、规范量化点列方向复核的弦链。
#[derive(Clone, Debug)]
pub(crate) struct Connection {
    pub(crate) curves: Vec<[Vec3; 6]>,
    pub(crate) points: Vec<Vec3>,
    pub(crate) shape: ConnectionShape,
}

/// 先沿入口方向直行，再一次转过去，最后沿出口方向直行接入。控制多边形是凸的，
/// 连接不会来回拐。最小半径不小于 `lowest`、不大于 `highest`，取得不了时返回 `None`。
///
/// 有上限的各级按名义半径划分，名义半径保证实测不小于它。没有上限的一级还收入名义上够不到
/// `lowest`、量了几个半径后实测够到的接点，供搜索尽早发现；这一级量不到的接点，名义半径
/// 较小的一级实测仍可能够到。
///
/// 同一对接点在一级内有几个名义半径可试。实测和名义值不一致，取第一个实测达到目标半径的；
/// 都达不到时取实测半径最大的。实测不超过 `exceeding` 或已试得结果的构形不交给 `accepts`，
/// 也不返回。
pub(crate) fn single_turn(
    start: Anchor,
    finish: Anchor,
    goal: &RadiusGoal,
    [lowest, highest]: [f64; 2],
    direction: GeometryDirectionProfile,
    mut exceeding: f64,
    mut accepts: impl FnMut(&Curve, &[Vec3]) -> bool,
) -> Option<Connection> {
    let corner = Corner::between(start, finish)?;
    let (start, finish) = (start.normalized()?, finish.normalized()?);
    // 接点按所需切线长定下时，算得的上限可以因舍入略小于该级半径。
    let limit = corner.radius_limit();
    let nominal = limit >= lowest * (1.0 - 1e-6);
    let mut radii = if nominal && highest.is_finite() {
        // 有上限时只有接点本身取不到上限，才值得试接点允许的最大值。
        vec![if limit < highest { limit } else { lowest }, lowest]
    } else if nominal {
        // 没有上限时，接点已定，半径再大也不多占车道，先试更缓的弯。
        [1.5, 1.25, 1.0]
            .map(|share| (lowest * share).min(limit))
            .to_vec()
    } else if !highest.is_finite() && limit >= lowest * EASED_RADIUS_SHARE {
        // 按实测收入这一级时，量接点允许的最大值，以及下面各级中同一切线长的圆弧还够得到
        // `lowest` 的名义半径。弯道短到两端能留出直行段时，实测可以反而更大。
        let mut radii = vec![limit];
        radii.extend(
            (goal.steps.iter())
                .map(|&[low, _]| low)
                .filter(|&low| low < limit && low >= lowest * EASED_RADIUS_SHARE),
        );
        radii
    } else {
        // 其余接点留给后面各级。
        return None;
    };
    radii.dedup();
    let lowest_measured = if nominal { 0.0 } else { lowest };
    let mut best: Option<Connection> = None;
    for radius in radii {
        let floor = lowest_measured.max(exceeding.next_up());
        let Some(connection) = turn_at_corner(
            start,
            finish,
            corner,
            radius,
            direction,
            floor,
            &mut accepts,
        ) else {
            continue;
        };
        if goal.is_met(&connection.shape) {
            return Some(connection);
        }
        exceeding = connection.shape.min_radius_m;
        best = Some(connection);
    }
    best
}

/// 这对接点上能否构造出实测达到目标半径的转弯，各级半径都试，不核对路面和其他车道。
pub(crate) fn reaches_target(
    start: Anchor,
    finish: Anchor,
    goal: &RadiusGoal,
    direction: GeometryDirectionProfile,
) -> bool {
    goal.steps.iter().any(|&step| {
        single_turn(start, finish, goal, step, direction, 0.0, |_, _| true)
            .is_some_and(|turn| goal.is_met(&turn.shape))
    })
}

/// 按名义半径 `radius` 在转角处构造转弯。实测最小半径小于 `floor` 时不交给 `accepts`。
fn turn_at_corner(
    start: Anchor,
    finish: Anchor,
    corner: Corner,
    radius: f64,
    direction: GeometryDirectionProfile,
    floor: f64,
    accepts: &mut impl FnMut(&Curve, &[Vec3]) -> bool,
) -> Option<Connection> {
    let length = corner.tangent_length(radius);
    let apex = add(start.point, scale(start.tangent, corner.before_m));
    let place = |reach: f64, anchor: Anchor, sign: f64| {
        if reach - length < MIN_LEAD_METERS {
            (reach, anchor)
        } else {
            let point = add(apex, scale(anchor.tangent, sign * length));
            (length, Anchor { point, ..anchor })
        }
    };
    let (before, from) = place(corner.before_m, start, -1.0);
    let (after, to) = place(corner.after_m, finish, 1.0);
    let inner = INNER_HANDLE[0] - INNER_HANDLE[1] * corner.turn_rad * corner.turn_rad;
    let [p0, p1, p2] = from.controls(OUTER_HANDLE * before, inner * before, false);
    let [p5, p4, p3] = to.controls(OUTER_HANDLE * after, inner * after, true);
    let bend = Curve {
        controls: [p0, p1, p2, p3, p4, p5],
    };
    let arc = sample(bend, from, to, direction)?;
    let lead = |from: Vec3, to: Vec3| (from != to).then(|| (straight(from, to), vec![from, to]));
    let pieces: Vec<_> = lead(start.point, from.point)
        .into_iter()
        .chain([(bend, arc)])
        .chain(lead(to.point, finish.point))
        .collect();
    let mut curves = Vec::with_capacity(pieces.len());
    let mut points = Vec::with_capacity(pieces.iter().map(|(_, piece)| piece.len()).sum());
    for (curve, piece) in &pieces {
        curves.push(curve.controls);
        let joined = usize::from(!points.is_empty());
        points.extend_from_slice(&piece[joined..]);
    }
    let shape = ConnectionShape::measure(&points, [start.tangent, finish.tangent]);
    if shape.min_radius_m < floor || !pieces.iter().all(|(curve, piece)| accepts(curve, piece)) {
        return None;
    }
    Some(Connection {
        curves,
        points,
        shape,
    })
}

fn straight(from: Vec3, to: Vec3) -> Curve {
    Curve {
        controls: std::array::from_fn(|i| interpolate(from, to, i as f64 / 5.0)),
    }
}

/// 用一条五次曲线直接连接两端，用于近似直行、横移和取不出转角的机动。估计的来回拐不超过
/// `weave_limit_rad` 的构形按估计的最小半径从大到小尝试，离散后的形状交给 `accepts` 复核。
/// 估计和实测不一致，取第一条实测达到目标半径的；都达不到时取实测半径最大的。有限候选池
/// 为空时，返回值不构成无解证明。
pub(crate) fn single_curve(
    start: Anchor,
    finish: Anchor,
    goal: &RadiusGoal,
    weave_limit_rad: f64,
    direction: GeometryDirectionProfile,
    mut accepts: impl FnMut(&Curve, &[Vec3], &ConnectionShape) -> bool,
) -> std::result::Result<Connection, SingleCurveRejection> {
    let (Some(start), Some(finish)) = (start.normalized(), finish.normalized()) else {
        return Err(SingleCurveRejection::NoCandidate);
    };
    let span = norm(sub(finish.point, start.point));
    if !span.is_finite() || span <= f64::from(QUANTIZED_MIN_SEGMENT_METERS) {
        return Err(SingleCurveRejection::NoCandidate);
    }
    let ends = [start.tangent, finish.tangent];
    let mut candidates: Vec<_> = control_candidates(start, finish, span)
        .map(|curve| (curve.shape(ends), curve))
        .collect();
    candidates.retain(|(shape, _)| shape.weave_rad <= weave_limit_rad);
    if candidates.is_empty() {
        return Err(SingleCurveRejection::Weave);
    }
    // 半径超过 1 km 时与直线没有区别，保留原有次序。
    let gentle = |shape: &ConnectionShape| shape.min_radius_m.min(1_000.0);
    candidates.sort_by(|(a, _), (b, _)| gentle(b).total_cmp(&gentle(a)));
    let mut best: Option<Connection> = None;
    for (_, curve) in candidates {
        let Some(points) = sample(curve, start, finish, direction) else {
            continue;
        };
        let shape = ConnectionShape::measure(&points, ends);
        if !accepts(&curve, &points, &shape) {
            continue;
        }
        let connection = Connection {
            curves: vec![curve.controls],
            points,
            shape,
        };
        if goal.is_met(&shape) {
            return Ok(connection);
        }
        if best
            .as_ref()
            .is_none_or(|kept| shape.min_radius_m > kept.shape.min_radius_m)
        {
            best = Some(connection);
        }
    }
    best.ok_or(SingleCurveRejection::NoCandidate)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SingleCurveRejection {
    /// 全部构形的来回拐都超过上限。
    Weave,
    /// 没有构形通过离散和调用方的核对。
    NoCandidate,
}

fn control_candidates(start: Anchor, finish: Anchor, span: f64) -> impl Iterator<Item = Curve> {
    HANDLES.iter().flat_map(move |&(near, far)| {
        let [p0, p1, p2] = start.controls(span * near, span * far, false);
        HANDLES.iter().map(move |&(near, far)| {
            let [p5, p4, p3] = finish.controls(span * near, span * far, true);
            Curve {
                controls: [p0, p1, p2, p3, p4, p5],
            }
        })
    })
}

fn derivative(controls: [Vec3; 6]) -> [Vec3; 5] {
    std::array::from_fn(|i| scale(sub(controls[i + 1], controls[i]), 5.0))
}

fn evaluate<const N: usize>(mut points: [Vec3; N], t: f64) -> Vec3 {
    for count in (1..N).rev() {
        for i in 0..count {
            points[i] = interpolate(points[i], points[i + 1], t);
        }
    }
    points[0]
}

fn interpolate(a: Vec3, b: Vec3, t: f64) -> Vec3 {
    add(a, scale(sub(b, a), t))
}

fn split(mut points: [Vec3; 6], t: f64) -> ([Vec3; 6], [Vec3; 6]) {
    let mut left = [points[0]; 6];
    let mut right = [points[5]; 6];
    for count in (1..=5).rev() {
        for i in 0..count {
            points[i] = interpolate(points[i], points[i + 1], t);
        }
        left[6 - count] = points[0];
        right[count - 1] = points[count - 1];
    }
    (left, right)
}

fn arc_stations(curve: Curve) -> Option<Vec<f64>> {
    // 速度不超过导函数控制向量的最大范数。按该界分割弧长索引。
    let speed_bound = derivative(curve.controls)
        .into_iter()
        .map(norm)
        .fold(0.0, f64::max);
    let subdivisions = (speed_bound / 0.04).ceil().max(8.0);
    if !subdivisions.is_finite() || subdivisions > MAX_ARC_SAMPLES as f64 {
        return None;
    }
    let n = subdivisions as usize;
    let mut stations = Vec::with_capacity(n + 1);
    let mut previous = curve.controls[0];
    stations.push(0.0);
    let mut total = 0.0;
    for i in 1..=n {
        let next = curve.at(i as f64 / n as f64);
        total += norm(sub(next, previous));
        stations.push(total);
        previous = next;
    }
    (total.is_finite() && total > 0.0).then_some(stations)
}

fn at_station(stations: &[f64], station: f64) -> f64 {
    let upper = stations
        .partition_point(|&s| s < station)
        .min(stations.len() - 1);
    let lower = upper.saturating_sub(1);
    let length = stations[upper] - stations[lower];
    let fraction = if length > 0.0 {
        (station - stations[lower]) / length
    } else {
        0.0
    };
    (lower as f64 + fraction) / (stations.len() - 1) as f64
}

fn sample(
    curve: Curve,
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
) -> Option<Vec<Vec3>> {
    let stations = arc_stations(curve)?;
    let total = *stations.last()?;
    let mut tried = [0; CHORD_TARGETS_METERS.len()];
    for (target_index, target) in CHORD_TARGETS_METERS.into_iter().enumerate() {
        let pieces = (total / target).round().max(1.0);
        if pieces > f64::from(SAMPLE_MAX_PIECES) {
            continue;
        }
        let pieces = pieces as usize;
        if tried[..target_index].contains(&pieces) {
            continue;
        }
        tried[target_index] = pieces;
        if let Some(points) = sample_partition(curve, start, finish, direction, &stations, pieces) {
            return Some(points);
        }
    }
    None
}

fn sample_partition(
    curve: Curve,
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
    stations: &[f64],
    pieces: usize,
) -> Option<Vec<Vec3>> {
    let mut points = Vec::with_capacity(pieces + 1);
    points.push(start.point);
    let mut rest = curve.controls;
    let mut previous = 0.0;
    let mut authored_tangent = start.tangent;
    let mut canonical_tangent = start.tangent;
    let total = *stations.last()?;
    for i in 1..=pieces {
        let t = if i == pieces {
            1.0
        } else {
            at_station(stations, total * i as f64 / pieces as f64)
        };
        if t <= previous || t > 1.0 {
            return None;
        }
        let (section, right) = split(rest, (t - previous) / (1.0 - previous));
        let from = *points.last()?;
        let to = if i == pieces {
            finish.point
        } else {
            // 计算残留的近零坐标经编译器重算后位模式会变，通不过逐位读回，一律取零。
            section[5].map(|value| if value.abs() < 1e-6 { 0.0 } else { value })
        };
        let canonical_from = quantize_vec3(from);
        let canonical_to = quantize_vec3(to);
        let authored_delta = sub(to, from);
        let canonical_delta = sub(canonical_to.map(f64::from), canonical_from.map(f64::from));
        if !section_valid(
            &section,
            canonical_from.map(f64::from),
            canonical_to.map(f64::from),
        ) || quantized_chord_meters(canonical_from, canonical_to) <= QUANTIZED_MIN_SEGMENT_METERS
            || !re::accepts_line_join(direction, authored_tangent, authored_delta)
            || !re::accepts_line_join(direction, canonical_tangent, canonical_delta)
        {
            return None;
        }
        points.push(to);
        rest = right;
        previous = t;
        authored_tangent = authored_delta;
        canonical_tangent = canonical_delta;
    }
    (re::accepts_line_join(direction, authored_tangent, finish.tangent)
        && re::accepts_line_join(direction, canonical_tangent, finish.tangent))
    .then_some(points)
}

fn section_valid(section: &[Vec3; 6], from: Vec3, to: Vec3) -> bool {
    let chord = sub(to, from);
    let chord_squared = dot(chord, chord);
    if !chord_squared.is_finite() || chord_squared == 0.0 {
        return false;
    }
    // 凸包内每个点都在规范弦的邻域中，导函数在弦向上的投影严格为正。
    // 同时控制离散偏差并排除区间内回头、尖点和退化曲线。
    section.iter().all(|&c| {
        let t = (dot(sub(c, from), chord) / chord_squared).clamp(0.0, 1.0);
        norm(sub(c, interpolate(from, to, t))) <= SAMPLE_MAX_SAGITTA_METERS
    }) && section
        .windows(2)
        .all(|w| dot(sub(w[1], w[0]), chord) > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIRECTIONS: [GeometryDirectionProfile; 2] = [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ];

    fn anchor(x: f64, z: f64, degrees: f64) -> Anchor {
        let angle = degrees.to_radians();
        Anchor {
            point: [x, 0.0, z],
            tangent: [libm::cos(angle), 0.0, libm::sin(angle)],
        }
    }

    fn mirrored(anchor: Anchor) -> Anchor {
        let mirror = |[x, y, z]: Vec3| [x, y, -z];
        Anchor {
            point: mirror(anchor.point),
            tangent: mirror(anchor.tangent),
        }
    }

    fn assert_canonical(direction: GeometryDirectionProfile, points: &[Vec3]) {
        let canonical: Vec<_> = points.iter().copied().map(quantize_vec3).collect();
        assert!(
            canonical
                .windows(2)
                .all(|w| quantized_chord_meters(w[0], w[1]) > QUANTIZED_MIN_SEGMENT_METERS)
        );
        assert!(canonical.windows(3).all(|w| {
            let [a, b, c] = [w[0], w[1], w[2]].map(|point| point.map(f64::from));
            re::accepts_line_join(direction, sub(b, a), sub(c, b))
        }));
    }

    #[test]
    fn a_turn_goes_straight_turns_once_and_goes_straight() {
        let start = anchor(4_096.0, 4_096.0, 0.0);
        let finish = anchor(4_108.0, 4_110.0, 90.0);
        for direction in DIRECTIONS {
            let turn = single_turn(
                start,
                finish,
                &RadiusGoal::turn(),
                RadiusGoal::turn().steps()[0],
                direction,
                0.0,
                |_, _| true,
            )
            .expect("a right angle with room for the target radius");
            assert_eq!(turn.curves.len(), 3);
            assert_eq!(turn.points.first(), Some(&start.point));
            assert_eq!(turn.points.last(), Some(&finish.point));
            assert!(turn.curves.windows(2).all(|w| w[0][5] == w[1][0]));
            // 两段直行各自沿车道方向，中段两端各三个控制点与车道共线，曲率从零开始变化。
            let [lead, bend, tail] = [0, 1, 2].map(|i| turn.curves[i]);
            assert!(lead.iter().all(|point| point[2] == start.point[2]));
            assert!(tail.iter().all(|point| point[0] == finish.point[0]));
            assert!(bend[..3].iter().all(|point| point[2] == start.point[2]));
            assert!(
                bend[3..]
                    .iter()
                    .all(|point| (point[0] - finish.point[0]).abs() < 1e-9)
            );
            // 控制多边形各处都向同一侧转，曲线因此不会来回拐。
            let turns: Vec<_> = bend
                .windows(3)
                .map(|w| {
                    let [a, b] = [sub(w[1], w[0]), sub(w[2], w[1])];
                    a[0] * b[2] - a[2] * b[0]
                })
                .collect();
            assert!(turns.iter().all(|&turn| turn > -1e-9) && turns.iter().any(|&turn| turn > 1.0));
            assert!(turn.shape.min_radius_m >= TARGET_RADIUS_METERS);
            assert!(turn.shape.weave_rad < 1e-9);
            assert_canonical(direction, &turn.points);

            let opposite = single_turn(
                mirrored(start),
                mirrored(finish),
                &RadiusGoal::turn(),
                RadiusGoal::turn().steps()[0],
                direction,
                0.0,
                |_, _| true,
            )
            .expect("the mirrored turn");
            assert_eq!(
                opposite.points,
                turn.points
                    .iter()
                    .map(|&[x, y, z]| [x, y, -z])
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn the_target_radius_holds_for_turns_up_to_150_degrees() {
        for degrees in (10..=150).step_by(10) {
            let turn_rad = f64::from(degrees).to_radians();
            let corner = Corner {
                before_m: 0.0,
                after_m: 0.0,
                turn_rad,
            };
            let length = corner.tangent_length(TARGET_RADIUS_METERS);
            let turn = single_turn(
                anchor(-length, 0.0, 0.0),
                anchor(
                    length * libm::cos(turn_rad),
                    length * libm::sin(turn_rad),
                    f64::from(degrees),
                ),
                &RadiusGoal::turn(),
                [TARGET_RADIUS_METERS, f64::INFINITY],
                GeometryDirectionProfile::Compact5Deg,
                0.0,
                |_, _| true,
            )
            .expect("a turn with exactly the required tangent length");
            let radius = turn.shape.min_radius_m;
            assert!(radius >= TARGET_RADIUS_METERS, "{degrees}: {radius}");
        }
    }

    #[test]
    fn a_straight_aims_for_the_radius_its_speed_needs() {
        // 50 km/h 和 130 km/h 分别约需 35 m 和 237 m。从目标逐级降到 6 m，每级不低于上一级的
        // 四分之三，其后与转弯相同。车速低到 6 m 已够用时，目标与转弯相同。
        let turn = RadiusGoal::turn();
        assert_eq!(turn.metres(), TARGET_RADIUS_METERS);
        assert_eq!(turn.steps().len(), 9);
        for (speed, metres) in [(13.89, 35.08), (36.11, 237.08)] {
            let goal = RadiusGoal::straight(speed);
            assert!((goal.metres() - metres).abs() < 0.01, "{speed} {goal:?}");
            let (gentle, reduced) = goal.steps().split_at(goal.steps().len() - 8);
            assert_eq!(gentle[0][1], f64::INFINITY);
            assert_eq!(gentle[gentle.len() - 1][0], TARGET_RADIUS_METERS);
            assert!(goal.steps().windows(2).all(|pair| pair[1][1] == pair[0][0]));
            assert!((gentle[1..].iter()).all(|[low, high]| low < high && low / high > 0.749));
            assert_eq!(reduced, &turn.steps()[1..]);
        }
        assert_eq!(RadiusGoal::straight(5.0), turn);
    }

    #[test]
    fn the_sharpest_turn_limits_the_speed() {
        // 编译器取整后发布的限速，单位毫米每秒。
        let limit = |min_radius_m: f64, speed: f64| {
            let shape = ConnectionShape {
                min_radius_m,
                weave_rad: 0.0,
            };
            millimetres_from_si(shape.limit_speed(speed)).unwrap()
        };
        // 半径 6 m 时侧向加速度到 5.5 m/s² 的车速是 5.7446 m/s，向下取到毫米每秒。
        assert_eq!(limit(6.0, 13.89), 5_744);
        assert_eq!(limit(6.0, 5.0), 5_000);
        assert_eq!(limit(f64::INFINITY, 36.11), 36_110);
        // 来源限速略低于上限、取整后高于上限时，同样向下取。
        assert_eq!(limit(6.0, 5.74455), 5_744);
        // 直行恰好达到按限速定的目标时不降速，差一点就降。来源限速不是整毫米每秒的也一样。
        for (speed, published) in [
            (7.0, 7_000),
            (13.89, 13_890),
            (19.44, 19_440),
            (36.11, 36_110),
            (20.0004, 20_000),
            (20.0006, 20_001),
        ] {
            let target = RadiusGoal::straight(speed).metres();
            assert_eq!(limit(target, speed), published);
            assert_eq!(limit(target.next_down(), speed), published - 1);
        }
    }

    #[test]
    fn a_short_approach_takes_the_largest_radius_it_allows() {
        // 两端各只有 5 m，直角弯最多取得 4.4 m 的半径。
        let start = anchor(0.0, 0.0, 0.0);
        let finish = anchor(5.0, 5.0, 90.0);
        let direction = GeometryDirectionProfile::Compact5Deg;
        let goal = RadiusGoal::turn();
        let found: Vec<_> = (goal.steps().iter())
            .filter_map(|&step| {
                single_turn(start, finish, &goal, step, direction, 0.0, |_, _| true)
            })
            .collect();
        let radius = found[0].shape.min_radius_m;
        assert!((4.4..4.8).contains(&radius), "{radius}");
        assert_eq!(found[0].curves.len(), 1);
        let reduced = found[1].shape.min_radius_m;
        assert!(reduced < radius);
        assert_eq!(found.len(), 5);
    }

    #[test]
    fn a_lateral_shift_needs_length_to_stay_within_the_weave_limit() {
        let limit = 10.0_f64.to_radians();
        let start = anchor(0.0, 0.0, 0.0);
        assert!(Corner::between(start, anchor(80.0, 3.3, 0.0)).is_none());
        for direction in DIRECTIONS {
            let long = single_curve(
                start,
                anchor(80.0, 3.3, 0.0),
                &RadiusGoal::turn(),
                limit,
                direction,
                |_, _, _| true,
            )
            .expect("80 m carries a one-lane shift");
            assert!(long.shape.weave_rad <= limit && long.shape.weave_rad > 0.05);
            assert_canonical(direction, &long.points);
            assert_eq!(
                single_curve(
                    start,
                    anchor(12.0, 3.3, 0.0),
                    &RadiusGoal::turn(),
                    limit,
                    direction,
                    |_, _, _| true
                )
                .err(),
                Some(SingleCurveRejection::Weave)
            );
        }
    }

    #[test]
    fn shape_measures_turn_radius_and_weave() {
        let arc: Vec<Vec3> = (0..=40)
            .map(|i| {
                let angle = f64::from(i) * std::f64::consts::FRAC_PI_2 / 40.0;
                [8.0 * libm::sin(angle), 0.0, 8.0 * (1.0 - libm::cos(angle))]
            })
            .collect();
        let east = [1.0, 0.0, 0.0];
        let shape = ConnectionShape::measure(&arc, [east, [0.0, 0.0, 1.0]]);
        assert!((shape.min_radius_m - 8.0).abs() < 0.01);
        assert!(shape.weave_rad < 1e-9);
        // 向一侧转 45° 再转回来：来回拐是 90°。去掉两端的直行段，转角就全在接点处，
        // 结果不变。
        let zigzag = [[0.0; 3], [5.0, 0.0, 0.0], [8.0, 0.0, 3.0], [13.0, 0.0, 3.0]];
        for points in [&zigzag[..], &zigzag[1..3]] {
            let shape = ConnectionShape::measure(points, [east; 2]);
            assert!((shape.weave_rad.to_degrees() - 90.0).abs() < 1e-9);
        }
        let straight = [[0.0; 3], [0.2, 0.0, 0.0], [9.0, 0.0, 0.0]];
        let line = ConnectionShape::measure(&straight, [east; 2]);
        assert_eq!((line.min_radius_m, line.weave_rad), (f64::INFINITY, 0.0));
    }

    /// 半径 `radius`、从朝东起朝一侧转过 `turn` 的圆弧，整体再转 `facing`，连同两端方向。
    fn arc(radius: f64, turn: f64, facing: f64) -> (Vec<Vec3>, [Vec3; 2]) {
        let rotate = |[x, y, z]: Vec3| {
            let (sin, cos) = (libm::sin(facing), libm::cos(facing));
            [x * cos - z * sin, y, x * sin + z * cos]
        };
        let points = (0..=240)
            .map(|i| {
                let angle = f64::from(i) * turn / 240.0;
                rotate([
                    radius * libm::sin(angle),
                    0.0,
                    radius * (1.0 - libm::cos(angle)),
                ])
            })
            .collect();
        let ends = [[1.0, 0.0, 0.0], [libm::cos(turn), 0.0, libm::sin(turn)]];
        (points, ends.map(rotate))
    }

    #[test]
    fn a_relaxed_weave_still_needs_the_turn_radius() {
        let within = |degrees: f64, min_radius_m, relaxed| {
            let weave_rad = degrees.to_radians();
            let shape = ConnectionShape {
                min_radius_m,
                weave_rad,
            };
            shape.within_weave_limit(relaxed)
        };
        for relaxed in [false, true] {
            assert!(within(10.0, 2.0, relaxed));
            assert!(!within(20.1, 100.0, relaxed));
        }
        assert!(within(20.0, 6.0, true));
        assert!(!within(20.0, 5.99, true));
        assert!(!within(10.1, 100.0, false));
    }

    #[test]
    fn a_loop_past_half_a_turn_counts_as_weave() {
        // 朝一侧绕 270°，两端方向只差 90°：来回拐是 180°。
        let (points, ends) = arc(10.0, 270.0_f64.to_radians(), 0.0);
        let shape = ConnectionShape::measure(&points, ends);
        assert!(
            (shape.weave_rad.to_degrees() - 180.0).abs() < 1e-6,
            "{shape:?}"
        );
        assert!((shape.min_radius_m - 10.0).abs() < 0.01, "{shape:?}");
        // 掉头恰好转半圈，没有来回拐。
        let (points, ends) = arc(10.0, std::f64::consts::PI, 0.0);
        assert!(ConnectionShape::measure(&points, ends).weave_rad < 1e-9);
    }

    #[test]
    fn a_small_turn_across_due_west_has_no_weave() {
        // 朝西偏南 1° 转到朝西偏北 1°，方位跨过 ±180°。
        let (points, ends) = arc(50.0, 2.0_f64.to_radians(), 179.0_f64.to_radians());
        let shape = ConnectionShape::measure(&points, ends);
        assert!(shape.weave_rad < 1e-9, "{shape:?}");
        assert!((shape.min_radius_m - 50.0).abs() < 0.1, "{shape:?}");
    }

    #[test]
    fn a_long_lead_does_not_stretch_the_radius_window() {
        // 半径 3 m、转过 15° 的弯道长约 0.79 m，后接 8 m 的直行段。
        let turn = 15.0_f64.to_radians();
        let mut points: Vec<Vec3> = (0..=5)
            .map(|i| {
                let angle = f64::from(i) * turn / 5.0;
                [3.0 * libm::sin(angle), 0.0, 3.0 * (1.0 - libm::cos(angle))]
            })
            .collect();
        let bend_end = points[points.len() - 1];
        let facing = [libm::cos(turn), 0.0, libm::sin(turn)];
        let ends = [[1.0, 0.0, 0.0], facing];
        let mut pieces = points.clone();
        points.push(add(bend_end, scale(facing, 8.0)));
        pieces.extend((1..=54).map(|i| add(bend_end, scale(facing, 8.0 * f64::from(i) / 54.0))));
        let whole = ConnectionShape::measure(&points, ends);
        let fine = ConnectionShape::measure(&pieces, ends);
        // 直行段只有一条弦时，窗口会伸到它的中点，量得约 18 m。
        assert!(whole.min_radius_m < 4.0, "{whole:?}");
        assert!(
            (whole.min_radius_m - fine.min_radius_m).abs() < 1e-9,
            "{whole:?} {fine:?}"
        );
        assert!((whole.weave_rad - fine.weave_rad).abs() < 1e-9);
    }
}
