//! 接进 Bevy 分三步，都在这个文件里：装好交通世界并放上车，装上插件，每帧把车的位姿写进
//! `Transform`。路网在 `quickstart_network.rs` 里现编，检查和安装它的固定写法在
//! `scene_loader.rs`，街景和车的模型在 `quickstart_window.rs`。
#[path = "support/authoring.rs"]
mod authoring;
#[path = "support/bends.rs"]
mod bends;
#[path = "support/quickstart_network.rs"]
mod network;
#[path = "support/scene_loader.rs"]
mod scene_loader;
#[cfg(feature = "native-example")]
#[path = "support/quickstart_window.rs"]
mod window;

use std::{error::Error, num::NonZeroU32};

use bevy::{prelude::*, transform::TransformSystems};
use laneflow_bevy::{LaneFlowCommittedPoseBatch, LaneFlowPlugin, LaneFlowSession};
use laneflow_runtime::{
    RouteRegisterInput, TrafficWorld, VehicleSpawnInput, WorldConfig, WorldConfigInput,
    WorldPolicySelection,
};
use laneflow_spatial::FramePlacementToken;

/// 交通每拍 16 毫秒；画面卡住之后，一帧最多补这么多拍。
const TICK_MS: u64 = 16;
const MAX_CATCH_UP_STEPS: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");
const LAPS: usize = 250;
/// 每条环线上的车从哪里出发：路线上的第几条车道，和离它起点多远（米）。
const STARTS: [(u32, u32); 5] = [(1, 75), (1, 20), (0, 40), (3, 90), (3, 20)];

/// 位姿所在的坐标系由宿主编号；这里只有世界坐标一个。
const PLACEMENT: FramePlacementToken = FramePlacementToken::new(1);

#[cfg(not(test))]
fn main() -> Result<AppExit, Box<dyn Error>> {
    let session = session()?;
    let Some(mut app) = window::open(&session)? else {
        return Ok(AppExit::Success);
    };
    install(&mut app, session)?;
    Ok(app.run())
}

/// 一、装好路网和车型，登记路线，放上车。
pub fn world() -> Result<TrafficWorld, Box<dyn Error>> {
    let revision = network::revision()?;
    let (profiles, car) = network::car()?;
    let config = WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 16,
        route_capacity: 2,
        route_edge_occurrence_capacity: 4_096,
        route_conflict_occurrence_capacity: 4_096,
        fixed_delta_time_ms: TICK_MS,
    })?;
    let policy = WorldPolicySelection::Pinned(network::policy()?);
    let mut world =
        scene_loader::install_world(&revision, profiles, "scenario://quickstart", config, policy)?;
    for edges in network::routes(&revision, LAPS)? {
        let route = world.register_route(RouteRegisterInput::new(edges))?;
        for (lane, metres) in STARTS {
            let start = VehicleSpawnInput::new(car, route, lane, metres * 1_000, 0);
            world.spawn_vehicle(start.with_open_entrance())?;
        }
    }
    Ok(world)
}

/// 世界和取位姿用的空间数据配成一对，交给 Bevy。
pub fn session() -> Result<LaneFlowSession, Box<dyn Error>> {
    scene_loader::paired_session(world()?, MAX_CATCH_UP_STEPS)
}

/// 二、给每辆车绑定一个实体，装上插件。插件按固定的拍长推进交通。
pub fn install(app: &mut App, mut session: LaneFlowSession) -> Result<(), Box<dyn Error>> {
    let cars = session.world().committed_pose_sources();
    let cars: Vec<_> = cars.map(|(vehicle, _)| vehicle).collect();
    for vehicle in cars {
        let entity = app.world_mut().spawn(Transform::IDENTITY).id();
        session.bind_vehicle_entity(vehicle, entity)?;
    }
    app.add_plugins(LaneFlowPlugin)
        .insert_resource(session)
        .init_resource::<Poses>()
        .add_systems(PostUpdate, sync.before(TransformSystems::Propagate));
    Ok(())
}

#[derive(Resource, Default)]
pub struct Poses {
    batch: LaneFlowCommittedPoseBatch,
    staged: Vec<(Entity, Transform)>,
    /// 这一帧没有写成的原因。
    pub error: Option<String>,
}

/// 三、每帧取出全部车的位姿，写进各自的 `Transform`。
pub fn sync(
    mut session: ResMut<LaneFlowSession>,
    mut poses: ResMut<Poses>,
    mut transforms: Query<&mut Transform>,
) {
    let result = stage(&mut session, &mut poses, &transforms);
    // 全部车都查过没有问题才写，出错时整批保持上一帧的样子。
    if result.is_ok() {
        for &(entity, place) in &poses.staged {
            if let Ok(mut transform) = transforms.get_mut(entity) {
                *transform = place;
            }
        }
    }
    let error = result.err();
    if error != poses.error {
        poses.error = error.inspect(|error| eprintln!("位姿没有写入：{error}"));
    }
}

fn stage(
    session: &mut LaneFlowSession,
    poses: &mut Poses,
    transforms: &Query<&mut Transform>,
) -> Result<(), String> {
    let Poses { batch, staged, .. } = poses;
    staged.clear();
    session
        .extract_committed_pose_batch(PLACEMENT, batch)
        .map_err(|error| format!("{error:?}"))?;
    for (&vehicle, record) in batch.vehicles().iter().zip(batch.batch().records()) {
        let entity = session.vehicle_entity(vehicle).ok_or("车辆没有绑定实体")?;
        if !transforms.contains(entity) {
            return Err(format!("{entity} 没有 Transform"));
        }
        // 位置是前保险杠的中点，切向是车头的朝向。
        let (at, ahead, up) = (
            record.pose().position(),
            record.pose().tangent(),
            record.pose().up(),
        );
        let place = Transform::from_xyz(at.x(), at.y(), at.z()).looking_to(
            Vec3::new(ahead.x(), ahead.y(), ahead.z()),
            Vec3::new(up.x(), up.y(), up.z()),
        );
        if !place.is_finite() {
            return Err(format!("{entity} 的位姿不是有限值"));
        }
        staged.push((entity, place));
    }
    Ok(())
}
