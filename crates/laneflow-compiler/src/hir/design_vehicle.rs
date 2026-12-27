//! 已解析拓扑上的设计车辆。复用 HIR 的成员区间，无按边数增长的临时索引。

use super::{CompilationUnit, Diagnostic, DiagnosticBundle, HirUnit, SourceLocation};
use laneflow_static_contract::{DesignVehicle, NetworkVehicleDesign, VehicleMinimums};

fn invalid(key: &str, field: &str, span: &SourceLocation) -> DiagnosticBundle {
    DiagnosticBundle::single(Diagnostic::invalid_design_vehicle(key, field, span.clone()))
}

pub(super) fn network(unit: &CompilationUnit) -> Result<NetworkVehicleDesign, DiagnosticBundle> {
    let Some(first) = unit.modules.first() else {
        return Err(DiagnosticBundle::single(
            Diagnostic::invalid_road_editing_input(
                "moduleHeader.vehicleDesign",
                crate::RoadEditingInputViolation::InvalidCombination,
            ),
        ));
    };
    let design = first.vehicle_design;
    for module in unit.modules.iter().skip(1) {
        if module.vehicle_design != design {
            return Err(DiagnosticBundle::single(
                Diagnostic::invalid_design_vehicle(
                    module.descriptor().authoring_namespace_id(),
                    "moduleHeader.vehicleDesign",
                    module.declaration_span().clone(),
                )
                .with_related_location(first.declaration_span().clone()),
            ));
        }
    }
    Ok(design)
}

fn validate(
    value: Option<DesignVehicle>,
    min: VehicleMinimums,
    key: &str,
    span: &SourceLocation,
) -> Result<(), DiagnosticBundle> {
    if let Some(value) = value {
        value
            .validate(min)
            .map_err(|_| invalid(key, "designVehicle", span))?;
    }
    Ok(())
}

pub(super) fn resolve(
    hir: &mut HirUnit,
    network: NetworkVehicleDesign,
) -> Result<(), DiagnosticBundle> {
    let min = network.minimums;
    let default = network.default_vehicle;
    for corridor in &hir.road_corridors {
        validate(
            corridor.design_vehicle,
            min,
            &corridor.stable_key,
            &corridor.source_span,
        )?;
    }
    for section in &hir.road_sections {
        validate(
            section.design_vehicle,
            min,
            &section.stable_key,
            &section.source_span,
        )?;
    }
    for edge in &hir.lane_edges {
        validate(
            edge.design_vehicle,
            min,
            &edge.stable_key,
            &edge.source_span,
        )?;
    }
    // 先检查实际声明。内部边可能同时属于区段，最终取值只由经过它的路径决定。
    for member in &hir.junction_internal_edges {
        let edge = &hir.lane_edges[member.edge.index()];
        if edge.design_vehicle.is_some() {
            return Err(invalid(
                &edge.stable_key,
                "laneEdge.internalDesignVehicle",
                &edge.source_span,
            ));
        }
    }
    for lane in &hir.authoring_lanes {
        let section = &hir.road_sections[lane.road_section.index()];
        let corridor = &hir.road_corridors[section.road_corridor.index()];
        let upper = section
            .design_vehicle
            .or(corridor.design_vehicle)
            .unwrap_or(default);
        for member in &hir.authoring_lane_edges[lane.edge_chain.as_usize_range()] {
            let edge = &mut hir.lane_edges[member.target.index()];
            if edge.design_vehicle.is_some() {
                return Err(invalid(
                    &edge.stable_key,
                    "laneEdge.sectionDesignVehicle",
                    &edge.source_span,
                ));
            }
            edge.design_vehicle = Some(upper);
        }
    }
    for member in &hir.junction_internal_edges {
        hir.lane_edges[member.edge.index()].design_vehicle = None;
    }
    for path in hir.maneuver_paths.iter_mut() {
        let members = &hir.maneuver_path_edges[path.edges.as_usize_range()];
        let [first, inner @ .., last] = members else {
            return Err(invalid(
                &path.stable_key,
                "maneuverPath.edges",
                &path.source_span,
            ));
        };
        let entry = hir.lane_edges[first.target.index()]
            .design_vehicle
            .unwrap_or(default);
        let exit = hir.lane_edges[last.target.index()]
            .design_vehicle
            .unwrap_or(default);
        let envelope = entry.intersection(exit);
        let upper = path.design_vehicle.unwrap_or(envelope);
        envelope.check_tightening(min, upper).map_err(|_| {
            invalid(
                &path.stable_key,
                "maneuverPath.designVehicle",
                &path.source_span,
            )
        })?;
        path.design_vehicle = Some(upper);
        // 内部边从第一条使用它的路径开始求并。默认值不能扩大共享内部边。
        for member in inner {
            let edge = &mut hir.lane_edges[member.target.index()];
            edge.design_vehicle = Some(edge.design_vehicle.map_or(upper, |v| v.union(upper)));
        }
    }
    for edge in hir.lane_edges.iter_mut() {
        edge.design_vehicle.get_or_insert(default);
    }
    for stream in &hir.participant_streams {
        let path = &hir.maneuver_paths[stream.maneuver_path.index()];
        let upper = path.design_vehicle.expect("all path designs resolved");
        for passage in &hir.conflict_passages[stream.passages.as_usize_range()] {
            passage.coverage.covers(min, upper).map_err(|violation| {
                let zone = &hir.conflict_zones[passage.conflict_zone.index()];
                let diagnostic = Diagnostic::invalid_named_road_editing_input(
                    &stream.stable_key,
                    "participantStream.passages.coverage",
                    crate::RoadEditingInputViolation::InsufficientPassageCoverage {
                        path: path.stable_id,
                        zone: zone.stable_id,
                        violation,
                    },
                );
                DiagnosticBundle::single(diagnostic.with_related_location(zone.source_span.clone()))
                    .with_fallback_primary_location(stream.source_span.clone())
            })?;
        }
    }
    Ok(())
}
