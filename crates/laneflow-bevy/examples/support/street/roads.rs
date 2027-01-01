//! 路面、路缘、中央分隔带和标线。
//!
//! 每条车道沿途向两侧看：旁边是同向车道就画分道线，是对向车道就画中心线或分隔带，
//! 什么都没有就是路边，砌路缘、铺人行道。路口的轮廓由各条臂的路边接起来，拐角处的
//! 路缘跟着最外侧的转弯路径走。
use std::collections::{BTreeSet, HashMap};

use bevy_math::{IVec2, Vec3};

use super::{
    super::vehicle_body::VehicleBody,
    city::{Gate, Landmark},
    line,
    plan::{Arm, Bay, Junction, Lane, Mouth, Plan, Turn},
    surface::Surface,
};

pub(crate) const ROAD_Y: f32 = 0.03;
pub(crate) const PAINT_Y: f32 = 0.05;
pub(crate) const KERB_Y: f32 = 0.16;
/// 分隔带比人行道高一点：两者相接处不会重叠在同一高度上。
const ISLAND_Y: f32 = KERB_Y + 0.02;
pub(crate) const WALK: f32 = 4.2;
/// 沿车道每隔多远向两侧看一次（米）。
const STEP: f32 = 2.5;
/// 分隔带最宽多少；更远的车道属于另一条路。
const WIDEST_MEDIAN: f32 = 14.0;
/// 空隙不足这么宽时画双线，不砌分隔带。
const NARROWEST_MEDIAN: f32 = 0.9;
/// 分隔带端头离路口的距离，留给转弯的车。
const NOSE_SETBACK: f32 = 3.0;
/// 分隔带与车道边线之间的距离。
const MEDIAN_MARGIN: f32 = 0.25;
/// 停止线之前这么长的分道线画实线。
const SOLID: f32 = 26.0;
/// 拐角的路缘比转弯车道的边线再让出一些，车身内侧才不会压上去。
const CORNER_ROOM: f32 = 0.45;
/// 按这样大小的车检查拐角够不够宽：车长与车身半宽，不含后视镜（米）。示例里的车都是这个长度。
const CAR: f32 = 4.5;
const CAR_HALF: f32 = 0.91;
/// 车身与路缘之间至少留这么宽（米）。
const KERB_GAP: f32 = 0.06;
/// 驶出拐角后车身还要摆正，路段的路缘在这么长的距离内收回原位（米）。
const FLARE: f32 = 3.0;
/// 相邻的路面互相压住一点，避免露出缝隙。
const OVERLAP: f32 = 0.02;
/// 停车位外侧到路缘的距离、后面留下的人行道宽，以及两端斜着收回的长度（米）。
const BAY_ROOM: f32 = 0.2;
const BAY_WALK: f32 = 2.2;
const BAY_TAPER: f32 = 2.4;
/// 通向门洞的坡道有多宽（米）。
const DRIVE: f32 = 6.0;

/// 一段路缘。`side` 为 1 时人行道在折线右侧，为 -1 时在左侧。
#[derive(Clone, Debug)]
pub(crate) struct Kerb {
    pub line: Vec<Vec3>,
    /// 人行道外侧的边线，与 `line` 逐点对应。
    pub outer: Vec<Vec3>,
    pub side: f32,
    /// 在路口拐角处，不是路段的路边。
    pub is_corner: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Roads {
    pub asphalt: Surface,
    pub walks: Surface,
    pub islands: Surface,
    pub paint: Surface,
    pub kerbs: Vec<Kerb>,
    /// 分隔带的中线与半宽。
    pub medians: Vec<(Vec<Vec3>, f32)>,
    /// 每个路口的轮廓，与 `Plan::junctions` 一一对应。
    pub outlines: Vec<Vec<Vec3>>,
    /// 路缘为停车位或坡道断开的地方：中心与半径。这里不种树。
    pub clearings: Vec<(Vec3, f32)>,
    /// 有的拐角是为车身让出来的，只够原尺寸的车驶过。
    pub is_tight: bool,
}

/// 路缘向外让出的一段。里程沿路缘量，距离从路缘量起。
struct Recess {
    from: f32,
    to: f32,
    deep: f32,
    /// 两端斜着收回的长度。
    taper: f32,
    /// 后面留多宽的人行道。
    walk: f32,
}

pub(crate) fn build(plan: &Plan, width: f32, landmarks: &[Landmark]) -> Roads {
    let mut roads = Roads::default();
    let neighbours = Neighbours::new(&plan.lanes);
    let mut touches = vec![[false; 2]; plan.lanes.len()];
    for mouth in plan
        .junctions
        .iter()
        .flat_map(|one| &one.arms)
        .flat_map(|arm| &arm.mouths)
    {
        touches[mouth.lane][usize::from(mouth.is_entry)] = true;
    }
    for (index, lane) in plan.lanes.iter().enumerate() {
        if !lane.is_inner {
            roads.lane(plan, index, &neighbours, touches[index], width);
        }
    }
    for junction in &plan.junctions {
        roads.junction(junction, width);
    }
    for bay in &plan.bays {
        roads.bay(bay);
    }
    for landmark in landmarks {
        for gate in &landmark.gates {
            roads.drive(gate, landmark.reach(gate));
        }
    }
    let kerbs = std::mem::take(&mut roads.kerbs);
    for kerb in &kerbs {
        roads.kerb(kerb);
    }
    roads.kerbs = kerbs;
    roads
}

/// 车道某一侧沿途是什么。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    /// 路边。
    Edge,
    /// 紧邻的同向车道。
    Lane,
    /// 紧邻的对向车道。
    Oncoming,
    /// 隔着分隔带的另一条车道。
    Median,
    /// 与另一条车道重叠：汇入、分流处。
    Shared,
}

/// 分隔带的一端。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tip {
    /// 与下一段分隔带相接。
    Joined,
    /// 靠近路口：让出转弯的位置，做成圆头。
    Junction,
    /// 两条路从这里分开：在两侧的人行道之间收成圆头。
    Fork,
}

/// 向一侧看到的最近车道：横向距离、编号、是否同向。
#[derive(Clone, Copy, Debug)]
struct Seen {
    lane: usize,
    away: f32,
    is_same_way: bool,
}

/// 路段车道的空间索引。
struct Neighbours {
    cells: HashMap<IVec2, Vec<(usize, Vec3, Vec3)>>,
}

impl Neighbours {
    const CELL: f32 = 16.0;

    fn cell(point: Vec3) -> IVec2 {
        IVec2::new(
            (point.x / Self::CELL).floor() as i32,
            (point.z / Self::CELL).floor() as i32,
        )
    }

    fn new(lanes: &[Lane]) -> Self {
        let mut cells: HashMap<IVec2, Vec<_>> = HashMap::new();
        for (index, lane) in lanes.iter().enumerate().filter(|(_, lane)| !lane.is_inner) {
            for pair in line::resample(&lane.line, STEP).windows(2) {
                let cell = Self::cell((pair[0] + pair[1]) * 0.5);
                cells
                    .entry(cell)
                    .or_default()
                    .push((index, pair[0], pair[1]));
            }
        }
        Self { cells }
    }

    /// 从 `point` 沿水平方向 `side` 看到的第一条大致平行的车道。
    fn look(&self, own: usize, point: Vec3, ahead: Vec3, side: Vec3, reach: f32) -> Option<Seen> {
        let mut nearest: Option<Seen> = None;
        let count = (reach / Self::CELL).ceil() as i32;
        let start = Self::cell(point);
        for cell in
            (-count..=count).flat_map(|x| (-count..=count).map(move |z| start + IVec2::new(x, z)))
        {
            for &(lane, a, b) in self.cells.get(&cell).into_iter().flatten() {
                let along = (b - a).normalize_or_zero();
                if lane == own || along.dot(ahead).abs() < 0.9 {
                    continue;
                }
                // 线段两端各放宽 5 厘米：首尾对齐的车道也能互相看到。
                let (from, to) = ((a - point).dot(ahead), (b - point).dot(ahead));
                if from.min(to) > 0.05 || from.max(to) < -0.05 {
                    continue;
                }
                let share = (from / (from - to)).clamp(0.0, 1.0);
                let away = (a.lerp(b, share) - point).dot(side);
                if away > 0.1 && away <= reach && nearest.is_none_or(|seen| away < seen.away) {
                    nearest = Some(Seen {
                        lane,
                        away,
                        is_same_way: along.dot(ahead) > 0.0,
                    });
                }
            }
        }
        nearest
    }
}

fn classify(seen: Option<Seen>, width: f32) -> Side {
    match seen {
        None => Side::Edge,
        Some(seen) if seen.away < width * 0.7 => Side::Shared,
        Some(seen) if seen.away > width + NARROWEST_MEDIAN => Side::Median,
        Some(seen) if seen.is_same_way => Side::Lane,
        Some(_) => Side::Oncoming,
    }
}

/// 车道的一侧：沿途各段看到什么。
struct Flank {
    /// 车道中心线上的取样点，与各点处朝这一侧的单位向量。
    points: Vec<Vec3>,
    across: Vec<Vec3>,
    /// 相邻两个取样点之间看到的车道。
    seen: Vec<Option<Seen>>,
}

impl Flank {
    fn new(
        own: usize,
        points: &[Vec3],
        headings: &[Vec3],
        sign: f32,
        neighbours: &Neighbours,
        reach: f32,
    ) -> Self {
        let across = headings.iter().map(|ahead| line::right_of(*ahead) * sign);
        let across = across.collect();
        let seen = points
            .windows(2)
            .map(|pair| {
                let ahead = (pair[1] - pair[0]).normalize_or_zero();
                let side = line::right_of(ahead) * sign;
                neighbours.look(own, (pair[0] + pair[1]) * 0.5, ahead, side, reach)
            })
            .collect();
        Self {
            points: points.to_vec(),
            across,
            seen,
        }
    }

    /// 从 `from` 起看到同一条车道、情形也相同的一段到哪里为止。
    fn run(&self, from: usize, width: f32) -> usize {
        let key = |seen: Option<Seen>| (classify(seen, width), seen.map(|seen| seen.lane));
        let own = key(self.seen[from]);
        let same = self.seen[from..]
            .iter()
            .take_while(|seen| key(**seen) == own);
        from + same.count()
    }

    /// `from` 到 `to` 各取样点按与邻车道的距离平移后的位置。
    fn shifted(&self, from: usize, to: usize, shift: impl Fn(f32) -> f32) -> Vec<Vec3> {
        let away = |index: usize| self.seen[index].map_or(0.0, |seen| seen.away);
        (from..=to)
            .map(|index| {
                let (before, after) = (index.max(from + 1) - 1, index.min(to - 1));
                let away = (away(before) + away(after)) * 0.5;
                self.points[index] + self.across[index] * shift(away)
            })
            .collect()
    }
}

/// `points` 各点处的行进方向。首尾也看相接的那条车道，两条车道的边线才接得上。
fn headings(lanes: &[Lane], own: usize, points: &[Vec3]) -> Vec<Vec3> {
    let (first, last) = (points[0], points[points.len() - 1]);
    let beside = |end: Vec3, is_next: bool| {
        let others = lanes.iter().enumerate();
        let mut others = others.filter(|(index, lane)| *index != own && !lane.is_inner);
        others.find_map(|(_, lane)| {
            let line = &lane.line;
            let (touching, beyond) = if is_next {
                (line[0], line[1])
            } else {
                (line[line.len() - 1], line[line.len() - 2])
            };
            let ahead = (beyond - end).normalize_or_zero() * if is_next { 1.0 } else { -1.0 };
            let way = line::heading(points, if is_next { points.len() - 1 } else { 0 });
            (touching.distance(end) < 0.01 && ahead.dot(way) > 0.7)
                .then_some(end + (beyond - end).clamp_length_max(STEP))
        })
    };
    let around: Vec<Vec3> = std::iter::once(beside(first, false).unwrap_or(first))
        .chain(points.iter().copied())
        .chain([beside(last, true).unwrap_or(last)])
        .collect();
    let across = |index| {
        let span: Vec3 = around[index + 2] - around[index];
        Vec3::new(span.x, 0.0, span.z).normalize_or(Vec3::X)
    };
    (0..points.len()).map(across).collect()
}

impl Roads {
    fn lane(
        &mut self,
        plan: &Plan,
        own: usize,
        neighbours: &Neighbours,
        touches: [bool; 2],
        width: f32,
    ) {
        let half = width * 0.5;
        let points = line::resample(&plan.lanes[own].line, STEP);
        let headings = headings(&plan.lanes, own, &points);
        let mut edges = [Vec::new(), Vec::new()];
        for (edge, sign) in edges.iter_mut().zip([-1.0, 1.0_f32]) {
            let flank = Flank::new(
                own,
                &points,
                &headings,
                sign,
                neighbours,
                WIDEST_MEDIAN + width,
            );
            let mut from = 0;
            while from < flank.seen.len() {
                let to = flank.run(from, width);
                let kind = classify(flank.seen[from], width);
                // 两条车道之间的东西只画一次。
                let is_mine = flank.seen[from].is_none_or(|seen| {
                    if seen.is_same_way {
                        sign > 0.0
                    } else {
                        own < seen.lane
                    }
                });
                let ends = [
                    from == 0 && touches[0],
                    to == flank.seen.len() && touches[1],
                ];
                match kind {
                    Side::Edge => {
                        let line = flank.shifted(from, to, |_| half);
                        let outer = flank.shifted(from, to, |_| half + WALK);
                        let (line, outer) = thin(&line, &outer);
                        self.kerbs.push(Kerb {
                            outer,
                            line,
                            side: sign,
                            is_corner: false,
                        });
                    }
                    Side::Lane if is_mine => {
                        let line = straighten(flank.shifted(from, to, |away| away * 0.5));
                        self.divider(&line, plan.lanes[own].has_stop && ends[1]);
                    }
                    Side::Oncoming if is_mine => {
                        for apart in [-0.16, 0.16] {
                            let line = flank.shifted(from, to, |away| away * 0.5 + apart);
                            self.stripe(&straighten(line), 0.14);
                        }
                    }
                    Side::Median if is_mine => {
                        let near = flank.shifted(from, to, |_| half + MEDIAN_MARGIN);
                        let far = flank.shifted(from, to, |away| away - half - MEDIAN_MARGIN);
                        let (left, right) = if sign > 0.0 { (near, far) } else { (far, near) };
                        let is_edge = |at: usize| {
                            let seen = flank.seen.get(at);
                            seen.is_some_and(|seen| classify(*seen, width) == Side::Edge)
                        };
                        let forks = [from > 0 && is_edge(from - 1), is_edge(to)];
                        let tips = [0, 1].map(|end| match (ends[end], forks[end]) {
                            (true, _) => Tip::Junction,
                            (_, true) => Tip::Fork,
                            _ => Tip::Joined,
                        });
                        self.median(&left, &right, tips);
                    }
                    _ => {}
                }
                // 路面铺到两条车道的正中间。
                let is_open = matches!(kind, Side::Edge | Side::Shared);
                let reach = |away: f32| if is_open { half } else { away * 0.5 + OVERLAP };
                let part = flank.shifted(from, to, reach);
                edge.push((from, part));
                from = to;
            }
        }
        self.pave(edges);
    }

    /// 两侧各段的分界不同：在每个分界处断开，逐段铺设。
    fn pave(&mut self, [left, right]: [Vec<(usize, Vec<Vec3>)>; 2]) {
        for (from, part) in &left {
            for (other, opposite) in &right {
                let start = *from.max(other);
                let end = (from + part.len()).min(other + opposite.len());
                if end > start + 1 {
                    let (a, b) = thin(
                        &part[start - from..end - from],
                        &opposite[start - other..end - other],
                    );
                    self.asphalt.ribbon(&a, &b, ROAD_Y);
                }
            }
        }
    }

    /// 同向车道之间：临近停止线画实线，其余画虚线。
    fn divider(&mut self, line: &[Vec3], ends_at_stop: bool) {
        let total = line::length(line);
        let solid = if ends_at_stop { SOLID.min(total) } else { 0.0 };
        if solid > 0.0 {
            self.stripe(&line::slice(line, total - solid, total), 0.16);
        }
        for dash in line::dashes(&line::slice(line, 0.0, total - solid), 3.0, 5.0) {
            self.stripe(&dash, 0.16);
        }
    }

    fn stripe(&mut self, line: &[Vec3], wide: f32) {
        if line.len() > 1 {
            let (left, right) = (
                line::offset(line, -wide * 0.5),
                line::offset(line, wide * 0.5),
            );
            self.paint.ribbon(&left, &right, PAINT_Y);
        }
    }

    /// 左右两条边线之间的分隔带。
    fn median(&mut self, left: &[Vec3], right: &[Vec3], tips: [Tip; 2]) {
        // 每次截去末尾再掉头，两次之后次序不变。
        let mut pairs: Vec<[Vec3; 2]> = left.iter().zip(right).map(|(a, b)| [*a, *b]).collect();
        for tip in [tips[1], tips[0]] {
            if tip == Tip::Junction {
                let half = pairs[pairs.len() - 1];
                trim(&mut pairs, NOSE_SETBACK + half[0].distance(half[1]) * 0.5);
            }
            pairs.reverse();
        }
        if pairs.len() < 2 {
            return;
        }
        let (left, right): (Vec<Vec3>, Vec<Vec3>) = pairs.iter().map(|[a, b]| (*a, *b)).unzip();
        let (left, right) = thin(&left, &right);
        let middle: Vec<Vec3> = left
            .iter()
            .zip(&right)
            .map(|(a, b)| (*a + *b) * 0.5)
            .collect();
        let nose = |index: usize, from: Vec3, ahead: Vec3| {
            let radius = from - middle[index];
            let around = ahead * radius.length();
            let at = middle[index];
            (0..=8).map(move |step| {
                let angle = std::f32::consts::PI * step as f32 / 8.0;
                at + radius * libm::cosf(angle) + around * libm::sinf(angle)
            })
        };
        let last = middle.len() - 1;
        let mut outline = left.clone();
        if tips[1] != Tip::Joined {
            outline.extend(nose(last, left[last], line::heading(&middle, last)));
        }
        outline.extend(right.iter().rev());
        if tips[0] != Tip::Joined {
            outline.extend(nose(0, right[0], -line::heading(&middle, 0)));
        }
        let outline = line::tidy(outline);
        self.islands.area(&outline, ISLAND_Y);
        let ring: Vec<Vec3> = outline.iter().chain(&outline[..1]).copied().collect();
        // 轮廓从左侧出发绕行，外侧始终在行进方向的左边。
        self.islands.wall(&ring, ISLAND_Y, |index| {
            -line::right_of(ring[index + 1] - ring[index])
        });
        let wide = (0..=last).map(|index| left[index].distance(right[index]));
        let half = wide.fold(f32::MAX, f32::min) * 0.5;
        self.medians.push((middle, half));
    }

    fn kerb(&mut self, kerb: &Kerb) {
        self.walks.ribbon(&kerb.line, &kerb.outer, KERB_Y);
        self.walks.wall(&kerb.line, KERB_Y, |index| {
            line::right_of(kerb.line[index + 1] - kerb.line[index]) * -kerb.side
        });
    }

    /// 路边的停车位：路缘向外让出一块，画上边框。
    fn bay(&mut self, bay: &Bay) {
        let [near, far, rear, _] = bay.corners;
        let Some((index, side)) = self.kerb_beside(near, far - near) else {
            return;
        };
        let kerb = &self.kerbs[index];
        let marks = [near, far, rear, bay.corners[3]].map(|corner| {
            let (along, _) = line::nearest(&kerb.line, corner);
            let (at, _) = line::at(&kerb.line, along);
            (along, (corner - at).dot(side))
        });
        let along = marks.map(|(along, _)| along);
        let deep = marks.iter().map(|(_, away)| *away).fold(0.0, f32::max);
        let recess = Recess {
            from: along.into_iter().fold(f32::MAX, f32::min),
            to: along.into_iter().fold(f32::MIN, f32::max),
            deep: deep + BAY_ROOM,
            taper: BAY_TAPER,
            walk: BAY_WALK,
        };
        self.recess(index, side, &recess);
        for (from, to) in [(0, 1), (1, 2), (2, 3), (3, 0)] {
            let ends = [bay.corners[from], bay.corners[to]];
            self.stripe(&ends, 0.12);
        }
    }

    /// 通向楼的坡道：路缘和人行道断开，路面一直铺到门口。
    fn drive(&mut self, gate: &Gate, reach: f32) {
        let Some((index, side)) = self.kerb_beside(gate.road, gate.into) else {
            return;
        };
        let kerb = &self.kerbs[index].line;
        let (along, _) = line::nearest(kerb, gate.road);
        let (at, _) = line::at(kerb, along);
        let deep = reach - (at - gate.road).dot(side);
        let recess = Recess {
            from: along - DRIVE * 0.5,
            to: along + DRIVE * 0.5,
            deep,
            taper: 0.0,
            walk: 0.0,
        };
        self.recess(index, side, &recess);
        let way = if gate.is_exit { -side } else { side };
        let middle = at + side * deep * 0.5;
        self.arrow(middle, way, &BTreeSet::from([Turn::Through]));
    }

    /// 从 `point` 朝 `way` 看过去的第一道路边，和垂直于它、朝外的方向。
    fn kerb_beside(&self, point: Vec3, way: Vec3) -> Option<(usize, Vec3)> {
        let kerbs = self.kerbs.iter().enumerate();
        let seen = kerbs
            .filter(|(_, kerb)| !kerb.is_corner)
            .filter_map(|(index, kerb)| {
                let (along, away) = line::nearest(&kerb.line, point);
                let side = line::right_of(line::at(&kerb.line, along).1) * kerb.side;
                (away < WALK && side.dot(way.normalize()) > 0.9).then_some((index, side, away))
            });
        let nearest = seen.min_by(|a, b| a.2.total_cmp(&b.2))?;
        Some((nearest.0, nearest.1))
    }

    /// 让一段路缘退到 `recess` 指定的深度，空出来的地方铺上路面。这一段路要是直的。
    fn recess(&mut self, index: usize, side: Vec3, recess: &Recess) {
        let kerb = &mut self.kerbs[index];
        let Recess {
            from,
            to,
            deep,
            taper,
            walk,
        } = *recess;
        let (start, end) = (from - taper, to + taper);
        let at = |along: f32| line::at(&kerb.line, along).0;
        let ends = [start, from, to, end].map(at);
        let knots = [
            (ends[0], ends[0] + side * WALK),
            (
                ends[1] + side * deep,
                ends[1] + side * WALK.max(deep + walk),
            ),
            (
                ends[2] + side * deep,
                ends[2] + side * WALK.max(deep + walk),
            ),
            (ends[3], ends[3] + side * WALK),
        ];
        let mut travelled = 0.0;
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for (index, pair) in kerb
            .line
            .iter()
            .copied()
            .zip(kerb.outer.iter().copied())
            .enumerate()
        {
            if index > 0 {
                travelled += kerb.line[index].distance(kerb.line[index - 1]);
            }
            if travelled < start - 0.01 {
                before.push(pair);
            } else if travelled > end + 0.01 {
                after.push(pair);
            }
        }
        (kerb.line, kerb.outer) = before.into_iter().chain(knots).chain(after).unzip();
        let inside = side * -OVERLAP;
        let outline = [ends[0] + inside, ends[3] + inside, knots[2].0, knots[1].0];
        self.asphalt
            .polygon(&outline.map(|corner| corner + Vec3::Y * ROAD_Y), Vec3::Y);
        let middle = (ends[0] + ends[3]) * 0.5;
        self.clearings.push((middle, (end - start) * 0.5 + 1.0));
    }

    fn junction(&mut self, junction: &Junction, width: f32) {
        let half = width * 0.5;
        let mut outline = Vec::new();
        for (index, arm) in junction.arms.iter().enumerate() {
            for mouth in &arm.mouths {
                outline.extend([-half, half].map(|shift| mouth.at + arm.right * shift));
            }
            if junction.arms.len() > 1 {
                let next = &junction.arms[(index + 1) % junction.arms.len()];
                let (line, moved) = corner(junction, arm, next, half);
                outline.extend(&line);
                self.is_tight |= moved.is_some();
                let moved = moved.unwrap_or_default();
                let outer = corner_walk(&line, moved, arm, next);
                self.flare(line[0], arm.right * moved[0]);
                self.flare(line[line.len() - 1], next.right * -moved[1]);
                self.kerbs.push(Kerb {
                    line,
                    outer,
                    side: -1.0,
                    is_corner: true,
                });
            }
        }
        let outline = line::tidy(outline);
        self.asphalt.area(&outline, ROAD_Y);
        self.outlines.push(outline);
        for arm in &junction.arms {
            self.approach(arm, width);
            self.crosswalk(junction, arm, half);
        }
        for line in &junction.waiting {
            for side in [-1.0, 1.0] {
                for dash in line::dashes(&line::offset(line, side * (half - 0.1)), 0.6, 0.5) {
                    self.stripe(&dash, 0.14);
                }
            }
            let ahead = line::heading(line, line.len() - 1);
            self.bar(line[line.len() - 1] - ahead * 0.2, ahead, half - 0.1, 0.2);
        }
    }

    /// 拐角的路缘在路口边上向外让出 `moved`，让到了 `to`：相接的路段跟着让出，再逐渐收回原位。
    fn flare(&mut self, to: Vec3, moved: Vec3) {
        if moved == Vec3::ZERO {
            return;
        }
        let from = to - moved;
        let touching = |kerb: &&mut Kerb| {
            let ends = [kerb.line[0], kerb.line[kerb.line.len() - 1]];
            !kerb.is_corner && ends.iter().any(|end| end.distance(from) < 0.05)
        };
        let Some(kerb) = self.kerbs.iter_mut().find(touching) else {
            return;
        };
        let is_end = kerb.line[0].distance(from) >= 0.05;
        if is_end {
            kerb.line.reverse();
            kerb.outer.reverse();
        }
        let reach = FLARE.min(kerb.line[0].distance(kerb.line[1]) * 0.9);
        let share = reach / kerb.line[0].distance(kerb.line[1]);
        let [back, outer] = [&kerb.line, &kerb.outer].map(|line| line[0].lerp(line[1], share));
        kerb.line[0] = to;
        kerb.line.insert(1, back);
        kerb.outer.insert(1, outer);
        if is_end {
            kerb.line.reverse();
            kerb.outer.reverse();
        }
        let inside = moved.normalize() * -OVERLAP;
        let outline = [from + inside, back + inside, back, to];
        self.asphalt
            .polygon(&outline.map(|corner| corner + Vec3::Y * ROAD_Y), Vec3::Y);
    }

    /// 横在车道上的一条线。
    fn bar(&mut self, middle: Vec3, ahead: Vec3, half: f32, deep: f32) {
        let across = line::right_of(ahead) * half;
        self.stripe(&[middle - across, middle + across], deep);
    }

    fn approach(&mut self, arm: &Arm, width: f32) {
        // 没有信号灯、也没有直行车道的臂是丁字口的支路：画减速让行的双虚线。
        let is_side_road = !arm
            .entries()
            .any(|mouth| mouth.turns.contains(&Turn::Through));
        for mouth in arm.entries() {
            if mouth.is_signalled() {
                self.bar(mouth.at + arm.out * 0.4, -arm.out, width * 0.5 - 0.1, 0.4);
            } else if is_side_road {
                for depth in [0.2, 0.6] {
                    let at = mouth.at + arm.out * depth;
                    let across = arm.right * width * 0.5;
                    for dash in line::dashes(&[at - across, at + across], 0.6, 0.3) {
                        self.stripe(&dash, 0.2);
                    }
                }
            }
        }
        if arm.entries().any(|mouth| mouth.turns.len() < 3) {
            for mouth in arm.entries() {
                self.arrow(mouth.at + arm.out * 9.0, -arm.out, &mouth.turns);
            }
        }
    }

    fn crosswalk(&mut self, junction: &Junction, arm: &Arm, half: f32) {
        const FROM: f32 = 1.4;
        const TO: f32 = 4.8;
        let [first, last] = arm.corners(half);
        let mouth = first.dot(arm.out).min(last.dot(arm.out));
        // 斑马线与横向车流之间至少留出一个车身宽。
        let crossing = junction
            .arms
            .iter()
            .filter(|other| other.out.dot(arm.out).abs() < 0.7)
            .flat_map(|other| other.corners(half))
            .map(|corner| corner.dot(arm.out))
            .fold(f32::MIN, f32::max);
        if !arm.entries().any(Mouth::is_signalled) || mouth - TO < crossing + 2.0 {
            return;
        }
        let place = |lateral: f32, depth: f32| {
            arm.right * lateral + arm.out * (mouth - depth) + Vec3::Y * first.y
        };
        let (from, to) = (first.dot(arm.right) + 0.9, last.dot(arm.right) - 0.9);
        let count = ((to - from) / 0.95) as usize;
        for index in 0..=count {
            let lateral = from + (to - from) * index as f32 / count.max(1) as f32;
            self.stripe(&[place(lateral, FROM), place(lateral, TO)], 0.45);
        }
    }

    fn arrow(&mut self, at: Vec3, ahead: Vec3, turns: &BTreeSet<Turn>) {
        let right = line::right_of(ahead);
        let goes_through = turns.contains(&Turn::Through);
        let stem = if goes_through { 1.4 } else { 0.4 };
        self.stripe(&[at - ahead * 1.6, at + ahead * stem], 0.22);
        for turn in turns {
            let (way, from) = match turn {
                Turn::Through => (ahead, at + ahead * 1.4),
                Turn::Left | Turn::Right => {
                    let side = if *turn == Turn::Left { -right } else { right };
                    let way = (side + ahead * 0.35).normalize();
                    let from = at + ahead * if goes_through { -0.5 } else { 0.35 };
                    self.stripe(&[from, from + way * 0.8], 0.22);
                    (way, from + way * 0.8)
                }
            };
            let wing = line::right_of(way) * 0.42;
            let corners = [from - wing, from + wing, from + way * 1.3];
            self.paint
                .polygon(&corners.map(|corner| corner + Vec3::Y * PAINT_Y), Vec3::Y);
        }
    }
}

/// 从一条臂的右侧路边接到下一条臂的左侧路边。拐角为车身让出了位置时，另给出两端各向外让出多少。
fn corner(junction: &Junction, arm: &Arm, next: &Arm, half: f32) -> (Vec<Vec3>, Option<[f32; 2]>) {
    let (from, to) = (arm.corners(half)[1], next.corners(half)[0]);
    let (last, first) = (&arm.mouths[arm.mouths.len() - 1], &next.mouths[0]);
    let hugging = junction.crossings.iter().find(|crossing| {
        [(last.lane, first.lane), (first.lane, last.lane)].contains(&(crossing.from, crossing.to))
    });
    let mut inner = Vec::new();
    let mut moved = None;
    if let Some(crossing) = hugging {
        let is_inbound = crossing.from == first.lane;
        let mut swept = swept(&crossing.line, if is_inbound { 1.0 } else { -1.0 });
        let mut path = crossing.line.clone();
        if is_inbound {
            path.reverse();
            swept.reverse();
        }
        let count = path.len();
        let bend = 1.0
            - line::heading(&path, 0)
                .dot(line::heading(&path, count - 1))
                .max(0.0);
        let total = line::length(&path);
        let mut travelled = 0.0;
        let mut marks = Vec::with_capacity(count);
        let mut is_tight = false;
        for index in 0..count {
            travelled += path[index].distance(path[index.saturating_sub(1)]);
            let ends = (travelled.min(total - travelled) / 8.0).clamp(0.0, 1.0);
            let away = half + CORNER_ROOM * bend * ends * ends * (3.0 - 2.0 * ends);
            let need = swept[index] + KERB_GAP;
            is_tight |= need > away;
            marks.push((travelled, away.max(need)));
        }
        if is_tight {
            marks = eased(&marks);
            moved = Some([0, count - 1].map(|end| marks[end].1 - half));
        }
        for index in 1..count - 1 {
            let aside = line::right_of(line::heading(&path, index)) * marks[index].1;
            inner.push(path[index] - aside);
        }
    } else if let Some(meet) = meeting(from, arm.out, to, next.out) {
        // 没有贴边的转弯路径：两条路边延长线的交点处取圆角。
        let (a, b) = ((from - meet).dot(arm.out), (to - meet).dot(next.out));
        let reach = 12.0_f32.min(a).min(b).max(0.0);
        let (start, end) = (meet + arm.out * reach, meet + next.out * reach);
        inner.extend((0..=10).map(|step| {
            let t = step as f32 / 10.0;
            start.lerp(meet, t).lerp(meet.lerp(end, t), t)
        }));
    }
    let shift = moved.unwrap_or_default();
    let ends = [from + arm.right * shift[0], to - next.right * shift[1]];
    let line = ends[..1].iter().copied().chain(inner).chain([ends[1]]);
    (line::tidy(line.collect()), moved)
}

/// 去掉宽度里的细小起伏，又处处不比原来窄：先取前后一段内的最大值，再在同样长的一段内求平均。
/// 每一项是沿路径的位置和宽度。
fn eased(marks: &[(f32, f32)]) -> Vec<(f32, f32)> {
    /// 前后各看多远（米）。
    const REACH: f32 = 0.6;
    let near = |marks: &[(f32, f32)], at: f32| -> Vec<f32> {
        let is_near = |mark: &&(f32, f32)| (mark.0 - at).abs() <= REACH;
        marks.iter().filter(is_near).map(|mark| mark.1).collect()
    };
    let widest: Vec<(f32, f32)> = marks
        .iter()
        .map(|&(at, _)| (at, near(marks, at).into_iter().fold(0.0, f32::max)))
        .collect();
    let mean = |widths: Vec<f32>| widths.iter().sum::<f32>() / widths.len() as f32;
    marks
        .iter()
        .map(|&(at, _)| (at, mean(near(&widest, at))))
        .collect()
}

/// 一辆车沿 `path` 驶过拐角时，车身靠拐角的一侧离车道中心线最远多少，与 `path` 逐点对应。
/// `side` 为 1 时拐角在右侧，为 -1 时在左侧。后轮走在内侧，所以驶出后的一段也要算上：
/// 车头已经在路段上，车尾还在弯里。
fn swept(path: &[Vec3], side: f32) -> Vec<f32> {
    /// 每走多远看一次车身，车身每隔多远看一处（米）。
    const STEP: f32 = 0.5;
    const PARTS: u8 = 9;
    let last = path.len() - 1;
    // 中心线上的一点、行进方向，和归这一点管的前后范围。
    let marks: Vec<(Vec3, Vec3, f32)> = (0..=last)
        .map(|index| {
            let beside = [index.saturating_sub(1), last.min(index + 1)];
            let gaps = beside.map(|other| path[index].distance(path[other]));
            (
                path[index],
                line::heading(path, index),
                gaps[0].max(gaps[1]).max(STEP),
            )
        })
        .collect();
    let mut way = path.to_vec();
    way.push(path[last] + marks[last].1 * CAR * 2.0);
    let way = line::resample(&way, STEP);
    let mut body = VehicleBody::new(CAR);
    let mut most = vec![0.0_f32; path.len()];
    for (index, &front) in way.iter().enumerate() {
        let ahead = body.follow(front, line::heading(&way, index));
        let edge = front + line::right_of(ahead) * side * CAR_HALF;
        for part in 0..=PARTS {
            let point = edge - ahead * (CAR * f32::from(part) / f32::from(PARTS));
            for (most, &(at, along, reach)) in most.iter_mut().zip(&marks) {
                let gap = point - at;
                if gap.dot(along).abs() <= reach {
                    // 右侧的横向距离，与 `line::right_of` 同向。
                    *most = most.max((gap.z * along.x - gap.x * along.z) * side);
                }
            }
        }
    }
    most
}

/// 两条直线在水平面内的交点。
fn meeting(a: Vec3, along: Vec3, b: Vec3, other: Vec3) -> Option<Vec3> {
    let cross = along.x * other.z - along.z * other.x;
    let gap = b - a;
    (cross.abs() > 0.2).then(|| a + along * ((gap.x * other.z - gap.z * other.x) / cross))
}

/// 拐角人行道的外侧边线，两头与路段的人行道对齐。
/// 路缘两端让出了 `moved`，外侧边线不动，只是人行道变窄。
fn corner_walk(line: &[Vec3], moved: [f32; 2], arm: &Arm, next: &Arm) -> Vec<Vec3> {
    let last = line.len() - 1;
    let mut outer = line::offset(line, -WALK);
    outer[0] = line[0] + arm.right * (WALK - moved[0]);
    outer[last] = line[last] - next.right * (WALK - moved[1]);
    let Some(meet) = meeting(outer[0], arm.out, outer[last], next.out) else {
        return outer;
    };
    // 以外侧边线的交点为原点，沿两条臂的方向分解。
    let cross = arm.out.x * next.out.z - arm.out.z * next.out.x;
    let split = |point: Vec3| {
        let from = point - meet;
        [
            (from.x * next.out.z - from.z * next.out.x) / cross,
            (arm.out.x * from.z - arm.out.z * from.x) / cross,
        ]
    };
    if split(outer[0])[0] < 0.0 || split(outer[last])[1] < 0.0 {
        // 两条路段的人行道已经在拐角后面相遇：只补上路缘里面的一小块。
        let inner = meeting(line[0], arm.right, line[last], next.right);
        return vec![inner.unwrap_or(meet); line.len()];
    }
    for point in &mut outer {
        let [a, b] = split(*point);
        *point = meet + arm.out * a.max(0.0) + next.out * b.max(0.0);
    }
    outer
}

/// 从末尾截去 `distance` 长的一段。
fn trim(pairs: &mut Vec<[Vec3; 2]>, mut distance: f32) {
    let middle = |pair: [Vec3; 2]| (pair[0] + pair[1]) * 0.5;
    while let Some(end) = pairs.pop() {
        let Some(&before) = pairs.last() else {
            return;
        };
        let step = middle(before).distance(middle(end));
        if step > distance {
            let share = distance / step;
            pairs.push([0, 1].map(|side| end[side].lerp(before[side], share)));
            return;
        }
        distance -= step;
    }
}

/// 去掉直线上多余的点。
fn straighten(line: Vec<Vec3>) -> Vec<Vec3> {
    let keep = kept(&[&line]);
    keep.into_iter().map(|index| line[index]).collect()
}

fn thin(left: &[Vec3], right: &[Vec3]) -> (Vec<Vec3>, Vec<Vec3>) {
    let keep = kept(&[left, right]);
    (
        keep.iter().map(|&index| left[index]).collect(),
        keep.iter().map(|&index| right[index]).collect(),
    )
}

fn kept(lines: &[&[Vec3]]) -> Vec<usize> {
    let count = lines[0].len();
    let mut keep = vec![0];
    for index in 1..count.saturating_sub(1) {
        let last = keep[keep.len() - 1];
        let is_straight = lines.iter().all(|line| {
            let before = (line[index] - line[last]).normalize_or_zero();
            let after = (line[index + 1] - line[index]).normalize_or_zero();
            before.dot(after) > 0.999_999
        });
        if !is_straight {
            keep.push(index);
        }
    }
    keep.push(count - 1);
    keep
}
