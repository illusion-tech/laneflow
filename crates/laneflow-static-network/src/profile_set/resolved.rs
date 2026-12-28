use crate::{CheckedParticipantProfileSet, SharedNetworkRevision, VehicleProfileView};
use laneflow_static_contract::{
    NetworkRevisionId, ParticipantClassId, ParticipantClassOrdinal, VehicleProfileId,
    VehicleProfileOrdinal,
};
use std::sync::Arc;

/// 配置集和目标路网无法建立完整类别对应表。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileClassError {
    /// 无法预留类别对应表。
    Allocation,
    /// 车型引用的类别不在目标路网中。
    UnknownClass {
        /// 引用类别的车型。
        vehicle: VehicleProfileId,
        /// 缺失的参与者类别。
        class: ParticipantClassId,
    },
}

impl std::fmt::Display for ProfileClassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Allocation => f.write_str("无法分配车型类别对应表"),
            Self::UnknownClass { vehicle, class } => write!(
                f,
                "车型 {vehicle:?} 引用的参与者类别 {class:?} 在路网中不存在"
            ),
        }
    }
}
impl std::error::Error for ProfileClassError {}

/// 一份世界绑定的车型到类别对应表。只保存类别序号，车辆参数在世界之间共享。
#[derive(Debug)]
pub struct ResolvedVehicleProfiles {
    revision: NetworkRevisionId,
    profiles: Arc<CheckedParticipantProfileSet>,
    classes: Box<[ParticipantClassOrdinal]>,
}

impl ResolvedVehicleProfiles {
    /// 为目标路网重新解析所有车型，包含闲置车型。车辆尺寸在选路和绑定具体路线时检查。
    ///
    /// # Errors
    /// 无法分配对应表或任一车型缺少类别时，整份绑定失败。
    pub fn bind(
        revision: &SharedNetworkRevision,
        profiles: Arc<CheckedParticipantProfileSet>,
    ) -> Result<Self, ProfileClassError> {
        let mut classes = Vec::new();
        classes
            .try_reserve_exact(profiles.profiles.len())
            .map_err(|_| ProfileClassError::Allocation)?;
        for profile in &profiles.profiles {
            let class = revision.identity().ordinal(profile.class_id).ok_or(
                ProfileClassError::UnknownClass {
                    vehicle: profile.id,
                    class: profile.class_id,
                },
            )?;
            classes.push(class);
        }
        Ok(Self {
            revision: revision.network_revision(),
            profiles,
            classes: classes.into_boxed_slice(),
        })
    }

    /// 类别序号适用的路网修订。
    #[must_use]
    pub const fn network_revision(&self) -> NetworkRevisionId {
        self.revision
    }

    /// 共享的受检配置集。
    #[must_use]
    pub fn profile_set(&self) -> &Arc<CheckedParticipantProfileSet> {
        &self.profiles
    }

    /// 车型规范顺序的完整类别表，供世界绑定认证逐项核对。
    #[must_use]
    pub fn classes(&self) -> &[ParticipantClassOrdinal] {
        &self.classes
    }

    /// 按世界局部序号直接读取车型及类别，不进行稳定标识查找。
    #[must_use]
    pub fn get(&self, ordinal: VehicleProfileOrdinal) -> Option<VehicleProfileView> {
        Some(VehicleProfileView::resolved(
            self.profiles.get(ordinal)?,
            *self.classes.get(ordinal.index())?,
        ))
    }

    /// 在安装、恢复或切换时按序号遍历，计算本世界的派生量。
    pub fn vehicles(&self) -> impl ExactSizeIterator<Item = VehicleProfileView> + '_ {
        self.profiles
            .profiles
            .iter()
            .zip(&self.classes)
            .map(|(profile, &class)| VehicleProfileView::resolved(profile, class))
    }
}
