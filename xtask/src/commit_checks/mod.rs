//! 提交信息校验：Conventional Commits 标题、正文篇幅与行宽、破坏性变更、`Refs:`/`Closes:`
//! 与成对的 `Harness:`/`Model:` 登记校验。
//!
//! 入口层只负责读取文件或 Git 提交、构建一次解析的 [`document::CommitDocument`]、
//! 汇总各规则模块产出的通用 [`Diagnostic`] 并调用 `diagnostics` 渲染器。

mod body;
pub(crate) mod commit_harnesses;
pub(crate) mod commit_models;
mod document;
mod git;
mod title;
mod trailers;

#[cfg(test)]
mod tests;

use crate::diagnostics::{Diagnostic, render_block, render_prefixed};

use document::{CommitDocument, normalize_line_endings, strip_commit_message_comments};
use title::is_allowed_dependabot_commit;

/// 读取并校验单个 commit message 文件（commit-msg 钩子入口）：归一化换行，剥离 Git 注释行与
/// 剪刀线之后的内容，按合同校验。**不修改文件**——折行由提交者自行完成，这里只给诊断。
pub(crate) fn check_commit_message_file(path: &str) -> Result<(), String> {
    let message = std::fs::read_to_string(path)
        .map_err(|err| format!("无法读取 commit message 文件 `{path}`: {err}"))?;
    let message = normalize_line_endings(&message);
    let (message, line_map) = strip_commit_message_comments(&message);
    let diagnostics = line_map.remap(validate_message_diagnostics(&message, false));

    if diagnostics.is_empty() {
        println!("已校验 commit message 文件: {path}");
        Ok(())
    } else {
        Err(render_block("Commit message 校验失败：", &diagnostics))
    }
}

/// 校验提交范围内全部非 merge commit 的 message；范围取显式 rev-range，缺省时从 CI 的 GitHub event 环境变量推导。
pub(crate) fn check_commit_messages(explicit_range: Option<&str>) -> Result<(), String> {
    let commit_range = match explicit_range {
        Some(commit_range) => commit_range.to_string(),
        None => git::commit_range_from_env()?,
    };

    let commits = git::commit_hashes(&commit_range)?;
    if commits.is_empty() {
        println!("提交范围内没有非 merge commit: {commit_range}");
        return Ok(());
    }

    let mut errors = Vec::new();
    for commit_hash in &commits {
        let (author_name, author_email, message) = git::read_commit(commit_hash)?;
        errors.extend(commit_message_errors(
            commit_hash,
            &author_name,
            &author_email,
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

fn commit_message_errors(
    commit_hash: &str,
    author_name: &str,
    author_email: &str,
    message: &str,
) -> Vec<String> {
    let dependabot_exempt = is_allowed_dependabot_commit(author_name, author_email, message);
    let title = message.lines().next().unwrap_or_default();
    let short_hash = commit_hash.chars().take(12).collect::<String>();
    let prefix = format!("{short_hash} {title}");
    render_prefixed(
        &prefix,
        &validate_message_diagnostics(message, dependabot_exempt),
    )
}

/// 全套提交信息规则的**唯一编排入口**，返回通用 [`Diagnostic`]。
fn validate_message_diagnostics(message: &str, dependabot_exempt: bool) -> Vec<Diagnostic> {
    let doc = match CommitDocument::parse_with_git(message) {
        Ok(doc) => doc,
        Err(error) => return vec![Diagnostic::plain(error)],
    };

    let mut diagnostics = title::title_diagnostics(&doc, dependabot_exempt);
    diagnostics.extend(trailers::trailer_diagnostics(&doc, dependabot_exempt));
    // Dependabot 的正文由上游生成，窄豁免同样免除正文规则。
    if !dependabot_exempt {
        diagnostics.extend(body::body_diagnostics(&doc));
    }
    diagnostics
}
