//! 启动时在进程内编译环路与停车设施，并装配已绑定路线的 Session。
//! 不写文件，不引入随机量；任一步失败都不发布部分场景。
use std::{error::Error, num::NonZeroU32, sync::Arc};

use bevy_math::Vec2;
use laneflow_bevy::LaneFlowSession;
use laneflow_compiler::{
    LaneEdgeReference, ParkingFacilityInput, ParkingFacilityReference, ParkingLaneAnchorInput,
    ParkingSpaceGeometryInput, ParkingSpaceInput,
};
use laneflow_runtime::{
    RouteHandle, RouteRegisterInput, VehicleHandle, VehicleSpawnInput, WorldConfig,
    WorldConfigInput, WorldPolicySelection,
};
use laneflow_spatial::{
    CanonicalPoseBatch, CanonicalPoseF32, FramePlacementToken, PoseInput, PoseRecordId,
    SpatialSession,
};
use laneflow_static_contract::{
    EntityKind, ParkingFacilityId, ParkingFacilityOrdinal, ParkingSpaceId, ParkingSpaceOrdinal,
};
use laneflow_static_network::SharedNetworkRevision;

use super::{
    authoring::{self, Draft, LANE_WIDTH, VEHICLE_LENGTH, debug},
    pose, ring, scene_loader,
    street::{
        Setting, Street,
        city::{Gate, Landmark},
        line,
        roads::WALK,
    },
};

const NAMESPACE: &str = "bevy/parking-lifecycle";
const TICK_MS: u64 = 16;
const MAX_CATCH_UP: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");
pub(super) const SPACE_LENGTH: f32 = 5.5;
pub(super) const SPACE_WIDTH: f32 = 2.6;
const VIRTUAL_ENTRY_M: f64 = 30.0;
const VIRTUAL_EXIT_M: f64 = 28.0;
/// 环路外侧的地面多铺这么宽，路的两边都有楼；楼不高过街，挡不住镜头。
pub(super) const MARGIN: f32 = 24.0;
const TALLEST: f32 = 8.0;
/// 车库离人行道多远、高多少，门洞到墙角多远（米）。
const SETBACK: f32 = 1.5;
const GARAGE_HEIGHT: f32 = 6.5;
const BESIDE_GATE: f32 = 6.0;
/// 环路四条边在路线上的相位。
pub(super) const OCCURRENCES_PER_LAP: u32 = 4;
const SOUTH: u32 = 0;
const EAST: u32 = 1;
const NORTH: u32 = 2;
const WEST: u32 = 3;

#[derive(Clone, Copy, Debug)]
pub(super) struct SceneConfig {
    pub laps: u32,
    pub dwell_ticks: u32,
}

impl SceneConfig {
    pub(super) const fn new() -> Self {
        Self {
            laps: 64,
            dwell_ticks: 600,
        }
    }
}

/// 脚本角色；见设计 §18.3。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Explicit,
    Virtual,
    Blocker,
    Removal,
    Through,
}

/// 车辆的停车目标与首个入口所在的路线出现记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    None,
    Space {
        space: ParkingSpaceOrdinal,
        entry_occurrence: u32,
    },
    Pool {
        facility: ParkingFacilityOrdinal,
        entry_occurrence: u32,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Cast {
    pub role: Role,
    pub vehicle: VehicleHandle,
    pub plan: Plan,
}

pub(super) struct Scene {
    pub session: LaneFlowSession,
    pub route: RouteHandle,
    pub cast: Vec<Cast>,
    pub facility: ParkingFacilityOrdinal,
    pub route_occurrences: u32,
    pub dwell_ticks: u32,
    pub garage_entry: CanonicalPoseF32,
    pub garage_exit: CanonicalPoseF32,
    pub vehicle_length: f32,
}

fn anchor(edge: &str, progress: f64) -> ParkingLaneAnchorInput<'_> {
    ParkingLaneAnchorInput {
        lane_edge: LaneEdgeReference::local(edge),
        progress_meters: progress,
    }
}

fn revision() -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let mut draft = Draft::new(NAMESPACE)?;
    let sides = ring::sides();
    for (index, side) in sides.iter().enumerate() {
        let next = &sides[(index + 1) % sides.len()];
        draft.lane(side.key, &side.line, &[next.key])?;
    }
    draft
        .module
        .add_parking_facility(ParkingFacilityInput {
            parking_facility_key: "garage",
            virtual_capacity: 2,
            virtual_entries: &[anchor("east", VIRTUAL_ENTRY_M)],
            virtual_exits: &[anchor("north", VIRTUAL_EXIT_M)],
        })
        .map_err(debug)?;
    // space-b 的入口紧邻虚拟出口：等在这里的车辆会挡住虚拟离场的插入位置。它在车库的
    // 对面，不占车库门前的坡道。
    for (key, edge, entry, exit, left) in [
        ("space-a", "south", 40.0, 55.0, 3.5),
        ("space-b", "north", 30.0, 45.0, -3.5),
    ] {
        draft
            .module
            .add_parking_space(ParkingSpaceInput {
                parking_space_key: key,
                parking_facility: Some(ParkingFacilityReference::local("garage")),
                entry: anchor(edge, entry),
                exit: anchor(edge, exit),
                geometry: ParkingSpaceGeometryInput {
                    lateral_offset_meters: left,
                    heading_offset_radians: 0.0,
                    length_meters: f64::from(SPACE_LENGTH),
                    width_meters: f64::from(SPACE_WIDTH),
                },
            })
            .map_err(debug)?;
    }
    Ok(draft.publish(None)?.revision)
}

fn stable(kind: EntityKind, key: &str) -> Result<laneflow_static_contract::StableId128, String> {
    authoring::stable(kind, NAMESPACE, key)
}

fn space(revision: &SharedNetworkRevision, key: &str) -> Result<ParkingSpaceOrdinal, String> {
    let id = ParkingSpaceId::from_untyped(stable(EntityKind::ParkingSpace, key)?);
    revision
        .identity()
        .ordinal(id)
        .ok_or("泊位不在修订内".into())
}

pub(super) fn build(config: SceneConfig) -> Result<Scene, Box<dyn Error>> {
    let revision = revision()?;
    let edge = |key| authoring::edge(&revision, NAMESPACE, key);
    let edges = [edge("south")?, edge("east")?, edge("north")?, edge("west")?];
    let space_a = space(&revision, "space-a")?;
    let space_b = space(&revision, "space-b")?;
    let facility = revision
        .identity()
        .ordinal(ParkingFacilityId::from_untyped(stable(
            EntityKind::ParkingFacility,
            "garage",
        )?))
        .ok_or("设施不在修订内")?;
    let profiles = authoring::profiles(NAMESPACE)?;
    let profile = authoring::car(&profiles, NAMESPACE)?;
    let mut world = scene_loader::install_world(
        &revision,
        profiles,
        "scenario://parking-lifecycle",
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 1,
            route_edge_occurrence_capacity: 4_096,
            route_conflict_occurrence_capacity: 4_096,
            fixed_delta_time_ms: TICK_MS,
        })?,
        WorldPolicySelection::NotRequired,
    )?;
    let route_occurrences = config.laps * OCCURRENCES_PER_LAP;
    let route_edges: Vec<_> = (0..route_occurrences)
        .map(|occurrence| edges[(occurrence % OCCURRENCES_PER_LAP) as usize])
        .collect();
    let route = world.register_route(RouteRegisterInput::new(route_edges))?;
    let script = [
        (
            Role::Explicit,
            SOUTH,
            15_000,
            Plan::Space {
                space: space_a,
                entry_occurrence: SOUTH,
            },
        ),
        (Role::Through, SOUTH, 5_000, Plan::None),
        (Role::Through, WEST, 20_000, Plan::None),
        (
            Role::Virtual,
            EAST,
            2_000,
            Plan::Pool {
                facility,
                entry_occurrence: EAST,
            },
        ),
        (
            Role::Blocker,
            NORTH,
            5_000,
            Plan::Space {
                space: space_b,
                entry_occurrence: NORTH,
            },
        ),
        (
            Role::Removal,
            SOUTH,
            70_000,
            Plan::Pool {
                facility,
                entry_occurrence: EAST,
            },
        ),
    ];
    let mut cast = Vec::with_capacity(script.len());
    for (role, occurrence, progress_mm, plan) in script {
        let vehicle = world.spawn_vehicle(
            VehicleSpawnInput::new(profile, route, occurrence, progress_mm, 0).with_open_entrance(),
        )?;
        cast.push(Cast {
            role,
            vehicle,
            plan,
        });
    }
    let mut spatial = SpatialSession::bind(Arc::clone(&revision))
        .map_err(debug)?
        .ok_or("修订没有 Spatial component")?;
    let inputs = [
        PoseInput::lane(
            PoseRecordId::new(0),
            edges[EAST as usize],
            (VIRTUAL_ENTRY_M * 1_000.0) as u32,
        ),
        PoseInput::lane(
            PoseRecordId::new(1),
            edges[NORTH as usize],
            (VIRTUAL_EXIT_M * 1_000.0) as u32,
        ),
    ];
    let mut batch = CanonicalPoseBatch::new();
    spatial
        .extract_pose_batch(FramePlacementToken::new(1), &inputs, &mut batch)
        .map_err(debug)?;
    let [garage_entry, garage_exit] = batch.records() else {
        return Err("车库出入口采样数量不符".into());
    };
    let (garage_entry, garage_exit) = (garage_entry.pose(), garage_exit.pose());
    let session = scene_loader::paired_session(world, MAX_CATCH_UP)?;
    Ok(Scene {
        session,
        route,
        cast,
        facility,
        route_occurrences,
        dwell_ticks: config.dwell_ticks,
        garage_entry,
        garage_exit,
        vehicle_length: VEHICLE_LENGTH,
    })
}

impl Scene {
    /// 街景。车库是虚拟停车的去处，路网里只有它在车道上的入口和出口；楼由示例盖在两个门洞之后。
    pub fn street(&self) -> Result<Street, String> {
        let gate = |pose, is_exit| -> Result<Gate, String> {
            let car = pose::transform_from_pose(pose)?;
            // 街区在行进方向的左侧。
            Ok(Gate {
                road: car.translation,
                into: -line::right_of(*car.forward()),
                is_exit,
            })
        };
        let gates = [
            gate(self.garage_entry, false)?,
            gate(self.garage_exit, true)?,
        ];
        let wall = |gate: &Gate| gate.road + gate.into * (LANE_WIDTH * 0.5 + WALK + SETBACK);
        let [east, north] = [0, 1].map(|index| wall(&gates[index]));
        let low = Vec2::new(north.x - BESIDE_GATE, north.z);
        let high = Vec2::new(east.x, east.z + BESIDE_GATE);
        let garage = Landmark {
            middle: (low + high) * 0.5,
            along: Vec2::X,
            half: (high - low) * 0.5,
            height: GARAGE_HEIGHT,
            gates: gates.into(),
            is_car_park: true,
        };
        let setting = Setting {
            margin: MARGIN,
            tallest: TALLEST,
            landmarks: &[garage],
            later: None,
        };
        Street::read_with(&self.session.world().revision(), LANE_WIDTH, &setting)
    }
}
