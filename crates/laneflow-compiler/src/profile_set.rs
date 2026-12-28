//! LFPS 的编制入口。与道路编制相互独立，类别只能按稳定标识交给安装方。
#[cfg(test)]
mod tests;
mod text;
pub use text::compile_profile_set_toml;

use crate::{
    CanonicalIdentityViolation, IidmVehicleProfileInput, ScalarViolation, SourceTextViolation,
    VehicleGeometryInputError, VehicleProfileInput,
    declaration::{AdmittedIidmProfile, SpeedLimit, closed_millimetres},
    derive_canonical_stable_id_v1,
    source::external_token_violation,
};
use laneflow_format::{
    FieldWriteInput as Field, FieldWriteValue as Value, FormatError, FormatLimits,
    ObjectWriteInput, RowWriteInput as Row, SectionWriteInput, TableWriteInput,
    check_profile_set_input, encode_prepared_object, prepare_object,
};
use laneflow_static_contract::{
    EntityKind, IDENTITY_ENCODING_VERSION, IDENTITY_REGISTRY_REVISION,
    MAX_ACCEL_METERS_PER_SECOND_SQUARED, MAX_MIN_GAP_MM, MAX_TIME_HEADWAY_SECONDS,
    MAX_VEHICLE_LENGTH_MM, MIN_ACCEL_METERS_PER_SECOND_SQUARED, MIN_VEHICLE_LENGTH_MM,
    ParticipantProfileSetId, PortableObjectKind, RoadVehicleGeometry, Sha256Digest, StableId128,
    VehicleProfileId,
};

/// 受检编制结果。世界安装须从交付的字节构造受检配置集。
#[derive(Debug)]
pub struct CompiledProfileSet {
    bytes: Box<[u8]>,
    id: ParticipantProfileSetId,
    digest: Sha256Digest,
}

impl CompiledProfileSet {
    /// 完整 LFPS 文件。
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// 按语义载荷派生的配置集标识。
    #[must_use]
    pub const fn id(&self) -> ParticipantProfileSetId {
        self.id
    }

    /// 完整 LFPS 文件的 SHA-256。
    #[must_use]
    pub const fn object_digest(&self) -> Sha256Digest {
        self.digest
    }
}

/// 车型参数的编制错误。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IidmError {
    /// 标量不能按规范量化。
    Field {
        /// IIDM 字段名。
        field: &'static str,
        /// 原始 SI 值。
        value: f64,
        /// 准入失败的原因。
        violation: ScalarViolation,
    },
    /// 量化后紧急减速度小于舒适减速度。
    DecelerationOrder,
}

/// LFPS 编制失败。行号为规范排序前的零基输入下标。
#[derive(Debug)]
pub enum ProfileSetError {
    /// TOML 语法、字段名或字段类型错误。
    Text(toml::de::Error),
    /// 文本来源的构型编码或必需字段错误。
    Configuration(usize, crate::VehicleGeometryConfigError),
    /// 来源命名空间不合法，空表也必须声明合法命名空间。
    Namespace(SourceTextViolation),
    /// 来源身份不合法。
    Identity(usize, EntityKind, CanonicalIdentityViolation),
    /// 两款车的稳定标识重复。
    Duplicate(VehicleProfileId),
    /// 跟驰参数非法。
    Iidm(usize, IidmError),
    /// 车体几何或转向限值非法。
    Geometry(usize, VehicleGeometryInputError),
    /// 车型数无法表示，或无法为输入、中间行表或发射缓冲区预留容量。
    Capacity,
    /// 结构、编码、预算或发射后的读回检查失败。
    Format(FormatError),
}

impl From<FormatError> for ProfileSetError {
    fn from(error: FormatError) -> Self {
        Self::Format(error)
    }
}

impl std::fmt::Display for ProfileSetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(error) => write!(f, "LFPS 来源解析失败：{error}"),
            Self::Configuration(row, error) => write!(f, "LFPS 第 {row} 行构型错误：{error}"),
            _ => write!(f, "LFPS 编制失败：{self:?}"),
        }
    }
}
impl std::error::Error for ProfileSetError {}

struct Vehicle<'a> {
    key: &'a str,
    id: StableId128,
    class: StableId128,
    iidm: AdmittedIidmProfile,
    geometry: RoadVehicleGeometry,
}

// 每个中间数组每款车型恰好占一项。分块行数预算由格式写入器按实际分块检查。
fn row_buffer<T>(count: usize) -> Result<Vec<T>, ProfileSetError> {
    let mut rows = Vec::new();
    rows.try_reserve_exact(count)
        .map_err(|_| ProfileSetError::Capacity)?;
    Ok(rows)
}

/// 在指定编制命名空间内编制车辆配置，类别可显式引用另一命名空间。
/// 车型顺序由稳定标识唯一决定。空表合法。
///
/// # Errors
/// 拒绝非法来源、重复稳定标识、预算超限或最终字节未通过受限读取的对象。
/// 车型数无法表示或预留行表及发射缓冲区失败时返回 [`ProfileSetError::Capacity`]。
pub fn compile_profile_set(
    authoring_namespace_id: &str,
    profiles: &[VehicleProfileInput<'_>],
    limits: FormatLimits,
) -> Result<CompiledProfileSet, ProfileSetError> {
    if let Some(error) =
        external_token_violation(authoring_namespace_id, limits.max_identity_ascii_bytes())
    {
        return Err(ProfileSetError::Namespace(error));
    }
    u32::try_from(profiles.len()).map_err(|_| ProfileSetError::Capacity)?;
    let mut vehicles = row_buffer(profiles.len())?;
    for (index, input) in profiles.iter().enumerate() {
        let derive = |kind, ns, key| {
            derive_canonical_stable_id_v1(kind, ns, key)
                .map_err(|reason| ProfileSetError::Identity(index, kind, reason))
        };
        let class = input.participant_class;
        let iidm = admit_iidm(input.iidm).map_err(|e| ProfileSetError::Iidm(index, e))?;
        vehicles.push(Vehicle {
            key: input.vehicle_profile_key,
            id: derive(
                EntityKind::VehicleProfile,
                authoring_namespace_id,
                input.vehicle_profile_key,
            )?,
            class: derive(
                EntityKind::ParticipantClass,
                class.module_namespace().unwrap_or(authoring_namespace_id),
                class.declaration_key(),
            )?,
            geometry: input
                .geometry
                .canonical(iidm.length_mm)
                .map_err(|e| ProfileSetError::Geometry(index, e))?,
            iidm,
        });
    }
    vehicles.sort_unstable_by_key(|v| v.id);
    if let Some(pair) = vehicles.windows(2).find(|pair| pair[0].id == pair[1].id) {
        return Err(ProfileSetError::Duplicate(VehicleProfileId::from_untyped(
            pair[0].id,
        )));
    }
    encode(authoring_namespace_id, &vehicles, limits)
}

const fn field(tag: u16, value: Value<'_>) -> Field<'_> {
    Field { tag, value }
}

fn geometry_fields(g: RoadVehicleGeometry) -> [Field<'static>; 9] {
    [
        field(1, Value::U32(g.wheelbase_mm)),
        field(2, Value::U32(g.track_width_mm)),
        field(3, Value::I32(g.reference_height_mm)),
        field(4, Value::U32(g.rear_overhang_mm)),
        field(5, Value::U32(g.width_mm)),
        field(6, Value::I32(g.bottom_height_mm)),
        field(7, Value::I32(g.top_height_mm)),
        field(8, Value::F32(g.max_steering_angle_rad)),
        field(9, Value::F32(g.max_steering_rate_rad_s)),
    ]
}

fn encode(
    namespace: &str,
    vehicles: &[Vehicle<'_>],
    limits: FormatLimits,
) -> Result<CompiledProfileSet, ProfileSetError> {
    let mut geometry = row_buffer(vehicles.len())?;
    geometry.extend(vehicles.iter().map(|v| geometry_fields(v.geometry)));
    let mut nested = row_buffer(vehicles.len())?;
    nested.extend(geometry.iter().map(|fields| Row { fields }));
    let mut fields = row_buffer(vehicles.len())?;
    for (v, g) in vehicles.iter().zip(&nested) {
        let p = v.iidm;
        fields.push([
            field(1, Value::Utf8(namespace)),
            field(2, Value::StableId128(v.id.into_bytes())),
            field(3, Value::StableId128(v.class.into_bytes())),
            field(4, Value::U32(p.length_mm)),
            field(5, Value::U32(p.desired_speed_mm_s)),
            field(6, Value::U32(p.min_gap_mm)),
            field(7, Value::F32(p.time_headway_seconds)),
            field(8, Value::F32(p.max_acceleration_meters_per_second_squared)),
            field(
                9,
                Value::F32(p.comfortable_deceleration_meters_per_second_squared),
            ),
            field(
                10,
                Value::F32(p.emergency_deceleration_meters_per_second_squared),
            ),
            field(11, Value::RecordVector(std::slice::from_ref(g))),
            field(12, Value::Utf8(v.key)),
        ]);
    }
    let mut rows = row_buffer(vehicles.len())?;
    rows.extend(fields.iter().map(|fields| Row { fields }));
    // 两次准备共享行表。第一遍只流式计算标识，第二遍写完整头部与分块目录。
    let mut id = [0; 32];
    let mut bytes = Vec::new();
    for pass in 0..2 {
        let header = [
            field(1, Value::U16(IDENTITY_ENCODING_VERSION)),
            field(2, Value::U16(IDENTITY_REGISTRY_REVISION)),
            field(3, Value::Sha256(id)),
        ];
        let sections = [
            SectionWriteInput {
                kind: 1,
                tables: &[TableWriteInput {
                    kind: 1,
                    rows: &[Row { fields: &header }],
                }],
            },
            SectionWriteInput {
                kind: 2,
                tables: &[TableWriteInput {
                    kind: 1,
                    rows: &rows,
                }],
            },
        ];
        let prepared = prepare_object(
            ObjectWriteInput {
                kind: PortableObjectKind::ParticipantProfileSet,
                sections: &sections,
            },
            limits,
        )?;
        if pass == 0 {
            id = prepared
                .participant_profile_set_id()
                .expect("LFPS schema")
                .as_digest()
                .into_bytes();
        } else {
            let len =
                usize::try_from(prepared.byte_len()).map_err(|_| ProfileSetError::Capacity)?;
            bytes
                .try_reserve_exact(len)
                .map_err(|_| ProfileSetError::Capacity)?;
            bytes.resize(len, 0);
            encode_prepared_object(prepared, &mut bytes)?;
        }
    }
    let checked = check_profile_set_input(&bytes, limits)?;
    Ok(CompiledProfileSet {
        id: checked.id(),
        digest: checked.object_digest(),
        bytes: bytes.into_boxed_slice(),
    })
}

pub(crate) fn admit_iidm(p: IidmVehicleProfileInput) -> Result<AdmittedIidmProfile, IidmError> {
    let at = |field, value| {
        move |violation| IidmError::Field {
            field,
            value,
            violation,
        }
    };
    let length_mm = closed_millimetres(
        p.length_meters,
        MIN_VEHICLE_LENGTH_MM,
        MAX_VEHICLE_LENGTH_MM,
    )
    .map_err(at("length", p.length_meters))?;
    let desired_speed_mm_s = SpeedLimit::try_new(p.desired_speed_meters_per_second)
        .map_err(at("desiredSpeed", p.desired_speed_meters_per_second))?
        .millimetres_per_second();
    let min_gap_mm = closed_millimetres(p.min_gap_meters, 0, MAX_MIN_GAP_MM)
        .map_err(at("minGap", p.min_gap_meters))?;
    let time_headway_seconds = admit_time_headway(p.time_headway_seconds)
        .map_err(at("timeHeadway", p.time_headway_seconds))?;
    let accel = |name, value| admit_accel(value).map_err(at(name, value));
    let max_acceleration_meters_per_second_squared = accel(
        "maxAcceleration",
        p.max_acceleration_meters_per_second_squared,
    )?;
    let comfortable_deceleration_meters_per_second_squared = accel(
        "comfortableDeceleration",
        p.comfortable_deceleration_meters_per_second_squared,
    )?;
    let emergency_deceleration_meters_per_second_squared = accel(
        "emergencyDeceleration",
        p.emergency_deceleration_meters_per_second_squared,
    )?;
    if emergency_deceleration_meters_per_second_squared
        < comfortable_deceleration_meters_per_second_squared
    {
        return Err(IidmError::DecelerationOrder);
    }
    Ok(AdmittedIidmProfile {
        length_mm,
        desired_speed_mm_s,
        min_gap_mm,
        time_headway_seconds,
        max_acceleration_meters_per_second_squared,
        comfortable_deceleration_meters_per_second_squared,
        emergency_deceleration_meters_per_second_squared,
    })
}

fn admit_time_headway(value: f64) -> Result<f32, ScalarViolation> {
    if !value.is_finite() {
        return Err(ScalarViolation::NotFinite);
    }
    let quantized = value as f32;
    if !quantized.is_finite() || quantized <= 0.0 {
        return Err(ScalarViolation::NotGreaterThan {
            exclusive_minimum_bits: 0.0_f64.to_bits(),
        });
    }
    if quantized > MAX_TIME_HEADWAY_SECONDS {
        return Err(ScalarViolation::NotAtMost {
            inclusive_maximum_bits: f64::from(MAX_TIME_HEADWAY_SECONDS).to_bits(),
        });
    }
    Ok(quantized)
}

fn admit_accel(value: f64) -> Result<f32, ScalarViolation> {
    if !value.is_finite() {
        return Err(ScalarViolation::NotFinite);
    }
    let quantized = value as f32;
    if !quantized.is_finite()
        || quantized < MIN_ACCEL_METERS_PER_SECOND_SQUARED
        || quantized > MAX_ACCEL_METERS_PER_SECOND_SQUARED
    {
        return Err(ScalarViolation::OutsideClosedF32Range {
            min_bits: MIN_ACCEL_METERS_PER_SECOND_SQUARED.to_bits(),
            max_bits: MAX_ACCEL_METERS_PER_SECOND_SQUARED.to_bits(),
        });
    }
    Ok(quantized)
}
