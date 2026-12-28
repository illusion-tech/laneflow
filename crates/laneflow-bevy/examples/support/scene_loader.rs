//! example 与无窗口 smoke 共用的宿主装载路径：检入 LFCA → 共享路网修订 →
//! `TrafficWorld` → 配对 `LaneFlowSession`。
//!
//! 只服务仓库 example；不是 `laneflow-bevy` 公开 API。

use std::{error::Error, num::NonZeroU32, sync::Arc};

use laneflow_bevy::{LaneFlowSession, LaneFlowSessionConfig};
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::{
    CommittedNetworkSource, ExecutionConfig, PublishedLfcaReference, TrafficWorld, WorldConfig,
    WorldId, WorldInstallInput, WorldPolicySelection,
};
use laneflow_spatial::SpatialSession;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};

/// 检查 LFCA 并构建保留 Spatial component 的共享路网修订。
pub fn shared_revision(lfca: &[u8]) -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let limits = SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024);
    shared_revision_within(lfca, limits)
}

/// 同上，由调用方按路网规模给出内存上限。
pub fn shared_revision_within(
    lfca: &[u8],
    limits: SharedNetworkBuildLimits,
) -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let input = check_canonical_network_input(lfca, FormatLimits::HARD)
        .map_err(|error| format!("{error:?}"))?;
    let revision = build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(SpatialBuildOption::RetainAvailable, limits),
    )
    .map_err(|error| format!("{error:?}"))?;
    Ok(revision)
}

/// 从独立 LFPS 读取本场景指定的配置集。
pub fn shared_profiles(
    bytes: &[u8],
) -> Result<std::sync::Arc<laneflow_static_network::CheckedParticipantProfileSet>, Box<dyn Error>> {
    Ok(Arc::new(
        laneflow_static_network::CheckedParticipantProfileSet::read(bytes, FormatLimits::HARD)
            .map_err(|e| format!("{e:?}"))?,
    ))
}

/// 以检入制品作为已发布来源安装单线程世界；`scenario_key` 是宿主资产键。
pub fn install_world(
    revision: &Arc<SharedNetworkRevision>,
    profiles: std::sync::Arc<laneflow_static_network::CheckedParticipantProfileSet>,
    scenario_key: &str,
    config: WorldConfig,
    policy_selection: WorldPolicySelection,
) -> Result<TrafficWorld, Box<dyn Error>> {
    let origin = revision.canonical_origin();
    let reference = PublishedLfcaReference::new(
        scenario_key,
        origin.canonical_artifact_digest(),
        origin.canonical_artifact_byte_length(),
        origin.network_revision(),
    )
    .map_err(|error| format!("{error:?}"))?;
    Ok(TrafficWorld::install(WorldInstallInput {
        profiles,
        revision: Arc::clone(revision),
        config,
        execution: ExecutionConfig::new(NonZeroU32::MIN),
        source: CommittedNetworkSource::Published { reference },
        world_id: WorldId::new(0),
        policy_selection,
    })?)
}

/// 用世界自身的共享路网修订绑定 Spatial，组成配对 Session。
pub fn paired_session(
    world: TrafficWorld,
    max_catch_up_steps: NonZeroU32,
) -> Result<LaneFlowSession, Box<dyn Error>> {
    let spatial = SpatialSession::bind(world.revision())
        .map_err(|error| format!("{error:?}"))?
        .ok_or("revision has no spatial component")?;
    Ok(LaneFlowSession::new(
        world,
        Some(spatial),
        LaneFlowSessionConfig::new(max_catch_up_steps),
    )?)
}
