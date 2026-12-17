use bevy_math::Vec3;
use laneflow_bevy::{LaneFlowRoadSurface, RoadStrip};
use laneflow_static_network::BoundaryPayload;

/// 每三个顶点构成一个三角形。规则线以线段端点对表示。
#[derive(Default)]
pub struct DisplayGeometry {
    pub lanes: Vec<Vec3>,
    pub facilities: Vec<Vec3>,
    pub obstacles: Vec<Vec3>,
    pub rules: Vec<Vec3>,
}

fn vec(point: [f64; 3]) -> Vec3 {
    Vec3::from_array(point.map(|m| m as f32))
}

fn quad(out: &mut Vec<Vec3>, [a, b, c, d]: [Vec3; 4]) {
    out.extend([a, b, c, a, c, d]);
}

/// 逐段细分，保留路面接点和命名区间的两个精确端点。渲染采样不读取车道图边长度。
fn stations(surface: &LaneFlowRoadSurface<'_>, from: u64, to: u64) -> Vec<u64> {
    let mut points = vec![from];
    for row in surface.spans() {
        let a = row.stations_mm[0].0.max(from);
        let b = row.stations_mm[1].0.min(to);
        if a < b {
            let n = (b - a).min(16);
            points.extend(
                (1..=n).map(|i| a + ((u128::from(b - a) * u128::from(i)) / u128::from(n)) as u64),
            );
        }
    }
    points
}

pub fn build(surface: &LaneFlowRoadSurface<'_>) -> Option<DisplayGeometry> {
    let mut geometry = DisplayGeometry::default();
    let end = surface.spans().last()?.stations_mm[1].0;
    let points = stations(surface, 0, end);
    let frames: Vec<_> = points
        .iter()
        .map(|s| surface.sample(*s))
        .collect::<Option<_>>()?;
    for strip in surface.strips() {
        let out = match strip {
            RoadStrip::Lane(_) => &mut geometry.lanes,
            RoadStrip::Facility(_) => &mut geometry.facilities,
        };
        let mut previous: Option<[Vec3; 2]> = None;
        for (&s, frame) in points.iter().zip(&frames) {
            let current = surface
                .offsets_m(strip, s)?
                .map(|d| vec(frame.offset(d, 0.)));
            if let Some([left, right]) = previous {
                quad(out, [left, right, current[1], current[0]]);
            }
            previous = Some(current);
        }
    }
    for boundary in surface.boundaries() {
        let [from, to] = boundary.stations_mm;
        match boundary.payload? {
            BoundaryPayload::Guardrail {
                anchor_role,
                lateral_mm,
                length_mm,
                radius_mm,
                heights_mm,
                ..
            } => {
                let high = anchor_role == 2;
                let s = if high { to } else { from };
                let frame = surface.sample(s)?;
                let left = surface.boundary_offset_m(boundary, s)? + f64::from(lateral_mm) / 1000.;
                let base = vec(frame.offset(left, f64::from(heights_mm[0]) / 1000.));
                let [x, z] = frame.forward_xz;
                let heading = Vec3::new(x as f32, 0., z as f32) * if high { -1. } else { 1. };
                let normal = Vec3::Y.cross(heading);
                let radius = radius_mm as f32 / 1000.;
                let top = Vec3::Y
                    * ((f64::from(heights_mm[1]) - f64::from(heights_mm[0])) / 1000.) as f32;
                let other = base + heading * (length_mm as f32 / 1000.);
                let mut ring = Vec::with_capacity(18);
                for (center, sign) in [(other, 1.), (base, -1.)] {
                    for i in 0..=8 {
                        let angle = std::f32::consts::PI * i as f32 / 8.;
                        ring.push(
                            center
                                + sign
                                    * radius
                                    * (normal * libm::cosf(angle) + heading * libm::sinf(angle)),
                        );
                    }
                }
                let middle = (base + other) * 0.5;
                for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    quad(&mut geometry.obstacles, [a, b, b + top, a + top]);
                    geometry
                        .obstacles
                        .extend([middle, a, b, middle + top, b + top, a + top]);
                }
            }
            BoundaryPayload::Curb { ends_mm, .. } => {
                if to <= from {
                    continue;
                }
                let mut previous: Option<[Vec3; 4]> = None;
                for s in stations(surface, from, to) {
                    let frame = surface.sample(s)?;
                    let seam = surface.boundary_offset_m(boundary, s)?;
                    let t = (s - from) as f64 / (to - from) as f64;
                    let [l, r, b, h] = std::array::from_fn(|i| {
                        let a = f64::from(ends_mm[0][i]);
                        (a + (f64::from(ends_mm[1][i]) - a) * t) / 1000.
                    });
                    let ring = [(l, b), (r, b), (r, h), (l, h)]
                        .map(|(d, y)| vec(frame.offset(seam + d, y)));
                    if let Some(prev) = previous {
                        for i in 0..4 {
                            let j = (i + 1) % 4;
                            quad(
                                &mut geometry.obstacles,
                                [prev[i], prev[j], ring[j], ring[i]],
                            );
                        }
                    }
                    if s == from || s == to {
                        quad(&mut geometry.obstacles, ring);
                    }
                    previous = Some(ring);
                }
            }
            BoundaryPayload::Rule { .. } => {
                let mut previous = None;
                for s in stations(surface, from, to) {
                    let p = vec(surface
                        .sample(s)?
                        .offset(surface.boundary_offset_m(boundary, s)?, 0.));
                    if let Some(start) = previous {
                        geometry.rules.extend([start, p]);
                    }
                    previous = Some(p);
                }
            }
        }
    }
    Some(geometry)
}
