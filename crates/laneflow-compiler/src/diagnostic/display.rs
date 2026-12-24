use super::Diagnostic;
use super::payload::DiagnosticPayload;
use super::violation::{
    AccessCapability, AccessPlane, AccessRegulationField, ConflictZoneRegionViolation,
    DivergingBranchFailure, JunctionEdgeSetViolation, ParkingGeometryViolation,
    SourceTextViolation, SpatialGeometryViolation,
};
use crate::declaration::{FacilityKindCategory, FacilityKindViolation, ScalarViolation};
use crate::identity::CanonicalIdentityViolation;
use crate::limits::CompileLimitDimension;
use core::fmt;

impl fmt::Display for Diagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: ", self.code.as_str())?;
        match &self.payload {
            DiagnosticPayload::InvalidPolicy {
                policy_key,
                member_key,
                violation,
            } => write!(
                formatter,
                "路权策略 {policy_key} 的成员 {member_key:?} 未通过校验：{violation:?}"
            ),
            DiagnosticPayload::InvalidRoadEditingInput { field, violation } => {
                if let Some(key) = self.stable_key() {
                    write!(formatter, "声明 {key} 的")?;
                }
                write!(formatter, "道路编辑编制字段 {field} 非法：{violation:?}")
            }
            DiagnosticPayload::InvalidRoadEditingSource {
                violation,
                field,
                expected_source_document_key,
                actual_source_document_key,
            } => {
                write!(
                    formatter,
                    "道路编辑来源 {expected_source_document_key} 非法：{violation:?}"
                )?;
                if let Some(field) = field {
                    write!(formatter, "，字段 {field}")?;
                }
                if let Some(actual) = actual_source_document_key {
                    write!(formatter, "，wire 文档键 {actual:?}")?;
                }
                Ok(())
            }
            DiagnosticPayload::InvalidSourceHeaderField { field, violation } => {
                write!(
                    formatter,
                    "来源模块头字段 {} 非法：{}",
                    field.as_str(),
                    SourceTextViolationDisplay(*violation)
                )
            }
            DiagnosticPayload::CompileLimitExceeded {
                dimension,
                limit,
                observed,
            } => write!(
                formatter,
                "编译资源维度 {} 超过上限：允许 {limit}，实际 {observed}",
                dimension.as_str()
            ),
            DiagnosticPayload::ResourceAccountingDefect { point } => {
                write!(formatter, "编译器资源记账缺陷：记账点 {point}")
            }
            DiagnosticPayload::InvalidImportNamespace { violation } => write!(
                formatter,
                "导入模块命名空间非法：{}",
                SourceTextViolationDisplay(*violation)
            ),
            DiagnosticPayload::DuplicateImport { namespace } => {
                write!(formatter, "来源模块重复导入 {namespace}")
            }
            DiagnosticPayload::DuplicateModuleNamespace { namespace } => {
                write!(formatter, "编译单元包含重复模块命名空间 {namespace}")
            }
            DiagnosticPayload::DuplicateSourceDocumentKey {
                source_document_key,
            } => write!(
                formatter,
                "编译单元包含重复来源文档键 {source_document_key}"
            ),
            DiagnosticPayload::SourceDocumentOwnershipMismatch {
                source_document_key,
                expected_authoring_namespace_id,
                actual_authoring_namespace_id,
            } => match actual_authoring_namespace_id {
                Some(actual) => write!(
                    formatter,
                    "来源文档 {source_document_key} 属于逻辑模块 {actual}，不能用于 {expected_authoring_namespace_id} 的来源位置"
                ),
                None => write!(
                    formatter,
                    "来源文档 {source_document_key} 未登记在逻辑模块 {expected_authoring_namespace_id} 的文档集中"
                ),
            },
            DiagnosticPayload::UnknownImport { namespace } => {
                write!(formatter, "导入目标模块 {namespace} 不存在")
            }
            DiagnosticPayload::ImportCycle { namespaces } => write!(
                formatter,
                "来源模块导入形成循环：{}",
                namespaces
                    .iter()
                    .map(AsRef::as_ref)
                    .collect::<Vec<&str>>()
                    .join(" -> ")
            ),
            DiagnosticPayload::InvalidDeclarationKey {
                entity_kind,
                violation,
            } => write!(
                formatter,
                "{} 声明的稳定键非法：{}",
                entity_kind.slug(),
                SourceTextViolationDisplay(*violation)
            ),
            DiagnosticPayload::DuplicateDeclaration {
                entity_kind,
                stable_key,
            } => write!(
                formatter,
                "来源模块重复声明 {} 稳定键 {stable_key}",
                entity_kind.slug()
            ),
            DiagnosticPayload::InvalidIdentityAsciiField {
                entity_kind,
                stable_key,
                field_tag,
                violation,
            } => write!(
                formatter,
                "{} 声明 {stable_key} 的 Identity v1 字段 {} 非法：{}",
                entity_kind.slug(),
                field_tag.name(),
                SourceTextViolationDisplay(*violation)
            ),
            DiagnosticPayload::InvalidReferenceNamespace { violation } => write!(
                formatter,
                "引用目标模块命名空间非法：{}",
                SourceTextViolationDisplay(*violation)
            ),
            DiagnosticPayload::InvalidReferenceKey {
                entity_kind,
                violation,
            } => write!(
                formatter,
                "指向 {} 声明的引用键非法：{}",
                entity_kind.slug(),
                SourceTextViolationDisplay(*violation)
            ),
            DiagnosticPayload::UnimportedReferenceModule { namespace } => {
                write!(
                    formatter,
                    "引用目标模块 {namespace} 未被当前来源模块显式导入"
                )
            }
            DiagnosticPayload::UnknownReferenceTarget {
                entity_kind,
                source_key,
                target_namespace,
                target_owner_local_keys,
                target_key,
            } => {
                write!(
                    formatter,
                    "{} 声明 {source_key} 引用了不存在的目标 {target_namespace}::",
                    entity_kind.slug()
                )?;
                for owner_key in target_owner_local_keys {
                    write!(formatter, "{owner_key}>")?;
                }
                formatter.write_str(target_key)
            }
            DiagnosticPayload::InvalidLaneEdgeLength {
                stable_key,
                value_bits,
                violation,
            } => write!(
                formatter,
                "车道图边 {stable_key} 的长度 {} 非法：{}",
                f64::from_bits(*value_bits),
                ScalarViolationDisplay(*violation)
            ),
            DiagnosticPayload::InvalidLaneEdgeSpeedLimit {
                stable_key,
                value_bits,
                violation,
            } => write!(
                formatter,
                "车道图边 {stable_key} 的基础道路限速 {} 非法：{}",
                f64::from_bits(*value_bits),
                ScalarViolationDisplay(*violation)
            ),
            DiagnosticPayload::DuplicateLaneEdgeSuccessor {
                stable_key,
                target_namespace,
                target_key,
            } => write!(
                formatter,
                "车道图边 {stable_key} 重复声明下游连接 {target_namespace}:{target_key}"
            ),
            DiagnosticPayload::InvalidFacilityKind {
                entity_kind,
                stable_key,
                kind_id,
                expected_category,
                violation,
            } => write!(
                formatter,
                "{} 声明 {stable_key} 的物理设施类别 {kind_id} 不能用于 {}：{}",
                entity_kind.slug(),
                match expected_category {
                    FacilityKindCategory::LaneBearing => "承载车道的道路区段",
                    FacilityKindCategory::NonTraversable => "非遍历设施带",
                },
                FacilityKindViolationDisplay(*violation)
            ),
            DiagnosticPayload::EmptyRoadSectionLanes { stable_key } => {
                write!(formatter, "道路区段 {stable_key} 必须至少声明一条编制车道")
            }
            DiagnosticPayload::EmptyAuthoringLaneEdgeChain { stable_key } => {
                write!(formatter, "编制车道 {stable_key} 必须至少覆盖一条车道图边")
            }
            DiagnosticPayload::DuplicateAuthoringLaneEdge {
                stable_key,
                target_namespace,
                target_key,
            } => write!(
                formatter,
                "编制车道 {stable_key} 重复覆盖车道图边 {target_namespace}:{target_key}"
            ),
            DiagnosticPayload::EmptyRoadCorridorElements { stable_key } => {
                write!(
                    formatter,
                    "道路走廊 {stable_key} 必须至少声明一个横断面成员"
                )
            }
            DiagnosticPayload::DuplicateRoadCorridorElement {
                stable_key,
                target_kind,
                target_namespace,
                target_key,
            } => write!(
                formatter,
                "道路走廊 {stable_key} 重复引用 {} 成员 {target_namespace}:{target_key}",
                target_kind.slug()
            ),
            DiagnosticPayload::MissingCrossSectionOwner {
                entity_kind,
                stable_key,
            } => write!(
                formatter,
                "{} 声明 {stable_key} 没有道路走廊所有者，无法派生父项锚定身份",
                entity_kind.slug()
            ),
            DiagnosticPayload::MultipleCrossSectionOwners {
                entity_kind,
                stable_key,
                first_owner_key,
                second_owner_key,
            } => write!(
                formatter,
                "{} 声明 {stable_key} 同时被道路走廊 {first_owner_key} 与 {second_owner_key} 拥有",
                entity_kind.slug()
            ),
            DiagnosticPayload::InvalidCorridorReferenceSection {
                corridor_key,
                target_namespace,
                target_key,
            } => write!(
                formatter,
                "道路走廊 {corridor_key} 的参考道路区段 {target_namespace}:{target_key} 不在自身横断面成员中"
            ),
            DiagnosticPayload::DisconnectedAuthoringLaneEdgeChain {
                lane_key,
                predecessor_key,
                successor_key,
            } => write!(
                formatter,
                "编制车道 {lane_key} 的相邻覆盖边 {predecessor_key} 与 {successor_key} 没有直接连接"
            ),
            DiagnosticPayload::MultipleAuthoringLaneOwners {
                edge_key,
                first_lane_key,
                second_lane_key,
            } => write!(
                formatter,
                "车道图边 {edge_key} 同时被编制车道 {first_lane_key} 与 {second_lane_key} 覆盖"
            ),
            DiagnosticPayload::LaneGroupParentMismatch {
                lane_key,
                lane_group_key,
                lane_section_key,
                group_section_key,
            } => write!(
                formatter,
                "编制车道 {lane_key} 属于道路区段 {lane_section_key}，但引用的车道组 {lane_group_key} 属于 {group_section_key}"
            ),
            DiagnosticPayload::EmptyLaneGroup { stable_key } => {
                write!(formatter, "车道组 {stable_key} 必须至少包含一条编制车道")
            }
            DiagnosticPayload::EmptyJunction { junction_key } => {
                write!(formatter, "路口 {junction_key} 必须至少包含一个通行流向")
            }
            DiagnosticPayload::EmptyMovement { movement_key } => {
                write!(
                    formatter,
                    "通行流向 {movement_key} 必须至少包含一条机动路径"
                )
            }
            DiagnosticPayload::DisconnectedManeuverPath {
                path_key,
                predecessor_key,
                successor_key,
            } => write!(
                formatter,
                "机动路径 {path_key} 的相邻车道图边 {predecessor_key} -> {successor_key} 未直接连通"
            ),
            DiagnosticPayload::DuplicateManeuverPathSequence {
                first_path_key,
                duplicate_path_key,
                first_junction_key,
                duplicate_junction_key,
            } => write!(
                formatter,
                "机动路径 {duplicate_path_key}（路口 {duplicate_junction_key}）与 {first_path_key}（路口 {first_junction_key}）声明了相同完整遍历序列"
            ),
            DiagnosticPayload::InternalEdgeJunctionConflict {
                edge_key,
                first_junction_key,
                duplicate_junction_key,
                first_path_key,
                duplicate_path_key,
            } => write!(
                formatter,
                "车道图边 {edge_key} 被路口 {first_junction_key} 的路径 {first_path_key} 与路口 {duplicate_junction_key} 的路径 {duplicate_path_key} 同时声明为内部边"
            ),
            DiagnosticPayload::InternalBoundaryRoleConflict {
                edge_key,
                internal_path_key,
                boundary_path_key,
            } => write!(
                formatter,
                "车道图边 {edge_key} 同时被路径 {internal_path_key} 声明为内部边、被路径 {boundary_path_key} 声明为边界边"
            ),
            DiagnosticPayload::JunctionEdgeSetMismatch {
                junction_key,
                edge_key,
                path_key,
                violation,
            } => {
                write!(formatter, "路口 {junction_key} 的车道图边 {edge_key}")?;
                if let Some(path_key) = path_key {
                    write!(formatter, "（机动路径 {path_key}）")?;
                }
                formatter.write_str(match violation {
                    JunctionEdgeSetViolation::ApproachNotSectionDerived => {
                        "不是道路区段派生边，不能声明为 approach edge"
                    }
                    JunctionEdgeSetViolation::InternalIsSectionDerived => {
                        "是道路区段派生边，不能声明为 junction-internal edge"
                    }
                    JunctionEdgeSetViolation::BoundaryNotDeclaredApproach => {
                        "被路径用作边界，但不在显式 approachEdges 集中"
                    }
                    JunctionEdgeSetViolation::InternalNotDeclared => {
                        "被路径用作内部边，但不在显式 internalEdges 集中"
                    }
                    JunctionEdgeSetViolation::DeclaredInternalUnused => {
                        "出现在显式 internalEdges 集中，但不属于该路口任何路径"
                    }
                    JunctionEdgeSetViolation::ApproachClaimedInternal => {
                        "同时属于全局 approach 与 junction-internal 角色"
                    }
                    JunctionEdgeSetViolation::InternalHasSuccessors => {
                        "声明了 successors，但 junction-internal 转换只能由 ManeuverPath 派生"
                    }
                    JunctionEdgeSetViolation::InternalReferencedBySuccessor => {
                        "被显式 successor 引用，但 junction-internal 转换只能由 ManeuverPath 派生"
                    }
                })
            }
            DiagnosticPayload::ManeuverGateTransitionOutOfRange {
                maneuver_gate_key,
                maneuver_path_key,
                transition_index,
                transition_count,
            } => write!(
                formatter,
                "机动门 {maneuver_gate_key} 的 transitionIndex={transition_index} 越界：机动路径 {maneuver_path_key} 只有 {transition_count} 个转换"
            ),
            DiagnosticPayload::DuplicateManeuverGatePathTransition {
                maneuver_path_key,
                transition_index,
                first_maneuver_gate_key,
                duplicate_maneuver_gate_key,
            } => write!(
                formatter,
                "机动路径 {maneuver_path_key} 的转换 {transition_index} 重复声明机动门：首个为 {first_maneuver_gate_key}，重复项为 {duplicate_maneuver_gate_key}"
            ),
            DiagnosticPayload::ManeuverGateStopLineMismatch {
                maneuver_gate_key,
                stop_line_key,
                path_from_edge_key,
                stop_line_edge_key,
            } => write!(
                formatter,
                "机动门 {maneuver_gate_key} 的转换起始边 {path_from_edge_key} 与停止线 {stop_line_key} 所属边 {stop_line_edge_key} 不一致"
            ),
            DiagnosticPayload::DuplicateStopLineEdge {
                edge_key,
                first_stop_line_key,
                duplicate_stop_line_key,
            } => write!(
                formatter,
                "车道图边 {edge_key} 重复声明停止线：首个为 {first_stop_line_key}，重复项为 {duplicate_stop_line_key}"
            ),
            DiagnosticPayload::OrphanStopLine {
                stop_line_key,
                edge_key,
            } => write!(
                formatter,
                "停止线 {stop_line_key} 位于终止边 {edge_key}，无法形成机动路径转换"
            ),
            DiagnosticPayload::UnreferencedStopLine {
                stop_line_key,
                edge_key,
            } => write!(
                formatter,
                "停止线 {stop_line_key} 位于非终止边 {edge_key}，但未被任何机动门引用"
            ),
            DiagnosticPayload::MissingManeuverPathCoverage {
                stop_line_key,
                from_edge_key,
                to_edge_key,
            } => write!(
                formatter,
                "停止线 {stop_line_key} 启用了入口机动门，但车道图转换 {from_edge_key} -> {to_edge_key} 没有候选机动路径"
            ),
            DiagnosticPayload::MissingManeuverGateCoverage {
                stop_line_key,
                edge_key,
                maneuver_path_key,
            } => write!(
                formatter,
                "停止线 {stop_line_key} 所在边 {edge_key} 的候选机动路径 {maneuver_path_key} 缺少 transitionIndex=0 入口机动门"
            ),
            DiagnosticPayload::InvalidWaitingZoneCapacity { waiting_zone_key } => write!(
                formatter,
                "等待区 {waiting_zone_key} 的 maxOccupancy 必须大于零"
            ),
            DiagnosticPayload::WaitingZoneGatePathMismatch {
                waiting_zone_key,
                gate_role,
                gate_key,
                declared_path_key,
                gate_path_key,
            } => write!(
                formatter,
                "等待区 {waiting_zone_key} 的 {} {gate_key} 属于机动路径 {gate_path_key}，与声明路径 {declared_path_key} 不一致",
                gate_role.as_str()
            ),
            DiagnosticPayload::InvalidWaitingZoneGateOrder {
                waiting_zone_key,
                entry_transition_index,
                release_transition_index,
            } => write!(
                formatter,
                "等待区 {waiting_zone_key} 的入口转换 {entry_transition_index} 必须严格早于释放转换 {release_transition_index}"
            ),
            DiagnosticPayload::OverlappingWaitingZones {
                maneuver_path_key,
                first_waiting_zone_key,
                second_waiting_zone_key,
            } => write!(
                formatter,
                "机动路径 {maneuver_path_key} 上的等待区 {first_waiting_zone_key} 与 {second_waiting_zone_key} 内部重叠或嵌套"
            ),
            DiagnosticPayload::EmptySignalControllerGroups {
                signal_controller_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 必须至少拥有一个信号组"
            ),
            DiagnosticPayload::EmptySignalControllerPhases {
                signal_controller_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 必须至少声明一个相位"
            ),
            DiagnosticPayload::DuplicateSignalControllerGroup {
                signal_controller_key,
                signal_group_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 重复拥有信号组 {signal_group_key}"
            ),
            DiagnosticPayload::SignalGroupMultipleControllers {
                signal_group_key,
                first_controller_key,
                duplicate_controller_key,
            } => write!(
                formatter,
                "信号组 {signal_group_key} 同时被控制器 {first_controller_key} 与 {duplicate_controller_key} 拥有"
            ),
            DiagnosticPayload::UnownedSignalGroup { signal_group_key } => write!(
                formatter,
                "信号组 {signal_group_key} 没有唯一的信号控制器所有者"
            ),
            DiagnosticPayload::UnusedSignalGroup { signal_group_key } => {
                write!(formatter, "信号组 {signal_group_key} 未被任何机动门使用")
            }
            DiagnosticPayload::DuplicateSignalPhaseKey {
                signal_controller_key,
                signal_phase_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 重复声明相位键 {signal_phase_key}"
            ),
            DiagnosticPayload::InvalidSignalPhaseDuration {
                signal_controller_key,
                signal_phase_key,
                duration_ms,
                max_inclusive,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 的相位 {signal_phase_key} 持续时间 {duration_ms} ms 非法：必须位于 1..={max_inclusive}"
            ),
            DiagnosticPayload::DuplicateSignalPhaseGroup {
                signal_controller_key,
                signal_phase_key,
                signal_group_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 的相位 {signal_phase_key} 重复声明信号组 {signal_group_key}"
            ),
            DiagnosticPayload::UnknownSignalPhaseGroup {
                signal_controller_key,
                signal_phase_key,
                signal_group_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 的相位 {signal_phase_key} 引用了不属于该控制器的信号组 {signal_group_key}"
            ),
            DiagnosticPayload::MissingSignalPhaseGroup {
                signal_controller_key,
                signal_phase_key,
                signal_group_key,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 的相位 {signal_phase_key} 缺少信号组 {signal_group_key} 的状态"
            ),
            DiagnosticPayload::SignalCycleDurationOverflow {
                signal_controller_key,
                max_inclusive,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 的循环持续时间超过可移植上限 {max_inclusive} ms"
            ),
            DiagnosticPayload::InvalidSignalControllerOffset {
                signal_controller_key,
                offset_ms,
                cycle_duration_ms,
                max_inclusive,
            } => write!(
                formatter,
                "信号控制器 {signal_controller_key} 的偏移 {offset_ms} ms 非法：必须不超过 {max_inclusive} 且严格小于循环时长 {cycle_duration_ms} ms"
            ),
            DiagnosticPayload::InvalidParkingAnchorProgress {
                parking_space_key,
                role,
                lane_edge_key,
                progress_bits,
                edge_length_bits: _,
                min_progress_mm,
                max_progress_mm,
            } => write!(
                formatter,
                "停车位 {parking_space_key} 的 {} 锚点在车道图边 {lane_edge_key} 上进度为 {} m；量化后必须位于 {min_progress_mm}..={max_progress_mm} mm",
                role.as_str(),
                f64::from_bits(*progress_bits),
            ),
            DiagnosticPayload::InvalidParkingSpaceGeometry {
                parking_space_key,
                field,
                value_bits,
                violation,
            } => write!(
                formatter,
                "停车位 {parking_space_key} 的 {}={} 非法：{}",
                field.as_str(),
                f64::from_bits(*value_bits),
                ParkingGeometryViolationDisplay(*violation),
            ),
            DiagnosticPayload::InvalidParkingFacilityVirtualPool {
                parking_facility_key,
                virtual_capacity,
                virtual_entry_count,
                virtual_exit_count,
            } => write!(
                formatter,
                "停车设施 {parking_facility_key} 的虚拟池非法：virtualCapacity={virtual_capacity}，入口 {virtual_entry_count} 个，出口 {virtual_exit_count} 个；容量为零时两组必须为空，容量非零时两组都必须非空"
            ),
            DiagnosticPayload::DuplicateParkingFacilityVirtualAnchor {
                parking_facility_key,
                role,
                lane_edge_stable_id,
                progress_mm,
            } => write!(
                formatter,
                "停车设施 {parking_facility_key} 的 {} 集合重复包含车道图边 {lane_edge_stable_id:x} 上的 {progress_mm} mm 锚点",
                role.as_str(),
            ),
            DiagnosticPayload::OrphanParkingFacility {
                parking_facility_key,
            } => {
                write!(formatter, "停车设施 {parking_facility_key} 的总容量为零")
            }
            DiagnosticPayload::ParticipantClassInheritanceCycle {
                participant_class_key,
            } => write!(
                formatter,
                "参与者类别 {participant_class_key} 所在的单继承链形成循环"
            ),
            DiagnosticPayload::InvalidVehicleProfileValue {
                vehicle_profile_key,
                field,
                value_bits,
                violation,
            } => write!(
                formatter,
                "车辆配置 {vehicle_profile_key} 的 {field}={} 非法：{}",
                f64::from_bits(*value_bits),
                ScalarViolationDisplay(*violation),
            ),
            DiagnosticPayload::InvalidVehicleProfileDecelerationOrder {
                vehicle_profile_key,
                comfortable_deceleration_bits,
                emergency_deceleration_bits,
            } => write!(
                formatter,
                "车辆配置 {vehicle_profile_key} 的 emergencyDeceleration={} 必须不小于 comfortableDeceleration={}",
                f64::from_bits(*emergency_deceleration_bits),
                f64::from_bits(*comfortable_deceleration_bits),
            ),
            DiagnosticPayload::InvalidSpatialGeometry {
                canonical_frame_key,
                lane_edge_key,
                related_lane_edge_key,
                violation,
            } => {
                write!(formatter, "车道图边 {lane_edge_key} 的规范空间几何")?;
                if let Some(frame_key) = canonical_frame_key {
                    write!(formatter, "（规范坐标框架 {frame_key}）")?;
                }
                if let Some(related_key) = related_lane_edge_key {
                    write!(formatter, "（关联边 {related_key}）")?;
                }
                write!(
                    formatter,
                    "非法：{}",
                    SpatialGeometryViolationDisplay(*violation)
                )
            }
            DiagnosticPayload::DivergingBranch {
                shared_edge_key,
                follower_branch_keys,
                leader_branch_keys,
                failure,
            } => {
                write!(
                    formatter,
                    "车道图边 {shared_edge_key} 末端的分流，前车驶入分支 {}、后车驶入分支 {} 时，",
                    BranchDisplay(leader_branch_keys),
                    BranchDisplay(follower_branch_keys),
                )?;
                match failure {
                    DivergingBranchFailure::NeverClears => {
                        formatter.write_str("前车再次驶入走过的边仍没有让开后车")
                    }
                    DivergingBranchFailure::SearchLimitExceeded { limit, observed } => write!(
                        formatter,
                        "搜索让开位置已经过 {observed} 条边，超出 {}={limit}",
                        CompileLimitDimension::DivergingBranchSearchEdgeCount.as_str(),
                    ),
                }
            }
            DiagnosticPayload::InvalidFacilityBandGeometry {
                canonical_frame_key,
                facility_band_key,
                violation,
            } => {
                write!(formatter, "设施带 {facility_band_key} 的规范空间几何")?;
                if let Some(frame_key) = canonical_frame_key {
                    write!(formatter, "（规范坐标框架 {frame_key}）")?;
                }
                write!(
                    formatter,
                    "非法：{}",
                    SpatialGeometryViolationDisplay(*violation)
                )
            }
            DiagnosticPayload::EmptyAccessRuleParticipantClasses { access_rule_key } => write!(
                formatter,
                "准入规则 {access_rule_key} 必须至少引用一个参与者类别"
            ),
            DiagnosticPayload::AccessCapabilityUnavailable {
                access_rule_key,
                capability,
            } => write!(
                formatter,
                "准入规则 {access_rule_key} 请求的能力 {} 在首版静态编译中不可用",
                capability.as_str()
            ),
            DiagnosticPayload::InvalidAccessRegulationString {
                access_rule_key,
                field,
                character_count,
            } => write!(
                formatter,
                "准入规则 {access_rule_key} 的法规来源字段 {} 含 {character_count} 个字符；必须位于 1 到 128 个字符",
                field.as_str()
            ),
            DiagnosticPayload::AccessRegulationMismatch {
                first_rule_key,
                first_jurisdiction,
                first_version,
                second_rule_key,
                second_jurisdiction,
                second_version,
            } => write!(
                formatter,
                "准入规则 {second_rule_key} 的法规来源 ({second_jurisdiction}, {second_version}) 与规则 {first_rule_key} 的 ({first_jurisdiction}, {first_version}) 不一致"
            ),
            DiagnosticPayload::AccessRuleAmbiguity {
                plane,
                target_kind,
                target_key,
                participant_class_key,
                first_rule_key,
                second_rule_key,
            } => write!(
                formatter,
                "准入{}平面中，{} {target_key} 对参与者类别 {participant_class_key} 的规则 {first_rule_key} 与 {second_rule_key} 完全并列但效果相反",
                plane.as_str(),
                target_kind.slug()
            ),
            DiagnosticPayload::InvalidCanonicalIdentity {
                entity_kind,
                stable_key,
                violation,
            } => write!(
                formatter,
                "{} 声明 {stable_key} 的规范身份非法：{}",
                entity_kind.slug(),
                CanonicalIdentityViolationDisplay(*violation)
            ),
            DiagnosticPayload::DuplicateCanonicalIdentity {
                entity_kind,
                stable_id,
            } => write!(
                formatter,
                "{} 完整规范身份重复，StableId128 为 {stable_id:x}",
                entity_kind.slug()
            ),
            DiagnosticPayload::IdentityDigestCollision {
                entity_kind,
                stable_id,
            } => write!(
                formatter,
                "{} 的不同规范身份产生相同 StableId128 {stable_id:x}",
                entity_kind.slug()
            ),
        }
    }
}

impl AccessCapability {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::FacilityBandTarget => "facilityBandTarget",
            Self::TimeWindows => "timeWindows",
        }
    }
}

impl AccessPlane {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Edge => "车道图边",
            Self::ManeuverPath => "机动路径",
        }
    }
}

impl AccessRegulationField {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Jurisdiction => "jurisdiction",
            Self::Version => "version",
            Self::Source => "source",
        }
    }
}

pub(super) struct CanonicalIdentityViolationDisplay(CanonicalIdentityViolation);

impl fmt::Display for CanonicalIdentityViolationDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            CanonicalIdentityViolation::FieldCountMismatch { expected, actual } => {
                write!(formatter, "字段数不匹配，要求 {expected}，实际 {actual}")
            }
            CanonicalIdentityViolation::UnknownFieldTag { position, tag } => {
                write!(formatter, "字段位置 {position} 使用未知标签 {tag}")
            }
            CanonicalIdentityViolation::UnexpectedFieldTag {
                position,
                expected,
                actual,
            } => write!(
                formatter,
                "字段位置 {position} 要求标签 {expected}，实际为 {actual}"
            ),
            CanonicalIdentityViolation::InvalidAsciiField { tag, violation } => write!(
                formatter,
                "标签 {tag} 的 ASCII 值非法：{}",
                SourceTextViolationDisplay(violation)
            ),
            CanonicalIdentityViolation::InvalidStableIdLength { tag, actual } => write!(
                formatter,
                "标签 {tag} 的 StableId128 必须为 16 字节，实际为 {actual}"
            ),
            CanonicalIdentityViolation::FieldByteLengthOverflow { tag, actual } => write!(
                formatter,
                "标签 {tag} 的字段字节数不能写入 u32，实际为 {actual}"
            ),
            CanonicalIdentityViolation::CanonicalByteLengthOverflow { actual } => write!(
                formatter,
                "规范身份总字节数不能由当前平台表示，实际为 {actual}"
            ),
            CanonicalIdentityViolation::UnconstructibleKind { kind } => {
                write!(formatter, "种类代码 {kind} 是保留空位，不得编码")
            }
        }
    }
}

pub(crate) struct ScalarViolationDisplay(pub(crate) ScalarViolation);

impl fmt::Display for ScalarViolationDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            ScalarViolation::NotFinite => formatter.write_str("必须是有限数"),
            ScalarViolation::NotGreaterThan {
                exclusive_minimum_bits,
            } => write!(
                formatter,
                "必须严格大于 {}",
                f64::from_bits(exclusive_minimum_bits)
            ),
            ScalarViolation::NotLessThan {
                inclusive_minimum_bits,
            } => write!(
                formatter,
                "必须大于或等于 {}",
                f64::from_bits(inclusive_minimum_bits)
            ),
            ScalarViolation::NotAtMost {
                inclusive_maximum_bits,
            } => write!(
                formatter,
                "必须小于或等于 {}",
                f64::from_bits(inclusive_maximum_bits)
            ),
            ScalarViolation::OutsideClosedMillimetreRange {
                min_mm,
                max_mm,
                actual_mm,
            } => write!(
                formatter,
                "量化后必须位于 {min_mm}..={max_mm} mm，实际为 {actual_mm} mm"
            ),
            ScalarViolation::OutsideClosedF32Range { min_bits, max_bits } => write!(
                formatter,
                "量化后必须位于 {}..={}",
                f32::from_bits(min_bits),
                f32::from_bits(max_bits)
            ),
            ScalarViolation::QuantizeFailed => formatter.write_str("无法量化到毫米"),
            ScalarViolation::UnsupportedVehicleConfiguration => {
                formatter.write_str("该车型构型尚不支持刚性双轴求证")
            }
            ScalarViolation::VehicleGeometryConstraint => {
                formatter.write_str("车型几何标量或量化后的尺寸关系不满足约束")
            }
        }
    }
}

pub(super) struct ParkingGeometryViolationDisplay(ParkingGeometryViolation);

impl fmt::Display for ParkingGeometryViolationDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            ParkingGeometryViolation::NotFinite => formatter.write_str("必须是有限数"),
            ParkingGeometryViolation::QuantizeFailed => formatter.write_str("无法量化到毫米"),
            ParkingGeometryViolation::OutsideClosedMillimetreRange {
                min_mm,
                max_mm,
                actual_mm,
            } => write!(
                formatter,
                "量化后必须位于 {min_mm}..={max_mm} mm，实际为 {actual_mm} mm"
            ),
            ParkingGeometryViolation::AbsoluteOutsideClosedMillimetreRange {
                min_abs_mm,
                max_abs_mm,
                actual_abs_mm,
            } => write!(
                formatter,
                "量化后绝对值必须位于 {min_abs_mm}..={max_abs_mm} mm，实际为 {actual_abs_mm} mm"
            ),
            ParkingGeometryViolation::OutsideHalfOpenRange {
                minimum_inclusive_bits,
                maximum_exclusive_bits,
            } => write!(
                formatter,
                "量化并折叠后必须位于 [{}, {})",
                f32::from_bits(minimum_inclusive_bits),
                f32::from_bits(maximum_exclusive_bits)
            ),
        }
    }
}

/// 依次列出分支经过的边；较长的分支只列开头几条和总数。
struct BranchDisplay<'a>(&'a [Box<str>]);

impl fmt::Display for BranchDisplay<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        const LISTED: usize = 8;
        for (index, key) in self.0.iter().take(LISTED).enumerate() {
            if index > 0 {
                formatter.write_str(" → ")?;
            }
            formatter.write_str(key)?;
        }
        if self.0.len() > LISTED {
            write!(formatter, " → …（共 {} 条边）", self.0.len())?;
        }
        Ok(())
    }
}

pub(super) struct SpatialGeometryViolationDisplay(SpatialGeometryViolation);

impl fmt::Display for SpatialGeometryViolationDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            SpatialGeometryViolation::InvalidConflictZoneRegion(violation) => match violation {
                ConflictZoneRegionViolation::PointCountExceeded { maximum, actual } => write!(
                    formatter,
                    "冲突区 region 的 ring 有 {actual} 个点，最多允许 {maximum} 个"
                ),
                ConflictZoneRegionViolation::NonFiniteAuthoringCoordinate {
                    point_index,
                    axis,
                    value_bits,
                } => write!(
                    formatter,
                    "冲突区 region 第 {point_index} 点的编制 {}={} 不是有限数",
                    axis.as_str(),
                    f64::from_bits(value_bits)
                ),
                ConflictZoneRegionViolation::AuthoringCoordinateOutOfRange {
                    point_index,
                    axis,
                    value_bits,
                } => write!(
                    formatter,
                    "冲突区 region 第 {point_index} 点的编制 {}={} 超出 canonical Spatial 范围",
                    axis.as_str(),
                    f64::from_bits(value_bits)
                ),
                ConflictZoneRegionViolation::QuantizedHeightOrder {
                    min_y_bits,
                    max_y_bits,
                } => write!(
                    formatter,
                    "冲突区 region 量化后的 minY={} 必须严格小于 maxY={}",
                    f32::from_bits(min_y_bits),
                    f32::from_bits(max_y_bits)
                ),
                ConflictZoneRegionViolation::DuplicateQuantizedPoint {
                    first_index,
                    duplicate_index,
                } => write!(
                    formatter,
                    "冲突区 region 第 {duplicate_index} 点与第 {first_index} 点量化后重复"
                ),
                ConflictZoneRegionViolation::NonPositiveArea => {
                    formatter.write_str("冲突区 region 量化后面积为零")
                }
                ConflictZoneRegionViolation::SelfIntersection {
                    first_edge,
                    second_edge,
                } => write!(
                    formatter,
                    "冲突区 region 的第 {first_edge} 边与第 {second_edge} 边发生非法相交或接触"
                ),
            },
            SpatialGeometryViolation::DuplicateConflictZoneRegion => {
                formatter.write_str("同一 ConflictZone 被重复绑定空间 region")
            }
            SpatialGeometryViolation::InsufficientPoints { minimum, actual } => {
                write!(formatter, "中心线至少需要 {minimum} 个点，实际为 {actual}")
            }
            SpatialGeometryViolation::NonFiniteCoordinate {
                point_index,
                axis,
                value_bits,
            } => {
                write!(
                    formatter,
                    "第 {point_index} 点的 {}={} 不是有限数",
                    axis.as_str(),
                    f32::from_bits(value_bits)
                )
            }
            SpatialGeometryViolation::CoordinateOutOfRange {
                point_index,
                axis,
                value_bits,
                minimum_bits,
                maximum_bits,
            } => write!(
                formatter,
                "第 {point_index} 点的 {}={} 不在 [{}, {}]",
                axis.as_str(),
                f32::from_bits(value_bits),
                f32::from_bits(minimum_bits),
                f32::from_bits(maximum_bits)
            ),
            SpatialGeometryViolation::DuplicateEdgeBinding => {
                formatter.write_str("同一车道图边被重复绑定")
            }
            SpatialGeometryViolation::MissingEdgeBinding => {
                formatter.write_str("启用空间几何后该车道图边缺少中心线")
            }
            SpatialGeometryViolation::MissingGeometryProfiles => {
                formatter.write_str("已编译 authoring 几何缺少位置/方向配置档")
            }
            SpatialGeometryViolation::GeometryProfileMismatch {
                expected_accuracy_code,
                expected_direction_code,
                actual_accuracy_code,
                actual_direction_code,
            } => write!(
                formatter,
                "同一编译单元混用了几何配置档：期望 ({expected_accuracy_code}, {expected_direction_code})，实际 ({actual_accuracy_code}, {actual_direction_code})"
            ),
            SpatialGeometryViolation::MissingCanonicalFrame => {
                formatter.write_str("中心线没有可解析或可从机动路径唯一推导的 canonical frame")
            }
            SpatialGeometryViolation::ManeuverPathFrameMismatch => {
                formatter.write_str("同一机动路径的 entry 与 exit 属于不同 canonical frame")
            }
            SpatialGeometryViolation::InternalEdgeFrameConflict => {
                formatter.write_str("共享 internal edge 从不同机动路径推导出冲突 canonical frame")
            }
            SpatialGeometryViolation::DegenerateSegment {
                segment_index,
                length_bits,
                minimum_bits,
            } => write!(
                formatter,
                "第 {segment_index} 线段长度 {} 必须严格大于 {} 米",
                f32::from_bits(length_bits),
                f32::from_bits(minimum_bits)
            ),
            SpatialGeometryViolation::DegenerateProjectedUp {
                segment_index,
                projected_up_bits,
                minimum_bits,
            } => write!(
                formatter,
                "第 {segment_index} 线段的水平投影长度 {} 必须不小于 {}",
                f32::from_bits(projected_up_bits),
                f32::from_bits(minimum_bits)
            ),
            SpatialGeometryViolation::ArcLengthAccumulationFailed {
                segment_index,
                accumulated_bits,
                segment_length_bits,
            } => write!(
                formatter,
                "第 {segment_index} 线段无法把长度 {} 米累加到 {} 米并保持有限且严格递增",
                f32::from_bits(segment_length_bits),
                f32::from_bits(accumulated_bits)
            ),
            SpatialGeometryViolation::LengthMismatch {
                expected_length_bits,
                geometry_length_bits,
                tolerance_bits,
            } => write!(
                formatter,
                "中心线长度 {} 与声明长度 {} 米的差超过容差 {} 米",
                f32::from_bits(geometry_length_bits),
                f64::from_bits(expected_length_bits),
                f64::from_bits(tolerance_bits)
            ),
            SpatialGeometryViolation::ConnectedEdgesUseDifferentFrames => {
                formatter.write_str("直接连接的两条边属于不同 canonical frame")
            }
            SpatialGeometryViolation::DiscontinuousJoin {
                distance_bits,
                tolerance_bits,
            } => write!(
                formatter,
                "连接端点距离 {} 米超过容差 {} 米",
                f64::from_bits(distance_bits),
                f64::from_bits(tolerance_bits)
            ),
            SpatialGeometryViolation::DirectionDiscontinuity {
                dot_bits,
                lhs_bits,
                rhs_bits,
            } => write!(
                formatter,
                "相连 edge 方向不连续：dot={}，dot²={}，最低加权范数={}",
                f64::from_bits(dot_bits),
                f64::from_bits(lhs_bits),
                f64::from_bits(rhs_bits)
            ),
        }
    }
}

pub(super) struct FacilityKindViolationDisplay(FacilityKindViolation);

impl fmt::Display for FacilityKindViolationDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            FacilityKindViolation::InvalidToken(violation) => {
                write!(
                    formatter,
                    "token 非法：{}",
                    SourceTextViolationDisplay(violation)
                )
            }
            FacilityKindViolation::Unknown => formatter.write_str("未登记的物理设施类别"),
            FacilityKindViolation::CategoryMismatch { actual } => write!(
                formatter,
                "实际类别为 {}",
                match actual {
                    FacilityKindCategory::LaneBearing => "lane-bearing",
                    FacilityKindCategory::NonTraversable => "non-traversable",
                }
            ),
        }
    }
}

pub(super) struct SourceTextViolationDisplay(SourceTextViolation);

impl fmt::Display for SourceTextViolationDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            SourceTextViolation::Empty => formatter.write_str("不得为空"),
            SourceTextViolation::TooLong { limit, observed } => {
                write!(formatter, "字节数超过上限，允许 {limit}，实际 {observed}")
            }
            SourceTextViolation::NonAscii { byte_index } => {
                write!(formatter, "字节位置 {byte_index} 不是 ASCII")
            }
            SourceTextViolation::InvalidFirstByte { byte } => {
                write!(formatter, "首字节 0x{byte:02x} 不是 ASCII 字母或数字")
            }
            SourceTextViolation::InvalidTokenByte { byte_index, byte } => write!(
                formatter,
                "字节位置 {byte_index} 包含非法 ASCII 令牌字节 0x{byte:02x}"
            ),
            SourceTextViolation::ControlByte { byte_index, byte } => {
                write!(formatter, "字节位置 {byte_index} 包含控制字节 0x{byte:02x}")
            }
            SourceTextViolation::ReservedDelimiter { byte_index } => write!(
                formatter,
                "字节位置 {byte_index} 包含为限定引用保留的 :: 分隔符"
            ),
        }
    }
}
