//! 提交消息不可变文档模型（IR）：一次解析，全链路复用。
//!
//! 统一完成换行归一化、行切分与语法角色判定、末尾 trailer 段识别、Git trailer 行号与
//! 键值范围配对以及受控字段扫描；标题、正文与 trailer 规则全部只消费 `&CommitDocument`，
//! 不再各自重复拆行、扫描受控字段或重算字节区间。

use std::borrow::Cow;
use std::ops::RangeInclusive;

use crate::diagnostics::{Diagnostic, LineMap};
use crate::markdown_fence::{is_closing_fence, opening_fence};

/// `git commit --verbose` 写入的剪刀线；其后是 diff，不属于提交消息。
pub(crate) const SCISSORS_LINE: &str = "# ------------------------ >8 ------------------------";

/// 提交消息中单行的语法角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineRole {
    Title,
    Blank,
    /// 正文行：计入篇幅并检查行宽。
    Prose,
    /// 缩进代码与围栏代码：计入正文篇幅，不检查行宽。
    Code,
    /// `BREAKING CHANGE:` 行与末尾 trailer 段：不计篇幅，不检查行宽。
    Footer,
}

/// 单行 `Key: value` 的预计算字节区间（均为行内左闭右开字节偏移）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FieldSpans {
    pub(crate) line: (usize, usize),
    pub(crate) key: (usize, usize),
    pub(crate) value: (usize, usize),
}

/// 经 `git interpret-trailers --parse --no-divider` 解析、并与末尾段原文配对后的 trailer。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitTrailer {
    pub(crate) key: String,
    pub(crate) value: String,
    /// 该 trailer 在提交信息中的 1 起始行号；未匹配到时为 `None`。
    pub(crate) line: Option<usize>,
    /// 对应原文行的整行/键名/取值字节区间；未匹配到时为 `None`。
    pub(crate) spans: Option<FieldSpans>,
}

impl GitTrailer {
    pub(crate) fn rendered(&self) -> String {
        format!("{}: {}", self.key, self.value)
    }
}

/// 原文中按 `Key: value` 形态松散识别出的受控字段行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawKeyedLine {
    pub(crate) key: String,
    pub(crate) value: String,
    /// 1 起始源码行号。
    pub(crate) line: usize,
    /// 是否落在末尾 `trailer_block` 内。
    pub(crate) in_trailer_block: bool,
    /// 该行的整行/键名/取值字节区间。
    pub(crate) spans: FieldSpans,
}

/// 一次解析的提交消息不可变文档模型（IR）。
pub(crate) struct CommitDocument {
    normalized: String,
    line_ranges: Vec<(usize, usize)>,
    roles: Vec<LineRole>,
    trailer_block: Option<RangeInclusive<usize>>,
    git_trailers: Vec<GitTrailer>,
    raw_keyed_lines: Vec<RawKeyedLine>,
}

impl CommitDocument {
    /// 由归一化文本与 `git interpret-trailers` 原始键值对构造文档模型（纯函数，无 IO）。
    pub(crate) fn build(raw: &str, parsed_git_trailers: Vec<(String, String)>) -> Self {
        let normalized = normalize_line_endings(raw).into_owned();
        let line_ranges = collect_line_ranges(&normalized);
        let lines: Vec<&str> = line_ranges
            .iter()
            .map(|&(start, end)| &normalized[start..end])
            .collect();
        let roles = classify_line_roles(&lines);
        let trailer_block = compute_trailer_block_range(&lines);
        let git_trailers = pair_git_trailers(&lines, trailer_block.as_ref(), parsed_git_trailers);
        let raw_keyed_lines = collect_raw_keyed_lines(&lines, trailer_block.as_ref());

        Self {
            normalized,
            line_ranges,
            roles,
            trailer_block,
            git_trailers,
            raw_keyed_lines,
        }
    }

    /// 归一化换行并调用 `git interpret-trailers` 解析，构造完整文档模型。
    pub(crate) fn parse_with_git(raw: &str) -> Result<Self, String> {
        let normalized = normalize_line_endings(raw);
        let parsed = super::git::run_interpret_trailers(normalized.as_ref())?;
        Ok(Self::build(normalized.as_ref(), parsed))
    }

    /// 供不依赖 trailer 解析结果的纯正文单元测试使用。
    #[cfg(test)]
    pub(crate) fn parse_without_git(raw: &str) -> Self {
        Self::build(raw, Vec::new())
    }

    pub(crate) fn text(&self) -> &str {
        &self.normalized
    }

    pub(crate) fn title(&self) -> &str {
        self.line(1).unwrap_or_default()
    }

    /// 按 1 起始行号读取该行原文。
    pub(crate) fn line(&self, line_number: usize) -> Option<&str> {
        let &(start, end) = line_number
            .checked_sub(1)
            .and_then(|index| self.line_ranges.get(index))?;
        Some(&self.normalized[start..end])
    }

    pub(crate) fn lines(&self) -> Vec<&str> {
        self.line_ranges
            .iter()
            .map(|&(start, end)| &self.normalized[start..end])
            .collect()
    }

    /// 遍历全部行，产出 `(1 起始行号, 原文, 行角色)`。
    pub(crate) fn indexed_lines(&self) -> impl Iterator<Item = (usize, &str, LineRole)> + '_ {
        self.line_ranges
            .iter()
            .zip(&self.roles)
            .enumerate()
            .map(|(index, (&(start, end), &role))| (index + 1, &self.normalized[start..end], role))
    }

    /// 最后一个非空行的 `(0 起始索引, 原文)`。
    pub(crate) fn last_non_empty_line(&self) -> Option<(usize, &str)> {
        self.line_ranges
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, &(start, end))| {
                let text = &self.normalized[start..end];
                (!text.trim().is_empty()).then_some((index, text))
            })
    }

    /// 末尾 trailer 段在 `lines` 中的 0 起始闭区间（与 Git trailer 段边界一致）。
    pub(crate) fn trailer_block(&self) -> Option<RangeInclusive<usize>> {
        self.trailer_block.clone()
    }

    pub(crate) fn git_trailers(&self) -> &[GitTrailer] {
        &self.git_trailers
    }

    pub(crate) fn raw_keyed_lines(&self) -> &[RawKeyedLine] {
        &self.raw_keyed_lines
    }

    /// 在指定 1 起始行号处构造诊断；行号缺失或越界时退化为纯文本，不猜行。
    pub(crate) fn diagnostic_at(
        &self,
        line: Option<usize>,
        message: impl Into<String>,
        span: Option<(usize, usize)>,
    ) -> Diagnostic {
        let Some(line_number) = line else {
            return Diagnostic::plain(message);
        };
        let Some(source) = self.line(line_number) else {
            return Diagnostic::plain(message);
        };
        Diagnostic::at_line(line_number, source, message, span)
    }
}

pub(crate) fn normalize_line_endings(message: &str) -> Cow<'_, str> {
    if !message.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(message);
    }
    Cow::Owned(message.replace("\r\n", "\n").replace('\r', "\n"))
}

pub(crate) fn is_comment_line(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// 去掉剪刀线及其后的 diff。
pub(crate) fn before_scissors(message: &str) -> &str {
    if message.starts_with(SCISSORS_LINE) {
        return "";
    }
    match message.find(&format!("\n{SCISSORS_LINE}")) {
        Some(index) => &message[..=index],
        None => message,
    }
}

/// 剥离注释行与剪刀线后的文本，以及「清洗后行号 → 原文件行号」映射（均为 1 起始）。
pub(crate) fn strip_commit_message_comments(message: &str) -> (String, LineMap) {
    let mut kept = Vec::new();
    let mut mapping = Vec::new();
    for (index, line) in before_scissors(message).lines().enumerate() {
        if is_comment_line(line) {
            continue;
        }
        kept.push(line);
        mapping.push(index + 1);
    }
    (kept.join("\n"), LineMap::from_source_lines(mapping))
}

fn collect_line_ranges(text: &str) -> Vec<(usize, usize)> {
    text.lines()
        .map(|line| {
            let offset = line.as_ptr() as usize - text.as_ptr() as usize;
            (offset, offset + line.len())
        })
        .collect()
}

fn compute_field_spans(source: &str) -> Option<FieldSpans> {
    let colon = source.find(':')?;
    let key_start = source.len() - source.trim_start().len();
    let after = &source[colon + 1..];
    let value_start = colon + 1 + after.len() - after.trim_start().len();
    Some(FieldSpans {
        line: (0, source.len()),
        key: (key_start, colon),
        value: (value_start, source.len()),
    })
}

fn pair_git_trailers(
    source_lines: &[&str],
    trailer_block: Option<&RangeInclusive<usize>>,
    parsed_pairs: Vec<(String, String)>,
) -> Vec<GitTrailer> {
    // `--parse` 输出与原文 trailer 段内的字段一一对应但丢掉了位置。只在**末尾
    // trailer 段**内按 `(key, value)` 顺序配对，且每个实例只消费一次——否则正文或
    // 代码块里的同值示例会抢占真正 footer 的位置。配不上就不给行号，不猜。
    let Some(trailer_range) = trailer_block else {
        return Vec::new();
    };
    let mut used = vec![false; source_lines.len()];
    let mut trailers = Vec::new();
    for (key, value) in parsed_pairs {
        let mut matched = None;
        for index in trailer_range.clone() {
            if used[index] {
                continue;
            }
            let Some((raw_key, raw_value)) = source_lines[index].split_once(':') else {
                continue;
            };
            if raw_key.trim() == key && raw_value.trim() == value {
                matched = Some(index);
                used[index] = true;
                break;
            }
        }
        let spans = matched.and_then(|index| compute_field_spans(source_lines[index]));
        trailers.push(GitTrailer {
            key,
            value,
            line: matched.map(|index| index + 1),
            spans,
        });
    }
    trailers
}

/// 末尾 trailer 段的行号区间（闭区间，含 `last`）。段前必须有空行，首行不算。
fn compute_trailer_block_range(lines: &[&str]) -> Option<RangeInclusive<usize>> {
    let last = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let mut start = last;
    while start > 0 && !lines[start - 1].trim().is_empty() {
        start -= 1;
    }
    // 段前必须有空行（start > 0）；整段即首行时该行须含冒号。
    if start > 0 || lines[start].contains(':') {
        Some(start..=last)
    } else {
        None
    }
}

fn collect_raw_keyed_lines(
    lines: &[&str],
    trailer_block: Option<&RangeInclusive<usize>>,
) -> Vec<RawKeyedLine> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let (key, value) = parse_controlled_key_value(line)?;
            let spans = compute_field_spans(line)?;
            let in_trailer_block = trailer_block.is_some_and(|range| range.contains(&index));
            Some(RawKeyedLine {
                key: key.to_string(),
                value: value.to_string(),
                line: index + 1,
                in_trailer_block,
                spans,
            })
        })
        .collect()
}

fn parse_controlled_key_value(line: &str) -> Option<(&'static str, &str)> {
    let (token, value) = line.trim().split_once(':')?;
    let key = controlled_key(token.trim())?;
    Some((key, value.trim()))
}

fn controlled_key(token: &str) -> Option<&'static str> {
    [
        "Harness",
        "Model",
        "Agent-Run",
        "Co-authored-by",
        "Made-with",
        "Refs",
        "Closes",
    ]
    .into_iter()
    .find(|key| token.eq_ignore_ascii_case(key))
}

fn classify_line_roles(lines: &[&str]) -> Vec<LineRole> {
    let mut roles = Vec::with_capacity(lines.len());
    let mut open_fence = None;
    for (index, line) in lines.iter().enumerate() {
        let role = if index == 0 {
            LineRole::Title
        } else if let Some(fence) = open_fence {
            if fence_indent_allowed(line) && is_closing_fence(line, fence) {
                open_fence = None;
            }
            LineRole::Code
        } else if let Some(fence) = fence_indent_allowed(line)
            .then(|| opening_fence(line))
            .flatten()
        {
            open_fence = Some(fence);
            LineRole::Code
        } else if line.trim().is_empty() {
            LineRole::Blank
        } else if line.starts_with('\t') || line.starts_with("    ") {
            LineRole::Code
        } else if line.starts_with("BREAKING CHANGE:") {
            LineRole::Footer
        } else {
            LineRole::Prose
        };
        roles.push(role);
    }

    if let Some((start, end)) = trailer_paragraph(lines, &roles) {
        for role in &mut roles[start..=end] {
            *role = LineRole::Footer;
        }
    }
    roles
}

/// CommonMark 规定开、关围栏最多缩进 3 列（Tab 按 4 列制表位计）；缩进更深的围栏符号
/// 属于代码内容。
fn fence_indent_allowed(line: &str) -> bool {
    let mut column = 0;
    for ch in line.chars() {
        match ch {
            ' ' => column += 1,
            '\t' => column = (column / 4 + 1) * 4,
            _ => break,
        }
        if column > 3 {
            return false;
        }
    }
    true
}

/// 末尾段落若每行都是 `Key: value` 形式，即为 trailer 段。
fn trailer_paragraph(lines: &[&str], roles: &[LineRole]) -> Option<(usize, usize)> {
    let end = roles.iter().rposition(|role| *role != LineRole::Blank)?;
    let mut start = end;
    while start > 0 && roles[start - 1] != LineRole::Blank && roles[start - 1] != LineRole::Title {
        start -= 1;
    }
    if start == 0 || roles[start - 1] != LineRole::Blank {
        return None;
    }
    lines[start..=end]
        .iter()
        .all(|line| is_trailer_like(line))
        .then_some((start, end))
}

fn is_trailer_like(line: &str) -> bool {
    let Some((key, value)) = line.split_once(':') else {
        return false;
    };
    let mut chars = key.chars();
    chars.next().is_some_and(|ch| ch.is_ascii_alphanumeric())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        && (value.is_empty() || value.starts_with(' '))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_trailer_block_and_precomputed_field_spans() {
        let message =
            "docs: 更新规范\n\nHarness: openai/codex/cli\nModel : vendor/unknown\nRefs: #1675\n";
        let doc = CommitDocument::build(
            message,
            vec![
                ("Harness".to_string(), "openai/codex/cli".to_string()),
                ("Model".to_string(), "vendor/unknown".to_string()),
                ("Refs".to_string(), "#1675".to_string()),
            ],
        );

        assert_eq!(doc.trailer_block(), Some(2..=4));

        let model_trailer = &doc.git_trailers()[1];
        assert_eq!(model_trailer.line, Some(4));
        let model_line = doc.line(4).expect("line 4");
        let spans = model_trailer.spans.expect("paired trailer spans");
        assert_eq!(&model_line[spans.key.0..spans.key.1], "Model ");
        assert_eq!(&model_line[spans.value.0..spans.value.1], "vendor/unknown");
        assert_eq!(&model_line[spans.line.0..spans.line.1], model_line);

        assert_eq!(doc.raw_keyed_lines().len(), 3);
        assert!(
            doc.raw_keyed_lines()
                .iter()
                .all(|line| line.in_trailer_block)
        );
        let raw_model = &doc.raw_keyed_lines()[1];
        assert_eq!(raw_model.line, 4);
        assert_eq!(raw_model.spans, spans);
    }
}
