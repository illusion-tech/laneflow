use std::collections::HashSet;
use std::path::{Component, Path};

use serde::Deserialize;

use crate::Error;

pub const CONFIG_VERSION: &str = "0.2";
pub const VEHICLE_LENGTH_METERS: f64 = 4.5;
pub const MIN_GAP_METERS: f64 = 2.0;
pub const ENDPOINT_CLEARANCE_METERS: f64 = VEHICLE_LENGTH_METERS + MIN_GAP_METERS;
pub use laneflow_scenario::signalized_corridor::MIN_SPAWN_SLOT_COUNT;
const MAX_PORTABLE_SIGNAL_TIME_MS: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorridorConfig {
    pub corridor_config_version: String,
    pub frame_id: String,
    pub fixed_delta_ms: u64,
    pub geometry: GeometryConfig,
    #[serde(rename = "speed_limits_kmh")]
    pub speed_limits: SpeedLimitConfig,
    pub signals: SignalConfig,
    pub output: OutputConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeometryConfig {
    pub main_length_meters: f64,
    pub secondary_lengths_meters: [f64; 2],
    pub intersection_x_meters: [f64; 2],
    pub lane_width_meters: f64,
    pub spawn_slot_pitch_meters: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeedLimitConfig {
    #[serde(rename = "main")]
    pub main_kilometers_per_hour: f64,
    #[serde(rename = "secondary")]
    pub secondary_kilometers_per_hour: f64,
    #[serde(rename = "left")]
    pub left_kilometers_per_hour: f64,
    #[serde(rename = "right")]
    pub right_kilometers_per_hour: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalConfig {
    pub main_left_green_ms: u64,
    pub main_through_right_green_ms: u64,
    pub secondary_left_green_ms: u64,
    pub secondary_through_right_green_ms: u64,
    pub yellow_ms: u64,
    pub all_red_ms: u64,
    #[serde(rename = "intersection_offsets_ms")]
    pub controller_offsets_ms: [u64; 2],
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputConfig {
    pub directory: String,
    pub catalog_file_name: String,
    pub lfca_file_name: String,
}

impl CorridorConfig {
    pub fn parse(input: &str) -> Result<Self, Error> {
        let config: Self = toml::from_str(input)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.corridor_config_version != CONFIG_VERSION {
            return Err(config_error(format!(
                "corridor_config_version must be {CONFIG_VERSION:?}"
            )));
        }
        if self.fixed_delta_ms == 0 {
            return Err(config_error("fixed_delta_ms must be greater than zero"));
        }
        laneflow_compiler::road_editing::validate_canonical_frame_local_key(&self.frame_id)
            .map_err(|error| config_error(format!("frame_id is invalid: {error}")))?;

        for (name, value) in [
            (
                "geometry.main_length_meters",
                self.geometry.main_length_meters,
            ),
            (
                "geometry.secondary_lengths_meters[0]",
                self.geometry.secondary_lengths_meters[0],
            ),
            (
                "geometry.secondary_lengths_meters[1]",
                self.geometry.secondary_lengths_meters[1],
            ),
            (
                "geometry.lane_width_meters",
                self.geometry.lane_width_meters,
            ),
            (
                "geometry.spawn_slot_pitch_meters",
                self.geometry.spawn_slot_pitch_meters,
            ),
            (
                "speed_limits.main_kilometers_per_hour",
                self.speed_limits.main_kilometers_per_hour,
            ),
            (
                "speed_limits.secondary_kilometers_per_hour",
                self.speed_limits.secondary_kilometers_per_hour,
            ),
            (
                "speed_limits.left_kilometers_per_hour",
                self.speed_limits.left_kilometers_per_hour,
            ),
            (
                "speed_limits.right_kilometers_per_hour",
                self.speed_limits.right_kilometers_per_hour,
            ),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(config_error(format!("{name} must be finite and positive")));
            }
        }
        for (index, value) in self.geometry.intersection_x_meters.iter().enumerate() {
            if !value.is_finite() {
                return Err(config_error(format!(
                    "geometry.intersection_x_meters[{index}] must be finite"
                )));
            }
        }

        let total_length = self.geometry.main_length_meters
            + self.geometry.secondary_lengths_meters.iter().sum::<f64>();
        if total_length > 2_000.0 {
            return Err(config_error(format!(
                "physical road length is {total_length} m; maximum is 2000 m"
            )));
        }
        if self.geometry.intersection_x_meters[0] >= self.geometry.intersection_x_meters[1] {
            return Err(config_error(
                "intersection_x_meters must be strictly increasing",
            ));
        }

        let main_half = self.geometry.main_length_meters / 2.0;
        let main_connector_half = self.geometry.lane_width_meters * 3.0;
        let secondary_connector_half = self.geometry.lane_width_meters * 4.0;
        let [left, right] = self.geometry.intersection_x_meters;
        if left - main_connector_half <= -main_half || right + main_connector_half >= main_half {
            return Err(config_error(
                "each intersection must leave a positive main-road portal segment",
            ));
        }
        if left + main_connector_half >= right - main_connector_half {
            return Err(config_error(
                "intersection connector envelopes overlap or leave no middle segment",
            ));
        }
        for (index, length) in self.geometry.secondary_lengths_meters.iter().enumerate() {
            if length / 2.0 <= secondary_connector_half {
                return Err(config_error(format!(
                    "secondary road {index} must extend beyond the main-road envelope"
                )));
            }
        }
        if self.geometry.spawn_slot_pitch_meters < ENDPOINT_CLEARANCE_METERS {
            return Err(config_error(format!(
                "spawn_slot_pitch_meters must be at least {ENDPOINT_CLEARANCE_METERS} m"
            )));
        }

        let cycle = self.signal_cycle_ms()?;
        for (name, duration) in [
            (
                "signals.main_left_green_ms",
                self.signals.main_left_green_ms,
            ),
            (
                "signals.main_through_right_green_ms",
                self.signals.main_through_right_green_ms,
            ),
            (
                "signals.secondary_left_green_ms",
                self.signals.secondary_left_green_ms,
            ),
            (
                "signals.secondary_through_right_green_ms",
                self.signals.secondary_through_right_green_ms,
            ),
            ("signals.yellow_ms", self.signals.yellow_ms),
            ("signals.all_red_ms", self.signals.all_red_ms),
        ] {
            if duration < self.fixed_delta_ms {
                return Err(config_error(format!(
                    "{name} must be at least fixed_delta_ms ({})",
                    self.fixed_delta_ms
                )));
            }
        }
        for (index, offset) in self.signals.controller_offsets_ms.iter().enumerate() {
            if *offset >= cycle {
                return Err(config_error(format!(
                    "signals.controller_offsets_ms[{index}] must satisfy 0 <= offset < cycle ({cycle})"
                )));
            }
        }

        if self.output.directory.trim().is_empty() {
            return Err(config_error("output.directory must not be empty"));
        }
        let profile_name = Path::new(&self.output.lfca_file_name).with_extension("lfps");
        let names = [
            self.output.catalog_file_name.as_str(),
            self.output.lfca_file_name.as_str(),
            profile_name
                .to_str()
                .expect("derived from a UTF-8 output name"),
        ];
        let mut unique = HashSet::new();
        for name in names {
            if !is_single_file_name(name) {
                return Err(config_error(format!(
                    "output file name {name:?} must be one non-empty path component"
                )));
            }
            if !unique.insert(name) {
                return Err(config_error(format!(
                    "output file names must be distinct; duplicate {name:?}"
                )));
            }
        }
        Ok(())
    }

    pub fn signal_cycle_ms(&self) -> Result<u64, Error> {
        self.signals
            .main_left_green_ms
            .checked_add(self.signals.main_through_right_green_ms)
            .and_then(|value| value.checked_add(self.signals.secondary_left_green_ms))
            .and_then(|value| value.checked_add(self.signals.secondary_through_right_green_ms))
            .and_then(|value| value.checked_add(self.signals.yellow_ms.checked_mul(4)?))
            .and_then(|value| value.checked_add(self.signals.all_red_ms.checked_mul(4)?))
            .filter(|value| *value <= MAX_PORTABLE_SIGNAL_TIME_MS)
            .ok_or_else(|| config_error("signal cycle overflows the portable signal time range"))
    }
}

fn is_single_file_name(value: &str) -> bool {
    let path = Path::new(value);
    !value.is_empty()
        && path.components().count() == 1
        && matches!(path.components().next(), Some(Component::Normal(_)))
}

fn config_error(message: impl Into<String>) -> Error {
    Error::Config(message.into())
}
