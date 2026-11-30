use super::super::Diagnostic;
use super::super::code::DiagnosticCode;
use super::super::payload::DiagnosticPayload;
use super::super::violation::{AccessCapability, AccessPlane, AccessRegulationField};
use crate::SourceLocation;
use laneflow_static_contract::EntityKind;

/// 一条准入规则所声明法规来源的规则键、法域与版本。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AccessRegulationSource<'a> {
    /// 声明该法规来源的准入规则稳定键。
    pub(crate) rule_key: &'a str,
    /// 法规来源的法域。
    pub(crate) jurisdiction: &'a str,
    /// 法规来源的版本。
    pub(crate) version: &'a str,
}

/// 准入规则裁决的完整冲突键：准入平面、目标实体与参与者类别。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AccessRuleConflictKey<'a> {
    /// 规则所在的准入平面。
    pub(crate) plane: AccessPlane,
    /// 目标实体类别。
    pub(crate) target_kind: EntityKind,
    /// 目标实体稳定键。
    pub(crate) target_key: &'a str,
    /// 参与者类别稳定键。
    pub(crate) participant_class_key: &'a str,
}

impl Diagnostic {
    /// 构造信号控制器没有任何信号组成员的诊断。
    pub(crate) fn empty_signal_controller_groups(
        controller_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptySignalControllerGroups,
            DiagnosticPayload::EmptySignalControllerGroups {
                signal_controller_key: controller_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(controller_key.into()),
        )
    }

    /// 构造信号控制器没有任何程序相位的诊断。
    pub(crate) fn empty_signal_controller_phases(
        controller_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptySignalControllerPhases,
            DiagnosticPayload::EmptySignalControllerPhases {
                signal_controller_key: controller_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(controller_key.into()),
        )
    }

    /// 构造信号控制器重复列出同一信号组的诊断。
    pub(crate) fn duplicate_signal_controller_group(
        controller_key: &str,
        group_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateSignalControllerGroup,
            DiagnosticPayload::DuplicateSignalControllerGroup {
                signal_controller_key: controller_key.into(),
                signal_group_key: group_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(controller_key.into()),
        )
    }

    /// 构造同一信号组被多个控制器拥有的诊断。
    pub(crate) fn signal_group_multiple_controllers(
        group_key: &str,
        first_controller_key: &str,
        duplicate_controller_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::SignalGroupMultipleControllers,
            DiagnosticPayload::SignalGroupMultipleControllers {
                signal_group_key: group_key.into(),
                first_controller_key: first_controller_key.into(),
                duplicate_controller_key: duplicate_controller_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(group_key.into()),
        )
    }

    /// 构造信号组没有控制器所有者的诊断。
    pub(crate) fn unowned_signal_group(
        group_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnownedSignalGroup,
            DiagnosticPayload::UnownedSignalGroup {
                signal_group_key: group_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(group_key.into()),
        )
    }

    /// 构造信号组没有被任何机动门使用的诊断。
    pub(crate) fn unused_signal_group(
        group_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnusedSignalGroup,
            DiagnosticPayload::UnusedSignalGroup {
                signal_group_key: group_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(group_key.into()),
        )
    }

    /// 构造同一控制器内重复声明相位键的诊断。
    pub(crate) fn duplicate_signal_phase_key(
        controller_key: &str,
        phase_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateSignalPhaseKey,
            DiagnosticPayload::DuplicateSignalPhaseKey {
                signal_controller_key: controller_key.into(),
                signal_phase_key: phase_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(controller_key.into()),
        )
    }

    /// 构造信号相位持续时间不在可移植正整数范围内的诊断。
    pub(crate) fn invalid_signal_phase_duration(
        controller_key: &str,
        phase_key: &str,
        duration_ms: u64,
        max_inclusive: u64,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidSignalPhaseDuration,
            DiagnosticPayload::InvalidSignalPhaseDuration {
                signal_controller_key: controller_key.into(),
                signal_phase_key: phase_key.into(),
                duration_ms,
                max_inclusive,
            },
            Some(primary_span),
            Box::default(),
            Some(controller_key.into()),
        )
    }

    /// 构造相位重复定义同一信号组状态的诊断。
    pub(crate) fn duplicate_signal_phase_group(
        controller_key: &str,
        phase_key: &str,
        group_key: &str,
        primary_span: impl Into<SourceLocation>,
        first_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateSignalPhaseGroup,
            DiagnosticPayload::DuplicateSignalPhaseGroup {
                signal_controller_key: controller_key.into(),
                signal_phase_key: phase_key.into(),
                signal_group_key: group_key.into(),
            },
            Some(primary_span),
            Box::new([first_span.into()]),
            Some(controller_key.into()),
        )
    }

    /// 构造相位状态引用不属于所属控制器的信号组的诊断。
    pub(crate) fn unknown_signal_phase_group(
        controller_key: &str,
        phase_key: &str,
        group_key: &str,
        primary_span: impl Into<SourceLocation>,
        controller_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnknownSignalPhaseGroup,
            DiagnosticPayload::UnknownSignalPhaseGroup {
                signal_controller_key: controller_key.into(),
                signal_phase_key: phase_key.into(),
                signal_group_key: group_key.into(),
            },
            Some(primary_span),
            Box::new([controller_span.into()]),
            Some(controller_key.into()),
        )
    }

    /// 构造相位缺少所属控制器信号组状态的诊断。
    pub(crate) fn missing_signal_phase_group(
        controller_key: &str,
        phase_key: &str,
        group_key: &str,
        primary_span: impl Into<SourceLocation>,
        group_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::MissingSignalPhaseGroup,
            DiagnosticPayload::MissingSignalPhaseGroup {
                signal_controller_key: controller_key.into(),
                signal_phase_key: phase_key.into(),
                signal_group_key: group_key.into(),
            },
            Some(primary_span),
            Box::new([group_span.into()]),
            Some(controller_key.into()),
        )
    }

    /// 构造控制器相位周期累计值超过可移植范围的诊断。
    pub(crate) fn signal_cycle_duration_overflow(
        controller_key: &str,
        max_inclusive: u64,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::SignalCycleDurationOverflow,
            DiagnosticPayload::SignalCycleDurationOverflow {
                signal_controller_key: controller_key.into(),
                max_inclusive,
            },
            Some(primary_span),
            Box::default(),
            Some(controller_key.into()),
        )
    }

    /// 构造控制器时间偏移不在可移植且小于周期的规范范围内的诊断。
    pub(crate) fn invalid_signal_controller_offset(
        controller_key: &str,
        offset_ms: u64,
        cycle_duration_ms: u64,
        max_inclusive: u64,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidSignalControllerOffset,
            DiagnosticPayload::InvalidSignalControllerOffset {
                signal_controller_key: controller_key.into(),
                offset_ms,
                cycle_duration_ms,
                max_inclusive,
            },
            Some(primary_span),
            Box::default(),
            Some(controller_key.into()),
        )
    }

    /// 构造参与者类别单继承链形成循环的诊断。
    pub(crate) fn participant_class_inheritance_cycle(
        participant_class_key: &str,
        primary_span: impl Into<SourceLocation>,
        related_spans: Box<[impl Into<SourceLocation>]>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::ParticipantClassInheritanceCycle,
            DiagnosticPayload::ParticipantClassInheritanceCycle {
                participant_class_key: participant_class_key.into(),
            },
            Some(primary_span),
            related_spans
                .into_vec()
                .into_iter()
                .map(Into::into)
                .collect(),
            Some(participant_class_key.into()),
        )
    }

    /// 构造准入规则没有声明任何参与者类别的诊断。
    pub(crate) fn empty_access_rule_participant_classes(
        access_rule_key: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::EmptyAccessRuleParticipantClasses,
            DiagnosticPayload::EmptyAccessRuleParticipantClasses {
                access_rule_key: access_rule_key.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(access_rule_key.into()),
        )
    }

    /// 构造准入规则请求首版尚未实现能力的诊断。
    pub(crate) fn access_capability_unavailable(
        access_rule_key: &str,
        capability: AccessCapability,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::AccessCapabilityUnavailable,
            DiagnosticPayload::AccessCapabilityUnavailable {
                access_rule_key: access_rule_key.into(),
                capability,
            },
            Some(primary_span),
            Box::default(),
            Some(access_rule_key.into()),
        )
    }

    /// 构造准入规则法规来源字段违反长度约束的诊断。
    pub(crate) fn invalid_access_regulation_string(
        access_rule_key: &str,
        field: AccessRegulationField,
        character_count: u32,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidAccessRegulationString,
            DiagnosticPayload::InvalidAccessRegulationString {
                access_rule_key: access_rule_key.into(),
                field,
                character_count,
            },
            Some(primary_span),
            Box::default(),
            Some(access_rule_key.into()),
        )
    }

    /// 构造同一编译单元中法规来源法域或版本不一致的诊断。
    pub(crate) fn access_regulation_mismatch(
        first: AccessRegulationSource<'_>,
        second: AccessRegulationSource<'_>,
        primary_span: impl Into<SourceLocation>,
        related_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::AccessRegulationMismatch,
            DiagnosticPayload::AccessRegulationMismatch {
                first_rule_key: first.rule_key.into(),
                first_jurisdiction: first.jurisdiction.into(),
                first_version: first.version.into(),
                second_rule_key: second.rule_key.into(),
                second_jurisdiction: second.jurisdiction.into(),
                second_version: second.version.into(),
            },
            Some(primary_span),
            vec![related_span.into()].into_boxed_slice(),
            Some(second.rule_key.into()),
        )
    }

    /// 构造规范裁决后仍存在效果相反且完全并列的准入规则的诊断。
    pub(crate) fn access_rule_ambiguity(
        conflict: AccessRuleConflictKey<'_>,
        first_rule_key: &str,
        second_rule_key: &str,
        primary_span: impl Into<SourceLocation>,
        related_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::AccessRuleAmbiguity,
            DiagnosticPayload::AccessRuleAmbiguity {
                plane: conflict.plane,
                target_kind: conflict.target_kind,
                target_key: conflict.target_key.into(),
                participant_class_key: conflict.participant_class_key.into(),
                first_rule_key: first_rule_key.into(),
                second_rule_key: second_rule_key.into(),
            },
            Some(primary_span),
            vec![related_span.into()].into_boxed_slice(),
            Some(second_rule_key.into()),
        )
    }
}
