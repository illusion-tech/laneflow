//! 读取车辆模型的 GLB。只实现模型库用到的部分：节点只有平移，几何不交错，纹理是 RGB 的 PNG。

use std::io::Cursor;

use serde::Deserialize;

use super::Vec3;

/// 颜色表的宽与高。较小的纹理按最近的像素放大。
pub(super) const TEXTURE: (usize, usize) = (256, 128);
/// 左前、右前、左后、右后。
const WHEELS: [&str; 4] = ["Wheel_FL", "Wheel_FR", "Wheel_RL", "Wheel_RR"];
/// 远景没有单独的车轮节点，轮面按到轮心的距离归到最近的车轮。
const WHEEL_HALF_WIDTH: f32 = 0.17;

/// 顶点所属的部件，决定页面怎样着色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Part {
    /// 颜色取自颜色表。
    Trim = 0,
    /// 车漆，颜色由页面给出。
    Paint = 1,
    TailLamp = 2,
    Headlamp = 3,
    Indicator = 4,
    /// 车身缝隙，见 `shell`。
    Seam = 5,
    Glass = 6,
}

#[derive(Clone, Debug)]
pub(super) struct Vertex {
    pub(super) position: Vec3,
    pub(super) normal: Vec3,
    /// 颜色表中的位置，0 到 1。
    pub(super) texel: [f32; 2],
    pub(super) part: Part,
    /// 0 表示不随车轮转动，1 到 4 对应 [`WHEELS`]。
    pub(super) wheel: u8,
}

pub(super) struct Model {
    pub(super) vertices: Vec<Vertex>,
    pub(super) triangles: Vec<[u32; 3]>,
    /// 四个轮心；只有中景模型带有车轮节点。
    pub(super) hubs: Option<[Vec3; 4]>,
    pub(super) color: Vec<u8>,
    pub(super) surface: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    #[serde(default)]
    scene: usize,
    scenes: Vec<Scene>,
    nodes: Vec<Node>,
    meshes: Vec<Mesh>,
    accessors: Vec<Accessor>,
    buffer_views: Vec<BufferView>,
    materials: Vec<Material>,
    textures: Vec<Texture>,
    images: Vec<Image>,
}

#[derive(Deserialize)]
struct Scene {
    nodes: Vec<usize>,
}

/// 旋转、缩放与矩阵会改变部件的姿态，出现时报错而不是忽略。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    #[serde(default)]
    name: String,
    mesh: Option<usize>,
    #[serde(default)]
    children: Vec<usize>,
    #[serde(default)]
    translation: Vec3,
}

#[derive(Deserialize)]
struct Mesh {
    primitives: Vec<Primitive>,
}

#[derive(Deserialize)]
struct Primitive {
    attributes: Attributes,
    indices: usize,
    material: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
struct Attributes {
    position: usize,
    normal: usize,
    #[serde(rename = "TEXCOORD_0")]
    texel: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accessor {
    buffer_view: usize,
    #[serde(default)]
    byte_offset: usize,
    component_type: u32,
    count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BufferView {
    #[serde(default)]
    byte_offset: usize,
    byte_length: usize,
    byte_stride: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Material {
    name: String,
    pbr_metallic_roughness: Surface,
    emissive_texture: Option<TextureIndex>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Surface {
    base_color_texture: Option<TextureIndex>,
    metallic_roughness_texture: Option<TextureIndex>,
}

#[derive(Deserialize)]
struct TextureIndex {
    index: usize,
}

#[derive(Deserialize)]
struct Texture {
    source: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    buffer_view: usize,
}

/// 带纹理的材质用到的三张图，都换成 [`TEXTURE`] 大小的 RGBA。
struct Tables {
    material: usize,
    color: Vec<u8>,
    surface: Vec<u8>,
    glow: Vec<u8>,
}

struct Reader<'a> {
    document: Document,
    binary: &'a [u8],
    tables: Tables,
    vertices: Vec<Vertex>,
    triangles: Vec<[u32; 3]>,
    hubs: [Option<Vec3>; 4],
}

impl Model {
    pub(super) fn read(bytes: &[u8]) -> Result<Self, String> {
        let (json, binary) = chunks(bytes)?;
        let document: Document =
            serde_json::from_slice(json).map_err(|error| format!("glTF 解析失败: {error}"))?;
        let tables = Tables::read(&document, binary)?;
        let roots = document
            .scenes
            .get(document.scene)
            .ok_or("没有默认场景")?
            .nodes
            .clone();
        let mut reader = Reader {
            document,
            binary,
            tables,
            vertices: Vec::new(),
            triangles: Vec::new(),
            hubs: [None; 4],
        };
        for root in roots {
            reader.node(root, [0.0; 3], 0)?;
        }
        let [Some(a), Some(b), Some(c), Some(d)] = reader.hubs else {
            return Ok(reader.finish(None));
        };
        Ok(reader.finish(Some([a, b, c, d])))
    }

    /// 远景把轮面画在贴图里、并入车身。把整个落在一个车轮范围内的三角形归给这个车轮，页面才能让它转动。
    pub(super) fn assign_wheels(&mut self, hubs: &[Vec3; 4]) {
        if self.hubs.is_some() {
            return;
        }
        let wheel = |vertex: &Vertex| {
            hubs.iter()
                .position(|hub| {
                    let [x, y, z] = [0, 1, 2].map(|axis| vertex.position[axis] - hub[axis]);
                    vertex.part == Part::Trim
                        && x * x + y * y < squared(hub[1] + 0.008)
                        && z.abs() < WHEEL_HALF_WIDTH
                })
                .map_or(0, |index| index as u8 + 1)
        };
        let wheels: Vec<u8> = self.vertices.iter().map(wheel).collect();
        // 与车身共用顶点的三角形留给车身，否则转动时会被拉长。
        let mut shared = vec![false; wheels.len()];
        for triangle in &self.triangles {
            let [a, b, c] = triangle.map(|index| wheels[index as usize]);
            if a != b || b != c {
                for index in triangle {
                    shared[*index as usize] = true;
                }
            }
        }
        for ((vertex, wheel), shared) in self.vertices.iter_mut().zip(wheels).zip(shared) {
            vertex.wheel = if shared { 0 } else { wheel };
        }
    }

    /// 缝隙只出现在车身饰件上，不在车轮附近与底盘。
    pub(super) fn may_hold_seam(&self, triangle: [u32; 3], hubs: &[Vec3; 4]) -> bool {
        let vertices = triangle.map(|index| &self.vertices[index as usize]);
        if vertices[0].part != Part::Trim || vertices[0].wheel != 0 {
            return false;
        }
        let [x, y] = [0, 1].map(|axis| {
            vertices
                .iter()
                .map(|vertex| vertex.position[axis])
                .sum::<f32>()
                / 3.0
        });
        y >= 0.3
            && hubs
                .iter()
                .all(|hub| squared(x - hub[0]) + squared(y - hub[1]) >= squared(0.52))
    }
}

impl Reader<'_> {
    fn finish(self, hubs: Option<[Vec3; 4]>) -> Model {
        Model {
            vertices: self.vertices,
            triangles: self.triangles,
            hubs,
            color: self.tables.color,
            surface: self.tables.surface,
        }
    }

    fn node(&mut self, index: usize, parent: Vec3, wheel: u8) -> Result<(), String> {
        let node = self.document.nodes.get(index).ok_or("节点不存在")?;
        // 卡钳不随车轮转动，在首页的镜头下也看不出来。
        if node.name.starts_with("Caliper") {
            return Ok(());
        }
        let origin = [0, 1, 2].map(|axis| parent[axis] + node.translation[axis]);
        let own = WHEELS.iter().position(|name| *name == node.name);
        let wheel = own.map_or(wheel, |own| own as u8 + 1);
        let (mesh, children) = (node.mesh, node.children.clone());
        if let Some(own) = own {
            self.hubs[own] = Some(turned(origin));
        }
        if let Some(mesh) = mesh {
            let primitives = &self
                .document
                .meshes
                .get(mesh)
                .ok_or("网格不存在")?
                .primitives;
            for primitive in 0..primitives.len() {
                self.primitive(mesh, primitive, origin, wheel)?;
            }
        }
        for child in children {
            self.node(child, origin, wheel)?;
        }
        Ok(())
    }

    fn primitive(
        &mut self,
        mesh: usize,
        primitive: usize,
        origin: Vec3,
        wheel: u8,
    ) -> Result<(), String> {
        let primitive = &self.document.meshes[mesh].primitives[primitive];
        let positions = self.floats::<3>(primitive.attributes.position)?;
        let normals = self.floats::<3>(primitive.attributes.normal)?;
        let indices = self.indices(primitive.indices)?;
        let material = self
            .document
            .materials
            .get(primitive.material)
            .ok_or("材质不存在")?;
        let texels = if primitive.material == self.tables.material {
            let texels = primitive
                .attributes
                .texel
                .ok_or("带纹理的图元没有纹理坐标")?;
            Some(self.floats::<2>(texels)?)
        } else {
            None
        };
        let part = part_of(&material.name);

        let base = u32::try_from(self.vertices.len()).map_err(|error| error.to_string())?;
        for (index, (position, normal)) in positions.iter().zip(normals).enumerate() {
            let texel = texels
                .as_ref()
                .and_then(|texels| texels.get(index).copied());
            self.vertices.push(Vertex {
                position: turned([0, 1, 2].map(|axis| position[axis] + origin[axis])),
                normal: turned(normal),
                texel: texel.unwrap_or_default(),
                part: texel.map_or(part, |texel| self.tables.part(texel)),
                wheel,
            });
        }
        let count = positions.len();
        for triangle in indices.as_chunks::<3>().0 {
            if triangle.iter().any(|index| usize::from(*index) >= count) {
                return Err("顶点下标超出范围".to_owned());
            }
            self.triangles
                .push(triangle.map(|index| base + u32::from(index)));
        }
        Ok(())
    }

    fn floats<const N: usize>(&self, accessor: usize) -> Result<Vec<[f32; N]>, String> {
        let values: Vec<f32> = self
            .elements(accessor, 5_126, 4 * N)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        Ok(values.as_chunks::<N>().0.to_vec())
    }

    fn indices(&self, accessor: usize) -> Result<Vec<u16>, String> {
        let bytes = self.elements(accessor, 5_123, 2)?;
        Ok(bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| u16::from_le_bytes(*bytes))
            .collect())
    }

    fn elements(&self, accessor: usize, kind: u32, size: usize) -> Result<&[u8], String> {
        let accessor = self
            .document
            .accessors
            .get(accessor)
            .ok_or("访问器不存在")?;
        if accessor.component_type != kind {
            return Err(format!(
                "数值类型应为 {kind}，实际为 {}",
                accessor.component_type
            ));
        }
        let view = view(&self.document, self.binary, accessor.buffer_view)?;
        view.get(accessor.byte_offset..)
            .and_then(|bytes| bytes.get(..accessor.count * size))
            .ok_or_else(|| "访问器超出缓冲区".to_owned())
    }
}

impl Tables {
    fn read(document: &Document, binary: &[u8]) -> Result<Self, String> {
        let (material, surface) = document
            .materials
            .iter()
            .enumerate()
            .find(|(_, material)| material.pbr_metallic_roughness.base_color_texture.is_some())
            .ok_or("没有带纹理的材质")?;
        let image = |texture: Option<&TextureIndex>| {
            let texture = texture.ok_or("带纹理的材质缺少一张图")?;
            let source = document
                .textures
                .get(texture.index)
                .ok_or("纹理不存在")?
                .source;
            let image = document.images.get(source).ok_or("图片不存在")?;
            decode(view(document, binary, image.buffer_view)?)
        };
        Ok(Self {
            material,
            color: image(surface.pbr_metallic_roughness.base_color_texture.as_ref())?,
            surface: image(
                surface
                    .pbr_metallic_roughness
                    .metallic_roughness_texture
                    .as_ref(),
            )?,
            glow: image(surface.emissive_texture.as_ref())?,
        })
    }

    /// 合并成一张纹理的部分按像素区分：发光的是灯，暗而光滑、微带金属感的是玻璃。
    fn part(&self, texel: [f32; 2]) -> Part {
        let [x, y] = [(0, TEXTURE.0), (1, TEXTURE.1)]
            .map(|(axis, size)| ((texel[axis] * size as f32).max(0.0) as usize).min(size - 1));
        let at = 4 * (y * TEXTURE.0 + x);
        let sum = |table: &[u8]| {
            table[at..at + 3]
                .iter()
                .map(|value| u32::from(*value))
                .sum::<u32>()
        };
        if sum(&self.glow) > 60 {
            return match self.glow[at..at + 3] {
                [_, _, blue] if blue > 150 => Part::Headlamp,
                [_, green, _] if green > 120 => Part::Indicator,
                _ => Part::TailLamp,
            };
        }
        let (roughness, metalness) = (self.surface[at + 1], self.surface[at + 2]);
        if roughness < 58 && (59..100).contains(&metalness) && sum(&self.color) < 260 {
            Part::Glass
        } else {
            Part::Trim
        }
    }
}

/// 模型库中没有纹理的材质，名称写明用途。
fn part_of(material: &str) -> Part {
    let named = |words: &[&str]| words.iter().any(|word| material.contains(word));
    if named(&["Paint", "Lacquer"]) {
        Part::Paint
    } else if named(&["Brake", "Tail", "Ruby"]) {
        Part::TailLamp
    } else if named(&["Head", "Daylight", "Ice"]) {
        Part::Headlamp
    } else {
        Part::Indicator
    }
}

fn squared(value: f32) -> f32 {
    value * value
}

/// 模型库的车头朝 `-z`、右侧为 `+x`。
fn turned([x, y, z]: Vec3) -> Vec3 {
    [-z, y, x]
}

/// GLB 的 JSON 块与二进制块。
fn chunks(bytes: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let chunk = |bytes: &'_ [u8], kind: &[u8; 4]| -> Option<(usize, usize)> {
        let length = u32::from_le_bytes(*bytes.first_chunk()?) as usize;
        (bytes.get(4..8)? == kind && bytes.len() >= 8 + length).then_some((8, 8 + length))
    };
    let body = bytes
        .strip_prefix(b"glTF")
        .and_then(|rest| rest.get(8..))
        .ok_or("不是 GLB 文件")?;
    let (start, end) = chunk(body, b"JSON").ok_or("缺少 JSON 块")?;
    let (json, rest) = (&body[start..end], &body[end..]);
    let (start, end) = chunk(rest, b"BIN\0").ok_or("缺少二进制块")?;
    Ok((json, &rest[start..end]))
}

fn view<'a>(document: &Document, binary: &'a [u8], index: usize) -> Result<&'a [u8], String> {
    let view = document.buffer_views.get(index).ok_or("缓冲区视图不存在")?;
    if view.byte_stride.is_some() {
        return Err("不支持交错排列的顶点".to_owned());
    }
    binary
        .get(view.byte_offset..)
        .and_then(|bytes| bytes.get(..view.byte_length))
        .ok_or_else(|| "缓冲区视图超出文件".to_owned())
}

/// 解码成 [`TEXTURE`] 大小的 RGBA。
fn decode(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let error = |error: png::DecodingError| format!("PNG 解码失败: {error}");
    let mut reader = png::Decoder::new(Cursor::new(bytes))
        .read_info()
        .map_err(error)?;
    let mut pixels = vec![0; reader.output_buffer_size().ok_or("PNG 过大")?];
    let info = reader.next_frame(&mut pixels).map_err(error)?;
    if (info.color_type, info.bit_depth) != (png::ColorType::Rgb, png::BitDepth::Eight) {
        return Err("纹理应为每通道 8 位的 RGB".to_owned());
    }
    let (width, height) = (info.width as usize, info.height as usize);
    let mut output = Vec::with_capacity(4 * TEXTURE.0 * TEXTURE.1);
    for y in 0..TEXTURE.1 {
        for x in 0..TEXTURE.0 {
            let at = y * height / TEXTURE.1 * info.line_size + 3 * (x * width / TEXTURE.0);
            output.extend_from_slice(&pixels[at..at + 3]);
            output.push(255);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glb(json: &str, binary: &[u8]) -> Vec<u8> {
        let mut bytes = b"glTF\x02\0\0\0\0\0\0\0".to_vec();
        for (kind, content) in [(b"JSON", json.as_bytes()), (b"BIN\0", binary)] {
            bytes.extend((content.len() as u32).to_le_bytes());
            bytes.extend(kind);
            bytes.extend(content);
        }
        bytes
    }

    #[test]
    fn chunks_are_split_and_truncated_files_rejected() {
        let file = glb("{}  ", &[1, 2, 3, 4]);
        assert_eq!(chunks(&file), Ok((&b"{}  "[..], &[1, 2, 3, 4][..])));
        assert!(chunks(&file[..file.len() - 1]).is_err());
        assert!(chunks(b"{}").is_err());
    }

    #[test]
    fn nodes_with_a_rotation_are_rejected() {
        let node = |extra: &str| {
            serde_json::from_str::<Node>(&format!("{{\"name\":\"Hood\",\"mesh\":0{extra}}}"))
        };
        assert!(node(",\"translation\":[1,2,3]").is_ok());
        assert!(node(",\"rotation\":[0,0,0,1]").is_err());
    }

    #[test]
    fn untextured_materials_are_told_apart_by_name() {
        for (name, part) in [
            ("Paint | Marigold", Part::Paint),
            ("Lacquer | Fjord", Part::Paint),
            ("Lamp | Brake", Part::TailLamp),
            ("Light | Tail", Part::TailLamp),
            ("Lamp | Headlight", Part::Headlamp),
            ("Light | Daylight", Part::Headlamp),
            ("Lamp | Indicator", Part::Indicator),
        ] {
            assert_eq!(part_of(name), part, "{name}");
        }
    }

    #[test]
    fn far_wheels_turn_only_when_no_vertex_is_shared_with_the_body() {
        let vertex = |x: f32| Vertex {
            position: [x, 0.3, 0.0],
            normal: [0.0, 1.0, 0.0],
            texel: [0.0; 2],
            part: Part::Trim,
            wheel: 0,
        };
        let mut model = Model {
            vertices: [0.0, 0.1, 0.2, 0.0, 0.1, 2.0].map(vertex).to_vec(),
            triangles: vec![[0, 1, 2], [3, 4, 5]],
            hubs: None,
            color: Vec::new(),
            surface: Vec::new(),
        };
        model.assign_wheels(&[[0.0, 0.35, 0.0], [9.0; 3], [9.0; 3], [9.0; 3]]);
        let wheels: Vec<_> = model.vertices.iter().map(|vertex| vertex.wheel).collect();
        assert_eq!(wheels, [1, 1, 1, 0, 0, 0]);
    }
}
