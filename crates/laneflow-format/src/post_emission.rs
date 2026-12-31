//! LFCA/LFSM/LFSD 最终字节的无分配后发射闭合检查。

use laneflow_static_contract::{
    CANONICAL_ARTIFACT_FORMAT_VERSION, ExactByteLength, NETWORK_REVISION_DERIVATION_VERSION,
    NetworkRevisionId, PortableObjectKind, Sha256Digest,
};
use sha2::{Digest, Sha256};

use crate::{
    BoundedReReadableObjectSource, CanonicalNetworkInputError, CheckedCanonicalNetworkInput,
    FormatError, FormatLimits, FormatStructure, LimitDimension, ObjectSourceError,
    RegistryCheckedFieldValue, RegistryCheckedRowView, ValueCheckedObjectView,
    canonical_network::{CanonicalNetworkInputProof, check_canonical_network_input_binding},
    object_source::contiguous_bytes,
    preflight_object_values,
    value::ValueCheckProof,
};

/// 调用方从实际 LFSD base 输入保存的预期绑定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpectedSemanticDiffBase {
    /// 预期 LFSD 基线为创世基线：base 派生版本、修订、摘要与字节长度全零。
    Genesis,
    /// 预期 LFSD 基线为指定的 LFCA 制品。
    Artifact {
        /// 基线制品的路网修订派生版本号。
        network_revision_derivation_version: u16,
        /// 基线制品的路网修订标识。
        network_revision: NetworkRevisionId,
        /// 基线制品精确字节内容的 SHA-256 摘要。
        digest: Sha256Digest,
        /// 基线制品的精确字节长度。
        byte_length: ExactByteLength,
    },
}

/// 后发射检查的稳定失败分类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PostEmissionCheckError {
    /// LFCA/LFSM/LFSD 任一来源无法建立连续字节视图，或读取成功但实际字节数与
    /// `exact_byte_length` 不一致（来源校验失败，`BackingChanged`）（
    /// `check_post_emission_bundle`）。
    ObjectSource {
        /// 读取失败的对象种类。
        object: PortableObjectKind,
        /// 来源读取或长度校验失败的具体原因。
        error: ObjectSourceError,
    },
    /// 三对象任一的 framing/registry/值域预检失败，或 provenance/LFCA 修订声明/
    /// LFSM/LFSD 绑定行缺失、字段类型不符（`check_post_emission_bundle`）。
    Format(FormatError),
    /// LFCA/LFSM/LFSD 任一字节长度超过调用方配置的 `max_object_bytes` 上限
    /// （`check_post_emission_bundle`）。
    LimitExceeded {
        /// 超限的资源维度。
        dimension: LimitDimension,
        /// 实测对象字节长度。
        actual: u64,
        /// 调用方配置的单对象字节上限。
        limit: u64,
    },
    /// LFCA 声明修订与重算不一致，经 `CanonicalNetworkInputError` 映射可达
    /// （`check_post_emission_bundle`）。
    NetworkRevisionMismatch,
    /// LFSM 绑定行与实际 LFCA 的派生版本、修订、格式版本、摘要、长度、build ID、
    /// 来源集合摘要或其版本任一不符（`check_post_emission_bundle`）。
    SourceMapBindingMismatch,
    /// LFSD 绑定行的 base 字段与调用方传入的 `ExpectedSemanticDiffBase` 任一不符
    /// （`check_post_emission_bundle`）。
    SemanticDiffBaseBindingMismatch,
    /// LFSD 绑定行的 target 字段与实际 LFCA 的派生版本、修订、摘要或长度任一不符
    /// （`check_post_emission_bundle`）。
    SemanticDiffTargetBindingMismatch,
    /// 重算 LFCA 修订时对 section 字节长度做 `u64` 换算溢出，经
    /// `CanonicalNetworkInputError` 映射可达（`check_post_emission_bundle`）。
    ArithmeticOverflow,
}

impl From<FormatError> for PostEmissionCheckError {
    fn from(value: FormatError) -> Self {
        Self::Format(value)
    }
}

impl From<CanonicalNetworkInputError> for PostEmissionCheckError {
    fn from(value: CanonicalNetworkInputError) -> Self {
        match value {
            CanonicalNetworkInputError::ObjectSource(error) => Self::ObjectSource {
                object: PortableObjectKind::CanonicalArtifact,
                error,
            },
            CanonicalNetworkInputError::Format(error) => Self::Format(error),
            CanonicalNetworkInputError::LimitExceeded {
                dimension,
                actual,
                limit,
            } => Self::LimitExceeded {
                dimension,
                actual,
                limit,
            },
            CanonicalNetworkInputError::NetworkRevisionMismatch => Self::NetworkRevisionMismatch,
            CanonicalNetworkInputError::ArithmeticOverflow => Self::ArithmeticOverflow,
        }
    }
}

#[derive(Clone, Debug)]
struct CheckedObject<S> {
    source: S,
    proof: ValueCheckProof,
    digest: Sha256Digest,
    byte_length: ExactByteLength,
}

/// 后发射检查成功后按值持有三份 LFCA/LFSM/LFSD 不可变来源句柄的进程内能力。
///
/// 字段私有、不可序列化，不复制三份完整对象，也不表示已发布或可信。
/// 句柄本身可以是借用切片或已关闭的暂存来源。
/// [`Self::canonical_network_input`] 消费本值，只保留 LFCA 来源与已完成的检查证明。
#[derive(Clone, Debug)]
pub struct PostEmissionCheckedBundle<L, M, D> {
    canonical_artifact: CheckedObject<L>,
    source_map: CheckedObject<M>,
    semantic_diff: CheckedObject<D>,
    canonical_network_proof: CanonicalNetworkInputProof,
    source_collection_digest_version: u16,
    source_collection_digest: Sha256Digest,
}

impl<L, M, D> PostEmissionCheckedBundle<L, M, D>
where
    L: BoundedReReadableObjectSource,
    M: BoundedReReadableObjectSource,
    D: BoundedReReadableObjectSource,
{
    /// 返回 bundle 内 LFCA 的值域受检视图。
    #[must_use]
    pub fn canonical_artifact_view(&self) -> ValueCheckedObjectView<'_> {
        checked_view(&self.canonical_artifact)
    }

    /// 返回 LFCA 精确字节内容的 SHA-256 摘要。
    #[must_use]
    pub const fn canonical_artifact_digest(&self) -> Sha256Digest {
        self.canonical_artifact.digest
    }

    /// 返回 LFCA 的精确字节长度。
    #[must_use]
    pub const fn canonical_artifact_byte_length(&self) -> ExactByteLength {
        self.canonical_artifact.byte_length
    }

    /// 消费 bundle，只保留 LFCA 来源与已完成的检查证明。
    #[must_use]
    pub fn canonical_network_input(self) -> CheckedCanonicalNetworkInput<L> {
        let CheckedObject {
            source,
            proof,
            digest,
            byte_length,
        } = self.canonical_artifact;
        CheckedCanonicalNetworkInput::from_parts(
            source,
            proof,
            digest,
            byte_length,
            self.canonical_network_proof,
        )
    }

    /// 返回 bundle 内 LFSM 的值域受检视图。
    #[must_use]
    pub fn source_map_view(&self) -> ValueCheckedObjectView<'_> {
        checked_view(&self.source_map)
    }

    /// 返回 LFSM 精确字节内容的 SHA-256 摘要。
    #[must_use]
    pub const fn source_map_digest(&self) -> Sha256Digest {
        self.source_map.digest
    }

    /// 返回 LFSM 的精确字节长度。
    #[must_use]
    pub const fn source_map_byte_length(&self) -> ExactByteLength {
        self.source_map.byte_length
    }

    /// 返回 bundle 内 LFSD 的值域受检视图。
    #[must_use]
    pub fn semantic_diff_view(&self) -> ValueCheckedObjectView<'_> {
        checked_view(&self.semantic_diff)
    }

    /// 返回 LFSD 精确字节内容的 SHA-256 摘要。
    #[must_use]
    pub const fn semantic_diff_digest(&self) -> Sha256Digest {
        self.semantic_diff.digest
    }

    /// 返回 LFSD 的精确字节长度。
    #[must_use]
    pub const fn semantic_diff_byte_length(&self) -> ExactByteLength {
        self.semantic_diff.byte_length
    }

    /// 返回重算并闭合一致的路网修订标识。
    #[must_use]
    pub const fn network_revision(&self) -> NetworkRevisionId {
        self.canonical_network_proof.network_revision()
    }

    /// 返回 LFCA provenance 行中登记的 compiler build ID。
    #[must_use]
    pub fn compiler_build_id(&self) -> &str {
        let provenance = singleton_row(self.canonical_artifact_view(), 6)
            .expect("checked immutable LFCA must retain its provenance row");
        checked_utf8(provenance.field_by_tag(1))
            .expect("checked immutable LFCA must retain compiler build ID")
    }

    /// 返回来源集合摘要的版本号。
    #[must_use]
    pub const fn source_collection_digest_version(&self) -> u16 {
        self.source_collection_digest_version
    }

    /// 返回与 LFCA provenance 绑定的来源集合摘要。
    #[must_use]
    pub const fn source_collection_digest(&self) -> Sha256Digest {
        self.source_collection_digest
    }
}

/// 对 LFCA/LFSM/LFSD 最终不可变来源做后发射闭合检查。
///
/// # Errors
///
/// LFCA/LFSM/LFSD 来源读取、长度或摘要校验、结构/registry/值域格式预检
/// （`Format`）、跨对象绑定一致性（LFSM 的 compiler build ID/来源摘要版本/
/// LFCA 绑定字段与实际 LFCA 不符 `SourceMapBindingMismatch`；LFSD 目标修订
/// 绑定不符 `SemanticDiffTargetBindingMismatch`）、语义差异基线核对或上限
/// 检查失败时返回相应 [`PostEmissionCheckError`]；来源不被修改。
pub fn check_post_emission_bundle<L, M, D>(
    lfca: L,
    lfsm: M,
    lfsd: D,
    expected_base: ExpectedSemanticDiffBase,
    limits: FormatLimits,
) -> Result<PostEmissionCheckedBundle<L, M, D>, PostEmissionCheckError>
where
    L: BoundedReReadableObjectSource,
    M: BoundedReReadableObjectSource,
    D: BoundedReReadableObjectSource,
{
    check_post_emission_bundle_at(lfca, lfsm, lfsd, expected_base, limits, |bytes, limits| {
        preflight_object_values(bytes, PortableObjectKind::CanonicalArtifact, limits)
    })
}

/// 对隔离编制的制品执行三对象与实际差异基线的绑定检查。受检能力在本函数内销毁。
///
/// # Errors
/// 任一对象值域、预算、修订、来源、摘要或差异基线不符时拒绝。
#[cfg(feature = "borrowed-turn-verification")]
pub fn verify_borrowed_turn_bundle(
    lfca: &[u8],
    lfsm: &[u8],
    lfsd: &[u8],
    expected_base: ExpectedSemanticDiffBase,
    limits: FormatLimits,
) -> Result<(), PostEmissionCheckError> {
    inspect_borrowed_sources(lfca, lfsm, lfsd, expected_base, limits).map(drop)
}

/// 隔离验证只保留来源核对需要的视图和绑定。没有网络导入证明，也不能取回受检集合。
#[cfg(feature = "borrowed-turn-verification")]
pub struct BorrowedTurnSources<'a> {
    network: ValueCheckedObjectView<'a>,
    map: ValueCheckedObjectView<'a>,
    identity: (Sha256Digest, ExactByteLength),
    collection: (u16, Sha256Digest),
}

#[cfg(feature = "borrowed-turn-verification")]
impl<'a> BorrowedTurnSources<'a> {
    /// 已核对来源承诺的 LFCA 只读视图。
    #[must_use]
    pub const fn network(&self) -> ValueCheckedObjectView<'a> {
        self.network
    }
    /// 与同一 LFCA 绑定的 LFSM 只读视图。
    #[must_use]
    pub const fn map(&self) -> ValueCheckedObjectView<'a> {
        self.map
    }
    /// LFCA 摘要及精确长度。
    #[must_use]
    pub const fn identity(&self) -> (Sha256Digest, ExactByteLength) {
        self.identity
    }
    /// LFCA 与 LFSM 共同承诺的来源集合版本及摘要。
    #[must_use]
    pub const fn collection(&self) -> (u16, Sha256Digest) {
        self.collection
    }
}

/// 按借道隔离规则同时核对三件套与差异基线。检查结束时销毁所有导入能力。
///
/// # Errors
/// 预算、值域、来源承诺、修订或实际差异基线不符时拒绝。
#[cfg(feature = "borrowed-turn-verification")]
pub fn inspect_borrowed_sources<'a>(
    lfca: &'a [u8],
    lfsm: &'a [u8],
    lfsd: &[u8],
    expected_base: ExpectedSemanticDiffBase,
    limits: FormatLimits,
) -> Result<BorrowedTurnSources<'a>, PostEmissionCheckError> {
    let bundle = check_post_emission_bundle_at(
        lfca,
        lfsm,
        lfsd,
        expected_base,
        limits,
        crate::inspect_borrowed_turns,
    )?;
    // 在已核对的原借用上重借，不重复预检，也不接收另一份外部对象。
    Ok(BorrowedTurnSources {
        network: bundle
            .canonical_artifact
            .proof
            .reborrow(lfca)
            .ok_or(PostEmissionCheckError::SourceMapBindingMismatch)?,
        map: bundle
            .source_map
            .proof
            .reborrow(lfsm)
            .ok_or(PostEmissionCheckError::SourceMapBindingMismatch)?,
        identity: (
            bundle.canonical_artifact_digest(),
            bundle.canonical_artifact_byte_length(),
        ),
        collection: (
            bundle.source_collection_digest_version(),
            bundle.source_collection_digest(),
        ),
    })
}

fn check_post_emission_bundle_at<L, M, D>(
    lfca: L,
    lfsm: M,
    lfsd: D,
    expected_base: ExpectedSemanticDiffBase,
    limits: FormatLimits,
    inspect: fn(&[u8], FormatLimits) -> Result<ValueCheckedObjectView<'_>, FormatError>,
) -> Result<PostEmissionCheckedBundle<L, M, D>, PostEmissionCheckError>
where
    L: BoundedReReadableObjectSource,
    M: BoundedReReadableObjectSource,
    D: BoundedReReadableObjectSource,
{
    let lfca_length = checked_object_length(&lfca, PortableObjectKind::CanonicalArtifact, limits)?;
    let lfsm_length = checked_object_length(&lfsm, PortableObjectKind::SourceMap, limits)?;
    let lfsd_length = checked_object_length(&lfsd, PortableObjectKind::SemanticDiff, limits)?;

    let (
        canonical_artifact_digest,
        source_map_digest,
        semantic_diff_digest,
        canonical_network_proof,
        lfca_proof,
        lfsm_proof,
        lfsd_proof,
        source_collection_digest_version,
        source_collection_digest,
    ) = {
        let lfca_bytes = source_bytes(&lfca, PortableObjectKind::CanonicalArtifact)?;
        let lfsm_bytes = source_bytes(&lfsm, PortableObjectKind::SourceMap)?;
        let lfsd_bytes = source_bytes(&lfsd, PortableObjectKind::SemanticDiff)?;
        let lfca_view = inspect(lfca_bytes, limits)?;
        let lfsm_view = preflight_object_values(lfsm_bytes, PortableObjectKind::SourceMap, limits)?;
        let lfsd_view =
            preflight_object_values(lfsd_bytes, PortableObjectKind::SemanticDiff, limits)?;

        let canonical_artifact_digest = sha256(lfca_bytes);
        let source_map_digest = sha256(lfsm_bytes);
        let semantic_diff_digest = sha256(lfsd_bytes);
        let canonical_network_proof = check_canonical_network_input_binding(lfca_view)?;
        let network_revision = canonical_network_proof.network_revision();

        let lfca_provenance = singleton_row(lfca_view, 6)?;
        let compiler_build_id = checked_utf8(lfca_provenance.field_by_tag(1))?;
        let source_collection_digest_version = checked_u16(lfca_provenance.field_by_tag(2))?;
        let source_collection_digest = checked_sha256(lfca_provenance.field_by_tag(3))?;

        let source_map_binding = singleton_row(lfsm_view, 0)?;
        let source_map_matches = checked_u16(source_map_binding.field_by_tag(1))?
            == NETWORK_REVISION_DERIVATION_VERSION
            && checked_sha256(source_map_binding.field_by_tag(2))?
                == network_revision.into_digest()
            && checked_u16(source_map_binding.field_by_tag(3))?
                == CANONICAL_ARTIFACT_FORMAT_VERSION
            && checked_sha256(source_map_binding.field_by_tag(4))? == canonical_artifact_digest
            && checked_u64(source_map_binding.field_by_tag(5))? == lfca_length
            && checked_utf8(source_map_binding.field_by_tag(6))? == compiler_build_id
            && checked_u16(source_map_binding.field_by_tag(7))? == source_collection_digest_version
            && checked_sha256(source_map_binding.field_by_tag(8))? == source_collection_digest;
        if !source_map_matches {
            return Err(PostEmissionCheckError::SourceMapBindingMismatch);
        }

        let diff_binding = singleton_row(lfsd_view, 0)?;
        let target_matches = checked_u16(diff_binding.field_by_tag(6))?
            == NETWORK_REVISION_DERIVATION_VERSION
            && checked_sha256(diff_binding.field_by_tag(7))? == network_revision.into_digest()
            && checked_sha256(diff_binding.field_by_tag(8))? == canonical_artifact_digest
            && checked_u64(diff_binding.field_by_tag(9))? == lfca_length;
        if !target_matches {
            return Err(PostEmissionCheckError::SemanticDiffTargetBindingMismatch);
        }

        let base_matches = match expected_base {
            ExpectedSemanticDiffBase::Genesis => {
                checked_u8(diff_binding.field_by_tag(1))? == 0
                    && checked_u16(diff_binding.field_by_tag(2))? == 0
                    && checked_sha256(diff_binding.field_by_tag(3))? == Sha256Digest::ZERO
                    && checked_sha256(diff_binding.field_by_tag(4))? == Sha256Digest::ZERO
                    && checked_u64(diff_binding.field_by_tag(5))? == 0
            }
            ExpectedSemanticDiffBase::Artifact {
                network_revision_derivation_version,
                network_revision,
                digest,
                byte_length,
            } => {
                checked_u8(diff_binding.field_by_tag(1))? == 1
                    && checked_u16(diff_binding.field_by_tag(2))?
                        == network_revision_derivation_version
                    && checked_sha256(diff_binding.field_by_tag(3))?
                        == network_revision.into_digest()
                    && checked_sha256(diff_binding.field_by_tag(4))? == digest
                    && checked_u64(diff_binding.field_by_tag(5))? == byte_length.get()
            }
        };
        if !base_matches {
            return Err(PostEmissionCheckError::SemanticDiffBaseBindingMismatch);
        }

        (
            canonical_artifact_digest,
            source_map_digest,
            semantic_diff_digest,
            canonical_network_proof,
            lfca_view.proof(),
            lfsm_view.proof(),
            lfsd_view.proof(),
            source_collection_digest_version,
            source_collection_digest,
        )
    };

    Ok(PostEmissionCheckedBundle {
        canonical_artifact: CheckedObject {
            source: lfca,
            proof: lfca_proof,
            digest: canonical_artifact_digest,
            byte_length: ExactByteLength::new(lfca_length),
        },
        source_map: CheckedObject {
            source: lfsm,
            proof: lfsm_proof,
            digest: source_map_digest,
            byte_length: ExactByteLength::new(lfsm_length),
        },
        semantic_diff: CheckedObject {
            source: lfsd,
            proof: lfsd_proof,
            digest: semantic_diff_digest,
            byte_length: ExactByteLength::new(lfsd_length),
        },
        canonical_network_proof,
        source_collection_digest_version,
        source_collection_digest,
    })
}

fn checked_object_length<S>(
    source: &S,
    object: PortableObjectKind,
    limits: FormatLimits,
) -> Result<u64, PostEmissionCheckError>
where
    S: BoundedReReadableObjectSource,
{
    let actual = source.exact_byte_length().get();
    let limit = limits.max_object_bytes();
    if actual > limit {
        return Err(PostEmissionCheckError::LimitExceeded {
            dimension: LimitDimension::ObjectBytes,
            actual,
            limit,
        });
    }
    let bytes = source_bytes(source, object)?;
    if usize::try_from(actual).ok() != Some(bytes.len()) {
        return Err(PostEmissionCheckError::ObjectSource {
            object,
            error: ObjectSourceError::BackingChanged,
        });
    }
    Ok(actual)
}

fn source_bytes<S>(source: &S, object: PortableObjectKind) -> Result<&[u8], PostEmissionCheckError>
where
    S: BoundedReReadableObjectSource + ?Sized,
{
    contiguous_bytes(source).map_err(|error| PostEmissionCheckError::ObjectSource { object, error })
}

fn checked_view<S>(object: &CheckedObject<S>) -> ValueCheckedObjectView<'_>
where
    S: BoundedReReadableObjectSource,
{
    let bytes = contiguous_bytes(&object.source).expect("checked immutable source cannot drift");
    object
        .proof
        .reborrow(bytes)
        .expect("checked immutable source length cannot drift")
}

#[cfg(feature = "borrowed-turn-verification")]
pub(crate) fn borrowed_collection(
    view: ValueCheckedObjectView<'_>,
) -> Result<Sha256Digest, PostEmissionCheckError> {
    let row = singleton_row(view, 6)?;
    if checked_utf8(row.field_by_tag(1))? != crate::borrowed_geometry::TOOL
        || checked_u16(row.field_by_tag(2))? != 1
    {
        return Err(PostEmissionCheckError::SourceMapBindingMismatch);
    }
    checked_sha256(row.field_by_tag(3))
}

fn sha256(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(bytes).into())
}

fn singleton_row<'a>(
    view: ValueCheckedObjectView<'a>,
    section_ordinal: u32,
) -> Result<RegistryCheckedRowView<'a>, PostEmissionCheckError> {
    view.registry_view()
        .section(section_ordinal)
        .and_then(|section| section.table(0))
        .and_then(|table| table.row(0))
        .ok_or_else(binding_format_error)
}

fn checked_u8(
    field: Option<crate::RegistryCheckedFieldView<'_>>,
) -> Result<u8, PostEmissionCheckError> {
    match field.ok_or_else(binding_format_error)?.value()? {
        RegistryCheckedFieldValue::U8(value) => Ok(value),
        _ => Err(binding_format_error()),
    }
}

fn checked_u16(
    field: Option<crate::RegistryCheckedFieldView<'_>>,
) -> Result<u16, PostEmissionCheckError> {
    match field.ok_or_else(binding_format_error)?.value()? {
        RegistryCheckedFieldValue::U16(value) => Ok(value),
        _ => Err(binding_format_error()),
    }
}

fn checked_u64(
    field: Option<crate::RegistryCheckedFieldView<'_>>,
) -> Result<u64, PostEmissionCheckError> {
    match field.ok_or_else(binding_format_error)?.value()? {
        RegistryCheckedFieldValue::U64(value) => Ok(value),
        _ => Err(binding_format_error()),
    }
}

fn checked_sha256(
    field: Option<crate::RegistryCheckedFieldView<'_>>,
) -> Result<Sha256Digest, PostEmissionCheckError> {
    match field.ok_or_else(binding_format_error)?.value()? {
        RegistryCheckedFieldValue::Sha256(value) => Ok(value),
        _ => Err(binding_format_error()),
    }
}

fn checked_utf8<'a>(
    field: Option<crate::RegistryCheckedFieldView<'a>>,
) -> Result<&'a str, PostEmissionCheckError> {
    match field.ok_or_else(binding_format_error)?.value()? {
        RegistryCheckedFieldValue::Utf8(value) => Ok(value),
        _ => Err(binding_format_error()),
    }
}

const fn binding_format_error() -> PostEmissionCheckError {
    PostEmissionCheckError::Format(FormatError::BindingMismatch {
        structure: FormatStructure::FieldValue,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FormatLimitConfig, object_source::private::SealedImmutableBacking};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const FULL_LFCA: &[u8] = include_bytes!(
        "../../laneflow-compiler/tests/fixtures/portable/lfca-full-spatial/expected.lfca"
    );
    const FULL_LFSM: &[u8] = include_bytes!(
        "../../laneflow-compiler/tests/fixtures/portable/lfca-full-spatial/expected.lfsm"
    );
    const FULL_LFSD: &[u8] = include_bytes!(
        "../../laneflow-compiler/tests/fixtures/portable/lfca-full-spatial/expected.lfsd"
    );

    #[test]
    fn borrowed_mark_fails_value_checks_before_either_revision_check() {
        use crate::{
            CanonicalNetworkInputError, check_canonical_network_input, preflight_object_registry,
        };

        let kind = PortableObjectKind::CanonicalArtifact;
        let limits = FormatLimits::HARD;
        let object = preflight_object_registry(FULL_LFCA, kind, limits).unwrap();
        let section = object.sections().find(|s| s.kind() == 3).unwrap();
        let paths = section.tables().find(|t| t.kind() == 7).unwrap();
        let mark = paths
            .row(0)
            .unwrap()
            .field_by_tag(11)
            .unwrap()
            .value_bytes();
        assert_eq!(mark, &[0]);
        let mut bytes = FULL_LFCA.to_vec();
        bytes[mark.as_ptr().addr() - object.bytes().as_ptr().addr()] = 1;
        // 修复物理块摘要，确保两条正式通路均走到了路径字段核对。
        let old = paths.chunk_digest(0).unwrap();
        let offset = FULL_LFCA
            .windows(32)
            .position(|w| w == old.as_bytes())
            .unwrap();
        let begin = (section.byte_offset() + paths.chunk_byte_offset(0).unwrap()) as usize;
        let end = begin + paths.chunk_exact_byte_length(0).unwrap() as usize;
        let digest = sha256(&bytes[begin..end]);
        bytes[offset..offset + 32].copy_from_slice(digest.as_bytes());
        preflight_object_registry(&bytes, kind, limits).unwrap();
        let error = FormatError::BindingMismatch {
            structure: FormatStructure::RowFields,
        };
        assert_eq!(
            check_canonical_network_input(bytes.as_slice(), limits).unwrap_err(),
            CanonicalNetworkInputError::Format(error),
        );
        assert_eq!(
            check_post_emission_bundle(
                bytes.as_slice(),
                FULL_LFSM,
                FULL_LFSD,
                ExpectedSemanticDiffBase::Genesis,
                limits,
            )
            .unwrap_err(),
            PostEmissionCheckError::Format(error),
        );
    }

    #[derive(Debug)]
    struct MustNotMap {
        length: ExactByteLength,
    }

    impl SealedImmutableBacking for MustNotMap {
        fn contiguous_bytes(&self) -> Result<&[u8], ObjectSourceError> {
            panic!("object limit must be checked before mapping the backing")
        }
    }

    impl BoundedReReadableObjectSource for MustNotMap {
        fn exact_byte_length(&self) -> ExactByteLength {
            self.length
        }

        fn read_exact_at(
            &self,
            _offset: u64,
            _destination: &mut [u8],
        ) -> Result<(), ObjectSourceError> {
            panic!("object limit must be checked before reading the backing")
        }
    }

    #[test]
    fn known_length_limit_precedes_backing_map_hash_and_parse() {
        let mut config = FormatLimitConfig::HARD;
        config.max_object_bytes = 1;
        let error = check_post_emission_bundle(
            MustNotMap {
                length: ExactByteLength::new(2),
            },
            &[][..],
            &[][..],
            ExpectedSemanticDiffBase::Genesis,
            FormatLimits::try_new(config).unwrap(),
        )
        .unwrap_err();
        assert_eq!(
            error,
            PostEmissionCheckError::LimitExceeded {
                dimension: LimitDimension::ObjectBytes,
                actual: 2,
                limit: 1,
            }
        );
    }

    #[derive(Debug)]
    struct InconsistentLength {
        bytes: &'static [u8],
        length: ExactByteLength,
    }

    impl SealedImmutableBacking for InconsistentLength {
        fn contiguous_bytes(&self) -> Result<&[u8], ObjectSourceError> {
            Ok(self.bytes)
        }
    }

    impl BoundedReReadableObjectSource for InconsistentLength {
        fn exact_byte_length(&self) -> ExactByteLength {
            self.length
        }

        fn read_exact_at(
            &self,
            _offset: u64,
            _destination: &mut [u8],
        ) -> Result<(), ObjectSourceError> {
            panic!("known contiguous length mismatch must fail before structured reads")
        }
    }

    #[test]
    fn source_length_mismatch_precedes_hash_and_parse() {
        let error = check_post_emission_bundle(
            InconsistentLength {
                bytes: &[0xa5],
                length: ExactByteLength::new(2),
            },
            &[][..],
            &[][..],
            ExpectedSemanticDiffBase::Genesis,
            FormatLimits::HARD,
        )
        .unwrap_err();
        assert_eq!(
            error,
            PostEmissionCheckError::ObjectSource {
                object: PortableObjectKind::CanonicalArtifact,
                error: ObjectSourceError::BackingChanged,
            }
        );
    }

    #[derive(Debug)]
    struct FailingSource {
        error: ObjectSourceError,
    }

    impl SealedImmutableBacking for FailingSource {
        fn contiguous_bytes(&self) -> Result<&[u8], ObjectSourceError> {
            Err(self.error)
        }
    }

    impl BoundedReReadableObjectSource for FailingSource {
        fn exact_byte_length(&self) -> ExactByteLength {
            ExactByteLength::new(0)
        }

        fn read_exact_at(
            &self,
            _offset: u64,
            _destination: &mut [u8],
        ) -> Result<(), ObjectSourceError> {
            Err(self.error)
        }
    }

    #[test]
    fn failure_in_each_bundle_object_returns_no_checked_capability() {
        let lfca_error = check_post_emission_bundle(
            FailingSource {
                error: ObjectSourceError::ReadFailed,
            },
            &[][..],
            &[][..],
            ExpectedSemanticDiffBase::Genesis,
            FormatLimits::HARD,
        )
        .unwrap_err();
        assert_eq!(
            lfca_error,
            PostEmissionCheckError::ObjectSource {
                object: PortableObjectKind::CanonicalArtifact,
                error: ObjectSourceError::ReadFailed,
            }
        );

        let lfsm_error = check_post_emission_bundle(
            &[][..],
            FailingSource {
                error: ObjectSourceError::ReadFailed,
            },
            &[][..],
            ExpectedSemanticDiffBase::Genesis,
            FormatLimits::HARD,
        )
        .unwrap_err();
        assert_eq!(
            lfsm_error,
            PostEmissionCheckError::ObjectSource {
                object: PortableObjectKind::SourceMap,
                error: ObjectSourceError::ReadFailed,
            }
        );

        let lfsd_error = check_post_emission_bundle(
            &[][..],
            &[][..],
            FailingSource {
                error: ObjectSourceError::ReadFailed,
            },
            ExpectedSemanticDiffBase::Genesis,
            FormatLimits::HARD,
        )
        .unwrap_err();
        assert_eq!(
            lfsd_error,
            PostEmissionCheckError::ObjectSource {
                object: PortableObjectKind::SemanticDiff,
                error: ObjectSourceError::ReadFailed,
            }
        );
    }

    #[derive(Debug)]
    struct DropTrackedSource {
        bytes: &'static [u8],
        drops: Arc<AtomicUsize>,
    }

    impl Drop for DropTrackedSource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl SealedImmutableBacking for DropTrackedSource {
        fn contiguous_bytes(&self) -> Result<&[u8], ObjectSourceError> {
            Ok(self.bytes)
        }
    }

    impl BoundedReReadableObjectSource for DropTrackedSource {
        fn exact_byte_length(&self) -> ExactByteLength {
            ExactByteLength::new(self.bytes.len() as u64)
        }

        fn read_exact_at(
            &self,
            offset: u64,
            destination: &mut [u8],
        ) -> Result<(), ObjectSourceError> {
            self.bytes.read_exact_at(offset, destination)
        }
    }

    #[test]
    fn narrowing_bundle_drops_auxiliary_sources_and_keeps_lfca_source() {
        let drops = Arc::new(AtomicUsize::new(0));
        let tracked = |bytes| DropTrackedSource {
            bytes,
            drops: Arc::clone(&drops),
        };
        let bundle = check_post_emission_bundle(
            tracked(FULL_LFCA),
            tracked(FULL_LFSM),
            tracked(FULL_LFSD),
            ExpectedSemanticDiffBase::Genesis,
            FormatLimits::HARD,
        )
        .expect("checked bundle");
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        let canonical = bundle.canonical_network_input();
        assert_eq!(drops.load(Ordering::Relaxed), 2);
        assert_eq!(canonical.value_checked_view().bytes(), FULL_LFCA);

        drop(canonical);
        assert_eq!(drops.load(Ordering::Relaxed), 3);
    }
}
