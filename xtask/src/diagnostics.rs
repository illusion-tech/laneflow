//! 通用源码诊断模型与 rustc 风格终端渲染器。
//!
//! 为 `xtask` 下的各类静态检查器提供统一的定位数据结构、行号映射与文本渲染，
//! 避免各工具各自维护诊断结构体和标记对齐逻辑。

use crate::text_width::display_width;

/// 源码中的行级定位：1 起始行号、该行原文与可选的行内字节区间（左闭右开）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceLocation {
    /// 1 起始的行号。
    pub(crate) line: usize,
    /// 该行原文。
    pub(crate) source: String,
    /// 该行内需要标记的字节区间（左闭右开）。
    pub(crate) span: Option<(usize, usize)>,
}

/// 一条结构化诊断：优先给出源码行定位与标记，无可靠位置时退化为纯文本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Diagnostic {
    pub(crate) message: String,
    pub(crate) location: Option<SourceLocation>,
    pub(crate) note: Option<String>,
}

impl Diagnostic {
    /// 构造无源码行定位的纯文本诊断。
    pub(crate) fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            location: None,
            note: None,
        }
    }

    /// 构造带源码行定位的诊断。
    pub(crate) fn at_line(
        line: usize,
        source: impl Into<String>,
        message: impl Into<String>,
        span: Option<(usize, usize)>,
    ) -> Self {
        Self {
            message: message.into(),
            location: Some(SourceLocation {
                line,
                source: source.into(),
                span,
            }),
            note: None,
        }
    }

    /// 根据 1 起始行号从源码行切片中构造定位诊断；行号缺失或越界时退化为纯文本，不猜行。
    pub(crate) fn at_indexed_line(
        lines: &[&str],
        line: Option<usize>,
        message: impl Into<String>,
        span: Option<(usize, usize)>,
    ) -> Self {
        let Some(line_number) = line else {
            return Self::plain(message);
        };
        let Some(source) = line_number
            .checked_sub(1)
            .and_then(|index| lines.get(index).copied())
        else {
            return Self::plain(message);
        };
        Self::at_line(line_number, source, message, span)
    }

    /// 为诊断附加补充提示。
    pub(crate) fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// 返回定位行号（1 起始），无定位时返回 `None`。
    pub(crate) fn line(&self) -> Option<usize> {
        self.location.as_ref().map(|loc| loc.line)
    }
}

/// 「逻辑行号 → 原文件行号」映射表（均为 1 起始）。
///
/// 适用于剥离注释行、剪刀线或头部元数据后，把诊断坐标换算回用户可见的原文件行号。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineMap {
    source_lines: Vec<usize>,
}

impl LineMap {
    pub(crate) fn from_source_lines(source_lines: Vec<usize>) -> Self {
        Self { source_lines }
    }

    /// 把一组诊断中的逻辑行号换算回原文件行号；映射表越界时退化为无定位诊断。
    pub(crate) fn remap(&self, diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
        diagnostics
            .into_iter()
            .map(|mut diagnostic| {
                if let Some(location) = &mut diagnostic.location {
                    match location
                        .line
                        .checked_sub(1)
                        .and_then(|index| self.source_lines.get(index).copied())
                    {
                        Some(mapped) => location.line = mapped,
                        None => diagnostic.location = None,
                    }
                }
                diagnostic
            })
            .collect()
    }
}

/// 计算行内字节区间对应的终端对齐标记（前导空白 + `^` 序列）。
fn caret_marker(source: &str, span: (usize, usize)) -> Option<String> {
    let (start, end) = span;
    source.get(start..end)?;
    let lead_width = display_width(&source[..start]);
    let span_width = display_width(&source[start..end]);
    Some(format!(
        "{}{}",
        " ".repeat(lead_width),
        "^".repeat(span_width.max(1))
    ))
}

/// 以 rustc 风格块状渲染诊断（适用于单文件检查与 Git hook）。
///
/// gutter 按最大行号宽度对齐，避免多位数行号挤偏标记。
pub(crate) fn render_block(header: &str, diagnostics: &[Diagnostic]) -> String {
    let gutter = diagnostics
        .iter()
        .filter_map(Diagnostic::line)
        .map(|line| line.to_string().len())
        .max()
        .unwrap_or(1);
    let pad = |digits: usize| " ".repeat(gutter - digits);

    let mut output = String::from(header);
    for diagnostic in diagnostics {
        output.push('\n');
        match &diagnostic.location {
            Some(location) => {
                output.push_str(&format!(
                    "\n  --> 第 {} 行: {}",
                    location.line, diagnostic.message
                ));
                let line_str = location.line.to_string();
                output.push_str(&format!(
                    "\n  {}{} | {}",
                    line_str,
                    pad(line_str.len()),
                    location.source
                ));
                if let Some(marker) = location
                    .span
                    .and_then(|span| caret_marker(&location.source, span))
                {
                    output.push_str(&format!("\n  {} | {}", " ".repeat(gutter), marker));
                }
                if let Some(note) = &diagnostic.note {
                    output.push_str(&format!("\n  {} = 提示: {}", " ".repeat(gutter), note));
                }
            }
            None => {
                output.push_str(&format!("\n- {}", diagnostic.message));
            }
        }
    }
    output.push('\n');
    output
}

/// 以带前缀的条目列表渲染诊断（适用于 CI 批量检查多提交或多文件）。
///
/// 每条诊断的多行内容合成为一个元素，便于上层按 `- ` 列表拼接。
pub(crate) fn render_prefixed(prefix: &str, diagnostics: &[Diagnostic]) -> Vec<String> {
    let mut rendered_items = Vec::with_capacity(diagnostics.len());
    for diagnostic in diagnostics {
        let mut rendered = match &diagnostic.location {
            Some(location) => format!("{prefix}: 第 {} 行: {}", location.line, diagnostic.message),
            None => format!("{prefix}: {}", diagnostic.message),
        };
        if let Some(location) = &diagnostic.location {
            rendered.push_str(&format!("\n  {}", location.source));
            if let Some(marker) = location
                .span
                .and_then(|span| caret_marker(&location.source, span))
            {
                rendered.push_str(&format!("\n  {marker}"));
            }
        }
        if let Some(note) = &diagnostic.note {
            rendered.push_str(&format!("\n  = 提示: {note}"));
        }
        rendered_items.push(rendered);
    }
    rendered_items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_caret_with_combining_marks_and_cjk() {
        let source = "e\u{0301} 中文 bad";
        let start = source.find("bad").expect("contains bad");
        let diagnostic = Diagnostic::at_line(10, source, "取值不合法", Some((start, source.len())))
            .with_note("请修正");

        let block = render_block("校验失败：", std::slice::from_ref(&diagnostic));
        // "e\u{0301} 中文 " 宽度 = 1 + 1 + 4 + 1 = 7 列。
        assert!(block.contains("  10 | e\u{0301} 中文 bad"), "{block}");
        assert!(block.contains("     |        ^^^"), "{block}");
        assert!(block.contains("     = 提示: 请修正"), "{block}");

        let prefixed = render_prefixed("abc123 title", &[diagnostic]);
        assert_eq!(prefixed.len(), 1);
        assert!(prefixed[0].contains("\n  e\u{0301} 中文 bad\n         ^^^"));
    }

    #[test]
    fn line_map_remaps_and_degrades_out_of_bounds() {
        let map = LineMap::from_source_lines(vec![2, 5]);
        let diagnostics = vec![
            Diagnostic::at_line(2, "Refs: bad", "格式错误", None),
            Diagnostic::at_line(9, "ghost", "越界", None),
        ];
        let remapped = map.remap(diagnostics);
        assert_eq!(remapped[0].location.as_ref().map(|loc| loc.line), Some(5));
        assert!(remapped[1].location.is_none());
    }
}
