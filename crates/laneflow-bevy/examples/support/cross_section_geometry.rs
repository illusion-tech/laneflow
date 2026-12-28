//! 把一条走廊的路面、标线、路缘和护栏变成三角形。每一处宽度和位置都取自已发布的横断面。
use bevy_math::Vec3;
use laneflow_bevy::{LaneFlowRoadSurface, RoadStrip, RoadSurfacePoint};
use laneflow_static_network::{BoundaryExtent, BoundaryPayload};

use super::surface::Surface;

/// 标线的宽度（米），虚线一段的长度和两段的间隔（毫米）。
const LINE: f64 = 0.15;
const DASH_MM: u64 = 2_000;
const DASH_GAP_MM: u64 = 3_000;
/// 标线高出路面这么多（米），免得和路面争抢深度。
const PAINT_HEIGHT: f64 = 0.015;
/// 剖线的宽度，和它在每条边界上立起的标杆（米）。
const CUT: f64 = 0.3;
const POST: f64 = 0.18;
const POST_HEIGHT: f64 = 1.8;

#[derive(Default)]
pub struct DisplayGeometry {
    /// 车道和设施带，从左到右。
    pub strips: Vec<(RoadStrip, Surface)>,
    /// 允许变道的地方是虚线，禁止的地方是实线。
    pub paint: Surface,
    pub kerbs: Surface,
    pub rails: Surface,
}

fn vec(point: [f64; 3]) -> Vec3 {
    Vec3::from_array(point.map(|m| m as f32))
}

fn meters(mm: i32) -> f64 {
    f64::from(mm) / 1000.0
}

/// 逐段细分，保留路面接点和命名区间的两个精确端点。渲染采样不读取车道图边长度。
fn stations(surface: &LaneFlowRoadSurface<'_>, [from, to]: [u64; 2]) -> Vec<u64> {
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

/// 沿路铺开的一条面；`sides` 给出每个站位上的左右两边，向左为正。
fn ribbon(
    out: &mut Surface,
    surface: &LaneFlowRoadSurface<'_>,
    range: [u64; 2],
    height: f64,
    sides: impl Fn(u64) -> Option<[f64; 2]>,
) -> Option<()> {
    let edges = stations(surface, range).into_iter().map(|station| {
        let frame = surface.sample(station)?;
        Some(sides(station)?.map(|side| vec(frame.offset(side, height))))
    });
    let edges = edges.collect::<Option<Vec<_>>>()?;
    let [left, right] = [0, 1].map(|side| edges.iter().map(|pair| pair[side]).collect::<Vec<_>>());
    out.ribbon(&left, &right, 0.0);
    Some(())
}

pub fn build(surface: &LaneFlowRoadSurface<'_>) -> Option<DisplayGeometry> {
    let mut geometry = DisplayGeometry::default();
    let whole = [0, surface.spans().last()?.stations_mm[1].0];
    for strip in surface.strips() {
        let mut shape = Surface::default();
        ribbon(&mut shape, surface, whole, 0.0, |station| {
            surface.offsets_m(strip, station)
        })?;
        geometry.strips.push((strip, shape));
    }
    for boundary in surface.boundaries() {
        match boundary.payload? {
            BoundaryPayload::Guardrail { .. } => rail(&mut geometry.rails, surface, boundary)?,
            BoundaryPayload::Curb { ends_mm, .. } => {
                kerb(&mut geometry.kerbs, surface, boundary, ends_mm)?;
            }
            BoundaryPayload::Rule { effect, .. } => {
                let is_allowed = effect == 1;
                paint(&mut geometry.paint, surface, boundary, is_allowed)?;
            }
        }
    }
    Some(geometry)
}

fn paint(
    out: &mut Surface,
    surface: &LaneFlowRoadSurface<'_>,
    boundary: &BoundaryExtent,
    is_dashed: bool,
) -> Option<()> {
    let [from, to] = boundary.stations_mm;
    let (dash, pitch) = if is_dashed {
        (DASH_MM, DASH_MM + DASH_GAP_MM)
    } else {
        (to - from, (to - from).max(1))
    };
    let mut start = from;
    while start < to {
        let range = [start, (start + dash).min(to)];
        ribbon(out, surface, range, PAINT_HEIGHT, |station| {
            let seam = surface.boundary_offset_m(boundary, station)?;
            Some([seam + LINE * 0.5, seam - LINE * 0.5])
        })?;
        start += pitch;
    }
    Some(())
}

/// 路缘的截面是矩形，两端之间线性变化。
fn kerb(
    out: &mut Surface,
    surface: &LaneFlowRoadSurface<'_>,
    boundary: &BoundaryExtent,
    ends_mm: [[i32; 4]; 2],
) -> Option<()> {
    let [from, to] = boundary.stations_mm;
    if to <= from {
        return Some(());
    }
    let mut previous: Option<[Vec3; 4]> = None;
    for station in stations(surface, [from, to]) {
        let frame = surface.sample(station)?;
        let seam = surface.boundary_offset_m(boundary, station)?;
        let share = (station - from) as f64 / (to - from) as f64;
        let [left, right, bottom, top] = std::array::from_fn(|index| {
            let [low, high] = ends_mm.map(|end| meters(end[index]));
            low + (high - low) * share
        });
        let ring = [(left, bottom), (right, bottom), (right, top), (left, top)]
            .map(|(side, height)| vec(frame.offset(seam + side, height)));
        let [x, z] = frame.forward_xz;
        let ahead = Vec3::new(x as f32, 0.0, z as f32);
        if let Some(last) = previous {
            let middle = (last.iter().chain(&ring).sum::<Vec3>()) / 8.0;
            for index in 0..4 {
                let next = (index + 1) % 4;
                let side = [last[index], last[next], ring[next], ring[index]];
                out.polygon(&side, (side[0] + side[2]) * 0.5 - middle);
            }
        }
        if station == from || station == to {
            out.polygon(&ring, if station == from { -ahead } else { ahead });
        }
        previous = Some(ring);
    }
    Some(())
}

/// 竖直的护栏：两头是半圆，从锚定的一端伸向区间内部。
fn rail(
    out: &mut Surface,
    surface: &LaneFlowRoadSurface<'_>,
    boundary: &BoundaryExtent,
) -> Option<()> {
    let BoundaryPayload::Guardrail {
        anchor_role,
        lateral_mm,
        length_mm,
        radius_mm,
        heights_mm,
        ..
    } = boundary.payload?
    else {
        return None;
    };
    let is_high = anchor_role == 2;
    let station = boundary.stations_mm[usize::from(is_high)];
    let frame: RoadSurfacePoint = surface.sample(station)?;
    let seam = surface.boundary_offset_m(boundary, station)?;
    let base = vec(frame.offset(
        seam + f64::from(lateral_mm) / 1000.0,
        f64::from(heights_mm[0]) / 1000.0,
    ));
    let [x, z] = frame.forward_xz;
    let heading = Vec3::new(x as f32, 0.0, z as f32) * if is_high { -1.0 } else { 1.0 };
    let normal = Vec3::Y.cross(heading);
    let radius = radius_mm as f32 / 1000.0;
    let top = Vec3::Y * ((f64::from(heights_mm[1]) - f64::from(heights_mm[0])) / 1000.0) as f32;
    let other = base + heading * (length_mm as f32 / 1000.0);
    let mut ring = Vec::with_capacity(18);
    for (center, sign) in [(other, 1.0), (base, -1.0)] {
        for step in 0..=8 {
            let angle = std::f32::consts::PI * step as f32 / 8.0;
            let away = normal * libm::cosf(angle) + heading * libm::sinf(angle);
            ring.push(center + sign * radius * away);
        }
    }
    let middle = (base + other) * 0.5;
    for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        out.polygon(&[a, b, b + top, a + top], (a + b) * 0.5 - middle);
    }
    out.polygon(&ring, Vec3::NEG_Y);
    let lid: Vec<_> = ring.iter().map(|&at| at + top).collect();
    out.polygon(&lid, Vec3::Y);
    Some(())
}

/// 横切整条路的剖线：每条车道和设施带的两侧各立一根标杆。
pub fn cut(surface: &LaneFlowRoadSurface<'_>, station: u64) -> Option<Surface> {
    let frame = surface.sample(station)?;
    let mut sides: Vec<f64> = Vec::new();
    for strip in surface.strips() {
        for side in surface.offsets_m(strip, station)? {
            if sides.iter().all(|known| (known - side).abs() > 1e-3) {
                sides.push(side);
            }
        }
    }
    let [x, z] = frame.forward_xz;
    let ahead = Vec3::new(x as f32, 0.0, z as f32);
    let across = Vec3::Y.cross(ahead);
    let mut out = Surface::default();
    let low = sides.iter().copied().reduce(f64::min)?;
    let high = sides.iter().copied().reduce(f64::max)?;
    let middle = vec(frame.offset(low.midpoint(high), 0.0));
    let half = ((high - low) * 0.5) as f32;
    let line = (across * half, ahead * (CUT * 0.5) as f32);
    out.block(middle, line.0, line.1, (PAINT_HEIGHT * 2.0) as f32);
    let post = (POST * 0.5) as f32;
    for side in sides {
        let foot = vec(frame.offset(side, 0.0));
        out.block(foot, across * post, ahead * post, POST_HEIGHT as f32);
    }
    Some(out)
}
