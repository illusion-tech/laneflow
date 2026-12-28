//! 独立于路网修订的 LFPS 受检输入。车型身份、行序和标识在读取边界核对。

use laneflow_static_contract::{
    EntityKind, ExactByteLength, IDENTITY_ENCODING_VERSION, IDENTITY_MAGIC,
    IDENTITY_REGISTRY_REVISION, PARTICIPANT_PROFILE_SET_FORMAT_VERSION, ParticipantProfileSetId,
    PortableObjectKind, STABLE_ID_DOMAIN_PREFIX, Sha256Digest, VehicleProfileContentDigest,
};
use sha2::{Digest, Sha256};

use crate::{
    FormatError, FormatLimits, FormatStructure, RegistryCheckedObjectView,
    RegistryCheckedTableView, preflight_object_values,
};

pub(crate) fn profile_set_hash(count: u32) -> Sha256 {
    Sha256::new()
        .chain_update(b"laneflow.participant-profile-set.v1\0")
        .chain_update(PARTICIPANT_PROFILE_SET_FORMAT_VERSION.to_le_bytes())
        .chain_update(IDENTITY_ENCODING_VERSION.to_le_bytes())
        .chain_update(IDENTITY_REGISTRY_REVISION.to_le_bytes())
        .chain_update(count.to_le_bytes())
}

// 按 Identity v1 的登记顺序独立重算。调用点已核对两项 ASCII 的语法与长度。
pub(crate) fn vehicle_id(namespace: &[u8], key: &[u8]) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    let kind = EntityKind::VehicleProfile;
    h.update(STABLE_ID_DOMAIN_PREFIX);
    h.update(&IDENTITY_MAGIC);
    h.update(&IDENTITY_ENCODING_VERSION.to_le_bytes());
    h.update(&kind.code().to_le_bytes());
    h.update(&2_u16.to_le_bytes());
    for (tag, value) in kind.required_tags().iter().zip([namespace, key]) {
        h.update(&tag.code().to_le_bytes());
        h.update(&(value.len() as u32).to_le_bytes());
        h.update(value);
    }
    let mut id = [0; 16];
    id.copy_from_slice(&h.finalize().as_bytes()[..16]);
    id
}

const MISMATCH: FormatError = FormatError::BindingMismatch {
    structure: FormatStructure::TableRows,
};

fn tables(
    view: RegistryCheckedObjectView<'_>,
) -> Result<(ParticipantProfileSetId, RegistryCheckedTableView<'_>), FormatError> {
    let header = view
        .section(0)
        .and_then(|s| s.table(0))
        .and_then(|t| t.row(0))
        .ok_or(MISMATCH)?;
    let bytes = header.field_by_tag(3).ok_or(MISMATCH)?.value_bytes();
    let id = ParticipantProfileSetId::from_digest(Sha256Digest::from_bytes(
        bytes.try_into().map_err(|_| MISMATCH)?,
    ));
    let rows = view.section(1).and_then(|s| s.table(0)).ok_or(MISMATCH)?;
    Ok((id, rows))
}

pub(crate) fn validate_profile_set_id(
    view: RegistryCheckedObjectView<'_>,
) -> Result<(), FormatError> {
    let (id, rows) = tables(view)?;
    let mut hash = profile_set_hash(rows.row_count());
    for row in rows.rows() {
        hash.update(row.bytes());
    }
    if hash.finalize()[..] != id.as_digest().as_bytes()[..] {
        return Err(MISMATCH);
    }
    Ok(())
}

/// 经过完整结构、值域、稳定标识、严格行序和配置集标识检查的 LFPS 借用。
/// 类别在特定路网中是否存在，由世界安装、恢复与修订切换另行核对。
#[derive(Clone, Copy, Debug)]
pub struct CheckedProfileSetInput<'a> {
    id: ParticipantProfileSetId,
    digest: Sha256Digest,
    length: ExactByteLength,
    vehicles: RegistryCheckedTableView<'a>,
}

impl<'a> CheckedProfileSetInput<'a> {
    /// 配置集的语义标识。
    #[must_use]
    pub const fn id(self) -> ParticipantProfileSetId {
        self.id
    }

    /// 整份对象精确字节的 SHA-256。
    #[must_use]
    pub const fn object_digest(self) -> Sha256Digest {
        self.digest
    }

    /// 对象的精确字节数。
    #[must_use]
    pub const fn byte_length(self) -> ExactByteLength {
        self.length
    }

    /// 按稳定标识升序排列的车辆配置表。
    #[must_use]
    pub const fn vehicles(self) -> RegistryCheckedTableView<'a> {
        self.vehicles
    }

    /// 按规范顺序流式读取车辆配置行。各行的内容摘要不含序号、表头或分块信息。
    pub fn profiles(
        self,
    ) -> impl Iterator<
        Item = (
            crate::RegistryCheckedRowView<'a>,
            VehicleProfileContentDigest,
        ),
    > {
        self.vehicles.rows().map(|row| {
            let mut hash = blake3::Hasher::new();
            hash.update(b"laneflow.vehicle-profile-content.v1\0");
            hash.update(row.bytes());
            (
                row,
                VehicleProfileContentDigest::from_bytes(*hash.finalize().as_bytes()),
            )
        })
    }
}

/// 对最终 LFPS 字节执行受限读取。不会分配与文件规模成比例的临时缓冲区。
///
/// # Errors
/// 结构、预算、车型身份、参数、行序或配置集标识不满足 LFPS 合同时拒绝。
pub fn check_profile_set_input(
    bytes: &[u8],
    limits: FormatLimits,
) -> Result<CheckedProfileSetInput<'_>, FormatError> {
    let checked =
        preflight_object_values(bytes, PortableObjectKind::ParticipantProfileSet, limits)?;
    let (id, vehicles) = tables(checked.registry_view())?;
    Ok(CheckedProfileSetInput {
        id,
        digest: Sha256Digest::from_bytes(Sha256::digest(bytes).into()),
        length: ExactByteLength::new(bytes.len() as u64),
        vehicles,
    })
}
