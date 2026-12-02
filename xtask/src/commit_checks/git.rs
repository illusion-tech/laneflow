//! Git 子进程边界与 CI 事件范围推导。
//!
//! 将外部进程调用（`git log`、`git rev-list`、`git interpret-trailers`）与 GitHub Actions
//! 环境变量解析集中在本模块，保证规则校验层保持纯函数语义。

use std::env;
use std::io::Write;
use std::process::{Command, Stdio};

/// 调用 `git interpret-trailers --parse --no-divider` 解析提交末尾 trailer 键值对。
pub(crate) fn run_interpret_trailers(message: &str) -> Result<Vec<(String, String)>, String> {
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

    Ok(stdout
        .lines()
        .filter_map(parse_trailer_output_line)
        .collect())
}

fn parse_trailer_output_line(line: &str) -> Option<(String, String)> {
    let (key, value) = line.split_once(':')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    Some((key.to_string(), value.trim().to_string()))
}

fn isolate_git_config(command: &mut Command) {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_config_path())
        .env("GIT_CONFIG_SYSTEM", null_config_path())
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS");
    for key in env::vars().map(|(key, _)| key) {
        if key.starts_with("GIT_CONFIG_KEY_") || key.starts_with("GIT_CONFIG_VALUE_") {
            command.env_remove(key);
        }
    }
}

fn null_config_path() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// 从 CI 的 GitHub Actions 环境变量推导待校验的 commit rev-range。
pub(crate) fn commit_range_from_env() -> Result<String, String> {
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

pub(crate) fn commit_range_from_event(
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
pub(crate) struct PushEventPayload {
    pub(crate) before: Option<String>,
    pub(crate) after: Option<String>,
}

#[derive(serde::Deserialize)]
pub(crate) struct MergeGroupEventPayload {
    pub(crate) merge_group: MergeGroupPayload,
}

#[derive(serde::Deserialize)]
pub(crate) struct MergeGroupPayload {
    pub(crate) base_sha: Option<String>,
    pub(crate) head_sha: Option<String>,
}

pub(crate) fn push_event_payload(payload: &str) -> Option<PushEventPayload> {
    serde_json::from_str(payload).ok()
}

pub(crate) fn merge_group_event_payload(payload: &str) -> Option<MergeGroupEventPayload> {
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

/// 列出指定 rev-range 内全部非 merge commit 的完整哈希（按时间正序）。
pub(crate) fn commit_hashes(commit_range: &str) -> Result<Vec<String>, String> {
    let output = git(["rev-list", "--no-merges", "--reverse", commit_range])?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// 读取单个 commit 的 `(author_name, author_email, full_message)`。
pub(crate) fn read_commit(commit_hash: &str) -> Result<(String, String, String), String> {
    let message = git(["log", "-1", "--format=%B", commit_hash])?;
    let author_name = git(["log", "-1", "--format=%an", commit_hash])?;
    let author_email = git(["log", "-1", "--format=%ae", commit_hash])?;
    Ok((
        author_name.trim().to_string(),
        author_email.trim().to_string(),
        message,
    ))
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
