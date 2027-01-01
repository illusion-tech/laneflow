//! 车辆：给宿主的每个车辆实体挂上模型。实体的位姿由宿主写入，这里只推算车身朝向。
use bevy::{
    asset::RenderAssetUsages,
    light::NotShadowCaster,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};

use super::{
    super::{
        orbit::Orbit,
        vehicle_body::VehicleBody,
        vehicle_models::{Detail, Models, Shape},
    },
    look::{Look, Palette, Tint, haze},
};

/// 镜头比这更远（米）时换成简化的模型。
const FAR: f32 = 460.0;
const PAINTS: usize = 8;

/// 远看时车最多画大多少，随街景给出。
#[derive(Resource)]
pub(super) struct Growth(pub f32);

/// 车身，是车辆实体的子实体。
#[derive(Component)]
pub(super) struct Car(VehicleBody);

/// 车身或车灯的网格；`kind` 决定车型与车漆。
#[derive(Component)]
pub(super) struct CarPart {
    kind: usize,
    is_lamp: bool,
}

/// 远近两档模型的网格，每种车型、车漆各一份。
#[derive(Resource)]
pub(crate) struct Garage {
    models: Models,
    length: f32,
    near: Vec<[Handle<Mesh>; 2]>,
    far: Vec<[Handle<Mesh>; 2]>,
    is_far: bool,
    body: Handle<StandardMaterial>,
    lamp: Handle<StandardMaterial>,
    beam: (Handle<Mesh>, Handle<StandardMaterial>),
}

fn mesh(shape: Shape) -> Mesh {
    let colors: Vec<[f32; 4]> = shape
        .colors
        .into_iter()
        .map(|color| Color::srgb_from_array(color).to_linear().to_f32_array())
        .collect();
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, shape.positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, shape.normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(shape.indices))
}

impl Garage {
    pub fn new(
        length: f32,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
        palette: &mut Palette,
    ) -> Result<Self, String> {
        let kinds = Models::COUNT * PAINTS;
        let mut empty = || -> Vec<[Handle<Mesh>; 2]> {
            (0..kinds)
                .map(|_| [0, 1].map(|_| meshes.add(mesh(Shape::default()))))
                .collect()
        };
        Ok(Self {
            models: Models::read()?,
            length,
            near: empty(),
            far: empty(),
            is_far: false,
            body: materials.add(StandardMaterial {
                perceptual_roughness: 0.45,
                reflectance: 0.4,
                ..default()
            }),
            lamp: materials.add(StandardMaterial {
                unlit: true,
                ..default()
            }),
            beam: (
                meshes.add(beam()),
                palette.custom(
                    Tint::Beam,
                    materials,
                    StandardMaterial {
                        unlit: true,
                        alpha_mode: AlphaMode::Add,
                        ..default()
                    },
                ),
            ),
        })
    }

    /// 给车辆实体挂上车身。相邻的 `slot` 得到不同的车型与车漆。
    pub fn dress(&self, commands: &mut Commands, vehicle: Entity, slot: usize) {
        let kind = (slot * 7 + slot / 5 * 3) % self.near.len();
        let car = Car(VehicleBody::new(self.length));
        commands.entity(vehicle).with_children(|vehicle| {
            vehicle
                .spawn((
                    car,
                    Transform::from_xyz(0.0, 0.05, 0.0),
                    Visibility::default(),
                ))
                .with_children(|car| {
                    let materials = [&self.body, &self.lamp];
                    for (index, shape) in self.near[kind].iter().enumerate() {
                        car.spawn((
                            CarPart {
                                kind,
                                is_lamp: index == 1,
                            },
                            Mesh3d(shape.clone()),
                            MeshMaterial3d(materials[index].clone()),
                        ));
                    }
                    let (light, material) = self.beam.clone();
                    car.spawn((Mesh3d(light), MeshMaterial3d(material), NotShadowCaster));
                });
        });
    }
}

/// 换外观时按新的车漆重做网格。
pub(super) fn respray(look: Res<Look>, garage: Res<Garage>, mut meshes: ResMut<Assets<Mesh>>) {
    if !look.is_changed() {
        return;
    }
    let paints = look.paints();
    for (detail, shapes) in [(Detail::Near, &garage.near), (Detail::Far, &garage.far)] {
        for (kind, [body, lamps]) in shapes.iter().enumerate() {
            let paint = paints[kind % PAINTS];
            match garage
                .models
                .model(kind / PAINTS, detail, garage.length, paint)
            {
                Ok(model) => {
                    let _ = meshes.insert(body, mesh(model.body));
                    let _ = meshes.insert(lamps, mesh(model.lamps));
                }
                Err(message) => error!("{message}"),
            }
        }
    }
}

pub(super) fn swap(
    cameras: Query<&Orbit>,
    mut garage: ResMut<Garage>,
    mut parts: Query<(&CarPart, &mut Mesh3d)>,
) {
    let is_far = cameras.iter().any(|orbit| orbit.shown.distance > FAR);
    if is_far == garage.is_far {
        return;
    }
    garage.is_far = is_far;
    let shapes = if is_far { &garage.far } else { &garage.near };
    for (part, mut mesh) in &mut parts {
        mesh.0 = shapes[part.kind][usize::from(part.is_lamp)].clone();
    }
}

pub(super) fn steer(
    vehicles: Query<&Transform, Without<Car>>,
    mut cars: Query<(&mut Car, &mut Transform, &ChildOf)>,
    cameras: Query<&Orbit>,
    growth: Res<Growth>,
) {
    let distance = cameras.iter().map(|orbit| orbit.shown.distance).sum();
    let scale = Vec3::splat(1.0 + growth.0 * haze(distance));
    for (mut car, mut transform, parent) in &mut cars {
        let Ok(pose) = vehicles.get(parent.parent()) else {
            continue;
        };
        let heading = car.0.follow(pose.translation, *pose.forward());
        let facing = Transform::IDENTITY.looking_to(heading, *pose.up()).rotation;
        transform.rotation = pose.rotation.inverse() * facing;
        transform.scale = scale;
    }
}

/// 前灯照亮的一片路面：由近到远、由中间到两侧变暗。
fn beam() -> Mesh {
    const ROWS: u32 = 14;
    const COLUMNS: u32 = 12;
    let (mut positions, mut colors, mut indices) = (Vec::new(), Vec::new(), Vec::new());
    for row in 0..=ROWS {
        let along = row as f32 / ROWS as f32;
        for column in 0..=COLUMNS {
            let across = column as f32 / COLUMNS as f32 * 2.0 - 1.0;
            positions.push([across * (0.9 + 2.4 * along), 0.06, -0.3 - 15.0 * along]);
            let edge = (1.0 - across * across) * (1.0 - along);
            let light = 0.30 * (along * 9.0).min(1.0) * edge * edge;
            colors.push([light, light * 0.95, light * 0.82, 1.0]);
            if row < ROWS && column < COLUMNS {
                let near = row * (COLUMNS + 1) + column;
                let far = near + COLUMNS + 1;
                indices.extend([near, near + 1, far, near + 1, far + 1, far]);
            }
        }
    }
    let normals = vec![[0.0, 1.0, 0.0]; positions.len()];
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(indices))
}
