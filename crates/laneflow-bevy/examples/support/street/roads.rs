//! 路面、路缘、中央分隔带和标线。
//!
//! 每条车道沿途向两侧看：旁边是同向车道就画分道线，是对向车道就画中心线或分隔带，
//! 什么都没有就是路边，砌路缘、铺人行道。路口的轮廓由各条臂的路边接起来，拐角处的
//! 路缘跟着最外侧的转弯路径走。
use std::collections::{BTreeSet, HashMap};

use bevy_math::{IVec2, Vec3};

use super::{
    line,
    plan::{Arm, Junction, Lane, Mouth, Plan, Turn},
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
/// 相邻的路面互相压住一点，避免露出缝隙。
const OVERLAP: f32 = 0.02;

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

#[derive(Debug, Default)]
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
}

pub(crate) fn build(plan: &Plan, width: f32) -> Roads {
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
    fn new(own: usize, points: &[Vec3], sign: f32, neighbours: &Neighbours, reach: f32) -> Self {
        let across: Vec<Vec3> = (0..points.len())
            .map(|index| line::right_of(line::heading(points, index)) * sign)
            .collect();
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
        let mut edges = [Vec::new(), Vec::new()];
        for (edge, sign) in edges.iter_mut().zip([-1.0, 1.0_f32]) {
            let flank = Flank::new(own, &points, sign, neighbours, WIDEST_MEDIAN + width);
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
                        let line = straighten(flank.shifted(from, to, |_| half));
                        self.kerbs.push(Kerb {
                            outer: line::offset(&line, sign * WALK),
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

    fn junction(&mut self, junction: &Junction, width: f32) {
        let half = width * 0.5;
        let mut outline = Vec::new();
        for (index, arm) in junction.arms.iter().enumerate() {
            for mouth in &arm.mouths {
                outline.extend([-half, half].map(|shift| mouth.at + arm.right * shift));
            }
            if junction.arms.len() > 1 {
                let next = &junction.arms[(index + 1) % junction.arms.len()];
                let line = corner(junction, arm, next, half);
                outline.extend(&line);
                let outer = corner_walk(&line, arm, next);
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

/// 从一条臂的右侧路边接到下一条臂的左侧路边。
fn corner(junction: &Junction, arm: &Arm, next: &Arm, half: f32) -> Vec<Vec3> {
    let (from, to) = (arm.corners(half)[1], next.corners(half)[0]);
    let (last, first) = (&arm.mouths[arm.mouths.len() - 1], &next.mouths[0]);
    let hugging = junction.crossings.iter().find(|crossing| {
        [(last.lane, first.lane), (first.lane, last.lane)].contains(&(crossing.from, crossing.to))
    });
    let mut line = vec![from];
    if let Some(crossing) = hugging {
        let mut path = crossing.line.clone();
        if crossing.from == first.lane {
            path.reverse();
        }
        let count = path.len();
        let bend = 1.0
            - line::heading(&path, 0)
                .dot(line::heading(&path, count - 1))
                .max(0.0);
        let total = line::length(&path);
        let mut travelled = 0.0;
        for index in 1..count - 1 {
            travelled += path[index].distance(path[index - 1]);
            let ends = (travelled.min(total - travelled) / 8.0).min(1.0);
            let away = half + CORNER_ROOM * bend * ends * ends * (3.0 - 2.0 * ends);
            line.push(path[index] + line::right_of(line::heading(&path, index)) * away * -1.0);
        }
    } else if let Some(meet) = meeting(from, arm.out, to, next.out) {
        // 没有贴边的转弯路径：两条路边延长线的交点处取圆角。
        let (a, b) = ((from - meet).dot(arm.out), (to - meet).dot(next.out));
        let reach = 12.0_f32.min(a).min(b).max(0.0);
        let (start, end) = (meet + arm.out * reach, meet + next.out * reach);
        line.extend((0..=10).map(|step| {
            let t = step as f32 / 10.0;
            start.lerp(meet, t).lerp(meet.lerp(end, t), t)
        }));
    }
    line.push(to);
    line::tidy(line)
}

/// 两条直线在水平面内的交点。
fn meeting(a: Vec3, along: Vec3, b: Vec3, other: Vec3) -> Option<Vec3> {
    let cross = along.x * other.z - along.z * other.x;
    let gap = b - a;
    (cross.abs() > 0.2).then(|| a + along * ((gap.x * other.z - gap.z * other.x) / cross))
}

/// 拐角人行道的外侧边线，两头与路段的人行道对齐。
fn corner_walk(line: &[Vec3], arm: &Arm, next: &Arm) -> Vec<Vec3> {
    let last = line.len() - 1;
    let mut outer = line::offset(line, -WALK);
    outer[0] = line[0] + arm.right * WALK;
    outer[last] = line[last] - next.right * WALK;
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
