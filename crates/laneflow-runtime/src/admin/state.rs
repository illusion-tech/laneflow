//! 每世界管理数据的唯一所有者。

use super::migration_journal::MigrationDeltaJournal;
use crate::ProfileBindingError;
use crate::kernel::state::WorldBindingState;
use laneflow_static_contract::ParticipantProfileSetId;
use laneflow_static_network::{CheckedParticipantProfileSet, SharedNetworkRevision};
use std::sync::Arc;

/// 在安装或冷恢复时从宿主输入留存。每个实例单独分配，切换候选与源实例共享。
struct Installation {
    step_ms: u64,
    profile_set_id: ParticipantProfileSetId,
    profiles: Arc<CheckedParticipantProfileSet>,
}

/// 切换日志及配对世代；不授予步进任意管理权限。
pub(crate) struct AdministrativeState {
    installation: Arc<Installation>,
    /// 已开启的迁移增量日志（#513 C 部分）：`Some` ⟺ 本世界存在在途切换事务。
    /// 开启与关闭都只发生在切换事务的原子边界；溢出粘性置位，从不影响本世界
    /// 自身的提交路径。
    pub(crate) migration_journal: Option<MigrationDeltaJournal>,
    /// 日志开启轮次：每次成功开启日志都递增（进程内守卫，不落盘）。事务绑定
    /// 开启时的轮次，配对校验一并比对——世界级恢复后重新开启的新日志
    /// 对旧事务按配对失配失败关闭，防止旧事务认领后继日志。
    pub(crate) migration_epoch: u64,
}

impl AdministrativeState {
    pub(crate) fn new(step_ms: u64, profiles: &Arc<CheckedParticipantProfileSet>) -> Self {
        Self {
            installation: Arc::new(Installation {
                step_ms,
                profile_set_id: profiles.id(),
                profiles: Arc::clone(profiles),
            }),
            migration_journal: None,
            migration_epoch: 0,
        }
    }

    pub(super) fn for_cutover(&self) -> Self {
        Self {
            installation: Arc::clone(&self.installation),
            migration_journal: None,
            migration_epoch: 0,
        }
    }

    pub(super) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.installation, &other.installation)
    }

    /// 显式审计以宿主提供的外部来源为期望值，也须核对切换将使用的安装记录。
    pub(super) fn check_installation(
        &self,
        expected_step_ms: u64,
        expected_id: ParticipantProfileSetId,
        bound: &Arc<CheckedParticipantProfileSet>,
    ) -> Result<(), ProfileBindingError> {
        if self.installation.step_ms != expected_step_ms {
            return Err(ProfileBindingError::Step(
                expected_step_ms,
                self.installation.step_ms,
            ));
        }
        if self.installation.profile_set_id != expected_id {
            return Err(ProfileBindingError::ProfileSet(
                expected_id,
                self.installation.profile_set_id,
            ));
        }
        self.check_profile_instance(bound)
    }

    // 只核对同一世界内部的两份引用。来自宿主的独立重建对象只用于逐值认证。
    fn check_profile_instance(
        &self,
        bound: &Arc<CheckedParticipantProfileSet>,
    ) -> Result<(), ProfileBindingError> {
        let expected = self.installation.profile_set_id;
        let installed = &self.installation.profiles;
        for actual in [installed.id(), bound.id()] {
            if actual != expected {
                return Err(ProfileBindingError::ProfileSet(expected, actual));
            }
        }
        if !Arc::ptr_eq(installed, bound) {
            return Err(ProfileBindingError::ProfileSetInstance);
        }
        Ok(())
    }

    /// 从安装时保留的输入重新解析类别并逐值复算。共享对象本身由来源审计认证。
    pub(super) fn check_binding(
        &self,
        binding: &WorldBindingState,
        revision: &SharedNetworkRevision,
    ) -> Result<(), ProfileBindingError> {
        self.check_profile_instance(binding.profiles.profile_set())?;
        binding.check_profiles(
            revision,
            Arc::clone(&self.installation.profiles),
            self.installation.step_ms,
        )
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
impl AdministrativeState {
    /// 返回管理数据保留的逻辑字节数（仅测试用）。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            installation,
            migration_journal,
            migration_epoch: _,
        } = self;
        // 安装记录本身计入本实例。受检 LFPS 由宿主共享，引用不重复计入其数组。
        let Installation {
            step_ms: _,
            profile_set_id: _,
            profiles: _,
        } = installation.as_ref();
        core::mem::size_of_val(installation.as_ref()) as u64
            + migration_journal
                .as_ref()
                .map_or(0, MigrationDeltaJournal::retained_logical_bytes)
    }
}
