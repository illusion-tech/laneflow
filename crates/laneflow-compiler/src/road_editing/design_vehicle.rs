//! LFRE 设计车辆的读写和来源级校验。跨声明关系由编译单元统一解析。

use super::preflight::invalid_combination;
use crate::DiagnosticBundle;
use laneflow_road_editing_wire::generated::lane_flow::road_editing::v1 as wire;
use laneflow_static_contract::{
    DesignVehicle, NetworkVehicleDesign, PassageCoverage, PassageOrigin, VehicleMinimums,
};

pub(super) fn encode(v: DesignVehicle) -> wire::DesignVehicle {
    wire::DesignVehicle::new(v.width_mm, v.front_mm, v.rear_mm, v.length_mm)
}

pub(super) fn decode(v: &wire::DesignVehicle) -> DesignVehicle {
    DesignVehicle {
        width_mm: v.width_mm(),
        front_mm: v.front_mm(),
        rear_mm: v.rear_mm(),
        length_mm: v.length_mm(),
    }
}

pub(super) fn network(header: wire::ModuleHeader<'_>) -> NetworkVehicleDesign {
    let m = header.minimums();
    NetworkVehicleDesign {
        default_vehicle: decode(header.default_vehicle()),
        minimums: VehicleMinimums {
            front_mm: m.front_mm(),
            rear_mm: m.rear_mm(),
        },
    }
}

pub(super) fn encode_coverage(v: PassageCoverage) -> wire::PassageCoverage {
    wire::PassageCoverage::new(
        v.width_mm,
        v.front_mm[0],
        v.front_mm[1],
        v.rear_mm[0],
        v.rear_mm[1],
        match v.origin {
            PassageOrigin::Author => wire::PassageOrigin::Author,
            PassageOrigin::Tool => wire::PassageOrigin::Tool,
        },
    )
}

pub(super) fn coverage(v: &wire::PassageCoverage) -> Option<PassageCoverage> {
    let origin = match v.origin() {
        wire::PassageOrigin::Author => PassageOrigin::Author,
        wire::PassageOrigin::Tool => PassageOrigin::Tool,
        _ => return None,
    };
    Some(PassageCoverage {
        width_mm: v.width_mm(),
        front_mm: [v.min_front_mm(), v.max_front_mm()],
        rear_mm: [v.min_rear_mm(), v.max_rear_mm()],
        origin,
    })
}

pub(super) fn validate_header(
    header: wire::ModuleHeader<'_>,
    key: &str,
) -> Result<(), DiagnosticBundle> {
    network(header)
        .validate()
        .map_err(|_| invalid_combination("moduleHeader.vehicleDesign", key))?;
    if let Some(proof) = header.passage_proof()
        && (proof.rule_version() == 0 || proof.tool_version().is_empty())
    {
        return Err(invalid_combination("moduleHeader.passageProof", key));
    }
    Ok(())
}

pub(super) fn validate_override(
    value: Option<&wire::DesignVehicle>,
    header: wire::ModuleHeader<'_>,
    field: &'static str,
    key: &str,
) -> Result<(), DiagnosticBundle> {
    if let Some(upper) = value {
        decode(upper)
            .validate(network(header).minimums)
            .map_err(|_| invalid_combination(field, key))?;
    }
    Ok(())
}

pub(super) fn validate_coverage(
    value: &wire::PassageCoverage,
    header: wire::ModuleHeader<'_>,
    key: &str,
) -> Result<(), DiagnosticBundle> {
    let field = "participantStream.passages.coverage";
    let value = coverage(value).ok_or_else(|| invalid_combination(field, key))?;
    let min = network(header).minimums;
    if (value.origin == PassageOrigin::Tool && header.passage_proof().is_none())
        || value.width_mm == 0
        || !(1..=min.front_mm).contains(&value.front_mm[0])
        || value.front_mm[1] < min.front_mm
        || value.rear_mm[0] > min.rear_mm
        || value.rear_mm[1] < min.rear_mm
    {
        return Err(invalid_combination(field, key));
    }
    Ok(())
}
