use std::sync::Arc;

/// 来源文档内受检的一基行列位置。
///
/// 合成前端取 Rust 调用位置，后续文本前端可提供真实文本位置。零值不会由当前公共
/// 构造路径产生，但本值本身不负责重新验证范围。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SourcePosition {
    pub(super) line: u32,
    pub(super) column: u32,
}

impl SourcePosition {
    /// 返回一基行号。
    #[must_use]
    pub const fn line(self) -> u32 {
        self.line
    }

    /// 返回一基列号。
    #[must_use]
    pub const fn column(self) -> u32 {
        self.column
    }
}

/// 与机器路径无关的来源范围。
///
/// `source_document_key` 是来源模块提供的稳定键，不是宿主文件系统路径；范围的起止
/// 位置都采用一基 `u32` 行列。位置服务诊断与源映射，不参与实体身份。
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SourceSpan {
    pub(super) source_document_key: Arc<str>,
    pub(super) start: SourcePosition,
    pub(super) end: SourcePosition,
}

impl SourceSpan {
    /// 为包内官方前端建立单点范围；调用者负责传入已验证的文档键与一基位置。
    pub(crate) fn point(source_document_key: Arc<str>, line: u32, column: u32) -> Self {
        let position = SourcePosition { line, column };
        Self {
            source_document_key,
            start: position,
            end: position,
        }
    }

    /// 把合成 DSL 的 Rust 调用点转换为与机器路径无关的来源单点。
    pub(crate) fn at_caller(
        source_document_key: Arc<str>,
        caller: &'static std::panic::Location<'static>,
    ) -> Self {
        Self::point(source_document_key, caller.line(), caller.column())
    }

    /// 返回来源模块内稳定的文档键。
    #[must_use]
    pub fn source_document_key(&self) -> &str {
        &self.source_document_key
    }

    /// 返回包含范围的起始位置。
    #[must_use]
    pub const fn start(&self) -> SourcePosition {
        self.start
    }

    /// 返回包含范围的结束位置；单点范围与 `start` 相同。
    #[must_use]
    pub const fn end(&self) -> SourcePosition {
        self.end
    }
}
