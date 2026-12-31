//! 同一行也可能横跨窗口内外。对每一次实际求值的完整水平闭盒证明归属，
//! 包括辅助取样、车身内部和规则查询。始终遍历 D 的路面表。
use super::super::{Failure, ProjectionAudit, ProjectionConflict, Work};
use super::{Horizontal, Interval as I, Patch, Projection, Surface};

type Segment = [u64; 2];

impl Patch<'_> {
    fn domain(&self, [a, b]: Segment) -> Result<I, Failure> {
        self.parameter(a)
            .hull(self.parameter(b))
            .intersect(I::UNIT)
            .ok_or(Failure::Projection)
    }

    // 残差界跨零时，尝试用严格单调性和端点符号排除。两个闭子区间都要成功。
    fn discard(
        &self,
        [a, b]: Segment,
        p: Horizontal,
        depth: u8,
        work: &mut Work,
    ) -> Result<u32, Failure> {
        work.charge()?;
        let t = self.domain([a, b])?;
        let f = self.residual(t, p);
        if f.lo > 0. || f.hi < 0. {
            return Ok(1);
        }
        work.charge()?;
        let j = self.jacobian(t, p);
        if j.finite() && j.lo > 0. {
            if self.residual(self.parameter(a), p).hi < 0.
                || self.residual(self.parameter(b), p).lo > 0.
            {
                return Ok(1);
            }
            return Err(Failure::Projection);
        }
        if depth == 0 || b - a < 2 {
            return Err(Failure::Projection);
        }
        work.charge()?;
        let mid = a + (b - a) / 2;
        let left = self.discard([a, mid], p, depth - 1, work)?;
        Ok(left + self.discard([mid, b], p, depth - 1, work)?)
    }
}

impl Surface<'_> {
    pub(super) fn narrowed(
        &self,
        p: Horizontal,
        w: Segment,
        audit: &mut ProjectionAudit,
        work: &mut Work,
    ) -> Result<Projection, Failure> {
        let result = self.local_root(p, w, work, audit);
        match result {
            Ok(_) => audit.verified += 1,
            Err(Failure::Projection) if audit.conflict.is_none() => {
                let before = work.used;
                let check = self.distinct_roots(p, work);
                audit.outside_work += work.used - before;
                if let Ok(conflict) = check {
                    audit.conflict = conflict;
                }
                check?;
            }
            _ => (),
        }
        result
    }

    fn local_root(
        &self,
        p: Horizontal,
        [l, h]: Segment,
        work: &mut Work,
        audit: &mut ProjectionAudit,
    ) -> Result<Projection, Failure> {
        let mut total: Option<Projection> = None;
        for row in self.rows {
            work.charge()?;
            let patch = Patch::new(row);
            let a = self.window[0].max(row.stations_nm()[0].0);
            let b = self.window[1].min(row.stations_nm()[1].0);
            for [start, end] in [[a, b.min(l)], [a.max(h), b]] {
                if start < end {
                    let before = work.used;
                    let proof = patch.discard([start, end], p, 8, work);
                    audit.outside_work += work.used - before;
                    if matches!(proof, Err(Failure::Projection)) {
                        audit.first_unexcluded_nm.get_or_insert([start, end]);
                    }
                    audit.discarded += proof?;
                }
            }
            let (start, end) = (a.max(l), b.min(h));
            if start >= end {
                continue;
            }
            // D 与 W 的端点都使用原行的误差，绝不截断真实站位的误差区间。
            work.charge()?;
            if (start == l && patch.residual(patch.parameter(l), p).lo <= 0.)
                || (end == h && patch.residual(patch.parameter(h), p).hi >= 0.)
            {
                return Err(Failure::Projection);
            }
            // 原核对器证明每个可能含根的片段都只会向下穿零。共端条件已由建网核实。
            if let Some(hit) = patch.project(patch.domain([start, end])?, p, work)? {
                total = Some(total.map_or(hit, |old| old.hull(hit)));
            }
        }
        let hit = total.ok_or(Failure::Projection)?;
        if hit.station.lo < I::meters(l).hi || hit.station.hi > I::meters(h).lo {
            return Err(Failure::Projection);
        }
        Ok(hit)
    }

    // 在原范围内寻找两个严格穿零且站位误差分离的根。只有整个输入闭盒均满足才报告。
    // 共端被两行命中、外包相交、无法确定单调性都不是多根证明。
    pub(in crate::station::vehicle) fn distinct_roots(
        &self,
        p: Horizontal,
        work: &mut Work,
    ) -> Result<Option<ProjectionConflict>, Failure> {
        let mut first: Option<I> = None;
        for row in self.rows {
            work.charge()?;
            let patch = Patch::new(row);
            let a = self.window[0].max(row.stations_nm()[0].0);
            let b = self.window[1].min(row.stations_nm()[1].0);
            let mut stack = [([a, b], 0); 6];
            let mut n = 1;
            while n > 0 {
                work.charge()?;
                n -= 1;
                let ([lo, hi], depth) = stack[n];
                let t = patch.domain([lo, hi])?;
                let f = patch.residual(t, p);
                if f.lo > 0. || f.hi < 0. {
                    continue;
                }
                let j = patch.jacobian(t, p);
                if j.lo <= 0. || !j.finite() {
                    if depth < 5 && hi - lo >= 2 {
                        work.charge()?;
                        let mid = lo + (hi - lo) / 2;
                        stack[n] = ([mid, hi], depth + 1);
                        stack[n + 1] = ([lo, mid], depth + 1);
                        n += 2;
                    }
                    continue;
                }
                work.charge()?;
                if patch.residual(patch.parameter(lo), p).lo <= 0.
                    || patch.residual(patch.parameter(hi), p).hi >= 0.
                {
                    continue;
                }
                let root = match patch.project(t, p, work) {
                    Ok(Some(hit)) => hit.station,
                    Err(Failure::WorkLimit) => return Err(Failure::WorkLimit),
                    _ => continue,
                };
                if root.lo < I::meters(self.window[0]).hi || root.hi > I::meters(self.window[1]).lo
                {
                    continue;
                }
                if let Some(old) = first
                    && old.hi < root.lo
                {
                    return Ok(Some(ProjectionConflict {
                        point_xz_m: p.map(I::bounds),
                        stations_m: [old.bounds(), root.bounds()],
                    }));
                }
                if first.is_none_or(|old| old.hi > root.hi) {
                    first = Some(root);
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{AxleDimensions, GeometryWindow, Pose, window::Scope};
    use super::*;
    use crate::RoadSurfaceSpan;
    const M: u64 = 1_000_000_000;

    fn line(start: u64) -> RoadSurfaceSpan {
        let z = start as f32;
        RoadSurfaceSpan {
            corridor: laneflow_static_contract::RoadCorridorOrdinal::try_from_usize(0).unwrap(),
            frame: laneflow_static_contract::CanonicalFrameOrdinal::try_from_usize(0).unwrap(),
            stations_mm: [(start * 1000, 0), ((start + 10) * 1000, 0)],
            jets: [
                [0., 0., z, 0., 0., 1., 0., 0., 0.],
                [0., 0., z + 10., 0., 0., 1., 0., 0., 0.],
            ],
            derivative_errors: [0.; 5],
        }
    }
    fn scoped(roots: [u64; 2]) -> Scope {
        Scope {
            window: GeometryWindow {
                travel_mm: [0, 1],
                projection_mm: roots,
            },
            audit: ProjectionAudit::default(),
            suspect: None,
        }
    }

    #[test]
    fn duplicate_row_endpoint_is_one_root_but_discarding_the_actual_root_never_succeeds() {
        let rows = [line(0), line(10)];
        let surface = Surface {
            rows: &rows,
            window: [0, 20 * M],
        };
        let p = [I::ZERO, I::point(10.)];
        let mut scope = scoped([7_000, 13_000]);
        let mut work = Work {
            scope: Some(&mut scope),
            ..Work::new(1024)
        };
        let hit = surface.project(p, &mut work).unwrap();
        assert!(hit.station.lo <= 10. && hit.station.hi >= 10.);
        let record = work.scope.as_ref().unwrap().audit;
        assert_eq!(
            (record.verified, record.discarded, record.conflict),
            (1, 2, None)
        );
        let outside = surface.project([I::ZERO, I::point(6.)], &mut work);
        assert!(matches!(outside, Err(Failure::Projection)));
        assert_eq!(scope.audit.conflict, None);
        assert_eq!(scope.audit.verified, 1);
    }

    #[test]
    fn changes_outside_the_root_window_are_rechecked_without_claiming_a_second_root() {
        let p = [I::ZERO, I::point(9.9995)];
        for error in [0., 0.001] {
            let mut rows = [line(0), line(10)];
            rows[1].derivative_errors[0] = error;
            let surface = Surface {
                rows: &rows,
                window: [0, 20 * M],
            };
            let mut scope = scoped([8_000, 10_000]);
            let mut work = Work {
                scope: Some(&mut scope),
                ..Work::new(1024)
            };
            let result = surface.project(p, &mut work);
            assert!(scope.audit.conflict.is_none());
            if error == 0. {
                assert!(result.is_ok());
                assert_eq!(scope.audit.first_unexcluded_nm, None);
            } else {
                assert!(matches!(result, Err(Failure::Projection)));
                assert_eq!(scope.audit.first_unexcluded_nm, Some([10 * M, 20 * M]));
            }
        }
    }

    #[test]
    fn fitting_both_axles_cannot_truncate_the_auxiliary_strip_on_a_grade() {
        // 纵坡 1/2，轴距 6 米的实际水平长度约 5.37 米，但前轴辅助取样延伸到整整 6 米。
        let mut row = line(0);
        row.jets[0][4] = 0.5;
        row.jets[1][4] = 0.5;
        row.jets[1][1] = 5.;
        let surface = Surface {
            rows: &[row],
            window: [0, 10 * M],
        };
        let axle = AxleDimensions {
            wheelbase_m: 6.,
            half_track_m: 0.8,
            reference_height_m: 0.3,
        };
        let q = [I::ZERO, I::ONE];
        let heading = [I::ZERO, I::ONE];
        for end in [6_600, 7_500] {
            let mut scope = scoped([500, end]);
            let mut work = Work {
                scope: Some(&mut scope),
                ..Work::new(1024)
            };
            for z in [1., 1. + 6. / 1.25_f64.sqrt()] {
                for x in [-0.8, 0.8] {
                    assert!(
                        surface
                            .project([I::point(x), I::point(z)], &mut work)
                            .is_ok()
                    );
                }
            }
            let pose = Pose::enclose(&surface, q, heading, axle, &mut work);
            if end < 7_000 {
                assert!(matches!(pose, Err(Failure::Projection)));
                assert!(scope.audit.first_unexcluded_nm.is_some());
            } else {
                assert!(pose.is_ok());
            }
        }
    }

    #[test]
    fn a_returning_piece_of_the_same_row_can_have_a_second_distinct_root() {
        // C(s)=(0.2s,0.1(s-5)²)。P=(1,1) 在 5±√8 有两个向下穿零的根。
        let mut row = line(0);
        row.jets = [
            [0., 0., 2.5, 0.2, 0., -1., 0., 0., 0.2],
            [2., 0., 2.5, 0.2, 0., 1., 0., 0., 0.2],
        ];
        let surface = Surface {
            rows: &[row],
            window: [0, 10 * M],
        };
        let p = [I::ONE, I::ONE];
        let mut scope = scoped([1_500, 2_900]);
        let mut work = Work {
            scope: Some(&mut scope),
            ..Work::new(4096)
        };
        assert!(matches!(
            surface.project(p, &mut work),
            Err(Failure::Projection)
        ));
        let pair = scope.audit.conflict.expect("应识别同一行内的折返");
        let [a, b] = pair.stations_m;
        assert!(a[1] < b[0]);
        assert!(a[0] < 2.18 && a[1] > 2.16 && b[0] < 7.84 && b[1] > 7.82);
        assert_eq!(pair.point_xz_m, [[1.; 2]; 2]);
        // 两个窗口分别包含不同根时，两边的求值均不得单独放行。
        let mut other = scoped([7_100, 8_500]);
        let mut work = Work {
            scope: Some(&mut other),
            ..Work::new(4096)
        };
        assert!(surface.project(p, &mut work).is_err());
        assert_eq!(other.audit.conflict, Some(pair));
    }
}
