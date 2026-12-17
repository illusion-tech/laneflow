//! 连续连接曲线的车型与可行驶面资格。此处只使用明确提供的路面。

use laneflow_static_contract::{
    CANONICAL_POINT_COMPONENT_MAX_METERS, CANONICAL_POINT_COMPONENT_MIN_METERS,
    RoadVehicleGeometry, SPATIAL_MIN_SEGMENT_LENGTH_METERS, hypot_rte_f32,
};
use laneflow_static_network::{CanonicalPoint, SegmentGeometry};

type Point = [f64; 2];

const GUARD: f64 = 1.0e-8;
/// 判定边界离车身足够远、不必逐段求距离时留出的余量。
const FAR_EDGE_SLACK_METERS: f64 = 1.0e-3;
/// 越出记录中轮廓取样点的最大间距。
const EXCURSION_OUTLINE_STEP_METERS: f64 = 0.25;
/// 小于该距离的越出视为面与面接缝处的数值误差。
const EXCURSION_TOLERANCE_METERS: f64 = 1.0e-6;
/// 名义路幅的扫掠证明每侧内收的宽度。
pub(crate) const WIDTH_PROOF_MARGIN_METERS: f64 = 0.01;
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

/// 沿已发布折弦取样得到的越出范围。只作记录，不是证明：姿态沿每条弦按固定间距
/// 取点，轮廓也按固定间距取点，比间距窄的缺口可能采不到。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SampledExcursion {
    /// 首个越出姿态在折弦上的累计弧长，单位米。
    pub from_m: f64,
    /// 末个越出姿态在折弦上的累计弧长，单位米。
    pub to_m: f64,
    /// 取样点到路面的最大距离，单位米。
    pub max_m: f64,
}

impl SampledExcursion {
    /// 合并同一连接上前后两段的结果，后一段的弧长先加上偏移。
    pub(crate) fn join(earlier: Option<Self>, later: Option<Self>, offset_m: f64) -> Option<Self> {
        let later = later.map(|row| Self {
            from_m: row.from_m + offset_m,
            to_m: row.to_m + offset_m,
            max_m: row.max_m,
        });
        match (earlier, later) {
            (Some(a), Some(b)) => Some(Self {
                from_m: a.from_m.min(b.from_m),
                to_m: a.to_m.max(b.to_m),
                max_m: a.max_m.max(b.max_m),
            }),
            (row, None) | (None, row) => row,
        }
    }
}

/// 路面的外边界只依赖原始面。准备后可以在同一机动的候选和车型之间复用。
pub(crate) struct SweepSurface<'a> {
    rings: &'a [Vec<Point>],
    boundary: Vec<BoundaryEdge>,
    ring_edges: usize,
}

/// 外边界的一条边，连同包住它的圆。
struct BoundaryEdge {
    ends: (Point, Point),
    middle: Point,
    radius: f64,
}

impl BoundaryEdge {
    fn new(ends: (Point, Point)) -> Self {
        let (a, b) = ends;
        Self {
            ends,
            middle: scale(add(a, b), 0.5),
            radius: norm(sub(b, a)) * 0.5,
        }
    }

    /// 整条边到 `center` 的距离是否都大于 `reach`。余量远大于坐标的舍入误差。
    fn beyond(&self, center: Point, reach: f64) -> bool {
        norm(sub(center, self.middle)) > reach + self.radius + FAR_EDGE_SLACK_METERS
    }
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
            boundary: exposed_edges(rings, work)?
                .into_iter()
                .map(BoundaryEdge::new)
                .collect(),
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
        let rear = f64::from(geometry.rear_overhang_mm) / 1_000.0;
        let front = f64::from(length_mm) / 1_000.0 - rear;
        let half_width = f64::from(geometry.width_mm) / 2_000.0;
        let envelope = Envelope {
            wheelbase: f64::from(geometry.wheelbase_mm) / 1_000.0,
            half_track: f64::from(geometry.track_width_mm) / 2_000.0,
            half_length: (front + rear) * 0.5,
            body_center_offset: (front - rear) * 0.5,
            half_width,
            rear_axle_radius: libm::hypot(front.max(rear), half_width),
            max_steering: f64::from(geometry.max_steering_angle_rad),
            max_rate: f64::from(geometry.max_steering_rate_rad_s),
        };
        self.sweep(controls, envelope, speed_m_s)
            .interval(0.0, 1.0, 0, work)
    }

    /// 只核对五次曲线本身是否全程位于路面内。连接的几何资格不取决于车型，
    /// 因此不施加转向限值，也不展开车身。
    pub(crate) fn certify_centerline(
        &self,
        controls: [[f64; 3]; 6],
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        if controls
            .iter()
            .any(|p| p[1] != controls[0][1] || p.iter().any(|v| !v.is_finite()))
        {
            return Err(SweepRejection::InvalidInput);
        }
        self.sweep(controls, Envelope::CENTERLINE, 0.0)
            .interval(0.0, 1.0, 0, work)
    }

    fn sweep(&self, controls: [[f64; 3]; 6], envelope: Envelope, speed_m_s: f64) -> Sweep<'_> {
        let points = controls.map(|p| [p[0], p[2]]);
        let velocity = derivative::<6, 5>(points);
        let acceleration = derivative::<5, 4>(velocity);
        let jerk = derivative::<4, 3>(acceleration);
        let snap = derivative::<3, 2>(jerk);
        Sweep {
            surface: self,
            points,
            velocity,
            acceleration,
            jerk,
            derivative_limits: [
                hull_radius(acceleration),
                hull_radius(jerk),
                hull_radius(snap),
            ],
            wheelbase: envelope.wheelbase,
            half_track: envelope.half_track,
            half_length: envelope.half_length,
            body_center_offset: envelope.body_center_offset,
            half_width: envelope.half_width,
            rear_axle_radius: envelope.rear_axle_radius,
            max_steering: envelope.max_steering,
            max_rate: envelope.max_rate,
            speed_m_s,
        }
    }

    /// 用编译器冻结平面折弦的 binary32 运算预检候选。实际发布后还须校验
    /// 读回值，因为切分车道边会重新累计局部弧长。现只用于对照预检与读回的单元测试。
    #[cfg(test)]
    pub(crate) fn certify_candidate_chords(
        &self,
        points: &[[f64; 3]],
        geometry: RoadVehicleGeometry,
        length_mm: u32,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        if geometry.validate(length_mm).is_err() {
            return Err(SweepRejection::InvalidInput);
        }
        self.candidate_chords(points, ChordBody::new(geometry, length_mm), work)
    }

    /// 以同一套 binary32 运算预检候选折弦的中心线。
    pub(crate) fn certify_centerline_chords(
        &self,
        points: &[[f64; 3]],
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        self.candidate_chords(points, ChordBody::CENTERLINE, work)
    }

    fn candidate_chords(
        &self,
        points: &[[f64; 3]],
        body: ChordBody,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        if points.len() < 2 {
            return Err(SweepRejection::InvalidInput);
        }
        let mut start = quantize_point(points[0])?;
        let mut cumulative = 0.0;
        for &point in &points[1..] {
            let end = quantize_point(point)?;
            let segment = candidate_segment(start, end, cumulative)?;
            self.certify_sampled_chord([start, end], segment, cumulative, body, work)?;
            cumulative = segment.cumulative_end_meters;
            start = end;
        }
        Ok(())
    }

    /// 核验制品的实际采样切向和弧长。每条弦都包括两端，折点两侧的车身
    /// 姿态均须落在授权路面内。
    pub(crate) fn certify_published_chords(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        geometry: RoadVehicleGeometry,
        length_mm: u32,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        if geometry.validate(length_mm).is_err() {
            return Err(SweepRejection::InvalidInput);
        }
        self.published_chords(points, segments, ChordBody::new(geometry, length_mm), work)
    }

    /// 核验制品中连接的规范中心线。每条弦连同两端都须落在授权路面内。
    pub(crate) fn certify_published_centerline(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        self.published_chords(points, segments, ChordBody::CENTERLINE, work)
    }

    fn published_chords(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        body: ChordBody,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        if points.len() < 2 || points.len() - 1 != segments.len() {
            return Err(SweepRejection::InvalidInput);
        }
        let mut cumulative = 0.0;
        for (pair, &segment) in points.windows(2).zip(segments) {
            self.certify_sampled_chord([pair[0], pair[1]], segment, cumulative, body, work)?;
            cumulative = segment.cumulative_end_meters;
        }
        Ok(())
    }

    /// 取样估计车身沿已发布折弦越出路面的区间和最大越出量。
    pub(crate) fn sample_vehicle_excursion(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        geometry: RoadVehicleGeometry,
        length_mm: u32,
    ) -> Option<SampledExcursion> {
        self.sample_excursion(points, segments, ChordBody::new(geometry, length_mm))
    }

    /// 核验以折弦为轴、按给定宽度展开的路幅。每条弦扫过的整条带都须落在授权路面内。
    /// 路幅与车道条带等宽，沿车道时两侧贴边，所以证明时每侧内收
    /// [`WIDTH_PROOF_MARGIN_METERS`]，留给规范坐标的量化。
    pub(crate) fn certify_published_width(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        width_m: f64,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        let proven = width_m - 2.0 * WIDTH_PROOF_MARGIN_METERS;
        if !proven.is_finite() || proven <= 0.0 {
            return Err(SweepRejection::InvalidInput);
        }
        self.published_chords(points, segments, ChordBody::band(proven), work)
    }

    /// 取样估计以折弦为轴、按给定宽度展开的路幅越出路面的区间和最大越出量。
    pub(crate) fn sample_width_excursion(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        width_m: f64,
    ) -> Option<SampledExcursion> {
        self.sample_excursion(points, segments, ChordBody::band(width_m))
    }

    fn sample_excursion(
        &self,
        points: &[CanonicalPoint],
        segments: &[SegmentGeometry],
        body: ChordBody,
    ) -> Option<SampledExcursion> {
        if points.len() < 2 || points.len() - 1 != segments.len() {
            return None;
        }
        let outline = body.outline();
        let mut found: Option<SampledExcursion> = None;
        let mut station = 0.0;
        for (pair, segment) in points.windows(2).zip(segments) {
            let tangent = [f64::from(segment.tangent[0]), f64::from(segment.tangent[2])];
            let length = norm(tangent);
            let chord = f64::from(segment.length_meters);
            if length > 0.0 && length.is_finite() && chord.is_finite() {
                let forward = scale(tangent, 1.0 / length);
                let left = [-forward[1], forward[0]];
                let start = [f64::from(pair[0].x), f64::from(pair[0].z)];
                let delta = sub([f64::from(pair[1].x), f64::from(pair[1].z)], start);
                // 弦的两端之外，弦内部也按同一间距取姿态。
                let steps = ((chord / EXCURSION_OUTLINE_STEP_METERS).ceil() as usize).max(1);
                for step in 0..=steps {
                    let fraction = step as f64 / steps as f64;
                    let at = station + chord * fraction;
                    let center = add(
                        add(start, scale(delta, fraction)),
                        scale(forward, body.center_offset),
                    );
                    let worst = outline
                        .iter()
                        .map(|&[along, across]| {
                            self.outside_distance(add(
                                add(center, scale(forward, along)),
                                scale(left, across),
                            ))
                        })
                        .fold(0.0, f64::max);
                    if worst > EXCURSION_TOLERANCE_METERS {
                        found = Some(found.map_or(
                            SampledExcursion {
                                from_m: at,
                                to_m: at,
                                max_m: worst,
                            },
                            |row| SampledExcursion {
                                from_m: row.from_m.min(at),
                                to_m: row.to_m.max(at),
                                max_m: row.max_m.max(worst),
                            },
                        ));
                    }
                }
            }
            station += chord;
        }
        found
    }

    /// 点到路面并集的距离，位于任一面内时为零。
    fn outside_distance(&self, point: Point) -> f64 {
        let mut nearest = f64::INFINITY;
        for ring in self.rings {
            let (inside, distance) = polygon_distance(ring, point);
            if inside {
                return 0.0;
            }
            nearest = nearest.min(distance);
        }
        nearest
    }

    fn certify_sampled_chord(
        &self,
        [start, end]: [CanonicalPoint; 2],
        segment: SegmentGeometry,
        start_s: f32,
        body: ChordBody,
        work: &mut usize,
    ) -> Result<(), SweepRejection> {
        debit(work, 1)?;
        if !valid_point(start)
            || !valid_point(end)
            || start.y != end.y
            || (start.x == end.x && start.z == end.z)
            || segment.tangent[1] != 0.0
            || segment.up != [0.0, 1.0, 0.0]
            || !segment.length_meters.is_finite()
            || segment.length_meters <= SPATIAL_MIN_SEGMENT_LENGTH_METERS
            || !segment.cumulative_end_meters.is_finite()
            || segment.cumulative_end_meters <= start_s
        {
            return Err(SweepRejection::InvalidInput);
        }
        // Spatial 会对制品切向再次按 binary32 归一化。连续平移矩形使用这条
        // 轴；把折弦相对该轴的横向分量也纳入包络。
        let tangent = normalize_f32(segment.tangent)?.map(f64::from);
        let tangent = [tangent[0], tangent[2]];
        let tangent_length = norm(tangent);
        let forward = scale(tangent, 1.0 / tangent_length);
        let left = [-forward[1], forward[0]];
        let origin = [f64::from(start.x), f64::from(start.z)];
        let delta = sub([f64::from(end.x), f64::from(end.z)], origin);

        // Spatial 的选段使 geometry_s 位于这段累计范围。累计长度相减再除以
        // 弦长可能大于 1；另外纳入读取首末点时直接选取的两个端点。
        let ratio_max =
            ((segment.cumulative_end_meters - start_s) / segment.length_meters).max(1.0);
        if !ratio_max.is_finite() {
            return Err(SweepRejection::InvalidInput);
        }
        let error_x = sample_axis_error(start.x, end.x, f64::from(ratio_max));
        let error_z = sample_axis_error(start.z, end.z, f64::from(ratio_max));
        let pose = Pose {
            center: add(
                add(origin, scale(delta, 0.5)),
                scale(forward, body.center_offset),
            ),
            forward,
            left,
            motion: libm::hypot(error_x, error_z),
        };
        // 同时覆盖数学单位轴与直接采用 binary32 方向分量的矩形。
        let axis_scale = tangent_length.max(1.0);
        let half_length = body.half_length * axis_scale
            + body.center_offset.abs() * (tangent_length - 1.0).abs()
            + dot(delta, forward).abs() * 0.5;
        let half_width = body.half_width * axis_scale + dot(delta, left).abs() * 0.5;
        if self.footprint(pose, half_length, half_width, work)? {
            return Ok(());
        }
        Err(SweepRejection::Unproven)
    }

    fn footprint(
        &self,
        pose: Pose,
        half_length: f64,
        half_width: f64,
        work: &mut usize,
    ) -> Result<bool, SweepRejection> {
        debit(work, (self.ring_edges + self.boundary.len()) * 4)?;
        let forward = scale(pose.forward, half_length);
        let side = scale(pose.left, half_width);
        let body = [
            add(add(pose.center, forward), side),
            add(sub(pose.center, forward), side),
            sub(sub(pose.center, forward), side),
            sub(add(pose.center, forward), side),
        ];
        for point in body {
            if !self.rings.iter().any(|ring| {
                let (inside, distance) = polygon_distance(ring, point);
                inside || distance <= GUARD
            }) {
                return Err(SweepRejection::OutsideSurface);
            }
        }
        let in_body = |q| {
            let relative = sub(q, pose.center);
            dot(relative, pose.forward).abs() <= half_length + GUARD
                && dot(relative, pose.left).abs() <= half_width + GUARD
        };
        let reach = libm::hypot(half_length, half_width) + pose.motion;
        for edge in &self.boundary {
            // 额度已按全部边界扣除。够不到车身的边既不在车身内，也不会与周长接触；与车身
            // 周长近乎平行的远边，逐段求交时会因舍入得到相交，在这里一并排除。
            if edge.beyond(pose.center, reach) {
                continue;
            }
            let (a, b) = edge.ends;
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

struct Sweep<'a> {
    surface: &'a SweepSurface<'a>,
    points: [Point; 6],
    velocity: [Point; 5],
    acceleration: [Point; 4],
    jerk: [Point; 3],
    derivative_limits: [f64; 3],
    wheelbase: f64,
    half_track: f64,
    half_length: f64,
    body_center_offset: f64,
    half_width: f64,
    rear_axle_radius: f64,
    max_steering: f64,
    max_rate: f64,
    speed_m_s: f64,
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
        let sample_curvature = c / cube(velocity);
        // 转向限值施加于每个前轮。内侧前轮的转角和角速率最大，须能向前滚动。
        let sample_tangent = (self.wheelbase * sample_curvature).abs();
        let sample_forward = 1.0 - self.half_track * sample_curvature.abs();
        if sample_forward <= 0.0 || libm::atan2(sample_tangent, sample_forward) > self.max_steering
        {
            return Err(SweepRejection::SteeringAngle);
        }
        // κ' 按弧长求导，约分后分母为 |v|⁶。
        let rate_numerator = h * vv - 3.0 * c * va;
        let sample_rate =
            rate_numerator.abs() / sixth_power(velocity) * self.wheelbase * self.speed_m_s
                / (sample_forward * sample_forward + sample_tangent * sample_tangent);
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
            let curvature = (c.abs() + eva) / cube(lower_speed);
            let rate_bound = (rate_numerator.abs()
                + product_error(h.abs(), vv, eh, evv)
                + 3.0 * product_error(c.abs(), va.abs(), eva, eva))
                * self.wheelbase
                * self.speed_m_s
                / sixth_power(lower_speed);
            // 以曲率上界取内侧前轮滚动分量的下界；角速率可用量只计这一分量，偏保守。
            let forward = 1.0 - self.half_track * curvature;
            if forward > GUARD
                && libm::atan2(self.wheelbase * curvature, forward) + GUARD <= self.max_steering
                && rate_bound + GUARD <= self.max_rate * forward * forward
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
                if self
                    .surface
                    .footprint(pose, self.half_length, self.half_width, work)?
                {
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
}

#[derive(Clone, Copy)]
struct Pose {
    center: Point,
    forward: Point,
    left: Point,
    motion: f64,
}

/// 连续扫掠时随后轴轨迹移动的包络与转向限值。
#[derive(Clone, Copy)]
struct Envelope {
    wheelbase: f64,
    half_track: f64,
    half_length: f64,
    body_center_offset: f64,
    half_width: f64,
    rear_axle_radius: f64,
    max_steering: f64,
    max_rate: f64,
}

impl Envelope {
    /// 没有车身、不受转向限制，只剩轨迹本身。
    const CENTERLINE: Self = Self {
        wheelbase: 0.0,
        half_track: 0.0,
        half_length: 0.0,
        body_center_offset: 0.0,
        half_width: 0.0,
        rear_axle_radius: 0.0,
        max_steering: f64::INFINITY,
        max_rate: f64::INFINITY,
    };
}

#[derive(Clone, Copy)]
struct ChordBody {
    half_length: f64,
    half_width: f64,
    center_offset: f64,
}

impl ChordBody {
    /// 没有长度、只有给定宽度的横截面。
    fn band(width_m: f64) -> Self {
        Self {
            half_length: 0.0,
            half_width: width_m * 0.5,
            center_offset: 0.0,
        }
    }

    const CENTERLINE: Self = Self {
        half_length: 0.0,
        half_width: 0.0,
        center_offset: 0.0,
    };

    /// 矩形周界上的取样点，以矩形中心为原点，分量依次为纵向和横向。四角必取，
    /// 其余按不超过固定间距均分。长度为零时退化为一条横向线段。
    fn outline(self) -> Vec<Point> {
        let spread = |half: f64| -> Vec<f64> {
            let pieces = (2.0 * half / EXCURSION_OUTLINE_STEP_METERS).ceil().max(1.0) as usize;
            (0..=pieces)
                .map(|i| -half + 2.0 * half * i as f64 / pieces as f64)
                .collect()
        };
        let across = spread(self.half_width);
        if self.half_length == 0.0 {
            return across.into_iter().map(|v| [0.0, v]).collect();
        }
        let along = spread(self.half_length);
        let mut points = Vec::with_capacity(2 * (along.len() + across.len()));
        for &u in &along {
            points.push([u, -self.half_width]);
            points.push([u, self.half_width]);
        }
        for &v in &across[1..across.len() - 1] {
            points.push([-self.half_length, v]);
            points.push([self.half_length, v]);
        }
        points
    }

    fn new(geometry: RoadVehicleGeometry, length_mm: u32) -> Self {
        let half_length = f64::from(length_mm) / 2_000.0;
        Self {
            half_length,
            half_width: f64::from(geometry.width_mm) / 2_000.0,
            center_offset: half_length - f64::from(geometry.rear_overhang_mm) / 1_000.0,
        }
    }
}

fn valid_point(point: CanonicalPoint) -> bool {
    [point.x, point.y, point.z].into_iter().all(|axis| {
        (CANONICAL_POINT_COMPONENT_MIN_METERS..=CANONICAL_POINT_COMPONENT_MAX_METERS)
            .contains(&axis)
    })
}

fn quantize_point(point: [f64; 3]) -> Result<CanonicalPoint, SweepRejection> {
    let [x, y, z] = point.map(|component| canonical_zero(component as f32));
    let canonical = CanonicalPoint { x, y, z };
    if !valid_point(canonical) {
        return Err(SweepRejection::InvalidInput);
    }
    Ok(canonical)
}

fn candidate_segment(
    start: CanonicalPoint,
    end: CanonicalPoint,
    cumulative: f32,
) -> Result<SegmentGeometry, SweepRejection> {
    // 与 compiler::spatial_freeze 的 canonical_spatial_chord 和
    // normalize_spatial_vector 运算一致。这里只接收平面候选，上向量固定。
    if start.y != end.y {
        return Err(SweepRejection::InvalidInput);
    }
    let delta = [end.x - start.x, end.y - start.y, end.z - start.z].map(canonical_zero);
    let length_meters = hypot_rte_f32(hypot_rte_f32(delta[0], delta[1]), delta[2]);
    if length_meters <= SPATIAL_MIN_SEGMENT_LENGTH_METERS {
        return Err(SweepRejection::InvalidInput);
    }
    Ok(SegmentGeometry {
        length_meters,
        cumulative_end_meters: cumulative + length_meters,
        tangent: normalize_f32(delta)?,
        up: [0.0, 1.0, 0.0],
    })
}

fn normalize_f32(vector: [f32; 3]) -> Result<[f32; 3], SweepRejection> {
    if vector.iter().any(|v| !v.is_finite()) {
        return Err(SweepRejection::InvalidInput);
    }
    let max_axis = vector[0].abs().max(vector[1].abs()).max(vector[2].abs());
    if max_axis == 0.0 {
        return Err(SweepRejection::InvalidInput);
    }
    let scaled = vector.map(|v| v / max_axis);
    let length = hypot_rte_f32(hypot_rte_f32(scaled[0], scaled[1]), scaled[2]);
    Ok(scaled.map(|v| canonical_zero(v / length)))
}

fn cube(x: f64) -> f64 {
    x * x * x
}

fn sixth_power(x: f64) -> f64 {
    let square = x * x;
    square * (square * square)
}

fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

fn sample_axis_error(start: f32, end: f32, ratio_max: f64) -> f64 {
    if start == end {
        return 0.0;
    }
    let delta_f32 = f64::from(end - start);
    let delta = f64::from(end) - f64::from(start);
    let product_max = delta_f32.abs() * ratio_max;
    let roundoff = f64::from(f32::EPSILON) * 0.5;
    let subnormal = f64::from(f32::from_bits(1)) * 0.5;
    let product_error = roundoff * product_max + subnormal;
    let sum_error = roundoff * (f64::from(start).abs() + product_max + product_error) + subnormal;
    // 先比较实际分段插值与精确位置，再把比值超过 1 的部分截回闭弦。
    (delta_f32 - delta).abs() * ratio_max
        + delta.abs() * (ratio_max - 1.0)
        + product_error
        + sum_error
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
    libm::hypot(a[0], a[1])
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

    /// 以两端的位置、切向和曲率拟合一段圆弧的五次曲线。
    fn arc(radius: f64, angle: f64) -> [[f64; 3]; 6] {
        let length = radius * angle;
        let end = |phi: f64| {
            let point = [
                radius * libm::sin(phi),
                0.0,
                radius * (1.0 - libm::cos(phi)),
            ];
            let first = [length * libm::cos(phi), 0.0, length * libm::sin(phi)];
            let second = [
                -length * length / radius * libm::sin(phi),
                0.0,
                length * length / radius * libm::cos(phi),
            ];
            (point, first, second)
        };
        let (p0, d0, a0) = end(0.0);
        let (p1, d1, a1) = end(angle);
        let combine = |p: [f64; 3], d: [f64; 3], a: [f64; 3], sign: f64, order: f64| {
            std::array::from_fn(|i| {
                p[i] + sign * order * d[i] / 5.0 + if order == 2.0 { a[i] / 20.0 } else { 0.0 }
            })
        };
        [
            p0,
            combine(p0, d0, a0, 1.0, 1.0),
            combine(p0, d0, a0, 1.0, 2.0),
            combine(p1, d1, a1, -1.0, 2.0),
            combine(p1, d1, a1, -1.0, 1.0),
            p1,
        ]
    }

    #[test]
    fn steering_limit_applies_to_each_front_wheel() {
        // 轴距 2.5 m、轮距 1.5 m、最大角 0.55 rad：单轨近似的最小半径约 4.08 m，
        // 按内侧前轮计为 4.83 m。4.45 m 的弯只在后一种算法下超限。
        let open = [road(-20.0, 20.0, 20.0)];
        let mut work = 2_000_000;
        let surface = SweepSurface::prepare(&open, &mut work).expect("prepare surface");
        let angle = 30.0_f64.to_radians();
        assert_eq!(
            surface.certify(arc(4.45, angle), CAR, 4_500, 1.2, &mut work),
            Err(SweepRejection::SteeringAngle)
        );
        assert_eq!(
            surface.certify(arc(6.0, angle), CAR, 4_500, 1.2, &mut work),
            Ok(())
        );
        // 中心线的资格与车型无关，同一条弯照常通过。
        assert_eq!(
            surface.certify_centerline(arc(4.45, angle), &mut work),
            Ok(())
        );
    }

    fn published(points: &[[f32; 3]]) -> (Vec<CanonicalPoint>, Vec<SegmentGeometry>) {
        let points: Vec<_> = points
            .iter()
            .map(|&[x, y, z]| CanonicalPoint { x, y, z })
            .collect();
        let mut cumulative = 0.0;
        let segments = points
            .windows(2)
            .map(|pair| {
                let segment = candidate_segment(pair[0], pair[1], cumulative).expect("chord");
                cumulative = segment.cumulative_end_meters;
                segment
            })
            .collect();
        (points, segments)
    }

    #[test]
    fn sampled_excursion_reports_where_and_how_far_the_body_leaves_the_road() {
        // 路面在 x 方向从 -2 m 到 9 m，半宽 0.8 m；车身半宽 0.9 m，车头在后轴前 3.6 m。
        let narrow = [road(-2.0, 9.0, 0.8)];
        let surface = SweepSurface::prepare(&narrow, &mut 200_000).expect("prepare surface");
        let (points, segments) = published(&[[0.0, 0.0, 0.0], [2.5, 0.0, 0.0], [5.0, 0.0, 0.0]]);
        let body = surface
            .sample_vehicle_excursion(&points, &segments, CAR, 4_500)
            .expect("body wider than the road");
        assert_eq!((body.from_m, body.to_m), (0.0, 5.0));
        assert!((body.max_m - 0.1).abs() < 1.0e-9, "{body:?}");

        // 同一条折弦上，2 m 宽的路幅每侧越出 0.2 m，1.5 m 宽的路幅留在路面内。
        let wide = surface
            .sample_width_excursion(&points, &segments, 2.0)
            .expect("band wider than the road");
        assert!((wide.max_m - 0.2).abs() < 1.0e-9, "{wide:?}");
        assert_eq!(
            surface.sample_width_excursion(&points, &segments, 1.5),
            None
        );

        // 路面够宽时，只有车头伸出路面尽头的那些姿态越出。车头在后轴前 3.6 m，
        // 路面到 7 m 为止，弦内每 0.25 m 取一个姿态，从 3.5 m 起越出。
        let short = [road(-2.0, 7.0, 1.6)];
        let surface = SweepSurface::prepare(&short, &mut 200_000).expect("prepare surface");
        let body = surface
            .sample_vehicle_excursion(&points, &segments, CAR, 4_500)
            .expect("front overhang past the road end");
        assert_eq!((body.from_m, body.to_m), (3.5, 5.0));
        assert!((body.max_m - 1.6).abs() < 1.0e-9, "{body:?}");
    }

    #[test]
    fn a_notch_beside_the_chord_keeps_the_nominal_width_from_being_called_clear() {
        // 0.65 m 的直弦，3.2 m 的路幅。路面在弦中段一侧有宽 0.25 m、深 0.125 m 的缺口，
        // 没有碰到中心线，弦两端的横截面也都在路面内。
        let notched = [vec![
            [-1.0, -1.6],
            [1.65, -1.6],
            [1.65, 1.6],
            [0.45, 1.6],
            [0.45, 1.475],
            [0.2, 1.475],
            [0.2, 1.6],
            [-1.0, 1.6],
        ]];
        let mut work = 200_000;
        let surface = SweepSurface::prepare(&notched, &mut work).expect("prepare surface");
        let (points, segments) = published(&[[0.0, 0.0, 0.0], [0.65, 0.0, 0.0]]);
        assert_eq!(
            surface.certify_published_centerline(&points, &segments, &mut work),
            Ok(())
        );
        assert!(
            surface
                .certify_published_width(&points, &segments, 3.2, &mut work)
                .is_err()
        );
        // 弦内部的姿态采到缺口，记录落在缺口所在的那一段。
        let excursion = surface
            .sample_width_excursion(&points, &segments, 3.2)
            .expect("interior poses reach the notch");
        assert!(
            0.2 < excursion.from_m && excursion.to_m < 0.45,
            "{excursion:?}"
        );
        assert!(excursion.max_m > 0.0);

        // 没有缺口时路幅两侧只是贴边，证明成立。
        let plain = [road(-1.0, 1.65, 1.6)];
        let surface = SweepSurface::prepare(&plain, &mut work).expect("prepare surface");
        assert_eq!(
            surface.certify_published_width(&points, &segments, 3.2, &mut work),
            Ok(())
        );
        assert_eq!(
            surface.sample_width_excursion(&points, &segments, 3.2),
            None
        );
    }

    #[test]
    fn sampled_excursions_join_along_one_connector() {
        let first = SampledExcursion {
            from_m: 1.0,
            to_m: 2.0,
            max_m: 0.3,
        };
        let second = SampledExcursion {
            from_m: 0.5,
            to_m: 0.75,
            max_m: 0.5,
        };
        assert_eq!(
            SampledExcursion::join(Some(first), Some(second), 4.0),
            Some(SampledExcursion {
                from_m: 1.0,
                to_m: 4.75,
                max_m: 0.5,
            })
        );
        assert_eq!(
            SampledExcursion::join(None, Some(second), 4.0)
                .unwrap()
                .from_m,
            4.5
        );
        assert_eq!(SampledExcursion::join(Some(first), None, 4.0), Some(first));
    }

    #[test]
    fn centerline_fits_a_road_too_narrow_for_the_body() {
        let road = [road(-2.0, 9.0, 0.8)];
        let mut work = 200_000;
        let surface = SweepSurface::prepare(&road, &mut work).expect("prepare surface");
        assert_eq!(
            surface.certify(STRAIGHT, CAR, 4_500, 1.2, &mut work),
            Err(SweepRejection::OutsideSurface)
        );
        assert_eq!(surface.certify_centerline(STRAIGHT, &mut work), Ok(()));
        let chords = [[0.0, 0.0, 0.0], [2.5, 0.0, 0.0], [5.0, 0.0, 0.0]];
        assert_eq!(
            surface.certify_centerline_chords(&chords, &mut work),
            Ok(())
        );
        assert_eq!(
            surface.certify_centerline(STRAIGHT, &mut 0),
            Err(SweepRejection::WorkLimit)
        );
    }

    #[test]
    fn centerline_that_leaves_the_road_is_rejected() {
        let short = [road(-2.0, 4.0, 0.8)];
        let mut work = 200_000;
        let surface = SweepSurface::prepare(&short, &mut work).expect("prepare surface");
        assert_eq!(
            surface.certify_centerline(STRAIGHT, &mut work),
            Err(SweepRejection::OutsideSurface)
        );
        let chords = [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0]];
        assert_eq!(
            surface.certify_centerline_chords(&chords, &mut work),
            Err(SweepRejection::OutsideSurface)
        );
        // 路面的两部分之间留有缝隙时，中心线不能跨过去。
        let split = [road(-2.0, 2.0, 0.8), road(2.5, 9.0, 0.8)];
        let mut work = 200_000;
        let surface = SweepSurface::prepare(&split, &mut work).expect("prepare surface");
        assert_eq!(
            surface.certify_centerline(STRAIGHT, &mut work),
            Err(SweepRejection::OutsideSurface)
        );
    }

    #[test]
    fn candidate_chords_reject_a_body_past_the_road_end() {
        let road = [road(-2.0, 3.7, 1.6)];
        let mut work = 10_000;
        let surface = SweepSurface::prepare(&road, &mut work).expect("prepare surface");
        let chord = [[0.0, 0.0, 0.0], [0.15, 0.0, 0.0]];
        assert_eq!(
            surface.certify_candidate_chords(&chord, CAR, 4_500, &mut work),
            Err(SweepRejection::OutsideSurface)
        );
        assert_eq!(surface.certify_centerline_chords(&chord, &mut work), Ok(()));
    }

    #[test]
    fn analytic_sweep_does_not_certify_the_sampled_chord_poses() {
        let road = [road(-3.0, 26.0, 0.965)];
        let mut work = 600_000;
        let surface = SweepSurface::prepare(&road, &mut work).expect("prepare surface");
        let controls = [
            [0.0, 0.0, 0.0],
            [4.0, 0.0, 0.04],
            [8.0, 0.0, 0.06],
            [12.0, 0.0, 0.06],
            [16.0, 0.0, 0.04],
            [20.0, 0.0, 0.0],
        ];
        assert_eq!(
            surface.certify(controls, CAR, 4_500, 1.2, &mut work),
            Ok(())
        );

        // 三个点来自同一条缓拱曲线。折点处的解析切向是水平的，首弦仍有
        // 上升切向，车头外侧超过 0.965 m 的路面边线。
        let planar_controls = controls.map(|point| [point[0], point[2]]);
        let folded = [0.0, 0.5, 1.0].map(|t| {
            let [x, z] = at(planar_controls, t);
            [x, 0.0, z]
        });
        assert_eq!(
            surface.certify_candidate_chords(&folded, CAR, 4_500, &mut work),
            Err(SweepRejection::OutsideSurface)
        );
    }

    #[test]
    fn detects_a_narrow_notch_between_two_contained_chord_endpoints() {
        let road = [vec![
            [-3.0, -2.0],
            [18.0, -2.0],
            [18.0, 2.0],
            [7.02, 2.0],
            [7.02, 0.8],
            [7.0, 0.8],
            [7.0, 2.0],
            [-3.0, 2.0],
        ]];
        let mut work = 10_000;
        let surface = SweepSurface::prepare(&road, &mut work).expect("prepare surface");
        for x in [0.0, 12.0] {
            assert_eq!(
                surface.footprint(
                    Pose {
                        center: [x + 1.35, 0.0],
                        forward: [1.0, 0.0],
                        left: [0.0, 1.0],
                        motion: 0.0,
                    },
                    2.25,
                    0.9,
                    &mut work,
                ),
                Ok(true)
            );
        }
        let chord = [[0.0, 0.0, 0.0], [12.0, 0.0, 0.0]];
        assert_eq!(
            surface.certify_candidate_chords(&chord, CAR, 4_500, &mut work),
            Err(SweepRejection::Unproven)
        );
    }

    /// 判为够不到的边界，逐段求得的距离都大于所给范围；贴着范围的边界不跳过。
    #[test]
    fn a_skipped_boundary_edge_is_out_of_reach() {
        let mut skipped = 0;
        for n in 0..2_000 {
            let t = f64::from(n);
            let center = [
                7_000.0 + 9.0 * libm::sin(t * 0.7),
                -3_000.0 + 9.0 * libm::cos(t),
            ];
            let a = [
                7_000.0 + 14.0 * libm::cos(t * 1.3),
                -3_000.0 + 11.0 * libm::sin(t * 2.1),
            ];
            let length = 6.0 * libm::sin(t * 0.37).abs();
            let b = add(
                a,
                [length * libm::cos(t * 0.9), length * libm::sin(t * 0.9)],
            );
            let edge = BoundaryEdge::new((a, b));
            let distance = point_segment_distance(center, a, b);
            let reach = 2.5 + 2.0 * libm::sin(t * 0.11);
            if edge.beyond(center, reach) {
                skipped += 1;
                assert!(distance > reach, "case {n}: {distance} {reach}");
            }
            assert!(!edge.beyond(center, distance), "case {n}");
        }
        assert!((500..2_000).contains(&skipped), "{skipped}");
    }

    /// 22 m 外的边界与这条弦近乎平行，`segment_distance` 的行列式和两个分子都只剩舍入误差，
    /// 得到距离为零。它够不到中心线，不能据此拒绝；额度仍按全部边界扣除。
    #[test]
    fn a_distant_nearly_parallel_edge_does_not_reject_the_chord() {
        let far = ([8.55, 20.52], [10.3, 24.72]);
        let rings = [vec![
            [-2.0, -2.0],
            [-2.0, 22.0],
            far.0,
            far.1,
            [12.0, 25.0],
            [12.0, -2.0],
        ]];
        let end = [5.0 / 87.0, 12.0 / 87.0];
        let chord = [[0.0; 3], [end[0], 0.0, end[1]]];
        assert!(point_segment_distance(end, far.0, far.1) > 22.0);

        let mut work = 10_000;
        let surface = SweepSurface::prepare(&rings, &mut work).expect("prepare surface");
        assert_eq!(surface.boundary.len(), 6);
        let prepared = work;
        assert_eq!(surface.certify_centerline_chords(&chord, &mut work), Ok(()));
        assert_eq!(prepared - work, 1 + (6 + 6) * 4);
    }

    #[test]
    fn preview_and_readback_require_binary32_pose_clearance() {
        let input = [[1_289.0, 0.0, 0.0], [1_294.000_04, 0.0, 0.0]];
        let points = [
            CanonicalPoint {
                x: 1_289.0,
                y: 0.0,
                z: 0.0,
            },
            CanonicalPoint {
                x: 1_294.0,
                y: 0.0,
                z: 0.0,
            },
        ];
        let segments = [SegmentGeometry {
            length_meters: 5.0,
            cumulative_end_meters: 5.0,
            tangent: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
        }];
        for (clearance, expected) in [(4.0e-5, Err(SweepRejection::Unproven)), (2.5e-4, Ok(()))] {
            let road = [road(1_285.0, 1_297.6 + clearance, 1.5)];
            let mut work = 1_000;
            let surface = SweepSurface::prepare(&road, &mut work).expect("prepare surface");
            let mut preview = work;
            let mut readback = work;
            assert_eq!(
                surface.certify_candidate_chords(&input, CAR, 4_500, &mut preview),
                expected
            );
            assert_eq!(
                surface.certify_published_chords(&points, &segments, CAR, 4_500, &mut readback),
                expected
            );
            assert_eq!(preview, readback);
            assert_eq!(
                surface.certify_published_chords(
                    &points,
                    &segments,
                    CAR,
                    4_500,
                    &mut (work - readback - 1)
                ),
                Err(SweepRejection::WorkLimit)
            );
        }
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
