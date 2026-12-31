//! 四辆车的宿主：绑定实体、按批提交位姿、逐拍诊断选中的车，走完后从头再来。
//! 窗口程序与无窗口测试安装同一份系统。
use bevy_app::{App, PostUpdate};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    error::Result,
    resource::Resource,
    schedule::{IntoScheduleConfigs, SystemSet},
    system::{Local, Query, Res, ResMut, RunSystemOnce},
};
use bevy_transform::{TransformSystems, components::Transform};
use laneflow_bevy::{
    LaneFlowCommittedPoseBatch, LaneFlowFixed, LaneFlowFixedSet, LaneFlowPlugin, LaneFlowSession,
};
use laneflow_runtime::VehicleStatus;
use laneflow_spatial::FramePlacementToken;

use super::{
    junction_debug_scene::{self as scene, JunctionDebugScene, SpawnedVehicle, VehicleRole},
    junction_diagnosis::{Diagnosis, Selection, diagnose},
    pose::transform_from_pose,
};

/// 走完后停留这么多拍再重来。
const PAUSE_TICKS: u64 = 125;

/// 与车辆一一对应的实体；重来时换车不换实体。
#[derive(Resource)]
pub struct Fleet {
    pub entities: Vec<Entity>,
    pub vehicles: Box<[SpawnedVehicle]>,
    pub vehicle_length: f32,
}

/// 车辆实体当前有没有已提交位姿。走完全程的车没有，不再画出来。
#[derive(Component, Debug, Eq, PartialEq)]
pub struct OnRoad(pub bool);

#[derive(Resource, Default)]
pub struct Overlay {
    pub is_on: bool,
    pub selection: Selection,
    /// 最近一拍的诊断；关闭时为空。
    pub diagnosis: Option<Diagnosis>,
}

impl Overlay {
    /// 按最近一拍的决定重新诊断。打开、换车或从头再来时立即调用，不必等下一拍；还没有走过
    /// 一拍时只有状态与路径，没有决定。
    pub fn refresh(&mut self, session: &LaneFlowSession) {
        self.diagnosis = None;
        if self.is_on {
            self.selection.follow(session);
            let vehicle = self.selection.vehicle();
            self.diagnosis = vehicle.and_then(|vehicle| diagnose(session, vehicle));
        }
    }
}

/// 位姿已写入车辆实体。
#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub struct Present;

pub fn install(app: &mut App, scene: JunctionDebugScene, has_overlay: bool) -> Result<(), String> {
    let vehicles = scene.spawned.iter();
    let entities = vehicles
        .map(|_| {
            let vehicle = (Transform::IDENTITY, OnRoad(false));
            app.world_mut().spawn(vehicle).id()
        })
        .collect();
    let mut fleet = Fleet {
        entities,
        vehicles: Box::default(),
        vehicle_length: scene.vehicle_length,
    };
    let session = fleet.board(scene)?;
    let mut overlay = Overlay {
        is_on: has_overlay,
        ..Default::default()
    };
    overlay.refresh(&session);
    app.add_plugins(LaneFlowPlugin)
        .insert_resource(session)
        .insert_resource(fleet)
        .insert_resource(overlay)
        .add_systems(LaneFlowFixed, observe.in_set(LaneFlowFixedSet::Observe))
        .add_systems(
            PostUpdate,
            // 从头再来排在写位姿之前，同一帧的车、标记和文字都取自新的世界。
            (start_over, present.in_set(Present))
                .chain()
                .before(TransformSystems::Propagate),
        );
    // 第一帧之前就把车放到位，镜头才有车可对。
    let world = app.world_mut();
    let placed = world.run_system_once(present);
    placed.map_err(|error| format!("启动位姿：{error}"))
}

impl Fleet {
    /// 把新世界里的车辆绑定到同一批实体。
    fn board(&mut self, scene: JunctionDebugScene) -> Result<LaneFlowSession, String> {
        let JunctionDebugScene {
            mut session,
            spawned,
            ..
        } = scene;
        for (spawned, &entity) in spawned.iter().zip(&self.entities) {
            session
                .bind_vehicle_entity(spawned.vehicle, entity)
                .map_err(|error| format!("{error:?}"))?;
        }
        self.vehicles = spawned;
        Ok(session)
    }
}

/// 决定只在本拍有效，补拍时逐拍读取，不只看最后一拍。
pub fn observe(session: Res<LaneFlowSession>, mut overlay: ResMut<Overlay>) {
    overlay.refresh(&session);
}

fn present(
    mut session: ResMut<LaneFlowSession>,
    fleet: Res<Fleet>,
    mut poses: Local<LaneFlowCommittedPoseBatch>,
    mut vehicles: Query<(&mut Transform, &mut OnRoad)>,
) -> Result {
    if let Some(error) = session.last_error() {
        return Err(format!("步进失败：{error:?}").into());
    }
    session.extract_committed_pose_batch(FramePlacementToken::new(1), &mut poses)?;
    // 先换算完整批，再写入；任何一条不合法都不留下半批。
    let mut targets = vec![None; fleet.entities.len()];
    for (&vehicle, record) in poses.vehicles().iter().zip(poses.batch().records()) {
        let slot = fleet.vehicles.iter().position(|one| one.vehicle == vehicle);
        targets[slot.ok_or("位姿缺少绑定")?] = Some(transform_from_pose(record.pose())?);
    }
    for (&entity, target) in fleet.entities.iter().zip(targets) {
        let (mut transform, mut on_road) = vehicles.get_mut(entity)?;
        on_road.0 = target.is_some();
        if let Some(target) = target {
            *transform = target;
        }
    }
    Ok(())
}

fn start_over(
    mut session: ResMut<LaneFlowSession>,
    mut fleet: ResMut<Fleet>,
    mut overlay: ResMut<Overlay>,
    mut finished_at: Local<Option<u64>>,
) -> Result {
    // 只剩绕圈的那辆时，路口里已经没有可看的。
    let is_done = fleet.vehicles.iter().all(|spawned| {
        let state = session.world().vehicle(spawned.vehicle);
        spawned.role == VehicleRole::Circuit
            || state.is_none_or(|state| state.status() == VehicleStatus::Completed)
    });
    if !is_done {
        return Ok(());
    }
    let tick = session.world().tick_index();
    if tick < *finished_at.get_or_insert(tick) + PAUSE_TICKS {
        return Ok(());
    }
    *finished_at = None;
    let scene = scene::build().map_err(|error| error.to_string())?;
    *session = fleet.board(scene)?;
    overlay.selection = Selection::default();
    overlay.refresh(&session);
    Ok(())
}
