//! 受检的 LFPS 可以独立于任何路网修订或世界共享。
mod resolved;
pub use resolved::{ProfileClassError, ResolvedVehicleProfiles};

use laneflow_format::{FormatError, FormatLimits, RegistryCheckedRowView, check_profile_set_input};
use laneflow_static_contract::{
    ExactByteLength, ParticipantClassId, ParticipantProfileSetId, RoadVehicleGeometry,
    Sha256Digest, VehicleDimensions, VehicleProfileContentDigest, VehicleProfileId,
    VehicleProfileOrdinal,
};

use crate::{
    BuildError, BuildStructure,
    builder::{
        allocate_vec, checked_f32, checked_i32, checked_record_vector, checked_stable_id,
        checked_u32,
    },
};

const TABLE: BuildStructure = BuildStructure::ParticipantProfileSet;

/// 从完整 LFPS 读入的一款车型。类别序号和步长派生量只归世界所有。
#[derive(Debug, PartialEq)]
pub struct CheckedVehicleProfile {
    id: VehicleProfileId,
    class_id: ParticipantClassId,
    content_digest: VehicleProfileContentDigest,
    geometry: RoadVehicleGeometry,
    length_mm: u32,
    desired_speed_mm_s: u32,
    min_gap_mm: u32,
    time_headway: f32,
    max_accel: f32,
    comfort_decel: f32,
    emergency_decel: f32,
}

impl CheckedVehicleProfile {
    // 逐项列出驻留字段。浮点按位认证，尤其要区分合法的正零与失真后的负零。
    fn matches_for_attestation(&self, other: &Self) -> bool {
        let Self {
            id,
            class_id,
            content_digest,
            length_mm,
            desired_speed_mm_s,
            min_gap_mm,
            time_headway,
            max_accel,
            comfort_decel,
            emergency_decel,
            geometry:
                RoadVehicleGeometry {
                    wheelbase_mm,
                    track_width_mm,
                    reference_height_mm,
                    rear_overhang_mm,
                    width_mm,
                    bottom_height_mm,
                    top_height_mm,
                    max_steering_angle_rad,
                    max_steering_rate_rad_s,
                },
        } = *self;
        id == other.id
            && class_id == other.class_id
            && content_digest == other.content_digest
            && length_mm == other.length_mm
            && desired_speed_mm_s == other.desired_speed_mm_s
            && min_gap_mm == other.min_gap_mm
            && wheelbase_mm == other.geometry.wheelbase_mm
            && track_width_mm == other.geometry.track_width_mm
            && reference_height_mm == other.geometry.reference_height_mm
            && rear_overhang_mm == other.geometry.rear_overhang_mm
            && width_mm == other.geometry.width_mm
            && bottom_height_mm == other.geometry.bottom_height_mm
            && top_height_mm == other.geometry.top_height_mm
            && time_headway.to_bits() == other.time_headway.to_bits()
            && max_accel.to_bits() == other.max_accel.to_bits()
            && comfort_decel.to_bits() == other.comfort_decel.to_bits()
            && emergency_decel.to_bits() == other.emergency_decel.to_bits()
            && max_steering_angle_rad.to_bits() == other.geometry.max_steering_angle_rad.to_bits()
            && max_steering_rate_rad_s.to_bits() == other.geometry.max_steering_rate_rad_s.to_bits()
    }

    /// 车型稳定标识。
    #[must_use]
    pub const fn id(&self) -> VehicleProfileId {
        self.id
    }

    /// 在路网中需要解析的类别稳定标识。
    #[must_use]
    pub const fn class_id(&self) -> ParticipantClassId {
        self.class_id
    }

    /// 本车型的内容摘要。
    #[must_use]
    pub const fn content_digest(&self) -> VehicleProfileContentDigest {
        self.content_digest
    }

    /// 刚性双轴车的几何与转向限值。
    #[must_use]
    pub const fn geometry(&self) -> RoadVehicleGeometry {
        self.geometry
    }

    /// 车长（毫米）。
    #[must_use]
    pub const fn length_mm(&self) -> u32 {
        self.length_mm
    }

    /// 期望速度（毫米每秒）。
    #[must_use]
    pub const fn desired_speed_mm_s(&self) -> u32 {
        self.desired_speed_mm_s
    }

    /// 最小跟车间距（毫米）。
    #[must_use]
    pub const fn min_gap_mm(&self) -> u32 {
        self.min_gap_mm
    }

    /// 车头时距（秒）。
    #[must_use]
    pub const fn time_headway(&self) -> f32 {
        self.time_headway
    }

    /// 最大加速度（米每二次方秒）。
    #[must_use]
    pub const fn max_accel(&self) -> f32 {
        self.max_accel
    }

    /// 舒适减速度（米每二次方秒）。
    #[must_use]
    pub const fn comfort_decel(&self) -> f32 {
        self.comfort_decel
    }

    /// 紧急减速度（米每二次方秒）。
    #[must_use]
    pub const fn emergency_decel(&self) -> f32 {
        self.emergency_decel
    }

    /// 由已核对的规范毫米值求出实际尺寸。
    #[must_use]
    pub fn dimensions(&self) -> VehicleDimensions {
        VehicleDimensions::new(
            self.geometry.width_mm,
            self.length_mm,
            self.geometry.rear_overhang_mm,
        )
        .expect("LFPS geometry was checked against the canonical length")
    }

    fn decode(
        row: RegistryCheckedRowView<'_>,
        content_digest: VehicleProfileContentDigest,
    ) -> Result<Self, BuildError> {
        let invalid = BuildError::InputInvariant { structure: TABLE };
        let g = checked_record_vector(row, 11, TABLE)?
            .rows()
            .next()
            .ok_or(invalid)?;
        Ok(Self {
            id: VehicleProfileId::from_untyped(checked_stable_id(row, 2, TABLE)?),
            class_id: ParticipantClassId::from_untyped(checked_stable_id(row, 3, TABLE)?),
            content_digest,
            length_mm: checked_u32(row, 4, TABLE)?,
            desired_speed_mm_s: checked_u32(row, 5, TABLE)?,
            min_gap_mm: checked_u32(row, 6, TABLE)?,
            time_headway: checked_f32(row, 7, TABLE)?,
            max_accel: checked_f32(row, 8, TABLE)?,
            comfort_decel: checked_f32(row, 9, TABLE)?,
            emergency_decel: checked_f32(row, 10, TABLE)?,
            geometry: RoadVehicleGeometry {
                wheelbase_mm: checked_u32(g, 1, TABLE)?,
                track_width_mm: checked_u32(g, 2, TABLE)?,
                reference_height_mm: checked_i32(g, 3, TABLE)?,
                rear_overhang_mm: checked_u32(g, 4, TABLE)?,
                width_mm: checked_u32(g, 5, TABLE)?,
                bottom_height_mm: checked_i32(g, 6, TABLE)?,
                top_height_mm: checked_i32(g, 7, TABLE)?,
                max_steering_angle_rad: checked_f32(g, 8, TABLE)?,
                max_steering_rate_rad_s: checked_f32(g, 9, TABLE)?,
            },
        })
    }
}

/// 宿主从可信清单提供的 LFPS 来源期望。不得从接受认证的内存对象取值。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProfileSetExpectation {
    /// LFPS 文件的精确长度。
    pub length: ExactByteLength,
    /// LFPS 文件的 SHA-256。
    pub digest: Sha256Digest,
    /// LFPS 的配置集标识。
    pub id: ParticipantProfileSetId,
}

/// 区分来源不符、读取操作失败和运行中对象失配。
#[derive(Debug)]
pub enum ProfileSetCheckError {
    /// 来源字节未通过受限读取。
    Format(FormatError),
    /// 建表资源不足或已受检的输入不变量失效。
    Build(BuildError),
    /// 来源文件长度与宿主期望不符，依次为期望值和实际值。
    SourceLength(ExactByteLength, ExactByteLength),
    /// 来源文件摘要与宿主期望不符，依次为期望值和实际值。
    SourceDigest(Sha256Digest, Sha256Digest),
    /// 来源配置集标识与宿主期望不符，依次为期望值和实际值。
    SourceId(ParticipantProfileSetId, ParticipantProfileSetId),
    /// 在用配置集标识与受信来源不符，依次为期望值和实际值。
    ResidentId(ParticipantProfileSetId, ParticipantProfileSetId),
    /// 在用车型表长与受信来源不符，依次为期望值和实际值。
    ResidentCount(usize, usize),
    /// 在用车型与受信来源逐值比较时发现差异，给出序号及期望的稳定标识。
    ResidentVehicle(VehicleProfileOrdinal, VehicleProfileId),
}

impl std::fmt::Display for ProfileSetCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LFPS 检查失败：{self:?}")
    }
}
impl std::error::Error for ProfileSetCheckError {}

/// 按稳定标识升序的不可变配置集。可用 `Arc` 在多个世界间共享，不借用输入字节。
#[derive(Debug)]
pub struct CheckedParticipantProfileSet {
    id: ParticipantProfileSetId,
    profiles: Box<[CheckedVehicleProfile]>,
}

impl CheckedParticipantProfileSet {
    /// 受限读取 LFPS，校验全部行后构建独立的连续数组。
    ///
    /// # Errors
    /// 格式或预算检查失败、无法分配表时拒绝。
    pub fn read(bytes: &[u8], limits: FormatLimits) -> Result<Self, ProfileSetCheckError> {
        let checked =
            check_profile_set_input(bytes, limits).map_err(ProfileSetCheckError::Format)?;
        Self::build(checked).map_err(ProfileSetCheckError::Build)
    }

    fn build(checked: laneflow_format::CheckedProfileSetInput<'_>) -> Result<Self, BuildError> {
        let mut profiles = allocate_vec(checked.vehicles().row_count(), TABLE)?;
        for (row, digest) in checked.profiles() {
            profiles.push(CheckedVehicleProfile::decode(row, digest)?);
        }
        Ok(Self {
            id: checked.id(),
            profiles: profiles.into_boxed_slice(),
        })
    }

    /// 配置集的语义标识。
    #[must_use]
    pub const fn id(&self) -> ParticipantProfileSetId {
        self.id
    }

    /// 规范顺序的全部车型，含当前没有车辆使用的车型。
    #[must_use]
    pub fn profiles(&self) -> &[CheckedVehicleProfile] {
        &self.profiles
    }

    /// 共享车型数组保留的逻辑字节。多个世界共用同一份配置集时只计一次。
    #[must_use]
    pub fn retained_logical_bytes(&self) -> u64 {
        std::mem::size_of_val(self.profiles()) as u64
    }

    /// 按当前配置集的局部序号直接取车型。
    #[must_use]
    pub fn get(&self, ordinal: VehicleProfileOrdinal) -> Option<&CheckedVehicleProfile> {
        self.profiles.get(ordinal.index())
    }

    /// 从持久稳定标识解析本配置集的局部序号，供绑定和恢复使用。
    #[must_use]
    pub fn ordinal(&self, id: VehicleProfileId) -> Option<VehicleProfileOrdinal> {
        let index = self
            .profiles
            .binary_search_by_key(&id, CheckedVehicleProfile::id)
            .ok()?;
        Some(VehicleProfileOrdinal::from_raw(index as u32))
    }

    /// 对照外部期望重新读入来源，逐车型比较当前配置集，返回可供世界绑定复算的独立副本。
    ///
    /// # Errors
    /// 来源不符、读入失败或在用配置集的任一项不符时报告首个失败。
    pub fn attest(
        &self,
        source: &[u8],
        expected: ProfileSetExpectation,
        limits: FormatLimits,
    ) -> Result<Self, ProfileSetCheckError> {
        use ProfileSetCheckError as Error;
        let length = ExactByteLength::new(source.len() as u64);
        if length != expected.length {
            return Err(Error::SourceLength(expected.length, length));
        }
        let checked = check_profile_set_input(source, limits).map_err(Error::Format)?;
        if checked.object_digest() != expected.digest {
            return Err(Error::SourceDigest(
                expected.digest,
                checked.object_digest(),
            ));
        }
        if checked.id() != expected.id {
            return Err(Error::SourceId(expected.id, checked.id()));
        }
        let fresh = Self::build(checked).map_err(Error::Build)?;
        if self.id != fresh.id {
            return Err(Error::ResidentId(fresh.id, self.id));
        }
        if self.profiles.len() != fresh.profiles.len() {
            return Err(Error::ResidentCount(
                fresh.profiles.len(),
                self.profiles.len(),
            ));
        }
        for (index, (expected, actual)) in fresh.profiles.iter().zip(&self.profiles).enumerate() {
            if !actual.matches_for_attestation(expected) {
                return Err(Error::ResidentVehicle(
                    VehicleProfileOrdinal::from_raw(index as u32),
                    expected.id,
                ));
            }
        }
        Ok(fresh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laneflow_compiler::profile_set::compile_profile_set_toml;

    #[test]
    fn attest_checks_resident_length_identity_and_idle_parameters_even_with_intact_digest() {
        let profile = r#"
[[vehicle_profiles]]
vehicle_profile_key = "car"
participant_class_key = "motor"
configuration = 1
length_meters = 4.5
desired_speed_meters_per_second = 20.0
min_gap_meters = 2.0
time_headway_seconds = 1.5
max_acceleration_meters_per_second_squared = 2.0
comfortable_deceleration_meters_per_second_squared = 3.0
emergency_deceleration_meters_per_second_squared = 6.0
wheelbase_m = 2.6
track_width_m = 1.5
reference_height_m = 0.3
rear_overhang_m = 0.9
width_m = 1.8
bottom_height_m = -0.2
top_height_m = 1.2
max_steering_angle_rad = 0.0
max_steering_rate_rad_s = 0.0
"#;
        let text = format!(
            "authoring_namespace_id = 'fleet'\n{profile}\n{}",
            profile.replace("car", "van")
        );
        let limits = FormatLimits::HARD;
        let source = compile_profile_set_toml(&text, limits).unwrap();
        let expected = ProfileSetExpectation {
            length: ExactByteLength::new(source.bytes().len() as u64),
            digest: source.object_digest(),
            id: source.id(),
        };
        let build = || CheckedParticipantProfileSet::read(source.bytes(), limits).unwrap();
        let mut resident = build();
        let other = build();
        let audit =
            |set: &CheckedParticipantProfileSet| set.attest(source.bytes(), expected, limits);
        let id = resident.profiles[1].id();
        for (angle, rate) in [(-0.0, 0.0), (0.0, -0.0), (-0.0, -0.0)] {
            let mut changed = build();
            let geometry = &mut changed.profiles[1].geometry;
            geometry.max_steering_angle_rad = angle;
            geometry.max_steering_rate_rad_s = rate;
            assert!(matches!(
                audit(&changed),
                Err(ProfileSetCheckError::ResidentVehicle(index, profile))
                    if index.raw() == 1 && profile == id
            ));
        }
        resident.profiles[1].geometry.width_mm += 1;
        assert!(
            matches!(audit(&resident), Err(ProfileSetCheckError::ResidentVehicle(index, profile)) if index.raw() == 1 && profile == id)
        );
        resident.profiles[1].geometry.width_mm -= 1;
        resident.profiles[1].min_gap_mm += 1;
        assert!(
            matches!(audit(&resident), Err(ProfileSetCheckError::ResidentVehicle(index, profile)) if index.raw() == 1 && profile == id)
        );
        resident.profiles = Box::new([]);
        assert!(matches!(
            audit(&resident),
            Err(ProfileSetCheckError::ResidentCount(2, 0))
        ));
        resident.id = ParticipantProfileSetId::from_digest(Sha256Digest::ZERO);
        assert!(matches!(
            audit(&resident),
            Err(ProfileSetCheckError::ResidentId(..))
        ));
        assert!(audit(&other).is_ok());
    }
}
