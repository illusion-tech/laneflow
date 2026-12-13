//! 转换拒绝的稳定类别。
//!
//! 报错文字供人阅读，可以调整；类别代码供统计和测试使用，登记后保持稳定。

use serde::Serialize;

/// 转换器拒绝一个来源组、一条车道或一条机动的原因类别。
///
/// 没有登记类别的报错归入 [`RejectionCode::Unclassified`]，它的数量应随分类工作减少。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(into = "&'static str")]
#[non_exhaustive]
pub enum RejectionCode {
    /// 来源许可绿没有可执行的相位准入。
    SourcePermissiveGreen,
    /// 来源请求行缺失、无法绑定，或它的对手不在本次转换内。
    SourceRequestUnbound,
    /// 来源请求矩阵的冲突关系不对称。
    SourceRequestAsymmetric,
    /// 来源路口的控制类型不受支持。
    SourceControlUnsupported,
    /// 来源让行不是单向的成对冲突。
    SourceYieldNotUnilateral,
    /// 来源让行与同一路口的来源信号没有分开。
    SourceYieldAtSignal,
    /// 来源让行义务没有门位与间隙方案。
    SourceYieldWithoutPlan,
    /// 内部续行的进入、来车与占用证据不能用现有的门表达。
    SourceContinuation,
    /// 有机动没有取得满足几何资格的连接。
    ConnectionMissing,
    /// 车道发不出规范几何。
    LaneNotEmittable,
    /// 发射失败后的恢复搜索没有取得合格的几何。
    RecoveryExhausted,
    /// 来源中路幅分离的一对，在发布几何中出现接触。
    InteractionCreatedContact,
    /// 既有接触的范围超出来源范围。
    InteractionNewOverlap,
    /// 交会的类型、数量或先后与来源不一致。
    InteractionChangedMeetings,
    /// 整条边被接触覆盖的情况与来源不一致。
    InteractionChangedCoverage,
    /// 中心线相交的一对没有经过核对的让行通道。
    InteractionUnprovenCrossing,
    /// 一对的空间关系未能证明。
    InteractionUnproven,
    /// 核对一对的空间关系时用完了额度。
    InteractionBudget,
    /// 参加核对的几何无效。
    InteractionInvalidGeometry,
    /// 发布的换道窗口相对来源站位有增减。
    LaneChangeWindowChanged,
    /// 读回核对的前提不成立，例如来源与发布的接点对不上。
    InteractionPrecondition,
    /// 门前的车道放不下车辆。
    GateStorage,
    /// 让行冲突通道未通过校验。
    ConflictPassage,
    /// 道路编制来源未通过编译器的校验，诊断代码见报错文字。
    RoadEditingSource,
    /// 编译器拒绝了交给它的路网，诊断代码见报错文字。
    CompilerRejected,
    /// 来源文件的结构或取值不符合转换器的约定。
    SourceDocument,
    /// 来源数值不能按精确十进制处理。
    SourceNumber,
    /// 来源路网的连接、内部车道或路口归属不符合转换器的约定。
    SourceTopology,
    /// 来源信号方案与受控连接不符合转换器的约定。
    SourceSignal,
    /// 来源的车辆、车型或路线不符合转换器的约定。
    SourceDemand,
    /// 接点位置保不住来源的到达站位或窗口站位。
    AttachmentUnavailable,
    /// 局部试编选择的路口或机动不成立。
    TrialSelection,
    /// 形状恢复用完了搜索额度。
    RecoveryBudget,
    /// 发布的连接没有通过路面与扫掠核验。
    ConnectorCertification,
    /// 转换器自身的一致性检查没有通过，或调用方式不成立。
    ConverterInvariant,
    /// 其余校验阶段的拒绝，阶段见报错文字。
    Validation,
    /// 尚未登记类别。
    Unclassified,
}

impl RejectionCode {
    /// 进入报告和测试断言的稳定名称。
    #[must_use]
    pub const fn stable_name(self) -> &'static str {
        match self {
            Self::SourcePermissiveGreen => "LF-LUST-SOURCE-PERMISSIVE-GREEN",
            Self::SourceRequestUnbound => "LF-LUST-SOURCE-REQUEST-UNBOUND",
            Self::SourceRequestAsymmetric => "LF-LUST-SOURCE-REQUEST-ASYMMETRIC",
            Self::SourceControlUnsupported => "LF-LUST-SOURCE-CONTROL-UNSUPPORTED",
            Self::SourceYieldNotUnilateral => "LF-LUST-SOURCE-YIELD-NOT-UNILATERAL",
            Self::SourceYieldAtSignal => "LF-LUST-SOURCE-YIELD-AT-SIGNAL",
            Self::SourceYieldWithoutPlan => "LF-LUST-SOURCE-YIELD-WITHOUT-PLAN",
            Self::SourceContinuation => "LF-LUST-SOURCE-CONTINUATION",
            Self::ConnectionMissing => "LF-LUST-CONNECTION-MISSING",
            Self::LaneNotEmittable => "LF-LUST-LANE-NOT-EMITTABLE",
            Self::RecoveryExhausted => "LF-LUST-RECOVERY-EXHAUSTED",
            Self::InteractionCreatedContact => "LF-LUST-INTERACTION-CREATED-CONTACT",
            Self::InteractionNewOverlap => "LF-LUST-INTERACTION-NEW-OVERLAP",
            Self::InteractionChangedMeetings => "LF-LUST-INTERACTION-CHANGED-MEETINGS",
            Self::InteractionChangedCoverage => "LF-LUST-INTERACTION-CHANGED-COVERAGE",
            Self::InteractionUnprovenCrossing => "LF-LUST-INTERACTION-UNPROVEN-CROSSING",
            Self::InteractionUnproven => "LF-LUST-INTERACTION-UNPROVEN",
            Self::InteractionBudget => "LF-LUST-INTERACTION-BUDGET",
            Self::InteractionInvalidGeometry => "LF-LUST-INTERACTION-INVALID-GEOMETRY",
            Self::LaneChangeWindowChanged => "LF-LUST-LANE-CHANGE-WINDOW-CHANGED",
            Self::InteractionPrecondition => "LF-LUST-INTERACTION-PRECONDITION",
            Self::GateStorage => "LF-LUST-GATE-STORAGE",
            Self::ConflictPassage => "LF-LUST-CONFLICT-PASSAGE",
            Self::RoadEditingSource => "LF-LUST-ROAD-EDITING-SOURCE",
            Self::CompilerRejected => "LF-LUST-COMPILER-REJECTED",
            Self::SourceDocument => "LF-LUST-SOURCE-DOCUMENT",
            Self::SourceNumber => "LF-LUST-SOURCE-NUMBER",
            Self::SourceTopology => "LF-LUST-SOURCE-TOPOLOGY",
            Self::SourceSignal => "LF-LUST-SOURCE-SIGNAL",
            Self::SourceDemand => "LF-LUST-SOURCE-DEMAND",
            Self::AttachmentUnavailable => "LF-LUST-ATTACHMENT-UNAVAILABLE",
            Self::TrialSelection => "LF-LUST-TRIAL-SELECTION",
            Self::RecoveryBudget => "LF-LUST-RECOVERY-BUDGET",
            Self::ConnectorCertification => "LF-LUST-CONNECTOR-CERTIFICATION",
            Self::ConverterInvariant => "LF-LUST-CONVERTER-INVARIANT",
            Self::Validation => "LF-LUST-VALIDATION",
            Self::Unclassified => "LF-LUST-UNCLASSIFIED",
        }
    }

    /// 校验阶段的拒绝按阶段归类。没有单列的阶段归入 [`RejectionCode::Validation`]。
    pub(crate) fn of_validation_stage(stage: &str) -> Self {
        match stage {
            stage::COMPILE => Self::CompilerRejected,
            stage::ROAD_EDITING_SOURCE => Self::RoadEditingSource,
            stage::CONFLICT_PASSAGE => Self::ConflictPassage,
            stage::INTERACTION_READBACK => Self::InteractionPrecondition,
            _ => Self::Validation,
        }
    }
}

/// 有单列类别的校验阶段。报错处和归类表共用这些名称，改名不会让归类悄悄失效。
pub(crate) mod stage {
    pub(crate) const COMPILE: &str = "compile";
    pub(crate) const ROAD_EDITING_SOURCE: &str = "road-editing source";
    pub(crate) const CONFLICT_PASSAGE: &str = "junction conflict passage";
    pub(crate) const INTERACTION_READBACK: &str = "junction interaction readback";
}

impl From<RejectionCode> for &'static str {
    fn from(code: RejectionCode) -> Self {
        code.stable_name()
    }
}

#[cfg(test)]
mod tests {
    use super::RejectionCode;
    use crate::Error;

    #[test]
    fn a_classified_error_reads_the_same_and_keeps_its_code_through_added_context() {
        let plain = Error::SumoModel("lane edge \"a\": span 1/2 is not emittable".to_owned());
        let text = plain.to_string();
        let classified = plain.rejected(RejectionCode::LaneNotEmittable, ["a"]);
        assert_eq!(classified.to_string(), text);
        assert_eq!(
            classified.rejection(),
            (RejectionCode::LaneNotEmittable, vec!["a".to_owned()])
        );

        let wrapped = classified.in_model_context(|inner| format!("group 3: {inner}"));
        assert_eq!(
            wrapped.to_string(),
            format!("invalid SUMO network model: group 3: {text}")
        );
        assert_eq!(wrapped.rejection().0, RejectionCode::LaneNotEmittable);
    }

    #[test]
    fn errors_without_a_registered_category_are_reported_as_such() {
        let unclassified = Error::SumoModel("something else".to_owned());
        assert_eq!(unclassified.rejection().0, RejectionCode::Unclassified);
        let validation = Error::Validation {
            stage: "publish",
            message: "x".to_owned(),
        };
        assert_eq!(validation.rejection().0, RejectionCode::Validation);
        let context = unclassified.in_model_context(|inner| format!("outer: {inner}"));
        assert_eq!(
            context.to_string(),
            "invalid SUMO network model: outer: invalid SUMO network model: something else"
        );
        assert_eq!(context.rejection().0, RejectionCode::Unclassified);
    }

    #[test]
    fn validation_stages_with_their_own_category_keep_their_text() {
        for (stage, code) in [
            (super::stage::COMPILE, RejectionCode::CompilerRejected),
            (
                super::stage::ROAD_EDITING_SOURCE,
                RejectionCode::RoadEditingSource,
            ),
            (
                super::stage::CONFLICT_PASSAGE,
                RejectionCode::ConflictPassage,
            ),
            (
                super::stage::INTERACTION_READBACK,
                RejectionCode::InteractionPrecondition,
            ),
        ] {
            let error = Error::Validation {
                stage,
                message: "x".to_owned(),
            };
            assert_eq!(error.rejection(), (code, Vec::new()), "{stage}");
            assert_eq!(error.to_string(), format!("{stage} validation failed: x"));
            assert!(matches!(error, Error::Validation { .. }));
        }
    }

    #[test]
    fn stable_names_are_unique() {
        let codes = [
            RejectionCode::SourcePermissiveGreen,
            RejectionCode::SourceRequestUnbound,
            RejectionCode::SourceRequestAsymmetric,
            RejectionCode::SourceControlUnsupported,
            RejectionCode::SourceYieldNotUnilateral,
            RejectionCode::SourceYieldAtSignal,
            RejectionCode::SourceYieldWithoutPlan,
            RejectionCode::SourceContinuation,
            RejectionCode::ConnectionMissing,
            RejectionCode::LaneNotEmittable,
            RejectionCode::RecoveryExhausted,
            RejectionCode::InteractionCreatedContact,
            RejectionCode::InteractionNewOverlap,
            RejectionCode::InteractionChangedMeetings,
            RejectionCode::InteractionChangedCoverage,
            RejectionCode::InteractionUnprovenCrossing,
            RejectionCode::InteractionUnproven,
            RejectionCode::InteractionBudget,
            RejectionCode::InteractionInvalidGeometry,
            RejectionCode::LaneChangeWindowChanged,
            RejectionCode::InteractionPrecondition,
            RejectionCode::GateStorage,
            RejectionCode::ConflictPassage,
            RejectionCode::RoadEditingSource,
            RejectionCode::CompilerRejected,
            RejectionCode::SourceDocument,
            RejectionCode::SourceNumber,
            RejectionCode::SourceTopology,
            RejectionCode::SourceSignal,
            RejectionCode::SourceDemand,
            RejectionCode::AttachmentUnavailable,
            RejectionCode::TrialSelection,
            RejectionCode::RecoveryBudget,
            RejectionCode::ConnectorCertification,
            RejectionCode::ConverterInvariant,
            RejectionCode::Validation,
            RejectionCode::Unclassified,
        ];
        let names: std::collections::BTreeSet<_> =
            codes.iter().map(|code| code.stable_name()).collect();
        assert_eq!(names.len(), codes.len());
        assert!(names.iter().all(|name| name.starts_with("LF-LUST-")));
    }
}
