//! TOML 只还原来源字段。身份、量化、排序和编码均由同一个编制入口完成。
use laneflow_format::FormatLimits;
use serde::Deserialize;

use super::{CompiledProfileSet, ProfileSetError, compile_profile_set, row_buffer};
use crate::{
    IidmVehicleProfileInput, ParticipantClassReference, RoadVehicleGeometryConfig,
    VehicleProfileInput,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    authoring_namespace_id: String,
    vehicle_profiles: Vec<Profile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    vehicle_profile_key: String,
    participant_class_namespace: Option<String>,
    participant_class_key: String,
    configuration: u8,
    wheelbase_m: Option<f64>,
    track_width_m: Option<f64>,
    reference_height_m: Option<f64>,
    rear_overhang_m: Option<f64>,
    width_m: Option<f64>,
    bottom_height_m: Option<f64>,
    top_height_m: Option<f64>,
    max_steering_angle_rad: Option<f64>,
    max_steering_rate_rad_s: Option<f64>,
    length_meters: f64,
    desired_speed_meters_per_second: f64,
    min_gap_meters: f64,
    time_headway_seconds: f64,
    max_acceleration_meters_per_second_squared: f64,
    comfortable_deceleration_meters_per_second_squared: f64,
    emergency_deceleration_meters_per_second_squared: f64,
}

impl Profile {
    fn input(&self, index: usize) -> Result<VehicleProfileInput<'_>, ProfileSetError> {
        let class = &self.participant_class_key;
        let participant_class = match &self.participant_class_namespace {
            Some(ns) => ParticipantClassReference::imported(ns, class),
            None => ParticipantClassReference::local(class),
        };
        let config = RoadVehicleGeometryConfig {
            configuration: self.configuration,
            wheelbase_m: self.wheelbase_m,
            track_width_m: self.track_width_m,
            reference_height_m: self.reference_height_m,
            rear_overhang_m: self.rear_overhang_m,
            width_m: self.width_m,
            bottom_height_m: self.bottom_height_m,
            top_height_m: self.top_height_m,
            max_steering_angle_rad: self.max_steering_angle_rad,
            max_steering_rate_rad_s: self.max_steering_rate_rad_s,
        };
        Ok(VehicleProfileInput {
            vehicle_profile_key: &self.vehicle_profile_key,
            participant_class,
            geometry: config
                .try_into()
                .map_err(|e| ProfileSetError::Configuration(index, e))?,
            iidm: IidmVehicleProfileInput {
                length_meters: self.length_meters,
                desired_speed_meters_per_second: self.desired_speed_meters_per_second,
                min_gap_meters: self.min_gap_meters,
                time_headway_seconds: self.time_headway_seconds,
                max_acceleration_meters_per_second_squared: self
                    .max_acceleration_meters_per_second_squared,
                comfortable_deceleration_meters_per_second_squared: self
                    .comfortable_deceleration_meters_per_second_squared,
                emergency_deceleration_meters_per_second_squared: self
                    .emergency_deceleration_meters_per_second_squared,
            },
        })
    }
}

/// 从 TOML 中的 `authoring_namespace_id` 和 `vehicle_profiles` 编制 LFPS。
/// 类别的 `participant_class_namespace` 省略时使用配置集的编制命名空间。
///
/// # Errors
/// 拒绝未知、缺失或类型不匹配的字段，以及未通过 [`compile_profile_set`] 检查的输入。
pub fn compile_profile_set_toml(
    input: &str,
    limits: FormatLimits,
) -> Result<CompiledProfileSet, ProfileSetError> {
    let source: Source = toml::from_str(input).map_err(ProfileSetError::Text)?;
    let mut profiles = row_buffer(source.vehicle_profiles.len())?;
    for (index, profile) in source.vehicle_profiles.iter().enumerate() {
        profiles.push(profile.input(index)?);
    }
    compile_profile_set(&source.authoring_namespace_id, &profiles, limits)
}
