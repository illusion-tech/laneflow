//! 示例共用的舞台：把 `street` 算出的街景交给 Bevy，配上深浅两种外观、镜头、
//! 信号灯、车辆模型和屏幕文字。只有窗口程序编译这一部分。
//!
//! 有颜色的只有 LaneFlow 计算的东西：车和信号灯。其余都是陪衬。

pub(super) mod camera;
pub(super) mod caption;
pub(super) mod cars;
pub(super) mod lamps;
pub(super) mod look;
pub(super) mod scenery;

use bevy::{prelude::*, transform::TransformSystems};

use super::{orbit::Orbit, street::Street};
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

pub(super) fn install(app: &mut App, street: Street, orbit: Orbit, look: Look, hints: &str) {
    app.insert_resource(Script(Some(street)))
        .insert_resource(look)
        .init_resource::<look::Palette>();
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
