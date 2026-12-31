use std::num::NonZeroU32;

/// 宿主的交通容量上限与固定步长。四项容量均可取零，构造受检配置时校验步长。
///
/// 每一项均须在调用处显式给出。
///
/// ```compile_fail,E0063
/// use laneflow_runtime::WorldConfigInput;
/// let _ = WorldConfigInput {
///     vehicle_capacity: 2,
///     route_capacity: 3,
///     route_edge_occurrence_capacity: 5,
///     fixed_delta_time_ms: 100,
/// };
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorldConfigInput {
    /// 车辆槽位上限。
    pub vehicle_capacity: u32,
    /// 路线槽位上限。
    pub route_capacity: u32,
    /// 全部存活路线的边出现总数上限。
    pub route_edge_occurrence_capacity: u64,
    /// 全部存活路线的冲突通行出现总数上限。
    pub route_conflict_occurrence_capacity: u64,
    /// 世界运行期间的固定步长，单位为毫秒。
    pub fixed_delta_time_ms: u64,
}

/// 宿主独立于路网修订即可诊断的配置错误。
///
/// 外部宿主匹配错误时须为后续变体保留通配分支。
///
/// ```compile_fail,E0004
/// use laneflow_runtime::WorldConfigError;
/// fn actual(error: WorldConfigError) -> u64 {
///     match error {
///         WorldConfigError::DeltaOutOfRange { actual, .. } => actual,
///     }
/// }
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum WorldConfigError {
    /// 固定步长超出可用的毫秒范围。
    #[error("fixed_delta_time_ms 必须落在 {min}..={max}，实际 {actual}")]
    DeltaOutOfRange {
        /// 调用方提供的步长。
        actual: u64,
        /// 合法下限（含）。
        min: u64,
        /// 合法上限（含）。
        max: u64,
    },
}

/// 每世界交通配置；容量和固定步长进入快照与逻辑摘要，执行并行度另行指定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorldConfig {
    vehicle_capacity: u32,
    route_capacity: u32,
    route_edge_occurrence_capacity: u64,
    route_conflict_occurrence_capacity: u64,
    fixed_delta_time_ms: u64,
    handoff_driving: Option<crate::HandoffDrivingConfig>,
}

impl WorldConfig {
    /// 根据宿主指定的容量与步长构造世界配置。
    ///
    /// # Errors
    ///
    /// 固定步长超出 `4..=1000` 毫秒时返回 [`WorldConfigError::DeltaOutOfRange`]。
    pub const fn try_new(input: WorldConfigInput) -> Result<Self, WorldConfigError> {
        const MIN: u64 = 4;
        const MAX: u64 = 1_000;
        if input.fixed_delta_time_ms < MIN || input.fixed_delta_time_ms > MAX {
            return Err(WorldConfigError::DeltaOutOfRange {
                actual: input.fixed_delta_time_ms,
                min: MIN,
                max: MAX,
            });
        }
        Ok(Self {
            vehicle_capacity: input.vehicle_capacity,
            route_capacity: input.route_capacity,
            route_edge_occurrence_capacity: input.route_edge_occurrence_capacity,
            route_conflict_occurrence_capacity: input.route_conflict_occurrence_capacity,
            fixed_delta_time_ms: input.fixed_delta_time_ms,
            handoff_driving: None,
        })
    }

    /// 在安装世界前启用动态横移，并指定净空曲线、分段跨度与行程容差。
    #[must_use]
    pub const fn with_handoff_driving(mut self, config: crate::HandoffDrivingConfig) -> Self {
        self.handoff_driving = Some(config);
        self
    }

    /// 世界实际使用的动态横移驾驶参数。普通世界返回 `None`。
    #[must_use]
    pub const fn handoff_driving(&self) -> Option<&crate::HandoffDrivingConfig> {
        self.handoff_driving.as_ref()
    }

    /// 恢复路线时临时容纳全部冲突通行出现，重编译后按保存与目标容量核对实际总数。
    pub(crate) const fn for_route_restore(self) -> Self {
        Self {
            route_conflict_occurrence_capacity: u64::MAX,
            ..self
        }
    }

    /// 车辆槽位容量上限。
    #[must_use]
    pub const fn vehicle_capacity(self) -> u32 {
        self.vehicle_capacity
    }

    /// 路线槽位容量上限。
    #[must_use]
    pub const fn route_capacity(self) -> u32 {
        self.route_capacity
    }

    /// 返回路线槽、边占用与冲突占用容量各加余量的配置副本；供验证/测量入口
    /// 在目录路线之外预留注册余量。容量进入快照与逻辑摘要：余量装机与标准
    /// 装机的逻辑摘要不同，仅在自含测量世界使用。
    #[must_use]
    pub const fn with_added_route_capacity(
        self,
        extra_routes: u32,
        extra_edge_occurrences: u64,
        extra_conflict_occurrences: u64,
    ) -> Self {
        Self {
            route_capacity: self.route_capacity.saturating_add(extra_routes),
            route_edge_occurrence_capacity: self
                .route_edge_occurrence_capacity
                .saturating_add(extra_edge_occurrences),
            route_conflict_occurrence_capacity: self
                .route_conflict_occurrence_capacity
                .saturating_add(extra_conflict_occurrences),
            ..self
        }
    }

    /// 全部存活动态路线 `edges.len()` 的总和；重复边按 occurrence 计数。
    #[must_use]
    pub const fn route_edge_occurrence_capacity(self) -> u64 {
        self.route_edge_occurrence_capacity
    }

    /// 全部存活路线 `conflicts.len()` 的总和；重复 passage occurrence 逐项计数。
    #[must_use]
    pub const fn route_conflict_occurrence_capacity(self) -> u64 {
        self.route_conflict_occurrence_capacity
    }

    /// 固定步长（毫秒）。
    #[must_use]
    pub const fn fixed_delta_time_ms(self) -> u64 {
        self.fixed_delta_time_ms
    }
}

/// 宿主显式指定的执行配置，不进入交通快照、摘要或共享静态路网。
///
/// 线程数是参与计算的线程数：1 在调用线程上计算、不创建辅助线程；N ≥ 2 时
/// 由 N 个世界独占的池线程计算，调用线程只等待。构造器不验证当前后端的能力，
/// 不支持的数量由安装或完整交通恢复后的执行校验拒绝。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExecutionConfig {
    worker_count: NonZeroU32,
}

/// 当前后端支持的最大 worker 数，对应并行执行 §8 实验矩阵 1/2/4/8/16 上限
/// （#705 开放 P2 运动/前视预览的真实多 worker 分发）。
pub(crate) const MAX_SUPPORTED_WORKERS: u32 = 16;

impl ExecutionConfig {
    /// 指定一次同步操作参与计算的线程数上限。
    #[must_use]
    pub const fn new(worker_count: NonZeroU32) -> Self {
        Self { worker_count }
    }

    /// 参与计算的非零线程数上限。
    #[must_use]
    pub const fn worker_count(self) -> NonZeroU32 {
        self.worker_count
    }

    pub(crate) fn validate_supported(self) -> Result<(), crate::ExecutionInitError> {
        if self.worker_count.get() > MAX_SUPPORTED_WORKERS {
            return Err(crate::ExecutionInitError::UnsupportedWorkerCount {
                requested: self.worker_count.get(),
                max_supported: MAX_SUPPORTED_WORKERS,
            });
        }
        Ok(())
    }
}

/// 单次步进输入。`delta_time_ms` 必须等于 world 的固定步长。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TickInput {
    /// 本次请求的固定步长。
    pub delta_time_ms: u64,
}

impl TickInput {
    /// 创建步进输入。
    #[must_use]
    pub const fn new(delta_time_ms: u64) -> Self {
        Self { delta_time_ms }
    }
}

/// 普通收集和横移重建共用，交付时只保留有效记录。
#[derive(Clone, Default)]
pub(super) enum ParkingArrivals {
    #[default]
    Empty,
    One(crate::ParkingArrivalObservation),
    Many(Vec<crate::ParkingArrivalObservation>),
}

impl ParkingArrivals {
    pub(super) fn as_slice(&self) -> &[crate::ParkingArrivalObservation] {
        match self {
            Self::Empty => &[],
            Self::One(row) => std::slice::from_ref(row),
            Self::Many(rows) => rows,
        }
    }
}

impl std::fmt::Debug for ParkingArrivals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl PartialEq for ParkingArrivals {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for ParkingArrivals {}

/// 成功步进后的可观察时间。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StepOutcome {
    tick_index: u64,
    time_ms: u64,
    parking_arrivals: ParkingArrivals,
}

impl StepOutcome {
    /// 构造成功步进结果；仅供 world 提交路径使用。
    pub(super) const fn new(
        tick_index: u64,
        time_ms: u64,
        parking_arrivals: ParkingArrivals,
    ) -> Self {
        Self {
            tick_index,
            time_ms,
            parking_arrivals,
        }
    }

    /// 成功步进后的已提交 `tick_index`。
    #[must_use]
    pub const fn tick_index(&self) -> u64 {
        self.tick_index
    }

    /// 成功步进后的已提交 `time_ms`。
    #[must_use]
    pub const fn time_ms(&self) -> u64 {
        self.time_ms
    }

    /// 本拍从未到达变为 exact committed arrival 的稳定 live-order observation。
    #[must_use]
    pub fn parking_arrivals(&self) -> &[crate::ParkingArrivalObservation] {
        self.parking_arrivals.as_slice()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_added_route_capacity_saturates_and_identity() {
        let input = WorldConfigInput {
            vehicle_capacity: 1,
            route_capacity: 2,
            route_edge_occurrence_capacity: 3,
            route_conflict_occurrence_capacity: 4,
            fixed_delta_time_ms: 5,
        };
        let base = WorldConfig::try_new(input).unwrap();
        assert_eq!(base.with_added_route_capacity(0, 0, 0), base);
        assert_eq!(
            base.with_added_route_capacity(1, 1, 1),
            WorldConfig::try_new(WorldConfigInput {
                route_capacity: 3,
                route_edge_occurrence_capacity: 4,
                route_conflict_occurrence_capacity: 5,
                ..input
            })
            .unwrap()
        );
        let full = WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: u32::MAX,
            route_capacity: u32::MAX,
            route_edge_occurrence_capacity: u64::MAX,
            route_conflict_occurrence_capacity: u64::MAX,
            ..input
        })
        .unwrap();
        assert_eq!(
            full.with_added_route_capacity(1, 1, 1),
            full,
            "capacity additions saturate instead of overflowing"
        );
    }
}
