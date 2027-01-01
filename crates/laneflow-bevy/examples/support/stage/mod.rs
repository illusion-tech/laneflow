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
mod record;
pub(super) mod scenery;

use bevy::{
    asset::AssetEventSystems, camera::visibility::VisibilitySystems, prelude::*,
    render::RenderPlugin, transform::TransformSystems, ui::UiSystems, window::WindowResolution,
};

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

/// 摆好这一帧的车、标记和路面标线，点亮信号灯，赶在 Bevy 传递位置与可见性、上传网格之前，
/// 否则画面会比屏幕文字晚一帧。示例把改它们的系统放进来，并让这一组排在写位姿的系统之后。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Placed;

/// 填好左上角的文字。示例把填写它的系统放进来；没有文字时，随后在同一帧收起。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Captioned;

/// 打开窗口的 `App`。出图与录屏的尺寸不随显示器的缩放变化。
pub(super) fn window(title: &str, options: &Options) -> App {
    let mut resolution = WindowResolution::new(1_600, 1_000);
    if options.capture.is_some() {
        resolution.set_scale_factor_override(Some(1.0));
    }
    if options.record.is_some() {
        resolution = record::resolution();
    }
    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: format!("LaneFlow | {title}"),
                    resolution,
                    ..default()
                }),
                ..default()
            })
            .set(RenderPlugin {
                // 存图时等管线编译完再画：否则第一次进入画面的东西会缺几帧，先有影子、后有车。
                synchronous_pipeline_compilation: options.capture.is_some()
                    || options.record.is_some(),
                ..default()
            }),
    )
    .insert_resource(if options.is_dark {
        Look::Dark
    } else {
        Look::Light
    });
    if let Some(request) = &options.record {
        record::install(&mut app, request.clone());
    }
    app
}

/// 搭好街景：路、楼、树、信号灯和车。
pub(super) fn install(app: &mut App, street: Street, orbit: Orbit, hints: &str) {
    prepare(app, orbit, hints);
    app.insert_resource(Script(Some(street)))
        .add_systems(Startup, scenery::build.in_set(Built))
        .add_systems(
            Update,
            (cars::respray, cars::swap)
                .after(look::switch)
                .after(Framed)
                .run_if(resource_exists::<cars::Garage>),
        )
        .configure_sets(
            PostUpdate,
            // 可见性的传递排在位置之后，不必另写。
            Placed
                .before(TransformSystems::Propagate)
                .before(AssetEventSystems),
        )
        // 灯色和车取自同一个世界，示例中途换世界的那一帧也一样。
        .add_systems(PostUpdate, (cars::steer, lamps::show).in_set(Placed));
}

/// 空的舞台：外观、日光、镜头和屏幕文字。布景由示例自己放，不要求有交通世界。
pub(super) fn prepare(app: &mut App, orbit: Orbit, hints: &str) {
    let hints = hints.to_owned();
    app.init_resource::<Look>()
        .init_resource::<look::Palette>()
        .add_systems(
            PostUpdate,
            caption::hide_when_empty
                .after(Captioned)
                .before(UiSystems::Prepare)
                .before(VisibilitySystems::VisibilityPropagate),
        )
        .add_systems(
            Startup,
            (scenery::shine, move |mut commands: Commands| {
                camera::spawn(&mut commands, orbit.clone());
                caption::spawn(&mut commands, &hints);
            })
                .in_set(Built),
        )
        .add_systems(
            Update,
            (camera::drive, camera::shade).chain().in_set(Framed),
        )
        .add_systems(
            Update,
            (look::switch, (look::repaint, look::relight, look::reink))
                .chain()
                .after(Framed),
        );
}

#[cfg(test)]
pub(super) mod testing;
