//! 把车辆模型打包成首页使用的一个文件 `site/src/assets/vehicles.bin`。
//!
//! 输入是模型库按车型分的目录，每款车取中景与远景两档 GLB。坐标换成演示的约定：原点在前保险杠中心的
//! 地面投影，`x` 朝车头，`y` 向上，`z` 朝车辆右侧，单位为米。从外面看不到的三角形不写入。
//!
//! 输出是 gzip 压缩的一段字节，由 `site/src/street/vehicle-models.ts` 读取：
//!
//! - 小端 `u32`：头部的字节数；
//! - 头部：JSON，见 [`Header`]，以空格补齐，使数据从 4 的倍数开始；
//! - 数据：头部中的偏移都从这里算起。`u16` 序列存相邻两项之差，折叠成无符号数后低字节与高字节分开存放，
//!   这样排列压缩得更小。

mod glb;
mod shell;

use std::fs;
use std::io::Write as _;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Serialize;

use crate::toolchain_pinning::workspace_root;
use glb::{Model, Part, TEXTURE};

const OUTPUT: &str = "site/src/assets/vehicles.bin";
const USAGE: &str = "用法：cargo run --locked -p xtask -- pack-vehicles <车辆模型目录>";
/// 目录名；文件名把 `-` 换成 `_`。顺序就是输出中的顺序。
const VEHICLES: [&str; 5] = [
    "aster-e5",
    "fastback-gt",
    "ridge-s7",
    "harbor-h9",
    "porter-b6",
];
/// 写入的两档：中景与远景。
const LEVELS: [u8; 2] = [1, 2];
/// 每米的刻度数：半毫米一格，`i16` 可以表示 ±16 米。
const STEPS_PER_METRE: f32 = 2_000.0;

type Vec3 = [f32; 3];

/// 文件头。
#[derive(Serialize)]
struct Header {
    vehicles: Vec<Vehicle>,
    /// 全部车型的颜色表：每款车一张 256×128 的 RGBA 图，依次相接。
    color: usize,
    /// 与颜色表对应的表面参数：绿色通道是粗糙度，蓝色通道是金属度。
    surface: usize,
}

#[derive(Serialize)]
struct Vehicle {
    name: String,
    /// 前保险杠到车尾的长度（米）。
    length: f32,
    /// 左前、右前、左后、右后车轮的轮心。
    hubs: [Vec3; 4],
    levels: Vec<Level>,
}

/// 一档模型中各序列的长度与偏移。
#[derive(Serialize)]
struct Level {
    vertices: usize,
    indices: usize,
    /// 三角形顶点下标，差分的 `u16`。
    index: usize,
    /// 三个坐标分量，差分的 `i16`，每米 2000 格。
    position: [usize; 3],
    /// 三个法线分量，`i8`，127 对应 1。
    normal: [usize; 3],
    /// 颜色表中的列与行，`u8`；行以半个像素为单位。
    texel: [usize; 2],
    /// 部件，`u8`，见 [`Part`]。
    part: usize,
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [source] = args else {
        return Err(USAGE.to_owned());
    };
    let source = Path::new(source);
    let packed = std::thread::scope(|scope| {
        let workers = VEHICLES.map(|name| scope.spawn(move || pack(source, name)));
        workers
            .into_iter()
            .map(|worker| worker.join().map_err(|_| "打包线程异常退出".to_owned())?)
            .collect::<Result<Vec<_>, String>>()
    })?;
    let bytes = write(&packed)?;
    let path = workspace_root()?.join(OUTPUT);
    fs::write(&path, &bytes).map_err(|error| format!("无法写入 `{OUTPUT}`: {error}"))?;
    println!("`{OUTPUT}`：{} 字节", bytes.len());
    Ok(())
}

struct Packed {
    name: &'static str,
    hubs: [Vec3; 4],
    levels: Vec<Mesh>,
    color: Vec<u8>,
    surface: Vec<u8>,
}

/// 去重后的网格。顶点按首次使用的顺序排列，相邻的值接近，压缩得更小。
#[derive(Default)]
struct Mesh {
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Vertex {
    position: [i16; 3],
    normal: [i8; 3],
    texel: [u8; 2],
    part: u8,
}

fn pack(source: &Path, name: &'static str) -> Result<Packed, String> {
    let read = |level: u8| {
        let file = format!("{name}/{}_lod{level}.glb", name.replace('-', "_"));
        let path = source.join(&file);
        let bytes =
            fs::read(&path).map_err(|error| format!("无法读取 `{}`: {error}", path.display()))?;
        Model::read(&bytes).map_err(|error| format!("`{file}`：{error}"))
    };
    let mut models = LEVELS
        .map(read)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let hubs = models[0]
        .hubs
        .ok_or_else(|| format!("{name} 的中景模型缺少车轮节点"))?;
    let mut levels = Vec::new();
    for (model, level) in models.iter_mut().zip(LEVELS) {
        model.assign_wheels(&hubs);
        let mesh = visible_mesh(model, &hubs)?;
        println!(
            "{name} 第 {level} 档：{} 个三角形中写入 {} 个，{} 个顶点",
            model.triangles.len(),
            mesh.indices.len() / 3,
            mesh.vertices.len()
        );
        levels.push(mesh);
    }
    let model = models.swap_remove(0);
    Ok(Packed {
        name,
        hubs,
        levels,
        color: model.color,
        surface: model.surface,
    })
}

/// 只保留从外面看得到的三角形，并把几乎被遮住的车身缝隙标为 [`Part::Seam`]。
fn visible_mesh(model: &Model, hubs: &[Vec3; 4]) -> Result<Mesh, String> {
    let visible = shell::exposure(model, hubs);
    let mut mesh = Mesh::default();
    let mut known = std::collections::HashMap::new();
    for (triangle, exposure) in model.triangles.iter().zip(&visible) {
        if exposure.pixels == 0 {
            continue;
        }
        let seam = exposure.is_seam() && model.may_hold_seam(*triangle, hubs);
        let vertices = triangle.map(|index| {
            let vertex = &model.vertices[index as usize];
            let part = if seam { Part::Seam } else { vertex.part };
            Vertex {
                position: vertex
                    .position
                    .map(|value| (value * STEPS_PER_METRE).round() as i16),
                normal: vertex.normal.map(|value| (value * 127.0).round() as i8),
                texel: [
                    (vertex.texel[0] * TEXTURE.0 as f32).clamp(0.0, 255.0) as u8,
                    (vertex.texel[1] * TEXTURE.1 as f32 * 2.0).clamp(0.0, 255.0) as u8,
                ],
                part: part as u8 + 8 * vertex.wheel,
            }
        });
        // 取整后重合的顶点使三角形没有面积。
        if vertices[0] == vertices[1] || vertices[1] == vertices[2] || vertices[0] == vertices[2] {
            continue;
        }
        for vertex in vertices {
            let next = mesh.vertices.len();
            let index = *known.entry(vertex).or_insert_with(|| {
                mesh.vertices.push(vertex);
                next
            });
            mesh.indices
                .push(u16::try_from(index).map_err(|_| "顶点超过 65536 个")?);
        }
    }
    Ok(mesh)
}

fn write(packed: &[Packed]) -> Result<Vec<u8>, String> {
    let mut data = Data::default();
    let mut vehicles = Vec::new();
    for vehicle in packed {
        let rear = vehicle.levels[0]
            .vertices
            .iter()
            .map(|vertex| vertex.position[0])
            .min()
            .ok_or("模型没有可见的三角形")?;
        let levels = vehicle.levels.iter().map(|mesh| data.mesh(mesh)).collect();
        vehicles.push(Vehicle {
            name: vehicle.name.to_owned(),
            length: f32::from(-rear) / STEPS_PER_METRE,
            hubs: vehicle.hubs,
            levels,
        });
    }
    let mut table = |select: fn(&Packed) -> &Vec<u8>| {
        data.put(
            packed
                .iter()
                .flat_map(|vehicle| select(vehicle).iter().copied()),
        )
    };
    let header = Header {
        vehicles,
        color: table(|vehicle| &vehicle.color),
        surface: table(|vehicle| &vehicle.surface),
    };
    let mut header = serde_json::to_vec(&header).map_err(|error| error.to_string())?;
    header.resize((header.len() + 4).next_multiple_of(4) - 4, b' ');
    let length = u32::try_from(header.len()).map_err(|error| error.to_string())?;

    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(&length.to_le_bytes())
        .and_then(|()| encoder.write_all(&header))
        .and_then(|()| encoder.write_all(&data.0))
        .and_then(|()| encoder.finish())
        .map_err(|error| error.to_string())
}

#[derive(Default)]
struct Data(Vec<u8>);

impl Data {
    /// 追加一段字节，返回它的偏移。偏移都是 4 的倍数。
    fn put(&mut self, bytes: impl IntoIterator<Item = u8>) -> usize {
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        let offset = self.0.len();
        self.0.extend(bytes);
        offset
    }

    fn mesh(&mut self, mesh: &Mesh) -> Level {
        let vertices = &mesh.vertices;
        Level {
            vertices: vertices.len(),
            indices: mesh.indices.len(),
            index: self.put(differences(mesh.indices.iter().copied())),
            position: [0, 1, 2].map(|axis| {
                self.put(differences(
                    vertices
                        .iter()
                        .map(|vertex| vertex.position[axis].cast_unsigned()),
                ))
            }),
            normal: [0, 1, 2].map(|axis| {
                self.put(
                    vertices
                        .iter()
                        .map(|vertex| vertex.normal[axis].cast_unsigned()),
                )
            }),
            texel: [0, 1].map(|axis| self.put(vertices.iter().map(|vertex| vertex.texel[axis]))),
            part: self.put(vertices.iter().map(|vertex| vertex.part)),
        }
    }
}

/// 相邻两项之差，折叠成无符号数，先写全部低字节，再写全部高字节。
fn differences(values: impl Iterator<Item = u16>) -> Vec<u8> {
    let mut previous = 0_u16;
    let folded: Vec<u16> = values
        .map(|value| {
            let difference = value.wrapping_sub(previous).cast_signed();
            previous = value;
            ((difference << 1) ^ (difference >> 15)).cast_unsigned()
        })
        .collect();
    let low = folded.iter().map(|value| value.to_le_bytes()[0]);
    let high = folded.iter().map(|value| value.to_le_bytes()[1]);
    low.chain(high).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 与 `vehicle-models.ts` 相同的还原方法。
    fn restore(bytes: &[u8]) -> Vec<u16> {
        let (low, high) = bytes.split_at(bytes.len() / 2);
        let mut value = 0_u16;
        low.iter()
            .zip(high)
            .map(|(low, high)| {
                let folded = u16::from_le_bytes([*low, *high]);
                value = value.wrapping_add((folded >> 1) ^ (folded & 1).wrapping_neg());
                value
            })
            .collect()
    }

    #[test]
    fn differences_restore_to_the_original_values() {
        let values = [0, 1, 65_535, 32_768, 32_767, 0, 7, 7];
        assert_eq!(restore(&differences(values.into_iter())), values);
    }

    #[test]
    fn offsets_are_multiples_of_four() {
        let mut data = Data::default();
        assert_eq!(data.put([1]), 0);
        assert_eq!(data.put([2, 3, 4, 5, 6]), 4);
        assert_eq!(data.put([]), 12);
        assert_eq!(data.0, [1, 0, 0, 0, 2, 3, 4, 5, 6, 0, 0, 0]);
    }
}
