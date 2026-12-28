//! 启动时在进程内生成一片连通城区，放上沿路行驶的车辆。
//! 不写文件，随机数来自固定种子；任一步失败都不发布部分场景。
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    num::NonZeroU32,
    sync::Arc,
};

use bevy_math::Vec3;
use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::{
    PolicyPin, RouteRegisterInput, VehicleHandle, VehicleSpawnInput, WorldConfig, WorldConfigInput,
    WorldPolicySelection,
};
use laneflow_static_contract::{
    LaneEdgeOrdinal, ManeuverPathOrdinal, RightOfWayPolicySetOrdinal, VehicleProfileOrdinal,
};
use laneflow_static_network::SharedNetworkRevision;

use super::{
    district::{self, District},
    random::Random,
    scene_loader,
};

const TICK_MS: u64 = 16;
const MAX_CATCH_UP: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");
const VEHICLE_LENGTH_MM: u32 = 4_500;
/// 一条路线走多少步，够车辆在城区里开二十分钟以上。
const LEGS: usize = 64;
const ROUTES_PER_LANE: usize = 3;
/// 路线每经过一条车道边，平均不超过这么多处冲突。
const CONFLICTS_PER_EDGE: u64 = 16;
const SEED: u32 = 0x51ed_270b;

#[derive(Clone, Copy, Debug)]
pub(super) struct SceneConfig {
    pub legs: usize,
    /// 车辆上限；放得下更多时按间隔抽取，仍然散布在整个城区。
    pub vehicles: usize,
}

impl Default for SceneConfig {
    fn default() -> Self {
        Self {
            legs: LEGS,
            vehicles: usize::MAX,
        }
    }
}

pub(super) struct Scene {
    pub session: LaneFlowSession,
    pub vehicles: Vec<VehicleHandle>,
    pub lanes: Vec<Vec<Vec3>>,
    pub lane_lengths_mm: Vec<u32>,
    pub vehicle_length: f32,
    pub lane_width: f32,
}

/// 一辆车从哪条路线的哪个里程出发。
struct Placement {
    route: usize,
    progress_mm: u32,
}

pub(super) fn build(district: &District, config: SceneConfig) -> Result<Scene, Box<dyn Error>> {
    let District { revision, profiles } = district;
    let (profile, _) = (0..)
        .map(VehicleProfileOrdinal::from_raw)
        .map_while(|profile| Some((profile, profiles.get(profile)?)))
        .find(|(_, view)| view.length_mm() == VEHICLE_LENGTH_MM)
        .ok_or("配置集里没有 4.5 米的车型")?;
    let policy = revision
        .policy()
        .policy(RightOfWayPolicySetOrdinal::from_raw(0))
        .ok_or("路网没有通行权策略")?
        .id();
    let mut random = Random::new(SEED);
    let (routes, plan) = traffic(revision, config.legs, &mut random)?;
    let count = plan.len().min(config.vehicles);
    let plan: Vec<_> = (0..count)
        .map(|index| &plan[index * plan.len() / count])
        .collect();
    let edges: u64 = routes.iter().map(|route| route.len() as u64).sum();
    let mut world = scene_loader::install_world(
        revision,
        Arc::clone(profiles),
        "scenario://culling-extraction",
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: u32::try_from(plan.len())?,
            route_capacity: u32::try_from(routes.len())?,
            route_edge_occurrence_capacity: edges,
            route_conflict_occurrence_capacity: edges * CONFLICTS_PER_EDGE,
            fixed_delta_time_ms: TICK_MS,
        })?,
        WorldPolicySelection::Pinned(PolicyPin { policy }),
    )?;
    let routes: Vec<_> = routes
        .into_iter()
        .map(|edges| world.register_route(RouteRegisterInput::new(edges)))
        .collect::<Result<_, _>>()?;
    let vehicles = plan
        .iter()
        .map(|one| {
            let input = VehicleSpawnInput::new(profile, routes[one.route], 0, one.progress_mm, 0);
            world.spawn_vehicle(input.with_open_entrance())
        })
        .collect::<Result<_, _>>()?;
    Ok(Scene {
        session: scene_loader::paired_session(world, MAX_CATCH_UP)?,
        vehicles,
        lanes: lane_geometry(revision)?,
        lane_lengths_mm: revision.traffic().lane_lengths_millimetres().to_vec(),
        vehicle_length: VEHICLE_LENGTH_MM as f32 / 1_000.0,
        lane_width: district::LANE_WIDTH,
    })
}

type Traffic = (Vec<Vec<LaneEdgeOrdinal>>, Vec<Placement>);

/// 每条进口车道几条路线，车辆沿车道由前往后排。
fn traffic(
    revision: &SharedNetworkRevision,
    legs: usize,
    random: &mut Random,
) -> Result<Traffic, String> {
    let streets = Streets::read(revision)?;
    let relations = revision.traffic().relations();
    let lengths = revision.traffic().lane_lengths_millimetres();
    let mut used: BTreeMap<LaneEdgeOrdinal, u32> = BTreeMap::new();
    let (mut routes, mut plan) = (Vec::new(), Vec::new());
    for &start in streets.onward.keys() {
        let first = routes.len();
        for _ in 0..ROUTES_PER_LANE {
            let mut route = vec![start];
            for _ in 0..legs {
                let load = |path: &&Vec<LaneEdgeOrdinal>| {
                    let next = path[path.len() - 1];
                    used.get(&next).copied().unwrap_or(0) * streets.weight(next)
                };
                // 走目前用得最少的那条，车流摊到所有车道上，不挤在少数几条里。
                let choices = streets.onward[&route[route.len() - 1]].iter();
                let Some(path) = choices.min_by_key(load) else {
                    break;
                };
                route.extend_from_slice(&path[1..]);
                *used.entry(path[path.len() - 1]).or_default() += 1;
            }
            // 路线不能停在路口里面或停止线前。
            let is_held = |edge: LaneEdgeOrdinal| {
                relations.lane_edge_junction(edge).is_some()
                    || relations.stop_line_for_edge(edge).is_some()
            };
            while route.last().is_some_and(|last| is_held(*last)) {
                route.pop();
            }
            if !route.is_empty() {
                routes.push(route);
            }
        }
        let count = routes.len() - first;
        if count == 0 {
            continue;
        }
        // 间距不等，偶尔空出一段。
        let mut progress = lengths[start.index()] as f32 - random.between(2_000.0, 11_000.0);
        while progress > 6_000.0 {
            if random.next() < 0.5 {
                plan.push(Placement {
                    route: first + random.pick(count),
                    progress_mm: progress as u32,
                });
            }
            progress -= 11_000.0 + 22_000.0 * random.next() * random.next();
        }
    }
    if plan.is_empty() {
        return Err("城区里放不下车辆".into());
    }
    Ok((routes, plan))
}

/// 车辆能走的街道。
struct Streets {
    /// 每条车道边接下来怎么走：路口前是各条机动路径，路段中间是下一条车道边。
    onward: BTreeMap<LaneEdgeOrdinal, Vec<Vec<LaneEdgeOrdinal>>>,
    /// 前方路口没有信号灯的车道边。
    unsignalled: BTreeSet<LaneEdgeOrdinal>,
}

impl Streets {
    fn read(revision: &SharedNetworkRevision) -> Result<Self, String> {
        let traffic = revision.traffic();
        let relations = traffic.relations();
        let mut streets = Self {
            onward: BTreeMap::new(),
            unsignalled: BTreeSet::new(),
        };
        for raw in 0..traffic.maneuvers().maneuver_path_count() {
            let path = traffic
                .maneuvers()
                .maneuver_path(ManeuverPathOrdinal::from_raw(raw))
                .ok_or("机动路径缺失")?;
            let first = path.edges()[0];
            let mut gates = path.maneuver_gates().iter();
            let has_signal = gates.any(|gate| {
                let gate = relations.maneuver_gate(*gate);
                gate.is_some_and(|gate| gate.signal_group().is_some())
            });
            if !has_signal {
                streets.unsignalled.insert(first);
            }
            let choices = streets.onward.entry(first).or_default();
            choices.push(path.edges().to_vec());
        }
        for raw in 0..traffic.lane_lengths_millimetres().len() as u32 {
            let edge = LaneEdgeOrdinal::from_raw(raw);
            let next = traffic.successors(edge).unwrap_or_default();
            let is_inner = relations.lane_edge_junction(edge).is_some();
            if is_inner || next.is_empty() || streets.onward.contains_key(&edge) {
                continue;
            }
            if next.iter().any(|next| streets.unsignalled.contains(next)) {
                streets.unsignalled.insert(edge);
            }
            let choices = next.iter().map(|next| vec![edge, *next]).collect();
            streets.onward.insert(edge, choices);
        }
        streets.keep_circulating();
        Ok(streets)
    }

    /// 没有信号灯的路口要等空当才能通过，少安排些车。
    fn weight(&self, edge: LaneEdgeOrdinal) -> u32 {
        if self.unsignalled.contains(&edge) {
            3
        } else {
            1
        }
    }

    /// 只留下开得下去的走法：反复去掉通向尽头的，剩下的车道总能接着走。
    fn keep_circulating(&mut self) {
        loop {
            let open: BTreeSet<_> = self.onward.keys().copied().collect();
            let mut has_changed = false;
            for choices in self.onward.values_mut() {
                let before = choices.len();
                choices.retain(|path| open.contains(&path[path.len() - 1]));
                has_changed |= choices.len() != before;
            }
            self.onward.retain(|_, choices| !choices.is_empty());
            if !has_changed {
                return;
            }
        }
    }
}

fn lane_geometry(revision: &SharedNetworkRevision) -> Result<Vec<Vec<Vec3>>, String> {
    let pose = revision
        .spatial()
        .and_then(|spatial| spatial.lane_pose())
        .ok_or("缺少 Spatial centerline")?;
    (0..pose.lane_edge_count())
        .map(|raw| {
            let lane = pose
                .lane_geometry(LaneEdgeOrdinal::from_raw(raw))
                .ok_or("缺少车道几何")?;
            let points = lane.points().iter();
            Ok(points
                .map(|point| Vec3::new(point.x, point.y, point.z))
                .collect())
        })
        .collect()
}
