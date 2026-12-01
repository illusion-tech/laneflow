#![deny(missing_docs)]
#![doc = include_str!("../README.md")]

mod attestation;
mod attestation_compare;
#[cfg(any(test, feature = "attestation-fixtures"))]
#[doc(hidden)]
pub mod attestation_fixtures;
mod builder;
mod conflict;
mod error;
mod identity;
mod numeric;
mod origin;
mod policy;
mod policy_build;
mod relations;
mod relations_build;
mod route_steps;
mod spatial;
mod station;
pub use station::vehicle;
pub use station::{
    BoundaryExtent, BoundaryOwner, BoundaryPayload, FacilityBandBounds, LaneFootprint,
    RoadSurfaceSpan, SharedStationMapping, StationAddress, StationCandidates, StationDomain,
    StationObservation, StationQuery,
};
mod traffic;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod attestation_tests;

#[cfg(test)]
mod page_injection_tests;

use std::sync::Arc;

pub use attestation::{
    AttestationCause, AttestationEvent, AttestationOutcome, AttestationReport, AttestationStage,
    AttestationTelemetry, AttestationVerdict, Disposition, MismatchEvidence, MismatchSite,
    OperationFailure, OperationFailureKind, OriginField, RecompileFailure, RecompileSource,
    RootAttestationExpectation, RootComponent, SourceAuditNote, SourceFailureDetail,
    TelemetryDeliveryError, TraceStep, attest_recompiled_shared_network_revision,
    attest_shared_network_revision,
};
pub use builder::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    build_shared_network_revision,
};
pub use conflict::{
    ConflictPassage, ConflictPathAnchor, ConflictZoneView, ParticipantStreamView,
    SharedConflictNetwork,
};
pub use error::{BuildError, BuildErrorClass, BuildStructure, PolicyBuildViolation};
pub use identity::{SharedIdentityIndex, StableIdOrder};
// 认证公共签名的参数类型（reader 限额与受检字节来源抽象）随认证 API 重导出，
// 使只依赖本 crate 的调用方获得一致的类型来源；类型本体与语义仍属
// `laneflow-format`，此处不建立新的类型边界。
pub use laneflow_format::{BoundedReReadableObjectSource, FormatLimits};
pub use origin::{
    CanonicalNetworkOrigin, PARTITION_PLANNING_HINTS_DERIVATION_VERSION, StaticContractVersions,
};
pub use policy::{
    PolicyEvidence, PolicyGapProfile, PolicyRuleAttribution, PolicyView, ResolvedGatePolicy,
    ResolvedStreamPolicy, SharedPolicyNetwork, YieldTargetCell,
};
pub use relations::{
    AccessCell, AccessRuleView, AccessTarget, BoundedDistance, CorridorElement, FacilityKind,
    ManeuverGateView, ParkingFacilityView, ParkingLaneAnchor, ParkingSpaceView,
    ParticipantClassView, SharedRelationClosure, SignalControllerView, SignalGroupView,
    SignalPhaseView, StopLineView, VehicleProfileView, WaitingZoneView,
};
pub use route_steps::{RouteStep, RouteStepError};
pub use spatial::{
    CanonicalPoint, CanonicalPointXZ, ConflictZoneRegionView, FacilityGeometryView,
    LaneGeometryView, LanePoseNetwork, PoseSource, SegmentGeometry, SharedSpatialNetwork,
};
pub use traffic::{
    EntityCounts, ManeuverPathView, ManeuverTransitionCandidate, PartitionPlanningHints, RangeU32,
    SharedManeuverNetwork, SharedTrafficNetwork,
};

/// 一个不可变、同修订绑定的共享路网修订。
///
/// component 由根直接拥有且不实现 `Clone`；调用方只应克隆外层 `Arc`。
pub struct SharedNetworkRevision {
    origin: CanonicalNetworkOrigin,
    traffic: SharedTrafficNetwork,
    identity: SharedIdentityIndex,
    planning_hints: PartitionPlanningHints,
    conflict: SharedConflictNetwork,
    policy: SharedPolicyNetwork,
    station: SharedStationMapping,
    spatial: Option<SharedSpatialNetwork>,
}

impl SharedNetworkRevision {
    /// 返回本修订绑定的 NetworkRevisionId。
    #[must_use]
    pub const fn network_revision(&self) -> laneflow_static_contract::NetworkRevisionId {
        self.origin.network_revision()
    }

    /// 返回规范路网来源绑定。
    #[must_use]
    pub const fn canonical_origin(&self) -> &CanonicalNetworkOrigin {
        &self.origin
    }

    /// 返回 Traffic component。
    #[must_use]
    pub const fn traffic(&self) -> &SharedTrafficNetwork {
        &self.traffic
    }

    /// 返回稳定身份索引。
    #[must_use]
    pub const fn identity(&self) -> &SharedIdentityIndex {
        &self.identity
    }

    /// 返回分区规划提示。
    #[must_use]
    pub const fn planning_hints(&self) -> &PartitionPlanningHints {
        &self.planning_hints
    }

    /// 返回 Conflict component。
    #[must_use]
    pub const fn conflict(&self) -> &SharedConflictNetwork {
        &self.conflict
    }

    /// 返回 Policy component。
    #[must_use]
    pub const fn policy(&self) -> &SharedPolicyNetwork {
        &self.policy
    }

    /// 返回本修订的共享里程查询，与表现几何的保留选项无关。
    #[must_use]
    pub const fn station_mapping(&self) -> &SharedStationMapping {
        &self.station
    }

    /// 返回可选的 Spatial component。
    #[must_use]
    pub const fn spatial(&self) -> Option<&SharedSpatialNetwork> {
        self.spatial.as_ref()
    }

    /// 返回共享路网修订及全部 component 的保留内存逻辑字节总数。
    #[must_use]
    pub fn retained_logical_bytes(&self) -> u64 {
        u64::try_from(core::mem::size_of::<Self>()).expect("root type size fits u64")
            + self.station.retained_logical_bytes()
            + self.traffic.retained_logical_bytes()
            + self.identity.retained_logical_bytes()
            + self.planning_hints.retained_logical_bytes()
            + self.conflict.retained_logical_bytes()
            + self.policy.retained_logical_bytes()
            + self
                .spatial
                .as_ref()
                .map_or(0, SharedSpatialNetwork::retained_logical_bytes)
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedNetworkRevision>();
    assert_send_sync::<Arc<SharedNetworkRevision>>();
};
