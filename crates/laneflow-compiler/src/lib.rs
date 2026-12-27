#![deny(missing_docs)]
#![doc = include_str!("../README.md")]

// arena/HIR/MIR/LIR 是生产 Compiler 闭环的私有实现层。保持这些模块私有，可防止临时
// 键、阶段表和未验证中间态被调用方误当作稳定输出；只有 compiler 模块能把完整成功
// 管线封装为对外的 ValidatedCanonicalLir 与配对来源伴随数据。
mod arena;
mod canonical_usage;
mod compiler;
mod conflict_clearance;
mod declaration;
mod diagnostic;
mod diverging_branch;
mod geometry_profile;
mod hir;
mod identity;
mod ledger;
mod limits;
mod lir;
mod mir;
mod module;
mod policy;
pub use policy::PolicyViolation;
mod regulation;
pub use regulation::RegulationIdentity;
mod portable_emitter;
mod portable_publication;
mod portable_transport;
/// 第一方道路编辑编制模型与 FlatBuffers writer；编译输入只经受检 reader/admission 路径。
pub mod road_editing;
mod source;
mod source_location;
mod source_map;
mod spatial_freeze;

#[cfg(test)]
mod regular_profile_tests;
#[cfg(test)]
mod test_support;

pub use compiler::{
    CanonicalAccessRegulationView, CanonicalAccessRuleView, CanonicalAccessTarget,
    CanonicalAuthoringLaneView, CanonicalCorridorElement, CanonicalFacilityBandGeometryView,
    CanonicalFacilityBandView, CanonicalFrameView, CanonicalIdentityFieldView,
    CanonicalJunctionInternalEdgeView, CanonicalJunctionView, CanonicalLaneEdgeGeometryView,
    CanonicalLaneEdgeView, CanonicalLaneGroupView, CanonicalManeuverGateView,
    CanonicalManeuverPathView, CanonicalMovementView, CanonicalParkingFacilityView,
    CanonicalParkingLaneAnchor, CanonicalParkingSpaceGeometry, CanonicalParkingSpaceView,
    CanonicalParticipantClassView, CanonicalPoint3F32, CanonicalRoadCorridorView,
    CanonicalRoadSectionView, CanonicalSignalControl, CanonicalSignalControllerView,
    CanonicalSignalGroupView, CanonicalSignalPhaseStateView, CanonicalSignalPhaseView,
    CanonicalSpatialSegment, CanonicalStopLineView, CanonicalVehicleProfileView,
    CanonicalWaitingZoneView, CompilationMetrics, CompilationOutput, Compiler,
    ValidatedCanonicalLir,
};
pub use declaration::{
    AccessRuleInput, AccessRuleTargetInput, AuthoringLaneInput, CanonicalFrameInput,
    CanonicalPoint3F32Input, CorridorElementReference, EntityReference, FacilityBandInput,
    FacilityBandReference, FacilityKindCategory, FacilityKindViolation, IidmVehicleProfileInput,
    JunctionInput, JunctionReference, LaneEdgeGeometryInput, LaneEdgeInput, LaneEdgeReference,
    LaneGroupInput, LaneGroupReference, ManeuverGateInput, ManeuverGateReference,
    ManeuverPathInput, ManeuverPathReference, MovementInput, MovementReference,
    OwnerQualifiedReference, ParkingFacilityInput, ParkingFacilityReference,
    ParkingLaneAnchorInput, ParkingSpaceGeometryInput, ParkingSpaceInput, ParticipantClassInput,
    ParticipantClassReference, PolicyEvidenceInput, PolicyGapProfileInput, PolicyGateRuleInput,
    PolicyInputSource, PolicyStreamRuleInput, RightOfWayPolicySetInput, RoadCorridorInput,
    RoadSectionInput, RoadSectionReference, ScalarViolation, SignalControlInput,
    SignalControllerInput, SignalGroupInput, SignalGroupReference, SignalGroupStateInput,
    SignalPhaseInput, StopLineInput, StopLineReference, VehicleProfileInput,
    VehicleProfileReference, WaitingZoneInput,
};
pub use diagnostic::{
    AccessCapability, AccessPlane, AccessRegulationField, ConflictZoneRegionViolation, Diagnostic,
    DiagnosticBundle, DiagnosticCode, DiagnosticPayload, DiagnosticSeverity,
    DivergingBranchFailure, JunctionEdgeSetViolation, ParkingAnchorRole, ParkingGeometryField,
    ParkingGeometryViolation, RoadEditingInputViolation, RoadEditingNumericViolation,
    RoadEditingSourceViolation, SourceHeaderField, SourcePosition, SourceSpan, SourceTextViolation,
    SpatialAxis, SpatialGeometryViolation, WaitingZoneGateRole,
};
pub use geometry_profile::{GeometryAccuracyProfile, GeometryDirectionProfile};
mod vehicle_geometry;
pub use identity::{CanonicalIdentityViolation, derive_canonical_stable_id_v1};
pub use laneflow_static_contract::{
    AccessEffect, GateInterpretation, GateProhibition, ManeuverDirection, SignalAspect,
};
pub use limits::{
    CanonicalConsumerPolicy, CompileLimitDimension, CompileProfile, OperationResourceBudget,
    OperationResourceDimension, SourceProcessingDimension, SourceProcessingLimits,
};
pub use module::{
    CompilationUnit, CompilationUnitBuilder, SOURCE_DOCUMENT_SET_DIGEST_VERSION,
    SYNTHETIC_FRONTEND_VERSION, SourceDocumentDescriptor, SourceDocumentOrigin, SourceLanguage,
    SourceModuleDescriptor, SyntheticModule, SyntheticModuleBuilder,
};
pub use portable_emitter::{
    CanonicalInputSide, PortableDiffBase, PortableEmissionError, PortableEmissionProvenance,
    PortableEmissionResourceReport, PortableObjectCandidate, PortablePublicationCandidate,
    check_portable_policy_diff, check_portable_policy_sources, emit_portable_candidate,
    emit_portable_candidate_to_staging,
};
pub use portable_publication::{
    PortablePublicationError, PortablePublicationProvenance, PortablePublisherKind,
    build_portable_publication_descriptor, check_portable_candidate,
};
pub use portable_transport::{
    PortableReadError, read_portable_object_known_length, read_portable_object_to_end,
};
pub use source::{SourceModuleHeader, SourceModuleHeaderInput};
pub use source_location::{
    RoadEditingAddressKind, RoadEditingByteRange, RoadEditingCanvasSelectionOrdinal,
    RoadEditingDocumentIdentity, RoadEditingInputDocumentIdentity, RoadEditingLocationContext,
    RoadEditingOwner, RoadEditingPropertyPath, RoadEditingPropertyPathOrdinal,
    RoadEditingPropertyStep, RoadEditingRelationKind, RoadEditingRelationOccurrence,
    RoadEditingRootVectorKind, RoadEditingSourceAddress, RoadEditingSourceLocation,
    RoadEditingStringOrdinal, RoadEditingStructKind, RoadEditingSubject, RoadEditingTableKind,
    RoadEditingUnionKind, RoadEditingVerifiedDocumentIdentity, SourceLocation,
};
pub use source_map::{
    AccessRelationOwner, AccessRelationSourceView, AccessRuleSourceView, AuthoringLaneSourceView,
    CanonicalFrameSourceView, CrossSectionRelationOwner, CrossSectionRelationSourceView,
    FacilityBandSourceView, JunctionRelationOwner, JunctionRelationSourceView, JunctionSourceView,
    LaneEdgeSourceView, LaneEdgeSuccessorSourceView, LaneGroupSourceView, ManeuverGateSourceView,
    ManeuverPathSourceView, MovementSourceView, ParkingFacilityRelationSourceView,
    ParkingFacilitySourceView, ParkingRelationSourceView, ParkingSpaceSourceView,
    ParticipantClassSourceView, PolicySourceTarget, PolicySourceView, RoadCorridorSourceView,
    RoadSectionSourceView, SignalControllerSourceView, SignalGroupSourceView,
    SignalPhaseSourceView, SignalRelationOwner, SignalRelationSourceView, SourceDocumentView,
    SourceLocationView, SourceModuleSourceView, SourceRelationRole, SpatialRelationSourceView,
    StopLineSourceView, ValidatedSourceMapInput, VehicleProfileSourceView, WaitingZoneSourceView,
};
pub use vehicle_geometry::{
    RigidTwoAxleGeometryInput, RoadVehicleConfiguration, RoadVehicleGeometryConfig,
    RoadVehicleGeometryInput, VehicleGeometryConfigError, VehicleGeometryInputError,
};
