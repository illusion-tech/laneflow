//! 绑定路网、车型与固定步长后一次求出搜索上界。只用它们限制搜索范围，
//! 具体车辆仍按自己的参数和叠放间距裁决。
use laneflow_static_network::{SharedTrafficNetwork, VehicleProfileView};

use super::{entry_frontier::horizon_reach_mm, held_approach, tick};
use crate::WorldConfig;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ProfileSearchBounds {
    /// 查询可能跟随新车的车辆时，需从新车车尾往上游看的最大距离。
    pub(crate) follower_bumper_mm: u32,
    /// 静止时所需的最大查询窗或有限叠放间距，另加取整余量。空配置集为零。
    pub(crate) rest_reach_mm: u32,
    pub(crate) max_speed_mm_s: u32,
    pub(crate) max_accel_m_s2: f32,
    pub(crate) chain_body_mm: u32,
}

impl ProfileSearchBounds {
    pub(crate) fn from_profiles(
        traffic: &SharedTrafficNetwork,
        config: WorldConfig,
        profiles: impl Iterator<Item = VehicleProfileView>,
        gaps: &mut Vec<u32>,
    ) -> Self {
        let delta_s = config.fixed_delta_time_ms() as f32 / 1_000.0;
        let max_speed_mm_s = traffic
            .lane_speed_limits_millimetres_per_second()
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let mut follower_bumper_mm = 0;
        let mut rest = None;
        let mut max_accel_m_s2 = 0.0_f32;
        let mut chain_body_mm = 0;
        gaps.clear();
        for profile in profiles {
            let gap = tick::stack_gap_of(profile, delta_s);
            gaps.push(gap);
            // 起不了步的车型不能叠放。无穷叠放间距不扩张停稳查询窗。
            if gap != u32::MAX {
                rest = rest.max(Some(i64::from(gap)));
            }
            let window = held_approach::rest_window_mm(profile, delta_s);
            rest = rest.max(window);
            if let Some(horizon) = tick::leader_query_horizon(max_speed_mm_s, profile, delta_s) {
                follower_bumper_mm = follower_bumper_mm.max(horizon.bumper_gap_mm);
            }
            max_accel_m_s2 = max_accel_m_s2.max(profile.max_accel());
            chain_body_mm = chain_body_mm
                .max(profile.length_mm().saturating_add(profile.min_gap_mm()))
                .max(window.and_then(|mm| u32::try_from(mm).ok()).unwrap_or(0));
        }
        let rest_reach_mm = match rest {
            None if gaps.is_empty() => 0,
            None => u32::MAX,
            Some(mm) => u32::try_from(mm + 2).unwrap_or(u32::MAX),
        };
        Self {
            follower_bumper_mm,
            rest_reach_mm,
            max_speed_mm_s,
            max_accel_m_s2,
            chain_body_mm,
        }
    }

    /// 同一限速和非负时窗下，可达距离对加速度单调。只需保留最大加速度，
    /// 不必为每个证明时窗遍历全部车型。空表没有可跟随的车辆。
    pub(crate) fn chain_reach_mm(self, horizon_ms: u64) -> u32 {
        if self.max_accel_m_s2 == 0.0 {
            return 0;
        }
        let travel = horizon_reach_mm(self.max_speed_mm_s, self.max_accel_m_s2, horizon_ms);
        (travel.ceil() as u32).saturating_add(self.chain_body_mm)
    }
}
