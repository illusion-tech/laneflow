//! 借道转弯的安装验收及清空期限。依据只在建立绑定和接管时使用。
mod admission;
mod isolation;
mod progress;
mod terminal;
mod window;

use super::state::{CommittedWorldState, WorldBindingState, WorldState};
use crate::{ConflictPassageRange, VehicleHandle};
use laneflow_static_contract::{
    BorrowedSteering, GateInterpretation, GateProhibition, ManeuverGateOrdinal,
    ManeuverPathOrdinal, SignalPhaseOrdinal, VehicleProfileId, VehicleProfileOrdinal,
};
use laneflow_static_network::SharedNetworkRevision;
use thiserror::Error;

pub use admission::BorrowedTurnEvidence;
pub(crate) use admission::TurnBinding;
#[cfg(test)]
pub(crate) use progress::Progress;
pub(crate) use window::{ClearanceWindow, ClearanceWindows};

/// 借道转弯及同路口普通流的验收或清空失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ClearanceError {
    /// 恢复或接管时，跟入车辆的实际净距不再满足借道合同。
    #[error(transparent)]
    VehicleDesign(#[from] crate::VehicleDesignError),
    /// 来源、目标制品或证明所依赖的输入不一致。
    #[error("受信编制来源、制品身份或配时依据失配")]
    Source,
    /// 当前发布的内核尚未启用借道行驶。
    #[error("借道路径仅用于隔离验收")]
    Unsupported,
    /// 有效策略不能覆盖全部可进入类别，或优先级和让行关系不成立。
    #[error("路口的有效策略不满足借道及受影响流的约束")]
    Policy,
    /// 受限边的拍内后轴速度上界高于转向证明中的限速。
    #[error(
        "借道路径 {path:?} 在 {edge:?} 的拍内速度上界 {bound_mm_s} mm/s 超过 {limit_mm_s} mm/s"
    )]
    Speed {
        /// 目标修订内的借道路径。
        path: laneflow_static_contract::ManeuverPathOrdinal,
        /// 前杠可能经过的受限边。
        edge: laneflow_static_contract::LaneEdgeOrdinal,
        /// 换算后的后轴速度上界。
        bound_mm_s: u64,
        /// 受信工具验证的速度。
        limit_mm_s: u32,
    },
    /// 指定门、相位和车型没有能覆盖全部合法状态的依据。
    #[error("门 {gate:?} 相位 {phase:?} 车型 {profile:?} 的配时或行驶前提未覆盖")]
    Missing {
        /// 目标修订内的门。
        gate: ManeuverGateOrdinal,
        /// 授权相位。
        phase: SignalPhaseOrdinal,
        /// 车型稳定标识。
        profile: VehicleProfileId,
    },
    /// 短出口长度区间与多车队列的终点余量证明均不成立。
    #[error(
        "门 {gate:?} 相位 {phase:?} 车型 {profile:?} 清空后余长 {available_mm} mm，不在短出口区间 [{minimum_mm}, {exclusive_mm}) mm 内，也无法保证队列的终点余量"
    )]
    Downstream {
        /// 目标修订内的门。
        gate: ManeuverGateOrdinal,
        /// 授权相位。
        phase: SignalPhaseOrdinal,
        /// 车型稳定标识。
        profile: VehicleProfileId,
        /// 按本车型清尾时的车头位置量到终点。
        available_mm: u64,
        /// 前车让开后仍能自由行驶的下界。
        minimum_mm: u64,
        /// 恰能放下两辆最短前车的长度，取等不予证明。
        exclusive_mm: u64,
    },
    /// 最低进度在实际车型、限速与步长下无法兑现。
    #[error(
        "门 {gate:?} 相位 {phase:?} 车型 {profile:?} 声明每拍至少 {required_mm} mm，起步校验仅得 {available_mm} mm（出口有前车 {occupied_exit}）"
    )]
    Progress {
        /// 目标修订内的门。
        gate: ManeuverGateOrdinal,
        /// 授权相位。
        phase: SignalPhaseOrdinal,
        /// 车型稳定标识。
        profile: VehicleProfileId,
        /// 声明的每拍最低进度。
        required_mm: u32,
        /// 车型限速或从静止起步对照所得的整毫米行程。
        available_mm: u64,
        /// 本次起步对照是否有一辆从出口起步的同型前车。
        occupied_exit: bool,
    },
    /// 按最晚越门和清空上界计算的余量为负。
    #[error("门 {gate:?} 相位 {phase:?} 车型 {profile:?} 欠缺 {shortfall_ms} 毫秒")]
    Budget {
        /// 目标修订内的门。
        gate: ManeuverGateOrdinal,
        /// 授权相位。
        phase: SignalPhaseOrdinal,
        /// 车型稳定标识。
        profile: VehicleProfileId,
        /// 欠缺毫秒数。
        shortfall_ms: u64,
    },
    /// 安装时，可授权的门和相位无法推导出唯一的清空窗口。
    #[error("门 {gate:?} 相位 {phase:?} 缺少可确定的清空窗口")]
    PhaseWindow {
        /// 需要窗口的门。
        gate: ManeuverGateOrdinal,
        /// 授权相位。
        phase: SignalPhaseOrdinal,
    },
    /// 无法唯一定位同一次授权，或预约和窗口失配。
    #[error("预约清空窗口缺失、失配或时刻越界")]
    Window,
    /// 到期限仍未清空，或无法保证在期限内清空。
    #[error("车辆 {0:?} 无法在预约清空期限内清空")]
    Deadline(VehicleHandle),
    /// 受检数据分配失败。
    #[error("预约清空记录分配失败")]
    Allocation,
}

// 步进保留小型、可复制的错误码。门、相位和车型等安装诊断不进入热路径。
impl From<ClearanceError> for crate::StepError {
    fn from(error: ClearanceError) -> Self {
        match error {
            ClearanceError::Allocation => Self::ConflictScratchAllocFailed,
            ClearanceError::Deadline(owner) => Self::ClearanceDeadline(owner),
            _ => Self::ClearanceWindow,
        }
    }
}

#[derive(Default)]
pub(crate) struct ReservationWindows(Vec<(VehicleHandle, ClearanceWindows)>);

impl ReservationWindows {
    pub(crate) fn reserve(&mut self, additional: usize) -> Result<(), ClearanceError> {
        #[cfg(test)]
        if additional > self.0.capacity() - self.0.len()
            && super::conflict::FAIL_WINDOW_GROWTH.replace(false)
        {
            return Err(ClearanceError::Allocation);
        }
        self.0
            .try_reserve(additional)
            .map_err(|_| ClearanceError::Allocation)
    }

    pub(crate) fn insert_reserved(&mut self, owner: VehicleHandle, windows: ClearanceWindows) {
        debug_assert!(self.0.len() < self.0.capacity());
        let at = self.position(owner).expect_err("已排除重复预约");
        self.0.insert(at, (owner, windows));
    }

    fn position(&self, owner: VehicleHandle) -> Result<usize, usize> {
        self.0
            .binary_search_by_key(&(owner.index(), owner.generation()), |(key, _)| {
                (key.index(), key.generation())
            })
    }

    pub(crate) fn remove(&mut self, owner: VehicleHandle) {
        if let Ok(index) = self.position(owner) {
            self.0.remove(index);
        }
    }

    /// 正常步进只扫稀疏表。出现违约才按在册顺序找首错，不依赖恢复时的槽位分配。
    pub(crate) fn check_deadlines(
        &self,
        live: &[VehicleHandle],
        now: u64,
        dt: u64,
        cleared: impl Fn(VehicleHandle) -> bool,
    ) -> Result<(), ClearanceError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let end = now.checked_add(dt).ok_or(ClearanceError::Window)?;
        let violation = |owner, windows: ClearanceWindows| {
            if end < windows.deadline() {
                return None;
            }
            windows.check_step(owner, end, cleared(owner)).err()
        };
        if self.0.iter().any(|&(h, w)| violation(h, w).is_some()) {
            let first = live.iter().find_map(|&h| violation(h, self.get(h)?));
            return Err(first.unwrap_or(ClearanceError::Window));
        }
        Ok(())
    }

    pub(crate) fn get(&self, owner: VehicleHandle) -> Option<ClearanceWindows> {
        self.position(owner).ok().map(|index| self.0[index].1)
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        (self.0.capacity() * size_of::<(VehicleHandle, ClearanceWindows)>()) as u64
    }
}

impl WorldBindingState {
    pub(crate) fn borrowed_paths(&self) -> impl Iterator<Item = ManeuverPathOrdinal> + '_ {
        self.turns.paths.iter().map(|(path, _)| *path)
    }

    pub(crate) fn has_borrowed_turns(&self) -> bool {
        !self.turns.paths.is_empty()
    }

    pub(crate) fn borrowed_steering(&self, path: ManeuverPathOrdinal) -> Option<BorrowedSteering> {
        self.turns.steering(path)
    }

    #[cfg(test)]
    pub(crate) fn set_test_borrowed_steering(
        &mut self,
        path: ManeuverPathOrdinal,
        steering: BorrowedSteering,
    ) {
        let paths = &mut self.turns.paths;
        match paths.binary_search_by_key(&path, |&(key, _)| key) {
            Ok(index) => paths[index].1 = steering,
            Err(index) => paths.insert(index, (path, steering)),
        }
    }

    /// 拍内只读已解析的门、信号和实际规则。普通圆灯红灯右转不产生黄灯预算。
    pub(crate) fn crossing_window(
        &self,
        committed: &CommittedWorldState,
        range: ConflictPassageRange,
        acquired_tick: u64,
        profile: VehicleProfileOrdinal,
    ) -> Result<Option<ClearanceWindows>, ClearanceError> {
        if self.turns.gates.is_empty() {
            return Ok(None);
        }
        let gate = gate_for(committed, range)?;
        if !self.turns.gates.contains(&gate) {
            return Ok(None);
        }
        let dt = self.config.fixed_delta_time_ms();
        let time = window::authorization_ms(acquired_tick, dt).ok_or(ClearanceError::Window)?;
        if let Some(original) = window::for_gate(&self.revision, gate, time)? {
            let record = ClearanceWindows {
                original,
                tightest: None,
            };
            if !record.validate(acquired_tick, dt) {
                return Err(ClearanceError::Window);
            }
            return Ok(Some(record));
        }
        let class = *self
            .profiles
            .classes()
            .get(profile.index())
            .ok_or(ClearanceError::Policy)?;
        let policy = self
            .policy_binding
            .policy(&self.revision)
            .ok_or(ClearanceError::Policy)?;
        let row = policy.gate(gate, class).ok_or(ClearanceError::Policy)?;
        if row.interpretation() == GateInterpretation::CnCircularRightTurn
            && row.prohibition() == GateProhibition::None
        {
            return Ok(None);
        }
        Err(ClearanceError::Window)
    }
}

fn gate_for(
    committed: &CommittedWorldState,
    range: ConflictPassageRange,
) -> Result<ManeuverGateOrdinal, ClearanceError> {
    super::tables::compiled_route_for_handle(&committed.routes, range.route())
        .and_then(|route| {
            route
                .hop_gate
                .get(range.admission_gate_hop() as usize)
                .copied()
                .flatten()
        })
        .ok_or(ClearanceError::Window)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WindowCheck {
    Inspect,
    Restore,
    Migrate,
}

/// 只查看本次门出现保护的通行段。先向下取整车头再减整数车长，
/// 得到向上取整的剩余毫米数，不能把不满一毫米的占用算作已清空。
fn remaining_clearance_mm(
    committed: &CommittedWorldState,
    range: ConflictPassageRange,
    car: crate::VehicleState,
) -> Result<u64, ClearanceError> {
    let route = super::tables::compiled_route_for_handle(&committed.routes, range.route())
        .ok_or(ClearanceError::Window)?;
    let start = range.first_conflict_occurrence_index() as usize;
    let end = start
        .checked_add(range.passage_count() as usize)
        .ok_or(ClearanceError::Window)?;
    let last = route
        .conflicts
        .get(start..end)
        .and_then(|passages| passages.iter().map(|p| p.clearance).max())
        .ok_or(ClearanceError::Window)?;
    let clearance = route
        .mileage_mm(last.route_edge_index, last.progress_mm)
        .ok_or(ClearanceError::Window)?;
    let front = route
        .mileage_mm(car.route_edge_index, car.progress_mm)
        .ok_or(ClearanceError::Window)?;
    let distance = i128::from(clearance) - i128::from(front) + i128::from(car.length_mm);
    u64::try_from(distance)
        .ok()
        .filter(|&mm| mm > 0)
        .ok_or(ClearanceError::Window)
}

impl WorldState {
    pub(crate) fn clearance_windows(&self, owner: VehicleHandle) -> Option<ClearanceWindows> {
        self.committed.conflict.windows.get(owner)
    }

    pub(crate) fn restore_clearance_windows(
        &mut self,
        owner: VehicleHandle,
        windows: Option<ClearanceWindows>,
    ) -> Result<(), ClearanceError> {
        if windows.is_none() && self.binding.turns.gates.is_empty() {
            return Ok(());
        }
        let reservation = self
            .conflict_read()
            .reservation(owner)
            .ok_or(ClearanceError::Window)?;
        let acquired = reservation.acquired_tick();
        if self.clearance_windows(owner).is_some()
            || acquired > self.committed.tick_index
            || self.project_clearance(owner, reservation.passage_range(), acquired, windows)?
                != windows
        {
            return Err(ClearanceError::Window);
        }
        if let Some(record) = windows {
            if self.committed.time_ms >= record.deadline() {
                return Err(ClearanceError::Deadline(owner));
            }
            let table = &mut self.committed.conflict.windows;
            table.reserve(1)?;
            table.insert_reserved(owner, record);
        }
        Ok(())
    }

    /// 源侧投影和候选重放都从传入的源记录开始，不从候选历史倒推。
    pub(crate) fn project_clearance(
        &self,
        owner: VehicleHandle,
        range: ConflictPassageRange,
        acquired_tick: u64,
        previous: Option<ClearanceWindows>,
    ) -> Result<Option<ClearanceWindows>, ClearanceError> {
        if previous.is_none() && self.binding.turns.gates.is_empty() {
            return Ok(None);
        }
        let profile = self
            .vehicle_state(owner)
            .ok_or(ClearanceError::Window)?
            .profile;
        let current =
            self.binding
                .crossing_window(&self.committed, range, acquired_tick, profile)?;
        match (previous, current) {
            (None, None) => Ok(None),
            (Some(old), Some(new))
                if old.validate(acquired_tick, self.binding.config.fixed_delta_time_ms()) =>
            {
                old.project(new.original).map(Some)
            }
            _ => Err(ClearanceError::Window),
        }
    }

    pub(crate) fn check_clearance_windows(&self) -> Result<(), ClearanceError> {
        self.check_borrowed_gaps()?;
        self.check_records(
            &self.binding.turns,
            &self.binding.revision,
            WindowCheck::Inspect,
        )
    }

    pub(crate) fn check_migrated_windows(&self) -> Result<(), ClearanceError> {
        self.check_borrowed_gaps()?;
        self.check_records(
            &self.binding.turns,
            &self.binding.revision,
            WindowCheck::Migrate,
        )
    }

    pub(crate) fn check_windows_with(
        &self,
        turns: &TurnBinding,
        revision: &SharedNetworkRevision,
    ) -> Result<(), ClearanceError> {
        self.check_borrowed_gaps()?;
        self.check_records(turns, revision, WindowCheck::Restore)
    }

    fn check_records(
        &self,
        turns: &TurnBinding,
        revision: &SharedNetworkRevision,
        check: WindowCheck,
    ) -> Result<(), ClearanceError> {
        if turns.gates.is_empty() && self.committed.conflict.windows.0.is_empty() {
            return Ok(());
        }
        let mut matched = 0;
        let dt = self.binding.config.fixed_delta_time_ms();
        for reservation in self.conflict_read().committed_reservations() {
            let owner = reservation.owner();
            let acquired = reservation.acquired_tick();
            let range = reservation.passage_range();
            let car = self.vehicle_state(owner).ok_or(ClearanceError::Window)?;
            let profile = car.profile;
            let saved = self.clearance_windows(owner);
            let expected =
                self.binding
                    .crossing_window(&self.committed, range, acquired, profile)?;
            match (saved, expected) {
                (None, None) => continue,
                (Some(record), Some(current))
                    if acquired <= self.committed.tick_index && record.validate(acquired, dt) =>
                {
                    record.check_current(current.original)?;
                    let gate = gate_for(&self.committed, range)?;
                    let time =
                        window::authorization_ms(acquired, dt).ok_or(ClearanceError::Window)?;
                    if window::for_gate(revision, gate, time)? != Some(current.original)
                        || self.committed.time_ms >= record.deadline()
                    {
                        return Err(ClearanceError::Deadline(owner));
                    }
                    if check != WindowCheck::Inspect {
                        // 仍持有预约，清空最早只能在下一拍末提交。恰到期限允许释放。
                        let next_end = self
                            .committed
                            .time_ms
                            .checked_add(dt)
                            .ok_or(ClearanceError::Deadline(owner))?;
                        if next_end > record.deadline() {
                            return Err(ClearanceError::Deadline(owner));
                        }
                        // 只有按原授权越门，或回到原修订时独立重证了同一承诺，才能沿用原起点。
                        let latest_crossing_ms =
                            time.checked_add(dt).ok_or(ClearanceError::Window)?;
                        let progress = if check == WindowCheck::Restore && record == current {
                            admission::ClearanceProgress::Original { latest_crossing_ms }
                        } else {
                            admission::ClearanceProgress::Rebound {
                                remaining_mm: remaining_clearance_mm(&self.committed, range, car)?,
                                original_crossing_ms: (record == current)
                                    .then_some(latest_crossing_ms),
                            }
                        };
                        let latest = turns.latest_clearance(
                            owner,
                            gate,
                            current.original.phase,
                            profile,
                            self,
                            progress,
                        )?;
                        if latest < next_end || latest > record.deadline() {
                            return Err(ClearanceError::Deadline(owner));
                        }
                    }
                    matched += 1;
                }
                _ => return Err(ClearanceError::Window),
            }
        }
        if matched != self.committed.conflict.windows.0.len() {
            return Err(ClearanceError::Window);
        }
        Ok(())
    }
}

impl ClearanceWindows {
    pub(crate) fn check_step(
        self,
        owner: VehicleHandle,
        end: u64,
        cleared: bool,
    ) -> Result<(), ClearanceError> {
        if end > self.deadline() || (!cleared && end == self.deadline()) {
            Err(ClearanceError::Deadline(owner))
        } else {
            Ok(())
        }
    }
}
