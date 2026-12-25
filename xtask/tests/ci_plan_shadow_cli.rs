//! `ci-plan --shadow` 的进程输出：计划算不出来时，合并组的 job 日志（stdout）
//! 里仍有一行回放结论，summary 里是失败块；别的事件日志里没有这一行。计数
//! 与压行的规则在 `ci_plan` 的单元测试里，这里只守入口的接线。

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct ShadowRun {
    directory: PathBuf,
    summary: PathBuf,
}

impl ShadowRun {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!(
            "laneflow-xtask-shadow-cli-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).expect("temp directory");
        let summary = directory.join("step-summary.md");
        Self { directory, summary }
    }

    /// 以 `event` 事件跑 `ci-plan --shadow`。事件载荷文件不存在，计划算不出来。
    fn xtask(&self, event: &str) -> (Output, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .current_dir(&self.directory)
            .args(["ci-plan", "--shadow"])
            .env("GITHUB_EVENT_NAME", event)
            .env("GITHUB_EVENT_PATH", self.payload())
            .env("GITHUB_STEP_SUMMARY", &self.summary)
            .output()
            .expect("xtask");
        let summary = fs::read_to_string(&self.summary).unwrap_or_default();
        (output, summary)
    }

    fn payload(&self) -> PathBuf {
        self.directory.join("event.json")
    }

    /// 计划算不出来的原因开头：读不到事件载荷。后面是系统的错误原文，各平台不同。
    fn reason_prefix(&self) -> String {
        format!("无法读取事件载荷 `{}`：", self.payload().display())
    }
}

impl Drop for ShadowRun {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

/// 按 logfmt 的通行写法解带引号的值：`\\` 是反斜杠、`\"` 是双引号，别的转义与
/// 提前出现的引号都不合法。
fn unquote(value: &str) -> String {
    let mut out = String::new();
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => match characters.next() {
                Some(escaped @ ('\\' | '"')) => out.push(escaped),
                other => panic!("不合法的转义 {other:?}：{value}"),
            },
            '"' => panic!("引号提前闭合：{value}"),
            _ => out.push(character),
        }
    }
    out
}

/// 合并组的计划算不出来：job 照常成功，日志里恰好一行结论，说明计划失败并带
/// 原因，summary 里是失败块。
#[test]
fn ci_plan_shadow_logs_one_line_when_the_plan_cannot_be_built() {
    let run = ShadowRun::new();
    let (output, summary) = run.xtask("merge_group");
    assert!(
        output.status.success(),
        "影子步骤不让 job 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("stdout 是 UTF-8");
    // 数字是回放任务表的项数，任务表变了这里跟着改。
    let head = "queue-replay plan=failed tasks=15 unavailable reason=\"";
    let quoted = stdout
        .strip_prefix(head)
        .and_then(|rest| rest.strip_suffix("\"\n"))
        .unwrap_or_else(|| panic!("不是一行结论：{stdout}"));
    assert!(!quoted.contains('\n'), "{stdout}");
    let reason = unquote(quoted);
    assert!(reason.starts_with(&run.reason_prefix()), "{reason}");
    assert!(
        summary.contains("⚠️ 影子计划失败：各项检查仍按现行路径门执行。"),
        "{summary}"
    );
    assert!(summary.contains(&run.reason_prefix()), "{summary}");
}

/// 同一次失败落在别的事件上：日志里没有这一行，summary 照旧只有失败块。
#[test]
fn ci_plan_shadow_stays_silent_off_merge_groups() {
    let run = ShadowRun::new();
    let (output, summary) = run.xtask("pull_request");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(summary.contains("⚠️ 影子计划失败"), "{summary}");
    assert!(summary.contains(&run.reason_prefix()), "{summary}");
}
