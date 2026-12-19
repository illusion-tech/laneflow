//! 合并组的逐任务影子回放（#1803 第一批）。不改变现行执行，也不切换合并组的
//! 执行方式。
//!
//! 影子计划算出候选计划之后，回放读本次运行各重活 job 与步骤的结论，逐任务
//! 并排给出四列：现行执行、候选选测、候选复用、差异原因。回放只用合并组自己的
//! 输入——基线取事件载荷的 `merge_group.base_sha`，现行执行取本次运行的 job
//! 结论——拿不到 PR 事件的计划输出。
//!
//! 现行执行由承载 job 与步骤的结论合成。步骤的 `skipped` 有两种来历，接口里
//! 长得一样：步骤自己的条件不成立（路径门没选），或 job 里别的步骤先失败、
//! 超时、取消，后面的步骤被带过。所以合成时带着 job 的结论，分清三种没跑完的
//! 情形：
//!
//! - 路径门跳过：job 成功结束而任务的步骤都被跳过，或整个 job 没被路径门选中；
//! - 没执行到：job 里有步骤先失败、超时或取消；
//! - 部分执行：任务的步骤组里有的成功、有的被跳过。
//!
//! 后两种与确认不了的一样比不了；同一失败 job 里已经执行且有结论的任务照常
//! 单列。候选跳过的任务里，现行执行的那一步若是失败或取消，记为漏选。候选
//! 收窄而现行全量执行失败、超时或取消时，步骤级的结论分不出失败在保留的还是
//! 省掉的包里，单列为覆盖未证实。漏选、覆盖未证实与比不了是切换裁决要的数据；
//! 有后两种的运行不计入零漏选的有效样本。
//!
//! 计划任务表给一个任务列的包是触发范围：任务要不要跑由这些包决定。跑起来
//! 之后做多大范围是执行范围，要看承载它的命令收不收包参数；收不了的，选中就
//! 是全量执行，候选省不下这部分。
//!
//! 第一批没有产出回执的来源，候选复用一列对每个任务都是不复用；放行与拒绝的
//! 规则先在这里定下并有用例，来源由后续批次接入。

use std::collections::BTreeSet;
use std::process::Command;

use serde::Deserialize;

use super::{Plan, TASKS, TaskDef, TaskPackages};

/// 回放只认的事件：队列按自己的 base 与 head 重算，不读 PR 事件的计划输出。
const EVENT: &str = "merge_group";

/// 路径检测 job。整个 job 被跳过算不算路径门的决定，以它有没有成功为准。
const CHANGES: &str = "Detect path changes";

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

/// 候选计划的执行范围能不能按包裁剪。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// 命令按选中的包执行。
    ByPackage,
    /// 命令扫描整个 workspace，选中的包只是触发条件。
    WholeWorkspace,
}

/// 回放覆盖的任务：计划任务表里的每一个，连同 ci.yml 里承载它的 job 与步骤，
/// 以及候选计划的执行范围能不能按包裁剪。
struct ReplayTask {
    name: &'static str,
    job: &'static str,
    steps: &'static [&'static str],
    scope: Scope,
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
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "clippy-execution-evidence",
        job: FEATURES,
        steps: &["Check execution evidence lints"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-default",
        job: DEFAULTS,
        steps: &["Run workspace tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-execution-evidence",
        job: FEATURES,
        steps: &["Run execution evidence tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "clippy-motion-trace",
        job: FEATURES,
        steps: &["Check motion trace lints"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-motion-trace",
        job: FEATURES,
        steps: &["Run motion trace tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-doctest",
        job: DEFAULTS,
        steps: &["Run workspace doctests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "compile-bevy-examples",
        job: DEFAULTS,
        steps: &["Check Bevy native example lints"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-urban-evidence",
        job: EVIDENCE,
        steps: &["Run evidence and generator tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-corridor-smoke",
        job: EVIDENCE,
        steps: &["Run corridor fixture smoke tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "placement-fixtures",
        job: PLACEMENT,
        steps: &[
            "Check placement fixture lints",
            "Run placement fixture tests",
        ],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-urban-adapter",
        job: URBAN,
        steps: &["Run urban Adapter harness tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "wire-audit",
        job: WIRE,
        steps: &["Check wire toolchain audit", "Check runtime architecture"],
        scope: Scope::WholeWorkspace,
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
        CHANGES,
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
    status: Option<String>,
    conclusion: Option<String>,
    steps: Vec<StepDoc>,
}

#[derive(Deserialize)]
struct StepDoc {
    name: String,
    conclusion: Option<String>,
}

/// 一次运行里各 job 的状态、结论与步骤结论。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Observed {
    jobs: Vec<ObservedJob>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedJob {
    name: String,
    /// job 的状态；没结束的不是 `completed`。
    status: Option<String>,
    /// job 的结论。
    conclusion: Option<String>,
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
                status: job.status,
                conclusion: job.conclusion,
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

/// 按名字取唯一的一个 job；找不到或出现多个都确认不了。
fn find_job<'a>(observed: &'a Observed, name: &str) -> Result<&'a ObservedJob, String> {
    let mut found = observed.jobs.iter().filter(|found| found.name == name);
    match (found.next(), found.next()) {
        (Some(found), None) => Ok(found),
        (None, _) => Err(format!("本次运行没有「{name}」job")),
        (Some(_), Some(_)) => Err(format!("「{name}」job 出现多个，结果有歧义")),
    }
}

/// 一个步骤的结论；确认不了时返回原因。同名的步骤出现多个算有歧义。
fn step_conclusion<'a>(
    observed: &'a Observed,
    job: &str,
    step: &str,
) -> Result<Option<&'a str>, String> {
    let found = find_job(observed, job)?;
    let mut steps = found.steps.iter().filter(|found| found.name == step);
    match (steps.next(), steps.next()) {
        (Some(found), None) => Ok(found.conclusion.as_deref()),
        (None, _) => Err(format!("「{job}」里没有步骤「{step}」")),
        (Some(_), Some(_)) => Err(format!("步骤「{step}」出现多个，结果有歧义")),
    }
}

/// job 里让后面的步骤被带过的结局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Failed,
    TimedOut,
    Cancelled,
}

impl Outcome {
    fn of(conclusion: &str) -> Option<Self> {
        match conclusion {
            "failure" => Some(Self::Failed),
            "timed_out" => Some(Self::TimedOut),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Failed => "失败",
            Self::TimedOut => "超时",
            Self::Cancelled => "取消",
        }
    }
}

/// 承载 job 的状态。任务步骤的 `skipped` 分不清是条件不成立还是被前面的失败
/// 带过，靠它来分。
#[derive(Debug, Clone, PartialEq, Eq)]
enum JobState {
    /// 成功结束：没有步骤失败，被跳过的步骤只能是条件不成立。
    Success,
    /// 没有跑：job 自己的条件不成立。
    Skipped,
    /// 里有步骤失败、超时或取消，后面的步骤被带过；记下最先出事的那一步。
    Broke { outcome: Outcome, step: String },
    /// 没结束，或结论认不出；记下原因。
    Unclear(String),
}

fn job_state(observed: &Observed, name: &str) -> Result<JobState, String> {
    let found = find_job(observed, name)?;
    if found.status.as_deref() != Some("completed") {
        let status = found.status.as_deref().unwrap_or("空");
        return Ok(JobState::Unclear(format!(
            "job 的状态是 {status}，没有结束"
        )));
    }
    let conclusion = found.conclusion.as_deref();
    let Some(outcome) = conclusion.and_then(Outcome::of) else {
        return Ok(match conclusion {
            Some("success") => JobState::Success,
            Some("skipped") => JobState::Skipped,
            Some(other) => JobState::Unclear(format!("job 的结论无法识别：{other}")),
            None => JobState::Unclear("job 没有结论".to_owned()),
        });
    };
    // 接口按执行顺序列出步骤，最先出事的就是让后面被带过的那一步。
    let (step, outcome) = found
        .steps
        .iter()
        .find_map(|step| {
            let outcome = step.conclusion.as_deref().and_then(Outcome::of)?;
            Some((step.name.clone(), outcome))
        })
        .unwrap_or_else(|| ("步骤结论里找不到出事的那一步".to_owned(), outcome));
    Ok(JobState::Broke { outcome, step })
}

/// 路径检测 job 成功结束。这时重活 job 自己的条件不成立，只能是路径门的决定
/// （条件里只读路径检测的输出，见用例）。
fn path_detection_succeeded(observed: &Observed) -> bool {
    matches!(job_state(observed, CHANGES), Ok(JobState::Success))
}

// ---------------------------------------------------------------------------
// 逐任务结论
// ---------------------------------------------------------------------------

/// 现行执行：由承载 job 与步骤的结论合成。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Current {
    /// 步骤都成功：任务完整执行了。
    Executed,
    /// 有步骤失败或超时；记下是哪几步。
    Failed(Vec<String>),
    /// 有步骤被取消；记下是哪几步。
    Cancelled(Vec<String>),
    /// 路径门没选它。`whole_job` 为真表示整个 job 没被选中。
    GateSkipped { whole_job: bool },
    /// 没执行到：job 里别的步骤先失败、超时或取消，任务的步骤被带过。
    NotRun(String),
    /// 部分执行：步骤组里有的成功、有的被跳过，范围与候选对不上。
    Partial {
        ran: Vec<String>,
        skipped: Vec<String>,
    },
    /// 确认不了；记下原因。
    Unknown(String),
}

impl Current {
    /// 现行执行把这个任务完整跑了一遍：跑过才谈得上漏选。
    fn ran(&self) -> bool {
        matches!(self, Self::Executed | Self::Failed(_) | Self::Cancelled(_))
    }

    /// 跑过且没有成功：失败、超时或取消。
    fn broke(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Cancelled(_))
    }

    /// 没执行到、部分执行或确认不了：与候选比不了。
    fn incomparable(&self) -> bool {
        self.incomparable_kind().is_some()
    }

    /// 比不了的三类里是哪一类。
    fn incomparable_kind(&self) -> Option<&'static str> {
        match self {
            Self::NotRun(_) => Some("没执行到"),
            Self::Partial { .. } => Some("部分执行"),
            Self::Unknown(_) => Some("无法确认"),
            _ => None,
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Executed => "执行成功".to_owned(),
            Self::Failed(steps) => format!("失败：{}", steps.join("、")),
            Self::Cancelled(steps) => format!("取消：{}", steps.join("、")),
            Self::GateSkipped { whole_job: false } => "跳过：步骤条件不成立".to_owned(),
            Self::GateSkipped { whole_job: true } => "跳过：整个 job 的条件不成立".to_owned(),
            Self::NotRun(reason) => format!("没执行到：{reason}"),
            Self::Partial { ran, skipped } => {
                format!(
                    "部分执行：跑了 {}，跳过 {}",
                    ran.join("、"),
                    skipped.join("、")
                )
            }
            Self::Unknown(reason) => format!("无法确认：{reason}"),
        }
    }

    /// 比不了的原因，给差异原因一列用。
    fn incomparable_text(&self) -> String {
        match self {
            Self::NotRun(reason) => format!("比不了：没执行到（{reason}）"),
            Self::Partial { ran, skipped } => format!(
                "比不了：部分执行（跑了 {}，跳过 {}）",
                ran.join("、"),
                skipped.join("、")
            ),
            Self::Unknown(reason) => format!("比不了：现行执行无法确认（{reason}）"),
            _ => "比不了".to_owned(),
        }
    }
}

fn task_current(observed: &Observed, task: &ReplayTask) -> Current {
    let state = job_state(observed, task.job);
    // 整个 job 没被选中时没有步骤可读，只看 job 的结论与路径检测。
    if let Ok(JobState::Skipped) = state {
        let listed = find_job(observed, task.job).map(|found| found.steps.len());
        return match (listed, path_detection_succeeded(observed)) {
            (Ok(0), true) => Current::GateSkipped { whole_job: true },
            (Ok(0), false) => Current::Unknown(
                "job 被跳过，而路径检测没有成功，确认不了是不是路径门的决定".to_owned(),
            ),
            _ => Current::Unknown("job 被跳过，却列出了步骤，确认不了".to_owned()),
        };
    }
    let steps = task
        .steps
        .iter()
        .map(|step| step_conclusion(observed, task.job, step).map(|found| (*step, found)))
        .collect::<Result<Vec<_>, _>>();
    match (state, steps) {
        (Ok(state), Ok(steps)) => summarize(&state, &steps),
        (Err(reason), _) | (_, Err(reason)) => Current::Unknown(reason),
    }
}

/// 把一组步骤的结论连同承载 job 的状态合成现行执行的结论。
fn summarize(job: &JobState, steps: &[(&str, Option<&str>)]) -> Current {
    if steps.is_empty() {
        return Current::Unknown("任务没有步骤".to_owned());
    }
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
    if skipped.len() == steps.len() {
        // 步骤全被跳过：job 成功结束就是条件不成立；job 里有步骤出事就是被
        // 带过；job 自己没跑或没结束，要看 job 的结论。
        return match job {
            JobState::Success => Current::GateSkipped { whole_job: false },
            JobState::Broke { outcome, step } => {
                Current::NotRun(format!("job 在「{step}」{}", outcome.label()))
            }
            JobState::Skipped => Current::Unknown("job 被跳过，却列出了步骤，确认不了".to_owned()),
            JobState::Unclear(reason) => Current::Unknown(reason.clone()),
        };
    }
    if skipped.is_empty() {
        return Current::Executed;
    }
    let ran = steps
        .iter()
        .filter(|(_, found)| *found == Some("success"))
        .map(|(name, _)| (*name).to_owned())
        .collect();
    Current::Partial { ran, skipped }
}

/// 候选选测：计划选中这个任务后，实际会执行的范围。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Candidate {
    /// 全量：计划回退全量，或选中的就是任务的完整范围。
    Full,
    /// 任务扫描整个 workspace：选中的包只是触发条件，执行仍是全量。
    WholeWorkspace(Vec<String>),
    /// 命令按包裁剪，只做选中的包。
    Narrowed(Vec<String>),
    /// 计划不选这个任务。
    NotSelected,
}

impl Candidate {
    fn selected(&self) -> bool {
        !matches!(self, Self::NotSelected)
    }

    fn text(&self) -> String {
        match self {
            Self::Full => "全量".to_owned(),
            Self::WholeWorkspace(packages) => format!(
                "全量（{} 触发；任务扫描整个 workspace，不能按包裁剪）",
                packages.join(", ")
            ),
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

/// 计划给这个任务的触发范围（选中的包），换成候选实际会执行的范围。
fn candidate(
    plan: &Plan,
    task: &ReplayTask,
    definition: &TaskDef,
    members: &BTreeSet<String>,
) -> Candidate {
    let selected = plan
        .tasks
        .iter()
        .find(|found| found.name == definition.name)
        .map(|found| found.packages.as_slice())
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
    } else if task.scope == Scope::WholeWorkspace {
        // 触发的包只是让任务跑起来，执行范围省不下来。
        Candidate::WholeWorkspace(selected.to_vec())
    } else {
        Candidate::Narrowed(selected.to_vec())
    }
}

/// 候选收窄而现行全量执行没有成功时，失败落在哪一边。
#[allow(
    dead_code,
    reason = "第一批只读到步骤级的结论，分不出失败来自哪个包；保留范围内外两个分支只在规则用例里构造"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attribution {
    /// 失败在候选保留的包里：收窄的候选同样会失败。
    Inside,
    /// 失败在候选省掉的包里：收窄的候选会通过，把这次失败盖住了。
    Outside,
    /// 分不出在哪一边。
    Unknown,
}

/// 失败用例的归属。第一批只读到步骤级的结论，一律分不出；接入失败用例
/// 清单的来源后再按包归属。
fn attribution() -> Attribution {
    Attribution::Unknown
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
    /// 两边范围相同：都全量，或都不跑。
    Same,
    /// 现行全量，候选只选了一部分，现行执行成功或失败落在保留的范围内。
    Narrowed,
    /// 现行全量执行失败、超时或取消，候选只选了一部分，分不出失败在哪一边。
    CoverageUnproven,
    /// 候选省掉的范围里有现行执行的失败。
    NarrowedMissed,
    /// 现行执行了，候选不选。现行这一步若失败，就是漏选。
    CandidateSkipped,
    /// 现行被路径门跳过，候选要选：路径门比候选模型松。
    CurrentSkipped,
    /// 现行执行没执行到、部分执行或确认不了，比不了。
    Incomparable,
}

fn difference(current: &Current, candidate: &Candidate, attribution: Attribution) -> Difference {
    match (current, candidate) {
        (current, _) if current.incomparable() => Difference::Incomparable,
        // 路径门跳过：候选要选就是现行漏跑，不选就是两边都不跑。
        (current, candidate) if !current.ran() && candidate.selected() => {
            Difference::CurrentSkipped
        }
        (current, _) if !current.ran() => Difference::Same,
        (_, Candidate::NotSelected) => Difference::CandidateSkipped,
        (_, Candidate::Full | Candidate::WholeWorkspace(_)) => Difference::Same,
        (current, Candidate::Narrowed(_)) if !current.broke() => Difference::Narrowed,
        (_, Candidate::Narrowed(_)) => match attribution {
            Attribution::Inside => Difference::Narrowed,
            Attribution::Outside => Difference::NarrowedMissed,
            Attribution::Unknown => Difference::CoverageUnproven,
        },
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
    /// 候选省掉了现行执行里没有成功的部分：整项没选，或选了一部分而失败落在
    /// 被省掉的包里。
    fn missed(&self) -> bool {
        self.difference == Difference::NarrowedMissed
            || (self.difference == Difference::CandidateSkipped && self.current.broke())
    }

    /// 证据完整，能计入样本：没有覆盖未证实，也比得了。漏不漏选都有定论。
    fn evidenced(&self) -> bool {
        !matches!(
            self.difference,
            Difference::CoverageUnproven | Difference::Incomparable
        )
    }

    fn difference_text(&self) -> String {
        match self.difference {
            Difference::Same if self.candidate.selected() => match self.candidate {
                Candidate::WholeWorkspace(_) => {
                    "一致：全量（任务扫描整个 workspace，候选不能按包裁剪）"
                }
                _ => "一致：全量",
            }
            .to_owned(),
            Difference::Same => "一致：都不跑".to_owned(),
            Difference::Narrowed if self.current.broke() => {
                "收窄：失败在候选保留的范围内".to_owned()
            }
            Difference::Narrowed => "收窄：现行全量，候选只选一部分".to_owned(),
            Difference::CoverageUnproven => {
                "覆盖未证实：现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里"
                    .to_owned()
            }
            Difference::NarrowedMissed => "候选省掉的范围里有现行执行的失败：漏选".to_owned(),
            Difference::CandidateSkipped if self.missed() => {
                "候选跳过，而现行执行没有成功：漏选".to_owned()
            }
            Difference::CandidateSkipped => "候选跳过：现行执行了".to_owned(),
            Difference::CurrentSkipped => "现行漏跑：路径门没跑，候选要选".to_owned(),
            Difference::Incomparable => self.current.incomparable_text(),
        }
    }
}

/// 回放的任务行。`attribution` 是收窄而现行执行没有成功时失败用例的归属。
fn replay(
    plan: &Plan,
    members: &BTreeSet<String>,
    observed: &Observed,
    attribution: Attribution,
) -> Vec<Row> {
    REPLAY_TASKS
        .iter()
        .filter_map(|task| {
            let definition = TASKS
                .iter()
                .find(|definition| definition.name == task.name)?;
            let current = task_current(observed, task);
            let candidate = candidate(plan, task, definition, members);
            Some(Row {
                name: task.name,
                difference: difference(&current, &candidate, attribution),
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
    render_rows(&replay(plan, members, observed, attribution()), observed)
}

/// 任务行的 summary。第二张表（计划任务之外的检查）要读 `observed`。
fn render_rows(rows: &[Row], observed: &Observed) -> String {
    let count = |difference| {
        rows.iter()
            .filter(|row| row.difference == difference)
            .count()
    };
    let names = |keep: &dyn Fn(&Row) -> bool| {
        rows.iter()
            .filter(|row| keep(row))
            .map(|row| row.name)
            .collect::<Vec<_>>()
    };
    let missed = names(&|row| row.missed());
    let unproven = names(&|row| row.difference == Difference::CoverageUnproven);
    let incomparable = count(Difference::Incomparable);
    // 比不了的按原因拆开：没执行到、部分执行、无法确认。
    let kinds = ["没执行到", "部分执行", "无法确认"].map(|kind| {
        (
            kind,
            names(&|row| row.current.incomparable_kind() == Some(kind)).len(),
        )
    });
    let breakdown = if incomparable > 0 {
        format!(
            "（{}）",
            kinds
                .iter()
                .map(|(kind, count)| format!("{kind} {count}"))
                .collect::<Vec<_>>()
                .join("、")
        )
    } else {
        String::new()
    };
    let mut out = format!(
        "{TITLE}\n\n现行执行取本次运行各 job 与步骤的结论。逐任务 {} 项：一致 {}、收窄 {}、覆盖未证实 {}、候选跳过 {}（其中漏选 {}）、现行漏跑 {}、比不了 {}{breakdown}。\n\n",
        rows.len(),
        count(Difference::Same),
        count(Difference::Narrowed),
        count(Difference::CoverageUnproven),
        count(Difference::CandidateSkipped),
        missed.len(),
        count(Difference::CurrentSkipped),
        incomparable,
    );
    if !missed.is_empty() {
        out.push_str(&format!("⚠️ 漏选：{}。\n\n", missed.join("、")));
    }
    if !unproven.is_empty() {
        out.push_str(&format!(
            "覆盖未证实（候选收窄，现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里）：{}。\n\n",
            unproven.join("、")
        ));
    }
    if rows.iter().any(|row| !row.evidenced()) {
        out.push_str("有覆盖未证实或比不了的任务，这次运行不计入零漏选的有效样本。\n\n");
    }
    out.push_str("| 任务 | 现行执行 | 候选选测 | 候选复用 | 差异原因 |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for row in rows {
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
            other_check_current(observed, job, step).text()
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

/// 计划任务之外的一项检查在现行执行里的结论。
fn other_check_current(observed: &Observed, job: &str, step: &str) -> Current {
    match (
        job_state(observed, job),
        step_conclusion(observed, job, step),
    ) {
        (Ok(state), Ok(Some(found))) => summarize(&state, &[(step, Some(found))]),
        (_, Ok(None)) => Current::Unknown(format!("步骤「{step}」没有结论")),
        (Err(reason), _) | (_, Err(reason)) => Current::Unknown(reason),
    }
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
            candidate(plan, task, definition, members).text(),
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

    /// job 自己的 `if:`（不是步骤的）：从 `    if:` 行起到下一个 job 级键为止。
    fn job_condition(block: &str) -> String {
        let lines: Vec<&str> = block.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("    if:"))
            .unwrap_or_else(|| panic!("job 没有自己的条件：\n{block}"));
        let end = lines[start + 1..]
            .iter()
            .position(|line| line.starts_with("    ") && !line.starts_with("     "))
            .map_or(lines.len(), |offset| start + 1 + offset);
        lines[start..end].join("\n")
    }

    /// job 级条件里路径检测与 PR 计划之外还读了什么。只剩逻辑运算符与括号
    /// 就是没读别的，返回空串。
    fn beyond_path_detection(condition: &str) -> String {
        let mut rest = condition
            .replace("if:", " ")
            .replace(">-", " ")
            .replace("!cancelled()", " ")
            .replace("needs.changes.result == 'success'", " ")
            .replace("needs.pr-plan.result == 'success'", " ")
            .replace("github.event_name != 'pull_request'", " ");
        // `needs.<job>.outputs.<名字> == 'true'`：输出名随条件变，逐个摘掉。
        for source in ["needs.changes.outputs.", "needs.pr-plan.outputs."] {
            while let Some(at) = rest.find(source) {
                let after = &rest[at + source.len()..];
                let name = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    .count();
                rest = format!("{}{}", &rest[..at], &rest[at + source.len() + name..]);
            }
        }
        rest.replace("== 'true'", " ")
            .replace("${{", " ")
            .replace("}}", " ")
            .chars()
            .filter(|c| !matches!(c, '&' | '|' | '(' | ')' | ' ' | '\t' | '\n' | '\r'))
            .collect()
    }

    /// job 里某个步骤的 `run:` 命令，含折行的续行。
    fn step_run(block: &str, step: &str) -> String {
        let lines: Vec<&str> = block.lines().collect();
        let at = lines
            .iter()
            .position(|line| line.trim() == format!("- name: {step}"))
            .unwrap_or_else(|| panic!("job 里没有步骤 {step}"));
        let start = at
            + 1
            + lines[at + 1..]
                .iter()
                .position(|line| line.trim_start().starts_with("run:"))
                .unwrap_or_else(|| panic!("步骤 {step} 没有 run"));
        let indent = lines[start].len() - lines[start].trim_start().len();
        let end = lines[start + 1..]
            .iter()
            .position(|line| {
                let line_indent = line.len() - line.trim_start().len();
                line_indent <= indent
            })
            .map_or(lines.len(), |offset| start + 1 + offset);
        lines[start..end].join("\n")
    }

    /// 执行范围的登记与证据对不对得上：对得上返回空，否则返回哪里对不上。
    /// 证据两处：计划任务表的说明有没有写「扫描整个 workspace」，承载步骤的
    /// 命令收不收包参数。
    fn scope_error(scope: Scope, note: &str, commands: &[&str]) -> Option<String> {
        let declared_whole = note.contains("整个 workspace");
        let takes_packages = commands
            .iter()
            .any(|command| command.contains("WORKSPACE_PACKAGES"));
        match (scope, declared_whole, takes_packages) {
            (Scope::WholeWorkspace, true, false) | (Scope::ByPackage, false, _) => None,
            (Scope::WholeWorkspace, true, true) => {
                Some("登记为扫描整个 workspace，步骤命令却收包参数".to_owned())
            }
            (Scope::WholeWorkspace, false, _) => {
                Some("登记为扫描整个 workspace，计划任务表的说明里没有这一句".to_owned())
            }
            (Scope::ByPackage, true, _) => {
                Some("计划任务表的说明写着扫描整个 workspace，却登记为按包裁剪".to_owned())
            }
        }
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

    /// 回放任务表里的 job，都成功结束，步骤都成功。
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
                    status: Some("completed".to_owned()),
                    conclusion: Some("success".to_owned()),
                    steps,
                })
                .collect(),
        }
    }

    /// 改一步的结论，并按步骤重算所在 job 的结论：有失败或超时是 failure，
    /// 有取消是 cancelled，其余成功。
    fn set_step(observation: &mut Observed, job_name: &str, step: &str, conclusion: &str) {
        let job = observation
            .jobs
            .iter_mut()
            .find(|found| found.name == job_name)
            .unwrap_or_else(|| panic!("观测里没有「{job_name}」"));
        let found = job
            .steps
            .iter_mut()
            .find(|found| found.name == step)
            .unwrap_or_else(|| panic!("「{job_name}」里没有步骤「{step}」"));
        found.conclusion = Some(conclusion.to_owned());
        let broke = job
            .steps
            .iter()
            .any(|step| matches!(step.conclusion.as_deref(), Some("failure" | "timed_out")));
        let cancelled = job
            .steps
            .iter()
            .any(|step| step.conclusion.as_deref() == Some("cancelled"));
        job.conclusion = Some(
            match (broke, cancelled) {
                (true, _) => "failure",
                (false, true) => "cancelled",
                (false, false) => "success",
            }
            .to_owned(),
        );
    }

    fn run() -> RunIdentity {
        RunIdentity {
            repository: "octo/repo".to_owned(),
            run_id: 7,
            attempt: 2,
        }
    }

    /// 一步的名字与结论。
    type StepSpec<'a> = (&'a str, &'a str);
    /// 一个 job 的名字、结论与它的步骤。
    type JobSpec<'a> = (&'a str, &'a str, &'a [StepSpec<'a>]);

    /// 一份 job 清单的 JSON：每个 job 给名字、结论与步骤（名字、结论）。都算作
    /// 本次运行的这一次尝试、已结束。
    fn jobs_json(jobs: &[JobSpec<'_>]) -> String {
        let job = |&(name, conclusion, steps): &JobSpec<'_>| {
            let steps = steps
                .iter()
                .map(|(name, conclusion)| {
                    format!(
                        r#"{{"name":"{name}","status":"completed","conclusion":"{conclusion}"}}"#
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!(
                r#"{{"name":"{name}","run_id":7,"run_attempt":2,"status":"completed","conclusion":"{conclusion}","steps":[{steps}]}}"#
            )
        };
        format!(
            r#"{{"total_count":{},"jobs":[{}]}}"#,
            jobs.len(),
            jobs.iter().map(job).collect::<Vec<_>>().join(",")
        )
    }

    fn observed(jobs: &[JobSpec<'_>]) -> Observed {
        parse_observed(&jobs_json(jobs), &run()).expect("合法的 job 清单")
    }

    /// 专项 job（证据、placement、urban）的形状。`setup` 是准备步骤的结论
    /// （Rust 路径下成功，非 Rust 下被跳过），`steps` 是它自己的重活步骤，
    /// `marker` 是「Skip … for non-Rust paths」那一步的名字与结论，`verify` 是
    /// 只在 PR 上执行的核对步骤的名字。
    fn specialist(
        setup: &'static str,
        steps: &'static [(&'static str, &'static str)],
        marker: (&'static str, &'static str),
        verify: &'static str,
    ) -> Vec<(&'static str, &'static str)> {
        let mut all: Vec<(&'static str, &'static str)> = vec![
            ("Set up job", "success"),
            ("Fail closed when path detection did not succeed", "skipped"),
            ("Checkout", setup),
            ("Set up Rust toolchain", setup),
            ("Cache Rust dependencies", setup),
            ("Configure sccache", setup),
        ];
        all.extend(steps.iter().copied());
        all.extend([marker, (verify, "skipped"), ("Complete job", "success")]);
        all
    }

    /// 合并组运行 50156113283 的形状：路径门判非 Rust。重活步骤都被跳过，
    /// 「Skip … for non-Rust paths」成功，特性检查整个 job 没被选中。步骤名取
    /// 现行 ci.yml 的。
    fn non_rust_run() -> Observed {
        const SKIPPED: &[(&str, &str)] = &[
            ("Checkout", "skipped"),
            ("Set up Rust toolchain", "skipped"),
            ("Cache Rust dependencies", "skipped"),
            ("Configure sccache", "skipped"),
        ];
        let defaults: Vec<(&str, &str)> = [("Set up job", "success")]
            .into_iter()
            .chain(SKIPPED.iter().copied())
            .chain([
                ("Check formatting", "skipped"),
                ("Check clippy lints", "skipped"),
                ("Run workspace tests", "skipped"),
                ("Run workspace doctests", "skipped"),
                ("Check Bevy native example lints", "skipped"),
                ("Check clippy lints with all features", "skipped"),
                ("Show sccache statistics", "skipped"),
                ("Skip heavy Rust checks for non-Rust paths", "success"),
                ("Complete job", "success"),
            ])
            .collect();
        let evidence = specialist(
            "skipped",
            &[
                ("Run evidence and generator tests", "skipped"),
                ("Run corridor fixture smoke tests", "skipped"),
                ("Show sccache statistics", "skipped"),
            ],
            ("Skip evidence fixture tests for non-Rust paths", "success"),
            "Verify planned evidence steps",
        );
        let placement = specialist(
            "skipped",
            &[
                ("Check placement fixture lints", "skipped"),
                ("Run placement fixture tests", "skipped"),
                ("Show sccache statistics", "skipped"),
            ],
            ("Skip placement fixture tests for non-Rust paths", "success"),
            "Verify planned placement steps",
        );
        let urban = specialist(
            "skipped",
            &[
                ("Run urban Adapter harness tests", "skipped"),
                ("Show sccache statistics", "skipped"),
            ],
            ("Skip urban harness tests for non-Rust paths", "success"),
            "Verify planned urban steps",
        );
        observed(&[
            (
                CHANGES,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Checkout", "success"),
                    ("Detect Rust and Bevy path changes", "success"),
                    ("Complete job", "success"),
                ],
            ),
            (DEFAULTS, "success", &defaults),
            (FEATURES, "skipped", &[]),
            (EVIDENCE, "success", &evidence),
            (PLACEMENT, "success", &placement),
            (URBAN, "success", &urban),
            (
                WIRE,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Fail closed when path detection did not succeed", "skipped"),
                    ("Checkout", "success"),
                    ("Set up Rust toolchain", "skipped"),
                    ("Cache Rust dependencies", "skipped"),
                    ("Check wire toolchain audit", "skipped"),
                    ("Check runtime architecture", "skipped"),
                    ("Skip wire toolchain audit for non-Rust paths", "success"),
                    ("Post Checkout", "success"),
                    ("Complete job", "success"),
                ],
            ),
        ])
    }

    /// 合并组运行 45953789580 的形状：默认检查的 Clippy、特性检查的执行证据
    /// lint、placement 的 lint 与 Wire 审计失败，排在它们后面的步骤都被带过；
    /// 证据与 urban 两个 job 成功。步骤名取现行 ci.yml 的。
    fn clippy_failure_run() -> Observed {
        const READY: &[(&str, &str)] = &[
            ("Set up job", "success"),
            ("Checkout", "success"),
            ("Set up Rust toolchain", "success"),
            ("Cache Rust dependencies", "success"),
            ("Configure sccache", "success"),
        ];
        let defaults: Vec<(&str, &str)> = READY
            .iter()
            .copied()
            .chain([
                ("Check formatting", "success"),
                ("Check clippy lints", "failure"),
                ("Run workspace tests", "skipped"),
                ("Run workspace doctests", "skipped"),
                ("Check Bevy native example lints", "skipped"),
                ("Check clippy lints with all features", "skipped"),
                ("Show sccache statistics", "success"),
                ("Skip heavy Rust checks for non-Rust paths", "skipped"),
                ("Complete job", "success"),
            ])
            .collect();
        let features: Vec<(&str, &str)> = READY
            .iter()
            .copied()
            .chain([
                ("Check execution evidence lints", "failure"),
                ("Check motion trace lints", "skipped"),
                ("Run execution evidence tests", "skipped"),
                ("Run motion trace tests", "skipped"),
                ("Verify motion trace steps", "skipped"),
                ("Show sccache statistics", "success"),
                ("Complete job", "success"),
            ])
            .collect();
        let evidence = specialist(
            "success",
            &[
                ("Run evidence and generator tests", "success"),
                ("Run corridor fixture smoke tests", "success"),
                ("Show sccache statistics", "success"),
            ],
            ("Skip evidence fixture tests for non-Rust paths", "skipped"),
            "Verify planned evidence steps",
        );
        let placement = specialist(
            "success",
            &[
                ("Check placement fixture lints", "failure"),
                ("Run placement fixture tests", "skipped"),
                ("Show sccache statistics", "success"),
            ],
            ("Skip placement fixture tests for non-Rust paths", "skipped"),
            "Verify planned placement steps",
        );
        let urban = specialist(
            "success",
            &[
                ("Run urban Adapter harness tests", "success"),
                ("Show sccache statistics", "success"),
            ],
            ("Skip urban harness tests for non-Rust paths", "skipped"),
            "Verify planned urban steps",
        );
        observed(&[
            (
                CHANGES,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Checkout", "success"),
                    ("Detect Rust and Bevy path changes", "success"),
                    ("Complete job", "success"),
                ],
            ),
            (DEFAULTS, "failure", &defaults),
            (FEATURES, "failure", &features),
            (EVIDENCE, "success", &evidence),
            (PLACEMENT, "failure", &placement),
            (URBAN, "success", &urban),
            (
                WIRE,
                "failure",
                &[
                    ("Set up job", "success"),
                    ("Fail closed when path detection did not succeed", "skipped"),
                    ("Checkout", "success"),
                    ("Set up Rust toolchain", "success"),
                    ("Cache Rust dependencies", "success"),
                    ("Check wire toolchain audit", "failure"),
                    ("Check runtime architecture", "skipped"),
                    ("Skip wire toolchain audit for non-Rust paths", "skipped"),
                    ("Post Checkout", "success"),
                    ("Complete job", "success"),
                ],
            ),
        ])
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
    fn heavy_jobs_own_conditions_read_only_path_detection_and_the_pr_plan() {
        // 整个重活 job 被跳过算路径门的决定，前提是 job 自己的条件在合并组上
        // 只读路径检测（PR 计划只在 PR 上有结果）。
        let ci = read(CI_WORKFLOW);
        for job in [DEFAULTS, FEATURES, EVIDENCE, PLACEMENT, URBAN, WIRE] {
            let rest = beyond_path_detection(&job_condition(&job_block(&ci, job)));
            assert!(rest.is_empty(), "{job} 的条件还读了别的：{rest}");
        }
        // 拒绝用例：读到路径检测与 PR 计划之外的东西，就剩下来。
        for condition in [
            "!cancelled() && github.actor != 'dependabot[bot]'",
            "needs.changes.result == 'success' && needs.format-derived.result == 'success'",
            "needs.changes.outputs.rust == 'true' || vars.SKIP_HEAVY == 'true'",
        ] {
            assert!(!beyond_path_detection(condition).is_empty(), "{condition}");
        }
        // 同形的通过用例：只读取消状态、路径检测的结果与输出、事件名、PR 计划。
        for condition in [
            "!cancelled()",
            "!cancelled() && needs.changes.result == 'success' && \
             (github.event_name != 'pull_request' || needs.pr-plan.result == 'success') && \
             (needs.changes.outputs.rust == 'true' || needs.pr-plan.outputs.evidence_clippy == 'true' || \
              needs.pr-plan.outputs.evidence_tests == 'true')",
        ] {
            assert!(beyond_path_detection(condition).is_empty(), "{condition}");
        }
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
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        assert_eq!(rows.len(), TASKS.len());
        for row in &rows {
            assert_eq!(row.difference, Difference::Same, "{}", row.name);
            assert_eq!(row.candidate, Candidate::Full, "{}", row.name);
            assert_eq!(row.current, Current::Executed, "{}", row.name);
            assert_eq!(row.reuse, Reuse::No("没有回执来源"), "{}", row.name);
            assert!(!row.missed());
            assert!(row.evidenced(), "{}", row.name);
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
        let rows = replay(
            &plan(false, selected),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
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
    fn a_leaf_package_trigger_leaves_the_whole_workspace_audit_full_while_package_scoped_tasks_narrow()
     {
        // 只动了一个叶包：计划给 Wire 审计与几个按包的任务列的都是这一包。
        let leaf: &[(&str, &[&str])] = &[
            ("wire-audit", &["laneflow-runtime"]),
            ("test-default", &["laneflow-runtime"]),
            ("clippy-default", &["laneflow-runtime"]),
            ("test-doctest", &["laneflow-runtime"]),
        ];
        let rows = replay(
            &plan(false, leaf),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        let wire = row(&rows, "wire-audit");
        assert_eq!(
            wire.candidate,
            Candidate::WholeWorkspace(vec!["laneflow-runtime".to_owned()]),
            "受影响的包只是触发条件，Wire 审计还是扫描整个 workspace"
        );
        assert_eq!(
            wire.candidate.text(),
            "全量（laneflow-runtime 触发；任务扫描整个 workspace，不能按包裁剪）"
        );
        assert_eq!(wire.difference, Difference::Same);
        assert_eq!(
            wire.difference_text(),
            "一致：全量（任务扫描整个 workspace，候选不能按包裁剪）"
        );
        for name in ["test-default", "clippy-default", "test-doctest"] {
            let row = row(&rows, name);
            assert_eq!(
                row.candidate,
                Candidate::Narrowed(vec!["laneflow-runtime".to_owned()]),
                "{name}"
            );
            assert_eq!(row.difference, Difference::Narrowed, "{name}");
        }
        // 计划回退全量，或选中的就是完整范围：与别的任务没有分别。
        let full = replay(
            &plan(true, &[]),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        assert_eq!(row(&full, "wire-audit").candidate, Candidate::Full);
        let everyone: &[(&str, &[&str])] = &[(
            "wire-audit",
            &[
                "laneflow-bevy",
                "laneflow-runtime",
                "laneflow-scenario",
                "laneflow-urban-harness",
            ],
        )];
        let complete = replay(
            &plan(false, everyone),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        assert_eq!(row(&complete, "wire-audit").candidate, Candidate::Full);
        let none = replay(
            &plan(false, &[]),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        assert_eq!(row(&none, "wire-audit").candidate, Candidate::NotSelected);
        // 现行执行确认不了时的表里同样写明。
        let blind =
            render_without_observation(&plan(false, leaf), &members(), "缺少 GITHUB_RUN_ID");
        assert!(blind.contains(
            "| `wire-audit` | 全量（laneflow-runtime 触发；任务扫描整个 workspace，不能按包裁剪） |"
        ));
    }

    #[test]
    fn execution_scopes_match_the_planner_notes_and_the_workflow_commands() {
        let ci = read(CI_WORKFLOW);
        for task in REPLAY_TASKS {
            let definition = TASKS
                .iter()
                .find(|definition| definition.name == task.name)
                .expect("回放任务都在计划任务表里");
            let block = job_block(&ci, task.job);
            let commands: Vec<String> = task
                .steps
                .iter()
                .map(|step| step_run(&block, step))
                .collect();
            let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
            assert_eq!(
                scope_error(task.scope, definition.note, &commands),
                None,
                "{}",
                task.name
            );
        }
        // 只有 Wire 审计登记为扫描整个 workspace；默认测试的命令今天就把选中的
        // 包传进去，按包的任务登记为按包裁剪。
        let whole: Vec<&str> = REPLAY_TASKS
            .iter()
            .filter(|task| task.scope == Scope::WholeWorkspace)
            .map(|task| task.name)
            .collect();
        assert_eq!(whole, ["wire-audit"]);
        let defaults = job_block(&ci, DEFAULTS);
        assert!(step_run(&defaults, "Run workspace tests").contains("\"$WORKSPACE_PACKAGES\""));
        // 拒绝用例：登记与两处证据对不上的三种情形；同形的通过用例在前面。
        let cases = [
            (
                Scope::WholeWorkspace,
                "扫描整个 workspace",
                &["xtask check-wire-audit"][..],
                None,
            ),
            (
                Scope::ByPackage,
                "受影响包",
                &["cargo clippy --workspace"][..],
                None,
            ),
            (
                Scope::ByPackage,
                "受影响包",
                &["cargo test \"$WORKSPACE_PACKAGES\""][..],
                None,
            ),
            (
                Scope::WholeWorkspace,
                "受影响包",
                &["xtask check-wire-audit"][..],
                Some("说明里没有这一句"),
            ),
            (
                Scope::ByPackage,
                "扫描整个 workspace",
                &["cargo clippy -p x"][..],
                Some("却登记为按包裁剪"),
            ),
            (
                Scope::WholeWorkspace,
                "扫描整个 workspace",
                &["cargo test \"$WORKSPACE_PACKAGES\""][..],
                Some("步骤命令却收包参数"),
            ),
        ];
        for (scope, note, commands, expected) in cases {
            let error = scope_error(scope, note, commands);
            match expected {
                None => assert_eq!(error, None, "{note} {commands:?}"),
                Some(part) => {
                    let found = error.as_deref().is_some_and(|error| error.contains(part));
                    assert!(found, "{note} {commands:?}：{error:?}");
                }
            }
        }
    }

    #[test]
    fn a_non_rust_merge_group_run_is_read_as_path_gate_skips() {
        let observation = non_rust_run();
        let in_features = |name: &str| {
            REPLAY_TASKS
                .iter()
                .any(|task| task.name == name && task.job == FEATURES)
        };
        // 候选回退全量：现行被路径门跳过而候选要选，逐项都是现行漏跑。
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        assert_eq!(rows.len(), TASKS.len());
        for row in &rows {
            assert_eq!(
                row.current,
                Current::GateSkipped {
                    whole_job: in_features(row.name)
                },
                "{}",
                row.name
            );
            assert_eq!(row.difference, Difference::CurrentSkipped, "{}", row.name);
            assert_eq!(row.difference_text(), "现行漏跑：路径门没跑，候选要选");
            assert!(row.evidenced(), "{}", row.name);
        }
        assert_eq!(
            row(&rows, "test-default").current.text(),
            "跳过：步骤条件不成立"
        );
        assert_eq!(
            row(&rows, "test-execution-evidence").current.text(),
            "跳过：整个 job 的条件不成立"
        );
        let text = render(&plan(true, &[]), &members(), &observation);
        assert!(text.contains(&format!("现行漏跑 {}", TASKS.len())));
        assert!(!text.contains("⚠️"));
        assert!(!text.contains("不计入"));

        // 同一次运行配上不选任何任务的候选：两边都不跑，是一致。
        let rows = replay(
            &plan(false, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        assert!(rows.iter().all(|row| row.difference == Difference::Same));
        let text = render(&plan(false, &[]), &members(), &observation);
        assert!(text.contains(&format!("逐任务 {} 项：一致 {}", TASKS.len(), TASKS.len())));

        // 整个 job 被跳过而路径检测没有成功：确认不了是不是路径门的决定。步骤
        // 级的跳过不靠路径检测，job 成功结束本身就是证据。
        let mut undetected = non_rust_run();
        undetected.jobs.retain(|job| job.name != CHANGES);
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &undetected,
            Attribution::Unknown,
        );
        let evidence = row(&rows, "test-execution-evidence");
        assert!(matches!(
            &evidence.current,
            Current::Unknown(reason) if reason.contains("路径检测没有成功")
        ));
        assert_eq!(evidence.difference, Difference::Incomparable);
        assert_eq!(
            row(&rows, "test-default").difference,
            Difference::CurrentSkipped
        );
    }

    #[test]
    fn a_failed_job_keeps_decided_tasks_and_marks_what_it_never_reached() {
        let selected: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let observation = clippy_failure_run();
        let rows = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );

        // 有结论的任务照常单列：失败的那一步就是任务的步骤。
        for (name, step) in [
            ("clippy-default", "Check clippy lints"),
            (
                "clippy-execution-evidence",
                "Check execution evidence lints",
            ),
            ("placement-fixtures", "Check placement fixture lints"),
            ("wire-audit", "Check wire toolchain audit"),
        ] {
            assert_eq!(
                row(&rows, name).current,
                Current::Failed(vec![step.to_owned()]),
                "{name}"
            );
        }
        // 被带过的步骤不是路径门跳过，而是没执行到；记下 job 在哪一步出的事。
        // 接口里它们与非 Rust 合并组上被跳过的步骤形状相同，见上一个用例。
        for (name, broke) in [
            ("test-default", "Check clippy lints"),
            ("test-doctest", "Check clippy lints"),
            ("compile-bevy-examples", "Check clippy lints"),
            ("clippy-motion-trace", "Check execution evidence lints"),
            ("test-execution-evidence", "Check execution evidence lints"),
            ("test-motion-trace", "Check execution evidence lints"),
        ] {
            let row = row(&rows, name);
            assert_eq!(
                row.current,
                Current::NotRun(format!("job 在「{broke}」失败")),
                "{name}"
            );
            assert_eq!(
                row.current.text(),
                format!("没执行到：job 在「{broke}」失败")
            );
            assert_eq!(row.difference, Difference::Incomparable, "{name}");
            assert_eq!(
                row.difference_text(),
                format!("比不了：没执行到（job 在「{broke}」失败）")
            );
            assert!(!row.current.ran() && !row.missed() && !row.evidenced());
        }
        // 成功 job 里的任务不受别的 job 失败的影响。
        for name in [
            "test-urban-evidence",
            "test-corridor-smoke",
            "test-urban-adapter",
        ] {
            let row = row(&rows, name);
            assert_eq!(row.current, Current::Executed, "{name}");
            assert_eq!(row.difference, Difference::CandidateSkipped, "{name}");
            assert!(!row.missed());
        }
        // 全量跑失败的任务，候选只选一个包：覆盖未证实。整项没选而现行失败的，
        // 是漏选。
        assert_eq!(
            row(&rows, "clippy-default").difference,
            Difference::CoverageUnproven
        );
        let missed: Vec<&str> = rows
            .iter()
            .filter(|row| row.missed())
            .map(|row| row.name)
            .collect();
        assert_eq!(
            missed,
            [
                "clippy-execution-evidence",
                "placement-fixtures",
                "wire-audit"
            ]
        );

        let text = render(&plan(false, selected), &members(), &observation);
        assert!(text.contains(&format!(
            "逐任务 {} 项：一致 0、收窄 0、覆盖未证实 1、候选跳过 6（其中漏选 3）、现行漏跑 0、比不了 6（没执行到 6、部分执行 0、无法确认 0）。",
            TASKS.len()
        )));
        assert!(
            text.contains("⚠️ 漏选：clippy-execution-evidence、placement-fixtures、wire-audit。")
        );
        assert!(text.contains(
            "覆盖未证实（候选收窄，现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里）：clippy-default。"
        ));
        assert!(text.contains("这次运行不计入零漏选的有效样本"));
        assert!(text.contains("| `test-default` | 没执行到：job 在「Check clippy lints」失败 |"));
    }

    #[test]
    fn a_partially_executed_task_is_incomparable_not_a_full_match() {
        let mut observation = all_successful();
        set_step(
            &mut observation,
            PLACEMENT,
            "Run placement fixture tests",
            "skipped",
        );
        let placement_task = REPLAY_TASKS
            .iter()
            .find(|task| task.name == "placement-fixtures")
            .expect("回放任务表里有 placement-fixtures");
        let current = task_current(&observation, placement_task);
        assert_eq!(
            current,
            Current::Partial {
                ran: vec!["Check placement fixture lints".to_owned()],
                skipped: vec!["Run placement fixture tests".to_owned()],
            }
        );
        assert!(!current.ran() && !current.broke() && current.incomparable());
        // 候选是全量：两步只跑了一步，不能算「一致：全量」。
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let placement = row(&rows, "placement-fixtures");
        assert_eq!(placement.difference, Difference::Incomparable);
        assert_eq!(
            placement.difference_text(),
            "比不了：部分执行（跑了 Check placement fixture lints，跳过 Run placement fixture tests）"
        );
        assert!(!placement.missed() && !placement.evidenced());
        let text = render(&plan(true, &[]), &members(), &observation);
        assert!(text.contains("比不了 1（没执行到 0、部分执行 1、无法确认 0）"));
        assert!(text.contains("这次运行不计入零漏选的有效样本"));
    }

    #[test]
    fn a_narrowed_candidate_over_a_broken_full_run_is_coverage_unproven_until_the_failure_is_attributed()
     {
        let selected: &[(&str, &[&str])] = &[("test-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        set_step(&mut observation, DEFAULTS, "Run workspace tests", "failure");
        let unknown = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let failed = row(&unknown, "test-default");
        assert_eq!(
            failed.current,
            Current::Failed(vec!["Run workspace tests".to_owned()])
        );
        assert_eq!(
            failed.candidate,
            Candidate::Narrowed(vec!["laneflow-runtime".to_owned()])
        );
        assert_eq!(failed.difference, Difference::CoverageUnproven);
        assert_eq!(
            failed.difference_text(),
            "覆盖未证实：现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里"
        );
        assert!(!failed.missed() && !failed.evidenced());

        // 归属的三种取值。生产路径只读到步骤级的结论，一律分不出。
        assert_eq!(attribution(), Attribution::Unknown);
        let attributed = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Inside,
        );
        let inside = row(&attributed, "test-default");
        assert_eq!(inside.difference, Difference::Narrowed);
        assert_eq!(inside.difference_text(), "收窄：失败在候选保留的范围内");
        assert!(!inside.missed() && inside.evidenced());
        let attributed = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Outside,
        );
        let outside = row(&attributed, "test-default");
        assert_eq!(outside.difference, Difference::NarrowedMissed);
        assert_eq!(
            outside.difference_text(),
            "候选省掉的范围里有现行执行的失败：漏选"
        );
        // 归属到省掉的范围：失败被收窄盖住了，是漏选；证据完整，计入样本。
        assert!(outside.missed() && outside.evidenced());

        // 超时与取消同样是覆盖未证实。
        for conclusion in ["timed_out", "cancelled"] {
            let mut observation = all_successful();
            set_step(
                &mut observation,
                DEFAULTS,
                "Run workspace tests",
                conclusion,
            );
            let rows = replay(
                &plan(false, selected),
                &members(),
                &observation,
                Attribution::Unknown,
            );
            assert_eq!(
                row(&rows, "test-default").difference,
                Difference::CoverageUnproven,
                "{conclusion}"
            );
        }

        // 同形的通过用例：现行成功时的收窄是干净的；全量对全量不涉及覆盖。
        let successful = all_successful();
        let narrowed = replay(
            &plan(false, selected),
            &members(),
            &successful,
            Attribution::Unknown,
        );
        let clean = row(&narrowed, "test-default");
        assert_eq!(clean.difference, Difference::Narrowed);
        assert!(clean.evidenced());
        let whole = replay(
            &plan(true, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let same = row(&whole, "test-default");
        assert_eq!(same.difference, Difference::Same);
        assert!(same.evidenced());

        // summary：单列覆盖未证实，不计入零漏选的有效样本，也不报漏选。
        let text = render(&plan(false, selected), &members(), &observation);
        assert!(text.contains("收窄 0、覆盖未证实 1、候选跳过 12（其中漏选 0）"));
        assert!(text.contains(
            "覆盖未证实（候选收窄，现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里）：test-default。"
        ));
        assert!(text.contains("这次运行不计入零漏选的有效样本"));
        assert!(!text.contains("⚠️"));
        let rows = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Outside,
        );
        let outside = render_rows(&rows, &observation);
        assert!(outside.contains("⚠️ 漏选：test-default。"));
        assert!(!outside.contains("不计入"));
        let rows = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Inside,
        );
        let inside = render_rows(&rows, &observation);
        assert!(!inside.contains("⚠️"));
        assert!(!inside.contains("不计入"));
    }

    #[test]
    fn a_failed_current_step_that_the_candidate_skips_is_a_missed_selection() {
        let selected: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        set_step(
            &mut observation,
            URBAN,
            "Run urban Adapter harness tests",
            "failure",
        );
        let rows = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );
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

        // 同形的通过用例：候选选了它，或现行执行成功，都不算漏选。
        let all: &[(&str, &[&str])] = &[("test-urban-adapter", &["laneflow-urban-harness"])];
        let rows = replay(
            &plan(false, all),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        assert!(!row(&rows, "test-urban-adapter").missed());
        let rows = replay(
            &plan(false, selected),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        assert!(rows.iter().all(|row| !row.missed()));

        // 超时算失败；取消同样算现行执行没有成功。
        for conclusion in ["timed_out", "cancelled"] {
            let mut observation = all_successful();
            set_step(
                &mut observation,
                URBAN,
                "Run urban Adapter harness tests",
                conclusion,
            );
            let rows = replay(
                &plan(false, selected),
                &members(),
                &observation,
                Attribution::Unknown,
            );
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
    fn steps_skipped_in_a_successful_job_are_path_gate_skips() {
        let selected: &[(&str, &[&str])] = &[("placement-fixtures", &["laneflow-runtime"])];
        let mut observation = all_successful();
        for job in &mut observation.jobs {
            if job.name == PLACEMENT {
                for step in &mut job.steps {
                    step.conclusion = Some("skipped".to_owned());
                }
            }
        }
        let rows = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let placement = row(&rows, "placement-fixtures");
        assert_eq!(placement.current, Current::GateSkipped { whole_job: false });
        assert_eq!(placement.difference, Difference::CurrentSkipped);
        assert_eq!(
            placement.difference_text(),
            "现行漏跑：路径门没跑，候选要选"
        );
        // 两边都不跑是一致。
        let rows = replay(
            &plan(false, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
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
            let rows = replay(
                &plan(false, selected),
                &members(),
                &observation,
                Attribution::Unknown,
            );
            let urban = row(&rows, "test-urban-adapter");
            assert_eq!(urban.difference, Difference::Incomparable, "{label}");
            assert!(
                matches!(urban.current, Current::Unknown(ref reason) if reason.contains(expected)),
                "{label}：{}",
                urban.current.text()
            );
            assert!(
                !urban.current.ran() && !urban.missed() && !urban.evidenced(),
                "{label}"
            );
            // 别的任务照常比较：现行执行了而候选不选。
            assert_eq!(
                row(&rows, "wire-audit").difference,
                Difference::CandidateSkipped,
                "{label}"
            );
        }

        // job 级的证据不全，而任务的步骤都被跳过：没结束、没有状态、没有结论、
        // 结论认不出、被跳过却列出了步骤，都比不了。
        let mut skipped_steps = complete.clone();
        for job in &mut skipped_steps.jobs {
            if job.name == PLACEMENT {
                for step in &mut job.steps {
                    step.conclusion = Some("skipped".to_owned());
                }
            }
        }
        let tweak = |change: &dyn Fn(&mut ObservedJob)| {
            let mut observation = skipped_steps.clone();
            let job = observation
                .jobs
                .iter_mut()
                .find(|job| job.name == PLACEMENT)
                .expect("观测里有 Placement fixture tests");
            change(job);
            observation
        };
        let cases = [
            (
                "job 没结束",
                tweak(&|job| job.status = Some("in_progress".to_owned())),
                "的状态是 in_progress",
            ),
            (
                "job 没有状态",
                tweak(&|job| job.status = None),
                "的状态是 空",
            ),
            (
                "job 没有结论",
                tweak(&|job| job.conclusion = None),
                "job 没有结论",
            ),
            (
                "job 结论认不出",
                tweak(&|job| job.conclusion = Some("neutral".to_owned())),
                "无法识别：neutral",
            ),
            (
                "job 被跳过却有步骤",
                tweak(&|job| job.conclusion = Some("skipped".to_owned())),
                "却列出了步骤",
            ),
        ];
        for (label, observation, expected) in cases {
            let rows = replay(
                &plan(true, &[]),
                &members(),
                &observation,
                Attribution::Unknown,
            );
            let placement = row(&rows, "placement-fixtures");
            assert_eq!(placement.difference, Difference::Incomparable, "{label}");
            assert!(
                matches!(&placement.current, Current::Unknown(reason) if reason.contains(expected)),
                "{label}：{}",
                placement.current.text()
            );
        }
        // job 的状态说明不了什么，但步骤有结论：以步骤为准。
        let mut running = complete.clone();
        let job = running
            .jobs
            .iter_mut()
            .find(|job| job.name == PLACEMENT)
            .expect("观测里有 Placement fixture tests");
        job.status = Some("in_progress".to_owned());
        job.conclusion = None;
        let rows = replay(&plan(true, &[]), &members(), &running, Attribution::Unknown);
        assert_eq!(row(&rows, "placement-fixtures").current, Current::Executed);
    }

    #[test]
    fn step_groups_are_summarized_by_their_worst_step_and_the_job_state() {
        let success = JobState::Success;
        let cases = [
            (
                &success,
                &[("a", Some("success")), ("b", Some("success"))][..],
                Current::Executed,
            ),
            (
                &success,
                &[("a", Some("skipped")), ("b", Some("skipped"))][..],
                Current::GateSkipped { whole_job: false },
            ),
            (
                &success,
                &[("a", Some("success")), ("b", Some("skipped"))][..],
                Current::Partial {
                    ran: vec!["a".to_owned()],
                    skipped: vec!["b".to_owned()],
                },
            ),
            (
                &success,
                &[("a", Some("skipped")), ("b", Some("failure"))][..],
                Current::Failed(vec!["b".to_owned()]),
            ),
            (
                &success,
                &[("a", Some("timed_out")), ("b", Some("failure"))][..],
                Current::Failed(vec!["a".to_owned(), "b".to_owned()]),
            ),
            (
                &success,
                &[("a", Some("cancelled")), ("b", Some("success"))][..],
                Current::Cancelled(vec!["a".to_owned()]),
            ),
            (
                &JobState::Broke {
                    outcome: Outcome::Failed,
                    step: "别的步骤".to_owned(),
                },
                &[("a", Some("skipped")), ("b", Some("skipped"))][..],
                Current::NotRun("job 在「别的步骤」失败".to_owned()),
            ),
            (
                &JobState::Broke {
                    outcome: Outcome::Cancelled,
                    step: "别的步骤".to_owned(),
                },
                &[("a", Some("success")), ("b", Some("skipped"))][..],
                Current::Partial {
                    ran: vec!["a".to_owned()],
                    skipped: vec!["b".to_owned()],
                },
            ),
            (
                &JobState::Skipped,
                &[("a", Some("skipped"))][..],
                Current::Unknown("job 被跳过，却列出了步骤，确认不了".to_owned()),
            ),
        ];
        for (job, steps, expected) in cases {
            assert_eq!(summarize(job, steps), expected, "{steps:?}");
        }
        // 失败的 job 里，任务的步骤已经执行且有结论：以步骤为准。
        let broke = JobState::Broke {
            outcome: Outcome::Failed,
            step: "别的步骤".to_owned(),
        };
        assert_eq!(
            summarize(&broke, &[("a", Some("success"))]),
            Current::Executed
        );
        assert_eq!(
            summarize(&broke, &[("a", Some("failure"))]),
            Current::Failed(vec!["a".to_owned()])
        );
        assert_eq!(
            summarize(
                &JobState::Unclear("job 没有结论".to_owned()),
                &[("a", Some("success"))]
            ),
            Current::Executed
        );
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
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &all_successful(),
            Attribution::Unknown,
        );
        assert!(
            rows.iter()
                .all(|row| row.reuse == Reuse::No("没有回执来源"))
        );
    }

    #[test]
    fn observed_jobs_must_belong_to_this_run_and_this_attempt_and_fit_one_page() {
        let text = r##"{"total_count":2,"jobs":[
            {"name":"Rust default checks","run_id":7,"run_attempt":2,"status":"completed","conclusion":"failure","steps":[
                {"name":"Run workspace tests","status":"completed","conclusion":"skipped"},
                {"name":"Check clippy lints","status":"completed","conclusion":"failure"}]},
            {"name":"Placement fixture tests","run_id":7,"run_attempt":2,"status":"completed","conclusion":"failure","steps":[
                {"name":"Run placement fixture tests","status":"completed","conclusion":"failure"}]}
        ]}"##;
        let observed = parse_observed(text, &run()).expect("合法的 job 清单");
        assert_eq!(observed.jobs.len(), 2);
        assert_eq!(
            step_conclusion(&observed, DEFAULTS, "Run workspace tests"),
            Ok(Some("skipped"))
        );
        assert_eq!(
            step_conclusion(&observed, PLACEMENT, "Run placement fixture tests"),
            Ok(Some("failure"))
        );
        // job 的状态：没跑完的 job 里最先出事的步骤，就是让后面被带过的那一步。
        assert_eq!(
            job_state(&observed, DEFAULTS),
            Ok(JobState::Broke {
                outcome: Outcome::Failed,
                step: "Check clippy lints".to_owned()
            })
        );
        assert_eq!(
            job_state(&observed, "Detect path changes"),
            Err("本次运行没有「Detect path changes」job".to_owned())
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
        assert!(quiet.contains("覆盖未证实 0、候选跳过 0（其中漏选 0）、现行漏跑 0、比不了 0。"));
        assert!(quiet.contains("| 任务 | 现行执行 | 候选选测 | 候选复用 | 差异原因 |"));
        assert!(!quiet.contains("⚠️"));
        assert!(!quiet.contains("不计入"));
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
        set_step(
            &mut observation,
            URBAN,
            "Run urban Adapter harness tests",
            "failure",
        );
        let flagged = render(&plan(false, selected), &members(), &observation);
        assert!(flagged.contains("⚠️ 漏选：test-urban-adapter。"));
        assert!(flagged.contains(&format!("候选跳过 {}（其中漏选 1）", TASKS.len() - 1)));
        assert!(flagged.contains("收窄 1、覆盖未证实 0、"));
        assert!(flagged.contains(
            "| `test-default` | 执行成功 | 不选 | 不复用：没有回执来源 | 候选跳过：现行执行了 |"
        ));
        assert!(flagged.contains(
            "| `clippy-default` | 执行成功 | 收窄到 1 个包：laneflow-runtime | 不复用：没有回执来源 | 收窄：现行全量，候选只选一部分 |"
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
