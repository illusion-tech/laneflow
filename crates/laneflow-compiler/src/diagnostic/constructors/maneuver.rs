use super::super::Diagnostic;
use super::super::code::DiagnosticCode;
use super::super::payload::DiagnosticPayload;
use super::super::violation::{
    JunctionEdgeSetViolation, ParkingAnchorRole, ParkingGeometryField, ParkingGeometryViolation,
    WaitingZoneGateRole,
};
use crate::SourceLocation;
use laneflow_static_contract::StableId128;

/// 停车锚点进度诊断保留的来源取值与闭合毫米区间。
///
/// 两个米制字段保留来源原值，载荷按位记录；毫米区间是该锚点允许的闭合进度范围，
/// 准入阶段尚未取得车道图边长度时以空区间表示。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ParkingAnchorProgress {
    /// 锚点沿车道图边的来源进度，单位为米。
    pub(crate) progress_meters: f64,
    /// 所在车道图边的长度，单位为米。
    pub(crate) edge_length_meters: f64,
    /// 允许进度的闭合下界，单位为毫米。
    pub(crate) min_progress_mm: u32,
    /// 允许进度的闭合上界，单位为毫米。
    pub(crate) max_progress_mm: u32,
}

impl Diagnostic {
    /// 构造机动路径完整边序列中相邻边没有直接连接的诊断。
    pub(crate) fn disconnected_maneuver_path(
        path_key: &str,
        predecessor_key: &str,
        successor_key: &str,
        primary_span: impl Into<SourceLocation>,
        predecessor_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DisconnectedManeuverPath,
            DiagnosticPayload::DisconnectedManeuverPath {
                path_key: path_key.into(),
                predecessor_key: predecessor_key.into(),
                successor_key: successor_key.into(),
            },
            Some(primary_span),
            Box::new([predecessor_span.into()]),
            Some(path_key.into()),
        )
    }

    /// 构造两条机动路径声明相同完整遍历序列的诊断。
    pub(crate) fn duplicate_maneuver_path_sequence(
        first_path_key: &str,
        duplicate_path_key: &str,
        first_junction_key: &str,
        duplicate_junction_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateManeuverPathSequence,
            DiagnosticPayload::DuplicateManeuverPathSequence {
                first_path_key: first_path_key.into(),
                duplicate_path_key: duplicate_path_key.into(),
                first_junction_key: first_junction_key.into(),
                duplicate_junction_key: duplicate_junction_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(duplicate_path_key.into()),
        )
    }

    /// 构造同一内部边被不同路口排他声明的诊断。
    pub(crate) fn internal_edge_junction_conflict(
        edge_key: &str,
        first_junction_key: &str,
        duplicate_junction_key: &str,
        first_path_key: &str,
        duplicate_path_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InternalEdgeJunctionConflict,
            DiagnosticPayload::InternalEdgeJunctionConflict {
                edge_key: edge_key.into(),
                first_junction_key: first_junction_key.into(),
                duplicate_junction_key: duplicate_junction_key.into(),
                first_path_key: first_path_key.into(),
                duplicate_path_key: duplicate_path_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(edge_key.into()),
        )
    }

    /// 构造同一边同时被声明为路口内部边和任一路口边界边的诊断。
    pub(crate) fn internal_boundary_role_conflict(
        edge_key: &str,
        internal_path_key: &str,
        boundary_path_key: &str,
        primary_span: impl Into<SourceLocation>,
        internal_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InternalBoundaryRoleConflict,
            DiagnosticPayload::InternalBoundaryRoleConflict {
                edge_key: edge_key.into(),
                internal_path_key: internal_path_key.into(),
                boundary_path_key: boundary_path_key.into(),
            },
            Some(primary_span),
            Box::new([internal_span.into()]),
            Some(edge_key.into()),
        )
    }

    /// 构造路口显式 approach/internal 集与路径角色或 section-derived 边界不闭合的诊断。
    pub(crate) fn junction_edge_set_mismatch(
        junction_key: &str,
        edge_key: &str,
        path_key: Option<&str>,
        violation: JunctionEdgeSetViolation,
        primary_span: impl Into<SourceLocation>,
        related_span: Option<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::JunctionEdgeSetMismatch,
            DiagnosticPayload::JunctionEdgeSetMismatch {
                junction_key: junction_key.into(),
                edge_key: edge_key.into(),
                path_key: path_key.map(Into::into),
                violation,
            },
            Some(primary_span),
            related_span.into_iter().collect(),
            Some(edge_key.into()),
        )
    }

    /// 构造机动门引用的转换下标不在拥有路径合法范围内的诊断。
    pub(crate) fn maneuver_gate_transition_out_of_range(
        maneuver_gate_key: &str,
        maneuver_path_key: &str,
        transition_index: u32,
        transition_count: u32,
        primary_span: impl Into<SourceLocation>,
        path_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::ManeuverGateTransitionOutOfRange,
            DiagnosticPayload::ManeuverGateTransitionOutOfRange {
                maneuver_gate_key: maneuver_gate_key.into(),
                maneuver_path_key: maneuver_path_key.into(),
                transition_index,
                transition_count,
            },
            Some(primary_span),
            Box::new([path_span.into()]),
            Some(maneuver_gate_key.into()),
        )
    }

    /// 构造同一机动路径转换重复声明机动门的诊断。
    pub(crate) fn duplicate_maneuver_gate_path_transition(
        maneuver_path_key: &str,
        transition_index: u32,
        first_maneuver_gate_key: &str,
        duplicate_maneuver_gate_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateManeuverGatePathTransition,
            DiagnosticPayload::DuplicateManeuverGatePathTransition {
                maneuver_path_key: maneuver_path_key.into(),
                transition_index,
                first_maneuver_gate_key: first_maneuver_gate_key.into(),
                duplicate_maneuver_gate_key: duplicate_maneuver_gate_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(duplicate_maneuver_gate_key.into()),
        )
    }

    /// 构造机动门停止线不位于转换起始边末端的诊断。
    pub(crate) fn maneuver_gate_stop_line_mismatch(
        maneuver_gate_key: &str,
        stop_line_key: &str,
        path_from_edge_key: &str,
        stop_line_edge_key: &str,
        primary_span: impl Into<SourceLocation>,
        stop_line_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::ManeuverGateStopLineMismatch,
            DiagnosticPayload::ManeuverGateStopLineMismatch {
                maneuver_gate_key: maneuver_gate_key.into(),
                stop_line_key: stop_line_key.into(),
                path_from_edge_key: path_from_edge_key.into(),
                stop_line_edge_key: stop_line_edge_key.into(),
            },
            Some(primary_span),
            Box::new([stop_line_span.into()]),
            Some(maneuver_gate_key.into()),
        )
    }

    /// 构造同一车道图边重复声明停止线的诊断。
    pub(crate) fn duplicate_stop_line_edge(
        edge_key: &str,
        first_stop_line_key: &str,
        duplicate_stop_line_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateStopLineEdge,
            DiagnosticPayload::DuplicateStopLineEdge {
                edge_key: edge_key.into(),
                first_stop_line_key: first_stop_line_key.into(),
                duplicate_stop_line_key: duplicate_stop_line_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(duplicate_stop_line_key.into()),
        )
    }

    /// 构造停止线位于无法形成路径转换的终止边的诊断。
    pub(crate) fn orphan_stop_line(
        stop_line_key: &str,
        edge_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::OrphanStopLine,
            DiagnosticPayload::OrphanStopLine {
                stop_line_key: stop_line_key.into(),
                edge_key: edge_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stop_line_key.into()),
        )
    }

    /// 构造非终止边上的停止线未被任何机动门引用的诊断。
    pub(crate) fn unreferenced_stop_line(
        stop_line_key: &str,
        edge_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnreferencedStopLine,
            DiagnosticPayload::UnreferencedStopLine {
                stop_line_key: stop_line_key.into(),
                edge_key: edge_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(stop_line_key.into()),
        )
    }

    /// 构造启用入口门的停止线存在没有机动路径覆盖的下游转换的诊断。
    pub(crate) fn missing_maneuver_path_coverage(
        stop_line_key: &str,
        from_edge_key: &str,
        to_edge_key: &str,
        primary_span: impl Into<SourceLocation>,
        to_edge_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::MissingManeuverPathCoverage,
            DiagnosticPayload::MissingManeuverPathCoverage {
                stop_line_key: stop_line_key.into(),
                from_edge_key: from_edge_key.into(),
                to_edge_key: to_edge_key.into(),
            },
            Some(primary_span),
            Box::new([to_edge_span.into()]),
            Some(stop_line_key.into()),
        )
    }

    /// 构造启用入口门的停止线存在没有入口机动门覆盖的候选路径的诊断。
    pub(crate) fn missing_maneuver_gate_coverage(
        stop_line_key: &str,
        edge_key: &str,
        maneuver_path_key: &str,
        primary_span: impl Into<SourceLocation>,
        path_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::MissingManeuverGateCoverage,
            DiagnosticPayload::MissingManeuverGateCoverage {
                stop_line_key: stop_line_key.into(),
                edge_key: edge_key.into(),
                maneuver_path_key: maneuver_path_key.into(),
            },
            Some(primary_span),
            Box::new([path_span.into()]),
            Some(stop_line_key.into()),
        )
    }

    /// 构造等待区容量为零的诊断。
    pub(crate) fn invalid_waiting_zone_capacity(
        waiting_zone_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidWaitingZoneCapacity,
            DiagnosticPayload::InvalidWaitingZoneCapacity {
                waiting_zone_key: waiting_zone_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(waiting_zone_key.into()),
        )
    }

    /// 构造等待区引用的入口门或释放门不属于其声明路径的诊断。
    pub(crate) fn waiting_zone_gate_path_mismatch(
        waiting_zone_key: &str,
        gate_role: WaitingZoneGateRole,
        gate_key: &str,
        declared_path_key: &str,
        gate_path_key: &str,
        primary_span: impl Into<SourceLocation>,
        gate_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::WaitingZoneGatePathMismatch,
            DiagnosticPayload::WaitingZoneGatePathMismatch {
                waiting_zone_key: waiting_zone_key.into(),
                gate_role,
                gate_key: gate_key.into(),
                declared_path_key: declared_path_key.into(),
                gate_path_key: gate_path_key.into(),
            },
            Some(primary_span),
            Box::new([gate_span.into()]),
            Some(waiting_zone_key.into()),
        )
    }

    /// 构造等待区入口门没有严格早于释放门的诊断。
    pub(crate) fn invalid_waiting_zone_gate_order(
        waiting_zone_key: &str,
        entry_transition_index: u32,
        release_transition_index: u32,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidWaitingZoneGateOrder,
            DiagnosticPayload::InvalidWaitingZoneGateOrder {
                waiting_zone_key: waiting_zone_key.into(),
                entry_transition_index,
                release_transition_index,
            },
            Some(primary_span),
            Box::default(),
            Some(waiting_zone_key.into()),
        )
    }

    /// 构造同一机动路径上两个等待区内部重叠或嵌套的诊断。
    pub(crate) fn overlapping_waiting_zones(
        maneuver_path_key: &str,
        first_waiting_zone_key: &str,
        second_waiting_zone_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::OverlappingWaitingZones,
            DiagnosticPayload::OverlappingWaitingZones {
                maneuver_path_key: maneuver_path_key.into(),
                first_waiting_zone_key: first_waiting_zone_key.into(),
                second_waiting_zone_key: second_waiting_zone_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(second_waiting_zone_key.into()),
        )
    }

    /// 构造停车锚点不位于车道图边严格内部的诊断；覆盖停车位入口/出口锚点与停车设施
    /// 虚拟入口/出口锚点两类场景。
    pub(crate) fn invalid_parking_anchor_progress(
        parking_space_key: &str,
        role: ParkingAnchorRole,
        lane_edge_key: &str,
        progress: ParkingAnchorProgress,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        let ParkingAnchorProgress {
            progress_meters,
            edge_length_meters,
            min_progress_mm,
            max_progress_mm,
        } = progress;
        Self::error_with_context(
            DiagnosticCode::InvalidParkingAnchorProgress,
            DiagnosticPayload::InvalidParkingAnchorProgress {
                parking_space_key: parking_space_key.into(),
                role,
                lane_edge_key: lane_edge_key.into(),
                progress_bits: progress_meters.to_bits(),
                edge_length_bits: edge_length_meters.to_bits(),
                min_progress_mm,
                max_progress_mm,
            },
            Some(primary_span),
            Box::default(),
            Some(parking_space_key.into()),
        )
    }

    /// 构造停车位矩形几何字段违反有限性、范围或最小尺寸约束的诊断。
    pub(crate) fn invalid_parking_space_geometry(
        parking_space_key: &str,
        field: ParkingGeometryField,
        value: f64,
        violation: ParkingGeometryViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidParkingSpaceGeometry,
            DiagnosticPayload::InvalidParkingSpaceGeometry {
                parking_space_key: parking_space_key.into(),
                field,
                value_bits: value.to_bits(),
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(parking_space_key.into()),
        )
    }

    /// 构造停车设施既没有显式泊位成员也没有虚拟容量的诊断。
    pub(crate) fn orphan_parking_facility(
        parking_facility_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::OrphanParkingFacility,
            DiagnosticPayload::OrphanParkingFacility {
                parking_facility_key: parking_facility_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(parking_facility_key.into()),
        )
    }

    /// 构造停车设施虚拟容量与入口/出口集合不匹配的诊断。
    pub(crate) fn invalid_parking_facility_virtual_pool(
        parking_facility_key: &str,
        virtual_capacity: u32,
        virtual_entry_count: u64,
        virtual_exit_count: u64,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidParkingFacilityVirtualPool,
            DiagnosticPayload::InvalidParkingFacilityVirtualPool {
                parking_facility_key: parking_facility_key.into(),
                virtual_capacity,
                virtual_entry_count,
                virtual_exit_count,
            },
            Some(primary_span),
            Box::default(),
            Some(parking_facility_key.into()),
        )
    }

    /// 构造同一停车设施的同一虚拟锚点角色包含重复规范车道位置的诊断。
    pub(crate) fn duplicate_parking_facility_virtual_anchor(
        parking_facility_key: &str,
        role: ParkingAnchorRole,
        lane_edge_stable_id: StableId128,
        progress_mm: u32,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateParkingFacilityVirtualAnchor,
            DiagnosticPayload::DuplicateParkingFacilityVirtualAnchor {
                parking_facility_key: parking_facility_key.into(),
                role,
                lane_edge_stable_id,
                progress_mm,
            },
            Some(primary_span),
            Box::default(),
            Some(parking_facility_key.into()),
        )
    }
}
