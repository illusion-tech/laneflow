//! 全部声明的合法性与实际 Access 准入行的静态解析。
use super::*;
use super::{
    access::AccessIndex, passages::PassageIndex, protected::ProtectedIndex, work::WorkBudget,
};
use crate::ledger::{BoundedVec, Plan};
use crate::{
    GateInterpretation as I, GateProhibition as P, ManeuverDirection, PolicyViolation as V,
};

/// 以单独准入的授予创建一份策略校验暂存，可容纳 `count` 个元素。
///
/// 每份暂存是一次只含该存储的编译遍：准入时与账本中已存续的编译单元、MIR 及先前的
/// 策略暂存共同核对 `L + R + P ≤ B`，结束后存储继续存续到释放。行数不借用来源限额。
pub(super) fn scratch<T>(
    ledger: &crate::ledger::Ledger,
    count: usize,
) -> Result<BoundedVec<T>, DiagnosticBundle> {
    let pass = ledger.admit_pass(POLICY_VALIDATION_PASS, Plan::ZERO.array::<T>(count))?;
    let values = pass.vec(count)?;
    pass.finish(values.granted_bytes())?;
    Ok(values)
}

/// 同 [`scratch`]，长度为 `count`，每项为 `value`。
pub(super) fn scratch_filled<T: Clone>(
    ledger: &crate::ledger::Ledger,
    count: usize,
    value: T,
) -> Result<BoundedVec<T>, DiagnosticBundle> {
    let mut values = scratch(ledger, count)?;
    values.resize(count, value)?;
    Ok(values)
}

/// 同 [`scratch`]，按迭代器声明的长度授予并逐项写入。
pub(super) fn scratch_collect<T>(
    ledger: &crate::ledger::Ledger,
    items: impl ExactSizeIterator<Item = T>,
) -> Result<BoundedVec<T>, DiagnosticBundle> {
    let mut values = scratch(ledger, items.len())?;
    values.try_extend(items)?;
    Ok(values)
}

const POLICY_VALIDATION_PASS: crate::ledger::PassLabel = crate::ledger::PassLabel::new(
    crate::ledger::LedgerStage::CompilePipeline,
    "mir-policy-validation",
);

/// 测试入口：以当前配置档新建账本，并按编译单元与 MIR 的存续计入初始存续。
#[cfg(test)]
pub(crate) fn validate(unit: &CompilationUnit, mir: &mut MirUnit) -> Result<u64, DiagnosticBundle> {
    let ledger = crate::ledger::Ledger::new(unit.limits.operation_budget());
    let _inputs = ledger.adopt(
        unit.controlled_live_bytes
            .saturating_add(mir.controlled_live_bytes),
    );
    validate_in(unit, mir, &ledger)
}
/// 若 `class` 属于 `ancestor` 的继承子树则返回 `ancestor` 的深度，否则返回 `None`。
pub(super) fn class_depth(
    mir: &MirUnit,
    ancestor: MirParticipantClassKey,
    class: MirParticipantClassKey,
) -> Option<u32> {
    let ancestor = &mir.participant_classes[ancestor.index()];
    let class = &mir.participant_classes[class.index()];
    (ancestor.subtree_enter <= class.subtree_enter && class.subtree_enter < ancestor.subtree_exit)
        .then_some(ancestor.depth)
}
fn specificity(
    mir: &MirUnit,
    selectors: &Option<Box<[MirParticipantClassKey]>>,
    class: MirParticipantClassKey,
    work: &mut WorkBudget,
) -> Result<Option<u64>, DiagnosticBundle> {
    work.charge(1 + selectors.as_ref().map_or(0, |v| v.len()) as u64)?;
    Ok(selectors.as_ref().map_or(Some(0), |v| {
        v.iter()
            .filter_map(|&a| class_depth(mir, a, class))
            .max()
            .map(|d| u64::from(d) + 1)
    }))
}
#[derive(Clone, Copy)]
enum RuleMember<'a> {
    Stream(&'a str),
    Gate(&'a str),
}
impl<'a> RuleMember<'a> {
    fn key(self) -> &'a str {
        match self {
            Self::Stream(key) | Self::Gate(key) => key,
        }
    }
}

fn fail(
    unit: &CompilationUnit,
    p: &MirPolicy,
    member: Option<RuleMember<'_>>,
    violation: V,
) -> DiagnosticBundle {
    let TypedAstDeclaration::RightOfWayPolicySet(source) =
        &unit.modules[p.origin.module as usize].declarations[p.origin.declaration as usize]
    else {
        unreachable!("bound origin");
    };
    let location = member
        .and_then(|member| match member {
            RuleMember::Stream(key) => source
                .stream_rules
                .iter()
                .find(|r| r.key.as_ref() == key)
                .map(|r| &r.source.primary),
            RuleMember::Gate(key) => source
                .gate_rules
                .iter()
                .find(|r| r.key.as_ref() == key)
                .map(|r| &r.source.primary),
        })
        .unwrap_or(&source.header.span);
    crate::policy::error(
        &p.value.key,
        member.map(RuleMember::key),
        violation,
        location,
    )
}

#[derive(Clone, Copy)]
struct GateCell {
    gate: MirManeuverGateKey,
    class: MirParticipantClassKey,
    rule: u32,
}
#[derive(Clone, Copy)]
struct StreamCell {
    stream: MirParticipantStreamKey,
    class: MirParticipantClassKey,
    rule: u32,
}
#[derive(Clone, Copy)]
struct RuleIndex {
    owner: u32,
    rule: u32,
}
/// 冲突区覆盖记录：某冲突通行段的准入机动门及其所在冲突区。
#[derive(Clone, Copy)]
pub(super) struct Coverage {
    pub(super) gate: MirManeuverGateKey,
    pub(super) zone: MirConflictZoneKey,
}
fn owner_rules(entries: &[RuleIndex], owner: u32) -> &[RuleIndex] {
    &entries[entries.partition_point(|v| v.owner < owner)
        ..entries.partition_point(|v| v.owner <= owner)]
}
/// 静态校验全部路权策略集（法规一致性、信号绑定、让行拓扑、让行优先级与保护冲突），并更新峰值受控内存。
pub(crate) fn validate_in(
    unit: &CompilationUnit,
    mir: &mut MirUnit,
    ledger: &crate::ledger::Ledger,
) -> Result<u64, DiagnosticBundle> {
    if mir.policies.is_empty() {
        return Ok(0);
    }
    let mut work = WorkBudget::new(unit.limits.operation_budget());
    let passages = PassageIndex::build(ledger, mir)?;
    let mut lamps = scratch_filled(ledger, mir.maneuver_gates.len(), 0_u8)?;
    // 逐规则以印记标出已覆盖的相位，避免为每条按相位规则单独分配。
    let mut phase_marks = scratch_filled(ledger, mir.signal_phases.len(), u32::MAX)?;
    let mut phased_rules = 0_u32;
    // HIR 已拒绝不同的 Access jurisdiction/version；只取唯一规范身份。
    let regulation = mir
        .access_rules
        .iter()
        .find_map(|rule| rule.regulation.as_ref());
    for p in &mir.policies {
        work.charge(1)?;
        if let Some(reg) = regulation
            && (reg.jurisdiction != p.value.regulation.jurisdiction
                || reg.version != p.value.regulation.version)
        {
            return Err(fail(unit, p, None, V::RegulationMismatch));
        }
        for r in &p.value.gates {
            work.charge(1)?;
            let gate = &mir.maneuver_gates[r.gate.index()];
            let unbound = matches!(gate.signal_control, MirSignalControl::None);
            if (r.interpretation == I::Uncontrolled) != unbound
                || (unbound && r.prohibition == P::OnRed)
            {
                return Err(fail(
                    unit,
                    p,
                    Some(RuleMember::Gate(&r.key)),
                    V::SignalBinding,
                ));
            }
            let lamp = match r.interpretation {
                I::CnCircularRightTurn => 1,
                I::DirectionalRightProtected | I::DirectionalRightPermissive => 2,
                _ => 0,
            };
            if lamp != 0 {
                let path = &mir.maneuver_paths[gate.maneuver_path.index()];
                if mir.movements[path.movement.index()].turn_direction
                    != Some(ManeuverDirection::Right)
                {
                    return Err(fail(
                        unit,
                        p,
                        Some(RuleMember::Gate(&r.key)),
                        V::RightTurnRequired,
                    ));
                }
                if lamps[r.gate.index()] != 0 && lamps[r.gate.index()] != lamp {
                    return Err(fail(
                        unit,
                        p,
                        Some(RuleMember::Gate(&r.key)),
                        V::LampTypeConflict,
                    ));
                }
                lamps[r.gate.index()] = lamp;
            }
            if r.interpretation == I::PhasedGroup {
                let MirSignalControl::Group { signal_group, .. } = gate.signal_control else {
                    unreachable!("PhasedGroup binding validated");
                };
                if let Some(violation) = phased_violation(
                    mir,
                    signal_group,
                    r,
                    &mut phase_marks,
                    phased_rules,
                    &mut work,
                )? {
                    return Err(fail(unit, p, Some(RuleMember::Gate(&r.key)), violation));
                }
                phased_rules += 1;
            }
        }
        for r in &p.value.streams {
            work.charge(1)?;
            for &target in &r.yield_to {
                work.charge(1)?;
                if target == r.stream {
                    return Err(fail(
                        unit,
                        p,
                        Some(RuleMember::Stream(&r.key)),
                        V::SelfYield,
                    ));
                }
                if !passages.shares_zone(r.stream, target, &mut work)? {
                    return Err(fail(
                        unit,
                        p,
                        Some(RuleMember::Stream(&r.key)),
                        V::DisjointYield,
                    ));
                }
            }
        }
    }
    drop((lamps, phase_marks));
    let access = AccessIndex::build(ledger, mir, &mut work)?;
    // 只收集实际配置使用的类别；线性标记后按 ordinal 顺序输出，避免重复解析同类配置。
    let classes = {
        let flags_count = mir.participant_classes.len() as u64;
        work.charge(flags_count.saturating_mul(2) + mir.vehicle_profiles.len() as u64)?;
        let mut used = scratch_filled(ledger, mir.participant_classes.len(), false)?;
        let mut count = 0;
        for profile in &mir.vehicle_profiles {
            let flag = &mut used[profile.participant_class.index()];
            if !*flag {
                *flag = true;
                count += 1;
            }
        }
        let mut classes = scratch(ledger, count)?;
        for (index, used) in used.iter().enumerate() {
            if *used {
                classes.push(MirParticipantClassKey::from_raw(index as u32))?;
            }
        }
        classes
    };
    // 只计实际可进入行；不预分配 policy × gate/stream × class 上界。
    let mut gate_count = 0_u64;
    let mut stream_count = 0_u64;
    let mut protected = ProtectedIndex::build(ledger, mir)?;
    for gate in &mir.maneuver_gates {
        for &class in &classes {
            if access.path_allows(mir, gate.maneuver_path, class, &mut work)? {
                gate_count = gate_count.saturating_add(1);
            }
        }
    }
    for stream in &mir.participant_streams {
        for &class in &classes {
            if access.path_allows(mir, stream.maneuver_path, class, &mut work)? {
                stream_count = stream_count.saturating_add(1);
            }
        }
    }
    let mut coverage = scratch(ledger, mir.conflict_passages.len())?;
    for stream in &mir.participant_streams {
        for passage in &mir.conflict_passages[stream.passages.as_usize_range()] {
            coverage.push(Coverage {
                gate: passage.admission_gate,
                zone: passage.conflict_zone,
            })?;
        }
    }
    coverage.sort_unstable_by_key(|v| (v.zone, v.gate));
    coverage.dedup_by_key(|v| (v.zone, v.gate));
    let mut protected_gates =
        scratch_filled(ledger, mir.maneuver_gates.len(), GateProtection::None)?;
    let mut minimum_stream_priority =
        scratch_filled(ledger, mir.participant_streams.len(), None::<i32>)?;
    // 每份规范工作量计数已消费 u32 有限工作量预算，行数因此可表示为 `usize`。
    let mut gates = scratch(ledger, gate_count as usize)?;
    let mut streams = scratch(ledger, stream_count as usize)?;
    for (g, gate) in mir.maneuver_gates.iter().enumerate() {
        for &class in &classes {
            if access.path_allows(mir, gate.maneuver_path, class, &mut work)? {
                gates.push(GateCell {
                    gate: MirManeuverGateKey::from_raw(g as u32),
                    class,
                    rule: 0,
                })?;
            }
        }
    }
    for (s, stream) in mir.participant_streams.iter().enumerate() {
        for &class in &classes {
            if access.path_allows(mir, stream.maneuver_path, class, &mut work)? {
                streams.push(StreamCell {
                    stream: MirParticipantStreamKey::from_raw(s as u32),
                    class,
                    rule: 0,
                })?;
            }
        }
    }
    for (policy_index, p) in mir.policies.iter().enumerate() {
        // 无实际准入行时仍需清空逐门/流工作表；这部分也不能绕过工作上限。
        work.charge(1 + mir.maneuver_gates.len() as u64 + mir.participant_streams.len() as u64)?;
        let mut gate_rules = scratch_collect(
            ledger,
            p.value.gates.iter().enumerate().map(|(i, r)| RuleIndex {
                owner: r.gate.raw(),
                rule: i as u32,
            }),
        )?;
        gate_rules.sort_unstable_by_key(|r| (r.owner, r.rule));
        let mut stream_rules = scratch_collect(
            ledger,
            p.value.streams.iter().enumerate().map(|(i, r)| RuleIndex {
                owner: r.stream.raw(),
                rule: i as u32,
            }),
        )?;
        stream_rules.sort_unstable_by_key(|r| (r.owner, r.rule));
        for cell in &mut gates {
            let class = cell.class;
            cell.rule = select(unit, p, owner_rules(&gate_rules, cell.gate.raw()), |i| {
                Ok(specificity(mir, &p.value.gates[i].classes, class, &mut work)?.map(|d| (d, 0)))
            })?;
        }
        for cell in &mut streams {
            let class = cell.class;
            cell.rule = select(
                unit,
                p,
                owner_rules(&stream_rules, cell.stream.raw()),
                |i| {
                    Ok(
                        specificity(mir, &p.value.streams[i].classes, class, &mut work)?
                            .map(|d| (d, p.value.streams[i].priority)),
                    )
                },
            )?;
        }
        minimum_stream_priority.fill(None);
        for cell in &streams {
            let priority = p.value.streams[cell.rule as usize].priority;
            let slot = &mut minimum_stream_priority[cell.stream.index()];
            *slot = Some(slot.map_or(priority, |old| old.min(priority)));
        }
        let targets = super::targets::build(ledger, mir, p, &passages, &mut work)?;
        for cell in &streams {
            let rule = &p.value.streams[cell.rule as usize];
            let start = targets.ranges.partition_point(|r| r.rule < cell.rule);
            let end = targets.ranges.partition_point(|r| r.rule <= cell.rule);
            for range in &targets.ranges[start..end] {
                work.charge(1 + range.targets.as_usize_range().len() as u64)?;
                for target in &targets.cells[range.targets.as_usize_range()] {
                    debug_assert_eq!(
                        mir.conflict_passages[range.subject_passage as usize].conflict_zone,
                        mir.conflict_passages[target.passage as usize].conflict_zone
                    );
                    if minimum_stream_priority[target.stream.index()]
                        .is_some_and(|priority| priority <= rule.priority)
                    {
                        return Err(fail(
                            unit,
                            p,
                            Some(RuleMember::Stream(&rule.key)),
                            V::YieldPriority,
                        ));
                    }
                }
            }
        }
        protected_gates.fill(GateProtection::None);
        let mut phased_count = 0_usize;
        for cell in &gates {
            let r = &p.value.gates[cell.rule as usize];
            if r.prohibition == P::Always {
                continue;
            }
            let slot = &mut protected_gates[cell.gate.index()];
            match r.interpretation {
                I::ProtectedGroup | I::DirectionalRightProtected => {
                    *slot = GateProtection::All;
                }
                I::PhasedGroup if *slot != GateProtection::All => {
                    *slot = GateProtection::Phased;
                    phased_count += r.protected_phases.as_ref().map_or(0, |v| v.len());
                }
                _ => {}
            }
        }
        // 同一门的不同类别可选中不同划分；任一类别受保护的相位都计为该门受保护。
        work.charge(phased_count as u64)?;
        let mut phased = scratch(ledger, phased_count)?;
        for cell in &gates {
            let r = &p.value.gates[cell.rule as usize];
            if r.prohibition != P::Always
                && r.interpretation == I::PhasedGroup
                && protected_gates[cell.gate.index()] == GateProtection::Phased
            {
                for phase in r.protected_phases.iter().flatten() {
                    phased.push((cell.gate.raw(), phase.raw()))?;
                }
            }
        }
        phased.sort_unstable();
        phased.dedup();
        if !protected.coherent(
            mir,
            policy_index as u32,
            &coverage,
            &protected_gates,
            &phased,
            &mut work,
        )? {
            return Err(fail(unit, p, None, V::ProtectedConflict));
        }
    }
    Ok(work.used())
}

/// 门在一份策略中的保护范围：全部绿灯相位、只在部分相位，或不受保护。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GateProtection {
    None,
    All,
    Phased,
}

/// 检查 `PhasedGroup` 的两组相位：归属、灯色、相交、完整覆盖与黄灯前驱。
///
/// `marks` 以 `stamp` 标出本规则已出现的相位；返回首个违规。
fn phased_violation(
    mir: &MirUnit,
    group: MirSignalGroupKey,
    rule: &crate::policy::model::GateRule<
        MirManeuverGateKey,
        MirParticipantClassKey,
        MirSignalPhaseKey,
    >,
    marks: &mut [u32],
    stamp: u32,
    work: &mut WorkBudget,
) -> Result<Option<V>, DiagnosticBundle> {
    let controller = mir.signal_groups[group.index()].controller;
    let phases = mir.signal_controllers[controller.index()]
        .phases
        .as_usize_range();
    // 灯态查找按访问的状态条目逐项计费。
    let aspect = |phase: usize, work: &mut WorkBudget| {
        for state in &mir.signal_phase_states[mir.signal_phases[phase].states.as_usize_range()] {
            work.charge(1)?;
            if state.signal_group == group {
                return Ok::<_, DiagnosticBundle>(Some(state.aspect));
            }
        }
        Ok(None)
    };
    let length = phases.len();
    work.charge((length as u64).saturating_mul(3) + rule.phase_count() as u64)?;
    for phase in rule
        .protected_phases
        .iter()
        .chain(rule.permissive_phases.iter())
        .flatten()
    {
        let index = phase.index();
        if !phases.contains(&index)
            || aspect(index, work)? != Some(SignalAspect::Green)
            || marks[index] == stamp
        {
            return Ok(Some(V::PhaseCoverage));
        }
        marks[index] = stamp;
    }
    for index in phases.clone() {
        let green = aspect(index, work)? == Some(SignalAspect::Green);
        if green != (marks[index] == stamp) {
            return Ok(Some(V::PhaseCoverage));
        }
    }
    // 黄灯沿周期向前跳过连续黄灯，须先遇到绿灯。沿周期扫描两遍：第一遍确定进入周期
    // 时最近的非黄灯相位，第二遍逐个检查黄灯，工作量与相位数成线性；两组非空保证
    // 周期内有绿灯。
    let mut after_green = false;
    for step in 0..length * 2 {
        match aspect(phases.start + step % length, work)? {
            Some(SignalAspect::Green) => after_green = true,
            Some(SignalAspect::Yellow) => {
                if step >= length && !after_green {
                    return Ok(Some(V::YellowPredecessor));
                }
            }
            _ => after_green = false,
        }
    }
    Ok(None)
}

fn select(
    unit: &CompilationUnit,
    p: &MirPolicy,
    entries: &[RuleIndex],
    mut rank: impl FnMut(usize) -> Result<Option<(u64, i32)>, DiagnosticBundle>,
) -> Result<u32, DiagnosticBundle> {
    let mut best = None;
    let mut ambiguous = false;
    for entry in entries {
        if let Some(candidate) = rank(entry.rule as usize)? {
            match best {
                None => {
                    best = Some((candidate, entry.rule));
                    ambiguous = false;
                }
                Some((current, _)) if candidate > current => {
                    best = Some((candidate, entry.rule));
                    ambiguous = false;
                }
                Some((current, _)) if candidate == current => ambiguous = true,
                _ => {}
            }
        }
    }
    if ambiguous {
        return Err(fail(unit, p, None, V::AmbiguousRule));
    }
    best.map(|(_, rule)| rule)
        .ok_or_else(|| fail(unit, p, None, V::MissingRule))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_checks_its_own_scratch_before_allocating_and_can_retry() {
        let (mut unit, mut mir) = super::super::fixture();
        let limits = unit.limits.clone();
        // 暂存计入存续总量：只给出输入存续，规范化暂存一字节也放不下。
        let input_live = u32::try_from(unit.controlled_live_bytes + mir.controlled_live_bytes)
            .expect("fixture live bytes fit u32");
        unit.limits = limits.clone().with_test_admission_limit(
            CompileLimitDimension::CompilerControlledLiveBytes,
            input_live,
        );
        let errors = validate(&unit, &mut mir).unwrap_err();
        assert!(errors.diagnostics().iter().any(|d| matches!(
            d.payload(),
            crate::DiagnosticPayload::CompileLimitExceeded {
                dimension: CompileLimitDimension::CompilerControlledLiveBytes,
                ..
            }
        )));
        unit.limits = limits;
        validate(&unit, &mut mir).unwrap();
    }
}
