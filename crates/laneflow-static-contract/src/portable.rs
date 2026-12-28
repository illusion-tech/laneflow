//! 可移植规范制品的共享线格式登记值。
//!
//! 本模块只保存当前 G1 冻结的版本、magic、封闭字段类型、安全天花板和无分配
//! 值类型。字节读写、结构预检、编译器语义投影与后发射闭合检查分别属于它们自己的
//! crate；不得把本模块扩张成第二套 emitter 或语义验证算法。

use core::fmt;

/// 当前 LFCA 对象格式版本。读取器只承认该值。
pub const CANONICAL_ARTIFACT_FORMAT_VERSION: u16 = 13;

/// 当前约束契约版本。
pub const CONSTRAINT_CONTRACT_VERSION: u16 = 6;

/// 当前静态执行契约版本。
pub const STATIC_EXECUTION_CONTRACT_VERSION: u16 = 7;

/// 当前 LFSM 对象格式版本。
pub const SOURCE_MAP_FORMAT_VERSION: u16 = 13;

/// 当前 LFSD 对象格式版本。
pub const SEMANTIC_DIFF_FORMAT_VERSION: u16 = 11;

/// LFCP 的对象格式版本；生产代码只接受无 receipt 的 v2。
pub const CANONICAL_PUBLICATION_DESCRIPTOR_VERSION: u16 = 2;

/// 参与者配置集 LFPS 的对象格式版本。
pub const PARTICIPANT_PROFILE_SET_FORMAT_VERSION: u16 = 1;

/// 七个 LFCA 语义节派生 [`NetworkRevisionId`] 的算法版本。
pub const NETWORK_REVISION_DERIVATION_VERSION: u16 = 2;

/// `NetworkRevisionId` SHA-256 输入的域分离前缀；末尾 NUL 是输入的一部分。
pub const NETWORK_REVISION_DOMAIN_PREFIX: &[u8] = b"laneflow.network-revision.v2\0";

/// 对象前导的固定字节长度。
pub const OBJECT_PREAMBLE_BYTE_LENGTH: u16 = 32;

/// 节目录项的固定字节长度。
pub const SECTION_DIRECTORY_ENTRY_BYTE_LENGTH: u64 = 24;

/// LFCA/LFSM/LFSD/LFPS 的分块节格式版本。
pub const CHUNKED_SECTION_FORMAT_VERSION: u16 = 2;

/// LFCP singleton 节格式版本。
pub const SINGLETON_SECTION_FORMAT_VERSION: u16 = 1;

/// `ChunkedSectionPreambleV1` 的固定字节长度。
pub const CHUNKED_SECTION_PREAMBLE_BYTE_LENGTH: u64 = 16;

/// `TableChunkDirectoryEntryV1` 的固定字节长度。
pub const TABLE_CHUNK_DIRECTORY_ENTRY_BYTE_LENGTH: u64 = 72;

/// 单 `TableV1` chunk exact bytes 的格式安全天花板。
pub const FORMAT_HARD_MAX_TABLE_CHUNK_BYTES: u64 = 16_777_216;

/// 单 `TableV1` chunk 的 RowV1 数量安全天花板。
pub const FORMAT_HARD_MAX_ROWS_PER_CHUNK: u32 = 65_536;

/// 单 RowV1 的 FieldV1 数量安全天花板。
pub const FORMAT_HARD_MAX_FIELDS_PER_ROW: u32 = 17;

/// Identity v1 `Ascii` 值的最大字节数。
pub const FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES: u64 = 53;

/// 单 UTF-8 FieldV1 value 的最大字节数。
pub const FORMAT_HARD_MAX_UTF8_FIELD_BYTES: u64 = 1_048_576;

/// 单 chunk 全部 UTF-8 value 的累计字节安全天花板。
pub const FORMAT_HARD_MAX_TOTAL_UTF8_BYTES: u64 = 8_388_608;

/// 单向量的最大 item 数。
pub const FORMAT_HARD_MAX_VECTOR_ITEMS: u32 = 65_536;

/// 单 chunk 全部 vector value 的累计字节安全天花板。
pub const FORMAT_HARD_MAX_TOTAL_VECTOR_BYTES: u64 = 8_388_608;

/// `RecordVector` 允许的一层内嵌深度。
pub const FORMAT_HARD_MAX_RECORD_VECTOR_DEPTH: u8 = 1;

/// 单 LFSM SourceLocation chunk 的行数安全天花板。
pub const FORMAT_HARD_MAX_SOURCE_LOCATION_ROWS_PER_CHUNK: u32 = 65_536;

/// 同时暂存 LFCA/LFSM/LFSD 当前 chunk 的内存安全天花板（48 MiB）。
pub const FORMAT_HARD_MAX_STAGED_CHUNK_BYTES: u64 = 50_331_648;

/// 可移植规范制品对象种类。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PortableObjectKind {
    /// 可移植规范制品 `LFCA`。
    CanonicalArtifact,
    /// 源映射封套 `LFSM`。
    SourceMap,
    /// 语义差异封套 `LFSD`。
    SemanticDiff,
    /// 规范发布描述符 `LFCP`。
    CanonicalPublicationDescriptor,
    /// 独立于路网发布的参与者配置集 `LFPS`。
    ParticipantProfileSet,
}

impl PortableObjectKind {
    /// 全部已登记的可移植对象。
    pub const ALL: [Self; 5] = [
        Self::CanonicalArtifact,
        Self::SourceMap,
        Self::SemanticDiff,
        Self::CanonicalPublicationDescriptor,
        Self::ParticipantProfileSet,
    ];

    /// 对象前导中的四字节 ASCII magic。
    #[must_use]
    pub const fn magic(self) -> [u8; 4] {
        match self {
            Self::CanonicalArtifact => *b"LFCA",
            Self::SourceMap => *b"LFSM",
            Self::SemanticDiff => *b"LFSD",
            Self::CanonicalPublicationDescriptor => *b"LFCP",
            Self::ParticipantProfileSet => *b"LFPS",
        }
    }

    /// 对象自己的当前生产格式版本。
    #[must_use]
    pub const fn format_version(self) -> u16 {
        match self {
            Self::CanonicalArtifact => CANONICAL_ARTIFACT_FORMAT_VERSION,
            Self::SourceMap => SOURCE_MAP_FORMAT_VERSION,
            Self::SemanticDiff => SEMANTIC_DIFF_FORMAT_VERSION,
            Self::CanonicalPublicationDescriptor => CANONICAL_PUBLICATION_DESCRIPTOR_VERSION,
            Self::ParticipantProfileSet => PARTICIPANT_PROFILE_SET_FORMAT_VERSION,
        }
    }

    /// 当前对象必须拥有的精确节数。
    #[must_use]
    pub const fn section_count(self) -> u32 {
        match self {
            Self::CanonicalArtifact => 9,
            Self::SourceMap => 5,
            Self::SemanticDiff => 8,
            Self::CanonicalPublicationDescriptor => 3,
            Self::ParticipantProfileSet => 2,
        }
    }

    /// 当前对象登记的精确 TableV1 总数。
    #[must_use]
    pub const fn table_count(self) -> u32 {
        match self {
            Self::CanonicalArtifact => 51,
            Self::SourceMap => 8,
            Self::SemanticDiff => 8,
            Self::CanonicalPublicationDescriptor => 3,
            Self::ParticipantProfileSet => 2,
        }
    }

    /// 当前对象每个 section 使用的线格式版本。
    #[must_use]
    pub const fn section_format_version(self) -> u16 {
        match self {
            Self::CanonicalPublicationDescriptor => SINGLETON_SECTION_FORMAT_VERSION,
            Self::CanonicalArtifact
            | Self::SourceMap
            | Self::SemanticDiff
            | Self::ParticipantProfileSet => CHUNKED_SECTION_FORMAT_VERSION,
        }
    }

    /// 第一节的规范 wire offset，即 `32 + sectionCount * 24`。
    #[must_use]
    pub const fn first_section_offset(self) -> u64 {
        OBJECT_PREAMBLE_BYTE_LENGTH as u64
            + self.section_count() as u64 * SECTION_DIRECTORY_ENTRY_BYTE_LENGTH
    }

    /// 从四字节 magic 解析封闭对象种类。
    #[must_use]
    pub const fn from_magic(magic: [u8; 4]) -> Option<Self> {
        if magic[0] == b'L' && magic[1] == b'F' && magic[2] == b'C' && magic[3] == b'A' {
            Some(Self::CanonicalArtifact)
        } else if magic[0] == b'L' && magic[1] == b'F' && magic[2] == b'S' && magic[3] == b'M' {
            Some(Self::SourceMap)
        } else if magic[0] == b'L' && magic[1] == b'F' && magic[2] == b'S' && magic[3] == b'D' {
            Some(Self::SemanticDiff)
        } else if magic[0] == b'L' && magic[1] == b'F' && magic[2] == b'C' && magic[3] == b'P' {
            Some(Self::CanonicalPublicationDescriptor)
        } else if magic[0] == b'L' && magic[1] == b'F' && magic[2] == b'P' && magic[3] == b'S' {
            Some(Self::ParticipantProfileSet)
        } else {
            None
        }
    }
}

/// `FieldV1.fieldType` 的封闭 v1 登记表。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum PortableFieldType {
    /// 无符号 8-bit 整数；exact value bytes 为 1。
    U8 = 1,
    /// 无符号 16-bit 整数；exact value bytes 为 2。
    U16 = 2,
    /// 无符号 32-bit 整数；exact value bytes 为 4。
    U32 = 3,
    /// 无符号 64-bit 整数；exact value bytes 为 8。
    U64 = 4,
    /// 32-bit 浮点数；exact value bytes 为 4。
    F32 = 5,
    /// 64-bit 浮点数；exact value bytes 为 8。
    F64 = 6,
    /// 16 字节原始 StableId128 值；exact value bytes 为 16。
    StableId128 = 7,
    /// 32 字节 SHA-256 原始摘要；exact value bytes 为 32。
    Sha256 = 8,
    /// 变长 UTF-8 文本值。
    Utf8 = 9,
    /// 变长原始字节值。
    Bytes = 10,
    /// `u32` 序号向量值。
    OrdinalVectorU32 = 11,
    /// 内嵌 RowV1 记录向量；行 schema 由字段登记的 `nested_row` 给出。
    RecordVector = 12,
    /// 有符号 32-bit 整数；exact value bytes 为 4。
    I32 = 13,
}

impl PortableFieldType {
    /// 按 wire code 递增的全部封闭字段类型。
    pub const ALL: [Self; 13] = [
        Self::U8,
        Self::U16,
        Self::U32,
        Self::U64,
        Self::F32,
        Self::F64,
        Self::StableId128,
        Self::Sha256,
        Self::Utf8,
        Self::Bytes,
        Self::OrdinalVectorU32,
        Self::RecordVector,
        Self::I32,
    ];

    /// 解析封闭字段类型；未知 code 返回 `None`。
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::U8),
            2 => Some(Self::U16),
            3 => Some(Self::U32),
            4 => Some(Self::U64),
            5 => Some(Self::F32),
            6 => Some(Self::F64),
            7 => Some(Self::StableId128),
            8 => Some(Self::Sha256),
            9 => Some(Self::Utf8),
            10 => Some(Self::Bytes),
            11 => Some(Self::OrdinalVectorU32),
            12 => Some(Self::RecordVector),
            13 => Some(Self::I32),
            _ => None,
        }
    }

    /// 固定宽度类型的 exact value bytes；变长类型返回 `None`。
    #[must_use]
    pub const fn fixed_width(self) -> Option<u64> {
        match self {
            Self::U8 => Some(1),
            Self::U16 => Some(2),
            Self::U32 | Self::F32 | Self::I32 => Some(4),
            Self::U64 | Self::F64 => Some(8),
            Self::StableId128 => Some(16),
            Self::Sha256 => Some(32),
            Self::Utf8 | Self::Bytes | Self::OrdinalVectorU32 | Self::RecordVector => None,
        }
    }
}

/// 32-byte SHA-256 原始摘要值。
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    /// 全零值只用于明确允许零绑定的协议位置，不表示已验证摘要。
    pub const ZERO: Self = Self([0; 32]);

    /// 原样封装 32 个摘要字节，不执行 hash 或信任验证。
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// 借用摘要原始字节。
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 取出摘要原始字节。
    #[must_use]
    pub const fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

impl fmt::LowerHex for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Sha256Digest({self:x})")
    }
}

/// 一款车型完整规范行的 BLAKE3-256 摘要，与车型在表中所在位置无关。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
pub struct VehicleProfileContentDigest([u8; 32]);

impl VehicleProfileContentDigest {
    /// 包装摘要字节，不证明已从受检车型重算。
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// 借用摘要字节，供快照和状态完整性检查使用。
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// LFPS 规范语义载荷的持久标识，与分块方式无关。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
pub struct ParticipantProfileSetId(Sha256Digest);

impl ParticipantProfileSetId {
    /// 包装已计算的标识，不授予受检配置集能力。
    #[must_use]
    pub const fn from_digest(digest: Sha256Digest) -> Self {
        Self(digest)
    }

    /// 借用标识的原始摘要。
    #[must_use]
    pub const fn as_digest(&self) -> &Sha256Digest {
        &self.0
    }
}

/// 由七个 LFCA 语义节独立派生的 32-byte 路网修订标识。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct NetworkRevisionId(Sha256Digest);

impl NetworkRevisionId {
    /// 从已按冻结算法计算的摘要建立值类型；本函数不执行重算。
    #[must_use]
    pub const fn from_digest(digest: Sha256Digest) -> Self {
        Self(digest)
    }

    /// 借用底层 SHA-256 值。
    #[must_use]
    pub const fn as_digest(&self) -> &Sha256Digest {
        &self.0
    }

    /// 取出底层 SHA-256 值。
    #[must_use]
    pub const fn into_digest(self) -> Sha256Digest {
        self.0
    }
}

/// 与摘要共同绑定对象 exact bytes 的无符号 64-bit 长度值。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct ExactByteLength(u64);

impl ExactByteLength {
    /// 原样封装受检长度；具体对象的非零与上限规则由格式边界执行。
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// 返回原始 `u64` 长度。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use core::mem::size_of;

    use super::*;

    #[test]
    fn lfca_contract_versions_match_current() {
        assert_eq!(CANONICAL_ARTIFACT_FORMAT_VERSION, 13);
        assert_eq!(CONSTRAINT_CONTRACT_VERSION, 6);
        assert_eq!(STATIC_EXECUTION_CONTRACT_VERSION, 7);
        assert_eq!(SOURCE_MAP_FORMAT_VERSION, 13);
        assert_eq!(SEMANTIC_DIFF_FORMAT_VERSION, 11);
        assert_eq!(NETWORK_REVISION_DERIVATION_VERSION, 2);
        assert_eq!(PortableObjectKind::CanonicalArtifact.format_version(), 13);
    }

    #[test]
    fn object_registry_matches_g1_offsets_and_shapes() {
        let expected = [
            (
                PortableObjectKind::CanonicalArtifact,
                *b"LFCA",
                9,
                51,
                0x00f8,
            ),
            (PortableObjectKind::SourceMap, *b"LFSM", 5, 8, 0x0098),
            (PortableObjectKind::SemanticDiff, *b"LFSD", 8, 8, 0x00e0),
            (
                PortableObjectKind::CanonicalPublicationDescriptor,
                *b"LFCP",
                3,
                3,
                0x0068,
            ),
            (
                PortableObjectKind::ParticipantProfileSet,
                *b"LFPS",
                2,
                2,
                0x0050,
            ),
        ];

        assert_eq!(PortableObjectKind::ALL.len(), expected.len());
        for (actual, (kind, magic, sections, tables, first_offset)) in
            PortableObjectKind::ALL.into_iter().zip(expected)
        {
            assert_eq!(actual, kind);
            assert_eq!(kind.magic(), magic);
            assert_eq!(PortableObjectKind::from_magic(magic), Some(kind));
            assert_eq!(
                kind.format_version(),
                match kind {
                    PortableObjectKind::CanonicalArtifact => 13,
                    PortableObjectKind::SourceMap => 13,
                    PortableObjectKind::SemanticDiff => 11,
                    PortableObjectKind::CanonicalPublicationDescriptor => 2,
                    PortableObjectKind::ParticipantProfileSet => 1,
                }
            );
            assert_eq!(kind.section_count(), sections);
            assert_eq!(kind.table_count(), tables);
            assert_eq!(kind.first_section_offset(), first_offset);
        }
        assert_eq!(PortableObjectKind::from_magic(*b"LFXX"), None);
    }

    #[test]
    fn field_type_registry_is_closed_and_has_exact_widths() {
        let expected_widths = [
            Some(1),
            Some(2),
            Some(4),
            Some(8),
            Some(4),
            Some(8),
            Some(16),
            Some(32),
            None,
            None,
            None,
            None,
            Some(4),
        ];

        for (index, field_type) in PortableFieldType::ALL.into_iter().enumerate() {
            let code = u8::try_from(index + 1).unwrap();
            assert_eq!(field_type as u8, code);
            assert_eq!(PortableFieldType::from_code(code), Some(field_type));
            assert_eq!(field_type.fixed_width(), expected_widths[index]);
        }
        assert_eq!(PortableFieldType::from_code(0), None);
        assert_eq!(PortableFieldType::from_code(14), None);
    }

    #[test]
    fn digest_and_length_types_preserve_wire_sizes() {
        assert_eq!(size_of::<Sha256Digest>(), 32);
        assert_eq!(size_of::<NetworkRevisionId>(), 32);
        assert_eq!(size_of::<ExactByteLength>(), 8);
    }

    #[test]
    fn hard_limits_match_g1_contract() {
        assert_eq!(FORMAT_HARD_MAX_TABLE_CHUNK_BYTES, 16_777_216);
        assert_eq!(FORMAT_HARD_MAX_ROWS_PER_CHUNK, 65_536);
        assert_eq!(FORMAT_HARD_MAX_FIELDS_PER_ROW, 17);
        assert_eq!(FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES, 53);
        assert_eq!(FORMAT_HARD_MAX_UTF8_FIELD_BYTES, 1_048_576);
        assert_eq!(FORMAT_HARD_MAX_TOTAL_UTF8_BYTES, 8_388_608);
        assert_eq!(FORMAT_HARD_MAX_VECTOR_ITEMS, 65_536);
        assert_eq!(FORMAT_HARD_MAX_TOTAL_VECTOR_BYTES, 8_388_608);
        assert_eq!(FORMAT_HARD_MAX_RECORD_VECTOR_DEPTH, 1);
        assert_eq!(FORMAT_HARD_MAX_SOURCE_LOCATION_ROWS_PER_CHUNK, 65_536);
        assert_eq!(FORMAT_HARD_MAX_STAGED_CHUNK_BYTES, 50_331_648);
    }
}
