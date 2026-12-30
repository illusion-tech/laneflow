//! 窗口部分：搭街景、摆车辆，把提取结果映射成可见性。
use bevy::{camera::visibility::VisibilitySystems, prelude::*, window::PrimaryWindow};

use super::{
    culling_cli::CameraPreset,
    culling_host::{Culling, Fleet, Present, Summary, VehicleSlot, ViewControl},
    culling_view::{Eye, Held, ViewVolume},
    orbit::{Orbit, Shot},
    stage::{
        self,
        caption::Caption,
        cars::Garage,
        look::{Look, Palette, Tint},
    },
    street::{Street, plan::Mouth},
};

const HINTS: &str = "F freeze view    1 junction    2 district    N light or dark    drag to pan, right-drag to turn, scroll to zoom";
/// 每隔多少次全量对照写一行日志。
const AUDITS_PER_LOG: u64 = 5;

/// 两个固定机位。
#[derive(Resource)]
struct Shots {
    junction: Shot,
    district: Shot,
    preset: CameraPreset,
}

/// 离城区中央最近、有信号灯的十字路口。
fn central_junction(street: &Street) -> Vec3 {
    let middle = (street.low + street.high) * 0.5;
    let away = |at: Vec3| Vec2::new(at.x, at.z).distance(middle);
    let junctions = street.plan.junctions.iter();
    let is_crossroads = |one: &&super::street::plan::Junction| {
        one.arms.len() == 4
            && one
                .arms
                .iter()
                .any(|arm| arm.entries().any(Mouth::is_signalled))
    };
    junctions
        .filter(is_crossroads)
        .map(|one| one.centre)
        .min_by(|a, b| away(*a).total_cmp(&away(*b)))
        .unwrap_or(Vec3::new(middle.x, 0.0, middle.y))
}

pub(super) fn install(app: &mut App, street: Street, preset: CameraPreset, look: Look) {
    let shots = Shots {
        junction: Shot::near(central_junction(&street)),
        district: Shot::over(street.low, street.high),
        preset,
    };
    let shot = match preset {
        CameraPreset::Junction => shots.junction,
        CameraPreset::District | CameraPreset::Frozen => shots.district,
    };
    let orbit = Orbit::new(shot, street.low, street.high);
    stage::install(app, street, orbit, look, HINTS);
    app.insert_resource(shots)
        .init_resource::<Held>()
        .add_systems(Startup, setup.after(stage::Built))
        .add_systems(Update, fly.before(stage::Framed))
        .add_systems(Update, (update_view, outline).chain().after(stage::Framed))
        .configure_sets(PostUpdate, stage::Steered.after(Present))
        .add_systems(
            PostUpdate,
            (update_hud, log)
                .after(Present)
                .before(bevy::ui::UiSystems::Prepare),
        );
    install_visibility(app);
}

/// 必须先于可见性传播，否则这一帧的显示与隐藏要到下一帧才进入渲染。
fn install_visibility(app: &mut App) {
    app.add_systems(
        PostUpdate,
        apply_visibility
            .after(Present)
            .before(VisibilitySystems::VisibilityPropagate),
    );
}

fn aspect(window: &Window) -> f32 {
    window.width() / window.height()
}

#[allow(clippy::too_many_arguments)]
fn setup(
    mut commands: Commands,
    fleet: Res<Fleet>,
    shots: Res<Shots>,
    window: Query<&Window, With<PrimaryWindow>>,
    mut palette: ResMut<Palette>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut gizmos: ResMut<GizmoConfigStore>,
    mut control: ResMut<ViewControl>,
    mut held: ResMut<Held>,
) -> Result {
    let garage = Garage::new(
        fleet.vehicle_length,
        &mut meshes,
        &mut materials,
        &mut palette,
    )?;
    commands.entity(fleet.root).insert(Visibility::default());
    for (slot, &entity) in fleet.entities.iter().enumerate() {
        // 启动时全部隐藏，首次收到位姿才显示，不闪现初始 Transform。
        commands.entity(entity).insert(Visibility::Hidden);
        garage.dress(&mut commands, entity, slot);
    }
    commands.insert_resource(garage);
    let (config, _) = gizmos.config_mut::<DefaultGizmoConfigGroup>();
    config.line.width = 3.0;
    // 视域的轮廓不被楼挡住。
    config.depth_bias = -1.0;
    if shots.preset == CameraPreset::Frozen {
        control.frozen = true;
        held.0 = Some(Eye {
            transform: shots.junction.transform(),
            aspect: aspect(window.single()?),
        });
    }
    Ok(())
}

fn fly(keys: Res<ButtonInput<KeyCode>>, shots: Res<Shots>, mut cameras: Query<&mut Orbit>) {
    let shot = if keys.just_pressed(KeyCode::Digit1) {
        shots.junction
    } else if keys.just_pressed(KeyCode::Digit2) {
        shots.district
    } else {
        return;
    };
    for mut orbit in &mut cameras {
        orbit.fly_to(shot);
    }
}

fn update_view(
    keys: Res<ButtonInput<KeyCode>>,
    mut control: ResMut<ViewControl>,
    mut view: ResMut<ViewVolume>,
    mut held: ResMut<Held>,
    window: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<&Transform, With<Orbit>>,
) {
    if keys.just_pressed(KeyCode::KeyF) {
        control.frozen = !control.frozen;
    }
    let (Ok(window), Ok(transform)) = (window.single(), cameras.single()) else {
        return;
    };
    let now = Eye {
        transform: *transform,
        aspect: aspect(window),
    };
    view.set_if_neq(held.follow(now, control.frozen).volume());
}

/// 冻结后画出选择视域落在地面上的范围。
fn outline(held: Res<Held>, look: Res<Look>, mut gizmos: Gizmos) {
    let Some(eye) = held.0 else {
        return;
    };
    let corners = eye.footprint();
    let color = Tint::Accent.color(*look, 0.0);
    gizmos.linestrip(corners.into_iter().chain([corners[0]]), color);
}

fn apply_visibility(culling: Res<Culling>, mut vehicles: Query<(&VehicleSlot, &mut Visibility)>) {
    for (slot, mut visibility) in &mut vehicles {
        let target = if culling.visible[slot.0] {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        visibility.set_if_neq(target);
    }
}

pub(super) fn update_hud(summary: Res<Summary>, mut text: Query<&mut Text, With<Caption>>) {
    let Some(summary) = &summary.current else {
        return;
    };
    for mut text in &mut text {
        text.0 = summary.hud();
    }
}

fn log(culling: Res<Culling>, summary: Res<Summary>, mut last: Local<u64>) {
    if culling.audits == *last || !culling.audits.is_multiple_of(AUDITS_PER_LOG) {
        return;
    }
    *last = culling.audits;
    if let Some(summary) = &summary.current {
        println!("{}", summary.log());
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::{
        camera::{CameraProjection, visibility::VisibilityPlugin},
        ecs::schedule::Schedules,
        mesh::skinning::SkinnedMeshInverseBindposes,
        time::{TimePlugin, TimeUpdateStrategy},
        transform::TransformPlugin,
    };

    use super::super::{
        culling_scene::{self, SceneConfig},
        district,
    };
    use super::*;

    #[test]
    fn selection_changes_reach_inherited_visibility_in_the_same_frame() {
        let mut app = App::new();
        app.add_plugins((
            TimePlugin,
            TransformPlugin,
            AssetPlugin::default(),
            VisibilityPlugin,
        ))
        .init_asset::<Mesh>()
        .init_asset::<SkinnedMeshInverseBindposes>()
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
            16,
        )));
        let district = district::network(district::Size::Small).unwrap();
        let config = SceneConfig {
            legs: 4,
            vehicles: 16,
        };
        let scene = culling_scene::build(&district, config).unwrap();
        super::super::culling_host::install(&mut app, scene, ViewVolume::ALL).unwrap();
        install_visibility(&mut app);
        let entities = app.world().resource::<Fleet>().entities.clone();
        let root = app.world().resource::<Fleet>().root;
        app.world_mut()
            .entity_mut(root)
            .insert(Visibility::default());
        for &entity in &entities {
            app.world_mut()
                .entity_mut(entity)
                .insert(Visibility::Hidden);
        }
        // 裁剪空间 x 整体右移，任何路网位置都落在视域外。
        let nowhere = ViewVolume::from_clip_from_world(Mat4::from_translation(Vec3::X * 1.0e7));
        for (view, expected) in [
            (ViewVolume::ALL, true),
            (nowhere, false),
            (ViewVolume::ALL, true),
        ] {
            app.insert_resource(view);
            app.update();
            let world = app.world();
            for (slot, &entity) in entities.iter().enumerate() {
                assert_eq!(world.resource::<Culling>().visible[slot], expected);
                assert_eq!(
                    world.get::<InheritedVisibility>(entity).unwrap().get(),
                    expected
                );
            }
        }
    }

    /// 上一个测试只覆盖调度器恰好选中的一种顺序；反向约束成环才说明顺序是强制的。
    #[test]
    fn apply_visibility_is_ordered_before_visibility_propagation() {
        let mut ordered = App::new();
        install_visibility(&mut ordered);
        let mut reversed = App::new();
        install_visibility(&mut reversed);
        reversed.configure_sets(
            PostUpdate,
            VisibilitySystems::VisibilityPropagate.before(apply_visibility),
        );
        let build = |app: &mut App| {
            let world = app.world_mut();
            let mut schedule = world
                .resource_mut::<Schedules>()
                .remove(PostUpdate)
                .unwrap();
            schedule.initialize(world).is_ok()
        };
        assert!(build(&mut ordered));
        assert!(!build(&mut reversed));
    }

    /// 冻结那一帧镜头还在动、窗口也在变形，选车的视域和轮廓也必须来自同一个机位。
    #[test]
    fn freezing_mid_flight_keeps_the_selection_and_the_outline_together() {
        let mut app = App::new();
        app.init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ViewControl>()
            .init_resource::<Held>()
            .insert_resource(ViewVolume::ALL)
            .add_systems(Update, update_view);
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        let shot = Shot::near(Vec3::ZERO);
        let camera = app
            .world_mut()
            .spawn((Orbit::new(shot, Vec2::ZERO, Vec2::ONE), shot.transform()))
            .id();
        let mut frozen = None;
        for frame in 0..9_u8 {
            let width = 800.0 + f32::from(frame) * 60.0;
            let shot = Shot::near(Vec3::X * f32::from(frame) * 20.0);
            let world = app.world_mut();
            world
                .get_mut::<Window>(window)
                .unwrap()
                .resolution
                .set(width, 600.0);
            *world.get_mut::<Transform>(camera).unwrap() = shot.transform();
            let mut keys = world.resource_mut::<ButtonInput<KeyCode>>();
            keys.release(KeyCode::KeyF);
            keys.clear();
            if frame == 3 || frame == 7 {
                keys.press(KeyCode::KeyF);
            }
            app.update();
            let now = Eye {
                transform: shot.transform(),
                aspect: width / 600.0,
            };
            let is_frozen = (3..7).contains(&frame);
            let expected = if is_frozen {
                *frozen.get_or_insert(now)
            } else {
                now
            };
            let world = app.world();
            assert_eq!(world.resource::<ViewControl>().frozen, is_frozen);
            assert_eq!(
                *world.resource::<ViewVolume>(),
                expected.volume(),
                "{frame}"
            );
            assert_eq!(world.resource::<Held>().0, is_frozen.then_some(expected));
            // 选车用的透视与镜头的一致。
            let projection = PerspectiveProjection {
                fov: crate::orbit::FOV,
                near: crate::orbit::NEAR,
                aspect_ratio: expected.aspect,
                ..default()
            };
            let clip_from_world =
                projection.get_clip_from_view() * expected.transform.to_matrix().inverse();
            assert_eq!(
                ViewVolume::from_clip_from_world(clip_from_world),
                expected.volume()
            );
        }
    }
}
