//! 连续连接曲线的车型与可行驶面资格。此处只使用明确提供的路面。

use laneflow_static_contract::RoadVehicleGeometry;

type Point = [f64; 2];

const GUARD: f64 = 1.0e-8;
const MAX_TIME_DEPTH: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SweepRejection {
    InvalidInput,
    SteeringAngle,
    SteeringRate,
    OutsideSurface,
    Unproven,
    WorkLimit,
}

/// 路面的外边界只依赖原始面。准备后可以在同一机动的候选和车型之间复用。
pub(crate) struct SweepSurface<'a> {
    rings: &'a [Vec<Point>],
    boundary: Vec<(Point, Point)>,
    ring_edges: usize,
}

impl<'a> SweepSurface<'a> {
    /// 在计算并集的外边界时消耗调用方提供的额度。
    pub(crate) fn prepare(
        rings: &'a [Vec<Point>],
        work: &mut usize,
    ) -> Result<Self, SweepRejection> {
        if rings.is_empty()
            || rings
                .iter()
                .any(|ring| ring.len() < 3 || ring.iter().flatten().any(|v| !v.is_finite()))
        {
            return Err(SweepRejection::InvalidInput);
        }
        Ok(Self {
            rings,
            boundary: exposed_edges(rings, work)?,
            ring_edges: rings.iter().map(Vec::len).sum(),
        })
    }

    /// 使用五次曲线的后轴轨迹核查完整车型包络。每个区间连续核验，
    /// 候选各自消耗验证额度。
    pub(crate) fn certify(
        &self,
        controls: [[f64; 3]; 6],
        geometry: RoadVehicleGeometry,
        length_mm: u32,
        speed_m_s: f64,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        if geometry.validate(length_mm).is_err()
            || !speed_m_s.is_finite()
            || speed_m_s < 0.0
            || controls
                .iter()
                .any(|p| p[1] != controls[0][1] || p.iter().any(|v| !v.is_finite()))
        {
            return Err(SweepRejection::InvalidInput);
        }
        let points = controls.map(|p| [p[0], p[2]]);
        let velocity = derivative::<6, 5>(points);
        let acceleration = derivative::<5, 4>(velocity);
        let jerk = derivative::<4, 3>(acceleration);
        let snap = derivative::<3, 2>(jerk);
        let rear = f64::from(geometry.rear_overhang_mm) / 1_000.0;
        let front = f64::from(length_mm) / 1_000.0 - rear;
        let half_width = f64::from(geometry.width_mm) / 2_000.0;
        let sweep = Sweep {
            surface: self.rings,
            boundary: &self.boundary,
            points,
            velocity,
            acceleration,
            jerk,
            derivative_limits: [
                hull_radius(acceleration),
                hull_radius(jerk),
                hull_radius(snap),
            ],
            wheelbase: f64::from(geometry.wheelbase_mm) / 1_000.0,
            half_length: (front + rear) * 0.5,
            body_center_offset: (front - rear) * 0.5,
            half_width,
            rear_axle_radius: front.max(rear).hypot(half_width),
            max_steering: f64::from(geometry.max_steering_angle_rad),
            max_rate: f64::from(geometry.max_steering_rate_rad_s),
            speed_m_s,
            edge_work: self.ring_edges,
        };
        sweep.interval(0.0, 1.0, 0, work)
    }
}
struct Sweep<'a> {
    surface: &'a [Vec<Point>],
    boundary: &'a [(Point, Point)],
    points: [Point; 6],
    velocity: [Point; 5],
    acceleration: [Point; 4],
    jerk: [Point; 3],
    derivative_limits: [f64; 3],
    wheelbase: f64,
    half_length: f64,
    body_center_offset: f64,
    half_width: f64,
    rear_axle_radius: f64,
    max_steering: f64,
    max_rate: f64,
    speed_m_s: f64,
    edge_work: usize,
}

impl Sweep<'_> {
    fn interval(
        &self,
        start: f64,
        end: f64,
        depth: u8,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        debit(work, 1)?;
        let mid = (start + end) * 0.5;
        let half = (end - start) * 0.5;
        let v = at(self.velocity, mid);
        let a = at(self.acceleration, mid);
        let j = at(self.jerk, mid);
        let velocity = norm(v);
        if !velocity.is_finite() || velocity <= GUARD {
            return Err(SweepRejection::InvalidInput);
        }
        let vv = dot(v, v);
        let va = dot(v, a);
        let c = cross(v, a);
        let h = cross(v, j);
        let sample_curvature = c / velocity.powi(3);
        let sample_steering = (self.wheelbase * sample_curvature).abs().atan();
        if sample_steering > self.max_steering {
            return Err(SweepRejection::SteeringAngle);
        }
        // κ' 按弧长求导，约分后分母为 |v|⁶。
        let rate_numerator = h * vv - 3.0 * c * va;
        let sample_rate = rate_numerator.abs() / velocity.powi(6) * self.wheelbase * self.speed_m_s
            / (1.0 + (self.wheelbase * sample_curvature).powi(2));
        if sample_rate > self.max_rate {
            return Err(SweepRejection::SteeringRate);
        }

        // 导曲线的 Bernstein 凸包界给出各向量在当前参数区间的变化范围。
        let [dv, da, dj] = self.derivative_limits.map(|bound| bound * half);
        let lower_speed = velocity - dv;
        if lower_speed > GUARD {
            let evv = product_error(velocity, velocity, dv, dv);
            let eva = product_error(velocity, norm(a), dv, da);
            let eh = product_error(velocity, norm(j), dv, dj);
            let curvature = (c.abs() + eva) / lower_speed.powi(3);
            let rate_bound = (rate_numerator.abs()
                + product_error(h.abs(), vv, eh, evv)
                + 3.0 * product_error(c.abs(), va.abs(), eva, eva))
                * self.wheelbase
                * self.speed_m_s
                / lower_speed.powi(6);
            if (self.wheelbase * curvature).atan() + GUARD <= self.max_steering
                && rate_bound + GUARD <= self.max_rate
            {
                let yaw_rate_bound = (norm(a) + da) / lower_speed;
                let motion = (velocity + dv + self.rear_axle_radius * yaw_rate_bound) * half;
                let forward = scale(v, 1.0 / velocity);
                let pose = Pose {
                    center: add(
                        at(self.points, mid),
                        scale(forward, self.body_center_offset),
                    ),
                    forward,
                    left: [-forward[1], forward[0]],
                    motion,
                };
                if self.footprint(pose, work)? {
                    return Ok(());
                }
            }
        }
        if depth == MAX_TIME_DEPTH {
            return Err(SweepRejection::Unproven);
        }
        self.interval(start, mid, depth + 1, work)?;
        self.interval(mid, end, depth + 1, work)
    }

    fn footprint(&self, pose: Pose, work: &mut usize) -> Result<bool, SweepRejection> {
        debit(work, (self.edge_work + self.boundary.len()) * 4)?;
        let forward = scale(pose.forward, self.half_length);
        let side = scale(pose.left, self.half_width);
        let body = [
            add(add(pose.center, forward), side),
            add(sub(pose.center, forward), side),
            sub(sub(pose.center, forward), side),
            sub(add(pose.center, forward), side),
        ];
        for point in body {
            if !self.surface.iter().any(|ring| {
                let (inside, distance) = polygon_distance(ring, point);
                inside || distance <= GUARD
            }) {
                return Err(SweepRejection::OutsideSurface);
            }
        }
        let in_body = |q| {
            let relative = sub(q, pose.center);
            dot(relative, pose.forward).abs() <= self.half_length + GUARD
                && dot(relative, pose.left).abs() <= self.half_width + GUARD
        };
        for &(a, b) in self.boundary {
            // 外部边界整体落入车身的反例不一定会与车身周长相交。
            if in_body(a) || in_body(b) {
                return Ok(false);
            }
            for (&u, &v) in body.iter().zip(body.iter().cycle().skip(1)) {
                if segment_distance(a, b, u, v) <= pose.motion + GUARD {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

#[derive(Clone, Copy)]
struct Pose {
    center: Point,
    forward: Point,
    left: Point,
    motion: f64,
}

fn exposed_edges(
    surface: &[Vec<Point>],
    work: &mut usize,
) -> Result<Vec<(Point, Point)>, SweepRejection> {
    let edges: Vec<_> = surface
        .iter()
        .enumerate()
        .flat_map(|(index, ring)| {
            ring.iter()
                .zip(ring.iter().cycle().skip(1))
                .filter(|(a, b)| a != b)
                .map(move |(&a, &b)| (index, a, b))
        })
        .collect();
    let mut exposed = Vec::new();
    for &(index, a, b) in &edges {
        let mut cuts = vec![0.0, 1.0];
        let v = sub(b, a);
        let vv = dot(v, v);
        for &(other, c, d) in &edges {
            debit(work, 1)?;
            if other == index {
                continue;
            }
            let w = sub(d, c);
            let offset = sub(c, a);
            let det = cross(v, w);
            if det != 0.0 {
                let t = cross(offset, w) / det;
                let u = cross(offset, v) / det;
                if (0.0..1.0).contains(&t) && (-GUARD..=1.0 + GUARD).contains(&u) {
                    cuts.push(t);
                }
            }
            // 相邻面的重合边也可能改变子段的覆盖关系。
            if cross(v, offset).abs() <= GUARD * vv.sqrt()
                && cross(v, sub(d, a)).abs() <= GUARD * vv.sqrt()
            {
                for point in [c, d] {
                    let t = dot(sub(point, a), v) / vv;
                    if (0.0..1.0).contains(&t) {
                        cuts.push(t);
                    }
                }
            }
        }
        cuts.sort_unstable_by(f64::total_cmp);
        cuts.dedup();
        for window in cuts.windows(2) {
            let point = add(a, scale(v, (window[0] + window[1]) * 0.5));
            // 切分后的开放子段不跨任何其他面边界。只去除能确定落在
            // 另一面内部的子段。保留重合或舍入误差内无法确定的边。
            let mut covered = false;
            for (other, ring) in surface.iter().enumerate() {
                if other != index {
                    debit(work, ring.len())?;
                    let (inside, distance) = polygon_distance(ring, point);
                    if inside && distance > GUARD {
                        covered = true;
                        break;
                    }
                }
            }
            if !covered {
                exposed.push((add(a, scale(v, window[0])), add(a, scale(v, window[1]))));
            }
        }
    }
    if exposed.is_empty() {
        return Err(SweepRejection::InvalidInput);
    }
    Ok(exposed)
}

fn segment_distance(a: Point, b: Point, c: Point, d: Point) -> f64 {
    let v = sub(b, a);
    let w = sub(d, c);
    let det = cross(v, w);
    if det != 0.0 {
        let offset = sub(c, a);
        let t = cross(offset, w) / det;
        let u = cross(offset, v) / det;
        if (-GUARD..=1.0 + GUARD).contains(&t) && (-GUARD..=1.0 + GUARD).contains(&u) {
            return 0.0;
        }
    }
    point_segment_distance(a, c, d)
        .min(point_segment_distance(b, c, d))
        .min(point_segment_distance(c, a, b))
        .min(point_segment_distance(d, a, b))
}

fn point_segment_distance(p: Point, a: Point, b: Point) -> f64 {
    let ab = sub(b, a);
    let ap = sub(p, a);
    let squared_length = dot(ab, ab);
    if squared_length == 0.0 {
        return norm(ap);
    }
    let along = (dot(ap, ab) / squared_length).clamp(0.0, 1.0);
    norm(sub(ap, scale(ab, along)))
}

fn polygon_distance(ring: &[Point], p: Point) -> (bool, f64) {
    let mut inside = false;
    let mut distance = f64::INFINITY;
    for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        let ab = sub(b, a);
        let ap = sub(p, a);
        let squared_length = dot(ab, ab);
        let along = if squared_length > 0.0 {
            (dot(ap, ab) / squared_length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        distance = distance.min(norm(sub(ap, scale(ab, along))));
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let ray_intersection = a[0] + ab[0] * (p[1] - a[1]) / ab[1];
            inside ^= p[0] < ray_intersection;
        }
    }
    (inside, distance)
}

fn debit(work: &mut usize, amount: usize) -> Result<(), SweepRejection> {
    *work = work.checked_sub(amount).ok_or(SweepRejection::WorkLimit)?;
    Ok(())
}

fn derivative<const N: usize, const D: usize>(controls: [Point; N]) -> [Point; D] {
    std::array::from_fn(|i| scale(sub(controls[i + 1], controls[i]), D as f64))
}

fn at<const N: usize>(mut controls: [Point; N], t: f64) -> Point {
    for width in (1..N).rev() {
        for i in 0..width {
            controls[i] = add(scale(controls[i], 1.0 - t), scale(controls[i + 1], t));
        }
    }
    controls[0]
}

fn hull_radius(controls: impl IntoIterator<Item = Point>) -> f64 {
    controls.into_iter().map(norm).fold(0.0, f64::max)
}

fn product_error(a: f64, b: f64, da: f64, db: f64) -> f64 {
    a * db + b * da + da * db
}

fn add(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale(a: Point, factor: f64) -> Point {
    [a[0] * factor, a[1] * factor]
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn cross(a: Point, b: Point) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn norm(a: Point) -> f64 {
    a[0].hypot(a[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: RoadVehicleGeometry = RoadVehicleGeometry {
        wheelbase_mm: 2_500,
        track_width_mm: 1_500,
        reference_height_mm: 350,
        rear_overhang_mm: 900,
        width_mm: 1_800,
        bottom_height_mm: -200,
        top_height_mm: 1_100,
        max_steering_angle_rad: 0.55,
        max_steering_rate_rad_s: 0.4,
    };
    const STRAIGHT: [[f64; 3]; 6] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [3.0, 0.0, 0.0],
        [4.0, 0.0, 0.0],
        [5.0, 0.0, 0.0],
    ];

    fn road(left: f64, right: f64, half_width: f64) -> Vec<Point> {
        vec![
            [left, -half_width],
            [right, -half_width],
            [right, half_width],
            [left, half_width],
        ]
    }

    fn certify_straight(road: &[Vec<Point>], work: &mut usize) -> Result<(), SweepRejection> {
        SweepSurface::prepare(road, work)?.certify(STRAIGHT, CAR, 4_500, 1.2, work)
    }

    #[test]
    fn the_same_surface_charges_preparation_once_without_changing_the_proof() {
        let road = [road(-2.0, 3.0, 1.6), road(2.97, 9.0, 1.6)];
        let mut work = 200_000;
        let surface = SweepSurface::prepare(&road, &mut work).expect("prepare surface");
        let prepared = 200_000 - work;
        let after_prepare = work;
        assert_eq!(
            surface.certify(STRAIGHT, CAR, 4_500, 1.2, &mut work),
            Ok(())
        );
        let proof = after_prepare - work;
        assert_eq!(
            surface.certify(STRAIGHT, CAR, 4_500, 1.2, &mut work),
            Ok(())
        );
        assert!(prepared > 0);
        assert_eq!(200_000 - work, prepared + 2 * proof);

        let mut fresh = 200_000;
        assert_eq!(certify_straight(&road, &mut fresh), Ok(()));
        assert_eq!(certify_straight(&road, &mut fresh), Ok(()));
        assert_eq!(200_000 - fresh, 2 * prepared + 2 * proof);
        assert_eq!(
            surface.certify(STRAIGHT, CAR, 4_500, 1.2, &mut (proof - 1)),
            Err(SweepRejection::WorkLimit)
        );
    }

    #[test]
    fn certifies_a_body_spanning_overlapping_road_parts() {
        let road = [road(-2.0, 3.0, 1.6), road(2.97, 9.0, 1.6)];
        assert_eq!(certify_straight(&road, &mut 200_000), Ok(()));
    }

    #[test]
    fn rejects_a_body_that_leaves_its_road_even_if_its_center_fits() {
        let road = [road(-2.0, 9.0, 0.8)];
        assert_eq!(
            certify_straight(&road, &mut 200_000),
            Err(SweepRejection::OutsideSurface)
        );
    }

    #[test]
    fn incomplete_proof_preserves_the_work_limit() {
        let road = [road(-2.0, 9.0, 1.6)];
        assert_eq!(
            certify_straight(&road, &mut 1),
            Err(SweepRejection::WorkLimit)
        );
    }
}
