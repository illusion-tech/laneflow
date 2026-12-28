//! 示例共用的舞台：把 `street` 算出的街景交给 Bevy，配上深浅两种外观、镜头、
//! 信号灯、车辆模型和屏幕文字。只有窗口程序编译这一部分。
//!
//! 有颜色的只有 LaneFlow 计算的东西：车、信号灯和诊断标记。其余都是陪衬。
// 各示例用其中一部分。
#![allow(dead_code)]

pub(super) mod camera;
pub(super) mod caption;
pub(super) mod capture;
pub(super) mod cars;
pub(super) mod lamps;
pub(super) mod look;
pub(super) mod pin;
pub(super) mod scenery;

use bevy::{prelude::*, transform::TransformSystems, ui::UiSystems, window::WindowResolution};

use super::{options::Options, orbit::Orbit, street::Street};
use look::Look;

/// 启动时交给舞台的街景，搭好布景后即被取走。
#[derive(Resource)]
struct Script(Option<Street>);

/// 布景已经搭好、镜头已经就位。示例在它之后布置车辆。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Built;

/// 这一帧的镜头已经定下来。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Framed;

/// 车身跟着车辆位姿转向。示例要让自己写位姿的系统排在它之前。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Steered;

/// 左上角的文字已经填好。示例把填写它的系统放进来。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Captioned;

/// 打开窗口的 `App`。出图的尺寸不随显示器的缩放变化。
pub(super) fn window(title: &str, options: &Options) -> App {
    let mut resolution = WindowResolution::new(1_600, 1_000);
    if options.capture.is_some() {
        resolution.set_scale_factor_override(Some(1.0));
    }
    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: format!("LaneFlow | {title}"),
            resolution,
            ..default()
        }),
        ..default()
    }))
    .insert_resource(if options.is_dark {
        Look::Dark
    } else {
        Look::Light
    });
    app
}

pub(super) fn install(app: &mut App, street: Street, orbit: Orbit, hints: &str) {
    app.insert_resource(Script(Some(street)))
        .init_resource::<Look>()
        .init_resource::<look::Palette>()
        .configure_sets(PostUpdate, Captioned.before(UiSystems::Prepare));
    let hints = hints.to_owned();
    app.add_systems(
        Startup,
        (scenery::build, move |mut commands: Commands| {
            camera::spawn(&mut commands, orbit.clone());
            caption::spawn(&mut commands, &hints);
        })
            .chain()
            .in_set(Built),
    )
    .add_systems(
        Update,
        (camera::drive, camera::shade).chain().in_set(Framed),
    )
    .add_systems(
        Update,
        (
            look::switch,
            (look::repaint, look::relight, look::reink),
            lamps::show,
        )
            .chain()
            .after(Framed),
    )
    .add_systems(
        Update,
        (cars::respray, cars::swap)
            .after(look::switch)
            .after(Framed)
            .run_if(resource_exists::<cars::Garage>),
    )
    .add_systems(
        PostUpdate,
        cars::steer
            .in_set(Steered)
            .before(TransformSystems::Propagate),
    );
}
