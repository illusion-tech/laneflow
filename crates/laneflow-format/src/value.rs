//! 附录 A 的字段值域与对象内直接绑定预检。
//!
//! 本层只消费已经完成 registry 结构预检的对象借用。它检查不需要外部对象或全局语义重算
//! 即可判定的闭合值域、策略局部表行序与同对象直接绑定；跨表引用、Identity/NetworkRevision 重算、
//! diff 完备性和来源真实性不属于本层。

use core::str;

use laneflow_static_contract::{
    CANONICAL_ARTIFACT_FORMAT_VERSION, CONSTRAINT_CONTRACT_VERSION, EntityKind,
    FORMAT_HARD_MAX_FIELDS_PER_ROW, FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES, FieldEncoding, FieldTag,
    HEADING_MINUS_PI_F32_BITS, HEADING_PLUS_PI_F32_BITS, IDENTITY_REGISTRY_REVISION,
    MAX_ACCEL_METERS_PER_SECOND_SQUARED, MAX_CONFLICT_ZONE_REGION_RING_POINTS,
    MAX_LANE_EDGE_LENGTH_MM, MAX_MIN_GAP_MM, MAX_PARKING_LATERAL_OFFSET_ABS_MM, MAX_SPEED_MM_S,
    MAX_TIME_HEADWAY_SECONDS, MAX_VEHICLE_LENGTH_MM, MIN_ACCEL_METERS_PER_SECOND_SQUARED,
    MIN_LANE_EDGE_LENGTH_MM, MIN_PARKING_LATERAL_OFFSET_ABS_MM, MIN_SPEED_MM_S,
    MIN_VEHICLE_LENGTH_MM, NETWORK_REVISION_DERIVATION_VERSION,
    PARKING_ANCHOR_ENDPOINT_CLEARANCE_MM, PortableObjectKind, PortableTableSchema,
    SOURCE_MAP_FORMAT_VERSION, STATIC_EXECUTION_CONTRACT_VERSION, StationSpan,
};

use crate::{
    FormatError, FormatLimits, FormatStructure, LimitDimension, RegistryCheckedObjectView,
    RegistryCheckedTableView,
    object::RegistryCheckProof,
    wire::{checked_slice, read_u8, read_u16, read_u32, read_u64},
};

const ROW_HEADER_BYTES: u64 = 16;
const FIELD_HEADER_BYTES: u64 = 12;
const MAX_FIELDS_PER_ROW: usize = FORMAT_HARD_MAX_FIELDS_PER_ROW as usize;
const MAX_PROPERTY_STEPS: usize = 4;
const MAX_SAFE_INTEGER_U64: u64 = 9_007_199_254_740_991;
const MAX_COMPILER_BUILD_ID_BYTES: usize = 128;
const PORTABLE_COMPILE_OPTIONS_DIGEST_V1: [u8; 32] = [
    0x32, 0x26, 0x82, 0xf4, 0x55, 0xd0, 0x6b, 0x36, 0xe9, 0xe3, 0x71, 0x9f, 0x34, 0x1d, 0xb3, 0x8f,
    0x3e, 0xcd, 0xa6, 0x1d, 0x52, 0xc5, 0x3d, 0x9d, 0x6f, 0xe3, 0xdc, 0xa5, 0x40, 0xee, 0xf4, 0x45,
];

/// 已完成 registry 结构预检和附录 A 直接值域检查的对象借用。
///
/// 该能力值证明字段已按登记类型解码，并且对象种类专用的封闭枚举、版本、token、
/// 同行存在性矩阵、局部向量基数、局部数值关系和 LFCP v2 对象键直接绑定有效。它不证明跨行/跨表引用、
/// 通用行排序键、StableId/NetworkRevision 重算、LFSD 完备性、跨对象摘要绑定或真实性，因而
/// 不是 `validated` 或 `trusted` view。
#[derive(Clone, Copy, Debug)]
pub struct ValueCheckedObjectView<'a> {
    registry: RegistryCheckedObjectView<'a>,
}

/// 成功值域预检后可对同一不可变 backing 做 O(1) 重借用的 crate-private 证明。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueCheckProof {
    registry: RegistryCheckProof,
}

impl<'a> ValueCheckedObjectView<'a> {
    /// 重算 LFCA 修订并核对制品声明。只返回修订标识，不产生共享建网输入。
    ///
    /// # Errors
    /// 非 LFCA、声明缺失、修订不一致或重算失败时拒绝。
    pub fn checked_network_revision(
        self,
    ) -> Result<laneflow_static_contract::NetworkRevisionId, crate::CanonicalNetworkInputError>
    {
        if self.kind() != PortableObjectKind::CanonicalArtifact {
            return Err(table_binding_mismatch().into());
        }
        crate::canonical_network::check_canonical_network_input_binding(self)
            .map(|proof| proof.network_revision())
    }

    /// 提取可对同一 backing 做 O(1) 重借用的值域预检证明。
    pub(crate) const fn proof(self) -> ValueCheckProof {
        ValueCheckProof {
            registry: self.registry.proof(),
        }
    }

    /// 已与 magic、registry 和字段值域一致的对象种类。
    #[must_use]
    pub const fn kind(self) -> PortableObjectKind {
        self.registry.kind()
    }

    /// 完成结构和值域预检的 exact bytes。
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.registry.bytes()
    }

    /// 保留已证明的 registry 能力，供只需要结构信息的调用方使用。
    #[must_use]
    pub const fn registry_view(self) -> RegistryCheckedObjectView<'a> {
        self.registry
    }
}

impl ValueCheckProof {
    /// 长度与预检时一致时，对同一不可变 backing 重借出值域受检视图。
    pub(crate) fn reborrow(self, bytes: &[u8]) -> Option<ValueCheckedObjectView<'_>> {
        Some(ValueCheckedObjectView {
            registry: self.registry.reborrow(bytes)?,
        })
    }
}

impl<'a> RegistryCheckedObjectView<'a> {
    /// 在既有完整 registry 结构证明之上检查对象种类专用的直接值域。
    ///
    /// # Errors
    ///
    /// 对象种类专用的直接值域检查失败时返回相应 [`FormatError`]。
    pub fn check_value_domains(self) -> Result<ValueCheckedObjectView<'a>, FormatError> {
        validate_object_values(self, self.limits(), false)?;
        Ok(ValueCheckedObjectView { registry: self })
    }
}

/// 隔离编制时核对含借道声明的 LFCA。返回的值域视图不能用作共享建网输入。
///
/// # Errors
/// 格式、字段组合、数值或保护范围不成立时拒绝。
#[cfg(feature = "borrowed-turn-verification")]
pub fn inspect_borrowed_turns(
    bytes: &[u8],
    limits: FormatLimits,
) -> Result<ValueCheckedObjectView<'_>, FormatError> {
    let registry = crate::object::preflight_object_registry(
        bytes,
        PortableObjectKind::CanonicalArtifact,
        limits,
    )?;
    validate_object_values(registry, limits, true)?;
    Ok(ValueCheckedObjectView { registry })
}

/// 对完整对象执行 registry 结构预检与直接值域预检。
///
/// # Errors
///
/// registry 结构预检或直接值域预检失败时返回相应 [`FormatError`]。
pub fn preflight_object_values(
    bytes: &[u8],
    expected_kind: PortableObjectKind,
    limits: FormatLimits,
) -> Result<ValueCheckedObjectView<'_>, FormatError> {
    crate::object::preflight_object_registry(bytes, expected_kind, limits)?.check_value_domains()
}

#[derive(Clone, Copy)]
struct FieldRef<'a> {
    tag: u16,
    value_offset: u64,
    value: &'a [u8],
}

impl FieldRef<'_> {
    fn u8(self) -> Result<u8, FormatError> {
        read_u8(self.value, 0, FormatStructure::FieldValue)
    }

    fn u16(self) -> Result<u16, FormatError> {
        read_u16(self.value, 0, FormatStructure::FieldValue)
    }

    fn u32(self) -> Result<u32, FormatError> {
        read_u32(self.value, 0, FormatStructure::FieldValue)
    }

    fn u64(self) -> Result<u64, FormatError> {
        read_u64(self.value, 0, FormatStructure::FieldValue)
    }

    fn f32(self) -> Result<f32, FormatError> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn i32(self) -> Result<i32, FormatError> {
        Ok(self.u32()? as i32)
    }
}

#[derive(Clone, Copy)]
struct RowRef<'a> {
    fields: [Option<FieldRef<'a>>; MAX_FIELDS_PER_ROW],
    field_count: usize,
}

impl<'a> RowRef<'a> {
    fn field(self, tag: u16) -> Option<FieldRef<'a>> {
        self.fields[..self.field_count]
            .iter()
            .flatten()
            .copied()
            .find(|field| field.tag == tag)
    }

    fn required(self, tag: u16) -> Result<FieldRef<'a>, FormatError> {
        self.field(tag).ok_or(FormatError::BindingMismatch {
            structure: FormatStructure::RowFields,
        })
    }

    fn has(self, tag: u16) -> bool {
        self.field(tag).is_some()
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct PropertyStep {
    kind: u8,
    container: u16,
    member: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SemanticDiffBaseKind {
    Genesis,
    Artifact,
}

#[derive(Default)]
struct DirectBindings {
    isolated_turns: bool,
    lfsm_locations: u32,
    lfca_spatial_present: Option<u8>,
    lfca_direction_profile: Option<u8>,
    lfca_has_canonical_frame: bool,
    lfca_has_lane_edge_geometry: bool,
    lfca_has_facility_band_geometry: bool,
    lfca_has_conflict_zone_region: bool,
    minimums: Option<laneflow_static_contract::VehicleMinimums>,
    lfca_has_diverging_branch: bool,
    lfca_has_tool_passage: bool,
    lfsd_base_kind: Option<SemanticDiffBaseKind>,
    lfcp_artifact_digest: Option<[u8; 32]>,
    lfcp_source_map_digest: Option<[u8; 32]>,
}

fn validate_object_values(
    view: RegistryCheckedObjectView<'_>,
    limits: FormatLimits,
    isolated_turns: bool,
) -> Result<(), FormatError> {
    let object_schema = view.schema();
    let mut bindings = DirectBindings {
        isolated_turns,
        ..Default::default()
    };
    for (section_index, section_schema) in object_schema.sections.iter().enumerate() {
        let ordinal =
            u32::try_from(section_index).map_err(|_| FormatError::ArithmeticOverflow {
                structure: FormatStructure::SectionDirectory,
            })?;
        let section = view.section(ordinal).ok_or(FormatError::BindingMismatch {
            structure: FormatStructure::Section,
        })?;
        for (table_index, table_schema) in section_schema.tables.iter().enumerate() {
            let table = section
                .table(
                    u32::try_from(table_index).map_err(|_| FormatError::ArithmeticOverflow {
                        structure: FormatStructure::Section,
                    })?,
                )
                .ok_or(FormatError::BindingMismatch {
                    structure: FormatStructure::Table,
                })?;
            validate_table_values(
                view.kind(),
                section_schema.kind,
                table_schema,
                table,
                limits,
                &mut bindings,
            )?;
        }
    }
    validate_object_bindings(view.kind(), &bindings)?;
    if view.kind() == PortableObjectKind::ParticipantProfileSet {
        crate::profile_set::validate_profile_set_id(view)?;
    }
    if view.kind() == PortableObjectKind::CanonicalArtifact {
        let entities = view.section(2).ok_or_else(table_binding_mismatch)?;
        validate_passage_ranges(
            entities.table(6).ok_or_else(table_binding_mismatch)?,
            entities.table(21).ok_or_else(table_binding_mismatch)?,
            bindings.minimums.ok_or_else(table_binding_mismatch)?,
        )?;
    }
    Ok(())
}

// 参与者流按其自身的稳定标识排序，机动路径引用可能完全乱序。固定 8 KiB 游标
// 覆盖整张路径表，独立读取和发射后读回沿用同一检查，均不需要堆或静态路网。
fn validate_passage_ranges(
    paths: RegistryCheckedTableView<'_>,
    streams: RegistryCheckedTableView<'_>,
    minimums: laneflow_static_contract::VehicleMinimums,
) -> Result<(), FormatError> {
    if streams.row_count() == 0 {
        return Ok(());
    }
    const SAMPLES: usize = 512;
    let stride = paths.row_count().div_ceil(SAMPLES as u32).max(1);
    let mut positions = [crate::object::RowPosition::default(); SAMPLES];
    let mut rows = paths.rows();
    for slot in positions
        .iter_mut()
        .take(paths.row_count().div_ceil(stride) as usize)
    {
        *slot = rows.position_in_table();
        rows.nth((stride - 1) as usize);
    }
    for stream in streams.rows() {
        let (stream, _) = parse_row(stream.bytes(), 0)?;
        let ordinal = stream.required(4)?.u32()?;
        if ordinal >= paths.row_count() {
            return Err(row_binding_mismatch());
        }
        let block = ordinal / stride;
        let path = paths
            .rows_from(positions[block as usize], block * stride)
            .and_then(|mut rows| rows.nth((ordinal % stride) as usize))
            .ok_or_else(row_binding_mismatch)?;
        let (path, _) = parse_row(path.bytes(), 0)?;
        if path.required(1)?.u32()? != ordinal {
            return Err(row_binding_mismatch());
        }
        let upper = read_design(path, 7)?;
        visit_record_rows(stream.required(5)?, |passage| {
            check_passage_range(passage, ordinal, minimums, upper)
        })?;
    }
    Ok(())
}

fn check_passage_range(
    passage: RowRef<'_>,
    path: u32,
    min: laneflow_static_contract::VehicleMinimums,
    upper: laneflow_static_contract::DesignVehicle,
) -> Result<(), FormatError> {
    use laneflow_static_contract::{PassageCoverage, PassageOrigin};
    let coverage = PassageCoverage {
        width_mm: passage.required(8)?.u32()?,
        front_mm: [passage.required(9)?.u32()?, passage.required(10)?.u32()?],
        rear_mm: [passage.required(11)?.u32()?, passage.required(12)?.u32()?],
        origin: match require_u8_range(passage.required(13)?, 1, 2)? {
            1 => PassageOrigin::Author,
            _ => PassageOrigin::Tool,
        },
    };
    let zone = passage.required(1)?.u32()?;
    coverage
        .covers(min, upper)
        .map_err(|violation| FormatError::InsufficientPassageCoverage {
            path,
            zone,
            violation,
        })
}

fn validate_table_values(
    object_kind: PortableObjectKind,
    section_kind: u16,
    table_schema: &PortableTableSchema,
    table: RegistryCheckedTableView<'_>,
    limits: FormatLimits,
    bindings: &mut DirectBindings,
) -> Result<(), FormatError> {
    let row_count = table.row_count();
    record_table_bindings(
        object_kind,
        section_kind,
        table_schema.kind,
        row_count,
        bindings,
    )?;
    // rows() 跨物理 chunk 延续同一逻辑表，不在 chunk 边界重置成员键。
    let mut previous_policy_member: Option<(u32, &[u8])> = None;
    let mut previous_policy_change = None;
    let mut previous_diverging_branch: Option<RowRef<'_>> = None;
    let mut previous_vehicle = None;
    for (row_index, checked_row) in table.rows().enumerate() {
        let row_bytes = checked_row.bytes();
        let (row, end) = parse_row(row_bytes, 0)?;
        match object_kind {
            PortableObjectKind::CanonicalArtifact => {
                if section_kind == 3
                    && table_schema.kind == 24
                    && u64::from(row.required(1)?.u32()?) != row_index as u64
                {
                    return Err(row_binding_mismatch());
                }
                if section_kind == 4 && (2..=5).contains(&table_schema.kind) {
                    let key = (row.required(1)?.u32()?, row.required(2)?.value);
                    if previous_policy_member.is_some_and(|previous| previous >= key) {
                        return Err(row_binding_mismatch());
                    }
                    previous_policy_member = Some(key);
                }
                if section_kind == 4 && table_schema.kind == 6 {
                    if let Some(previous) = previous_diverging_branch
                        && compare_diverging_branches(previous, row)?.is_ge()
                    {
                        return Err(row_binding_mismatch());
                    }
                    previous_diverging_branch = Some(row);
                }
                validate_lfca_row(
                    section_kind,
                    table_schema.kind,
                    row,
                    limits.max_identity_ascii_bytes(),
                    bindings,
                )?;
            }
            PortableObjectKind::SourceMap => {
                validate_lfsm_row(
                    section_kind,
                    table_schema.kind,
                    row,
                    limits.max_identity_ascii_bytes(),
                )?;
                if section_kind == 3
                    && table_schema.kind == 1
                    && let Some(indices) = row.field(6)
                    && ordinals(indices)?.any(|index| index >= bindings.lfsm_locations)
                {
                    return Err(row_binding_mismatch());
                }
            }
            PortableObjectKind::SemanticDiff => {
                validate_lfsd_row(section_kind, table_schema.kind, row, bindings)?;
                if section_kind == 7 {
                    let key = (
                        row.required(1)?.u8()?,
                        row.required(2)?.value,
                        row.required(3)?.u8()?,
                        row.required(4)?.value,
                    );
                    if previous_policy_change.is_some_and(|previous| previous >= key) {
                        return Err(row_binding_mismatch());
                    }
                    previous_policy_change = Some(key);
                }
            }
            PortableObjectKind::CanonicalPublicationDescriptor => {
                validate_lfcp_row(section_kind, row, bindings)?;
            }
            PortableObjectKind::ParticipantProfileSet => {
                if section_kind == 1 {
                    require_exact_u16(
                        row.required(1)?,
                        laneflow_static_contract::IDENTITY_ENCODING_VERSION,
                    )?;
                    require_exact_u16(row.required(2)?, IDENTITY_REGISTRY_REVISION)?;
                } else {
                    let namespace = row.required(1)?;
                    let key = row.required(12)?;
                    for field in [namespace, key] {
                        validate_identity_ascii_token(field, limits.max_identity_ascii_bytes())?;
                    }
                    let id = row.required(2)?.value;
                    if previous_vehicle.is_some_and(|last| last >= id)
                        || id != crate::profile_set::vehicle_id(namespace.value, key.value)
                    {
                        return Err(row_binding_mismatch());
                    }
                    previous_vehicle = Some(id);
                    validate_vehicle_profile(row, row_index as u32)?;
                }
            }
        }
        if end != row_bytes.len() as u64 {
            return Err(FormatError::LengthMismatch {
                structure: FormatStructure::Row,
                declared: end,
                actual: row_bytes.len() as u64,
            });
        }
    }
    if object_kind == PortableObjectKind::SemanticDiff && section_kind == 7 {
        // 三种操作分别有序。用常量个顺序游标核对跨操作的 K，避免全表 HashSet 或平方扫描。
        for (left, right) in [(0, 1), (0, 2), (1, 2)] {
            let operation = |row: &crate::RegistryCheckedRowView<'_>| {
                row.field_by_tag(1).unwrap().value_bytes()[0]
            };
            let mut a = table.rows().filter(|r| operation(r) == left).peekable();
            let mut b = table.rows().filter(|r| operation(r) == right).peekable();
            while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
                match policy_change_key(*x).cmp(&policy_change_key(*y)) {
                    core::cmp::Ordering::Equal => return Err(row_binding_mismatch()),
                    core::cmp::Ordering::Less => {
                        a.next();
                    }
                    core::cmp::Ordering::Greater => {
                        b.next();
                    }
                }
            }
        }
    }
    Ok(())
}

/// 按共用边、后车分支、前车分支的序号序列比较两行。
fn compare_diverging_branches(
    left: RowRef<'_>,
    right: RowRef<'_>,
) -> Result<core::cmp::Ordering, FormatError> {
    let mut order = left.required(1)?.u32()?.cmp(&right.required(1)?.u32()?);
    for tag in [2, 3] {
        if order.is_ne() {
            return Ok(order);
        }
        order = ordinals(left.required(tag)?)?.cmp(ordinals(right.required(tag)?)?);
    }
    Ok(order)
}

/// 序号向量的各元素；结构预检已核对元素个数与字节长度。
fn ordinals(value: FieldRef<'_>) -> Result<impl Iterator<Item = u32>, FormatError> {
    let count = vector_count(value, FormatStructure::OrdinalVector)?;
    let items = value.value.get(4..).unwrap_or(&[]);
    Ok(items
        .as_chunks::<4>()
        .0
        .iter()
        .take(count as usize)
        .map(|item| u32::from_le_bytes(*item)))
}

/// 两条分支非空且首边不同；让开位置大于 0，投影提前量不大于让开位置。
fn validate_diverging_branch(row: RowRef<'_>) -> Result<(), FormatError> {
    for tag in [2, 3] {
        require_vector_count(row.required(tag)?, FormatStructure::OrdinalVector, 1)?;
    }
    let (follower, leader) = (row.required(2)?, row.required(3)?);
    if ordinals(follower)?.next() == ordinals(leader)?.next() {
        return Err(row_binding_mismatch());
    }
    let clearance = row.required(4)?;
    require_u32_greater(clearance, 0)?;
    let advance = row.required(5)?;
    if advance.u32()? > clearance.u32()? {
        return Err(noncanonical(advance));
    }
    Ok(())
}

fn policy_change_key(row: crate::RegistryCheckedRowView<'_>) -> (&[u8], u8, &[u8]) {
    (
        row.field_by_tag(2).unwrap().value_bytes(),
        row.field_by_tag(3).unwrap().value_bytes()[0],
        row.field_by_tag(4).unwrap().value_bytes(),
    )
}

fn record_table_bindings(
    object_kind: PortableObjectKind,
    section_kind: u16,
    table_kind: u16,
    row_count: u32,
    bindings: &mut DirectBindings,
) -> Result<(), FormatError> {
    match (object_kind, section_kind, table_kind) {
        (PortableObjectKind::SourceMap, 2, 3) => bindings.lfsm_locations = row_count,
        (PortableObjectKind::CanonicalArtifact, 4, 6) => {
            bindings.lfca_has_diverging_branch = row_count != 0;
        }
        (PortableObjectKind::CanonicalArtifact, 3, 22) => {
            bindings.lfca_has_canonical_frame = row_count != 0;
        }
        (PortableObjectKind::CanonicalArtifact, 5, 2) => {
            bindings.lfca_has_lane_edge_geometry = row_count != 0;
        }
        (PortableObjectKind::CanonicalArtifact, 5, 3) => {
            bindings.lfca_has_facility_band_geometry = row_count != 0;
        }
        (PortableObjectKind::CanonicalArtifact, 5, 4) => {
            bindings.lfca_has_conflict_zone_region = row_count != 0;
        }
        (PortableObjectKind::SemanticDiff, 5, 1)
            if bindings.lfsd_base_kind == Some(SemanticDiffBaseKind::Genesis) && row_count != 0 =>
        {
            return Err(table_binding_mismatch());
        }
        (PortableObjectKind::SemanticDiff, 6, 1) => {
            let base_kind = bindings.lfsd_base_kind.ok_or_else(table_binding_mismatch)?;
            if base_kind == SemanticDiffBaseKind::Genesis && row_count != 1 {
                return Err(table_binding_mismatch());
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_object_bindings(
    object_kind: PortableObjectKind,
    bindings: &DirectBindings,
) -> Result<(), FormatError> {
    if object_kind != PortableObjectKind::CanonicalArtifact {
        return Ok(());
    }
    let spatial_present = bindings
        .lfca_spatial_present
        .ok_or_else(table_binding_mismatch)?;
    let direction_profile = bindings
        .lfca_direction_profile
        .ok_or_else(table_binding_mismatch)?;
    let derived_spatial_present = direction_profile != 0
        || bindings.lfca_has_canonical_frame
        || bindings.lfca_has_lane_edge_geometry
        || bindings.lfca_has_facility_band_geometry
        || bindings.lfca_has_conflict_zone_region;
    if (spatial_present != 0) != derived_spatial_present {
        return Err(table_binding_mismatch());
    }
    // 没有车道几何或车型时，没有分流邻接关系。
    if (bindings.lfca_has_diverging_branch || bindings.lfca_has_tool_passage)
        && !bindings.lfca_has_lane_edge_geometry
    {
        return Err(table_binding_mismatch());
    }
    Ok(())
}

fn parse_row(bytes: &[u8], row_offset: u64) -> Result<(RowRef<'_>, u64), FormatError> {
    let row_byte_length = read_u64(bytes, row_offset, FormatStructure::Row)?;
    let row_end =
        row_offset
            .checked_add(row_byte_length)
            .ok_or(FormatError::ArithmeticOverflow {
                structure: FormatStructure::Row,
            })?;
    let field_count_u32 = read_u32(bytes, row_offset + 8, FormatStructure::Row)?;
    let field_count =
        usize::try_from(field_count_u32).map_err(|_| FormatError::ArithmeticOverflow {
            structure: FormatStructure::RowFields,
        })?;
    if field_count > MAX_FIELDS_PER_ROW {
        return Err(FormatError::LengthMismatch {
            structure: FormatStructure::RowFields,
            declared: u64::from(field_count_u32),
            actual: MAX_FIELDS_PER_ROW as u64,
        });
    }
    let mut fields = [None; MAX_FIELDS_PER_ROW];
    let mut cursor = row_offset + ROW_HEADER_BYTES;
    for slot in &mut fields[..field_count] {
        let tag = read_u16(bytes, cursor, FormatStructure::Field)?;
        let value_byte_length = read_u64(bytes, cursor + 4, FormatStructure::Field)?;
        let value_offset =
            cursor
                .checked_add(FIELD_HEADER_BYTES)
                .ok_or(FormatError::ArithmeticOverflow {
                    structure: FormatStructure::Field,
                })?;
        let value = checked_slice(
            bytes,
            value_offset,
            value_byte_length,
            FormatStructure::FieldValue,
        )?;
        *slot = Some(FieldRef {
            tag,
            value_offset,
            value,
        });
        cursor =
            value_offset
                .checked_add(value_byte_length)
                .ok_or(FormatError::ArithmeticOverflow {
                    structure: FormatStructure::Field,
                })?;
    }
    if cursor != row_end {
        return Err(FormatError::LengthMismatch {
            structure: FormatStructure::RowFields,
            declared: row_byte_length.saturating_sub(ROW_HEADER_BYTES),
            actual: cursor.saturating_sub(row_offset + ROW_HEADER_BYTES),
        });
    }
    Ok((
        RowRef {
            fields,
            field_count,
        },
        row_end,
    ))
}

fn visit_record_rows<'a>(
    field: FieldRef<'a>,
    mut visitor: impl FnMut(RowRef<'a>) -> Result<(), FormatError>,
) -> Result<u32, FormatError> {
    let count = read_u32(field.value, 0, FormatStructure::RecordVector)?;
    let mut cursor = 4;
    for _ in 0..count {
        let (row, end) = parse_row(field.value, cursor)?;
        visitor(row)?;
        cursor = end;
    }
    if cursor != field.value.len() as u64 {
        return Err(FormatError::LengthMismatch {
            structure: FormatStructure::RecordVector,
            declared: field.value.len() as u64,
            actual: cursor,
        });
    }
    Ok(count)
}

fn validate_lfca_row(
    section: u16,
    table: u16,
    row: RowRef<'_>,
    max_identity_ascii_bytes: u64,
    bindings: &mut DirectBindings,
) -> Result<(), FormatError> {
    if section == 3 {
        validate_lfca_entity_vector_cardinalities(table, row)?;
    }
    match (section, table) {
        (1, 1) => {
            require_exact_u16(row.required(1)?, CANONICAL_ARTIFACT_FORMAT_VERSION)?;
            require_exact_u16(row.required(2)?, 1)?;
            require_exact_u16(row.required(3)?, IDENTITY_REGISTRY_REVISION)?;
            require_exact_u16(row.required(4)?, NETWORK_REVISION_DERIVATION_VERSION)?;
            require_exact_u16(row.required(5)?, CONSTRAINT_CONTRACT_VERSION)?;
            require_exact_u16(row.required(6)?, STATIC_EXECUTION_CONTRACT_VERSION)?;
            bindings.minimums = Some(validate_vehicle_minimums(row, 7)?);
        }
        (2, 1) => {
            let entity = require_entity_kind(row.required(1)?)?;
            validate_identity_fields(entity, row.required(4)?, max_identity_ascii_bytes)?;
        }
        (3, 1) => {
            visit_record_rows(row.required(4)?, |nested| {
                require_u8_range(nested.required(1)?, 0, 1).map(|_| ())
            })?;
        }
        (3, 2) => validate_kind_id(row.required(4)?, true)?,
        (3, 4) => {
            require_u32_inclusive(
                row.required(3)?,
                MIN_LANE_EDGE_LENGTH_MM,
                MAX_LANE_EDGE_LENGTH_MM,
            )?;
            require_u32_inclusive(row.required(4)?, MIN_SPEED_MM_S, MAX_SPEED_MM_S)?;
            validate_design(row, 6, bindings)?;
        }
        (3, 6) => {
            if let Some(direction) = row.field(7) {
                require_u8_range(direction, 0, 3)?;
            }
        }
        (3, 7) => {
            validate_design(row, 7, bindings)?;
            let mark = row.required(11)?;
            // 两条路径共用完整解码。隔离值域检查不能产生生产建网能力。
            if laneflow_static_contract::BorrowedSteering::decode(
                mark.u8()?,
                row.field(12)
                    .map(FieldRef::u64)
                    .transpose()?
                    .map(f64::from_bits),
                row.field(13)
                    .map(FieldRef::u64)
                    .transpose()?
                    .map(f64::from_bits),
                row.field(14).map(FieldRef::u32).transpose()?,
                row.field(15).map(FieldRef::u8).transpose()?,
            )
            .map_err(|error| {
                use laneflow_static_contract::BorrowedSteeringError as Error;
                let id = match error {
                    Error::Presence => return row_binding_mismatch(),
                    Error::Borrowed => 11,
                    Error::Radius => 12,
                    Error::CurvatureRate => 13,
                    Error::Speed => 14,
                    Error::Straight => 15,
                };
                row.field(id)
                    .map_or_else(row_binding_mismatch, noncanonical)
            })?
            .is_some()
                && !bindings.isolated_turns
            {
                return Err(noncanonical(mark));
            }
        }
        (3, 8) => {
            let control = require_u8_range(row.required(6)?, 0, 1)?;
            if row.has(7) != (control == 1) {
                return Err(row_binding_mismatch());
            }
        }
        (3, 9) => require_u32_greater(row.required(6)?, 0)?,
        (3, 12) => {
            let offset = row.required(3)?.u64()?;
            let cycle = row.required(4)?.u64()?;
            if offset > MAX_SAFE_INTEGER_U64
                || cycle == 0
                || cycle > MAX_SAFE_INTEGER_U64
                || offset >= cycle
            {
                return Err(noncanonical(row.required(3)?));
            }
        }
        (3, 13) => {
            let duration = row.required(4)?;
            if duration.u64()? == 0 || duration.u64()? > MAX_SAFE_INTEGER_U64 {
                return Err(noncanonical(duration));
            }
            visit_record_rows(row.required(5)?, |nested| {
                require_u8_range(nested.required(2)?, 0, 2).map(|_| ())
            })?;
        }
        (3, 14) => validate_parking_facility(row)?,
        (3, 15) => validate_parking_space(row)?,
        (3, 17) => validate_kind_id(row.required(4)?, false)?,
        (3, 19) => {
            require_u8_range(row.required(3)?, 0, 3)?;
            require_u8_range(row.required(5)?, 0, 1)?;
            if let Some(regulation) = row.field(7) {
                let count = visit_record_rows(regulation, |nested| {
                    require_scalar_count(nested.required(1)?, 1, 128)?;
                    require_scalar_count(nested.required(2)?, 1, 128)?;
                    if let Some(source) = nested.field(3) {
                        require_scalar_count(source, 1, 128)?;
                    }
                    Ok(())
                })?;
                if count != 1 {
                    return Err(row_binding_mismatch());
                }
            }
        }
        (3, 23) => validate_participant_stream(row, bindings)?,
        (3, 24) => {
            require_scalar_count(row.required(3)?, 1, 128)?;
            require_scalar_count(row.required(4)?, 1, 128)?;
            if let Some(source) = row.field(5) {
                require_scalar_count(source, 1, 128)?;
            }
        }
        (4, 6) => validate_diverging_branch(row)?,
        (4, 2..=5) => validate_policy_member(table, row)?,
        (5, 1) => {
            let present = require_u8_range(row.required(1)?, 0, 1)?;
            let profile = require_u8_range(row.required(2)?, 0, 3)?;
            if present == 0 && profile != 0 {
                return Err(row_binding_mismatch());
            }
            bindings.lfca_spatial_present = Some(present);
            bindings.lfca_direction_profile = Some(profile);
        }
        (5, 2) => {
            require_f32_greater(row.required(3)?, 0.1)?;
            validate_geometry_rows(row.required(4)?, Some(row.required(5)?))?;
            validate_direction_profile_applies(row.required(6)?, bindings)?;
        }
        (5, 3) => {
            validate_geometry_rows(row.required(3)?, None)?;
            validate_direction_profile_applies(row.required(4)?, bindings)?;
        }
        (5, 4) => validate_conflict_zone_region(row)?,
        (6, 1) => {
            require_exact_u16(row.required(1)?, STATIC_EXECUTION_CONTRACT_VERSION)?;
            require_exact_u16(row.required(2)?, CONSTRAINT_CONTRACT_VERSION)?;
        }
        (9, table) => validate_station_mapping_row(table, row)?,
        (7, 1) => {
            validate_compiler_build_id(row.required(1)?)?;
            require_exact_u16(row.required(2)?, 1)?;
            require_exact_u16(row.required(5)?, 2)?;
            let accuracy_profile = require_u8_range(row.required(6)?, 0, 3)?;
            let direction_profile = bindings
                .lfca_direction_profile
                .ok_or_else(row_binding_mismatch)?;
            if (accuracy_profile == 0) != (direction_profile == 0) {
                return Err(row_binding_mismatch());
            }
            if row.required(4)?.value != PORTABLE_COMPILE_OPTIONS_DIGEST_V1 {
                return Err(row_binding_mismatch());
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_station_mapping_row(table: u16, row: RowRef<'_>) -> Result<(), FormatError> {
    match table {
        1 => {
            let length = row.required(3)?;
            require_u64_greater(length, 0)?;
            if !station_domain_fits(row.required(2)?.u64()?, length.u64()?) {
                return Err(noncanonical(length));
            }
            require_u32_inclusive(row.required(4)?, 0, StationSpan::MAX_SOURCE_ERROR_MM)?;
            require_u32_inclusive(row.required(6)?, 2, u32::MAX)?;
        }
        2 => {
            require_u32_inclusive(row.required(2)?, 0, StationSpan::MAX_SOURCE_ERROR_MM)?;
        }
        3 => {
            require_u8_range(row.required(2)?, 1, 2)?;
            require_u32_inclusive(row.required(4)?, 1, 65_536)?;
        }
        4 => {
            require_u32_inclusive(row.required(4)?, 1, 4_096)?;
        }
        5 => {
            require_u64_greater(row.required(2)?, 0)?;
            require_u32_inclusive(row.required(3)?, 0, StationSpan::MAX_CANONICAL_ERROR_MM)?;
            require_u32_inclusive(row.required(4)?, 0, StationSpan::MAX_SOURCE_ERROR_MM)?;
            require_u32_inclusive(row.required(5)?, 1, u32::MAX)?;
        }
        6 => {
            let left_start = row.required(4)?.i32()?;
            let right_start = row.required(5)?.i32()?;
            let left_end = row.required(6)?.i32()?;
            let right_end = row.required(7)?.i32()?;
            if !valid_width([left_start, right_start, left_end, right_end]) {
                return Err(row_binding_mismatch());
            }
            require_u32_inclusive(row.required(8)?, 0, StationSpan::MAX_SOURCE_ERROR_MM)?;
        }
        7 => {
            let owner = row.required(1)?;
            if !matches!(owner.u16()?, 1 | 2) {
                return Err(noncanonical(owner));
            }
            require_u8_range(row.required(4)?, 1, 2)?;
            validate_identity_ascii_token(row.required(5)?, 53)?;
            if row.required(6)?.u32()? >= row.required(7)?.u32()? {
                return Err(row_binding_mismatch());
            }
        }
        8 => {
            let d = [
                row.required(2)?.i32()?,
                row.required(3)?.i32()?,
                row.required(4)?.i32()?,
                row.required(5)?.i32()?,
            ];
            if !valid_width(d) {
                return Err(row_binding_mismatch());
            }
            require_u32_inclusive(row.required(6)?, 0, StationSpan::MAX_SOURCE_ERROR_MM)?;
            require_u8_range(row.required(7)?, 0, 1)?;
        }
        9 => {
            if row.required(3)?.u32()? >= row.required(4)?.u32()? {
                return Err(row_binding_mismatch());
            }
            for (tag, n) in [(5, 9), (6, 9), (7, 5)] {
                let v = row.required(tag)?;
                if !surface_values(v.value, n) {
                    return Err(noncanonical(v));
                }
            }
        }
        10 => {
            require_u8_range(row.required(2)?, 1, 3)?;
            require_u8_range(row.required(3)?, 1, 2)?;
        }
        11 => {
            let shape = require_u8_range(row.required(2)?, 1, 2)?;
            let v = row.required(3)?;
            if !obstacle_parameters(shape, v.value) {
                return Err(noncanonical(v));
            }
        }
        12 => {
            if !matches!(row.required(1)?.u16()?, 1 | 2)
                || (row.required(4)?.u32()? == 0 && row.required(5)?.u32()? == 0)
            {
                return Err(row_binding_mismatch());
            }
        }
        13 => {
            validate_identity_ascii_token(row.required(2)?, 53)?;
            if row.required(3)?.u32()? >= row.required(4)?.u32()? {
                return Err(row_binding_mismatch());
            }
        }
        _ => unreachable!("registry checked station table"),
    }
    Ok(())
}

fn valid_width([ls, rs, le, re]: [i32; 4]) -> bool {
    ls >= rs && le >= re && (ls > rs || le > re)
}
fn station_domain_fits(origin_mm: u64, length_mm: u64) -> bool {
    origin_mm
        .checked_add(length_mm)
        .is_some_and(|end| end <= StationSpan::MAX_DISTANCE_MM)
}
fn surface_values(bytes: &[u8], count: usize) -> bool {
    bytes.len() == count * 4
        && bytes.as_chunks::<4>().0.iter().enumerate().all(|(i, b)| {
            let v = f32::from_le_bytes(*b);
            v.is_finite()
                && v.to_bits() != (-0_f32).to_bits()
                && if count == 5 {
                    v >= 0.
                } else {
                    i >= 3
                        || (laneflow_static_contract::CANONICAL_POINT_COMPONENT_MIN_METERS
                            ..=laneflow_static_contract::CANONICAL_POINT_COMPONENT_MAX_METERS)
                            .contains(&v)
                }
        })
}
fn obstacle_parameters(shape: u8, b: &[u8]) -> bool {
    let i = |n: usize| i32::from_le_bytes(b[n..n + 4].try_into().expect("checked parameter size"));
    match shape {
        1 => b.len() == 25 && matches!(b[0], 1 | 2) && i(5) != 0 && i(9) != 0 && i(13) < i(17),
        2 => {
            b.len() == 36
                && [0, 16]
                    .into_iter()
                    .all(|j| i(j) >= i(j + 4) && i(j + 8) < i(j + 12))
        }
        _ => false,
    }
}

fn validate_policy_member(table: u16, row: RowRef<'_>) -> Result<(), FormatError> {
    // 局部 key 使用编制 key 的硬上限，不属于调用方缩小的 Identity 字段预算。
    validate_identity_ascii_token(row.required(2)?, FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES)?;
    validate_policy_fields(table, row, false)
}

fn validate_policy_fields(table: u16, row: RowRef<'_>, stable: bool) -> Result<(), FormatError> {
    match table {
        2 | 3 => {
            // locator / parameterVersion 必须非空；UTF-8 和字节预算由结构预检收费。
            let value = row.required(3)?;
            if value.value.is_empty() {
                return Err(noncanonical(value));
            }
        }
        4 | 5 => {
            if let Some(classes) = row.field(4)
                && policy_reference_count(classes, stable)? == 0
            {
                return Err(noncanonical(classes));
            }
            let evidence_tag = if table == 4 {
                let yield_count = policy_reference_count(row.required(6)?, stable)?;
                if row.has(7) != (yield_count != 0) {
                    return Err(row_binding_mismatch());
                }
                if let Some(gap) = row.field(7) {
                    validate_identity_ascii_token(gap, FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES)?;
                }
                8
            } else {
                // 两组相位当且仅当按相位解释（代码 6）时出现，且各自非空。
                let phased = require_u8_range(row.required(5)?, 0, 6)? == 6;
                require_u8_range(row.required(6)?, 0, 2)?;
                for tag in [8, 9] {
                    match row.field(tag) {
                        Some(phases) if phased => {
                            if policy_reference_count(phases, stable)? == 0 {
                                return Err(noncanonical(phases));
                            }
                        }
                        None if !phased => {}
                        _ => return Err(row_binding_mismatch()),
                    }
                }
                7
            };
            let mut previous: Option<&[u8]> = None;
            visit_record_rows(row.required(evidence_tag)?, |evidence| {
                let key = evidence.required(1)?;
                validate_identity_ascii_token(key, FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES)?;
                if previous.is_some_and(|value| value >= key.value) {
                    return Err(noncanonical(key));
                }
                previous = Some(key.value);
                Ok(())
            })?;
        }
        _ => return Err(row_binding_mismatch()),
    }
    Ok(())
}

fn policy_reference_count(field: FieldRef<'_>, stable: bool) -> Result<u32, FormatError> {
    // 稳定引用的排序和去重需要对应实体表，不能把 ordinal 的整数大小冒充 StableId 顺序。
    // 本层只检查向量基数与 gap 的同行存在性；引用全集由 compiler / 共享静态路网闭合。
    let count = field.u32()?;
    if field.value.len() as u64 != 4 + u64::from(count) * if stable { 18 } else { 4 } {
        return Err(noncanonical(field));
    }
    Ok(count)
}

fn validate_lfca_entity_vector_cardinalities(
    table: u16,
    row: RowRef<'_>,
) -> Result<(), FormatError> {
    match table {
        1 => {
            require_vector_count(row.required(4)?, FormatStructure::RecordVector, 1)?;
        }
        2 => {
            require_vector_count(row.required(5)?, FormatStructure::OrdinalVector, 1)?;
        }
        3 => {
            require_vector_count(row.required(4)?, FormatStructure::OrdinalVector, 1)?;
        }
        5 => {
            require_vector_count(row.required(3)?, FormatStructure::OrdinalVector, 1)?;
        }
        6 => {
            require_vector_count(row.required(6)?, FormatStructure::OrdinalVector, 1)?;
        }
        7 => {
            require_vector_count(row.required(4)?, FormatStructure::OrdinalVector, 2)?;
        }
        10 | 11 | 16 => {
            require_vector_count(row.required(4)?, FormatStructure::OrdinalVector, 1)?;
        }
        12 => {
            require_vector_count(row.required(5)?, FormatStructure::OrdinalVector, 1)?;
            require_vector_count(row.required(6)?, FormatStructure::OrdinalVector, 1)?;
        }
        13 => {
            require_vector_count(row.required(5)?, FormatStructure::RecordVector, 1)?;
        }
        23 => {
            require_vector_count(row.required(5)?, FormatStructure::RecordVector, 1)?;
        }
        19 => {
            require_vector_count(row.required(6)?, FormatStructure::OrdinalVector, 1)?;
        }
        _ => {}
    }
    Ok(())
}

fn require_vector_count(
    field: FieldRef<'_>,
    structure: FormatStructure,
    minimum: u32,
) -> Result<u32, FormatError> {
    let count = vector_count(field, structure)?;
    if count < minimum {
        return Err(row_binding_mismatch());
    }
    Ok(count)
}

fn vector_count(field: FieldRef<'_>, structure: FormatStructure) -> Result<u32, FormatError> {
    read_u32(field.value, 0, structure)
}

fn validate_identity_fields(
    entity: EntityKind,
    field: FieldRef<'_>,
    max_identity_ascii_bytes: u64,
) -> Result<(), FormatError> {
    let required_tags = entity.required_tags();
    let mut index = 0_usize;
    visit_record_rows(field, |row| {
        let actual = validate_identity_field(row, max_identity_ascii_bytes)?;
        if required_tags.get(index) != Some(&actual) {
            return Err(row_binding_mismatch());
        }
        index += 1;
        Ok(())
    })?;
    if index != required_tags.len() {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn validate_identity_field(
    row: RowRef<'_>,
    max_identity_ascii_bytes: u64,
) -> Result<FieldTag, FormatError> {
    let tag_field = row.required(1)?;
    let tag_code = tag_field.u16()?;
    let tag =
        FieldTag::from_code(tag_code).ok_or_else(|| unknown(tag_field, u64::from(tag_code)))?;
    let value = row.required(2)?;
    match tag.encoding() {
        FieldEncoding::Ascii => {
            validate_identity_ascii_token(value, max_identity_ascii_bytes)?;
        }
        FieldEncoding::StableId128 if value.value.len() == 16 => {}
        FieldEncoding::StableId128 => {
            return Err(FormatError::LengthMismatch {
                structure: FormatStructure::FieldValue,
                declared: value.value.len() as u64,
                actual: 16,
            });
        }
    }
    Ok(tag)
}

fn validate_kind_id(field: FieldRef<'_>, road_section: bool) -> Result<(), FormatError> {
    validate_ascii_token_grammar(field)?;
    let value = field.value;
    let valid = if road_section {
        value == b"motorLane"
            || value == b"nonMotorLane"
            || value
                .strip_prefix(b"x-lane-")
                .is_some_and(|suffix| !suffix.is_empty())
    } else {
        value == b"sidewalk"
            || value == b"median"
            || value == b"plantingStrip"
            || value == b"facilityStrip"
            || value == b"shoulder"
            || (value
                .strip_prefix(b"x-")
                .is_some_and(|suffix| !suffix.is_empty())
                && !value.starts_with(b"x-lane-"))
    };
    if valid {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn validate_parking_space(row: RowRef<'_>) -> Result<(), FormatError> {
    let max_progress = MAX_LANE_EDGE_LENGTH_MM - PARKING_ANCHOR_ENDPOINT_CLEARANCE_MM;
    require_u32_inclusive(
        row.required(5)?,
        PARKING_ANCHOR_ENDPOINT_CLEARANCE_MM,
        max_progress,
    )?;
    require_u32_inclusive(
        row.required(7)?,
        PARKING_ANCHOR_ENDPOINT_CLEARANCE_MM,
        max_progress,
    )?;
    require_i32_abs_inclusive(
        row.required(8)?,
        MIN_PARKING_LATERAL_OFFSET_ABS_MM,
        MAX_PARKING_LATERAL_OFFSET_ABS_MM,
    )?;
    require_heading_f32(row.required(9)?)?;
    require_u32_inclusive(
        row.required(10)?,
        MIN_VEHICLE_LENGTH_MM,
        MAX_VEHICLE_LENGTH_MM,
    )?;
    require_u32_inclusive(
        row.required(11)?,
        MIN_VEHICLE_LENGTH_MM,
        MAX_VEHICLE_LENGTH_MM,
    )?;
    Ok(())
}

fn validate_parking_facility(row: RowRef<'_>) -> Result<(), FormatError> {
    let parking_spaces = vector_count(row.required(3)?, FormatStructure::OrdinalVector)?;
    let virtual_capacity = row.required(4)?.u32()?;
    if u64::from(parking_spaces) + u64::from(virtual_capacity) == 0 {
        return Err(row_binding_mismatch());
    }

    let validate_anchor = |anchor: RowRef<'_>| {
        require_u32_inclusive(
            anchor.required(2)?,
            PARKING_ANCHOR_ENDPOINT_CLEARANCE_MM,
            MAX_LANE_EDGE_LENGTH_MM - PARKING_ANCHOR_ENDPOINT_CLEARANCE_MM,
        )?;
        Ok(())
    };
    let entry_count = visit_record_rows(row.required(5)?, validate_anchor)?;
    let exit_count = visit_record_rows(row.required(6)?, validate_anchor)?;
    if (virtual_capacity == 0 && (entry_count != 0 || exit_count != 0))
        || (virtual_capacity != 0 && (entry_count == 0 || exit_count == 0))
    {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn validate_design(
    row: RowRef<'_>,
    tag: u16,
    bindings: &DirectBindings,
) -> Result<(), FormatError> {
    read_design(row, tag)?
        .validate(bindings.minimums.ok_or_else(table_binding_mismatch)?)
        .map_err(|_| row_binding_mismatch())
}

fn read_design(
    row: RowRef<'_>,
    tag: u16,
) -> Result<laneflow_static_contract::DesignVehicle, FormatError> {
    Ok(laneflow_static_contract::DesignVehicle {
        width_mm: row.required(tag)?.u32()?,
        front_mm: row.required(tag + 1)?.u32()?,
        rear_mm: row.required(tag + 2)?.u32()?,
        length_mm: row.required(tag + 3)?.u32()?,
    })
}

fn validate_participant_stream(
    row: RowRef<'_>,
    bindings: &mut DirectBindings,
) -> Result<(), FormatError> {
    let count = visit_record_rows(row.required(5)?, |passage| {
        validate_path_anchor(passage, 2, 3, 4)?;
        validate_path_anchor(passage, 5, 6, 7)?;
        // 五个尺寸边界统一由 validate_passage_ranges 核对。先在这里拒绝下限
        // 会丢失该路径及冲突区的定位信息。
        bindings.lfca_has_tool_passage |= require_u8_range(passage.required(13)?, 1, 2)? == 2;
        Ok(())
    })?;
    if count == 0 {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn validate_path_anchor(
    row: RowRef<'_>,
    kind_tag: u16,
    reference_tag: u16,
    progress_tag: u16,
) -> Result<(), FormatError> {
    let kind = require_u8_range(row.required(kind_tag)?, 0, 2)?;
    row.required(reference_tag)?.u32()?;
    if kind == 2 {
        require_u32_inclusive(row.required(progress_tag)?, 1, MAX_LANE_EDGE_LENGTH_MM - 1)?;
    } else if row.has(progress_tag) {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn validate_vehicle_profile(row: RowRef<'_>, ordinal: u32) -> Result<(), FormatError> {
    let length_mm = require_u32_inclusive(
        row.required(4)?,
        MIN_VEHICLE_LENGTH_MM,
        MAX_VEHICLE_LENGTH_MM,
    )?;
    require_u32_inclusive(row.required(5)?, MIN_SPEED_MM_S, MAX_SPEED_MM_S)?;
    require_u32_inclusive(row.required(6)?, 0, MAX_MIN_GAP_MM)?;
    require_f32_positive_at_most(row.required(7)?, MAX_TIME_HEADWAY_SECONDS)?;
    require_f32_inclusive(
        row.required(8)?,
        MIN_ACCEL_METERS_PER_SECOND_SQUARED,
        MAX_ACCEL_METERS_PER_SECOND_SQUARED,
    )?;
    let comfort = require_f32_inclusive(
        row.required(9)?,
        MIN_ACCEL_METERS_PER_SECOND_SQUARED,
        MAX_ACCEL_METERS_PER_SECOND_SQUARED,
    )?;
    let emergency = require_f32_inclusive(
        row.required(10)?,
        MIN_ACCEL_METERS_PER_SECOND_SQUARED,
        MAX_ACCEL_METERS_PER_SECOND_SQUARED,
    )?;
    if emergency < comfort {
        return Err(row_binding_mismatch());
    }
    validate_vehicle_geometry(row.required(11)?, length_mm, Some(ordinal))?;
    Ok(())
}

// LFPS 车型行同时给出车长与单刚体几何，两者须一致。
fn validate_vehicle_geometry(
    field: FieldRef<'_>,
    length_mm: u32,
    profile: Option<u32>,
) -> Result<(), FormatError> {
    if vector_count(field, FormatStructure::RecordVector)? != 1 {
        return Err(FormatError::VehicleGeometry {
            profile,
            field: None,
            class: crate::FormatErrorClass::NonCanonicalValue,
        });
    }
    visit_record_rows(field, |r| {
        let geometry = laneflow_static_contract::RoadVehicleGeometry {
            wheelbase_mm: r.required(1)?.u32()?,
            track_width_mm: r.required(2)?.u32()?,
            reference_height_mm: r.required(3)?.i32()?,
            rear_overhang_mm: r.required(4)?.u32()?,
            width_mm: r.required(5)?.u32()?,
            bottom_height_mm: r.required(6)?.i32()?,
            top_height_mm: r.required(7)?.i32()?,
            max_steering_angle_rad: r.required(8)?.f32()?,
            max_steering_rate_rad_s: r.required(9)?.f32()?,
        };
        if let Err(key) = geometry.validate(length_mm) {
            return Err(FormatError::VehicleGeometry {
                profile,
                field: Some(key as u16),
                class: crate::FormatErrorClass::NonCanonicalValue,
            });
        }
        Ok(())
    })?;
    Ok(())
}

fn validate_geometry_rows(
    points: FieldRef<'_>,
    segments: Option<FieldRef<'_>>,
) -> Result<(), FormatError> {
    let point_count = visit_record_rows(points, |point| {
        for tag in 1..=3 {
            let field = point.required(tag)?;
            if !(-16_384.0..=16_384.0).contains(&field.f32()?) {
                return Err(noncanonical(field));
            }
        }
        Ok(())
    })?;
    if point_count < 2 {
        return Err(row_binding_mismatch());
    }
    if let Some(segments) = segments {
        let segment_count = visit_record_rows(segments, |segment| {
            require_f32_greater(segment.required(1)?, 0.1)?;
            require_f32_greater(segment.required(2)?, 0.1)
        })?;
        if segment_count != point_count - 1 {
            return Err(row_binding_mismatch());
        }
    }
    Ok(())
}

fn validate_conflict_zone_region(row: RowRef<'_>) -> Result<(), FormatError> {
    let min_y = require_canonical_spatial_coordinate(row.required(3)?)?;
    let max_y = require_canonical_spatial_coordinate(row.required(4)?)?;
    if min_y >= max_y {
        return Err(row_binding_mismatch());
    }
    let ring = row.required(5)?;
    let count = vector_count(ring, FormatStructure::RecordVector)?;
    if !(3..=MAX_CONFLICT_ZONE_REGION_RING_POINTS).contains(&count) {
        return Err(row_binding_mismatch());
    }
    visit_record_rows(ring, |point| {
        require_canonical_spatial_coordinate(point.required(1)?)?;
        require_canonical_spatial_coordinate(point.required(2)?)?;
        Ok(())
    })?;
    Ok(())
}

fn require_canonical_spatial_coordinate(field: FieldRef<'_>) -> Result<f32, FormatError> {
    let value = field.f32()?;
    if value.is_finite()
        && value.to_bits() != 0x8000_0000
        && (-16_384.0..=16_384.0).contains(&value)
    {
        Ok(value)
    } else {
        Err(noncanonical(field))
    }
}

fn validate_direction_profile_applies(
    field: FieldRef<'_>,
    bindings: &DirectBindings,
) -> Result<(), FormatError> {
    let applies = require_u8_range(field, 0, 1)?;
    let direction_profile = bindings
        .lfca_direction_profile
        .ok_or_else(row_binding_mismatch)?;
    if applies != 0 && direction_profile == 0 {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn validate_lfsm_row(
    section: u16,
    table: u16,
    row: RowRef<'_>,
    max_identity_ascii_bytes: u64,
) -> Result<(), FormatError> {
    match (section, table) {
        (1, 1) => {
            require_exact_u16(row.required(1)?, NETWORK_REVISION_DERIVATION_VERSION)?;
            require_exact_u16(row.required(3)?, CANONICAL_ARTIFACT_FORMAT_VERSION)?;
            require_exact_u16(row.required(7)?, 1)?;
            require_u64_greater(row.required(5)?, 0)?;
            validate_compiler_build_id(row.required(6)?)?;
        }
        (2, 1) => {
            validate_identity_ascii_token(row.required(2)?, max_identity_ascii_bytes)?;
            let language_field = row.required(3)?;
            let language = language_field.u16()?;
            if !matches!(language, 1 | 2) {
                return Err(unknown(language_field, u64::from(language)));
            }
            require_exact_u32(row.required(5)?, 1)?;
            let frontend = row.required(6)?;
            require_exact_u32(
                frontend,
                if language == 2 {
                    laneflow_static_contract::ROAD_EDITING_FRONTEND_VERSION
                } else {
                    laneflow_static_contract::SYNTHETIC_FRONTEND_VERSION
                },
            )?;
            visit_record_rows(row.required(12)?, |import| {
                validate_identity_ascii_token(import.required(1)?, max_identity_ascii_bytes)
            })?;
        }
        (2, 2) => {
            validate_ascii_token_grammar(row.required(3)?)?;
            require_u32_greater(row.required(5)?, 0)?;
        }
        (2, 3) => validate_source_location(row, max_identity_ascii_bytes)?,
        (3, 1) => {
            let kind = require_entity_kind(row.required(1)?)?;
            if row.has(6) != matches!(kind, EntityKind::LaneEdge | EntityKind::ManeuverPath) {
                return Err(row_binding_mismatch());
            }
            if let Some(sources) = row.field(6) {
                let count = vector_count(sources, FormatStructure::OrdinalVector)?;
                if !matches!(count, 4 | 5) {
                    return Err(row_binding_mismatch());
                }
                // 路径的联合来源必须与自己的前伸、后悬一致。内部边沿决定总长的路径取两项。
                if count == 5
                    && kind == EntityKind::ManeuverPath
                    && !ordinals(sources)?
                        .skip(1)
                        .take(2)
                        .eq(ordinals(sources)?.skip(3))
                {
                    return Err(row_binding_mismatch());
                }
            }
            if !matches!(kind, EntityKind::RightOfWayPolicySet | EntityKind::Movement)
                && read_u32(row.required(5)?.value, 0, FormatStructure::OrdinalVector)? != 0
            {
                return Err(row_binding_mismatch());
            }
        }
        (4, 1) => validate_owner_local_source(row)?,
        (4, 2) => {
            require_exact_u16(row.required(1)?, EntityKind::CanonicalFrame.code())?;
            let role = row.required(3)?;
            if !matches!(role.u8()?, 28 | 29 | 32) {
                return Err(unknown(role, u64::from(role.u8()?)));
            }
            if row.required(5)?.u32()? >= row.required(6)?.u32()? {
                return Err(row_binding_mismatch());
            }
        }
        (5, 1) => {
            let owner = require_entity_kind(row.required(1)?)?;
            let role_field = row.required(3)?;
            let role = role_field.u8()?;
            let expected_owner = match role {
                9 => EntityKind::Junction,
                _ => return Err(unknown(role_field, u64::from(role))),
            };
            if owner != expected_owner
                && !(matches!(role, 38 | 41..=44) && owner == EntityKind::RoadSection)
            {
                return Err(row_binding_mismatch());
            }
            require_exact_u16(row.required(5)?, 1)?;
            require_exact_u16(row.required(6)?, CONSTRAINT_CONTRACT_VERSION)?;
        }
        _ => {}
    }
    Ok(())
}

fn validate_owner_local_source(row: RowRef<'_>) -> Result<(), FormatError> {
    let owner = require_entity_kind(row.required(1)?)?;
    let role_field = row.required(3)?;
    let role = role_field.u8()?;
    let expected_owner =
        owner_kind_for_source_role(role).ok_or_else(|| unknown(role_field, u64::from(role)))?;
    if owner != expected_owner
        && !(matches!(role, 38 | 41..=44) && owner == EntityKind::RoadSection)
    {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn owner_kind_for_source_role(role: u8) -> Option<EntityKind> {
    match role {
        1 => Some(EntityKind::LaneEdge),
        2 => Some(EntityKind::RoadCorridor),
        3 => Some(EntityKind::RoadSection),
        4 => Some(EntityKind::AuthoringLane),
        5 => Some(EntityKind::LaneGroup),
        6 | 9 => Some(EntityKind::Junction),
        7 => Some(EntityKind::Movement),
        8 | 10 | 11 => Some(EntityKind::ManeuverPath),
        12 => Some(EntityKind::StopLine),
        13 | 14 => Some(EntityKind::ParkingFacility),
        15 | 16 => Some(EntityKind::Junction),
        17 | 18 => Some(EntityKind::SignalController),
        19 => Some(EntityKind::SignalPhase),
        20 => Some(EntityKind::ManeuverGate),
        21..=23 => Some(EntityKind::ParkingSpace),
        24 => Some(EntityKind::ParticipantClass),
        25 | 26 => Some(EntityKind::AccessRule),
        28 | 29 => Some(EntityKind::CanonicalFrame),
        30 | 31 => Some(EntityKind::ParticipantStream),
        32 => Some(EntityKind::CanonicalFrame),
        33..=36 => Some(EntityKind::RightOfWayPolicySet),
        37 => Some(EntityKind::FacilityBand),
        38 | 40..=44 => Some(EntityKind::RoadCorridor),
        39 => Some(EntityKind::AuthoringLane),
        _ => None,
    }
}

fn validate_source_location(
    row: RowRef<'_>,
    max_identity_ascii_bytes: u64,
) -> Result<(), FormatError> {
    let kind = row.required(2)?.u8()?;
    match kind {
        0 => validate_text_location(row),
        1 => validate_road_editing_location(row, max_identity_ascii_bytes),
        _ => Err(unknown(row.required(2)?, u64::from(kind))),
    }
}

fn validate_text_location(row: RowRef<'_>) -> Result<(), FormatError> {
    let start_line = row.required(5)?.u32()?;
    let start_column = row.required(6)?.u32()?;
    let end_line = row.required(7)?.u32()?;
    let end_column = row.required(8)?.u32()?;
    if start_line == 0
        || start_column == 0
        || end_line == 0
        || end_column == 0
        || (start_line, start_column) > (end_line, end_column)
    {
        return Err(noncanonical(row.required(5)?));
    }
    Ok(())
}

fn validate_road_editing_location(
    row: RowRef<'_>,
    max_identity_ascii_bytes: u64,
) -> Result<(), FormatError> {
    for tag in [10, 12, 13, 14, 15] {
        if let Some(field) = row.field(tag) {
            validate_identity_ascii_token(field, max_identity_ascii_bytes)?;
        }
    }

    let subject_field = row.required(9)?;
    let subject = subject_field.u8()?;
    let property = row.field(20);
    match subject {
        0 => {
            forbid_fields(row, 10..=20)?;
        }
        1 => {
            require_fields(row, &[10, 15])?;
            forbid_fields(row, 11..=14)?;
            forbid_fields(row, 16..=19)?;
            if let Some(property) = property {
                validate_property_path(property, 7)?;
            }
        }
        2 => {
            require_fields(row, &[10, 11, 15])?;
            forbid_fields(row, 16..=19)?;
            let entity = require_entity_kind(row.required(11)?)?;
            validate_address_depth(row, entity)?;
            if let Some(property) = property {
                validate_property_path(property, road_table_for_entity(entity))?;
                if entity == EntityKind::RightOfWayPolicySet {
                    // 具名成员必须使用 OwnerLocal 地址，Declaration 不定位向量内部。
                    visit_record_rows(property, |step| {
                        if step.required(2)?.u16()? == 40
                            && matches!(step.required(3)?.u16()?, 2..=5)
                        {
                            return Err(row_binding_mismatch());
                        }
                        Ok(())
                    })?;
                }
            }
        }
        3 => validate_owner_local_location(row, property)?,
        _ => return Err(unknown(subject_field, u64::from(subject))),
    }
    Ok(())
}

fn validate_owner_local_location(
    row: RowRef<'_>,
    property: Option<FieldRef<'_>>,
) -> Result<(), FormatError> {
    require_fields(row, &[16, 17, 18, 19, 20])?;
    let owner_kind_field = row.required(16)?;
    let owner_kind = require_u8_range(owner_kind_field, 0, 1)?;
    let relation_field = row.required(17)?;
    let relation = require_u8_range(relation_field, 0, 24)?;
    let occurrence = require_u8_range(row.required(18)?, 0, 1)?;
    let (expected_owner, expected_occurrence, root) = road_relation_shape(relation);

    match owner_kind {
        0 => {
            forbid_fields(row, 10..=15)?;
            if !matches!(relation, 0 | 15) || expected_owner.is_some() {
                return Err(row_binding_mismatch());
            }
        }
        1 => {
            require_fields(row, &[10, 15])?;
            let actual_owner = if let Some(kind) = row.field(11) {
                let entity = require_entity_kind(kind)?;
                validate_address_depth(row, entity)?;
                Some(entity)
            } else {
                forbid_fields(row, 12..=14)?;
                None
            };
            let owner_matches = if relation == 1 {
                matches!(actual_owner, None | Some(EntityKind::LaneEdge))
            } else if (22..=24).contains(&relation) {
                matches!(
                    actual_owner,
                    Some(EntityKind::RoadCorridor | EntityKind::RoadSection)
                )
            } else {
                relation != 0 && actual_owner == expected_owner
            };
            if !owner_matches {
                return Err(row_binding_mismatch());
            }
        }
        _ => return Err(unknown(owner_kind_field, u64::from(owner_kind))),
    }
    if occurrence != expected_occurrence {
        return Err(row_binding_mismatch());
    }
    let property = property.ok_or_else(row_binding_mismatch)?;
    validate_property_path(property, root)?;
    if relation == 20 || relation == 21 {
        let member = if relation == 20 { 1 } else { 7 };
        visit_record_rows(property, |step| {
            if step.required(1)?.u8()? == 0
                && step.required(2)?.u16()? == 11
                && step.required(3)?.u16()? == member
            {
                Ok(())
            } else {
                Err(row_binding_mismatch())
            }
        })?;
    } else if (16..=19).contains(&relation) {
        let mut index = 0;
        visit_record_rows(property, |step| {
            let container = step.required(2)?.u16()?;
            let member = step.required(3)?.u16()?;
            if step.required(1)?.u8()? != 0
                || (index == 0 && (container != 40 || member != u16::from(relation - 14)))
                || (index == 1 && container != u16::from(relation + 25))
                || index > 1
            {
                return Err(row_binding_mismatch());
            }
            index += 1;
            Ok(())
        })?;
    }
    Ok(())
}

fn road_relation_shape(relation: u8) -> (Option<EntityKind>, u8, u16) {
    match relation {
        0 => (None, 1, 1),
        1 => (None, 0, 5), // LaneEdge 是下方允许的第二种 owner。
        2 => (Some(EntityKind::RoadCorridor), 0, 9),
        3 => (Some(EntityKind::RoadSection), 0, 10),
        4 => (Some(EntityKind::LaneEdge), 1, 12),
        5 | 6 => (Some(EntityKind::Junction), 1, 13),
        7 => (Some(EntityKind::ManeuverPath), 0, 15),
        8 => (Some(EntityKind::SignalController), 1, 20),
        9 => (Some(EntityKind::SignalController), 0, 20),
        10 => (Some(EntityKind::SignalPhase), 1, 22),
        11 => (Some(EntityKind::AccessRule), 1, 31),
        12 | 13 => (Some(EntityKind::ParkingFacility), 1, 23),
        14 => (Some(EntityKind::ParticipantStream), 0, 39),
        15 => (None, 1, 0),
        16..=19 => (Some(EntityKind::RightOfWayPolicySet), 1, 40),
        20..=21 => (Some(EntityKind::AuthoringLane), 0, 11),
        22 => (None, 1, 47),
        23 => (None, 1, 53),
        24 => (None, 1, 54),
        _ => (None, 0, 0),
    }
}

fn validate_address_depth(row: RowRef<'_>, entity: EntityKind) -> Result<(), FormatError> {
    let depth = match entity {
        EntityKind::RoadSection
        | EntityKind::Movement
        | EntityKind::ConflictZone
        | EntityKind::ParticipantStream
        | EntityKind::FacilityBand
        | EntityKind::SignalPhase => 1,
        EntityKind::AuthoringLane | EntityKind::ManeuverPath | EntityKind::LaneGroup => 2,
        EntityKind::ManeuverGate | EntityKind::WaitingZone => 3,
        _ => 0,
    };
    for index in 0..3 {
        if row.has(12 + index) != (usize::from(index) < depth) {
            return Err(row_binding_mismatch());
        }
    }
    Ok(())
}

fn road_table_for_entity(entity: EntityKind) -> u16 {
    match entity {
        EntityKind::RoadCorridor => 9,
        EntityKind::RoadSection => 10,
        EntityKind::AuthoringLane => 11,
        EntityKind::LaneEdge => 12,
        EntityKind::Junction => 13,
        EntityKind::Movement => 14,
        EntityKind::ManeuverPath => 15,
        EntityKind::ManeuverGate => 16,
        EntityKind::WaitingZone => 17,
        EntityKind::StopLine => 18,
        EntityKind::SignalGroup => 19,
        EntityKind::SignalController => 20,
        EntityKind::SignalPhase => 22,
        EntityKind::ParkingFacility => 23,
        EntityKind::ParkingSpace => 26,
        EntityKind::LaneGroup => 27,
        EntityKind::FacilityBand => 28,
        EntityKind::ParticipantClass => 29,
        EntityKind::AccessRule => 31,
        EntityKind::VehicleProfile => 0,
        EntityKind::CanonicalFrame => 35,
        EntityKind::ConflictZone => 36,
        EntityKind::ParticipantStream => 39,
        EntityKind::RightOfWayPolicySet => 40,
    }
}

fn validate_property_path(field: FieldRef<'_>, root: u16) -> Result<(), FormatError> {
    let mut steps = [None; MAX_PROPERTY_STEPS];
    let count = visit_record_rows(field, |row| {
        let index = steps
            .iter()
            .position(Option::is_none)
            .ok_or_else(row_binding_mismatch)?;
        let step = PropertyStep {
            kind: row.required(1)?.u8()?,
            container: row.required(2)?.u16()?,
            member: row.required(3)?.u16()?,
        };
        validate_property_step(row, step)?;
        steps[index] = Some(step);
        Ok(())
    })?;
    if !(1..=4).contains(&count) {
        return Err(row_binding_mismatch());
    }
    let count = usize::try_from(count).map_err(|_| FormatError::ArithmeticOverflow {
        structure: FormatStructure::RecordVector,
    })?;
    let first = steps[0].ok_or_else(row_binding_mismatch)?;
    if first.kind != 0 || first.container != root || !property_shape_is_complete(&steps[..count]) {
        return Err(row_binding_mismatch());
    }
    Ok(())
}

fn validate_property_step(row: RowRef<'_>, step: PropertyStep) -> Result<(), FormatError> {
    let valid = match step.kind {
        0 => table_field_member_allowed(step.container, step.member),
        1 => {
            step.container <= u16::from(u8::MAX)
                && step.member <= u16::from(u8::MAX)
                && struct_member_max(step.container).is_some_and(|max| step.member <= max)
        }
        2 => {
            step.container <= u16::from(u8::MAX)
                && step.member <= u16::from(u8::MAX)
                && matches!((step.container, step.member), (0, 1..=4) | (1, 1..=3))
        }
        _ => return Err(unknown(row.required(1)?, u64::from(step.kind))),
    };
    if valid {
        Ok(())
    } else {
        Err(unknown(
            row.required(2)?,
            (u64::from(step.container) << 16) | u64::from(step.member),
        ))
    }
}

fn property_shape_is_complete(steps: &[Option<PropertyStep>]) -> bool {
    let Some(first) = steps.first().copied().flatten() else {
        return false;
    };
    match steps.len() {
        1 => first.kind == 0,
        2 => {
            let Some(second) = steps[1] else {
                return false;
            };
            direct_struct_edge(first, second) || direct_table_edge(first, second)
        }
        3 => {
            let (Some(second), Some(third)) = (steps[1], steps[2]) else {
                return false;
            };
            let native_scalar = first.kind == 0
                && first.container == 5
                && first.member == 1
                && second.kind == 2
                && second.container == 0
                && third.kind == 0
                && matches!((second.member, third.container), (3, 45) | (4, 46));
            native_scalar
                || boundary_payload_edge(first, second, third)
                || table_edge_target(first).is_some_and(|target| {
                    second.kind == 0
                        && second.container == target
                        && direct_struct_edge(second, third)
                })
        }
        4 => {
            let (Some(second), Some(third), Some(fourth)) = (steps[1], steps[2], steps[3]) else {
                return false;
            };
            if boundary_payload_edge(first, second, third) {
                return direct_struct_edge(third, fourth);
            }
            if first
                != (PropertyStep {
                    kind: 0,
                    container: 5,
                    member: 1,
                })
                || second.kind != 2
                || second.container != 0
            {
                return false;
            }
            let target = match second.member {
                1 => 3,
                2 => 4,
                _ => return false,
            };
            third.kind == 0
                && third.container == target
                && (target == 3 && third.member == 0 || target == 4 && third.member <= 2)
                && fourth.kind == 1
                && fourth.container == 2
                && fourth.member <= 2
        }
        _ => false,
    }
}

fn boundary_payload_edge(root: PropertyStep, variant: PropertyStep, field: PropertyStep) -> bool {
    root.kind == 0
        && root.container == 47
        && root.member == 7
        && variant.kind == 2
        && variant.container == 1
        && field.kind == 0
        && matches!(
            (variant.member, field.container),
            (1, 49) | (2, 50) | (3, 51)
        )
}

fn direct_struct_edge(table: PropertyStep, member: PropertyStep) -> bool {
    table.kind == 0
        && member.kind == 1
        && struct_edge_target(table).is_some_and(|target| member.container == target)
}

fn direct_table_edge(table: PropertyStep, member: PropertyStep) -> bool {
    table.kind == 0
        && member.kind == 0
        && table_edge_target(table).is_some_and(|target| member.container == target)
}

fn struct_edge_target(step: PropertyStep) -> Option<u16> {
    match (step.container, step.member) {
        (2, 2 | 3) => Some(0),
        (2, 4) => Some(1),
        (6, 0) | (3, 0) | (4, 0..=2) | (5, 4) => Some(2),
        (11, 3) | (28, 2) | (53, 2) => Some(3),
        (34, 4) | (6, 2) => Some(4),
        (47, 4 | 5) | (54, 1 | 2) => Some(5),
        (51, 0 | 1) => Some(6),
        (1, 4) | (9, 12) | (10, 7) | (12, 5) | (15, 6) => Some(7),
        (1, 5) => Some(8),
        (38, 3) => Some(9),
        (15, 8) => Some(10),
        (55, 2) => Some(0),
        _ => None,
    }
}

fn table_edge_target(step: PropertyStep) -> Option<u16> {
    match (step.container, step.member) {
        (1, 3) => Some(2),
        (1, 6) => Some(55),
        (7, 2) | (12, 3) => Some(6),
        (9, 7) => Some(8),
        (22, 2) => Some(21),
        (23, 3 | 4) => Some(24),
        (26, 2 | 3) => Some(24),
        (26, 4) => Some(25),
        (31, 5) => Some(30),
        (39, 3) => Some(38),
        (38, 1 | 2) => Some(37),
        (0, 27) => Some(34),
        (40, 1) => Some(30),
        (40, 2..=5) => Some(41 + step.member - 2),
        (47, 0 | 1) | (53, 0 | 1) => Some(48),
        (9, 11) | (10, 6) => Some(53),
        (53, 3) => Some(54),
        _ => None,
    }
}

fn table_field_max(container: u16) -> Option<u16> {
    const MAX: [u16; 56] = [
        28, 6, 5, 0, 2, 4, 2, 3, 1, 12, 7, 8, 5, 3, 5, 8, 6, 5, 2, 1, 4, 1, 4, 4, 1, 3, 5, 2, 4, 2,
        2, 7, 6, 4, 5, 1, 2, 4, 3, 4, 6, 2, 4, 6, 7, 2, 3, 8, 1, 1, 6, 2, 9, 3, 2, 2,
    ];
    if matches!(container, 32 | 33 | 52) {
        return None;
    }
    MAX.get(usize::from(container)).copied()
}

fn table_field_member_allowed(container: u16, member: u16) -> bool {
    table_field_max(container).is_some_and(|max| member <= max)
}

fn struct_member_max(container: u16) -> Option<u16> {
    [0, 0, 2, 1, 1, 1, 3, 3, 1, 5, 3]
        .get(usize::from(container))
        .copied()
}

fn validate_lfsd_row(
    section: u16,
    _table: u16,
    row: RowRef<'_>,
    bindings: &mut DirectBindings,
) -> Result<(), FormatError> {
    match section {
        1 => bindings.lfsd_base_kind = Some(validate_diff_bindings(row)?),
        2..=5 => validate_change_row(
            section,
            row,
            bindings.lfsd_base_kind.ok_or_else(row_binding_mismatch)?,
        )?,
        6 => {
            let kind = row.required(1)?.u8()?;
            if !matches!(kind, 0 | 1) {
                return Err(unknown(row.required(1)?, u64::from(kind)));
            }
            let base_kind = bindings.lfsd_base_kind.ok_or_else(row_binding_mismatch)?;
            if matches!(
                (base_kind, kind),
                (SemanticDiffBaseKind::Genesis, 1) | (SemanticDiffBaseKind::Artifact, 0)
            ) {
                return Err(row_binding_mismatch());
            }
            if kind == 1 && row.required(2)?.value == row.required(3)?.value {
                return Err(row_binding_mismatch());
            }
        }
        7 => {
            let change = require_u8_range(row.required(1)?, 0, 2)?;
            let member = require_u8_range(row.required(3)?, 0, 3)?;
            if bindings.lfsd_base_kind == Some(SemanticDiffBaseKind::Genesis) && change != 0 {
                return Err(row_binding_mismatch());
            }
            validate_identity_ascii_token(row.required(4)?, FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES)?;
            if change == 2 && row.required(5)?.value == row.required(6)?.value {
                return Err(row_binding_mismatch());
            }
            for tag in [5, 6] {
                if let Some(value) = row.field(tag) {
                    let (member_row, _) = parse_row(value.value, 0)?;
                    validate_policy_fields(u16::from(member) + 2, member_row, true)?;
                }
            }
        }
        8 => validate_station_change(
            row,
            bindings.lfsd_base_kind.ok_or_else(row_binding_mismatch)?,
        )?,
        _ => {}
    }
    Ok(())
}

// LFSD 第八节使用稳定引用与解引用后的局部站位，数值均为紧密小端。
fn validate_station_change(row: RowRef<'_>, base: SemanticDiffBaseKind) -> Result<(), FormatError> {
    let op = require_u8_range(row.required(1)?, 0, 2)?;
    let kind = require_u8_range(row.required(2)?, 1, 13)?;
    let key = row.required(3)?;
    if (base == SemanticDiffBaseKind::Genesis && op != 0)
        || (op == 2 && row.required(4)?.value == row.required(5)?.value)
    {
        return Err(row_binding_mismatch());
    }
    let stable = |b: &[u8], at: usize| {
        b.get(at..at + 18)
            .and_then(|r| EntityKind::from_code(u16::from_le_bytes([r[0], r[1]])))
    };
    use EntityKind::{AuthoringLane, FacilityBand, LaneEdge, RoadCorridor, RoadSection};
    if matches!(kind, 12 | 13) {
        let v = key.value;
        if v.len() < 54
            || !matches!(stable(v, 0), Some(RoadCorridor | RoadSection))
            || stable(v, 18) != Some(AuthoringLane)
            || stable(v, 36) != Some(AuthoringLane)
            || v[18..36] == v[36..54]
        {
            return Err(noncanonical(key));
        }
        if kind == 12 && v.len() != 54
            || kind == 13 && (v.len() < 56 || v.len() != 55 + usize::from(v[54]))
        {
            return Err(noncanonical(key));
        }
        if kind == 13 {
            validate_identity_ascii_token(
                FieldRef {
                    value: &v[55..],
                    ..key
                },
                53,
            )?;
        }
    } else if matches!(kind, 7 | 10 | 11) {
        let v = key.value;
        if v.len() < 57
            || v.len() != 56 + usize::from(v[55])
            || !matches!(v[54], 1 | 2)
            || (kind == 10 && v[54] != 1)
            || (kind == 11 && v[54] != 2)
        {
            return Err(noncanonical(key));
        }
        let valid = match stable(v, 0) {
            Some(RoadCorridor) => [18, 36]
                .into_iter()
                .all(|i| matches!(stable(v, i), Some(RoadSection | FacilityBand))),
            Some(RoadSection) => [18, 36]
                .into_iter()
                .all(|i| stable(v, i) == Some(AuthoringLane)),
            _ => false,
        };
        if !valid || v[18..36] == v[36..54] {
            return Err(noncanonical(key));
        }
        validate_identity_ascii_token(
            FieldRef {
                value: &v[56..],
                ..key
            },
            53,
        )?;
    } else {
        let owner = match kind {
            1 | 2 | 9 => RoadCorridor,
            3 | 8 => AuthoringLane,
            4 | 5 => LaneEdge,
            6 => FacilityBand,
            _ => unreachable!(),
        };
        let len = if matches!(kind, 2 | 5 | 9) { 26 } else { 18 };
        if key.value.len() != len || stable(key.value, 0) != Some(owner) {
            return Err(noncanonical(key));
        }
    }
    for tag in [4, 5] {
        let Some(side) = row.field(tag) else { continue };
        let v = side.value;
        if !(if kind == 12 {
            v.len() == 8
        } else if kind == 13 {
            v.len() == 16
        } else if kind == 11 {
            matches!(v.len(), 26 | 37)
        } else {
            v.len() == [20, 4, 19, 26, 20, 36, 16, 21, 118, 2][usize::from(kind) - 1]
        }) {
            return Err(noncanonical(side));
        }
        let u64_at =
            |i: usize| u64::from_le_bytes(v[i..i + 8].try_into().expect("checked packed shape"));
        let u32_at =
            |i: usize| u32::from_le_bytes(v[i..i + 4].try_into().expect("checked packed shape"));
        let i32_at =
            |i: usize| i32::from_le_bytes(v[i..i + 4].try_into().expect("checked packed shape"));
        let ok = match kind {
            1 => {
                u64_at(8) > 0
                    && station_domain_fits(u64_at(0), u64_at(8))
                    && u32_at(16) <= StationSpan::MAX_SOURCE_ERROR_MM
            }
            2 => u32_at(0) <= StationSpan::MAX_SOURCE_ERROR_MM,
            3 => stable(v, 0) == Some(RoadCorridor) && matches!(v[18], 1 | 2),
            4 => stable(v, 0) == Some(AuthoringLane),
            5 => {
                u64_at(0) > 0
                    && u32_at(8) <= StationSpan::MAX_CANONICAL_ERROR_MM
                    && u32_at(12) <= StationSpan::MAX_SOURCE_ERROR_MM
                    && u32_at(16) > 0
            }
            6 => {
                u64_at(0) < u64_at(8)
                    && valid_width([i32_at(16), i32_at(20), i32_at(24), i32_at(28)])
                    && u32_at(32) <= StationSpan::MAX_SOURCE_ERROR_MM
            }
            7 | 13 => u64_at(0) < u64_at(8),
            12 => u32_at(0) != 0 || u32_at(4) != 0,
            8 => {
                valid_width([i32_at(0), i32_at(4), i32_at(8), i32_at(12)])
                    && u32_at(16) <= StationSpan::MAX_SOURCE_ERROR_MM
                    && v[20] <= 1
            }
            9 => {
                stable(v, 0) == Some(EntityKind::CanonicalFrame)
                    && key.value[18..]
                        .try_into()
                        .map(u64::from_le_bytes)
                        .is_ok_and(|s| s < u64_at(18))
                    && surface_values(&v[26..62], 9)
                    && surface_values(&v[62..98], 9)
                    && surface_values(&v[98..], 5)
            }
            10 => (1..=3).contains(&v[0]) && (1..=2).contains(&v[1]),
            11 => obstacle_parameters(v[0], &v[1..]),
            _ => unreachable!(),
        };
        if !ok {
            return Err(noncanonical(side));
        }
    }
    Ok(())
}

fn validate_vehicle_minimums(
    row: RowRef<'_>,
    tag: u16,
) -> Result<laneflow_static_contract::VehicleMinimums, FormatError> {
    let front_mm = require_u32_inclusive(row.required(tag)?, 1, u32::MAX)?;
    let rear_mm = require_u32_inclusive(row.required(tag + 1)?, 0, u32::MAX - front_mm)?;
    Ok(laneflow_static_contract::VehicleMinimums { front_mm, rear_mm })
}

fn validate_diff_bindings(row: RowRef<'_>) -> Result<SemanticDiffBaseKind, FormatError> {
    let base_kind_field = row.required(1)?;
    let base_kind = require_u8_range(base_kind_field, 0, 1)?;
    if base_kind == 0 {
        require_exact_u16(row.required(2)?, 0)?;
        require_all_zero(row.required(3)?)?;
        require_all_zero(row.required(4)?)?;
        require_exact_u64(row.required(5)?, 0)?;
    } else {
        require_exact_u16(row.required(2)?, NETWORK_REVISION_DERIVATION_VERSION)?;
        require_not_all_zero(row.required(3)?)?;
        require_not_all_zero(row.required(4)?)?;
        require_u64_greater(row.required(5)?, 0)?;
    }
    require_exact_u16(row.required(6)?, NETWORK_REVISION_DERIVATION_VERSION)?;
    require_not_all_zero(row.required(7)?)?;
    require_not_all_zero(row.required(8)?)?;
    require_u64_greater(row.required(9)?, 0)?;
    if base_kind == 0 {
        require_exact_u32(row.required(10)?, 0)?;
        require_exact_u32(row.required(11)?, 0)?;
    } else {
        validate_vehicle_minimums(row, 10)?;
    }
    validate_vehicle_minimums(row, 12)?;
    Ok(if base_kind == 0 {
        SemanticDiffBaseKind::Genesis
    } else {
        SemanticDiffBaseKind::Artifact
    })
}

fn validate_change_row(
    section: u16,
    row: RowRef<'_>,
    base_kind: SemanticDiffBaseKind,
) -> Result<(), FormatError> {
    let change = row.required(1)?.u8()?;
    let entity = require_entity_kind(row.required(2)?)?;
    if base_kind == SemanticDiffBaseKind::Genesis && (section == 5 || change != 0) {
        return Err(row_binding_mismatch());
    }
    if section == 4
        && !matches!(
            entity,
            EntityKind::LaneEdge | EntityKind::FacilityBand | EntityKind::ConflictZone
        )
    {
        return Err(row_binding_mismatch());
    }
    if section == 3 {
        let role = row.required(5)?;
        let role_value = role.u8()?;
        if !matches!(role_value, 1..=18 | 20..=26 | 30 | 31) {
            return Err(unknown(role, u64::from(role_value)));
        }
        if role_value > 32 || owner_kind_for_source_role(role_value) != Some(entity) {
            return Err(row_binding_mismatch());
        }
    }
    if matches!(section, 2 | 5) && row.has(6) {
        let tag = row.required(6)?.u16()?;
        if !diff_field_tag_allowed(section, entity, tag) {
            return Err(unknown(row.required(6)?, u64::from(tag)));
        }
    }
    match (section, change) {
        (2, 2) | (5, 0) => {
            if let (Some(before), Some(after)) = (row.field(9), row.field(10))
                && before.value == after.value
            {
                return Err(row_binding_mismatch());
            }
        }
        (3, 2) => {
            if row.required(7)?.u32()? == row.required(8)?.u32()? {
                return Err(row_binding_mismatch());
            }
        }
        (3, 3) => {
            if row.required(9)?.value == row.required(10)?.value {
                return Err(row_binding_mismatch());
            }
        }
        (4, 2) if row.required(9)?.value == row.required(10)?.value => {
            return Err(row_binding_mismatch());
        }
        _ => {}
    }
    Ok(())
}

fn diff_field_tag_allowed(section: u16, entity: EntityKind, tag: u16) -> bool {
    match section {
        2 => match entity {
            EntityKind::RoadCorridor => tag == 3,
            EntityKind::RoadSection | EntityKind::FacilityBand => tag == 4,
            EntityKind::LaneEdge => matches!(tag, 3 | 4 | 6..=9),
            EntityKind::ManeuverPath => (7..=10).contains(&tag),
            EntityKind::ManeuverGate => tag == 4,
            EntityKind::StopLine => tag == 3,
            EntityKind::ParkingSpace => matches!(tag, 5 | 7..=11),
            EntityKind::ParkingFacility => matches!(tag, 5 | 6),
            EntityKind::ParticipantClass => tag == 4,
            EntityKind::ParticipantStream => tag == 5,
            EntityKind::Movement => tag == 7,
            EntityKind::VehicleProfile => false,
            _ => false,
        },
        5 => match entity {
            EntityKind::ManeuverGate => tag == 6,
            EntityKind::WaitingZone => (4..=6).contains(&tag),
            EntityKind::SignalController => matches!(tag, 3 | 4),
            EntityKind::SignalPhase => matches!(tag, 4 | 5),
            EntityKind::ParkingFacility => tag == 4,
            EntityKind::AccessRule => matches!(tag, 5 | 7 | 8),
            EntityKind::RightOfWayPolicySet => (3..=5).contains(&tag),
            _ => false,
        },
        _ => false,
    }
}

fn validate_lfcp_row(
    section: u16,
    row: RowRef<'_>,
    bindings: &mut DirectBindings,
) -> Result<(), FormatError> {
    match section {
        1 => {
            require_exact_u16(row.required(1)?, CANONICAL_ARTIFACT_FORMAT_VERSION)?;
            require_exact_u16(row.required(2)?, NETWORK_REVISION_DERIVATION_VERSION)?;
            require_u64_greater(row.required(5)?, 0)?;
            bindings.lfcp_artifact_digest = Some(copy_digest(row.required(4)?)?);
        }
        2 => {
            require_exact_u16(row.required(1)?, SOURCE_MAP_FORMAT_VERSION)?;
            require_u64_greater(row.required(3)?, 0)?;
            validate_compiler_build_id(row.required(4)?)?;
            require_exact_u16(row.required(5)?, 1)?;
            bindings.lfcp_source_map_digest = Some(copy_digest(row.required(2)?)?);
        }
        3 => {
            require_u8_range(row.required(1)?, 0, 2)?;
            validate_object_key(
                row.required(3)?,
                bindings
                    .lfcp_artifact_digest
                    .ok_or_else(row_binding_mismatch)?,
            )?;
            validate_object_key(
                row.required(4)?,
                bindings
                    .lfcp_source_map_digest
                    .ok_or_else(row_binding_mismatch)?,
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn validate_object_key(field: FieldRef<'_>, digest: [u8; 32]) -> Result<(), FormatError> {
    if field.value.len() != 71
        || !field.value.starts_with(b"sha256/")
        || field.value[7..]
            .iter()
            .any(|byte| !byte.is_ascii_digit() && !(b'a'..=b'f').contains(byte))
    {
        return Err(noncanonical(field));
    }
    for (index, byte) in digest.into_iter().enumerate() {
        let high = hex_lower(byte >> 4);
        let low = hex_lower(byte & 0x0f);
        if field.value[7 + index * 2] != high || field.value[8 + index * 2] != low {
            return Err(FormatError::BindingMismatch {
                structure: FormatStructure::FieldValue,
            });
        }
    }
    Ok(())
}

const fn hex_lower(nibble: u8) -> u8 {
    match nibble {
        0..=9 => b'0' + nibble,
        _ => b'a' + nibble - 10,
    }
}

fn copy_digest(field: FieldRef<'_>) -> Result<[u8; 32], FormatError> {
    field
        .value
        .try_into()
        .map_err(|_| FormatError::LengthMismatch {
            structure: FormatStructure::FieldValue,
            declared: field.value.len() as u64,
            actual: 32,
        })
}

fn require_entity_kind(field: FieldRef<'_>) -> Result<EntityKind, FormatError> {
    let code = field.u16()?;
    EntityKind::from_code(code)
        .filter(|kind| kind.network_table_index().is_some())
        .ok_or_else(|| unknown(field, u64::from(code)))
}

fn validate_identity_ascii_token(field: FieldRef<'_>, max_bytes: u64) -> Result<(), FormatError> {
    let value = field.value;
    if value.len() as u64 > max_bytes {
        return Err(FormatError::LimitExceeded {
            dimension: LimitDimension::IdentityAsciiBytes,
            actual: value.len() as u64,
            limit: max_bytes,
        });
    }
    validate_ascii_token_grammar(field)
}

fn validate_ascii_token_grammar(field: FieldRef<'_>) -> Result<(), FormatError> {
    let value = field.value;
    if value.is_empty() || !value.is_ascii() {
        return Err(noncanonical(field));
    }
    if !value[0].is_ascii_alphanumeric()
        || value.iter().copied().any(|byte| {
            !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'_' | b':' | b'/' | b'-')
        })
    {
        return Err(noncanonical(field));
    }
    Ok(())
}

fn validate_compiler_build_id(field: FieldRef<'_>) -> Result<(), FormatError> {
    let value = field.value;
    if value.is_empty()
        || value.len() > MAX_COMPILER_BUILD_ID_BYTES
        || !value[0].is_ascii_alphanumeric()
        || value.iter().copied().skip(1).any(|byte| {
            !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'_' | b'+' | b'@' | b'-')
        })
    {
        return Err(noncanonical(field));
    }
    Ok(())
}

fn require_scalar_count(
    field: FieldRef<'_>,
    minimum: usize,
    maximum: usize,
) -> Result<(), FormatError> {
    let count = str::from_utf8(field.value)
        .map_err(|_| noncanonical(field))?
        .chars()
        .count();
    if (minimum..=maximum).contains(&count) {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_fields(row: RowRef<'_>, tags: &[u16]) -> Result<(), FormatError> {
    if tags.iter().copied().all(|tag| row.has(tag)) {
        Ok(())
    } else {
        Err(row_binding_mismatch())
    }
}

fn forbid_fields(row: RowRef<'_>, tags: impl Iterator<Item = u16>) -> Result<(), FormatError> {
    if tags.into_iter().any(|tag| row.has(tag)) {
        Err(row_binding_mismatch())
    } else {
        Ok(())
    }
}

fn require_u32_inclusive(field: FieldRef<'_>, min: u32, max: u32) -> Result<u32, FormatError> {
    let value = field.u32()?;
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(noncanonical(field))
    }
}

fn require_i32_abs_inclusive(
    field: FieldRef<'_>,
    min_abs: u32,
    max_abs: u32,
) -> Result<i32, FormatError> {
    let value = field.i32()?;
    let abs = value.unsigned_abs();
    if (min_abs..=max_abs).contains(&abs) {
        Ok(value)
    } else {
        Err(noncanonical(field))
    }
}

fn require_f32_inclusive(field: FieldRef<'_>, min: f32, max: f32) -> Result<f32, FormatError> {
    let value = field.f32()?;
    if value.is_finite() && (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(noncanonical(field))
    }
}

fn require_f32_positive_at_most(field: FieldRef<'_>, max: f32) -> Result<f32, FormatError> {
    let value = field.f32()?;
    if value.is_finite() && value > 0.0 && value <= max {
        Ok(value)
    } else {
        Err(noncanonical(field))
    }
}

fn require_heading_f32(field: FieldRef<'_>) -> Result<f32, FormatError> {
    let bits = field.u32()?;
    if bits == HEADING_PLUS_PI_F32_BITS {
        return Err(noncanonical(field));
    }
    let value = f32::from_bits(bits);
    let min = f32::from_bits(HEADING_MINUS_PI_F32_BITS);
    let max = f32::from_bits(HEADING_PLUS_PI_F32_BITS);
    if value.is_finite() && value >= min && value < max {
        Ok(value)
    } else {
        Err(noncanonical(field))
    }
}

fn require_exact_u16(field: FieldRef<'_>, expected: u16) -> Result<(), FormatError> {
    if field.u16()? == expected {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_exact_u32(field: FieldRef<'_>, expected: u32) -> Result<(), FormatError> {
    if field.u32()? == expected {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_exact_u64(field: FieldRef<'_>, expected: u64) -> Result<(), FormatError> {
    if field.u64()? == expected {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_u8_range(field: FieldRef<'_>, minimum: u8, maximum: u8) -> Result<u8, FormatError> {
    let value = field.u8()?;
    if (minimum..=maximum).contains(&value) {
        Ok(value)
    } else {
        Err(unknown(field, u64::from(value)))
    }
}

fn require_u32_greater(field: FieldRef<'_>, lower: u32) -> Result<(), FormatError> {
    if field.u32()? > lower {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_u64_greater(field: FieldRef<'_>, lower: u64) -> Result<(), FormatError> {
    if field.u64()? > lower {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_f32_greater(field: FieldRef<'_>, lower: f32) -> Result<(), FormatError> {
    if field.f32()? > lower {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_all_zero(field: FieldRef<'_>) -> Result<(), FormatError> {
    if field.value.iter().all(|byte| *byte == 0) {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn require_not_all_zero(field: FieldRef<'_>) -> Result<(), FormatError> {
    if field.value.iter().any(|byte| *byte != 0) {
        Ok(())
    } else {
        Err(noncanonical(field))
    }
}

fn noncanonical(field: FieldRef<'_>) -> FormatError {
    FormatError::NonCanonicalValue {
        structure: FormatStructure::FieldValue,
        offset: field.value_offset,
    }
}

fn unknown(field: FieldRef<'_>, code: u64) -> FormatError {
    let _ = field;
    FormatError::UnknownKind {
        structure: FormatStructure::FieldValue,
        code,
    }
}

const fn row_binding_mismatch() -> FormatError {
    FormatError::BindingMismatch {
        structure: FormatStructure::RowFields,
    }
}

const fn table_binding_mismatch() -> FormatError {
    FormatError::BindingMismatch {
        structure: FormatStructure::TableRows,
    }
}

#[cfg(test)]
mod tests {
    use std::boxed::Box;
    use std::vec;
    use std::vec::Vec;

    use laneflow_static_contract::{
        CHUNKED_SECTION_PREAMBLE_BYTE_LENGTH, OBJECT_PREAMBLE_BYTE_LENGTH, PortableFieldPresence,
        PortableFieldSchema, PortableFieldType, PortableRowCardinality, PortableRowSchema,
        SECTION_DIRECTORY_ENTRY_BYTE_LENGTH, TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH,
        portable_object_schema,
    };
    use sha2::{Digest, Sha256};

    use crate::preflight_object_registry;

    use super::*;
    use crate::{FormatErrorClass, FormatLimitConfig};

    fn field_bytes(tag: u16, field_type: PortableFieldType, value: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.push(field_type as u8);
        bytes.push(0);
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value);
        bytes
    }

    fn row_bytes(fields: &[Vec<u8>]) -> Vec<u8> {
        let length = ROW_HEADER_BYTES as usize + fields.iter().map(Vec::len).sum::<usize>();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(length as u64).to_le_bytes());
        bytes.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        for field in fields {
            bytes.extend_from_slice(field);
        }
        bytes
    }

    fn record_value(rows: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for row in rows {
            bytes.extend_from_slice(row);
        }
        bytes
    }

    #[test]
    fn lfps_requires_one_complete_rigid_geometry_on_independent_readback() {
        use PortableFieldType as T;
        let check = |geometry: &[Vec<u8>]| {
            let id = crate::profile_set::vehicle_id(b"fleet", b"car");
            let row = row_bytes(&[
                field_bytes(1, T::Utf8, b"fleet"),
                field_bytes(2, T::StableId128, &id),
                field_bytes(3, T::StableId128, &[3; 16]),
                field_bytes(4, T::U32, &4_150_u32.to_le_bytes()),
                field_bytes(5, T::U32, &10_000_u32.to_le_bytes()),
                field_bytes(6, T::U32, &0_u32.to_le_bytes()),
                field_bytes(7, T::F32, &1_f32.to_le_bytes()),
                field_bytes(8, T::F32, &1_f32.to_le_bytes()),
                field_bytes(9, T::F32, &1_f32.to_le_bytes()),
                field_bytes(10, T::F32, &1_f32.to_le_bytes()),
                field_bytes(11, T::RecordVector, &record_value(geometry)),
                field_bytes(12, T::Utf8, b"car"),
            ]);
            let bytes = encoded_value_object_with_rows(
                PortableObjectKind::ParticipantProfileSet,
                Some((2, 1, vec![row])),
            );
            crate::check_profile_set_input(&bytes, FormatLimits::HARD).map(|_| ())
        };
        let fields = vec![
            field_bytes(1, T::U32, &2_600_u32.to_le_bytes()),
            field_bytes(2, T::U32, &1_601_u32.to_le_bytes()),
            field_bytes(3, T::I32, &390_i32.to_le_bytes()),
            field_bytes(4, T::U32, &0_u32.to_le_bytes()),
            field_bytes(5, T::U32, &1_601_u32.to_le_bytes()),
            field_bytes(6, T::I32, &(-390_i32).to_le_bytes()),
            field_bytes(7, T::I32, &1_100_i32.to_le_bytes()),
            field_bytes(8, T::F32, &0.5_f32.to_le_bytes()),
            field_bytes(9, T::F32, &1_f32.to_le_bytes()),
        ];
        let row = row_bytes(&fields);
        check(std::slice::from_ref(&row)).unwrap();
        let reject = |rows: &[Vec<u8>], expected| {
            assert!(matches!(
                check(rows),
                Err(FormatError::VehicleGeometry { profile: Some(0), field, .. }) if field == expected
            ));
        };
        reject(&[], None);
        reject(&[row.clone(), row], None);
        for i in 0..fields.len() {
            let mut missing = fields.clone();
            missing.remove(i);
            reject(&[row_bytes(&missing)], Some((i + 1) as u16));
        }
        for (tag, bits, expected) in [
            (1, 0, 1),
            (2, 0, 2),
            (2, 1_602, 5),
            (4, 1_551, 1),
            (4, u32::MAX, 4),
            (5, 0, 5),
            (7, (-390_i32) as u32, 7),
            (8, 0x3fc9_0fdb, 8),
            (8, (-0_f32).to_bits(), 8),
            (8, f32::NAN.to_bits(), 8),
            (9, (-1_f32).to_bits(), 9),
            (9, f32::INFINITY.to_bits(), 9),
        ] {
            let mut bad = fields.clone();
            bad[tag - 1][12..].copy_from_slice(&bits.to_le_bytes());
            reject(&[row_bytes(&bad)], Some(expected));
        }
    }

    #[test]
    fn ordinary_paths_reject_borrowing_and_each_present_steering_field() {
        use PortableFieldType as T;
        let check = |borrowed, steering: &[Vec<u8>]| {
            let mut fields = vec![
                field_bytes(4, T::OrdinalVectorU32, &ordinal_value(&[0, 1])),
                field_bytes(7, T::U32, &2000_u32.to_le_bytes()),
                field_bytes(8, T::U32, &4000_u32.to_le_bytes()),
                field_bytes(9, T::U32, &1500_u32.to_le_bytes()),
                field_bytes(10, T::U32, &5000_u32.to_le_bytes()),
                field_bytes(11, T::U8, &[borrowed]),
            ];
            fields.extend_from_slice(steering);
            let mut bindings = DirectBindings {
                minimums: Some(laneflow_static_contract::NetworkVehicleDesign::PASSENGER.minimums),
                ..DirectBindings::default()
            };
            let bytes = row_bytes(&fields);
            let row = parse_test_row(&bytes);
            let result = validate_lfca_row(
                3,
                7,
                row,
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
                &mut bindings,
            );
            if let Err(FormatError::NonCanonicalValue { offset, .. }) = result {
                return Err(row
                    .fields
                    .iter()
                    .flatten()
                    .find(|f| f.value_offset == offset)
                    .map(|f| f.tag));
            }
            result.map_err(|_| None)
        };
        check(0, &[]).unwrap();
        assert!(check(1, &[]).is_err());
        let all = [
            field_bytes(12, T::F64, &2_f64.to_le_bytes()),
            field_bytes(13, T::F64, &1_f64.to_le_bytes()),
            field_bytes(14, T::U32, &1000_u32.to_le_bytes()),
            field_bytes(15, T::U8, &[0]),
        ];
        for extra in &all {
            assert!(check(0, std::slice::from_ref(extra)).is_err());
            assert!(check(1, std::slice::from_ref(extra)).is_err());
        }
        for mark in [0, 1, 2, u8::MAX] {
            assert!(check(mark, &all).is_err());
        }
        assert_eq!(check(1, &all), Err(Some(11)));
        for (index, field) in [
            field_bytes(12, T::F64, &(-1_f64).to_le_bytes()),
            field_bytes(13, T::F64, &(-1_f64).to_le_bytes()),
            field_bytes(14, T::U32, &0_u32.to_le_bytes()),
            field_bytes(15, T::U8, &[2]),
        ]
        .into_iter()
        .enumerate()
        {
            let mut bad = all.clone();
            bad[index] = field;
            assert_eq!(check(1, &bad), Err(Some(12 + index as u16)));
        }
    }

    fn ordinal_value(items: &[u32]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for item in items {
            bytes.extend_from_slice(&item.to_le_bytes());
        }
        bytes
    }

    fn property_value(steps: &[(u8, u16, u16)]) -> Vec<u8> {
        let rows = steps
            .iter()
            .map(|(kind, container, member)| {
                row_bytes(&[
                    field_bytes(1, PortableFieldType::U8, &[*kind]),
                    field_bytes(2, PortableFieldType::U16, &container.to_le_bytes()),
                    field_bytes(3, PortableFieldType::U16, &member.to_le_bytes()),
                ])
            })
            .collect::<Vec<_>>();
        record_value(&rows)
    }

    fn parse_test_row(bytes: &[u8]) -> RowRef<'_> {
        let (row, end) = parse_row(bytes, 0).unwrap();
        assert_eq!(end, bytes.len() as u64);
        row
    }

    fn default_value(
        kind: PortableObjectKind,
        section: u16,
        table: u16,
        field: &PortableFieldSchema,
    ) -> Vec<u8> {
        match field.field_type {
            PortableFieldType::U8 => vec![0],
            PortableFieldType::U16 => {
                let value: u16 = match (kind, section, table, field.tag) {
                    (PortableObjectKind::CanonicalArtifact, 1, 1, 1)
                    | (PortableObjectKind::SourceMap, 1, 1, 3)
                    | (PortableObjectKind::CanonicalPublicationDescriptor, 1, 1, 1) => {
                        CANONICAL_ARTIFACT_FORMAT_VERSION
                    }
                    (PortableObjectKind::CanonicalPublicationDescriptor, 2, 1, 1) => {
                        SOURCE_MAP_FORMAT_VERSION
                    }
                    (PortableObjectKind::CanonicalArtifact, 1, 1, 5)
                    | (PortableObjectKind::CanonicalArtifact, 6, 1, 2) => {
                        CONSTRAINT_CONTRACT_VERSION
                    }
                    (PortableObjectKind::CanonicalArtifact, 1, 1, 6)
                    | (PortableObjectKind::CanonicalArtifact, 6, 1, 1) => {
                        STATIC_EXECUTION_CONTRACT_VERSION
                    }
                    (PortableObjectKind::ParticipantProfileSet, 1, 1, 1) => {
                        laneflow_static_contract::IDENTITY_ENCODING_VERSION
                    }
                    (PortableObjectKind::ParticipantProfileSet, 1, 1, 2)
                    | (PortableObjectKind::CanonicalArtifact, 1, 1, 3) => {
                        IDENTITY_REGISTRY_REVISION
                    }
                    (PortableObjectKind::CanonicalArtifact, 7, 1, 5) => 2,
                    (PortableObjectKind::CanonicalArtifact, 1, 1, 4)
                    | (PortableObjectKind::SourceMap, 1, 1, 1)
                    | (PortableObjectKind::SemanticDiff, 1, 1, 6)
                    | (PortableObjectKind::CanonicalPublicationDescriptor, 1, 1, 2) => {
                        NETWORK_REVISION_DERIVATION_VERSION
                    }
                    (PortableObjectKind::CanonicalArtifact, 1, 1, 2)
                    | (PortableObjectKind::CanonicalArtifact, 7, 1, 2)
                    | (PortableObjectKind::SourceMap, 1, 1, 7)
                    | (PortableObjectKind::CanonicalPublicationDescriptor, 2, 1, 5) => 1,
                    _ => 0,
                };
                value.to_le_bytes().to_vec()
            }
            PortableFieldType::U32 | PortableFieldType::F32 | PortableFieldType::I32 => {
                if matches!(
                    (kind, section, table, field.tag),
                    (PortableObjectKind::CanonicalArtifact, 1, 1, 7)
                        | (PortableObjectKind::SemanticDiff, 1, 1, 12)
                ) {
                    1u32.to_le_bytes().to_vec()
                } else {
                    vec![0; 4]
                }
            }
            PortableFieldType::U64 | PortableFieldType::F64 => {
                let value = match (kind, section, table, field.tag) {
                    (PortableObjectKind::SourceMap, 1, 1, 5)
                    | (PortableObjectKind::SemanticDiff, 1, 1, 9)
                    | (PortableObjectKind::CanonicalPublicationDescriptor, 1, 1, 5)
                    | (PortableObjectKind::CanonicalPublicationDescriptor, 2, 1, 3) => 1_u64,
                    _ => 0,
                };
                value.to_le_bytes().to_vec()
            }
            PortableFieldType::StableId128 => vec![0; 16],
            PortableFieldType::Sha256 => {
                if kind == PortableObjectKind::ParticipantProfileSet {
                    use sha2::Digest;
                    crate::profile_set::profile_set_hash(0).finalize().to_vec()
                } else if kind == PortableObjectKind::CanonicalArtifact
                    && section == 7
                    && field.tag == 4
                {
                    PORTABLE_COMPILE_OPTIONS_DIGEST_V1.to_vec()
                } else if kind == PortableObjectKind::SemanticDiff
                    && section == 1
                    && matches!(field.tag, 7 | 8)
                    || kind == PortableObjectKind::CanonicalPublicationDescriptor
                        && matches!((section, field.tag), (1, 4) | (2, 2))
                {
                    vec![0x11; 32]
                } else {
                    vec![0; 32]
                }
            }
            PortableFieldType::Utf8 => match (kind, section, table, field.tag) {
                (PortableObjectKind::CanonicalPublicationDescriptor, 3, 1, 3..=4) => {
                    object_key([0x11; 32])
                }
                _ => b"build-v1".to_vec(),
            },
            PortableFieldType::Bytes => Vec::new(),
            PortableFieldType::OrdinalVectorU32 | PortableFieldType::RecordVector => {
                0_u32.to_le_bytes().to_vec()
            }
        }
    }

    fn schema_row_bytes(
        kind: PortableObjectKind,
        section: u16,
        table: u16,
        schema: &PortableRowSchema,
    ) -> Vec<u8> {
        let fields = schema
            .fields
            .iter()
            .filter(|field| field.presence == PortableFieldPresence::Required)
            .map(|field| {
                field_bytes(
                    field.tag,
                    field.field_type,
                    &default_value(kind, section, table, field),
                )
            })
            .collect::<Vec<_>>();
        row_bytes(&fields)
    }

    fn spatial_configuration_change_row(change_kind: u8) -> Vec<u8> {
        let mut fields = vec![field_bytes(1, PortableFieldType::U8, &[change_kind])];
        if change_kind == 1 {
            fields.push(field_bytes(2, PortableFieldType::Bytes, &[0]));
        }
        fields.push(field_bytes(3, PortableFieldType::Bytes, &[1]));
        row_bytes(&fields)
    }

    fn encoded_section(kind: PortableObjectKind, tables: Vec<Vec<u8>>) -> Vec<u8> {
        if kind == PortableObjectKind::CanonicalPublicationDescriptor {
            assert_eq!(tables.len(), 1);
            return tables.into_iter().next().unwrap();
        }

        let tables = tables
            .into_iter()
            .filter(|table| u32::from_le_bytes(table[4..8].try_into().unwrap()) != 0)
            .collect::<Vec<_>>();
        let chunk_count = u32::try_from(tables.len()).unwrap();
        let directory_length = CHUNKED_SECTION_PREAMBLE_BYTE_LENGTH
            + u64::from(chunk_count) * TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH;
        let mut bytes = vec![0_u8; usize::try_from(directory_length).unwrap()];
        bytes[0..4].copy_from_slice(&chunk_count.to_le_bytes());
        bytes[4..6]
            .copy_from_slice(&(TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH as u16).to_le_bytes());
        bytes[8..16].copy_from_slice(&directory_length.to_le_bytes());
        let mut chunk_offset = directory_length;
        for (ordinal, table) in tables.into_iter().enumerate() {
            let entry = CHUNKED_SECTION_PREAMBLE_BYTE_LENGTH as usize
                + ordinal * TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH as usize;
            let table_kind = u16::from_le_bytes(table[0..2].try_into().unwrap());
            let row_count = u32::from_le_bytes(table[4..8].try_into().unwrap());
            bytes[entry..entry + 2].copy_from_slice(&table_kind.to_le_bytes());
            bytes[entry + 2..entry + 4].copy_from_slice(&1_u16.to_le_bytes());
            bytes[entry + 12..entry + 16].copy_from_slice(&row_count.to_le_bytes());
            bytes[entry + 24..entry + 32].copy_from_slice(&chunk_offset.to_le_bytes());
            bytes[entry + 32..entry + 40].copy_from_slice(&(table.len() as u64).to_le_bytes());
            bytes[entry + 40..entry + 72].copy_from_slice(&Sha256::digest(&table));
            chunk_offset += table.len() as u64;
            bytes.extend_from_slice(&table);
        }
        bytes
    }

    fn encoded_value_object(kind: PortableObjectKind) -> Vec<u8> {
        encoded_value_object_with_rows(kind, None)
    }

    fn encoded_value_object_with_rows(
        kind: PortableObjectKind,
        replacement: Option<(u16, u16, Vec<Vec<u8>>)>,
    ) -> Vec<u8> {
        let schema = portable_object_schema(kind);
        let sections = schema
            .sections
            .iter()
            .map(|section| {
                let mut tables = Vec::new();
                for table in section.tables {
                    let rows = if let Some((_, _, rows)) = replacement
                        .as_ref()
                        .filter(|(s, t, _)| *s == section.kind && *t == table.kind)
                    {
                        rows.clone()
                    } else if kind == PortableObjectKind::ParticipantProfileSet
                        && section.kind == 1
                        && let Some((2, 1, vehicles)) = &replacement
                    {
                        // 独立构造的反例也要匹配配置集标识，不能因封装失配提前被拒。
                        let mut hash = crate::profile_set::profile_set_hash(vehicles.len() as u32);
                        for row in vehicles {
                            hash.update(row);
                        }
                        use PortableFieldType as T;
                        vec![row_bytes(&[
                            field_bytes(
                                1,
                                T::U16,
                                &laneflow_static_contract::IDENTITY_ENCODING_VERSION.to_le_bytes(),
                            ),
                            field_bytes(2, T::U16, &IDENTITY_REGISTRY_REVISION.to_le_bytes()),
                            field_bytes(3, T::Sha256, &hash.finalize()),
                        ])]
                    } else if table.cardinality == PortableRowCardinality::ExactlyOne {
                        vec![schema_row_bytes(kind, section.kind, table.kind, table.row)]
                    } else if kind == PortableObjectKind::SemanticDiff
                        && section.kind == 6
                        && table.kind == 1
                    {
                        vec![spatial_configuration_change_row(0)]
                    } else {
                        Vec::new()
                    };
                    let rows_length = rows.iter().map(Vec::len).sum::<usize>();
                    let mut bytes = Vec::new();
                    bytes.extend_from_slice(&table.kind.to_le_bytes());
                    bytes.extend_from_slice(&1_u16.to_le_bytes());
                    bytes.extend_from_slice(&(rows.len() as u32).to_le_bytes());
                    bytes.extend_from_slice(&(rows_length as u64).to_le_bytes());
                    for row in rows {
                        bytes.extend_from_slice(&row);
                    }
                    tables.push(bytes);
                }
                encoded_section(kind, tables)
            })
            .collect::<Vec<_>>();
        let total = sections
            .iter()
            .map(Vec::len)
            .try_fold(kind.first_section_offset(), |total, length| {
                total.checked_add(length as u64)
            })
            .unwrap();
        let mut bytes = vec![0_u8; kind.first_section_offset() as usize];
        bytes[0..4].copy_from_slice(&kind.magic());
        bytes[4..6].copy_from_slice(&kind.format_version().to_le_bytes());
        bytes[6..8].copy_from_slice(&OBJECT_PREAMBLE_BYTE_LENGTH.to_le_bytes());
        bytes[12..16].copy_from_slice(&kind.section_count().to_le_bytes());
        bytes[16..24].copy_from_slice(&u64::from(OBJECT_PREAMBLE_BYTE_LENGTH).to_le_bytes());
        bytes[24..32].copy_from_slice(&total.to_le_bytes());
        let mut section_offset = kind.first_section_offset();
        for (ordinal, section) in sections.iter().enumerate() {
            let entry = usize::from(OBJECT_PREAMBLE_BYTE_LENGTH)
                + ordinal * SECTION_DIRECTORY_ENTRY_BYTE_LENGTH as usize;
            bytes[entry..entry + 2]
                .copy_from_slice(&u16::try_from(ordinal + 1).unwrap().to_le_bytes());
            bytes[entry + 2..entry + 4]
                .copy_from_slice(&kind.section_format_version().to_le_bytes());
            bytes[entry + 8..entry + 16].copy_from_slice(&section_offset.to_le_bytes());
            bytes[entry + 16..entry + 24].copy_from_slice(&(section.len() as u64).to_le_bytes());
            section_offset += section.len() as u64;
            bytes.extend_from_slice(section);
        }
        bytes
    }

    fn object_key(digest: [u8; 32]) -> Vec<u8> {
        let mut key = b"sha256/".to_vec();
        for byte in digest {
            key.push(hex_lower(byte >> 4));
            key.push(hex_lower(byte & 0x0f));
        }
        key
    }

    #[test]
    fn every_object_kind_reaches_the_value_checked_capability() {
        for kind in PortableObjectKind::ALL {
            let bytes = encoded_value_object(kind);
            let checked =
                preflight_object_values(&bytes, kind, FormatLimits::HARD).unwrap_or_else(|error| {
                    panic!("{kind:?} rejected generated value fixture: {error:?}")
                });
            assert_eq!(checked.kind(), kind);
            assert_eq!(checked.bytes(), bytes);
            assert_eq!(checked.registry_view().bytes(), bytes);
        }
    }

    #[test]
    fn registry_capability_preserves_the_callers_limits() {
        let kind = PortableObjectKind::CanonicalArtifact;
        let bytes = encoded_value_object(kind);
        let mut config = FormatLimitConfig::HARD;
        config.max_identity_ascii_bytes = 0;
        let limits = FormatLimits::try_new(config).unwrap();
        let registry = preflight_object_registry(&bytes, kind, limits).unwrap();
        assert_eq!(registry.limits(), limits);
    }

    #[test]
    fn lfca_rejects_a_vehicle_profile_in_the_network_identity_table() {
        use PortableFieldType as T;
        let vehicle = row_bytes(&[
            field_bytes(1, T::U16, &20_u16.to_le_bytes()),
            field_bytes(2, T::U32, &0_u32.to_le_bytes()),
            field_bytes(3, T::StableId128, &[1; 16]),
            field_bytes(4, T::RecordVector, &record_value(&[])),
        ]);
        let kind = PortableObjectKind::CanonicalArtifact;
        let bytes = encoded_value_object_with_rows(kind, Some((2, 1, vec![vehicle])));
        preflight_object_registry(&bytes, kind, FormatLimits::HARD).unwrap();
        assert_eq!(
            preflight_object_values(&bytes, kind, FormatLimits::HARD)
                .unwrap_err()
                .class(),
            FormatErrorClass::UnknownKind
        );
    }

    #[test]
    fn identity_fields_reject_unknown_tags_wrong_encoding_and_invalid_tokens() {
        let valid = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &5_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, b"edge-a"),
        ]);
        validate_identity_field(parse_test_row(&valid), FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES)
            .unwrap();

        let unknown_tag = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &36_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, b"edge-a"),
        ]);
        assert_eq!(
            validate_identity_field(
                parse_test_row(&unknown_tag),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::UnknownKind
        );

        let zero_tag = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &0_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, b"edge-a"),
        ]);
        assert_eq!(
            validate_identity_field(
                parse_test_row(&zero_tag),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::UnknownKind
        );

        let wrong_stable_id = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &11_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, &[0x11; 15]),
        ]);
        assert_eq!(
            validate_identity_field(
                parse_test_row(&wrong_stable_id),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::LengthMismatch
        );

        let invalid_token = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &5_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, b"-edge"),
        ]);
        assert_eq!(
            validate_identity_field(
                parse_test_row(&invalid_token),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::NonCanonicalValue
        );

        assert_eq!(
            validate_identity_field(parse_test_row(&valid), 5),
            Err(FormatError::LimitExceeded {
                dimension: LimitDimension::IdentityAsciiBytes,
                actual: 6,
                limit: 5,
            })
        );

        let at_ascii_limit = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &5_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, &[b'a'; 53]),
        ]);
        validate_identity_field(
            parse_test_row(&at_ascii_limit),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
        )
        .unwrap();
        let over_ascii_limit = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &5_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, &[b'a'; 54]),
        ]);
        assert_eq!(
            validate_identity_field(
                parse_test_row(&over_ascii_limit),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::LimitExceeded
        );
        assert_eq!(
            validate_identity_field(parse_test_row(&at_ascii_limit), 52),
            Err(FormatError::LimitExceeded {
                dimension: LimitDimension::IdentityAsciiBytes,
                actual: 53,
                limit: 52,
            })
        );

        let identity_field = |tags: &[u16]| {
            let rows = tags
                .iter()
                .map(|tag| {
                    row_bytes(&[
                        field_bytes(1, PortableFieldType::U16, &tag.to_le_bytes()),
                        field_bytes(2, PortableFieldType::Bytes, b"edge-a"),
                    ])
                })
                .collect::<Vec<_>>();
            row_bytes(&[field_bytes(
                4,
                PortableFieldType::RecordVector,
                &record_value(&rows),
            )])
        };
        for (kind, key_tag) in [
            (EntityKind::LaneEdge, 5),
            (EntityKind::RightOfWayPolicySet, 35),
        ] {
            let exact = identity_field(&[1, key_tag]);
            validate_identity_fields(
                kind,
                parse_test_row(&exact).required(4).unwrap(),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap();
            for tags in [&[1_u16][..], &[key_tag, 1][..], &[1, key_tag, key_tag][..]] {
                let invalid = identity_field(tags);
                assert_eq!(
                    validate_identity_fields(
                        kind,
                        parse_test_row(&invalid).required(4).unwrap(),
                        FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
                    )
                    .unwrap_err()
                    .class(),
                    FormatErrorClass::BindingMismatch
                );
            }
        }
    }

    #[test]
    fn identity_ascii_limit_is_scoped_to_identity_values() {
        let facility_band = row_bytes(&[field_bytes(4, PortableFieldType::Utf8, b"plantingStrip")]);
        validate_lfca_row(
            3,
            17,
            parse_test_row(&facility_band),
            1,
            &mut DirectBindings::default(),
        )
        .unwrap();

        let source_document = row_bytes(&[
            field_bytes(3, PortableFieldType::Utf8, b"document-key"),
            field_bytes(5, PortableFieldType::U32, &1_u32.to_le_bytes()),
        ]);
        validate_lfsm_row(2, 2, parse_test_row(&source_document), 1).unwrap();

        let identity = row_bytes(&[
            field_bytes(1, PortableFieldType::U16, &5_u16.to_le_bytes()),
            field_bytes(2, PortableFieldType::Bytes, b"edge-a"),
        ]);
        assert_eq!(
            validate_identity_field(parse_test_row(&identity), 1),
            Err(FormatError::LimitExceeded {
                dimension: LimitDimension::IdentityAsciiBytes,
                actual: 6,
                limit: 1,
            })
        );
    }

    #[test]
    fn access_regulation_is_optional_singleton_before_shared_network_revision() {
        use PortableFieldType::{I32, OrdinalVectorU32, RecordVector, StableId128, U8, U32, Utf8};
        let regulation = |jurisdiction: &[u8], version: &[u8]| {
            row_bytes(&[
                field_bytes(1, Utf8, jurisdiction),
                field_bytes(2, Utf8, version),
            ])
        };
        let first = regulation(b"engineering", b"fixture-1");
        for (records, valid) in [
            (None, true),
            (Some(vec![]), false),
            (Some(vec![first.clone()]), true),
            (Some(vec![first.clone(), first.clone()]), false),
            (
                Some(vec![
                    first.clone(),
                    regulation(b"engineering", b"fixture-2"),
                ]),
                false,
            ),
            (
                Some(vec![first.clone(), regulation(b"other", b"fixture-1")]),
                false,
            ),
        ] {
            let mut fields = vec![
                field_bytes(1, U32, &0_u32.to_le_bytes()),
                field_bytes(2, StableId128, &[0; 16]),
                field_bytes(3, U8, &[0]),
                field_bytes(4, U32, &0_u32.to_le_bytes()),
                field_bytes(5, U8, &[1]),
                field_bytes(6, OrdinalVectorU32, &ordinal_value(&[0])),
            ];
            if let Some(records) = records {
                fields.push(field_bytes(7, RecordVector, &record_value(&records)));
            }
            fields.push(field_bytes(8, I32, &0_i32.to_le_bytes()));
            let kind = PortableObjectKind::CanonicalArtifact;
            let bytes =
                encoded_value_object_with_rows(kind, Some((3, 19, vec![row_bytes(&fields)])));
            // record-vector 在结构层允许多个嵌套行；随后必须由值域层拒绝非单例。
            preflight_object_registry(&bytes, kind, FormatLimits::HARD).unwrap();
            let result = preflight_object_values(&bytes, kind, FormatLimits::HARD);
            if valid {
                result.unwrap();
            } else {
                assert_eq!(
                    result.unwrap_err().class(),
                    FormatErrorClass::BindingMismatch
                );
                // 正式共享静态路网构建入口所需的不可伪造输入能力也无法取得。
                assert!(matches!(
                    crate::check_canonical_network_input(bytes.as_slice(), FormatLimits::HARD),
                    Err(crate::CanonicalNetworkInputError::Format(error))
                        if error.class() == FormatErrorClass::BindingMismatch
                ));
            }
        }
    }

    fn policy_row(table: u16, policy: u32, key: &[u8]) -> Vec<Vec<u8>> {
        use PortableFieldType::{I32, OrdinalVectorU32, RecordVector, U8, U32, U64, Utf8};
        let mut fields = vec![
            field_bytes(1, U32, &policy.to_le_bytes()),
            field_bytes(2, Utf8, key),
        ];
        match table {
            2 => fields.push(field_bytes(3, Utf8, b"fixture:policy-v1")),
            3 => {
                fields.push(field_bytes(3, Utf8, b"parameters-v1"));
                for (tag, value) in [(4, 0_u64), (5, 1), (6, u64::MAX)] {
                    fields.push(field_bytes(tag, U64, &value.to_le_bytes()));
                }
            }
            4 => fields.extend([
                field_bytes(3, U32, &0_u32.to_le_bytes()),
                field_bytes(5, I32, &i32::MIN.to_le_bytes()),
                field_bytes(6, OrdinalVectorU32, &ordinal_value(&[])),
                field_bytes(8, RecordVector, &record_value(&[])),
            ]),
            5 => fields.extend([
                field_bytes(3, U32, &0_u32.to_le_bytes()),
                field_bytes(5, U8, &[5]),
                field_bytes(6, U8, &[2]),
                field_bytes(7, RecordVector, &record_value(&[])),
            ]),
            _ => panic!("not a policy member table"),
        }
        fields
    }

    #[test]
    fn policy_members_are_ordered_by_owner_then_local_key() {
        let kind = PortableObjectKind::CanonicalArtifact;
        for table in 2..=5 {
            for (keys, valid) in [
                ([(0, b"a"), (0, b"b"), (1, b"a")], true),
                ([(0, b"a"), (0, b"a"), (1, b"a")], false),
                ([(0, b"b"), (0, b"a"), (1, b"a")], false),
                ([(1, b"a"), (0, b"b"), (1, b"b")], false),
            ] {
                let rows = keys
                    .into_iter()
                    .map(|(owner, key)| row_bytes(&policy_row(table, owner, key)))
                    .collect();
                let bytes = encoded_value_object_with_rows(kind, Some((4, table, rows)));
                preflight_object_registry(&bytes, kind, FormatLimits::HARD).unwrap();
                assert_eq!(
                    preflight_object_values(&bytes, kind, FormatLimits::HARD).is_ok(),
                    valid
                );
            }
        }
    }

    #[test]
    fn policy_entity_and_movement_direction_values_are_closed() {
        use PortableFieldType::{OrdinalVectorU32, StableId128, U8, U32, Utf8};
        let kind = PortableObjectKind::CanonicalArtifact;
        for (ordinal, jurisdiction, valid) in
            [(0_u32, "CN", true), (1, "CN", false), (0, "", false)]
        {
            let row = row_bytes(&[
                field_bytes(1, U32, &ordinal.to_le_bytes()),
                field_bytes(2, StableId128, &[0; 16]),
                field_bytes(3, Utf8, jurisdiction.as_bytes()),
                field_bytes(4, Utf8, b"fixture-v1"),
            ]);
            let bytes = encoded_value_object_with_rows(kind, Some((3, 24, vec![row])));
            assert_eq!(
                preflight_object_values(&bytes, kind, FormatLimits::HARD).is_ok(),
                valid
            );
        }
        for (direction, valid) in [
            (None, true),
            (Some(0), true),
            (Some(3), true),
            (Some(4), false),
        ] {
            let mut fields = vec![
                field_bytes(1, U32, &0_u32.to_le_bytes()),
                field_bytes(2, StableId128, &[0; 16]),
                field_bytes(3, U32, &0_u32.to_le_bytes()),
                field_bytes(4, Utf8, b"entry"),
                field_bytes(5, Utf8, b"exit"),
                field_bytes(6, OrdinalVectorU32, &ordinal_value(&[0])),
            ];
            if let Some(direction) = direction {
                fields.push(field_bytes(7, U8, &[direction]));
            }
            let bytes =
                encoded_value_object_with_rows(kind, Some((3, 6, vec![row_bytes(&fields)])));
            assert_eq!(
                preflight_object_values(&bytes, kind, FormatLimits::HARD).is_ok(),
                valid
            );
        }
    }

    #[test]
    fn policy_rule_classes_and_gap_presence_have_no_implicit_defaults() {
        use PortableFieldType::{OrdinalVectorU32, Utf8};
        for table in [4, 5] {
            for (classes, valid) in [(&[][..], false), (&[0, 2][..], true), (&[2, 0][..], true)] {
                let mut fields = policy_row(table, 0, b"rule");
                fields.insert(3, field_bytes(4, OrdinalVectorU32, &ordinal_value(classes)));
                assert_eq!(
                    validate_policy_member(table, parse_test_row(&row_bytes(&fields))).is_ok(),
                    valid
                );
            }
        }
        for (yield_to, gap, valid) in [
            (&[][..], None, true),
            (&[][..], Some(b"gap".as_slice()), false),
            (&[1, 3][..], None, false),
            (&[1, 3][..], Some(b"gap".as_slice()), true),
            (&[3, 1][..], Some(b"gap".as_slice()), true),
            (&[1][..], Some(b"".as_slice()), false),
        ] {
            let mut fields = policy_row(4, 0, b"rule");
            fields[4] = field_bytes(6, OrdinalVectorU32, &ordinal_value(yield_to));
            if let Some(key) = gap {
                fields.insert(5, field_bytes(7, Utf8, key));
            }
            assert_eq!(
                validate_policy_member(4, parse_test_row(&row_bytes(&fields))).is_ok(),
                valid
            );
        }
    }

    #[test]
    fn policy_keys_evidence_and_enums_reject_invalid_declarations() {
        use PortableFieldType::{RecordVector, U8, Utf8};
        for key in [b"".as_slice(), b"bad key", b"-bad", &[b'a'; 54]] {
            for table in 2..=5 {
                assert!(
                    validate_policy_member(
                        table,
                        parse_test_row(&row_bytes(&policy_row(table, 0, key)))
                    )
                    .is_err()
                );
            }
        }
        for table in [2, 3] {
            let mut fields = policy_row(table, 0, &[b'a'; 53]);
            validate_policy_member(table, parse_test_row(&row_bytes(&fields))).unwrap();
            fields[2] = field_bytes(3, Utf8, b"");
            assert!(validate_policy_member(table, parse_test_row(&row_bytes(&fields))).is_err());
        }
        for table in [4, 5] {
            for (keys, valid) in [
                (&[b"a", b"b"][..], true),
                (&[b"a", b"a"][..], false),
                (&[b"b", b"a"][..], false),
            ] {
                let evidence = keys
                    .iter()
                    .map(|key| row_bytes(&[field_bytes(1, Utf8, *key)]))
                    .collect::<Vec<_>>();
                let mut fields = policy_row(table, 0, b"rule");
                *fields.last_mut().unwrap() = field_bytes(
                    if table == 4 { 8 } else { 7 },
                    RecordVector,
                    &record_value(&evidence),
                );
                assert_eq!(
                    validate_policy_member(table, parse_test_row(&row_bytes(&fields))).is_ok(),
                    valid
                );
            }
        }
        for (interpretation, prohibition, valid) in
            [(0, 0, true), (5, 2, true), (6, 0, false), (0, 3, false)]
        {
            let mut fields = policy_row(5, 0, b"rule");
            fields[3] = field_bytes(5, U8, &[interpretation]);
            fields[4] = field_bytes(6, U8, &[prohibition]);
            assert_eq!(
                validate_policy_member(5, parse_test_row(&row_bytes(&fields))).is_ok(),
                valid
            );
        }
    }

    #[test]
    fn canonical_entity_vector_cardinalities_fail_closed() {
        let road_section = |lanes: &[u32]| {
            row_bytes(&[
                field_bytes(4, PortableFieldType::Utf8, b"motorLane"),
                field_bytes(
                    5,
                    PortableFieldType::OrdinalVectorU32,
                    &ordinal_value(lanes),
                ),
            ])
        };
        assert_eq!(
            validate_lfca_row(
                3,
                2,
                parse_test_row(&road_section(&[])),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
                &mut DirectBindings::default(),
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
        validate_lfca_row(
            3,
            2,
            parse_test_row(&road_section(&[0])),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            &mut DirectBindings::default(),
        )
        .unwrap();

        let maneuver_path = |edges: &[u32]| {
            row_bytes(&[
                field_bytes(
                    4,
                    PortableFieldType::OrdinalVectorU32,
                    &ordinal_value(edges),
                ),
                field_bytes(7, PortableFieldType::U32, &2000_u32.to_le_bytes()),
                field_bytes(8, PortableFieldType::U32, &4000_u32.to_le_bytes()),
                field_bytes(9, PortableFieldType::U32, &1500_u32.to_le_bytes()),
                field_bytes(10, PortableFieldType::U32, &5000_u32.to_le_bytes()),
                field_bytes(11, PortableFieldType::U8, &[0]),
            ])
        };
        assert_eq!(
            validate_lfca_row(
                3,
                7,
                parse_test_row(&maneuver_path(&[0])),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
                &mut DirectBindings::default(),
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
        validate_lfca_row(
            3,
            7,
            parse_test_row(&maneuver_path(&[0, 1])),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            &mut DirectBindings {
                minimums: Some(laneflow_static_contract::NetworkVehicleDesign::PASSENGER.minimums),
                ..Default::default()
            },
        )
        .unwrap();

        let unknown_kind = row_bytes(&[field_bytes(
            1,
            PortableFieldType::U16,
            &25_u16.to_le_bytes(),
        )]);
        assert_eq!(
            require_entity_kind(parse_test_row(&unknown_kind).required(1).unwrap())
                .unwrap_err()
                .class(),
            FormatErrorClass::UnknownKind
        );
        assert_eq!(laneflow_static_contract::EntityKind::from_code(25), None);
        assert_eq!(laneflow_static_contract::FieldTag::from_code(36), None);
    }

    #[test]
    fn parking_facility_capacity_and_virtual_anchor_shape_fail_closed() {
        let anchor = |progress: u32| {
            row_bytes(&[
                field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(2, PortableFieldType::U32, &progress.to_le_bytes()),
            ])
        };
        let facility = |spaces: &[u32], capacity: u32, entries: &[Vec<u8>], exits: &[Vec<u8>]| {
            row_bytes(&[
                field_bytes(
                    3,
                    PortableFieldType::OrdinalVectorU32,
                    &ordinal_value(spaces),
                ),
                field_bytes(4, PortableFieldType::U32, &capacity.to_le_bytes()),
                field_bytes(5, PortableFieldType::RecordVector, &record_value(entries)),
                field_bytes(6, PortableFieldType::RecordVector, &record_value(exits)),
            ])
        };

        for valid in [
            facility(&[0], 0, &[], &[]),
            facility(&[], 1, &[anchor(1)], &[anchor(2)]),
            facility(&[0], 1, &[anchor(1)], &[anchor(2)]),
        ] {
            validate_parking_facility(parse_test_row(&valid)).unwrap();
        }
        for invalid in [
            facility(&[], 0, &[], &[]),
            facility(&[0], 0, &[anchor(1)], &[]),
            facility(&[], 1, &[], &[anchor(2)]),
            facility(&[], 1, &[anchor(0)], &[anchor(2)]),
        ] {
            assert_eq!(
                validate_parking_facility(parse_test_row(&invalid))
                    .unwrap_err()
                    .class(),
                if invalid == facility(&[], 1, &[anchor(0)], &[anchor(2)]) {
                    FormatErrorClass::NonCanonicalValue
                } else {
                    FormatErrorClass::BindingMismatch
                }
            );
        }
    }

    #[test]
    fn passage_lookup_uses_referenced_path_across_sparse_positions() {
        use PortableFieldType::{OrdinalVectorU32, RecordVector, StableId128, U8, U32};
        let kind = PortableObjectKind::CanonicalArtifact;
        let number = |tag, value: u32| field_bytes(tag, U32, &value.to_le_bytes());
        let path = |ordinal| {
            row_bytes(&[
                number(1, ordinal),
                field_bytes(2, StableId128, &[1; 16]),
                number(3, 0),
                field_bytes(4, OrdinalVectorU32, &0_u32.to_le_bytes()),
                field_bytes(5, OrdinalVectorU32, &0_u32.to_le_bytes()),
                field_bytes(6, OrdinalVectorU32, &0_u32.to_le_bytes()),
                number(7, 2000 + ordinal),
                number(8, 4000),
                number(9, 1500),
                number(10, 5000),
                field_bytes(11, U8, &[0]),
            ])
        };
        let stream = |ordinal, width| {
            let passage = row_bytes(&[
                number(1, 0),
                field_bytes(2, U8, &[0]),
                number(3, 0),
                field_bytes(5, U8, &[1]),
                number(6, 1),
                number(8, width),
                number(9, 1),
                number(10, 4000),
                number(11, 0),
                number(12, 1500),
                field_bytes(13, U8, &[1]),
            ]);
            row_bytes(&[
                number(1, 0),
                field_bytes(2, StableId128, &[1; 16]),
                number(3, 0),
                number(4, ordinal),
                field_bytes(5, RecordVector, &record_value(&[passage])),
            ])
        };
        // 1025 行产生步长 3。覆盖末段不足三行、跨段倒序、重复引用及首个越界值。
        let paths =
            encoded_value_object_with_rows(kind, Some((3, 7, (0..1025).map(path).collect())));
        let path_view = preflight_object_registry(&paths, kind, FormatLimits::HARD)
            .unwrap()
            .section(2)
            .unwrap()
            .table(6)
            .unwrap();
        let check = |rows| {
            let bytes = encoded_value_object_with_rows(kind, Some((3, 23, rows)));
            let streams = preflight_object_registry(&bytes, kind, FormatLimits::HARD)
                .unwrap()
                .section(2)
                .unwrap()
                .table(21)
                .unwrap();
            validate_passage_ranges(
                path_view,
                streams,
                laneflow_static_contract::NetworkVehicleDesign::PASSENGER.minimums,
            )
        };
        check(
            [1024, 3, 2, 0, 1023, 3]
                .map(|i| stream(i, 2000 + i))
                .to_vec(),
        )
        .unwrap();
        for ordinal in [0, 2, 3, 1023, 1024] {
            assert!(matches!(
                check(vec![stream(ordinal, 1999 + ordinal)]),
                Err(FormatError::InsufficientPassageCoverage {path, zone: 0, violation})
                    if path == ordinal && violation.actual_mm == u64::from(2000 + ordinal)
                        && violation.bound_mm == u64::from(1999 + ordinal)
            ));
        }
        assert_eq!(
            check(vec![stream(1025, u32::MAX)]),
            Err(row_binding_mismatch())
        );
    }

    #[test]
    fn participant_stream_anchor_variants_fail_closed() {
        let passage = |entry_kind: u8,
                       entry_progress: Option<u32>,
                       exit_kind: u8,
                       exit_progress: Option<u32>| {
            let mut fields = vec![
                field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(2, PortableFieldType::U8, &[entry_kind]),
                field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(5, PortableFieldType::U8, &[exit_kind]),
                field_bytes(6, PortableFieldType::U32, &1_u32.to_le_bytes()),
                field_bytes(8, PortableFieldType::U32, &2000_u32.to_le_bytes()),
                field_bytes(9, PortableFieldType::U32, &1_u32.to_le_bytes()),
                field_bytes(10, PortableFieldType::U32, &4000_u32.to_le_bytes()),
                field_bytes(11, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(12, PortableFieldType::U32, &1500_u32.to_le_bytes()),
                field_bytes(13, PortableFieldType::U8, &[1]),
            ];
            if let Some(progress) = entry_progress {
                fields.push(field_bytes(
                    4,
                    PortableFieldType::U32,
                    &progress.to_le_bytes(),
                ));
            }
            if let Some(progress) = exit_progress {
                fields.push(field_bytes(
                    7,
                    PortableFieldType::U32,
                    &progress.to_le_bytes(),
                ));
            }
            fields.sort_by_key(|field| u16::from_le_bytes(field[0..2].try_into().unwrap()));
            row_bytes(&fields)
        };
        let stream = |passages: &[Vec<u8>]| {
            row_bytes(&[field_bytes(
                5,
                PortableFieldType::RecordVector,
                &record_value(passages),
            )])
        };

        let mut bindings = DirectBindings {
            minimums: Some(laneflow_static_contract::NetworkVehicleDesign::PASSENGER.minimums),
            ..Default::default()
        };
        validate_participant_stream(
            parse_test_row(&stream(&[passage(0, None, 2, Some(1))])),
            &mut bindings,
        )
        .unwrap();
        for invalid in [
            stream(&[]),
            stream(&[passage(0, Some(1), 1, None)]),
            stream(&[passage(2, None, 1, None)]),
            stream(&[passage(2, Some(0), 1, None)]),
        ] {
            assert!(validate_participant_stream(parse_test_row(&invalid), &mut bindings).is_err());
        }
    }

    #[test]
    fn direct_versions_build_ids_and_profile_presence_fail_closed() {
        let valid_build = row_bytes(&[field_bytes(
            1,
            PortableFieldType::Utf8,
            b"compiler.v1+ci@main",
        )]);
        validate_compiler_build_id(parse_test_row(&valid_build).required(1).unwrap()).unwrap();
        for invalid in [b"-compiler".as_slice(), b"compiler/path".as_slice()] {
            let row = row_bytes(&[field_bytes(1, PortableFieldType::Utf8, invalid)]);
            assert_eq!(
                validate_compiler_build_id(parse_test_row(&row).required(1).unwrap())
                    .unwrap_err()
                    .class(),
                FormatErrorClass::NonCanonicalValue
            );
        }

        let invalid_publisher = row_bytes(&[field_bytes(1, PortableFieldType::U8, &[3])]);
        assert_eq!(
            validate_lfcp_row(
                3,
                parse_test_row(&invalid_publisher),
                &mut DirectBindings::default()
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::UnknownKind
        );

        let mut bindings = DirectBindings::default();
        let spatial = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[1]),
            field_bytes(2, PortableFieldType::U8, &[1]),
        ]);
        validate_lfca_row(
            5,
            1,
            parse_test_row(&spatial),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            &mut bindings,
        )
        .unwrap();
        let provenance = row_bytes(&[
            field_bytes(1, PortableFieldType::Utf8, b"compiler-v1"),
            field_bytes(2, PortableFieldType::U16, &1_u16.to_le_bytes()),
            field_bytes(3, PortableFieldType::Sha256, &[1; 32]),
            field_bytes(
                4,
                PortableFieldType::Sha256,
                &PORTABLE_COMPILE_OPTIONS_DIGEST_V1,
            ),
            field_bytes(5, PortableFieldType::U16, &2_u16.to_le_bytes()),
            field_bytes(6, PortableFieldType::U8, &[0]),
        ]);
        assert_eq!(
            validate_lfca_row(
                7,
                1,
                parse_test_row(&provenance),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
                &mut bindings,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
    }

    #[test]
    fn spatial_presence_and_geometry_cardinality_fail_closed() {
        let point = || {
            row_bytes(&[
                field_bytes(1, PortableFieldType::F32, &0.0_f32.to_bits().to_le_bytes()),
                field_bytes(2, PortableFieldType::F32, &0.0_f32.to_bits().to_le_bytes()),
                field_bytes(3, PortableFieldType::F32, &0.0_f32.to_bits().to_le_bytes()),
            ])
        };
        let segment = || {
            row_bytes(&[
                field_bytes(1, PortableFieldType::F32, &0.2_f32.to_bits().to_le_bytes()),
                field_bytes(2, PortableFieldType::F32, &0.2_f32.to_bits().to_le_bytes()),
            ])
        };
        let geometry = |points: &[Vec<u8>], segments: &[Vec<u8>], applies: u8| {
            row_bytes(&[
                field_bytes(3, PortableFieldType::F32, &0.2_f32.to_bits().to_le_bytes()),
                field_bytes(4, PortableFieldType::RecordVector, &record_value(points)),
                field_bytes(5, PortableFieldType::RecordVector, &record_value(segments)),
                field_bytes(6, PortableFieldType::U8, &[applies]),
            ])
        };

        for invalid in [
            geometry(&[], &[], 0),
            geometry(&[point()], &[], 0),
            geometry(&[point(), point()], &[], 0),
        ] {
            let row = parse_test_row(&invalid);
            assert_eq!(
                validate_geometry_rows(row.required(4).unwrap(), Some(row.required(5).unwrap()))
                    .unwrap_err()
                    .class(),
                FormatErrorClass::BindingMismatch
            );
        }
        let valid = geometry(&[point(), point()], &[segment()], 0);
        let valid = parse_test_row(&valid);
        validate_geometry_rows(valid.required(4).unwrap(), Some(valid.required(5).unwrap()))
            .unwrap();

        let facility = row_bytes(&[field_bytes(
            3,
            PortableFieldType::RecordVector,
            &record_value(&[point()]),
        )]);
        assert_eq!(
            validate_geometry_rows(parse_test_row(&facility).required(3).unwrap(), None)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );

        let mut bindings = DirectBindings::default();
        let spatial = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[1]),
            field_bytes(2, PortableFieldType::U8, &[0]),
        ]);
        validate_lfca_row(
            5,
            1,
            parse_test_row(&spatial),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            &mut bindings,
        )
        .unwrap();
        assert_eq!(
            validate_lfca_row(
                5,
                2,
                parse_test_row(&geometry(&[point(), point()], &[segment()], 1)),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
                &mut bindings,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
        assert_eq!(
            validate_object_bindings(PortableObjectKind::CanonicalArtifact, &bindings)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
        record_table_bindings(
            PortableObjectKind::CanonicalArtifact,
            3,
            22,
            1,
            &mut bindings,
        )
        .unwrap();
        validate_object_bindings(PortableObjectKind::CanonicalArtifact, &bindings).unwrap();

        let mut headless = DirectBindings {
            lfca_spatial_present: Some(0),
            lfca_direction_profile: Some(0),
            lfca_has_facility_band_geometry: true,
            ..DirectBindings::default()
        };
        assert_eq!(
            validate_object_bindings(PortableObjectKind::CanonicalArtifact, &headless)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
        headless.lfca_has_facility_band_geometry = false;
        validate_object_bindings(PortableObjectKind::CanonicalArtifact, &headless).unwrap();
    }

    #[test]
    fn conflict_zone_region_direct_value_shape_fail_closed() {
        let point = |x: f32, z: f32| {
            row_bytes(&[
                field_bytes(1, PortableFieldType::F32, &x.to_bits().to_le_bytes()),
                field_bytes(2, PortableFieldType::F32, &z.to_bits().to_le_bytes()),
            ])
        };
        let region = |min_y: f32, max_y: f32, points: &[Vec<u8>]| {
            row_bytes(&[
                field_bytes(3, PortableFieldType::F32, &min_y.to_bits().to_le_bytes()),
                field_bytes(4, PortableFieldType::F32, &max_y.to_bits().to_le_bytes()),
                field_bytes(5, PortableFieldType::RecordVector, &record_value(points)),
            ])
        };
        validate_conflict_zone_region(parse_test_row(&region(
            0.0,
            1.0,
            &[point(0.0, 0.0), point(1.0, 0.0), point(0.0, 1.0)],
        )))
        .unwrap();
        let too_many = vec![point(0.0, 0.0); MAX_CONFLICT_ZONE_REGION_RING_POINTS as usize + 1];
        for invalid in [
            region(
                1.0,
                1.0,
                &[point(0.0, 0.0), point(1.0, 0.0), point(0.0, 1.0)],
            ),
            region(0.0, 1.0, &[point(0.0, 0.0), point(1.0, 0.0)]),
            region(
                0.0,
                1.0,
                &[point(-0.0, 0.0), point(1.0, 0.0), point(0.0, 1.0)],
            ),
            region(
                0.0,
                1.0,
                &[point(16_385.0, 0.0), point(1.0, 0.0), point(0.0, 1.0)],
            ),
            region(0.0, 1.0, &too_many),
        ] {
            assert!(validate_conflict_zone_region(parse_test_row(&invalid)).is_err());
        }

        let mut bindings = DirectBindings {
            lfca_spatial_present: Some(1),
            lfca_direction_profile: Some(0),
            ..DirectBindings::default()
        };
        assert!(
            validate_object_bindings(PortableObjectKind::CanonicalArtifact, &bindings).is_err()
        );
        record_table_bindings(
            PortableObjectKind::CanonicalArtifact,
            5,
            4,
            1,
            &mut bindings,
        )
        .unwrap();
        validate_object_bindings(PortableObjectKind::CanonicalArtifact, &bindings).unwrap();
    }

    #[test]
    fn only_edges_and_paths_require_ordered_design_locations() {
        let validate = |kind: EntityKind, locations: Option<&[u32]>| {
            use PortableFieldType::{OrdinalVectorU32, StableId128, U16, U32};
            let mut fields = vec![
                field_bytes(1, U16, &kind.code().to_le_bytes()),
                field_bytes(2, StableId128, &[1; 16]),
                field_bytes(3, U32, &0_u32.to_le_bytes()),
                field_bytes(4, U32, &0_u32.to_le_bytes()),
                field_bytes(5, OrdinalVectorU32, &ordinal_value(&[])),
            ];
            if let Some(items) = locations {
                fields.push(field_bytes(6, OrdinalVectorU32, &ordinal_value(items)));
            }
            validate_lfsm_row(
                3,
                1,
                parse_test_row(&row_bytes(&fields)),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
        };
        for kind in [EntityKind::LaneEdge, EntityKind::ManeuverPath] {
            validate(kind, Some(&[2, 0, 2, 1])).unwrap();
            validate(kind, Some(&[2, 0, 2, 0, 2])).unwrap();
            for invalid in [None, Some(&[0; 3][..]), Some(&[0; 6][..])] {
                assert_eq!(validate(kind, invalid), Err(row_binding_mismatch()));
            }
        }
        // 内部边的前伸、后悬与总长可由不同路径取到最大值。路径自身须重复其分量来源。
        for sources in [[2, 0, 2, 1, 2], [2, 0, 2, 0, 1], [2, 0, 2, 2, 0]] {
            validate(EntityKind::LaneEdge, Some(&sources)).unwrap();
            assert_eq!(
                validate(EntityKind::ManeuverPath, Some(&sources)),
                Err(row_binding_mismatch())
            );
        }
        validate(EntityKind::RoadSection, None).unwrap();
        for invalid in [&[0; 4][..], &[0; 5][..]] {
            assert_eq!(
                validate(EntityKind::RoadSection, Some(invalid)),
                Err(row_binding_mismatch())
            );
        }
    }

    #[test]
    fn source_location_closes_subject_address_depth_and_property_path() {
        let valid_property = property_value(&[(0, 12, 2)]);
        let valid = row_bytes(&[
            field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(2, PortableFieldType::U8, &[1]),
            field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(9, PortableFieldType::U8, &[2]),
            field_bytes(10, PortableFieldType::Utf8, b"city/main"),
            field_bytes(
                11,
                PortableFieldType::U16,
                &EntityKind::LaneEdge.code().to_le_bytes(),
            ),
            field_bytes(15, PortableFieldType::Utf8, b"edge-a"),
            field_bytes(20, PortableFieldType::RecordVector, &valid_property),
        ]);
        validate_lfsm_row(
            2,
            3,
            parse_test_row(&valid),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
        )
        .unwrap();

        let wrong_depth = row_bytes(&[
            field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(2, PortableFieldType::U8, &[1]),
            field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(9, PortableFieldType::U8, &[2]),
            field_bytes(10, PortableFieldType::Utf8, b"city/main"),
            field_bytes(
                11,
                PortableFieldType::U16,
                &EntityKind::ManeuverGate.code().to_le_bytes(),
            ),
            field_bytes(12, PortableFieldType::Utf8, b"path-a"),
            field_bytes(15, PortableFieldType::Utf8, b"gate-a"),
        ]);
        assert_eq!(
            validate_lfsm_row(
                2,
                3,
                parse_test_row(&wrong_depth),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );

        let wrong_property = property_value(&[(0, 12, 3), (0, 31, 0)]);
        let mut fields = vec![
            field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(2, PortableFieldType::U8, &[1]),
            field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(9, PortableFieldType::U8, &[2]),
            field_bytes(10, PortableFieldType::Utf8, b"city/main"),
            field_bytes(
                11,
                PortableFieldType::U16,
                &EntityKind::LaneEdge.code().to_le_bytes(),
            ),
            field_bytes(15, PortableFieldType::Utf8, b"edge-a"),
            field_bytes(20, PortableFieldType::RecordVector, &wrong_property),
        ];
        fields.sort_by_key(|field| u16::from_le_bytes([field[0], field[1]]));
        let wrong_property_row = row_bytes(&fields);
        assert_eq!(
            validate_lfsm_row(
                2,
                3,
                parse_test_row(&wrong_property_row),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
    }

    #[test]
    fn owner_local_curve_segment_accepts_only_the_two_registered_owner_shapes() {
        for owner in [None, Some(EntityKind::LaneEdge)] {
            let property = property_value(&[(0, 5, 1)]);
            let mut fields = vec![
                field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(2, PortableFieldType::U8, &[1]),
                field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(9, PortableFieldType::U8, &[3]),
                field_bytes(10, PortableFieldType::Utf8, b"city/main"),
                field_bytes(15, PortableFieldType::Utf8, b"alignment-or-edge"),
                field_bytes(16, PortableFieldType::U8, &[1]),
                field_bytes(17, PortableFieldType::U8, &[1]),
                field_bytes(18, PortableFieldType::U8, &[0]),
                field_bytes(19, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(20, PortableFieldType::RecordVector, &property),
            ];
            if let Some(owner) = owner {
                fields.push(field_bytes(
                    11,
                    PortableFieldType::U16,
                    &owner.code().to_le_bytes(),
                ));
            }
            fields.sort_by_key(|field| u16::from_le_bytes([field[0], field[1]]));
            let bytes = row_bytes(&fields);
            validate_lfsm_row(
                2,
                3,
                parse_test_row(&bytes),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap();
        }

        let property = property_value(&[(0, 5, 1)]);
        let invalid = row_bytes(&[
            field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(2, PortableFieldType::U8, &[1]),
            field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(9, PortableFieldType::U8, &[3]),
            field_bytes(10, PortableFieldType::Utf8, b"city/main"),
            field_bytes(
                11,
                PortableFieldType::U16,
                &EntityKind::AccessRule.code().to_le_bytes(),
            ),
            field_bytes(15, PortableFieldType::Utf8, b"rule-a"),
            field_bytes(16, PortableFieldType::U8, &[1]),
            field_bytes(17, PortableFieldType::U8, &[1]),
            field_bytes(18, PortableFieldType::U8, &[0]),
            field_bytes(19, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(20, PortableFieldType::RecordVector, &property),
        ]);
        assert_eq!(
            validate_lfsm_row(
                2,
                3,
                parse_test_row(&invalid),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
    }

    #[test]
    fn owner_local_value_matrix_reaches_sixteen_fields_but_not_seventeen() {
        let property = property_value(&[(0, 15, 0)]);
        let mut fields = vec![
            field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(2, PortableFieldType::U8, &[1]),
            field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(9, PortableFieldType::U8, &[3]),
            field_bytes(10, PortableFieldType::Utf8, b"city/main"),
            field_bytes(
                11,
                PortableFieldType::U16,
                &EntityKind::ManeuverPath.code().to_le_bytes(),
            ),
            field_bytes(12, PortableFieldType::Utf8, b"movement-a"),
            field_bytes(13, PortableFieldType::Utf8, b"path-a"),
            field_bytes(15, PortableFieldType::Utf8, b"edge-a"),
            field_bytes(16, PortableFieldType::U8, &[1]),
            field_bytes(17, PortableFieldType::U8, &[7]),
            field_bytes(18, PortableFieldType::U8, &[0]),
            field_bytes(19, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(20, PortableFieldType::RecordVector, &property),
            field_bytes(21, PortableFieldType::Utf8, b"canvas-a"),
        ];
        fields.sort_by_key(|field| u16::from_le_bytes([field[0], field[1]]));
        let exact = row_bytes(&fields);
        assert_eq!(parse_test_row(&exact).field_count, 16);
        validate_lfsm_row(
            2,
            3,
            parse_test_row(&exact),
            FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
        )
        .unwrap();

        fields.push(field_bytes(14, PortableFieldType::Utf8, b"extra-depth"));
        fields.sort_by_key(|field| u16::from_le_bytes([field[0], field[1]]));
        let unreachable_seventeen = row_bytes(&fields);
        assert_eq!(parse_test_row(&unreachable_seventeen).field_count, 17);
        assert_eq!(
            validate_lfsm_row(
                2,
                3,
                parse_test_row(&unreachable_seventeen),
                FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );
    }

    fn property_field(steps: &[(u8, u16, u16)]) -> FieldRef<'_> {
        let value = property_value(steps);
        let row = row_bytes(&[field_bytes(20, PortableFieldType::RecordVector, &value)]);
        let row = Box::leak(row.into_boxed_slice());
        parse_test_row(row).required(20).unwrap()
    }

    #[test]
    fn every_registered_property_path_shape_accepts_and_invalid_compositions_fail_closed() {
        const TABLE_FIELD_MAX: [u16; 56] = [
            28, 6, 5, 0, 2, 4, 2, 3, 1, 12, 7, 8, 5, 3, 5, 8, 6, 5, 2, 1, 4, 1, 4, 4, 1, 3, 5, 2,
            4, 2, 2, 7, 6, 4, 5, 1, 2, 4, 3, 4, 6, 2, 4, 6, 7, 2, 3, 8, 1, 1, 6, 2, 9, 3, 2, 2,
        ];
        const STRUCT_MEMBER_MAX: [u16; 11] = [0, 0, 2, 1, 1, 1, 3, 3, 1, 5, 3];
        const STRUCT_EDGES: &[(u16, u16, u16)] = &[
            (1, 4, 7),
            (9, 12, 7),
            (10, 7, 7),
            (12, 5, 7),
            (15, 6, 7),
            (1, 5, 8),
            (38, 3, 9),
            (15, 8, 10),
            (55, 2, 0),
            (2, 2, 0),
            (2, 3, 0),
            (2, 4, 1),
            (3, 0, 2),
            (4, 0, 2),
            (4, 1, 2),
            (4, 2, 2),
            (6, 0, 2),
            (5, 4, 2),
            (6, 2, 4),
            (11, 3, 3),
            (28, 2, 3),
            (34, 4, 4),
        ];
        const TABLE_EDGES: &[(u16, u16, u16)] = &[
            (1, 6, 55),
            (1, 3, 2),
            (7, 2, 6),
            (9, 7, 8),
            (12, 3, 6),
            (22, 2, 21),
            (23, 3, 24),
            (23, 4, 24),
            (26, 2, 24),
            (26, 3, 24),
            (26, 4, 25),
            (31, 5, 30),
            (39, 3, 38),
            (38, 1, 37),
            (38, 2, 37),
            (0, 27, 34),
            (40, 1, 30),
            (40, 2, 41),
            (40, 3, 42),
            (40, 4, 43),
            (40, 5, 44),
        ];

        for (table, max_field) in TABLE_FIELD_MAX.into_iter().enumerate() {
            let table = u16::try_from(table).unwrap();
            if matches!(table, 32 | 33 | 52) {
                assert!(validate_property_path(property_field(&[(0, table, 0)]), table).is_err());
                continue;
            }
            for field in 0..=max_field {
                let result = validate_property_path(property_field(&[(0, table, field)]), table);
                result.unwrap();
            }
            assert_eq!(
                validate_property_path(property_field(&[(0, table, max_field + 1)]), table)
                    .unwrap_err()
                    .class(),
                FormatErrorClass::UnknownKind
            );
        }

        for (table, field, structure) in STRUCT_EDGES {
            for member in 0..=STRUCT_MEMBER_MAX[usize::from(*structure)] {
                validate_property_path(
                    property_field(&[(0, *table, *field), (1, *structure, member)]),
                    *table,
                )
                .unwrap();
            }
        }

        for (table, field, target) in TABLE_EDGES {
            for target_field in 0..=TABLE_FIELD_MAX[usize::from(*target)] {
                validate_property_path(
                    property_field(&[(0, *table, *field), (0, *target, target_field)]),
                    *table,
                )
                .unwrap();
            }
            for (target_table, target_field, structure) in STRUCT_EDGES
                .iter()
                .filter(|(target_table, _, _)| target_table == target)
            {
                for member in 0..=STRUCT_MEMBER_MAX[usize::from(*structure)] {
                    validate_property_path(
                        property_field(&[
                            (0, *table, *field),
                            (0, *target_table, *target_field),
                            (1, *structure, member),
                        ]),
                        *table,
                    )
                    .unwrap();
                }
            }
        }

        for (variant, table, max_field) in [(3, 45, 2), (4, 46, 3)] {
            for field in 0..=max_field {
                let path = [(0, 5, 1), (2, 0, variant), (0, table, field)];
                validate_property_path(property_field(&path), 5).unwrap();
                assert!(validate_property_path(property_field(&path), 7).is_err());
            }
        }
        for (variant, table, max_field) in [(1, 3, 0), (2, 4, 2)] {
            for field in 0..=max_field {
                for member in 0..=STRUCT_MEMBER_MAX[2] {
                    validate_property_path(
                        property_field(&[
                            (0, 5, 1),
                            (2, 0, variant),
                            (0, table, field),
                            (1, 2, member),
                        ]),
                        5,
                    )
                    .unwrap();
                }
            }
        }

        for invalid in [
            Vec::new(),
            vec![(0, 12, 3), (0, 31, 5)],
            vec![(0, 5, 1), (2, 0, 1)],
            vec![(0, 5, 1), (2, 0, 3), (0, 46, 1)],
            vec![(0, 5, 1), (2, 0, 4), (0, 46, 2), (1, 2, 0)],
            vec![(0, 5, 1), (2, 0, 1), (0, 3, 0), (1, 2, 0), (1, 2, 1)],
        ] {
            assert_eq!(
                validate_property_path(
                    property_field(&invalid),
                    invalid.first().map_or(0, |step| step.1)
                )
                .unwrap_err()
                .class(),
                FormatErrorClass::BindingMismatch
            );
        }
        assert_eq!(
            validate_property_path(property_field(&[(3, 0, 0)]), 0)
                .unwrap_err()
                .class(),
            FormatErrorClass::UnknownKind
        );
        assert_eq!(
            validate_property_path(property_field(&[(0, 12, 2)]), 31)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
    }

    #[test]
    fn policy_source_roles_and_owner_local_paths_are_distinct_closed_codes() {
        for (relation, role, member) in
            [(16_u8, 33_u8, 2_u16), (17, 34, 3), (18, 35, 4), (19, 36, 5)]
        {
            assert_eq!(
                owner_kind_for_source_role(role),
                Some(EntityKind::RightOfWayPolicySet)
            );
            for path in [
                vec![(0, 40, member)],
                vec![(0, 40, member), (0, 39 + member, 0)],
            ] {
                let fields = [
                    field_bytes(1, PortableFieldType::U32, &0_u32.to_le_bytes()),
                    field_bytes(2, PortableFieldType::U8, &[1]),
                    field_bytes(3, PortableFieldType::U32, &0_u32.to_le_bytes()),
                    field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
                    field_bytes(9, PortableFieldType::U8, &[3]),
                    field_bytes(10, PortableFieldType::Utf8, b"fixture/policy"),
                    field_bytes(11, PortableFieldType::U16, &24_u16.to_le_bytes()),
                    field_bytes(15, PortableFieldType::Utf8, b"policy"),
                    field_bytes(16, PortableFieldType::U8, &[1]),
                    field_bytes(17, PortableFieldType::U8, &[relation]),
                    field_bytes(18, PortableFieldType::U8, &[1]),
                    field_bytes(19, PortableFieldType::U32, &65_536_u32.to_le_bytes()),
                    field_bytes(20, PortableFieldType::RecordVector, &property_value(&path)),
                ];
                let bytes = row_bytes(&fields);
                validate_source_location(parse_test_row(&bytes), 53).unwrap();
                for (index, wrong) in [
                    (9, field_bytes(17, PortableFieldType::U8, &[role])),
                    (10, field_bytes(18, PortableFieldType::U8, &[0])),
                    (
                        6,
                        field_bytes(11, PortableFieldType::U16, &6_u16.to_le_bytes()),
                    ),
                    (
                        12,
                        field_bytes(
                            20,
                            PortableFieldType::RecordVector,
                            &property_value(&[(0, 40, if member == 2 { 3 } else { 2 })]),
                        ),
                    ),
                    (
                        12,
                        field_bytes(
                            20,
                            PortableFieldType::RecordVector,
                            &property_value(&[(0, 40, member), (0, 39 + member, 0), (0, 41, 0)]),
                        ),
                    ),
                ] {
                    let mut invalid = fields.clone();
                    invalid[index] = wrong;
                    assert!(
                        validate_source_location(parse_test_row(&row_bytes(&invalid)), 53).is_err()
                    );
                }
            }
        }
        assert_eq!(owner_kind_for_source_role(45), None);
    }

    #[test]
    fn every_owner_local_role_has_one_closed_owner_kind() {
        let expected = [
            (1_u8, EntityKind::LaneEdge),
            (2, EntityKind::RoadCorridor),
            (3, EntityKind::RoadSection),
            (4, EntityKind::AuthoringLane),
            (5, EntityKind::LaneGroup),
            (6, EntityKind::Junction),
            (7, EntityKind::Movement),
            (8, EntityKind::ManeuverPath),
            (9, EntityKind::Junction),
            (10, EntityKind::ManeuverPath),
            (11, EntityKind::ManeuverPath),
            (12, EntityKind::StopLine),
            (13, EntityKind::ParkingFacility),
            (14, EntityKind::ParkingFacility),
            (15, EntityKind::Junction),
            (16, EntityKind::Junction),
            (17, EntityKind::SignalController),
            (18, EntityKind::SignalController),
            (19, EntityKind::SignalPhase),
            (20, EntityKind::ManeuverGate),
            (21, EntityKind::ParkingSpace),
            (22, EntityKind::ParkingSpace),
            (23, EntityKind::ParkingSpace),
            (24, EntityKind::ParticipantClass),
            (25, EntityKind::AccessRule),
            (26, EntityKind::AccessRule),
            (28, EntityKind::CanonicalFrame),
            (29, EntityKind::CanonicalFrame),
            (30, EntityKind::ParticipantStream),
            (31, EntityKind::ParticipantStream),
            (32, EntityKind::CanonicalFrame),
            (33, EntityKind::RightOfWayPolicySet),
            (34, EntityKind::RightOfWayPolicySet),
            (35, EntityKind::RightOfWayPolicySet),
            (36, EntityKind::RightOfWayPolicySet),
        ];
        for role in [0_u8, 27, 45] {
            assert_eq!(owner_kind_for_source_role(role), None);
            let reserved = row_bytes(&[
                field_bytes(
                    1,
                    PortableFieldType::U16,
                    &EntityKind::LaneEdge.code().to_le_bytes(),
                ),
                field_bytes(2, PortableFieldType::StableId128, &[1; 16]),
                field_bytes(3, PortableFieldType::U8, &[role]),
                field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(5, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(6, PortableFieldType::OrdinalVectorU32, &0_u32.to_le_bytes()),
            ]);
            assert_eq!(
                validate_owner_local_source(parse_test_row(&reserved))
                    .unwrap_err()
                    .class(),
                FormatErrorClass::UnknownKind
            );
        }
        for (role, owner) in expected {
            assert_eq!(owner_kind_for_source_role(role), Some(owner));
            let valid = row_bytes(&[
                field_bytes(1, PortableFieldType::U16, &owner.code().to_le_bytes()),
                field_bytes(2, PortableFieldType::StableId128, &[1; 16]),
                field_bytes(3, PortableFieldType::U8, &[role]),
                field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(5, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(6, PortableFieldType::OrdinalVectorU32, &0_u32.to_le_bytes()),
            ]);
            validate_owner_local_source(parse_test_row(&valid)).unwrap();

            let wrong_owner = EntityKind::ALL
                .into_iter()
                .find(|candidate| *candidate != owner)
                .unwrap();
            let invalid = row_bytes(&[
                field_bytes(1, PortableFieldType::U16, &wrong_owner.code().to_le_bytes()),
                field_bytes(2, PortableFieldType::StableId128, &[1; 16]),
                field_bytes(3, PortableFieldType::U8, &[role]),
                field_bytes(4, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(5, PortableFieldType::U32, &0_u32.to_le_bytes()),
                field_bytes(6, PortableFieldType::OrdinalVectorU32, &0_u32.to_le_bytes()),
            ]);
            assert_eq!(
                validate_owner_local_source(parse_test_row(&invalid))
                    .unwrap_err()
                    .class(),
                FormatErrorClass::BindingMismatch
            );
        }
    }

    #[test]
    fn semantic_diff_direct_bindings_and_change_inequalities_fail_closed() {
        let genesis = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[0]),
            field_bytes(2, PortableFieldType::U16, &0_u16.to_le_bytes()),
            field_bytes(3, PortableFieldType::Sha256, &[0; 32]),
            field_bytes(4, PortableFieldType::Sha256, &[0; 32]),
            field_bytes(5, PortableFieldType::U64, &0_u64.to_le_bytes()),
            field_bytes(6, PortableFieldType::U16, &2_u16.to_le_bytes()),
            field_bytes(7, PortableFieldType::Sha256, &[1; 32]),
            field_bytes(8, PortableFieldType::Sha256, &[2; 32]),
            field_bytes(9, PortableFieldType::U64, &1_u64.to_le_bytes()),
            field_bytes(10, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(11, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(12, PortableFieldType::U32, &1_u32.to_le_bytes()),
            field_bytes(13, PortableFieldType::U32, &0_u32.to_le_bytes()),
        ]);
        assert_eq!(
            validate_diff_bindings(parse_test_row(&genesis)).unwrap(),
            SemanticDiffBaseKind::Genesis
        );

        let mut overflow = genesis.clone();
        let rear_at = overflow.len() - 4;
        overflow[rear_at..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(validate_diff_bindings(parse_test_row(&overflow)).is_err());

        let target_zero = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[0]),
            field_bytes(2, PortableFieldType::U16, &0_u16.to_le_bytes()),
            field_bytes(3, PortableFieldType::Sha256, &[0; 32]),
            field_bytes(4, PortableFieldType::Sha256, &[0; 32]),
            field_bytes(5, PortableFieldType::U64, &0_u64.to_le_bytes()),
            field_bytes(6, PortableFieldType::U16, &2_u16.to_le_bytes()),
            field_bytes(7, PortableFieldType::Sha256, &[0; 32]),
            field_bytes(8, PortableFieldType::Sha256, &[2; 32]),
            field_bytes(9, PortableFieldType::U64, &1_u64.to_le_bytes()),
            field_bytes(10, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(11, PortableFieldType::U32, &0_u32.to_le_bytes()),
            field_bytes(12, PortableFieldType::U32, &1_u32.to_le_bytes()),
            field_bytes(13, PortableFieldType::U32, &0_u32.to_le_bytes()),
        ]);
        assert_eq!(
            validate_diff_bindings(parse_test_row(&target_zero))
                .unwrap_err()
                .class(),
            FormatErrorClass::NonCanonicalValue
        );

        let move_same_index = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[2]),
            field_bytes(
                2,
                PortableFieldType::U16,
                &EntityKind::LaneEdge.code().to_le_bytes(),
            ),
            field_bytes(3, PortableFieldType::StableId128, &[1; 16]),
            field_bytes(4, PortableFieldType::StableId128, &[2; 16]),
            field_bytes(5, PortableFieldType::U8, &[1]),
            field_bytes(7, PortableFieldType::U32, &3_u32.to_le_bytes()),
            field_bytes(8, PortableFieldType::U32, &3_u32.to_le_bytes()),
        ]);
        assert_eq!(
            validate_change_row(
                3,
                parse_test_row(&move_same_index),
                SemanticDiffBaseKind::Artifact,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::BindingMismatch
        );

        let invalid_entity_field = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[2]),
            field_bytes(
                2,
                PortableFieldType::U16,
                &EntityKind::Junction.code().to_le_bytes(),
            ),
            field_bytes(4, PortableFieldType::StableId128, &[2; 16]),
            field_bytes(6, PortableFieldType::U16, &3_u16.to_le_bytes()),
            field_bytes(9, PortableFieldType::Bytes, &[0]),
            field_bytes(10, PortableFieldType::Bytes, &[1]),
        ]);
        assert_eq!(
            validate_change_row(
                2,
                parse_test_row(&invalid_entity_field),
                SemanticDiffBaseKind::Artifact,
            )
            .unwrap_err()
            .class(),
            FormatErrorClass::UnknownKind
        );
    }

    #[test]
    fn semantic_diff_base_kind_closes_change_and_spatial_shapes() {
        let mut genesis = DirectBindings {
            lfsd_base_kind: Some(SemanticDiffBaseKind::Genesis),
            ..DirectBindings::default()
        };
        assert_eq!(
            record_table_bindings(PortableObjectKind::SemanticDiff, 6, 1, 0, &mut genesis,)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
        record_table_bindings(PortableObjectKind::SemanticDiff, 6, 1, 1, &mut genesis).unwrap();
        assert_eq!(
            record_table_bindings(PortableObjectKind::SemanticDiff, 5, 1, 1, &mut genesis,)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );

        let remove = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[1]),
            field_bytes(
                2,
                PortableFieldType::U16,
                &EntityKind::LaneEdge.code().to_le_bytes(),
            ),
        ]);
        assert_eq!(
            validate_change_row(2, parse_test_row(&remove), SemanticDiffBaseKind::Genesis,)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );

        let modify_spatial = spatial_configuration_change_row(1);
        assert_eq!(
            validate_lfsd_row(6, 1, parse_test_row(&modify_spatial), &mut genesis)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
        let mut artifact = DirectBindings {
            lfsd_base_kind: Some(SemanticDiffBaseKind::Artifact),
            ..DirectBindings::default()
        };
        let initialize_spatial = spatial_configuration_change_row(0);
        assert_eq!(
            validate_lfsd_row(6, 1, parse_test_row(&initialize_spatial), &mut artifact)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
    }

    #[test]
    fn geometry_changes_accept_only_geometry_entity_kinds() {
        for change in 0..=2 {
            let mut fields = vec![
                field_bytes(1, PortableFieldType::U8, &[change]),
                field_bytes(
                    2,
                    PortableFieldType::U16,
                    &EntityKind::Junction.code().to_le_bytes(),
                ),
            ];
            if change == 2 {
                fields.push(field_bytes(9, PortableFieldType::Bytes, &[0]));
                fields.push(field_bytes(10, PortableFieldType::Bytes, &[1]));
            }
            assert_eq!(
                validate_change_row(
                    4,
                    parse_test_row(&row_bytes(&fields)),
                    SemanticDiffBaseKind::Artifact,
                )
                .unwrap_err()
                .class(),
                FormatErrorClass::BindingMismatch
            );
        }

        for entity in [EntityKind::LaneEdge, EntityKind::FacilityBand] {
            let add = row_bytes(&[
                field_bytes(1, PortableFieldType::U8, &[0]),
                field_bytes(2, PortableFieldType::U16, &entity.code().to_le_bytes()),
            ]);
            validate_change_row(4, parse_test_row(&add), SemanticDiffBaseKind::Artifact).unwrap();
        }
    }

    #[test]
    fn publication_object_keys_require_lowercase_syntax_and_bound_digest() {
        let digest = [0xab; 32];
        let mut bindings = DirectBindings {
            lfcp_artifact_digest: Some(digest),
            lfcp_source_map_digest: Some(digest),
            ..DirectBindings::default()
        };
        let valid_key = object_key(digest);
        let valid = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[1]),
            field_bytes(2, PortableFieldType::Utf8, b"publisher"),
            field_bytes(3, PortableFieldType::Utf8, &valid_key),
            field_bytes(4, PortableFieldType::Utf8, &valid_key),
        ]);
        validate_lfcp_row(3, parse_test_row(&valid), &mut bindings).unwrap();

        let mut uppercase = valid_key.clone();
        uppercase[7] = b'A';
        let invalid_syntax = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[1]),
            field_bytes(2, PortableFieldType::Utf8, b"publisher"),
            field_bytes(3, PortableFieldType::Utf8, &uppercase),
            field_bytes(4, PortableFieldType::Utf8, &valid_key),
        ]);
        assert_eq!(
            validate_lfcp_row(3, parse_test_row(&invalid_syntax), &mut bindings)
                .unwrap_err()
                .class(),
            FormatErrorClass::NonCanonicalValue
        );

        let wrong_key = object_key([0xcd; 32]);
        let invalid_binding = row_bytes(&[
            field_bytes(1, PortableFieldType::U8, &[1]),
            field_bytes(2, PortableFieldType::Utf8, b"publisher"),
            field_bytes(3, PortableFieldType::Utf8, &wrong_key),
            field_bytes(4, PortableFieldType::Utf8, &valid_key),
        ]);
        assert_eq!(
            validate_lfcp_row(3, parse_test_row(&invalid_binding), &mut bindings)
                .unwrap_err()
                .class(),
            FormatErrorClass::BindingMismatch
        );
    }
}
