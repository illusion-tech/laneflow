use std::path::PathBuf;

/// LuST converter / source verification failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to read or write {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid LuST converter TOML: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("invalid LuST converter configuration: {0}")]
    Config(#[from] crate::ConfigFault),

    #[error("LuST source file missing: {relative_path} (expected under {source_dir})")]
    MissingSourceFile {
        source_dir: PathBuf,
        relative_path: &'static str,
    },

    #[error(
        "LuST source size mismatch for {relative_path}: expected {expected} bytes, got {actual}"
    )]
    SourceSizeMismatch {
        relative_path: &'static str,
        expected: u64,
        actual: u64,
    },

    #[error("LuST source SHA-256 mismatch for {relative_path}: expected {expected}, got {actual}")]
    SourceDigestMismatch {
        relative_path: &'static str,
        expected: &'static str,
        actual: String,
    },

    #[error(
        "LuST source {relative_path} changed after verification: expected sha256:{expected}, got sha256:{actual}"
    )]
    SourceChangedAfterVerification {
        relative_path: &'static str,
        expected: String,
        actual: String,
    },

    #[error("could not determine LuST source revision under {source_dir}: {reason}")]
    SourceRevisionUnknown { source_dir: PathBuf, reason: String },

    #[error("LuST source revision mismatch: expected {expected}, got {actual}")]
    SourceRevisionMismatch {
        expected: &'static str,
        actual: String,
    },

    #[error("failed to parse SUMO XML: {0}")]
    XmlParse(String),

    /// 外层给一条报错补充上下文后的文字，`inner` 是原报错。
    #[error("invalid SUMO network model: {text}")]
    Context { text: String, inner: Box<Error> },

    /// 转换阶段的报错：违反的约定、涉及的对象和说明文字。
    #[error("invalid SUMO network model: {text}")]
    Model {
        fault: crate::ModelFault,
        subjects: Vec<String>,
        text: String,
        /// 直接引起这条报错的另一条报错，例如候选组合都被拒时最后一次试编的报错。
        #[source]
        cause: Option<Box<Error>>,
    },

    /// 来源文件的内容不符合转换器的约定。显示的文字与 `Model` 的写法相同。
    #[error("invalid SUMO network model: {0}")]
    SourceContent(#[from] crate::sumo::SourceFault),

    /// 车道的修复曲线不能发射。显示的文字与 `Model` 的写法相同。
    #[error("invalid SUMO network model: {0}")]
    Curve(Box<crate::CurveFault>),

    #[error("could not serialize {document} JSON: {source}")]
    Json {
        document: &'static str,
        #[source]
        source: serde_json::Error,
    },

    #[error("could not serialize {document} TOML: {source}")]
    TomlSerialize {
        document: &'static str,
        #[source]
        source: toml::ser::Error,
    },

    /// 校验阶段的报错：没有通过的校验、涉及的对象和说明文字。阶段名由 `fault` 决定。
    #[error("{} validation failed: {message}", .fault.stage())]
    Validation {
        fault: crate::CheckFault,
        subjects: Vec<String>,
        message: String,
    },

    /// 编译器拒绝了输入。显示的文字与 `Validation` 的写法相同，诊断原样保留。
    #[error("{} validation failed: {message}", .fault.stage())]
    Compiler {
        fault: crate::CheckFault,
        message: String,
        diagnostics: Box<laneflow_compiler::DiagnosticBundle>,
    },

    /// 带稳定类别的拒绝。显示的文字与 `source` 相同，类别和对象供统计使用。
    #[error("{source}")]
    Rejected {
        code: crate::RejectionCode,
        /// 被拒绝的车道、机动或路口的标识。
        subjects: Vec<String>,
        source: Box<Error>,
    },
}

impl Error {
    /// 给这条报错登记类别和对象，显示的文字不变。已经登记过的保持原类别。
    pub(crate) fn rejected<S: Into<String>>(
        self,
        code: crate::RejectionCode,
        subjects: impl IntoIterator<Item = S>,
    ) -> Self {
        match self {
            Self::Rejected { .. } => self,
            source => Self::Rejected {
                code,
                subjects: subjects.into_iter().map(Into::into).collect(),
                source: Box::new(source),
            },
        }
    }

    /// 这条报错的类别和对象。没有登记的归入未分类。
    #[must_use]
    pub fn rejection(&self) -> (crate::RejectionCode, Vec<String>) {
        match self {
            Self::Rejected { code, subjects, .. } => (*code, subjects.clone()),
            Self::Model {
                fault, subjects, ..
            } => (fault.code(), subjects.clone()),
            Self::SourceContent(fault) => (fault.code(), fault.subjects()),
            Self::Curve(fault) => (fault.code(), Vec::new()),
            Self::Validation {
                fault, subjects, ..
            } => (fault.code(), subjects.clone()),
            Self::Compiler { fault, .. } => (fault.code(), Vec::new()),
            Self::Context { inner, .. } => inner.rejection(),
            _ => (crate::RejectionCode::Unclassified, Vec::new()),
        }
    }

    /// 这条报错和它所包含的报错涉及的全部对象。
    pub(crate) fn all_subjects(&self) -> Vec<String> {
        match self {
            Self::Rejected {
                subjects, source, ..
            } => [subjects.clone(), source.all_subjects()].concat(),
            Self::Context { inner, .. } => inner.all_subjects(),
            _ => self.rejection().1,
        }
    }

    /// 编译器给出的诊断。不是编译器拒绝时为空。
    pub(crate) fn compiler_diagnostics(&self) -> &[laneflow_compiler::Diagnostic] {
        match self {
            Self::Compiler { diagnostics, .. } => diagnostics.diagnostics(),
            Self::Rejected { source: inner, .. } | Self::Context { inner, .. } => {
                inner.compiler_diagnostics()
            }
            _ => &[],
        }
    }

    /// 编译器诊断指出的几何违规。
    #[cfg(test)]
    pub(crate) fn violations(&self) -> Vec<Violation> {
        self.compiler_diagnostics()
            .iter()
            .filter_map(|d| Violation::of(d.payload()))
            .collect()
    }

    /// 编译器诊断里有没有这个代码。
    #[cfg(test)]
    pub(crate) fn has_diagnostic(&self, code: laneflow_compiler::DiagnosticCode) -> bool {
        self.compiler_diagnostics().iter().any(|d| d.code() == code)
    }

    /// 记下引起这条报错的另一条报错。说明文字不变。
    pub(crate) fn caused_by(mut self, error: Self) -> Self {
        if let Self::Model { cause, .. } = &mut self {
            *cause = Some(Box::new(error));
        }
        self
    }

    /// 引起这条报错的另一条报错。
    #[cfg(test)]
    pub(crate) fn cause(&self) -> Option<&Self> {
        match self {
            Self::Model { cause, .. } => cause.as_deref(),
            Self::Rejected { source: inner, .. } | Self::Context { inner, .. } => inner.cause(),
            _ => None,
        }
    }

    /// 这条报错指出的曲线问题。
    pub(crate) fn curve_fault(&self) -> Option<&crate::CurveFault> {
        match self {
            Self::Curve(fault) => Some(fault),
            Self::Rejected { source: inner, .. } | Self::Context { inner, .. } => {
                inner.curve_fault()
            }
            _ => None,
        }
    }

    /// 这条报错违反的约定和涉及的对象。
    #[cfg(test)]
    pub(crate) fn model_fault(&self) -> Option<(crate::ModelFault, Vec<&str>)> {
        match self {
            Self::Model {
                fault, subjects, ..
            } => Some((*fault, subjects.iter().map(String::as_str).collect())),
            Self::Rejected { source: inner, .. } | Self::Context { inner, .. } => {
                inner.model_fault()
            }
            _ => None,
        }
    }

    /// 这条报错没有通过的校验和涉及的对象。
    #[cfg(test)]
    pub(crate) fn check_fault(&self) -> Option<(crate::CheckFault, Vec<&str>)> {
        match self {
            Self::Validation {
                fault, subjects, ..
            } => Some((*fault, subjects.iter().map(String::as_str).collect())),
            Self::Compiler { fault, .. } => Some((*fault, Vec::new())),
            Self::Rejected { source: inner, .. } | Self::Context { inner, .. } => {
                inner.check_fault()
            }
            _ => None,
        }
    }

    /// 这条报错指出的来源内容问题。
    #[cfg(test)]
    pub(crate) fn source_fault(&self) -> Option<&crate::sumo::SourceFault> {
        match self {
            Self::SourceContent(fault) => Some(fault),
            Self::Rejected { source: inner, .. } | Self::Context { inner, .. } => {
                inner.source_fault()
            }
            _ => None,
        }
    }

    /// 去掉类别，得到原报错。按原变体记录报错的地方使用，保持既有输出不变。
    #[cfg(test)]
    pub(crate) fn without_rejection(self) -> Self {
        match self {
            Self::Rejected { source, .. } => source.without_rejection(),
            other => other,
        }
    }

    /// 换用外层写好的说明文字，保留原报错供查询。没有另行登记时，类别和对象取自原报错。
    pub(crate) fn within(self, text: String) -> Self {
        Self::Context {
            text,
            inner: Box::new(self),
        }
    }

    /// 在外层补充上下文并归为来源模型报错，保留已登记的类别和对象。
    ///
    /// 带内部类别的报错保持原变体，只换说明文字：它的类别是缺省值，调用方随后用
    /// [`Error::rejected`] 登记的类别和对象仍然生效。
    pub(crate) fn in_model_context(self, describe: impl FnOnce(&str) -> String) -> Self {
        let text = self.to_string();
        if let Self::Model {
            fault,
            subjects,
            cause,
            ..
        } = self
        {
            return Self::Model {
                fault,
                subjects,
                text: describe(&text),
                cause,
            };
        }
        let rejection = self.rejection();
        let outer = self.within(describe(&text));
        match rejection {
            (crate::RejectionCode::Unclassified, _) => outer,
            (code, subjects) => Self::Rejected {
                code,
                subjects,
                source: Box::new(outer),
            },
        }
    }
}

/// 测试关心的几何违规。编译器在冻结道路编辑源和核对规范几何时都可能报出同名的违规。
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Violation {
    DegenerateSegment,
    ApproximationNotConverged,
    DirectionDiscontinuity,
    DiscontinuousJoin,
}

#[cfg(test)]
impl Violation {
    pub(crate) fn of(payload: &laneflow_compiler::DiagnosticPayload) -> Option<Self> {
        use laneflow_compiler::{
            DiagnosticPayload, RoadEditingNumericViolation as Numeric, RoadEditingSourceViolation,
            SpatialGeometryViolation as Spatial,
        };
        match payload {
            DiagnosticPayload::InvalidSpatialGeometry { violation, .. } => match violation {
                Spatial::DegenerateSegment { .. } => Some(Self::DegenerateSegment),
                Spatial::DirectionDiscontinuity { .. } => Some(Self::DirectionDiscontinuity),
                Spatial::DiscontinuousJoin { .. } => Some(Self::DiscontinuousJoin),
                _ => None,
            },
            DiagnosticPayload::InvalidRoadEditingSource {
                violation: RoadEditingSourceViolation::NumericFreeze(numeric),
                ..
            } => match numeric {
                Numeric::ApproximationNotConverged => Some(Self::ApproximationNotConverged),
                Numeric::DirectionDiscontinuity => Some(Self::DirectionDiscontinuity),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Convenience result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;
