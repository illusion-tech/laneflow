//! 按相位解释的读回闭合与相位保护表派生；与编译器 MIR 检查逐项对应。
use super::*;
use laneflow_static_contract::{SignalAspect, SignalGroupOrdinal, SignalPhaseOrdinal};

/// 按相位解释的门规则在控制器相位位置上的保护标志。
///
/// `ranges` 与门规则行一一对应，非按相位解释的规则为空区间；`flags` 由共享路网保留。
pub(super) struct PhaseTables {
    pub(super) flags: Vec<bool>,
    pub(super) ranges: Vec<RangeU32>,
}

fn aspect(
    traffic: &SharedTrafficNetwork,
    phase: SignalPhaseOrdinal,
    group: SignalGroupOrdinal,
) -> Result<Option<SignalAspect>, BuildError> {
    Ok(traffic
        .relations()
        .signal_phase(phase)
        .ok_or(INVALID)?
        .states()
        .find(|(g, _)| *g == group)
        .map(|(_, aspect)| aspect))
}

/// 检查两组相位的归属、灯色、相交、完整覆盖与黄灯前驱，并追加该规则的保护标志。
///
/// 绿灯相位取所在集合；黄灯沿周期向前跳过连续黄灯，沿用最近绿灯；红灯记为不受保护。
/// `marks` 为调用方复用的暂存，长度不小于控制器相位数。
pub(super) fn append(
    traffic: &SharedTrafficNetwork,
    group: SignalGroupOrdinal,
    row: Row<'_>,
    policy: u32,
    marks: &mut [u8],
    flags: &mut Vec<bool>,
    budget: &mut Budget<'_>,
) -> Result<(), BuildError> {
    let controller = traffic
        .relations()
        .signal_group(group)
        .ok_or(INVALID)?
        .controller();
    let phases = traffic
        .relations()
        .signal_controller(controller)
        .ok_or(INVALID)?
        .phases();
    let marks = marks.get_mut(..phases.len()).ok_or(INVALID)?;
    marks.fill(0);
    for (tag, mark) in [(8, 1_u8), (9, 2_u8)] {
        for raw in ordinals(checked_ordinal_vector(row, tag, S)?) {
            budget.charge_work(phases.len() as u64)?;
            let phase = SignalPhaseOrdinal::from_raw(raw);
            let position = phases
                .iter()
                .position(|p| *p == phase)
                .ok_or_else(|| fail(policy, V::PhaseCoverage))?;
            if aspect(traffic, phase, group)? != Some(SignalAspect::Green) || marks[position] != 0 {
                return Err(fail(policy, V::PhaseCoverage));
            }
            marks[position] = mark;
        }
    }
    let length = phases.len();
    let mut aspects = budget.allocate(length as u64, true)?;
    for (position, phase) in phases.iter().enumerate() {
        budget.charge_work(1)?;
        let value = aspect(traffic, *phase, group)?;
        if (value == Some(SignalAspect::Green)) != (marks[position] != 0) {
            return Err(fail(policy, V::PhaseCoverage));
        }
        aspects.push(value);
    }
    for position in 0..length {
        budget.charge_work(1)?;
        let protected = match aspects[position] {
            Some(SignalAspect::Green) => marks[position] == 1,
            Some(SignalAspect::Yellow) => {
                // 两组非空保证周期内有绿灯，回溯必然终止。
                let mut back = position;
                loop {
                    budget.charge_work(1)?;
                    back = (back + length - 1) % length;
                    match aspects[back] {
                        Some(SignalAspect::Yellow) => continue,
                        Some(SignalAspect::Green) => break marks[back] == 1,
                        _ => return Err(fail(policy, V::YellowPredecessor)),
                    }
                }
            }
            _ => false,
        };
        flags.push(protected);
    }
    Ok(())
}
