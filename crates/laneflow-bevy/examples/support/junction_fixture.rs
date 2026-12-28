//! 路口观测测试用的世界：编译器测试夹具里的一个路口，带待行区，一条路线，两辆车。
use std::{error::Error, num::NonZeroU32};

use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::{
    PolicyPin, RouteRegisterInput, TrafficWorld, VehicleSpawnInput, WorldConfig, WorldConfigInput,
    WorldPolicySelection,
};
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, RightOfWayPolicySetId, VehicleProfileOrdinal,
};

#[path = "scene_loader.rs"]
mod scene_loader;

const FULL_SPATIAL: &[u8] = include_bytes!(
    "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
);

const MAX_CATCH_UP_STEPS: NonZeroU32 = NonZeroU32::new(8).expect("non-zero");

/// 安装 fixture 修订、注册沿机动路径的路线并生成两辆车的世界。
pub fn world() -> Result<TrafficWorld, Box<dyn Error>> {
    let revision = scene_loader::shared_revision(FULL_SPATIAL)?;
    let profiles = scene_loader::shared_profiles(include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfps"
    ))?;
    // 宿主选择 fixture 明确声明的策略身份，不按修订内策略顺序或缺省值选取。
    let policy = RightOfWayPolicySetId::from_untyped(
        laneflow_compiler::derive_canonical_stable_id_v1(
            EntityKind::RightOfWayPolicySet,
            "runtime-fixture-policy",
            "fixture-policy",
        )
        .map_err(|error| format!("{error:?}"))?,
    );
    let mut world = scene_loader::install_world(
        &revision,
        profiles.clone(),
        "scenario://junction-observation",
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })?,
        WorldPolicySelection::Pinned(PolicyPin { policy }),
    )?;
    let edge_for_length = |world: &TrafficWorld, length: u32| {
        let index = world
            .traffic()
            .lane_lengths_millimetres()
            .iter()
            .position(|actual| *actual == length)
            .expect("fixture lane length");
        LaneEdgeOrdinal::try_from_usize(index).expect("fixture lane ordinal")
    };
    let route = world.register_route(RouteRegisterInput::new(vec![
        edge_for_length(&world, 10_000),
        edge_for_length(&world, 8_000),
        edge_for_length(&world, 12_000),
    ]))?;
    let profile = profiles
        .get(VehicleProfileOrdinal::from_raw(0))
        .ok_or("missing profile")?;
    world.spawn_vehicle(
        VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            route,
            0,
            1_000 + profile.length_mm() + profile.min_gap_mm() + 2_000,
            0,
        )
        .with_open_entrance(),
    )?;
    world.spawn_vehicle(
        VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 1_000, 0)
            .with_open_entrance(),
    )?;
    Ok(world)
}

pub fn session() -> Result<LaneFlowSession, Box<dyn Error>> {
    scene_loader::paired_session(world()?, MAX_CATCH_UP_STEPS)
}
