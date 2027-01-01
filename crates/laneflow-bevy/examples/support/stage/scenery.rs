//! 布景：底板、路面、楼和树，以及日光。
use bevy::{
    asset::RenderAssetUsages,
    ecs::system::{EntityCommands, SystemParam},
    light::{DirectionalLightShadowMap, NotShadowCaster},
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};

use super::{
    super::street::{Street, city::Tree, surface::Surface},
    Script,
    cars::Growth,
    lamps,
    look::{AtNight, Palette, Tint},
};

/// 底板的厚度与圆角半径（米）。
const SLAB: f32 = 7.0;
const SLAB_CORNER: f32 = 40.0;

pub(crate) fn mesh(surface: &Surface) -> Mesh {
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, surface.positions.clone())
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, surface.normals.clone())
    .with_inserted_indices(Indices::U32(surface.indices.clone()))
}

/// 随路网更换的布景：路面、标线、沿路的树和信号灯。
#[derive(Component)]
pub(crate) struct Paving;

/// 取用网格、材质和调色板，往场景里放东西。
#[derive(SystemParam)]
pub(crate) struct Props<'w, 's> {
    commands: Commands<'w, 's>,
    palette: ResMut<'w, Palette>,
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    paving: Query<'w, 's, Entity, With<Paving>>,
}

impl Props<'_, '_> {
    /// 放下一样东西；什么都没有时返回 `None`。
    pub fn put(&mut self, tint: Tint, surface: &Surface) -> Option<EntityCommands<'_>> {
        let is_empty = surface.indices.is_empty();
        (!is_empty).then(|| self.put_mesh(tint, mesh(surface)))
    }

    fn put_mesh(&mut self, tint: Tint, shape: Mesh) -> EntityCommands<'_> {
        // 窗、门洞和示例要强调的东西不受日光影响，夜里也一样亮。
        let is_lit = matches!(tint, Tint::Window | Tint::Gate | Tint::Accent);
        let material = if is_lit {
            self.palette.flat(tint, &mut self.materials)
        } else {
            self.palette.matte(tint, &mut self.materials)
        };
        let mut thing = self
            .commands
            .spawn((Mesh3d(self.meshes.add(shape)), MeshMaterial3d(material)));
        // 平铺的东西不投影，远看时路边才不会出现锯齿状的影子。
        if !matches!(tint, Tint::Building | Tint::Pole | Tint::Tree) {
            thing.insert(NotShadowCaster);
        }
        thing
    }

    /// 铺好范围为 `low` 到 `high` 的底板，顶面高度为 `level`。
    pub fn ground(&mut self, low: Vec2, high: Vec2, level: f32) {
        let (top, section) = slab(low, high);
        for (tint, surface) in [(Tint::Plot, &top), (Tint::Section, &section)] {
            if let Some(mut part) = self.put(tint, surface) {
                part.insert(Transform::from_xyz(0.0, level, 0.0));
            }
        }
    }

    /// 地面、楼和空地上的树。
    fn settle(&mut self, street: &Street) {
        self.ground(street.low, street.high, 0.0);
        let city = &street.city;
        for (tint, surface) in [
            (Tint::Building, &city.buildings),
            (Tint::Gate, &city.signs),
            (Tint::Gate, &city.gates),
        ] {
            self.put(tint, surface);
        }
        if let Some(mut windows) = self.put(Tint::Window, &city.windows) {
            windows.insert(AtNight);
        }
        if let Some(trees) = grove(&city.trees) {
            self.put_mesh(Tint::Tree, trees);
        }
    }

    /// 按 `street` 铺路，换掉原来的。
    pub fn pave(&mut self, street: &Street) {
        for old in &self.paving {
            self.commands.entity(old).despawn();
        }
        self.commands.insert_resource(Growth(street.car_growth()));
        let roads = &street.roads;
        for (tint, surface) in [
            (Tint::Road, &roads.asphalt),
            (Tint::Walk, &roads.walks),
            (Tint::Island, &roads.islands),
            (Tint::Marking, &roads.paint),
            (Tint::Marking, &street.signals.marks),
            (Tint::Pole, &street.signals.poles),
        ] {
            if let Some(mut part) = self.put(tint, surface) {
                part.insert(Paving);
            }
        }
        if let Some(trees) = grove(&street.city.street_trees) {
            self.put_mesh(Tint::Tree, trees).insert(Paving);
        }
        let heads = &street.signals.heads;
        lamps::spawn(
            &mut self.commands,
            &mut self.meshes,
            &mut self.materials,
            heads,
        );
    }
}

/// 日光。
pub(super) fn shine(mut commands: Commands) {
    commands.insert_resource(DirectionalLightShadowMap { size: 4_096 });
    commands.spawn((
        DirectionalLight {
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(-0.55, 1.0, 0.35).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

pub(super) fn build(mut script: ResMut<Script>, mut props: Props) {
    if let Some(street) = script.0.take() {
        props.settle(&street);
        props.pave(&street);
    }
}

/// 圆角底板的顶面与侧面。
fn slab(low: Vec2, high: Vec2) -> (Surface, Surface) {
    let radius = SLAB_CORNER.min((high - low).min_element() * 0.12);
    let (inner_low, inner_high) = (low + radius, high - radius);
    let corners = [
        Vec2::new(inner_high.x, inner_high.y),
        Vec2::new(inner_low.x, inner_high.y),
        Vec2::new(inner_low.x, inner_low.y),
        Vec2::new(inner_high.x, inner_low.y),
    ];
    let mut outline: Vec<Vec3> = Vec::new();
    for (quarter, corner) in corners.into_iter().enumerate() {
        for step in 0..=16 {
            let turn = quarter as f32 + step as f32 / 16.0;
            let at = corner + Vec2::from_angle(turn * std::f32::consts::FRAC_PI_2) * radius;
            outline.push(Vec3::new(at.x, 0.0, at.y));
        }
    }
    let (mut top, mut side) = (Surface::default(), Surface::default());
    top.polygon(&outline, Vec3::Y);
    outline.push(outline[0]);
    let middle = (low + high) * 0.5;
    side.wall(&outline, -SLAB, |index| {
        outline[index] - Vec3::new(middle.x, 0.0, middle.y)
    });
    (top, side)
}

/// 全部的树合成一个网格。
fn grove(trees: &[Tree]) -> Option<Mesh> {
    let ball = Sphere::new(1.0).mesh().ico(2).ok()?;
    let stem = Cylinder::new(0.16, 3.0).mesh().resolution(6).build();
    let mut whole: Option<Mesh> = None;
    for tree in trees {
        let crown = Transform::from_translation(tree.at + Vec3::Y * (1.8 + tree.size))
            .with_scale(Vec3::splat(tree.size));
        let trunk = Transform::from_translation(tree.at + Vec3::Y * 1.5);
        for (part, place) in [(&ball, crown), (&stem, trunk)] {
            let part = part.clone().transformed_by(place);
            match &mut whole {
                Some(whole) => whole.merge(&part).ok()?,
                None => whole = Some(part),
            }
        }
    }
    whole
}
