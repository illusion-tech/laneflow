//! 主干默认测试的复用判定与只读影子对照（#1786）。
//!
//! [`SuccessReceipt`]（成功回执）由合并组一侧经 Actions 查证后产出；
//! [`ExpectedEvidence`]（预期证据）在影子阶段取自 `main` 已完成的默认测试日志，
//! 前置判定启用后取自本轮环境与可执行测试清单；[`judge`] 比较两者。
//! CI 仍照常执行默认测试，本命令只出报告。

use std::collections::BTreeSet;
use std::process::Command;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::workspace_test_receipt::{
    Configuration, ExpectedEvidence, Scope, Source, SuccessReceipt, TestResults, Verdict, judge,
};
use super::{append_step_summary, workspace_tests};

const WORKFLOW_PATH: &str = ".github/workflows/ci.yml";
const DEFAULT_JOB: &str = "Rust default checks";
const TEST_STEP: &str = "Run workspace tests";
const ENV_PREFIXES: [&str; 3] = ["RUST", "CARGO_", "NEXTEST_"];

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    run_attempt: u64,
    workflow_id: u64,
    event: String,
    path: String,
    head_sha: String,
    head_branch: String,
    repository: Repository,
    head_repository: Repository,
    conclusion: Option<String>,
}

impl Run {
    fn belongs_to(&self, repository: &str) -> bool {
        self.path == WORKFLOW_PATH
            && self.repository.full_name == repository
            && self.head_repository.full_name == repository
            && self.head_sha.len() == 40
            && self.head_sha.bytes().all(|c| c.is_ascii_hexdigit())
    }

    fn is_source_for(&self, main: &Self, repository: &str) -> bool {
        self.belongs_to(repository)
            && self.workflow_id == main.workflow_id
            && self.head_sha == main.head_sha
            && self.event == "merge_group"
            && self.head_branch.starts_with("gh-readonly-queue/main/")
            && self.conclusion.as_deref() == Some("success")
    }
}

#[derive(Deserialize)]
struct Runs {
    total_count: usize,
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Step {
    name: String,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    run_id: u64,
    run_attempt: u64,
    head_sha: String,
    name: String,
    conclusion: Option<String>,
    steps: Vec<Step>,
}

impl Job {
    fn step(&self, name: &str) -> Option<&str> {
        self.steps
            .iter()
            .find(|step| step.name == name)?
            .conclusion
            .as_deref()
    }

    fn nextest(&self) -> Option<&str> {
        let prefix = "Install cargo-nextest ";
        let step = self
            .steps
            .iter()
            .find(|step| step.name.starts_with(prefix))?;
        let version = step.name.strip_prefix(prefix)?;
        (step.conclusion.as_deref() == Some("success")
            && !version.is_empty()
            && version.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            && self.step(&format!("Fetch cargo-nextest {version}")) == Some("success"))
        .then_some(version)
    }
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

/// 读取 GitHub API 的一条路径。生产经 GitHub CLI；测试给固定应答。
trait Transport {
    fn get(&self, endpoint: &str, subject: &str) -> Result<String, String>;
}

struct GhCli;

impl Transport for GhCli {
    fn get(&self, endpoint: &str, subject: &str) -> Result<String, String> {
        let mut command = Command::new("gh");
        command.args(["api", endpoint]);
        if endpoint.ends_with("/logs") {
            // Runner 日志含终端颜色控制序列，子进程输出只供解析。
            command.arg("--allow-escape-sequences");
        }
        let result = command
            .output()
            .map_err(|_| "无法启动 GitHub CLI".to_owned())?;
        // 下载日志时 HTTP 错误可携带有时限的下载地址。
        if !result.status.success() {
            return Err(format!("GitHub API 无法读取{subject}"));
        }
        String::from_utf8(result.stdout).map_err(|_| format!("{subject}不是有效的 UTF-8"))
    }
}

struct Github<'a> {
    repository: &'a str,
    transport: &'a dyn Transport,
}

impl Github<'_> {
    fn get(&self, path: &str, subject: &str) -> Result<String, String> {
        self.transport
            .get(&format!("repos/{}/{}", self.repository, path), subject)
    }

    fn json<T: DeserializeOwned>(&self, path: &str, subject: &str) -> Result<T, String> {
        serde_json::from_str(&self.get(path, subject)?)
            .map_err(|_| format!("{subject}的 Actions 元数据格式无法识别"))
    }

    fn default_job(&self, run: &Run, event: &str) -> Result<Job, String> {
        let jobs: Jobs = self.json(
            &format!(
                "actions/runs/{}/attempts/{}/jobs?per_page=100",
                run.id, run.run_attempt
            ),
            &format!("{event}的 job"),
        )?;
        let mut defaults = jobs.jobs.into_iter().filter(|job| job.name == DEFAULT_JOB);
        let job = defaults
            .next()
            .ok_or_else(|| format!("{event}缺少独立的默认测试 job"))?;
        if defaults.next().is_some()
            || job.run_id != run.id
            || job.run_attempt != run.run_attempt
            || job.head_sha != run.head_sha
        {
            return Err(format!("{event}的默认测试 job 身份无法确认"));
        }
        if job.conclusion.as_deref() != Some("success") {
            return Err(format!("{event}的默认测试 job 没有成功记录"));
        }
        Ok(job)
    }

    fn job_log(&self, job: &Job) -> Result<String, String> {
        let path = format!("actions/jobs/{}/logs", job.id);
        let subject = format!(" job {} 的日志", job.id);
        // 下载日志偶发瞬时失败，重试一次。
        self.get(&path, &subject)
            .or_else(|_| self.get(&path, &subject))
    }
}

/// 一份完整的 job 日志里能读到的事实：有效配置与测试结果。
struct LogFacts {
    configuration: Configuration,
    results: TestResults,
}

fn runner_line(line: &str) -> &str {
    line.split_once("Z ").map_or(line, |(_, body)| body).trim()
}

fn field<'a>(lines: &[&'a str], prefix: &str) -> Option<&'a str> {
    let mut values = lines.iter().filter_map(|line| line.strip_prefix(prefix));
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

const FULL_SCOPE: &str = "Cargo 参数或 nextest 过滤条件未证明完整默认测试范围";

impl LogFacts {
    /// `nextest` 取自经 Actions 查证的安装步骤：日志本身不记它实际使用的版本。
    fn parse(log: &str, sha: &str, nextest: &str) -> Result<Self, &'static str> {
        let lines: Vec<_> = log.lines().map(runner_line).collect();
        let start = lines
            .iter()
            .position(|line| {
                line.starts_with("##[group]Run cargo ") && line.contains(" -- run-workspace-tests ")
            })
            .ok_or("缺少默认测试的启动记录")?;
        let setup = &lines[..start];
        if !setup
            .windows(2)
            .any(|pair| pair[0].contains("git log -1 --format=%H") && pair[1] == sha)
        {
            return Err("checkout 日志无法确认与 Actions 运行相同的提交");
        }
        let image = setup
            .iter()
            .position(|line| line.starts_with("Image: ubuntu-"))
            .and_then(|i| {
                let version = *setup.get(i + 1)?;
                version
                    .starts_with("Version: ")
                    .then_some([setup[i], version])
            })
            .ok_or("缺少 runner 镜像信息")?;
        let rustc = field(setup, "rustc 1.").ok_or("缺少实际 rustc 版本")?;
        let cargo = field(setup, "cargo 1.").ok_or("缺少实际 Cargo 版本")?;
        let step = &lines[start + 1..];
        let env_end = step
            .iter()
            .position(|line| *line == "##[endgroup]")
            .ok_or("缺少默认测试的步骤环境")?;
        let (env, output) = (&step[..env_end], &step[env_end + 1..]);
        let packages = field(env, "WORKSPACE_PACKAGES: ")
            .filter(|packages| *packages == workspace_tests::ALL)
            .ok_or("默认测试步骤的包范围不是完整 workspace")?;
        let output = output
            .split(|line| line.starts_with("##[group]Run "))
            .next()
            .ok_or("缺少默认测试输出")?;
        let cargo_args = workspace_tests::workspace_args().join(" ");
        let cargo_args = field(output, "workspace 默认测试的 Cargo 构建参数：")
            .filter(|args| *args == cargo_args.as_str())
            .ok_or(FULL_SCOPE)?;
        let nextest_filter = field(output, "workspace 默认测试的 nextest 过滤条件：")
            .filter(|filter| *filter == workspace_tests::DEFAULT_FILTER)
            .ok_or(FULL_SCOPE)?;
        let environment = env
            .iter()
            .filter_map(|line| line.split_once(": "))
            .filter(|(name, _)| ENV_PREFIXES.iter().any(|prefix| name.starts_with(prefix)))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let results = parse_results(output)?;
        Ok(Self {
            configuration: Configuration {
                runner: [image[0].to_owned(), image[1].to_owned()],
                rustc: format!("rustc 1.{rustc}"),
                cargo: format!("cargo 1.{cargo}"),
                nextest: nextest.to_owned(),
                command: lines[start].to_owned(),
                scope: Scope {
                    packages: packages.to_owned(),
                    cargo_args: cargo_args.split_whitespace().map(str::to_owned).collect(),
                    nextest_filter: nextest_filter.to_owned(),
                },
                environment,
            },
            results,
        })
    }
}

fn parse_results(output: &[&str]) -> Result<TestResults, &'static str> {
    let incomplete = "缺少完整且成功的 nextest 测试结果";
    let summary = field(output, "Summary [").ok_or(incomplete)?;
    let (elapsed, counts) = summary.split_once("s]").ok_or(incomplete)?;
    let elapsed = elapsed.trim().parse::<f64>().map_err(|_| incomplete)?;
    let (total, result) = counts.trim().split_once(" tests run: ").ok_or(incomplete)?;
    let total = total.parse::<usize>().map_err(|_| incomplete)?;
    let (passed, rest) = result.split_once(" passed").ok_or(incomplete)?;
    if total == 0 || passed.parse::<usize>() != Ok(total) || !elapsed.is_finite() || elapsed < 0.0 {
        return Err(incomplete);
    }
    let rest = if let Some(slow) = rest.strip_prefix(" (") {
        let (count, rest) = slow.split_once(" slow)").ok_or(incomplete)?;
        count.parse::<usize>().map_err(|_| incomplete)?;
        rest
    } else {
        rest
    };
    let skipped = if rest.is_empty() {
        0
    } else {
        rest.strip_prefix(", ")
            .and_then(|rest| rest.strip_suffix(" skipped"))
            .and_then(|count| count.parse::<usize>().ok())
            .ok_or(incomplete)?
    };
    let mut cases = BTreeSet::new();
    for (index, line) in output
        .iter()
        .filter_map(|line| line.strip_prefix("PASS ["))
        .enumerate()
    {
        let (_, verdict) = line.split_once("] (").ok_or(incomplete)?;
        let (ordinal, case) = verdict.split_once(") ").ok_or(incomplete)?;
        let (number, reported_total) = ordinal.split_once('/').ok_or(incomplete)?;
        if number.trim().parse::<usize>() != Ok(index + 1)
            || reported_total.trim().parse::<usize>() != Ok(total)
            || case.split_once(' ').is_none()
            || !cases.insert(case)
        {
            return Err(incomplete);
        }
    }
    if cases.len() != total {
        return Err(incomplete);
    }
    Ok(TestResults {
        passed: cases.into_iter().map(str::to_owned).collect(),
        skipped,
        elapsed_seconds: elapsed,
    })
}

/// 合并组一侧：经 Actions 查证来源，再从它的日志取成功回执。
/// 任何一项不成立都不产出回执。来源身份一经确认就先把 job 链接记进报告：
/// 后面的证据不足时，回退报告里仍有可以直接定位的来源。
fn source_receipt(
    github: &Github<'_>,
    main: &Run,
    details: &mut Vec<String>,
) -> Result<SuccessReceipt, String> {
    let candidates: Runs = github.json(
        &format!(
            "actions/workflows/{}/runs?event=merge_group&head_sha={}&per_page=2",
            main.workflow_id, main.head_sha,
        ),
        "同提交的合并组运行",
    )?;
    if candidates.total_count == 0 {
        return Err("未找到同提交的合并组 CI".to_owned());
    }
    let [group] = candidates.workflow_runs.as_slice() else {
        return Err("同提交的合并组 CI 无法唯一确认".to_owned());
    };
    if candidates.total_count != 1 || !group.is_source_for(main, github.repository) {
        return Err("合并组 CI 尚未成功或仓库、工作流、提交身份不符".to_owned());
    }
    let job = github.default_job(group, "合并组")?;
    details.push(format!(
        "- [合并组默认检查](https://github.com/{}/actions/runs/{}/job/{})（第 {} 次尝试）。",
        github.repository, group.id, job.id, group.run_attempt
    ));
    if job.step(TEST_STEP) != Some("success") {
        return Err("合并组的默认测试步骤没有成功记录".to_owned());
    }
    let nextest = job.nextest().ok_or("无法确认合并组的 nextest 版本")?;
    let facts = LogFacts::parse(&github.job_log(&job)?, &group.head_sha, nextest)
        .map_err(|error| format!("合并组{error}"))?;
    let source = Source {
        repository: github.repository.to_owned(),
        workflow_path: WORKFLOW_PATH.to_owned(),
        workflow_id: group.workflow_id,
        run_id: group.id,
        run_attempt: group.run_attempt,
        event: group.event.clone(),
        head_sha: group.head_sha.clone(),
        head_branch: group.head_branch.clone(),
        job_id: job.id,
    };
    Ok(SuccessReceipt::new(
        source,
        facts.configuration,
        facts.results,
    ))
}

/// `main` 一侧的预期证据。影子阶段取自本次已完成的默认测试日志；前置判定启用后
/// 改为取自本轮环境与可执行测试清单，比较与报告不变。
fn observed_evidence(
    github: &Github<'_>,
    main: &Run,
    job: &Job,
) -> Result<(ExpectedEvidence, TestResults), String> {
    let nextest = job.nextest().ok_or("无法确认 main 的 nextest 版本")?;
    let facts = LogFacts::parse(&github.job_log(job)?, &main.head_sha, nextest)
        .map_err(|error| format!("main {error}"))?;
    Ok((
        ExpectedEvidence {
            repository: github.repository.to_owned(),
            workflow_path: WORKFLOW_PATH.to_owned(),
            head_sha: main.head_sha.clone(),
            configuration: facts.configuration,
            executable: facts.results.passed.clone(),
            skipped: facts.results.skipped,
        },
        facts.results,
    ))
}

fn audit(
    github: &Github<'_>,
    run_id: u64,
    attempt: u64,
    details: &mut Vec<String>,
) -> Result<&'static str, String> {
    let main: Run = github.json(
        &format!("actions/runs/{run_id}/attempts/{attempt}"),
        "待核对的 workflow run",
    )?;
    if !main.belongs_to(github.repository)
        || main.id != run_id
        || main.run_attempt != attempt
        || main.event != "push"
        || main.head_branch != "main"
    {
        return Err("输入运行不是本仓库 CI 的 main push".to_owned());
    }
    details.push(format!("- 提交 `{}`。", main.head_sha));
    let main_job = github.default_job(&main, "main")?;
    details.push(format!(
        "- [main 默认检查](https://github.com/{}/actions/runs/{run_id}/job/{})（第 {attempt} 次尝试）。",
        github.repository, main_job.id
    ));
    match main_job.step(TEST_STEP) {
        Some("skipped") => return Ok("不适用。本次 main 默认测试步骤已由路径门跳过。"),
        Some("success") => {}
        _ => return Err("main 的默认测试步骤没有成功记录".to_owned()),
    }
    let receipt = source_receipt(github, &main, details)?;
    let (expected, results) = observed_evidence(github, &main, &main_job)?;
    match judge(&receipt, &expected) {
        Verdict::Reusable => {
            details.push(format!(
                "- 镜像及版本、Rust / Cargo、nextest {}、完整包范围、过滤条件和日志中的构建与测试环境一致。",
                receipt.configuration.nextest
            ));
            details.push(format!(
                "- 通过的 {} 项用例逐项一致，两边均跳过 {} 项。main 实际测试执行 {:.3} 秒。",
                expected.executable.len(),
                expected.skipped,
                results.elapsed_seconds
            ));
            Ok("可复用。提交、观测到的配置和完整默认测试结果一致。")
        }
        Verdict::Fallback(reasons) => {
            let names = reasons
                .iter()
                .map(|reason| reason.describe())
                .collect::<Vec<_>>()
                .join("、");
            Err(format!("{names}与本次预期不一致或无法确认。"))
        }
    }
}

/// 报告首行：可复用或不适用照写，其余一律以「回退」开头并保留原因。
fn framed(decision: Result<&'static str, String>) -> String {
    decision.map_or_else(|reason| format!("回退。{reason}"), str::to_owned)
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [run_id, attempt] = args else {
        return Err("audit-workspace-test-reuse 需要 workflow run ID 与 attempt".to_owned());
    };
    let run_id = run_id
        .parse::<u64>()
        .map_err(|_| "无效的 workflow run ID")?;
    let attempt = attempt
        .parse::<u64>()
        .map_err(|_| "无效的 workflow run attempt")?;
    let repository = std::env::var("GITHUB_REPOSITORY").map_err(|_| "缺少 GITHUB_REPOSITORY")?;
    let github = Github {
        repository: &repository,
        transport: &GhCli,
    };
    let mut details = Vec::new();
    let decision = framed(audit(&github, run_id, attempt, &mut details));
    if std::env::var_os("GITHUB_STEP_SUMMARY").is_some() {
        println!("{decision}");
    }
    let report = format!(
        "### workspace 默认测试复用影子判定\n\n{decision}\n\n{}",
        details.join("\n")
    );
    append_step_summary(&report)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::workspace_test_receipt::Reason;
    use super::*;

    const REPOSITORY: &str = "illusion-tech/laneflow";
    const PREFIX: &str = "repos/illusion-tech/laneflow/";
    const SHA: &str = "0ebc8a2f1cf5d31120038cc9963df4ae3b866b20";
    const OTHER_SHA: &str = "6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97";
    const NEXTEST: &str = "0.9.145";
    const LOG: &str = "\
Image: ubuntu-26.04
Version: 20261116.88.1
[command]/usr/bin/git log -1 --format=%H
0ebc8a2f1cf5d31120038cc9963df4ae3b866b20
rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo 1.99.1 (5f94df478 2026-08-27)
##[group]Run cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\"
env:
  WORKSPACE_PACKAGES: *
  RUSTFLAGS: -C link-arg=-fuse-ld=lld
  SCCACHE_GHA_RW_MODE: READ_ONLY
##[endgroup]
workspace 默认测试的 Cargo 构建参数：--workspace --exclude laneflow-urban-harness --exclude laneflow-urban-generator
workspace 默认测试的 nextest 过滤条件：not (binary(corridor_traffic_smoke))
  Starting 2 tests across 1 binary (91 tests and 1 binary skipped)
     PASS [   1.000s] (   1/2) laneflow-example test::first
     PASS [   2.000s] (   2/2) laneflow-example test::second
  Summary [   3.000s] 2 tests run: 2 passed (1 slow), 91 skipped
##[group]Run cargo test --workspace --doc --locked
  Summary [   2.000s] 1 test run: 1 passed";

    #[test]
    fn workspace_logs_compare_config_and_passed_cases() {
        let main = LOG.replace("READ_ONLY", "READ_WRITE");
        let group = LogFacts::parse(LOG, SHA, NEXTEST).unwrap();
        assert_eq!(group.results.passed.len(), 2);
        assert_eq!(group.results.skipped, 91);
        let log = LogFacts::parse(&main, SHA, NEXTEST).unwrap();
        assert!(
            group
                .configuration
                .differences(&log.configuration)
                .is_empty()
        );
        assert_eq!(group.results.passed, log.results.passed);
        // 缓存读写模式按事件不同，不在比较范围内。
        assert!(
            !group
                .configuration
                .environment
                .contains_key("SCCACHE_GHA_RW_MODE")
        );

        let changed = main.replace("Version: 20261116.88.1", "Version: 20261116.202.1");
        let log = LogFacts::parse(&changed, SHA, NEXTEST).unwrap();
        assert_eq!(
            group.configuration.differences(&log.configuration),
            [Reason::RunnerImage]
        );
        let changed = main.replace("test::second", "test::third");
        let log = LogFacts::parse(&changed, SHA, NEXTEST).unwrap();
        assert_ne!(group.results.passed, log.results.passed);
    }

    #[test]
    fn workspace_logs_require_full_scope_checkout_and_complete_results() {
        for (from, to) in [
            (
                "WORKSPACE_PACKAGES: *",
                "WORKSPACE_PACKAGES: laneflow-runtime",
            ),
            ("--workspace --exclude", "-p laneflow-runtime --exclude"),
            ("test::second", "test::first"),
            ("PASS [   1.000s]", "FAIL [   1.000s]"),
            ("2 passed (1 slow)", "1 passed, 1 failed"),
            (SHA, OTHER_SHA),
        ] {
            assert!(
                LogFacts::parse(&LOG.replace(from, to), SHA, NEXTEST).is_err(),
                "{from}"
            );
        }
    }

    /// 只认登记过的路径的 GitHub API。
    struct Canned<'a> {
        responses: &'a BTreeMap<String, String>,
    }

    impl Transport for Canned<'_> {
        fn get(&self, endpoint: &str, subject: &str) -> Result<String, String> {
            let path = endpoint.strip_prefix(PREFIX).expect("只读本仓库");
            self.responses
                .get(path)
                .cloned()
                .ok_or_else(|| format!("GitHub API 无法读取{subject}"))
        }
    }

    type Responses = BTreeMap<String, String>;

    const MAIN_RUN: &str = "actions/runs/900/attempts/1";
    const MAIN_JOBS: &str = "actions/runs/900/attempts/1/jobs?per_page=100";
    const CANDIDATES: &str = "actions/workflows/7/runs?event=merge_group&head_sha=0ebc8a2f1cf5d31120038cc9963df4ae3b866b20&per_page=2";
    const GROUP_JOBS: &str = "actions/runs/100/attempts/1/jobs?per_page=100";
    const MAIN_LOG: &str = "actions/jobs/501/logs";
    const GROUP_LOG: &str = "actions/jobs/500/logs";
    const STEPS: [(&str, &str); 3] = [
        ("Install cargo-nextest 0.9.145", "success"),
        ("Fetch cargo-nextest 0.9.145", "success"),
        ("Run workspace tests", "success"),
    ];

    fn run_body(
        id: u64,
        event: &str,
        sha: &str,
        branch: &str,
        conclusion: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "run_attempt": 1,
            "workflow_id": 7,
            "event": event,
            "path": WORKFLOW_PATH,
            "head_sha": sha,
            "head_branch": branch,
            "repository": {"full_name": REPOSITORY},
            "head_repository": {"full_name": REPOSITORY},
            "conclusion": conclusion,
        })
    }

    fn job_body(id: u64, run_id: u64, sha: &str, steps: &[(&str, &str)]) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "run_id": run_id,
            "run_attempt": 1,
            "head_sha": sha,
            "name": DEFAULT_JOB,
            "conclusion": "success",
            "steps": steps
                .iter()
                .map(|(name, conclusion)| {
                    serde_json::json!({"name": name, "conclusion": conclusion})
                })
                .collect::<Vec<_>>(),
        })
    }

    fn jobs_body(job: serde_json::Value) -> String {
        serde_json::json!({"jobs": [job]}).to_string()
    }

    fn group_run() -> serde_json::Value {
        run_body(
            100,
            "merge_group",
            SHA,
            "gh-readonly-queue/main/pr-1-abc",
            "success",
        )
    }

    fn candidates_body(runs: &[serde_json::Value]) -> String {
        serde_json::json!({"total_count": runs.len(), "workflow_runs": runs}).to_string()
    }

    fn responses() -> Responses {
        Responses::from([
            (
                MAIN_RUN.to_owned(),
                run_body(900, "push", SHA, "main", "success").to_string(),
            ),
            (
                MAIN_JOBS.to_owned(),
                jobs_body(job_body(501, 900, SHA, &STEPS)),
            ),
            (CANDIDATES.to_owned(), candidates_body(&[group_run()])),
            (
                GROUP_JOBS.to_owned(),
                jobs_body(job_body(500, 100, SHA, &STEPS)),
            ),
            (MAIN_LOG.to_owned(), LOG.replace("READ_ONLY", "READ_WRITE")),
            (GROUP_LOG.to_owned(), LOG.to_owned()),
        ])
    }

    fn audit_with(responses: &Responses) -> (Result<&'static str, String>, Vec<String>) {
        let github = Github {
            repository: REPOSITORY,
            transport: &Canned { responses },
        };
        let mut details = Vec::new();
        let decision = audit(&github, 900, 1, &mut details);
        (decision, details)
    }

    #[test]
    fn audit_reuses_when_the_merge_group_receipt_matches_the_main_run() {
        let (decision, details) = audit_with(&responses());
        assert_eq!(
            decision,
            Ok("可复用。提交、观测到的配置和完整默认测试结果一致。")
        );
        let report = details.join("\n");
        assert!(report.contains("actions/runs/900/job/501"), "{report}");
        assert!(report.contains("actions/runs/100/job/500"), "{report}");
        assert!(report.contains("nextest 0.9.145、完整包范围"), "{report}");
        assert!(
            report.contains(
                "通过的 2 项用例逐项一致，两边均跳过 91 项。main 实际测试执行 3.000 秒。"
            ),
            "{report}"
        );
    }

    #[test]
    fn audit_reports_not_applicable_when_main_skipped_the_default_tests() {
        let mut responses = responses();
        let steps = [
            ("Install cargo-nextest 0.9.145", "success"),
            ("Fetch cargo-nextest 0.9.145", "success"),
            ("Run workspace tests", "skipped"),
        ];
        responses.insert(
            MAIN_JOBS.to_owned(),
            jobs_body(job_body(501, 900, SHA, &steps)),
        );
        assert_eq!(
            audit_with(&responses).0,
            Ok("不适用。本次 main 默认测试步骤已由路径门跳过。")
        );
    }

    #[test]
    fn audit_rejects_unverifiable_runs_and_inconsistent_evidence() {
        type Change = Box<dyn Fn(&mut Responses)>;
        let not_main = "输入运行不是本仓库 CI 的 main push";
        let not_source = "合并组 CI 尚未成功或仓库、工作流、提交身份不符";
        let cases: Vec<(&str, Change, &str)> = vec![
            (
                "输入运行是定时全量",
                Box::new(|r| {
                    r.insert(
                        MAIN_RUN.to_owned(),
                        run_body(900, "schedule", SHA, "main", "success").to_string(),
                    );
                }),
                not_main,
            ),
            (
                "输入运行不在 main",
                Box::new(|r| {
                    r.insert(
                        MAIN_RUN.to_owned(),
                        run_body(900, "push", SHA, "ci/x", "success").to_string(),
                    );
                }),
                not_main,
            ),
            (
                "输入运行属于别的 workflow",
                Box::new(|r| {
                    let mut other = run_body(900, "push", SHA, "main", "success");
                    other["path"] = serde_json::json!(".github/workflows/other.yml");
                    r.insert(MAIN_RUN.to_owned(), other.to_string());
                }),
                not_main,
            ),
            (
                "输入运行来自别的仓库",
                Box::new(|r| {
                    let mut fork = run_body(900, "push", SHA, "main", "success");
                    fork["repository"] = serde_json::json!({"full_name": "someone/laneflow"});
                    r.insert(MAIN_RUN.to_owned(), fork.to_string());
                }),
                not_main,
            ),
            (
                "输入运行的 head 在 fork 上",
                Box::new(|r| {
                    let mut fork = run_body(900, "push", SHA, "main", "success");
                    fork["head_repository"] = serde_json::json!({"full_name": "someone/laneflow"});
                    r.insert(MAIN_RUN.to_owned(), fork.to_string());
                }),
                not_main,
            ),
            (
                "main 的默认测试 job 失败",
                Box::new(|r| {
                    let mut job = job_body(501, 900, SHA, &STEPS);
                    job["conclusion"] = serde_json::json!("failure");
                    r.insert(MAIN_JOBS.to_owned(), jobs_body(job));
                }),
                "main的默认测试 job 没有成功记录",
            ),
            (
                "main 有两个同名 job",
                Box::new(|r| {
                    r.insert(
                        MAIN_JOBS.to_owned(),
                        serde_json::json!({"jobs": [job_body(501, 900, SHA, &STEPS), job_body(502, 900, SHA, &STEPS)]}).to_string(),
                    );
                }),
                "main的默认测试 job 身份无法确认",
            ),
            (
                "main 的 job 属于别的提交",
                Box::new(|r| {
                    r.insert(
                        MAIN_JOBS.to_owned(),
                        jobs_body(job_body(501, 900, OTHER_SHA, &STEPS)),
                    );
                }),
                "main的默认测试 job 身份无法确认",
            ),
            (
                "main 的 job 属于别的运行",
                Box::new(|r| {
                    r.insert(
                        MAIN_JOBS.to_owned(),
                        jobs_body(job_body(501, 901, SHA, &STEPS)),
                    );
                }),
                "main的默认测试 job 身份无法确认",
            ),
            (
                "main 的默认测试步骤失败",
                Box::new(|r| {
                    let steps = [
                        ("Install cargo-nextest 0.9.145", "success"),
                        ("Fetch cargo-nextest 0.9.145", "success"),
                        ("Run workspace tests", "failure"),
                    ];
                    r.insert(
                        MAIN_JOBS.to_owned(),
                        jobs_body(job_body(501, 900, SHA, &steps)),
                    );
                }),
                "main 的默认测试步骤没有成功记录",
            ),
            (
                "main 的 nextest 安装步骤没有成功",
                Box::new(|r| {
                    let steps = [
                        ("Install cargo-nextest 0.9.145", "failure"),
                        ("Fetch cargo-nextest 0.9.145", "success"),
                        ("Run workspace tests", "success"),
                    ];
                    r.insert(
                        MAIN_JOBS.to_owned(),
                        jobs_body(job_body(501, 900, SHA, &steps)),
                    );
                }),
                "无法确认 main 的 nextest 版本",
            ),
            (
                "main 的 nextest 没有取回",
                Box::new(|r| {
                    let steps = [
                        ("Install cargo-nextest 0.9.145", "success"),
                        ("Fetch cargo-nextest 0.9.145", "skipped"),
                        ("Run workspace tests", "success"),
                    ];
                    r.insert(
                        MAIN_JOBS.to_owned(),
                        jobs_body(job_body(501, 900, SHA, &steps)),
                    );
                }),
                "无法确认 main 的 nextest 版本",
            ),
            (
                "没有同提交的合并组 CI",
                Box::new(|r| {
                    r.insert(CANDIDATES.to_owned(), candidates_body(&[]));
                }),
                "未找到同提交的合并组 CI",
            ),
            (
                "同提交的合并组 CI 有两个",
                Box::new(|r| {
                    r.insert(
                        CANDIDATES.to_owned(),
                        candidates_body(&[group_run(), group_run()]),
                    );
                }),
                "同提交的合并组 CI 无法唯一确认",
            ),
            (
                "合并组 CI 没有成功",
                Box::new(|r| {
                    r.insert(
                        CANDIDATES.to_owned(),
                        candidates_body(&[run_body(
                            100,
                            "merge_group",
                            SHA,
                            "gh-readonly-queue/main/pr-1-abc",
                            "failure",
                        )]),
                    );
                }),
                not_source,
            ),
            (
                "合并组 CI 被取消",
                Box::new(|r| {
                    r.insert(
                        CANDIDATES.to_owned(),
                        candidates_body(&[run_body(
                            100,
                            "merge_group",
                            SHA,
                            "gh-readonly-queue/main/pr-1-abc",
                            "",
                        )]),
                    );
                }),
                not_source,
            ),
            (
                "同提交的是 PR 运行",
                Box::new(|r| {
                    r.insert(
                        CANDIDATES.to_owned(),
                        candidates_body(&[run_body(100, "pull_request", SHA, "ci/x", "success")]),
                    );
                }),
                not_source,
            ),
            (
                "合并组运行的提交不同",
                Box::new(|r| {
                    r.insert(
                        CANDIDATES.to_owned(),
                        candidates_body(&[run_body(
                            100,
                            "merge_group",
                            OTHER_SHA,
                            "gh-readonly-queue/main/pr-1-abc",
                            "success",
                        )]),
                    );
                }),
                not_source,
            ),
            (
                "合并组运行不在队列分支",
                Box::new(|r| {
                    r.insert(
                        CANDIDATES.to_owned(),
                        candidates_body(&[run_body(100, "merge_group", SHA, "main", "success")]),
                    );
                }),
                not_source,
            ),
            (
                "合并组运行属于别的 workflow",
                Box::new(|r| {
                    let mut other = group_run();
                    other["workflow_id"] = serde_json::json!(8);
                    r.insert(CANDIDATES.to_owned(), candidates_body(&[other]));
                }),
                not_source,
            ),
            (
                "合并组运行来自 fork",
                Box::new(|r| {
                    let mut fork = group_run();
                    fork["head_repository"] = serde_json::json!({"full_name": "someone/laneflow"});
                    r.insert(CANDIDATES.to_owned(), candidates_body(&[fork]));
                }),
                not_source,
            ),
            (
                "合并组 job 的默认测试步骤失败",
                Box::new(|r| {
                    let steps = [
                        ("Install cargo-nextest 0.9.145", "success"),
                        ("Fetch cargo-nextest 0.9.145", "success"),
                        ("Run workspace tests", "failure"),
                    ];
                    r.insert(
                        GROUP_JOBS.to_owned(),
                        jobs_body(job_body(500, 100, SHA, &steps)),
                    );
                }),
                "合并组的默认测试步骤没有成功记录",
            ),
            (
                "合并组 job 属于别的运行",
                Box::new(|r| {
                    r.insert(
                        GROUP_JOBS.to_owned(),
                        jobs_body(job_body(500, 101, SHA, &STEPS)),
                    );
                }),
                "合并组的默认测试 job 身份无法确认",
            ),
            (
                "合并组的 nextest 版本不同",
                Box::new(|r| {
                    let steps = [
                        ("Install cargo-nextest 0.9.146", "success"),
                        ("Fetch cargo-nextest 0.9.146", "success"),
                        ("Run workspace tests", "success"),
                    ];
                    r.insert(
                        GROUP_JOBS.to_owned(),
                        jobs_body(job_body(500, 100, SHA, &steps)),
                    );
                }),
                "nextest 版本与本次预期不一致或无法确认。",
            ),
            (
                "合并组日志的 runner 版本不同",
                Box::new(|r| {
                    r.insert(
                        GROUP_LOG.to_owned(),
                        LOG.replace("Version: 20261116.88.1", "Version: 20261116.202.1"),
                    );
                }),
                "runner 镜像或版本与本次预期不一致或无法确认。",
            ),
            (
                "合并组日志的 rustc 不同",
                Box::new(|r| {
                    r.insert(
                        GROUP_LOG.to_owned(),
                        LOG.replace("rustc 1.99.1 (58cf8f9c3 2026-10-13)", "rustc 1.99.0 (a)"),
                    );
                }),
                "rustc 版本与本次预期不一致或无法确认。",
            ),
            (
                "合并组日志的环境不同",
                Box::new(|r| {
                    r.insert(
                        GROUP_LOG.to_owned(),
                        LOG.replace("-C link-arg=-fuse-ld=lld", "-C link-arg=-fuse-ld=gold"),
                    );
                }),
                "构建与测试环境与本次预期不一致或无法确认。",
            ),
            (
                "合并组日志的通过用例不同",
                Box::new(|r| {
                    r.insert(
                        GROUP_LOG.to_owned(),
                        LOG.replace("test::second", "test::third"),
                    );
                }),
                "通过用例清单与本次预期不一致或无法确认。",
            ),
            (
                "合并组日志的跳过数量不同",
                Box::new(|r| {
                    r.insert(
                        GROUP_LOG.to_owned(),
                        LOG.replace("91 skipped", "90 skipped"),
                    );
                }),
                "跳过用例数量与本次预期不一致或无法确认。",
            ),
            (
                "合并组日志属于别的提交",
                Box::new(|r| {
                    r.insert(GROUP_LOG.to_owned(), LOG.replace(SHA, OTHER_SHA));
                }),
                "合并组checkout 日志无法确认与 Actions 运行相同的提交",
            ),
            (
                "合并组日志读不到",
                Box::new(|r| drop(r.remove(GROUP_LOG))),
                "GitHub API 无法读取 job 500 的日志",
            ),
            (
                "main 日志读不到",
                Box::new(|r| drop(r.remove(MAIN_LOG))),
                "GitHub API 无法读取 job 501 的日志",
            ),
        ];
        // 来源身份一经确认就写进报告：后面证据不足而回退时，合并组 job 的链接仍在；
        // 停在确认之前（找不到、不唯一、身份不符、job 身份无法确认）的没有链接可写。
        let confirmed = [
            "合并组 job 的默认测试步骤失败",
            "合并组的 nextest 版本不同",
            "合并组日志的 runner 版本不同",
            "合并组日志的 rustc 不同",
            "合并组日志的环境不同",
            "合并组日志的通过用例不同",
            "合并组日志的跳过数量不同",
            "合并组日志属于别的提交",
            "合并组日志读不到",
            // main 一侧的 nextest 与日志在来源确认之后才核对。
            "main 的 nextest 安装步骤没有成功",
            "main 的 nextest 没有取回",
            "main 日志读不到",
        ];
        for (label, change, expected) in cases {
            let mut responses = responses();
            change(&mut responses);
            let (decision, details) = audit_with(&responses);
            assert_eq!(decision, Err(expected.to_owned()), "{label}");
            // 报告首行一律以「回退」开头并保留原因。
            assert_eq!(framed(decision), format!("回退。{expected}"), "{label}");
            assert!(
                !details.iter().any(|line| line.contains("项用例逐项一致")),
                "{label}"
            );
            let linked = details
                .iter()
                .any(|line| line.contains("/actions/runs/100/job/500"));
            assert_eq!(
                linked,
                confirmed.contains(&label),
                "{label}：已确认来源的回退报告须保留合并组 job 链接"
            );
        }
    }
}
