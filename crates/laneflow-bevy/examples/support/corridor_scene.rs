//! GUI 与 headless 共用的两阶段人口启动，以及走廊的街景；不拥有交通规则。
use std::{collections::BTreeSet, error::Error, num::NonZeroU32, sync::Arc};

use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::WorldConfig;
use laneflow_scenario::signalized_corridor::{
    BoundCorridorCatalog, CorridorCatalog, CorridorPopulationConfig, CorridorPopulationController,
    CorridorPopulationPrepare, PASSENGER_CAR_PROFILE_KEY, bind,
};
use laneflow_static_contract::{LaneEdgeOrdinal, SignalGroupOrdinal, VehicleProfileOrdinal};
use laneflow_static_network::SharedNetworkRevision;

use super::street::Street;

#[path = "scene_loader.rs"]
mod scene_loader;

pub(super) const TICK_MS: u64 = 16;
pub(super) const MAX_CATCH_UP: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");
pub(super) const LFCA: &[u8] =
    include_bytes!("../../../../examples/data/v0.2-signalized-corridor.lfca");
pub(super) const CATALOG: &str =
    include_str!("../../../../examples/data/v0.2-signalized-corridor.catalog.toml");
const AUTHORING: &str = include_str!("../../../../examples/config/v0.10-signalized-corridor.toml");

pub(super) struct Scene {
    pub session: LaneFlowSession,
    pub controller: CorridorPopulationController,
    pub config: CorridorPopulationConfig,
    pub vehicle_length: f32,
}

pub(super) fn build(config: CorridorPopulationConfig) -> Result<Scene, Box<dyn Error>> {
    let catalog = toml::from_str(CATALOG)?;
    build_catalog(config, &catalog)
}

pub(super) fn build_catalog(
    config: CorridorPopulationConfig,
    catalog: &CorridorCatalog,
) -> Result<Scene, Box<dyn Error>> {
    let revision = scene_loader::shared_revision(LFCA)?;
    let profiles = scene_loader::shared_profiles(include_bytes!(
        "../../../../examples/data/v0.2-signalized-corridor.lfps"
    ))?;
    let bound = bind(catalog, &revision, &profiles)?;
    let profile = *bound
        .profiles
        .get(PASSENGER_CAR_PROFILE_KEY)
        .ok_or("缺少乘用车 profile")?;
    let route_capacity = u32::try_from(bound.routes.len())?;
    build_bound(
        config,
        revision,
        profiles.clone(),
        bound,
        profile,
        WorldConfig::try_new(laneflow_runtime::WorldConfigInput {
            vehicle_capacity: u32::try_from(config.target_vehicle_count())?,
            route_capacity,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: TICK_MS,
        })?,
    )
}

fn build_bound(
    config: CorridorPopulationConfig,
    revision: Arc<SharedNetworkRevision>,
    profiles: std::sync::Arc<laneflow_static_network::CheckedParticipantProfileSet>,
    bound: BoundCorridorCatalog,
    profile: VehicleProfileOrdinal,
    world_config: WorldConfig,
) -> Result<Scene, Box<dyn Error>> {
    let policy = bound.policy_selection;
    let vehicle_length =
        profiles.get(profile).ok_or("配置集中缺少车型")?.length_mm() as f32 / 1_000.0;
    let mut prepared =
        CorridorPopulationPrepare::prepare(config, bound, &revision, &profiles, profile)?;
    let mut runtime = scene_loader::install_world(
        &revision,
        profiles.clone(),
        "scenario://corridor-traffic",
        world_config,
        policy,
    )?;
    // 任一失败直接丢弃未发布实例；包括 admission 回滚不完整，不拿残余世界重试。
    let (vehicles, routes) = prepared.spawn_initial_vehicles(&mut runtime)?;
    let controller = prepared.bind(&mut runtime, &vehicles, &routes)?;
    let session = scene_loader::paired_session(runtime, MAX_CATCH_UP)?;
    Ok(Scene {
        session,
        controller,
        config,
        vehicle_length,
    })
}

pub(super) fn common_group(
    groups: impl IntoIterator<Item = Option<SignalGroupOrdinal>>,
) -> Result<SignalGroupOrdinal, &'static str> {
    let mut groups = groups.into_iter();
    let first = groups.next().flatten().ok_or("停止线缺少信号组")?;
    if groups.any(|group| group != Some(first)) {
        return Err("共享停止线的信号组缺失或有歧义");
    }
    Ok(first)
}

/// 每条停止线所在的车道与它的信号组。
pub(super) fn stop_signals(
    revision: &SharedNetworkRevision,
) -> Result<BTreeSet<(usize, u32)>, Box<dyn Error>> {
    let relations = revision.traffic().relations();
    let mut signals = BTreeSet::new();
    for edge in (0..revision.traffic().lane_edge_count()).map(LaneEdgeOrdinal::from_raw) {
        let Some(stop) = relations.stop_line_for_edge(edge) else {
            continue;
        };
        let gates = relations.stop_line(stop).ok_or("缺失停止线")?.gates();
        let group = common_group(gates.iter().map(|&gate| relations.gate_signal_group(gate)))?;
        if relations.signal_group(group).is_none() {
            return Err("缺失信号组".into());
        }
        signals.insert((edge.index(), group.raw()));
    }
    Ok(signals)
}

/// 整条走廊的街景。每条停止线必须恰好对应一个灯头，否则启动失败。
pub(super) fn street(revision: &SharedNetworkRevision) -> Result<Street, Box<dyn Error>> {
    let authoring: toml::Value = toml::from_str(AUTHORING)?;
    let lane_width = authoring["geometry"]["lane_width_meters"]
        .as_float()
        .ok_or("缺少展示车道宽度")? as f32;
    if !lane_width.is_finite() || lane_width <= 0.0 {
        return Err("无效展示车道宽度".into());
    }
    let street = Street::read(revision, lane_width)?;
    let heads = &street.signals.heads;
    let shown: BTreeSet<_> = heads
        .iter()
        .flat_map(|head| head.stops.iter().map(|&lane| (lane, head.group)))
        .collect();
    if shown.len() != heads.len() || shown.is_empty() || shown != stop_signals(revision)? {
        return Err("灯头与停止线的信号组不是一一对应".into());
    }
    Ok(street)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c02_profile_and_partial_admission_fail_without_publishing_a_session() {
        let revision = scene_loader::shared_revision(LFCA).unwrap();
        let profiles = scene_loader::shared_profiles(include_bytes!(
            "../../../../examples/data/v0.2-signalized-corridor.lfps"
        ))
        .unwrap();
        let catalog = toml::from_str(CATALOG).unwrap();
        let bound = bind(&catalog, &revision, &profiles).unwrap();
        let profile = bound.profiles[PASSENGER_CAR_PROFILE_KEY];
        let config = CorridorPopulationConfig::default();
        let bad_profile = build_bound(
            config,
            Arc::clone(&revision),
            profiles.clone(),
            bound.clone(),
            VehicleProfileOrdinal::from_raw(u32::MAX),
            WorldConfig::try_new(laneflow_runtime::WorldConfigInput {
                vehicle_capacity: 100,
                route_capacity: 28,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: TICK_MS,
            })
            .expect("有效的交通配置"),
        )
        .err()
        .unwrap();
        assert!(bad_profile.to_string() == "配置集中缺少车型");
        let rejected = build_bound(
            config,
            revision,
            profiles.clone(),
            bound,
            profile,
            WorldConfig::try_new(laneflow_runtime::WorldConfigInput {
                vehicle_capacity: 1,
                route_capacity: 28,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: TICK_MS,
            })
            .expect("有效的交通配置"),
        )
        .err()
        .unwrap();
        assert!(matches!(rejected.downcast_ref::<laneflow_scenario::signalized_corridor::CorridorPopulationError>(),
            Some(laneflow_scenario::signalized_corridor::CorridorPopulationError::InitialSpawnRejected { .. })),
            "original admission error: {rejected:?}");
    }
}
