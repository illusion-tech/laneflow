//! 相机与鼠标操作。
use bevy::{
    camera::Exposure,
    core_pipeline::tonemapping::{DebandDither, Tonemapping},
    input::mouse::{AccumulatedMouseScroll, MouseScrollPixelsPerLine},
    light::CascadeShadowConfigBuilder,
    prelude::*,
    window::PrimaryWindow,
};

use super::super::orbit::{FOV, Orbit};

pub(crate) const NEAR: f32 = 1.0;

pub(super) fn spawn(commands: &mut Commands, orbit: Orbit) {
    commands.spawn((
        Camera3d::default(),
        // 颜色照调色板原样显示，不再经过色调映射。
        Exposure { ev100: 9.7 },
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Sample4,
        Projection::Perspective(PerspectiveProjection {
            fov: FOV,
            near: NEAR,
            // 默认远平面只有 1 公里，整张路网会被裁掉。
            far: 20_000.0,
            ..default()
        }),
        orbit.shown.transform(),
        orbit,
    ));
}

pub(super) fn drive(
    time: Res<Time<Real>>,
    mut cursor: MessageReader<CursorMoved>,
    window: Query<(Entity, &Window), With<PrimaryWindow>>,
    scroll: Res<AccumulatedMouseScroll>,
    conversion: Res<MouseScrollPixelsPerLine>,
    buttons: Res<ButtonInput<MouseButton>>,
    mut cameras: Query<(&mut Orbit, &mut Transform)>,
) {
    let Ok((window, size)) = window.single() else {
        return;
    };
    let motion: Vec2 = cursor
        .read()
        .filter(|event| event.window == window)
        .filter_map(|event| event.delta)
        .sum();
    let motion = motion / size.height().max(1.0);
    let held = |button| {
        if buttons.pressed(button) {
            motion
        } else {
            Vec2::ZERO
        }
    };
    for (mut orbit, mut transform) in &mut cameras {
        orbit.drag(
            held(MouseButton::Left),
            held(MouseButton::Right),
            scroll.to_lines(&conversion).delta.y,
        );
        orbit.glide(time.delta_secs());
        transform.set_if_neq(orbit.shown.transform());
    }
}

/// 影子的范围跟着镜头的远近变，远看近看都清楚。
pub(super) fn shade(
    cameras: Query<&Orbit>,
    lights: Query<Entity, With<DirectionalLight>>,
    mut last: Local<f32>,
    mut commands: Commands,
) {
    let Ok(orbit) = cameras.single() else {
        return;
    };
    let distance = orbit.shown.distance;
    if *last == distance {
        return;
    }
    *last = distance;
    for light in &lights {
        commands.entity(light).insert(
            CascadeShadowConfigBuilder {
                num_cascades: 3,
                minimum_distance: distance * 0.3,
                first_cascade_far_bound: distance * 0.95,
                maximum_distance: distance * 2.2,
                ..default()
            }
            .build(),
        );
    }
}
