//! Conventional Commits 标题规则与 Dependabot 窄豁免判定。

use crate::diagnostics::Diagnostic;

use super::document::{CommitDocument, normalize_line_endings};

const ALLOWED_TYPES: &[&str] = &[
    "feat", "fix", "docs", "test", "refactor", "perf", "build", "ci", "chore", "revert",
];

// 标题 description 按 Unicode 字符计的上限；不引入东亚宽度表，按字符计数已达意。
const MAX_TITLE_DESCRIPTION_CHARS: usize = 40;

pub(crate) const DEPENDABOT_AUTHOR_NAME: &str = "dependabot[bot]";
pub(crate) const DEPENDABOT_AUTHOR_EMAIL: &str =
    "49699333+dependabot[bot]@users.noreply.github.com";

/// 校验提交标题：Conventional Commits 结构、`#<数字>` 禁令、40 字符上限与破折号禁令。
pub(crate) fn title_diagnostics(doc: &CommitDocument, dependabot_exempt: bool) -> Vec<Diagnostic> {
    let title = doc.title();
    let mut diagnostics = Vec::new();

    if !valid_conventional_title(title) {
        diagnostics.push(Diagnostic::plain("标题不符合 Conventional Commits"));
    }

    if title_has_issue_reference(title) {
        // 在 description 内定位 `#<数字>`，再换算回整行字节偏移，避免标到 `: ` 之前。
        let description_offset = title.len() - title_description(title).map_or(0, str::len);
        let span = title_description(title)
            .and_then(|description| find_pattern_byte_range(description, "#"))
            .map(|(start, end)| (description_offset + start, description_offset + end));
        diagnostics.push(Diagnostic::at_line(
            1,
            title,
            "标题不得出现 `#<数字>` 形式的 Issue 引用；任务关联写 `Refs:` / `Closes:` footer，提及其他 Issue 写正文",
            span,
        ));
    }

    if let Some(description) = title_description(title) {
        let offset = title.len() - description.len();
        let char_count = description.chars().count();
        // Dependabot 的 bump 标题天然超长，窄豁免只免长度；破折号与其余规则照常适用。
        if !dependabot_exempt && char_count > MAX_TITLE_DESCRIPTION_CHARS {
            // 标记超出 40 字符的部分：从第 40 个字符的字节起点到 description 末尾。
            let excess = description
                .char_indices()
                .nth(MAX_TITLE_DESCRIPTION_CHARS)
                .map_or(description.len(), |(at, _)| at);
            diagnostics.push(Diagnostic::at_line(
                1,
                title,
                format!(
                    "标题 description 超过 {MAX_TITLE_DESCRIPTION_CHARS} 个字符（当前 {char_count}），细节写提交正文"
                ),
                Some((offset + excess, title.len())),
            ));
        }

        if description.contains('—') {
            let relative = description.find('—').unwrap_or(0);
            let start = offset + relative;
            let end = start + '—'.len_utf8();
            diagnostics.push(Diagnostic::at_line(
                1,
                title,
                "标题不用破折号做主副题分段；单段结果陈述，细节写提交正文",
                Some((start, end)),
            ));
        }
    }

    diagnostics
}

pub(crate) fn title_has_breaking_bang(title: &str) -> bool {
    title
        .split_once(": ")
        .is_some_and(|(prefix, _description)| prefix.ends_with('!'))
}

pub(crate) fn is_allowed_dependabot_commit(
    author_name: &str,
    author_email: &str,
    message: &str,
) -> bool {
    if author_name != DEPENDABOT_AUTHOR_NAME || author_email != DEPENDABOT_AUTHOR_EMAIL {
        return false;
    }

    let message = normalize_line_endings(message);
    let title = message.lines().next().unwrap_or_default();
    title.starts_with("build(deps): ")
        && valid_conventional_title(title)
        && !title_has_breaking_bang(title)
}

pub(crate) fn valid_conventional_title(title: &str) -> bool {
    let Some((prefix, description)) = title.split_once(": ") else {
        return false;
    };
    if description.trim().is_empty() {
        return false;
    }

    let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
    let (commit_type, scope) = match prefix.split_once('(') {
        Some((commit_type, scope_with_suffix)) => {
            let Some(scope) = scope_with_suffix.strip_suffix(')') else {
                return false;
            };
            (commit_type, Some(scope))
        }
        None => (prefix, None),
    };

    ALLOWED_TYPES.contains(&commit_type) && scope.is_none_or(valid_scope)
}

fn valid_scope(scope: &str) -> bool {
    let mut chars = scope.chars();
    match chars.next() {
        Some(ch) if ch.is_ascii_lowercase() || ch.is_ascii_digit() => {}
        _ => return false,
    }

    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-'))
}

fn title_description(title: &str) -> Option<&str> {
    title
        .split_once(": ")
        .map(|(_prefix, description)| description)
}

fn title_has_issue_reference(title: &str) -> bool {
    let Some(description) = title_description(title) else {
        return false;
    };

    let mut chars = description.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '#' && chars.peek().is_some_and(|next| next.is_ascii_digit()) {
            return true;
        }
    }
    false
}

/// 在 `text` 中查找第一个「`pattern` 紧跟数字」的字节区间。
fn find_pattern_byte_range(text: &str, pattern: &str) -> Option<(usize, usize)> {
    let mut search = 0;
    while let Some(offset) = text[search..].find(pattern) {
        let start = search + offset;
        let end = start + pattern.len();
        let followed_by_digits = text[end..]
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .count();
        if followed_by_digits > 0 {
            return Some((start, end + followed_by_digits));
        }
        search = end;
    }
    None
}
