//! 相连路口隔离验证的一对共用变坡车道。站位沿水平直线，两端各留至少 26 米水平段。
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Crest {
    pub left: usize,
    pub edges: [LaneEdgeId; 2],
    pub strip: Rectangle,
    pub length_mm: u32,
    start: [[f64; 2]; 2],
    forward: [f64; 2],
    height: f64,
}

impl Crest {
    pub fn build(
        j: &Junction,
        roads: &[Vec<source::Part>],
        budget: &mut Budget,
    ) -> Result<Option<Self>> {
        if j.corridor_rise_mm == 0 {
            return Ok(None);
        }
        let window = j
            .corridor_crossing
            .ok_or(Failure::Missing("变坡连接车道"))?;
        let [(left, ..), (right, ..)] = j.accesses[window].sides[..] else {
            return Err(Failure::Stale);
        };
        let pair = [left, right];
        let a = &j.roads[left];
        let forward = a.heading.vector();
        let axis = usize::from(forward[0] == 0.);
        let v = j.design.default_vehicle;
        let margin = i64::from(v.front_mm.max(v.rear_mm)) + i64::from(v.width_mm.div_ceil(2));
        if j.grade_rate != 0.
            || j.plateau.is_some()
            || j.corridor_rise_mm.unsigned_abs() > 24
            || margin >= 26_000
            || pair.iter().any(|&i| {
                let r = &j.roads[i];
                !matches!(r.outside_mm, 100_000 | 110_000)
                    || r.outside_mm != a.outside_mm
                    || roads[i].len() != 1
                    || r.boundary_mm
                        .iter()
                        .any(|x| x % 500 != 0 || x.unsigned_abs() > 500_000)
            })
        {
            return Err(Failure::Geometry(left));
        }
        let stations = [26_000, 74_000].map(|s| a.boundary_mm[axis] + s * forward[axis] as i32);
        let transverse = pair.map(|i| j.roads[i].boundary_mm[1 - axis]);
        let mut strip = Rectangle {
            min: [0; 2],
            max: [0; 2],
        };
        strip.min[axis] = stations[0].min(stations[1]);
        strip.max[axis] = stations[0].max(stations[1]);
        strip.min[1 - axis] = transverse[0].min(transverse[1]) - 1_750;
        strip.max[1 - axis] = transverse[0].max(transverse[1]) + 1_750;
        budget.charge(left, 1 + j.accesses.len() as u64)?;
        for (index, access) in j.accesses.iter().enumerate() {
            if index != window
                && (0..2).all(|d| {
                    i64::from(access.trace.min[d]) - margin <= i64::from(strip.max[d])
                        && i64::from(access.trace.max[d]) + margin >= i64::from(strip.min[d])
                })
            {
                return Err(Failure::Geometry(left));
            }
        }
        Ok(Some(Self {
            left,
            length_mm: a.outside_mm,
            edges: pair.map(|i| roads[i][0].id),
            strip,
            start: pair.map(|i| j.roads[i].at(0.)),
            forward,
            height: f64::from(j.corridor_rise_mm) / 1_000.,
        }))
    }

    pub fn program(self) -> Result<RoadEditingCurveProgram> {
        use RoadEditingCurveSegment as Segment;
        let point = |s: f64, k: f64| {
            let [x, z] = curve::offset(self.start[0], self.forward, s);
            RoadEditingPoint3::try_new(x, k * self.height, z)
        };
        let mut segments = vec![Segment::line(point(26., 0.)?)];
        // 相邻曲线端点的高度、纵坡和二阶导数均一致。
        for (i, [b, c, d]) in [[0., 0., 0.25], [0.5, 1., 1.], [1., 0.5, 0.25], [0., 0., 0.]]
            .into_iter()
            .enumerate()
        {
            let s = 26. + i as f64 * 12.;
            segments.push(
                Segment::cubic_bezier(point(s + 4., b)?, point(s + 8., c)?, point(s + 12., d)?)
                    .with_smooth_entry(true),
            );
        }
        segments.push(
            Segment::line(point(f64::from(self.length_mm) / 1_000., 0.)?).with_smooth_entry(true),
        );
        Ok(RoadEditingCurveProgram::try_new(point(0., 0.)?, segments)?)
    }

    // 两个 LFCA 边分别对照同一段来源。中部以分段多项式复算，外侧直线要求精确等高。
    pub fn matches(self, side: usize, a: [f64; 3], b: [f64; 3], progress: [f64; 2]) -> bool {
        let k = usize::from(self.forward[0] == 0.);
        let at = |p: [f64; 3]| (p[2 * k] - self.start[side][k]) * self.forward[k];
        // 仿射弦与同进度水平站位的偏差在端点取极值。另限每个高程接缝均保留。
        at(a) < at(b)
            && ![26., 38., 50., 62., 74.]
                .into_iter()
                .any(|s| at(a) < s && s < at(b))
            && [at(a), at(b)]
                .into_iter()
                .zip(progress)
                .all(|(s, p)| (s * 1000. - p).abs() < 0.199)
            && [a, b].into_iter().all(|p| {
                let s = at(p);
                if !(0.0..=f64::from(self.length_mm) / 1_000.).contains(&s)
                    || p[2 - 2 * k] != self.start[side][1 - k]
                {
                    return false;
                }
                // 仍以站位 50 米镜像，延长的只有水平尾段。
                let v = (24. - (s - 50.).abs()) / 12.;
                if v <= 0. {
                    return p[1] == 0.;
                }
                let w = (v - 1.).max(0.);
                let y = self.height * (v * v * v / 4. - w * w * w);
                // |x|、|z|不超过 600 米，水平 binary32 舍入小于 31 微米，乘 0.002 再加高度舍入。
                (p[1] - y).abs() < 65e-9
            })
    }
}
