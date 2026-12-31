//! 演示使用的五款车。尺寸取自首页的车辆模型 `site/src/assets/vehicles.bin`，页面装载时核对两边的
//! 车长；跟驰参数与检入走廊的乘用车相同，因此各款车的行驶只因尺寸而不同。

use laneflow_compiler::profile_set::{CompiledProfileSet, ProfileSetError, compile_profile_set};
use laneflow_compiler::{
    IidmVehicleProfileInput, ParticipantClassReference, RigidTwoAxleGeometryInput,
    RoadVehicleGeometryInput, VehicleProfileInput,
};
use laneflow_format::FormatLimits;
use laneflow_scenario::signalized_corridor::AUTHORING_NAMESPACE;

/// 一款车。长度单位为米。
pub struct Model {
    /// 模型的名称，也是车型的编制键。
    pub name: &'static str,
    /// 在车流中的百分比。
    pub percent: u32,
    pub length: f64,
    /// 不含后视镜的车宽。
    width: f64,
    height: f64,
    /// 车身最低处到地面的高度。
    clearance: f64,
    /// 前轴与后轴到前保险杠的距离。
    axles: [f64; 2],
    track: f64,
    wheel_radius: f64,
}

pub const MODELS: [Model; 5] = [
    Model {
        name: "aster-e5",
        percent: 33,
        length: 5.04,
        width: 1.96,
        height: 1.485,
        clearance: 0.137,
        axles: [0.925, 3.955],
        track: 1.63,
        wheel_radius: 0.351,
    },
    Model {
        name: "fastback-gt",
        percent: 25,
        length: 4.874,
        width: 1.96,
        height: 1.432,
        clearance: 0.16,
        axles: [0.96, 3.88],
        track: 1.65,
        wheel_radius: 0.354,
    },
    Model {
        name: "ridge-s7",
        percent: 31,
        length: 5.04,
        width: 2.02,
        height: 1.704,
        clearance: 0.209,
        axles: [0.985, 3.945],
        track: 1.69,
        wheel_radius: 0.385,
    },
    Model {
        name: "harbor-h9",
        percent: 6,
        length: 5.12,
        width: 1.84,
        height: 2.047,
        clearance: 0.245,
        axles: [1.09, 3.79],
        track: 1.51,
        wheel_radius: 0.327,
    },
    Model {
        name: "porter-b6",
        percent: 5,
        length: 5.985,
        width: 2.12,
        height: 2.974,
        clearance: 0.15,
        axles: [1.135, 4.345],
        track: 1.57,
        wheel_radius: 0.385,
    },
];

impl Model {
    fn profile(&self) -> VehicleProfileInput<'_> {
        let [front, rear] = self.axles;
        VehicleProfileInput {
            vehicle_profile_key: self.name,
            participant_class: ParticipantClassReference::local("car"),
            geometry: RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput {
                wheelbase_m: rear - front,
                track_width_m: self.track,
                reference_height_m: self.wheel_radius,
                rear_overhang_m: self.length - rear,
                width_m: self.width,
                bottom_height_m: self.clearance - self.wheel_radius,
                top_height_m: self.height - self.wheel_radius,
                max_steering_angle_rad: 0.6,
                max_steering_rate_rad_s: 0.7,
            }),
            iidm: IidmVehicleProfileInput {
                length_meters: self.length,
                desired_speed_meters_per_second: 20.0,
                min_gap_meters: 2.0,
                time_headway_seconds: 1.5,
                max_acceleration_meters_per_second_squared: 1.5,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 6.0,
            },
        }
    }
}

/// 把五款车编制成参与者配置集。
pub fn compile() -> Result<CompiledProfileSet, ProfileSetError> {
    compile_profile_set(
        AUTHORING_NAMESPACE,
        &MODELS.each_ref().map(Model::profile),
        FormatLimits::HARD,
    )
}
