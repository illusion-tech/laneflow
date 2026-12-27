use std::sync::Arc;

use laneflow_road_editing_wire::generated::lane_flow::road_editing::v1 as wire;
use laneflow_static_contract::EntityKind;

use crate::{
    RoadEditingAddressKind, RoadEditingByteRange, RoadEditingDocumentIdentity,
    RoadEditingLocationContext, RoadEditingOwner, RoadEditingPropertyPath, RoadEditingPropertyStep,
    RoadEditingRelationKind, RoadEditingRelationOccurrence, RoadEditingRootVectorKind,
    RoadEditingSourceAddress, RoadEditingSourceLocation, RoadEditingStructKind, RoadEditingSubject,
    RoadEditingTableKind, RoadEditingUnionKind, SourceLocation,
};

/// verifier 后的第二遍只收集来源位置需要保留的唯一 token；不复制完整 wire 字符串集。
pub(crate) struct RoadEditingLocationFactory {
    context: Arc<RoadEditingLocationContext>,
    document_identity: RoadEditingDocumentIdentity,
}

impl RoadEditingLocationFactory {
    /// 构造输入文档（未验证）模块头部的来源位置。
    pub(crate) fn input_module_header(expected_source_document_key: &str) -> SourceLocation {
        Self {
            context: empty_context(),
            document_identity: RoadEditingDocumentIdentity::input(Arc::from(
                expected_source_document_key,
            )),
        }
        .module_header()
    }

    /// 构造输入文档 wire 记录（根向量物理序号 + 表类别 + 字节范围）的来源位置。
    pub(crate) fn input_wire(
        expected_source_document_key: &str,
        root_vector: RoadEditingRootVectorKind,
        physical_index: u32,
        table: RoadEditingTableKind,
        byte_range: Option<RoadEditingByteRange>,
    ) -> SourceLocation {
        SourceLocation::RoadEditing(RoadEditingSourceLocation::new(
            empty_context(),
            RoadEditingDocumentIdentity::input(Arc::from(expected_source_document_key)),
            RoadEditingSubject::Wire {
                root_vector,
                physical_index,
                table,
            },
            None,
            None,
            byte_range,
        ))
    }

    /// 构造已验证模块头部的来源位置。
    pub(crate) fn verified_module_header(
        module_namespace: &str,
        source_document_key: &str,
    ) -> SourceLocation {
        Self {
            context: empty_context(),
            document_identity: RoadEditingDocumentIdentity::verified(
                Arc::from(module_namespace),
                Arc::from(source_document_key),
            ),
        }
        .module_header()
    }

    /// 从已验证的 wire 根收集去重后的字符串、属性路径与画布选择，构建来源位置工厂。
    pub(crate) fn from_verified_root(root: wire::RoadEditingSource<'_>) -> Self {
        let header = root.module_header();
        let mut strings = Vec::with_capacity(location_string_occurrence_count(root));
        strings.push(Arc::<str>::from(header.authoring_namespace_id()));
        let mut canvas_selections = Vec::<Arc<str>>::with_capacity(canvas_occurrence_count(root));

        macro_rules! collect_root {
            ($values:expr, $key:ident) => {
                for value in $values {
                    strings.push(Arc::from(value.$key()));
                    collect_canvas(&mut canvas_selections, value.canvas_selection());
                }
            };
        }

        for alignment in root.road_alignments() {
            strings.push(Arc::from(alignment.road_alignment_key()));
            collect_canvas(&mut canvas_selections, alignment.canvas_selection());
            collect_curve_canvas(&mut canvas_selections, alignment.reference_line());
        }
        collect_root!(root.road_corridors(), road_corridor_key);
        collect_root!(root.road_sections(), road_section_key);
        collect_root!(root.authoring_lanes(), authoring_lane_key);
        for edge in root.lane_edges() {
            strings.push(Arc::from(edge.lane_edge_key()));
            collect_canvas(&mut canvas_selections, edge.canvas_selection());
            if let Some(curve) = edge.explicit_geometry() {
                collect_curve_canvas(&mut canvas_selections, curve);
            }
        }
        collect_root!(root.junctions(), junction_key);
        collect_root!(root.movements(), movement_key);
        collect_root!(root.maneuver_paths(), maneuver_path_key);
        collect_root!(root.maneuver_gates(), maneuver_gate_key);
        collect_root!(root.waiting_zones(), waiting_zone_key);
        collect_root!(root.stop_lines(), stop_line_key);
        collect_root!(root.signal_groups(), signal_group_key);
        collect_root!(root.signal_controllers(), signal_controller_key);
        collect_root!(root.signal_phases(), signal_phase_key);
        collect_root!(root.parking_facilities(), parking_facility_key);
        collect_root!(root.parking_spaces(), parking_space_key);
        collect_root!(root.lane_groups(), lane_group_key);
        collect_root!(root.facility_bands(), facility_band_key);
        collect_root!(root.participant_classes(), participant_class_key);
        collect_root!(root.access_rules(), access_rule_key);
        collect_root!(root.right_of_way_policy_sets(), policy_set_key);
        collect_root!(root.vehicle_profiles(), vehicle_profile_key);
        collect_root!(root.canonical_frames(), canonical_frame_key);
        collect_root!(root.conflict_zones(), conflict_zone_key);
        collect_root!(root.participant_streams(), participant_stream_key);
        for region in root.conflict_zone_regions() {
            collect_canvas(&mut canvas_selections, region.canvas_selection());
        }

        for owner in super::boundary::Owner::all(root) {
            for e in owner.extents() {
                collect_canvas(&mut canvas_selections, e.canvas_selection());
            }
        }
        strings.sort_unstable_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
        strings.dedup_by(|left, right| left.as_bytes() == right.as_bytes());
        canvas_selections.sort_unstable_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
        canvas_selections.dedup_by(|left, right| left.as_bytes() == right.as_bytes());
        let mut property_paths = closed_property_paths();
        property_paths.sort_unstable();
        property_paths.dedup();

        let namespace: Arc<str> = Arc::from(header.authoring_namespace_id());
        let document_key: Arc<str> = Arc::from(header.source_document_key());
        Self {
            context: Arc::new(RoadEditingLocationContext::new(
                strings.into_boxed_slice(),
                property_paths.into_boxed_slice(),
                canvas_selections.into_boxed_slice(),
            )),
            document_identity: RoadEditingDocumentIdentity::verified(namespace, document_key),
        }
    }

    /// 预检发现原生曲线字段错误时，仅驻留已校验的归属键与这一条逻辑路径。
    pub(super) fn invalid_curve_field(
        namespace: &str,
        document: &str,
        owner: super::RoadEditingCurveOwner<'_>,
        ordinal: Option<u32>,
        path: &[RoadEditingPropertyStep],
    ) -> SourceLocation {
        use super::RoadEditingCurveOwner::*;
        let key = match owner {
            Alignment(key) | ExplicitEdge(key) => key,
        };
        let factory = Self::for_invalid_field(namespace, document, &[key], path);
        let kind = match owner {
            Alignment(_) => RoadEditingAddressKind::RoadAlignment,
            ExplicitEdge(_) => RoadEditingAddressKind::Declaration(EntityKind::LaneEdge),
        };
        if let Some(i) = ordinal {
            factory.owner_local_address(
                kind,
                &[],
                key,
                RoadEditingRelationKind::CurveSegment,
                RoadEditingRelationOccurrence::OrderedProductOrdinal(i),
                path,
                None,
            )
        } else {
            let address = factory.address(kind, &[], key);
            let subject = match owner {
                Alignment(_) => RoadEditingSubject::RoadAlignment { address },
                ExplicitEdge(_) => RoadEditingSubject::Declaration { address },
            };
            factory.location(subject, Some(path), None)
        }
    }

    pub(super) fn invalid_boundary(
        namespace: &str,
        document: &str,
        owner: super::boundary::Owner<'_>,
        ordinal: Option<u32>,
        path: &[RoadEditingPropertyStep],
    ) -> SourceLocation {
        Self::invalid_owner_relation(
            namespace,
            document,
            owner,
            RoadEditingRelationKind::BoundaryExtent,
            ordinal,
            path,
        )
    }

    pub(super) fn invalid_owner_relation(
        namespace: &str,
        document: &str,
        owner: super::boundary::Owner<'_>,
        relation: RoadEditingRelationKind,
        ordinal: Option<u32>,
        path: &[RoadEditingPropertyStep],
    ) -> SourceLocation {
        let (road, section) = owner.address();
        let keys = [road, section.unwrap_or(road)];
        let factory = Self::for_invalid_field(namespace, document, &keys, path);
        let (kind, parents, key) = if let Some(section) = section {
            (EntityKind::RoadSection, &keys[..1], section)
        } else {
            (EntityKind::RoadCorridor, &keys[..0], road)
        };
        if let Some(ordinal) = ordinal {
            factory.owner_local(
                kind,
                parents,
                key,
                relation,
                RoadEditingRelationOccurrence::CanonicalSetOrdinal(ordinal),
                path,
                None,
            )
        } else {
            factory.property(kind, parents, key, path, None)
        }
    }

    fn for_invalid_field(
        namespace: &str,
        document: &str,
        keys: &[&str],
        path: &[RoadEditingPropertyStep],
    ) -> Self {
        let ns: Arc<str> = Arc::from(namespace);
        let mut strings: Vec<_> = keys
            .iter()
            .copied()
            .map(Arc::from)
            .chain(std::iter::once(ns.clone()))
            .collect();
        strings.sort_unstable();
        strings.dedup();
        Self {
            context: Arc::new(RoadEditingLocationContext::new(
                strings.into_boxed_slice(),
                Box::new([RoadEditingPropertyPath::new(path.into())]),
                Box::default(),
            )),
            document_identity: RoadEditingDocumentIdentity::verified(ns, Arc::from(document)),
        }
    }

    pub(super) fn invalid_vehicle_geometry(
        namespace: &str,
        document: &str,
        key: &str,
        field_id: Option<u16>,
    ) -> SourceLocation {
        let path = [
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::VehicleProfile,
                field_id: 4,
            },
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::RoadVehicleGeometry,
                field_id: field_id.unwrap_or(0),
            },
        ];
        let steps = if field_id.is_some() {
            &path[..]
        } else {
            &path[..1]
        };
        let factory = Self::for_invalid_field(namespace, document, &[key], steps);
        factory.property(EntityKind::VehicleProfile, &[], key, steps, None)
    }

    /// 形成首个无效链项或切点的来源位置。调用前已校验车道键与所属区段的键。
    pub(super) fn invalid_lane_field(
        namespace: &str,
        document: &str,
        lane: wire::AuthoringLane<'_>,
        field_id: u16,
        ordinal: Option<usize>,
    ) -> SourceLocation {
        let (road, section) = lane
            .road_section()
            .split_once('>')
            .expect("verified section reference");
        let key = lane.authoring_lane_key();
        let steps = [RoadEditingPropertyStep::TableField {
            table: RoadEditingTableKind::AuthoringLane,
            field_id,
        }];
        let factory = Self::for_invalid_field(namespace, document, &[road, section, key], &steps);
        if let Some(index) = ordinal {
            let relation = if field_id == 1 {
                RoadEditingRelationKind::AuthoringLaneEdge
            } else {
                RoadEditingRelationKind::InteriorCut
            };
            factory.owner_local(
                EntityKind::AuthoringLane,
                &[road, section],
                key,
                relation,
                RoadEditingRelationOccurrence::OrderedProductOrdinal(
                    u32::try_from(index).expect("verified vector length"),
                ),
                &steps,
                None,
            )
        } else {
            factory.property(
                EntityKind::AuthoringLane,
                &[road, section],
                key,
                &steps,
                None,
            )
        }
    }

    /// 构造某条声明整体的来源位置。
    pub(crate) fn declaration(
        &self,
        entity_kind: EntityKind,
        owner_local_keys: &[&str],
        local_key: &str,
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.location(
            RoadEditingSubject::Declaration {
                address: self.address(
                    RoadEditingAddressKind::Declaration(entity_kind),
                    owner_local_keys,
                    local_key,
                ),
            },
            None,
            canvas_selection,
        )
    }

    /// 构造某条道路对齐整体的来源位置。
    pub(crate) fn road_alignment(
        &self,
        road_alignment_key: &str,
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.location(
            RoadEditingSubject::RoadAlignment {
                address: self.address(
                    RoadEditingAddressKind::RoadAlignment,
                    &[],
                    road_alignment_key,
                ),
            },
            None,
            canvas_selection,
        )
    }

    /// 构造道路对齐上某属性路径的来源位置。
    pub(crate) fn road_alignment_property(
        &self,
        road_alignment_key: &str,
        steps: &[RoadEditingPropertyStep],
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.location(
            RoadEditingSubject::RoadAlignment {
                address: self.address(
                    RoadEditingAddressKind::RoadAlignment,
                    &[],
                    road_alignment_key,
                ),
            },
            Some(steps),
            canvas_selection,
        )
    }

    /// 构造道路对齐作为所有者时某关系出现的来源位置。
    pub(crate) fn road_alignment_owner_local(
        &self,
        road_alignment_key: &str,
        relation: RoadEditingRelationKind,
        occurrence: RoadEditingRelationOccurrence,
        steps: &[RoadEditingPropertyStep],
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.owner_local_address(
            RoadEditingAddressKind::RoadAlignment,
            &[],
            road_alignment_key,
            relation,
            occurrence,
            steps,
            canvas_selection,
        )
    }

    /// 构造声明上某属性路径的来源位置。
    pub(crate) fn property(
        &self,
        entity_kind: EntityKind,
        owner_local_keys: &[&str],
        local_key: &str,
        steps: &[RoadEditingPropertyStep],
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.location(
            RoadEditingSubject::Declaration {
                address: self.address(
                    RoadEditingAddressKind::Declaration(entity_kind),
                    owner_local_keys,
                    local_key,
                ),
            },
            Some(steps),
            canvas_selection,
        )
    }

    /// 构造声明作为所有者时某关系出现的来源位置。
    #[allow(
        clippy::too_many_arguments,
        reason = "closed typed location fields remain explicit at relation call sites"
    )]
    pub(crate) fn owner_local(
        &self,
        owner_kind: EntityKind,
        owner_local_keys: &[&str],
        owner_key: &str,
        relation: RoadEditingRelationKind,
        occurrence: RoadEditingRelationOccurrence,
        steps: &[RoadEditingPropertyStep],
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.owner_local_address(
            RoadEditingAddressKind::Declaration(owner_kind),
            owner_local_keys,
            owner_key,
            relation,
            occurrence,
            steps,
            canvas_selection,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "closed typed location fields remain explicit at relation call sites"
    )]
    fn owner_local_address(
        &self,
        owner_kind: RoadEditingAddressKind,
        owner_local_keys: &[&str],
        owner_key: &str,
        relation: RoadEditingRelationKind,
        occurrence: RoadEditingRelationOccurrence,
        steps: &[RoadEditingPropertyStep],
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        self.location(
            RoadEditingSubject::OwnerLocal {
                owner: RoadEditingOwner::Address(self.address(
                    owner_kind,
                    owner_local_keys,
                    owner_key,
                )),
                relation,
                occurrence,
            },
            Some(steps),
            canvas_selection,
        )
    }

    /// 构造模块头部作为所有者时某关系出现的来源位置。
    pub(crate) fn module_owner_local(
        &self,
        relation: RoadEditingRelationKind,
        occurrence: RoadEditingRelationOccurrence,
        steps: &[RoadEditingPropertyStep],
    ) -> SourceLocation {
        self.location(
            RoadEditingSubject::OwnerLocal {
                owner: RoadEditingOwner::ModuleHeader,
                relation,
                occurrence,
            },
            Some(steps),
            None,
        )
    }

    /// 构造模块头部自身的来源位置。
    pub(crate) fn module_header(&self) -> SourceLocation {
        self.location(RoadEditingSubject::ModuleHeader, None, None)
    }

    /// 返回该工厂持有的来源位置上下文的受控 live 字节数。
    pub(crate) fn controlled_live_bytes(&self) -> u64 {
        self.context.controlled_live_bytes()
    }

    fn address(
        &self,
        kind: RoadEditingAddressKind,
        owner_local_keys: &[&str],
        local_key: &str,
    ) -> RoadEditingSourceAddress {
        let module_namespace = self
            .document_identity
            .module_namespace()
            .expect("verified road-editing identity retains namespace");
        RoadEditingSourceAddress::new(
            self.context.string_ordinal_for(module_namespace),
            kind,
            owner_local_keys
                .iter()
                .map(|key| self.context.string_ordinal_for(key)),
            self.context.string_ordinal_for(local_key),
        )
    }

    fn location(
        &self,
        subject: RoadEditingSubject,
        property_steps: Option<&[RoadEditingPropertyStep]>,
        canvas_selection: Option<&str>,
    ) -> SourceLocation {
        let property_path = property_steps.map(|steps| {
            let path = RoadEditingPropertyPath::new(steps.to_vec().into_boxed_slice());
            self.context.property_path_ordinal_for(&path)
        });
        let canvas_selection =
            canvas_selection.map(|value| self.context.canvas_selection_ordinal_for(value));
        SourceLocation::RoadEditing(RoadEditingSourceLocation::new(
            Arc::clone(&self.context),
            self.document_identity.clone(),
            subject,
            property_path,
            canvas_selection,
            None,
        ))
    }
}

fn empty_context() -> Arc<RoadEditingLocationContext> {
    Arc::new(RoadEditingLocationContext::new(
        Box::default(),
        Box::default(),
        Box::default(),
    ))
}

fn collect_canvas(output: &mut Vec<Arc<str>>, value: Option<&str>) {
    if let Some(value) = value {
        output.push(Arc::from(value));
    }
}

fn collect_curve_canvas(output: &mut Vec<Arc<str>>, curve: wire::CurveProgram<'_>) {
    for segment in curve.segments() {
        collect_canvas(output, segment.canvas_selection());
    }
}

fn location_string_occurrence_count(root: wire::RoadEditingSource<'_>) -> usize {
    1_usize
        .saturating_add(root.road_alignments().len())
        .saturating_add(root.road_corridors().len())
        .saturating_add(root.road_sections().len())
        .saturating_add(root.authoring_lanes().len())
        .saturating_add(root.lane_edges().len())
        .saturating_add(root.junctions().len())
        .saturating_add(root.movements().len())
        .saturating_add(root.maneuver_paths().len())
        .saturating_add(root.maneuver_gates().len())
        .saturating_add(root.waiting_zones().len())
        .saturating_add(root.stop_lines().len())
        .saturating_add(root.signal_groups().len())
        .saturating_add(root.signal_controllers().len())
        .saturating_add(root.signal_phases().len())
        .saturating_add(root.parking_facilities().len())
        .saturating_add(root.parking_spaces().len())
        .saturating_add(root.lane_groups().len())
        .saturating_add(root.facility_bands().len())
        .saturating_add(root.participant_classes().len())
        .saturating_add(root.access_rules().len())
        .saturating_add(root.right_of_way_policy_sets().len())
        .saturating_add(root.vehicle_profiles().len())
        .saturating_add(root.canonical_frames().len())
        .saturating_add(root.conflict_zones().len())
        .saturating_add(root.participant_streams().len())
}

fn canvas_occurrence_count(root: wire::RoadEditingSource<'_>) -> usize {
    let mut count = super::boundary::Owner::all(root).fold(0usize, |n, o| {
        n.saturating_add(
            o.extents()
                .iter()
                .filter(|e| e.canvas_selection().is_some())
                .count(),
        )
    });
    macro_rules! charge_root {
        ($values:expr) => {
            count = count.saturating_add(
                $values
                    .iter()
                    .filter(|value| value.canvas_selection().is_some())
                    .count(),
            );
        };
    }
    charge_root!(root.road_alignments());
    charge_root!(root.road_corridors());
    charge_root!(root.road_sections());
    charge_root!(root.authoring_lanes());
    charge_root!(root.lane_edges());
    charge_root!(root.junctions());
    charge_root!(root.movements());
    charge_root!(root.maneuver_paths());
    charge_root!(root.maneuver_gates());
    charge_root!(root.waiting_zones());
    charge_root!(root.stop_lines());
    charge_root!(root.signal_groups());
    charge_root!(root.signal_controllers());
    charge_root!(root.signal_phases());
    charge_root!(root.parking_facilities());
    charge_root!(root.parking_spaces());
    charge_root!(root.lane_groups());
    charge_root!(root.facility_bands());
    charge_root!(root.participant_classes());
    charge_root!(root.access_rules());
    charge_root!(root.right_of_way_policy_sets());
    charge_root!(root.vehicle_profiles());
    charge_root!(root.canonical_frames());
    charge_root!(root.conflict_zones());
    charge_root!(root.participant_streams());
    charge_root!(root.conflict_zone_regions());
    for alignment in root.road_alignments() {
        count = count.saturating_add(
            alignment
                .reference_line()
                .segments()
                .iter()
                .filter(|segment| segment.canvas_selection().is_some())
                .count(),
        );
    }
    for edge in root.lane_edges() {
        if let Some(curve) = edge.explicit_geometry() {
            count = count.saturating_add(
                curve
                    .segments()
                    .iter()
                    .filter(|segment| segment.canvas_selection().is_some())
                    .count(),
            );
        }
    }
    count
}

fn closed_property_paths() -> Vec<RoadEditingPropertyPath> {
    let tables = [
        (RoadEditingTableKind::RoadEditingSource, 29_u16),
        (RoadEditingTableKind::ModuleHeader, 6),
        (RoadEditingTableKind::Provenance, 5),
        (RoadEditingTableKind::LineSegment, 0),
        (RoadEditingTableKind::CubicBezierSegment, 2),
        (RoadEditingTableKind::CurveSegment, 4),
        (RoadEditingTableKind::CurveProgram, 2),
        (RoadEditingTableKind::RoadAlignment, 3),
        (RoadEditingTableKind::CorridorElement, 1),
        (RoadEditingTableKind::RoadCorridor, 12),
        (RoadEditingTableKind::RoadSection, 7),
        (RoadEditingTableKind::AuthoringLane, 8),
        (RoadEditingTableKind::LaneEdge, 5),
        (RoadEditingTableKind::Junction, 3),
        (RoadEditingTableKind::Movement, 5),
        (RoadEditingTableKind::ManeuverPath, 8),
        (RoadEditingTableKind::ManeuverGate, 6),
        (RoadEditingTableKind::WaitingZone, 5),
        (RoadEditingTableKind::StopLine, 2),
        (RoadEditingTableKind::SignalGroup, 1),
        (RoadEditingTableKind::SignalController, 4),
        (RoadEditingTableKind::SignalPhaseState, 1),
        (RoadEditingTableKind::SignalPhase, 4),
        (RoadEditingTableKind::ParkingFacility, 4),
        (RoadEditingTableKind::ParkingLaneAnchor, 1),
        (RoadEditingTableKind::ParkingSpaceGeometry, 3),
        (RoadEditingTableKind::ParkingSpace, 5),
        (RoadEditingTableKind::LaneGroup, 2),
        (RoadEditingTableKind::FacilityBand, 4),
        (RoadEditingTableKind::ParticipantClass, 2),
        (RoadEditingTableKind::AccessRegulation, 2),
        (RoadEditingTableKind::AccessRule, 7),
        (RoadEditingTableKind::IidmVehicleProfile, 6),
        (RoadEditingTableKind::VehicleProfile, 4),
        (RoadEditingTableKind::RoadVehicleGeometry, 9),
        (RoadEditingTableKind::ConflictZoneRegion, 5),
        (RoadEditingTableKind::CanonicalFrame, 1),
        (RoadEditingTableKind::ConflictZone, 2),
        (RoadEditingTableKind::PathAnchor, 4),
        (RoadEditingTableKind::ConflictPassage, 3),
        (RoadEditingTableKind::ParticipantStream, 4),
        (RoadEditingTableKind::RightOfWayPolicySet, 6),
        (RoadEditingTableKind::PolicyEvidence, 2),
        (RoadEditingTableKind::PolicyGapProfile, 4),
        (RoadEditingTableKind::PolicyStreamRule, 6),
        (RoadEditingTableKind::PolicyGateRule, 7),
        (RoadEditingTableKind::CircularArcSegment, 2),
        (RoadEditingTableKind::ClothoidSegment, 3),
        (RoadEditingTableKind::BoundaryExtent, 8),
        (RoadEditingTableKind::BoundaryMember, 1),
        (RoadEditingTableKind::CrossingRule, 1),
        (RoadEditingTableKind::Guardrail, 6),
        (RoadEditingTableKind::Curb, 2),
        (RoadEditingTableKind::LaneGap, 3),
        (RoadEditingTableKind::GapSupport, 2),
        (RoadEditingTableKind::PassageProof, 2),
    ];
    let mut paths = Vec::with_capacity(512);
    for (table, last_field_id) in tables {
        for field_id in 0..=last_field_id {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField { table, field_id },
            ])));
        }
    }
    for (table, field_id, structure, members) in [
        (
            RoadEditingTableKind::ModuleHeader,
            4,
            RoadEditingStructKind::DesignVehicle,
            4,
        ),
        (
            RoadEditingTableKind::ModuleHeader,
            5,
            RoadEditingStructKind::VehicleMinimums,
            2,
        ),
        (
            RoadEditingTableKind::RoadCorridor,
            12,
            RoadEditingStructKind::DesignVehicle,
            4,
        ),
        (
            RoadEditingTableKind::RoadSection,
            7,
            RoadEditingStructKind::DesignVehicle,
            4,
        ),
        (
            RoadEditingTableKind::LaneEdge,
            5,
            RoadEditingStructKind::DesignVehicle,
            4,
        ),
        (
            RoadEditingTableKind::ManeuverPath,
            6,
            RoadEditingStructKind::DesignVehicle,
            4,
        ),
        (
            RoadEditingTableKind::ManeuverPath,
            8,
            RoadEditingStructKind::SteeringConditions,
            4,
        ),
        (
            RoadEditingTableKind::ConflictPassage,
            3,
            RoadEditingStructKind::PassageCoverage,
            6,
        ),
        (
            RoadEditingTableKind::PassageProof,
            2,
            RoadEditingStructKind::Digest256,
            1,
        ),
        (
            RoadEditingTableKind::Provenance,
            2,
            RoadEditingStructKind::Digest256,
            1_u8,
        ),
        (
            RoadEditingTableKind::Provenance,
            3,
            RoadEditingStructKind::Digest256,
            1,
        ),
        (
            RoadEditingTableKind::Provenance,
            4,
            RoadEditingStructKind::OptionalU64,
            1,
        ),
        (
            RoadEditingTableKind::CurveProgram,
            0,
            RoadEditingStructKind::Vec3F64,
            3,
        ),
        (
            RoadEditingTableKind::LineSegment,
            0,
            RoadEditingStructKind::Vec3F64,
            3,
        ),
        (
            RoadEditingTableKind::AuthoringLane,
            3,
            RoadEditingStructKind::LinearWidthProfile,
            2,
        ),
        (
            RoadEditingTableKind::FacilityBand,
            2,
            RoadEditingStructKind::LinearWidthProfile,
            2,
        ),
    ] {
        for member_id in 0..members {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField { table, field_id },
                RoadEditingPropertyStep::StructMember {
                    structure,
                    member_id,
                },
            ])));
        }
    }
    for (outer_table, outer_field_id, inner_table, inner_last_field_id) in [
        (
            RoadEditingTableKind::RightOfWayPolicySet,
            1,
            RoadEditingTableKind::AccessRegulation,
            2,
        ),
        (
            RoadEditingTableKind::RightOfWayPolicySet,
            2,
            RoadEditingTableKind::PolicyEvidence,
            2,
        ),
        (
            RoadEditingTableKind::RightOfWayPolicySet,
            3,
            RoadEditingTableKind::PolicyGapProfile,
            4,
        ),
        (
            RoadEditingTableKind::RightOfWayPolicySet,
            4,
            RoadEditingTableKind::PolicyStreamRule,
            6,
        ),
        (
            RoadEditingTableKind::RightOfWayPolicySet,
            5,
            RoadEditingTableKind::PolicyGateRule,
            7,
        ),
        (
            RoadEditingTableKind::ModuleHeader,
            6,
            RoadEditingTableKind::PassageProof,
            2,
        ),
        (
            RoadEditingTableKind::ModuleHeader,
            3,
            RoadEditingTableKind::Provenance,
            5_u16,
        ),
        (
            RoadEditingTableKind::RoadAlignment,
            2,
            RoadEditingTableKind::CurveProgram,
            1,
        ),
        (
            RoadEditingTableKind::LaneEdge,
            3,
            RoadEditingTableKind::CurveProgram,
            1,
        ),
        (
            RoadEditingTableKind::RoadCorridor,
            7,
            RoadEditingTableKind::CorridorElement,
            1,
        ),
        (
            RoadEditingTableKind::SignalPhase,
            2,
            RoadEditingTableKind::SignalPhaseState,
            1,
        ),
        (
            RoadEditingTableKind::ParkingFacility,
            3,
            RoadEditingTableKind::ParkingLaneAnchor,
            1,
        ),
        (
            RoadEditingTableKind::ParkingFacility,
            4,
            RoadEditingTableKind::ParkingLaneAnchor,
            1,
        ),
        (
            RoadEditingTableKind::ParkingSpace,
            2,
            RoadEditingTableKind::ParkingLaneAnchor,
            1,
        ),
        (
            RoadEditingTableKind::ParkingSpace,
            3,
            RoadEditingTableKind::ParkingLaneAnchor,
            1,
        ),
        (
            RoadEditingTableKind::ParkingSpace,
            4,
            RoadEditingTableKind::ParkingSpaceGeometry,
            3,
        ),
        (
            RoadEditingTableKind::AccessRule,
            5,
            RoadEditingTableKind::AccessRegulation,
            2,
        ),
        (
            RoadEditingTableKind::VehicleProfile,
            2,
            RoadEditingTableKind::IidmVehicleProfile,
            6,
        ),
        (
            RoadEditingTableKind::VehicleProfile,
            4,
            RoadEditingTableKind::RoadVehicleGeometry,
            9,
        ),
        (
            RoadEditingTableKind::ParticipantStream,
            3,
            RoadEditingTableKind::ConflictPassage,
            2,
        ),
        (
            RoadEditingTableKind::RoadEditingSource,
            28,
            RoadEditingTableKind::ConflictZoneRegion,
            5,
        ),
    ] {
        for inner_field_id in 0..=inner_last_field_id {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: outer_table,
                    field_id: outer_field_id,
                },
                RoadEditingPropertyStep::TableField {
                    table: inner_table,
                    field_id: inner_field_id,
                },
            ])));
        }
    }
    for (outer_table, outer_field_id) in [
        (RoadEditingTableKind::RoadAlignment, 2_u16),
        (RoadEditingTableKind::LaneEdge, 3),
    ] {
        for member_id in 0..3_u8 {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: outer_table,
                    field_id: outer_field_id,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::CurveProgram,
                    field_id: 0,
                },
                RoadEditingPropertyStep::StructMember {
                    structure: RoadEditingStructKind::Vec3F64,
                    member_id,
                },
            ])));
        }
    }
    for (outer, reference, inner, field_id, structure, count) in [
        (
            RoadEditingTableKind::ModuleHeader,
            6,
            RoadEditingTableKind::PassageProof,
            2,
            RoadEditingStructKind::Digest256,
            1,
        ),
        (
            RoadEditingTableKind::ParticipantStream,
            3,
            RoadEditingTableKind::ConflictPassage,
            3,
            RoadEditingStructKind::PassageCoverage,
            6,
        ),
    ] {
        for member_id in 0..count {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: outer,
                    field_id: reference,
                },
                RoadEditingPropertyStep::TableField {
                    table: inner,
                    field_id,
                },
                RoadEditingPropertyStep::StructMember {
                    structure,
                    member_id,
                },
            ])));
        }
    }
    for (field_id, structure, members) in [
        (2_u16, RoadEditingStructKind::Digest256, 1_u8),
        (3, RoadEditingStructKind::Digest256, 1),
        (4, RoadEditingStructKind::OptionalU64, 1),
    ] {
        for member_id in 0..members {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ModuleHeader,
                    field_id: 3,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::Provenance,
                    field_id,
                },
                RoadEditingPropertyStep::StructMember {
                    structure,
                    member_id,
                },
            ])));
        }
    }
    for (field_id, members) in [(0_u16, 3_u8), (1, 3), (2, 3)] {
        for member_id in 0..members {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::CubicBezierSegment,
                    field_id,
                },
                RoadEditingPropertyStep::StructMember {
                    structure: RoadEditingStructKind::Vec3F64,
                    member_id,
                },
            ])));
        }
    }
    for (outer_table, outer_field_id, inner_table, inner_field_id) in [
        (
            RoadEditingTableKind::RoadCorridor,
            7,
            RoadEditingTableKind::CorridorElement,
            1,
        ),
        (
            RoadEditingTableKind::SignalPhase,
            2,
            RoadEditingTableKind::SignalPhaseState,
            0,
        ),
        (
            RoadEditingTableKind::ParkingSpace,
            2,
            RoadEditingTableKind::ParkingLaneAnchor,
            0,
        ),
        (
            RoadEditingTableKind::ParkingSpace,
            3,
            RoadEditingTableKind::ParkingLaneAnchor,
            0,
        ),
        (
            RoadEditingTableKind::ParticipantStream,
            3,
            RoadEditingTableKind::ConflictPassage,
            0,
        ),
    ] {
        paths.push(RoadEditingPropertyPath::new(Box::new([
            RoadEditingPropertyStep::TableField {
                table: outer_table,
                field_id: outer_field_id,
            },
            RoadEditingPropertyStep::TableField {
                table: inner_table,
                field_id: inner_field_id,
            },
        ])));
    }
    for passage_field_id in [1_u16, 2_u16] {
        for anchor_field_id in 0..=4_u16 {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParticipantStream,
                    field_id: 3,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ConflictPassage,
                    field_id: passage_field_id,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::PathAnchor,
                    field_id: anchor_field_id,
                },
            ])));
        }
    }
    for member_id in 0..2_u8 {
        paths.push(RoadEditingPropertyPath::new(Box::new([
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::RoadEditingSource,
                field_id: 28,
            },
            RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::ConflictZoneRegion,
                field_id: 4,
            },
            RoadEditingPropertyStep::StructMember {
                structure: RoadEditingStructKind::Vec2F64,
                member_id,
            },
        ])));
    }
    use RoadEditingPropertyStep::{StructMember, TableField, UnionVariant};
    for member_id in 0..3 {
        paths.push(RoadEditingPropertyPath::new(Box::new([
            TableField {
                table: RoadEditingTableKind::CurveSegment,
                field_id: 4,
            },
            StructMember {
                structure: RoadEditingStructKind::Vec3F64,
                member_id,
            },
        ])));
    }
    for member_id in 0..2 {
        let direction = TableField {
            table: RoadEditingTableKind::CurveProgram,
            field_id: 2,
        };
        let component = StructMember {
            structure: RoadEditingStructKind::Vec2F64,
            member_id,
        };
        paths.push(RoadEditingPropertyPath::new(Box::new([
            direction, component,
        ])));
        for (table, field_id) in [
            (RoadEditingTableKind::RoadAlignment, 2),
            (RoadEditingTableKind::LaneEdge, 3),
        ] {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                TableField { table, field_id },
                direction,
                component,
            ])));
        }
    }
    for (variant, table, fields) in [
        (3, RoadEditingTableKind::CircularArcSegment, 3),
        (4, RoadEditingTableKind::ClothoidSegment, 4),
    ] {
        for field_id in 0..fields {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                TableField {
                    table: RoadEditingTableKind::CurveSegment,
                    field_id: 1,
                },
                UnionVariant {
                    union: RoadEditingUnionKind::CurveSegmentGeometry,
                    discriminant: variant,
                },
                TableField { table, field_id },
            ])));
        }
    }
    for (variant, table, field_count) in [
        (1_u8, RoadEditingTableKind::LineSegment, 1_u16),
        (2, RoadEditingTableKind::CubicBezierSegment, 3),
    ] {
        for field_id in 0..field_count {
            for member_id in 0..3_u8 {
                paths.push(RoadEditingPropertyPath::new(Box::new([
                    RoadEditingPropertyStep::TableField {
                        table: RoadEditingTableKind::CurveSegment,
                        field_id: 1,
                    },
                    RoadEditingPropertyStep::UnionVariant {
                        union: RoadEditingUnionKind::CurveSegmentGeometry,
                        discriminant: variant,
                    },
                    RoadEditingPropertyStep::TableField { table, field_id },
                    RoadEditingPropertyStep::StructMember {
                        structure: RoadEditingStructKind::Vec3F64,
                        member_id,
                    },
                ])));
            }
        }
    }
    use RoadEditingTableKind as T;
    let field = |table, field_id| TableField { table, field_id };
    let member = |structure, member_id| StructMember {
        structure,
        member_id,
    };
    for side in 0..2 {
        paths.push(RoadEditingPropertyPath::new(Box::new([
            field(T::LaneGap, 2),
            member(RoadEditingStructKind::LinearWidthProfile, side as u8),
        ])));
        for leaf in 0..2 {
            paths.push(RoadEditingPropertyPath::new(Box::new([
                field(T::LaneGap, side),
                field(T::BoundaryMember, leaf),
            ])));
            paths.push(RoadEditingPropertyPath::new(Box::new([
                field(T::GapSupport, 1 + side),
                member(RoadEditingStructKind::BoundaryStation, leaf as u8),
            ])));
            paths.push(RoadEditingPropertyPath::new(Box::new([
                field(T::BoundaryExtent, side),
                field(T::BoundaryMember, leaf),
            ])));
            paths.push(RoadEditingPropertyPath::new(Box::new([
                field(T::BoundaryExtent, 4 + side),
                member(RoadEditingStructKind::BoundaryStation, leaf as u8),
            ])));
        }
    }
    for (variant, table, count) in [
        (1, T::CrossingRule, 2),
        (2, T::Guardrail, 7),
        (3, T::Curb, 3),
    ] {
        let payload = UnionVariant {
            union: RoadEditingUnionKind::BoundaryPayload,
            discriminant: variant,
        };
        for leaf in 0..count {
            let path = [field(T::BoundaryExtent, 7), payload, field(table, leaf)];
            paths.push(RoadEditingPropertyPath::new(Box::new(path)));
            if table == T::Curb && leaf < 2 {
                for i in 0..4 {
                    paths.push(RoadEditingPropertyPath::new(Box::new([
                        path[0],
                        path[1],
                        path[2],
                        member(RoadEditingStructKind::CurbEnd, i),
                    ])));
                }
            }
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::road_editing::{
        CanonicalFrameInput, RoadEditingDeclaration, RoadEditingModuleHeader,
        RoadEditingModuleInput, RoadEditingProvenance, RoadEditingSourceModuleBuilder,
        RoadEditingSourceWriter,
    };
    use crate::{CompileProfile, GeometryAccuracyProfile, GeometryDirectionProfile};

    #[test]
    fn factory_resolves_owner_address_property_and_canvas_after_wire_order_changes() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city/main",
            "roads/main",
            Vec::new(),
            RoadEditingProvenance::direct("test").unwrap(),
        )
        .unwrap();
        let mut builder = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            &limits,
        )
        .unwrap();
        builder
            .add_declaration(RoadEditingDeclaration::CanonicalFrame(
                CanonicalFrameInput::try_new("frame-main")
                    .unwrap()
                    .with_canvas_selection("canvas/frame-main")
                    .unwrap(),
            ))
            .unwrap();
        let module = builder.finish().unwrap();
        let bytes = RoadEditingSourceWriter::new(&limits).write(module).unwrap();
        let input = RoadEditingModuleInput::try_new("roads/main", bytes.as_bytes(), None).unwrap();
        let verified = super::super::reader::verify_source(input, &limits, 0, 0, 0).unwrap();
        let factory = RoadEditingLocationFactory::from_verified_root(verified.root());
        let location = factory.property(
            EntityKind::CanonicalFrame,
            &[],
            "frame-main",
            &[RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::CanonicalFrame,
                field_id: 0,
            }],
            Some("canvas/frame-main"),
        );
        let road = location.road_editing().unwrap();
        let RoadEditingSubject::Declaration { address } = road.subject() else {
            panic!("expected declaration subject");
        };
        assert_eq!(address.module_namespace(road.context()), "city/main");
        assert_eq!(address.local_key(road.context()), "frame-main");
        assert_eq!(road.canvas_selection(), Some("canvas/frame-main"));
        assert_eq!(road.property_path().unwrap().steps().len(), 1);
    }

    #[test]
    fn factory_represents_module_import_as_module_owned_relation() {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let header = RoadEditingModuleHeader::try_new(
            crate::road_editing::NetworkVehicleDesign::PASSENGER,
            "city/main",
            "roads/main",
            vec!["city/base".to_owned()],
            RoadEditingProvenance::direct("test").unwrap(),
        )
        .unwrap();
        let module = RoadEditingSourceModuleBuilder::new(
            header,
            GeometryAccuracyProfile::Balanced5Cm,
            GeometryDirectionProfile::Balanced2Deg,
            &limits,
        )
        .unwrap()
        .finish()
        .unwrap();
        let bytes = RoadEditingSourceWriter::new(&limits).write(module).unwrap();
        let input = RoadEditingModuleInput::try_new("roads/main", bytes.as_bytes(), None).unwrap();
        let verified = super::super::reader::verify_source(input, &limits, 0, 0, 0).unwrap();
        let factory = RoadEditingLocationFactory::from_verified_root(verified.root());
        let location = factory.module_owner_local(
            RoadEditingRelationKind::Import,
            RoadEditingRelationOccurrence::CanonicalSetOrdinal(0),
            &[RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::ModuleHeader,
                field_id: 2,
            }],
        );
        let road = location.road_editing().unwrap();

        assert!(matches!(
            road.subject(),
            RoadEditingSubject::OwnerLocal {
                owner: RoadEditingOwner::ModuleHeader,
                relation: RoadEditingRelationKind::Import,
                occurrence: RoadEditingRelationOccurrence::CanonicalSetOrdinal(0),
            }
        ));
    }

    #[test]
    fn closed_paths_include_all_v4_root_members_through_member_29() {
        let paths = closed_property_paths();
        for field_id in 25..=29 {
            let path =
                RoadEditingPropertyPath::new(Box::new([RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::RoadEditingSource,
                    field_id,
                }]));
            assert!(paths.contains(&path));
        }
        let missing =
            RoadEditingPropertyPath::new(Box::new([RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::RoadEditingSource,
                field_id: 30,
            }]));
        assert!(!paths.contains(&missing));
    }

    #[test]
    fn closed_paths_cover_nested_table_leaves() {
        let paths = closed_property_paths();
        for expected in [
            RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParkingSpace,
                    field_id: 2,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ParkingLaneAnchor,
                    field_id: 1,
                },
            ])),
            RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::VehicleProfile,
                    field_id: 2,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::IidmVehicleProfile,
                    field_id: 6,
                },
            ])),
            RoadEditingPropertyPath::new(Box::new([
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::ModuleHeader,
                    field_id: 3,
                },
                RoadEditingPropertyStep::TableField {
                    table: RoadEditingTableKind::Provenance,
                    field_id: 2,
                },
                RoadEditingPropertyStep::StructMember {
                    structure: RoadEditingStructKind::Digest256,
                    member_id: 0,
                },
            ])),
        ] {
            assert!(
                paths.contains(&expected),
                "missing nested path: {expected:?}"
            );
        }
    }

    #[test]
    fn closed_paths_cover_parking_facility_virtual_anchor_leaves() {
        let paths = closed_property_paths();
        for field_id in [3_u16, 4] {
            for anchor_field_id in [0_u16, 1] {
                let expected = RoadEditingPropertyPath::new(Box::new([
                    RoadEditingPropertyStep::TableField {
                        table: RoadEditingTableKind::ParkingFacility,
                        field_id,
                    },
                    RoadEditingPropertyStep::TableField {
                        table: RoadEditingTableKind::ParkingLaneAnchor,
                        field_id: anchor_field_id,
                    },
                ]));
                assert!(
                    paths.contains(&expected),
                    "missing nested path: {expected:?}"
                );
            }
        }
    }

    #[test]
    fn road_alignment_segment_location_keeps_address_and_canvas() {
        let path = RoadEditingPropertyPath::new(Box::new([RoadEditingPropertyStep::TableField {
            table: RoadEditingTableKind::CurveSegment,
            field_id: 1,
        }]));
        let context = Arc::new(RoadEditingLocationContext::new(
            Box::new([Arc::from("alignment-main"), Arc::from("city/main")]),
            Box::new([path]),
            Box::new([Arc::from("canvas/segment-0")]),
        ));
        let factory = RoadEditingLocationFactory {
            context,
            document_identity: RoadEditingDocumentIdentity::verified(
                Arc::from("city/main"),
                Arc::from("roads/main"),
            ),
        };

        let location = factory.road_alignment_owner_local(
            "alignment-main",
            RoadEditingRelationKind::CurveSegment,
            RoadEditingRelationOccurrence::OrderedProductOrdinal(0),
            &[RoadEditingPropertyStep::TableField {
                table: RoadEditingTableKind::CurveSegment,
                field_id: 1,
            }],
            Some("canvas/segment-0"),
        );
        let road = location.road_editing().expect("road-editing location");

        assert_eq!(road.canvas_selection(), Some("canvas/segment-0"));
        let RoadEditingSubject::OwnerLocal {
            owner: RoadEditingOwner::Address(address),
            ..
        } = road.subject()
        else {
            panic!("road-alignment owner-local subject expected");
        };
        assert_eq!(address.kind(), RoadEditingAddressKind::RoadAlignment);
        assert_eq!(address.local_key(road.context()), "alignment-main");
    }
}
