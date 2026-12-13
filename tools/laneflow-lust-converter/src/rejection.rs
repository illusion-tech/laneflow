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
    /// 编译或读回校验拒绝，阶段见报错文字。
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
            Self::Validation => "LF-LUST-VALIDATION",
            Self::Unclassified => "LF-LUST-UNCLASSIFIED",
        }
    }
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
            (RejectionCode::LaneNotEmittable, &["a".to_owned()][..])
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
            stage: "compile",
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
            RejectionCode::Validation,
            RejectionCode::Unclassified,
        ];
        let names: std::collections::BTreeSet<_> =
            codes.iter().map(|code| code.stable_name()).collect();
        assert_eq!(names.len(), codes.len());
        assert!(names.iter().all(|name| name.starts_with("LF-LUST-")));
    }
}
