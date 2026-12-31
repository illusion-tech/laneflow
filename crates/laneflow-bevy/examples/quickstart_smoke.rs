//! 无窗口运行 `quickstart.rs` 里的同一份代码。
//!
//! 示例照用户的写法用 `bevy::prelude`；默认不编译整个 Bevy，由下面两个模块给出同名的部分。
//! 开了 `native-example` 就用真正的 Bevy，连同窗口部分的测试一起运行。
#[cfg(not(feature = "native-example"))]
extern crate self as bevy;

#[cfg(not(feature = "native-example"))]
mod prelude {
    pub use bevy_app::{App, PostUpdate};
    pub use bevy_ecs::{
        entity::Entity,
        resource::Resource,
        schedule::IntoScheduleConfigs,
        system::{Query, ResMut},
    };
    pub use bevy_math::Vec3;
    pub use bevy_transform::components::Transform;
}

#[cfg(not(feature = "native-example"))]
mod transform {
    pub use bevy_transform::TransformSystems;
}

mod quickstart;

use std::{num::NonZeroU32, time::Duration};

use bevy::prelude::{App, Entity, Transform, Vec3};
use bevy_time::{TimePlugin, TimeUpdateStrategy};
use bevy_transform::TransformPlugin;
use laneflow_bevy::{LaneFlowCommittedPoseBatch, LaneFlowSession, LaneFlowSessionConfig};
use laneflow_runtime::VehicleHandle;
use laneflow_spatial::FramePlacementToken;
use quickstart::Poses;

fn app(session: LaneFlowSession) -> App {
    let mut app = App::new();
    app.add_plugins((TimePlugin, TransformPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        16,
    )));
    quickstart::install(&mut app, session).unwrap();
    app
}

fn cars(app: &App) -> Vec<(VehicleHandle, Entity)> {
    let session = app.world().resource::<LaneFlowSession>();
    let vehicles = session.world().committed_pose_sources();
    let bound = |(vehicle, _)| (vehicle, session.vehicle_entity(vehicle).unwrap());
    vehicles.map(bound).collect()
}

fn places(app: &App) -> Vec<Transform> {
    let place = |(_, entity)| *app.world().get::<Transform>(entity).unwrap();
    cars(app).into_iter().map(place).collect()
}

fn error(app: &App) -> Option<&str> {
    app.world().resource::<Poses>().error.as_deref()
}

#[test]
fn every_vehicle_moves_at_once_and_follows_its_committed_pose() {
    let mut app = app(quickstart::session().unwrap());
    app.update();
    let before = places(&app);
    assert_eq!(before.len(), 10);
    // 打开窗口后 1 秒之内，每辆车都在动。
    for _ in 0..60 {
        app.update();
    }
    assert_eq!(error(&app), None);
    let mut poses = LaneFlowCommittedPoseBatch::new();
    app.world_mut()
        .resource_mut::<LaneFlowSession>()
        .extract_committed_pose_batch(FramePlacementToken::new(1), &mut poses)
        .unwrap();
    let vehicles: Vec<_> = cars(&app).into_iter().map(|(vehicle, _)| vehicle).collect();
    assert_eq!(poses.vehicles(), vehicles);
    let after = places(&app);
    for ((before, after), record) in before.iter().zip(&after).zip(poses.batch().records()) {
        assert!(before.translation.distance(after.translation) > 0.3);
        let pose = record.pose();
        let (at, ahead, up) = (pose.position(), pose.tangent(), pose.up());
        assert_eq!(after.translation, Vec3::new(at.x(), at.y(), at.z()));
        let ahead = Vec3::new(ahead.x(), ahead.y(), ahead.z());
        assert!(after.forward().dot(ahead) > 0.999_99);
        assert!(after.up().dot(Vec3::new(up.x(), up.y(), up.z())) > 0.999_99);
    }
}

/// 红灯前有车停下，绿灯后又开走；两个方向的车不会同时在路口里。
#[test]
fn cars_wait_at_red_and_cross_on_green() {
    let mut app = app(quickstart::session().unwrap());
    let (mut has_stopped, mut has_left) = (vec![false; 10], 0);
    for _ in 0..60_000 / 16 {
        app.update();
        let crossing: Vec<bool> = places(&app)
            .iter()
            .filter(|place| place.translation.abs().max_element() < 4.0)
            .map(|place| place.forward().x.abs() > 0.5)
            .collect();
        assert!(crossing.windows(2).all(|pair| pair[0] == pair[1]));
        let session = app.world().resource::<LaneFlowSession>();
        for (stopped, (vehicle, _)) in has_stopped.iter_mut().zip(cars(&app)) {
            let is_still = session.world().vehicle(vehicle).unwrap().speed_mm_s() == 0;
            has_left += u32::from(*stopped && !is_still);
            *stopped = is_still;
        }
    }
    assert_eq!(error(&app), None);
    assert!(has_left >= 5, "停下后又开走的次数：{has_left}");
}

#[test]
fn a_missing_transform_leaves_every_vehicle_where_it_was() {
    let mut app = app(quickstart::session().unwrap());
    app.update();
    let last = cars(&app)[9].1;
    let before = places(&app);
    app.world_mut().entity_mut(last).remove::<Transform>();
    app.update();
    assert!(error(&app).unwrap().contains("没有 Transform"));
    app.world_mut().entity_mut(last).insert(before[9]);
    assert_eq!(places(&app), before);
}

#[test]
fn an_extraction_error_is_recorded_and_moves_nothing() {
    let world = quickstart::world().unwrap();
    let config = LaneFlowSessionConfig::new(NonZeroU32::MIN);
    let mut app = app(LaneFlowSession::new(world, None, config).unwrap());
    app.update();
    assert!(error(&app).unwrap().contains("WithoutSpatial"));
    let mut places = places(&app).into_iter();
    assert!(places.all(|place| place == Transform::IDENTITY));
}
