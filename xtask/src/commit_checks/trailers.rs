//! 提交消息 trailer 与破坏性变更规则。
//!
//! 覆盖 `BREAKING CHANGE:`、`Refs:` / `Closes:`、受控键规范写法、未识别受控字段、
//! AI 署名禁令、成对的 `Harness:` / `Model:` 注册表校验以及可选的 `Agent-Run:` 运行引用
//! 校验；所有规则只消费 [`CommitDocument`]，直接通过 `doc.diagnostic_at(...)` 生成定位诊断。

use crate::diagnostics::Diagnostic;

use super::commit_harnesses;
use super::commit_models;
use super::document::{CommitDocument, GitTrailer, RawKeyedLine};
use super::title::title_has_breaking_bang;

// 显示名与邮箱 local-part 按 ASCII 词边界匹配；不匹配域名，避免误伤 `@openai.com` 等人类地址（#933）。
const AI_TOOL_COAUTHOR_TOKENS: &[&str] = &["cursor", "claude", "codex", "copilot"];
const AI_TOOL_COAUTHOR_EMAILS: &[&str] = &[
    "noreply@anthropic.com",
    "noreply@openai.com",
    "cursoragent@cursor.com",
];
const AI_COAUTHOR_REWRITE_HINT: &str = "`Co-authored-by` 不得标注 AI 工具或模型。请删除该行，并在空行后的 trailer 段成对写入 `Harness: <执行框架的已登记规范 ID>` 和 `Model: <实际模型>`";
const AI_MADE_WITH_REWRITE_HINT: &str = "`Made-with:` 不得标注 AI 工具。请删除该行，并在空行后的 trailer 段成对写入 `Harness: <执行框架的已登记规范 ID>` 和 `Model: <实际模型>`";

/// 校验破坏性变更与全部 trailer 规则。
pub(crate) fn trailer_diagnostics(
    doc: &CommitDocument,
    dependabot_exempt: bool,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    let has_breaking_bang = title_has_breaking_bang(doc.title());
    let breaking_count = breaking_change_footer_count(doc);
    let has_breaking_change_footer = breaking_count > 0;

    if has_breaking_bang && !has_breaking_change_footer {
        diagnostics.push(Diagnostic::plain(
            "标题包含 `!` 时必须提供 `BREAKING CHANGE: ` footer",
        ));
    }
    if has_breaking_change_footer && !has_breaking_bang {
        diagnostics.push(Diagnostic::plain(
            "`BREAKING CHANGE: ` footer 必须与标题 `!` 同时使用",
        ));
    }
    if has_breaking_change_footer && !has_single_valid_breaking_change_footer(doc, breaking_count) {
        diagnostics.push(Diagnostic::plain(
            "`BREAKING CHANGE: ` footer 格式不正确，必须在 Git trailer 段之前提供单行非空说明，并与该段空一行",
        ));
    }

    diagnostics.extend(issue_footer_errors(doc, dependabot_exempt));
    diagnostics.extend(canonical_trailer_errors(doc));
    diagnostics.extend(unrecognized_controlled_trailers(doc));
    diagnostics.extend(ai_attribution_errors(doc));
    diagnostics
}

fn breaking_change_footer_count(doc: &CommitDocument) -> usize {
    doc.lines()
        .into_iter()
        .filter(|line| line.starts_with("BREAKING CHANGE:"))
        .count()
}

fn has_single_valid_breaking_change_footer(doc: &CommitDocument, breaking_count: usize) -> bool {
    let lines = doc.lines();
    let Some((last_non_empty_index, _)) = doc.last_non_empty_line() else {
        return false;
    };
    let Some(breaking_index) = lines
        .iter()
        .position(|line| line.starts_with("BREAKING CHANGE:"))
    else {
        return false;
    };

    breaking_count == 1
        && valid_breaking_change_footer_line(lines[breaking_index])
        && breaking_index < last_non_empty_index
        && git_trailer_block_follows_breaking(doc, &lines, breaking_index)
}

fn git_trailer_block_follows_breaking(
    doc: &CommitDocument,
    lines: &[&str],
    breaking_index: usize,
) -> bool {
    let trailers = doc.git_trailers();
    let Some(trailer_block) = doc.trailer_block() else {
        return false;
    };
    let block_start = *trailer_block.start();
    let last_index = *trailer_block.end();
    if trailers.is_empty() || breaking_index >= last_index {
        return false;
    }
    if block_start <= breaking_index
        || !lines[breaking_index + 1..block_start]
            .iter()
            .all(|line| line.trim().is_empty())
    {
        return false;
    }
    let paragraph = lines[block_start..=last_index]
        .iter()
        .copied()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    let rendered = trailers
        .iter()
        .map(GitTrailer::rendered)
        .collect::<Vec<_>>();
    paragraph.len() == rendered.len()
        && paragraph
            .iter()
            .zip(&rendered)
            .all(|(line, rendered)| *line == rendered)
}

fn valid_breaking_change_footer_line(line: &str) -> bool {
    line.strip_prefix("BREAKING CHANGE: ")
        .is_some_and(|description| !description.trim().is_empty())
}

fn issue_footer_errors(doc: &CommitDocument, exempt_missing: bool) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    let trailers = doc.git_trailers();
    let last_line = doc.last_non_empty_line().map(|(_, text)| text);
    let issue_position = trailers
        .iter()
        .rposition(|trailer| is_issue_trailer_key(&trailer.key));
    let Some(issue_position) = issue_position else {
        errors.extend(missing_issue_footer_errors(doc, exempt_missing));
        return errors;
    };
    let trailer = &trailers[issue_position];
    if issue_position + 1 != trailers.len() {
        errors.push(doc.diagnostic_at(
            trailer.line,
            "`Refs:` / `Closes:` footer 必须是提交信息最后一个非空行",
            None,
        ));
    }
    if !valid_parsed_issue_footer(trailer) {
        errors.push(doc.diagnostic_at(
            trailer.line,
            "`Refs:` / `Closes:` footer 格式不正确，应使用 `Refs: #<id>`、`Refs: pending, <reason>` 或 `Closes: #<id>`",
            trailer.spans.map(|spans| spans.value),
        ));
    }
    let rendered = trailer.rendered();
    if doc.lines().contains(&rendered.as_str()) && last_line != Some(rendered.as_str()) {
        errors.push(doc.diagnostic_at(
            trailer.line,
            "`Refs:` / `Closes:` footer 必须是提交信息最后一个非空行",
            None,
        ));
    }
    errors
}

fn canonical_trailer_errors(doc: &CommitDocument) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    let lines = doc.lines();
    for trailer in doc.git_trailers() {
        if let Some(expected) = required_trailer_key(&trailer.key)
            && trailer.key != expected
        {
            errors.push(doc.diagnostic_at(
                trailer.line,
                format!("`{expected}:` 键名大小写必须精确"),
                trailer.spans.map(|spans| spans.key),
            ));
            continue;
        }
        let rendered = trailer.rendered();
        if !lines.contains(&rendered.as_str()) {
            errors.push(doc.diagnostic_at(
                trailer.line,
                format!(
                    "`{}` 的写法不规范。请写成单行 `{rendered}`：冒号必须紧跟键名，行首不能缩进，取值不能折行",
                    trailer.key
                ),
                trailer.spans.map(|spans| spans.value),
            ));
        }
    }
    errors
}

fn missing_issue_footer_errors(doc: &CommitDocument, exempt_missing: bool) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    let git_saw_issue_key = doc.git_trailers().iter().any(|trailer| {
        trailer.key.eq_ignore_ascii_case("Refs") || trailer.key.eq_ignore_ascii_case("Closes")
    });
    let candidates: Vec<&RawKeyedLine> = doc
        .raw_keyed_lines()
        .iter()
        .filter(|line| is_issue_trailer_key_loose(&line.key))
        .collect();
    if candidates.is_empty() && !git_saw_issue_key {
        if !exempt_missing {
            errors.push(Diagnostic::plain("缺少 `Refs:` 或 `Closes:` footer"));
            let text = doc.text();
            if text.contains("Refs")
                || text.contains("Closes")
                || text.contains("Harness")
                || text.contains("Agent-Run")
            {
                errors.push(Diagnostic::plain(unparsed_trailer_hint()));
            }
        }
        return errors;
    }
    if git_saw_issue_key {
        return errors;
    }

    let block_candidates: Vec<&RawKeyedLine> = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.in_trailer_block)
        .collect();
    if candidate_footer_is_not_last(doc, &candidates) {
        let position_line = block_candidates.last().map(|candidate| candidate.line);
        errors.push(doc.diagnostic_at(
            position_line,
            "`Refs:` / `Closes:` footer 必须是提交信息最后一个非空行",
            None,
        ));
    }
    let value_candidates: &[&RawKeyedLine] = if block_candidates.is_empty() {
        &candidates
    } else {
        &block_candidates
    };
    for candidate in value_candidates
        .iter()
        .copied()
        .filter(|candidate| !candidate_footer_value_is_valid(candidate))
    {
        errors.push(doc.diagnostic_at(
            Some(candidate.line),
            "`Refs:` / `Closes:` footer 格式不正确，应使用 `Refs: #<id>`、`Refs: pending, <reason>` 或 `Closes: #<id>`",
            Some(candidate.spans.value),
        ));
    }
    errors.push(Diagnostic::plain(unparsed_trailer_hint()));
    errors
}

fn unrecognized_controlled_trailers(doc: &CommitDocument) -> Vec<Diagnostic> {
    let mut rendered = doc
        .git_trailers()
        .iter()
        .map(GitTrailer::rendered)
        .collect::<Vec<_>>();
    let mut errors = Vec::new();
    let mut saw_ai_coauthor = false;
    let mut saw_ai_made_with = false;
    // 从尾部反向遍历以匹配 Git 的 trailer 段识别顺序；行号直接取自 CommitDocument。
    for keyed in doc.raw_keyed_lines().iter().rev() {
        if !is_attribution_key(&keyed.key) {
            continue;
        }
        let source_line = doc.line(keyed.line).unwrap_or_default();
        if let Some(position) = rendered.iter().rposition(|item| item == source_line) {
            rendered.remove(position);
            continue;
        }
        if keyed.key == "Co-authored-by" && is_ai_tool_coauthor(&keyed.value) {
            saw_ai_coauthor = true;
        } else if keyed.key == "Made-with" && contains_ai_tool_token(&keyed.value) {
            saw_ai_made_with = true;
        }
        errors.push(doc.diagnostic_at(
            Some(keyed.line),
            format!(
                "`{}:` 没有被 Git 认成 trailer。它必须位于末尾 trailer 段：段前必须有空行，中间不能空行，行首不能缩进，取值不能折行",
                keyed.key
            ),
            None,
        ));
    }
    if saw_ai_coauthor {
        errors.push(Diagnostic::plain(AI_COAUTHOR_REWRITE_HINT));
    }
    if saw_ai_made_with {
        errors.push(Diagnostic::plain(AI_MADE_WITH_REWRITE_HINT));
    }
    errors
}

fn ai_attribution_errors(doc: &CommitDocument) -> Vec<Diagnostic> {
    let trailers = doc.git_trailers();
    let mut errors = Vec::new();
    if let Some(trailer) = trailers.iter().find(|trailer| {
        trailer.key.eq_ignore_ascii_case("Co-authored-by") && is_ai_tool_coauthor(&trailer.value)
    }) {
        errors.push(doc.diagnostic_at(
            trailer.line,
            AI_COAUTHOR_REWRITE_HINT,
            trailer.spans.map(|spans| spans.line),
        ));
    }
    if let Some(trailer) = trailers.iter().find(|trailer| {
        trailer.key.eq_ignore_ascii_case("Made-with") && contains_ai_tool_token(&trailer.value)
    }) {
        errors.push(doc.diagnostic_at(
            trailer.line,
            AI_MADE_WITH_REWRITE_HINT,
            trailer.spans.map(|spans| spans.line),
        ));
    }
    errors.extend(harness_model_errors(doc));
    errors.extend(agent_run_errors(doc));
    errors
}

fn harness_model_errors(doc: &CommitDocument) -> Vec<Diagnostic> {
    let trailers = doc.git_trailers();
    let harness = trailer_positions(trailers, "Harness");
    let model = trailer_positions(trailers, "Model");
    let mut errors = Vec::new();
    let line_of = |positions: &[usize]| -> Option<usize> {
        positions.first().and_then(|index| trailers[*index].line)
    };

    if harness.len() > 1 {
        errors.push(doc.diagnostic_at(line_of(&harness), "`Harness:` 只能出现一次", None));
    }
    if model.len() > 1 {
        errors.push(doc.diagnostic_at(line_of(&model), "`Model:` 只能出现一次", None));
    }
    if harness.is_empty() != model.is_empty() {
        errors.push(doc.diagnostic_at(
            line_of(&harness).or_else(|| line_of(&model)),
            "`Harness:` 与 `Model:` 必须成对出现",
            None,
        ));
    }
    if harness.len() == 1 && model.len() == 1 && model[0] != harness[0] + 1 {
        errors.push(doc.diagnostic_at(
            trailers[model[0]].line,
            "`Harness:` 必须紧邻写在 `Model:` 的前一行",
            None,
        ));
    }
    for (key, positions) in [("Harness", &harness), ("Model", &model)] {
        if let Some(position) = positions
            .iter()
            .find(|index| trailers[**index].value.is_empty())
        {
            errors.push(doc.diagnostic_at(
                trailers[*position].line,
                format!("`{key}:` 必须写成 `{key}: <非空取值>`"),
                None,
            ));
        }
    }
    if let [position] = harness.as_slice()
        && !trailers[*position].value.is_empty()
        && let Err(error) = commit_harnesses::validate_harness_id(&trailers[*position].value)
    {
        errors.push(doc.diagnostic_at(
            trailers[*position].line,
            error,
            trailers[*position].spans.map(|spans| spans.value),
        ));
    }
    if let [position] = model.as_slice()
        && !trailers[*position].value.is_empty()
        && let Err(error) = commit_models::validate_model_id(&trailers[*position].value)
    {
        errors.push(doc.diagnostic_at(
            trailers[*position].line,
            error,
            trailers[*position].spans.map(|spans| spans.value),
        ));
    }
    if let Some(footer) = trailers
        .iter()
        .rposition(|trailer| is_issue_trailer_key(&trailer.key))
        && let Some(position) = harness
            .iter()
            .chain(model.iter())
            .find(|index| **index > footer)
    {
        errors.push(doc.diagnostic_at(
            trailers[*position].line,
            "`Harness:` / `Model:` 必须位于 `Refs:` / `Closes:` 之前",
            None,
        ));
    }
    errors
}

fn agent_run_errors(doc: &CommitDocument) -> Vec<Diagnostic> {
    let trailers = doc.git_trailers();
    let agent_runs = trailer_positions(trailers, "Agent-Run");
    if agent_runs.is_empty() {
        return Vec::new();
    }

    let harness = trailer_positions(trailers, "Harness");
    let model = trailer_positions(trailers, "Model");
    let mut errors = Vec::new();
    let first_line = agent_runs.first().and_then(|index| trailers[*index].line);

    if agent_runs.len() > 1 {
        errors.push(doc.diagnostic_at(first_line, "`Agent-Run:` 只能出现一次", None));
    }
    if harness.is_empty() || model.is_empty() {
        errors.push(doc.diagnostic_at(
            first_line,
            "`Agent-Run:` 仅在存在成对 `Harness:` 与 `Model:` 时允许出现",
            None,
        ));
    }
    if model.len() == 1 && agent_runs.len() == 1 {
        let adjacent_in_trailers = agent_runs[0] == model[0] + 1;
        let adjacent_in_source = match (trailers[model[0]].line, trailers[agent_runs[0]].line) {
            (Some(model_line), Some(agent_run_line)) => agent_run_line == model_line + 1,
            _ => false,
        };
        if !adjacent_in_trailers || !adjacent_in_source {
            errors.push(doc.diagnostic_at(
                trailers[agent_runs[0]].line,
                "`Agent-Run:` 必须紧跟在 `Model:` 的下一行",
                None,
            ));
        }
    }
    if let Some(position) = agent_runs
        .iter()
        .find(|index| trailers[**index].value.is_empty())
    {
        errors.push(doc.diagnostic_at(
            trailers[*position].line,
            "`Agent-Run:` 必须写成 `Agent-Run: <run_id>`",
            None,
        ));
    }
    if let [position] = agent_runs.as_slice()
        && !trailers[*position].value.is_empty()
        && let Err(error) = validate_agent_run_id(&trailers[*position].value)
    {
        errors.push(doc.diagnostic_at(
            trailers[*position].line,
            error,
            trailers[*position].spans.map(|spans| spans.value),
        ));
    }
    if let Some(footer) = trailers
        .iter()
        .rposition(|trailer| is_issue_trailer_key(&trailer.key))
        && let Some(position) = agent_runs.iter().find(|index| **index > footer)
    {
        errors.push(doc.diagnostic_at(
            trailers[*position].line,
            "`Agent-Run:` 必须位于 `Refs:` / `Closes:` 之前",
            None,
        ));
    }
    errors
}

fn validate_agent_run_id(value: &str) -> Result<(), String> {
    const PREFIX: &str = "run_";
    const ULID_LEN: usize = 26;
    const TOTAL_LEN: usize = PREFIX.len() + ULID_LEN;

    let Some(ulid) = value.strip_prefix(PREFIX) else {
        return Err(
            "无效的 `Agent-Run:` 取值：必须以 `run_` 开头，格式为 `run_<26 位小写 Crockford Base32 ULID>`"
                .to_string(),
        );
    };
    if ulid.len() != ULID_LEN {
        return Err(format!(
            "无效的 `Agent-Run:` 取值：总长度必须为 {TOTAL_LEN} 个 ASCII 字节（`run_` 加 {ULID_LEN} 位 ULID，当前 {} 字节）",
            value.len()
        ));
    }
    if !ulid.bytes().all(is_lowercase_crockford_base32) {
        return Err(
            "无效的 `Agent-Run:` 取值：主体仅允许小写 Crockford Base32 字符（`0-9`、`a-z` 不含 `i`、`l`、`o`、`u`）"
                .to_string(),
        );
    }
    if !matches!(ulid.as_bytes()[0], b'0'..=b'7') {
        return Err(
            "无效的 `Agent-Run:` 取值：ULID 首字符必须为 `0`–`7`（不得超过 128 位上界）"
                .to_string(),
        );
    }
    Ok(())
}

fn is_lowercase_crockford_base32(byte: u8) -> bool {
    matches!(
        byte,
        b'0'..=b'9' | b'a'..=b'h' | b'j'..=b'k' | b'm'..=b'n' | b'p'..=b't' | b'v'..=b'z'
    )
}

fn candidate_footer_is_not_last(doc: &CommitDocument, candidates: &[&RawKeyedLine]) -> bool {
    let Some((last_index, _)) = doc.last_non_empty_line() else {
        return false;
    };
    let last_line = last_index + 1;
    candidates
        .iter()
        .any(|candidate| candidate.line < last_line)
        && !candidates
            .iter()
            .any(|candidate| candidate.line == last_line)
}

fn candidate_footer_value_is_valid(line: &RawKeyedLine) -> bool {
    if line.key.eq_ignore_ascii_case("Refs") {
        valid_issue_reference(&line.value) || valid_pending_reason(&line.value)
    } else {
        valid_issue_reference(&line.value)
    }
}

fn valid_parsed_issue_footer(trailer: &GitTrailer) -> bool {
    match trailer.key.as_str() {
        "Refs" => valid_issue_reference(&trailer.value) || valid_pending_reason(&trailer.value),
        "Closes" => valid_issue_reference(&trailer.value),
        _ => false,
    }
}

fn unparsed_trailer_hint() -> String {
    "Git 没有把提交末尾认成 trailer 段。trailer 段之前必须有空行，行首不能缩进，取值不能折行，`BREAKING CHANGE:` 不能写进同一段。".to_string()
}

fn required_trailer_key(key: &str) -> Option<&'static str> {
    match key.to_ascii_lowercase().as_str() {
        "harness" => Some("Harness"),
        "model" => Some("Model"),
        "agent-run" => Some("Agent-Run"),
        "refs" => Some("Refs"),
        "closes" => Some("Closes"),
        _ => None,
    }
}

fn is_issue_trailer_key(key: &str) -> bool {
    key == "Refs" || key == "Closes"
}

fn is_issue_trailer_key_loose(key: &str) -> bool {
    key.eq_ignore_ascii_case("Refs") || key.eq_ignore_ascii_case("Closes")
}

fn is_attribution_key(key: &str) -> bool {
    matches!(
        key,
        "Harness" | "Model" | "Agent-Run" | "Co-authored-by" | "Made-with"
    )
}

fn trailer_positions(trailers: &[GitTrailer], key: &str) -> Vec<usize> {
    trailers
        .iter()
        .enumerate()
        .filter(|(_, trailer)| trailer.key.eq_ignore_ascii_case(key))
        .map(|(index, _)| index)
        .collect()
}

fn valid_issue_reference(value: &str) -> bool {
    value
        .strip_prefix('#')
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()))
}

fn valid_pending_reason(value: &str) -> bool {
    value
        .strip_prefix("pending, ")
        .is_some_and(|reason| !reason.trim().is_empty())
}

fn is_ai_tool_coauthor(value: &str) -> bool {
    let (name, email) = split_coauthor(value);
    if let Some(email) = email
        && (AI_TOOL_COAUTHOR_EMAILS
            .iter()
            .any(|candidate| email.eq_ignore_ascii_case(candidate))
            || contains_ai_tool_token(email_local_part(email)))
    {
        return true;
    }
    contains_ai_tool_token(name)
}

fn split_coauthor(value: &str) -> (&str, Option<&str>) {
    let value = value.trim();
    if let Some((name, rest)) = value.split_once('<') {
        let email = match rest.split_once('>') {
            Some((email, _)) => email.trim(),
            None => rest.trim(),
        };
        let email = if email.is_empty() { None } else { Some(email) };
        return (name.trim(), email);
    }
    if value.contains('@') && !value.contains(char::is_whitespace) {
        return ("", Some(value));
    }
    (value, None)
}

fn email_local_part(email: &str) -> &str {
    email
        .split_once('@')
        .map(|(local, _)| local)
        .unwrap_or(email)
}

fn contains_ai_tool_token(value: &str) -> bool {
    value
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .any(|token| {
            AI_TOOL_COAUTHOR_TOKENS
                .iter()
                .any(|tool| token.eq_ignore_ascii_case(tool))
        })
}
