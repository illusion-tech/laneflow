//! 布景：底板、路面、楼和树，以及日光。
use bevy::{
    asset::RenderAssetUsages,
    light::{DirectionalLightShadowMap, NotShadowCaster},
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};

use super::{
    super::street::{city::Tree, surface::Surface},
    Script, lamps,
    look::{AtNight, Palette, Tint},
};

/// 底板的厚度与圆角半径（米）。
const SLAB: f32 = 22.0;
const SLAB_CORNER: f32 = 40.0;

pub(super) fn mesh(surface: Surface) -> Mesh {
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, surface.positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, surface.normals)
    .with_inserted_indices(Indices::U32(surface.indices))
}

pub(super) fn build(
    mut commands: Commands,
    mut script: ResMut<Script>,
    mut palette: ResMut<Palette>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let Some(street) = script.0.take() else {
        return;
    };
    let mut place = |tint, surface| {
        let material = palette.matte(tint, &mut materials);
        (Mesh3d(meshes.add(mesh(surface))), MeshMaterial3d(material))
    };
    let (top, section) = slab(street.low, street.high);
    // 平铺的东西不投影，远看时路边才不会出现锯齿状的影子。
    for (tint, surface) in [
        (Tint::Plot, top),
        (Tint::Section, section),
        (Tint::Road, street.roads.asphalt),
        (Tint::Walk, street.roads.walks),
        (Tint::Island, street.roads.islands),
        (Tint::Marking, street.roads.paint),
        (Tint::Marking, street.signals.marks),
    ] {
        commands.spawn((place(tint, surface), NotShadowCaster));
    }
    commands.spawn(place(Tint::Building, street.city.buildings));
    commands.spawn(place(Tint::Pole, street.signals.poles));
    let windows = mesh(street.city.windows);
    let lit = palette.flat(Tint::Window, &mut materials);
    commands.spawn((
        Mesh3d(meshes.add(windows)),
        MeshMaterial3d(lit),
        NotShadowCaster,
        AtNight,
    ));
    if let Some(trees) = grove(&street.city.trees) {
        commands.spawn((
            Mesh3d(meshes.add(trees)),
            MeshMaterial3d(palette.matte(Tint::Tree, &mut materials)),
        ));
    }
    lamps::spawn(
        &mut commands,
        &mut meshes,
        &mut materials,
        &street.signals.heads,
    );
    commands.insert_resource(DirectionalLightShadowMap { size: 4_096 });
    commands.spawn((
        DirectionalLight {
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(-0.55, 1.0, 0.35).looking_at(Vec3::ZERO, Vec3::Y),
    ));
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
