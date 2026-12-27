//! 与 Canonical LIR 同次成功编译冻结的来源伴随数据。
//!
//! 本模块保存来源模块描述符、唯一来源文档登记，以及 LIR 稳定实体和 owner-local 关系
//! 到来源位置的关联。它只描述“这项已冻结语义来自哪里”，无权补充 LIR 中不存在的
//! 默认值、身份字段、所有者或连接。后继 #298 的源映射发射器必须同时借用本类型和同一
//! [`crate::CompilationOutput`] 中的 [`crate::ValidatedCanonicalLir`]。

mod freeze;
/// 路权来源绑定的受检投影接缝。
pub(crate) mod policy;
pub(crate) mod station;
pub use laneflow_static_contract::SourceRelationRole;
pub use policy::{PolicySourceTarget, PolicySourceView};

pub(crate) use freeze::freeze_source_map_in;

use laneflow_static_contract::{
    AccessRuleId, AccessRuleOrdinal, AuthoringLaneId, AuthoringLaneOrdinal, CanonicalFrameId,
    CanonicalFrameOrdinal, ConflictZoneId, ConflictZoneOrdinal, EntityKind, FacilityBandId,
    FacilityBandOrdinal, JunctionId, JunctionOrdinal, LaneEdgeId, LaneEdgeOrdinal, LaneGroupId,
    LaneGroupOrdinal, ManeuverGateId, ManeuverGateOrdinal, ManeuverPathId, ManeuverPathOrdinal,
    MovementId, MovementOrdinal, ParkingFacilityId, ParkingFacilityOrdinal, ParkingSpaceId,
    ParkingSpaceOrdinal, ParticipantClassId, ParticipantClassOrdinal, ParticipantStreamId,
    ParticipantStreamOrdinal, RoadCorridorId, RoadCorridorOrdinal, RoadSectionId,
    RoadSectionOrdinal, SignalControllerId, SignalControllerOrdinal, SignalGroupId,
    SignalGroupOrdinal, SignalPhaseId, SignalPhaseOrdinal, StopLineId, StopLineOrdinal,
    VehicleProfileId, VehicleProfileOrdinal, WaitingZoneId, WaitingZoneOrdinal,
};

use crate::lir::LirFreezeOutput;
use crate::mir::{MirModuleKey, MirSignalControl, MirUnit};
use crate::module::{ResolvedSourceLocation, SourceDocumentOrdinal};
use crate::{
    CompilationUnit, CompileLimitDimension, Diagnostic, DiagnosticBundle,
    RoadEditingSourceLocation, SourceDocumentDescriptor, SourceLocation, SourceModuleDescriptor,
    SourcePosition,
};

const ROAD_EDITING_ADDRESS_LOGICAL_BYTES: u64 = 2 + 4 + 1 + (3 * 4) + 4;
const ROAD_EDITING_OWNER_LOCAL_SUBJECT_LOGICAL_BYTES: u64 =
    1 + ROAD_EDITING_ADDRESS_LOGICAL_BYTES + 2 + 1 + 4;
// `OwnerLocal(Address)` 是闭合 subject 中最大的 variant；Declaration/Alignment 仅含
// address，Wire 仅含 root/table kind 与 physical index。
const ROAD_EDITING_SUBJECT_LOGICAL_BYTES: u64 = 4 + ROAD_EDITING_OWNER_LOCAL_SUBJECT_LOGICAL_BYTES;
const ROAD_EDITING_LOCATION_PAYLOAD_LOGICAL_BYTES: u64 =
    4 + ROAD_EDITING_SUBJECT_LOGICAL_BYTES + (1 + 4) + (1 + 4) + (1 + 4 + 4);
/// 一个文本来源位置的文档序号和两个紧凑位置。
pub(crate) const TEXT_SOURCE_LOCATION_LOGICAL_BYTES: u64 = 4 + 8 + 8;
/// 一个道路编辑来源位置的 4-byte variant tag 加最大闭合 payload。
///
/// Road-editing 地址内联最多三层 owner ordinal；属性、画布与 byte range 均包含
/// 显式 presence byte。
const ROAD_EDITING_SOURCE_LOCATION_LOGICAL_BYTES: u64 =
    4 + ROAD_EDITING_LOCATION_PAYLOAD_LOGICAL_BYTES;

// 每条 entity/relation 来源记录还保存 4-byte 来源位置 variant tag；位置 payload
// 本身由 `SourceLocationRecord::logical_bytes` 按 Text/RoadEditing 分别计量。
const SOURCE_RECORD_LOCATION_VARIANT_LOGICAL_BYTES: u64 = 4;
const LANE_EDGE_SOURCE_FIXED_LOGICAL_BYTES: u64 =
    4 + 16 + SOURCE_RECORD_LOCATION_VARIANT_LOGICAL_BYTES;
const LANE_EDGE_SUCCESSOR_SOURCE_FIXED_LOGICAL_BYTES: u64 =
    4 + 16 + 2 + 4 + SOURCE_RECORD_LOCATION_VARIANT_LOGICAL_BYTES;
const STABLE_ENTITY_SOURCE_FIXED_LOGICAL_BYTES: u64 = LANE_EDGE_SOURCE_FIXED_LOGICAL_BYTES;
const OWNER_LOCAL_RELATION_SOURCE_FIXED_LOGICAL_BYTES: u64 =
    2 + 4 + 16 + 2 + 4 + SOURCE_RECORD_LOCATION_VARIANT_LOGICAL_BYTES;
const SPATIAL_GEOMETRY_SOURCE_RANGE_FIXED_LOGICAL_BYTES: u64 =
    4 + 4 + 4 + SOURCE_RECORD_LOCATION_VARIANT_LOGICAL_BYTES;

#[cfg(test)]
mod logical_byte_tests {
    use super::*;

    #[test]
    fn text_source_records_preserve_the_existing_logical_widths() {
        assert_eq!(
            LANE_EDGE_SOURCE_FIXED_LOGICAL_BYTES + TEXT_SOURCE_LOCATION_LOGICAL_BYTES,
            4 + 16 + 4 + 16 + 4
        );
        assert_eq!(
            LANE_EDGE_SUCCESSOR_SOURCE_FIXED_LOGICAL_BYTES + TEXT_SOURCE_LOCATION_LOGICAL_BYTES,
            16 + 4 + 2 + 4 + 4 + 16 + 4
        );
        assert_eq!(
            OWNER_LOCAL_RELATION_SOURCE_FIXED_LOGICAL_BYTES + TEXT_SOURCE_LOCATION_LOGICAL_BYTES,
            2 + 4 + 16 + 2 + 4 + 4 + 16 + 4
        );
        assert_eq!(
            SPATIAL_GEOMETRY_SOURCE_RANGE_FIXED_LOGICAL_BYTES + TEXT_SOURCE_LOCATION_LOGICAL_BYTES,
            4 + 4 + 4 + 4 + 16 + 4
        );
    }
}

#[derive(Clone, PartialEq)]
enum SourceLocationRecord {
    Text {
        source_document_ordinal: SourceDocumentOrdinal,
        start: SourcePosition,
        end: SourcePosition,
    },
    RoadEditing {
        source_document_ordinal: SourceDocumentOrdinal,
        location: RoadEditingSourceLocation,
    },
}

impl From<ResolvedSourceLocation> for SourceLocationRecord {
    fn from(location: ResolvedSourceLocation) -> Self {
        match location {
            ResolvedSourceLocation::Text {
                source_document_ordinal,
                start,
                end,
            } => Self::Text {
                source_document_ordinal,
                start,
                end,
            },
            ResolvedSourceLocation::RoadEditing {
                source_document_ordinal,
                location,
            } => Self::RoadEditing {
                source_document_ordinal,
                location,
            },
        }
    }
}

impl SourceLocationRecord {
    const fn logical_bytes(&self) -> u64 {
        match self {
            Self::Text { .. } => TEXT_SOURCE_LOCATION_LOGICAL_BYTES,
            Self::RoadEditing { .. } => ROAD_EDITING_SOURCE_LOCATION_LOGICAL_BYTES,
        }
    }
}

/// 冻结时使用规范序号指向已有的主来源，避免复制四份位置与文档上下文。
#[derive(Clone, Copy)]
enum DesignSource {
    Network,
    Corridor(RoadCorridorOrdinal),
    Section(RoadSectionOrdinal),
    Edge(LaneEdgeOrdinal),
    Path(ManeuverPathOrdinal),
    /// 总长由这条路径的前伸、后悬共同决定。内部边不能改用自身的分量来源。
    JointLength(ManeuverPathOrdinal),
}

struct LaneEdgeSourceRecord {
    ordinal: LaneEdgeOrdinal,
    stable_id: LaneEdgeId,
    primary: SourceLocationRecord,
}

struct StableEntitySourceRecord<O, I> {
    ordinal: O,
    stable_id: I,
    primary: SourceLocationRecord,
}

struct CrossSectionRelationSourceRecord {
    owner: CrossSectionRelationOwnerRecord,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

#[derive(Clone, Copy)]
enum CrossSectionRelationOwnerRecord {
    RoadCorridor(RoadCorridorOrdinal, RoadCorridorId),
    RoadSection(RoadSectionOrdinal, RoadSectionId),
    AuthoringLane(AuthoringLaneOrdinal, AuthoringLaneId),
    LaneGroup(LaneGroupOrdinal, LaneGroupId),
}

struct JunctionRelationSourceRecord {
    owner: JunctionRelationOwnerRecord,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

#[derive(Clone, Copy)]
enum JunctionRelationOwnerRecord {
    Junction(JunctionOrdinal, JunctionId),
    Movement(MovementOrdinal, MovementId),
    ManeuverPath(ManeuverPathOrdinal, ManeuverPathId),
    StopLine(StopLineOrdinal, StopLineId),
}

struct LaneEdgeSuccessorSourceRecord {
    owner_ordinal: LaneEdgeOrdinal,
    owner_stable_id: LaneEdgeId,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

struct SignalRelationSourceRecord {
    owner: SignalRelationOwnerRecord,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

struct ParkingRelationSourceRecord {
    owner_ordinal: ParkingSpaceOrdinal,
    owner_stable_id: ParkingSpaceId,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

struct ParkingFacilityRelationSourceRecord {
    owner_ordinal: ParkingFacilityOrdinal,
    owner_stable_id: ParkingFacilityId,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

struct ConflictRelationSourceRecord {
    owner_ordinal: ParticipantStreamOrdinal,
    owner_stable_id: ParticipantStreamId,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

struct SpatialRelationSourceRecord {
    owner_ordinal: CanonicalFrameOrdinal,
    owner_stable_id: CanonicalFrameId,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
    source_ranges: crate::arena::TableRange<SpatialGeometrySourceRangeRecord>,
}

struct SpatialGeometrySourceRangeRecord {
    point_start: u32,
    point_end_exclusive: u32,
    source_segment_ordinal: u32,
    source: SourceLocationRecord,
}

struct AccessRelationSourceRecord {
    owner: AccessRelationOwnerRecord,
    role: SourceRelationRole,
    local_index: u32,
    primary: SourceLocationRecord,
}

#[derive(Clone, Copy)]
enum AccessRelationOwnerRecord {
    ParticipantClass(ParticipantClassOrdinal, ParticipantClassId),
    VehicleProfile(VehicleProfileOrdinal, VehicleProfileId),
    AccessRule(AccessRuleOrdinal, AccessRuleId),
}

#[derive(Clone, Copy)]
enum SignalRelationOwnerRecord {
    SignalController(SignalControllerOrdinal, SignalControllerId),
    SignalPhase(SignalPhaseOrdinal, SignalPhaseId),
    ManeuverGate(ManeuverGateOrdinal, ManeuverGateId),
}

/// 与一个 Canonical LIR 原子配对的已验证源映射输入。
///
/// 本类型不能由调用方构造。来源模块按编译单元的依赖优先规范顺序保存，每个模块的
/// 一份或多份来源文档再按文档键字节序保存；`sourceDocumentKey` 已在共同准入时证明
/// 全局唯一，并与所属逻辑模块不可分绑定。
pub struct ValidatedSourceMapInput {
    pub(crate) station_sources: crate::ledger::Frozen<station::StationSource>,
    policy_sources: crate::ledger::PayloadOwned<crate::ledger::Frozen<policy::PolicySourceRecord>>,
    station_contributing_sources: crate::ledger::Frozen<SourceLocationRecord>,
    policy_contributing_sources: crate::ledger::Frozen<SourceLocationRecord>,
    spatial_source_ranges: crate::ledger::Frozen<SpatialGeometrySourceRangeRecord>,
    source_modules: crate::ledger::Frozen<SourceModuleDescriptor>,
    source_module_declaration_sources: crate::ledger::Frozen<SourceLocationRecord>,
    source_documents: crate::ledger::Frozen<SourceDocumentDescriptor>,
    lane_edge_sources: crate::ledger::Frozen<LaneEdgeSourceRecord>,
    design_sources: crate::ledger::Frozen<[DesignSource; 4]>,
    lane_edge_successor_sources: crate::ledger::Frozen<LaneEdgeSuccessorSourceRecord>,
    road_corridor_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<RoadCorridorOrdinal, RoadCorridorId>>,
    road_section_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<RoadSectionOrdinal, RoadSectionId>>,
    authoring_lane_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<AuthoringLaneOrdinal, AuthoringLaneId>>,
    lane_group_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<LaneGroupOrdinal, LaneGroupId>>,
    facility_band_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<FacilityBandOrdinal, FacilityBandId>>,
    cross_section_relation_sources: crate::ledger::Frozen<CrossSectionRelationSourceRecord>,
    junction_sources: crate::ledger::Frozen<StableEntitySourceRecord<JunctionOrdinal, JunctionId>>,
    movement_sources: crate::ledger::Frozen<StableEntitySourceRecord<MovementOrdinal, MovementId>>,
    maneuver_path_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<ManeuverPathOrdinal, ManeuverPathId>>,
    stop_line_sources: crate::ledger::Frozen<StableEntitySourceRecord<StopLineOrdinal, StopLineId>>,
    maneuver_gate_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<ManeuverGateOrdinal, ManeuverGateId>>,
    waiting_zone_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<WaitingZoneOrdinal, WaitingZoneId>>,
    signal_group_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<SignalGroupOrdinal, SignalGroupId>>,
    signal_controller_sources: crate::ledger::Frozen<
        StableEntitySourceRecord<SignalControllerOrdinal, SignalControllerId>,
    >,
    signal_phase_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<SignalPhaseOrdinal, SignalPhaseId>>,
    signal_relation_sources: crate::ledger::Frozen<SignalRelationSourceRecord>,
    conflict_zone_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<ConflictZoneOrdinal, ConflictZoneId>>,
    participant_stream_sources: crate::ledger::Frozen<
        StableEntitySourceRecord<ParticipantStreamOrdinal, ParticipantStreamId>,
    >,
    conflict_relation_sources: crate::ledger::Frozen<ConflictRelationSourceRecord>,
    parking_facility_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<ParkingFacilityOrdinal, ParkingFacilityId>>,
    parking_space_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<ParkingSpaceOrdinal, ParkingSpaceId>>,
    parking_relation_sources: crate::ledger::Frozen<ParkingRelationSourceRecord>,
    parking_facility_relation_sources: crate::ledger::Frozen<ParkingFacilityRelationSourceRecord>,
    participant_class_sources: crate::ledger::Frozen<
        StableEntitySourceRecord<ParticipantClassOrdinal, ParticipantClassId>,
    >,
    vehicle_profile_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<VehicleProfileOrdinal, VehicleProfileId>>,
    canonical_frame_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<CanonicalFrameOrdinal, CanonicalFrameId>>,
    spatial_relation_sources: crate::ledger::Frozen<SpatialRelationSourceRecord>,
    access_rule_sources:
        crate::ledger::Frozen<StableEntitySourceRecord<AccessRuleOrdinal, AccessRuleId>>,
    access_relation_sources: crate::ledger::Frozen<AccessRelationSourceRecord>,
    junction_relation_sources: crate::ledger::Frozen<JunctionRelationSourceRecord>,
    #[cfg(test)]
    flattening_activity: crate::ledger::ControlledAllocationStats,
    /// 源映射冻结完成时的已承诺字节；编译报告取自账本，此值只供测试核对。
    #[cfg_attr(not(test), allow(dead_code))]
    peak_controlled_live_bytes: u64,
}

/// 三类嵌套来源扁平化的测试口径；只用于同一平台的结构与分配形状回归。
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceMapFlatteningStats {
    pub old_spatial_record_bytes: usize,
    pub new_spatial_record_bytes: usize,
    pub old_policy_record_bytes: usize,
    pub new_policy_record_bytes: usize,
    pub old_station_record_bytes: usize,
    pub new_station_record_bytes: usize,
    pub payload_bytes: usize,
    pub old_nonempty_backings: usize,
    pub new_nonempty_backings: usize,
    pub old_storage_request_bytes: usize,
    pub spatial_contributor_rows: usize,
    pub policy_contributor_rows: usize,
    pub station_contributor_rows: usize,
    pub spatial_has_repeated_contributors: bool,
    pub policy_has_repeated_contributors: bool,
    pub station_has_repeated_contributors: bool,
    pub old_storage_grants: usize,
    pub old_storage_allocations: usize,
    pub new_storage_activity: crate::ledger::ControlledAllocationStats,
}

impl ValidatedSourceMapInput {
    #[cfg(test)]
    pub(crate) fn flattened_payload_bytes(&self) -> usize {
        self.spatial_source_ranges.len() * core::mem::size_of::<SpatialGeometrySourceRangeRecord>()
            + (self.policy_contributing_sources.len() + self.station_contributing_sources.len())
                * core::mem::size_of::<SourceLocationRecord>()
    }

    #[cfg(test)]
    pub(crate) fn flattening_stats(&self) -> SourceMapFlatteningStats {
        let member_key_bytes = self
            .policy_sources
            .iter()
            .map(policy::PolicySourceRecord::member_key_bytes)
            .sum::<usize>();
        let member_key_count = self
            .policy_sources
            .iter()
            .filter(|record| record.member_key_bytes() != 0)
            .count();
        let has_repeated_location = |locations: &[SourceLocationRecord]| {
            locations.iter().enumerate().any(|(index, value)| {
                locations[index + 1..]
                    .iter()
                    .any(|candidate| value == candidate)
            })
        };
        let spatial_locations = self
            .spatial_source_ranges
            .iter()
            .map(|range| range.source.clone())
            .collect::<Vec<_>>();
        let spatial_has_repeated_contributors = has_repeated_location(&spatial_locations);
        let policy_has_repeated_contributors =
            has_repeated_location(&self.policy_contributing_sources);
        let station_has_repeated_contributors =
            has_repeated_location(&self.station_contributing_sources);
        struct OldSpatialRecord {
            _owner_ordinal: CanonicalFrameOrdinal,
            _owner_stable_id: CanonicalFrameId,
            _role: SourceRelationRole,
            _local_index: u32,
            _primary: SourceLocationRecord,
            _source_ranges: crate::ledger::Frozen<SpatialGeometrySourceRangeRecord>,
        }
        struct OldPolicyRecord {
            _target: PolicySourceTarget,
            _primary: SourceLocationRecord,
            _contributing: crate::ledger::Frozen<SourceLocationRecord>,
        }
        struct OldStationRecord {
            _kind: EntityKind,
            _id: [u8; 16],
            _ordinal: u32,
            _role: u8,
            _local: u32,
            _target: station::StationTarget,
            _primary: SourceLocationRecord,
            _contributing: crate::ledger::Frozen<SourceLocationRecord>,
        }

        let old_nonempty_spatial = self
            .spatial_relation_sources
            .iter()
            .filter(|record| !record.source_ranges.is_empty())
            .count();
        let old_nonempty_policy = self
            .policy_sources
            .iter()
            .filter(|record| record.contributing_len() != 0)
            .count();
        let old_nonempty_station = self
            .station_sources
            .iter()
            .filter(|record| record.contributing_len() != 0)
            .count();
        SourceMapFlatteningStats {
            old_spatial_record_bytes: core::mem::size_of::<OldSpatialRecord>(),
            new_spatial_record_bytes: core::mem::size_of::<SpatialRelationSourceRecord>(),
            old_policy_record_bytes: core::mem::size_of::<OldPolicyRecord>(),
            new_policy_record_bytes: core::mem::size_of::<policy::PolicySourceRecord>(),
            old_station_record_bytes: core::mem::size_of::<OldStationRecord>(),
            new_station_record_bytes: core::mem::size_of::<station::StationSource>(),
            payload_bytes: self.spatial_source_ranges.len()
                * core::mem::size_of::<SpatialGeometrySourceRangeRecord>()
                + (self.policy_contributing_sources.len()
                    + self.station_contributing_sources.len())
                    * core::mem::size_of::<SourceLocationRecord>(),
            old_nonempty_backings: old_nonempty_spatial
                + old_nonempty_policy
                + old_nonempty_station,
            new_nonempty_backings: usize::from(!self.spatial_source_ranges.is_empty())
                + usize::from(!self.policy_contributing_sources.is_empty())
                + usize::from(!self.station_contributing_sources.is_empty()),
            old_storage_request_bytes: self.spatial_relation_sources.len()
                * core::mem::size_of::<OldSpatialRecord>()
                + self.policy_sources.len() * core::mem::size_of::<OldPolicyRecord>()
                + self.station_sources.len() * core::mem::size_of::<OldStationRecord>()
                + self.spatial_source_ranges.len()
                    * core::mem::size_of::<SpatialGeometrySourceRangeRecord>()
                + (self.policy_contributing_sources.len()
                    + self.station_contributing_sources.len())
                    * core::mem::size_of::<SourceLocationRecord>()
                + member_key_bytes.saturating_mul(2),
            spatial_contributor_rows: self.spatial_source_ranges.len(),
            policy_contributor_rows: self.policy_contributing_sources.len(),
            station_contributor_rows: self.station_contributing_sources.len(),
            spatial_has_repeated_contributors,
            policy_has_repeated_contributors,
            station_has_repeated_contributors,
            old_storage_grants: 3
                + old_nonempty_spatial
                + old_nonempty_policy
                + old_nonempty_station
                + usize::from(member_key_bytes != 0).saturating_mul(2),
            old_storage_allocations: 3
                + old_nonempty_spatial
                + old_nonempty_policy
                + old_nonempty_station
                + member_key_count.saturating_mul(2),
            new_storage_activity: self.flattening_activity,
        }
    }

    /// 返回点转交宿主：各表、嵌套表与内嵌载荷的授予逐项转交，之后不再受账本约束。
    pub(crate) fn transfer_to_host(&mut self) {
        macro_rules! transfer {
            ($($table:ident),* $(,)?) => {
                $(self.$table.transfer_to_host();)*
            };
        }
        transfer!(
            source_modules,
            source_module_declaration_sources,
            source_documents,
            lane_edge_sources,
            design_sources,
            lane_edge_successor_sources,
            road_corridor_sources,
            road_section_sources,
            authoring_lane_sources,
            lane_group_sources,
            facility_band_sources,
            cross_section_relation_sources,
            junction_sources,
            movement_sources,
            maneuver_path_sources,
            stop_line_sources,
            maneuver_gate_sources,
            waiting_zone_sources,
            signal_group_sources,
            signal_phase_sources,
            signal_relation_sources,
            conflict_zone_sources,
            conflict_relation_sources,
            parking_space_sources,
            parking_relation_sources,
            parking_facility_relation_sources,
            access_rule_sources,
            access_relation_sources,
            junction_relation_sources,
            signal_controller_sources,
            participant_stream_sources,
            parking_facility_sources,
            participant_class_sources,
            vehicle_profile_sources,
            canonical_frame_sources,
            station_contributing_sources,
            policy_contributing_sources,
            spatial_source_ranges,
        );
        self.policy_sources.transfer_to_host();
        self.station_sources.transfer_to_host();
        self.spatial_relation_sources.transfer_to_host();
    }

    /// 测试辅助：以给定输入重建并替换策略来源记录。
    #[cfg(test)]
    pub(crate) fn set_test_policy_sources(
        &mut self,
        unit: &CompilationUnit,
        inputs: &[policy::PolicySourceInput<'_>],
    ) -> Result<(), DiagnosticBundle> {
        let ledger = crate::ledger::Ledger::with_budget(u64::MAX);
        let pass = ledger.admit_pass(
            crate::ledger::PassLabel::new(crate::ledger::LedgerStage::CompilePipeline, "test"),
            crate::ledger::Plan::of(u64::MAX),
        )?;
        let contributing_count = inputs
            .iter()
            .fold(0_usize, |count, input| count + input.contributing.len());
        let member_key_bytes = inputs.iter().fold(0_u64, |bytes, input| {
            bytes
                + match input.target {
                    policy::PolicySourceInputTarget::Member { key, .. } => key.len() as u64,
                    _ => 0,
                }
        });
        let mut payloads = pass.payloads(member_key_bytes)?;
        let mut contributing = pass.vec(contributing_count)?;
        let records =
            policy::freeze_policy_sources(unit, inputs, &mut contributing, &mut payloads, &pass)?;
        let mut records = payloads.finish(records)?;
        records.transfer_to_host();
        let mut contributing = contributing.freeze()?;
        contributing.transfer_to_host();
        self.policy_sources = records;
        self.policy_contributing_sources = contributing;
        Ok(())
    }
    /// 两个正式前端共同产生的策略声明、具名成员与 Movement 方向字段受检来源。
    pub fn policy_sources(&self) -> impl ExactSizeIterator<Item = PolicySourceView<'_>> {
        self.policy_sources.iter().map(|record| PolicySourceView {
            source_map: self,
            record,
        })
    }

    /// 返回源映射冻结阶段的编译器控制峰值。
    #[cfg(test)]
    pub(crate) const fn peak_controlled_live_bytes(&self) -> u64 {
        self.peak_controlled_live_bytes
    }

    /// 按依赖优先规范顺序遍历来源模块描述符。
    pub fn source_modules(&self) -> impl ExactSizeIterator<Item = &SourceModuleDescriptor> {
        self.source_modules.iter()
    }

    /// 按依赖优先规范顺序遍历来源模块及其已解析声明位置。
    pub fn source_module_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = SourceModuleSourceView<'_>> {
        self.source_modules
            .iter()
            .zip(self.source_module_declaration_sources.iter())
            .map(|(descriptor, primary)| SourceModuleSourceView {
                source_map: self,
                descriptor,
                primary,
            })
    }

    /// 按独立冻结序遍历全局唯一来源文档登记。
    pub fn source_documents(&self) -> impl ExactSizeIterator<Item = SourceDocumentView<'_>> {
        self.source_documents
            .iter()
            .map(|descriptor| SourceDocumentView { descriptor })
    }

    /// 按 `LaneEdgeOrdinal` 递增顺序遍历稳定实体来源记录。
    pub fn lane_edge_sources(&self) -> impl ExactSizeIterator<Item = LaneEdgeSourceView<'_>> {
        self.lane_edge_sources
            .iter()
            .map(|record| LaneEdgeSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 owner ordinal、角色和 local index 遍历下游连接来源记录。
    pub fn lane_edge_successor_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = LaneEdgeSuccessorSourceView<'_>> {
        self.lane_edge_successor_sources
            .iter()
            .map(|record| LaneEdgeSuccessorSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `RoadCorridorOrdinal` 递增顺序遍历道路走廊来源记录。
    pub fn road_corridor_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = RoadCorridorSourceView<'_>> {
        self.road_corridor_sources
            .iter()
            .map(|record| RoadCorridorSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `RoadSectionOrdinal` 递增顺序遍历道路区段来源记录。
    pub fn road_section_sources(&self) -> impl ExactSizeIterator<Item = RoadSectionSourceView<'_>> {
        self.road_section_sources
            .iter()
            .map(|record| RoadSectionSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `AuthoringLaneOrdinal` 递增顺序遍历编制车道来源记录。
    pub fn authoring_lane_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = AuthoringLaneSourceView<'_>> {
        self.authoring_lane_sources
            .iter()
            .map(|record| AuthoringLaneSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `LaneGroupOrdinal` 递增顺序遍历车道组来源记录。
    pub fn lane_group_sources(&self) -> impl ExactSizeIterator<Item = LaneGroupSourceView<'_>> {
        self.lane_group_sources
            .iter()
            .map(|record| LaneGroupSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `FacilityBandOrdinal` 递增顺序遍历设施带来源记录。
    pub fn facility_band_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = FacilityBandSourceView<'_>> {
        self.facility_band_sources
            .iter()
            .map(|record| FacilityBandSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 owner kind、owner ordinal、角色和 local index 遍历横断面关系来源。
    pub fn cross_section_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = CrossSectionRelationSourceView<'_>> {
        self.cross_section_relation_sources
            .iter()
            .map(|record| CrossSectionRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `JunctionOrdinal` 递增顺序遍历路口来源记录。
    pub fn junction_sources(&self) -> impl ExactSizeIterator<Item = JunctionSourceView<'_>> {
        self.junction_sources
            .iter()
            .map(|record| JunctionSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `MovementOrdinal` 递增顺序遍历转向动作来源记录。
    pub fn movement_sources(&self) -> impl ExactSizeIterator<Item = MovementSourceView<'_>> {
        self.movement_sources
            .iter()
            .map(|record| MovementSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `ManeuverPathOrdinal` 递增顺序遍历机动路径来源记录。
    pub fn maneuver_path_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ManeuverPathSourceView<'_>> {
        self.maneuver_path_sources
            .iter()
            .map(|record| ManeuverPathSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `StopLineOrdinal` 递增顺序遍历停止线来源记录。
    pub fn stop_line_sources(&self) -> impl ExactSizeIterator<Item = StopLineSourceView<'_>> {
        self.stop_line_sources
            .iter()
            .map(|record| StopLineSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `ManeuverGateOrdinal` 递增顺序遍历机动门来源记录。
    pub fn maneuver_gate_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ManeuverGateSourceView<'_>> {
        self.maneuver_gate_sources
            .iter()
            .map(|record| ManeuverGateSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `WaitingZoneOrdinal` 递增顺序遍历等待区来源记录。
    pub fn waiting_zone_sources(&self) -> impl ExactSizeIterator<Item = WaitingZoneSourceView<'_>> {
        self.waiting_zone_sources
            .iter()
            .map(|record| WaitingZoneSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `SignalGroupOrdinal` 递增顺序遍历信号组来源记录。
    pub fn signal_group_sources(&self) -> impl ExactSizeIterator<Item = SignalGroupSourceView<'_>> {
        self.signal_group_sources
            .iter()
            .map(|record| SignalGroupSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `SignalControllerOrdinal` 递增顺序遍历信号控制器来源记录。
    pub fn signal_controller_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = SignalControllerSourceView<'_>> {
        self.signal_controller_sources
            .iter()
            .map(|record| SignalControllerSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `SignalPhaseOrdinal` 递增顺序遍历信号相位来源记录。
    pub fn signal_phase_sources(&self) -> impl ExactSizeIterator<Item = SignalPhaseSourceView<'_>> {
        self.signal_phase_sources
            .iter()
            .map(|record| SignalPhaseSourceView {
                source_map: self,
                record,
            })
    }

    /// 遍历控制器程序、相位状态和机动门信号绑定的规范来源记录。
    pub fn signal_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = SignalRelationSourceView<'_>> {
        self.signal_relation_sources
            .iter()
            .map(|record| SignalRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `ConflictZoneOrdinal` 递增顺序遍历冲突区来源记录。
    pub fn conflict_zone_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ConflictZoneSourceView<'_>> {
        self.conflict_zone_sources
            .iter()
            .map(|record| ConflictZoneSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `ParticipantStreamOrdinal` 递增顺序遍历参与者流来源记录。
    pub fn participant_stream_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ParticipantStreamSourceView<'_>> {
        self.participant_stream_sources
            .iter()
            .map(|record| ParticipantStreamSourceView {
                source_map: self,
                record,
            })
    }

    /// 遍历参与者流到路径和 owner-local passage 的来源记录。
    pub fn conflict_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ConflictRelationSourceView<'_>> {
        self.conflict_relation_sources
            .iter()
            .map(|record| ConflictRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `ParkingFacilityOrdinal` 递增顺序遍历停车设施来源记录。
    pub fn parking_facility_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ParkingFacilitySourceView<'_>> {
        self.parking_facility_sources
            .iter()
            .map(|record| ParkingFacilitySourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `ParkingSpaceOrdinal` 递增顺序遍历停车位来源记录。
    pub fn parking_space_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ParkingSpaceSourceView<'_>> {
        self.parking_space_sources
            .iter()
            .map(|record| ParkingSpaceSourceView {
                source_map: self,
                record,
            })
    }

    /// 遍历停车位可选区域归属和入口/出口锚点的规范来源记录。
    pub fn parking_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ParkingRelationSourceView<'_>> {
        self.parking_relation_sources
            .iter()
            .map(|record| ParkingRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 遍历停车设施虚拟入口与出口锚点的规范来源记录。
    pub fn parking_facility_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ParkingFacilityRelationSourceView<'_>> {
        self.parking_facility_relation_sources.iter().map(|record| {
            ParkingFacilityRelationSourceView {
                source_map: self,
                record,
            }
        })
    }

    /// 按 `ParticipantClassOrdinal` 递增顺序遍历参与者类别来源记录。
    pub fn participant_class_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = ParticipantClassSourceView<'_>> {
        self.participant_class_sources
            .iter()
            .map(|record| ParticipantClassSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `VehicleProfileOrdinal` 递增顺序遍历车辆配置来源记录。
    pub fn vehicle_profile_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = VehicleProfileSourceView<'_>> {
        self.vehicle_profile_sources
            .iter()
            .map(|record| VehicleProfileSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `CanonicalFrameOrdinal` 递增顺序遍历规范坐标框架来源记录。
    pub fn canonical_frame_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = CanonicalFrameSourceView<'_>> {
        self.canonical_frame_sources
            .iter()
            .map(|record| CanonicalFrameSourceView {
                source_map: self,
                record,
            })
    }

    /// 按规范坐标框架序号、关系角色和角色内局部下标遍历几何归属来源记录。
    pub fn spatial_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = SpatialRelationSourceView<'_>> {
        self.spatial_relation_sources
            .iter()
            .map(|record| SpatialRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 `AccessRuleOrdinal` 递增顺序遍历准入规则来源记录。
    pub fn access_rule_sources(&self) -> impl ExactSizeIterator<Item = AccessRuleSourceView<'_>> {
        self.access_rule_sources
            .iter()
            .map(|record| AccessRuleSourceView {
                source_map: self,
                record,
            })
    }

    /// 按 owner、角色和局部下标遍历准入关系来源记录。
    pub fn access_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = AccessRelationSourceView<'_>> {
        self.access_relation_sources
            .iter()
            .map(|record| AccessRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 遍历路口所有者树、完整路径序列、派生内部边与静态控制边界的规范来源记录。
    pub fn junction_relation_sources(
        &self,
    ) -> impl ExactSizeIterator<Item = JunctionRelationSourceView<'_>> {
        self.junction_relation_sources
            .iter()
            .map(|record| JunctionRelationSourceView {
                source_map: self,
                record,
            })
    }

    /// 前三项为全宽、前伸、后悬。总长使用一个直接声明，或依次使用前伸与后悬的声明。
    pub(crate) fn design_locations(
        &self,
        kind: EntityKind,
        ordinal: u32,
    ) -> Option<impl Iterator<Item = SourceLocationView<'_>>> {
        let index = match kind {
            EntityKind::LaneEdge => ordinal as usize,
            EntityKind::ManeuverPath => self.lane_edge_sources.len() + ordinal as usize,
            _ => return None,
        };
        let mut sources = self.design_sources[index];
        let mut length_rear = None;
        if let DesignSource::JointLength(path) = sources[3] {
            let [_, front, rear, _] =
                self.design_sources[self.lane_edge_sources.len() + path.index()];
            sources[3] = front;
            length_rear = Some(rear);
        }
        Some(sources.into_iter().chain(length_rear).map(|source| {
            self.location(match source {
                DesignSource::Network => &self.source_module_declaration_sources[0],
                DesignSource::Corridor(k) => &self.road_corridor_sources[k.index()].primary,
                DesignSource::Section(k) => &self.road_section_sources[k.index()].primary,
                DesignSource::Edge(k) => &self.lane_edge_sources[k.index()].primary,
                DesignSource::Path(k) => &self.maneuver_path_sources[k.index()].primary,
                DesignSource::JointLength(_) => unreachable!("only length can be derived"),
            })
        }))
    }

    fn location<'a>(&'a self, record: &'a SourceLocationRecord) -> SourceLocationView<'a> {
        match record {
            SourceLocationRecord::Text {
                source_document_ordinal,
                start,
                end,
            } => {
                let descriptor = &self.source_documents[source_document_ordinal.index()];
                SourceLocationView::Text {
                    source_document_key: descriptor.source_document_key(),
                    start: *start,
                    end: *end,
                }
            }
            SourceLocationRecord::RoadEditing {
                source_document_ordinal,
                location,
            } => {
                debug_assert_eq!(
                    self.source_documents[source_document_ordinal.index()].source_document_key(),
                    location.document_identity().source_document_key(),
                );
                SourceLocationView::RoadEditing(location)
            }
        }
    }
}

/// 一个来源模块及其已解析声明位置的只读视图。
#[derive(Clone, Copy)]
pub struct SourceModuleSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    descriptor: &'a SourceModuleDescriptor,
    primary: &'a SourceLocationRecord,
}

impl<'a> SourceModuleSourceView<'a> {
    /// 返回与本来源位置不可分配对的模块描述符。
    #[must_use]
    pub const fn descriptor(&self) -> &'a SourceModuleDescriptor {
        self.descriptor
    }

    /// 返回模块声明的主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(self.primary)
    }
}

/// 来源文档登记的一项只读视图。
#[derive(Clone, Copy)]
pub struct SourceDocumentView<'a> {
    descriptor: &'a SourceDocumentDescriptor,
}

impl<'a> SourceDocumentView<'a> {
    /// 返回与机器路径无关、在本编译单元内唯一的文档键。
    #[must_use]
    pub fn source_document_key(&self) -> &'a str {
        self.descriptor.source_document_key()
    }

    /// 返回拥有该文档的来源模块 authoring namespace。
    #[must_use]
    pub fn authoring_namespace_id(&self) -> &'a str {
        self.descriptor.authoring_namespace_id()
    }

    /// 返回该文档规范来源记录的 SHA-256 摘要。
    #[must_use]
    pub const fn source_document_digest(&self) -> &'a [u8; 32] {
        self.descriptor.source_document_digest()
    }

    /// 返回该文档规范来源记录的精确字节数。
    #[must_use]
    pub const fn source_record_byte_len(&self) -> u32 {
        self.descriptor.source_record_byte_len()
    }

    /// 返回该文档的冷显示/审计来源。
    #[must_use]
    pub const fn origin(&self) -> &'a crate::SourceDocumentOrigin {
        self.descriptor.origin()
    }
}

/// 已解析到来源文档登记的一项只读来源位置。
#[derive(Clone, Copy)]
pub enum SourceLocationView<'a> {
    /// 具有真实一基行列范围的文本来源位置。
    Text {
        /// 所属来源文档的稳定文档键。
        source_document_key: &'a str,
        /// 一基起始行列。
        start: SourcePosition,
        /// 一基结束行列。
        end: SourcePosition,
    },
    /// 道路编辑来源的有类型语义位置。
    RoadEditing(&'a RoadEditingSourceLocation),
}

impl<'a> SourceLocationView<'a> {
    /// 返回稳定来源文档键，而不是宿主文件系统路径。
    #[must_use]
    pub fn source_document_key(&self) -> &'a str {
        match self {
            Self::Text {
                source_document_key,
                ..
            } => source_document_key,
            Self::RoadEditing(location) => location.document_identity().source_document_key(),
        }
    }

    /// 文本来源返回一基起止行列；道路编辑来源没有伪造的文本位置。
    #[must_use]
    pub const fn text_range(&self) -> Option<(SourcePosition, SourcePosition)> {
        match self {
            Self::Text { start, end, .. } => Some((*start, *end)),
            Self::RoadEditing(_) => None,
        }
    }

    /// 道路编辑来源返回其有类型语义位置。
    #[must_use]
    pub const fn road_editing(&self) -> Option<&'a RoadEditingSourceLocation> {
        match self {
            Self::Text { .. } => None,
            Self::RoadEditing(location) => Some(location),
        }
    }
}

/// 一条 `LaneEdge` 稳定实体来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct LaneEdgeSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a LaneEdgeSourceRecord,
}

impl<'a> LaneEdgeSourceView<'a> {
    /// 返回本次 LIR 中定位实体的有类型序号。
    #[must_use]
    pub const fn ordinal(&self) -> LaneEdgeOrdinal {
        self.record.ordinal
    }

    /// 返回跨编译定位实体的稳定标识。
    #[must_use]
    pub const fn stable_id(&self) -> LaneEdgeId {
        self.record.stable_id
    }

    /// 返回拥有该声明的主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 返回额外贡献来源位置；当前显式 `LaneEdge` 声明没有额外贡献项。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

macro_rules! stable_source_view {
    ($view:ident, $ordinal:ty, $id:ty) => {
        /// 一个已冻结稳定实体的主要来源位置借用视图。
        #[derive(Clone, Copy)]
        pub struct $view<'a> {
            source_map: &'a ValidatedSourceMapInput,
            record: &'a StableEntitySourceRecord<$ordinal, $id>,
        }

        impl<'a> $view<'a> {
            /// 返回本次 LIR 中定位实体的有类型序号。
            #[must_use]
            pub const fn ordinal(&self) -> $ordinal {
                self.record.ordinal
            }

            /// 返回跨编译定位实体的有类型稳定标识。
            #[must_use]
            pub const fn stable_id(&self) -> $id {
                self.record.stable_id
            }

            /// 返回拥有该声明的主要来源位置。
            #[must_use]
            pub fn primary_source(&self) -> SourceLocationView<'a> {
                self.source_map.location(&self.record.primary)
            }

            /// 当前显式声明没有额外贡献来源。
            pub fn contributing_sources(
                &self,
            ) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
                core::iter::empty()
            }
        }
    };
}

stable_source_view!(RoadCorridorSourceView, RoadCorridorOrdinal, RoadCorridorId);
stable_source_view!(RoadSectionSourceView, RoadSectionOrdinal, RoadSectionId);
stable_source_view!(
    AuthoringLaneSourceView,
    AuthoringLaneOrdinal,
    AuthoringLaneId
);
stable_source_view!(LaneGroupSourceView, LaneGroupOrdinal, LaneGroupId);
stable_source_view!(FacilityBandSourceView, FacilityBandOrdinal, FacilityBandId);
stable_source_view!(JunctionSourceView, JunctionOrdinal, JunctionId);
stable_source_view!(MovementSourceView, MovementOrdinal, MovementId);
stable_source_view!(ManeuverPathSourceView, ManeuverPathOrdinal, ManeuverPathId);
stable_source_view!(StopLineSourceView, StopLineOrdinal, StopLineId);
stable_source_view!(ManeuverGateSourceView, ManeuverGateOrdinal, ManeuverGateId);
stable_source_view!(WaitingZoneSourceView, WaitingZoneOrdinal, WaitingZoneId);
stable_source_view!(SignalGroupSourceView, SignalGroupOrdinal, SignalGroupId);
stable_source_view!(
    SignalControllerSourceView,
    SignalControllerOrdinal,
    SignalControllerId
);
stable_source_view!(SignalPhaseSourceView, SignalPhaseOrdinal, SignalPhaseId);
stable_source_view!(ConflictZoneSourceView, ConflictZoneOrdinal, ConflictZoneId);
stable_source_view!(
    ParticipantStreamSourceView,
    ParticipantStreamOrdinal,
    ParticipantStreamId
);
stable_source_view!(
    ParkingFacilitySourceView,
    ParkingFacilityOrdinal,
    ParkingFacilityId
);
stable_source_view!(ParkingSpaceSourceView, ParkingSpaceOrdinal, ParkingSpaceId);
stable_source_view!(
    ParticipantClassSourceView,
    ParticipantClassOrdinal,
    ParticipantClassId
);
stable_source_view!(
    VehicleProfileSourceView,
    VehicleProfileOrdinal,
    VehicleProfileId
);
stable_source_view!(
    CanonicalFrameSourceView,
    CanonicalFrameOrdinal,
    CanonicalFrameId
);
stable_source_view!(AccessRuleSourceView, AccessRuleOrdinal, AccessRuleId);

/// 一条横断面 owner-local 关系来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct CrossSectionRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a CrossSectionRelationSourceRecord,
}

/// 横断面关系 owner 的有类型 LIR 序号与稳定标识。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum CrossSectionRelationOwner {
    /// 道路走廊及其有类型身份。
    RoadCorridor(RoadCorridorOrdinal, RoadCorridorId),
    /// 道路区段及其有类型身份。
    RoadSection(RoadSectionOrdinal, RoadSectionId),
    /// 编制车道及其有类型身份。
    AuthoringLane(AuthoringLaneOrdinal, AuthoringLaneId),
    /// 车道组及其有类型身份。
    LaneGroup(LaneGroupOrdinal, LaneGroupId),
}

impl CrossSectionRelationOwner {
    /// 返回 owner 对应的 Identity v1 实体种类。
    #[must_use]
    pub const fn entity_kind(self) -> EntityKind {
        match self {
            Self::RoadCorridor(_, _) => EntityKind::RoadCorridor,
            Self::RoadSection(_, _) => EntityKind::RoadSection,
            Self::AuthoringLane(_, _) => EntityKind::AuthoringLane,
            Self::LaneGroup(_, _) => EntityKind::LaneGroup,
        }
    }
}

impl<'a> CrossSectionRelationSourceView<'a> {
    /// 返回关系 owner 的有类型 LIR 序号与稳定标识。
    #[must_use]
    pub const fn owner(&self) -> CrossSectionRelationOwner {
        match self.record.owner {
            CrossSectionRelationOwnerRecord::RoadCorridor(ordinal, stable_id) => {
                CrossSectionRelationOwner::RoadCorridor(ordinal, stable_id)
            }
            CrossSectionRelationOwnerRecord::RoadSection(ordinal, stable_id) => {
                CrossSectionRelationOwner::RoadSection(ordinal, stable_id)
            }
            CrossSectionRelationOwnerRecord::AuthoringLane(ordinal, stable_id) => {
                CrossSectionRelationOwner::AuthoringLane(ordinal, stable_id)
            }
            CrossSectionRelationOwnerRecord::LaneGroup(ordinal, stable_id) => {
                CrossSectionRelationOwner::LaneGroup(ordinal, stable_id)
            }
        }
    }

    /// 返回 owner-local 关系的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的零基序号。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回关系声明的主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前显式关系没有额外贡献来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 一条路口拓扑或静态控制边界 owner-local 关系来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct JunctionRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a JunctionRelationSourceRecord,
}

/// 路口拓扑或静态控制边界关系 owner 的有类型 LIR 序号与稳定标识。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum JunctionRelationOwner {
    /// 路口及其有类型身份。
    Junction(JunctionOrdinal, JunctionId),
    /// 转向动作及其有类型身份。
    Movement(MovementOrdinal, MovementId),
    /// 机动路径及其有类型身份。
    ManeuverPath(ManeuverPathOrdinal, ManeuverPathId),
    /// 停止线及其有类型身份。
    StopLine(StopLineOrdinal, StopLineId),
}

impl JunctionRelationOwner {
    /// 返回 owner 对应的 Identity v1 实体种类。
    #[must_use]
    pub const fn entity_kind(self) -> EntityKind {
        match self {
            Self::Junction(_, _) => EntityKind::Junction,
            Self::Movement(_, _) => EntityKind::Movement,
            Self::ManeuverPath(_, _) => EntityKind::ManeuverPath,
            Self::StopLine(_, _) => EntityKind::StopLine,
        }
    }
}

impl<'a> JunctionRelationSourceView<'a> {
    /// 返回关系 owner 的有类型 LIR 序号与稳定标识。
    #[must_use]
    pub const fn owner(&self) -> JunctionRelationOwner {
        match self.record.owner {
            JunctionRelationOwnerRecord::Junction(ordinal, stable_id) => {
                JunctionRelationOwner::Junction(ordinal, stable_id)
            }
            JunctionRelationOwnerRecord::Movement(ordinal, stable_id) => {
                JunctionRelationOwner::Movement(ordinal, stable_id)
            }
            JunctionRelationOwnerRecord::ManeuverPath(ordinal, stable_id) => {
                JunctionRelationOwner::ManeuverPath(ordinal, stable_id)
            }
            JunctionRelationOwnerRecord::StopLine(ordinal, stable_id) => {
                JunctionRelationOwner::StopLine(ordinal, stable_id)
            }
        }
    }

    /// 返回 owner-local 关系的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的零基序号。
    ///
    /// `ManeuverPathEdge` 按完整路径序列计数；`ManeuverPathGate` 按转换位置计数；
    /// `ManeuverPathWaitingZone` 按入口、释放转换位置计数；`StopLineManeuverGate` 按所引用
    /// 机动门的 Stable ID 排序；`JunctionInternalEdge` 先按边的 Canonical LIR 序号排序，
    /// 再在同一路口内稠密计数。所有规则都不受来源声明排列影响。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回显式关系或派生内部边声明的规范主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前关系没有额外贡献来源；共享内部边只登记规范选定的主要路径来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 信号所有权、程序或控制绑定关系 owner 的有类型身份。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SignalRelationOwner {
    /// 固定时制控制器及其有类型身份。
    SignalController(SignalControllerOrdinal, SignalControllerId),
    /// 控制器 owner-local 相位及其有类型身份。
    SignalPhase(SignalPhaseOrdinal, SignalPhaseId),
    /// 绑定信号组的机动门及其有类型身份。
    ManeuverGate(ManeuverGateOrdinal, ManeuverGateId),
}

impl SignalRelationOwner {
    /// 返回 owner 对应的 Identity v1 实体种类。
    #[must_use]
    pub const fn entity_kind(self) -> EntityKind {
        match self {
            Self::SignalController(_, _) => EntityKind::SignalController,
            Self::SignalPhase(_, _) => EntityKind::SignalPhase,
            Self::ManeuverGate(_, _) => EntityKind::ManeuverGate,
        }
    }
}

/// 一条固定时制信号 owner-local 关系来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct SignalRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a SignalRelationSourceRecord,
}

impl<'a> SignalRelationSourceView<'a> {
    /// 返回关系 owner 的有类型 LIR 序号与稳定标识。
    #[must_use]
    pub const fn owner(&self) -> SignalRelationOwner {
        match self.record.owner {
            SignalRelationOwnerRecord::SignalController(ordinal, stable_id) => {
                SignalRelationOwner::SignalController(ordinal, stable_id)
            }
            SignalRelationOwnerRecord::SignalPhase(ordinal, stable_id) => {
                SignalRelationOwner::SignalPhase(ordinal, stable_id)
            }
            SignalRelationOwnerRecord::ManeuverGate(ordinal, stable_id) => {
                SignalRelationOwner::ManeuverGate(ordinal, stable_id)
            }
        }
    }

    /// 返回控制器成员、程序状态或门绑定的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的零基序号。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回建立该静态信号关系的主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前显式信号关系没有额外贡献来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 一条停车位 owner-local 关系来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct ParkingRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a ParkingRelationSourceRecord,
}

impl<'a> ParkingRelationSourceView<'a> {
    /// 返回拥有区域归属或锚点关系的停车位序号。
    #[must_use]
    pub const fn owner_ordinal(&self) -> ParkingSpaceOrdinal {
        self.record.owner_ordinal
    }

    /// 返回拥有该关系的停车位稳定标识。
    #[must_use]
    pub const fn owner_stable_id(&self) -> ParkingSpaceId {
        self.record.owner_stable_id
    }

    /// 返回区域归属、入口锚点或出口锚点角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一停车位与角色内的零基下标；当前三个角色都只有下标 `0`。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回建立该停车静态关系的主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前显式停车关系没有额外贡献来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 一条停车设施 owner-local 关系来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct ParkingFacilityRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a ParkingFacilityRelationSourceRecord,
}

impl<'a> ParkingFacilityRelationSourceView<'a> {
    /// 返回 owner 停车设施的 LIR 序号。
    #[must_use]
    pub const fn owner_ordinal(&self) -> ParkingFacilityOrdinal {
        self.record.owner_ordinal
    }

    /// 返回 owner 停车设施的稳定标识。
    #[must_use]
    pub const fn owner_stable_id(&self) -> ParkingFacilityId {
        self.record.owner_stable_id
    }

    /// 返回 owner-local 关系的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的零基序号。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回该关系的规范主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前关系没有额外贡献来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 一条参与者流 owner-local 关系来源记录。
#[derive(Clone, Copy)]
pub struct ConflictRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a ConflictRelationSourceRecord,
}

impl<'a> ConflictRelationSourceView<'a> {
    /// 返回 owner 参与者流的 LIR 序号。
    #[must_use]
    pub const fn owner_ordinal(&self) -> ParticipantStreamOrdinal {
        self.record.owner_ordinal
    }

    /// 返回 owner 参与者流的稳定标识。
    #[must_use]
    pub const fn owner_stable_id(&self) -> ParticipantStreamId {
        self.record.owner_stable_id
    }

    /// 返回 owner-local 关系的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的零基序号。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回该关系的规范主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前关系没有额外贡献来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 一条 canonical frame 到车道边或设施带几何的 owner-local 来源记录。
#[derive(Clone, Copy)]
pub struct SpatialRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a SpatialRelationSourceRecord,
}

/// 一段规范中心线点区间到 authoring source segment 的只读来源映射。
#[derive(Clone, Copy)]
pub struct SpatialGeometrySourceRangeView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a SpatialGeometrySourceRangeRecord,
}

impl<'a> SpatialRelationSourceView<'a> {
    /// 返回 owner 规范坐标框架的 LIR 序号。
    #[must_use]
    pub const fn owner_ordinal(&self) -> CanonicalFrameOrdinal {
        self.record.owner_ordinal
    }

    /// 返回 owner 规范坐标框架的稳定标识。
    #[must_use]
    pub const fn owner_stable_id(&self) -> CanonicalFrameId {
        self.record.owner_stable_id
    }

    /// 返回 owner-local 关系的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的零基序号。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回该关系的规范主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 返回逐几何来源范围的伴随来源位置。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        self.source_map.spatial_source_ranges[self.record.source_ranges.as_usize_range()]
            .iter()
            .map(|range| self.source_map.location(&range.source))
    }

    /// 按中心线点顺序返回 authoring source segment 的有类型范围映射。
    pub fn geometry_source_ranges(
        &self,
    ) -> impl ExactSizeIterator<Item = SpatialGeometrySourceRangeView<'a>> + use<'a> {
        let source_map = self.source_map;
        source_map.spatial_source_ranges[self.record.source_ranges.as_usize_range()]
            .iter()
            .map(move |record| SpatialGeometrySourceRangeView { source_map, record })
    }
}

impl<'a> SpatialGeometrySourceRangeView<'a> {
    /// 返回相对于该中心线点表的半开点区间。
    #[must_use]
    pub const fn point_range(&self) -> core::ops::Range<u32> {
        self.record.point_start..self.record.point_end_exclusive
    }

    /// 返回该范围对应的 authoring source segment 序号。
    #[must_use]
    pub const fn source_segment_ordinal(&self) -> u32 {
        self.record.source_segment_ordinal
    }

    /// 返回该范围映射的来源位置。
    #[must_use]
    pub fn source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.source)
    }
}

/// 参与者类别继承或准入规则关系 owner 的有类型身份。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AccessRelationOwner {
    /// 参与者类别及其有类型身份。
    ParticipantClass(ParticipantClassOrdinal, ParticipantClassId),
    /// 当前道路机动车车辆配置及其有类型身份。
    VehicleProfile(VehicleProfileOrdinal, VehicleProfileId),
    /// 准入规则及其有类型身份。
    AccessRule(AccessRuleOrdinal, AccessRuleId),
}

impl AccessRelationOwner {
    /// 返回 owner 对应的 Identity v1 实体种类。
    #[must_use]
    pub const fn entity_kind(self) -> EntityKind {
        match self {
            Self::ParticipantClass(_, _) => EntityKind::ParticipantClass,
            Self::VehicleProfile(_, _) => EntityKind::VehicleProfile,
            Self::AccessRule(_, _) => EntityKind::AccessRule,
        }
    }
}

/// 一条类别继承、规则目标或规则类别选择器的来源视图。
#[derive(Clone, Copy)]
pub struct AccessRelationSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a AccessRelationSourceRecord,
}

impl<'a> AccessRelationSourceView<'a> {
    /// 返回关系 owner 的有类型 LIR 序号与稳定标识。
    #[must_use]
    pub const fn owner(&self) -> AccessRelationOwner {
        match self.record.owner {
            AccessRelationOwnerRecord::ParticipantClass(ordinal, stable_id) => {
                AccessRelationOwner::ParticipantClass(ordinal, stable_id)
            }
            AccessRelationOwnerRecord::VehicleProfile(ordinal, stable_id) => {
                AccessRelationOwner::VehicleProfile(ordinal, stable_id)
            }
            AccessRelationOwnerRecord::AccessRule(ordinal, stable_id) => {
                AccessRelationOwner::AccessRule(ordinal, stable_id)
            }
        }
    }

    /// 返回继承、目标或类别选择器角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回同一 owner 与角色内的规范零基下标。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回关系引用的精确来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 当前显式准入关系没有额外贡献来源。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}

/// 一条 owner-local 下游连接来源记录的只读视图。
#[derive(Clone, Copy)]
pub struct LaneEdgeSuccessorSourceView<'a> {
    source_map: &'a ValidatedSourceMapInput,
    record: &'a LaneEdgeSuccessorSourceRecord,
}

impl<'a> LaneEdgeSuccessorSourceView<'a> {
    /// 返回拥有该关系的稳定实体序号。
    #[must_use]
    pub const fn owner_ordinal(&self) -> LaneEdgeOrdinal {
        self.record.owner_ordinal
    }

    /// 返回拥有该关系的稳定实体标识。
    #[must_use]
    pub const fn owner_stable_id(&self) -> LaneEdgeId {
        self.record.owner_stable_id
    }

    /// 返回 owner-local 关系的有类型角色。
    #[must_use]
    pub const fn role(&self) -> SourceRelationRole {
        self.record.role
    }

    /// 返回本次编译中、同一 owner 与角色内的零基序号。
    #[must_use]
    pub const fn local_index(&self) -> u32 {
        self.record.local_index
    }

    /// 返回显式关系声明的主要来源位置。
    #[must_use]
    pub fn primary_source(&self) -> SourceLocationView<'a> {
        self.source_map.location(&self.record.primary)
    }

    /// 返回生成关系的贡献来源；当前显式 successor 关系没有推导链。
    pub fn contributing_sources(&self) -> impl ExactSizeIterator<Item = SourceLocationView<'a>> {
        core::iter::empty()
    }
}
