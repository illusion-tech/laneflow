//! Typed AST 到高层中间表示（HIR）的符号解析阶段。
//!
//! 输入 [`CompilationUnit`] 已闭合模块导入图并冻结依赖优先顺序。本阶段据此建立连续
//! 模块表与分实体符号表，把 `(module namespace, typed entity address)` 引用解析为阶段私有
//! `u32` 键，并保留来源位置供后续诊断/源映射使用。声明先全部登记、再统一解析引用，
//! 因此前向引用和自环合法；横断面子阶段在派生子实体身份前证明唯一所有者树，路口
//! 子阶段则闭合父子身份、完整机动路径与内部边角色。
//!
//! HIR 表顺序是规范顺序：模块沿用编译单元顺序，模块内声明按稳定键排序，导入和连接
//! 也使用已显式规范化的序列。`HashMap` 仅作查找，绝不能通过迭代哈希表决定诊断或
//! 后续布局。所有键、区间和类型均为 crate 私有，不能跨阶段或进入持久制品。
//!
//! 构建前的记录数统计与内存/限额预检由 [`plan`] 子模块承接；本模块保留编排、共享定义、
//! 领域 façade 再导出与原子装配。

mod base;
mod plan;

mod access;
mod conflict;
mod control;
mod cross_section;
mod design_vehicle;
mod junction;
mod parking;
mod policy;
mod signal;
mod spatial;
pub(crate) use policy::HirPolicy;

#[cfg(test)]
mod tests;

use crate::arena::{ArenaKey, ArenaKeyOverflow};
use crate::declaration::{LaneEdgeDeclaration, TypedAstDeclaration};
use crate::geometry_profile::GeometryCompilationProfiles;
use crate::ledger::{BoundedVec, PassBudget};
use crate::{CompilationUnit, CompileLimitDimension, Diagnostic, DiagnosticBundle, SourceLocation};

use base::{
    CanonicalLaneEdgeSource, HirBase, SymbolTable, derive_identity, register_owner,
    resolve_reference,
};
pub(crate) use base::{HirImport, HirLaneEdge, HirLaneEdgeReference, HirModule};
use plan::{
    AccessCounts, ConflictCounts, ControlCounts, CrossSectionCounts, HirBuildPlan, JunctionCounts,
    ParkingCounts, SignalCounts, SpatialCounts,
};

pub(crate) use access::{
    HirAccessRule, HirAccessRuleParticipantClass, HirAccessTarget, HirParticipantClass,
    HirVehicleProfile,
};
pub(crate) use conflict::{
    HirConflictPassage, HirConflictZone, HirConflictZoneStream, HirParticipantStream,
    HirPathAnchor, HirPathAnchorReference,
};
pub(crate) use control::{
    HirManeuverGate, HirManeuverPathGate, HirManeuverPathWaitingZone, HirStopLine,
    HirStopLineManeuverGate, HirWaitingZone,
};
pub(crate) use cross_section::{
    HirAuthoringLane, HirAuthoringLaneEdge, HirCorridorElement, HirFacilityBand, HirLaneGroup,
    HirLaneGroupMember, HirRoadCorridor, HirRoadSection,
};
pub(crate) use junction::{
    HirJunction, HirJunctionInternalEdge, HirJunctionMovement, HirManeuverPath,
    HirManeuverPathEdge, HirMovement, HirMovementManeuverPath,
};
pub(crate) use parking::{
    HirParkingFacility, HirParkingFacilitySpace, HirParkingLaneAnchor, HirParkingSpace,
};
pub(crate) use signal::{
    HirSignalControl, HirSignalController, HirSignalControllerGroup, HirSignalGroup,
    HirSignalGroupManeuverGate, HirSignalPhase, HirSignalPhaseState,
};
pub(crate) use spatial::{
    HirCanonicalFrame, HirCanonicalPoint2F32, HirCanonicalPoint3F32, HirConflictZoneRegion,
    HirFacilityBandGeometry, HirGeometrySourceRange, HirLaneEdgeGeometry, HirSpatialSegment,
};

use access::{AccessHir, build_access_hir};
use conflict::{ConflictHir, build_conflict_hir};
use control::{ControlHir, build_control_hir};
use cross_section::{CanonicalAuthoringLaneSource, CrossSectionHir, build_cross_section_hir};
use junction::{HirDeclaredJunctionEdge, JunctionHir, ManeuverPathSequence, build_junction_hir};
use parking::{ParkingHir, build_parking_hir, close_parking_anchors_to_emitted_length_mm};
use signal::{SignalHir, build_signal_hir};
#[cfg(test)]
use spatial::canonical_point_distance;
use spatial::{
    PendingConflictZoneRegion, PendingSpatialGeometry, SpatialFrameAssignment, SpatialHir,
    SpatialHirContext, attach_conflict_zone_regions, build_spatial_hir,
};

#[cfg(test)]
use crate::SpatialGeometryViolation;
#[cfg(test)]
use crate::declaration::{
    CanonicalPoint3F32Input, LaneEdgeGeometryAuthority, TypedAstEntityAddress,
};
#[cfg(test)]
use crate::diagnostic::JunctionEdgeSetViolation;
#[cfg(test)]
use laneflow_static_contract::{
    AccessEffect, EntityKind, SPATIAL_JOIN_POSITION_TOLERANCE_METERS, SignalAspect,
};
#[cfg(test)]
use std::sync::Arc;

/// 区分 HIR 模块表键的零尺寸阶段标记。
pub(crate) enum HirModuleTag {}
/// 区分 HIR 车道图边表键的零尺寸阶段标记。
pub(crate) enum HirLaneEdgeTag {}
/// 区分 HIR 道路走廊表键的零尺寸阶段标记。
pub(crate) enum HirRoadCorridorTag {}
/// 区分 HIR 道路区段表键的零尺寸阶段标记。
pub(crate) enum HirRoadSectionTag {}
/// 区分 HIR 编制车道表键的零尺寸阶段标记。
pub(crate) enum HirAuthoringLaneTag {}
/// 区分 HIR 车道组表键的零尺寸阶段标记。
pub(crate) enum HirLaneGroupTag {}
/// 区分 HIR 设施带表键的零尺寸阶段标记。
pub(crate) enum HirFacilityBandTag {}
/// 区分 HIR 路口表键的零尺寸阶段标记。
pub(crate) enum HirJunctionTag {}
/// 区分 HIR 通行流向表键的零尺寸阶段标记。
pub(crate) enum HirMovementTag {}
/// 区分 HIR 机动路径表键的零尺寸阶段标记。
pub(crate) enum HirManeuverPathTag {}
/// 区分 HIR 停止线表键的零尺寸阶段标记。
pub(crate) enum HirStopLineTag {}
/// 区分 HIR 机动门表键的零尺寸阶段标记。
pub(crate) enum HirManeuverGateTag {}
/// 区分 HIR 等待区表键的零尺寸阶段标记。
pub(crate) enum HirWaitingZoneTag {}
/// 区分 HIR 信号组表键的零尺寸阶段标记。
pub(crate) enum HirSignalGroupTag {}
/// 区分 HIR 信号控制器表键的零尺寸阶段标记。
pub(crate) enum HirSignalControllerTag {}
/// 区分 HIR 信号相位表键的零尺寸阶段标记。
pub(crate) enum HirSignalPhaseTag {}
/// 区分 HIR 停车设施表键的零尺寸阶段标记。
pub(crate) enum HirParkingFacilityTag {}
/// 区分 HIR 停车位表键的零尺寸阶段标记。
pub(crate) enum HirParkingSpaceTag {}
/// 区分 HIR 参与者类别表键的零尺寸阶段标记。
pub(crate) enum HirParticipantClassTag {}
/// 区分 HIR 车辆配置表键的零尺寸阶段标记。
pub(crate) enum HirVehicleProfileTag {}
/// 区分 HIR 规范坐标框架表键的零尺寸阶段标记。
pub(crate) enum HirCanonicalFrameTag {}
/// 区分 HIR 准入规则表键的零尺寸阶段标记。
pub(crate) enum HirAccessRuleTag {}
/// 区分 HIR 冲突区表键的零尺寸阶段标记。
pub(crate) enum HirConflictZoneTag {}
/// 区分 HIR 参与者流表键的零尺寸阶段标记。
pub(crate) enum HirParticipantStreamTag {}

/// 仅在当前 `HirUnit` 模块表内有效的致密键。
pub(crate) type HirModuleKey = ArenaKey<HirModuleTag>;
/// 仅在当前 `HirUnit` 车道图边表内有效的致密键。
pub(crate) type HirLaneEdgeKey = ArenaKey<HirLaneEdgeTag>;
/// 仅在当前 `HirUnit` 道路走廊表内有效的致密键。
pub(crate) type HirRoadCorridorKey = ArenaKey<HirRoadCorridorTag>;
/// 仅在当前 `HirUnit` 道路区段表内有效的致密键。
pub(crate) type HirRoadSectionKey = ArenaKey<HirRoadSectionTag>;
/// 仅在当前 `HirUnit` 编制车道表内有效的致密键。
pub(crate) type HirAuthoringLaneKey = ArenaKey<HirAuthoringLaneTag>;
/// 仅在当前 `HirUnit` 车道组表内有效的致密键。
pub(crate) type HirLaneGroupKey = ArenaKey<HirLaneGroupTag>;
/// 仅在当前 `HirUnit` 设施带表内有效的致密键。
pub(crate) type HirFacilityBandKey = ArenaKey<HirFacilityBandTag>;
/// 仅在当前 `HirUnit` 路口表内有效的致密键。
pub(crate) type HirJunctionKey = ArenaKey<HirJunctionTag>;
/// 仅在当前 `HirUnit` 通行流向表内有效的致密键。
pub(crate) type HirMovementKey = ArenaKey<HirMovementTag>;
/// 仅在当前 `HirUnit` 机动路径表内有效的致密键。
pub(crate) type HirManeuverPathKey = ArenaKey<HirManeuverPathTag>;
/// 仅在当前 `HirUnit` 停止线表内有效的致密键。
pub(crate) type HirStopLineKey = ArenaKey<HirStopLineTag>;
/// 仅在当前 `HirUnit` 机动门表内有效的致密键。
pub(crate) type HirManeuverGateKey = ArenaKey<HirManeuverGateTag>;
/// 仅在当前 `HirUnit` 等待区表内有效的致密键。
pub(crate) type HirWaitingZoneKey = ArenaKey<HirWaitingZoneTag>;
/// 仅在当前 `HirUnit` 信号组表内有效的致密键。
pub(crate) type HirSignalGroupKey = ArenaKey<HirSignalGroupTag>;
/// 仅在当前 `HirUnit` 信号控制器表内有效的致密键。
pub(crate) type HirSignalControllerKey = ArenaKey<HirSignalControllerTag>;
/// 仅在当前 `HirUnit` 信号相位表内有效的致密键。
pub(crate) type HirSignalPhaseKey = ArenaKey<HirSignalPhaseTag>;
/// 仅在当前 `HirUnit` 停车设施表内有效的致密键。
pub(crate) type HirParkingFacilityKey = ArenaKey<HirParkingFacilityTag>;
/// 仅在当前 `HirUnit` 停车位表内有效的致密键。
pub(crate) type HirParkingSpaceKey = ArenaKey<HirParkingSpaceTag>;
/// 仅在当前 `HirUnit` 参与者类别表内有效的致密键。
pub(crate) type HirParticipantClassKey = ArenaKey<HirParticipantClassTag>;
/// 仅在当前 `HirUnit` 车辆配置表内有效的致密键。
pub(crate) type HirVehicleProfileKey = ArenaKey<HirVehicleProfileTag>;
/// 仅在当前 `HirUnit` 规范坐标框架表内有效的致密键。
pub(crate) type HirCanonicalFrameKey = ArenaKey<HirCanonicalFrameTag>;
/// 仅在当前 `HirUnit` 准入规则表内有效的致密键。
pub(crate) type HirAccessRuleKey = ArenaKey<HirAccessRuleTag>;
/// 仅在当前 `HirUnit` 冲突区表内有效的致密键。
pub(crate) type HirConflictZoneKey = ArenaKey<HirConflictZoneTag>;
/// 仅在当前 `HirUnit` 参与者流表内有效的致密键。
pub(crate) type HirParticipantStreamKey = ArenaKey<HirParticipantStreamTag>;

/// HIR 阶段成功后一次性冻结的连续只读表集合。
///
/// 构造完成时所有引用均已解析，所有 `TableRange` 都落在对应平坦表内。字段中的键只对
/// 本实例有效。`controlled_live_bytes` 统计成功返回后由 HIR 自身持有的阶段字节；
/// `peak_controlled_live_bytes` 另保存资源预检已经计算的输入、查找表和暂存区共存峰值。
#[derive(Debug, PartialEq)]
pub(crate) struct HirUnit {
    pub(crate) minimums: laneflow_static_contract::VehicleMinimums,
    pub(crate) policies: crate::ledger::PayloadOwned<crate::ledger::Frozen<HirPolicy>>,
    /// 全编译单元唯一的道路几何编译档；无 RoadEditing 规范几何时为 `None`。
    pub(crate) geometry_profiles: Option<GeometryCompilationProfiles>,
    pub(crate) modules: crate::ledger::Frozen<HirModule>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) imports: crate::ledger::Frozen<HirImport>,
    pub(crate) lane_edges: crate::ledger::Frozen<HirLaneEdge>,
    pub(crate) lane_edge_references: crate::ledger::Frozen<HirLaneEdgeReference>,
    pub(crate) road_corridors: crate::ledger::Frozen<HirRoadCorridor>,
    pub(crate) corridor_elements: crate::ledger::Frozen<HirCorridorElement>,
    pub(crate) road_sections: crate::ledger::Frozen<HirRoadSection>,
    pub(crate) authoring_lanes: crate::ledger::Frozen<HirAuthoringLane>,
    pub(crate) authoring_lane_edges: crate::ledger::Frozen<HirAuthoringLaneEdge>,
    pub(crate) lane_groups: crate::ledger::Frozen<HirLaneGroup>,
    pub(crate) lane_group_members: crate::ledger::Frozen<HirLaneGroupMember>,
    pub(crate) facility_bands: crate::ledger::Frozen<HirFacilityBand>,
    pub(crate) junctions: crate::ledger::Frozen<HirJunction>,
    pub(crate) movements: crate::ledger::Frozen<HirMovement>,
    pub(crate) junction_movements: crate::ledger::Frozen<HirJunctionMovement>,
    pub(crate) maneuver_paths: crate::ledger::Frozen<HirManeuverPath>,
    pub(crate) movement_maneuver_paths: crate::ledger::Frozen<HirMovementManeuverPath>,
    pub(crate) maneuver_path_edges: crate::ledger::Frozen<HirManeuverPathEdge>,
    pub(crate) junction_internal_edges: crate::ledger::Frozen<HirJunctionInternalEdge>,
    pub(crate) stop_lines: crate::ledger::Frozen<HirStopLine>,
    pub(crate) maneuver_gates: crate::ledger::Frozen<HirManeuverGate>,
    pub(crate) waiting_zones: crate::ledger::Frozen<HirWaitingZone>,
    pub(crate) maneuver_path_gates: crate::ledger::Frozen<HirManeuverPathGate>,
    pub(crate) maneuver_path_waiting_zones: crate::ledger::Frozen<HirManeuverPathWaitingZone>,
    pub(crate) stop_line_maneuver_gates: crate::ledger::Frozen<HirStopLineManeuverGate>,
    pub(crate) signal_groups: crate::ledger::Frozen<HirSignalGroup>,
    pub(crate) signal_controllers: crate::ledger::Frozen<HirSignalController>,
    pub(crate) signal_controller_groups: crate::ledger::Frozen<HirSignalControllerGroup>,
    pub(crate) signal_phases: crate::ledger::Frozen<HirSignalPhase>,
    pub(crate) signal_phase_states: crate::ledger::Frozen<HirSignalPhaseState>,
    pub(crate) signal_group_maneuver_gates: crate::ledger::Frozen<HirSignalGroupManeuverGate>,
    pub(crate) conflict_zones: crate::ledger::Frozen<HirConflictZone>,
    pub(crate) participant_streams: crate::ledger::Frozen<HirParticipantStream>,
    pub(crate) conflict_passages: crate::ledger::Frozen<HirConflictPassage>,
    pub(crate) conflict_zone_streams: crate::ledger::Frozen<HirConflictZoneStream>,
    pub(crate) parking_facilities: crate::ledger::Frozen<HirParkingFacility>,
    pub(crate) parking_spaces: crate::ledger::Frozen<HirParkingSpace>,
    pub(crate) parking_facility_spaces: crate::ledger::Frozen<HirParkingFacilitySpace>,
    pub(crate) parking_facility_virtual_entries: crate::ledger::Frozen<HirParkingLaneAnchor>,
    pub(crate) parking_facility_virtual_exits: crate::ledger::Frozen<HirParkingLaneAnchor>,
    pub(crate) participant_classes: crate::ledger::Frozen<HirParticipantClass>,
    pub(crate) vehicle_profiles: crate::ledger::Frozen<HirVehicleProfile>,
    pub(crate) canonical_frames: crate::ledger::Frozen<HirCanonicalFrame>,
    pub(crate) lane_edge_geometries: crate::ledger::Frozen<HirLaneEdgeGeometry>,
    pub(crate) facility_band_geometries: crate::ledger::Frozen<HirFacilityBandGeometry>,
    pub(crate) conflict_zone_regions: crate::ledger::Frozen<HirConflictZoneRegion>,
    pub(crate) geometry_source_ranges: crate::ledger::Frozen<HirGeometrySourceRange>,
    pub(crate) canonical_points: crate::ledger::Frozen<HirCanonicalPoint3F32>,
    pub(crate) conflict_region_points: crate::ledger::Frozen<HirCanonicalPoint2F32>,
    pub(crate) spatial_segments: crate::ledger::Frozen<HirSpatialSegment>,
    pub(crate) access_rules: crate::ledger::Frozen<HirAccessRule>,
    pub(crate) access_rule_participant_classes:
        crate::ledger::Frozen<HirAccessRuleParticipantClass>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) hir_record_count: u64,
    pub(crate) controlled_live_bytes: u64,
}

impl HirUnit {
    /// HIR 各表与策略存储持有的授予字节之和。
    pub(crate) fn granted_bytes(&self) -> u64 {
        [
            self.policies.granted_bytes(),
            self.modules.granted_bytes(),
            self.imports.granted_bytes(),
            self.lane_edges.granted_bytes(),
            self.lane_edge_references.granted_bytes(),
            self.road_corridors.granted_bytes(),
            self.corridor_elements.granted_bytes(),
            self.road_sections.granted_bytes(),
            self.authoring_lanes.granted_bytes(),
            self.authoring_lane_edges.granted_bytes(),
            self.lane_groups.granted_bytes(),
            self.lane_group_members.granted_bytes(),
            self.facility_bands.granted_bytes(),
            self.junctions.granted_bytes(),
            self.movements.granted_bytes(),
            self.junction_movements.granted_bytes(),
            self.maneuver_paths.granted_bytes(),
            self.movement_maneuver_paths.granted_bytes(),
            self.maneuver_path_edges.granted_bytes(),
            self.junction_internal_edges.granted_bytes(),
            self.stop_lines.granted_bytes(),
            self.maneuver_gates.granted_bytes(),
            self.waiting_zones.granted_bytes(),
            self.maneuver_path_gates.granted_bytes(),
            self.maneuver_path_waiting_zones.granted_bytes(),
            self.stop_line_maneuver_gates.granted_bytes(),
            self.signal_groups.granted_bytes(),
            self.signal_controllers.granted_bytes(),
            self.signal_controller_groups.granted_bytes(),
            self.signal_phases.granted_bytes(),
            self.signal_phase_states.granted_bytes(),
            self.signal_group_maneuver_gates.granted_bytes(),
            self.conflict_zones.granted_bytes(),
            self.participant_streams.granted_bytes(),
            self.conflict_passages.granted_bytes(),
            self.conflict_zone_streams.granted_bytes(),
            self.parking_facilities.granted_bytes(),
            self.parking_spaces.granted_bytes(),
            self.parking_facility_spaces.granted_bytes(),
            self.parking_facility_virtual_entries.granted_bytes(),
            self.parking_facility_virtual_exits.granted_bytes(),
            self.participant_classes.granted_bytes(),
            self.vehicle_profiles.granted_bytes(),
            self.canonical_frames.granted_bytes(),
            self.lane_edge_geometries.granted_bytes(),
            self.facility_band_geometries.granted_bytes(),
            self.conflict_zone_regions.granted_bytes(),
            self.geometry_source_ranges.granted_bytes(),
            self.canonical_points.granted_bytes(),
            self.conflict_region_points.granted_bytes(),
            self.spatial_segments.granted_bytes(),
            self.access_rules.granted_bytes(),
            self.access_rule_participant_classes.granted_bytes(),
            self.policies.payload_bytes(),
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }
}

#[derive(Clone, Copy)]
struct CanonicalDeclarationSource<K> {
    source_module_index: u32,
    declaration_index: u32,
    hir_key: K,
}

/// 部件装配（parts/finish）：基础构造与八领域部件在零错误后的聚合输入。
///
/// 任一阶段返回 Err 时整体放弃，不产生部分 `HirUnit`；只有全部部件就绪才调用
/// `finish` 原子装配。
struct HirParts {
    base: HirBase,
    cross_section: CrossSectionHir,
    junction: JunctionHir,
    control: ControlHir,
    signal: SignalHir,
    conflict: ConflictHir,
    parking: ParkingHir,
    spatial: SpatialHir,
    access: AccessHir,
}

impl HirParts {
    /// 原子装配 `HirUnit`：消费全部部件并转为平坦 boxed 表；全部可失败阶段在此之前
    /// 已经完成，本函数不再引入新的失败点。
    fn finish(
        self,
        plan: &HirBuildPlan,
        minimums: laneflow_static_contract::VehicleMinimums,
    ) -> Result<HirUnit, DiagnosticBundle> {
        Ok(HirUnit {
            minimums,
            policies: Default::default(),
            geometry_profiles: self.spatial.geometry_profiles,
            modules: self.base.modules.freeze()?,
            imports: self.base.imports.freeze()?,
            lane_edges: self.base.lane_edges.freeze()?,
            lane_edge_references: self.base.lane_edge_references.freeze()?,
            road_corridors: self.cross_section.road_corridors,
            corridor_elements: self.cross_section.corridor_elements,
            road_sections: self.cross_section.road_sections,
            authoring_lanes: self.cross_section.authoring_lanes,
            authoring_lane_edges: self.cross_section.authoring_lane_edges,
            lane_groups: self.cross_section.lane_groups,
            lane_group_members: self.cross_section.lane_group_members,
            facility_bands: self.cross_section.facility_bands,
            junctions: self.junction.junctions,
            movements: self.junction.movements,
            junction_movements: self.junction.junction_movements,
            maneuver_paths: self.junction.maneuver_paths,
            movement_maneuver_paths: self.junction.movement_maneuver_paths,
            maneuver_path_edges: self.junction.maneuver_path_edges,
            junction_internal_edges: self.junction.junction_internal_edges,
            stop_lines: self.control.stop_lines,
            maneuver_gates: self.control.maneuver_gates,
            waiting_zones: self.control.waiting_zones,
            maneuver_path_gates: self.control.maneuver_path_gates,
            maneuver_path_waiting_zones: self.control.maneuver_path_waiting_zones,
            stop_line_maneuver_gates: self.control.stop_line_maneuver_gates,
            signal_groups: self.signal.signal_groups,
            signal_controllers: self.signal.signal_controllers,
            signal_controller_groups: self.signal.signal_controller_groups,
            signal_phases: self.signal.signal_phases,
            signal_phase_states: self.signal.signal_phase_states,
            signal_group_maneuver_gates: self.signal.signal_group_maneuver_gates,
            conflict_zones: self.conflict.conflict_zones,
            participant_streams: self.conflict.participant_streams,
            conflict_passages: self.conflict.conflict_passages,
            conflict_zone_streams: self.conflict.conflict_zone_streams,
            parking_facilities: self.parking.parking_facilities,
            parking_spaces: self.parking.parking_spaces,
            parking_facility_spaces: self.parking.parking_facility_spaces,
            parking_facility_virtual_entries: self.parking.parking_facility_virtual_entries,
            parking_facility_virtual_exits: self.parking.parking_facility_virtual_exits,
            canonical_frames: self.spatial.canonical_frames,
            lane_edge_geometries: self.spatial.lane_edge_geometries,
            facility_band_geometries: self.spatial.facility_band_geometries,
            conflict_zone_regions: self.spatial.conflict_zone_regions,
            geometry_source_ranges: self.spatial.geometry_source_ranges,
            canonical_points: self.spatial.canonical_points,
            conflict_region_points: self.spatial.conflict_region_points,
            spatial_segments: self.spatial.spatial_segments,
            participant_classes: self.access.participant_classes,
            vehicle_profiles: self.access.vehicle_profiles,
            access_rules: self.access.access_rules,
            access_rule_participant_classes: self.access.access_rule_participant_classes,
            hir_record_count: plan.memory.hir_record_count,
            controlled_live_bytes: plan.memory.persistent_bytes,
        })
    }
}

/// 建立模块/符号表，解析车道拓扑，并闭合横断面所有者树与稳定身份。
///
/// # Errors
///
/// 当 HIR 记录数、阶段暂存区、编译器控制存续字节或 `u32` 表边界超过所选配置档，
/// 任一来源位置未登记或跨模块错绑，或任一目标稳定键不存在时，返回规范有序诊断。
/// 失败不会返回部分 HIR。
#[cfg(test)]
pub(crate) fn build_hir(unit: &CompilationUnit) -> Result<HirUnit, DiagnosticBundle> {
    let ledger = crate::ledger::Ledger::new(unit.limits.operation_budget());
    let _unit = ledger.adopt(unit.controlled_live_bytes);
    build_hir_in(unit, &ledger)
}

/// 在编译账本上构建 HIR；账本已计入编译单元的初始存续。
pub(crate) fn build_hir_in(
    unit: &CompilationUnit,
    ledger: &crate::ledger::Ledger,
) -> Result<HirUnit, DiagnosticBundle> {
    validate_source_document_ownership(unit)?;
    let design = design_vehicle::network(unit)?;

    // 在任何与记录数成正比的阶段分配前，同时预检持久表、lookup 预算和阶段最大暂存区。
    // scratch 取互斥工作集的最大值而非总和；上游存续由账本记录，准入按 L + R + P 核对。
    let plan = HirBuildPlan::analyze(unit);
    let pass = plan.check_limits(unit, ledger)?;

    let (mut base, mut identities) = HirBase::build(unit, &plan, &pass)?;

    let cross_section = build_cross_section_hir(
        unit,
        &plan.cross_section,
        &base.module_lookup,
        &base.lane_edges,
        &base.lane_edge_references,
        &base.lane_edge_symbols,
        &mut identities,
        &pass,
    )?;
    let mut junction = build_junction_hir(
        unit,
        &plan.junction,
        &base.module_lookup,
        &base.lane_edges,
        &base.lane_edge_references,
        &base.lane_edge_symbols,
        &cross_section.authoring_lane_edges,
        &mut identities,
        &pass,
    )?;
    // 仅有的两条跨领域写边之一：control 回写 junction 机动路径的 maneuver_gates /
    // waiting_zones 区间；读者仅 MIR。
    let mut control = build_control_hir(
        unit,
        &plan.control,
        &base.module_lookup,
        &base.lane_edges,
        &base.lane_edge_references,
        &base.lane_edge_symbols,
        &mut junction.maneuver_paths,
        &junction.maneuver_path_edges,
        &mut identities,
        &pass,
    )?;
    // 仅有的两条跨领域写边之二：signal 回写 control 机动门的 signal_control；读者仅 MIR。
    let signal = build_signal_hir(
        unit,
        &plan.signal,
        &base.module_lookup,
        &mut control.maneuver_gates,
        &mut identities,
        &pass,
    )?;
    let parking = build_parking_hir(
        unit,
        &plan.parking,
        &base.module_lookup,
        &base.lane_edges,
        &base.lane_edge_symbols,
        plan.spatial.lane_edge_geometries > 0,
        &mut identities,
        &pass,
    )?;
    let mut spatial = build_spatial_hir(
        unit,
        &plan.spatial,
        &base.module_lookup,
        SpatialHirContext {
            lane_edges: &mut base.lane_edges,
            lane_edge_references: &base.lane_edge_references,
            lane_edge_symbols: &base.lane_edge_symbols,
            facility_bands: &cross_section.facility_bands,
            maneuver_paths: &junction.maneuver_paths,
            maneuver_path_edges: &junction.maneuver_path_edges,
            junction_internal_edges: &junction.junction_internal_edges,
        },
        &mut identities,
        &pass,
    )?;
    close_parking_anchors_to_emitted_length_mm(
        &parking,
        &base.lane_edges,
        unit.limits
            .source_limits()
            .get(crate::SourceProcessingDimension::DiagnosticCount),
    )?;
    let conflict = build_conflict_hir(
        unit,
        &plan.conflict,
        &base.module_lookup,
        &junction.junctions,
        &junction.movements,
        &junction.maneuver_paths,
        &junction.maneuver_path_edges,
        base.lane_edges.as_slice(),
        &control.maneuver_gates,
        &control.maneuver_path_gates,
        &control.waiting_zones,
        &mut identities,
        &pass,
    )?;
    attach_conflict_zone_regions(
        unit,
        &plan.spatial,
        &base.module_lookup,
        &conflict.conflict_zones,
        &mut spatial,
        &pass,
    )?;
    let access = build_access_hir(
        unit,
        &plan.access,
        &base.module_lookup,
        &base.lane_edges,
        &cross_section,
        &junction.maneuver_paths,
        &mut identities,
        &pass,
    )?;
    // 完整规范原像只服务本阶段的重复/碰撞判断。此后各表仅保留 16 字节有类型 ID，
    // 避免在 HIR 与 MIR 中复制可由稳定键和父项重建的 identity envelope。
    let mut hir = HirParts {
        base,
        cross_section,
        junction,
        control,
        signal,
        conflict,
        parking,
        spatial,
        access,
    }
    .finish(&plan, design.minimums)?;
    design_vehicle::resolve(&mut hir, design)?;
    policy::bind(unit, &pass, &plan.memory.policy, &mut hir, &mut identities)?;
    // 身份登记表与全部查找表只服务本阶段；编译遍结束时只剩 HIR 各表与策略存储。
    identities
        .finish()
        .map_err(|error| ledger_error(unit, error))?;
    // HIR 计划的持久表项是计数上界；转为输出的是 HIR 各表与策略存储实际持有的授予，
    // 其余授予此时必须已全部释放。
    let output_bytes = hir.granted_bytes();
    debug_assert!(output_bytes <= plan.memory.output_bytes);
    hir.controlled_live_bytes = output_bytes;
    pass.finish(output_bytes)
        .map_err(|error| ledger_error(unit, error))?;
    Ok(hir)
}

fn ledger_error(unit: &CompilationUnit, error: crate::ledger::LedgerError) -> DiagnosticBundle {
    DiagnosticBundle::single(Diagnostic::from_ledger_error(
        error,
        unit.modules
            .first()
            .map(|module| module.declaration_span().clone()),
        unit.modules
            .first()
            .map(|module| module.descriptor().authoring_namespace_id().into()),
    ))
}

/// 在任何 HIR 语义诊断产生前，核对全部模块、导入、声明与关系位置的文档所有权。
///
/// 编译单元已经按规范模块顺序冻结，因此首次失败稳定地由模块顺序和声明内结构顺序
/// 决定。该遍历只复用冻结文档索引，不分配、不保留第二份位置表。
fn validate_source_document_ownership(unit: &CompilationUnit) -> Result<(), DiagnosticBundle> {
    for (module_index, module) in unit.modules.iter().enumerate() {
        let module_ordinal = u32::try_from(module_index)
            .expect("compile limits bound canonical module ordinals to u32");
        unit.resolve_source_document_for_module(module_ordinal, module.declaration_span())?;
        for (_, span) in module.import_records() {
            unit.resolve_source_document_for_module(module_ordinal, span)?;
        }
        for alignment in &module.road_alignments {
            alignment.try_visit_source_locations(|span| {
                unit.resolve_source_document_for_module(module_ordinal, span)
                    .map(|_| ())
            })?;
        }
        for declaration in &module.declarations {
            declaration.try_visit_source_locations(|span| {
                unit.resolve_source_document_for_module(module_ordinal, span)
                    .map(|_| ())
            })?;
        }
        for region in &module.conflict_zone_regions {
            region.try_visit_source_locations(|span| {
                unit.resolve_source_document_for_module(module_ordinal, span)
                    .map(|_| ())
            })?;
        }
    }
    Ok(())
}

fn lane_edge_declaration(declaration: &TypedAstDeclaration) -> Option<&LaneEdgeDeclaration> {
    match declaration {
        TypedAstDeclaration::LaneEdge(declaration) => Some(declaration),
        _ => None,
    }
}

fn declaration_header(declaration: &TypedAstDeclaration) -> &crate::declaration::DeclarationHeader {
    match declaration {
        TypedAstDeclaration::RightOfWayPolicySet(declaration) => &declaration.header,
        TypedAstDeclaration::LaneEdge(declaration) => &declaration.header,
        TypedAstDeclaration::RoadCorridor(declaration) => &declaration.header,
        TypedAstDeclaration::RoadSection(declaration) => &declaration.header,
        TypedAstDeclaration::LaneGroup(declaration) => &declaration.header,
        TypedAstDeclaration::FacilityBand(declaration) => &declaration.header,
        TypedAstDeclaration::Junction(declaration) => &declaration.header,
        TypedAstDeclaration::Movement(declaration) => &declaration.header,
        TypedAstDeclaration::ManeuverPath(declaration) => &declaration.header,
        TypedAstDeclaration::StopLine(declaration) => &declaration.header,
        TypedAstDeclaration::ManeuverGate(declaration) => &declaration.header,
        TypedAstDeclaration::WaitingZone(declaration) => &declaration.header,
        TypedAstDeclaration::SignalGroup(declaration) => &declaration.header,
        TypedAstDeclaration::SignalController(declaration) => &declaration.header,
        TypedAstDeclaration::ParkingFacility(declaration) => &declaration.header,
        TypedAstDeclaration::ParkingSpace(declaration) => &declaration.header,
        TypedAstDeclaration::ParticipantClass(declaration) => &declaration.header,
        TypedAstDeclaration::VehicleProfile(declaration) => &declaration.header,
        TypedAstDeclaration::CanonicalFrame(declaration) => &declaration.header,
        TypedAstDeclaration::ConflictZone(declaration) => &declaration.header,
        TypedAstDeclaration::ParticipantStream(declaration) => &declaration.header,
        TypedAstDeclaration::AccessRule(declaration) => &declaration.header,
    }
}

/// 以编译遍授予创建长度为 `len`、每项为 `value` 的序列。
fn filled<T: Clone>(
    pass: &PassBudget<'_>,
    len: usize,
    value: T,
) -> Result<BoundedVec<T>, crate::ledger::LedgerError> {
    let mut items = pass.vec(len)?;
    items.resize(len, value)?;
    Ok(items)
}

/// 以编译遍授予收集迭代器的全部元素：先遍历一次克隆计数，再按计数授予并写入。
///
/// 只用于无副作用的筛选迭代器；长度已知的迭代器直接用 [`PassBudget::collect`]。
fn collect_in<I>(
    pass: &PassBudget<'_>,
    items: I,
) -> Result<BoundedVec<I::Item>, crate::ledger::LedgerError>
where
    I: Iterator + Clone,
{
    let mut values = pass.vec(items.clone().count())?;
    values.try_extend(items)?;
    Ok(values)
}

fn count_to_usize(count: u64, limits: &crate::CompileProfile) -> Result<usize, DiagnosticBundle> {
    usize::try_from(count).map_err(|_| arena_overflow(ArenaKeyOverflow, limits, None))
}

/// 阶段表追加失败的诊断：键无法表示按 HIR 记录数超限报告，账本拒绝按资源记账报告。
fn arena_overflow(
    error: impl Into<crate::arena::ArenaPushError>,
    limits: &crate::CompileProfile,
    primary_span: Option<SourceLocation>,
) -> DiagnosticBundle {
    if let crate::arena::ArenaPushError::Ledger(error) = error.into() {
        return DiagnosticBundle::single(Diagnostic::from_ledger_error(error, primary_span, None));
    }
    DiagnosticBundle::single(Diagnostic::compile_limit_exceeded_at(
        CompileLimitDimension::HirRecordCount,
        limits
            .source_limits()
            .get(crate::SourceProcessingDimension::HirRecordCount),
        u64::from(u32::MAX) + 1,
        primary_span,
        None,
    ))
}
