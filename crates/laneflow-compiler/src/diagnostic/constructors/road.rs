use super::super::Diagnostic;
use super::super::code::DiagnosticCode;
use super::super::payload::DiagnosticPayload;
use super::super::violation::{
    DivergingBranchFailure, SourceTextViolation, SpatialGeometryViolation,
};
use crate::SourceLocation;
use crate::declaration::{FacilityKindCategory, FacilityKindViolation, ScalarViolation};
use laneflow_static_contract::{EntityKind, FieldTag};

impl Diagnostic {
    /// 构造 Identity v1 显式 ASCII 领域字段违反来源 token 规则的诊断。
    pub(crate) fn invalid_identity_ascii_field(
        entity_kind: EntityKind,
        stable_key: &str,
        field_tag: FieldTag,
        violation: SourceTextViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidIdentityAsciiField,
            DiagnosticPayload::InvalidIdentityAsciiField {
                entity_kind,
                stable_key: stable_key.into(),
                field_tag,
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造车道图边长度不是满足当前契约的有限 `f64` 米值的诊断。
    pub(crate) fn invalid_lane_edge_length(
        stable_key: &str,
        value: f64,
        violation: ScalarViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidLaneEdgeLength,
            DiagnosticPayload::InvalidLaneEdgeLength {
                stable_key: stable_key.into(),
                value_bits: value.to_bits(),
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造基础道路限速不是严格为正的有限 `f64` 米每秒值的诊断。
    pub(crate) fn invalid_lane_edge_speed_limit(
        stable_key: &str,
        value: f64,
        violation: ScalarViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidLaneEdgeSpeedLimit,
            DiagnosticPayload::InvalidLaneEdgeSpeedLimit {
                stable_key: stable_key.into(),
                value_bits: value.to_bits(),
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造车辆配置的 IIDM 数值违反编译器车辆配置契约的诊断。
    pub(crate) fn invalid_vehicle_profile_value(
        vehicle_profile_key: &str,
        field: &'static str,
        value: f64,
        violation: ScalarViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidVehicleProfileValue,
            DiagnosticPayload::InvalidVehicleProfileValue {
                vehicle_profile_key: vehicle_profile_key.into(),
                field: field.into(),
                value_bits: value.to_bits(),
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(vehicle_profile_key.into()),
        )
    }

    /// 构造车辆配置紧急减速度小于舒适减速度的诊断。
    pub(crate) fn invalid_vehicle_profile_deceleration_order(
        vehicle_profile_key: &str,
        comfortable_deceleration: f64,
        emergency_deceleration: f64,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidVehicleProfileDecelerationOrder,
            DiagnosticPayload::InvalidVehicleProfileDecelerationOrder {
                vehicle_profile_key: vehicle_profile_key.into(),
                comfortable_deceleration_bits: comfortable_deceleration.to_bits(),
                emergency_deceleration_bits: emergency_deceleration.to_bits(),
            },
            Some(primary_span),
            Box::default(),
            Some(vehicle_profile_key.into()),
        )
    }

    /// 构造规范空间几何违反点、线段、长度绑定或覆盖完整性约束的诊断。
    pub(crate) fn invalid_spatial_geometry(
        canonical_frame_key: Option<&str>,
        lane_edge_key: &str,
        related_lane_edge_key: Option<&str>,
        violation: SpatialGeometryViolation,
        primary_span: impl Into<SourceLocation>,
        related_span: Option<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidSpatialGeometry,
            DiagnosticPayload::InvalidSpatialGeometry {
                canonical_frame_key: canonical_frame_key.map(Into::into),
                lane_edge_key: lane_edge_key.into(),
                related_lane_edge_key: related_lane_edge_key.map(Into::into),
                violation,
            },
            Some(primary_span),
            related_span.map_or_else(
                || Vec::new().into_boxed_slice(),
                |span| vec![span].into_boxed_slice(),
            ),
            Some(lane_edge_key.into()),
        )
    }

    /// 构造求不出一对分支让开位置的诊断；主要位置是共用边，关联位置是两条分支的首边。
    pub(crate) fn diverging_branch(
        shared_edge_key: &str,
        follower_branch_keys: Box<[Box<str>]>,
        leader_branch_keys: Box<[Box<str>]>,
        failure: DivergingBranchFailure,
        primary_span: impl Into<SourceLocation>,
        related_spans: Box<[SourceLocation]>,
    ) -> Self {
        Self::error_with_context(
            match failure {
                DivergingBranchFailure::NeverClears => DiagnosticCode::DivergingBranchNeverClears,
                DivergingBranchFailure::SearchLimitExceeded { .. } => {
                    DiagnosticCode::DivergingBranchSearchLimit
                }
            },
            DiagnosticPayload::DivergingBranch {
                shared_edge_key: shared_edge_key.into(),
                follower_branch_keys,
                leader_branch_keys,
                failure,
            },
            Some(primary_span),
            related_spans,
            Some(shared_edge_key.into()),
        )
    }

    /// 构造不可遍历设施带规范中心线违反点、长度或 frame 约束的诊断。
    pub(crate) fn invalid_facility_band_geometry(
        canonical_frame_key: Option<&str>,
        facility_band_key: &str,
        violation: SpatialGeometryViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidFacilityBandGeometry,
            DiagnosticPayload::InvalidFacilityBandGeometry {
                canonical_frame_key: canonical_frame_key.map(Into::into),
                facility_band_key: facility_band_key.into(),
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(facility_band_key.into()),
        )
    }

    /// 构造同一车道图边重复列出相同下游目标的诊断。
    pub(crate) fn duplicate_lane_edge_successor(
        stable_key: &str,
        target_namespace: &str,
        target_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateLaneEdgeSuccessor,
            DiagnosticPayload::DuplicateLaneEdgeSuccessor {
                stable_key: stable_key.into(),
                target_namespace: target_namespace.into(),
                target_key: target_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造道路区段或设施带使用未知或类别不匹配物理设施 token 的诊断。
    pub(crate) fn invalid_facility_kind(
        entity_kind: EntityKind,
        stable_key: &str,
        kind_id: &str,
        expected_category: FacilityKindCategory,
        violation: FacilityKindViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidFacilityKind,
            DiagnosticPayload::InvalidFacilityKind {
                entity_kind,
                stable_key: stable_key.into(),
                kind_id: kind_id.into(),
                expected_category,
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造道路区段没有声明任何编制车道的诊断。
    pub(crate) fn empty_road_section_lanes(
        stable_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyRoadSectionLanes,
            DiagnosticPayload::EmptyRoadSectionLanes {
                stable_key: stable_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造编制车道没有声明任何车道图边覆盖的诊断。
    pub(crate) fn empty_authoring_lane_edge_chain(
        stable_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyAuthoringLaneEdgeChain,
            DiagnosticPayload::EmptyAuthoringLaneEdgeChain {
                stable_key: stable_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造同一编制车道覆盖链重复引用同一车道图边的诊断。
    pub(crate) fn duplicate_authoring_lane_edge(
        stable_key: &str,
        target_namespace: &str,
        target_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateAuthoringLaneEdge,
            DiagnosticPayload::DuplicateAuthoringLaneEdge {
                stable_key: stable_key.into(),
                target_namespace: target_namespace.into(),
                target_key: target_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造道路走廊没有声明任何横断面成员的诊断。
    pub(crate) fn empty_road_corridor_elements(
        stable_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyRoadCorridorElements,
            DiagnosticPayload::EmptyRoadCorridorElements {
                stable_key: stable_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造同一道路走廊的有序横断面重复引用同一成员的诊断。
    pub(crate) fn duplicate_road_corridor_element(
        stable_key: &str,
        target_kind: EntityKind,
        target_namespace: &str,
        target_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateRoadCorridorElement,
            DiagnosticPayload::DuplicateRoadCorridorElement {
                stable_key: stable_key.into(),
                target_kind,
                target_namespace: target_namespace.into(),
                target_key: target_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造必须进入横断面所有者树的实体没有任何道路走廊父项的诊断。
    pub(crate) fn missing_cross_section_owner(
        entity_kind: EntityKind,
        stable_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::MissingCrossSectionOwner,
            DiagnosticPayload::MissingCrossSectionOwner {
                entity_kind,
                stable_key: stable_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造横断面实体被多个道路走廊拥有的诊断。
    pub(crate) fn multiple_cross_section_owners(
        entity_kind: EntityKind,
        stable_key: &str,
        first_owner_key: &str,
        second_owner_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_owner_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::MultipleCrossSectionOwners,
            DiagnosticPayload::MultipleCrossSectionOwners {
                entity_kind,
                stable_key: stable_key.into(),
                first_owner_key: first_owner_key.into(),
                second_owner_key: second_owner_key.into(),
            },
            Some(primary_span),
            Box::new([first_owner_span.into()]),
            Some(stable_key.into()),
        )
    }

    /// 构造道路走廊的参考道路区段不属于自身有序成员的诊断。
    pub(crate) fn invalid_corridor_reference_section(
        corridor_key: &str,
        target_namespace: &str,
        target_key: &str,
        primary_span: impl Into<SourceLocation>,
        corridor_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidCorridorReferenceSection,
            DiagnosticPayload::InvalidCorridorReferenceSection {
                corridor_key: corridor_key.into(),
                target_namespace: target_namespace.into(),
                target_key: target_key.into(),
            },
            Some(primary_span),
            Box::new([corridor_span.into()]),
            Some(corridor_key.into()),
        )
    }

    /// 构造编制车道覆盖链中相邻车道图边没有直接连接的诊断。
    pub(crate) fn disconnected_authoring_lane_edge_chain(
        lane_key: &str,
        predecessor_key: &str,
        successor_key: &str,
        primary_span: impl Into<SourceLocation>,
        predecessor_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DisconnectedAuthoringLaneEdgeChain,
            DiagnosticPayload::DisconnectedAuthoringLaneEdgeChain {
                lane_key: lane_key.into(),
                predecessor_key: predecessor_key.into(),
                successor_key: successor_key.into(),
            },
            Some(primary_span),
            Box::new([predecessor_span.into()]),
            Some(lane_key.into()),
        )
    }

    /// 构造同一车道图边被多个编制车道覆盖的诊断。
    pub(crate) fn multiple_authoring_lane_owners(
        edge_key: &str,
        first_lane_key: &str,
        second_lane_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_lane_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::MultipleAuthoringLaneOwners,
            DiagnosticPayload::MultipleAuthoringLaneOwners {
                edge_key: edge_key.into(),
                first_lane_key: first_lane_key.into(),
                second_lane_key: second_lane_key.into(),
            },
            Some(primary_span),
            Box::new([first_lane_span.into()]),
            Some(edge_key.into()),
        )
    }

    /// 构造编制车道引用的车道组不属于同一道路区段的诊断。
    pub(crate) fn lane_group_parent_mismatch(
        lane_key: &str,
        lane_group_key: &str,
        lane_section_key: &str,
        group_section_key: &str,
        primary_span: impl Into<SourceLocation>,
        group_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::LaneGroupParentMismatch,
            DiagnosticPayload::LaneGroupParentMismatch {
                lane_key: lane_key.into(),
                lane_group_key: lane_group_key.into(),
                lane_section_key: lane_section_key.into(),
                group_section_key: group_section_key.into(),
            },
            Some(primary_span),
            Box::new([group_span.into()]),
            Some(lane_key.into()),
        )
    }

    /// 构造车道组没有任何编制车道成员的诊断。
    pub(crate) fn empty_lane_group(
        stable_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyLaneGroup,
            DiagnosticPayload::EmptyLaneGroup {
                stable_key: stable_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造路口没有任何通行流向成员的诊断。
    pub(crate) fn empty_junction(
        junction_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyJunction,
            DiagnosticPayload::EmptyJunction {
                junction_key: junction_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(junction_key.into()),
        )
    }

    /// 构造通行流向没有任何机动路径成员的诊断。
    pub(crate) fn empty_movement(
        movement_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyMovement,
            DiagnosticPayload::EmptyMovement {
                movement_key: movement_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(movement_key.into()),
        )
    }
}
