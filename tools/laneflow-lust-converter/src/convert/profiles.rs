//! Convert SUMO passenger vTypes into Traffic vehicleProfiles (§3.4).

mod material;
#[cfg(test)]
mod publication;

use crate::{
    ModelFault, Result,
    config::Delivery,
    output::model::VehicleProfile,
    source::{VerifiedSourceSet, read_verified},
    sumo::{SUMO_ID_PREFIX, parse_vtypes_xml, vtype::SumoVType},
};
use laneflow_compiler::RoadVehicleGeometryInput;

/// Exact passenger vType IDs accepted by LuST v1 static conversion.
pub const LUST_PASSENGER_VTYPE_IDS: &[&str] = &[
    "passenger1",
    "passenger2a",
    "passenger2b",
    "passenger3",
    "passenger4",
    "passenger5",
];

const EMERGENCY_DECELERATION: f64 = 8.0;
const TIME_HEADWAY: f64 = 1.0;

/// 车型行与实际使用的工程材料一起传递给路线编制和交付报告。
pub(crate) struct VehicleProfiles {
    rows: Vec<VehicleProfile>,
    pub(super) derivation_id: Option<&'static str>,
}

impl VehicleProfiles {
    pub(crate) fn rows(&self) -> &[VehicleProfile] {
        &self.rows
    }

    pub(crate) fn read_verified(source: &VerifiedSourceSet, delivery: Delivery) -> Result<Self> {
        let xml = read_verified(source, "scenario/vtypes.add.xml")?;
        let vtypes = select_passenger_vtypes(&parse_vtypes_xml(&xml)?)?;
        match delivery {
            Delivery::Executable => Self::engineered(&vtypes),
            Delivery::Diagnostic => Self::declared(&vtypes),
        }
    }

    fn engineered(vtypes: &[SumoVType]) -> Result<Self> {
        Ok(Self {
            rows: material::bind(vtypes)?,
            derivation_id: Some(material::DERIVATION_ID),
        })
    }

    fn declared(vtypes: &[SumoVType]) -> Result<Self> {
        Ok(Self {
            rows: convert_vehicle_profiles(vtypes)?,
            derivation_id: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn explicit_xml(xml: &str) -> Result<Self> {
        Self::declared(&select_passenger_vtypes(&parse_vtypes_xml(xml)?)?)
    }

    /// 树内 fixture 的六款乘用车按固定来源的规则派生工程几何，供不读固定来源的测试使用。
    /// fixture 另带显式几何参数，派生前去掉，使输入与固定来源的车型记录一致。
    #[cfg(test)]
    pub(crate) fn engineered_fixture() -> Result<Self> {
        let xml = include_str!("../../tests/fixtures/minimal/vtypes.add.xml");
        let mut vtypes = select_passenger_vtypes(&parse_vtypes_xml(xml)?)?;
        for vtype in &mut vtypes {
            vtype.geometry_parameters.clear();
        }
        Self::engineered(&vtypes)
    }
}

/// Select only passenger vTypes from a parsed vtypes file (drops bus for health-aware callers).
///
/// The LuST source file contains a bus type for health anchors; static profile conversion
/// consumes only passengers via [`convert_vehicle_profiles`] after filtering.
pub fn select_passenger_vtypes(vtypes: &[SumoVType]) -> Result<Vec<SumoVType>> {
    let mut passengers = Vec::new();
    for vtype in vtypes {
        match vtype.v_class.as_str() {
            "passenger" => passengers.push(vtype.clone()),
            "bus" if !LUST_PASSENGER_VTYPE_IDS.contains(&vtype.id.as_str()) => {}
            other => {
                return Err(ModelFault::VTypeClassUnexpected.at(
                    [vtype.id.to_string()],
                    format!("unexpected vType class {other:?} for id {:?}", vtype.id),
                ));
            }
        }
    }
    Ok(passengers)
}

/// Normalize passenger vTypes into LaneFlow vehicle profiles.
///
/// Bus and unknown classes are source-selection errors. Exactly the six pinned
/// passenger IDs must be present.
pub(crate) fn convert_vehicle_profiles(vtypes: &[SumoVType]) -> Result<Vec<VehicleProfile>> {
    normalize(vtypes, geometry)
}

fn normalize(
    vtypes: &[SumoVType],
    geometry: impl Fn(&SumoVType) -> Result<Option<RoadVehicleGeometryInput>>,
) -> Result<Vec<VehicleProfile>> {
    let mut profiles = Vec::with_capacity(LUST_PASSENGER_VTYPE_IDS.len());
    for vtype in vtypes {
        match vtype.v_class.as_str() {
            "passenger" => {
                if !LUST_PASSENGER_VTYPE_IDS.contains(&vtype.id.as_str()) {
                    return Err(ModelFault::VTypeNotPinned.at(
                        [vtype.id.to_string()],
                        format!(
                            "unknown passenger vType id {:?} (not in pinned LuST set)",
                            vtype.id
                        ),
                    ));
                }
                profiles.push(VehicleProfile {
                    id: format!("{SUMO_ID_PREFIX}{}", vtype.id),
                    length: vtype.length.to_f64()?,
                    model: "iidm",
                    geometry: geometry(vtype)?,
                    desired_speed: vtype.max_speed.to_f64()?,
                    min_gap: vtype.min_gap.to_f64()?,
                    time_headway: TIME_HEADWAY,
                    max_acceleration: vtype.accel.to_f64()?,
                    comfortable_deceleration: vtype.decel.to_f64()?,
                    emergency_deceleration: EMERGENCY_DECELERATION,
                });
            }
            "bus" => {
                return Err(ModelFault::VTypeClassBus.at(
                    [vtype.id.to_string()],
                    format!(
                        "vType {:?} has class bus in LuST passenger profiles",
                        vtype.id
                    ),
                ));
            }
            other => {
                return Err(ModelFault::VTypeClassUnexpected.at(
                    [vtype.id.to_string()],
                    format!("unknown vType class {other:?} for id {:?}", vtype.id),
                ));
            }
        }
    }

    profiles.sort_by(|left, right| left.id.cmp(&right.id));
    if let Some(pair) = profiles.windows(2).find(|pair| pair[0].id == pair[1].id) {
        return Err(ModelFault::VTypeDuplicate.at(
            [pair[0].id.trim_start_matches(SUMO_ID_PREFIX)],
            format!("duplicate passenger vType {}", pair[0].id),
        ));
    }
    for &expected in LUST_PASSENGER_VTYPE_IDS {
        if !vtypes.iter().any(|vtype| vtype.id == expected) {
            return Err(ModelFault::VTypeMissing.at(
                [expected.to_string()],
                format!("missing passenger vType {SUMO_ID_PREFIX}{expected}"),
            ));
        }
    }
    Ok(profiles)
}

fn geometry(source: &SumoVType) -> Result<Option<laneflow_compiler::RoadVehicleGeometryInput>> {
    use laneflow_compiler::{
        RigidTwoAxleGeometryInput, RoadVehicleConfiguration, RoadVehicleGeometryInput,
    };
    let values = &source.geometry_parameters;
    if values.is_empty() {
        return Ok(None);
    }
    let field = |name: &str| {
        values.get(name).ok_or_else(|| {
            ModelFault::VTypeGeometryFieldMissing.at(
                [source.id.to_string()],
                format!("vType {}: missing geometry field {name}", source.id),
            )
        })
    };
    let code = field("configuration")?;
    let configuration = code
        .parse()
        .ok()
        .and_then(RoadVehicleConfiguration::from_code);
    if configuration != Some(RoadVehicleConfiguration::RigidTwoAxle) {
        return Err(ModelFault::VTypeGeometryConfiguration.at(
            [source.id.to_string()],
            format!(
                "vType {}: unsupported geometry configuration {code}",
                source.id
            ),
        ));
    }
    let number = |name: &str| -> Result<f64> {
        field(name)?.parse().map_err(|_| {
            ModelFault::VTypeGeometryFieldInvalid.at(
                [source.id.to_string()],
                format!("vType {}: invalid geometry field {name}", source.id),
            )
        })
    };
    Ok(Some(RoadVehicleGeometryInput::RigidTwoAxle(
        RigidTwoAxleGeometryInput {
            wheelbase_m: number("wheelbase_m")?,
            track_width_m: number("track_width_m")?,
            reference_height_m: number("reference_height_m")?,
            rear_overhang_m: number("rear_overhang_m")?,
            width_m: number("width_m")?,
            bottom_height_m: number("bottom_height_m")?,
            top_height_m: number("top_height_m")?,
            max_steering_angle_rad: number("max_steering_angle_rad")?,
            max_steering_rate_rad_s: number("max_steering_rate_rad_s")?,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sumo::parse_vtypes_xml;

    #[test]
    fn fixture_profiles_skip_bus_and_emit_constants() {
        let xml = include_str!("../../tests/fixtures/minimal/vtypes.add.xml");
        let vtypes = parse_vtypes_xml(xml).expect("parse");
        let passengers = select_passenger_vtypes(&vtypes).expect("select");
        let profiles = convert_vehicle_profiles(&passengers).expect("convert");
        assert_eq!(profiles.len(), 6);
        assert_eq!(profiles[0].id, "sumo:passenger1");
        assert_eq!(profiles[0].emergency_deceleration, 8.0);
        assert_eq!(profiles[0].time_headway, 1.0);
        assert_eq!(profiles[0].desired_speed, 70.0);
    }

    #[test]
    fn bus_in_selected_set_fails() {
        let xml = include_str!("../../tests/fixtures/minimal/vtypes.add.xml");
        let vtypes = parse_vtypes_xml(xml).expect("parse");
        let error = convert_vehicle_profiles(&vtypes).expect_err("bus");
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::VTypeClassBus),
            "{error}"
        );
    }
}
