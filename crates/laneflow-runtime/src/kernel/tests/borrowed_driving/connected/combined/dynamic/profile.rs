//! 从实际独立 LFRE 读回三次曲线。按控制点求高与沿程导数，不使用编制器的坡面函数。
use super::*;
use laneflow_compiler::road_editing::{
    RoadEditingCurveOwner, RoadEditingCurveSegmentGeometry as Segment,
};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Profile {
    rows: [[f64; 4]; 4],
}

impl Profile {
    pub fn read(t: &Trial) -> Self {
        let p = &t.paths()[8];
        let length = *p.stations_mm.last().unwrap() - p.exit_mm;
        assert!(matches!(length, 100_000 | 110_000));
        let mut reader = t.corridor_curves().unwrap();
        let curve = reader
            .read(RoadEditingCurveOwner::Alignment("road-16-0"))
            .unwrap()
            .unwrap();
        let start = curve.start();
        assert_eq!([start.x(), start.y(), start.z()], [ORIGIN, 0., 3.5]);
        let segments = curve.segments();
        let line = |s, at| {
            let Segment::Line { end } = s else {
                panic!("走廊端面未接直线")
            };
            assert_eq!([end.x(), end.y(), end.z()], [ORIGIN - at, 0., 3.5]);
        };
        if let [flat] = segments {
            line(flat.geometry(), length as f64 / 1_000.);
            return Self::default();
        }
        assert_eq!(segments.len(), 6);
        line(segments[0].geometry(), 26.);
        line(segments[5].geometry(), length as f64 / 1_000.);
        let mut y = 0.;
        let rows = std::array::from_fn(|i| {
            let Segment::CubicBezier {
                control_1,
                control_2,
                end,
            } = segments[i + 1].geometry()
            else {
                panic!("走廊缺少三次高程段")
            };
            for (k, p) in [control_1, control_2, end].into_iter().enumerate() {
                assert_eq!(
                    [p.x(), p.z()],
                    [ORIGIN - 26. - 12. * i as f64 - 4. * (k + 1) as f64, 3.5]
                );
            }
            let row = [y, control_1.y(), control_2.y(), end.y()];
            y = end.y();
            row
        });
        let h = rows[1][3];
        assert!(h != 0. && h.abs() <= 0.024);
        // 校验左右镜像、端面与各接点的高度、斜率及二阶导数，不依赖 smooth_entry 标志。
        assert_eq!(
            rows,
            [
                [0., 0., 0., h / 4.],
                [h / 4., h / 2., h, h],
                [h, h, h / 2., h / 4.],
                [h / 4., 0., 0., 0.]
            ]
        );
        Self { rows }
    }

    pub fn rise(self) -> f64 {
        self.rows[1][3]
    }

    pub fn jet(self, s: f64) -> [f64; 3] {
        if !(26.0..74.0).contains(&s) {
            return [0.; 3];
        }
        let u = (s - 26.) / 12.;
        let i = (u as usize).min(3);
        let [a, b, c, d] = self.rows[i];
        let t = u - i as f64;
        let mix = |x: f64, y: f64| x + t * (y - x);
        let (ab, bc, cd) = (mix(a, b), mix(b, c), mix(c, d));
        let (l, r) = (mix(ab, bc), mix(bc, cd));
        [mix(l, r), (r - l) / 4., (ab - 2. * bc + cd) / 24.]
    }

    pub fn height(self, s: f64) -> f64 {
        self.jet(s)[0]
    }

    // 两半各自单调。内点高程的极值只有中点，零坡段也在端点界内。
    pub fn range(self, [lo, hi]: Point) -> std::ops::RangeInclusive<f64> {
        let [a, b, c] = [lo, hi, 50f64.clamp(lo, hi)].map(|s| self.height(s));
        (a.min(b).min(c) - 1e-9)..=(a.max(b).max(c) + 1e-9)
    }
}
