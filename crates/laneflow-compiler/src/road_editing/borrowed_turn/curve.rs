//! 水平曲线使用 LFRE 原生段。支承面在编制来源中单独给出，不拿折线差分求曲率。
use super::super::native_curve::{HorizontalHeading, Law, NativeCurve, Scalar};
use super::*;
use RoadEditingCurveSegment as Segment;

pub(super) fn metres(mm: u32) -> f64 {
    f64::from(mm) / 1_000.
}
pub(super) fn point(xz: [f64; 2]) -> Result<RoadEditingPoint3> {
    Ok(RoadEditingPoint3::try_new(xz[0], 0., xz[1])?)
}
pub(super) fn line(a: [f64; 2], b: [f64; 2]) -> Result<RoadEditingCurveProgram> {
    Ok(RoadEditingCurveProgram::try_new(
        point(a)?,
        vec![Segment::line(point(b)?)],
    )?)
}
pub(super) fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
pub(super) fn offset(a: [f64; 2], d: [f64; 2], s: f64) -> [f64; 2] {
    [a[0] + d[0] * s, a[1] + d[1] * s]
}

impl Road {
    pub(super) fn at(&self, mm: f64) -> [f64; 2] {
        offset(self.boundary_mm.map(f64::from), self.heading.vector(), mm).map(|v| v / 1_000.)
    }
}

// 对 y=h x²/2，左右轮平均高程的 b² 项在两轴相减时抵消。
// 前向根 d²(1+a²)=ℓ²，a 为轴间中点坡度在 H 上的分量。两轴横向高差的平均
// 同样正好取中点坡度，故支承面就是中点切平面，任意正轮距都不退化。
#[derive(Clone, Copy)]
pub(super) struct Surface {
    pub slope: f64,
    pub h: f64,
}
impl Surface {
    pub fn new(j: &Junction) -> Result<Self> {
        let b = j.design.default_vehicle;
        let x = j.pavement.min[0]
            .unsigned_abs()
            .max(j.pavement.max[0].unsigned_abs());
        let h = j.grade_rate.abs();
        let s = Scalar::exact;
        let extent = s(f64::from(x)) + s(f64::from(b.front_mm)) + s(f64::from(b.width_mm));
        let slope = ((extent / s(1_000.) + s(1.)) * s(h)).hi;
        // 根方程左侧导数至少 2d(1-p²)，N·U 至少 1/sqrt(1+p²)。
        if !slope.is_finite() || slope >= 1. {
            return Err(Failure::Missing("支承面投影或前向根"));
        }
        Ok(Self { slope, h })
    }

    pub fn travel_factor(self, v: DesignVehicle, k: f64) -> f64 {
        // 后轴两取样高度的平均随 b² Lx² 变化，转弯时也须计入。
        let s = Scalar::exact;
        let half = s(f64::from(v.width_mm)) / s(2_000.);
        let slope = s(self.slope) + s(self.h) * half.square() * s(k);
        (s(1.) + slope.square()).sqrt().hi
    }

    pub fn steering(
        self,
        vehicle: DesignVehicle,
        radius_mm: u32,
        transition_mm: u32,
        verified_speed_mm_s: u32,
    ) -> Result<BorrowedSteering> {
        let s = Scalar::exact;
        let p = s(self.slope);
        let k = s(1.) / (s(f64::from(radius_mm)) / s(1_000.));
        let g = k / (s(f64::from(transition_mm)) / s(1_000.));
        let half = s(f64::from(vehicle.front_mm)) / s(2_000.);
        let h = s(self.h);
        // |d'| ≤ F p |a'|。移项得沿水平里程的坡度分量及法向变化界。
        let denominator = s(1.) - half * h * p;
        if denominator.lo <= 0. {
            return Err(Failure::Missing("支承面导数"));
        }
        let da = (h * (s(1.) + half * k) + p * k) / denominator;
        let dn = h * (s(1.) + half * (k + p * da));
        let scale = (s(1.) + p.square()).sqrt();
        // κ = κ水平 sqrt(1+|∇y|²)/(1+a²)^(3/2)。每米实际行程至多一米水平行程。
        let result = BorrowedSteering {
            minimum_rear_radius_m: (s(1.) / (k * scale)).lo,
            maximum_curvature_rate_per_m2: (g * scale + k * (p * dn + s(3.) * scale * p * da)).hi,
            verified_speed_mm_s,
        };
        result
            .validate()
            .map_err(|_| Failure::Missing("转向条件或限速"))?;
        Ok(result)
    }
}

pub(super) struct Connector {
    pub curve: RoadEditingCurveProgram,
    pub turn: Option<BorrowedSteering>,
    pub key: String,
    pub id: LaneEdgeId,
}

pub(super) fn edge_id(key: &str) -> Result<LaneEdgeId> {
    crate::derive_canonical_stable_id_v1(
        laneflow_static_contract::EntityKind::LaneEdge,
        DOCUMENT,
        key,
    )
    .map(LaneEdgeId::from_untyped)
    .map_err(|_| Failure::Stale)
}

pub(super) fn connect(
    j: &Junction,
    surface: Surface,
    i: usize,
    budget: &mut Budget,
) -> Result<Connector> {
    let m = j.paths[i];
    let entry = &j.roads[m.entry];
    let exit = &j.roads[m.exit];
    let a = entry.at(f64::from(entry.internal_mm));
    let b = exit.at(-f64::from(exit.internal_mm));
    let u = entry.heading.vector();
    let v = exit.heading.vector();
    let delta = [b[0] - a[0], b[1] - a[1]];
    let key = format!("connector-{i}");
    let id = edge_id(&key)?;
    let fail = || Failure::Geometry(i);
    let Shape::Right {
        radius_mm,
        transition_mm,
        verified_mm_s,
        ..
    } = m.shape
    else {
        if u != v || dot(delta, u) <= 0. || dot(delta, [-u[1], u[0]]) != 0. {
            return Err(fail());
        }
        return Ok(Connector {
            curve: line(a, b)?,
            turn: None,
            key,
            id,
        });
    };
    budget.counts.candidates += 1;
    if v != [-u[1], u[0]] || transition_mm == 0 || radius_mm == 0 {
        return Err(fail());
    }
    let r = metres(radius_mm);
    let t = metres(transition_mm);
    let arc = std::f64::consts::FRAC_PI_2 * r - t;
    if arc <= 0. {
        return Err(fail());
    }
    let k = -1. / r;
    let native = [
        Segment::clothoid(t, 0., k, 0.)?,
        Segment::circular_arc(arc, -r, 0.)?,
        Segment::clothoid(t, k, 0., 0.)?,
    ];
    // 在原点积分，解两条道路切线上的切入和切出站位。最终编译仍独立检查平顺接缝。
    let s = Scalar::exact;
    let mut position = [s(0.); 3];
    let mut heading =
        HorizontalHeading::from_derivative([s(u[0]), s(0.), s(u[1])]).map_err(|_| fail())?;
    for segment in &native {
        let law = Law::from_input(segment.geometry());
        let n = law.walk(|_, _| Ok(())).map_err(|_| fail())?;
        budget.charge(i, n as u64)?;
        let curve = NativeCurve::new(law, position, heading, n).map_err(|_| fail())?;
        (position, heading) = curve.frame_at(1.).map_err(|_| fail())?;
    }
    let rest = [delta[0] - position[0].value, delta[1] - position[2].value];
    let lead = dot(rest, u);
    let runout = dot(rest, v);
    if lead < 0.01 || runout < 0.01 {
        let mut missing = Vec::new();
        for (road, available) in [(m.entry, lead), (m.exit, runout)] {
            if available < 0.01 {
                let need_mm = ((0.01 - available) * 1_000.).ceil() as u64;
                missing.push(Shortfall {
                    road,
                    pair: [i, i],
                    need_mm,
                    bound_mm: (available * 1_000.).floor() as i64,
                    fixed: j.roads[road].fixed,
                });
            }
        }
        return Err(Failure::Adjust(missing));
    }
    let mut segments = vec![Segment::line(point(offset(a, u, lead))?)];
    segments.extend(native.map(|seg| seg.with_smooth_entry(true)));
    segments.push(Segment::line(point(b)?).with_smooth_entry(true));
    let curve = RoadEditingCurveProgram::try_new(point(a)?, segments)?;
    let turn = Some(surface.steering(m.vehicle, radius_mm, transition_mm, verified_mm_s)?);
    Ok(Connector {
        curve,
        turn,
        key,
        id,
    })
}
