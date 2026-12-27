use super::super::code::DiagnosticCode;
use super::super::payload::DiagnosticPayload;
use super::super::violation::{
    DiagnosticSeverity, RoadEditingInputViolation, RoadEditingSourceViolation, SourceHeaderField,
    SourceTextViolation,
};
use super::super::{Diagnostic, IntoSourceLocationOption};
use crate::identity::CanonicalIdentityViolation;
use crate::{CompileLimitDimension, SourceLocation};
use laneflow_static_contract::{EntityKind, StableId128};
use std::sync::Arc;

impl Diagnostic {
    /// 构造路权策略未通过输入、绑定或静态语义闭合的诊断。
    pub(crate) fn invalid_policy(
        key: &str,
        member: Option<&str>,
        violation: crate::PolicyViolation,
        source: SourceLocation,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidPolicy,
            DiagnosticPayload::InvalidPolicy {
                policy_key: key.into(),
                member_key: member.map(Into::into),
                violation,
            },
            Some(source),
            Box::default(),
            Some(key.into()),
        )
    }
    /// 构造第一方道路编辑编制模型字段值或闭合构造非法的诊断；来源 buffer 尚未建立，不带来源位置。
    pub(crate) fn invalid_road_editing_input(
        field: &str,
        violation: RoadEditingInputViolation,
    ) -> Self {
        Self {
            canonical_module_order: 0,
            primary_span: None,
            code: DiagnosticCode::InvalidRoadEditingInput,
            severity: DiagnosticSeverity::Error,
            payload: DiagnosticPayload::InvalidRoadEditingInput {
                field: field.into(),
                violation,
            },
            stable_key: None,
            related_spans: Box::default(),
        }
    }
    pub(crate) fn invalid_design_vehicle(key: &str, field: &str, span: SourceLocation) -> Self {
        let mut diagnostic = Self::invalid_named_road_editing_input(
            key,
            field,
            RoadEditingInputViolation::InvalidCombination,
        );
        diagnostic.primary_span = Some(span);
        diagnostic
    }

    pub(crate) fn invalid_named_road_editing_input(
        key: &str,
        field: &str,
        violation: RoadEditingInputViolation,
    ) -> Self {
        let mut diagnostic = Self::invalid_road_editing_input(field, violation);
        diagnostic.stable_key = Some(key.into());
        diagnostic
    }

    /// 构造 size-prefixed 道路编辑来源的 framing、wire、版本或外部身份绑定非法的诊断，不带来源位置。
    #[allow(
        dead_code,
        reason = "called by the staged road-editing reader before public admission lands"
    )]
    pub(crate) fn invalid_road_editing_source(
        violation: RoadEditingSourceViolation,
        field: Option<&str>,
        expected_source_document_key: &str,
        actual_source_document_key: Option<&str>,
    ) -> Self {
        Self::invalid_road_editing_source_at(
            violation,
            field,
            expected_source_document_key,
            actual_source_document_key,
            None,
        )
    }

    /// 构造 size-prefixed 道路编辑来源非法的诊断，可附带主要来源位置。
    pub(crate) fn invalid_road_editing_source_at(
        violation: RoadEditingSourceViolation,
        field: Option<&str>,
        expected_source_document_key: &str,
        actual_source_document_key: Option<&str>,
        primary_location: Option<SourceLocation>,
    ) -> Self {
        Self {
            canonical_module_order: 0,
            primary_span: primary_location,
            code: DiagnosticCode::InvalidRoadEditingSource,
            severity: DiagnosticSeverity::Error,
            payload: DiagnosticPayload::InvalidRoadEditingSource {
                violation,
                field: field.map(Into::into),
                expected_source_document_key: expected_source_document_key.into(),
                actual_source_document_key: actual_source_document_key.map(Into::into),
            },
            stable_key: Some(expected_source_document_key.into()),
            related_spans: Box::default(),
        }
    }

    pub(crate) fn with_related_location(mut self, location: SourceLocation) -> Self {
        debug_assert!(self.related_spans.is_empty());
        self.related_spans = Box::new([location]);
        self
    }

    /// 构造来源模块头字段违反文本或资源约束的诊断。
    pub(crate) fn invalid_source_header_field(
        field: SourceHeaderField,
        violation: SourceTextViolation,
    ) -> Self {
        Self {
            canonical_module_order: 0,
            primary_span: None,
            code: DiagnosticCode::InvalidSourceHeaderField,
            severity: DiagnosticSeverity::Error,
            payload: DiagnosticPayload::InvalidSourceHeaderField { field, violation },
            stable_key: None,
            related_spans: Box::default(),
        }
    }

    /// 构造候选输入或阶段工作集超过显式编译资源配置档的诊断，不带来源位置。
    pub(crate) fn compile_limit_exceeded(
        dimension: CompileLimitDimension,
        limit: u64,
        observed: u64,
    ) -> Self {
        Self {
            canonical_module_order: 0,
            primary_span: None,
            code: DiagnosticCode::CompileLimitExceeded,
            severity: DiagnosticSeverity::Error,
            payload: DiagnosticPayload::CompileLimitExceeded {
                dimension,
                limit,
                observed,
            },
            stable_key: None,
            related_spans: Box::default(),
        }
    }

    /// 构造导入命名空间不是合法外部 token 的诊断。
    pub(crate) fn invalid_import_namespace(
        violation: SourceTextViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidImportNamespace,
            DiagnosticPayload::InvalidImportNamespace { violation },
            Some(primary_span),
            Box::default(),
            None,
        )
    }

    /// 构造同一来源模块重复声明相同导入的诊断，并关联首次声明位置。
    pub(crate) fn duplicate_import(
        namespace: &str,
        primary_span: impl Into<SourceLocation>,
        related_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateImport,
            DiagnosticPayload::DuplicateImport {
                namespace: namespace.into(),
            },
            Some(primary_span),
            Box::new([related_span.into()]),
            Some(namespace.into()),
        )
    }

    /// 构造编译单元包含两个相同 authoring namespace 的模块的诊断。
    pub(crate) fn duplicate_module_namespace(
        namespace: &str,
        primary_span: impl Into<SourceLocation>,
        related_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateModuleNamespace,
            DiagnosticPayload::DuplicateModuleNamespace {
                namespace: namespace.into(),
            },
            Some(primary_span),
            Box::new([related_span.into()]),
            Some(namespace.into()),
        )
    }

    /// 构造编译单元内两个模块或同一模块内两份文档声明相同 `sourceDocumentKey` 的诊断。
    pub(crate) fn duplicate_source_document_key(
        source_document_key: &str,
        primary_span: impl Into<SourceLocation>,
        related_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateSourceDocumentKey,
            DiagnosticPayload::DuplicateSourceDocumentKey {
                source_document_key: source_document_key.into(),
            },
            Some(primary_span),
            Box::new([related_span.into()]),
            Some(source_document_key.into()),
        )
    }

    /// 构造来源位置引用的文档未登记在拥有该语义记录的逻辑模块中的诊断。
    pub(crate) fn source_document_ownership_mismatch(
        source_document_key: &str,
        expected_authoring_namespace_id: &str,
        actual_authoring_namespace_id: Option<&str>,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::SourceDocumentOwnershipMismatch,
            DiagnosticPayload::SourceDocumentOwnershipMismatch {
                source_document_key: source_document_key.into(),
                expected_authoring_namespace_id: expected_authoring_namespace_id.into(),
                actual_authoring_namespace_id: actual_authoring_namespace_id.map(Into::into),
            },
            Some(primary_span),
            Box::default(),
            Some(source_document_key.into()),
        )
    }

    /// 构造显式导入在完整编译单元中没有目标模块的诊断。
    pub(crate) fn unknown_import(namespace: &str, primary_span: impl Into<SourceLocation>) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnknownImport,
            DiagnosticPayload::UnknownImport {
                namespace: namespace.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(namespace.into()),
        )
    }

    /// 构造一个或多个显式导入边形成循环的诊断；首个位置作为主要位置，其余作为关联位置。
    pub(crate) fn import_cycle<T: Into<SourceLocation>>(
        namespaces: &[&str],
        spans: Box<[T]>,
    ) -> Self {
        let spans: Box<[SourceLocation]> = spans.into_vec().into_iter().map(Into::into).collect();
        let stable_key = namespaces.first().copied().map(Into::into);
        let mut spans = spans.into_vec();
        let primary_span = if spans.is_empty() {
            None
        } else {
            Some(spans.remove(0))
        };
        Self::error_with_context(
            DiagnosticCode::ImportCycle,
            DiagnosticPayload::ImportCycle {
                namespaces: namespaces
                    .iter()
                    .map(|namespace| (*namespace).into())
                    .collect(),
            },
            primary_span,
            spans.into_boxed_slice(),
            stable_key,
        )
    }

    /// 构造声明稳定键不是合法外部 token 的诊断。
    pub(crate) fn invalid_declaration_key(
        entity_kind: EntityKind,
        violation: SourceTextViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidDeclarationKey,
            DiagnosticPayload::InvalidDeclarationKey {
                entity_kind,
                violation,
            },
            Some(primary_span),
            Box::default(),
            None,
        )
    }

    /// 构造同一模块、同一实体种类重复声明稳定键的诊断。
    pub(crate) fn duplicate_declaration(
        entity_kind: EntityKind,
        stable_key: &str,
        primary_span: impl Into<SourceLocation>,
        related_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateDeclaration,
            DiagnosticPayload::DuplicateDeclaration {
                entity_kind,
                stable_key: stable_key.into(),
            },
            Some(primary_span),
            Box::new([related_span.into()]),
            Some(stable_key.into()),
        )
    }

    /// 构造引用的目标声明键不是合法外部 token 的诊断。
    pub(crate) fn invalid_reference_key(
        entity_kind: EntityKind,
        violation: SourceTextViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidReferenceKey,
            DiagnosticPayload::InvalidReferenceKey {
                entity_kind,
                violation,
            },
            Some(primary_span),
            Box::default(),
            None,
        )
    }

    /// 构造引用中显式模块命名空间不是合法外部 token 的诊断。
    pub(crate) fn invalid_reference_namespace(
        violation: SourceTextViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidReferenceNamespace,
            DiagnosticPayload::InvalidReferenceNamespace { violation },
            Some(primary_span),
            Box::default(),
            None,
        )
    }

    /// 构造跨模块引用没有对应显式导入的诊断。
    pub(crate) fn unimported_reference_module(
        namespace: &str,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnimportedReferenceModule,
            DiagnosticPayload::UnimportedReferenceModule {
                namespace: namespace.into(),
            },
            Some(primary_span),
            Box::default(),
            Some(namespace.into()),
        )
    }

    /// 构造导入闭合后仍找不到引用目标声明的诊断；目标不带 owner 限定路径。
    pub(crate) fn unknown_reference_target(
        entity_kind: EntityKind,
        source_key: &str,
        target_namespace: &str,
        target_key: &str,
        primary_span: impl Into<SourceLocation>,
        source_declaration_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::unknown_owner_qualified_reference_target(
            entity_kind,
            source_key,
            target_namespace,
            &[],
            target_key,
            primary_span,
            source_declaration_span,
        )
    }

    /// 构造导入闭合后仍找不到 owner 限定引用目标声明的诊断。
    pub(crate) fn unknown_owner_qualified_reference_target(
        entity_kind: EntityKind,
        source_key: &str,
        target_namespace: &str,
        target_owner_local_keys: &[Arc<str>],
        target_key: &str,
        primary_span: impl Into<SourceLocation>,
        source_declaration_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::UnknownReferenceTarget,
            DiagnosticPayload::UnknownReferenceTarget {
                entity_kind,
                source_key: source_key.into(),
                target_namespace: target_namespace.into(),
                target_owner_local_keys: target_owner_local_keys
                    .iter()
                    .map(|key| Box::<str>::from(key.as_ref()))
                    .collect(),
                target_key: target_key.into(),
            },
            Some(primary_span),
            Box::new([source_declaration_span.into()]),
            Some(source_key.into()),
        )
    }

    /// 构造规范身份字段不满足 Identity v1 登记表的诊断。
    pub(crate) fn invalid_canonical_identity(
        entity_kind: EntityKind,
        stable_key: &str,
        violation: CanonicalIdentityViolation,
        primary_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::InvalidCanonicalIdentity,
            DiagnosticPayload::InvalidCanonicalIdentity {
                entity_kind,
                stable_key: stable_key.into(),
                violation,
            },
            Some(primary_span),
            Box::default(),
            Some(stable_key.into()),
        )
    }

    /// 构造同一完整规范身份在编译单元中出现多次的诊断。
    pub(crate) fn duplicate_canonical_identity(
        entity_kind: EntityKind,
        stable_key: &str,
        stable_id: StableId128,
        primary_span: impl Into<SourceLocation>,
        existing_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::DuplicateCanonicalIdentity,
            DiagnosticPayload::DuplicateCanonicalIdentity {
                entity_kind,
                stable_id,
            },
            Some(primary_span),
            Box::new([existing_span.into()]),
            Some(stable_key.into()),
        )
    }

    /// 构造不同完整规范身份派生出相同 StableId128 的诊断。
    pub(crate) fn identity_digest_collision(
        entity_kind: EntityKind,
        stable_key: &str,
        stable_id: StableId128,
        primary_span: impl Into<SourceLocation>,
        existing_span: impl Into<SourceLocation>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::IdentityDigestCollision,
            DiagnosticPayload::IdentityDigestCollision {
                entity_kind,
                stable_id,
            },
            Some(primary_span),
            Box::new([existing_span.into()]),
            Some(stable_key.into()),
        )
    }

    /// 设置诊断在规范排序中使用的模块顺序。
    pub(crate) const fn set_canonical_module_order(&mut self, order: u32) {
        self.canonical_module_order = order;
    }

    /// 把资源账本错误映射为编译诊断：预算超限按 `CompilerControlledLiveBytes` 报告，记账
    /// 缺陷与分配失败按资源记账缺陷报告。
    pub(crate) fn from_ledger_error(
        error: crate::ledger::LedgerError,
        primary_span: impl IntoSourceLocationOption,
        stable_key: Option<Box<str>>,
    ) -> Self {
        use crate::ledger::LedgerError;
        match error {
            LedgerError::BudgetExceeded {
                requested, limit, ..
            } => Self::compile_limit_exceeded_at(
                CompileLimitDimension::CompilerControlledLiveBytes,
                limit,
                requested,
                primary_span,
                stable_key,
            ),
            LedgerError::Defect { label, .. } | LedgerError::AllocationFailure { label } => {
                Self::error_with_context(
                    DiagnosticCode::ResourceAccountingDefect,
                    DiagnosticPayload::ResourceAccountingDefect { point: label.point },
                    primary_span,
                    Box::default(),
                    stable_key,
                )
            }
        }
    }

    /// 构造候选输入或阶段工作集超过显式编译资源配置档的诊断，可附带来源位置与稳定键。
    pub(crate) fn compile_limit_exceeded_at(
        dimension: CompileLimitDimension,
        limit: u64,
        observed: u64,
        primary_span: impl IntoSourceLocationOption,
        stable_key: Option<Box<str>>,
    ) -> Self {
        Self::error_with_context(
            DiagnosticCode::CompileLimitExceeded,
            DiagnosticPayload::CompileLimitExceeded {
                dimension,
                limit,
                observed,
            },
            primary_span,
            Box::default(),
            stable_key,
        )
    }
}
