//! 三角形的收集器。每个三角形各有自己的法线，棱角分明。
use bevy_math::{Vec2, Vec3};

#[derive(Clone, Debug, Default)]
pub(crate) struct Surface {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub indices: Vec<u32>,
}

impl Surface {
    /// 凸多边形；`facing` 决定哪一面朝外。
    pub fn polygon(&mut self, corners: &[Vec3], facing: Vec3) {
        let first = self.positions.len() as u32;
        // 相邻两角可以重合，所以各个三角形都从第一个角算起。
        let normal = corners[1..]
            .windows(2)
            .map(|pair| (pair[0] - corners[0]).cross(pair[1] - corners[0]))
            .fold(Vec3::ZERO, |sum, one| sum + one)
            .normalize_or_zero();
        if normal == Vec3::ZERO {
            return;
        }
        let is_front = normal.dot(facing) >= 0.0;
        self.positions.extend(corners);
        self.normals.extend(std::iter::repeat_n(
            if is_front { normal } else { -normal },
            corners.len(),
        ));
        for index in 1..corners.len() as u32 - 1 {
            let (b, c) = (first + index, first + index + 1);
            self.indices.extend(if is_front {
                [first, b, c]
            } else {
                [first, c, b]
            });
        }
    }

    /// 两条点数相同的折线之间的平面，朝上。
    pub fn ribbon(&mut self, left: &[Vec3], right: &[Vec3], height: f32) {
        let lift = |point: Vec3| Vec3::new(point.x, point.y + height, point.z);
        for (a, b) in left.windows(2).zip(right.windows(2)) {
            self.polygon(&[a[0], b[0], b[1], a[1]].map(lift), Vec3::Y);
        }
    }

    /// 沿折线立起的墙面，朝向 `facing` 一侧。
    pub fn wall(&mut self, line: &[Vec3], height: f32, facing: impl Fn(usize) -> Vec3) {
        let up = Vec3::Y * height;
        for (index, pair) in line.windows(2).enumerate() {
            let corners = [pair[0], pair[1], pair[1] + up, pair[0] + up];
            self.polygon(&corners, facing(index));
        }
    }

    /// 任意简单多边形（可以凹），朝上。
    pub fn area(&mut self, outline: &[Vec3], height: f32) {
        for triangle in triangulate(outline) {
            let corners = triangle.map(|index| outline[index] + Vec3::Y * height);
            self.polygon(&corners, Vec3::Y);
        }
    }

    /// 没有底面的方块；`u`、`v` 是两个水平方向上的半边长。
    pub fn block(&mut self, middle: Vec3, u: Vec3, v: Vec3, height: f32) {
        let ring = [
            middle - u - v,
            middle + u - v,
            middle + u + v,
            middle - u + v,
        ];
        let up = Vec3::Y * height;
        self.polygon(&ring.map(|corner| corner + up), Vec3::Y);
        for index in 0..4 {
            let (a, b) = (ring[index], ring[(index + 1) % 4]);
            self.polygon(&[a, b, b + up, a + up], (a + b) * 0.5 - middle);
        }
    }

    pub fn triangles(&self) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        let corner = |index: u32| self.positions[index as usize];
        self.indices
            .as_chunks()
            .0
            .iter()
            .map(move |&[a, b, c]| [corner(a), corner(b), corner(c)])
    }
}

fn flat(point: Vec3) -> Vec2 {
    Vec2::new(point.x, point.z)
}

/// 逐个切下凸角。路口轮廓只有一两百个点，平方级的查找足够快。
fn triangulate(outline: &[Vec3]) -> Vec<[usize; 3]> {
    let points: Vec<Vec2> = outline.iter().copied().map(flat).collect();
    let mut left: Vec<usize> = (0..points.len()).collect();
    left.dedup_by(|next, kept| points[*next].distance(points[*kept]) < 1.0e-3);
    while left.len() > 1 && points[left[0]].distance(points[left[left.len() - 1]]) < 1.0e-3 {
        left.pop();
    }
    let twice_area: f32 = (0..left.len())
        .map(|index| points[left[index]].perp_dot(points[left[(index + 1) % left.len()]]))
        .sum();
    if twice_area < 0.0 {
        left.reverse();
    }
    let mut triangles = Vec::new();
    while left.len() > 2 {
        let count = left.len();
        let corner = |index: usize| {
            [(index + count - 1) % count, index, (index + 1) % count].map(|at| left[at])
        };
        let is_ear = |index: &usize| {
            let own = corner(*index);
            let [a, b, c] = own.map(|at| points[at]);
            let turn = |p: Vec2, q: Vec2, r: Vec2| (q - p).perp_dot(r - p);
            turn(a, b, c) > 0.0
                && left.iter().filter(|at| !own.contains(at)).all(|&at| {
                    let p = points[at];
                    turn(a, b, p) < 0.0 || turn(b, c, p) < 0.0 || turn(c, a, p) < 0.0
                })
        };
        // 共线或自交的残余没有凸角：切掉第一个，保证结束。
        let ear = (0..count).find(is_ear);
        if let Some(ear) = ear {
            triangles.push(corner(ear));
        }
        left.remove(ear.unwrap_or(0));
    }
    triangles
}
