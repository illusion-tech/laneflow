//! 主干默认测试的复用判定与只读影子对照（#1786）。
//!
//! [`SuccessReceipt`]（成功回执）由合并组一侧经 Actions 查证后产出。这里的事后影子把
//! [`ExpectedEvidence`]（预期证据）取自 `main` 已完成的默认测试日志，[`judge`] 比较两者。
//! CI 仍照常执行默认测试，本命令只出报告：结论写进步骤 summary，另往 job 日志写一行
//! `workspace-test-reuse postjudge=…`，并把前置判定影子
//! ([`super::workspace_test_prejudge`]) 留在同一运行里的结论并排写进报告。两个判定
//! 各自查一次合并组回执：取自同一次运行的同一次尝试时 `prejudge_pair=same_source`，
//! 这只是来源的事实；算不算样本另看 `prejudge_sample`：前置判定的 job 成功、两边都真的
//! 得出过判定（`reusable` 或 `fallback`）才是样本。取不到证据、不适用、job 没成功、
//! 来源不同或缺失各写一行，既不计一致，也不计不一致。
//!
//! 两个判定比的都是单独一个 job（[`DEFAULT_JOB`]）里的完整默认测试。默认测试按组
//! 拆分后（#1464），合并组与 main 都由几个 `Rust default tests (<组名>)` job 承担，
//! 两个判定都不适用：[`split_jobs`] 认出分组 job 就在取证据之前结束，job 照常以
//! 成功结束，结论行写 `not_applicable`。判定按组适配之前不产生样本。

use std::collections::BTreeSet;

use serde::Deserialize;

use super::workspace_test_receipt::{
    Configuration, ExpectedEvidence, LINE_HEAD, Reason, Scope, Source, SuccessReceipt, TestResults,
    Verdict, judge, log_line, read_line,
};
use super::{append_step_summary, workspace_tests};
use crate::github_api::{GhCli, Github};

pub(super) const WORKFLOW_PATH: &str = ".github/workflows/ci.yml";
/// 拆分前单独承担默认测试的 job 的名字。默认测试按组拆分后新的运行里没有它。
pub(super) const DEFAULT_JOB: &str = "Rust default checks";
/// 前置判定影子 job 的名字，与 `ci.yml` 里的一致。
pub(super) const PREJUDGE_JOB: &str = "Workspace default test reuse pre-judgment shadow";
const TEST_STEP: &str = "Run workspace tests";
/// 按组承担默认测试的 job 名字的前缀（#1464 拆分后的 `Rust default tests (<组名>)`）。
const SPLIT_JOB_PREFIX: &str = "Rust default tests (";
/// 默认测试按组拆分时两个影子的结论。复用判定比的是单独一个 job 里的完整默认测试，
/// 拆分后合并组与 main 都没有这样的 job，判定不适用，也不产生样本。
pub(super) const SPLIT_NOTICE: &str =
    "不适用。默认测试已按组拆分，复用判定还没有按组适配，本轮不产生样本。";
pub(super) const ENV_PREFIXES: [&str; 3] = ["RUST", "CARGO_", "NEXTEST_"];

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

/// 命令行给出的那次运行。前置判定也拿它确认自己就跑在这个提交上。
#[derive(Deserialize)]
pub(super) struct Run {
    id: u64,
    run_attempt: u64,
    workflow_id: u64,
    event: String,
    path: String,
    pub(super) head_sha: String,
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
    /// 属于命令行给出的那次运行的这次尝试、这个提交。
    fn belongs_to(&self, run: &Run) -> bool {
        self.run_id == run.id
            && self.run_attempt == run.run_attempt
            && self.head_sha == run.head_sha
    }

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

/// 一次运行的 job 清单。
fn jobs(github: &Github<'_>, run: &Run, event: &str) -> Result<Vec<Job>, String> {
    let jobs: Jobs = github.json(
        &format!(
            "actions/runs/{}/attempts/{}/jobs?per_page=100",
            run.id, run.run_attempt
        ),
        &format!("{event}的 job"),
    )?;
    Ok(jobs.jobs)
}

fn split_jobs(jobs: &[Job]) -> Vec<&str> {
    jobs.iter()
        .filter(|job| job.name.starts_with(SPLIT_JOB_PREFIX))
        .map(|job| job.name.as_str())
        .collect()
}

/// main 那次运行里按组承担默认测试的 job。没有拆分时是空的。
pub(super) fn split_run(github: &Github<'_>, run: &Run) -> Result<Vec<String>, String> {
    Ok(split_jobs(&jobs(github, run, "main")?)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// 合并组或 main 那次运行里承担默认测试的 job：恰有一个，身份对得上，并且成功。
fn default_job<'a>(jobs: &'a [Job], run: &Run, event: &str) -> Result<&'a Job, String> {
    let mut defaults = jobs.iter().filter(|job| job.name == DEFAULT_JOB);
    let job = defaults
        .next()
        .ok_or_else(|| format!("{event}缺少独立的默认测试 job"))?;
    if defaults.next().is_some() || !job.belongs_to(run) {
        return Err(format!("{event}的默认测试 job 身份无法确认"));
    }
    if job.conclusion.as_deref() != Some("success") {
        return Err(format!("{event}的默认测试 job 没有成功记录"));
    }
    Ok(job)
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
pub(super) fn source_receipt(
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
    let jobs = jobs(github, group, "合并组")?;
    let job = default_job(&jobs, group, "合并组")?;
    details.push(format!(
        "- [合并组默认检查](https://github.com/{}/actions/runs/{}/job/{})（第 {} 次尝试）。",
        github.repository, group.id, job.id, group.run_attempt
    ));
    if job.step(TEST_STEP) != Some("success") {
        return Err("合并组的默认测试步骤没有成功记录".to_owned());
    }
    let nextest = job.nextest().ok_or("无法确认合并组的 nextest 版本")?;
    let facts = LogFacts::parse(&github.job_log(job.id)?, &group.head_sha, nextest)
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
    let facts = LogFacts::parse(&github.job_log(job.id)?, &main.head_sha, nextest)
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

/// 命令行给出的那次运行：本仓库 CI 在 `main` 上的一次 push，ID 与 attempt 都对得上。
pub(super) fn main_run(github: &Github<'_>, run_id: u64, attempt: u64) -> Result<Run, String> {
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
    Ok(main)
}

/// 比较得出的结论。取不到证据、确认不了身份都不是结论，那种情况走 `Err`。
pub(super) enum Compared {
    Reusable(&'static str),
    Fallback(Vec<Reason>),
    NotApplicable(&'static str),
}

/// 影子判定的状态，报告与日志行都按它写。
#[derive(Debug, PartialEq)]
pub(super) enum State {
    Reusable,
    Fallback(Vec<Reason>),
    /// 取不到证据或确认不了身份，连同原因。
    Unavailable(String),
    /// 这一轮没有可比的默认测试，连同写给报告的原因：被路径门跳过，或已按组拆分。
    NotApplicable(&'static str),
}

impl State {
    fn name(&self) -> &'static str {
        match self {
            Self::Reusable => "reusable",
            Self::Fallback(_) => "fallback",
            Self::Unavailable(_) => "unavailable",
            Self::NotApplicable(_) => "not_applicable",
        }
    }
}

/// 写进日志行的事实。
#[derive(Debug, Default, PartialEq)]
pub(super) struct Facts {
    /// 合并组来源运行的 ID 与尝试号，来源确认之后才有。
    pub source: Option<(u64, u64)>,
    pub executable: Option<usize>,
    pub skipped: Option<usize>,
    /// 事后影子读到的前置判定；只有事后影子读得到。
    pub prejudge: Option<Prejudged>,
}

/// 前置判定的结论行里与配对有关的事实，连同那个 job 有没有成功。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Prejudged {
    /// `reusable`、`fallback` 或 `unavailable`。
    pub state: String,
    /// 前置判定取用的合并组来源（运行号、尝试号）；结论行没写就没有。
    pub source: Option<(u64, u64)>,
    /// 前置判定的 job 结论是不是 success。job 没成功时，它留下的结论行不算结论。
    pub job_succeeded: bool,
}

/// 两份判定取的是不是同一份合并组回执。这只是来源的事实；算不算样本另见 [`Sample`]。
#[derive(Debug, PartialEq)]
pub(super) enum Pairing {
    /// 取自同一次运行的同一次尝试。
    Same((u64, u64)),
    /// 两边都确认了来源，但不是同一次运行的同一次尝试：来源合并组在两个 job 之间重跑过。
    Mismatch((u64, u64), (u64, u64)),
    /// 哪一边没有来源：前置判定的结论行没写，或事后判定自己没确认来源。
    Missing { before: bool, after: bool },
}

impl Pairing {
    fn name(&self) -> &'static str {
        match self {
            Self::Same(_) => "same_source",
            Self::Mismatch(_, _) => "source_mismatch",
            Self::Missing { .. } => "source_missing",
        }
    }
}

fn pairing(before: Option<(u64, u64)>, after: Option<(u64, u64)>) -> Pairing {
    match (before, after) {
        (Some(source), Some(after)) if source == after => Pairing::Same(source),
        (Some(before), Some(after)) => Pairing::Mismatch(before, after),
        (before, after) => Pairing::Missing {
            before: before.is_none(),
            after: after.is_none(),
        },
    }
}

/// 两个判定合起来算不算一份样本、算哪一种。只有一致与不同是样本：取自同一份合并组
/// 回执，前置判定的 job 成功，两边都真的得出过判定。其余各自记下，既不计一致，也
/// 不计不一致——两个 `unavailable` 说明不了前置判得准不准。
#[derive(Debug, PartialEq)]
pub(super) enum Sample {
    /// 两边都得出过判定，结论相同。
    Consistent,
    /// 两边都得出过判定，结论不同。
    Different,
    /// 前置判定的 job 没成功，它留下的结论行不算结论。
    PrejudgeJobFailed,
    /// 前置判定取不到证据，没有得出判定。
    PrejudgeUnavailable,
    /// 事后判定取不到证据，没有得出判定。
    PostjudgeUnavailable,
    /// 事后判定不适用：默认测试被路径门跳过，或已按组拆分。
    PostjudgeNotApplicable,
    /// 前置判定不适用：默认测试已按组拆分。
    PrejudgeNotApplicable,
    /// 来源不同，或有一边没有来源，两个判定比不了。
    NotComparable,
}

impl Sample {
    /// 写进日志行的名字。
    fn name(&self) -> &'static str {
        match self {
            Self::Consistent => "consistent",
            Self::Different => "different",
            Self::PrejudgeJobFailed => "prejudge_job_failed",
            Self::PrejudgeUnavailable => "prejudge_unavailable",
            Self::PostjudgeUnavailable => "postjudge_unavailable",
            Self::PostjudgeNotApplicable => "postjudge_not_applicable",
            Self::PrejudgeNotApplicable => "prejudge_not_applicable",
            Self::NotComparable => "not_comparable",
        }
    }
}

/// 真的得出过判定：比较了证据，结论是可以复用或者回退。取不到证据不算。
fn judged(state: &str) -> bool {
    matches!(state, "reusable" | "fallback")
}

fn sample(prejudged: &Prejudged, pairing: &Pairing, after: &State) -> Sample {
    if !matches!(pairing, Pairing::Same(_)) {
        Sample::NotComparable
    } else if !prejudged.job_succeeded {
        Sample::PrejudgeJobFailed
    } else if prejudged.state == "not_applicable" {
        Sample::PrejudgeNotApplicable
    } else if !judged(&prejudged.state) {
        Sample::PrejudgeUnavailable
    } else {
        match after {
            State::Unavailable(_) => Sample::PostjudgeUnavailable,
            State::NotApplicable(_) => Sample::PostjudgeNotApplicable,
            State::Reusable | State::Fallback(_) if prejudged.state == after.name() => {
                Sample::Consistent
            }
            State::Reusable | State::Fallback(_) => Sample::Different,
        }
    }
}

/// 一次影子的结论：报告首行、状态与事实。
#[derive(Debug, PartialEq)]
pub(super) struct Outcome {
    /// 报告首行：可复用或不适用照写，其余一律以「回退」开头并保留原因。
    pub decision: Result<&'static str, String>,
    pub state: State,
    pub facts: Facts,
}

pub(super) fn conclude(compared: Result<Compared, String>, facts: Facts) -> Outcome {
    match compared {
        Ok(Compared::Reusable(text)) => Outcome {
            decision: Ok(text),
            state: State::Reusable,
            facts,
        },
        Ok(Compared::Fallback(reasons)) => {
            let names = reasons
                .iter()
                .map(|reason| reason.describe())
                .collect::<Vec<_>>()
                .join("、");
            Outcome {
                decision: Err(format!("{names}与本次预期不一致或无法确认。")),
                state: State::Fallback(reasons),
                facts,
            }
        }
        Ok(Compared::NotApplicable(text)) => Outcome {
            decision: Ok(text),
            state: State::NotApplicable(text),
            facts,
        },
        Err(reason) => Outcome {
            decision: Err(reason.clone()),
            state: State::Unavailable(reason),
            facts,
        },
    }
}

/// 写进 job 日志的结论行：`workspace-test-reuse <阶段>=<状态> …`。
pub(super) fn conclusion_line(stage: &str, outcome: &Outcome) -> String {
    let mut fields: Vec<(&str, String)> = vec![(stage, outcome.state.name().to_owned())];
    match &outcome.state {
        State::Fallback(reasons) => fields.push((
            "reasons",
            reasons
                .iter()
                .map(|reason| reason.name())
                .collect::<Vec<_>>()
                .join("|"),
        )),
        State::Unavailable(reason) => fields.push(("reason", reason.clone())),
        State::NotApplicable(reason) => fields.push(("reason", (*reason).to_owned())),
        State::Reusable => {}
    }
    if let Some((run, attempt)) = outcome.facts.source {
        fields.push(("source_run", run.to_string()));
        fields.push(("source_attempt", attempt.to_string()));
    }
    if let Some(count) = outcome.facts.executable {
        fields.push(("executable", count.to_string()));
    }
    if let Some(count) = outcome.facts.skipped {
        fields.push(("skipped", count.to_string()));
    }
    if let Some(prejudged) = &outcome.facts.prejudge {
        fields.push(("prejudge", prejudged.state.clone()));
        if let Some((run, attempt)) = prejudged.source {
            fields.push(("prejudge_source_run", run.to_string()));
            fields.push(("prejudge_source_attempt", attempt.to_string()));
        }
        let pairing = pairing(prejudged.source, outcome.facts.source);
        fields.push(("prejudge_pair", pairing.name().to_owned()));
        fields.push((
            "prejudge_sample",
            sample(prejudged, &pairing, &outcome.state)
                .name()
                .to_owned(),
        ));
    }
    log_line(
        &fields
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect::<Vec<_>>(),
    )
}

/// 事后判定：`main` 的默认测试跑完之后，拿它的日志与同提交合并组的回执比。
fn audit(github: &Github<'_>, run_id: u64, attempt: u64, details: &mut Vec<String>) -> Outcome {
    let mut facts = Facts::default();
    let compared = audit_inner(github, run_id, attempt, details, &mut facts);
    let outcome = conclude(compared, facts);
    // 比较两个判定要两边都有来源，所以放在并排报告之后。
    if let Some(prejudged) = &outcome.facts.prejudge {
        let pairing = pairing(prejudged.source, outcome.facts.source);
        let sample = sample(prejudged, &pairing, &outcome.state);
        details.push(comparison_report(
            prejudged,
            &pairing,
            &sample,
            &outcome.state,
        ));
    }
    outcome
}

fn audit_inner(
    github: &Github<'_>,
    run_id: u64,
    attempt: u64,
    details: &mut Vec<String>,
    facts: &mut Facts,
) -> Result<Compared, String> {
    let main = main_run(github, run_id, attempt)?;
    details.push(format!("- 提交 `{}`。", main.head_sha));
    let jobs = jobs(github, &main, "main")?;
    let compared = default_tests(github, &main, &jobs, run_id, attempt, details, facts);
    // 并排报告：前置判定的结论留在同一运行里另一个 job 的日志里。本 job 等那个 job
    // 结束后才开始（ci.yml 的 needs），所以它的日志已经完整。
    let prejudging = prejudging(github, &main, &jobs);
    facts.prejudge = prejudging.read().cloned();
    details.push(prejudgement_report(&prejudging));
    compared
}

/// `main` 这次运行的默认测试与同提交合并组的比较。默认测试已按组拆分时不适用：
/// 在取证据之前结束，不找合并组、不读日志。
fn default_tests(
    github: &Github<'_>,
    main: &Run,
    jobs: &[Job],
    run_id: u64,
    attempt: u64,
    details: &mut Vec<String>,
    facts: &mut Facts,
) -> Result<Compared, String> {
    let split = split_jobs(jobs);
    if !split.is_empty() {
        details.push(noting_split(&split));
        return Ok(Compared::NotApplicable(SPLIT_NOTICE));
    }
    let main_job = default_job(jobs, main, "main")?;
    details.push(format!(
        "- [main 默认检查](https://github.com/{}/actions/runs/{run_id}/job/{})（第 {attempt} 次尝试）。",
        github.repository, main_job.id
    ));
    match main_job.step(TEST_STEP) {
        Some("skipped") => Ok(Compared::NotApplicable(
            "不适用。本次 main 默认测试步骤已由路径门跳过。",
        )),
        Some("success") => compare(github, main, main_job, details, facts),
        _ => Err("main 的默认测试步骤没有成功记录".to_owned()),
    }
}

/// 报告里指出承担默认测试的是哪些分组 job。
pub(super) fn noting_split(split: &[&str]) -> String {
    format!("- 默认测试由分组 job 承担：{}。", split.join("、"))
}

fn compare(
    github: &Github<'_>,
    main: &Run,
    job: &Job,
    details: &mut Vec<String>,
    facts: &mut Facts,
) -> Result<Compared, String> {
    let receipt = source_receipt(github, main, details)?;
    facts.source = Some((receipt.source.run_id, receipt.source.run_attempt));
    let (expected, results) = observed_evidence(github, main, job)?;
    facts.executable = Some(expected.executable.len());
    facts.skipped = Some(expected.skipped);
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
            Ok(Compared::Reusable(
                "可复用。提交、观测到的配置和完整默认测试结果一致。",
            ))
        }
        Verdict::Fallback(reasons) => Ok(Compared::Fallback(reasons)),
    }
}

/// 同一次运行的同一次尝试里的前置判定影子：没有这个 job，或者有，连同它的结论与
/// 它留在日志里的结论行，以及从结论行里读得出的事实。影子 job 跑了不止一个或日志
/// 读不到，结论行都算没有。
enum Prejudging {
    Missing,
    Present {
        conclusion: Option<String>,
        line: Option<String>,
        /// 结论行读得懂才有；读不懂时 [`Self::Present::line`] 原样留着，报告里指出。
        prejudged: Option<Prejudged>,
    },
}

impl Prejudging {
    /// 结论行里读得出的事实。
    fn read(&self) -> Option<&Prejudged> {
        match self {
            Self::Present { prejudged, .. } => prejudged.as_ref(),
            Self::Missing => None,
        }
    }
}

/// 只认属于命令行给出的那次运行、那次尝试、这个提交的影子 job。
fn prejudging(github: &Github<'_>, main: &Run, jobs: &[Job]) -> Prejudging {
    let mut pres = jobs
        .iter()
        .filter(|job| job.name == PREJUDGE_JOB && job.belongs_to(main));
    let Some(job) = pres.next() else {
        return Prejudging::Missing;
    };
    if pres.next().is_some() {
        return Prejudging::Missing;
    }
    let line = github.job_log(job.id).ok().and_then(|log| {
        let prefix = format!("{LINE_HEAD} prejudge=");
        log.lines()
            .map(runner_line)
            .find(|line| line.starts_with(&prefix))
            .map(str::to_owned)
    });
    // job 没成功时，它在退出前留下的结论行照读（报告里要照实写它留了什么），但不算结论。
    let job_succeeded = job.conclusion.as_deref() == Some("success");
    Prejudging::Present {
        conclusion: job.conclusion.clone(),
        prejudged: line
            .as_deref()
            .and_then(|line| prejudged(line, job_succeeded)),
        line,
    }
}

/// 并排报告里前置判定的一行。
fn prejudgement_report(prejudging: &Prejudging) -> String {
    fn described(name: &str) -> &str {
        match Reason::from_name(name) {
            Some(reason) => reason.describe(),
            None => name,
        }
    }

    let lead = "- 前置判定（默认测试执行之前，取自本轮环境与可执行清单）：";
    let line = match prejudging {
        // job 没成功：结论行不算结论，报告里照实写它留了什么，和「跑了却没留结论」分开。
        Prejudging::Present {
            conclusion,
            line,
            prejudged: read,
            ..
        } if conclusion.as_deref() != Some("success") => {
            let conclusion = conclusion
                .as_deref()
                .map(|conclusion| format!("job 结论是 {conclusion}"))
                .unwrap_or_else(|| "job 没有结论".to_owned());
            return match (line, read) {
                (Some(line), Some(_)) => format!(
                    "{lead}前置判定的 {conclusion}。它在退出前留了一行结论（`{line}`），但 job 没成功，这行不算结论。"
                ),
                (Some(line), None) => {
                    format!("{lead}前置判定的 {conclusion}，它留下的结论行也读不懂：`{line}`。")
                }
                (None, _) => format!("{lead}前置判定的 {conclusion}，没有留下结论。"),
            };
        }
        Prejudging::Present {
            line: Some(line),
            prejudged: Some(_),
            ..
        } => line,
        // 留了行却读不懂：状态不是四种之一，或者写了来源却读不全。
        Prejudging::Present {
            line: Some(line), ..
        } => return format!("{lead}结论行读不懂：`{line}`。"),
        _ => return format!("{lead}本次运行没有留下结论。"),
    };
    let Some(fields) = read_line(line) else {
        return format!("{lead}结论行读不懂：`{line}`。");
    };
    let text = match fields.get("prejudge").map(String::as_str) {
        Some("reusable") => "可复用。".to_owned(),
        Some("fallback") => {
            let reasons = fields
                .get("reasons")
                .map(|names| {
                    names
                        .split('|')
                        .map(described)
                        .collect::<Vec<_>>()
                        .join("、")
                })
                .unwrap_or_default();
            if reasons.is_empty() {
                "回退。结论行没有写原因。".to_owned()
            } else {
                format!("回退，{reasons}与合并组的回执不一致或无法确认。")
            }
        }
        Some("unavailable") => format!(
            "回退。{}",
            fields
                .get("reason")
                .map(String::as_str)
                .unwrap_or("没有写原因。")
        ),
        // 结论行写的是完整的结论，以「不适用。」开头，照写。
        Some("not_applicable") => fields
            .get("reason")
            .map(String::as_str)
            .unwrap_or("不适用。结论行没有写原因。")
            .to_owned(),
        _ => format!("结论行读不懂：`{line}`。"),
    };
    format!("{lead}{text}")
}
/// 前置判定的结论行里与配对有关的事实。状态不是四种之一、写了来源却读不全、整行
/// 读不懂，都不算结论，报告里原样指出。
fn prejudged(line: &str, job_succeeded: bool) -> Option<Prejudged> {
    let fields = read_line(line)?;
    let state = fields.get("prejudge")?;
    if !matches!(
        state.as_str(),
        "reusable" | "fallback" | "unavailable" | "not_applicable"
    ) {
        return None;
    }
    let source = match (fields.get("source_run"), fields.get("source_attempt")) {
        (None, None) => None,
        (Some(run), Some(attempt)) => Some((run.parse().ok()?, attempt.parse().ok()?)),
        _ => return None,
    };
    Some(Prejudged {
        state: state.clone(),
        source,
        job_succeeded,
    })
}

/// 并排报告里比较两个判定的一行：来源是不是同一份回执，合起来算不算样本。
fn comparison_report(
    prejudged: &Prejudged,
    pairing: &Pairing,
    sample: &Sample,
    after: &State,
) -> String {
    let attempt = |(run, attempt): (u64, u64)| format!("运行 {run} 的第 {attempt} 次尝试");
    let lead = "- 两个判定的来源：";
    // 两边都不适用时都在取证据之前结束，没有来源可比。
    if prejudged.state == "not_applicable" && matches!(after, State::NotApplicable(_)) {
        return format!("{lead}两个判定都不适用，这一轮没有可比的默认测试；不计样本。");
    }
    match (pairing, sample) {
        (Pairing::Same(source), Sample::Consistent) => format!(
            "{lead}取自同一份合并组回执（{}），前置判定的 job 成功，两边都得出过判定，\
             两个结论一致（{}）；计为一致样本。",
            attempt(*source),
            after.name()
        ),
        (Pairing::Same(source), Sample::Different) => format!(
            "{lead}取自同一份合并组回执（{}），两边都得出过判定，两个结论不同：前置 {}，\
             事后 {}；计为不一致样本。",
            attempt(*source),
            prejudged.state,
            after.name()
        ),
        (Pairing::Same(source), Sample::PrejudgeJobFailed) => format!(
            "{lead}取自同一份合并组回执（{}），但前置判定的 job 没成功，它留下的结论行\
             不算结论；不计样本。",
            attempt(*source)
        ),
        (Pairing::Same(source), Sample::PrejudgeUnavailable) => format!(
            "{lead}取自同一份合并组回执（{}），但前置判定取不到证据、没有得出判定；\
             两个状态相同也不计为一致的证据。",
            attempt(*source)
        ),
        (Pairing::Same(source), Sample::PostjudgeUnavailable) => format!(
            "{lead}取自同一份合并组回执（{}），但事后判定取不到证据、没有得出判定；\
             不计样本。",
            attempt(*source)
        ),
        (Pairing::Same(source), Sample::PostjudgeNotApplicable) => format!(
            "{lead}取自同一份合并组回执（{}），但事后判定不适用；不计样本。",
            attempt(*source)
        ),
        (Pairing::Same(source), Sample::PrejudgeNotApplicable) => format!(
            "{lead}取自同一份合并组回执（{}），但前置判定不适用；不计样本。",
            attempt(*source)
        ),
        (Pairing::Same(source), Sample::NotComparable) => {
            format!(
                "{lead}取自同一份合并组回执（{}）；不计样本。",
                attempt(*source)
            )
        }
        (Pairing::Mismatch(before, after), _) => format!(
            "{lead}不是同一份合并组回执，前置取自{}，事后取自{}；两个状态相同也不计为一致的证据。",
            attempt(*before),
            attempt(*after)
        ),
        (Pairing::Missing { before, after }, _) => {
            let mut missing = Vec::new();
            if *before {
                missing.push("前置判定的结论行没有写来源");
            }
            if *after {
                missing.push("事后判定没有确认来源");
            }
            format!("{lead}{}，两个判定不能配对。", missing.join("，"))
        }
    }
}

/// 报告首行：可复用或不适用照写，其余一律以「回退」开头并保留原因。
pub(super) fn framed(decision: &Result<&'static str, String>) -> String {
    match decision {
        Ok(text) => (*text).to_owned(),
        Err(reason) => format!("回退。{reason}"),
    }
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
    let outcome = audit(&github, run_id, attempt, &mut details);
    let decision = framed(&outcome.decision);
    // 结论行进 job 日志，收数脚本按行读。
    println!("{}", conclusion_line("postjudge", &outcome));
    if std::env::var_os("GITHUB_STEP_SUMMARY").is_some() {
        println!("{decision}");
    }
    let report = format!(
        "### workspace 默认测试复用影子判定\n\n{decision}\n\n{}",
        details.join("\n")
    );
    append_step_summary(&report)
}

// 前置判定的用例复用这里登记的回答与合并组日志样本。
#[cfg(test)]
pub(in crate::ci_plan) mod tests {
    use std::collections::BTreeMap;

    use super::super::workspace_test_receipt::{Environment, Reason};
    use super::*;
    use crate::github_api::Transport;

    pub(in crate::ci_plan) const REPOSITORY: &str = "illusion-tech/laneflow";
    const PREFIX: &str = "repos/illusion-tech/laneflow/";
    pub(in crate::ci_plan) const SHA: &str = "0ebc8a2f1cf5d31120038cc9963df4ae3b866b20";
    const OTHER_SHA: &str = "6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97";
    pub(in crate::ci_plan) const NEXTEST: &str = "0.9.145";
    pub(in crate::ci_plan) const LOG: &str = "\
Image: ubuntu-26.04
Version: 20261116.88.1
[command]/usr/bin/git log -1 --format=%H
0ebc8a2f1cf5d31120038cc9963df4ae3b866b20
rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo 1.99.1 (5f94df478 2026-08-27)
##[group]Run cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\"
env:
  WORKSPACE_PACKAGES: *
  RUSTC_WRAPPER: sccache
  SCCACHE_GHA_RW_MODE: READ_ONLY
  RUSTFLAGS: -C link-arg=-fuse-ld=lld
  CARGO_INCREMENTAL: 0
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
                .differences(&log.configuration, Environment::Exact)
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
            group
                .configuration
                .differences(&log.configuration, Environment::Exact),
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
    pub(in crate::ci_plan) struct Canned<'a> {
        pub(in crate::ci_plan) responses: &'a BTreeMap<String, String>,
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

    pub(in crate::ci_plan) type Responses = BTreeMap<String, String>;

    const MAIN_RUN: &str = "actions/runs/900/attempts/1";
    pub(in crate::ci_plan) const MAIN_JOBS: &str = "actions/runs/900/attempts/1/jobs?per_page=100";
    pub(in crate::ci_plan) const CANDIDATES: &str = "actions/workflows/7/runs?event=merge_group&head_sha=0ebc8a2f1cf5d31120038cc9963df4ae3b866b20&per_page=2";
    pub(in crate::ci_plan) const GROUP_JOBS: &str = "actions/runs/100/attempts/1/jobs?per_page=100";
    const MAIN_LOG: &str = "actions/jobs/501/logs";
    pub(in crate::ci_plan) const GROUP_LOG: &str = "actions/jobs/500/logs";
    const PRE_LOG: &str = "actions/jobs/600/logs";
    pub(in crate::ci_plan) const STEPS: [(&str, &str); 3] = [
        ("Install cargo-nextest 0.9.145", "success"),
        ("Fetch cargo-nextest 0.9.145", "success"),
        ("Run workspace tests", "success"),
    ];

    pub(in crate::ci_plan) fn run_body(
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

    pub(in crate::ci_plan) fn job_body(
        id: u64,
        run_id: u64,
        sha: &str,
        steps: &[(&str, &str)],
    ) -> serde_json::Value {
        named_job_body(DEFAULT_JOB, id, run_id, sha, steps, "success")
    }

    /// 名字、结论自定的 job，形状与 `job_body` 相同。
    fn named_job_body(
        name: &str,
        id: u64,
        run_id: u64,
        sha: &str,
        steps: &[(&str, &str)],
        conclusion: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "run_id": run_id,
            "run_attempt": 1,
            "head_sha": sha,
            "name": name,
            "conclusion": conclusion,
            "steps": steps
                .iter()
                .map(|(name, conclusion)| {
                    serde_json::json!({"name": name, "conclusion": conclusion})
                })
                .collect::<Vec<_>>(),
        })
    }

    pub(in crate::ci_plan) fn jobs_body(job: serde_json::Value) -> String {
        serde_json::json!({"jobs": [job]}).to_string()
    }

    pub(in crate::ci_plan) fn group_run() -> serde_json::Value {
        run_body(
            100,
            "merge_group",
            SHA,
            "gh-readonly-queue/main/pr-1-abc",
            "success",
        )
    }

    pub(in crate::ci_plan) fn candidates_body(runs: &[serde_json::Value]) -> String {
        serde_json::json!({"total_count": runs.len(), "workflow_runs": runs}).to_string()
    }

    pub(in crate::ci_plan) fn responses() -> Responses {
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

    fn audited(responses: &Responses) -> (Outcome, Vec<String>) {
        let github = Github {
            repository: REPOSITORY,
            transport: &Canned { responses },
        };
        let mut details = Vec::new();
        let outcome = audit(&github, 900, 1, &mut details);
        (outcome, details)
    }

    fn audit_with(responses: &Responses) -> (Result<&'static str, String>, Vec<String>) {
        let (outcome, details) = audited(responses);
        (outcome.decision, details)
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

    /// 默认测试按组拆分后的 main：没有单独的默认检查 job，四个分组 job 各承担一组。
    pub(in crate::ci_plan) fn split_main_jobs(with_prejudging: bool) -> String {
        let mut jobs: Vec<serde_json::Value> = ["runtime", "converter", "compiler", "rest"]
            .iter()
            .enumerate()
            .map(|(index, group)| {
                named_job_body(
                    &format!("Rust default tests ({group})"),
                    601 + index as u64,
                    900,
                    SHA,
                    &STEPS,
                    "success",
                )
            })
            .collect();
        if with_prejudging {
            jobs.push(named_job_body(PREJUDGE_JOB, 600, 900, SHA, &[], "success"));
        }
        serde_json::json!({ "jobs": jobs }).to_string()
    }

    #[test]
    fn audit_reports_not_applicable_when_the_default_tests_are_split_into_groups() {
        let mut split = responses();
        split.insert(MAIN_JOBS.to_owned(), split_main_jobs(false));
        // 在取证据之前结束：不找合并组，也不读任何一份日志。
        for unread in [CANDIDATES, GROUP_JOBS, GROUP_LOG, MAIN_LOG] {
            split.remove(unread);
        }
        let (outcome, details) = audited(&split);
        assert_eq!(outcome.decision, Ok(SPLIT_NOTICE));
        assert_eq!(outcome.state, State::NotApplicable(SPLIT_NOTICE));
        assert_eq!(outcome.facts, Facts::default());
        assert_eq!(
            details,
            [
                format!("- 提交 `{SHA}`。"),
                "- 默认测试由分组 job 承担：Rust default tests (runtime)、Rust default tests (converter)、\
                 Rust default tests (compiler)、Rust default tests (rest)。"
                    .to_owned(),
                "- 前置判定（默认测试执行之前，取自本轮环境与可执行清单）：本次运行没有留下结论。"
                    .to_owned(),
            ]
        );
        assert_eq!(
            conclusion_line("postjudge", &outcome),
            format!("workspace-test-reuse postjudge=not_applicable reason=\"{SPLIT_NOTICE}\"")
        );

        // 前置判定影子同样不适用：并排写明两边都不适用，没有来源，不计样本。
        let line =
            format!("workspace-test-reuse prejudge=not_applicable reason=\"{SPLIT_NOTICE}\"");
        let mut both = responses();
        both.insert(MAIN_JOBS.to_owned(), split_main_jobs(true));
        both.insert(
            PRE_LOG.to_owned(),
            format!(
                "2026-12-21T00:00:00.0000000Z Set up job\n2026-12-21T00:00:01.0000000Z {line}\n"
            ),
        );
        let (outcome, details) = audited(&both);
        assert_eq!(
            outcome.facts.prejudge,
            Some(Prejudged {
                state: "not_applicable".to_owned(),
                source: None,
                job_succeeded: true,
            })
        );
        assert_eq!(
            details[2..],
            [
                format!("- 前置判定（默认测试执行之前，取自本轮环境与可执行清单）：{SPLIT_NOTICE}"),
                "- 两个判定的来源：两个判定都不适用，这一轮没有可比的默认测试；不计样本。"
                    .to_owned(),
            ]
        );
        assert_eq!(
            conclusion_line("postjudge", &outcome),
            format!(
                "workspace-test-reuse postjudge=not_applicable reason=\"{SPLIT_NOTICE}\" \
                 prejudge=not_applicable prejudge_pair=source_missing prejudge_sample=not_comparable"
            )
        );
        assert!(!details.join("\n").contains("计为一致样本"));
        assert!(!details.join("\n").contains("读不懂"));
    }

    /// 只有确实有分组 job 才算拆分。单独的默认检查 job 没了、又没有分组 job（比如 job
    /// 改了名）是取不到证据，照实报回退，不写成不适用。
    #[test]
    fn a_missing_default_job_without_group_jobs_is_not_a_split() {
        for name in [
            "Rust default tests",
            "Rust default checks (all)",
            "Rust default test (x)",
        ] {
            let mut responses = responses();
            responses.insert(
                MAIN_JOBS.to_owned(),
                jobs_body(named_job_body(name, 501, 900, SHA, &STEPS, "success")),
            );
            let (outcome, _) = audited(&responses);
            assert_eq!(
                outcome.state,
                State::Unavailable("main缺少独立的默认测试 job".to_owned()),
                "{name}"
            );
        }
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
            assert_eq!(framed(&decision), format!("回退。{expected}"), "{label}");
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

    /// 同一次运行里多一个前置判定影子 job，job 成功，它的日志里带着结论行。
    fn with_prejudging(responses: &mut Responses, line: &str) {
        with_prejudging_as(responses, line, "success");
    }

    /// 同上，前置判定影子 job 的结论自定。
    fn with_prejudging_as(responses: &mut Responses, line: &str, conclusion: &str) {
        responses.insert(
            MAIN_JOBS.to_owned(),
            serde_json::json!({"jobs": [
                job_body(501, 900, SHA, &STEPS),
                named_job_body(PREJUDGE_JOB, 600, 900, SHA, &[], conclusion),
            ]})
            .to_string(),
        );
        responses.insert(
            PRE_LOG.to_owned(),
            format!(
                "2026-12-21T00:00:00.0000000Z Set up job\n2026-12-21T00:00:01.0000000Z {line}\n"
            ),
        );
    }

    /// 事后影子读到的前置判定：job 成功，结论行读得懂。
    fn read(state: &str, source: Option<(u64, u64)>) -> Prejudged {
        Prejudged {
            state: state.to_owned(),
            source,
            job_succeeded: true,
        }
    }

    #[test]
    fn conclusion_lines_name_the_state_and_carry_the_facts() {
        let reusable = conclude(
            Ok(Compared::Reusable("可复用。")),
            Facts {
                source: Some((100, 1)),
                executable: Some(2),
                skipped: Some(91),
                prejudge: None,
            },
        );
        assert_eq!(reusable.state, State::Reusable);
        assert_eq!(
            conclusion_line("prejudge", &reusable),
            "workspace-test-reuse prejudge=reusable source_run=100 source_attempt=1 executable=2 skipped=91"
        );
        let fallback = conclude(
            Ok(Compared::Fallback(vec![
                Reason::RunnerImage,
                Reason::PassedCases,
            ])),
            Facts::default(),
        );
        assert_eq!(
            fallback.state,
            State::Fallback(vec![Reason::RunnerImage, Reason::PassedCases])
        );
        assert_eq!(
            fallback.decision,
            Err("runner 镜像或版本、通过用例清单与本次预期不一致或无法确认。".to_owned())
        );
        // `|` 不用加引号，原因清单照原样写。
        assert_eq!(
            conclusion_line("postjudge", &fallback),
            "workspace-test-reuse postjudge=fallback reasons=runner_image|passed_cases"
        );
        let unavailable = conclude(Err("未找到同提交的合并组 CI".to_owned()), Facts::default());
        assert_eq!(
            unavailable.state,
            State::Unavailable("未找到同提交的合并组 CI".to_owned())
        );
        assert_eq!(
            framed(&unavailable.decision),
            "回退。未找到同提交的合并组 CI"
        );
        assert_eq!(
            conclusion_line("prejudge", &unavailable),
            "workspace-test-reuse prejudge=unavailable reason=\"未找到同提交的合并组 CI\""
        );
        let not_applicable = conclude(Ok(Compared::NotApplicable("不适用。")), Facts::default());
        assert_eq!(not_applicable.decision, Ok("不适用。"));
        assert_eq!(
            conclusion_line("postjudge", &not_applicable),
            "workspace-test-reuse postjudge=not_applicable reason=\"不适用。\""
        );
    }

    /// 合并组运行改到另一次尝试：候选清单与它的 job 清单都跟着换。
    fn group_attempt(responses: &mut Responses, attempt: u64) {
        let mut run = group_run();
        run["run_attempt"] = serde_json::json!(attempt);
        responses.insert(CANDIDATES.to_owned(), candidates_body(&[run]));
        let mut job = job_body(500, 100, SHA, &STEPS);
        job["run_attempt"] = serde_json::json!(attempt);
        responses.insert(
            format!("actions/runs/100/attempts/{attempt}/jobs?per_page=100"),
            jobs_body(job),
        );
    }

    #[test]
    fn audit_reports_the_prejudgement_beside_its_own_decision() {
        let lead = "- 前置判定（默认测试执行之前，取自本轮环境与可执行清单）：";
        let pairing = "- 两个判定的来源：";
        // 三种前置结论各读成一句；事后自己的结论行同时带上前置的状态、前置的来源与
        // 配对结果，报告在它之后另写一行配对。
        let cases = [
            (
                "workspace-test-reuse prejudge=reusable executable=2 skipped=91 source_run=100 source_attempt=1",
                "可复用。",
                read("reusable", Some((100, 1))),
                " prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 prejudge_pair=same_source prejudge_sample=consistent",
                format!(
                    "{pairing}取自同一份合并组回执（运行 100 的第 1 次尝试），前置判定的 job 成功，两边都得出过判定，两个结论一致（reusable）；计为一致样本。"
                ),
            ),
            (
                "workspace-test-reuse prejudge=fallback reasons=runner_image|passed_cases executable=2 skipped=91 source_run=100 source_attempt=1",
                "回退，runner 镜像或版本、通过用例清单与合并组的回执不一致或无法确认。",
                read("fallback", Some((100, 1))),
                " prejudge=fallback prejudge_source_run=100 prejudge_source_attempt=1 prejudge_pair=same_source prejudge_sample=different",
                format!(
                    "{pairing}取自同一份合并组回执（运行 100 的第 1 次尝试），两边都得出过判定，两个结论不同：前置 fallback，事后 reusable；计为不一致样本。"
                ),
            ),
            (
                "workspace-test-reuse prejudge=unavailable reason=\"未找到同提交的合并组 CI\"",
                "回退。未找到同提交的合并组 CI",
                read("unavailable", None),
                " prejudge=unavailable prejudge_pair=source_missing prejudge_sample=not_comparable",
                format!("{pairing}前置判定的结论行没有写来源，两个判定不能配对。"),
            ),
        ];
        for (line, text, prejudged, tail, pairing) in cases {
            let mut responses = responses();
            with_prejudging(&mut responses, line);
            let (outcome, details) = audited(&responses);
            assert_eq!(outcome.state, State::Reusable, "{line}");
            assert!(
                details.contains(&format!("{lead}{text}")),
                "{line}\n{}",
                details.join("\n")
            );
            assert_eq!(
                details.last().map(String::as_str),
                Some(pairing.as_str()),
                "{line}"
            );
            assert_eq!(outcome.facts.prejudge, Some(prejudged), "{line}");
            let post = conclusion_line("postjudge", &outcome);
            assert!(
                post.starts_with(
                    "workspace-test-reuse postjudge=reusable source_run=100 source_attempt=1 executable=2 skipped=91"
                ),
                "{post}"
            );
            assert!(post.ends_with(tail), "{post}");
        }
        // 日志里先有一行别的阶段的结论：只认前置判定那一行。
        let mut mixed = responses();
        with_prejudging(
            &mut mixed,
            "workspace-test-reuse postjudge=reusable\n2026-12-21T00:00:02.0000000Z workspace-test-reuse prejudge=fallback reasons=runner_image",
        );
        let (outcome, details) = audited(&mixed);
        let described = format!("{lead}回退，runner 镜像或版本与合并组的回执不一致或无法确认。");
        assert!(details.contains(&described), "{}", details.join("\n"));
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{pairing}前置判定的结论行没有写来源，两个判定不能配对。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, Some(read("fallback", None)));
        // 状态读得到、原因没写：照实说，来源同样没有。
        let mut nameless = responses();
        with_prejudging(&mut nameless, "workspace-test-reuse prejudge=fallback");
        let (_, details) = audited(&nameless);
        assert!(details.contains(&format!("{lead}回退。结论行没有写原因。")));
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{pairing}前置判定的结论行没有写来源，两个判定不能配对。").as_str())
        );
        // 没有影子 job：报告写明没有结论，结论行不带前置状态。
        let (outcome, details) = audited(&responses());
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{lead}本次运行没有留下结论。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, None);
        let post = conclusion_line("postjudge", &outcome);
        assert!(!post.contains("prejudge"), "{post}");
        // 影子 job 不止一个、它的日志读不到或日志里没有结论行：同样算没有结论。
        let mut two = responses();
        two.insert(
            MAIN_JOBS.to_owned(),
            serde_json::json!({"jobs": [
                job_body(501, 900, SHA, &STEPS),
                named_job_body(PREJUDGE_JOB, 600, 900, SHA, &[], "success"),
                named_job_body(PREJUDGE_JOB, 601, 900, SHA, &[], "success"),
            ]})
            .to_string(),
        );
        two.insert(
            PRE_LOG.to_owned(),
            "2026-12-21T00:00:00.0000000Z workspace-test-reuse prejudge=reusable\n".to_owned(),
        );
        let (outcome, details) = audited(&two);
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{lead}本次运行没有留下结论。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, None);
        let mut silent = responses();
        with_prejudging(&mut silent, "workspace-test-reuse prejudge=reusable");
        silent.remove(PRE_LOG);
        let (outcome, details) = audited(&silent);
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{lead}本次运行没有留下结论。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, None);
        // job 跑了但没成功、也没留结论：写出它的结论，和「跑了却没留结论」分开。
        let mut failed = responses();
        failed.insert(
            MAIN_JOBS.to_owned(),
            serde_json::json!({"jobs": [
                job_body(501, 900, SHA, &STEPS),
                named_job_body(PREJUDGE_JOB, 600, 900, SHA, &[], "failure"),
            ]})
            .to_string(),
        );
        let (outcome, details) = audited(&failed);
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{lead}前置判定的 job 结论是 failure，没有留下结论。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, None);
        let mut wordless = responses();
        with_prejudging(&mut wordless, " cargo nextest list 完成");
        let (outcome, details) = audited(&wordless);
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{lead}本次运行没有留下结论。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, None);
        // 读得懂但状态不合规矩：原样指出，不猜。
        let mut odd = responses();
        with_prejudging(&mut odd, "workspace-test-reuse prejudge=perhaps");
        let (outcome, details) = audited(&odd);
        assert_eq!(
            details.last().map(String::as_str),
            Some(format!("{lead}结论行读不懂：`workspace-test-reuse prejudge=perhaps`。").as_str(),)
        );
        assert_eq!(outcome.facts.prejudge, None);
        let mut unreadable = responses();
        with_prejudging(&mut unreadable, "workspace-test-reuse prejudge=\"reusable");
        let (outcome, details) = audited(&unreadable);
        assert_eq!(
            details.last().map(String::as_str),
            Some(
                format!("{lead}结论行读不懂：`workspace-test-reuse prejudge=\"reusable`。")
                    .as_str(),
            )
        );
        assert_eq!(outcome.facts.prejudge, None);
    }

    #[test]
    fn the_two_verdicts_pair_only_on_the_same_source() {
        let lead = "- 前置判定（默认测试执行之前，取自本轮环境与可执行清单）：";
        let pairing = |text: &str| format!("- 两个判定的来源：{text}");
        let reusable = "workspace-test-reuse prejudge=reusable executable=2 skipped=91 source_run=100 source_attempt=1";
        fn last(details: &[String]) -> Option<&str> {
            details.last().map(String::as_str)
        }

        // 状态相同，来源却是同一次运行的不同尝试：来源合并组在两个 job 之间重跑过。
        // 事后结论行把两边的来源都写出来，配对结果是来源不同，不计为一致的证据。
        let mut rerun = responses();
        with_prejudging(&mut rerun, reusable);
        group_attempt(&mut rerun, 2);
        let (outcome, details) = audited(&rerun);
        assert_eq!(outcome.state, State::Reusable);
        assert_eq!(outcome.facts.source, Some((100, 2)));
        assert_eq!(
            outcome.facts.prejudge,
            Some(read("reusable", Some((100, 1))))
        );
        assert_eq!(
            conclusion_line("postjudge", &outcome),
            "workspace-test-reuse postjudge=reusable source_run=100 source_attempt=2 executable=2 skipped=91 \
             prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 prejudge_pair=source_mismatch prejudge_sample=not_comparable"
        );
        assert_eq!(
            last(&details),
            Some(pairing("不是同一份合并组回执，前置取自运行 100 的第 1 次尝试，事后取自运行 100 的第 2 次尝试；两个状态相同也不计为一致的证据。").as_str())
        );

        // 来源是另一次运行：同样不计。
        let mut other = responses();
        with_prejudging(
            &mut other,
            "workspace-test-reuse prejudge=reusable executable=2 skipped=91 source_run=101 source_attempt=1",
        );
        let (outcome, details) = audited(&other);
        let post = conclusion_line("postjudge", &outcome);
        assert!(
            post.ends_with(" prejudge=reusable prejudge_source_run=101 prejudge_source_attempt=1 prejudge_pair=source_mismatch prejudge_sample=not_comparable"),
            "{post}"
        );
        assert_eq!(
            last(&details),
            Some(pairing("不是同一份合并组回执，前置取自运行 101 的第 1 次尝试，事后取自运行 100 的第 1 次尝试；两个状态相同也不计为一致的证据。").as_str())
        );

        // 来源相同：可以比较，两边都判了可复用，是一致样本。
        let mut same = responses();
        with_prejudging(&mut same, reusable);
        let (outcome, details) = audited(&same);
        assert_eq!(outcome.facts.source, Some((100, 1)));
        let post = conclusion_line("postjudge", &outcome);
        assert!(
            post.ends_with(" prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 prejudge_pair=same_source prejudge_sample=consistent"),
            "{post}"
        );
        assert_eq!(
            last(&details),
            Some(
                pairing("取自同一份合并组回执（运行 100 的第 1 次尝试），前置判定的 job 成功，两边都得出过判定，两个结论一致（reusable）；计为一致样本。").as_str()
            )
        );

        // 前置结论行没写来源：状态读得到，配不了对，结论行不带前置的来源。
        let mut sourceless = responses();
        with_prejudging(
            &mut sourceless,
            "workspace-test-reuse prejudge=reusable executable=2 skipped=91",
        );
        let (outcome, details) = audited(&sourceless);
        let post = conclusion_line("postjudge", &outcome);
        assert!(
            post.ends_with(
                " prejudge=reusable prejudge_pair=source_missing prejudge_sample=not_comparable"
            ),
            "{post}"
        );
        assert!(!post.contains("prejudge_source_"), "{post}");
        assert_eq!(
            last(&details),
            Some(pairing("前置判定的结论行没有写来源，两个判定不能配对。").as_str())
        );

        // 事后判定自己没确认来源（找不到同提交的合并组运行）：配不了对。
        let mut no_source = responses();
        with_prejudging(&mut no_source, reusable);
        no_source.insert(CANDIDATES.to_owned(), candidates_body(&[]));
        let (outcome, details) = audited(&no_source);
        assert_eq!(
            outcome.state,
            State::Unavailable("未找到同提交的合并组 CI".to_owned())
        );
        assert_eq!(
            conclusion_line("postjudge", &outcome),
            "workspace-test-reuse postjudge=unavailable reason=\"未找到同提交的合并组 CI\" \
             prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 prejudge_pair=source_missing prejudge_sample=not_comparable"
        );
        assert_eq!(
            last(&details),
            Some(pairing("事后判定没有确认来源，两个判定不能配对。").as_str())
        );

        // 两边都没有来源：两句话都说。
        let mut neither = responses();
        with_prejudging(
            &mut neither,
            "workspace-test-reuse prejudge=unavailable reason=\"未找到同提交的合并组 CI\"",
        );
        neither.insert(CANDIDATES.to_owned(), candidates_body(&[]));
        let (outcome, details) = audited(&neither);
        assert_eq!(
            conclusion_line("postjudge", &outcome),
            "workspace-test-reuse postjudge=unavailable reason=\"未找到同提交的合并组 CI\" \
             prejudge=unavailable prejudge_pair=source_missing prejudge_sample=not_comparable"
        );
        assert_eq!(
            last(&details),
            Some(
                pairing("前置判定的结论行没有写来源，事后判定没有确认来源，两个判定不能配对。")
                    .as_str()
            )
        );

        // 默认测试被路径门跳过：事后判定不适用，没有来源，同样配不了对。
        let mut skipped = responses();
        with_prejudging(&mut skipped, reusable);
        skipped.insert(
            MAIN_JOBS.to_owned(),
            serde_json::json!({"jobs": [
                job_body(501, 900, SHA, &[("Run workspace tests", "skipped")]),
                named_job_body(PREJUDGE_JOB, 600, 900, SHA, &[], "success"),
            ]})
            .to_string(),
        );
        let (outcome, details) = audited(&skipped);
        assert_eq!(
            outcome.state,
            State::NotApplicable("不适用。本次 main 默认测试步骤已由路径门跳过。")
        );
        assert_eq!(
            conclusion_line("postjudge", &outcome),
            "workspace-test-reuse postjudge=not_applicable \
             reason=\"不适用。本次 main 默认测试步骤已由路径门跳过。\" \
             prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 prejudge_pair=source_missing prejudge_sample=not_comparable"
        );
        assert_eq!(
            last(&details),
            Some(pairing("事后判定没有确认来源，两个判定不能配对。").as_str())
        );

        // 写了来源却读不全、或不是数字：整行不算结论，结论行不带前置状态。
        for odd in [
            "workspace-test-reuse prejudge=reusable source_run=100",
            "workspace-test-reuse prejudge=reusable source_attempt=1",
            "workspace-test-reuse prejudge=reusable source_run=100 source_attempt=first",
        ] {
            let mut responses = responses();
            with_prejudging(&mut responses, odd);
            let (outcome, details) = audited(&responses);
            assert_eq!(
                last(&details),
                Some(format!("{lead}结论行读不懂：`{odd}`。").as_str()),
                "{odd}"
            );
            assert_eq!(outcome.facts.prejudge, None, "{odd}");
            let post = conclusion_line("postjudge", &outcome);
            assert!(!post.contains("prejudge"), "{odd}\n{post}");
        }

        // 影子 job 不属于这次运行的这次尝试：不读它。
        let mut foreign = responses();
        with_prejudging(&mut foreign, reusable);
        let mut job = named_job_body(PREJUDGE_JOB, 600, 900, SHA, &[], "success");
        job["run_attempt"] = serde_json::json!(2);
        foreign.insert(
            MAIN_JOBS.to_owned(),
            serde_json::json!({"jobs": [job_body(501, 900, SHA, &STEPS), job]}).to_string(),
        );
        let (outcome, details) = audited(&foreign);
        assert_eq!(
            last(&details),
            Some(format!("{lead}本次运行没有留下结论。").as_str())
        );
        assert_eq!(outcome.facts.prejudge, None);
        assert!(!conclusion_line("postjudge", &outcome).contains("prejudge="));
    }

    #[test]
    fn only_two_real_verdicts_make_a_sample() {
        let compared = "- 两个判定的来源：";
        fn last(details: &[String]) -> Option<&str> {
            details.last().map(String::as_str)
        }
        let reusable = "workspace-test-reuse prejudge=reusable executable=2 skipped=91 source_run=100 source_attempt=1";

        // 同一份回执，两边都取不到证据：来源相同、状态也相同，但谁都没有判，不是一致
        // 样本。`prejudge_pair` 照实写同来源，`prejudge_sample` 说明为什么不算。
        let mut both_blind = responses();
        with_prejudging(
            &mut both_blind,
            "workspace-test-reuse prejudge=unavailable reason=\"cargo nextest list 的输出不是可识别的清单\" source_run=100 source_attempt=1",
        );
        both_blind.remove(MAIN_LOG);
        let (outcome, details) = audited(&both_blind);
        assert_eq!(outcome.facts.source, Some((100, 1)));
        let post = conclusion_line("postjudge", &outcome);
        assert!(
            post.starts_with("workspace-test-reuse postjudge=unavailable reason="),
            "{post}"
        );
        assert!(
            post.ends_with(
                " prejudge=unavailable prejudge_source_run=100 prejudge_source_attempt=1 \
                 prejudge_pair=same_source prejudge_sample=prejudge_unavailable"
            ),
            "{post}"
        );
        let report = details.join("\n");
        assert_eq!(
            last(&details),
            Some(
                format!("{compared}取自同一份合并组回执（运行 100 的第 1 次尝试），但前置判定取不到证据、没有得出判定；两个状态相同也不计为一致的证据。").as_str()
            )
        );
        assert!(!report.contains("计为一致样本"), "{report}");

        // 前置判了，事后取不到 main 的日志：同样没有两个判定可比。
        let mut blind_after = responses();
        with_prejudging(&mut blind_after, reusable);
        blind_after.remove(MAIN_LOG);
        let (outcome, details) = audited(&blind_after);
        let post = conclusion_line("postjudge", &outcome);
        assert!(
            post.ends_with(
                " prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 \
                 prejudge_pair=same_source prejudge_sample=postjudge_unavailable"
            ),
            "{post}"
        );
        assert_eq!(
            last(&details),
            Some(
                format!("{compared}取自同一份合并组回执（运行 100 的第 1 次尝试），但事后判定取不到证据、没有得出判定；不计样本。").as_str()
            )
        );
        assert!(!details.join("\n").contains("计为一致样本"));

        // 同一份回执，两边都判了而结论不同：这是不一致样本，照实计。
        let mut disagree = responses();
        with_prejudging(
            &mut disagree,
            "workspace-test-reuse prejudge=fallback reasons=runner_image executable=2 skipped=91 source_run=100 source_attempt=1",
        );
        let (outcome, details) = audited(&disagree);
        assert!(conclusion_line("postjudge", &outcome).ends_with(
            " prejudge=fallback prejudge_source_run=100 prejudge_source_attempt=1 \
                 prejudge_pair=same_source prejudge_sample=different"
        ));
        assert!(details.join("\n").contains("计为不一致样本"));

        // 事后不适用而来源相同，经 audit 走不到（默认测试被跳过时事后不确认来源）；
        // 直接核对分类、日志行与报告。
        let prejudged = read("reusable", Some((100, 1)));
        let not_applicable = conclude(
            Ok(Compared::NotApplicable("不适用。")),
            Facts {
                source: Some((100, 1)),
                prejudge: Some(prejudged.clone()),
                ..Facts::default()
            },
        );
        assert_eq!(
            conclusion_line("postjudge", &not_applicable),
            "workspace-test-reuse postjudge=not_applicable reason=\"不适用。\" source_run=100 source_attempt=1 \
             prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 \
             prejudge_pair=same_source prejudge_sample=postjudge_not_applicable"
        );
        assert_eq!(
            comparison_report(
                &prejudged,
                &Pairing::Same((100, 1)),
                &Sample::PostjudgeNotApplicable,
                &State::NotApplicable("不适用。")
            ),
            format!(
                "{compared}取自同一份合并组回执（运行 100 的第 1 次尝试），但事后判定不适用；不计样本。"
            )
        );

        // 分类逐项：来源不同或缺失一律比不了；同来源时依次看 job、前置、事后。
        let same = |source: (u64, u64)| pairing(Some(source), Some(source));
        let unavailable = || State::Unavailable("x".to_owned());
        let not_applicable = || State::NotApplicable("不适用。");
        for (pairing, job_succeeded, before, after, expected) in [
            (
                Pairing::Mismatch((100, 1), (100, 2)),
                true,
                "reusable",
                State::Reusable,
                Sample::NotComparable,
            ),
            (
                Pairing::Missing {
                    before: true,
                    after: false,
                },
                true,
                "reusable",
                State::Reusable,
                Sample::NotComparable,
            ),
            (
                same((100, 1)),
                false,
                "reusable",
                State::Reusable,
                Sample::PrejudgeJobFailed,
            ),
            (
                same((100, 1)),
                false,
                "unavailable",
                unavailable(),
                Sample::PrejudgeJobFailed,
            ),
            (
                same((100, 1)),
                true,
                "unavailable",
                unavailable(),
                Sample::PrejudgeUnavailable,
            ),
            (
                same((100, 1)),
                true,
                "reusable",
                unavailable(),
                Sample::PostjudgeUnavailable,
            ),
            (
                same((100, 1)),
                true,
                "reusable",
                not_applicable(),
                Sample::PostjudgeNotApplicable,
            ),
            (
                same((100, 1)),
                true,
                "not_applicable",
                State::Reusable,
                Sample::PrejudgeNotApplicable,
            ),
            (
                same((100, 1)),
                true,
                "not_applicable",
                not_applicable(),
                Sample::PrejudgeNotApplicable,
            ),
            (
                same((100, 1)),
                true,
                "reusable",
                State::Reusable,
                Sample::Consistent,
            ),
            (
                same((100, 1)),
                true,
                "fallback",
                State::Fallback(vec![Reason::Rustc]),
                Sample::Consistent,
            ),
            (
                same((100, 1)),
                true,
                "fallback",
                State::Reusable,
                Sample::Different,
            ),
        ] {
            let prejudged = Prejudged {
                state: before.to_owned(),
                source: Some((100, 1)),
                job_succeeded,
            };
            assert_eq!(
                sample(&prejudged, &pairing, &after),
                expected,
                "{before}，事后 {after:?}，job 成功={job_succeeded}"
            );
        }
    }

    #[test]
    fn a_failed_prejudgement_job_leaves_no_usable_conclusion() {
        let lead = "- 前置判定（默认测试执行之前，取自本轮环境与可执行清单）：";
        let pairing = "- 两个判定的来源：";
        let reusable = "workspace-test-reuse prejudge=reusable executable=2 skipped=91 source_run=100 source_attempt=1";

        // job 没成功，退出前却打印了结论行：报告照实写它留了什么，但这行不算结论；
        // 两个状态相同也不计样本，结论行里标明原因。
        for conclusion in ["failure", "cancelled", "timed_out"] {
            let mut canned = responses();
            with_prejudging_as(&mut canned, reusable, conclusion);
            let (outcome, details) = audited(&canned);
            assert_eq!(
                outcome.facts.prejudge,
                Some(Prejudged {
                    state: "reusable".to_owned(),
                    source: Some((100, 1)),
                    job_succeeded: false,
                }),
                "{conclusion}"
            );
            let report = details.join("\n");
            assert!(
                report.contains(&format!(
                    "{lead}前置判定的 job 结论是 {conclusion}。它在退出前留了一行结论（`{reusable}`），但 job 没成功，这行不算结论。"
                )),
                "{conclusion}\n{report}"
            );
            assert_eq!(
                details.last().map(String::as_str),
                Some(
                    format!("{pairing}取自同一份合并组回执（运行 100 的第 1 次尝试），但前置判定的 job 没成功，它留下的结论行不算结论；不计样本。").as_str()
                ),
                "{conclusion}"
            );
            assert!(!report.contains("两个结论一致"), "{conclusion}\n{report}");
            assert!(
                conclusion_line("postjudge", &outcome).ends_with(
                    " prejudge=reusable prejudge_source_run=100 prejudge_source_attempt=1 \
                     prejudge_pair=same_source prejudge_sample=prejudge_job_failed"
                ),
                "{conclusion}"
            );
        }

        // job 没成功，留下的结论行也读不懂：两处都照实说，结论行不带前置状态。
        let mut canned = responses();
        with_prejudging_as(
            &mut canned,
            "workspace-test-reuse prejudge=perhaps",
            "failure",
        );
        let (outcome, details) = audited(&canned);
        assert!(
            details.join("\n").contains(&format!(
                "{lead}前置判定的 job 结论是 failure，它留下的结论行也读不懂：`workspace-test-reuse prejudge=perhaps`。"
            )),
            "{}",
            details.join("\n")
        );
        assert_eq!(outcome.facts.prejudge, None);
        assert!(!conclusion_line("postjudge", &outcome).contains("prejudge"));

        // 接口没给出 job 的结论，它却有结论行：同样不算结论。
        let mut canned = responses();
        with_prejudging_as(&mut canned, reusable, "failure");
        let mut jobs: serde_json::Value = serde_json::from_str(&canned[MAIN_JOBS]).unwrap();
        jobs["jobs"][1]["conclusion"] = serde_json::Value::Null;
        canned.insert(MAIN_JOBS.to_owned(), jobs.to_string());
        let (outcome, details) = audited(&canned);
        assert!(
            details.join("\n").contains(&format!(
                "{lead}前置判定的 job 没有结论。它在退出前留了一行结论（`{reusable}`），但 job 没成功，这行不算结论。"
            )),
            "{}",
            details.join("\n")
        );
        assert!(
            conclusion_line("postjudge", &outcome)
                .ends_with("prejudge_pair=same_source prejudge_sample=prejudge_job_failed")
        );
    }
}
