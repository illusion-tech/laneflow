//! 合并组的逐任务影子回放（#1803 第一批）。不改变现行执行，也不切换合并组的
//! 执行方式。
//!
//! 影子计划算出候选计划之后，回放读本次运行各重活 job 与步骤的结论，逐任务
//! 并排给出四列：现行执行、候选选测、候选复用、差异原因。回放只用合并组自己的
//! 输入——基线取事件载荷的 `merge_group.base_sha`，现行执行取本次运行的 job
//! 结论——拿不到 PR 事件的计划输出。候选跳过的任务里，现行执行的那一步若是
//! 失败或取消，记为漏选；这是切换裁决要的数据。
//!
//! 第一批没有产出回执的来源，候选复用一列对每个任务都是不复用；放行与拒绝的
//! 规则先在这里定下并有用例，来源由后续批次接入。

use std::collections::BTreeSet;
use std::process::Command;

use serde::Deserialize;

use super::{Plan, TASKS, TaskDef, TaskPackages};

/// 回放只认的事件：队列按自己的 base 与 head 重算，不读 PR 事件的计划输出。
const EVENT: &str = "merge_group";

/// 任务结论的依据分三类（#1803）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// 只由文件树与固定配置决定。复用的前提是同一提交、同一有效配置与平台、
    /// 能由 Actions 查证的成功回执。
    TreeAndConfig,
    /// 需要额外证明：依赖 Git 历史、提交信息、事件、环境或外部状态。
    NeedsProof(&'static str),
    /// 必须现场执行。
    OnSite(&'static str),
}

impl Class {
    fn label(self) -> &'static str {
        match self {
            Self::TreeAndConfig => "只由文件树与固定配置决定",
            Self::NeedsProof(_) => "需要额外证明",
            Self::OnSite(_) => "必须现场执行",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::TreeAndConfig => "",
            Self::NeedsProof(what) | Self::OnSite(what) => what,
        }
    }
}

/// 回放覆盖的任务：计划任务表里的每一个，连同 ci.yml 里承载它的 job 与步骤。
struct ReplayTask {
    name: &'static str,
    job: &'static str,
    steps: &'static [&'static str],
}

const DEFAULTS: &str = "Rust default checks";
const FEATURES: &str = "Rust feature checks";
const EVIDENCE: &str = "Evidence fixture tests";
const PLACEMENT: &str = "Placement fixture tests";
const URBAN: &str = "Urban harness tests";
const WIRE: &str = "Wire toolchain audit";

const REPLAY_TASKS: &[ReplayTask] = &[
    ReplayTask {
        name: "clippy-default",
        job: DEFAULTS,
        steps: &["Check clippy lints", "Check clippy lints with all features"],
    },
    ReplayTask {
        name: "clippy-execution-evidence",
        job: FEATURES,
        steps: &["Check execution evidence lints"],
    },
    ReplayTask {
        name: "test-default",
        job: DEFAULTS,
        steps: &["Run workspace tests"],
    },
    ReplayTask {
        name: "test-execution-evidence",
        job: FEATURES,
        steps: &["Run execution evidence tests"],
    },
    ReplayTask {
        name: "clippy-motion-trace",
        job: FEATURES,
        steps: &["Check motion trace lints"],
    },
    ReplayTask {
        name: "test-motion-trace",
        job: FEATURES,
        steps: &["Run motion trace tests"],
    },
    ReplayTask {
        name: "test-doctest",
        job: DEFAULTS,
        steps: &["Run workspace doctests"],
    },
    ReplayTask {
        name: "compile-bevy-examples",
        job: DEFAULTS,
        steps: &["Check Bevy native example lints"],
    },
    ReplayTask {
        name: "test-urban-evidence",
        job: EVIDENCE,
        steps: &["Run evidence and generator tests"],
    },
    ReplayTask {
        name: "test-corridor-smoke",
        job: EVIDENCE,
        steps: &["Run corridor fixture smoke tests"],
    },
    ReplayTask {
        name: "placement-fixtures",
        job: PLACEMENT,
        steps: &[
            "Check placement fixture lints",
            "Run placement fixture tests",
        ],
    },
    ReplayTask {
        name: "test-urban-adapter",
        job: URBAN,
        steps: &["Run urban Adapter harness tests"],
    },
    ReplayTask {
        name: "wire-audit",
        job: WIRE,
        steps: &["Check wire toolchain audit", "Check runtime architecture"],
    },
];

/// 不在计划任务表里、结论类要一并交代的检查：承载它的 job 与步骤、依据类别。
/// 最后一个元素为假表示回放时这一步还没执行（是本 job 里排在后面的步骤），
/// 不去观测。
const OTHER_CHECKS: &[(&str, &str, Class, bool)] = &[
    (DEFAULTS, "Check formatting", Class::TreeAndConfig, true),
    (
        "Format derived check",
        "Check format-derived values",
        Class::TreeAndConfig,
        true,
    ),
    (
        "Commit message",
        "Check documentation model and generated indexes",
        Class::TreeAndConfig,
        true,
    ),
    (
        "Commit message",
        "Check toolchain pinning",
        Class::TreeAndConfig,
        true,
    ),
    (
        "Commit message",
        "Check commit messages",
        Class::NeedsProof("读提交范围：依赖 Git 历史与 base 引用"),
        true,
    ),
    (
        "Markdown tables",
        "Warn on Markdown table formatting",
        Class::TreeAndConfig,
        true,
    ),
    (
        "Dependency policy",
        "Check fuzz lockfile follows root lockfile",
        Class::TreeAndConfig,
        true,
    ),
    (
        "Dependency policy",
        "Check advisories, licenses, bans, and sources",
        Class::OnSite("公告库联网更新，结果会随时间变；bans、licenses、sources 只读锁文件与配置"),
        true,
    ),
    (
        "Detect path changes",
        "Detect Rust and Bevy path changes",
        Class::OnSite("队列按自己的 base 与 head 重算"),
        true,
    ),
    (
        "Shadow plan",
        "Compare Fuzz selection",
        Class::NeedsProof("读事件环境与 fuzz.yml"),
        false,
    ),
];

/// 回放是否在这个事件上做。
pub(super) fn replays(event: &str) -> bool {
    event == EVENT
}

/// 逐任务回放的 markdown。任何一步确认不了现行执行都只降级成说明，不让
/// job 失败：影子不改门禁行为。
pub(super) fn replay_markdown(plan: &Plan, members: &BTreeSet<String>) -> String {
    match run_identity().and_then(|run| observe_from(&gh_api, &run)) {
        Ok(observed) => render(plan, members, &observed),
        Err(reason) => render_without_observation(plan, members, &reason),
    }
}

// ---------------------------------------------------------------------------
// 现行执行的观测
// ---------------------------------------------------------------------------

/// 本次运行的身份，用来核对取回的 job 确实属于它。
struct RunIdentity {
    repository: String,
    run_id: u64,
    attempt: u64,
}

fn run_identity() -> Result<RunIdentity, String> {
    let read = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| format!("缺少 {name}"))
    };
    let repository = read("GITHUB_REPOSITORY")?;
    let run_id = read("GITHUB_RUN_ID")?;
    let run_id: u64 = run_id
        .parse()
        .map_err(|_| format!("GITHUB_RUN_ID `{run_id}` 不是数字"))?;
    let attempt = std::env::var("GITHUB_RUN_ATTEMPT").unwrap_or_default();
    let attempt = if attempt.trim().is_empty() {
        1
    } else {
        attempt
            .parse()
            .map_err(|_| format!("GITHUB_RUN_ATTEMPT `{attempt}` 不是数字"))?
    };
    Ok(RunIdentity {
        repository,
        run_id,
        attempt,
    })
}

/// 经 GitHub CLI 读一个 API 端点。`workspace_test_reuse` 里有一份同样的调用，
/// 回执来源接入后合并成一处。
fn gh_api(endpoint: &str) -> Result<String, String> {
    let output = Command::new("gh")
        .args(["api", endpoint])
        .output()
        .map_err(|_| "无法启动 GitHub CLI".to_owned())?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!("GitHub API 读取失败：{reason}"));
    }
    String::from_utf8(output.stdout).map_err(|_| "GitHub API 返回的不是有效的 UTF-8".to_owned())
}

/// 读本次运行（指定尝试）的全部 job 与步骤结论。`fetch` 单独拆出来供测试顶替。
fn observe_from(
    fetch: &dyn Fn(&str) -> Result<String, String>,
    run: &RunIdentity,
) -> Result<Observed, String> {
    let endpoint = format!(
        "repos/{}/actions/runs/{}/attempts/{}/jobs?per_page=100",
        run.repository, run.run_id, run.attempt
    );
    parse_observed(&fetch(&endpoint)?, run)
}

#[derive(Deserialize)]
struct JobsDoc {
    total_count: usize,
    jobs: Vec<JobDoc>,
}

#[derive(Deserialize)]
struct JobDoc {
    name: String,
    run_id: u64,
    run_attempt: u64,
    steps: Vec<StepDoc>,
}

#[derive(Deserialize)]
struct StepDoc {
    name: String,
    conclusion: Option<String>,
}

/// 一次运行里各 job 的步骤结论。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Observed {
    jobs: Vec<ObservedJob>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedJob {
    name: String,
    steps: Vec<ObservedStep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedStep {
    name: String,
    conclusion: Option<String>,
}

/// 解析 job 清单。页没取全、job 不属于本次运行的这一次尝试，都确认不了。
fn parse_observed(text: &str, run: &RunIdentity) -> Result<Observed, String> {
    let doc: JobsDoc =
        serde_json::from_str(text).map_err(|_| "本次运行的 job 元数据格式无法识别".to_owned())?;
    if doc.total_count != doc.jobs.len() {
        return Err(format!(
            "本次运行的 job 超过一页（共 {} 项，取回 {} 项）",
            doc.total_count,
            doc.jobs.len()
        ));
    }
    if doc
        .jobs
        .iter()
        .any(|job| job.run_id != run.run_id || job.run_attempt != run.attempt)
    {
        return Err("取回的 job 不属于本次运行的这一次尝试".to_owned());
    }
    Ok(Observed {
        jobs: doc
            .jobs
            .into_iter()
            .map(|job| ObservedJob {
                name: job.name,
                steps: job
                    .steps
                    .into_iter()
                    .map(|step| ObservedStep {
                        name: step.name,
                        conclusion: step.conclusion,
                    })
                    .collect(),
            })
            .collect(),
    })
}

/// 一个步骤的结论；确认不了时返回原因。同名的 job 或步骤出现多个算有歧义。
fn step_conclusion<'a>(
    observed: &'a Observed,
    job: &str,
    step: &str,
) -> Result<Option<&'a str>, String> {
    let mut jobs = observed.jobs.iter().filter(|found| found.name == job);
    let found = match (jobs.next(), jobs.next()) {
        (Some(found), None) => found,
        (None, _) => return Err(format!("本次运行没有「{job}」job")),
        (Some(_), Some(_)) => return Err(format!("「{job}」job 出现多个，结果有歧义")),
    };
    let mut steps = found.steps.iter().filter(|found| found.name == step);
    match (steps.next(), steps.next()) {
        (Some(found), None) => Ok(found.conclusion.as_deref()),
        (None, _) => Err(format!("「{job}」里没有步骤「{step}」")),
        (Some(_), Some(_)) => Err(format!("步骤「{step}」出现多个，结果有歧义")),
    }
}

// ---------------------------------------------------------------------------
// 逐任务结论
// ---------------------------------------------------------------------------

/// 现行执行：由承载步骤的结论合成。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Current {
    Executed,
    /// 步骤组里有的步骤被条件跳过，其余成功。
    Partial(Vec<String>),
    Skipped,
    /// 有步骤失败或超时；记下是哪几步。
    Failed(Vec<String>),
    Cancelled(Vec<String>),
    /// 确认不了；记下原因。
    Unknown(String),
}

impl Current {
    /// 现行执行跑过这个任务：跑过才谈得上漏选。
    fn ran(&self) -> bool {
        matches!(
            self,
            Self::Executed | Self::Partial(_) | Self::Failed(_) | Self::Cancelled(_)
        )
    }

    /// 现行执行跑过且没有成功：失败或取消。
    fn broke(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Cancelled(_))
    }

    fn text(&self) -> String {
        match self {
            Self::Executed => "执行成功".to_owned(),
            Self::Partial(skipped) => format!("执行成功（跳过 {}）", skipped.join("、")),
            Self::Skipped => "跳过".to_owned(),
            Self::Failed(steps) => format!("失败：{}", steps.join("、")),
            Self::Cancelled(steps) => format!("取消：{}", steps.join("、")),
            Self::Unknown(reason) => format!("无法确认：{reason}"),
        }
    }
}

/// 把一组步骤的结论合成现行执行的结论。
fn summarize(steps: &[(&str, Option<&str>)]) -> Current {
    let named = |wanted: &[&str]| {
        steps
            .iter()
            .filter(|(_, found)| found.is_some_and(|found| wanted.contains(&found)))
            .map(|(name, _)| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    if let Some(reason) = steps.iter().find_map(|(name, found)| match *found {
        None => Some(format!("步骤「{name}」没有结论")),
        Some("success" | "skipped" | "failure" | "cancelled" | "timed_out") => None,
        Some(other) => Some(format!("步骤「{name}」的结论无法识别：{other}")),
    }) {
        return Current::Unknown(reason);
    }
    let failed = named(&["failure", "timed_out"]);
    if !failed.is_empty() {
        return Current::Failed(failed);
    }
    let cancelled = named(&["cancelled"]);
    if !cancelled.is_empty() {
        return Current::Cancelled(cancelled);
    }
    let skipped = named(&["skipped"]);
    match skipped.len() {
        0 => Current::Executed,
        count if count == steps.len() => Current::Skipped,
        _ => Current::Partial(skipped),
    }
}

fn task_current(observed: &Observed, task: &ReplayTask) -> Current {
    task.steps
        .iter()
        .map(|step| step_conclusion(observed, task.job, step).map(|found| (*step, found)))
        .collect::<Result<Vec<_>, _>>()
        .map(|steps| summarize(&steps))
        .unwrap_or_else(Current::Unknown)
}

/// 候选选测：计划给这个任务的范围。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Candidate {
    Full,
    Narrowed(Vec<String>),
    NotSelected,
}

impl Candidate {
    fn selected(&self) -> bool {
        !matches!(self, Self::NotSelected)
    }

    fn text(&self) -> String {
        match self {
            Self::Full => "全量".to_owned(),
            Self::Narrowed(packages) => {
                format!("收窄到 {} 个包：{}", packages.len(), packages.join(", "))
            }
            Self::NotSelected => "不选".to_owned(),
        }
    }
}

/// 任务在现行执行里的完整范围。
fn full_scope(packages: &TaskPackages, members: &BTreeSet<String>) -> BTreeSet<String> {
    match packages {
        TaskPackages::Affected => members.clone(),
        TaskPackages::AffectedExclude(excluded) => members
            .iter()
            .filter(|member| !excluded.contains(&member.as_str()))
            .cloned()
            .collect(),
        TaskPackages::Fixed(set) | TaskPackages::Gate { packages: set, .. } => {
            set.iter().map(|name| (*name).to_owned()).collect()
        }
    }
}

fn candidate(plan: &Plan, definition: &TaskDef, members: &BTreeSet<String>) -> Candidate {
    let selected = plan
        .tasks
        .iter()
        .find(|task| task.name == definition.name)
        .map(|task| task.packages.as_slice())
        .unwrap_or_default();
    // 全量回退时选中所有行。
    if plan.full {
        return Candidate::Full;
    }
    if selected.is_empty() {
        return Candidate::NotSelected;
    }
    let chosen: BTreeSet<String> = selected.iter().cloned().collect();
    if chosen == full_scope(&definition.packages, members) {
        Candidate::Full
    } else {
        Candidate::Narrowed(selected.to_vec())
    }
}

/// 候选回执的核对结果。第一批没有产出回执的来源，生产路径只会得到
/// [`ReceiptCheck::NoSource`]；其余变体先由规则用例守住，来源接入后才有
/// 生产调用方。
#[allow(dead_code, reason = "第一批没有回执来源，拒绝分支只在规则用例里构造")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReceiptCheck {
    NoSource,
    /// 回执指向的提交、事件、workflow 或仓库与本次对不上。
    IdentityMismatch(&'static str),
    /// 来源的结论不是成功：失败、取消或过期。
    NotSuccessful(&'static str),
    /// 同名 job 或步骤出现多个。
    Ambiguous,
    Verified,
}

/// 候选复用的结论。只有核对通过才复用；其余一律不复用并写明原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reuse {
    Yes,
    No(&'static str),
}

fn reuse(check: ReceiptCheck) -> Reuse {
    match check {
        ReceiptCheck::Verified => Reuse::Yes,
        ReceiptCheck::NoSource => Reuse::No("没有回执来源"),
        ReceiptCheck::IdentityMismatch(what) => Reuse::No(what),
        ReceiptCheck::NotSuccessful(what) => Reuse::No(what),
        ReceiptCheck::Ambiguous => Reuse::No("结果有歧义"),
    }
}

impl Reuse {
    fn text(&self) -> String {
        match self {
            Self::Yes => "可复用".to_owned(),
            Self::No(reason) => format!("不复用：{reason}"),
        }
    }
}

/// 现行执行与候选选测的差异。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Difference {
    /// 两边范围相同。
    Same,
    /// 现行全量，候选只选了一部分。
    Narrowed,
    /// 现行执行了，候选不选。现行这一步若失败，就是漏选。
    CandidateSkipped,
    /// 现行跳过，候选要选：路径门比候选模型松。
    CurrentSkipped,
    /// 现行执行确认不了，比不了。
    Unknown,
}

fn difference(current: &Current, candidate: &Candidate) -> Difference {
    if matches!(current, Current::Unknown(_)) {
        return Difference::Unknown;
    }
    match (current.ran(), candidate) {
        (true, Candidate::NotSelected) => Difference::CandidateSkipped,
        (false, Candidate::NotSelected) => Difference::Same,
        (false, _) => Difference::CurrentSkipped,
        (true, Candidate::Full) => Difference::Same,
        (true, Candidate::Narrowed(_)) => Difference::Narrowed,
    }
}

struct Row {
    name: &'static str,
    current: Current,
    candidate: Candidate,
    reuse: Reuse,
    difference: Difference,
}

impl Row {
    /// 候选跳过了一个现行执行没有成功的任务。
    fn missed(&self) -> bool {
        self.difference == Difference::CandidateSkipped && self.current.broke()
    }

    fn difference_text(&self) -> &'static str {
        match self.difference {
            Difference::Same if self.candidate.selected() => "一致：全量",
            Difference::Same => "一致：都不跑",
            Difference::Narrowed => "收窄：现行全量，候选只选一部分",
            Difference::CandidateSkipped if self.missed() => "候选跳过，而现行执行没有成功：漏选",
            Difference::CandidateSkipped => "候选跳过：现行执行了",
            Difference::CurrentSkipped => "现行漏跑：路径门没跑，候选要选",
            Difference::Unknown => "现行执行无法确认，比不了",
        }
    }
}

fn replay(plan: &Plan, members: &BTreeSet<String>, observed: &Observed) -> Vec<Row> {
    REPLAY_TASKS
        .iter()
        .filter_map(|task| {
            let definition = TASKS
                .iter()
                .find(|definition| definition.name == task.name)?;
            let current = task_current(observed, task);
            let candidate = candidate(plan, definition, members);
            Some(Row {
                name: task.name,
                difference: difference(&current, &candidate),
                current,
                candidate,
                reuse: reuse(ReceiptCheck::NoSource),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// summary
// ---------------------------------------------------------------------------

const TITLE: &str = "## 合并组逐任务影子回放（#1803，不改变门禁行为）";

fn render(plan: &Plan, members: &BTreeSet<String>, observed: &Observed) -> String {
    let rows = replay(plan, members, observed);
    let count = |difference| {
        rows.iter()
            .filter(|row| row.difference == difference)
            .count()
    };
    let missed = rows
        .iter()
        .filter(|row| row.missed())
        .map(|row| row.name)
        .collect::<Vec<_>>();
    let mut out = format!(
        "{TITLE}\n\n现行执行取本次运行各 job 与步骤的结论。逐任务 {} 项：一致 {}、收窄 {}、候选跳过 {}（其中漏选 {}）、现行漏跑 {}、比不了 {}。\n\n",
        rows.len(),
        count(Difference::Same),
        count(Difference::Narrowed),
        count(Difference::CandidateSkipped),
        missed.len(),
        count(Difference::CurrentSkipped),
        count(Difference::Unknown),
    );
    if !missed.is_empty() {
        out.push_str(&format!("⚠️ 漏选：{}。\n\n", missed.join("、")));
    }
    out.push_str("| 任务 | 现行执行 | 候选选测 | 候选复用 | 差异原因 |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for row in &rows {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            row.name,
            row.current.text(),
            row.candidate.text(),
            row.reuse.text(),
            row.difference_text()
        ));
    }
    out.push_str("\n计划任务都只由文件树与固定配置决定；复用的前提是同一提交、同一有效配置与平台、能由 Actions 查证的成功回执。第一批没有回执来源，所以全部不复用。\n\n");
    out.push_str("计划任务之外的检查：\n\n");
    out.push_str("| 检查 | 结论类 | 现行执行 | 说明 |\n");
    out.push_str("| --- | --- | --- | --- |\n");
    for (job, step, class, observed_here) in OTHER_CHECKS {
        let current = if *observed_here {
            step_conclusion(observed, job, step)
                .map(|found| summarize(&[(step, found)]))
                .unwrap_or_else(Current::Unknown)
                .text()
        } else {
            "本 job 里排在回放之后的步骤，不观测".to_owned()
        };
        out.push_str(&format!(
            "| {step} | {} | {current} | {} |\n",
            class.label(),
            class.detail()
        ));
    }
    out
}

/// 现行执行确认不了时只列候选选测，并写明原因。
fn render_without_observation(plan: &Plan, members: &BTreeSet<String>, reason: &str) -> String {
    let mut out = format!(
        "{TITLE}\n\n⚠️ 现行执行无法确认，回放只列候选选测：{reason}\n\n| 任务 | 候选选测 | 候选复用 | 差异原因 |\n| --- | --- | --- | --- |\n"
    );
    for task in REPLAY_TASKS {
        let Some(definition) = TASKS.iter().find(|definition| definition.name == task.name) else {
            continue;
        };
        out.push_str(&format!(
            "| `{}` | {} | {} | 现行执行无法确认，比不了 |\n",
            task.name,
            candidate(plan, definition, members).text(),
            reuse(ReceiptCheck::NoSource).text()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use super::super::{Plan, RegistryCheck, TASKS, TaskPlan};
    use super::*;

    const CI_WORKFLOW: &str = ".github/workflows/ci.yml";

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    fn read(relative: &str) -> String {
        std::fs::read_to_string(repo_root().join(relative))
            .unwrap_or_else(|error| panic!("读不到 {relative}：{error}"))
    }

    /// 一个 job 的文本：从它的 `name:` 行往前找到 job 键，到下一个 job 键为止。
    fn job_block(ci: &str, name: &str) -> String {
        let lines: Vec<&str> = ci.lines().collect();
        let is_job_key = |line: &&str| {
            line.starts_with("  ")
                && !line.starts_with("   ")
                && line.trim_end().ends_with(':')
                && !line.trim().contains(' ')
        };
        let at = lines
            .iter()
            .position(|line| line == &format!("    name: {name}"))
            .unwrap_or_else(|| panic!("ci.yml 里没有名为 {name} 的 job"));
        let start = lines[..=at]
            .iter()
            .rposition(is_job_key)
            .expect("job 键在 name 之前");
        let end = lines[at + 1..]
            .iter()
            .position(is_job_key)
            .map_or(lines.len(), |offset| at + 1 + offset);
        lines[start..end].join("\n")
    }

    fn members() -> BTreeSet<String> {
        [
            "laneflow-runtime",
            "laneflow-scenario",
            "laneflow-bevy",
            "laneflow-urban-harness",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    }

    /// 一份计划：`selected` 给出各任务选中的包，没提到的任务不选。
    fn plan(full: bool, selected: &[(&'static str, &[&str])]) -> Plan {
        Plan {
            full,
            reasons: Vec::new(),
            seeds: BTreeSet::new(),
            affected: BTreeSet::new(),
            tasks: TASKS
                .iter()
                .map(|definition| TaskPlan {
                    name: definition.name,
                    packages: selected
                        .iter()
                        .find(|(name, _)| *name == definition.name)
                        .map(|(_, packages)| {
                            packages.iter().map(|name| (*name).to_owned()).collect()
                        })
                        .unwrap_or_default(),
                    note: definition.note,
                })
                .collect(),
            classification: Vec::new(),
            registry_check: RegistryCheck::Consistent {
                cross_package_edges: 0,
            },
        }
    }

    /// 回放任务表里的 job 与步骤，全部成功。
    fn all_successful() -> Observed {
        let mut jobs: BTreeMap<&str, Vec<ObservedStep>> = BTreeMap::new();
        for task in REPLAY_TASKS {
            let steps = jobs.entry(task.job).or_default();
            for step in task.steps {
                if !steps.iter().any(|found| found.name == *step) {
                    steps.push(ObservedStep {
                        name: (*step).to_owned(),
                        conclusion: Some("success".to_owned()),
                    });
                }
            }
        }
        Observed {
            jobs: jobs
                .into_iter()
                .map(|(name, steps)| ObservedJob {
                    name: name.to_owned(),
                    steps,
                })
                .collect(),
        }
    }

    fn run() -> RunIdentity {
        RunIdentity {
            repository: "octo/repo".to_owned(),
            run_id: 7,
            attempt: 2,
        }
    }

    fn row<'a>(rows: &'a [Row], name: &str) -> &'a Row {
        rows.iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("回放里没有 {name}"))
    }

    /// job 里步骤的名字，按出现顺序：字面写的 `name:`，别名引用的取锚点步骤的
    /// 名字。
    fn step_names(ci: &str, block: &str) -> Vec<String> {
        let lines: Vec<&str> = ci.lines().collect();
        let mut names = Vec::new();
        for line in block.lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix("- name: ") {
                names.push(name.to_owned());
            } else if let Some(alias) = line.strip_prefix("- *") {
                let anchor = format!("&{alias}");
                let at = lines
                    .iter()
                    .position(|line| line.contains(&anchor))
                    .unwrap_or_else(|| panic!("ci.yml 里没有锚点 {alias}"));
                let name = lines[at + 1..]
                    .iter()
                    .find_map(|line| line.trim().strip_prefix("name: "))
                    .unwrap_or_else(|| panic!("锚点 {alias} 后面没有 name"));
                names.push(name.to_owned());
            }
        }
        names
    }

    #[test]
    fn replay_tables_cover_the_planner_tasks_and_name_real_steps() {
        let task_names: Vec<&str> = TASKS.iter().map(|task| task.name).collect();
        let replay_names: Vec<&str> = REPLAY_TASKS.iter().map(|task| task.name).collect();
        assert_eq!(replay_names, task_names, "回放任务与计划任务一一对应");
        let ci = read(CI_WORKFLOW);
        for task in REPLAY_TASKS {
            let steps = step_names(&ci, &job_block(&ci, task.job));
            for step in task.steps {
                assert!(
                    steps.iter().any(|found| found == step),
                    "{} 里没有步骤 {step}",
                    task.job
                );
            }
        }
        for (job, step, _class, observed_here) in OTHER_CHECKS {
            let steps = step_names(&ci, &job_block(&ci, job));
            assert!(
                steps.iter().any(|found| found == step),
                "{job} 里没有步骤 {step}"
            );
            if *observed_here {
                assert!(
                    *job != "Shadow plan",
                    "回放所在 job 的步骤只有在回放之后才执行，不能当已执行的来观测"
                );
            }
        }
        let classes: Vec<Class> = OTHER_CHECKS.iter().map(|(_, _, class, _)| *class).collect();
        assert!(classes.contains(&Class::NeedsProof("读事件环境与 fuzz.yml")));
        assert!(
            classes
                .iter()
                .any(|class| matches!(class, Class::OnSite(_)))
        );
        assert!(
            classes
                .iter()
                .any(|class| matches!(class, Class::TreeAndConfig)),
            "计划任务之外也有只由文件树与固定配置决定的检查"
        );
    }

    #[test]
    fn ci_shadow_job_runs_last_and_never_reads_the_pr_plan() {
        let ci = read(CI_WORKFLOW);
        let block = job_block(&ci, "Shadow plan");
        assert!(
            block.lines().any(|line| line.trim()
                == "if: ${{ !cancelled() && github.event_name == 'merge_group' }}"),
            "回放只在合并组上做，且不因前面的 job 失败而不跑"
        );
        let needs = block
            .lines()
            .find(|line| line.trim_start().starts_with("needs: "))
            .expect("Shadow plan 须声明 needs");
        let needs: Vec<&str> = needs
            .trim()
            .trim_start_matches("needs: ")
            .trim_matches(['[', ']'])
            .split(',')
            .map(str::trim)
            .collect();
        assert_eq!(
            needs,
            [
                "rust",
                "evidence-fixtures",
                "placement-fixtures",
                "rust-urban",
                "wire-audit"
            ],
            "排在汇总与四个专项 job 之后，才读得到现行执行的结论"
        );
        assert!(!block.contains("pr-plan"), "回放不读 PR 事件的计划输出");
        assert!(
            block.contains("actions: read"),
            "读本次运行的 job 需要 actions: read"
        );
        assert!(
            block.contains("GH_TOKEN: ${{ github.token }}"),
            "GitHub CLI 要有令牌"
        );
        // 字面的 run 行只有影子计划这一行；Fuzz 对照的两步是别处定义的别名。
        let runs: Vec<&str> = block
            .lines()
            .filter(|line| line.trim_start().starts_with("run: "))
            .map(|line| line.trim())
            .collect();
        assert_eq!(
            runs,
            ["run: cargo run --quiet --locked -p xtask -- ci-plan --shadow"],
            "回放不新增 shell 步骤"
        );
        assert_eq!(
            step_names(&ci, &block),
            [
                "Checkout",
                "Set up Rust toolchain",
                "Cache Rust dependencies",
                "Run shadow plan",
                "Compare Fuzz selection",
                "Record unavailable Fuzz comparison",
            ],
            "影子计划先跑，Fuzz 对照在它之后"
        );
    }

    #[test]
    fn replay_runs_only_on_merge_groups() {
        assert!(replays("merge_group"));
        for event in ["pull_request", "push", "schedule", "workflow_dispatch", ""] {
            assert!(!replays(event), "{event}");
        }
    }

    #[test]
    fn full_run_matches_full_plan_and_affected_plan_is_compared_task_by_task() {
        let rows = replay(&plan(true, &[]), &members(), &all_successful());
        assert_eq!(rows.len(), TASKS.len());
        for row in &rows {
            assert_eq!(row.difference, Difference::Same, "{}", row.name);
            assert_eq!(row.candidate, Candidate::Full, "{}", row.name);
            assert_eq!(row.current, Current::Executed, "{}", row.name);
            assert_eq!(row.reuse, Reuse::No("没有回执来源"), "{}", row.name);
            assert!(!row.missed());
        }

        // 只动了 runtime 与 scenario：固定配置任务范围不变，随受影响集的任务
        // 收窄，门控任务里门不含这两个包的不选。
        let selected: &[(&str, &[&str])] = &[
            ("clippy-default", &["laneflow-runtime", "laneflow-scenario"]),
            ("test-default", &["laneflow-runtime"]),
            ("test-doctest", &["laneflow-runtime", "laneflow-scenario"]),
            (
                "clippy-motion-trace",
                &["laneflow-runtime", "laneflow-scenario"],
            ),
            (
                "test-motion-trace",
                &["laneflow-runtime", "laneflow-scenario"],
            ),
        ];
        let rows = replay(&plan(false, selected), &members(), &all_successful());
        let clippy = row(&rows, "clippy-default");
        assert_eq!(
            clippy.candidate,
            Candidate::Narrowed(vec![
                "laneflow-runtime".to_owned(),
                "laneflow-scenario".to_owned()
            ])
        );
        assert_eq!(clippy.difference, Difference::Narrowed);
        assert_eq!(clippy.difference_text(), "收窄：现行全量，候选只选一部分");
        let motion = row(&rows, "test-motion-trace");
        assert_eq!(
            motion.candidate,
            Candidate::Full,
            "固定配置任务不随闭包收窄"
        );
        assert_eq!(motion.difference, Difference::Same);
        let urban = row(&rows, "test-urban-adapter");
        assert_eq!(urban.candidate, Candidate::NotSelected);
        assert_eq!(urban.difference, Difference::CandidateSkipped);
        assert!(!urban.missed(), "现行执行成功的不算漏选");
        assert_eq!(urban.difference_text(), "候选跳过：现行执行了");
    }

    #[test]
    fn a_failed_current_step_that_the_candidate_skips_is_a_missed_selection() {
        let selected: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        let job = observation
            .jobs
            .iter_mut()
            .find(|job| job.name == URBAN)
            .expect("观测里有 Urban harness tests");
        job.steps[0].conclusion = Some("failure".to_owned());
        let rows = replay(&plan(false, selected), &members(), &observation);
        let urban = row(&rows, "test-urban-adapter");
        assert_eq!(
            urban.current,
            Current::Failed(vec!["Run urban Adapter harness tests".to_owned()])
        );
        assert!(urban.missed());
        assert_eq!(
            urban.difference_text(),
            "候选跳过，而现行执行没有成功：漏选"
        );

        // 同形的通过用例：候选选了它，或现行执行成功、取消以外的结论，都不算漏选。
        let all: &[(&str, &[&str])] = &[("test-urban-adapter", &["laneflow-urban-harness"])];
        let rows = replay(&plan(false, all), &members(), &observation);
        assert!(!row(&rows, "test-urban-adapter").missed());
        let rows = replay(&plan(false, selected), &members(), &all_successful());
        assert!(rows.iter().all(|row| !row.missed()));

        // 超时算失败；取消同样算现行执行没有成功。
        for conclusion in ["timed_out", "cancelled"] {
            let mut observation = all_successful();
            observation
                .jobs
                .iter_mut()
                .find(|job| job.name == URBAN)
                .expect("观测里有 Urban harness tests")
                .steps[0]
                .conclusion = Some(conclusion.to_owned());
            let rows = replay(&plan(false, selected), &members(), &observation);
            let urban = row(&rows, "test-urban-adapter");
            assert!(urban.missed(), "{conclusion}");
            let label = if conclusion == "cancelled" {
                "取消"
            } else {
                "失败"
            };
            assert_eq!(
                urban.current.text(),
                format!("{label}：Run urban Adapter harness tests")
            );
        }
    }

    #[test]
    fn path_gate_skipping_what_the_candidate_selects_is_reported_as_current_under_execution() {
        let selected: &[(&str, &[&str])] = &[("placement-fixtures", &["laneflow-runtime"])];
        let mut observation = all_successful();
        for job in &mut observation.jobs {
            if job.name == PLACEMENT {
                for step in &mut job.steps {
                    step.conclusion = Some("skipped".to_owned());
                }
            }
        }
        let rows = replay(&plan(false, selected), &members(), &observation);
        let placement = row(&rows, "placement-fixtures");
        assert_eq!(placement.current, Current::Skipped);
        assert_eq!(placement.difference, Difference::CurrentSkipped);
        assert_eq!(
            placement.difference_text(),
            "现行漏跑：路径门没跑，候选要选"
        );
        // 两边都不跑是一致。
        let rows = replay(&plan(false, &[]), &members(), &observation);
        let placement = row(&rows, "placement-fixtures");
        assert_eq!(placement.difference, Difference::Same);
        assert_eq!(placement.difference_text(), "一致：都不跑");
    }

    #[test]
    fn anything_unverifiable_about_the_current_run_disables_the_comparison() {
        let selected: &[(&str, &[&str])] = &[("test-urban-adapter", &["laneflow-urban-harness"])];
        let complete = all_successful();
        let urban_index = |observation: &Observed| {
            observation
                .jobs
                .iter()
                .position(|job| job.name == URBAN)
                .expect("观测里有 Urban harness tests")
        };
        let without_job = {
            let mut observation = complete.clone();
            let index = urban_index(&observation);
            observation.jobs.remove(index);
            observation
        };
        let duplicated_job = {
            let mut observation = complete.clone();
            let index = urban_index(&observation);
            let job = observation.jobs[index].clone();
            observation.jobs.insert(index, job);
            observation
        };
        let without_step = {
            let mut observation = complete.clone();
            let index = urban_index(&observation);
            observation.jobs[index].steps.clear();
            observation
        };
        let duplicated_step = {
            let mut observation = complete.clone();
            let index = urban_index(&observation);
            let step = observation.jobs[index].steps[0].clone();
            observation.jobs[index].steps.push(step);
            observation
        };
        let unfinished = {
            let mut observation = complete.clone();
            let index = urban_index(&observation);
            observation.jobs[index].steps[0].conclusion = None;
            observation
        };
        let unrecognized = {
            let mut observation = complete.clone();
            let index = urban_index(&observation);
            observation.jobs[index].steps[0].conclusion = Some("neutral".to_owned());
            observation
        };
        let cases = [
            ("没有这个 job", without_job, "本次运行没有"),
            ("同名 job 两个", duplicated_job, "出现多个"),
            ("没有这一步", without_step, "里没有步骤"),
            ("同名步骤两个", duplicated_step, "出现多个"),
            ("步骤没有结论", unfinished, "没有结论"),
            ("结论认不出", unrecognized, "无法识别"),
        ];
        for (label, observation, expected) in cases {
            let rows = replay(&plan(false, selected), &members(), &observation);
            let urban = row(&rows, "test-urban-adapter");
            assert_eq!(urban.difference, Difference::Unknown, "{label}");
            assert!(
                matches!(urban.current, Current::Unknown(ref reason) if reason.contains(expected)),
                "{label}：{}",
                urban.current.text()
            );
            assert!(!urban.current.ran() && !urban.missed(), "{label}");
            // 别的任务照常比较：现行执行了而候选不选。
            assert_eq!(
                row(&rows, "wire-audit").difference,
                Difference::CandidateSkipped,
                "{label}"
            );
        }
    }

    #[test]
    fn step_groups_are_summarized_by_their_worst_step() {
        let cases = [
            (
                &[("a", Some("success")), ("b", Some("success"))][..],
                Current::Executed,
            ),
            (
                &[("a", Some("skipped")), ("b", Some("skipped"))][..],
                Current::Skipped,
            ),
            (
                &[("a", Some("success")), ("b", Some("skipped"))][..],
                Current::Partial(vec!["b".to_owned()]),
            ),
            (
                &[("a", Some("skipped")), ("b", Some("failure"))][..],
                Current::Failed(vec!["b".to_owned()]),
            ),
            (
                &[("a", Some("timed_out")), ("b", Some("failure"))][..],
                Current::Failed(vec!["a".to_owned(), "b".to_owned()]),
            ),
            (
                &[("a", Some("cancelled")), ("b", Some("success"))][..],
                Current::Cancelled(vec!["a".to_owned()]),
            ),
        ];
        for (steps, expected) in cases {
            assert_eq!(summarize(steps), expected, "{steps:?}");
        }
        // 两个步骤一个成功一个被跳过：算执行过，谈得上漏选。
        let mut observation = all_successful();
        for job in &mut observation.jobs {
            if job.name == PLACEMENT {
                for step in &mut job.steps {
                    if step.name == "Run placement fixture tests" {
                        step.conclusion = Some("skipped".to_owned());
                    }
                }
            }
        }
        let placement = REPLAY_TASKS
            .iter()
            .find(|task| task.name == "placement-fixtures")
            .expect("回放任务表里有 placement-fixtures");
        let current = task_current(&observation, placement);
        assert_eq!(
            current,
            Current::Partial(vec!["Run placement fixture tests".to_owned()])
        );
        assert!(current.ran() && !current.broke());
    }

    #[test]
    fn reuse_requires_a_verified_receipt_and_names_every_other_outcome() {
        assert_eq!(reuse(ReceiptCheck::Verified), Reuse::Yes);
        assert_eq!(Reuse::Yes.text(), "可复用");
        let rejected = [
            (ReceiptCheck::NoSource, "不复用：没有回执来源"),
            (
                ReceiptCheck::IdentityMismatch("回执属于别的提交"),
                "不复用：回执属于别的提交",
            ),
            (
                ReceiptCheck::NotSuccessful("来源已取消"),
                "不复用：来源已取消",
            ),
            (ReceiptCheck::Ambiguous, "不复用：结果有歧义"),
        ];
        for (check, expected) in rejected {
            assert_eq!(reuse(check).text(), expected);
        }
        // 第一批没有来源：回放里每一行都不复用。
        let rows = replay(&plan(true, &[]), &members(), &all_successful());
        assert!(
            rows.iter()
                .all(|row| row.reuse == Reuse::No("没有回执来源"))
        );
    }

    #[test]
    fn observed_jobs_must_belong_to_this_run_and_this_attempt_and_fit_one_page() {
        let text = r##"{"total_count":2,"jobs":[
            {"name":"Rust default checks","run_id":7,"run_attempt":2,"steps":[
                {"name":"Run workspace tests","conclusion":"success"},
                {"name":"Check clippy lints","conclusion":"skipped"}]},
            {"name":"Placement fixture tests","run_id":7,"run_attempt":2,"steps":[
                {"name":"Run placement fixture tests","conclusion":"failure"}]}
        ]}"##;
        let observed = parse_observed(text, &run()).expect("合法的 job 清单");
        assert_eq!(observed.jobs.len(), 2);
        assert_eq!(
            step_conclusion(&observed, DEFAULTS, "Run workspace tests"),
            Ok(Some("success"))
        );
        assert_eq!(
            step_conclusion(&observed, PLACEMENT, "Run placement fixture tests"),
            Ok(Some("failure"))
        );
        let other_attempt = RunIdentity {
            attempt: 1,
            ..run()
        };
        let other_run = RunIdentity { run_id: 8, ..run() };
        for (label, identity, expected) in [
            ("别的尝试", other_attempt, "这一次尝试"),
            ("别的运行", other_run, "这一次尝试"),
            ("页没取全", run(), "超过一页"),
        ] {
            let mut text = text.to_owned();
            if label == "页没取全" {
                text = text.replacen("\"total_count\":2", "\"total_count\":3", 1);
            }
            let error = parse_observed(&text, &identity).err().unwrap_or_default();
            assert!(error.contains(expected), "{label}：{error}");
        }
        assert!(parse_observed("not json", &run()).is_err());
        // 端点取本次运行的这一次尝试；取不到时原样报错。
        let asked = std::cell::RefCell::new(Vec::new());
        let fetch = |endpoint: &str| {
            asked.borrow_mut().push(endpoint.to_owned());
            Ok(text.to_owned())
        };
        assert!(observe_from(&fetch, &run()).is_ok());
        assert_eq!(
            asked.into_inner(),
            ["repos/octo/repo/actions/runs/7/attempts/2/jobs?per_page=100"]
        );
        let failing = |_: &str| Err("GitHub API 读取失败：没有权限".to_owned());
        assert_eq!(
            observe_from(&failing, &run()),
            Err("GitHub API 读取失败：没有权限".to_owned())
        );
    }

    #[test]
    fn summary_lists_every_task_and_flags_missed_selections() {
        let quiet = render(&plan(true, &[]), &members(), &all_successful());
        assert!(quiet.starts_with(TITLE));
        assert!(quiet.contains(&format!("逐任务 {} 项：一致 {}", TASKS.len(), TASKS.len())));
        assert!(quiet.contains("| 任务 | 现行执行 | 候选选测 | 候选复用 | 差异原因 |"));
        assert!(!quiet.contains("⚠️"));
        for task in REPLAY_TASKS {
            assert!(
                quiet.contains(&format!("| `{}` |", task.name)),
                "{}",
                task.name
            );
        }
        assert!(quiet.contains("| 检查 | 结论类 | 现行执行 | 说明 |"));
        assert!(quiet.contains("| 需要额外证明 |"));
        assert!(quiet.contains("| 必须现场执行 |"));
        assert!(quiet.contains("本 job 里排在回放之后的步骤，不观测"));

        let selected: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        observation
            .jobs
            .iter_mut()
            .find(|job| job.name == URBAN)
            .expect("观测里有 Urban harness tests")
            .steps[0]
            .conclusion = Some("failure".to_owned());
        let flagged = render(&plan(false, selected), &members(), &observation);
        assert!(flagged.contains("⚠️ 漏选：test-urban-adapter。"));
        assert!(flagged.contains(&format!("候选跳过 {}（其中漏选 1）", TASKS.len() - 1)));
        assert!(flagged.contains(
            "| `test-default` | 执行成功 | 不选 | 不复用：没有回执来源 | 候选跳过：现行执行了 |"
        ));

        // 现行执行确认不了：只列候选选测，写明原因，不丢任务。
        let blind = render_without_observation(
            &plan(false, selected),
            &members(),
            "GitHub API 读取失败：没有权限",
        );
        assert!(blind.contains("⚠️ 现行执行无法确认"));
        assert!(blind.contains("GitHub API 读取失败：没有权限"));
        assert_eq!(blind.matches("比不了").count(), TASKS.len());
        assert!(blind.contains("| `clippy-default` | 收窄到 1 个包：laneflow-runtime |"));
    }
}
