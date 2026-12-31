//! 悬在车上方的标记：强调色的是示例正在说的那辆，墨色的是与它有关的另一辆。
use bevy::{light::NotShadowCaster, prelude::*};

use super::look::{Palette, Tint};

/// 圆锥的半径与高（米）。
const RADIUS: f32 = 0.75;
const HEIGHT: f32 = 1.5;
/// 圆锥的中点离路面的高度（米），尖端悬在车顶上方。
const ABOVE_ROAD: f32 = 3.4;

#[derive(Component)]
pub(crate) struct Pin {
    pub is_accent: bool,
}

pub(crate) fn spawn(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    palette: &mut Palette,
    is_accent: bool,
) {
    let tint = if is_accent { Tint::Accent } else { Tint::Ink };
    commands.spawn((
        Pin { is_accent },
        Mesh3d(meshes.add(Cone::new(RADIUS, HEIGHT))),
        MeshMaterial3d(palette.flat(tint, materials)),
        NotShadowCaster,
        Visibility::Hidden,
    ));
}

/// 标记在车上方的位置，尖朝下；`vehicle` 是车辆实体的位姿。
pub(crate) fn above(vehicle: &Transform, length: f32) -> Transform {
    let middle = vehicle.translation + vehicle.back() * length * 0.5;
    Transform::from_translation(middle + Vec3::Y * ABOVE_ROAD)
        .with_rotation(Quat::from_rotation_x(std::f32::consts::PI))
}
