//! 街景的陪衬：沿街和街区里的楼、行道树。它们不来自路网，也不影响交通，
//! 位置由固定种子算出，同一张路网每次都相同。
use bevy_math::{Vec2, Vec3};

use super::{
    super::random::Random,
    line,
    roads::{Roads, WALK},
    surface::Surface,
};

const FLOOR: f32 = 3.4;
const WINDOW_PITCH: f32 = 3.3;
/// 行道树的间距（米）。
const TREE_PITCH: f32 = 13.5;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tree {
    pub at: Vec3,
    /// 树冠半径。
    pub size: f32,
}

#[derive(Debug, Default)]
pub(crate) struct City {
    pub buildings: Surface,
    /// 夜里亮着的窗。
    pub windows: Surface,
    pub trees: Vec<Tree>,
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

/// 在 `low` 到 `high` 的范围里布置楼和树。
pub(crate) fn build(roads: &Roads, low: Vec2, high: Vec2) -> City {
    let mut city = City::default();
    let mut random = Random::new(0x2545_f491);
    let mut ground = Ground::new(low, high);
    for surface in [&roads.asphalt, &roads.walks] {
        ground.take_surface(surface);
    }
    city.line_streets(roads, &mut ground, &mut random);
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
            city.tower(&lot, height, &mut random);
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

impl City {
    fn line_streets(&mut self, roads: &Roads, ground: &mut Ground, random: &mut Random) {
        for kerb in roads.kerbs.iter().filter(|kerb| !kerb.is_corner) {
            let total = line::length(&kerb.line);
            let at = |along: f32, away: f32| {
                let near = line::slice(&kerb.line, along, along + 0.1);
                let ahead = (near.len() > 1).then(|| line::heading(&near, 0))?;
                Some((near[0] + line::right_of(ahead) * kerb.side * away, ahead))
            };
            let mut along = 6.0;
            while along < total - 5.0 {
                if let Some((at, _)) = at(along, WALK - 1.0) {
                    let size = random.between(1.5, 2.0);
                    self.trees.push(Tree { at, size });
                }
                along += TREE_PITCH;
            }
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
                        self.tower(&lot, wanted.min(9.0 + from_end * 0.7), random);
                    }
                }
                along += half.x * 2.0 + random.between(3.0, 8.0);
            }
        }
        for (line, half) in roads.medians.iter().filter(|(_, half)| *half > 1.6) {
            let total = line::length(line);
            let mut along = 5.0;
            while along < total - 4.0 {
                let size = random.between(1.3, 1.7).min(half - 0.2);
                let at = line::slice(line, along, along + 0.1)[0];
                self.trees.push(Tree { at, size });
                along += TREE_PITCH;
            }
        }
    }

    /// 一栋楼：主体，加屋顶上缩进的一层。
    fn tower(&mut self, lot: &Lot, height: f32, random: &mut Random) {
        let (along, across) = (lot.along, Vec2::new(-lot.along.y, lot.along.x));
        let lift = |point: Vec2, y: f32| Vec3::new(point.x, y, point.y);
        let (u, v) = (
            lift(along * lot.half.x, 0.0),
            lift(across * lot.half.y, 0.0),
        );
        let middle = lift(lot.middle, 0.0);
        self.buildings.block(middle, u, v, height);
        let inset = random.between(0.40, 0.60);
        let roof = random.between(1.4, 3.0);
        self.buildings
            .block(middle + Vec3::Y * height, u * inset, v * inset, roof);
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
