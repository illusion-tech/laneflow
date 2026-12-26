//! 判断哪些三角形从外面看得到：从四周与上方的许多方向把模型画进深度缓冲，数每个三角形留下的像素。

use std::f32::consts::TAU;

use super::Vec3;
use super::glb::Model;

/// 画面的边长（像素）与它覆盖的宽度（米）。
const SIZE: usize = 1_024;
const SPAN: f32 = 6.6;
/// 画面中心，约在车身正中。
const CENTRE: Vec3 = [-2.5, 1.0, 0.0];
/// 视线的仰角（度）；接近正上方时一个方位就够。
const ELEVATIONS: [f32; 5] = [4.0, 18.0, 38.0, 62.0, 89.0];
const AZIMUTHS: usize = 14;
/// 车轮转过的角度。轮辐之间露出的部分在不同角度下才看得全。
const ROLLS: [f32; 3] = [0.0, 0.37, 0.81];
/// 露出的部分少于这个比例，就是被两侧车身夹住的缝隙。
const SEAM_SHARE: f32 = 0.2;

#[derive(Clone, Copy, Default)]
pub(super) struct Exposure {
    /// 各个方向上看得到的像素之和。
    pub(super) pixels: u32,
    /// 没有遮挡时应有的像素之和。
    unobstructed: f32,
}

impl Exposure {
    pub(super) fn is_seam(self) -> bool {
        (self.pixels as f32) < SEAM_SHARE * self.unobstructed
    }
}

pub(super) fn exposure(model: &Model, hubs: &[Vec3; 4]) -> Vec<Exposure> {
    let mut exposure = vec![Exposure::default(); model.triangles.len()];
    let mut canvas = Canvas::new();
    for (turn, roll) in ROLLS.into_iter().enumerate() {
        let points = rolled(model, hubs, roll);
        for elevation in ELEVATIONS {
            let count = if elevation > 80.0 { 1 } else { AZIMUTHS };
            for step in 0..count {
                let azimuth =
                    (step as f32 + turn as f32 / ROLLS.len() as f32) / AZIMUTHS as f32 * TAU;
                canvas.view(
                    &points,
                    &model.triangles,
                    azimuth,
                    elevation.to_radians(),
                    &mut exposure,
                );
            }
        }
    }
    exposure
}

fn rolled(model: &Model, hubs: &[Vec3; 4], roll: f32) -> Vec<Vec3> {
    let (sin, cos) = libm::sincosf(roll);
    model
        .vertices
        .iter()
        .map(|vertex| {
            let [x, y, z] = vertex.position;
            let Some(hub) = usize::from(vertex.wheel)
                .checked_sub(1)
                .map(|wheel| hubs[wheel])
            else {
                return [x, y, z];
            };
            let (dx, dy) = (x - hub[0], y - hub[1]);
            [
                hub[0] + dx * cos - dy * sin,
                hub[1] + dx * sin + dy * cos,
                z,
            ]
        })
        .collect()
}

struct Canvas {
    depth: Vec<f32>,
    /// 每个像素上最近的三角形，从 1 开始。
    nearest: Vec<u32>,
}

impl Canvas {
    fn new() -> Self {
        Self {
            depth: vec![0.0; SIZE * SIZE],
            nearest: vec![0; SIZE * SIZE],
        }
    }

    fn view(
        &mut self,
        points: &[Vec3],
        triangles: &[[u32; 3]],
        azimuth: f32,
        elevation: f32,
        exposure: &mut [Exposure],
    ) {
        self.depth.fill(f32::NEG_INFINITY);
        self.nearest.fill(0);
        let (sin, cos) = libm::sincosf(elevation);
        let (z, x) = libm::sincosf(azimuth);
        let towards = [x * cos, sin, z * cos];
        let right = [z, 0.0, -x];
        let up = cross(towards, right);
        let scale = SIZE as f32 / SPAN;
        let screen: Vec<Vec3> = points
            .iter()
            .map(|point| {
                let from = [0, 1, 2].map(|axis| point[axis] - CENTRE[axis]);
                let half = SIZE as f32 / 2.0;
                [
                    dot(from, right) * scale + half,
                    dot(from, up) * scale + half,
                    dot(from, towards),
                ]
            })
            .collect();
        for (index, triangle) in triangles.iter().enumerate() {
            let [a, b, c] = triangle.map(|index| screen[index as usize]);
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            // 背面朝向镜头的三角形同样会遮挡，但不计入应有的像素。
            exposure[index].unobstructed += (area / 2.0).max(0.0);
            self.triangle([a, b, c], area, index as u32 + 1);
        }
        for index in self.nearest.iter().filter(|index| **index != 0) {
            exposure[*index as usize - 1].pixels += 1;
        }
    }

    fn triangle(&mut self, [a, b, c]: [Vec3; 3], area: f32, name: u32) {
        if area == 0.0 {
            return;
        }
        let range = |axis: usize| {
            let values = [a[axis], b[axis], c[axis]];
            let low = values.into_iter().fold(f32::INFINITY, f32::min) - 0.5;
            let high = values.into_iter().fold(f32::NEG_INFINITY, f32::max) - 0.5;
            low.ceil().max(0.0) as usize..=high.floor().clamp(-1.0, SIZE as f32 - 1.0) as usize
        };
        if a[0].max(b[0]).max(c[0]) < 0.5 || a[1].max(b[1]).max(c[1]) < 0.5 {
            return;
        }
        for y in range(1) {
            for x in range(0) {
                let point = [x as f32 + 0.5, y as f32 + 0.5];
                let edge = |from: Vec3, to: Vec3| {
                    ((to[0] - from[0]) * (point[1] - from[1])
                        - (to[1] - from[1]) * (point[0] - from[0]))
                        / area
                };
                let weights = [edge(b, c), edge(c, a), edge(a, b)];
                if weights.iter().any(|weight| *weight < 0.0) {
                    continue;
                }
                let depth = weights[0] * a[2] + weights[1] * b[2] + weights[2] * c[2];
                let at = y * SIZE + x;
                if depth > self.depth[at] {
                    self.depth[at] = depth;
                    self.nearest[at] = name;
                }
            }
        }
    }
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正上方看下去：低处的方片被高处较大的方片遮住，旁边的一片露出来。
    #[test]
    fn covered_triangles_leave_no_pixels() {
        let square = |x: f32, y: f32, half: f32| {
            [
                [x - half, y, -half],
                [x - half, y, half],
                [x + half, y, half],
                [x + half, y, -half],
            ]
        };
        let points: Vec<_> = [
            square(-2.5, 0.5, 0.5),
            square(-2.5, 1.5, 1.0),
            square(-4.6, 0.5, 0.5),
        ]
        .concat();
        let triangles: Vec<_> = (0..3)
            .flat_map(|index| [[0, 1, 2], [0, 2, 3]].map(|corner| corner.map(|k| 4 * index + k)))
            .collect();
        let mut exposure = vec![Exposure::default(); triangles.len()];
        let above = 90.0_f32.to_radians();
        Canvas::new().view(&points, &triangles, 0.3, above, &mut exposure);
        let pixels: Vec<_> = exposure.iter().map(|value| value.pixels > 0).collect();
        assert_eq!(pixels, [false, false, true, true, true, true]);
        assert!(exposure[0].is_seam() && !exposure[2].is_seam());
        let share = exposure[4].pixels as f32 / exposure[4].unobstructed;
        assert!((share - 1.0).abs() < 0.02, "{share}");
    }
}
