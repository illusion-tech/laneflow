//! 窗口部分：搭街景、摆车辆，把提取结果映射成可见性。
use bevy::{
    camera::{CameraProjection, visibility::VisibilitySystems},
    prelude::*,
    window::PrimaryWindow,
};

use super::{
    culling_cli::CameraPreset,
    culling_host::{Culling, Fleet, Present, Summary, VehicleSlot, ViewControl},
    culling_view::ViewVolume,
    orbit::{FOV, Orbit, Shot},
    stage::{
        self,
        camera::NEAR,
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

/// 冻结时的机位与画面宽高比。
#[derive(Resource, Default)]
struct Held(Option<(Transform, f32)>);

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

fn view_volume(transform: &Transform, aspect_ratio: f32) -> ViewVolume {
    let clip_from_view = PerspectiveProjection {
        fov: FOV,
        near: NEAR,
        aspect_ratio,
        ..default()
    }
    .get_clip_from_view();
    ViewVolume::from_clip_from_world(clip_from_view * transform.to_matrix().inverse())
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
    mut view: ResMut<ViewVolume>,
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
        let transform = shots.junction.transform();
        let aspect = aspect(window.single()?);
        *view = view_volume(&transform, aspect);
        control.frozen = true;
        held.0 = Some((transform, aspect));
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
    if control.frozen {
        held.0.get_or_insert((*transform, aspect(window)));
        return;
    }
    held.0 = None;
    *view = view_volume(transform, aspect(window));
}

/// 冻结后画出选择视域落在地面上的范围。
fn outline(held: Res<Held>, look: Res<Look>, mut gizmos: Gizmos) {
    let Some((eye, aspect)) = held.0 else {
        return;
    };
    let half = libm::tanf(FOV * 0.5) * Vec2::new(aspect, 1.0);
    let corner = |x: f32, y: f32| {
        let ray = eye.rotation * Vec3::new(x * half.x, y * half.y, -1.0);
        // 接近水平的视线到不了地面，画到有限远为止。
        let reach = if ray.y < 0.0 {
            eye.translation.y / -ray.y
        } else {
            f32::MAX
        };
        eye.translation + ray * reach.min(4_000.0)
    };
    let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, y)| corner(x, y));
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
        camera::visibility::VisibilityPlugin,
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
}
