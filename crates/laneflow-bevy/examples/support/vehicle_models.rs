//! 示例车辆的外形：读取官网首页使用的模型文件 `site/src/assets/vehicles.bin`，
//! 格式见 `xtask/src/vehicle_pack.rs`。
//!
//! 坐标换成 Bevy 的约定：原点在前保险杠中央的地面上，车头朝 -z。
use std::{collections::HashMap, io::Read as _};

use bevy_math::Vec3;
use serde::Deserialize;

const PACK: &[u8] = include_bytes!("../../../../site/src/assets/vehicles.bin");
/// 从文件中取用的车型；三款都接近示例的 4.5 米车长。
const NAMES: [&str; 3] = ["aster-e5", "fastback-gt", "ridge-s7"];

#[derive(Deserialize)]
struct Header {
    vehicles: Vec<Vehicle>,
    /// 颜色表：每款车一张 256×128 的 RGBA 图，依次相接。
    color: usize,
}

#[derive(Deserialize)]
struct Vehicle {
    name: String,
    length: f32,
    levels: Vec<Level>,
}

#[derive(Deserialize)]
struct Level {
    vertices: usize,
    indices: usize,
    index: usize,
    position: [usize; 3],
    normal: [usize; 3],
    texel: [usize; 2],
    part: usize,
}

/// 远近两档精细程度。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Detail {
    Near,
    Far,
}

/// 三角形网格，颜色写在顶点上（sRGB）。
#[derive(Clone, Debug, Default)]
pub(crate) struct Shape {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub colors: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

/// 一辆车分成两部分：受光照的车身，和自己发光的车灯。
#[derive(Clone, Debug, Default)]
pub(crate) struct Model {
    pub body: Shape,
    pub lamps: Shape,
}

pub(crate) struct Models {
    header: Header,
    data: Vec<u8>,
}

impl Models {
    pub const COUNT: usize = NAMES.len();

    pub fn read() -> Result<Self, String> {
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(PACK)
            .read_to_end(&mut raw)
            .map_err(|error| error.to_string())?;
        let (size, rest) = raw.split_first_chunk().ok_or("车辆模型文件不完整")?;
        let (header, data) = rest
            .split_at_checked(u32::from_le_bytes(*size) as usize)
            .ok_or("车辆模型文件不完整")?;
        let header = serde_json::from_slice(header).map_err(|error| error.to_string())?;
        Ok(Self {
            header,
            data: data.to_vec(),
        })
    }

    /// 第 `index` 款车，长度缩放到 `length` 米，漆成 `paint` 色（sRGB）。
    pub fn model(
        &self,
        index: usize,
        detail: Detail,
        length: f32,
        paint: [f32; 3],
    ) -> Result<Model, String> {
        let row = self
            .header
            .vehicles
            .iter()
            .position(|vehicle| vehicle.name == NAMES[index])
            .ok_or("车辆模型文件里没有这款车")?;
        let vehicle = &self.header.vehicles[row];
        let level = &vehicle.levels[usize::from(detail == Detail::Far)];
        let scale = length / vehicle.length;
        let axes = level
            .position
            .map(|start| self.series(start, level.vertices));
        let byte = |start: usize, vertex: usize| self.data[start + vertex];
        let mut model = Model::default();
        let mut placed: HashMap<(bool, u16), u32> = HashMap::new();
        for vertex in self.series(level.index, level.indices) {
            let at = usize::from(vertex);
            // 低三位是部件，其余是车轮编号；示例的车轮不转。
            let part = byte(level.part, at) % 8;
            let is_lamp = matches!(part, 2 | 3);
            let shape = if is_lamp {
                &mut model.lamps
            } else {
                &mut model.body
            };
            let next = shape.positions.len() as u32;
            let slot = *placed.entry((is_lamp, vertex)).or_insert(next);
            shape.indices.push(slot);
            if slot != next {
                continue;
            }
            let position = [0, 1, 2].map(|axis| f32::from(axes[axis][at].cast_signed()) / 2_000.0);
            let normal =
                [0, 1, 2].map(|axis| f32::from(byte(level.normal[axis], at).cast_signed()) / 127.0);
            shape.positions.push(forward(position) * scale);
            shape.normals.push(forward(normal).normalize_or(Vec3::Y));
            shape.colors.push(match part {
                1 => paint,
                2 => [0.92, 0.10, 0.08],
                3 => [0.96, 0.95, 0.88],
                4 => [0.77, 0.48, 0.19],
                5 => paint.map(|channel| channel * 0.58),
                6 => [0.10, 0.115, 0.135],
                _ => {
                    let column = usize::from(byte(level.texel[0], at));
                    let line = usize::from(byte(level.texel[1], at)) / 2 + 128 * row;
                    let texel = self.header.color + 4 * (line * 256 + column);
                    [0, 1, 2].map(|channel| f32::from(self.data[texel + channel]) / 255.0)
                }
            });
        }
        Ok(model)
    }

    /// 还原一个 `u16` 序列：存的是相邻两项之差，低字节与高字节分开放。
    fn series(&self, start: usize, count: usize) -> Vec<u16> {
        let mut value = 0_u16;
        (start..start + count)
            .map(|at| {
                let folded = u16::from_le_bytes([self.data[at], self.data[at + count]]);
                value = value.wrapping_add((folded >> 1) ^ (folded & 1).wrapping_neg());
                value
            })
            .collect()
    }
}

/// 文件里车头朝 +x、右侧为 +z。
fn forward([x, y, z]: [f32; 3]) -> Vec3 {
    Vec3::new(z, y, -x)
}
