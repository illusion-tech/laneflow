//! 固定 LuST 六款车型的工程材料，来源和适用范围见 lust-passenger-vehicle-geometry.md。

use super::{LUST_PASSENGER_VTYPE_IDS, normalize};
use crate::{
    Error, ModelFault, Result,
    output::model::VehicleProfile,
    sumo::{ExactDecimal, vtype::SumoVType},
};
use laneflow_compiler::{RigidTwoAxleGeometryInput, RoadVehicleGeometryInput};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

pub(super) const DERIVATION_ID: &str = "lust-v2-passenger-geometry-v1";

#[derive(Clone, Copy)]
struct Row {
    id: &'static str,
    length_mm: u32,
    geometry: RigidTwoAxleGeometryInput,
}

const HATCHBACK: RigidTwoAxleGeometryInput = RigidTwoAxleGeometryInput {
    wheelbase_m: 2.733,
    track_width_m: 1.531,
    rear_overhang_m: 0.898,
    width_m: 1.988,
    reference_height_m: 0.320,
    bottom_height_m: -0.220,
    top_height_m: 1.160,
    max_steering_angle_rad: 0.548,
    max_steering_rate_rad_s: 0.40,
};

const ROWS: &[Row] = &[
    Row {
        id: "passenger1",
        length_mm: 5_000,
        geometry: RigidTwoAxleGeometryInput {
            wheelbase_m: 2.892,
            track_width_m: 1.580,
            rear_overhang_m: 1.141,
            width_m: 2.090,
            reference_height_m: 0.320,
            bottom_height_m: -0.220,
            top_height_m: 1.170,
            max_steering_angle_rad: 0.538,
            max_steering_rate_rad_s: 0.40,
        },
    },
    Row {
        id: "passenger2a",
        length_mm: 4_500,
        geometry: HATCHBACK,
    },
    Row {
        id: "passenger2b",
        length_mm: 4_500,
        geometry: HATCHBACK,
    },
    Row {
        id: "passenger3",
        length_mm: 6_000,
        geometry: RigidTwoAxleGeometryInput {
            wheelbase_m: 3.477,
            track_width_m: 1.580,
            rear_overhang_m: 1.360,
            width_m: 2.090,
            reference_height_m: 0.320,
            bottom_height_m: -0.220,
            top_height_m: 1.170,
            max_steering_angle_rad: 0.538,
            max_steering_rate_rad_s: 0.40,
        },
    },
    Row {
        id: "passenger4",
        length_mm: 5_500,
        geometry: RigidTwoAxleGeometryInput {
            wheelbase_m: 3.282,
            track_width_m: 1.743,
            rear_overhang_m: 1.200,
            width_m: 2.474,
            reference_height_m: 0.360,
            bottom_height_m: -0.260,
            top_height_m: 2.180,
            max_steering_angle_rad: 0.536,
            max_steering_rate_rad_s: 0.30,
        },
    },
    Row {
        id: "passenger5",
        length_mm: 7_000,
        geometry: RigidTwoAxleGeometryInput {
            wheelbase_m: 3.916,
            track_width_m: 1.743,
            rear_overhang_m: 2.015,
            width_m: 2.474,
            reference_height_m: 0.360,
            bottom_height_m: -0.260,
            top_height_m: 2.420,
            max_steering_angle_rad: 0.537,
            max_steering_rate_rad_s: 0.30,
        },
    },
];

pub(super) fn bind(vtypes: &[SumoVType]) -> Result<Vec<VehicleProfile>> {
    bind_rows(vtypes, ROWS)
}

fn bind_rows(vtypes: &[SumoVType], rows: &[Row]) -> Result<Vec<VehicleProfile>> {
    let mut by_id = BTreeMap::new();
    for row in rows {
        if !LUST_PASSENGER_VTYPE_IDS.contains(&row.id) {
            return Err(invalid(
                ModelFault::MaterialRowUnexpected,
                row.id,
                "unexpected geometry material row",
            ));
        }
        if by_id.insert(row.id, row).is_some() {
            return Err(invalid(
                ModelFault::MaterialRowDuplicate,
                row.id,
                "duplicate geometry material row",
            ));
        }
    }
    normalize(vtypes, |vtype| {
        let row = by_id.get(vtype.id.as_str()).ok_or_else(|| {
            invalid(
                ModelFault::MaterialRowMissing,
                &vtype.id,
                "missing geometry material row",
            )
        })?;
        if let Some(key) = vtype.geometry_parameters.keys().next() {
            return Err(invalid(
                ModelFault::MaterialExplicitGeometry,
                row.id,
                format!("conflicting explicit laneflow.geometry.{key}"),
            ));
        }
        let expected = ExactDecimal::from_millimetres(row.length_mm);
        if vtype.length != expected {
            return Err(invalid(
                ModelFault::MaterialLengthDiffers,
                row.id,
                format!(
                    "source length {} m differs from material {expected} m",
                    vtype.length
                ),
            ));
        }
        let g = row
            .geometry
            .canonical(row.length_mm)
            .map_err(|e| invalid(ModelFault::MaterialGeometryInvalid, row.id, e))?;
        // 共用规范化入口已保证轴距和后悬之和不大于车长。固定材料另要求正的物理余量。
        let violation = if g.rear_overhang_mm == 0 {
            Some((
                ModelFault::MaterialRearOverhang,
                "rear overhang must be positive",
            ))
        } else if row.length_mm - g.rear_overhang_mm == g.wheelbase_mm {
            Some((
                ModelFault::MaterialFrontOverhang,
                "front overhang must be positive",
            ))
        } else if i64::from(g.reference_height_mm) + i64::from(g.bottom_height_mm) <= 0 {
            Some((
                ModelFault::MaterialGroundClearance,
                "ground clearance must be positive",
            ))
        } else if g.max_steering_angle_rad == 0. {
            Some((
                ModelFault::MaterialSteeringAngle,
                "max steering angle must be positive",
            ))
        } else if g.max_steering_rate_rad_s == 0. {
            Some((
                ModelFault::MaterialSteeringRate,
                "max steering rate must be positive",
            ))
        } else {
            None
        };
        if let Some((fault, rule)) = violation {
            return Err(invalid(fault, row.id, rule));
        }
        Ok(Some(RoadVehicleGeometryInput::RigidTwoAxle(row.geometry)))
    })
}

fn invalid(fault: ModelFault, id: &str, reason: impl std::fmt::Display) -> Error {
    fault.at([id], format!("vType sumo:{id} ({DERIVATION_ID}): {reason}"))
}
