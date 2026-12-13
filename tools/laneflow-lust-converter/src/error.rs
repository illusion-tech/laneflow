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
    Config(String),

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

    #[error("invalid SUMO network model: {0}")]
    SumoModel(String),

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

    #[error("{stage} validation failed: {message}")]
    Validation {
        stage: &'static str,
        message: String,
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

    /// 这条报错的类别和对象。没有登记的归入未分类，校验阶段的拒绝归入校验。
    #[must_use]
    pub fn rejection(&self) -> (crate::RejectionCode, &[String]) {
        match self {
            Self::Rejected { code, subjects, .. } => (*code, subjects),
            Self::Validation { .. } => (crate::RejectionCode::Validation, &[]),
            _ => (crate::RejectionCode::Unclassified, &[]),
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

    /// 在外层补充上下文并归为来源模型报错，保留已登记的类别和对象。
    pub(crate) fn in_model_context(self, describe: impl FnOnce(&str) -> String) -> Self {
        let text = self.to_string();
        let outer = Self::SumoModel(describe(&text));
        match self {
            Self::Rejected { code, subjects, .. } => Self::Rejected {
                code,
                subjects,
                source: Box::new(outer),
            },
            _ => outer,
        }
    }
}

/// Convenience result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;
