//! 街景的陪衬：沿街和街区里的楼、行道树。它们不来自路网，也不影响交通，
//! 位置由固定种子算出，同一张路网每次都相同。
use bevy_math::{Vec2, Vec3};

use super::{
    super::random::Random,
    Setting, line,
    roads::{Roads, WALK},
    surface::Surface,
};

const FLOOR: f32 = 3.4;
const WINDOW_PITCH: f32 = 3.3;
/// 行道树的间距（米）。
const TREE_PITCH: f32 = 13.5;
/// 行道树从街段起点多远处种起，离人行道外沿多远；树冠半径在两个数之间随机取（米）。
const FIRST_TREE: f32 = 6.0;
const TREE_INSET: f32 = 1.0;
const STREET_TREE: [f32; 2] = [1.5, 2.0];
/// 分隔带上的树同样如此；半宽不到 `PLANTED` 的不种。
const FIRST_MEDIAN_TREE: f32 = 5.0;
const MEDIAN_TREE: [f32; 2] = [1.3, 1.7];
const PLANTED: f32 = 1.6;
/// 门洞的半宽与高（米）。
const GATE: Vec2 = Vec2::new(2.3, 3.4);

/// 示例指定位置的一栋楼，有对着路的门洞。
#[derive(Clone, Debug)]
pub(crate) struct Landmark {
    pub middle: Vec2,
    /// 一边的方向；`half` 先是沿它的半边长，再是另一个方向的。
    pub along: Vec2,
    pub half: Vec2,
    pub height: f32,
    pub gates: Vec<Gate>,
    /// 屋顶上写一个「P」。
    pub is_car_park: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Gate {
    /// 门前路上的一点。
    pub road: Vec3,
    /// 从那里进门的方向。
    pub into: Vec3,
    pub is_exit: bool,
}

impl Landmark {
    /// 从门前的路走到门口有多远。
    pub fn reach(&self, gate: &Gate) -> f32 {
        let from = self.middle - Vec2::new(gate.road.x, gate.road.z);
        let into = Vec2::new(gate.into.x, gate.into.z);
        let across = Vec2::new(-self.along.y, self.along.x);
        let depth = [(self.along, self.half.x), (across, self.half.y)]
            .into_iter()
            .map(|(axis, half)| into.dot(axis).abs() * half);
        from.dot(into) - depth.fold(0.0, f32::max)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tree {
    pub at: Vec3,
    /// 树冠半径。
    pub size: f32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct City {
    pub buildings: Surface,
    /// 夜里亮着的窗。
    pub windows: Surface,
    pub gates: Surface,
    /// 屋顶上的字；夜里和门洞一样亮着。
    pub signs: Surface,
    /// 空地上的树。
    pub trees: Vec<Tree>,
    /// 沿路的树，路改了就跟着换。
    pub street_trees: Vec<Tree>,
}

/// 哪些地面已经被占用；每格 1 米。
struct Ground {
    low: Vec2,
    columns: usize,
    rows: usize,
    taken: Vec<bool>,
}

impl Ground {
    fn new(low: Vec2, high: Vec2) -> Self {
        let size = (high - low).ceil();
        let (columns, rows) = (size.x as usize + 1, size.y as usize + 1);
        Self {
            low,
            columns,
            rows,
            taken: vec![false; columns * rows],
        }
    }

    fn index(&self, point: Vec2) -> Option<usize> {
        let at = point - self.low;
        let (column, row) = (at.x as usize, at.y as usize);
        (at.x >= 0.0 && at.y >= 0.0 && column < self.columns && row < self.rows)
            .then(|| row * self.columns + column)
    }

    fn take_surface(&mut self, surface: &Surface) {
        for [a, b, c] in surface.triangles() {
            let reach = a.distance(b).max(a.distance(c)).max(b.distance(c));
            let count = (reach / 0.7).ceil().max(1.0) as usize;
            for u in 0..=count {
                for v in 0..=count - u {
                    let (u, v) = (u as f32 / count as f32, v as f32 / count as f32);
                    let point = a + (b - a) * u + (c - a) * v;
                    if let Some(index) = self.index(Vec2::new(point.x, point.z)) {
                        self.taken[index] = true;
                    }
                }
            }
        }
    }

    /// 矩形内每隔不到 1 米的点。
    fn cells(&self, lot: &Lot, margin: f32) -> Vec<Option<usize>> {
        let half = lot.half + margin;
        let count = (half * 2.0 / 0.9).ceil();
        let across = Vec2::new(-lot.along.y, lot.along.x);
        (0..=count.x as usize)
            .flat_map(|u| (0..=count.y as usize).map(move |v| Vec2::new(u as f32, v as f32)))
            .map(|step| {
                let at = (step / count * 2.0 - 1.0) * half;
                self.index(lot.middle + lot.along * at.x + across * at.y)
            })
            .collect()
    }

    /// 空着就占下来。
    fn claim(&mut self, lot: &Lot, margin: f32) -> bool {
        let is_free = |cell: &Option<usize>| cell.is_some_and(|index| !self.taken[index]);
        if !self.cells(lot, margin).iter().all(is_free) {
            return false;
        }
        for index in self.cells(lot, 0.0).into_iter().flatten() {
            self.taken[index] = true;
        }
        true
    }
}

/// 一栋楼的占地：`along` 是临街一边的方向。
struct Lot {
    middle: Vec2,
    along: Vec2,
    half: Vec2,
}

fn lift(point: Vec2, y: f32) -> Vec3 {
    Vec3::new(point.x, y, point.y)
}

impl Lot {
    /// 两个方向上的半边长。
    fn sides(&self) -> (Vec3, Vec3) {
        let across = Vec2::new(-self.along.y, self.along.x);
        (
            lift(self.along * self.half.x, 0.0),
            lift(across * self.half.y, 0.0),
        )
    }
}

/// 在 `low` 到 `high` 的范围里布置楼和树。`roads` 的第一张是现在的路，后面的以后才有，
/// 楼同样不能挡在上面。
pub(crate) fn build(roads: &[&Roads], low: Vec2, high: Vec2, setting: &Setting) -> City {
    let mut city = City {
        street_trees: street_trees(roads[0]),
        ..City::default()
    };
    let mut random = Random::new(0x2545_f491);
    let mut ground = Ground::new(low, high);
    for roads in roads {
        for surface in [&roads.asphalt, &roads.walks] {
            ground.take_surface(surface);
        }
    }
    for landmark in setting.landmarks {
        city.landmark(landmark, &mut ground, &mut random);
    }
    for roads in roads {
        city.line_streets(roads, setting.tallest, &mut ground, &mut random);
    }
    // 剩下的空地由外向里随机试放，先楼后树。
    let area = (high - low).element_product();
    for _ in 0..(area / 200.0) as usize {
        let lot = Lot {
            middle: Vec2::new(random.between(low.x, high.x), random.between(low.y, high.y)),
            along: Vec2::X,
            half: Vec2::new(random.between(7.0, 18.0), random.between(7.0, 18.0)),
        };
        let is_tall = random.next() < 0.12;
        let height = if is_tall {
            random.between(30.0, 54.0)
        } else {
            random.between(8.0, 20.0)
        };
        if ground.claim(&lot, 8.0) {
            city.tower(&lot, height.min(setting.tallest), &mut random);
        }
    }
    for _ in 0..(area / 300.0) as usize {
        let at = Vec2::new(random.between(low.x, high.x), random.between(low.y, high.y));
        let size = random.between(1.6, 3.1);
        let lot = Lot {
            middle: at,
            along: Vec2::X,
            half: Vec2::splat(size),
        };
        if ground.claim(&lot, 1.5) {
            let at = Vec3::new(at.x, 0.0, at.y);
            city.trees.push(Tree { at, size });
        }
    }
    city
}

/// 人行道和分隔带上的树。停车位和坡道旁边不种。
pub(crate) fn street_trees(roads: &Roads) -> Vec<Tree> {
    let mut random = Random::new(0x9e37_79b9);
    let mut trees = Vec::new();
    for kerb in roads.kerbs.iter().filter(|kerb| !kerb.is_corner) {
        for along in spots(&kerb.line, FIRST_TREE) {
            let (at, ahead) = line::at(&kerb.line, along);
            let at = at + line::right_of(ahead) * kerb.side * (WALK - TREE_INSET);
            let is_clear =
                |(middle, radius): &(Vec3, f32)| middle.distance(at) > radius + WALK - TREE_INSET;
            if roads.clearings.iter().all(is_clear) {
                let size = random.between(STREET_TREE[0], STREET_TREE[1]);
                trees.push(Tree { at, size });
            }
        }
    }
    for (line, half) in roads.medians.iter().filter(|(_, half)| *half > PLANTED) {
        for along in spots(line, FIRST_MEDIAN_TREE) {
            let size = random
                .between(MEDIAN_TREE[0], MEDIAN_TREE[1])
                .min(half - 0.2);
            let at = line::at(line, along).0;
            trees.push(Tree { at, size });
        }
    }
    trees
}

/// 沿 `line` 每隔一段一棵，两端至少空出约 5 米。
fn spots(line: &[Vec3], first: f32) -> impl Iterator<Item = f32> {
    let last = line::length(line) - 5.0;
    (0..)
        .map(move |index| first + index as f32 * TREE_PITCH)
        .take_while(move |along| *along < last)
}

impl City {
    fn line_streets(
        &mut self,
        roads: &Roads,
        tallest: f32,
        ground: &mut Ground,
        random: &mut Random,
    ) {
        for kerb in roads.kerbs.iter().filter(|kerb| !kerb.is_corner) {
            let total = line::length(&kerb.line);
            let at = |along: f32, away: f32| {
                let near = line::slice(&kerb.line, along, along + 0.1);
                let ahead = (near.len() > 1).then(|| line::heading(&near, 0))?;
                Some((near[0] + line::right_of(ahead) * kerb.side * away, ahead))
            };
            // 离街段两端越远，楼可以越高。
            let mut along = random.between(0.0, 6.0);
            while along < total {
                let half = Vec2::new(random.between(7.5, 16.0), random.between(6.5, 11.0));
                let away = WALK + 3.5 + half.y + random.between(0.0, 2.0);
                let is_tall = random.next() < 0.16;
                let wanted = if is_tall {
                    random.between(26.0, 48.0)
                } else {
                    random.between(7.0, 16.0)
                };
                let from_end = along.min(total - along).max(0.0);
                if let Some((middle, ahead)) = at(along + half.x, away) {
                    let lot = Lot {
                        middle: Vec2::new(middle.x, middle.z),
                        along: Vec2::new(ahead.x, ahead.z),
                        half,
                    };
                    if random.next() > 0.1 && ground.claim(&lot, 1.5) {
                        let height = wanted.min(9.0 + from_end * 0.7).min(tallest);
                        self.tower(&lot, height, random);
                    }
                }
                along += half.x * 2.0 + random.between(3.0, 8.0);
            }
        }
    }

    fn landmark(&mut self, landmark: &Landmark, ground: &mut Ground, random: &mut Random) {
        let lot = Lot {
            middle: landmark.middle,
            along: landmark.along,
            half: landmark.half,
        };
        for index in ground.cells(&lot, 1.0).into_iter().flatten() {
            ground.taken[index] = true;
        }
        if landmark.is_car_park {
            self.body(&lot, landmark.height, random);
            let roof = lift(landmark.middle, landmark.height + 0.05);
            self.letter_p(roof, landmark.half.min_element() * 0.8);
        } else {
            self.tower(&lot, landmark.height, random);
        }
        for gate in &landmark.gates {
            let door = gate.road + gate.into * (landmark.reach(gate) - 0.08);
            let (u, up) = (line::right_of(gate.into) * GATE.x, Vec3::Y * GATE.y);
            let corners = [door - u, door + u, door + u + up, door - u + up];
            self.gates.polygon(&corners, -gate.into);
        }
    }

    /// 平放的字母 P，从南边看是正的；`size` 是字高的一半。
    fn letter_p(&mut self, middle: Vec3, size: f32) {
        // 坐标以 `size` 为单位：竖画在左边，上半部分是半圆的弯，笔画宽 0.24。
        let at = |x: f32, z: f32| middle + Vec3::new(x, 0.0, z) * size;
        let bowl = (0..=12).map(|step| {
            let angle = std::f32::consts::PI * (step as f32 / 12.0 - 0.5);
            at(
                0.1 + 0.45 * libm::cosf(angle),
                -0.45 + 0.45 * libm::sinf(angle),
            )
        });
        let strokes = [
            vec![at(-0.45, 1.0), at(-0.45, -1.0)],
            std::iter::once(at(-0.45, -0.9))
                .chain(bowl)
                .chain([at(-0.45, 0.0)])
                .collect(),
        ];
        for stroke in strokes {
            let [left, right] = [-0.12, 0.12].map(|aside| line::offset(&stroke, aside * size));
            self.signs.ribbon(&left, &right, 0.0);
        }
    }

    /// 一栋楼：主体，加屋顶上缩进的一层。
    fn tower(&mut self, lot: &Lot, height: f32, random: &mut Random) {
        self.body(lot, height, random);
        let (u, v) = lot.sides();
        let inset = random.between(0.40, 0.60);
        let roof = random.between(1.4, 3.0);
        let top = lift(lot.middle, height);
        self.buildings.block(top, u * inset, v * inset, roof);
    }

    fn body(&mut self, lot: &Lot, height: f32, random: &mut Random) {
        let (u, v) = lot.sides();
        let middle = lift(lot.middle, 0.0);
        self.buildings.block(middle, u, v, height);
        for (side, wall) in [(u, v), (-u, v), (v, u), (-v, u)] {
            self.light_windows(middle + side, side.normalize(), wall, height, random);
        }
    }

    /// 每层亮着的比例不同，成片而不均匀。
    fn light_windows(
        &mut self,
        face: Vec3,
        out: Vec3,
        wall: Vec3,
        height: f32,
        random: &mut Random,
    ) {
        let along = wall.normalize();
        let count = ((wall.length() * 2.0 - 2.0) / WINDOW_PITCH) as usize;
        let first = -(count.saturating_sub(1) as f32) * 0.5 * WINDOW_PITCH;
        for floor in 0..((height - 1.6) / FLOOR) as usize {
            let share = 0.10 + 0.34 * random.next() * random.next();
            for column in 0..count {
                if random.next() > share {
                    continue;
                }
                let middle = face
                    + out * 0.05
                    + along * (first + column as f32 * WINDOW_PITCH)
                    + Vec3::Y * (2.3 + floor as f32 * FLOOR);
                let (u, v) = (along * 0.85, Vec3::Y * 0.8);
                let corners = [
                    middle - u - v,
                    middle + u - v,
                    middle + u + v,
                    middle - u + v,
                ];
                self.windows.polygon(&corners, out);
            }
        }
    }
}
