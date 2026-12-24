//! 与渲染文本解耦的结构化编译诊断。
//!
//! 规范判断依赖 [`DiagnosticCode`]、严重程度、有类型载荷和来源位置，而不是
//! [`Display`](core::fmt::Display) 生成的中文句子。诊断按完整结构值排序；收集器即使
//! 达到保留上限也继续检查安全候选，并最终保留全局规范顺序最小的前缀，避免遍历顺序
//! 改变对外可见结果。任一错误阶段只返回 [`DiagnosticBundle`]，不携带部分阶段输出。

use core::fmt;

#[cfg(test)]
use crate::CompileLimitDimension;
use crate::SourceLocation;
#[cfg(test)]
use std::sync::Arc;

mod code;
mod constructors;
mod display;
mod payload;
mod source;
mod violation;

pub use self::code::DiagnosticCode;
pub(crate) use self::constructors::{
    AccessRegulationSource, AccessRuleConflictKey, ParkingAnchorProgress,
};
pub(crate) use self::display::ScalarViolationDisplay;
pub use self::payload::DiagnosticPayload;
pub use self::source::{SourcePosition, SourceSpan};
pub use self::violation::{
    AccessCapability, AccessPlane, AccessRegulationField, ConflictZoneRegionViolation,
    DiagnosticSeverity, DivergingBranchFailure, JunctionEdgeSetViolation, ParkingAnchorRole,
    ParkingGeometryField, ParkingGeometryViolation, RoadEditingInputViolation,
    RoadEditingNumericViolation, RoadEditingSourceViolation, SourceHeaderField,
    SourceTextViolation, SpatialAxis, SpatialGeometryViolation, WaitingZoneGateRole,
};

/// 一条不可变结构化诊断。
///
/// 排序同时考虑规范模块顺序、来源位置、代码、严重程度、载荷、稳定键和关联位置。
/// `primary_location` 指向主要失败位置，`related_locations` 用于重复声明、跨模块引用等需要同时
/// 展示上下文的情况。
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Diagnostic {
    canonical_module_order: u32,
    primary_span: Option<SourceLocation>,
    code: DiagnosticCode,
    severity: DiagnosticSeverity,
    payload: DiagnosticPayload,
    stable_key: Option<Box<str>>,
    related_spans: Box<[SourceLocation]>,
}

/// 将可选的可转换来源位置归一为 `Option<SourceLocation>` 的包内辅助转换。
pub(crate) trait IntoSourceLocationOption {
    fn into_source_location_option(self) -> Option<SourceLocation>;
}

impl<T: Into<SourceLocation>> IntoSourceLocationOption for Option<T> {
    fn into_source_location_option(self) -> Option<SourceLocation> {
        self.map(Into::into)
    }
}

impl Diagnostic {
    fn error_with_context(
        code: DiagnosticCode,
        payload: DiagnosticPayload,
        primary_span: impl IntoSourceLocationOption,
        related_spans: Box<[SourceLocation]>,
        stable_key: Option<Box<str>>,
    ) -> Self {
        Self::error_with_location_context(
            code,
            payload,
            primary_span.into_source_location_option(),
            related_spans,
            stable_key,
        )
    }

    fn error_with_location_context(
        code: DiagnosticCode,
        payload: DiagnosticPayload,
        primary_location: Option<SourceLocation>,
        related_locations: Box<[SourceLocation]>,
        stable_key: Option<Box<str>>,
    ) -> Self {
        Self {
            canonical_module_order: 0,
            primary_span: primary_location,
            code,
            severity: DiagnosticSeverity::Error,
            payload,
            stable_key,
            related_spans: related_locations,
        }
    }

    /// 返回跨语言渲染稳定的诊断代码。
    #[must_use]
    pub const fn code(&self) -> DiagnosticCode {
        self.code
    }

    /// 返回该诊断对阶段提交的影响级别。
    #[must_use]
    pub const fn severity(&self) -> DiagnosticSeverity {
        self.severity
    }

    /// 返回机器可消费的有类型载荷。
    #[must_use]
    pub const fn payload(&self) -> &DiagnosticPayload {
        &self.payload
    }

    /// 返回主要闭合来源位置；资源或头级错误可能没有具体位置。
    #[must_use]
    pub const fn primary_location(&self) -> Option<&SourceLocation> {
        self.primary_span.as_ref()
    }

    /// 若主要位置来自文本，返回其真实文本范围。
    #[must_use]
    pub const fn primary_span(&self) -> Option<&SourceSpan> {
        match self.primary_span.as_ref() {
            Some(SourceLocation::Text(span)) => Some(span),
            Some(SourceLocation::RoadEditing(_)) | None => None,
        }
    }

    /// 返回与主要错误相关的其他闭合来源位置。
    #[must_use]
    pub fn related_locations(&self) -> &[SourceLocation] {
        &self.related_spans
    }

    /// 遍历关联位置中的文本范围；道路编辑位置不会被伪装成文本行列。
    pub fn related_spans(&self) -> impl Iterator<Item = &SourceSpan> {
        self.related_spans
            .iter()
            .filter_map(SourceLocation::text_span)
    }

    /// 返回用于规范排序和快速定位的稳定键（若该诊断与键相关）。
    #[must_use]
    pub fn stable_key(&self) -> Option<&str> {
        self.stable_key.as_deref()
    }
}

/// 一次失败原子返回的规范有序诊断集合。
///
/// `diagnostics` 始终按规范顺序排列。当安全候选数超过配置档上限时只保留该顺序最小
/// 的前缀，并令 [`DiagnosticBundle::diagnostics_truncated`] 返回 `true`；这不表示编译
/// 可以继续，也不表示未保留候选未被检查。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticBundle {
    diagnostics: Box<[Diagnostic]>,
    diagnostics_truncated: bool,
}

/// 资源账本错误在编译管线内按单条诊断返回；无主要位置，由调用方按需补入。
impl From<crate::ledger::LedgerError> for DiagnosticBundle {
    fn from(error: crate::ledger::LedgerError) -> Self {
        Self::single(Diagnostic::from_ledger_error(
            error,
            None::<SourceLocation>,
            None,
        ))
    }
}

impl DiagnosticBundle {
    /// 构造只含一条诊断且未截断的集合。
    pub(crate) fn single(diagnostic: Diagnostic) -> Self {
        Self {
            diagnostics: Box::new([diagnostic]),
            diagnostics_truncated: false,
        }
    }

    /// 为缺少主要位置的诊断补入给定的主要来源位置。
    pub(crate) fn with_fallback_primary_location(mut self, location: SourceLocation) -> Self {
        for diagnostic in &mut self.diagnostics {
            if diagnostic.primary_span.is_none() {
                diagnostic.primary_span = Some(location.clone());
            }
        }
        self
    }
    /// 返回按规范顺序保留的诊断切片。
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// 指示至少还有一个已发现诊断未被保留。
    #[must_use]
    pub const fn diagnostics_truncated(&self) -> bool {
        self.diagnostics_truncated
    }

    /// 判断保留的诊断中是否包含阻止阶段提交的错误。
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
    }
}

impl fmt::Display for DiagnosticBundle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.diagnostics.first() {
            Some(first) if self.diagnostics.len() == 1 && !self.diagnostics_truncated => {
                first.fmt(formatter)
            }
            Some(first) => write!(
                formatter,
                "{}（共保留 {} 项诊断{}）",
                first,
                self.diagnostics.len(),
                if self.diagnostics_truncated {
                    "，其余已按规范顺序截断"
                } else {
                    ""
                }
            ),
            None => formatter.write_str("诊断集合为空"),
        }
    }
}

impl std::error::Error for DiagnosticBundle {}

/// 有界保留、但不提前终止候选检查的诊断收集器。
pub(crate) struct DiagnosticCollector {
    retained: Vec<Diagnostic>,
    limit: usize,
    diagnostics_truncated: bool,
}

impl DiagnosticCollector {
    /// 建立最多保留 limit 条诊断的空收集器。
    pub(crate) fn new(limit: u64) -> Self {
        let limit = usize::try_from(limit).unwrap_or(0);
        Self {
            retained: Vec::with_capacity(limit),
            limit,
            diagnostics_truncated: false,
        }
    }

    /// 纳入一条候选诊断；超过保留上限时替换当前规范顺序最大项并标记截断。
    pub(crate) fn push(&mut self, diagnostic: Diagnostic) {
        if self.retained.len() < self.limit {
            self.retained.push(diagnostic);
            return;
        }

        self.diagnostics_truncated = true;
        // 不能在容量满时简单丢弃后续项：候选发现顺序不是规范顺序。用新候选替换当前
        // 最大项，才能在扫描结束后得到全体候选的规范最小前缀。
        if let Some((max_index, current_max)) = self
            .retained
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| left.cmp(right))
            && diagnostic < *current_max
        {
            self.retained[max_index] = diagnostic;
        }
    }

    /// 判断收集器是否既没有保留诊断也未发生截断。
    pub(crate) fn is_empty(&self) -> bool {
        self.retained.is_empty() && !self.diagnostics_truncated
    }

    /// 按规范顺序排序保留的诊断并生成最终 `DiagnosticBundle`。
    pub(crate) fn finish(mut self) -> DiagnosticBundle {
        self.retained.sort_unstable();
        DiagnosticBundle {
            diagnostics: self.retained.into_boxed_slice(),
            diagnostics_truncated: self.diagnostics_truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_collector_retains_global_canonical_prefix() {
        let mut collector = DiagnosticCollector::new(16);
        let dimensions = [
            CompileLimitDimension::RetainedCapacityBytes,
            CompileLimitDimension::CompilerControlledLiveBytes,
            CompileLimitDimension::DiagnosticCount,
            CompileLimitDimension::TotalStringBytes,
            CompileLimitDimension::SingleStringBytes,
            CompileLimitDimension::StringItemCount,
            CompileLimitDimension::SymbolCount,
            CompileLimitDimension::GeometryPointCount,
            CompileLimitDimension::WaitingZoneCount,
            CompileLimitDimension::ManeuverGateCount,
            CompileLimitDimension::IdentityFieldOccurrenceCount,
            CompileLimitDimension::RelationOccurrenceCount,
            CompileLimitDimension::ReferenceCount,
            CompileLimitDimension::LirRecordCount,
            CompileLimitDimension::MirRecordCount,
            CompileLimitDimension::HirRecordCount,
            CompileLimitDimension::TypedAstRecordCount,
            CompileLimitDimension::DeclarationCount,
        ];

        for dimension in dimensions {
            collector.push(Diagnostic::compile_limit_exceeded(dimension, 1, 2));
        }

        let bundle = collector.finish();
        assert!(bundle.diagnostics_truncated());
        assert_eq!(bundle.diagnostics().len(), 16);
        assert!(
            bundle
                .diagnostics()
                .windows(2)
                .all(|pair| pair[0] < pair[1])
        );
        assert!(bundle.diagnostics().iter().all(|diagnostic| {
            !matches!(
                diagnostic.payload(),
                DiagnosticPayload::CompileLimitExceeded {
                    dimension: CompileLimitDimension::RetainedCapacityBytes
                        | CompileLimitDimension::CompilerControlledLiveBytes,
                    ..
                }
            )
        }));
    }

    #[test]
    fn chinese_rendering_keeps_code_and_typed_values() {
        let diagnostic =
            Diagnostic::compile_limit_exceeded(CompileLimitDimension::ModuleCount, 522, 523);
        assert_eq!(diagnostic.code().as_str(), "LF-COMP-RESOURCE-LIMIT");
        assert_eq!(
            diagnostic.to_string(),
            "LF-COMP-RESOURCE-LIMIT: 编译资源维度 max_module_count 超过上限：允许 522，实际 523"
        );
    }

    #[test]
    fn source_span_value_uses_one_based_u32_positions() {
        let span = SourceSpan {
            source_document_key: Arc::from("generator.main"),
            start: SourcePosition { line: 7, column: 3 },
            end: SourcePosition {
                line: 7,
                column: 11,
            },
        };

        assert_eq!(span.source_document_key(), "generator.main");
        assert_eq!(span.start().line(), 7);
        assert_eq!(span.start().column(), 3);
        assert_eq!(span.end().line(), 7);
        assert_eq!(span.end().column(), 11);
    }

    #[test]
    fn unverified_wire_document_key_is_escaped_when_rendered() {
        let diagnostic = Diagnostic::invalid_road_editing_source(
            RoadEditingSourceViolation::SourceDocumentKeyMismatch,
            None,
            "roads/expected",
            Some("roads/actual\n\u{1b}[31m"),
        );

        let rendered = diagnostic.to_string();
        assert!(!rendered.contains('\n'));
        assert!(!rendered.contains('\u{1b}'));
        assert!(rendered.contains(r#"wire 文档键 "roads/actual\n\u{1b}[31m""#));
    }
}
