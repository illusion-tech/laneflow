//! 以宿主保存的来源显式核对世界绑定，解析及逐值认证由静态路网库执行。
use crate::ProfileBindingError;
use laneflow_static_network::{
    FormatLimits, ProfileSetCheckError, ProfileSetExpectation, SharedNetworkRevision,
};
use std::sync::Arc;
use thiserror::Error;

/// 世界绑定审计失败，区分共享配置集与每世界的派生值。
#[derive(Debug, Error)]
pub enum ProfileAuditError {
    /// 配置集来源、期望或驻留值错误。
    #[error(transparent)]
    Profiles(#[from] ProfileSetCheckError),
    /// 世界绑定与复算不符。
    #[error(transparent)]
    Binding(#[from] ProfileBindingError),
    /// 不允许把被审计的路网用作独立来源。
    #[error("须从受信来源独立重建路网")]
    SameRevisionObject,
}

impl crate::TrafficWorld {
    /// 以从受信来源独立重建的路网、LFPS 来源和宿主保存的固定步长审计本世界。
    /// 路网本身按共享修订认证合同单独核对。失败时不得继续使用失真的对象。
    ///
    /// # Errors
    /// 期望不符、输入损坏或任意一项复算失败均拒绝。安装记录与世界绑定必须
    /// 引用同一个驻留配置集，标识相同的另一份副本也会被拒绝。
    ///
    /// # Panics
    /// 世界因执行 panic 失效后调用会 panic。
    pub fn audit_profile_binding(
        &self,
        revision: &SharedNetworkRevision,
        bytes: &[u8],
        expected: ProfileSetExpectation,
        limits: FormatLimits,
        fixed_delta_time_ms: u64,
    ) -> Result<(), ProfileAuditError> {
        self.execution.assert_usable();
        let binding = &self.state.binding;
        if std::ptr::eq(binding.revision.as_ref(), revision) {
            return Err(ProfileAuditError::SameRevisionObject);
        }
        let fresh = binding
            .profiles
            .profile_set()
            .attest(bytes, expected, limits)?;
        self.state.admin.check_installation(
            fixed_delta_time_ms,
            fresh.id(),
            binding.profiles.profile_set(),
        )?;
        binding.check_profiles(revision, Arc::new(fresh), fixed_delta_time_ms)?;
        Ok(())
    }
}
