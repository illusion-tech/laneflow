//! 单路口纵坡试验。等高区之外，每条直路的高程只取决于距端面的水平距离。
use super::*;
use source::LANE_HALF_WIDTH_MM;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ramp {
    seam: [f64; 2],
    outward: [f64; 2],
    outer_y: f64,
    entry: bool,
}

impl Plateau {
    pub(super) fn ramp(self, j: &Junction, i: usize, entry: bool, cuts: usize) -> Result<Ramp> {
        // 只取整米坐标，四个控制点的水平分量都能精确表示。限制在 100 m 内，
        // 最大纵坡 3 × 60 / 36_000 = 0.005，空间弧长比水平长度多不到 0.1 mm。
        let r = &j.roads[i];
        let sign = if entry { -1. } else { 1. };
        let outward = r.heading.vector().map(|v| sign * v);
        let axis = usize::from(outward[0] == 0.);
        let half = i64::from(self.half_extent_mm);
        let lateral = i64::from(r.boundary_mm[1 - axis]);
        if j.grade_rate != 0.
            || !j.connections.is_empty()
            || !j.accesses.is_empty()
            || j.parking.is_some()
            || j.crossing.is_some()
            || j.corridor_crossing.is_some()
            || cuts != 2
            || r.outside_mm != 36_000
            || !(1..=60).contains(&self.rise_mm.unsigned_abs())
            || half > 64_000
            || r.boundary_mm.iter().any(|x| x % 1_000 != 0)
            || i64::from(r.boundary_mm[axis]) != half * outward[axis] as i64
            || lateral.abs() + LANE_HALF_WIDTH_MM >= half
        {
            return Err(Failure::Geometry(i));
        }
        // 相邻两侧的外接带在各自端面之外不相交。同侧的整幅横断面也必须分离。
        for other in &j.roads[..i] {
            if other.boundary_mm[axis] == r.boundary_mm[axis]
                && (i64::from(other.boundary_mm[1 - axis]) - lateral).abs()
                    <= 2 * LANE_HALF_WIDTH_MM
            {
                return Err(Failure::Geometry(i));
            }
        }
        Ok(Ramp {
            seam: r.at(0.),
            outward,
            outer_y: sign * f64::from(self.rise_mm) / 1_000.,
            entry,
        })
    }
}

impl Ramp {
    pub(super) fn program(self) -> Result<RoadEditingCurveProgram> {
        // y = y外 (d/36)³。端面的高度、纵坡和纵坡变化率同时为零。
        let point = |n: u32| {
            let [x, z] = curve::offset(self.seam, self.outward, 12. * f64::from(n));
            RoadEditingPoint3::try_new(x, if n == 3 { self.outer_y } else { 0. }, z)
        };
        let [a, b, c, d] = if self.entry {
            [3, 2, 1, 0]
        } else {
            [0, 1, 2, 3]
        };
        Ok(RoadEditingCurveProgram::try_new(
            point(a)?,
            vec![RoadEditingCurveSegment::cubic_bezier(
                point(b)?,
                point(c)?,
                point(d)?,
            )],
        )?)
    }

    pub(super) fn matches(self, a: [f64; 3], b: [f64; 3]) -> bool {
        let axis = usize::from(self.outward[0] == 0.);
        let distance = |p: [f64; 3]| (p[2 * axis] - self.seam[axis]) * self.outward[axis];
        let [u, v] = [a, b].map(distance);
        (if self.entry { u > v } else { v > u })
            && [a, b].into_iter().all(|p| {
                let d = distance(p);
                let t = d / 36.;
                // 接缝须精确等高。只有内点按主轴舍入（小于 4 µm）乘最大坡度再加高度舍入。
                (0. ..=36.).contains(&d)
                    && p[2 - 2 * axis] == self.seam[1 - axis]
                    && if d == 0. {
                        p[1] == 0.
                    } else if d == 36. {
                        p[1] == f64::from(self.outer_y as f32)
                    } else {
                        (p[1] - self.outer_y * t * t * t).abs() < 25e-9
                    }
            })
    }
}
