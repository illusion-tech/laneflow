#![deny(missing_docs)]
#![doc = include_str!("../README.md")]

#[cfg(test)]
extern crate self as laneflow_runtime;
#[cfg(test)]
mod test_policy;

mod admin;
mod facade;
mod kernel;

pub use admin::cutover::{
    CUTOVER_DESCRIPTOR_FORMAT_VERSION, CutoverDescriptorError, CutoverError, CutoverEvent,
    CutoverEventBatch, CutoverPreflightLimits, LfcaOriginBinding, MigrationPolicyKind,
    NetworkRevisionCutoverDescriptor, SemanticDiffOriginBinding, WorldBinding,
};
pub use admin::cutover_transaction::{
    CutoverCommit, CutoverTransaction, CutoverTransactionLimits, DEFAULT_MAX_CATCH_UP_LAG_TICKS,
    DEFAULT_MAX_RECORDS_PER_PUMP, PumpOutcome,
};
pub use admin::migration_journal::{DEFAULT_MIGRATION_DELTA_JOURNAL_BYTES, MigrationJournalStats};
pub use admin::profile_audit::ProfileAuditError;
pub use admin::root_attestation::{
    attest_editable_shared_network_revision, attest_published_shared_network_revision,
};
pub use admin::snapshot::{
    CapturedManeuverTraversal, CapturedManeuverTraversalPhase, CapturedParkingBinding,
    CapturedParkingTarget, CapturedRoute, CapturedSnapshot, CapturedVehicle,
    CapturedVirtualParkingEntry, CapturedWaitingMembership, CapturedWaitingZoneState,
    RUNTIME_STATE_VERSION, SNAPSHOT_FORMAT_VERSION, SnapshotCaptureError, encode_lfrs,
};
pub use admin::snapshot_digest::{
    RUNTIME_STATE_DIGEST_DOMAIN, RUNTIME_STATE_DIGEST_VERSION, SnapshotDigestError,
    SnapshotDigestLimits, StateDigest, StateInvariantViolation, deterministic_state_digest,
};
pub use admin::snapshot_restore::{
    RestoredSnapshot, SnapshotLimitDimension, SnapshotRestoreError, SnapshotRestoreLimits,
    restore_lfrs,
};
pub use facade::editable_source::{
    EditableDiffBase, EditableDiffBaseMismatch, InvalidRoadEditingState,
    ROAD_EDITING_STATE_DIGEST_DOMAIN, ROAD_EDITING_STATE_DIGEST_VERSION, RoadEditingState,
    RoadEditingStateDigest, RoadEditingStateModule,
};
pub use facade::observation::{
    CommittedTrafficObservationBatch, CommittedTrafficObservationRow, OBSERVATION_BINDING_VERSION,
    ObservationBatchBase, ObservationError, ObservationExportMode, ObservationExportSession,
    ObservationSelection, ObservationSelectionDigest, ObservationStateSequence,
    ObservationStreamBinding,
};
pub use facade::routing::{
    AdmittedRouteRegisterError, AdmittedRouteRegisterInput, CandidateRouteError,
    CandidateRouteInput, CostModelId, CostModelKey, DYNAMIC_COST_BINDING_VERSION,
    DynamicCostBindingError, DynamicCostSnapshotBinding, ObservationSetBinding,
    ObservationSetDigest, ObservationSetError, RoutingAdmissionSession, bind_observation_set,
};
pub use facade::source::{
    CommittedNetworkSource, InvalidPublishedLfcaReference, PublishedLfcaReference,
};
pub use facade::{TrafficWorld, WorldInstallInput};
pub use kernel::clearance::{
    BorrowedTurnEvidence, ClearanceError, ClearanceEvent, ClearanceEventKind, ClearanceObservation,
};
pub use kernel::config::{
    ExecutionConfig, StepOutcome, TickInput, WorldConfig, WorldConfigError, WorldConfigInput,
};
pub use kernel::conflict::{
    ApproachEstimate, ConflictEligibilityState, ConflictGapOutcome, ConflictLagReference,
    ConflictPassageAddress, ConflictPassageLocator, ConflictPassageOccurrenceLocator,
    ConflictPassageRange, ConflictReservation, ConflictResourceNoGrant, ConflictYieldOutcome,
    DownstreamInterval, DownstreamRoutePoint, GateCandidateKind, GatePolicyDecision,
};
pub use kernel::conflict_tick::{
    ConflictDecision, ConflictDecisionOutcome, ConflictNoGrantReason, ConflictRouteAnchor,
};
pub use kernel::design_vehicle::{
    BorrowedSteeringViolation, RouteDisplayPreference, VehicleDesignError, VehicleDesignTarget,
};
pub use kernel::error::{
    CommittedPoseSourceError, ConflictDownstreamClearanceError, DepartureStateError,
    DownstreamClearanceLimit, EntranceBodyError, ExecutionInitError, ExecutionPlanError,
    InstallError, ParkingError, ReplaceError, RouteError, SpawnError, StepError,
};
#[cfg(feature = "execution-evidence")]
pub use kernel::execution_evidence::{
    DispatchEvidence, ExecutionEvidence, ResourceEvidence, RouteEvidence, StageEvidence,
};
pub use kernel::handle::{RouteHandle, VehicleHandle};
pub use kernel::handoff::{
    BoundRouteHandoff, CommittedHandoffGeometry, HandoffGeometryReadError,
    RouteHandoffApproachError, RouteHandoffApproaches, RouteHandoffEntrant,
    RouteHandoffEntrantError, RouteHandoffEntrantReason, RouteHandoffEntrants,
    RouteHandoffOccurrence, RouteHandoffPreview, RouteHandoffSample, RouteHandoffSampleError,
    RouteHandoffSampleReport, RouteHandoffTraffic, RouteHandoffTrafficError,
    RouteHandoffTravelTarget, RouteHandoffTrial, RouteHandoffTrialError,
};
pub use kernel::profile_audit::ProfileBindingError;
pub use laneflow_static_contract::{DimensionError, DimensionField, DimensionLimit};

pub use kernel::handoff::{
    ClearanceSpeedCurve, ClearanceSpeedCurveError, ClearanceSpeedPoint, ClearanceSpeedWindow,
    HandoffDrivingConfig, MAX_CLEARANCE_SPEED_POINTS, RouteHandoffBrakingError,
    RouteHandoffBrakingMotion, RouteHandoffBrakingStep, RouteHandoffProgress, RouteHandoffRequest,
    RouteHandoffSpeedPlan, RouteHandoffSpeedPlanError, StableRouteHandoffWindow,
};
pub use kernel::input::{
    EntranceDirection, RouteRegisterInput, VehicleDepartureState, VehicleEntrance,
    VehicleSpawnInput,
};
#[cfg(feature = "motion-trace")]
#[doc(hidden)]
pub use kernel::motion_trace;
pub use kernel::parking::{
    LeaveParkingTarget, ParkedVehicleSpawnInput, ParkedVehicleSpawnRecord,
    ParkingArrivalObservation, ParkingBinding, ParkingCancelRecord, ParkingCommandOutcome,
    ParkingFacilityCounts, ParkingLeaveRecord, ParkingParkRecord, ParkingPoolCounts,
    ParkingRebindRecord, ParkingReservation, ParkingReserveRecord, ParkingSpaceState,
    ParkingTarget, RebindParkingTarget, ReserveParkingTarget, VehicleDespawnRecord,
    VirtualEntryAnchorSelector, VirtualExitAnchorSelector,
};
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub use kernel::placement::{
    AdmissionReserve, contender_lazy_sources, contender_rebuild_previews, contender_rebuild_scans,
    deferred_evaluations, edge_route_rebuilds, incremental_contender_visits, recheck_body_checks,
    reset_contender_update_counts, reset_deferred_counts, reset_edge_route_rebuilds,
    reset_recheck_body_checks, set_admission_reserve_failure, set_contender_note_reserve_failure,
    set_contender_reserve_failure, set_full_contender_rebuild, touched_clears, zone_route_rebuilds,
};
pub use kernel::policy::{DerivedPolicyGap, PolicyPin, WorldPolicySelection};
pub use kernel::signal::CommittedSignalGroupBatch;
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub use kernel::tick::{
    acquisition_replays, admission_scratch_reserves, body_reserve_slots, candidate_admission_calls,
    exclusion_counts, recheck_visits, reset_acquisition_replays, reset_admission_scratch_reserves,
    reset_candidate_admission_calls, reset_exclusion_counts, reset_recheck_visits,
    set_full_recheck,
};
pub use kernel::transitions::{
    TrafficTransitionAnchor, TrafficTransitionEvent, TrafficTransitionKind,
};
pub use kernel::vehicle::{VehicleReplaceBlock, VehicleReplaceRecord, VehicleState, VehicleStatus};
pub use kernel::waiting::{
    ManeuverTraversalPhase, ManeuverTraversalState, WaitingDecision, WaitingDecisionOutcome,
    WaitingMembership, WaitingMembershipReleaseRecord, WaitingNoGrantReason,
    WaitingProjectionReason, WaitingRouteAnchor, WaitingZoneMember, WaitingZoneSnapshot,
};
pub use kernel::world::{RouteGateObservation, WorldGeneration, WorldId};
pub use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, ManeuverGateOrdinal, NetworkRevisionId, ParkingFacilityOrdinal,
    ParkingSpaceOrdinal, WaitingZoneOrdinal,
};
pub use laneflow_static_network::PoseSource;

#[cfg(test)]
mod tests {
    #[test]
    fn package_name_matches_runtime_crate_boundary() {
        assert_eq!(env!("CARGO_PKG_NAME"), "laneflow-runtime");
    }
}
