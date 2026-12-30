//! 已提交清空窗口的只读观测。事件跟随最近成功一拍的裁决发布，不参与信号或路权求值。
use super::{ClearanceError, ClearanceWindows};
use crate::{TrafficWorld, VehicleHandle};

/// 一份越门预约在指定模拟时刻的清空观测。时刻单位为毫秒。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearanceObservation {
    /// 本世界内的车辆句柄。
    pub vehicle: VehicleHandle,
    /// 越门拍提交后的刻度，区分同一车的多次授权。
    pub acquired_tick: u64,
    /// 原方案和历次接管给出的最早清空期限。
    pub deadline_ms: u64,
    /// 观测所对应的已提交模拟时间。
    pub observed_at_ms: u64,
}

/// 同一拍跨过期限并释放时先报告超时，再报告迟到释放。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClearanceEventKind {
    /// 首次到期仍有占用，或在拍内越过期限后才清空。
    Overdue,
    /// 车尾在期限之后才清空最后一个通行段。
    ClearedLate,
}

/// 最近成功一拍的清空事件。宿主可用观测时刻减去期限得到迟到毫秒数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearanceEvent {
    /// 该拍发生的变化。
    pub kind: ClearanceEventKind,
    /// 对应的越门预约和时刻。
    pub observation: ClearanceObservation,
}

impl ClearanceWindows {
    pub(crate) fn observe(
        self,
        events: &mut Vec<ClearanceEvent>,
        vehicle: VehicleHandle,
        acquired_tick: u64,
        start: u64,
        end: u64,
        cleared: bool,
    ) -> Result<(), ClearanceError> {
        let deadline_ms = self.deadline();
        let late = cleared && end > deadline_ms;
        let overdue = start < deadline_ms && end >= deadline_ms && (!cleared || late);
        if !overdue && !late {
            return Ok(());
        }
        let observation = ClearanceObservation {
            vehicle,
            acquired_tick,
            deadline_ms,
            observed_at_ms: end,
        };
        events
            .try_reserve(usize::from(overdue) + usize::from(late))
            .map_err(|_| ClearanceError::Allocation)?;
        if overdue {
            events.push(ClearanceEvent {
                kind: ClearanceEventKind::Overdue,
                observation,
            });
        }
        if late {
            events.push(ClearanceEvent {
                kind: ClearanceEventKind::ClearedLate,
                observation,
            });
        }
        Ok(())
    }
}

impl TrafficWorld {
    /// 最近成功一拍的清空事件，按在册顺序。失败拍保留前值，恢复与接管后为空。
    ///
    /// # Panics
    /// 世界因执行 panic 失效后调用会 panic。
    #[must_use]
    pub fn latest_clearance_events(&self) -> &[ClearanceEvent] {
        self.execution.assert_usable();
        &self.state.committed.conflict.clearance_events
    }

    /// 查询仍在超时占用的预约。恢复和接管后立即生效。已释放或失效句柄返回空。
    ///
    /// # Panics
    /// 世界因执行 panic 失效后调用会 panic。
    #[must_use]
    pub fn clearance_overrun(&self, vehicle: VehicleHandle) -> Option<ClearanceObservation> {
        self.execution.assert_usable();
        let deadline_ms = self.state.clearance_windows(vehicle)?.deadline();
        let observed_at_ms = self.state.committed.time_ms;
        if observed_at_ms < deadline_ms {
            return None;
        }
        let acquired_tick = self
            .state
            .conflict_read()
            .reservation(vehicle)?
            .acquired_tick();
        Some(ClearanceObservation {
            vehicle,
            acquired_tick,
            deadline_ms,
            observed_at_ms,
        })
    }
}
