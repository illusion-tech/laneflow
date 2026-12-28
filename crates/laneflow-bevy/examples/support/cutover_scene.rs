//! 启动时在进程内编译两个修订并生成双向差分，装配已绑定路线的 Session。
//! 不写文件，不引入随机量；任一步失败都不发布部分场景。
use std::{error::Error, num::NonZeroU32, sync::Arc};

use bevy_math::{Vec2, Vec3};
use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::{
    CommittedNetworkSource, PublishedLfcaReference, RouteRegisterInput, SemanticDiffOriginBinding,
    TrafficWorld, VehicleHandle, VehicleSpawnInput, WorldConfig, WorldConfigInput,
    WorldPolicySelection,
};
use laneflow_static_contract::{
    ExactByteLength, LaneEdgeOrdinal, SEMANTIC_DIFF_FORMAT_VERSION, Sha256Digest,
    VehicleProfileOrdinal,
};
use laneflow_static_network::SharedNetworkRevision;
use sha2::Digest as _;

use super::{
    authoring::{self, Draft, LANE_WIDTH, Published, VEHICLE_LENGTH, debug},
    bends, ring, scene_loader,
    street::{
        Setting, Street,
        city::{Gate, Landmark},
    },
};

const NAMESPACE: &str = "bevy/revision-cutover-example";
const TICK_MS: u64 = 16;
const MAX_CATCH_UP: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");
/// `R2` 里北边的路向外绕开多远，支路有多长（米）。
const DETOUR: f32 = 9.5;
const SPUR_LENGTH: f32 = 100.0;
/// 绕行从离街角这么远的地方开始，到这么远时已经完全让开（米）；两头相同。
const LEAVES: f32 = 26.0;
const CLEAR: f32 = 46.0;
/// 支路在北边那条路以北多远处拐出去，拐弯的半径（米）。
const SPUR_TURN: f32 = 34.0;
const SPUR_RADIUS: f32 = 20.0;
/// 路网外侧的地面多铺这么宽；楼不高过街，挡不住镜头。
pub(super) const MARGIN: f32 = 24.0;
const TALLEST: f32 = 8.0;
/// 支路最后这么长的一段在园区的门里（米），车开进去才消失。
const INSIDE: f32 = 7.0;
const LAPS: u32 = 64;
const RING: [&str; 4] = ["south", "east", "north", "west"];
/// 支路车的起点离开分叉处：车尾也过了与 `north` 重叠的一段，不会与刚驶上那里的车相撞。
pub(super) const SPUR_START_MM: u32 = 20_000;
/// 4 辆环路车的 (路线出现记录, 进度)，互相隔开足够跟驰距离。
const RING_CARS: [(u32, u32); 4] = [(0, 20_000), (1, 10_000), (2, 50_000), (3, 5_000)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevisionName {
    R1,
    R2,
}

impl RevisionName {
    pub(super) const fn other(self) -> Self {
        match self {
            Self::R1 => Self::R2,
            Self::R2 => Self::R1,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::R1 => "R1",
            Self::R2 => "R2",
        }
    }
}

struct EdgeSpec {
    key: &'static str,
    successors: &'static [&'static str],
    line: Vec<Vec2>,
}

/// `R1`：一圈环路。
fn r1_edges() -> Vec<EdgeSpec> {
    ring::sides()
        .into_iter()
        .zip([&["east"], &["north"], &["west"], &["south"]])
        .map(|(side, successors)| EdgeSpec {
            key: side.key,
            successors,
            line: side.line,
        })
        .collect()
}

/// `R2`：北边的路向外绕开一段，因而变长；东北角多出一条支路，先向北，再向东拐进园区。
fn r2_edges() -> Vec<EdgeSpec> {
    let Vec2 { x: east, y: north } = ring::north_east();
    let mut edges = r1_edges();
    edges[1].successors = &["north", "spur"];
    let corner = Vec2::new(east, north);
    let start = corner + Vec2::Y * ring::CORNER;
    let bypass = [
        (east - LEAVES, north),
        (east - CLEAR, north - DETOUR),
        (CLEAR, north - DETOUR),
        (LEAVES, north),
        (ring::CORNER, north),
    ];
    let bypass = bypass.map(Vec2::from);
    let corners: Vec<_> = [start, corner].into_iter().chain(bypass).collect();
    edges[2].line = bends::rounded(&corners, ring::CORNER);
    let turn = Vec2::new(east, north - SPUR_TURN);
    let spur = [start, turn, turn + Vec2::X * SPUR_LENGTH];
    edges.push(EdgeSpec {
        key: "spur",
        successors: &[],
        line: bends::stretch(bends::rounded(&spur, SPUR_RADIUS), SPUR_LENGTH),
    });
    edges
}

/// 切换到本修订所需的全部制品。
pub(super) struct Target {
    pub name: RevisionName,
    pub root: Arc<SharedNetworkRevision>,
    pub diff: Arc<[u8]>,
    pub binding: SemanticDiffOriginBinding,
}

impl Target {
    /// `diff` 是从另一个修订换到本修订的差分。
    fn new(name: RevisionName, root: Arc<SharedNetworkRevision>, diff: Vec<u8>) -> Self {
        let binding = SemanticDiffOriginBinding::new(
            SEMANTIC_DIFF_FORMAT_VERSION,
            Sha256Digest::from_bytes(sha2::Sha256::digest(&diff).into()),
            ExactByteLength::new(diff.len() as u64),
        );
        Self {
            name,
            root,
            diff: diff.into(),
            binding,
        }
    }

    pub(super) fn source(&self) -> Result<CommittedNetworkSource, String> {
        source_of(&self.root, self.name)
    }
}

pub(super) struct Scene {
    pub session: LaneFlowSession,
    pub r1: Target,
    pub r2: Target,
    pub ring: Vec<VehicleHandle>,
    pub vehicle_length: f32,
}

impl Scene {
    /// `R1` 的街景。地面和楼给 `R2` 的路留出地方；园区一直在，只是还没有路通过去。
    pub fn street(&self) -> Result<Street, String> {
        let line = r2_edges().pop().ok_or("没有支路")?.line;
        let [.., before, end] = line[..] else {
            return Err("支路没有中心线".into());
        };
        let into = (end - before).normalize();
        let half = Vec2::new(8.0, 11.0);
        let hall = Landmark {
            middle: end + into * (half.x - INSIDE),
            along: into,
            half,
            height: 7.0,
            gates: vec![Gate {
                road: Vec3::new(end.x, 0.0, end.y),
                into: Vec3::new(into.x, 0.0, into.y),
                is_exit: false,
            }],
            is_car_park: false,
        };
        // 园区里的另一栋，在门楼南边，与它平齐。
        let wing = Landmark {
            middle: hall.middle + Vec2::new(-6.0, half.y + 14.0),
            half: Vec2::new(14.0, 9.0),
            gates: Vec::new(),
            ..hall.clone()
        };
        let setting = Setting {
            margin: MARGIN,
            tallest: TALLEST,
            landmarks: &[hall, wing],
            later: Some(&self.r2.root),
        };
        Street::read_with(&self.r1.root, LANE_WIDTH, &setting)
    }
}

fn publish(edges: &[EdgeSpec], base: Option<&[u8]>) -> Result<Published, Box<dyn Error>> {
    let mut draft = Draft::new(NAMESPACE)?;
    for edge in edges {
        draft.lane(edge.key, &edge.line, edge.successors)?;
    }
    draft.publish(base)
}

fn scenario_key(name: RevisionName) -> &'static str {
    match name {
        RevisionName::R1 => "scenario://revision-cutover/r1",
        RevisionName::R2 => "scenario://revision-cutover/r2",
    }
}

fn source_of(
    root: &SharedNetworkRevision,
    name: RevisionName,
) -> Result<CommittedNetworkSource, String> {
    let origin = root.canonical_origin();
    let reference = PublishedLfcaReference::new(
        scenario_key(name),
        origin.canonical_artifact_digest(),
        origin.canonical_artifact_byte_length(),
        origin.network_revision(),
    )
    .map_err(debug)?;
    Ok(CommittedNetworkSource::Published { reference })
}

pub(super) fn edge(revision: &SharedNetworkRevision, key: &str) -> Result<LaneEdgeOrdinal, String> {
    authoring::edge(revision, NAMESPACE, key)
}

/// 车型属于世界，不属于路网，换修订时不变。
pub(super) fn profile(world: &TrafficWorld) -> Result<VehicleProfileOrdinal, String> {
    authoring::car(world.profiles().profile_set(), NAMESPACE)
}

pub(super) fn build() -> Result<Scene, Box<dyn Error>> {
    let r1 = publish(&r1_edges(), None)?;
    let r2 = publish(&r2_edges(), Some(&r1.artifact))?;
    let r1_back = publish(&r1_edges(), Some(&r2.artifact))?;
    // 回切差分的基线是 R2，产物内容必须仍是 R1，才能共用同一个根对象。
    if r1.artifact != r1_back.artifact {
        return Err("回切制品与 R1 内容不一致".into());
    }
    let mut world = scene_loader::install_world(
        &r1.revision,
        authoring::profiles(NAMESPACE)?,
        scenario_key(RevisionName::R1),
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 2,
            route_edge_occurrence_capacity: 4_096,
            route_conflict_occurrence_capacity: 4_096,
            fixed_delta_time_ms: TICK_MS,
        })?,
        WorldPolicySelection::NotRequired,
    )?;
    let ring = RING
        .map(|key| edge(&r1.revision, key))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let route_edges: Vec<_> = (0..LAPS as usize * ring.len())
        .map(|occurrence| ring[occurrence % ring.len()])
        .collect();
    let route = world.register_route(RouteRegisterInput::new(route_edges))?;
    let car = profile(&world)?;
    let mut cars = Vec::with_capacity(RING_CARS.len());
    for (occurrence, progress_mm) in RING_CARS {
        cars.push(world.spawn_vehicle(
            VehicleSpawnInput::new(car, route, occurrence, progress_mm, 0).with_open_entrance(),
        )?);
    }
    let session = scene_loader::paired_session(world, MAX_CATCH_UP)?;
    Ok(Scene {
        session,
        r1: Target::new(RevisionName::R1, r1.revision, r1_back.diff),
        r2: Target::new(RevisionName::R2, r2.revision, r2.diff),
        ring: cars,
        vehicle_length: VEHICLE_LENGTH,
    })
}
