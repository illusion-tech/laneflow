//! 提交信息校验 Conventional Commits 标题、Refs/Closes、破坏性变更说明和成对的 Harness/Model。
//! Harness 和 Model 只接受已登记的规范 ID。trailer 身份由 `git interpret-trailers --parse --no-divider`
//! 确定；原文用于拒绝不规范写法。禁止使用 AI 工具署名 trailer。

use std::borrow::Cow;
use std::env;
use std::io::Write;
use std::ops::RangeInclusive;
use std::process::Command;
use std::process::Stdio;

use crate::commit_body;
use crate::markdown_tables::display_width;

const ALLOWED_TYPES: &[&str] = &[
    "feat", "fix", "docs", "test", "refactor", "perf", "build", "ci", "chore", "revert",
];

// 标题 description 按 Unicode 字符计的上限；不引入东亚宽度表，按字符计数已达意。
const MAX_TITLE_DESCRIPTION_CHARS: usize = 40;

const DEPENDABOT_AUTHOR_NAME: &str = "dependabot[bot]";
const DEPENDABOT_AUTHOR_EMAIL: &str = "49699333+dependabot[bot]@users.noreply.github.com";

// 显示名与邮箱 local-part 按 ASCII 词边界匹配；不匹配域名，避免误伤 `@openai.com` 等人类地址（#933）。
const AI_TOOL_COAUTHOR_TOKENS: &[&str] = &["cursor", "claude", "codex", "copilot"];
const AI_TOOL_COAUTHOR_EMAILS: &[&str] = &[
    "noreply@anthropic.com",
    "noreply@openai.com",
    "cursoragent@cursor.com",
];
const AI_COAUTHOR_REWRITE_HINT: &str = "`Co-authored-by` 不得标注 AI 工具或模型。请删除该行，并在空行后的 trailer 段成对写入 `Harness: <执行框架的已登记规范 ID>` 和 `Model: <实际模型>`";
const AI_MADE_WITH_REWRITE_HINT: &str = "`Made-with:` 不得标注 AI 工具。请删除该行，并在空行后的 trailer 段成对写入 `Harness: <执行框架的已登记规范 ID>` 和 `Model: <实际模型>`";

/// 读取并校验单个 commit message 文件（commit-msg 钩子入口）：归一化换行，剥离 Git 注释行与
/// 剪刀线之后的内容，按合同校验。**不修改文件**——折行由提交者自行完成，这里只给诊断。
pub(crate) fn check_commit_message_file(path: &str) -> Result<(), String> {
    let message = std::fs::read_to_string(path)
        .map_err(|err| format!("无法读取 commit message 文件 `{path}`: {err}"))?;
    let message = normalize_commit_message_line_endings(&message);
    let (message, line_mapping) = strip_commit_message_comments(&message);
    let diagnostics = to_source_lines(validate_message_diagnostics(&message, false), &line_mapping);

    if diagnostics.is_empty() {
        println!("已校验 commit message 文件: {path}");
        Ok(())
    } else {
        Err(render_diagnostics(&diagnostics))
    }
}

fn normalize_commit_message_line_endings(message: &str) -> Cow<'_, str> {
    if !message.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(message);
    }

    Cow::Owned(message.replace("\r\n", "\n").replace('\r', "\n"))
}

/// 剥离注释行后的文本，以及「清洗后行号 → 原文件行号」映射（均为 1 起始）。
/// 保留原文件坐标，诊断才能指到用户实际要改的那一行。
fn strip_commit_message_comments(message: &str) -> (String, Vec<usize>) {
    let mut kept = Vec::new();
    let mut mapping = Vec::new();
    for (index, line) in commit_body::before_scissors(message).lines().enumerate() {
        if commit_body::is_comment_line(line) {
            continue;
        }
        kept.push(line);
        mapping.push(index + 1);
    }
    (kept.join("\n"), mapping)
}

/// 把诊断行号从清洗后坐标换算回原文件坐标。
fn to_source_lines(diagnostics: Vec<Diagnostic>, mapping: &[usize]) -> Vec<Diagnostic> {
    diagnostics
        .into_iter()
        .map(|mut diagnostic| {
            if let Some(line) = diagnostic.line {
                diagnostic.line = mapping.get(line - 1).copied();
            }
            diagnostic
        })
        .collect()
}

/// 校验提交范围内全部非 merge commit 的 message；范围取显式 rev-range，缺省时从 CI 的 GitHub event 环境变量推导。
pub(crate) fn check_commit_messages(explicit_range: Option<&str>) -> Result<(), String> {
    let commit_range = match explicit_range {
        Some(commit_range) => commit_range.to_string(),
        None => commit_range_from_env()?,
    };

    let commits = commit_hashes(&commit_range)?;
    if commits.is_empty() {
        println!("提交范围内没有非 merge commit: {commit_range}");
        return Ok(());
    }

    let mut errors = Vec::new();
    for commit_hash in &commits {
        let message = git(["log", "-1", "--format=%B", commit_hash])?;
        let author_name = git(["log", "-1", "--format=%an", commit_hash])?;
        let author_email = git(["log", "-1", "--format=%ae", commit_hash])?;
        errors.extend(commit_message_errors(
            commit_hash,
            author_name.trim(),
            author_email.trim(),
            &message,
        ));
    }

    if errors.is_empty() {
        println!(
            "已校验 {} 个 commit message，范围: {}",
            commits.len(),
            commit_range
        );
        Ok(())
    } else {
        Err(format_errors(errors))
    }
}

fn format_errors(errors: Vec<String>) -> String {
    let mut output = String::from("Commit message 校验失败:");
    for error in errors {
        output.push_str("\n- ");
        output.push_str(&error);
    }
    output
}

/// 一条诊断：优先给出 rustc 风格定位（行号 + 原文 + 标记），无定位信息时退化为纯文本。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Diagnostic {
    message: String,
    line: Option<usize>,
    source: Option<String>,
    span: Option<(usize, usize)>,
    note: Option<String>,
}

/// 以 rustc 风格渲染诊断：`--> 第 N 行`、原文、指向问题位置的标记与补充说明。
/// gutter 按最大行号宽度对齐，避免两位数行号把标记挤偏。
fn render_diagnostics(diagnostics: &[Diagnostic]) -> String {
    let gutter = diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.line)
        .map(|line| line.to_string().len())
        .max()
        .unwrap_or(1);
    let pad = |n: usize| " ".repeat(gutter - n);

    let mut output = String::from("Commit message 校验失败：");
    for diagnostic in diagnostics {
        output.push('\n');
        match (diagnostic.line, diagnostic.source.as_deref()) {
            (Some(line), Some(source)) => {
                output.push_str(&format!("\n  --> 第 {line} 行: {}", diagnostic.message));
                output.push_str(&format!(
                    "\n  {}{} | {source}",
                    line,
                    pad(line.to_string().len())
                ));
                if let Some((start, end)) =
                    diagnostic.span.filter(|&(s, e)| source.get(s..e).is_some())
                {
                    // 前导空白按显示宽度计，保证中文原文下标记与问题位置对齐。
                    let lead_width = display_width(&source[..start]);
                    let span_width = display_width(&source[start..end]);
                    let caret = "^".repeat(span_width.max(1));
                    output.push_str(&format!(
                        "\n  {} | {}{}",
                        " ".repeat(gutter),
                        " ".repeat(lead_width),
                        caret
                    ));
                }
                if let Some(note) = &diagnostic.note {
                    output.push_str(&format!("\n  {} = 提示: {}", " ".repeat(gutter), note));
                }
            }
            _ => {
                output.push_str(&format!("\n- {}", diagnostic.message));
            }
        }
    }
    output.push('\n');
    output
}

struct GitTrailer {
    key: String,
    value: String,
    /// 该 trailer 在提交信息中的行号（1 起始），供诊断定位。
    line: usize,
}

fn rendered_trailer(trailer: &GitTrailer) -> String {
    format!("{}: {}", trailer.key, trailer.value)
}

fn title_has_breaking_bang(title: &str) -> bool {
    title
        .split_once(": ")
        .is_some_and(|(prefix, _description)| prefix.ends_with('!'))
}

fn valid_conventional_title(title: &str) -> bool {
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

fn has_single_valid_breaking_change_footer(message: &str, trailers: &[GitTrailer]) -> bool {
    let lines = message.lines().collect::<Vec<_>>();
    let Some(last_non_empty_index) = lines.iter().rposition(|line| !line.trim().is_empty()) else {
        return false;
    };
    let Some(breaking_index) = lines
        .iter()
        .position(|line| line.starts_with("BREAKING CHANGE:"))
    else {
        return false;
    };

    breaking_change_footer_count(message) == 1
        && valid_breaking_change_footer_line(lines[breaking_index])
        && breaking_index < last_non_empty_index
        && git_trailer_block_follows_breaking(
            &lines,
            breaking_index,
            last_non_empty_index,
            trailers,
        )
}

fn git_trailer_block_follows_breaking(
    lines: &[&str],
    breaking_index: usize,
    last_index: usize,
    trailers: &[GitTrailer],
) -> bool {
    if trailers.is_empty() || breaking_index >= last_index {
        return false;
    }
    let mut block_start = last_index;
    while block_start > 0 && !lines[block_start - 1].trim().is_empty() {
        block_start -= 1;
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
        .map(|trailer| format!("{}: {}", trailer.key, trailer.value))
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

fn breaking_change_footer_count(message: &str) -> usize {
    message
        .lines()
        .filter(|line| line.starts_with("BREAKING CHANGE:"))
        .count()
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

fn candidate_footer_is_not_last(message: &str) -> bool {
    let lines = message
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    let Some((last, earlier)) = lines.split_last() else {
        return false;
    };
    earlier
        .iter()
        .any(|line| is_issue_footer_candidate_line(line))
        && !is_issue_footer_candidate_line(last)
}

fn candidate_footer_value_is_valid(line: &RawKeyedLine) -> bool {
    if line.key.eq_ignore_ascii_case("Refs") {
        valid_issue_reference(&line.value) || valid_pending_reason(&line.value)
    } else {
        valid_issue_reference(&line.value)
    }
}

fn git_parsed_trailers(message: &str) -> Result<Vec<GitTrailer>, String> {
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "trailer.separators=:",
            "interpret-trailers",
            "--parse",
            "--no-divider",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    isolate_git_config(&mut command);
    let mut child = command
        .spawn()
        .map_err(|err| format!("无法运行 git interpret-trailers: {err}"))?;
    child
        .stdin
        .take()
        .ok_or("git interpret-trailers 缺少 stdin")?
        .write_all(message.as_bytes())
        .map_err(|err| format!("无法把 commit message 传给 git interpret-trailers: {err}"))?;
    let output = child
        .wait_with_output()
        .map_err(|err| format!("git interpret-trailers 失败: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git interpret-trailers 失败: {}", stderr.trim()));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|err| format!("git interpret-trailers 输出不是 UTF-8: {err}"))?;
    // `--parse` 输出与原文 trailer 段内的字段一一对应但丢掉了位置。只在**末尾
    // trailer 段**内按 `(key, value)` 顺序配对，且每个实例只消费一次——否则正文或
    // 代码块里的同值示例会抢占真正 footer 的位置。配不上就不给行号，不猜。
    let source_lines: Vec<&str> = message.lines().collect();
    let Some(trailer_range) = trailer_block_range(&source_lines) else {
        return Ok(Vec::new());
    };
    let mut used = vec![false; source_lines.len()];
    let mut trailers = Vec::new();
    for parsed in stdout
        .lines()
        .filter_map(|line| parse_git_trailer_line(line, 0))
    {
        let mut matched = None;
        for index in trailer_range.clone() {
            if used[index] {
                continue;
            }
            let Some((key, value)) = source_lines[index].split_once(':') else {
                continue;
            };
            if key.trim() == parsed.key && value.trim() == parsed.value {
                matched = Some(index);
                used[index] = true;
                break;
            }
        }
        trailers.push(GitTrailer {
            key: parsed.key,
            value: parsed.value,
            line: matched.map_or(0, |index| index + 1),
        });
    }
    Ok(trailers)
}

/// 末尾 trailer 段的行号区间（闭区间）：最后一段非空行组成的连续块。
/// 段前必须有空行，因此首行不算 trailer 段。
/// 末尾 trailer 段的行号区间（闭区间，含 `last`）。段前必须有空行，首行不算。
fn trailer_block_range(lines: &[&str]) -> Option<RangeInclusive<usize>> {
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

fn is_issue_footer_candidate_line(line: &str) -> bool {
    raw_keyed_line(line).is_some_and(|keyed| is_issue_trailer_key_loose(&keyed.key))
}

fn is_issue_trailer_key(key: &str) -> bool {
    key == "Refs" || key == "Closes"
}

fn is_issue_trailer_key_loose(key: &str) -> bool {
    key.eq_ignore_ascii_case("Refs") || key.eq_ignore_ascii_case("Closes")
}

fn isolate_git_config(command: &mut Command) {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_config_path())
        .env("GIT_CONFIG_SYSTEM", null_config_path())
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS");
    for key in std::env::vars().map(|(key, _)| key) {
        if key.starts_with("GIT_CONFIG_KEY_") || key.starts_with("GIT_CONFIG_VALUE_") {
            command.env_remove(key);
        }
    }
}

fn null_config_path() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

fn parse_git_trailer_line(line: &str, line_number: usize) -> Option<GitTrailer> {
    let (key, value) = line.split_once(':')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    Some(GitTrailer {
        key: key.to_string(),
        value: value.trim().to_string(),
        line: line_number,
    })
}

fn unparsed_trailer_hint() -> String {
    "Git 没有把提交末尾认成 trailer 段。trailer 段之前必须有空行，行首不能缩进，取值不能折行，`BREAKING CHANGE:` 不能写进同一段。".to_string()
}

fn valid_parsed_issue_footer(trailer: &GitTrailer) -> bool {
    match trailer.key.as_str() {
        "Refs" => valid_issue_reference(&trailer.value) || valid_pending_reason(&trailer.value),
        "Closes" => valid_issue_reference(&trailer.value),
        _ => false,
    }
}

fn is_allowed_dependabot_commit(author_name: &str, author_email: &str, message: &str) -> bool {
    if author_name != DEPENDABOT_AUTHOR_NAME || author_email != DEPENDABOT_AUTHOR_EMAIL {
        return false;
    }

    let message = normalize_commit_message_line_endings(message);
    let title = message.lines().next().unwrap_or_default();
    title.starts_with("build(deps): ")
        && valid_conventional_title(title)
        && !title_has_breaking_bang(title)
}

fn commit_range_from_env() -> Result<String, String> {
    let event_payload = github_event_payload();
    let event_name = env::var("GITHUB_EVENT_NAME").ok();
    let base_ref = env::var("GITHUB_BASE_REF").ok();
    let github_sha = env::var("GITHUB_SHA").ok();

    commit_range_from_event(
        event_name.as_deref(),
        base_ref.as_deref(),
        github_sha.as_deref(),
        event_payload.as_deref(),
    )
}

fn commit_range_from_event(
    event_name: Option<&str>,
    base_ref: Option<&str>,
    github_sha: Option<&str>,
    event_payload: Option<&str>,
) -> Result<String, String> {
    match event_name {
        Some("pull_request") => {
            let base_ref =
                non_empty_value(base_ref).ok_or("pull_request 事件缺少 GITHUB_BASE_REF")?;
            Ok(format!("origin/{base_ref}..HEAD"))
        }
        Some("merge_group") => {
            let event = event_payload
                .and_then(merge_group_event_payload)
                .ok_or("merge_group 事件缺少合法的 GITHUB_EVENT_PATH payload")?;
            let base_sha = event
                .merge_group
                .base_sha
                .as_deref()
                .filter(|value| is_non_zero_value(value))
                .ok_or("merge_group 事件缺少非零 merge_group.base_sha")?;
            let head_sha = event
                .merge_group
                .head_sha
                .as_deref()
                .filter(|value| is_non_zero_value(value))
                .ok_or("merge_group 事件缺少非零 merge_group.head_sha")?;

            if let Some(github_sha) =
                non_empty_value(github_sha).filter(|value| is_non_zero_value(value))
                && github_sha != head_sha
            {
                return Err(format!(
                    "merge_group.head_sha `{head_sha}` 与 GITHUB_SHA `{github_sha}` 不一致"
                ));
            }

            Ok(format!("{base_sha}..{head_sha}"))
        }
        Some("push") => {
            let event = event_payload.and_then(push_event_payload);
            let after = event
                .as_ref()
                .and_then(|event| event.after.as_deref())
                .filter(|value| is_non_zero_value(value))
                .map(ToOwned::to_owned)
                .or_else(|| {
                    non_empty_value(github_sha)
                        .filter(|value| is_non_zero_value(value))
                        .map(ToOwned::to_owned)
                })
                .ok_or("push 事件缺少可用的 after 或 GITHUB_SHA，无法推导 commit range")?;

            match event.as_ref().and_then(|event| event.before.as_deref()) {
                Some(before) if is_non_zero_value(before) => Ok(format!("{before}..{after}")),
                _ => Ok(format!("{after}^!")),
            }
        }
        Some(event_name) => Err(format!(
            "不支持从 GitHub event `{event_name}` 自动推导 commit range，请显式传入 rev-range，例如: cargo run --locked -p xtask -- check-commit-messages origin/main..HEAD"
        )),
        None => Err(
            "非 CI 场景必须显式传入 commit rev-range，例如: cargo run --locked -p xtask -- check-commit-messages origin/main..HEAD"
                .to_string(),
        ),
    }
}

fn github_event_payload() -> Option<String> {
    let path = env::var("GITHUB_EVENT_PATH").ok()?;
    std::fs::read_to_string(path).ok()
}

#[derive(serde::Deserialize)]
struct PushEventPayload {
    before: Option<String>,
    after: Option<String>,
}

#[derive(serde::Deserialize)]
struct MergeGroupEventPayload {
    merge_group: MergeGroupPayload,
}

#[derive(serde::Deserialize)]
struct MergeGroupPayload {
    base_sha: Option<String>,
    head_sha: Option<String>,
}

fn push_event_payload(payload: &str) -> Option<PushEventPayload> {
    serde_json::from_str(payload).ok()
}

fn merge_group_event_payload(payload: &str) -> Option<MergeGroupEventPayload> {
    serde_json::from_str(payload).ok()
}

fn is_zero_oid(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch == '0')
}

fn is_non_zero_value(value: &str) -> bool {
    !value.trim().is_empty() && !is_zero_oid(value)
}

fn non_empty_value(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.trim().is_empty())
}

fn commit_hashes(commit_range: &str) -> Result<Vec<String>, String> {
    let output = git(["rev-list", "--no-merges", "--reverse", commit_range])?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn git<const N: usize>(args: [&str; N]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .output()
        .map_err(|err| format!("无法运行 git: {err}"))?;

    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|err| format!("git 输出不是 UTF-8: {err}"))
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("git 命令失败: {}", stderr.trim()))
    }
}

fn commit_message_errors(
    commit_hash: &str,
    author_name: &str,
    author_email: &str,
    message: &str,
) -> Vec<String> {
    let dependabot_exempt = is_allowed_dependabot_commit(author_name, author_email, message);
    let title = message.lines().next().unwrap_or_default();
    prefix_commit_errors(
        commit_hash,
        title,
        validate_message_diagnostics(message, dependabot_exempt),
    )
}

/// 测试用入口：按合同校验整条提交信息，一条诊断一行（不含原文与标记，便于断言）。
#[cfg(test)]
fn validate_message(commit_hash: &str, message: &str) -> Vec<String> {
    let title = message.lines().next().unwrap_or_default();
    let short_hash = commit_hash.chars().take(12).collect::<String>();
    validate_message_diagnostics(message, false)
        .into_iter()
        .map(|diagnostic| match diagnostic.line {
            Some(line) => format!("{short_hash} {title}: 第 {line} 行: {}", diagnostic.message),
            None => format!("{short_hash} {title}: {}", diagnostic.message),
        })
        .collect()
}

/// 全套提交信息规则的**唯一实现**，返回带定位的诊断。hook 与 CI 共用：
/// hook 直接渲染，CI 从同一份结果投影出带 commit 身份的文本。
fn validate_message_diagnostics(message: &str, dependabot_exempt: bool) -> Vec<Diagnostic> {
    let message = normalize_commit_message_line_endings(message);
    let message = message.as_ref();
    let title = message.lines().next().unwrap_or_default();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    let plain = |text: String| Diagnostic {
        message: text,
        line: None,
        source: None,
        span: None,
        note: None,
    };
    let at_title = |text: String, span: Option<(usize, usize)>| Diagnostic {
        message: text,
        line: Some(1),
        source: Some(title.to_string()),
        span,
        note: None,
    };

    if !valid_conventional_title(title) {
        diagnostics.push(plain("标题不符合 Conventional Commits".to_string()));
    }

    if title_has_issue_reference(title) {
        // 在 description 内定位 `#<数字>`，再换算回整行字节偏移，避免标到 `: ` 之前。
        let description_offset = title.len() - title_description(title).map_or(0, str::len);
        let span = title_description(title)
            .and_then(|description| find_pattern_byte_range(description, "#"))
            .map(|(start, end)| (description_offset + start, description_offset + end));
        diagnostics.push(at_title(
            "标题不得出现 `#<数字>` 形式的 Issue 引用；任务关联写 `Refs:` / `Closes:` footer，提及其他 Issue 写正文"
                .to_string(),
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
            diagnostics.push(Diagnostic {
                message: format!(
                    "标题 description 超过 {MAX_TITLE_DESCRIPTION_CHARS} 个字符（当前 {char_count}），细节写提交正文"
                ),
                line: Some(1),
                source: Some(title.to_string()),
                span: Some((offset + excess, title.len())),
                note: None,
            });
        }

        if description.contains('—') {
            let relative = description.find('—').unwrap_or(0);
            let start = offset + relative;
            let end = start + '—'.len_utf8();
            diagnostics.push(at_title(
                "标题不用破折号做主副题分段；单段结果陈述，细节写提交正文".to_string(),
                Some((start, end)),
            ));
        }
    }

    let has_breaking_bang = title_has_breaking_bang(title);
    let breaking_change_footer_count = breaking_change_footer_count(message);
    let has_breaking_change_footer = breaking_change_footer_count > 0;

    if has_breaking_bang && !has_breaking_change_footer {
        diagnostics.push(plain(
            "标题包含 `!` 时必须提供 `BREAKING CHANGE: ` footer".to_string(),
        ));
    }
    if has_breaking_change_footer && !has_breaking_bang {
        diagnostics.push(plain(
            "`BREAKING CHANGE: ` footer 必须与标题 `!` 同时使用".to_string(),
        ));
    }

    let trailers = match git_parsed_trailers(message) {
        Ok(trailers) => trailers,
        Err(error) => {
            diagnostics.push(plain(error));
            return diagnostics;
        }
    };

    if has_breaking_change_footer && !has_single_valid_breaking_change_footer(message, &trailers) {
        diagnostics.push(plain(
            "`BREAKING CHANGE: ` footer 格式不正确，必须在 Git trailer 段之前提供单行非空说明，并与该段空一行"
                .to_string(),
        ));
    }

    // 所有 trailer 错误都由规则自带字段行号与范围，各自归属；缺失类无行号则退化为纯文本。
    for located in issue_footer_errors(message, &trailers, dependabot_exempt)
        .into_iter()
        .chain(canonical_trailer_errors(message, &trailers))
        .chain(unrecognized_controlled_trailers(message, &trailers))
        .chain(ai_attribution_errors_from_git(
            &trailers,
            &message.lines().collect::<Vec<_>>(),
        ))
    {
        diagnostics.push(located.into_diagnostic(message));
    }

    // Dependabot 的正文由上游生成，窄豁免同样免除正文规则。
    if !dependabot_exempt {
        diagnostics.extend(
            commit_body::body_diagnostics(message)
                .into_iter()
                .map(|body| Diagnostic {
                    message: body.message,
                    line: Some(body.line),
                    source: Some(body.source),
                    span: body.span,
                    note: body.note,
                }),
        );
    }

    diagnostics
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

/// CI 呈现：同一份结构化诊断，附 commit 身份前缀；有原文的行保留 rustc 风格定位。
fn prefix_commit_errors(
    commit_hash: &str,
    title: &str,
    diagnostics: Vec<Diagnostic>,
) -> Vec<String> {
    let short_hash = commit_hash.chars().take(12).collect::<String>();
    let mut errors = Vec::new();
    for diagnostic in diagnostics {
        // 一条诊断的多行渲染合成一个元素，避免 format_errors 给每行都加 `- `。
        let head = match diagnostic.line {
            Some(line) => format!("{short_hash} {title}: 第 {line} 行: {}", diagnostic.message),
            None => format!("{short_hash} {title}: {}", diagnostic.message),
        };
        let mut rendered = head;
        // 有原文与标记时补上源码行与提示，保持与 hook 同等的信息量。
        if let Some(source) = diagnostic.source.as_deref() {
            rendered.push_str(&format!("\n  {source}"));
            if let Some((start, end)) = diagnostic.span.filter(|&(s, e)| source.get(s..e).is_some())
            {
                let lead_width = display_width(&source[..start]);
                let span_width = display_width(&source[start..end]);
                rendered.push_str(&format!(
                    "\n  {}{}",
                    " ".repeat(lead_width),
                    "^".repeat(span_width.max(1))
                ));
            }
        }
        if let Some(note) = &diagnostic.note {
            rendered.push_str(&format!("\n  = 提示: {note}"));
        }
        errors.push(rendered);
    }
    errors
}

fn issue_footer_errors(
    message: &str,
    trailers: &[GitTrailer],
    exempt_missing: bool,
) -> Vec<LocatedTrailerError> {
    let mut errors = Vec::new();
    let last_line = message.lines().rev().find(|line| !line.trim().is_empty());
    let issue_position = trailers
        .iter()
        .rposition(|trailer| is_issue_trailer_key(&trailer.key));
    let Some(issue_position) = issue_position else {
        errors.extend(missing_issue_footer_errors(
            message,
            trailers,
            exempt_missing,
        ));
        return errors;
    };
    let trailer = &trailers[issue_position];
    if issue_position + 1 != trailers.len() {
        errors.push(LocatedTrailerError {
            message: "`Refs:` / `Closes:` footer 必须是提交信息最后一个非空行".to_string(),
            line: trailer.line,
            span: None,
        });
    }
    if !valid_parsed_issue_footer(trailer) {
        errors.push(LocatedTrailerError {
            message:
                "`Refs:` / `Closes:` footer 格式不正确，应使用 `Refs: #<id>`、`Refs: pending, <reason>` 或 `Closes: #<id>`"
                    .to_string(),
            line: trailer.line,
            span: trailer_value_span(&message.lines().collect::<Vec<_>>(), trailer, false),
        });
    }
    let rendered = rendered_trailer(trailer);
    if message.lines().any(|line| line == rendered) && last_line != Some(rendered.as_str()) {
        errors.push(LocatedTrailerError {
            message: "`Refs:` / `Closes:` footer 必须是提交信息最后一个非空行".to_string(),
            line: trailer.line,
            span: None,
        });
    }
    errors
}

/// 整行标记：用于注册值、AI 署名等按行级定位的违规。
fn trailer_line_span(lines: &[&str], trailer: &GitTrailer) -> Option<(usize, usize)> {
    let source = *lines.get(trailer.line.checked_sub(1)?)?;
    (!source.is_empty()).then_some((0, source.len()))
}

fn trailer_value_span(
    lines: &[&str],
    trailer: &GitTrailer,
    key_only: bool,
) -> Option<(usize, usize)> {
    let source = *lines.get(trailer.line.checked_sub(1)?)?;
    let colon = source.find(':')?;
    if key_only {
        let start = source.len() - source.trim_start().len();
        Some((start, colon))
    } else {
        let after = &source[colon + 1..];
        let value_start = colon + 1 + after.len() - after.trim_start().len();
        Some((value_start, source.len()))
    }
}

fn canonical_trailer_errors(message: &str, trailers: &[GitTrailer]) -> Vec<LocatedTrailerError> {
    let mut errors = Vec::new();
    let lines = message.lines().collect::<Vec<_>>();
    for trailer in trailers {
        if let Some(expected) = required_trailer_key(&trailer.key)
            && trailer.key != expected
        {
            errors.push(LocatedTrailerError {
                message: format!("`{expected}:` 键名大小写必须精确"),
                line: trailer.line,
                span: trailer_value_span(&lines, trailer, true),
            });
            continue;
        }
        let rendered = rendered_trailer(trailer);
        if !lines.contains(&rendered.as_str()) {
            errors.push(LocatedTrailerError {
                message: format!(
                    "`{}` 的写法不规范。请写成单行 `{rendered}`：冒号必须紧跟键名，行首不能缩进，取值不能折行",
                    trailer.key
                ),
                line: trailer.line,
                span: trailer_value_span(&lines, trailer, false),
            });
        }
    }
    errors
}

fn missing_issue_footer_errors(
    message: &str,
    trailers: &[GitTrailer],
    exempt_missing: bool,
) -> Vec<LocatedTrailerError> {
    let mut errors = Vec::new();
    let git_saw_issue_key = trailers.iter().any(|trailer| {
        trailer.key.eq_ignore_ascii_case("Refs") || trailer.key.eq_ignore_ascii_case("Closes")
    });
    let candidates = raw_keyed_lines(message)
        .into_iter()
        .filter(|line| is_issue_trailer_key_loose(&line.key))
        .collect::<Vec<_>>();
    if candidates.is_empty() && !git_saw_issue_key {
        if !exempt_missing {
            errors.push(LocatedTrailerError {
                message: "缺少 `Refs:` 或 `Closes:` footer".to_string(),
                line: 0,
                span: None,
            });
            if message.contains("Refs") || message.contains("Closes") || message.contains("Harness")
            {
                errors.push(LocatedTrailerError {
                    message: unparsed_trailer_hint(),
                    line: 0,
                    span: None,
                });
            }
        }
        return errors;
    }
    if git_saw_issue_key {
        return errors;
    }
    // 候选行必须落在末尾 trailer 段内，且键名与取值都要匹配——否则正文里
    // 的写法说明会抢占候选位置。
    let lines: Vec<&str> = message.lines().collect();
    let block = trailer_block_range(&lines).unwrap_or(0..=0);
    let candidate_line = block
        .rev()
        .find(|&index| {
            raw_keyed_line(lines[index]).is_some_and(|keyed| {
                is_issue_trailer_key_loose(&keyed.key)
                    && candidates.iter().any(|candidate| {
                        candidate.key == keyed.key && candidate.value == keyed.value
                    })
            })
        })
        .map_or(0, |index| index + 1);
    if candidate_footer_is_not_last(message) {
        errors.push(LocatedTrailerError {
            message: "`Refs:` / `Closes:` footer 必须是提交信息最后一个非空行".to_string(),
            line: candidate_line,
            span: None,
        });
    }
    if candidates
        .iter()
        .any(|line| !candidate_footer_value_is_valid(line))
    {
        errors.push(LocatedTrailerError {
            message:
                "`Refs:` / `Closes:` footer 格式不正确，应使用 `Refs: #<id>`、`Refs: pending, <reason>` 或 `Closes: #<id>`"
                    .to_string(),
            line: candidate_line,
            span: None,
        });
    }
    errors.push(LocatedTrailerError {
        message: unparsed_trailer_hint(),
        line: 0,
        span: None,
    });
    errors
}

/// 带字段位置的 trailer 诊断：消息 + 该行行号 + 违规范围（键名或取值）。
struct LocatedTrailerError {
    message: String,
    line: usize,
    span: Option<(usize, usize)>,
}

impl LocatedTrailerError {
    /// 转成渲染用诊断：行号缺失（0 或越界）时退化为纯文本，不猜行。
    fn into_diagnostic(self, message: &str) -> Diagnostic {
        let lines: Vec<&str> = message.lines().collect();
        let valid = self.line >= 1 && self.line <= lines.len();
        if !valid {
            return Diagnostic {
                message: self.message,
                line: None,
                source: None,
                span: None,
                note: None,
            };
        }
        let source = lines[self.line - 1].to_string();
        Diagnostic {
            message: self.message,
            line: Some(self.line),
            source: Some(source),
            span: self.span,
            note: None,
        }
    }
}

fn required_trailer_key(key: &str) -> Option<&'static str> {
    match key.to_ascii_lowercase().as_str() {
        "harness" => Some("Harness"),
        "model" => Some("Model"),
        "refs" => Some("Refs"),
        "closes" => Some("Closes"),
        _ => None,
    }
}

struct RawKeyedLine {
    key: String,
    value: String,
}

fn raw_keyed_lines(message: &str) -> Vec<RawKeyedLine> {
    message.lines().filter_map(raw_keyed_line).collect()
}

fn raw_keyed_line(line: &str) -> Option<RawKeyedLine> {
    let (token, value) = line.trim().split_once(':')?;
    let token = token.trim();
    let key = controlled_key(token)?;
    Some(RawKeyedLine {
        key: key.to_string(),
        value: value.trim().to_string(),
    })
}

fn controlled_key(token: &str) -> Option<&'static str> {
    [
        "Harness",
        "Model",
        "Co-authored-by",
        "Made-with",
        "Refs",
        "Closes",
    ]
    .into_iter()
    .find(|key| token.eq_ignore_ascii_case(key))
}

fn unrecognized_controlled_trailers(
    message: &str,
    trailers: &[GitTrailer],
) -> Vec<LocatedTrailerError> {
    let mut rendered = trailers.iter().map(rendered_trailer).collect::<Vec<_>>();
    let mut errors = Vec::new();
    let mut saw_ai_coauthor = false;
    let mut saw_ai_made_with = false;
    // 从尾部反向遍历以匹配 Git 的 trailer 段识别顺序；行号按索引记录。
    let indexed: Vec<(usize, &str)> = message.lines().enumerate().collect();
    for &(index, line) in indexed.iter().rev() {
        let Some(keyed) = raw_keyed_line(line) else {
            continue;
        };
        if !is_attribution_key(&keyed.key) {
            continue;
        }
        if let Some(position) = rendered.iter().rposition(|item| item == line) {
            rendered.remove(position);
            continue;
        }
        if keyed.key == "Co-authored-by" && is_ai_tool_coauthor(&keyed.value) {
            saw_ai_coauthor = true;
        } else if keyed.key == "Made-with" && contains_ai_tool_token(&keyed.value) {
            saw_ai_made_with = true;
        }
        errors.push(LocatedTrailerError {
            message: format!(
                "`{}:` 没有被 Git 认成 trailer。它必须位于末尾 trailer 段：段前必须有空行，中间不能空行，行首不能缩进，取值不能折行",
                keyed.key
            ),
            line: index + 1,
            span: None,
        });
    }
    if saw_ai_coauthor {
        errors.push(LocatedTrailerError {
            message: AI_COAUTHOR_REWRITE_HINT.to_string(),
            line: 0,
            span: None,
        });
    }
    if saw_ai_made_with {
        errors.push(LocatedTrailerError {
            message: AI_MADE_WITH_REWRITE_HINT.to_string(),
            line: 0,
            span: None,
        });
    }
    errors
}

fn is_attribution_key(key: &str) -> bool {
    matches!(key, "Harness" | "Model" | "Co-authored-by" | "Made-with")
}

fn ai_attribution_errors_from_git(
    trailers: &[GitTrailer],
    message_lines: &[&str],
) -> Vec<LocatedTrailerError> {
    let mut errors = Vec::new();
    if let Some(trailer) = trailers.iter().find(|trailer| {
        trailer.key.eq_ignore_ascii_case("Co-authored-by") && is_ai_tool_coauthor(&trailer.value)
    }) {
        errors.push(LocatedTrailerError {
            message: AI_COAUTHOR_REWRITE_HINT.to_string(),
            line: trailer.line,
            span: trailer_line_span(message_lines, trailer),
        });
    }
    if let Some(trailer) = trailers.iter().find(|trailer| {
        trailer.key.eq_ignore_ascii_case("Made-with") && contains_ai_tool_token(&trailer.value)
    }) {
        errors.push(LocatedTrailerError {
            message: AI_MADE_WITH_REWRITE_HINT.to_string(),
            line: trailer.line,
            span: trailer_line_span(message_lines, trailer),
        });
    }
    errors.extend(harness_model_errors_from_git(trailers, message_lines));
    errors
}

fn harness_model_errors_from_git(
    trailers: &[GitTrailer],
    message_lines: &[&str],
) -> Vec<LocatedTrailerError> {
    let harness = trailer_positions(trailers, "Harness");
    let model = trailer_positions(trailers, "Model");
    let mut errors: Vec<LocatedTrailerError> = Vec::new();
    let line_of = |positions: &[usize]| -> usize {
        positions.first().map_or(0, |index| trailers[*index].line)
    };

    if harness.len() > 1 {
        errors.push(LocatedTrailerError {
            message: "`Harness:` 只能出现一次".to_string(),
            line: line_of(&harness),
            span: None,
        });
    }
    if model.len() > 1 {
        errors.push(LocatedTrailerError {
            message: "`Model:` 只能出现一次".to_string(),
            line: line_of(&model),
            span: None,
        });
    }
    if harness.is_empty() != model.is_empty() {
        errors.push(LocatedTrailerError {
            message: "`Harness:` 与 `Model:` 必须成对出现".to_string(),
            line: line_of(&harness) + line_of(&model),
            span: None,
        });
    }
    if harness.len() == 1 && model.len() == 1 && model[0] != harness[0] + 1 {
        errors.push(LocatedTrailerError {
            message: "`Harness:` 必须紧邻写在 `Model:` 的前一行".to_string(),
            line: trailers[model[0]].line,
            span: None,
        });
    }
    for (key, positions) in [("Harness", &harness), ("Model", &model)] {
        if let Some(position) = positions
            .iter()
            .find(|index| trailers[**index].value.is_empty())
        {
            errors.push(LocatedTrailerError {
                message: format!("`{key}:` 必须写成 `{key}: <非空取值>`"),
                line: trailers[*position].line,
                span: None,
            });
        }
    }
    if let [position] = harness.as_slice()
        && !trailers[*position].value.is_empty()
        && let Err(error) = crate::commit_harnesses::validate_harness_id(&trailers[*position].value)
    {
        errors.push(LocatedTrailerError {
            message: error,
            line: trailers[*position].line,
            span: trailer_value_span(message_lines, &trailers[*position], false),
        });
    }
    if let [position] = model.as_slice()
        && !trailers[*position].value.is_empty()
        && let Err(error) = crate::commit_models::validate_model_id(&trailers[*position].value)
    {
        errors.push(LocatedTrailerError {
            message: error,
            line: trailers[*position].line,
            span: trailer_value_span(message_lines, &trailers[*position], false),
        });
    }
    if let Some(footer) = trailers
        .iter()
        .rposition(|trailer| is_issue_trailer_key(&trailer.key))
        && let Some(position) = harness
            .iter()
            .chain(model.iter())
            .find(|index| **index > footer)
    {
        errors.push(LocatedTrailerError {
            message: "`Harness:` / `Model:` 必须位于 `Refs:` / `Closes:` 之前".to_string(),
            line: trailers[*position].line,
            span: None,
        });
    }
    errors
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

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_MESSAGE: &str = "\
docs(governance): 对齐提交规范

Refs: #23
";

    const LEGACY_G3_MESSAGE: &str = "\
docs(governance): 对齐提交规范

Gate: G3 Candidate
Slice: governance
Impact: core-api=none; data-format=none; adapter-api=none
Scope: 以 Conventional Commits 标题格式重写提交规范
Validation: cargo test --workspace --locked
Docs: updated

Refs: #23
";

    const BREAKING_MESSAGE: &str = "\
feat(runtime)!: 调整 tick API

tick 间隔改由调用方显式传入，避免默认值掩盖宿主帧率。

BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。

Refs: #12
";

    #[test]
    fn accepts_conventional_title_and_refs_footer() {
        assert!(validate_message("0123456789abcdef", VALID_MESSAGE).is_empty());
    }

    #[test]
    fn rejects_issue_reference_in_title() {
        let message = "\
docs(runtime): #1272 停止目标速度归约第一批

Refs: #1272
";

        let errors = validate_message("0123456789abcdef", message);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("标题不得出现"));
    }

    #[test]
    fn rejects_parenthesized_issue_reference_in_title() {
        let message = "\
docs(synth): F2/F3/F4 评审修复（#1233）

Refs: #1233
";

        let errors = validate_message("0123456789abcdef", message);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("标题不得出现"));
    }

    #[test]
    fn rejects_title_description_over_forty_chars() {
        let message = format!("docs(runtime): {}\n\nRefs: #23\n", "一".repeat(41));

        let errors = validate_message("0123456789abcdef", &message);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("超过 40 个字符"), "{errors:?}");
    }

    #[test]
    fn accepts_title_description_at_forty_chars() {
        let message = format!("docs(runtime): {}\n\nRefs: #23\n", "一".repeat(40));

        assert!(validate_message("0123456789abcdef", &message).is_empty());
    }

    #[test]
    fn rejects_title_dash_segmentation() {
        let message = "\
ci: 影子批次接线——计划器在真实 CI 运行并输出对照计划

Refs: #23
";

        let errors = validate_message("0123456789abcdef", message);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("破折号"), "{errors:?}");
    }

    #[test]
    fn accepts_long_dependabot_title_under_length_exemption() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump github/codeql-action/analyze from 4.37.8 to 4.37.9\n",
        );

        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn rejects_dependabot_style_dash_title() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde——从 1.0 到 2.0\n",
        );

        assert!(
            errors.iter().any(|error| error.contains("破折号")),
            "{errors:?}"
        );
    }

    #[test]
    fn accepts_title_hash_without_digits() {
        let message = "\
docs(governance): 井号 # 后无数字的标题不受影响

Refs: #23
";

        assert!(validate_message("0123456789abcdef", message).is_empty());
    }

    #[test]
    fn ignores_legacy_g3_body_fields() {
        assert!(validate_message("0123456789abcdef", LEGACY_G3_MESSAGE).is_empty());
    }

    #[test]
    fn accepts_commit_message_with_crlf_line_endings() {
        let message = VALID_MESSAGE.replace('\n', "\r\n");

        assert!(validate_message("0123456789abcdef", &message).is_empty());
    }

    #[test]
    fn accepts_commit_message_with_lone_cr_line_endings() {
        let message = VALID_MESSAGE.replace('\n', "\r");

        assert!(validate_message("0123456789abcdef", &message).is_empty());
    }

    #[test]
    fn accepts_breaking_change_with_bang_and_footer() {
        assert!(validate_message("0123456789abcdef", BREAKING_MESSAGE).is_empty());
    }

    #[test]
    fn rejects_breaking_bang_without_breaking_change_footer() {
        let message = BREAKING_MESSAGE.replace(
            "\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
            "",
        );

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("必须提供")));
    }

    #[test]
    fn rejects_breaking_change_footer_without_bang() {
        let message = BREAKING_MESSAGE.replace("feat(runtime)!:", "feat(runtime):");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(
            errors
                .iter()
                .any(|error| error.contains("必须与标题 `!` 同时使用"))
        );
    }

    #[test]
    fn rejects_empty_breaking_change_footer() {
        let message = BREAKING_MESSAGE.replace(
            "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
            "BREAKING CHANGE: ",
        );

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("格式不正确")));
    }

    #[test]
    fn rejects_breaking_change_after_issue_footer() {
        let message = BREAKING_MESSAGE.replace(
            "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\n\nRefs: #12",
            "Refs: #12\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
        );

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("最后一个非空行")));
    }

    #[test]
    fn rejects_multiple_breaking_change_footers() {
        let message = BREAKING_MESSAGE.replace(
            "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
            "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\nBREAKING CHANGE: 第二条破坏性说明",
        );

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("格式不正确")));
    }

    #[test]
    fn accepts_valid_commit_message_file() {
        let path = temp_message_path("valid");
        std::fs::write(&path, VALID_MESSAGE).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

        std::fs::remove_file(&path).expect("test commit message should be removed");
        assert!(result.is_ok());
    }

    #[test]
    fn accepts_valid_commit_message_file_with_git_comments() {
        let path = temp_message_path("valid-with-comments");
        let message = format!(
            "{VALID_MESSAGE}\n# Please enter the commit message for your changes.\n  # On branch docs/23-conventional-commits\n# Changes to be committed:\n"
        );
        std::fs::write(&path, message).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

        std::fs::remove_file(&path).expect("test commit message should be removed");
        assert!(result.is_ok());
    }

    #[test]
    fn rejects_non_comment_line_after_issue_footer_in_commit_message_file() {
        let path = temp_message_path("invalid-after-footer");
        let message = VALID_MESSAGE.replace(
            "Refs: #23\n",
            "Refs: #23\nnot a Git comment\n# This comment should be ignored\n",
        );
        std::fs::write(&path, message).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

        std::fs::remove_file(&path).expect("test commit message should be removed");
        let error = result.expect_err("non-comment content after issue footer should fail");
        assert!(error.contains("最后一个非空行"));
    }

    #[test]
    fn rejects_invalid_commit_message_file() {
        let path = temp_message_path("invalid");
        std::fs::write(&path, "update files\n").expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

        std::fs::remove_file(&path).expect("test commit message should be removed");
        let error = result.expect_err("invalid commit message should fail");
        assert!(error.contains("标题不符合 Conventional Commits"));
    }

    #[test]
    fn rejects_legacy_title() {
        let message =
            VALID_MESSAGE.replace("docs(governance): 对齐提交规范", "LF-23: 对齐提交规范");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("标题不符合")));
    }

    #[test]
    fn accepts_current_component_scopes_and_omitted_scope() {
        for title in [
            "feat(runtime): 实现 fixed-step tick",
            "refactor(static-network): 统一共享路网索引",
            "feat(compiler): 接入新的编译遍",
            "docs(design): 冻结运行时契约",
            "docs(governance): 对齐提交规范",
            "chore: 清理维护脚本",
        ] {
            assert!(valid_conventional_title(title), "should accept `{title}`");
        }
    }

    #[test]
    fn rejects_invalid_scope_syntax() {
        for title in [
            "feat(): scope 不能为空",
            "feat(Runtime): scope 不能包含大写字母",
            "feat(_runtime): scope 不能以下划线开头",
            "feat(runtime/ui): scope 不能包含斜杠",
        ] {
            assert!(!valid_conventional_title(title), "should reject `{title}`");
        }
    }

    #[test]
    fn rejects_non_numeric_issue_reference() {
        let message = VALID_MESSAGE.replace("Refs: #23", "Refs: #abc");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("格式不正确")));
    }

    #[test]
    fn accepts_pending_issue_reason() {
        let message = VALID_MESSAGE.replace(
            "Refs: #23",
            "Refs: pending, initial repository governance bootstrap",
        );

        assert!(validate_message("0123456789abcdef", &message).is_empty());
    }

    #[test]
    fn rejects_pending_without_reason() {
        let message = VALID_MESSAGE.replace("Refs: #23", "Refs: pending");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("格式不正确")));
    }

    #[test]
    fn rejects_pending_without_space_after_comma() {
        let message = VALID_MESSAGE.replace("Refs: #23", "Refs: pending,missing space");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("格式不正确")));
    }

    #[test]
    fn accepts_closes_issue_reference() {
        let message = VALID_MESSAGE.replace("Refs: #23", "Closes: #23");

        assert!(validate_message("0123456789abcdef", &message).is_empty());
    }

    #[test]
    fn rejects_closes_pending_reason() {
        let message = VALID_MESSAGE.replace(
            "Refs: #23",
            "Closes: pending, initial repository governance bootstrap",
        );

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("格式不正确")));
    }

    #[test]
    fn rejects_missing_issue_footer() {
        let message = VALID_MESSAGE.replace("\nRefs: #23\n", "\n");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("缺少 `Refs:`")));
    }

    #[test]
    fn rejects_issue_reference_outside_footer_block() {
        let message =
            VALID_MESSAGE.replace("Refs: #23\n", "Refs: #23\n\nNote: footer must stay last\n");

        let errors = validate_message("0123456789abcdef", &message);

        assert!(errors.iter().any(|error| error.contains("最后一个非空行")));
    }

    #[test]
    fn accepts_breaking_change_bang() {
        assert!(valid_conventional_title("feat(runtime)!: 调整 tick API"));
    }

    #[test]
    fn accepts_dependabot_dependency_commit_without_refs_footer() {
        assert!(is_allowed_dependabot_commit(
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde from 1.0.227 to 1.0.228\n"
        ));
    }

    #[test]
    fn rejects_human_commit_that_mimics_dependabot_title() {
        assert!(!is_allowed_dependabot_commit(
            "LaneFlow Maintainer",
            "maintainer@example.com",
            "build(deps): bump serde from 1.0.227 to 1.0.228\n"
        ));
    }

    #[test]
    fn rejects_dependabot_commit_outside_dependency_scope() {
        assert!(!is_allowed_dependabot_commit(
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "fix(runtime): change runtime behavior\n"
        ));
    }

    #[test]
    fn extracts_top_level_push_event_payload_fields() {
        let payload = r#"{
            "head_commit": {
                "message": "commit message mentions \"before\" and \"after\""
            },
            "commits": [
                {
                    "before": "nested-before",
                    "after": "nested-after"
                }
            ],
            "before": "abc",
            "after": "def"
        }"#;
        let event = push_event_payload(payload).expect("payload should parse");

        assert_eq!(event.before.as_deref(), Some("abc"));
        assert_eq!(event.after.as_deref(), Some("def"));
    }

    #[test]
    fn extracts_nested_merge_group_payload_fields() {
        let payload = r#"{
            "base_sha": "outer-base",
            "head_sha": "outer-head",
            "merge_group": {
                "base_sha": "abc",
                "head_sha": "def"
            }
        }"#;
        let event = merge_group_event_payload(payload).expect("payload should parse");

        assert_eq!(event.merge_group.base_sha.as_deref(), Some("abc"));
        assert_eq!(event.merge_group.head_sha.as_deref(), Some("def"));
    }

    #[test]
    fn local_run_requires_explicit_commit_range() {
        let error = commit_range_from_event(None, None, None, None).unwrap_err();

        assert!(error.contains("显式传入 commit rev-range"));
    }

    #[test]
    fn unsupported_event_requires_explicit_commit_range() {
        let error = commit_range_from_event(Some("workflow_dispatch"), None, Some("def"), None)
            .unwrap_err();

        assert!(error.contains("显式传入 rev-range"));
    }

    #[test]
    fn pull_request_event_uses_base_branch_range() {
        let range =
            commit_range_from_event(Some("pull_request"), Some("main"), Some("def"), None).unwrap();

        assert_eq!(range, "origin/main..HEAD");
    }

    #[test]
    fn merge_group_event_uses_payload_range() {
        let payload = r#"{
            "merge_group": {
                "base_sha": "abc",
                "head_sha": "def"
            }
        }"#;

        let range =
            commit_range_from_event(Some("merge_group"), None, Some("def"), Some(payload)).unwrap();

        assert_eq!(range, "abc..def");
    }

    #[test]
    fn merge_group_event_requires_payload() {
        let error =
            commit_range_from_event(Some("merge_group"), None, Some("def"), None).unwrap_err();

        assert!(error.contains("GITHUB_EVENT_PATH payload"));
    }

    #[test]
    fn merge_group_event_rejects_zero_base_sha() {
        let payload = r#"{
            "merge_group": {
                "base_sha": "0000000000000000000000000000000000000000",
                "head_sha": "def"
            }
        }"#;

        let error = commit_range_from_event(Some("merge_group"), None, Some("def"), Some(payload))
            .unwrap_err();

        assert!(error.contains("merge_group.base_sha"));
    }

    #[test]
    fn merge_group_event_rejects_github_sha_mismatch() {
        let payload = r#"{
            "merge_group": {
                "base_sha": "abc",
                "head_sha": "def"
            }
        }"#;

        let error =
            commit_range_from_event(Some("merge_group"), None, Some("other"), Some(payload))
                .unwrap_err();

        assert!(error.contains("与 GITHUB_SHA `other` 不一致"));
    }

    #[test]
    fn push_event_uses_before_after_range() {
        let payload = r#"{
            "head_commit": {
                "message": "commit message mentions \"before\" and \"after\""
            },
            "nested": {
                "before": "nested-before",
                "after": "nested-after"
            },
            "before": "abc",
            "after": "def"
        }"#;

        let range = commit_range_from_event(Some("push"), None, None, Some(payload)).unwrap();

        assert_eq!(range, "abc..def");
    }

    #[test]
    fn push_event_with_zero_before_checks_tip_commit_only() {
        let payload = r#"{"before":"0000000000000000000000000000000000000000","after":"def"}"#;

        let range = commit_range_from_event(Some("push"), None, None, Some(payload)).unwrap();

        assert_eq!(range, "def^!");
    }

    #[test]
    fn push_event_without_payload_checks_github_sha_only() {
        let range = commit_range_from_event(Some("push"), None, Some("def"), None).unwrap();

        assert_eq!(range, "def^!");
    }

    fn message_with_body(body: &str) -> String {
        format!("docs(governance): 对齐提交规范\n\n{body}\nRefs: #23\n")
    }

    fn assert_accepted(message: &str) {
        let errors = validate_message("0123456789abcdef", message);
        assert!(errors.is_empty(), "{message:?} => {errors:?}");
    }

    fn assert_rejected(message: &str, needle: &str) {
        let errors = validate_message("0123456789abcdef", message);
        assert!(
            errors.iter().any(|error| error.contains(needle)),
            "{message:?} => {errors:?}, missing {needle:?}"
        );
    }

    #[test]
    fn accepts_human_coauthors_and_paired_ai_trailers() {
        for message in [
            message_with_body("Co-authored-by: Ada Lovelace <ada@example.com>"),
            message_with_body("Co-Authored-By: Ada Lovelace <ada@example.com>"),
            message_with_body("Co-authored-by: Claudette Morel <claudette@example.com>"),
            message_with_body("Co-authored-by: Researcher <researcher@openai.com>"),
            message_with_body("Co-authored-by: Ada Lovelace <ada@cursor.com>"),
            message_with_body("Harness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol"),
            message_with_body(
                "Co-authored-by: Ada Lovelace <ada@example.com>\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5",
            ),
            "feat(runtime)!: 调整 tick API\n\ntick 间隔改由调用方显式传入。\n\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nRefs: #12\n".to_string(),
            VALID_MESSAGE.to_string(),
        ] {
            assert_accepted(&message);
        }
    }

    #[test]
    fn rejects_noncanonical_harness_ids_in_commit_messages() {
        for value in [
            "Codex",
            "Codex Desktop",
            "OPENAI/CODEX/DESKTOP",
            "openai/codex",
            "openai/codex/ide",
            "new/agent/cli",
            "unknown",
            "other",
        ] {
            assert_rejected(
                &message_with_body(&format!("Harness: {value}\nModel: openai/gpt-6.1-sol")),
                "未登记为规范 ID",
            );
        }
    }

    #[test]
    fn dependabot_exception_does_not_exempt_harness_registration() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump dependency\n\nHarness: Codex\nModel: openai/gpt-6.1-sol\n",
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("`Harness: Codex` 未登记")),
            "{errors:?}"
        );
        assert!(
            errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_noncanonical_model_ids_in_commit_messages() {
        for (value, hint) in [
            ("claude-opus-5.5", "anthropic/claude-opus-5-5"),
            ("OPENAI/GPT-6.1-SOL", "openai/gpt-6.1-sol"),
            ("kimi-code/k3", "moonshotai/kimi-k3"),
            ("GPT-6", "未登记为规范 ID"),
            ("lab/unregistered-model", "未登记为规范 ID"),
        ] {
            assert_rejected(
                &message_with_body(&format!("Harness: openai/codex/desktop\nModel: {value}")),
                hint,
            );
        }
    }

    #[test]
    fn model_registration_applies_to_file_and_range_validation() {
        let path = temp_message_path("registered-model");
        for (value, accepted) in [
            ("openai/gpt-6.1-sol", true),
            ("gpt-6.1-sol", false),
            ("openai/unregistered-model", false),
        ] {
            let message =
                message_with_body(&format!("Harness: openai/codex/desktop\nModel: {value}"));
            std::fs::write(&path, &message).expect("write test message");
            let file_result = check_commit_message_file(path.to_str().unwrap());
            let range_errors =
                commit_message_errors("0123456789abcdef", "Human", "human@example.com", &message);
            assert_eq!(file_result.is_ok(), accepted, "{value}: {file_result:?}");
            assert_eq!(
                range_errors.is_empty(),
                accepted,
                "{value}: {range_errors:?}"
            );
        }
        std::fs::remove_file(path).expect("remove test message");
    }

    #[test]
    fn dependabot_exception_does_not_exempt_model_registration() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump dependency\n\nHarness: openai/codex/desktop\nModel: unknown-model\n",
        );
        assert!(
            errors.iter().any(|error| error.contains("未登记为规范 ID")),
            "{errors:?}"
        );
        assert!(
            errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_lowercase_harness_and_model_keys() {
        assert_rejected(
            &message_with_body("harness: Cursor\nmodel: openai/gpt-6.1-sol"),
            "键名大小写必须精确",
        );
    }

    #[test]
    fn rejects_space_before_attribution_colon() {
        assert_rejected(
            &message_with_body("Harness : Codex CLI\nModel : GPT-5.6"),
            "冒号必须紧跟键名",
        );
    }

    #[test]
    fn accepts_trailers_after_markdown_divider() {
        assert_accepted("docs(governance): 对齐提交规范\n\n正文\n\n---\n\nRefs: #23\n");
    }

    #[test]
    fn parses_trailers_when_host_git_config_changes_separators() {
        if std::env::var_os("LANEFLOW_TRAILER_ISOLATION_CHILD").is_some() {
            assert_accepted(VALID_MESSAGE);
            return;
        }

        let output = Command::new(std::env::current_exe().expect("test binary path"))
            .args([
                "--exact",
                "parses_trailers_when_host_git_config_changes_separators",
                "--test-threads=1",
            ])
            .env("LANEFLOW_TRAILER_ISOLATION_CHILD", "1")
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "trailer.separators")
            .env("GIT_CONFIG_VALUE_0", "=")
            .env("GIT_CONFIG_KEY_1", "trailer.refs.key")
            .env("GIT_CONFIG_VALUE_1", "Ticket")
            .output()
            .expect("isolation child should spawn");

        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn rejects_ai_coauthor_hidden_before_human_trailer_block() {
        assert_rejected(
            "docs(governance): 对齐提交规范\n\nCo-authored-by: Codex <noreply@openai.com>\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nRefs: #23\n",
            "不得标注 AI 工具",
        );
    }

    #[test]
    fn accepts_human_coauthor_after_breaking_change_without_ai_attribution() {
        assert_accepted(
            "feat(runtime)!: 调整 tick API\n\ntick 间隔改由调用方显式传入。\n\nBREAKING CHANGE: 调用方必须显式传入 tick 间隔。\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nRefs: #12\n",
        );
    }

    #[test]
    fn rejects_unclosed_ai_coauthor_address() {
        assert_rejected(
            &message_with_body("Co-authored-by: <noreply@openai.com"),
            "不得标注 AI 工具",
        );
    }

    #[test]
    fn does_not_treat_unclosed_human_address_as_ai_tool() {
        let errors = validate_message(
            "0123456789abcdef",
            &message_with_body("Co-authored-by: <ada@example.com"),
        );

        assert!(
            errors
                .iter()
                .all(|error| !error.contains("不得标注 AI 工具")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_folded_ai_coauthor() {
        assert_rejected(
            "docs(governance): 对齐提交规范\n\nCo-authored-by:\n Codex <noreply@openai.com>\nRefs: #23\n",
            "不得标注 AI 工具",
        );
    }

    #[test]
    fn rejects_indented_trailer_block() {
        assert_rejected(
            "docs(governance): 对齐提交规范\n\n Co-authored-by: Ada <ada@example.com>\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nRefs: #23\n",
            "没有把提交末尾认成 trailer",
        );
    }

    #[test]
    fn rejects_ai_tool_coauthors_with_rewrite_hint() {
        for trailer in [
            "Co-Authored-By: Claude Opus 4.7 (1M context) <noreply@anthropic.com>",
            "Co-authored-by: Codex <noreply@openai.com>",
            "Co-authored-by: Cursor <cursoragent@cursor.com>",
            "Co-authored-by: Copilot <175728472+Copilot@users.noreply.github.com>",
            "co-authored-by: Assistant <noreply@openai.com>",
            "Co-authored-by: cursoragent@cursor.com",
        ] {
            assert_rejected(&message_with_body(trailer), "不得标注 AI 工具");
        }
    }

    #[test]
    fn rejects_ai_tool_coauthor_even_with_harness_model_pair() {
        assert_rejected(
            &message_with_body(
                "Co-authored-by: Codex <noreply@openai.com>\nHarness: openai/codex/cli\nModel: openai/gpt-6.1-sol",
            ),
            "不得标注 AI 工具",
        );
    }

    #[test]
    fn rejects_unpaired_harness_or_model() {
        assert_rejected(
            &message_with_body("Harness: anysphere/cursor/ide"),
            "必须成对出现",
        );
        assert_rejected(
            &message_with_body("Model: openai/gpt-6.1-sol"),
            "必须成对出现",
        );
    }

    #[test]
    fn rejects_empty_harness_or_model_value() {
        assert_rejected(
            &message_with_body("Harness:\nModel: openai/gpt-6.1-sol"),
            "`Harness:` 必须写成",
        );
        assert_rejected(
            &message_with_body("Harness:   \nModel: openai/gpt-6.1-sol"),
            "`Harness:` 必须写成",
        );
        assert_rejected(
            &message_with_body("Harness: anysphere/cursor/ide\nModel:"),
            "`Model:` 必须写成",
        );
        assert_rejected(
            &message_with_body("Harness: anysphere/cursor/ide\nModel:   "),
            "`Model:` 必须写成",
        );
    }

    #[test]
    fn rejects_harness_model_that_are_not_adjacent() {
        assert_rejected(
            &message_with_body("Harness: anysphere/cursor/ide\n\nModel: openai/gpt-6.1-sol"),
            "必须成对出现",
        );
        assert_rejected(
            &message_with_body("Model: openai/gpt-6.1-sol\nHarness: anysphere/cursor/ide"),
            "必须紧邻",
        );
    }

    #[test]
    fn rejects_repeated_harness_or_model() {
        assert_rejected(
            &message_with_body(
                "Harness: anysphere/cursor/ide\nHarness: anthropic/claude-code/cli\nModel: openai/gpt-6.1-sol",
            ),
            "`Harness:` 只能出现一次",
        );
        assert_rejected(
            &message_with_body(
                "Harness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nModel: other-model",
            ),
            "`Model:` 只能出现一次",
        );
    }

    #[test]
    fn rejects_harness_model_after_issue_footer() {
        assert_rejected(
            &format!("{VALID_MESSAGE}Harness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\n"),
            "必须位于 `Refs:` / `Closes:` 之前",
        );
    }

    #[test]
    fn rejects_breaking_change_inside_attribution_trailer_block() {
        let message = BREAKING_MESSAGE.replace(
            "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\n\nRefs: #12",
            "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nRefs: #12",
        );

        assert_rejected(&message, "trailer 段之前必须有空行");
    }

    #[test]
    fn rejects_attribution_trailer_without_leading_blank_line() {
        assert_rejected(
            "docs(governance): 对齐提交规范\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nRefs: #23\n",
            "trailer 段之前必须有空行",
        );
    }

    #[test]
    fn rejects_coauthored_by_with_space_before_colon() {
        assert_rejected(
            &message_with_body("Co-authored-by : Codex <noreply@openai.com>"),
            "不得标注 AI 工具",
        );
    }

    #[test]
    fn rejects_made_with_cursor_trailer() {
        assert_rejected(&message_with_body("Made-with: Cursor"), "`Made-with:`");
        assert_rejected(&message_with_body("Made-with : Cursor"), "`Made-with:`");
    }

    #[test]
    fn rejects_unparsed_malformed_dependabot_footer_followed_by_junk() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs: malformed\njunk\n",
        );

        assert!(
            errors.iter().any(|error| error.contains("格式不正确")),
            "{errors:?}"
        );
        assert!(
            errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_spaced_malformed_dependabot_issue_footer() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs : malformed\n",
        );

        assert!(
            errors.iter().any(|error| error.contains("格式不正确")),
            "{errors:?}"
        );
        assert!(
            errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_malformed_dependabot_issue_footer() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs: malformed\n",
        );

        assert!(
            errors.iter().any(|error| error.contains("格式不正确")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_dependabot_issue_footer_that_is_not_last() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs: #12\njunk\n",
        );

        assert!(
            errors.iter().any(|error| error.contains("最后一个非空行")),
            "{errors:?}"
        );
    }

    #[test]
    fn accepts_dependabot_message_without_issue_footer() {
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            "build(deps): bump serde from 1.0.227 to 1.0.228\n",
        );

        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn rejects_ai_tool_coauthor_on_dependabot_commit() {
        let message = "build(deps): bump serde from 1.0.227 to 1.0.228\n\nCo-authored-by: Codex <noreply@openai.com>\n";
        let errors = commit_message_errors(
            "0123456789abcdef",
            DEPENDABOT_AUTHOR_NAME,
            DEPENDABOT_AUTHOR_EMAIL,
            message,
        );

        assert!(
            errors
                .iter()
                .any(|error| error.contains("不得标注 AI 工具")),
            "{errors:?}"
        );
        assert!(
            errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
            "{errors:?}"
        );
    }

    #[test]
    fn rejects_blank_line_inside_attribution_trailer_block() {
        assert_rejected(
            "docs(governance): 对齐提交规范\n\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\n\nRefs: #23\n",
            "中间不能空行",
        );
    }

    /// hook 不再改写文件：超宽正文行提交时非零退出，且文件内容与提交前逐字节一致。
    #[test]
    fn hook_does_not_rewrite_the_message_file() {
        let path = temp_message_path("no-rewrite");
        let message = format!(
            "fix(governance): 保留正文原样\n\n{}\n\nRefs: #1536\n",
            "字".repeat(60)
        );
        std::fs::write(&path, &message).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
        let after = std::fs::read_to_string(&path).expect("message should be read back");
        std::fs::remove_file(&path).expect("test commit message should be removed");

        assert!(result.is_err(), "超宽行应被拒绝");
        assert_eq!(after, message, "hook 不得改写提交信息");
    }

    /// 空文件、纯注释、单换行、剪刀线开头都不得 panic，应正常给出诊断。
    #[test]
    fn empty_and_comment_only_messages_do_not_panic() {
        for content in [
            String::new(),
            "\n".to_string(),
            "# 只有注释\n".to_string(),
            "# ------------------------ >8 ------------------------\ndiff\n".to_string(),
        ] {
            let path = temp_message_path("empty-message");
            std::fs::write(&path, &content).expect("test commit message should be written");
            let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
            std::fs::remove_file(&path).expect("test commit message should be removed");
            assert!(result.is_err(), "空输入应给出诊断而非崩溃: {content:?}");
            assert!(result.err().is_some_and(|e| !e.contains("panicked")));
        }
    }

    /// 夹带路径或 `A/B` 的无空格中文长句不得被当成 URL/路径整行豁免。
    #[test]
    fn inline_path_does_not_exempt_cjk_prose() {
        let line = "检查A/B配置，当前运行时会根据道路的实际连接关系重新计算后继路径并拒绝所有无法到达目标车道的输入，因此需要在提交前检查配置的一致性。";
        assert!(display_width(line) > 72);
        assert!(display_width(line) > 72);
        let message = format!("fix: 配置检查\n\n{line}\n\nRefs: #1\n");
        let errors = validate_message("0123456789abcdef", &message);
        assert!(
            errors.iter().any(|e| e.contains("超过 72 列")),
            "{errors:?}"
        );
    }

    /// trailer 错误指认实际违规行，不把合法行（如合法 Refs）当成错误行。
    #[test]
    fn trailer_diagnostic_points_at_the_offending_line() {
        // 行序：1 标题、2 空、3 正文、4 空、5 Harness、6 `model:`、7 Refs。
        // 定位必须落在第 6 行，而不是合法 `Refs:` 行。
        let message = "docs: 更新规范\n\n正文说明。\n\nHarness: openai/codex/cli\nmodel: openai/gpt-6-astra\nRefs: #1660\n";
        let errors =
            commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
        let hit = errors
            .iter()
            .find(|e| e.contains("键名大小写必须精确"))
            .unwrap_or_else(|| panic!("缺少大小写诊断: {errors:?}"));
        assert!(hit.contains("第 6 行"), "{hit}");
        assert!(
            !errors.iter().any(|e| e.contains("Refs: #1660")),
            "不应回显合法 Refs 行: {errors:?}"
        );
    }

    /// 正文里的同值示例不得抢占真正 footer 的位置。
    #[test]
    fn footer_lookup_ignores_same_value_example_in_body() {
        let message = "docs: 更新规范\n\n下面是错误写法的示例：\n\n```text\nRefs: wrong\n```\n\nRefs: wrong\n";
        let errors =
            commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
        let hits: Vec<&String> = errors.iter().filter(|e| e.contains("格式不正确")).collect();
        assert!(!hits.is_empty(), "{errors:?}");
        for hit in hits {
            assert!(hit.contains("第 9 行"), "应指真实 footer: {hit}");
            assert!(!hit.contains("第 6 行"), "不应指代码示例: {hit}");
        }
    }

    /// 值错误指认对应字段行，不回退到合法 Refs 行。
    #[test]
    fn value_error_points_at_its_own_field() {
        let message = "docs: 更新规范\n\nHarness: openai/codex/cli\nModel: openai/unregistered-model\nRefs: #1660\n";
        let errors =
            commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
        let hit = errors
            .iter()
            .find(|e| e.contains("未登记为规范 ID"))
            .unwrap_or_else(|| panic!("缺少 Model 登记诊断: {errors:?}"));
        assert!(hit.contains("第 4 行"), "{hit}");
        assert!(hit.contains("Model: openai/unregistered-model"), "{hit}");
        assert!(!hit.contains("Refs: #1660"), "{hit}");
    }

    /// 同段多条 trailer 错误各指各行，不聚到同一行。
    #[test]
    fn multiple_trailer_errors_each_locate_their_own_line() {
        let message =
            "docs: 更新规范\n\nharness: openai/codex/cli\nmodel: openai/gpt-6-astra\nRefs: #1660\n";
        let errors =
            commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
        let harness = errors
            .iter()
            .find(|e| e.contains("`Harness:` 键名大小写必须精确"))
            .unwrap_or_else(|| panic!("缺少 Harness 诊断: {errors:?}"));
        let model = errors
            .iter()
            .find(|e| e.contains("`Model:` 键名大小写必须精确"))
            .unwrap_or_else(|| panic!("缺少 Model 诊断: {errors:?}"));
        assert!(harness.contains("第 3 行"), "{harness}");
        assert!(model.contains("第 4 行"), "{model}");
    }

    /// CI 投影保留原文与标记，不只给一句纯文本。
    #[test]
    fn ci_projection_keeps_source_and_marker() {
        let message = format!("fix: 校验诊断\n\n{}\n\nRefs: #1\n", "字".repeat(60));
        let errors =
            commit_message_errors("426372911b97bed9", "Human", "human@example.com", &message);

        assert!(
            errors.iter().any(|e| e.contains("超过 72 列")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains('字')),
            "CI 应保留原文: {errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains('^')),
            "CI 应保留标记: {errors:?}"
        );
    }

    /// trailer 类违规指认到末尾 trailer 段的具体行。
    #[test]
    fn trailer_errors_locate_the_offending_line() {
        let message = "docs: 更新规范\n\n正文说明。\n\nRefs: wrong\n";
        let errors =
            commit_message_errors("426372911b97bed9", "Human", "human@example.com", message);

        assert!(
            errors.iter().any(|e| e.contains("第 5 行")),
            "应指认 Refs 所在行: {errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("Refs: wrong")),
            "应回显原文: {errors:?}"
        );
    }

    /// 正文超 800 字符时指认首次越界的正文行，而不是回显标题。
    #[test]
    fn body_length_diagnostic_points_at_body() {
        let paragraph = "字".repeat(36);
        let body = vec![paragraph.as_str(); commit_body::BODY_MAX_CHARS / 36 + 1].join("\n");
        let message = format!("fix: 正文超长\n\n{body}\n\nRefs: #1\n");
        let errors =
            commit_message_errors("426372911b97bed9", "Human", "human@example.com", &message);

        let hit = errors
            .iter()
            .find(|e| e.contains("正文超过 800"))
            .unwrap_or_else(|| panic!("缺少超长诊断: {errors:?}"));
        assert!(hit.contains("第 2") || hit.contains("第 3"), "{hit}");
        // 正文行应回显，且不应把标题当原文回显（诊断头部的 title 前缀是 commit 身份，不算）。
        assert!(
            errors.iter().any(|e| e.contains('字')),
            "应回显越界正文行: {errors:?}"
        );
        let source_lines: Vec<&String> = errors.iter().filter(|e| e.starts_with("  ")).collect();
        assert!(
            !source_lines.iter().any(|e| e.contains("fix: 正文超长")),
            "不应回显标题: {errors:?}"
        );
    }

    #[test]
    fn hook_reports_overwide_line_with_rustc_style_diagnostic() {
        let path = temp_message_path("overwide-diagnostic");
        let overwide = format!("{}\n", "字".repeat(60));
        let message = format!("fix(governance): 保留正文原样\n\n{overwide}\nRefs: #1536\n");
        std::fs::write(&path, &message).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
        let rendered = result.err().unwrap_or_default();
        std::fs::remove_file(&path).expect("test commit message should be removed");

        assert!(rendered.contains("第 3 行"), "{rendered}");
        assert!(rendered.contains("超过 72 列"), "{rendered}");
        assert!(rendered.contains("请自行折行"), "{rendered}");
        assert!(rendered.contains(&"字".repeat(20)), "{rendered}");
    }

    /// 注释行不计入行号：诊断要指回原文件坐标，而不是剥离注释后的坐标。
    #[test]
    fn hook_line_numbers_point_at_the_original_file() {
        let path = temp_message_path("line-mapping");
        let message = format!(
            "fix: 校验诊断\n\n# 请填写原因\n{}\n\nRefs: #1660\n",
            "字".repeat(60)
        );
        std::fs::write(&path, &message).expect("test commit message should be written");

        let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
            .err()
            .unwrap_or_default();
        std::fs::remove_file(&path).expect("test commit message should be removed");

        // 超宽行在**原文件**是第 4 行（第 3 行是注释）。
        assert!(rendered.contains("第 4 行"), "{rendered}");
        assert!(!rendered.contains("第 3 行"), "{rendered}");
    }

    /// 标题三类违规都有同风格诊断，且标记落在标题内。
    #[test]
    fn hook_reports_title_violations_with_location() {
        let cases = [
            ("feat(runtime): #1272 停止目标速度归约", "标题不得出现"),
            ("ci: 影子批次接线——计划器在真实 CI 运行", "标题不用破折号"),
        ];
        for (title, expected) in cases {
            let path = temp_message_path("title-diagnostic");
            let message = format!("{title}\n\n正文说明。\n\nRefs: #1\n");
            std::fs::write(&path, &message).expect("test commit message should be written");
            let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
                .err()
                .unwrap_or_default();
            std::fs::remove_file(&path).expect("test commit message should be removed");

            assert!(rendered.contains("第 1 行"), "{title}: {rendered}");
            assert!(rendered.contains(expected), "{title}: {rendered}");
        }

        // 标题 description 超 40 字符：标记超出部分，而非整段。
        let path = temp_message_path("title-length");
        let title = format!("feat(runtime): {}", "一".repeat(45));
        let message = format!("{title}\n\n正文说明。\n\nRefs: #1\n");
        std::fs::write(&path, &message).expect("test commit message should be written");
        let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
            .err()
            .unwrap_or_default();
        std::fs::remove_file(&path).expect("test commit message should be removed");
        assert!(rendered.contains("超过 40 个字符"), "{rendered}");
        assert!(rendered.contains("第 1 行"), "{rendered}");
    }

    /// 两位数行号时 gutter 仍对齐：源码行与标记行的竖线同列。
    #[test]
    fn hook_aligns_gutter_for_two_digit_line_numbers() {
        let path = temp_message_path("gutter-align");
        let mut message = String::from("fix: 对齐检查\n\n");
        // 前 9 行用合规短行把目标行顶到第 10 行。
        for _ in 0..9 {
            message.push_str("短行。\n");
        }
        message.push_str(&format!("{}\n\nRefs: #1\n", "字".repeat(60)));
        std::fs::write(&path, &message).expect("test commit message should be written");

        let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
            .err()
            .unwrap_or_default();
        std::fs::remove_file(&path).expect("test commit message should be removed");

        assert!(rendered.contains("第 12 行"), "{rendered}");
        let lines: Vec<&str> = rendered.lines().collect();
        let source = lines
            .iter()
            .find(|line| line.contains("| 字字"))
            .unwrap_or_else(|| panic!("缺少源码行: {rendered}"));
        let caret = lines
            .iter()
            .find(|line| line.contains("^"))
            .unwrap_or_else(|| panic!("缺少标记行: {rendered}"));
        let bar = source.find('|').expect("源码行竖线");
        assert_eq!(caret.find('|'), Some(bar), "竖线未对齐:\n{rendered}");
    }

    /// 宽度合规的提交仍通过，文件同样不被改写。
    #[test]
    fn hook_accepts_wrapped_message_without_rewrite() {
        let path = temp_message_path("wrapped-ok");
        let message = format!(
            "fix(governance): 保留正文原样\n\n{}\n{}\n\nRefs: #1536\n",
            "字".repeat(36),
            "字".repeat(36)
        );
        std::fs::write(&path, &message).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
        let after = std::fs::read_to_string(&path).expect("message should be read back");
        std::fs::remove_file(&path).expect("test commit message should be removed");

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(after, message);
    }

    #[test]
    fn rejects_ai_tool_coauthor_in_commit_message_file() {
        let path = temp_message_path("ai-coauthor");
        let message = VALID_MESSAGE.replace(
            "Refs: #23\n",
            "Co-authored-by: Codex <noreply@openai.com>\nRefs: #23\n",
        );
        std::fs::write(&path, message).expect("test commit message should be written");

        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

        std::fs::remove_file(&path).expect("test commit message should be removed");
        let error = result.expect_err("AI tool co-author should fail");
        assert!(error.contains("不得标注 AI 工具"));
    }

    fn temp_message_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("laneflow-xtask-{name}-{}.txt", std::process::id()))
    }
}
