//! 中层中间表示（MIR）到已验证规范低层中间表示（Canonical LIR）的冻结阶段。
//!
//! 稳定实体按各自完整 Identity v1 原像字节排序，表下标冻结为有类型逻辑序号；车道
//! 连接、横断面成员、覆盖链、路口路径和派生内部边所有权全部改写为同一 LIR 实例内的
//! 有类型序号。身份
//! 字段和值分别进入连续表与共享字节池；来源位置留给同次编译的源映射伴随数据，不进入
//! LIR 或语义摘要。
//!
//! `LirUnit` 仍是 crate 私有阶段结果。它不是可移植规范制品或静态镜像 ABI；本模块的
//! 语义摘要只用于验证干净编译的确定性，不能冒充后继制品摘要或路网修订摘要。

use core::cmp::Ordering;
use core::ops::{Deref, DerefMut};

use laneflow_static_contract::{
    AccessEffect, AccessRuleOrdinal, AuthoringLaneOrdinal, CanonicalFrameOrdinal,
    ConflictZoneOrdinal, EntityKind, FacilityBandOrdinal, FieldTag, JunctionOrdinal, LaneEdgeId,
    LaneEdgeOrdinal, LaneGroupOrdinal, ManeuverGateOrdinal, ManeuverPathOrdinal, MovementOrdinal,
    ParkingFacilityOrdinal, ParkingSpaceOrdinal, ParticipantClassOrdinal, ParticipantStreamOrdinal,
    RoadCorridorOrdinal, RoadSectionOrdinal, SignalAspect, SignalControllerOrdinal,
    SignalGroupOrdinal, SignalPhaseOrdinal, StopLineOrdinal, VehicleProfileOrdinal,
    WaitingZoneOrdinal,
};

use crate::arena::{ArenaKey, ArenaKeyOverflow, TableRange};
use crate::geometry_profile::GeometryCompilationProfiles;
use crate::ledger::{BoundedVec, Frozen, PassBudget};
use crate::mir::{
    MirAccessRuleKey, MirAuthoringLaneKey, MirCanonicalFrameKey, MirConflictPassage,
    MirConflictZoneKey, MirFacilityBandKey, MirJunctionKey, MirLaneEdgeConnection, MirLaneEdgeKey,
    MirLaneGroupKey, MirManeuverGateKey, MirManeuverPathKey, MirMovementKey, MirParkingFacilityKey,
    MirParkingSpaceKey, MirParticipantClassKey, MirParticipantStreamKey, MirRoadCorridorKey,
    MirRoadSectionKey, MirSignalControllerGroup, MirSignalControllerKey, MirSignalGroupKey,
    MirSignalPhaseKey, MirSignalPhaseState, MirStopLineKey, MirUnit, MirVehicleProfileKey,
    MirWaitingZoneKey,
};
use crate::{CompilationUnit, CompileLimitDimension, Diagnostic, DiagnosticBundle, SourceLocation};

/// 与公开制品版本轴无关的编译器私有摘要域。
const LIR_SEMANTIC_DIGEST_DOMAIN: &[u8] = b"LANEFLOW-COMPILER-LIR-SEMANTIC-V1\0";
/// `ordinal + stable_id + identity_range + length_mm + speed_mm_s + successor_range`。
const LIR_LANE_EDGE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 + 8;
/// `field_tag + value_range`；表归属已经给出实体种类，不在每项重复编码。
const LIR_IDENTITY_FIELD_LOGICAL_BYTES: u64 = 2 + 8;
const LIR_SUCCESSOR_LOGICAL_BYTES: u64 = 4;
const LIR_CORRIDOR_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8;
const LIR_SECTION_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 + 8;
const LIR_LANE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8 + 1 + 4;
const LIR_GROUP_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8;
const LIR_BAND_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4;
const LIR_JUNCTION_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 8;
const LIR_MOVEMENT_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 + 4 + 8 + 2;
const LIR_MANEUVER_PATH_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8 + 8 + 8;
const LIR_STOP_LINE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8;
const LIR_MANEUVER_GATE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 + 4 + 1 + 4;
const LIR_WAITING_ZONE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 + 4 + 4;
const LIR_JUNCTION_INTERNAL_EDGE_LOGICAL_BYTES: u64 = 4 + 4;
const LIR_TYPED_ORDINAL_LOGICAL_BYTES: u64 = 4;
const LIR_SIGNAL_GROUP_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8;
const LIR_SIGNAL_CONTROLLER_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 8 + 8 + 8 + 8;
const LIR_SIGNAL_PHASE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 8 + 8;
const LIR_SIGNAL_PHASE_STATE_LOGICAL_BYTES: u64 = 4 + 1;
const LIR_CONFLICT_ZONE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4;
const LIR_PARTICIPANT_STREAM_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 + 8;
// zone + 两个最大形状 anchor（kind + reference + optional progress）+ 派生 Gate。
const LIR_CONFLICT_PASSAGE_LOGICAL_BYTES: u64 = 4 + (1 + 4 + 1 + 4) * 2 + 4;
const LIR_PARKING_FACILITY_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 8 + 4 + 8 + 8;
const LIR_PARKING_SPACE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 1 + 4 + (4 + 4) * 2 + 4 * 4;
const LIR_PARTICIPANT_CLASS_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 1 + 4 + 4 + 4 + 4;
const LIR_VEHICLE_PROFILE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + 4 + 4 * 7;
const LIR_CANONICAL_FRAME_LOGICAL_BYTES: u64 = 4 + 16 + 8;
const LIR_SPATIAL_GEOMETRY_LOGICAL_BYTES: u64 = 4 + 8 + 8 + 4;
const LIR_FACILITY_BAND_GEOMETRY_LOGICAL_BYTES: u64 = 4 + 4 + 8;
const LIR_CONFLICT_ZONE_REGION_LOGICAL_BYTES: u64 = 4 + 4 + 4 + 4 + 8;
const LIR_CANONICAL_POINT_LOGICAL_BYTES: u64 = 4 * 3;
const LIR_POINT2_LOGICAL_BYTES: u64 = 4 * 2;
const LIR_SPATIAL_SEGMENT_LOGICAL_BYTES: u64 = 4 * 8;
const LIR_DIVERGING_BRANCH_LOGICAL_BYTES: u64 = 4 + 8 + 8 + 4 + 4;
// target 按 tag+ordinal 计；可选 regulation 按 presence、两个必需字符串区间和一个
// 可选来源区间的最大形状计。实际 UTF-8 内容在下方按字节数另行累加。
const LIR_ACCESS_RULE_LOGICAL_BYTES: u64 = 4 + 16 + 8 + (2 + 4) + 1 + 8 + (1 + 4 + 4 + 1 + 4) + 4;
const LIR_CORRIDOR_ELEMENT_LOGICAL_BYTES: u64 = 2 + 4;
const LIR_GEOMETRY_PROFILE_LOGICAL_BYTES: u64 = 2;
const LIR_SEMANTIC_DIGEST_BYTES: u64 = 32;

/// 一项规范身份字段；值位于 `LirUnit::identity_field_bytes` 的连续区间。
pub(crate) struct LirIdentityField {
    /// Identity v1 登记标签；同一实体内严格按登记顺序保存。
    pub(crate) tag: FieldTag,
    /// 字段原始规范字节，不包含标签和长度前缀。
    pub(crate) value_bytes: TableRange<u8>,
}

/// 已冻结的车道图边静态语义。
pub(crate) struct LirLaneEdge {
    pub(crate) design_vehicle: laneflow_static_contract::DesignVehicle,
    /// 此记录在当前 `lane_edges` 表中的有类型逻辑序号。
    pub(crate) ordinal: LaneEdgeOrdinal,
    /// 由同一记录的完整 Identity v1 字段原像派生的稳定标识。
    pub(crate) stable_id: LaneEdgeId,
    /// 此实体在 `identity_fields` 中的完整、规范有序字段区间。
    pub(crate) identity_fields: TableRange<LirIdentityField>,
    /// 交通正本长度，单位为毫米。
    pub(crate) length_mm: u32,
    /// 基础道路限速，单位为毫米每秒。
    pub(crate) speed_limit_mm_s: u32,
    /// 按领域顺序保存的下游边序号区间。
    pub(crate) successors: TableRange<LaneEdgeOrdinal>,
}

mod access;
mod conflict;
mod control;
mod cross_section;
mod diverging_branch;
mod junction;
mod orders;
mod parking;
mod policy;
pub(crate) use policy::LirPolicy;
mod plan;
mod signal;
mod spatial;

#[cfg(test)]
mod tests;

use access::{AccessClassParts, AccessRuleParts};
pub(crate) use access::{LirAccessRule, LirAccessTarget, LirParticipantClass, LirVehicleProfile};
use conflict::ConflictParts;
pub(crate) use conflict::{
    LirConflictPassage, LirConflictZone, LirParticipantStream, LirPathAnchor,
    LirPathAnchorReference,
};
use control::ControlParts;
pub(crate) use control::{LirManeuverGate, LirStopLine, LirWaitingZone};
use cross_section::CrossSectionParts;
pub(crate) use cross_section::{
    LirAuthoringLane, LirCorridorElement, LirFacilityBand, LirLaneGroup, LirRoadCorridor,
    LirRoadSection,
};
pub(crate) use diverging_branch::LirDivergingBranch;
use junction::JunctionParts;
pub(crate) use junction::{LirJunction, LirJunctionInternalEdge, LirManeuverPath, LirMovement};
pub(crate) use orders::{CanonicalOrders, LirEntityOrder, OwnerLocalPermutation};
use parking::ParkingParts;
pub(crate) use parking::{LirParkingFacility, LirParkingSpace};
pub(crate) use plan::{
    LirAccessCounts, LirConflictCounts, LirControlCounts, LirCrossSectionCounts, LirFreezePlan,
    LirJunctionCounts, LirParkingCounts, LirSignalCounts, LirSpatialCounts,
};
use signal::SignalParts;
pub(crate) use signal::{
    LirSignalControl, LirSignalController, LirSignalGroup, LirSignalPhase, LirSignalPhaseState,
};
use spatial::SpatialParts;
pub(crate) use spatial::{
    LirCanonicalFrame, LirCanonicalPoint2F32, LirCanonicalPoint3F32, LirConflictZoneRegion,
    LirFacilityBandGeometry, LirLaneEdgeGeometry, LirSpatialSegment,
};

/// 当前纵向切片冻结出的连续、目标布局中立 LIR 表。
///
/// 每条边的 `ordinal` 必须等于其切片下标；全部身份字段区间和连接区间均落在本实例的
/// 对应平面表内。`controlled_live_bytes` 只统计成功返回后由本结果持有的请求字节；
/// `peak_controlled_live_bytes` 另保存 MIR、冻结暂存区与新输出共存时的阶段峰值。
pub(crate) struct LirUnitStorage {
    pub(crate) minimums: laneflow_static_contract::VehicleMinimums,
    pub(crate) policies: Frozen<LirPolicy>,
    /// `None` 使用两个零 code；道路编辑规范几何使用两个闭合的非零档位 code。
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "consumed by the following artifact emission slice"
        )
    )]
    pub(crate) geometry_profiles: Option<GeometryCompilationProfiles>,
    pub(crate) lane_edges: Frozen<LirLaneEdge>,
    pub(crate) lane_edge_successors: Frozen<LaneEdgeOrdinal>,
    pub(crate) road_corridors: Frozen<LirRoadCorridor>,
    pub(crate) corridor_elements: Frozen<LirCorridorElement>,
    pub(crate) road_sections: Frozen<LirRoadSection>,
    pub(crate) road_section_lanes: Frozen<AuthoringLaneOrdinal>,
    pub(crate) authoring_lanes: Frozen<LirAuthoringLane>,
    pub(crate) authoring_lane_edges: Frozen<LaneEdgeOrdinal>,
    pub(crate) lane_groups: Frozen<LirLaneGroup>,
    pub(crate) lane_group_members: Frozen<AuthoringLaneOrdinal>,
    pub(crate) facility_bands: Frozen<LirFacilityBand>,
    pub(crate) junctions: Frozen<LirJunction>,
    pub(crate) junction_movements: Frozen<MovementOrdinal>,
    pub(crate) movements: Frozen<LirMovement>,
    pub(crate) movement_maneuver_paths: Frozen<ManeuverPathOrdinal>,
    pub(crate) maneuver_paths: Frozen<LirManeuverPath>,
    pub(crate) maneuver_path_edges: Frozen<LaneEdgeOrdinal>,
    pub(crate) junction_internal_edges: Frozen<LirJunctionInternalEdge>,
    pub(crate) stop_lines: Frozen<LirStopLine>,
    pub(crate) maneuver_gates: Frozen<LirManeuverGate>,
    pub(crate) waiting_zones: Frozen<LirWaitingZone>,
    pub(crate) maneuver_path_gates: Frozen<ManeuverGateOrdinal>,
    pub(crate) maneuver_path_waiting_zones: Frozen<WaitingZoneOrdinal>,
    pub(crate) stop_line_maneuver_gates: Frozen<ManeuverGateOrdinal>,
    pub(crate) signal_groups: Frozen<LirSignalGroup>,
    pub(crate) signal_controllers: Frozen<LirSignalController>,
    pub(crate) signal_controller_groups: Frozen<SignalGroupOrdinal>,
    pub(crate) signal_controller_phases: Frozen<SignalPhaseOrdinal>,
    pub(crate) signal_phases: Frozen<LirSignalPhase>,
    pub(crate) signal_phase_states: Frozen<LirSignalPhaseState>,
    pub(crate) signal_group_maneuver_gates: Frozen<ManeuverGateOrdinal>,
    pub(crate) conflict_zones: Frozen<LirConflictZone>,
    pub(crate) participant_streams: Frozen<LirParticipantStream>,
    pub(crate) conflict_passages: Frozen<LirConflictPassage>,
    pub(crate) parking_facilities: Frozen<LirParkingFacility>,
    pub(crate) parking_spaces: Frozen<LirParkingSpace>,
    pub(crate) parking_facility_spaces: Frozen<ParkingSpaceOrdinal>,
    pub(crate) parking_facility_virtual_entries: Frozen<parking::LirParkingLaneAnchor>,
    pub(crate) parking_facility_virtual_exits: Frozen<parking::LirParkingLaneAnchor>,
    pub(crate) participant_classes: Frozen<LirParticipantClass>,
    pub(crate) vehicle_profiles: Frozen<LirVehicleProfile>,
    pub(crate) canonical_frames: Frozen<LirCanonicalFrame>,
    pub(crate) lane_edge_geometries: Frozen<LirLaneEdgeGeometry>,
    pub(crate) facility_band_geometries: Frozen<LirFacilityBandGeometry>,
    pub(crate) conflict_zone_regions: Frozen<LirConflictZoneRegion>,
    pub(crate) canonical_points: Frozen<LirCanonicalPoint3F32>,
    pub(crate) conflict_region_points: Frozen<LirCanonicalPoint2F32>,
    pub(crate) spatial_segments: Frozen<LirSpatialSegment>,
    /// 分流邻接关系，由其余各表求出；计入 LIR 记录数，不计入语义摘要。
    pub(crate) diverging_branches: Frozen<LirDivergingBranch>,
    pub(crate) diverging_branch_edges: Frozen<LaneEdgeOrdinal>,
    pub(crate) access_rules: Frozen<LirAccessRule>,
    pub(crate) access_rule_participant_classes: Frozen<ParticipantClassOrdinal>,
    pub(crate) identity_fields: Frozen<LirIdentityField>,
    pub(crate) identity_field_bytes: Frozen<u8>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) semantic_digest: [u8; 32],
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) lir_record_count: u64,
    pub(crate) output_bytes: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) controlled_live_bytes: u64,
}

/// Canonical LIR 表与记录内嵌载荷授予的唯一输出所有者。
pub(crate) struct LirUnit {
    storage: crate::ledger::PayloadOwned<LirUnitStorage>,
}

impl Deref for LirUnit {
    type Target = LirUnitStorage;

    fn deref(&self) -> &Self::Target {
        &self.storage
    }
}

impl DerefMut for LirUnit {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.storage
    }
}

impl LirUnit {
    /// 接收由已冻结各表求出的分流邻接关系，记录数与输出字节随之增加。
    pub(crate) fn set_diverging_branches(
        &mut self,
        branches: crate::diverging_branch::DivergingBranches,
    ) {
        let total = |count: usize, record: u64| {
            u64::try_from(count).map_or(u64::MAX, |count| count.saturating_mul(record))
        };
        self.lir_record_count = self
            .lir_record_count
            .saturating_add(total(branches.rows.len(), 1))
            .saturating_add(total(branches.edges.len(), 1));
        self.output_bytes = self
            .output_bytes
            .saturating_add(total(
                branches.rows.len(),
                LIR_DIVERGING_BRANCH_LOGICAL_BYTES,
            ))
            .saturating_add(total(branches.edges.len(), LIR_TYPED_ORDINAL_LOGICAL_BYTES));
        self.controlled_live_bytes = self
            .controlled_live_bytes
            .saturating_add(branches.rows.granted_bytes())
            .saturating_add(branches.edges.granted_bytes());
        self.diverging_branches = branches.rows;
        self.diverging_branch_edges = branches.edges;
    }

    #[cfg(test)]
    pub(crate) fn inner_payload_bytes(&self) -> u64 {
        self.storage.payload_bytes()
    }

    /// 返回点转交宿主：各表与内嵌载荷的授予逐项转交，之后不再受账本约束。
    pub(crate) fn transfer_to_host(&mut self) {
        macro_rules! transfer {
            ($($table:ident),* $(,)?) => {
                $(self.$table.transfer_to_host();)*
            };
        }
        transfer!(
            policies,
            lane_edges,
            lane_edge_successors,
            road_corridors,
            corridor_elements,
            road_sections,
            road_section_lanes,
            authoring_lanes,
            authoring_lane_edges,
            lane_groups,
            lane_group_members,
            facility_bands,
            junctions,
            junction_movements,
            movements,
            movement_maneuver_paths,
            maneuver_paths,
            maneuver_path_edges,
            junction_internal_edges,
            stop_lines,
            maneuver_gates,
            waiting_zones,
            maneuver_path_gates,
            maneuver_path_waiting_zones,
            stop_line_maneuver_gates,
            signal_groups,
            signal_controllers,
            signal_controller_groups,
            signal_controller_phases,
            signal_phases,
            signal_phase_states,
            signal_group_maneuver_gates,
            conflict_zones,
            participant_streams,
            conflict_passages,
            parking_facilities,
            parking_spaces,
            parking_facility_spaces,
            parking_facility_virtual_entries,
            parking_facility_virtual_exits,
            participant_classes,
            vehicle_profiles,
            canonical_frames,
            lane_edge_geometries,
            facility_band_geometries,
            conflict_zone_regions,
            canonical_points,
            conflict_region_points,
            spatial_segments,
            diverging_branches,
            diverging_branch_edges,
            access_rules,
            access_rule_participant_classes,
            identity_fields,
            identity_field_bytes,
        );
        self.storage.transfer_payload_to_host();
    }
}

/// LIR 与冻结源映射所需的全部临时阶段排列。
pub(crate) struct LirFreezeOutput {
    pub(crate) lir: LirUnit,
    pub(crate) lane_edges: LirEntityOrder<MirLaneEdgeKey, LaneEdgeOrdinal>,
    pub(crate) lane_edge_successors: OwnerLocalPermutation<MirLaneEdgeConnection>,
    pub(crate) road_corridors: LirEntityOrder<MirRoadCorridorKey, RoadCorridorOrdinal>,
    pub(crate) road_sections: LirEntityOrder<MirRoadSectionKey, RoadSectionOrdinal>,
    pub(crate) authoring_lanes: LirEntityOrder<MirAuthoringLaneKey, AuthoringLaneOrdinal>,
    pub(crate) lane_groups: LirEntityOrder<MirLaneGroupKey, LaneGroupOrdinal>,
    pub(crate) facility_bands: LirEntityOrder<MirFacilityBandKey, FacilityBandOrdinal>,
    pub(crate) junctions: LirEntityOrder<MirJunctionKey, JunctionOrdinal>,
    pub(crate) movements: LirEntityOrder<MirMovementKey, MovementOrdinal>,
    pub(crate) maneuver_paths: LirEntityOrder<MirManeuverPathKey, ManeuverPathOrdinal>,
    pub(crate) canonical_mir_internal_edge_order: Frozen<u32>,
    pub(crate) stop_lines: LirEntityOrder<MirStopLineKey, StopLineOrdinal>,
    pub(crate) maneuver_gates: LirEntityOrder<MirManeuverGateKey, ManeuverGateOrdinal>,
    pub(crate) waiting_zones: LirEntityOrder<MirWaitingZoneKey, WaitingZoneOrdinal>,
    pub(crate) signal_groups: LirEntityOrder<MirSignalGroupKey, SignalGroupOrdinal>,
    pub(crate) signal_controllers: LirEntityOrder<MirSignalControllerKey, SignalControllerOrdinal>,
    pub(crate) signal_phases: LirEntityOrder<MirSignalPhaseKey, SignalPhaseOrdinal>,
    pub(crate) signal_controller_groups: OwnerLocalPermutation<MirSignalControllerGroup>,
    pub(crate) signal_phase_states: OwnerLocalPermutation<MirSignalPhaseState>,
    pub(crate) conflict_zones: LirEntityOrder<MirConflictZoneKey, ConflictZoneOrdinal>,
    pub(crate) participant_streams:
        LirEntityOrder<MirParticipantStreamKey, ParticipantStreamOrdinal>,
    pub(crate) conflict_passages: OwnerLocalPermutation<MirConflictPassage>,
    pub(crate) parking_facilities: LirEntityOrder<MirParkingFacilityKey, ParkingFacilityOrdinal>,
    pub(crate) parking_spaces: LirEntityOrder<MirParkingSpaceKey, ParkingSpaceOrdinal>,
    pub(crate) participant_classes: LirEntityOrder<MirParticipantClassKey, ParticipantClassOrdinal>,
    pub(crate) vehicle_profiles: LirEntityOrder<MirVehicleProfileKey, VehicleProfileOrdinal>,
    pub(crate) canonical_frames: LirEntityOrder<MirCanonicalFrameKey, CanonicalFrameOrdinal>,
    pub(crate) access_rules: LirEntityOrder<MirAccessRuleKey, AccessRuleOrdinal>,
}

impl LirFreezeOutput {
    /// 取出 LIR，释放只服务源映射冻结的规范排列并归还其授予。
    pub(crate) fn into_lir(self) -> LirUnit {
        let Self { lir, .. } = self;
        lir
    }
}

/// 各领域冻结共享的环境：只读 MIR 与规范排列、可变的身份字段暂存，以及编译资源上限和主来源位置。
pub(super) struct FreezeEnv<'a> {
    pub mir: &'a MirUnit,
    pub orders: &'a CanonicalOrders,
    pub identity_fields: &'a mut BoundedVec<LirIdentityField>,
    pub identity_field_bytes: &'a mut BoundedVec<u8>,
    pub limits: &'a crate::CompileProfile,
    pub primary_span: Option<SourceLocation>,
    pub pass: &'a PassBudget<'a>,
    pub payloads: &'a mut crate::ledger::PayloadGrant,
}

impl FreezeEnv<'_> {
    /// 把冻结计划计数换算为可分配容量；计数超出目标平台 `usize` 范围时返回序号溢出诊断。
    pub(super) fn capacity(&self, count: u64) -> Result<usize, DiagnosticBundle> {
        LirFreezePlan::capacity(count, self.limits, self.primary_span.clone())
    }

    /// 以本编译遍授予创建可容纳 `count` 个元素的空序列。
    pub(super) fn vec<T>(&self, count: u64) -> Result<BoundedVec<T>, DiagnosticBundle> {
        Ok(self.pass.vec(self.capacity(count)?)?)
    }

    /// 以本编译遍授予创建长度为 `len`、每项为 `value` 的暂存序列。
    pub(super) fn filled<T: Clone>(
        &self,
        len: usize,
        value: T,
    ) -> Result<BoundedVec<T>, DiagnosticBundle> {
        let mut items = self.pass.vec(len)?;
        items.resize(len, value)?;
        Ok(items)
    }
}

/// 将全部 MIR 引用重映射到规范 LIR 序号，并原子冻结连续只读表。
///
/// 排序键是 Identity v1 完整原像的逐字节顺序，而不是 `StableId128` 或普通字符串
/// 顺序。每种实体分别比较其登记字段的编码片段；字段长度采用 `u32_le`，父项稳定标识
/// 使用固定 16 字节原值，与规范编码器保持一致。
///
/// # Errors
///
/// 当 LIR 记录数、阶段暂存字节、输出字节、编译器控制存续字节或有类型 `u32` 边界超过
/// 所选资源配置档时，返回结构化资源诊断且不返回部分 LIR。
#[cfg(test)]
pub(crate) fn freeze_lir(
    unit: &CompilationUnit,
    mir: &MirUnit,
) -> Result<LirFreezeOutput, DiagnosticBundle> {
    let ledger = crate::ledger::Ledger::new(unit.limits.operation_budget());
    let _inputs = ledger.adopt(
        unit.controlled_live_bytes
            .saturating_add(mir.controlled_live_bytes),
    );
    freeze_lir_in(unit, mir, &ledger)
}

/// 在编译账本上冻结 LIR；账本已计入编译单元与 MIR 的存续。
pub(crate) fn freeze_lir_in(
    unit: &CompilationUnit,
    mir: &MirUnit,
    ledger: &crate::ledger::Ledger,
) -> Result<LirFreezeOutput, DiagnosticBundle> {
    let plan = LirFreezePlan::analyze(mir);
    let pass = plan.check_limits(unit, mir, ledger)?;
    let primary_span = mir.modules.first().map(|module| module.source_span.clone());
    let mut payloads = pass.payloads(plan.inner_payload_bytes)?;

    let edge_capacity =
        LirFreezePlan::capacity(plan.lane_edge_count, &unit.limits, primary_span.clone())?;
    let successor_capacity =
        LirFreezePlan::capacity(plan.successor_count, &unit.limits, primary_span.clone())?;
    let identity_field_capacity = LirFreezePlan::capacity(
        plan.identity_field_count,
        &unit.limits,
        primary_span.clone(),
    )?;
    let identity_byte_capacity = usize::try_from(plan.identity_field_byte_count)
        .map_err(|_| output_overflow(&unit.limits, primary_span.clone()))?;

    let orders = CanonicalOrders::build(mir, &plan, &unit.limits, primary_span.clone(), &pass)?;

    let mut lane_edges = pass.vec(edge_capacity)?;
    let mut successors = pass.vec(successor_capacity)?;
    let mut lane_edge_successor_mir_rows =
        pass.vec::<ArenaKey<MirLaneEdgeConnection>>(successor_capacity)?;
    let mut identity_fields = pass.vec(identity_field_capacity)?;
    let mut identity_field_bytes = pass.vec(identity_byte_capacity)?;
    for mir_key in orders.lane_edges.stage_keys_in_lir_order().iter().copied() {
        let edge = &mir.lane_edges[mir_key.index()];
        let namespace = &mir.modules[edge.module.index()].authoring_namespace_id;
        let identity_start = identity_fields.len();
        push_identity_field(
            &mut identity_fields,
            &mut identity_field_bytes,
            FieldTag::AuthoringNamespaceId,
            namespace.as_bytes(),
            &unit.limits,
            primary_span.clone(),
        )?;
        push_identity_field(
            &mut identity_fields,
            &mut identity_field_bytes,
            FieldTag::LaneEdgeKey,
            edge.stable_key.as_bytes(),
            &unit.limits,
            primary_span.clone(),
        )?;

        let successor_start = successors.len();
        let successor_row_start = lane_edge_successor_mir_rows.len();
        lane_edge_successor_mir_rows.try_extend(edge.connections.as_usize_range().map(
            |index| {
                ArenaKey::from_raw(
                    u32::try_from(index)
                        .expect("MIR relation range precheck proved row index fits u32"),
                )
            },
        ))?;
        lane_edge_successor_mir_rows[successor_row_start..].sort_unstable_by_key(|row| {
            orders
                .lane_edges
                .ordinal(mir.lane_edge_connections[row.index()].target)
        });
        successors.try_extend(
            lane_edge_successor_mir_rows[successor_row_start..]
                .iter()
                .map(|row| {
                    orders
                        .lane_edges
                        .ordinal(mir.lane_edge_connections[row.index()].target)
                }),
        )?;
        debug_assert!(
            successors[successor_start..]
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "LaneEdge successor sets must be strictly ordered by target typed ordinal"
        );
        let ordinal = orders.lane_edges.ordinal(mir_key);
        lane_edges.push(LirLaneEdge {
            design_vehicle: edge.design_vehicle,
            ordinal,
            stable_id: edge.stable_id,
            identity_fields: TableRange::try_from_usize(
                identity_start,
                identity_fields.len().saturating_sub(identity_start),
            )
            .map_err(|overflow| table_overflow(overflow, &unit.limits, primary_span.clone()))?,
            length_mm: edge.length_mm,
            speed_limit_mm_s: edge.speed_limit_mm_s,
            successors: TableRange::try_from_usize(
                successor_start,
                successors.len().saturating_sub(successor_start),
            )
            .map_err(|overflow| table_overflow(overflow, &unit.limits, primary_span.clone()))?,
        })?;
    }

    let mut env = FreezeEnv {
        mir,
        orders: &orders,
        identity_fields: &mut identity_fields,
        identity_field_bytes: &mut identity_field_bytes,
        limits: &unit.limits,
        primary_span: primary_span.clone(),
        pass: &pass,
        payloads: &mut payloads,
    };
    let cross_section = cross_section::freeze(&mut env, &plan.cross_section)?;
    let junction = junction::freeze(&mut env, &plan.junction)?;
    let control = control::freeze(&mut env, &plan.control)?;
    let signal = signal::freeze(&mut env, &plan.signal)?;
    let conflict = conflict::freeze(&mut env, &plan.conflict)?;
    let parking = parking::freeze(&mut env, &plan.parking)?;
    let access_classes = access::freeze_classes(&mut env, &plan.access)?;
    let spatial = spatial::freeze(&mut env, &plan.spatial)?;
    let access_rules = access::freeze_rules(&mut env, &plan.access)?;
    let policies = policy::freeze(&mut env)?;
    drop(env);
    let CrossSectionParts {
        road_corridors,
        corridor_elements,
        road_sections,
        road_section_lanes,
        authoring_lanes,
        authoring_lane_edges,
        lane_groups,
        lane_group_members,
        facility_bands,
    } = cross_section;
    let JunctionParts {
        junctions,
        junction_movements,
        movements,
        movement_maneuver_paths,
        mut maneuver_paths,
        maneuver_path_edges,
        maneuver_path_gates,
        maneuver_path_waiting_zones,
        junction_internal_edges,
        canonical_mir_internal_edge_order,
    } = junction;
    let ControlParts {
        stop_lines,
        stop_line_maneuver_gates,
        maneuver_gates,
        waiting_zones,
    } = control;
    let SignalParts {
        signal_groups,
        signal_group_maneuver_gates,
        signal_controllers,
        signal_controller_groups,
        signal_controller_phases,
        signal_phases,
        signal_phase_states,
        signal_controller_group_mir_rows,
        signal_phase_state_mir_rows,
    } = signal;
    let ConflictParts {
        conflict_zones,
        participant_streams,
        conflict_passages,
        conflict_passage_mir_rows,
    } = conflict;
    for stream in &participant_streams {
        if conflict_passages[stream.passages.as_usize_range()]
            .iter()
            .any(|p| p.coverage.origin == laneflow_static_contract::PassageOrigin::Tool)
        {
            maneuver_paths[stream.maneuver_path.index()].has_tool_coverage = true;
        }
    }
    let ParkingParts {
        parking_facilities,
        parking_facility_spaces,
        parking_spaces,
        parking_facility_virtual_entries,
        parking_facility_virtual_exits,
    } = parking;
    let AccessClassParts {
        participant_classes,
        vehicle_profiles,
    } = access_classes;
    let SpatialParts {
        canonical_frames,
        lane_edge_geometries,
        facility_band_geometries,
        conflict_zone_regions,
        canonical_points,
        conflict_region_points,
        spatial_segments,
    } = spatial;
    let AccessRuleParts {
        access_rules,
        access_rule_participant_classes,
    } = access_rules;

    debug_assert_eq!(lane_edges.len(), edge_capacity);
    debug_assert_eq!(successors.len(), successor_capacity);
    debug_assert_eq!(identity_fields.len(), identity_field_capacity);
    debug_assert_eq!(identity_field_bytes.len(), identity_byte_capacity);
    let geometry_profiles = mir.geometry_profiles;
    let mut storage = LirUnitStorage {
        minimums: mir.minimums,
        policies: policies.freeze()?,
        geometry_profiles,
        lane_edges: lane_edges.freeze()?,
        lane_edge_successors: successors.freeze()?,
        road_corridors: road_corridors.freeze()?,
        corridor_elements: corridor_elements.freeze()?,
        road_sections: road_sections.freeze()?,
        road_section_lanes: road_section_lanes.freeze()?,
        authoring_lanes: authoring_lanes.freeze()?,
        authoring_lane_edges: authoring_lane_edges.freeze()?,
        lane_groups: lane_groups.freeze()?,
        lane_group_members: lane_group_members.freeze()?,
        facility_bands: facility_bands.freeze()?,
        junctions: junctions.freeze()?,
        junction_movements: junction_movements.freeze()?,
        movements: movements.freeze()?,
        movement_maneuver_paths: movement_maneuver_paths.freeze()?,
        maneuver_paths: maneuver_paths.freeze()?,
        maneuver_path_edges: maneuver_path_edges.freeze()?,
        junction_internal_edges: junction_internal_edges.freeze()?,
        stop_lines: stop_lines.freeze()?,
        maneuver_gates: maneuver_gates.freeze()?,
        waiting_zones: waiting_zones.freeze()?,
        maneuver_path_gates: maneuver_path_gates.freeze()?,
        maneuver_path_waiting_zones: maneuver_path_waiting_zones.freeze()?,
        stop_line_maneuver_gates: stop_line_maneuver_gates.freeze()?,
        signal_groups: signal_groups.freeze()?,
        signal_controllers: signal_controllers.freeze()?,
        signal_controller_groups: signal_controller_groups.freeze()?,
        signal_controller_phases: signal_controller_phases.freeze()?,
        signal_phases: signal_phases.freeze()?,
        signal_phase_states: signal_phase_states.freeze()?,
        signal_group_maneuver_gates: signal_group_maneuver_gates.freeze()?,
        conflict_zones: conflict_zones.freeze()?,
        participant_streams: participant_streams.freeze()?,
        conflict_passages: conflict_passages.freeze()?,
        parking_facilities: parking_facilities.freeze()?,
        parking_spaces: parking_spaces.freeze()?,
        parking_facility_spaces: parking_facility_spaces.freeze()?,
        parking_facility_virtual_entries: parking_facility_virtual_entries.freeze()?,
        parking_facility_virtual_exits: parking_facility_virtual_exits.freeze()?,
        participant_classes: participant_classes.freeze()?,
        vehicle_profiles: vehicle_profiles.freeze()?,
        canonical_frames: canonical_frames.freeze()?,
        lane_edge_geometries: lane_edge_geometries.freeze()?,
        facility_band_geometries: facility_band_geometries.freeze()?,
        conflict_zone_regions: conflict_zone_regions.freeze()?,
        canonical_points: canonical_points.freeze()?,
        conflict_region_points: conflict_region_points.freeze()?,
        spatial_segments: spatial_segments.freeze()?,
        diverging_branches: Frozen::default(),
        diverging_branch_edges: Frozen::default(),
        access_rules: access_rules.freeze()?,
        access_rule_participant_classes: access_rule_participant_classes.freeze()?,
        identity_fields: identity_fields.freeze()?,
        identity_field_bytes: identity_field_bytes.freeze()?,
        semantic_digest: [0; 32],
        lir_record_count: plan.lir_record_count,
        output_bytes: plan.output_bytes,
        controlled_live_bytes: plan.output_owned_bytes,
    };
    storage.semantic_digest = digest_tables(&storage, false);
    let lir = LirUnit {
        storage: payloads.finish(storage)?,
    };
    let output = LirFreezeOutput {
        lir,
        lane_edges: orders.lane_edges,
        lane_edge_successors: OwnerLocalPermutation::from_rows(lane_edge_successor_mir_rows)?,
        road_corridors: orders.road_corridors,
        road_sections: orders.road_sections,
        authoring_lanes: orders.authoring_lanes,
        lane_groups: orders.lane_groups,
        facility_bands: orders.facility_bands,
        junctions: orders.junctions,
        movements: orders.movements,
        maneuver_paths: orders.maneuver_paths,
        canonical_mir_internal_edge_order: canonical_mir_internal_edge_order.freeze()?,
        stop_lines: orders.stop_lines,
        maneuver_gates: orders.maneuver_gates,
        waiting_zones: orders.waiting_zones,
        signal_groups: orders.signal_groups,
        signal_controllers: orders.signal_controllers,
        signal_phases: orders.signal_phases,
        signal_controller_groups: OwnerLocalPermutation::from_rows(
            signal_controller_group_mir_rows,
        )?,
        signal_phase_states: OwnerLocalPermutation::from_rows(signal_phase_state_mir_rows)?,
        conflict_zones: orders.conflict_zones,
        participant_streams: orders.participant_streams,
        conflict_passages: OwnerLocalPermutation::from_rows(conflict_passage_mir_rows)?,
        parking_facilities: orders.parking_facilities,
        parking_spaces: orders.parking_spaces,
        participant_classes: orders.participant_classes,
        vehicle_profiles: orders.vehicle_profiles,
        canonical_frames: orders.canonical_frames,
        access_rules: orders.access_rules,
    };
    // 编译遍结束：LIR 各表、内嵌载荷与跨入源映射冻结的规范排列转为输出存续；其余暂存
    // 已随各领域冻结返回而释放。
    pass.finish(plan.retained_bytes)?;
    Ok(output)
}

/// 比较两个 `LaneEdge` 的完整 Identity v1 原像，而不物化拼接缓冲区。
fn compare_identity_v1(mir: &MirUnit, left: MirLaneEdgeKey, right: MirLaneEdgeKey) -> Ordering {
    let left_edge = &mir.lane_edges[left.index()];
    let right_edge = &mir.lane_edges[right.index()];
    let left_namespace = mir.modules[left_edge.module.index()]
        .authoring_namespace_id
        .as_bytes();
    let right_namespace = mir.modules[right_edge.module.index()]
        .authoring_namespace_id
        .as_bytes();

    // magic、encoding version、kind、field count 和字段标签对同种实体完全相同；每个
    // 变长字段在原像中都是 `u32_le(length) || value`，因此只比较这些差异片段即可得到
    // 与完整编码逐字节比较完全相同的顺序。
    compare_lane_edge_identity_fields(
        left_namespace,
        left_edge.stable_key.as_bytes(),
        right_namespace,
        right_edge.stable_key.as_bytes(),
    )
}

fn compare_lane_edge_identity_fields(
    left_namespace: &[u8],
    left_key: &[u8],
    right_namespace: &[u8],
    right_key: &[u8],
) -> Ordering {
    compare_length_prefixed(left_namespace, right_namespace)
        .then_with(|| compare_length_prefixed(left_key, right_key))
}

fn compare_length_prefixed(left: &[u8], right: &[u8]) -> Ordering {
    let left_length = u32::try_from(left.len())
        .expect("source validation proved Identity v1 field length fits u32");
    let right_length = u32::try_from(right.len())
        .expect("source validation proved Identity v1 field length fits u32");
    left_length
        .to_le_bytes()
        .cmp(&right_length.to_le_bytes())
        .then_with(|| left.cmp(right))
}

fn compare_identity_parts(
    left_namespace: &str,
    left_key: &str,
    left_parent: Option<&[u8; 16]>,
    right_namespace: &str,
    right_key: &str,
    right_parent: Option<&[u8; 16]>,
) -> Ordering {
    compare_length_prefixed(left_namespace.as_bytes(), right_namespace.as_bytes())
        .then_with(|| compare_length_prefixed(left_key.as_bytes(), right_key.as_bytes()))
        .then_with(|| left_parent.cmp(&right_parent))
}

fn dense_mir_keys<K>(
    pass: &PassBudget<'_>,
    count: usize,
) -> Result<BoundedVec<ArenaKey<K>>, DiagnosticBundle> {
    let mut keys = pass.vec(count)?;
    keys.try_extend((0..count).map(|index| {
        ArenaKey::from_raw(
            u32::try_from(index).expect("LIR precheck proved MIR table length fits u32"),
        )
    }))?;
    Ok(keys)
}

fn ordinal_mapping<K, O: Copy, E>(
    pass: &PassBudget<'_>,
    count: usize,
    canonical_order: &[ArenaKey<K>],
    make_ordinal: fn(usize) -> Result<O, E>,
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> Result<BoundedVec<O>, DiagnosticBundle> {
    let first = make_ordinal(0).map_err(|_| ordinal_overflow(limits, primary_span.clone()))?;
    let mut mapping = pass.vec(count)?;
    mapping.resize(count, first)?;
    for (index, mir_key) in canonical_order.iter().copied().enumerate() {
        mapping[mir_key.index()] =
            make_ordinal(index).map_err(|_| ordinal_overflow(limits, primary_span.clone()))?;
    }
    Ok(mapping)
}

fn relation_range<T>(
    start: usize,
    end: usize,
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> Result<TableRange<T>, DiagnosticBundle> {
    TableRange::try_from_usize(start, end.saturating_sub(start))
        .map_err(|overflow| table_overflow(overflow, limits, primary_span))
}

#[allow(clippy::too_many_arguments)]
fn push_lir_identity(
    fields: &mut BoundedVec<LirIdentityField>,
    bytes: &mut BoundedVec<u8>,
    key_tag: FieldTag,
    namespace: &str,
    stable_key: &str,
    parent: Option<(FieldTag, &[u8; 16])>,
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> Result<TableRange<LirIdentityField>, DiagnosticBundle> {
    let start = fields.len();
    push_identity_field(
        fields,
        bytes,
        FieldTag::AuthoringNamespaceId,
        namespace.as_bytes(),
        limits,
        primary_span.clone(),
    )?;
    push_identity_field(
        fields,
        bytes,
        key_tag,
        stable_key.as_bytes(),
        limits,
        primary_span.clone(),
    )?;
    if let Some((tag, value)) = parent {
        push_identity_field(fields, bytes, tag, value, limits, primary_span.clone())?;
    }
    relation_range(start, fields.len(), limits, primary_span)
}

fn identity_field_byte_count(mir: &MirUnit) -> u64 {
    let mut total = mir.policies.iter().fold(0_u64, |n, p| {
        n.saturating_add(p.value.namespace.len() as u64)
            .saturating_add(p.value.key.len() as u64)
    });
    let add = |total: &mut u64, module_index: usize, stable_key: &str, has_parent: bool| {
        *total = total
            .saturating_add(
                u64::try_from(mir.modules[module_index].authoring_namespace_id.len())
                    .unwrap_or(u64::MAX),
            )
            .saturating_add(u64::try_from(stable_key.len()).unwrap_or(u64::MAX))
            .saturating_add(if has_parent { 16 } else { 0 });
    };
    for edge in &mir.lane_edges {
        add(&mut total, edge.module.index(), &edge.stable_key, false);
    }
    for corridor in &mir.road_corridors {
        add(
            &mut total,
            corridor.module.index(),
            &corridor.stable_key,
            false,
        );
    }
    for section in &mir.road_sections {
        add(
            &mut total,
            section.module.index(),
            &section.stable_key,
            true,
        );
    }
    for lane in &mir.authoring_lanes {
        add(&mut total, lane.module.index(), &lane.stable_key, true);
    }
    for group in &mir.lane_groups {
        add(&mut total, group.module.index(), &group.stable_key, true);
    }
    for band in &mir.facility_bands {
        add(&mut total, band.module.index(), &band.stable_key, true);
    }
    for junction in &mir.junctions {
        add(
            &mut total,
            junction.module.index(),
            &junction.stable_key,
            false,
        );
    }
    for movement in &mir.movements {
        add(
            &mut total,
            movement.module.index(),
            &movement.stable_key,
            true,
        );
        total = total
            .saturating_add(
                u64::try_from(movement.directed_entry_approach_key.len()).unwrap_or(u64::MAX),
            )
            .saturating_add(
                u64::try_from(movement.directed_exit_approach_key.len()).unwrap_or(u64::MAX),
            );
    }
    for path in &mir.maneuver_paths {
        // ManeuverPath identity has three fixed StableId128 parents: Movement、entry 与 exit。
        add(&mut total, path.module.index(), &path.stable_key, false);
        total = total.saturating_add(16_u64.saturating_mul(3));
    }
    for stop_line in &mir.stop_lines {
        add(
            &mut total,
            stop_line.module.index(),
            &stop_line.stable_key,
            false,
        );
    }
    for gate in &mir.maneuver_gates {
        add(&mut total, gate.module.index(), &gate.stable_key, true);
    }
    for waiting in &mir.waiting_zones {
        add(
            &mut total,
            waiting.module.index(),
            &waiting.stable_key,
            true,
        );
    }
    for group in &mir.signal_groups {
        add(&mut total, group.module.index(), &group.stable_key, false);
    }
    for controller in &mir.signal_controllers {
        add(
            &mut total,
            controller.module.index(),
            &controller.stable_key,
            false,
        );
    }
    for phase in &mir.signal_phases {
        add(&mut total, phase.module.index(), &phase.stable_key, true);
    }
    for zone in &mir.conflict_zones {
        add(&mut total, zone.module.index(), &zone.stable_key, true);
    }
    for stream in &mir.participant_streams {
        add(&mut total, stream.module.index(), &stream.stable_key, true);
    }
    for area in &mir.parking_facilities {
        add(&mut total, area.module.index(), &area.stable_key, false);
    }
    for space in &mir.parking_spaces {
        add(&mut total, space.module.index(), &space.stable_key, false);
    }
    for participant_class in &mir.participant_classes {
        add(
            &mut total,
            participant_class.module.index(),
            &participant_class.stable_key,
            false,
        );
    }
    for profile in &mir.vehicle_profiles {
        add(
            &mut total,
            profile.module.index(),
            &profile.stable_key,
            false,
        );
    }
    for frame in &mir.canonical_frames {
        add(&mut total, frame.module.index(), &frame.stable_key, false);
    }
    for rule in &mir.access_rules {
        add(&mut total, rule.module.index(), &rule.stable_key, false);
    }
    total
}

fn push_identity_field(
    fields: &mut BoundedVec<LirIdentityField>,
    bytes: &mut BoundedVec<u8>,
    tag: FieldTag,
    value: &[u8],
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> Result<(), DiagnosticBundle> {
    let start = bytes.len();
    bytes.extend_from_slice(value)?;
    let value_bytes = TableRange::try_from_usize(start, value.len())
        .map_err(|_| output_overflow(limits, primary_span))?;
    fields.push(LirIdentityField { tag, value_bytes })?;
    Ok(())
}

// 证明只依赖规范表。来源拼写、内存地址和证明本身都不能进入原像。
pub(crate) fn passage_tool_key(version: &str, rule: u32) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("LaneFlow LFRE passage tool and rule v1");
    hash.update(&rule.to_le_bytes());
    hash.update(version.as_bytes());
    *hash.finalize().as_bytes()
}

pub(crate) fn bind_passages(key: [u8; 32], digest: [u8; 32]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("LaneFlow LFRE passage proof v1");
    hash.update(&key);
    hash.update(&digest);
    *hash.finalize().as_bytes()
}

pub(crate) fn passage_digest(lir: &LirUnitStorage) -> [u8; 32] {
    digest_tables(lir, true)
}

fn digest_tables(lir: &LirUnitStorage, proof: bool) -> [u8; 32] {
    semantic_digest(
        proof,
        lir.minimums,
        &lir.policies,
        lir.geometry_profiles,
        &lir.lane_edges,
        &lir.lane_edge_successors,
        &lir.road_corridors,
        &lir.corridor_elements,
        &lir.road_sections,
        &lir.road_section_lanes,
        &lir.authoring_lanes,
        &lir.authoring_lane_edges,
        &lir.lane_groups,
        &lir.lane_group_members,
        &lir.facility_bands,
        &lir.junctions,
        &lir.junction_movements,
        &lir.movements,
        &lir.movement_maneuver_paths,
        &lir.maneuver_paths,
        &lir.maneuver_path_edges,
        &lir.junction_internal_edges,
        &lir.stop_lines,
        &lir.maneuver_gates,
        &lir.waiting_zones,
        &lir.maneuver_path_gates,
        &lir.maneuver_path_waiting_zones,
        &lir.stop_line_maneuver_gates,
        &lir.signal_groups,
        &lir.signal_controllers,
        &lir.signal_controller_groups,
        &lir.signal_controller_phases,
        &lir.signal_phases,
        &lir.signal_phase_states,
        &lir.signal_group_maneuver_gates,
        &lir.conflict_zones,
        &lir.participant_streams,
        &lir.conflict_passages,
        &lir.parking_facilities,
        &lir.parking_spaces,
        &lir.parking_facility_spaces,
        &lir.parking_facility_virtual_entries,
        &lir.parking_facility_virtual_exits,
        &lir.participant_classes,
        &lir.vehicle_profiles,
        &lir.canonical_frames,
        &lir.lane_edge_geometries,
        &lir.facility_band_geometries,
        &lir.conflict_zone_regions,
        &lir.canonical_points,
        &lir.conflict_region_points,
        &lir.spatial_segments,
        &lir.access_rules,
        &lir.access_rule_participant_classes,
        &lir.identity_fields,
        &lir.identity_field_bytes,
    )
}

// 两种原像共用同一套表及其顺序，逐张更新，避免遗漏对侧几何、新增路径或关联。
#[allow(clippy::too_many_arguments)]
fn semantic_digest(
    proof: bool,
    minimums: laneflow_static_contract::VehicleMinimums,
    policies: &[LirPolicy],
    geometry_profiles: Option<GeometryCompilationProfiles>,
    edges: &[LirLaneEdge],
    successors: &[LaneEdgeOrdinal],
    corridors: &[LirRoadCorridor],
    corridor_elements: &[LirCorridorElement],
    sections: &[LirRoadSection],
    section_lanes: &[AuthoringLaneOrdinal],
    lanes: &[LirAuthoringLane],
    lane_edges: &[LaneEdgeOrdinal],
    groups: &[LirLaneGroup],
    group_members: &[AuthoringLaneOrdinal],
    bands: &[LirFacilityBand],
    junctions: &[LirJunction],
    junction_movements: &[MovementOrdinal],
    movements: &[LirMovement],
    movement_maneuver_paths: &[ManeuverPathOrdinal],
    maneuver_paths: &[LirManeuverPath],
    maneuver_path_edges: &[LaneEdgeOrdinal],
    junction_internal_edges: &[LirJunctionInternalEdge],
    stop_lines: &[LirStopLine],
    maneuver_gates: &[LirManeuverGate],
    waiting_zones: &[LirWaitingZone],
    maneuver_path_gates: &[ManeuverGateOrdinal],
    maneuver_path_waiting_zones: &[WaitingZoneOrdinal],
    stop_line_maneuver_gates: &[ManeuverGateOrdinal],
    signal_groups: &[LirSignalGroup],
    signal_controllers: &[LirSignalController],
    signal_controller_groups: &[SignalGroupOrdinal],
    signal_controller_phases: &[SignalPhaseOrdinal],
    signal_phases: &[LirSignalPhase],
    signal_phase_states: &[LirSignalPhaseState],
    signal_group_maneuver_gates: &[ManeuverGateOrdinal],
    conflict_zones: &[LirConflictZone],
    participant_streams: &[LirParticipantStream],
    conflict_passages: &[LirConflictPassage],
    parking_facilities: &[LirParkingFacility],
    parking_spaces: &[LirParkingSpace],
    parking_facility_spaces: &[ParkingSpaceOrdinal],
    parking_facility_virtual_entries: &[parking::LirParkingLaneAnchor],
    parking_facility_virtual_exits: &[parking::LirParkingLaneAnchor],
    participant_classes: &[LirParticipantClass],
    vehicle_profiles: &[LirVehicleProfile],
    canonical_frames: &[LirCanonicalFrame],
    lane_edge_geometries: &[LirLaneEdgeGeometry],
    facility_band_geometries: &[LirFacilityBandGeometry],
    conflict_zone_regions: &[LirConflictZoneRegion],
    canonical_points: &[LirCanonicalPoint3F32],
    conflict_region_points: &[LirCanonicalPoint2F32],
    spatial_segments: &[LirSpatialSegment],
    access_rules: &[LirAccessRule],
    access_rule_participant_classes: &[ParticipantClassOrdinal],
    identity_fields: &[LirIdentityField],
    identity_field_bytes: &[u8],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    if proof {
        hasher.update(b"LANEFLOW-LFRE-PASSAGES-V2\0");
    } else {
        hasher.update(LIR_SEMANTIC_DIGEST_DOMAIN);
        hash_u32(&mut hasher, minimums.front_mm);
        hash_u32(&mut hasher, minimums.rear_mm);
    }
    policy::hash(&mut hasher, policies);
    let profile_codes = geometry_profiles.map_or([0, 0], |profiles| {
        [profiles.accuracy as u8, profiles.direction as u8]
    });
    hasher.update(&profile_codes);
    hash_u32(&mut hasher, EntityKind::LaneEdge.code().into());
    hash_u32(
        &mut hasher,
        u32::try_from(edges.len()).expect("LIR edge count was validated before allocation"),
    );
    for edge in edges {
        if !proof {
            hash_design_vehicle(&mut hasher, edge.design_vehicle);
        }
        hash_u32(&mut hasher, edge.ordinal.raw());
        hasher.update(edge.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            edge.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, edge.length_mm);
        hash_u32(&mut hasher, edge.speed_limit_mm_s);
        hash_u32(&mut hasher, edge.successors.len());
        for successor in &successors[edge.successors.as_usize_range()] {
            hash_u32(&mut hasher, successor.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::RoadCorridor.code().into());
    hash_u32(&mut hasher, corridors.len().try_into().unwrap_or(u32::MAX));
    for corridor in corridors {
        hash_u32(&mut hasher, corridor.ordinal.raw());
        hasher.update(corridor.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            corridor.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, corridor.reference_section.raw());
        hash_u32(&mut hasher, corridor.elements.len());
        for element in &corridor_elements[corridor.elements.as_usize_range()] {
            match element {
                LirCorridorElement::RoadSection(ordinal) => {
                    hasher.update(&EntityKind::RoadSection.code().to_le_bytes());
                    hash_u32(&mut hasher, ordinal.raw());
                }
                LirCorridorElement::FacilityBand(ordinal) => {
                    hasher.update(&EntityKind::FacilityBand.code().to_le_bytes());
                    hash_u32(&mut hasher, ordinal.raw());
                }
            }
        }
    }
    hash_u32(&mut hasher, EntityKind::RoadSection.code().into());
    hash_u32(&mut hasher, sections.len().try_into().unwrap_or(u32::MAX));
    for section in sections {
        hash_u32(&mut hasher, section.ordinal.raw());
        hasher.update(section.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            section.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, section.road_corridor.raw());
        hash_bytes(&mut hasher, section.kind_id.as_bytes());
        hash_u32(&mut hasher, section.lanes.len());
        for lane in &section_lanes[section.lanes.as_usize_range()] {
            hash_u32(&mut hasher, lane.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::AuthoringLane.code().into());
    hash_u32(&mut hasher, lanes.len().try_into().unwrap_or(u32::MAX));
    for lane in lanes {
        hash_u32(&mut hasher, lane.ordinal.raw());
        hasher.update(lane.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            lane.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, lane.road_section.raw());
        hash_u32(&mut hasher, lane.edge_chain.len());
        for edge in &lane_edges[lane.edge_chain.as_usize_range()] {
            hash_u32(&mut hasher, edge.raw());
        }
        match lane.lane_group {
            Some(group) => {
                hasher.update(&[1]);
                hash_u32(&mut hasher, group.raw());
            }
            None => {
                hasher.update(&[0]);
            }
        }
    }
    hash_u32(&mut hasher, EntityKind::LaneGroup.code().into());
    hash_u32(&mut hasher, groups.len().try_into().unwrap_or(u32::MAX));
    for group in groups {
        hash_u32(&mut hasher, group.ordinal.raw());
        hasher.update(group.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            group.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, group.road_section.raw());
        hash_u32(&mut hasher, group.members.len());
        for lane in &group_members[group.members.as_usize_range()] {
            hash_u32(&mut hasher, lane.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::FacilityBand.code().into());
    hash_u32(&mut hasher, bands.len().try_into().unwrap_or(u32::MAX));
    for band in bands {
        hash_u32(&mut hasher, band.ordinal.raw());
        hasher.update(band.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            band.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, band.road_corridor.raw());
        hash_bytes(&mut hasher, band.kind_id.as_bytes());
    }
    hash_u32(&mut hasher, EntityKind::Junction.code().into());
    hash_u32(&mut hasher, junctions.len().try_into().unwrap_or(u32::MAX));
    for junction in junctions {
        hash_u32(&mut hasher, junction.ordinal.raw());
        hasher.update(junction.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            junction.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, junction.movements.len());
        for movement in &junction_movements[junction.movements.as_usize_range()] {
            hash_u32(&mut hasher, movement.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::Movement.code().into());
    hash_u32(&mut hasher, movements.len().try_into().unwrap_or(u32::MAX));
    for movement in movements {
        hash_u32(&mut hasher, movement.ordinal.raw());
        hasher.update(movement.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            movement.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, movement.junction.raw());
        hash_bytes(&mut hasher, movement.directed_entry_approach_key.as_bytes());
        hash_bytes(&mut hasher, movement.directed_exit_approach_key.as_bytes());
        hasher.update(&[u8::from(movement.turn_direction.is_some())]);
        if let Some(direction) = movement.turn_direction {
            hasher.update(&[direction.code()]);
        }
        hash_u32(&mut hasher, movement.maneuver_paths.len());
        for path in &movement_maneuver_paths[movement.maneuver_paths.as_usize_range()] {
            hash_u32(&mut hasher, path.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::ManeuverPath.code().into());
    hash_u32(
        &mut hasher,
        maneuver_paths.len().try_into().unwrap_or(u32::MAX),
    );
    for path in maneuver_paths {
        if !proof {
            hash_design_vehicle(&mut hasher, path.design_vehicle);
        } else {
            // 工具担保还覆盖每一对省略的冲突。已有工具通行段的路径用其所保范围
            // 的交集（各范围与归属在下方逐一绑定）。没有工具记录则只担保本次
            // 实际的矩形族，不能从缺行或另一条路径的范围推导。总长不影响此证明。
            hasher.update(&[u8::from(path.has_tool_coverage)]);
            if !path.has_tool_coverage {
                hash_u32(&mut hasher, path.design_vehicle.width_mm);
                hash_u32(&mut hasher, minimums.front_mm);
                hash_u32(&mut hasher, path.design_vehicle.front_mm);
                hash_u32(&mut hasher, minimums.rear_mm);
                hash_u32(&mut hasher, path.design_vehicle.rear_mm);
            }
        }
        hash_u32(&mut hasher, path.ordinal.raw());
        hasher.update(path.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            path.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, path.movement.raw());
        hash_u32(&mut hasher, path.edges.len());
        for edge in &maneuver_path_edges[path.edges.as_usize_range()] {
            hash_u32(&mut hasher, edge.raw());
        }
        hash_u32(&mut hasher, path.maneuver_gates.len());
        for gate in &maneuver_path_gates[path.maneuver_gates.as_usize_range()] {
            hash_u32(&mut hasher, gate.raw());
        }
        hash_u32(&mut hasher, path.waiting_zones.len());
        for waiting in &maneuver_path_waiting_zones[path.waiting_zones.as_usize_range()] {
            hash_u32(&mut hasher, waiting.raw());
        }
    }
    // internal-role 表是由全路径闭包验证出的规范关系，必须参与摘要；否则角色冲突或路径
    // 内部结构变化可能被一个只观察实体身份的摘要漏掉。
    hash_u32(
        &mut hasher,
        junction_internal_edges.len().try_into().unwrap_or(u32::MAX),
    );
    for relation in junction_internal_edges {
        hash_u32(&mut hasher, relation.edge.raw());
        hash_u32(&mut hasher, relation.junction.raw());
    }
    hash_u32(&mut hasher, EntityKind::StopLine.code().into());
    hash_u32(&mut hasher, stop_lines.len().try_into().unwrap_or(u32::MAX));
    for stop_line in stop_lines {
        hash_u32(&mut hasher, stop_line.ordinal.raw());
        hasher.update(stop_line.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            stop_line.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, stop_line.lane_edge.raw());
        hash_u32(&mut hasher, stop_line.maneuver_gates.len());
        for gate in &stop_line_maneuver_gates[stop_line.maneuver_gates.as_usize_range()] {
            hash_u32(&mut hasher, gate.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::ManeuverGate.code().into());
    hash_u32(
        &mut hasher,
        maneuver_gates.len().try_into().unwrap_or(u32::MAX),
    );
    for gate in maneuver_gates {
        hash_u32(&mut hasher, gate.ordinal.raw());
        hasher.update(gate.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            gate.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, gate.maneuver_path.raw());
        hash_u32(&mut hasher, gate.transition_index);
        hash_u32(&mut hasher, gate.stop_line.raw());
        match gate.signal_control {
            LirSignalControl::Group(group) => {
                hasher.update(&[1]);
                hash_u32(&mut hasher, group.raw());
            }
            LirSignalControl::None => {
                hasher.update(&[0]);
            }
        }
    }
    hash_u32(&mut hasher, EntityKind::WaitingZone.code().into());
    hash_u32(
        &mut hasher,
        waiting_zones.len().try_into().unwrap_or(u32::MAX),
    );
    for waiting in waiting_zones {
        hash_u32(&mut hasher, waiting.ordinal.raw());
        hasher.update(waiting.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            waiting.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, waiting.maneuver_path.raw());
        hash_u32(&mut hasher, waiting.entry_gate.raw());
        hash_u32(&mut hasher, waiting.release_gate.raw());
        hash_u32(&mut hasher, waiting.max_occupancy);
    }
    hash_u32(&mut hasher, EntityKind::SignalGroup.code().into());
    hash_u32(
        &mut hasher,
        signal_groups.len().try_into().unwrap_or(u32::MAX),
    );
    for group in signal_groups {
        hash_u32(&mut hasher, group.ordinal.raw());
        hasher.update(group.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            group.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, group.controller.raw());
        hash_u32(&mut hasher, group.maneuver_gates.len());
        for gate in &signal_group_maneuver_gates[group.maneuver_gates.as_usize_range()] {
            hash_u32(&mut hasher, gate.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::SignalController.code().into());
    hash_u32(
        &mut hasher,
        signal_controllers.len().try_into().unwrap_or(u32::MAX),
    );
    for controller in signal_controllers {
        hash_u32(&mut hasher, controller.ordinal.raw());
        hasher.update(controller.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            controller.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hasher.update(&controller.offset_ms.to_le_bytes());
        hasher.update(&controller.cycle_duration_ms.to_le_bytes());
        hash_u32(&mut hasher, controller.signal_groups.len());
        for group in &signal_controller_groups[controller.signal_groups.as_usize_range()] {
            hash_u32(&mut hasher, group.raw());
        }
        hash_u32(&mut hasher, controller.phases.len());
        for phase in &signal_controller_phases[controller.phases.as_usize_range()] {
            hash_u32(&mut hasher, phase.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::SignalPhase.code().into());
    hash_u32(
        &mut hasher,
        signal_phases.len().try_into().unwrap_or(u32::MAX),
    );
    for phase in signal_phases {
        hash_u32(&mut hasher, phase.ordinal.raw());
        hasher.update(phase.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            phase.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, phase.controller.raw());
        hasher.update(&phase.duration_ms.to_le_bytes());
        hash_u32(&mut hasher, phase.states.len());
        for state in &signal_phase_states[phase.states.as_usize_range()] {
            hash_u32(&mut hasher, state.signal_group.raw());
            hasher.update(&[signal_aspect_digest_code(state.aspect)]);
        }
    }
    hash_u32(&mut hasher, EntityKind::ConflictZone.code().into());
    hash_u32(
        &mut hasher,
        conflict_zones.len().try_into().unwrap_or(u32::MAX),
    );
    for zone in conflict_zones {
        hash_u32(&mut hasher, zone.ordinal.raw());
        hasher.update(zone.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            zone.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, zone.junction.raw());
    }
    hash_u32(&mut hasher, EntityKind::ParticipantStream.code().into());
    hash_u32(
        &mut hasher,
        participant_streams.len().try_into().unwrap_or(u32::MAX),
    );
    for stream in participant_streams {
        hash_u32(&mut hasher, stream.ordinal.raw());
        hasher.update(stream.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            stream.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, stream.junction.raw());
        hash_u32(&mut hasher, stream.maneuver_path.raw());
        hash_u32(&mut hasher, stream.passages.len());
        for passage in &conflict_passages[stream.passages.as_usize_range()] {
            let c = passage.coverage;
            for n in [
                c.width_mm,
                c.front_mm[0],
                c.front_mm[1],
                c.rear_mm[0],
                c.rear_mm[1],
            ] {
                hash_u32(&mut hasher, n);
            }
            // 每一侧的担保类型也要绑定，不能把未经工具验证的另一侧改标为已证明。
            hasher.update(&[c.origin as u8]);
            hash_u32(&mut hasher, passage.conflict_zone.raw());
            hash_path_anchor(&mut hasher, passage.entry);
            hash_path_anchor(&mut hasher, passage.exit);
            hash_u32(&mut hasher, passage.admission_gate.raw());
        }
    }
    hash_u32(&mut hasher, EntityKind::ParkingFacility.code().into());
    hash_u32(
        &mut hasher,
        parking_facilities.len().try_into().unwrap_or(u32::MAX),
    );
    for area in parking_facilities {
        hash_u32(&mut hasher, area.ordinal.raw());
        hasher.update(area.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            area.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, area.parking_spaces.len());
        for space in &parking_facility_spaces[area.parking_spaces.as_usize_range()] {
            hash_u32(&mut hasher, space.raw());
        }
        hash_u32(&mut hasher, area.virtual_capacity);
        for anchors in [
            &parking_facility_virtual_entries[area.virtual_entries.as_usize_range()],
            &parking_facility_virtual_exits[area.virtual_exits.as_usize_range()],
        ] {
            hash_u32(&mut hasher, anchors.len().try_into().unwrap_or(u32::MAX));
            for anchor in anchors {
                hash_u32(&mut hasher, anchor.lane_edge.raw());
                hash_u32(&mut hasher, anchor.progress_mm);
            }
        }
    }
    hash_u32(&mut hasher, EntityKind::ParkingSpace.code().into());
    hash_u32(
        &mut hasher,
        parking_spaces.len().try_into().unwrap_or(u32::MAX),
    );
    for space in parking_spaces {
        hash_u32(&mut hasher, space.ordinal.raw());
        hasher.update(space.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            space.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_optional_ordinal(
            &mut hasher,
            space.parking_facility.map(ParkingFacilityOrdinal::raw),
        );
        for anchor in [space.entry, space.exit] {
            hash_u32(&mut hasher, anchor.lane_edge.raw());
            hash_u32(&mut hasher, anchor.progress_mm);
        }
        hasher.update(&space.geometry.lateral_offset_mm.to_le_bytes());
        hasher.update(
            &space
                .geometry
                .heading_offset_radians
                .to_bits()
                .to_le_bytes(),
        );
        hash_u32(&mut hasher, space.geometry.length_mm);
        hash_u32(&mut hasher, space.geometry.width_mm);
    }
    hash_u32(&mut hasher, EntityKind::ParticipantClass.code().into());
    hash_u32(
        &mut hasher,
        participant_classes.len().try_into().unwrap_or(u32::MAX),
    );
    for participant_class in participant_classes {
        hash_u32(&mut hasher, participant_class.ordinal.raw());
        hasher.update(participant_class.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            participant_class.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_optional_ordinal(
            &mut hasher,
            participant_class.parent.map(ParticipantClassOrdinal::raw),
        );
        hash_u32(&mut hasher, participant_class.depth);
        hash_u32(&mut hasher, participant_class.subtree_enter);
        hash_u32(&mut hasher, participant_class.subtree_exit);
    }
    hash_u32(&mut hasher, EntityKind::VehicleProfile.code().into());
    hash_u32(
        &mut hasher,
        vehicle_profiles.len().try_into().unwrap_or(u32::MAX),
    );
    for profile in vehicle_profiles {
        hash_u32(&mut hasher, profile.ordinal.raw());
        hasher.update(profile.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            profile.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        hash_u32(&mut hasher, profile.participant_class.raw());
        hash_u32(&mut hasher, profile.length_mm);
        hash_u32(&mut hasher, profile.desired_speed_mm_s);
        hash_u32(&mut hasher, profile.min_gap_mm);
        for value in [
            profile.time_headway_seconds,
            profile.max_acceleration_meters_per_second_squared,
            profile.comfortable_deceleration_meters_per_second_squared,
            profile.emergency_deceleration_meters_per_second_squared,
        ] {
            hasher.update(&value.to_bits().to_le_bytes());
        }
        hasher.update(&crate::vehicle_geometry::canonical_words(profile.geometry));
    }
    hash_u32(&mut hasher, EntityKind::CanonicalFrame.code().into());
    hash_u32(
        &mut hasher,
        canonical_frames.len().try_into().unwrap_or(u32::MAX),
    );
    for frame in canonical_frames {
        hash_u32(&mut hasher, frame.ordinal.raw());
        hasher.update(frame.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            frame.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
    }
    hash_u32(
        &mut hasher,
        lane_edge_geometries.len().try_into().unwrap_or(u32::MAX),
    );
    for geometry in lane_edge_geometries {
        hash_u32(&mut hasher, geometry.canonical_frame.raw());
        hasher.update(&geometry.arc_length_meters.to_bits().to_le_bytes());
        hash_u32(&mut hasher, geometry.points.len());
        for point in &canonical_points[geometry.points.as_usize_range()] {
            for component in [point.x, point.y, point.z] {
                hasher.update(&component.to_bits().to_le_bytes());
            }
        }
        hash_u32(&mut hasher, geometry.segments.len());
        for segment in &spatial_segments[geometry.segments.as_usize_range()] {
            for value in [segment.length_meters, segment.cumulative_end_meters]
                .into_iter()
                .chain(segment.tangent)
                .chain(segment.up)
            {
                hasher.update(&value.to_bits().to_le_bytes());
            }
        }
    }
    hash_u32(
        &mut hasher,
        facility_band_geometries
            .len()
            .try_into()
            .unwrap_or(u32::MAX),
    );
    for geometry in facility_band_geometries {
        hash_u32(&mut hasher, geometry.facility_band.raw());
        hash_u32(&mut hasher, geometry.canonical_frame.raw());
        hash_u32(&mut hasher, geometry.points.len());
        for point in &canonical_points[geometry.points.as_usize_range()] {
            for component in [point.x, point.y, point.z] {
                hasher.update(&component.to_bits().to_le_bytes());
            }
        }
    }
    hash_u32(
        &mut hasher,
        conflict_zone_regions.len().try_into().unwrap_or(u32::MAX),
    );
    for region in conflict_zone_regions {
        hash_u32(&mut hasher, region.conflict_zone.raw());
        hash_u32(&mut hasher, region.canonical_frame.raw());
        hasher.update(&region.min_y.to_bits().to_le_bytes());
        hasher.update(&region.max_y.to_bits().to_le_bytes());
        hash_u32(&mut hasher, region.ring_xz.len());
        for point in &conflict_region_points[region.ring_xz.as_usize_range()] {
            hasher.update(&point.x.to_bits().to_le_bytes());
            hasher.update(&point.z.to_bits().to_le_bytes());
        }
    }
    hash_u32(&mut hasher, EntityKind::AccessRule.code().into());
    hash_u32(
        &mut hasher,
        access_rules.len().try_into().unwrap_or(u32::MAX),
    );
    for rule in access_rules {
        hash_u32(&mut hasher, rule.ordinal.raw());
        hasher.update(rule.stable_id.as_untyped().as_bytes());
        hash_identity(
            &mut hasher,
            rule.identity_fields,
            identity_fields,
            identity_field_bytes,
        );
        match rule.target {
            LirAccessTarget::LaneEdge(target) => {
                hasher.update(&EntityKind::LaneEdge.code().to_le_bytes());
                hash_u32(&mut hasher, target.raw());
            }
            LirAccessTarget::LaneGroup(target) => {
                hasher.update(&EntityKind::LaneGroup.code().to_le_bytes());
                hash_u32(&mut hasher, target.raw());
            }
            LirAccessTarget::RoadSection(target) => {
                hasher.update(&EntityKind::RoadSection.code().to_le_bytes());
                hash_u32(&mut hasher, target.raw());
            }
            LirAccessTarget::ManeuverPath(target) => {
                hasher.update(&EntityKind::ManeuverPath.code().to_le_bytes());
                hash_u32(&mut hasher, target.raw());
            }
        }
        hasher.update(&[access_effect_digest_code(rule.effect)]);
        hash_u32(&mut hasher, rule.participant_classes.len());
        for participant_class in
            &access_rule_participant_classes[rule.participant_classes.as_usize_range()]
        {
            hash_u32(&mut hasher, participant_class.raw());
        }
        match &rule.regulation {
            Some(regulation) => {
                hasher.update(&[1]);
                hash_bytes(&mut hasher, regulation.jurisdiction.as_bytes());
                hash_bytes(&mut hasher, regulation.version.as_bytes());
                match &regulation.source {
                    Some(source) => {
                        hasher.update(&[1]);
                        hash_bytes(&mut hasher, source.as_bytes());
                    }
                    None => {
                        hasher.update(&[0]);
                    }
                }
            }
            None => {
                hasher.update(&[0]);
            }
        }
        hasher.update(&rule.priority.to_le_bytes());
    }
    for (ordinal, geometry) in lane_edge_geometries.iter().enumerate() {
        if let Some(edge) = &geometry.station {
            hasher.update(b"station-edge\0");
            hash_u32(
                &mut hasher,
                u32::try_from(ordinal).expect("admitted edge ordinal"),
            );
            for v in [edge.origin, edge.corridor_length, edge.start] {
                hasher.update(&v.to_le_bytes());
            }
            hash_u32(&mut hasher, edge.origin_error_mm);
            hash_u32(&mut hasher, edge.start_error);
            hash_u32(
                &mut hasher,
                edge.spans.len().try_into().expect("admitted station spans"),
            );
            for span in &edge.spans {
                hasher.update(&span.station.to_le_bytes());
                hasher.update(&span.progress.to_le_bytes());
                for v in [
                    span.station_error,
                    span.canonical_error,
                    span.travel_error,
                    span.rate,
                    span.cumulative.to_bits(),
                ] {
                    hash_u32(&mut hasher, v);
                }
            }
        }
    }
    for geometry in facility_band_geometries {
        if let Some(band) = geometry.station {
            hasher.update(b"station-band\0");
            hash_u32(&mut hasher, geometry.facility_band.raw());
            for offset in band.offsets_mm {
                hasher.update(&offset.to_le_bytes());
            }
            hash_u32(&mut hasher, band.lateral_error);
        }
    }
    *hasher.finalize().as_bytes()
}

#[allow(unreachable_patterns)]
fn signal_aspect_digest_code(aspect: SignalAspect) -> u8 {
    match aspect {
        SignalAspect::Red => 1,
        SignalAspect::Yellow => 2,
        SignalAspect::Green => 3,
        _ => unreachable!("compiler received an unsupported SignalAspect variant"),
    }
}

fn access_effect_digest_code(effect: AccessEffect) -> u8 {
    match effect {
        AccessEffect::Allow => 1,
        AccessEffect::Deny => 2,
        _ => unreachable!("compiler received an unsupported AccessEffect variant"),
    }
}

fn hash_optional_ordinal(hasher: &mut blake3::Hasher, value: Option<u32>) {
    match value {
        Some(value) => {
            hasher.update(&[1]);
            hash_u32(hasher, value);
        }
        None => {
            hasher.update(&[0]);
        }
    }
}

fn hash_path_anchor(hasher: &mut blake3::Hasher, anchor: LirPathAnchor) {
    match anchor.reference {
        LirPathAnchorReference::Gate(gate) => {
            hasher.update(&[0]);
            hash_u32(hasher, gate.raw());
        }
        LirPathAnchorReference::EdgeBoundary(boundary_index) => {
            hasher.update(&[1]);
            hash_u32(hasher, boundary_index);
        }
        LirPathAnchorReference::Interior { path_edge_index } => {
            hasher.update(&[2]);
            hash_u32(hasher, path_edge_index);
        }
    }
    hash_optional_ordinal(hasher, anchor.progress_mm);
}

fn hash_identity(
    hasher: &mut blake3::Hasher,
    range: TableRange<LirIdentityField>,
    identity_fields: &[LirIdentityField],
    identity_field_bytes: &[u8],
) {
    hash_u32(hasher, range.len());
    for field in &identity_fields[range.as_usize_range()] {
        hasher.update(&field.tag.code().to_le_bytes());
        hash_u32(hasher, field.value_bytes.len());
        hasher.update(&identity_field_bytes[field.value_bytes.as_usize_range()]);
    }
}

fn hash_bytes(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hash_u32(hasher, bytes.len().try_into().unwrap_or(u32::MAX));
    hasher.update(bytes);
}

fn hash_u32(hasher: &mut blake3::Hasher, value: u32) {
    hasher.update(&value.to_le_bytes());
}

pub(crate) fn table_overflow(
    _: ArenaKeyOverflow,
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> DiagnosticBundle {
    ordinal_overflow(limits, primary_span)
}

fn ordinal_overflow(
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> DiagnosticBundle {
    DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
        CompileLimitDimension::LirRecordCount,
        limits
            .source_limits()
            .get(crate::SourceProcessingDimension::LirRecordCount),
        u64::from(u32::MAX) + 1,
        primary_span,
        None,
    ))
}

fn output_overflow(
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> DiagnosticBundle {
    // 输出字节无法表示时，其存续必然超出宿主预算，按宿主预算维度报告。
    DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
        CompileLimitDimension::CompilerControlledLiveBytes,
        limits
            .operation_budget()
            .get(crate::OperationResourceDimension::CompilerControlledLiveBytes),
        u64::MAX,
        primary_span,
        None,
    ))
}

/// 对每个 LIR 稳定实体表展开 `$apply!(实体种类, 记录表)`。
macro_rules! for_each_lir_entity_table {
    ($lir:expr, $apply:ident) => {
        $apply!(
            laneflow_static_contract::EntityKind::RoadCorridor,
            $lir.road_corridors
        );
        $apply!(
            laneflow_static_contract::EntityKind::RoadSection,
            $lir.road_sections
        );
        $apply!(
            laneflow_static_contract::EntityKind::AuthoringLane,
            $lir.authoring_lanes
        );
        $apply!(
            laneflow_static_contract::EntityKind::LaneEdge,
            $lir.lane_edges
        );
        $apply!(
            laneflow_static_contract::EntityKind::Junction,
            $lir.junctions
        );
        $apply!(
            laneflow_static_contract::EntityKind::Movement,
            $lir.movements
        );
        $apply!(
            laneflow_static_contract::EntityKind::ManeuverPath,
            $lir.maneuver_paths
        );
        $apply!(
            laneflow_static_contract::EntityKind::ManeuverGate,
            $lir.maneuver_gates
        );
        $apply!(
            laneflow_static_contract::EntityKind::WaitingZone,
            $lir.waiting_zones
        );
        $apply!(
            laneflow_static_contract::EntityKind::StopLine,
            $lir.stop_lines
        );
        $apply!(
            laneflow_static_contract::EntityKind::SignalGroup,
            $lir.signal_groups
        );
        $apply!(
            laneflow_static_contract::EntityKind::SignalController,
            $lir.signal_controllers
        );
        $apply!(
            laneflow_static_contract::EntityKind::SignalPhase,
            $lir.signal_phases
        );
        $apply!(
            laneflow_static_contract::EntityKind::ParkingFacility,
            $lir.parking_facilities
        );
        $apply!(
            laneflow_static_contract::EntityKind::ParkingSpace,
            $lir.parking_spaces
        );
        $apply!(
            laneflow_static_contract::EntityKind::LaneGroup,
            $lir.lane_groups
        );
        $apply!(
            laneflow_static_contract::EntityKind::FacilityBand,
            $lir.facility_bands
        );
        $apply!(
            laneflow_static_contract::EntityKind::ParticipantClass,
            $lir.participant_classes
        );
        $apply!(
            laneflow_static_contract::EntityKind::AccessRule,
            $lir.access_rules
        );
        $apply!(
            laneflow_static_contract::EntityKind::VehicleProfile,
            $lir.vehicle_profiles
        );
        $apply!(
            laneflow_static_contract::EntityKind::ConflictZone,
            $lir.conflict_zones
        );
        $apply!(
            laneflow_static_contract::EntityKind::CanonicalFrame,
            $lir.canonical_frames
        );
        $apply!(
            laneflow_static_contract::EntityKind::ParticipantStream,
            $lir.participant_streams
        );
    };
}
pub(crate) use for_each_lir_entity_table;

fn hash_design_vehicle(
    hasher: &mut blake3::Hasher,
    value: laneflow_static_contract::DesignVehicle,
) {
    for item in [
        value.width_mm,
        value.front_mm,
        value.rear_mm,
        value.length_mm,
    ] {
        hash_u32(hasher, item);
    }
}
