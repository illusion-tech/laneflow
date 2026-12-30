//! 复杂路口拓扑：单四岔信号路口，主路东西 2+2 车道、次路南北 1+1 车道，
//! 含主路保护左转待转区、次路许可左转、冲突区与外围绕行环路。
//!
//! 几何只用 IEEE 精确运算（+−×÷、cubic bezier 求值、cross 积求交），
//! 保证检入制品跨平台逐字节可复现。

use std::collections::{BTreeMap, BTreeSet};

use laneflow_compiler::{ManeuverDirection, SignalAspect};

use crate::Error;
use crate::config::JunctionConfig;

pub const JUNCTION_KEY: &str = "j0";
pub const PARTICIPANT_CLASS_KEY: &str = "motorVehicle";
pub const DOCUMENT_KEY: &str = "complex-junction.document";
pub const GENERATOR_BUILD_ID: &str = "laneflow-junction-generator";
pub(crate) const COMPILER_BUILD_ID: &str = "laneflow-junction-generator-v1";
pub const PROVENANCE: &str = "repository:tools/laneflow-junction-generator";

pub const GROUP_MAIN_THROUGH_RIGHT: &str = "main-through-right";
pub const GROUP_MAIN_LEFT: &str = "main-left";
pub const GROUP_SECONDARY_THROUGH_RIGHT: &str = "secondary-through-right";
pub const GROUP_SECONDARY_LEFT: &str = "secondary-left";
pub const GROUP_MAIN_WAITING_ENTRY: &str = "main-waiting-entry";
/// 信号组编制顺序；phase state 表按此下标。
pub const SIGNAL_GROUPS: [&str; 5] = [
    GROUP_MAIN_THROUGH_RIGHT,
    GROUP_MAIN_LEFT,
    GROUP_SECONDARY_THROUGH_RIGHT,
    GROUP_SECONDARY_LEFT,
    GROUP_MAIN_WAITING_ENTRY,
];
pub const CONTROLLER_KEY: &str = "j0-controller";

pub type Point = [f64; 2];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arm {
    West,
    East,
    North,
    South,
}

impl Arm {
    pub const ALL: [Self; 4] = [Self::West, Self::East, Self::North, Self::South];

    /// 从路口中心指向本外部道路的单位向量。
    const fn delta(self) -> Point {
        match self {
            Self::West => [-1.0, 0.0],
            Self::East => [1.0, 0.0],
            Self::North => [0.0, -1.0],
            Self::South => [0.0, 1.0],
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::West => "w",
            Self::East => "e",
            Self::North => "n",
            Self::South => "s",
        }
    }

    const fn main(self) -> bool {
        matches!(self, Self::West | Self::East)
    }

    /// 右侧通行车道中心到外部道路轴线的横向偏移；主路两车道、次路一车道。
    fn lane_offsets(self, config: &JunctionConfig) -> Vec<f64> {
        let center = config.geometry.center_offset_meters;
        let half = config.geometry.lane_width_meters / 2.0;
        if self.main() {
            vec![center - half, center + half]
        } else {
            vec![center]
        }
    }
}

/// 右侧通行端口：entering 为驶入路口的车道端口，否则为驶出端口。
fn port(arm: Arm, entering: bool, lane_offset: f64, radius: f64) -> Point {
    let [dx, dz] = arm.delta();
    let sign = if entering { -1.0 } else { 1.0 };
    [
        dx * radius - dz * sign * lane_offset,
        dz * radius + dx * sign * lane_offset,
    ]
}

fn road_edge_key(arm: Arm, entering: bool, lane: usize, lane_count: usize) -> String {
    let direction = if entering { "in" } else { "out" };
    if lane_count == 1 {
        format!("{}-{direction}", arm.key())
    } else {
        format!("{}-{direction}-i{lane}", arm.key())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Segment {
    Line { end: Point },
    Bezier { c1: Point, c2: Point, end: Point },
}

#[derive(Clone, Debug)]
pub struct Curve {
    pub start: Point,
    pub segments: Vec<Segment>,
}

/// 90 度圆弧的标准三次 bezier 逼近系数（4/3·tan(22.5°)）；硬编码常量，
/// 不调用三角函数，保证跨平台字节一致。
const CIRCLE_CUBIC_FACTOR: f64 = 0.552_284_749_830_793_6;

impl Curve {
    pub fn line(start: Point, end: Point) -> Self {
        Self {
            start,
            segments: vec![Segment::Line { end }],
        }
    }

    pub fn bezier(start: Point, c1: Point, c2: Point, end: Point) -> Self {
        Self {
            start,
            segments: vec![Segment::Bezier { c1, c2, end }],
        }
    }

    /// 正交转弯：相切直线与四分之一圆弧，避免单个任意控制柄形成斜切街角。
    pub fn orthogonal_turn(start: Point, incoming: Point, end: Point, outgoing: Point) -> Self {
        let delta = [end[0] - start[0], end[1] - start[1]];
        let before = delta[0] * incoming[0] + delta[1] * incoming[1];
        let after = delta[0] * outgoing[0] + delta[1] * outgoing[1];
        let radius = before.min(after);
        let arc_start = [
            start[0] + incoming[0] * (before - radius),
            start[1] + incoming[1] * (before - radius),
        ];
        let arc_end = [
            end[0] - outgoing[0] * (after - radius),
            end[1] - outgoing[1] * (after - radius),
        ];
        let mut segments = Vec::with_capacity(3);
        if before > radius {
            segments.push(Segment::Line { end: arc_start });
        }
        let control = CIRCLE_CUBIC_FACTOR * radius;
        segments.push(Segment::Bezier {
            c1: [
                arc_start[0] + incoming[0] * control,
                arc_start[1] + incoming[1] * control,
            ],
            c2: [
                arc_end[0] - outgoing[0] * control,
                arc_end[1] - outgoing[1] * control,
            ],
            end: arc_end,
        });
        if after > radius {
            segments.push(Segment::Line { end });
        }
        Self { start, segments }
    }

    /// 环路回连曲线：三段 90 度圆弧绕角 + 直线段。起止切向分别对齐
    /// `from` 道路的驶离方向与到达道路的驶入方向，起止点与道路边端口逐位一致，
    /// 保证 LaneEdge 后继焊接。控制腿等长（`CIRCLE_CUBIC_FACTOR·radius`），
    /// 编译器自适应细分在良态控制多边形上不会产生退化弦。
    ///
    /// 同角第二条环路不加大半径（半径加大会与内侧环路在弯角交叉），
    /// 改用 `corner_loop_wide` 的平行偏移方案；本函数只做几何一致的内侧环路。
    pub fn corner_loop(start: Point, from: Arm, end: Point, radius: f64) -> Self {
        let port_start = start;
        let port_end = end;
        let h0 = from.delta();
        // xz 平面（z 指南）里行进方向右侧的单位向量。
        let right = [-h0[1], h0[0]];
        // 车道展开/收窄独立放在直线上；弯道全程保留两个平行车道。
        let start = [
            start[0] + h0[0] * LOOP_TAPER_METERS,
            start[1] + h0[1] * LOOP_TAPER_METERS,
        ];
        let end = [
            end[0] + right[0] * LOOP_TAPER_METERS,
            end[1] + right[1] * LOOP_TAPER_METERS,
        ];
        let along = (start[0] - end[0]) * h0[0] + (start[1] - end[1]) * h0[1];
        let across = (start[0] - end[0]) * right[0] + (start[1] - end[1]) * right[1];
        let r1 = radius;
        let l1 = -across - r1;
        let l2 = along + r1 - 2.0 * radius;
        assert!(l1 > 0.0 && l2 > 0.0, "loop straights must be positive");
        let k1 = CIRCLE_CUBIC_FACTOR * r1;
        let k = CIRCLE_CUBIC_FACTOR * radius;
        let mut segments = Vec::with_capacity(7);
        segments.push(Segment::Line { end: start });
        // 圆弧 1（半径 r1）：h0 右转 90 度到 right。
        let end1 = [
            start[0] + r1 * right[0] + r1 * h0[0],
            start[1] + r1 * right[1] + r1 * h0[1],
        ];
        segments.push(Segment::Bezier {
            c1: [start[0] + k1 * h0[0], start[1] + k1 * h0[1]],
            c2: [end1[0] - k1 * right[0], end1[1] - k1 * right[1]],
            end: end1,
        });
        // 直线 1：沿 right 推进 l1。
        let p2 = [end1[0] + l1 * right[0], end1[1] + l1 * right[1]];
        segments.push(Segment::Line { end: p2 });
        // 圆弧 2：right 右转 90 度到 -h0。
        let end2 = [
            p2[0] - radius * h0[0] + radius * right[0],
            p2[1] - radius * h0[1] + radius * right[1],
        ];
        segments.push(Segment::Bezier {
            c1: [p2[0] + k * right[0], p2[1] + k * right[1]],
            c2: [end2[0] + k * h0[0], end2[1] + k * h0[1]],
            end: end2,
        });
        // 直线 2：沿 -h0 推进 l2。
        let p4 = [end2[0] - l2 * h0[0], end2[1] - l2 * h0[1]];
        segments.push(Segment::Line { end: p4 });
        // 圆弧 3：-h0 右转 90 度到 -right（即到达道路的驶入方向）。
        let end3 = [
            p4[0] - radius * right[0] - radius * h0[0],
            p4[1] - radius * right[1] - radius * h0[1],
        ];
        segments.push(Segment::Bezier {
            c1: [p4[0] - k * h0[0], p4[1] - k * h0[1]],
            c2: [end3[0] + k * right[0], end3[1] + k * right[1]],
            end: end3,
        });
        segments.push(Segment::Line { end: port_end });
        Self {
            start: port_start,
            segments,
        }
    }

    /// 同角第二条环路：把基准环路（`base`）沿三段圆弧的转弯
    /// 中心侧，即 `rot90(tangent)` 方向）平行偏移 `offset`（取一个车道宽）。
    /// 三段圆弧等半径收缩、直线腿横向平移，两轨全段等距不交叉。
    ///
    /// 双向各一车道的外部道路强制 2↔1 汇合/分流的共点端（出发端同点或到达端同点）按
    /// `taper_meters` 长度把偏移量平滑收敛到零（三次 smoothstep，纯四则
    /// 运算保持跨平台字节一致），收敛端精确落在 `exact_end`（调用方给该环
    /// 路自己的车道端口），焊接位置与切向不变。`exact_end` 必须是偏移侧
    /// 端点：到达端共点时取本环出发车道端口，`taper_at_start` 时取本环
    /// 到达车道端口。
    pub fn corner_loop_wide(
        base: &Curve,
        offset: f64,
        taper_meters: f64,
        taper_at_start: bool,
        exact_end: Point,
    ) -> Self {
        // 128 等分：弧弦约 0.20 m——低于 0.5 m 量级满足内部弦向容差，
        // 同时显著高于 0.1 m 的最小弦长下限（256 等分出现过 0.09 m 退化弦）。
        let mut sampled = Vec::new();
        base.sample_into(128, &mut sampled);
        // 直线也采样，才能把渐变曲线写进制品，而不是仅连接渐变两端。
        let mut points = vec![sampled[0]];
        for (index, pair) in sampled.windows(2).enumerate() {
            // 只有首末 45 m 直线需要渐变采样；中间长直线保持两个端点。
            // 路口中心至道路外端距离过大的错误配置也不能在槽位数量检查前按米申请无界点列。
            let divisions = if index == 0 || index + 2 == sampled.len() {
                segment_length(pair[0], pair[1]).floor().max(1.0) as usize
            } else {
                1
            };
            for index in 1..divisions {
                let t = index as f64 / divisions as f64;
                points.push([
                    pair[0][0] + (pair[1][0] - pair[0][0]) * t,
                    pair[0][1] + (pair[1][1] - pair[0][1]) * t,
                ]);
            }
            points.push(pair[1]);
        }
        let mut tangents = with_tangents(&points);
        // 端点切向用曲线一阶导数的精确值替代首末弦近似：焊接方向检查要求
        // 末弦与后继边首弦夹角 ≤ 2°，弦近似在端点处会引入额外 kink。
        let unit = |vector: Point| {
            let length = (vector[0] * vector[0] + vector[1] * vector[1]).sqrt();
            if length > 0.0 {
                [vector[0] / length, vector[1] / length]
            } else {
                [1.0, 0.0]
            }
        };
        let first = &base.segments[0];
        tangents[0].1 = match *first {
            Segment::Line { end } => unit([end[0] - base.start[0], end[1] - base.start[1]]),
            Segment::Bezier { c1, .. } => unit([c1[0] - base.start[0], c1[1] - base.start[1]]),
        };
        let last_index = points.len() - 1;
        let last = base.segments.last().expect("loop curve has segments");
        tangents[last_index].1 = match *last {
            Segment::Line { end } => unit([
                end[0] - points[last_index - 1][0],
                end[1] - points[last_index - 1][1],
            ]),
            Segment::Bezier { c2, end, .. } => unit([end[0] - c2[0], end[1] - c2[1]]),
        };
        let mut lengths = Vec::with_capacity(points.len());
        lengths.push(0.0_f64);
        for pair in points.windows(2) {
            lengths.push(lengths.last().expect("length seed") + segment_length(pair[0], pair[1]));
        }
        let total = *lengths.last().expect("sampled curve has points");
        assert!(
            taper_meters < total * 0.5,
            "loop taper must be shorter than half the loop"
        );
        let mut framed: Vec<Point> = Vec::with_capacity(points.len());
        for index in 0..points.len() {
            let point = points[index];
            let tangent = tangents[index].1;
            let length = lengths[index];
            let remain = total - length;
            let blend = if taper_at_start {
                if length < taper_meters {
                    smoothstep(length / taper_meters)
                } else {
                    1.0
                }
            } else if remain < taper_meters {
                smoothstep(remain / taper_meters)
            } else {
                1.0
            };
            // rot90(tangent)：与 `corner_loop` 的 right 向量同构，指向
            // 转弯中心侧（三段圆弧同向转弯，单一符号全段一致）。
            framed.push([
                point[0] + blend * offset * -tangent[1],
                point[1] + blend * offset * tangent[0],
            ]);
        }
        // 采样切向在端点处只是首末弦近似；偏移侧端点（锥形的另一侧）必须
        // 逐位等于本环自己的车道端口，由调用方给出的 `exact_end` 钉住
        // （锥形端 blend 已为 0，天然等于共点端口）。
        let pinned = if taper_at_start { framed.len() - 1 } else { 0 };
        framed[pinned] = exact_end;
        let mut segments = Vec::with_capacity(framed.len() - 1);
        for pair in framed.windows(2) {
            segments.push(Segment::Line { end: pair[1] });
        }
        Self {
            start: framed[0],
            segments,
        }
    }

    /// 把曲线采样为折线点列（含起点）；bezier 段用 `divisions` 等分参数求值。
    fn sample_into(&self, divisions: usize, points: &mut Vec<Point>) {
        points.push(self.start);
        let mut start = self.start;
        for segment in &self.segments {
            match *segment {
                Segment::Line { end } => {
                    points.push(end);
                    start = end;
                }
                Segment::Bezier { c1, c2, end } => {
                    for i in 1..=divisions {
                        let t = i as f64 / divisions as f64;
                        let u = 1.0 - t;
                        points.push([
                            u * u * u * start[0]
                                + 3.0 * u * u * t * c1[0]
                                + 3.0 * u * t * t * c2[0]
                                + t * t * t * end[0],
                            u * u * u * start[1]
                                + 3.0 * u * u * t * c1[1]
                                + 3.0 * u * t * t * c2[1]
                                + t * t * t * end[1],
                        ]);
                    }
                    start = end;
                }
            }
        }
    }

    /// 冲突几何采样：32 等分，与 urban-generator 模板同纪律。
    pub fn conflict_samples(&self) -> Vec<Point> {
        let mut points = Vec::new();
        self.sample_into(32, &mut points);
        points
    }

    /// 折线弦长下界（bezier 段 64 等分），只用于 spawn slot 放置的保守长度估计。
    pub fn chord_length(&self) -> f64 {
        let mut total = 0.0;
        let mut start = self.start;
        for segment in &self.segments {
            match *segment {
                Segment::Line { end } => {
                    total += segment_length(start, end);
                    start = end;
                }
                Segment::Bezier { c1, c2, end } => {
                    let curve = Curve::bezier(start, c1, c2, end);
                    let mut points = Vec::new();
                    curve.sample_into(64, &mut points);
                    total += points
                        .windows(2)
                        .map(|pair| segment_length(pair[0], pair[1]))
                        .sum::<f64>();
                    start = end;
                }
            }
        }
        total
    }

    /// 弦长 progress 处的折线近似位置与单位切向（与 `chord_length` 同采样约定），
    /// 供 spawn slot 的跨边物理重叠守卫使用。
    pub fn point_at_chord(&self, progress: f64) -> Option<(Point, Point)> {
        let mut points = Vec::new();
        self.sample_into(64, &mut points);
        let mut remaining = progress;
        for pair in points.windows(2) {
            let length = segment_length(pair[0], pair[1]);
            if length > 0.0 && remaining <= length {
                let tangent = [
                    (pair[1][0] - pair[0][0]) / length,
                    (pair[1][1] - pair[0][1]) / length,
                ];
                return Some((
                    [
                        pair[0][0] + remaining * tangent[0],
                        pair[0][1] + remaining * tangent[1],
                    ],
                    tangent,
                ));
            }
            remaining -= length;
        }
        None
    }
}

fn segment_length(a: Point, b: Point) -> f64 {
    let dx = b[0] - a[0];
    let dz = b[1] - a[1];
    (dx * dx + dz * dz).sqrt()
}

/// 把同一条左转圆弧按沿程距离切为连接、储车、驶出三段；不另造横移 pocket。
fn waiting_turn(config: &JunctionConfig, start: Point, end: Point) -> Result<[Curve; 3], Error> {
    let turn = Curve::orthogonal_turn(start, [1.0, 0.0], end, [0.0, -1.0]);
    let mut points = Vec::new();
    turn.sample_into(128, &mut points);
    let crossing_x =
        -Arm::North.lane_offsets(config)[0] - config.geometry.lane_width_meters * 0.5 - 0.5;
    let waiting_z = start[1] - config.geometry.pocket_offset_meters;
    let mut release = 0.0;
    for pair in points.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        let mut fraction = 1.0_f64;
        if b[0] > crossing_x {
            fraction = fraction.min((crossing_x - a[0]) / (b[0] - a[0]));
        }
        if b[1] < waiting_z {
            fraction = fraction.min((waiting_z - a[1]) / (b[1] - a[1]));
        }
        release += segment_length(a, b) * fraction;
        if fraction < 1.0 {
            break;
        }
    }
    let entry = release - config.geometry.pocket_length_meters;
    if entry <= 0.5 {
        return Err(Error::Config(
            "pocket_length_meters leaves no approach connection before the curved waiting zone"
                .into(),
        ));
    }
    let total: f64 = points.windows(2).map(|p| segment_length(p[0], p[1])).sum();
    Ok([
        curve_interval(&points, 0.0, entry),
        curve_interval(&points, entry, release),
        curve_interval(&points, release, total),
    ])
}

/// 同一折线上的精确区间端点。省略距切点不足 0.1 m 的内部点，避免退化短弦。
fn curve_interval(points: &[Point], from: f64, to: f64) -> Curve {
    let mut result = Vec::new();
    let mut station = 0.0;
    for pair in points.windows(2) {
        let length = segment_length(pair[0], pair[1]);
        let end = station + length;
        let interpolate = |s: f64| {
            let t = ((s - station) / length).clamp(0.0, 1.0);
            [
                pair[0][0] + (pair[1][0] - pair[0][0]) * t,
                pair[0][1] + (pair[1][1] - pair[0][1]) * t,
            ]
        };
        if result.is_empty() && from <= end {
            result.push(interpolate(from));
        }
        if to <= end {
            result.push(interpolate(to));
            break;
        }
        if end > from + 0.1 && end < to - 0.1 {
            result.push(pair[1]);
        }
        station = end;
    }
    Curve {
        start: result[0],
        segments: result[1..]
            .iter()
            .map(|&end| Segment::Line { end })
            .collect(),
    }
}

/// 三次 smoothstep（3u²−2u³，纯四则运算，保证跨平台字节一致）；
/// u 越界时钳到 [0, 1]。
fn smoothstep(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// 环路共点端（双向各一车道的外部道路强制 2↔1 汇合/分流）的锥形段长度（米）：
/// 偏移量在该长度内从全量平滑收敛到零，汇合一侧保持 ≥ 一个车道宽量级
/// 的横向间距，避免两轨在近端重叠。
pub(crate) const LOOP_TAPER_METERS: f64 = 45.0;

/// 折线点列 → (位置, 单位切向)：点 i 的切向取相邻弦方向（首点取首弦、
/// 末点取末弦，其余取前后弦之和方向）。
pub(crate) fn with_tangents(points: &[Point]) -> Vec<(Point, Point)> {
    let count = points.len();
    (0..count)
        .map(|index| {
            let from = index.saturating_sub(1);
            let to = (index + 1).min(count - 1);
            let dx = points[to][0] - points[from][0];
            let dz = points[to][1] - points[from][1];
            let length = (dx * dx + dz * dz).sqrt();
            let tangent = if length > 0.0 {
                [dx / length, dz / length]
            } else {
                [1.0, 0.0]
            };
            (points[index], tangent)
        })
        .collect()
}

/// 车辆占据的有向矩形（前保险杠位于 point、沿 −tangent 向后 length、
/// 半宽 half_width）在 2D 的分离轴重叠测试；全部四轴投影重叠才算碰撞。
pub(crate) fn envelopes_overlap(
    a: (Point, Point),
    b: (Point, Point),
    length: f64,
    half_width: f64,
) -> bool {
    let corners = |&(point, tangent): &(Point, Point)| {
        let normal = [tangent[1], -tangent[0]];
        [
            [
                point[0] + normal[0] * half_width,
                point[1] + normal[1] * half_width,
            ],
            [
                point[0] - normal[0] * half_width,
                point[1] - normal[1] * half_width,
            ],
            [
                point[0] - tangent[0] * length + normal[0] * half_width,
                point[1] - tangent[1] * length + normal[1] * half_width,
            ],
            [
                point[0] - tangent[0] * length - normal[0] * half_width,
                point[1] - tangent[1] * length - normal[1] * half_width,
            ],
        ]
    };
    let corners_a = corners(&a);
    let corners_b = corners(&b);
    let axes = [a.1, [a.1[1], -a.1[0]], b.1, [b.1[1], -b.1[0]]];
    axes.into_iter().all(|axis| {
        let project = |corners: &[Point; 4]| {
            corners
                .iter()
                .map(|corner| corner[0] * axis[0] + corner[1] * axis[1])
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), value| {
                    (min.min(value), max.max(value))
                })
        };
        let (min_a, max_a) = project(&corners_a);
        let (min_b, max_b) = project(&corners_b);
        min_a <= max_b && min_b <= max_a
    })
}

#[derive(Clone, Debug)]
pub struct EdgeBuild {
    pub key: String,
    pub curve: Curve,
    pub speed: f64,
    pub successors: Vec<String>,
    /// 带独立几何的边必须由 RoadSection 派生（编制 corridor/section/lane 链）：
    /// junction approach 边是编译器硬性要求，环路回连边则需要 alignment 提供
    /// canonical frame。只有 junction internal 边保持裸 LaneEdge + 内联几何
    /// （frame 从路径出入口推导，且不允许携带后继）。
    pub section_derived: bool,
}

#[derive(Clone, Debug)]
pub struct MovementBuild {
    pub key: String,
    pub entry: Arm,
    pub exit: Arm,
    pub turn: ManeuverDirection,
    pub waiting: bool,
    pub permissive: bool,
}

#[derive(Clone, Debug)]
pub struct PathBuild {
    pub movement: usize,
    pub key: String,
    pub edges: Vec<String>,
    /// 逐内部边的冲突几何采样（与 edges[1..len-1] 同序同长）。
    pub segment_samples: Vec<Vec<Point>>,
    pub permissive: bool,
    pub group: &'static str,
}

#[derive(Clone, Debug)]
pub struct GateBuild {
    pub key: &'static str,
    pub path: usize,
    pub transition: u32,
    pub stop_key: String,
    pub group: &'static str,
}

#[derive(Clone, Debug)]
pub struct StopLineBuild {
    pub key: String,
    pub edge: String,
}

#[derive(Clone, Debug)]
pub struct ZoneBuild {
    pub key: String,
    pub center: Point,
    pub paths: [usize; 2],
}

#[derive(Clone, Debug)]
pub struct StreamBuild {
    pub key: String,
    pub path: usize,
    pub zones: Vec<usize>,
    pub priority: i32,
    pub yield_to: Vec<String>,
    pub gap: bool,
}

#[derive(Clone, Debug)]
pub struct PhaseBuild {
    pub key: String,
    pub duration_ms: u64,
    pub aspects: [SignalAspect; 5],
}

#[derive(Clone, Debug)]
pub struct RouteBuild {
    pub id: &'static str,
    pub exit_portal: &'static str,
    pub edges: Vec<String>,
    pub focus: bool,
}

#[derive(Clone, Debug)]
pub struct PortalLaneBuild {
    pub edge: String,
    pub choices: Vec<(&'static str, u64)>,
}

#[derive(Clone, Debug)]
pub struct PortalBuild {
    pub id: &'static str,
    pub lanes: Vec<PortalLaneBuild>,
}

/// 外环两车道汇合；准入门在原有 45 m 锥形段之前。
#[derive(Clone, Debug)]
pub struct MergeBuild {
    pub junction_key: String,
    pub feeds: [String; 2],
    pub approaches: [String; 2],
    pub tapers: [String; 2],
    pub exit: String,
}

#[derive(Clone, Default)]
pub struct TopologyBuild {
    pub junction_key: String,
    pub controller_key: String,
    pub signal_groups: [String; 5],
    pub edges: Vec<EdgeBuild>,
    pub movements: Vec<MovementBuild>,
    pub paths: Vec<PathBuild>,
    pub gates: Vec<GateBuild>,
    pub stop_lines: Vec<StopLineBuild>,
    pub waiting_zone_path: usize,
    pub junction_approaches: Vec<String>,
    pub junction_internals: Vec<String>,
    pub zones: Vec<ZoneBuild>,
    pub streams: Vec<StreamBuild>,
    pub phases: Vec<PhaseBuild>,
    pub routes: Vec<RouteBuild>,
    pub portals: Vec<PortalBuild>,
    pub merges: Vec<MergeBuild>,
}

impl TopologyBuild {
    pub fn signal_group(&self, key: &str) -> &str {
        &self.signal_groups[SIGNAL_GROUPS
            .iter()
            .position(|candidate| *candidate == key)
            .expect("known group")]
    }

    pub fn edge(&self, key: &str) -> Option<&EdgeBuild> {
        self.edges.iter().find(|edge| edge.key == key)
    }

    pub fn edge_length(&self, key: &str) -> f64 {
        self.edge(key).expect("topology edge").curve.chord_length()
    }
}

/// 一对路径的冲突几何求交；同入口边由上游车道占用负责，同出口边取许可路径末点（合流）。
fn crossing(a: &[Point], b: &[Point]) -> Option<Point> {
    for x in a.windows(2) {
        for y in b.windows(2) {
            let r = [x[1][0] - x[0][0], x[1][1] - x[0][1]];
            let s = [y[1][0] - y[0][0], y[1][1] - y[0][1]];
            let q = [y[0][0] - x[0][0], y[0][1] - x[0][1]];
            let cross = |u: Point, v: Point| u[0] * v[1] - u[1] * v[0];
            let denominator = cross(r, s);
            if denominator.abs() < 1e-9 {
                continue;
            }
            let t = cross(q, s) / denominator;
            let u = cross(q, r) / denominator;
            if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                return Some([x[0][0] + t * r[0], x[0][1] + t * r[1]]);
            }
        }
    }
    None
}

pub fn build_topology(config: &JunctionConfig) -> Result<TopologyBuild, Error> {
    let geometry = &config.geometry;
    let radius = geometry.junction_radius_meters;
    let arm_length = geometry.arm_length_meters;
    let mut topology = TopologyBuild {
        junction_key: JUNCTION_KEY.to_owned(),
        controller_key: CONTROLLER_KEY.to_owned(),
        signal_groups: SIGNAL_GROUPS.map(str::to_owned),
        ..TopologyBuild::default()
    };
    let mut edge_index: BTreeMap<String, usize> = BTreeMap::new();

    let add_edge = |topology: &mut TopologyBuild,
                    key: String,
                    curve: Curve,
                    speed: f64,
                    successors: Vec<String>,
                    section_derived: bool,
                    edge_index: &mut BTreeMap<String, usize>| {
        edge_index.insert(key.clone(), topology.edges.len());
        topology.edges.push(EdgeBuild {
            key,
            curve,
            speed,
            successors,
            section_derived,
        });
    };

    // 四个方向外部道路的驶入/驶出道路边；后继在路径链与环路登记时回写。
    for arm in Arm::ALL {
        let offsets = arm.lane_offsets(config);
        let speed = if arm.main() {
            config.speeds.main_meters_per_second
        } else {
            config.speeds.secondary_meters_per_second
        };
        for (lane, offset) in offsets.iter().enumerate() {
            let entry_key = road_edge_key(arm, true, lane, offsets.len());
            let inner = port(arm, true, *offset, radius);
            let outer = port(arm, true, *offset, arm_length);
            add_edge(
                &mut topology,
                entry_key,
                Curve::line(outer, inner),
                speed,
                Vec::new(),
                true,
                &mut edge_index,
            );
            let exit_key = road_edge_key(arm, false, lane, offsets.len());
            let inner = port(arm, false, *offset, radius);
            let outer = port(arm, false, *offset, arm_length);
            add_edge(
                &mut topology,
                exit_key,
                Curve::line(inner, outer),
                speed,
                Vec::new(),
                true,
                &mut edge_index,
            );
        }
    }

    // 环路回连边：每条出口车道顺时针绕角接到下一条入口车道（双向各一车道的外部道路处
    // 强制 2↔1 汇合/分流，共点端锥形处理），提供车辆存储与成环路线。
    // 内侧环路几何见 `Curve::corner_loop`；同角第二条环路用
    // `Curve::corner_loop_wide` 平行偏移，全段横向分离、不交叉。
    let turn_speed = config.speeds.turn_meters_per_second;
    let corner_radius = geometry.loop_corner_radius_meters;
    let loops: [(&str, Arm, usize, Arm, usize, bool); 8] = [
        ("loop-es-i0", Arm::East, 0, Arm::South, 0, false),
        ("loop-es-i1", Arm::East, 1, Arm::South, 0, true),
        ("loop-sw-i0", Arm::South, 0, Arm::West, 0, false),
        ("loop-sw-i1", Arm::South, 0, Arm::West, 1, true),
        ("loop-wn-i0", Arm::West, 0, Arm::North, 0, false),
        ("loop-wn-i1", Arm::West, 1, Arm::North, 0, true),
        ("loop-ne-i0", Arm::North, 0, Arm::East, 0, false),
        ("loop-ne-i1", Arm::North, 0, Arm::East, 1, true),
    ];
    let mut base_curves: BTreeMap<String, Curve> = BTreeMap::new();
    for &(key, from, from_lane, to, to_lane, wide) in &loops {
        let from_offsets = from.lane_offsets(config);
        let to_offsets = to.lane_offsets(config);
        let start = port(from, false, from_offsets[from_lane], arm_length);
        let end = port(to, true, to_offsets[to_lane], arm_length);
        let curve = if wide {
            // 同角第二条环路：以内侧环路为基准向转弯中心侧平行偏移一个车道宽。
            // 出发端同点（同一外部道路同一车道出发，双向各一车道的外部道路分流）时锥形在出发端、
            // 精确端点取本环到达端口；否则锥形在到达端（2→1 汇合）、精确端点
            // 取本环出发端口。
            let i0_start = port(from, false, from_offsets[0], arm_length);
            let taper_at_start = start == i0_start;
            let exact_end = if taper_at_start { end } else { start };
            let base = base_curves
                .get(&format!("loop-{}{}-i0", from.key(), to.key()))
                .expect("inner loop registered before wide loop");
            Curve::corner_loop_wide(
                base,
                geometry.lane_width_meters,
                LOOP_TAPER_METERS,
                taper_at_start,
                exact_end,
            )
        } else {
            Curve::corner_loop(start, from, end, corner_radius)
        };
        if !wide {
            base_curves.insert(key.to_owned(), curve.clone());
        }
        let entry_key = road_edge_key(to, true, to_lane, to_offsets.len());
        let (curve, successors) = if !to.main() {
            let end = match *curve.segments.last().expect("loop segments") {
                Segment::Line { end } | Segment::Bezier { end, .. } => end,
            };
            let direction = to.delta();
            let split = curve
                .segments
                .iter()
                .rposition(|segment| {
                    let point = match *segment {
                        Segment::Line { end } | Segment::Bezier { end, .. } => end,
                    };
                    (point[0] - end[0]) * direction[0] + (point[1] - end[1]) * direction[1]
                        >= LOOP_TAPER_METERS - 1e-8
                })
                .ok_or_else(|| Error::Config("merge taper boundary missing".into()))?;
            let start = match curve.segments[split] {
                Segment::Line { end } | Segment::Bezier { end, .. } => end,
            };
            let taper = Curve {
                start,
                segments: curve.segments[split + 1..].to_vec(),
            };
            let approach_start = split
                .checked_sub(1)
                .ok_or_else(|| Error::Config("merge approach boundary missing".into()))?;
            let approach = Curve {
                start: match curve.segments[approach_start] {
                    Segment::Line { end } | Segment::Bezier { end, .. } => end,
                },
                segments: vec![curve.segments[split]],
            };
            let feed = Curve {
                start: curve.start,
                segments: curve.segments[..split].to_vec(),
            };
            add_edge(
                &mut topology,
                format!("{key}.admission"),
                approach,
                turn_speed,
                Vec::new(),
                true,
                &mut edge_index,
            );
            add_edge(
                &mut topology,
                format!("{key}.merge"),
                taper,
                turn_speed,
                Vec::new(),
                false,
                &mut edge_index,
            );
            // Portal routes may end on the feed. Keep its endpoint free of a
            // StopLine; only the separate approach owns merge admission.
            (feed, vec![format!("{key}.admission")])
        } else {
            (curve, vec![entry_key])
        };
        add_edge(
            &mut topology,
            key.to_owned(),
            curve,
            turn_speed,
            successors,
            true,
            &mut edge_index,
        );
        // 出口边 -> 环路回连边。
        let exit_key = road_edge_key(from, false, from_lane, from_offsets.len());
        let exit_index = edge_index[&exit_key];
        topology.edges[exit_index].successors.push(key.to_owned());
    }
    for (corner, exit) in [("es", "s-in"), ("wn", "n-in")] {
        topology.merges.push(MergeBuild {
            junction_key: format!("merge-{corner}"),
            feeds: std::array::from_fn(|lane| format!("loop-{corner}-i{lane}")),
            approaches: std::array::from_fn(|lane| format!("loop-{corner}-i{lane}.admission")),
            tapers: std::array::from_fn(|lane| format!("loop-{corner}-i{lane}.merge")),
            exit: exit.to_owned(),
        });
    }

    // 路口机动：主路直行（每车道一条路径）、主路保护左转（带待转区）、
    // 次路许可左转、次路直行、主路右转、次路右转。内部转向曲线的 bezier
    // 控制腿取 curve_control_meters（与 urban-generator 模板同纪律）。
    let control = geometry.curve_control_meters;
    let mut stop_dedup = BTreeSet::new();
    for arm in Arm::ALL {
        let offsets = arm.lane_offsets(config);
        for lane in 0..offsets.len() {
            topology
                .junction_approaches
                .push(road_edge_key(arm, true, lane, offsets.len()));
        }
        for lane in 0..offsets.len() {
            topology
                .junction_approaches
                .push(road_edge_key(arm, false, lane, offsets.len()));
        }
    }

    let add_movement = |topology: &mut TopologyBuild,
                        key: &str,
                        entry: Arm,
                        exit: Arm,
                        turn: ManeuverDirection,
                        waiting: bool,
                        permissive: bool| {
        topology.movements.push(MovementBuild {
            key: key.to_owned(),
            entry,
            exit,
            turn,
            waiting,
            permissive,
        });
        topology.movements.len() - 1
    };

    // 主路直行：W→E 与 E→W 各两条车道级路径。
    for (entry, exit, key) in [(Arm::West, Arm::East, "w-e"), (Arm::East, Arm::West, "e-w")] {
        let movement = add_movement(
            &mut topology,
            key,
            entry,
            exit,
            ManeuverDirection::Straight,
            false,
            false,
        );
        for lane in 0..2 {
            let entry_offsets = entry.lane_offsets(config);
            let exit_offsets = exit.lane_offsets(config);
            let entry_edge = road_edge_key(entry, true, lane, 2);
            let exit_edge = road_edge_key(exit, false, lane, 2);
            let start = port(entry, true, entry_offsets[lane], radius);
            let end = port(exit, false, exit_offsets[lane], radius);
            let internal_key = format!("{key}.i{lane}");
            let path_key = format!("path-i{lane}");
            add_path(
                &mut topology,
                &mut edge_index,
                &mut stop_dedup,
                movement,
                &path_key,
                &entry_edge,
                &exit_edge,
                vec![(internal_key, Curve::line(start, end))],
                config.speeds.main_meters_per_second,
                &[("admission", 0, GROUP_MAIN_THROUGH_RIGHT)],
            );
        }
    }

    // 主路保护左转 W→N：12 m 待转 pocket，admission/waiting-entry/release 三门。
    {
        let movement = add_movement(
            &mut topology,
            "w-n",
            Arm::West,
            Arm::North,
            ManeuverDirection::Left,
            true,
            false,
        );
        let entry_offset = Arm::West.lane_offsets(config)[0];
        let exit_offset = Arm::North.lane_offsets(config)[0];
        let start = port(Arm::West, true, entry_offset, radius);
        let end = port(Arm::North, false, exit_offset, radius);
        let [connection, storage, departure] = waiting_turn(config, start, end)?;
        add_path(
            &mut topology,
            &mut edge_index,
            &mut stop_dedup,
            movement,
            "path",
            &road_edge_key(Arm::West, true, 0, 2),
            &road_edge_key(Arm::North, false, 0, 1),
            vec![
                ("w-n.i0".to_owned(), connection),
                ("w-n.i1".to_owned(), storage),
                ("w-n.i2".to_owned(), departure),
            ],
            turn_speed,
            &[
                ("admission", 0, GROUP_MAIN_WAITING_ENTRY),
                ("waiting-entry", 1, GROUP_MAIN_WAITING_ENTRY),
                ("release", 2, GROUP_MAIN_LEFT),
            ],
        );
    }

    // 次路许可左转 N→E：无保护，yield 主路对向直行。
    {
        let movement = add_movement(
            &mut topology,
            "n-e",
            Arm::North,
            Arm::East,
            ManeuverDirection::Left,
            false,
            true,
        );
        let entry_offset = Arm::North.lane_offsets(config)[0];
        let exit_offset = Arm::East.lane_offsets(config)[0];
        let start = port(Arm::North, true, entry_offset, radius);
        let end = port(Arm::East, false, exit_offset, radius);
        let d = [0.0, 1.0];
        let out = [1.0, 0.0];
        add_path(
            &mut topology,
            &mut edge_index,
            &mut stop_dedup,
            movement,
            "path",
            &road_edge_key(Arm::North, true, 0, 1),
            &road_edge_key(Arm::East, false, 0, 2),
            vec![(
                "n-e.i0".to_owned(),
                Curve::bezier(
                    start,
                    [start[0] + d[0] * control, start[1] + d[1] * control],
                    [end[0] - out[0] * control, end[1] - out[1] * control],
                    end,
                ),
            )],
            turn_speed,
            &[("admission", 0, GROUP_SECONDARY_LEFT)],
        );
    }

    // 次路直行 S→N。
    {
        let movement = add_movement(
            &mut topology,
            "s-n",
            Arm::South,
            Arm::North,
            ManeuverDirection::Straight,
            false,
            false,
        );
        let offset = Arm::South.lane_offsets(config)[0];
        let start = port(Arm::South, true, offset, radius);
        let end = port(Arm::North, false, offset, radius);
        add_path(
            &mut topology,
            &mut edge_index,
            &mut stop_dedup,
            movement,
            "path",
            &road_edge_key(Arm::South, true, 0, 1),
            &road_edge_key(Arm::North, false, 0, 1),
            vec![("s-n.i0".to_owned(), Curve::line(start, end))],
            config.speeds.secondary_meters_per_second,
            &[("admission", 0, GROUP_SECONDARY_THROUGH_RIGHT)],
        );
    }

    // 主路保护左转 E→S（外侧车道）：东进口朝西行驶转入南出口是左转动作，
    // 挂主路左转组与 W→N 对向保护左转同相位放行（两条对向左转几何不交叉），
    // 并让南出口在环行中可达（支撑焦点路线成环）。
    {
        let movement = add_movement(
            &mut topology,
            "e-s",
            Arm::East,
            Arm::South,
            ManeuverDirection::Left,
            false,
            false,
        );
        let entry_offset = Arm::East.lane_offsets(config)[1];
        let exit_offset = Arm::South.lane_offsets(config)[0];
        let start = port(Arm::East, true, entry_offset, radius);
        let end = port(Arm::South, false, exit_offset, radius);
        let d = [-1.0, 0.0];
        let out = [0.0, 1.0];
        add_path(
            &mut topology,
            &mut edge_index,
            &mut stop_dedup,
            movement,
            "path",
            &road_edge_key(Arm::East, true, 1, 2),
            &road_edge_key(Arm::South, false, 0, 1),
            vec![(
                "e-s.i0".to_owned(),
                Curve::bezier(
                    start,
                    [start[0] + d[0] * control, start[1] + d[1] * control],
                    [end[0] - out[0] * control, end[1] - out[1] * control],
                    end,
                ),
            )],
            turn_speed,
            &[("admission", 0, GROUP_MAIN_LEFT)],
        );
    }

    // 次路右转 N→W。
    {
        let movement = add_movement(
            &mut topology,
            "n-w",
            Arm::North,
            Arm::West,
            ManeuverDirection::Right,
            false,
            false,
        );
        let entry_offset = Arm::North.lane_offsets(config)[0];
        let exit_offset = Arm::West.lane_offsets(config)[1];
        let start = port(Arm::North, true, entry_offset, radius);
        let end = port(Arm::West, false, exit_offset, radius);
        let d = [0.0, 1.0];
        let out = [-1.0, 0.0];
        add_path(
            &mut topology,
            &mut edge_index,
            &mut stop_dedup,
            movement,
            "path",
            &road_edge_key(Arm::North, true, 0, 1),
            &road_edge_key(Arm::West, false, 1, 2),
            vec![(
                "n-w.i0".to_owned(),
                Curve::orthogonal_turn(start, d, end, out),
            )],
            turn_speed,
            &[("admission", 0, GROUP_SECONDARY_THROUGH_RIGHT)],
        );
    }

    topology.phases = signal_phases(config);
    add_zones_and_streams(&mut topology, config)?;
    topology.routes = routes();
    for route in &mut topology.routes {
        let mut edges = Vec::new();
        for (index, edge) in route.edges.iter().enumerate() {
            edges.push(edge.clone());
            if index + 1 < route.edges.len() {
                for merge in &topology.merges {
                    if let Some(lane) = merge.feeds.iter().position(|key| key == edge) {
                        edges.push(merge.approaches[lane].clone());
                        edges.push(merge.tapers[lane].clone());
                    }
                }
            }
        }
        route.edges = edges;
    }
    topology.portals = portals();
    validate_routes(&topology)?;
    Ok(topology)
}

/// 登记一条机动路径：内部边、路径链后继、停止线（按边去重）与机动门。
#[allow(clippy::too_many_arguments)]
fn add_path(
    topology: &mut TopologyBuild,
    edge_index: &mut BTreeMap<String, usize>,
    stop_dedup: &mut BTreeSet<String>,
    movement: usize,
    path_key: &str,
    entry_edge: &str,
    exit_edge: &str,
    internals: Vec<(String, Curve)>,
    internal_speed: f64,
    gates: &[(&'static str, u32, &'static str)],
) {
    let movement_build = &topology.movements[movement];
    let permissive = movement_build.permissive;
    let waiting = movement_build.waiting;
    let group = gates
        .first()
        .map(|(_, _, group)| *group)
        .expect("every path declares at least one gate");

    let mut path_edges = vec![entry_edge.to_owned()];
    // 逐内部边采样冲突几何：许可路径的冲突区用全量；并发保护路径的交叉
    // 拒绝按门 transition 分段（见 reject_concurrent_protected_crossings）。
    let mut segment_samples = Vec::with_capacity(internals.len());
    for (internal_key, curve) in internals {
        segment_samples.push(curve.conflict_samples());
        edge_index.insert(internal_key.clone(), topology.edges.len());
        topology.edges.push(EdgeBuild {
            key: internal_key.clone(),
            curve,
            speed: internal_speed,
            successors: Vec::new(),
            section_derived: false,
        });
        topology.junction_internals.push(internal_key.clone());
        path_edges.push(internal_key);
    }
    path_edges.push(exit_edge.to_owned());
    // 注意：路径链不写 LaneEdge 后继。编译器规定涉及 internal 边的转移只能由
    // ManeuverPath 边序承载；环路回连的后继在环路登记处单独回写。

    let path_index = topology.paths.len();
    for &(gate_key, transition, gate_group) in gates {
        let stop_edge = &path_edges[transition as usize];
        let stop_key = format!("{stop_edge}.stop");
        if stop_dedup.insert(stop_key.clone()) {
            topology.stop_lines.push(StopLineBuild {
                key: stop_key.clone(),
                edge: stop_edge.clone(),
            });
        }
        topology.gates.push(GateBuild {
            key: gate_key,
            path: path_index,
            transition,
            stop_key,
            group: gate_group,
        });
    }
    if waiting {
        topology.waiting_zone_path = path_index;
    }
    topology.paths.push(PathBuild {
        movement,
        key: path_key.to_owned(),
        edges: path_edges,
        segment_samples,
        permissive,
        group,
    });
}

/// 主路直行（进入待转区）→主路保护左转（清空待转区）→次路直行。
/// 主路直行与次路许可左转同相位；待转入口在主路直行/左转绿灯均可通行。
fn signal_phases(config: &JunctionConfig) -> Vec<PhaseBuild> {
    let signals = &config.signals;
    use SignalAspect::{Green as G, Red as R, Yellow as Y};
    [
        (
            "p0.main-through-green",
            signals.main_through_green_ms,
            [G, R, R, G, G],
        ),
        ("p1.main-through-yellow", signals.yellow_ms, [Y, R, R, Y, Y]),
        ("p2.all-red-0", signals.all_red_ms, [R, R, R, R, R]),
        (
            "p3.main-left-green",
            signals.main_left_green_ms,
            [R, G, R, R, G],
        ),
        ("p4.main-left-yellow", signals.yellow_ms, [R, Y, R, R, Y]),
        ("p5.all-red-1", signals.all_red_ms, [R, R, R, R, R]),
        (
            "p6.secondary-through-green",
            signals.secondary_through_green_ms,
            [R, R, G, R, R],
        ),
        (
            "p7.secondary-through-yellow",
            signals.yellow_ms,
            [R, R, Y, R, R],
        ),
        ("p8.all-red-2", signals.all_red_ms, [R, R, R, R, R]),
    ]
    .into_iter()
    .map(|(key, duration_ms, aspects)| PhaseBuild {
        key: key.to_owned(),
        duration_ms,
        aspects,
    })
    .collect()
}

fn groups_concurrent(phases: &[PhaseBuild], first: &str, second: &str) -> bool {
    let first_index = SIGNAL_GROUPS
        .iter()
        .position(|group| *group == first)
        .expect("declared signal group");
    let second_index = SIGNAL_GROUPS
        .iter()
        .position(|group| *group == second)
        .expect("declared signal group");
    phases.iter().any(|phase| {
        phase.aspects[first_index] != SignalAspect::Red
            && phase.aspects[second_index] != SignalAspect::Red
    })
}

/// 冲突区为「许可门路径 × 同相位并发路径」的几何冲突对编制；同入口边由上游
/// 车道占用负责（分流），同出口边取许可路径末点作合流区；信号分离或车辆
/// 包络（道路接纳的最大车长 × 车宽）不重叠的方向对不占冲突区。多门路径（待转）按门
/// 辖段参与：只有与许可门并发的辖段才检查冲突（待转释放段与许可左转相位
/// 分离，不占区）。冲突判定先看中心线交叉，再看有向矩形包络重叠。
///
/// 另按门分段拒绝并发保护路径冲突：门在 transition t 管辖内部边 [t, 下一门
/// transition)（最后一门到路径末），两条非许可路径各取并发门的辖段几何，
/// 中心线交叉或包络重叠即编制错误——保护路径靠信号分离，本场景不给它们
/// 编制冲突区。
fn add_zones_and_streams(
    topology: &mut TopologyBuild,
    config: &JunctionConfig,
) -> Result<(), Error> {
    // 道路接纳的最大车体，而不只是配置中的车型：更短更窄的车体都包含在它的矩形内。
    let largest = config.road_design()?.default_vehicle;
    let vehicle_length = f64::from(largest.length_mm) / 1_000.0;
    let half_width = f64::from(largest.width_mm) / 2_000.0;
    // 门按 transition 分段：transition 为 t 的门管辖内部边 [t, 下一门 t)。
    let mut path_gates: Vec<Vec<&GateBuild>> = vec![Vec::new(); topology.paths.len()];
    for gate in &topology.gates {
        path_gates[gate.path].push(gate);
    }
    let span_samples = |path_index: usize, gate_index: usize| -> Vec<Point> {
        let path = &topology.paths[path_index];
        let gates = &path_gates[path_index];
        let start = gates[gate_index].transition as usize;
        let end = gates
            .get(gate_index + 1)
            .map_or(path.segment_samples.len(), |next| next.transition as usize);
        path.segment_samples[start..end].concat()
    };
    reject_concurrent_protected_crossings(
        topology,
        &path_gates,
        &span_samples,
        vehicle_length,
        half_width,
    )?;
    let path_count = topology.paths.len();
    for i in 0..path_count {
        for j in (i + 1)..path_count {
            let (permissive_index, other_index) = {
                let a = &topology.paths[i];
                let b = &topology.paths[j];
                match (a.permissive, b.permissive) {
                    (true, false) => (i, j),
                    (false, true) => (j, i),
                    _ => continue,
                }
            };
            let permissive = &topology.paths[permissive_index];
            let other = &topology.paths[other_index];
            if permissive.edges.first() == other.edges.first() {
                continue;
            }
            let permissive_samples = permissive.segment_samples.concat();
            let center = if permissive.edges.last() == other.edges.last() {
                // 合流区：要求对方至少一个门与许可门并发。
                let any_concurrent = path_gates[other_index]
                    .iter()
                    .any(|gate| groups_concurrent(&topology.phases, permissive.group, gate.group));
                if !any_concurrent {
                    continue;
                }
                *permissive_samples.last().expect("merge path has samples")
            } else {
                // 交叉区：逐门辖段检查，只在与许可门并发的辖段上求交；中心线
                // 不相交但车辆包络重叠同样构成冲突（区中心取重叠对中点）。
                let mut found = None;
                for (gate_index, gate) in path_gates[other_index].iter().enumerate() {
                    if !groups_concurrent(&topology.phases, permissive.group, gate.group) {
                        continue;
                    }
                    let span = span_samples(other_index, gate_index);
                    if let Some(center) = crossing(&permissive_samples, &span).or_else(|| {
                        envelope_overlap_center(
                            &permissive_samples,
                            &span,
                            vehicle_length,
                            half_width,
                        )
                    }) {
                        found = Some(center);
                        break;
                    }
                }
                let Some(center) = found else {
                    continue;
                };
                center
            };
            let key = format!("cz-{}", topology.zones.len());
            topology.zones.push(ZoneBuild {
                key,
                center,
                paths: [permissive_index, other_index],
            });
        }
    }

    for (path_index, path) in topology.paths.iter().enumerate() {
        let zones: Vec<usize> = topology
            .zones
            .iter()
            .enumerate()
            .filter(|(_, zone)| zone.paths.contains(&path_index))
            .map(|(index, _)| index)
            .collect();
        if zones.is_empty() {
            continue;
        }
        let movement_key = &topology.movements[path.movement].key;
        let key = if topology.paths[path_index].key == "path" {
            format!("stream.{movement_key}")
        } else {
            format!(
                "stream.{movement_key}.{}",
                path.key.trim_start_matches("path-")
            )
        };
        let yield_to = if path.permissive {
            zones
                .iter()
                .map(|&zone| {
                    let zone_build = &topology.zones[zone];
                    let opponent = if zone_build.paths[0] == path_index {
                        zone_build.paths[1]
                    } else {
                        zone_build.paths[0]
                    };
                    stream_key(topology, opponent)
                })
                .collect()
        } else {
            Vec::new()
        };
        topology.streams.push(StreamBuild {
            key,
            path: path_index,
            zones,
            priority: if path.permissive { 0 } else { 100 },
            yield_to,
            gap: path.permissive,
        });
    }
    if topology.zones.len() != 3 {
        return Err(Error::Config(format!(
            "conflict zone count mismatch: {} zones",
            topology.zones.len()
        )));
    }
    Ok(())
}

/// 两条折线采样序列上的首对车辆包络重叠：返回重叠对中点。中心线不交叉
/// 但包络重叠同样算冲突。
fn envelope_overlap_center(
    a: &[Point],
    b: &[Point],
    length: f64,
    half_width: f64,
) -> Option<Point> {
    let a = with_tangents(a);
    let b = with_tangents(b);
    for &sample_a in &a {
        for &sample_b in &b {
            if envelopes_overlap(sample_a, sample_b, length, half_width) {
                return Some([
                    (sample_a.0[0] + sample_b.0[0]) / 2.0,
                    (sample_a.0[1] + sample_b.0[1]) / 2.0,
                ]);
            }
        }
    }
    None
}

/// 见 add_zones_and_streams 头注释：并发保护（非许可）路径按门辖段逐对检查。
fn reject_concurrent_protected_crossings(
    topology: &TopologyBuild,
    path_gates: &[Vec<&GateBuild>],
    span_samples: &dyn Fn(usize, usize) -> Vec<Point>,
    vehicle_length: f64,
    half_width: f64,
) -> Result<(), Error> {
    for i in 0..topology.paths.len() {
        for j in (i + 1)..topology.paths.len() {
            let (a, b) = (&topology.paths[i], &topology.paths[j]);
            if a.permissive || b.permissive {
                continue;
            }
            // 同入口边是分流、同出口边汇流由车道图占用串行化，均非冲突。
            if a.edges.first() == b.edges.first() || a.edges.last() == b.edges.last() {
                continue;
            }
            for gate_a in 0..path_gates[i].len() {
                for gate_b in 0..path_gates[j].len() {
                    if !groups_concurrent(
                        &topology.phases,
                        path_gates[i][gate_a].group,
                        path_gates[j][gate_b].group,
                    ) {
                        continue;
                    }
                    let span_a = span_samples(i, gate_a);
                    let span_b = span_samples(j, gate_b);
                    if crossing(&span_a, &span_b).is_some()
                        || envelope_overlap_center(&span_a, &span_b, vehicle_length, half_width)
                            .is_some()
                    {
                        return Err(Error::Config(format!(
                            "protected paths of movements {:?} and {:?} come within vehicle \
                             envelopes while concurrently signaled (gates {:?} x {:?}); adjust \
                             junction geometry (radius/center offset/pocket/control)",
                            topology.movements[a.movement].key,
                            topology.movements[b.movement].key,
                            path_gates[i][gate_a].key,
                            path_gates[j][gate_b].key
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

fn stream_key(topology: &TopologyBuild, path: usize) -> String {
    let path_build = &topology.paths[path];
    let movement_key = &topology.movements[path_build.movement].key;
    if path_build.key == "path" {
        format!("stream.{movement_key}")
    } else {
        format!(
            "stream.{movement_key}.{}",
            path_build.key.trim_start_matches("path-")
        )
    }
}

/// catalog 路线表；环路让焦点路线成环并多次穿过同一机动门。
fn routes() -> Vec<RouteBuild> {
    let route = |id, exit_portal, edges: &[&str], focus| RouteBuild {
        id,
        exit_portal,
        edges: edges.iter().map(|edge| (*edge).to_owned()).collect(),
        focus,
    };
    vec![
        route(
            "route-w-through",
            "portal-loop-to-s",
            &["loop-sw-i1", "w-in-i1", "w-e.i1", "e-out-i1", "loop-es-i1"],
            false,
        ),
        route(
            "route-w-left-waiting",
            "portal-loop-to-e",
            &[
                "loop-sw-i0",
                "w-in-i0",
                "w-n.i0",
                "w-n.i1",
                "w-n.i2",
                "n-out",
                "loop-ne-i0",
            ],
            false,
        ),
        route(
            "route-w-through-circuit",
            "portal-loop-to-s",
            &[
                "loop-sw-i0",
                "w-in-i0",
                "w-e.i0",
                "e-out-i0",
                "loop-es-i0",
                "s-in",
                "s-n.i0",
                "n-out",
                "loop-ne-i1",
                "e-in-i1",
                "e-s.i0",
                "s-out",
                "loop-sw-i0",
                "w-in-i0",
                "w-e.i0",
                "e-out-i0",
                "loop-es-i0",
            ],
            true,
        ),
        route(
            "route-e-through",
            "portal-loop-to-n",
            &["loop-ne-i0", "e-in-i0", "e-w.i0", "w-out-i0", "loop-wn-i0"],
            false,
        ),
        route(
            "route-e-left",
            "portal-loop-to-w",
            &["loop-ne-i1", "e-in-i1", "e-s.i0", "s-out", "loop-sw-i0"],
            false,
        ),
        route(
            "route-e-through-lane1",
            "portal-loop-to-n",
            &["loop-ne-i1", "e-in-i1", "e-w.i1", "w-out-i1", "loop-wn-i1"],
            false,
        ),
        route(
            "route-n-permissive-left",
            "portal-loop-to-s",
            &["loop-wn-i0", "n-in", "n-e.i0", "e-out-i0", "loop-es-i0"],
            false,
        ),
        route(
            "route-n-left-circuit",
            "portal-loop-to-s",
            &[
                "loop-wn-i1",
                "n-in",
                "n-e.i0",
                "e-out-i0",
                "loop-es-i0",
                "s-in",
                "s-n.i0",
                "n-out",
                "loop-ne-i0",
                "e-in-i0",
                "e-w.i0",
                "w-out-i0",
                "loop-wn-i0",
                "n-in",
                "n-e.i0",
                "e-out-i0",
                "loop-es-i0",
            ],
            true,
        ),
        route(
            "route-s-through",
            "portal-loop-to-e",
            &["loop-es-i0", "s-in", "s-n.i0", "n-out", "loop-ne-i0"],
            false,
        ),
        route(
            "route-s-mix",
            "portal-loop-to-w",
            &[
                "loop-es-i1",
                "s-in",
                "s-n.i0",
                "n-out",
                "loop-ne-i1",
                "e-in-i1",
                "e-s.i0",
                "s-out",
                "loop-sw-i0",
            ],
            false,
        ),
        route(
            "route-s-n-w-circuit",
            "portal-loop-to-n",
            &[
                "loop-es-i1",
                "s-in",
                "s-n.i0",
                "n-out",
                "loop-ne-i0",
                "e-in-i0",
                "e-w.i0",
                "w-out-i0",
                "loop-wn-i0",
                "n-in",
                "n-w.i0",
                "w-out-i1",
                "loop-wn-i1",
            ],
            false,
        ),
    ]
}

fn portals() -> Vec<PortalBuild> {
    let lane = |edge: &str, choices: &[(&'static str, u64)]| PortalLaneBuild {
        edge: edge.to_owned(),
        choices: choices.to_vec(),
    };
    vec![
        PortalBuild {
            id: "portal-loop-to-w",
            lanes: vec![
                lane(
                    "loop-sw-i0",
                    &[
                        ("route-w-left-waiting", 50),
                        ("route-w-through-circuit", 50),
                    ],
                ),
                lane("loop-sw-i1", &[("route-w-through", 100)]),
            ],
        },
        PortalBuild {
            id: "portal-loop-to-e",
            lanes: vec![
                lane("loop-ne-i0", &[("route-e-through", 100)]),
                lane(
                    "loop-ne-i1",
                    &[("route-e-left", 50), ("route-e-through-lane1", 50)],
                ),
            ],
        },
        PortalBuild {
            id: "portal-loop-to-n",
            lanes: vec![
                lane("loop-wn-i0", &[("route-n-permissive-left", 100)]),
                lane("loop-wn-i1", &[("route-n-left-circuit", 100)]),
            ],
        },
        PortalBuild {
            id: "portal-loop-to-s",
            lanes: vec![
                lane("loop-es-i0", &[("route-s-through", 100)]),
                lane(
                    "loop-es-i1",
                    &[("route-s-mix", 50), ("route-s-n-w-circuit", 50)],
                ),
            ],
        },
    ]
}

/// 每条 catalog 路线必须边边相继且从某条 portal 环路车道出发。相继 = 车道后继
/// 连通，或相邻两边是同一机动路径的顺次边（涉及 internal 边的转移不写后继）。
fn validate_routes(topology: &TopologyBuild) -> Result<(), Error> {
    let portal_edges: BTreeSet<&str> = topology
        .portals
        .iter()
        .flat_map(|portal| portal.lanes.iter().map(|lane| lane.edge.as_str()))
        .collect();
    let mut path_transitions: BTreeSet<(&str, &str)> = topology
        .paths
        .iter()
        .flat_map(|path| {
            path.edges
                .windows(2)
                .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        })
        .collect();
    for merge in &topology.merges {
        for lane in 0..2 {
            path_transitions.insert((&merge.approaches[lane], &merge.tapers[lane]));
            path_transitions.insert((&merge.tapers[lane], &merge.exit));
        }
    }
    for route in &topology.routes {
        let entry_edge = route.edges.first().expect("non-empty route");
        if !portal_edges.contains(entry_edge.as_str()) {
            return Err(Error::Config(format!(
                "route {:?} does not start on a portal loop edge",
                route.id
            )));
        }
        for pair in route.edges.windows(2) {
            let from = topology.edge(&pair[0]).ok_or_else(|| {
                Error::Config(format!(
                    "route {:?} references unknown edge {:?}",
                    route.id, pair[0]
                ))
            })?;
            let connected = from.successors.iter().any(|next| next == &pair[1])
                || path_transitions.contains(&(pair[0].as_str(), pair[1].as_str()));
            if !connected {
                return Err(Error::Config(format!(
                    "route {:?} is disconnected between {:?} and {:?}",
                    route.id, pair[0], pair[1]
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_protected_crossings_are_rejected() {
        let config = JunctionConfig::parse(include_str!(
            "../../../examples/config/v0.1-complex-junction.toml"
        ))
        .unwrap();
        let mut topology = build_topology(&config).unwrap();
        let west = topology.waiting_zone_path;
        let east = topology
            .paths
            .iter()
            .position(|path| topology.movements[path.movement].key == "e-s")
            .unwrap();
        // 注入同相位保护左转的真实交叉辖段，直接覆盖生成器的生产几何守卫。
        topology.paths[west].segment_samples[2] = vec![[0.0, 40.0], [0.0, -30.0]];
        assert!(
            crossing(
                &topology.paths[west].segment_samples[2],
                &topology.paths[east].segment_samples[0],
            )
            .is_some()
        );
        let error = add_zones_and_streams(&mut topology, &config).unwrap_err();
        assert!(error.to_string().contains("protected paths"));
    }

    #[test]
    fn concurrent_protected_envelopes_use_published_length_and_width() {
        let mut config = JunctionConfig::parse(include_str!(
            "../../../examples/config/v0.1-complex-junction.toml"
        ))
        .unwrap();
        // 配置的车型长于小客车道路的 6.1 m，上限取它的规范毫米值。
        config.profile.length_meters = 6.100_51;
        config.profile.width_m = Some(2.000_51);
        for (x, y) in [(1_006.100_75, 1_000.0), (1_000.0, 1_002.000_75)] {
            let mut topology = build_topology(&config).unwrap();
            let west = topology.waiting_zone_path;
            let east = topology
                .paths
                .iter()
                .position(|path| topology.movements[path.movement].key == "e-s")
                .unwrap();
            // 两条曲线分离；分别沿纵向或横向在毫米量化后产生 0.25 mm 包络重叠。
            topology.paths[west].segment_samples[2] = vec![[999.0, 1_000.0], [1_000.0, 1_000.0]];
            topology.paths[east].segment_samples[0] = vec![[x, y], [x + 1.0, y]];
            let error = add_zones_and_streams(&mut topology, &config).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("protected paths of movements \"w-n\" and \"e-s\"")
            );
        }
    }
}
