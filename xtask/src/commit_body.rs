//! 提交消息正文：必需正文、篇幅上限与行宽检查（#1660）。
//!
//! 正文按 Unicode 显示宽度不超过 72 列，由提交者自行折行；本模块只做检查并输出通用
//! `Diagnostic`，不再改写提交信息。宽度计算由 `text_width` 统一提供。

use crate::diagnostics::Diagnostic;
use crate::markdown_tables::{is_closing_fence, opening_fence};
use crate::text_width::{display_width, overflow_byte_offset};

/// 正文行的显示宽度上限。
pub(crate) const BODY_MAX_WIDTH: usize = 72;
/// 正文（不含 `BREAKING CHANGE:` 行与末尾 trailer 段）的非空白字符上限。
pub(crate) const BODY_MAX_CHARS: usize = 800;
/// 必须写正文的提交类型；标题带 `!` 的提交同样必须写正文。
const BODY_REQUIRED_TYPES: &[&str] = &["feat", "fix", "refactor", "perf"];
/// `git commit --verbose` 写入的剪刀线；其后是 diff，不属于提交消息。
const SCISSORS_LINE: &str = "# ------------------------ >8 ------------------------";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineRole {
    Title,
    Blank,
    /// 正文行：计入篇幅并检查行宽。
    Prose,
    /// 缩进代码与围栏代码：计入正文篇幅，不检查行宽。
    Code,
    /// `BREAKING CHANGE:` 行与末尾 trailer 段：不计篇幅，不检查行宽。
    Footer,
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

/// 校验已剥离注释的提交消息正文：必需正文、篇幅上限与行宽。
pub(crate) fn body_diagnostics(message: &str) -> Vec<Diagnostic> {
    let lines: Vec<&str> = message.lines().collect();
    let roles = line_roles(&lines);
    let mut errors = Vec::new();

    let body_chars: usize = lines
        .iter()
        .zip(&roles)
        .filter(|(_line, role)| matches!(role, LineRole::Prose | LineRole::Code))
        .map(|(line, _role)| line.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum();

    let title = lines.first().copied().unwrap_or_default();
    if body_chars == 0 && body_required(title) {
        errors.push(Diagnostic::at_line(
            1,
            title,
            "`feat`、`fix`、`refactor`、`perf` 与标题带 `!` 的提交必须有正文，写明原因、契约变化与影响",
            None,
        ));
    }

    if body_chars > BODY_MAX_CHARS {
        // 指认首次越过上限的那一行正文，而不是回显标题。
        let mut seen = 0usize;
        let mut over_at: Option<(usize, String)> = None;
        for (index, (line, role)) in lines.iter().zip(&roles).enumerate() {
            if !matches!(role, LineRole::Prose | LineRole::Code) {
                continue;
            }
            seen += line.chars().filter(|ch| !ch.is_whitespace()).count();
            if seen > BODY_MAX_CHARS {
                over_at = Some((index + 1, (*line).to_string()));
                break;
            }
        }
        let has_location = over_at.is_some();
        let (line, source) = over_at.unwrap_or((1, title.to_string()));
        // 定位到越界那一行，至少给出整行标记。
        let span = has_location.then_some((0, source.len()));
        errors.push(Diagnostic::at_line(
            line,
            source,
            format!(
                "正文超过 {BODY_MAX_CHARS} 个非空白字符（当前 {body_chars}），细节写入 PR 或设计文档，或拆分提交"
            ),
            span,
        ));
    }

    for (index, (line, role)) in lines.iter().zip(&roles).enumerate() {
        if *role != LineRole::Prose {
            continue;
        }
        let width = display_width(line);
        if width <= BODY_MAX_WIDTH {
            continue;
        }
        // 独占一行的不可拆长单元（长 URL、路径、标识符）允许超出：它没有合法断点，
        // 拆开反而破坏语义。判据是「去掉首尾空白后不含空白」，因此普通无空格中文段落
        // 不会被误豁免——那种行有中日韩断点，可以折行。
        if is_single_unbreakable_unit(line) {
            continue;
        }
        let over = width - BODY_MAX_WIDTH;
        // 标记超出上限的部分：从跨界的那个字符起，到行尾。
        let span = overflow_span(line, BODY_MAX_WIDTH);
        errors.push(
            Diagnostic::at_line(
                index + 1,
                *line,
                format!("正文显示宽度 {width} 列，超过 {BODY_MAX_WIDTH} 列（超出 {over} 列）"),
                Some(span),
            )
            .with_note("请自行折行：中文约 36 字一行，可在标点或字间断开"),
        );
    }

    errors
}

/// 独占一行、无法再拆的长单元。两类：
///
/// 1. 完整 URL 或路径：含 `://`，或同时含 `/` 与 ASCII 字母数字。含中文也整体不断行。
/// 2. 纯 ASCII 标识符：不含任何可断字符——普通中文段落靠 UAX #14 在汉字间断行，
///    那种行不属于此类。
///
/// 判据刻意先做单元识别、再看可拆性：用「是否含汉字」区分中文段落与中文路径是行不通的。
fn is_single_unbreakable_unit(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }

    if is_url_or_path(trimmed) {
        return true;
    }

    !trimmed.chars().any(is_cjk_breakable)
}

/// URL 或文件路径形态：有 scheme，或同时有 `/` 与 ASCII 字母数字，且不含中日韩标点。
/// 两条排除都必要：前者挡掉「读取/写入」这类纯中文斜杠短语，后者挡掉夹带路径或
/// `A/B` 缩写的中文长句——那种句子在标点处就应断开，不能整行豁免。
fn is_url_or_path(text: &str) -> bool {
    let has_ascii_alphanumeric = text.bytes().any(|byte| byte.is_ascii_alphanumeric());
    let has_cjk_punctuation = text.chars().any(is_cjk_punctuation);
    !has_cjk_punctuation && (text.contains("://") || (text.contains('/') && has_ascii_alphanumeric))
}

/// 中日韩标点：真正的 URL 与路径不会包含它们。
/// 区间与原折行器的路径边界定义一致：全角字母数字（`0xFF01..=0xFF60` 的字母数字部分）
/// 属于路径内容，不算标点；破折号、省略号等分隔符算标点，用于挡下夹带 `A/B` 的中文长句。
fn is_cjk_punctuation(ch: char) -> bool {
    matches!(ch as u32,
        0x3000..=0x303F          // CJK 标点
            | 0xFF01..=0xFF0F      // 全角 ASCII 标点
            | 0xFF1A..=0xFF20      // 全角冒号、分号、问号等
            | 0xFF3B..=0xFF40      // 全角括号、反引号等
            | 0xFF5B..=0xFF65      // 全角花括号、波浪号、全角句读
            | 0x2014                 // 破折号 —
            | 0x2018..=0x201D         // 弯引号
            | 0x2026) // 省略号 …
}

/// UAX #14 允许在汉字、假名、谚文与全角标点之间断行；含补充平面汉字。
fn is_cjk_breakable(ch: char) -> bool {
    matches!(ch as u32,
        0x2E80..=0xA4CF      // CJK 部首、汉字、假名、CJK 标点
            | 0xAC00..=0xD7A3  // 谚文
            | 0xF900..=0xFAFF  // CJK 兼容表意
            | 0xFE10..=0xFE19  // 竖排标点
            | 0xFE30..=0xFE6F  // CJK 兼容形式
            | 0xFF00..=0xFF60  // 全角形式
            | 0x20000..=0x2FFFD // 补充平面汉字
            | 0x30000..=0x3FFFD)
}

/// 返回越过第 `limit` 列那个字符的字节起点到行尾的区间；不超限时返回空区间。
fn overflow_span(line: &str, limit: usize) -> (usize, usize) {
    match overflow_byte_offset(line, limit) {
        Some(offset) => (offset, line.len()),
        None => (line.len(), line.len()),
    }
}

fn body_required(title: &str) -> bool {
    let Some((prefix, _description)) = title.split_once(": ") else {
        return false;
    };
    if prefix.ends_with('!') {
        return true;
    }
    let commit_type = prefix.split_once('(').map_or(prefix, |(kind, _scope)| kind);
    BODY_REQUIRED_TYPES.contains(&commit_type)
}

fn line_roles(lines: &[&str]) -> Vec<LineRole> {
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
/// 属于代码内容。`markdown_tables` 的围栏判定不区分列表等容器，所以缩进门槛放在这里，
/// 字符与长度规则仍共用该判定。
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

    const LONG_CJK: &str = "道路编辑预检在构建器的准入账本上开启一次编译遍，计划在读取任何字段之前按已通过校验的向量长度求出峰值，计划超出操作资源预算时报告记账缺陷。";

    #[test]
    fn reports_overwide_prose_line_with_number_and_span() {
        let message = format!("fix(compiler): 补齐停车计划\n\n短行。\n{LONG_CJK}\n\nRefs: #1536\n");

        let errors = body_diagnostics(&message);

        assert_eq!(errors.len(), 1, "{errors:?}");
        let error = &errors[0];
        let location = error.location.as_ref().expect("location");
        assert_eq!(location.line, 4);
        assert!(error.message.contains("超过 72 列"), "{:?}", error.message);
        assert_eq!(location.source, LONG_CJK);
        assert!(location.span.is_some(), "{error:?}");
        let (start, end) = location.span.expect("span");
        assert!(start < end);
        assert_eq!(&LONG_CJK[start..end], &LONG_CJK[start..]);
    }

    #[test]
    fn accepts_wrapped_prose_within_width() {
        // 按字符对半切分：`LONG_CJK` 共 69 字，两行各 34/35 字，均低于 72 列上限。
        let first: String = LONG_CJK.chars().take(34).collect();
        let rest: String = LONG_CJK.chars().skip(34).collect();
        assert!(display_width(&first) <= BODY_MAX_WIDTH);
        assert!(display_width(&rest) <= BODY_MAX_WIDTH);
        let message = format!("fix(compiler): 补齐停车计划\n\n{first}\n{rest}\n\nRefs: #1536\n");

        assert!(
            body_diagnostics(&message).is_empty(),
            "{:?}",
            body_diagnostics(&message)
        );
    }

    #[test]
    fn does_not_report_code_or_footer_lines() {
        let message = format!(
            "fix(compiler): 补齐停车计划\n\n{LONG_CJK}\n\n```text\n{LONG_CJK}\n```\n\n    {LONG_CJK}\n\nBREAKING CHANGE: {LONG_CJK}\n\nHarness: anthropic/claude-code/desktop\nModel: anthropic/claude-opus-5-5\nRefs: #1536\n"
        );

        let errors = body_diagnostics(&message);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].line(), Some(3), "{errors:?}");
    }

    #[test]
    fn requires_body_for_behavioural_types_and_breaking_titles() {
        for title in [
            "feat(runtime): 实现 fixed-step tick",
            "fix: 拒绝非有限长度",
            "refactor(compiler): 统一索引",
            "perf(compiler): 跳过扫描",
            "docs(governance)!: 调整规范",
        ] {
            let message = format!("{title}\n\nBREAKING CHANGE: 说明。\n\nRefs: #1\n");
            let errors = body_diagnostics(&message);
            assert_eq!(errors.len(), 1, "{title}: {errors:?}");
            assert!(errors[0].message.contains("必须有正文"), "{errors:?}");
        }

        for title in [
            "docs(governance): 对齐提交规范",
            "test: 补充回归",
            "chore: 清理",
        ] {
            assert!(body_diagnostics(&format!("{title}\n\nRefs: #1\n")).is_empty());
        }
    }

    #[test]
    fn counts_prose_and_code_but_not_footers_toward_the_limit() {
        let paragraph = "字".repeat(36);
        let body = vec![paragraph.as_str(); BODY_MAX_CHARS / 36].join("\n");
        let footer = format!("BREAKING CHANGE: {}", "长".repeat(200));
        let within = format!("feat!: 调整接口\n\n{body}\n\n{footer}\n\nRefs: #1\n");
        assert!(body_diagnostics(&within).is_empty());

        let over = format!(
            "feat!: 调整接口\n\n{body}\n\n```\nabcdefghijklmnopqrstuvwxyz\n```\n\n{footer}\n\nRefs: #1\n"
        );
        let errors = body_diagnostics(&over);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("正文超过 800"), "{errors:?}");
    }

    #[test]
    fn leaves_unbreakable_long_units_alone() {
        // 独占一行的长 URL / 路径 / 标识符：没有合法断点，允许超出。
        for unit in [
            format!("https://example.com/{}", "a".repeat(80)),
            format!("docs/{}.md", "road_editing_admission_ledger".repeat(4)),
            format!("derive_canonical_stable_id_v1_{}", "x".repeat(70)),
        ] {
            let message = format!("docs: 记录来源\n\n{unit}\n\nRefs: #1\n");
            assert!(
                body_diagnostics(&message).is_empty(),
                "不可拆长单元应豁免: {unit}"
            );
        }
    }

    #[test]
    fn does_not_exempt_unbreakable_looking_cjk_prose() {
        // 无空白但全是汉字的长句有中日韩断点，必须折行，不得豁免。
        let line = "道".repeat(80);
        assert!(!is_single_unbreakable_unit(&line));
        let message = format!("docs: 记录来源\n\n{line}\n\nRefs: #1\n");
        let errors = body_diagnostics(&message);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].line(), Some(3), "{errors:?}");
    }

    #[test]
    fn exempts_cjk_urls_and_paths_as_whole_units() {
        // 含中文的 URL / 路径是整体单元：含 `/` 与 ASCII 字母数字即成立。
        for unit in [
            format!("https://example.com/{}{}", "道".repeat(20), "路"),
            format!("docs/{}.md", "道路编辑说明".repeat(20)),
        ] {
            assert!(is_single_unbreakable_unit(&unit), "应视为整体单元: {unit}");
            let message = format!("docs: 记录来源\n\n{unit}\n\nRefs: #1\n");
            assert!(
                body_diagnostics(&message).is_empty(),
                "含中文的 URL/路径应豁免: {unit}"
            );
        }
    }

    #[test]
    fn does_not_exempt_supplementary_plane_cjk_prose() {
        // 补充平面汉字（U+20BB7）同样是双宽且有断点，不得因不在基本平面被误豁免。
        let line = "𠮷".repeat(40);
        assert_eq!(display_width(&line), 80);
        assert!(!is_single_unbreakable_unit(&line));
        let message = format!("docs: 记录来源\n\n{line}\n\nRefs: #1\n");
        let errors = body_diagnostics(&message);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].line(), Some(3), "{errors:?}");
    }

    #[test]
    fn does_not_exempt_prose_with_inline_path_or_abbreviation() {
        // 无空格中文长句里夹带 `A/B` 或路径：含中日韩标点，不是 URL/路径，仍须折行。
        let line = "检查A/B配置，当前运行时会根据道路的实际连接关系重新计算后继路径并拒绝所有无法到达目标车道的输入，因此需要在提交前检查配置的一致性。";
        assert!(display_width(line) > 72);
        assert!(!is_single_unbreakable_unit(line), "不得整行豁免");
        let message = format!("fix: 配置检查\n\n{line}\n\nRefs: #1\n");
        let errors = body_diagnostics(&message);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].line(), Some(3), "{errors:?}");
    }

    #[test]
    fn fullwidth_alphanumeric_path_is_still_exempt() {
        // 全角字母数字（Ｖ２）是路径内容，不是标点：完整路径仍应豁免。
        let path = format!("docs/道路编辑说明{}.md", "Ｖ２".repeat(16));
        assert!(display_width(&path) > 72, "宽度={}", display_width(&path));
        assert!(is_single_unbreakable_unit(&path), "应豁免: {path}");
        let message = format!("docs: 记录来源\n\n{path}\n\nRefs: #1\n");
        assert!(body_diagnostics(&message).is_empty(), "{path}");
    }

    #[test]
    fn dash_or_ellipsis_separated_prose_is_not_exempt() {
        // 破折号、省略号分隔的是普通正文，不得因含 `A/B` 被当成路径。
        for separator in ["——", "…"] {
            let line = format!(
                "检查A/B配置{separator}当前运行时会根据道路的实际连接关系重新计算后继路径并拒绝所有无法到达目标车道的输入"
            );
            assert!(display_width(&line) > 72, "{separator}");
            assert!(!is_single_unbreakable_unit(&line), "不应豁免: {separator}");
            let message = format!("fix: 配置检查\n\n{line}\n\nRefs: #1\n");
            let errors = body_diagnostics(&message);
            assert_eq!(errors.len(), 1, "{separator}: {errors:?}");
        }
    }

    #[test]
    fn does_not_exempt_pure_cjk_slash_phrase() {
        // 「读取/写入」有 `/` 但无 ASCII 字母数字，不是路径，仍须折行。
        let line = format!("读取/写入{}", "模式".repeat(40));
        assert!(!is_single_unbreakable_unit(&line));
    }

    #[test]
    fn marks_the_character_that_crosses_the_limit() {
        // 71 列 ASCII + 1 个双宽汉字 = 73 列：跨界的是末尾那个汉字。
        let line = format!("a{}", "中".repeat(36));
        assert_eq!(display_width(&line), 73);
        let (start, end) = overflow_span(&line, BODY_MAX_WIDTH);
        assert_eq!(&line[start..end], "中", "应从跨界的汉字开始标记");
        assert!(start < end, "span 不得为空");
    }

    #[test]
    fn ignores_scissors_section() {
        assert_eq!(before_scissors(&format!("a\n{SCISSORS_LINE}\ndiff")), "a\n");
        assert_eq!(before_scissors(&format!("{SCISSORS_LINE}\ndiff")), "");
        assert_eq!(before_scissors("a\nb\n"), "a\nb\n");
    }

    #[test]
    fn overflow_span_marks_the_part_beyond_the_limit() {
        let line = "占用索引不是当前状态建成、车型缺少制动参数或暂存分配失败时，回退逐车检查。";
        assert_eq!(display_width(line), 74);
        let (start, end) = overflow_span(line, BODY_MAX_WIDTH);
        // 该行 74 列：第 72 列落在「查」之后，标记自句号到行尾。
        assert_eq!(
            &line[..start],
            "占用索引不是当前状态建成、车型缺少制动参数或暂存分配失败时，回退逐车检查"
        );
        assert_eq!(&line[start..end], "。");
        assert_eq!(display_width(&line[..start]), BODY_MAX_WIDTH);
    }

    #[test]
    fn combining_marks_do_not_inflate_display_width() {
        // 25 次 "e\u{0301} " 按 Unicode 显示宽度为 50 列，远低于 72 列上限。
        let line = "e\u{0301} ".repeat(25);
        assert_eq!(display_width(&line), 50);
        let message = format!("docs: 组合字符宽度\n\n{line}\n\nRefs: #1660\n");
        assert!(
            body_diagnostics(&message).is_empty(),
            "{:?}",
            body_diagnostics(&message)
        );
    }

    #[test]
    fn combining_marks_over_limit_report_exact_width_and_span() {
        // 36 次 "e\u{0301} " 恰好 72 列，追加 "tail" 后为 76 列。
        let prefix = "e\u{0301} ".repeat(36);
        let line = format!("{prefix}tail");
        assert_eq!(display_width(&line), 76);
        let message = format!("docs: 组合字符超宽\n\n{line}\n\nRefs: #1660\n");
        let errors = body_diagnostics(&message);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].message.contains("显示宽度 76 列"),
            "{:?}",
            errors[0].message
        );
        let location = errors[0].location.as_ref().expect("location");
        let (start, end) = location.span.expect("span");
        assert_eq!(&line[start..end], "tail");
        assert_eq!(display_width(&line[..start]), BODY_MAX_WIDTH);
    }

    #[test]
    fn emoji_crossing_limit_marks_full_grapheme_and_trailing_text() {
        // 71 列前缀 + 2 列 ❤️ + 1 列 x = 74 列：标记应从完整 ❤️ 开始，覆盖 ❤️x（3 列）。
        let prefix = format!("{}a", "a ".repeat(35));
        let line = format!("{prefix}❤️x");
        let message = format!("docs: 表情跨界\n\n{line}\n\nRefs: #1660\n");
        let errors = body_diagnostics(&message);
        assert_eq!(errors.len(), 1, "{errors:?}");
        let location = errors[0].location.as_ref().expect("location");
        let (start, end) = location.span.expect("span");
        assert_eq!(&line[start..end], "❤️x");
        assert_eq!(display_width(&line[..start]), 71);
        assert_eq!(display_width(&line[start..end]), 3);
    }
}
