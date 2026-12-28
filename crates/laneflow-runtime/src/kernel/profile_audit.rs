//! 按受信来源重算每个世界的车型绑定，显式审计与候选投入使用共用。
use std::sync::Arc;

use super::{profile_bounds::ProfileSearchBounds, state::WorldBindingState};
use laneflow_static_contract::{NetworkRevisionId, ParticipantProfileSetId, VehicleProfileId};
use laneflow_static_network::{
    CheckedParticipantProfileSet, ProfileClassError, ResolvedVehicleProfiles, SharedNetworkRevision,
};
use thiserror::Error;

/// 车型绑定首处差异。成对的值按期望值、实际值排列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ProfileBindingError {
    /// 来源路网与当前修订或类别表所用修订不一致。
    #[error("路网修订不一致 {0:?} / {1:?}")]
    Revision(NetworkRevisionId, NetworkRevisionId),
    /// 固定步长（毫秒）不一致，即使整张间距表随之改变也拒绝。
    #[error("固定步长不符 {0} / {1} ms")]
    Step(u64, u64),
    /// 绑定的配置集与宿主安装或恢复时提供的配置集不一致。
    #[error("配置集标识不符 {0:?} / {1:?}")]
    ProfileSet(ParticipantProfileSetId, ParticipantProfileSetId),
    /// 配置集标识相同，但世界绑定和安装记录引用了不同的驻留对象。
    #[error("世界绑定与安装记录未共享同一配置集实例")]
    ProfileSetInstance,
    /// 不能在来源路网解析车型的类别。
    #[error(transparent)]
    Class(#[from] ProfileClassError),
    /// 存储单元数不匹配，首项为表名。
    #[error("{0}表长度不符 {1} / {2}")]
    Length(&'static str, usize, usize),
    /// 第一项为表名，第二项为车型。类别值为序号，叠放间距单位为毫米。
    #[error("{0}表车型 {1:?} 不符 {2} / {3}")]
    Vehicle(&'static str, VehicleProfileId, u32, u32),
    /// 搜索上界不符。浮点加速度按 IEEE 754 位型比较。
    #[error("搜索上界 {0} 不符 {1} / {2}")]
    Bound(&'static str, u32, u32),
}

impl WorldBindingState {
    pub(crate) fn check_profiles(
        &self,
        revision: &SharedNetworkRevision,
        profiles: Arc<CheckedParticipantProfileSet>,
        step: u64,
    ) -> Result<(), ProfileBindingError> {
        use ProfileBindingError as Error;
        if self.config.fixed_delta_time_ms() != step {
            return Err(Error::Step(step, self.config.fixed_delta_time_ms()));
        }
        let actual = self.profiles.profile_set().id();
        if profiles.id() != actual {
            return Err(Error::ProfileSet(profiles.id(), actual));
        }
        for actual in [
            self.revision.network_revision(),
            self.profiles.network_revision(),
        ] {
            if actual != revision.network_revision() {
                return Err(Error::Revision(revision.network_revision(), actual));
            }
        }
        let fresh = ResolvedVehicleProfiles::bind(revision, profiles)?;
        self.check_profile_tables(revision, &fresh, self.profiles.classes())
    }
    pub(crate) fn check_profile_tables(
        &self,
        revision: &SharedNetworkRevision,
        fresh: &ResolvedVehicleProfiles,
        classes: &[laneflow_static_contract::ParticipantClassOrdinal],
    ) -> Result<(), ProfileBindingError> {
        use ProfileBindingError as Error;
        let count = fresh.classes().len();
        for (name, len) in [
            ("类别", classes.len()),
            ("叠放间距", self.stack_gaps_mm.len()),
        ] {
            if len != count {
                return Err(Error::Length(name, count, len));
            }
        }
        let mut gaps = Vec::new();
        gaps.try_reserve_exact(count)
            .map_err(|_| ProfileClassError::Allocation)?;
        let expected = ProfileSearchBounds::from_profiles(
            revision.traffic(),
            self.config,
            fresh.vehicles(),
            &mut gaps,
        );
        for (i, row) in fresh.profile_set().profiles().iter().enumerate() {
            for (name, want, got) in [
                ("类别", fresh.classes()[i].raw(), classes[i].raw()),
                ("叠放间距", gaps[i], self.stack_gaps_mm[i]),
            ] {
                if want != got {
                    return Err(Error::Vehicle(name, row.id(), want, got));
                }
            }
        }
        let actual = self.profile_bounds;
        for (name, want, got) in [
            (
                "follower_bumper_mm",
                expected.follower_bumper_mm,
                actual.follower_bumper_mm,
            ),
            (
                "rest_reach_mm",
                expected.rest_reach_mm,
                actual.rest_reach_mm,
            ),
            (
                "max_speed_mm_s",
                expected.max_speed_mm_s,
                actual.max_speed_mm_s,
            ),
            (
                "max_accel_m_s2",
                expected.max_accel_m_s2.to_bits(),
                actual.max_accel_m_s2.to_bits(),
            ),
            (
                "chain_body_mm",
                expected.chain_body_mm,
                actual.chain_body_mm,
            ),
        ] {
            if want != got {
                return Err(Error::Bound(name, want, got));
            }
        }
        Ok(())
    }
}
