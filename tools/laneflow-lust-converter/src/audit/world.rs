use crate::{CheckFault, Result};
use laneflow_runtime::{
    ClearanceSpeedCurve, ClearanceSpeedPoint, CommittedNetworkSource, ExecutionConfig,
    HandoffDrivingConfig, InstallError, PublishedLfcaReference, TrafficWorld, WorldConfig,
    WorldConfigInput, WorldId, WorldInstallInput, WorldPolicySelection,
};
use laneflow_static_contract::MAX_SPEED_MM_S;
use laneflow_static_network::SharedNetworkRevision;
use std::{num::NonZeroU32, sync::Arc};

/// 与车辆执行对照使用相同的横移驾驶能力。逐车登记只使用一个路线槽，不进行车辆步进。
pub(crate) fn install(
    revision: &Arc<SharedNetworkRevision>,
    profiles: Arc<laneflow_static_network::CheckedParticipantProfileSet>,
    policy_selection: WorldPolicySelection,
    config: WorldConfigInput,
) -> Result<TrafficWorld> {
    let error = |message| CheckFault::AuditWorldRejected.because(message);
    let driving = HandoffDrivingConfig {
        curve: ClearanceSpeedCurve::try_new(vec![
            ClearanceSpeedPoint {
                clearance_mm: 0,
                speed_mm_s: 1_000,
            },
            ClearanceSpeedPoint {
                clearance_mm: 100,
                speed_mm_s: MAX_SPEED_MM_S,
            },
        ])
        .expect("valid audit clearance curve"),
        max_span_mm: NonZeroU32::new(3_000).unwrap(),
        travel_tolerance_mm: NonZeroU32::new(5).unwrap(),
    };
    let config = WorldConfig::try_new(config)
        .map_err(|e| error(e.to_string()))?
        .with_handoff_driving(driving);
    let origin = revision.canonical_origin();
    let reference = PublishedLfcaReference::new(
        "local:lust-route-audit",
        origin.canonical_artifact_digest(),
        origin.canonical_artifact_byte_length(),
        revision.network_revision(),
    )
    .map_err(|e| error(format!("LFCA reference: {e:?}")))?;
    TrafficWorld::install(WorldInstallInput {
        profiles,
        revision: Arc::clone(revision),
        config,
        execution: ExecutionConfig::new(NonZeroU32::MIN),
        source: CommittedNetworkSource::Published { reference },
        world_id: WorldId::new(1),
        policy_selection,
    })
    .map_err(|e| {
        let fault = match e {
            InstallError::PolicyRequired => CheckFault::AuditPolicyMissing,
            _ => CheckFault::AuditWorldRejected,
        };
        fault.because(format!("install: {e:?}"))
    })
}
