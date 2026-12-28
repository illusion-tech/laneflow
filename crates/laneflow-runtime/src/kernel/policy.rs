//! 显式世界策略绑定；共享规则只借用共享静态路网，步长派生表由世界独占。
use crate::InstallError;
use laneflow_static_contract::{EntityKind, RightOfWayPolicySetId, RightOfWayPolicySetOrdinal};
use laneflow_static_network::{PolicyView, SharedNetworkRevision};

/// 宿主明确指定的策略稳定身份；业务时间及版本选用规则由宿主拥有。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PolicyPin {
    /// 钉定的路权策略集稳定身份。
    pub policy: RightOfWayPolicySetId,
}

/// 唯一安装入口的必填选择；没有默认策略或安装后 setter。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WorldPolicySelection {
    /// 整个共享静态路网没有 Gate、ConflictZone、ParticipantStream 时才合法。
    NotRequired,
    /// 宿主钉定的路权策略；安装时按稳定身份在共享静态路网中解析。
    Pinned(PolicyPin),
}

/// 当前世界步长对应的保守间隙；下标与所选策略的 gap_profiles 一致。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DerivedPolicyGap {
    required_lead_ms: u64,
    required_lag_ms: u64,
}
impl DerivedPolicyGap {
    /// 所需前导间隙（毫秒）。
    #[must_use]
    pub const fn required_lead_ms(self) -> u64 {
        self.required_lead_ms
    }
    /// 所需后随间隙（毫秒）。
    #[must_use]
    pub const fn required_lag_ms(self) -> u64 {
        self.required_lag_ms
    }
}

/// 安装时确定的世界策略绑定：选择、序号、按步长派生的间隙表与 frontier 证明时窗。
pub(crate) struct WorldPolicyBinding {
    selection: WorldPolicySelection,
    ordinal: Option<RightOfWayPolicySetOrdinal>,
    gaps: Box<[DerivedPolicyGap]>,
    frontier_proof_horizon_ms: Option<u64>,
}

#[cfg(any(test, feature = "execution-evidence"))]
impl WorldPolicyBinding {
    /// 测试用：策略绑定持有的逻辑字节数。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            selection: _,
            ordinal: _,
            gaps,
            frontier_proof_horizon_ms: _,
        } = self;
        crate::kernel::state::slice_bytes(gaps)
    }
}

impl WorldPolicyBinding {
    /// 安装策略绑定：校验选择与共享静态路网，按步长派生保守间隙表。
    pub(crate) fn install(
        revision: &SharedNetworkRevision,
        selection: WorldPolicySelection,
        dt: u64,
    ) -> Result<Self, InstallError> {
        let ordinal = match selection {
            WorldPolicySelection::NotRequired => {
                if [
                    EntityKind::ManeuverGate,
                    EntityKind::ConflictZone,
                    EntityKind::ParticipantStream,
                ]
                .iter()
                .any(|kind| revision.traffic().entity_counts().count(*kind) != 0)
                {
                    return Err(InstallError::PolicyRequired);
                }
                None
            }
            WorldPolicySelection::Pinned(pin) => Some(
                revision
                    .identity()
                    .ordinal(pin.policy)
                    .ok_or(InstallError::UnknownPolicy { policy: pin.policy })?,
            ),
        };
        let mut gaps = Vec::new();
        let mut horizon = None;
        if let Some(ordinal) = ordinal {
            let policy = revision
                .policy()
                .policy(ordinal)
                .ok_or(InstallError::UnknownPolicy {
                    policy: match selection {
                        WorldPolicySelection::Pinned(pin) => pin.policy,
                        WorldPolicySelection::NotRequired => unreachable!(),
                    },
                })?;
            policy
                .gap_profiles()
                .len()
                .checked_mul(core::mem::size_of::<DerivedPolicyGap>())
                .filter(|bytes| *bytes <= isize::MAX as usize)
                .ok_or(InstallError::PolicyCapacityOverflow)?;
            gaps.try_reserve_exact(policy.gap_profiles().len())
                .map_err(|_| InstallError::PolicyAllocationFailed)?;
            for (i, gap) in policy.gap_profiles().iter().enumerate() {
                let overflow = InstallError::PolicyGapOverflow {
                    gap_profile_index: u32::try_from(i)
                        .map_err(|_| InstallError::PolicyCapacityOverflow)?,
                };
                let lead = checked_ms(dt, gap.minimum_lead_ms())
                    .and_then(|v| checked_ms(v, gap.clearance_ms()))
                    .ok_or(overflow)?;
                // clear 时间按 post-step 末端记录；lag 从该保守基准计已逝时间，
                // 不再加 dt。只有 lead 需要覆盖 subject 在本 interval 末端 crossing。
                let lag = checked_ms(gap.minimum_lag_ms(), gap.clearance_ms()).ok_or(overflow)?;
                let proof = checked_ms(lead, 1).ok_or(overflow)?;
                horizon = Some(horizon.map_or(proof, |old: u64| old.max(proof)));
                gaps.push(DerivedPolicyGap {
                    required_lead_ms: lead,
                    required_lag_ms: lag,
                });
            }
        }
        Ok(Self {
            selection,
            ordinal,
            gaps: gaps.into_boxed_slice(),
            frontier_proof_horizon_ms: horizon,
        })
    }

    /// 安装时的策略选择。
    pub(crate) const fn selection(&self) -> WorldPolicySelection {
        self.selection
    }
    /// 在所给共享修订上解析所选策略视图；未绑定时返回 `None`。
    pub(crate) fn policy<'a>(&self, revision: &'a SharedNetworkRevision) -> Option<PolicyView<'a>> {
        revision.policy().policy(self.ordinal?)
    }
    /// 与所选策略 `gap_profiles` 同序的步长派生间隙表。
    pub(crate) fn gaps(&self) -> &[DerivedPolicyGap] {
        &self.gaps
    }
    /// frontier 证明时窗（毫秒）；无策略时为 `None`。
    pub(crate) const fn horizon(&self) -> Option<u64> {
        self.frontier_proof_horizon_ms
    }
}

fn checked_ms(a: u64, b: u64) -> Option<u64> {
    a.checked_add(b)
        .filter(|value| *value <= 9_007_199_254_740_991)
}

#[cfg(test)]
mod tests {
    #[test]
    fn derived_milliseconds_never_exceed_portable_integer_domain() {
        assert_eq!(
            super::checked_ms(9_007_199_254_740_990, 1),
            Some(9_007_199_254_740_991)
        );
        assert_eq!(super::checked_ms(9_007_199_254_740_991, 1), None);
        assert_eq!(super::checked_ms(u64::MAX, 1), None);
    }
}
