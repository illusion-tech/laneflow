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

/// 组在相位中的灯态；按访问的状态条目逐项计入工作预算。
fn aspect(
    traffic: &SharedTrafficNetwork,
    phase: SignalPhaseOrdinal,
    group: SignalGroupOrdinal,
    budget: &mut Budget<'_>,
) -> Result<Option<SignalAspect>, BuildError> {
    for (state_group, aspect) in traffic
        .relations()
        .signal_phase(phase)
        .ok_or(INVALID)?
        .states()
    {
        budget.charge_work(1)?;
        if state_group == group {
            return Ok(Some(aspect));
        }
    }
    Ok(None)
}

/// 检查两组相位的归属、灯色、相交、完整覆盖与黄灯前驱，并追加该规则的保护标志。
///
/// 每个相位的灯态只查找一次。绿灯相位取所在集合；黄灯沿周期向前跳过连续黄灯，沿用
/// 最近绿灯；红灯记为不受保护。黄灯等级由沿周期的两遍顺序扫描导出，工作量与相位数
/// 成线性。`marks` 为调用方复用的暂存，长度不小于控制器相位数。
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
    let length = phases.len();
    let marks = marks.get_mut(..length).ok_or(INVALID)?;
    marks.fill(0);
    let mut aspects = budget.allocate(length as u64, true)?;
    for phase in phases.iter() {
        aspects.push(aspect(traffic, *phase, group, budget)?);
    }
    for (tag, mark) in [(8, 1_u8), (9, 2_u8)] {
        for raw in ordinals(checked_ordinal_vector(row, tag, S)?) {
            budget.charge_work(length as u64)?;
            let phase = SignalPhaseOrdinal::from_raw(raw);
            let position = phases
                .iter()
                .position(|p| *p == phase)
                .ok_or_else(|| fail(policy, V::PhaseCoverage))?;
            if aspects[position] != Some(SignalAspect::Green) || marks[position] != 0 {
                return Err(fail(policy, V::PhaseCoverage));
            }
            marks[position] = mark;
        }
    }
    for position in 0..length {
        budget.charge_work(1)?;
        if (aspects[position] == Some(SignalAspect::Green)) != (marks[position] != 0) {
            return Err(fail(policy, V::PhaseCoverage));
        }
    }
    // 第一遍确定进入周期时最近的非黄灯相位，第二遍按位置顺序写出标志。两组非空
    // 保证周期内有绿灯，第二遍中每个黄灯的前驱都已被扫描。
    let mut last_green = None;
    for step in 0..length * 2 {
        budget.charge_work(1)?;
        let position = step % length;
        let protected = match aspects[position] {
            Some(SignalAspect::Green) => {
                last_green = Some(marks[position] == 1);
                last_green
            }
            Some(SignalAspect::Yellow) => last_green,
            _ => {
                last_green = None;
                Some(false)
            }
        };
        if step >= length {
            flags.push(protected.ok_or_else(|| fail(policy, V::YellowPredecessor))?);
        }
    }
    Ok(())
}
