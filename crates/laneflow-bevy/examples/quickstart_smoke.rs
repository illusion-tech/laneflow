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

use std::{collections::BTreeSet, num::NonZeroU32, time::Duration};

use bevy::prelude::{App, Entity, Transform, Vec3};
use bevy_time::{TimePlugin, TimeUpdateStrategy};
use bevy_transform::TransformPlugin;
use laneflow_bevy::{LaneFlowCommittedPoseBatch, LaneFlowSession, LaneFlowSessionConfig};
use laneflow_runtime::{TrafficWorld, VehicleHandle};
use laneflow_spatial::FramePlacementToken;
use laneflow_static_contract::SignalAspect;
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

/// 停在离停止线这么近的地方，才算在等这盏灯（毫米）；再远的是跟在别的车后面。
const AT_THE_LINE_MM: u32 = 4_000;

/// 一辆车在一帧里的情形。
#[derive(Clone, Copy)]
struct Sight {
    is_moving: bool,
    /// 这一帧开始时所在的车道，尽头那盏灯现在的颜色；没有灯时是 `None`。
    lamp: Option<SignalAspect>,
    /// 离这条车道的尽头还有多远；这一帧里开出去了就是 `None`。
    left_mm: Option<u32>,
}

/// `hop` 是这一帧开始时，车在路线的第几条车道上。
fn sight(world: &TrafficWorld, vehicle: VehicleHandle, hop: u32) -> Sight {
    let state = world.vehicle(vehicle).unwrap();
    let edge = world.route_edges(state.route()).unwrap()[hop as usize];
    let gate = world.route_gate(state.route(), hop);
    let group = gate.and_then(|gate| {
        let relations = world.traffic().relations();
        relations.gate_signal_group(gate.gate())
    });
    let signals = world.committed_signal_groups();
    let mut signals = signals.as_slice().iter();
    let lamp = signals.find(|(one, _)| Some(*one) == group);
    let length_mm = world.traffic().lane_lengths_millimetres()[edge.index()];
    Sight {
        is_moving: state.speed_mm_s() > 0,
        lamp: lamp.map(|(_, aspect)| *aspect),
        left_mm: (state.route_edge_index() == hop).then(|| length_mm - state.progress_mm()),
    }
}

/// 一辆车等一次红灯，要按顺序走完这几步。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Wait {
    /// 还没有开动过。车一开始都停着，这时起步不算放行。
    #[default]
    Parked,
    Driving,
    /// 开过来之后，停在红灯前。
    AtRed,
    /// 变绿之后开动，还没有越过停止线。
    Released,
}

impl Wait {
    /// 看过这一帧之后走到哪一步；`true` 表示等完一次红灯，刚刚越过停止线。
    fn next(self, now: Sight) -> (Self, bool) {
        let has_crossed = now.left_mm.is_none();
        let is_at_red = now.lamp == Some(SignalAspect::Red)
            && now.left_mm.is_some_and(|left| left < AT_THE_LINE_MM);
        match (self, now.is_moving) {
            (Self::Parked | Self::AtRed, false) => (self, false),
            (Self::Driving, false) if is_at_red => (Self::AtRed, false),
            (Self::AtRed, true) => {
                assert_eq!(now.lamp, Some(SignalAspect::Green), "没有变绿就开动了");
                Self::Released.next(now)
            }
            (Self::Released, _) if !has_crossed => (Self::Released, false),
            (Self::Released, _) => (Self::Driving, true),
            (Self::Parked | Self::Driving, _) => (Self::Driving, false),
        }
    }
}

/// 四个进口都有车开到红灯前停下，变绿后才开走；没有车在红灯时越过停止线，
/// 两个方向的车也不同时在路口里。
#[test]
fn cars_wait_at_red_and_cross_on_green() {
    let mut app = app(quickstart::session().unwrap());
    let mut waits = [Wait::default(); 10];
    let mut hops: Vec<u32> = {
        let world = app.world().resource::<LaneFlowSession>().world();
        let states = cars(&app).into_iter().map(|(car, _)| world.vehicle(car));
        states.map(|car| car.unwrap().route_edge_index()).collect()
    };
    let mut approaches = BTreeSet::new();
    for frame in 1..=90_000 / 16 {
        app.update();
        let crossing: Vec<bool> = places(&app)
            .iter()
            .filter(|place| place.translation.abs().max_element() < 4.0)
            .map(|place| place.forward().x.abs() > 0.5)
            .collect();
        assert!(crossing.windows(2).all(|pair| pair[0] == pair[1]));
        let world = app.world().resource::<LaneFlowSession>().world();
        for (((vehicle, _), wait), hop) in cars(&app).into_iter().zip(&mut waits).zip(&mut hops) {
            let now = sight(world, vehicle, *hop);
            if now.left_mm.is_none() {
                assert_ne!(now.lamp, Some(SignalAspect::Red), "{vehicle:?} 闯了红灯");
            }
            let has_waited;
            (*wait, has_waited) = wait.next(now);
            let state = world.vehicle(vehicle).unwrap();
            if has_waited {
                approaches.insert(world.route_edges(state.route()).unwrap()[*hop as usize]);
            }
            *hop = state.route_edge_index();
        }
        // 一秒之后，每辆车都从静止开动了；只有这一次起步，不算等过红灯。
        if frame == 60 {
            assert!(!waits.contains(&Wait::Parked) && approaches.is_empty());
        }
    }
    assert_eq!(error(&app), None);
    assert_eq!(approaches.len(), 4, "有车等过红灯的进口：{approaches:?}");
}

/// 只起步、不等灯，或者不是在红灯前停下，都不算。
#[test]
fn starting_off_is_not_waiting_at_red() {
    use SignalAspect::{Green, Red};
    let count = |sights: &[(bool, SignalAspect, Option<u32>)]| {
        let mut wait = Wait::default();
        let mut count = 0;
        for &(is_moving, lamp, left_mm) in sights {
            let has_waited;
            (wait, has_waited) = wait.next(Sight {
                is_moving,
                lamp: Some(lamp),
                left_mm,
            });
            count += u32::from(has_waited);
        }
        count
    };
    let drive = (true, Green, Some(9_000));
    let stop = (false, Red, Some(1_000));
    let (start, cross) = ((true, Green, Some(500)), (true, Green, None));
    // 一开始就停在红灯前，变绿后第一次起步。
    assert_eq!(count(&[stop, start, cross]), 0);
    // 停在离停止线很远的地方，或停下时是绿灯。
    let far = (false, Red, Some(AT_THE_LINE_MM));
    let at_green = (false, Green, Some(1_000));
    for other in [far, at_green] {
        assert_eq!(count(&[drive, other, start, cross]), 0);
    }
    assert_eq!(count(&[drive, stop, start, cross]), 1);
    // 车停得很近，起步的那一帧就越过了停止线。
    assert_eq!(count(&[drive, stop, cross]), 1);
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
