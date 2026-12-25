//! 合并组的逐任务影子回放（#1803 第一批）。不改变现行执行，也不切换合并组的
//! 执行方式。
//!
//! 影子计划算出候选计划之后，回放读本次运行各重活 job 与步骤的结论，逐任务
//! 并排给出四列：现行执行、候选选测、候选复用、差异原因。回放只用合并组自己的
//! 输入——基线取事件载荷的 `merge_group.base_sha`，现行执行取本次运行的 job
//! 结论——拿不到 PR 事件的计划输出。
//!
//! 现行执行由承载 job 的结论、任务的步骤结论与步骤在 job 里的位置合成。步骤的
//! `skipped` 有两种来历，接口里长得一样：步骤自己的条件不成立（路径门没选），
//! 或 job 里别的步骤先失败、超时、取消，后面的步骤被带过。接口按执行顺序列出
//! 步骤：排在出事那一步之前的被跳过，只能是条件不成立；排在它之后的，算被
//! 带过。据此分清四种没跑完的情形：
//!
//! - 路径门跳过：job 成功结束而任务的步骤都被跳过，或整个 job 没被路径门选中，
//!   或任务在出事之前就被条件跳过；
//! - 没执行到：job 里有步骤先出事，任务的步骤排在它后面而被带过；
//! - 出事后没跑完：任务的某一步失败、超时或取消，同任务里排在它后面的步骤
//!   没执行到。出事的那一步有定论，没执行到的不算数；
//! - 部分执行：任务的步骤组里有的成功、有的被跳过。
//!
//! 没执行到、部分执行与确认不了的一样比不了；出事后没跑完的不记作全量一致；
//! 同一失败 job 里有定论的任务照常单列。候选跳过的任务里，现行执行的那一步
//! 若是失败或取消，记为漏选。候选收窄而现行全量执行失败、超时或取消时，步骤
//! 级的结论分不出失败在保留的还是省掉的包里，单列为覆盖未证实。漏选、覆盖
//! 未证实、没跑完与比不了是切换裁决要的数据；有后三种的运行不计入零漏选的
//! 有效样本。
//!
//! 默认测试分摊在四个并行的 job 上，每个 job 各有一份结论，原样都留着，不挑
//! 一份当整体的。漏选与证据完整性逐个 job 得出，互不掩盖：有一个 job 确认了
//! 失败、超时或取消，漏选就已确认，别的 job 没执行到或确认不了不改变它；有
//! 一个 job 没执行到、部分执行或确认不了，证据就不完整，出事的 job 另有定论
//! 也一样。任务的差异由各个 job 的差异按固定的次序合成，与 job 的排列无关。
//!
//! 计划任务表给一个任务列的包是触发范围：任务要不要跑由这些包决定。跑起来
//! 之后做多大范围是执行范围，要看承载它的命令收不收包参数；收不了的，选中就
//! 是全量执行，候选省不下这部分。
//!
//! 第一批没有产出回执的来源，候选复用一列对每个任务都是不复用；放行与拒绝的
//! 规则先在这里定下并有用例，来源由后续批次接入。

use std::collections::BTreeSet;

use serde::Deserialize;

use super::{Plan, SITE_PACKAGE, TASKS, TaskDef, TaskPackages};
use crate::github_api::{GhCli, Transport};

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
/// 以及候选计划的执行范围能不能按包裁剪。默认测试按组拆成了几个并行的 job
/// （#1464），任务在每个 job 里都执行到才算执行到。
struct ReplayTask {
    name: &'static str,
    jobs: &'static [&'static str],
    steps: &'static [&'static str],
    scope: Scope,
}

/// 默认测试的四个分组 job，顺序与 xtask 的分组表一致。
const TEST_GROUPS: &[&str] = &[
    "Rust default tests (runtime)",
    "Rust default tests (converter)",
    "Rust default tests (compiler)",
    "Rust default tests (rest)",
];
const LINTS: &str = "Rust lint checks";
const FEATURES: &str = "Rust feature checks";
const EVIDENCE: &str = "Evidence fixture tests";
const PLACEMENT: &str = "Placement fixture tests";
const URBAN: &str = "Urban harness tests";
const WEB_DEMO: &str = "Web demo checks";
const SITE: &str = "Site checks";
const WIRE: &str = "Wire toolchain audit";

const REPLAY_TASKS: &[ReplayTask] = &[
    ReplayTask {
        name: "clippy-default",
        jobs: &[LINTS],
        steps: &["Check clippy lints", "Check clippy lints with all features"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "clippy-execution-evidence",
        jobs: &[FEATURES],
        steps: &["Check execution evidence lints"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-default",
        jobs: TEST_GROUPS,
        steps: &["Run workspace tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-execution-evidence",
        jobs: &[FEATURES],
        steps: &["Run execution evidence tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "clippy-motion-trace",
        jobs: &[FEATURES],
        steps: &["Check motion trace lints"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-motion-trace",
        jobs: &[FEATURES],
        steps: &["Run motion trace tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-doctest",
        jobs: &[LINTS],
        steps: &["Run workspace doctests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "compile-bevy-examples",
        jobs: &[LINTS],
        steps: &["Check Bevy native example lints"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-urban-evidence",
        jobs: &[EVIDENCE],
        steps: &["Run evidence and generator tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-corridor-smoke",
        jobs: &[EVIDENCE],
        steps: &["Run corridor fixture smoke tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "placement-fixtures",
        jobs: &[PLACEMENT],
        steps: &[
            "Check placement fixture lints",
            "Run placement fixture tests",
        ],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "test-urban-adapter",
        jobs: &[URBAN],
        steps: &["Run urban Adapter harness tests"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "web-demo",
        jobs: &[WEB_DEMO],
        steps: &["Check wasm32 lints", "Build and verify web demo"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "site",
        jobs: &[SITE],
        steps: &["Build and verify site"],
        scope: Scope::ByPackage,
    },
    ReplayTask {
        name: "wire-audit",
        jobs: &[WIRE],
        steps: &["Check wire toolchain audit", "Check runtime architecture"],
        scope: Scope::WholeWorkspace,
    },
];

/// 不在计划任务表里、结论类要一并交代的检查：承载它的 job 与步骤、依据类别。
/// 最后一个元素为假表示回放时这一步还没执行（是本 job 里排在后面的步骤），
/// 不去观测。
const OTHER_CHECKS: &[(&str, &str, Class, bool)] = &[
    (LINTS, "Check formatting", Class::TreeAndConfig, true),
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

/// 逐任务回放要写出去的两样东西：进 step summary 的 markdown，与进 job 日志的
/// 一行结论（[`replay_line`]）。
pub(super) struct ReplayReport {
    pub(super) markdown: String,
    pub(super) line: String,
}

/// 逐任务回放。任何一步确认不了现行执行都只降级成说明，不让 job 失败：影子不
/// 改门禁行为。
pub(super) fn replay_report(plan: &Plan, members: &BTreeSet<String>) -> ReplayReport {
    let observed = run_identity()
        .and_then(|run| observe_from(&|endpoint| GhCli.get(endpoint, "本次运行的 job"), &run));
    report_from(plan, members, observed)
}

/// 由读到的现行执行（或读不到的原因）拼出回放：summary 与日志行出自同一次观测。
fn report_from(
    plan: &Plan,
    members: &BTreeSet<String>,
    observed: Result<Observed, String>,
) -> ReplayReport {
    match observed {
        Ok(observed) => {
            let rows = replay(plan, members, &observed, attribution());
            ReplayReport {
                markdown: render_rows(&rows, &observed),
                line: replay_line(plan, Ok(&rows)),
            }
        }
        Err(reason) => ReplayReport {
            line: replay_line(plan, Err(&reason)),
            markdown: render_without_observation(plan, members, &reason),
        },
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

/// 一次运行里各 job 的状态、结论与步骤结论。步骤按执行顺序列出。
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
/// 带过，靠它和步骤的位置来分。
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
    let broke_at = break_at(&found.steps);
    let (step, outcome) = match broke_at.map(|at| &found.steps[at]) {
        Some(step) => (
            step.name.clone(),
            step.conclusion
                .as_deref()
                .and_then(Outcome::of)
                .unwrap_or(outcome),
        ),
        None => (String::new(), outcome),
    };
    Ok(JobState::Broke { outcome, step })
}

/// job 里最先出事的那一步（失败、超时或取消）在步骤序列里的位置；找不到返回
/// 空，这时哪些跳过是被带过的确认不了。
fn break_at(steps: &[ObservedStep]) -> Option<usize> {
    steps.iter().position(|step| {
        step.conclusion
            .as_deref()
            .is_some_and(|c| Outcome::of(c).is_some())
    })
}

/// 路径检测 job 成功结束。这时重活 job 自己的条件不成立，只能是路径门的决定
/// （条件里只读路径检测的输出，见用例）。
fn path_detection_succeeded(observed: &Observed) -> bool {
    matches!(job_state(observed, CHANGES), Ok(JobState::Success))
}

// ---------------------------------------------------------------------------
// 逐任务结论
// ---------------------------------------------------------------------------

/// 一步在 job 步骤序列里的位置与结论。接口按执行顺序列出步骤，位置就是先后。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placed<'a> {
    name: &'a str,
    at: usize,
    conclusion: Option<&'a str>,
}

/// 给定名字的每一步在 job 步骤序列里的位置与结论。同名的步骤出现多个算有歧义。
fn placed_steps<'a>(
    observed: &'a Observed,
    job: &str,
    steps: &[&'a str],
) -> Result<Vec<Placed<'a>>, String> {
    let all = &find_job(observed, job)?.steps;
    steps
        .iter()
        .map(|step| {
            let mut found = all
                .iter()
                .enumerate()
                .filter(|(_, found)| found.name == *step);
            match (found.next(), found.next()) {
                (Some((at, found)), None) => Ok(Placed {
                    name: step,
                    at,
                    conclusion: found.conclusion.as_deref(),
                }),
                (None, _) => Err(format!("「{job}」里没有步骤「{step}」")),
                (Some(_), Some(_)) => Err(format!("步骤「{step}」出现多个，结果有歧义")),
            }
        })
        .collect()
}

/// 分摊到几个并行 job 上的任务里，一个 job 的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Share {
    /// job 的名字。结论里的步骤名不带它，是哪个 job 由这里给出。
    job: String,
    /// 这个 job 里任务的结论。
    current: Current,
}

/// 现行执行：由承载 job 的结论、任务的步骤结论与步骤的位置合成。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Current {
    /// 每一步都成功：任务完整执行了。
    Executed,
    /// 有步骤失败或超时；记下是哪几步。`not_run` 是出事之后没执行到的步骤
    /// （出事的那一步在步骤结论里找不到时，被跳过的步骤都记在这里，确认不了
    /// 是不是被带过的）；`skipped` 是出事之前就被条件跳过的步骤。
    Failed {
        steps: Vec<String>,
        not_run: Vec<String>,
        skipped: Vec<String>,
    },
    /// 有步骤被取消；记下是哪几步，其余同上。
    Cancelled {
        steps: Vec<String>,
        not_run: Vec<String>,
        skipped: Vec<String>,
    },
    /// 路径门没选它。`whole_job` 为真表示整个 job 没被选中。
    GateSkipped { whole_job: bool },
    /// 没执行到：job 里别的步骤先出事，任务的步骤被带过。
    NotRun(String),
    /// 部分执行：步骤组里有的成功、有的被跳过，范围与候选对不上。
    Partial {
        ran: Vec<String>,
        skipped: Vec<String>,
    },
    /// 确认不了；记下原因。
    Unknown(String),
    /// 任务分摊在几个并行的 job 上：每个 job 的结论各留一份，几组说法相同也一
    /// 样留着，不合成一个。计数按 job 计；展示时说法相同的 job 并在一起写。
    Shared(Vec<Share>),
}

impl Current {
    /// 现行执行把这个任务完整跑了一遍：跑过才谈得上漏选。部分执行的不算。
    /// 分摊的任务要每个 job 都跑了。
    fn ran(&self) -> bool {
        match self {
            Self::Executed | Self::Failed { .. } | Self::Cancelled { .. } => true,
            Self::Shared(groups) => groups.iter().all(|group| group.current.ran()),
            _ => false,
        }
    }

    /// 跑过且没有成功：失败、超时或取消。分摊的任务有一个 job 出事就算。
    fn broke(&self) -> bool {
        match self {
            Self::Failed { .. } | Self::Cancelled { .. } => true,
            Self::Shared(groups) => groups.iter().any(|group| group.current.broke()),
            _ => false,
        }
    }

    /// 出事之后任务没跑完：有步骤没执行到。出事的步骤有定论，没执行到的不算。
    /// 分摊的任务不在这一层看：各个 job 的说法怎么合成见 [`combined`]。
    fn incomplete(&self) -> bool {
        match self {
            Self::Failed { not_run, .. } | Self::Cancelled { not_run, .. } => !not_run.is_empty(),
            _ => false,
        }
    }

    /// 没执行到、部分执行或确认不了：与候选比不了。
    fn incomparable(&self) -> bool {
        !self.incomparable_kinds().is_empty()
    }

    /// 比不了的三类里属于哪几类。分摊的任务里每个比不了的 job 各报自己的那
    /// 一类，所以同因的几组各算一次。
    fn incomparable_kinds(&self) -> Vec<&'static str> {
        match self {
            Self::Shared(groups) => groups
                .iter()
                .flat_map(|group| kinds(&group.current, groups))
                .collect(),
            _ => kinds(self, &[]),
        }
    }

    fn text(&self) -> String {
        let list = |steps: &[String]| steps.join("、");
        match self {
            Self::Shared(groups) => shared_text(groups, Self::text),
            Self::Executed => "执行成功".to_owned(),
            Self::Failed {
                steps,
                not_run,
                skipped,
            }
            | Self::Cancelled {
                steps,
                not_run,
                skipped,
            } => {
                let label = if matches!(self, Self::Cancelled { .. }) {
                    "取消"
                } else {
                    "失败"
                };
                let mut notes = Vec::new();
                if !skipped.is_empty() {
                    notes.push(format!("{} 被条件跳过", list(skipped)));
                }
                if !not_run.is_empty() {
                    notes.push(format!("{} 没执行到", list(not_run)));
                }
                if notes.is_empty() {
                    format!("{label}：{}", list(steps))
                } else {
                    format!("{label}：{}（{}）", list(steps), notes.join("；"))
                }
            }
            Self::GateSkipped { whole_job: false } => "跳过：步骤条件不成立".to_owned(),
            Self::GateSkipped { whole_job: true } => "跳过：整个 job 的条件不成立".to_owned(),
            Self::NotRun(reason) => format!("没执行到：{reason}"),
            Self::Partial { ran, skipped } => {
                format!("部分执行：跑了 {}，跳过 {}", list(ran), list(skipped))
            }
            Self::Unknown(reason) => format!("无法确认：{reason}"),
        }
    }

    /// 比不了的原因，给差异原因一列用。分摊的任务逐个 job 写，原因相同的 job 并
    /// 在一起；全部 job 都是同一个原因时只写原因。
    fn incomparable_text(&self) -> String {
        match self {
            Self::Shared(groups) => {
                let said = incomparable(groups)
                    .iter()
                    .map(|(current, jobs, every)| {
                        let reason = reason(current, groups);
                        if *every {
                            reason
                        } else {
                            format!("{}：{reason}", jobs.join("、"))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("；");
                format!("比不了：{said}")
            }
            _ => format!("比不了：{}", reason(self, &[])),
        }
    }

    /// 比不了的原因本身：哪一类，带细节。
    fn incomparable_reason(&self) -> String {
        match self {
            Self::NotRun(reason) => format!("没执行到（{reason}）"),
            Self::Partial { ran, skipped } => format!(
                "部分执行（跑了 {}，跳过 {}）",
                ran.join("、"),
                skipped.join("、")
            ),
            Self::Unknown(reason) => format!("现行执行无法确认（{reason}）"),
            _ => String::new(),
        }
    }

    /// 出事后没跑完的那半句：出事的步骤有定论，没定论的是哪一部分。分摊的
    /// 任务里各组说法不同时，没定论的可能是别的 job；几组说法完全相同时和
    /// 单个 job 的写法一样。
    fn unfinished_reason(&self) -> &'static str {
        match self {
            Self::Shared(groups)
                if !groups
                    .windows(2)
                    .all(|pair| pair[0].current == pair[1].current) =>
            {
                "出事的步骤有定论，有的 job 没执行到或确认不了"
            }
            _ => "出事的步骤有定论，后面的步骤没执行到",
        }
    }

    /// 出事里有没有失败或超时；只被取消时为假。
    fn failed_hard(&self) -> bool {
        match self {
            Self::Failed { .. } => true,
            Self::Shared(groups) => groups.iter().any(|group| group.current.failed_hard()),
            _ => false,
        }
    }
}

/// 分摊任务的几组说法排成一段。结论相同的 job 并在一起写成「结论（job、
/// job）」；出事的排前，没定论的其次，跳过与成功在后，同一类里按 job 的次序。
/// 所有 job 结论相同时只写结论。
fn shared_text(groups: &[Share], text: fn(&Current) -> String) -> String {
    let parts = grouped(groups);
    if let [(only, _)] = parts[..] {
        return text(only);
    }
    parts
        .iter()
        .map(|(current, jobs)| format!("{}（{}）", text(current), jobs.join("、")))
        .collect::<Vec<_>>()
        .join("；")
}

/// 分摊任务的几组说法按轻重排好，说法相同的 job 并成一组。每组是那份说法和
/// 持有它的 job。
fn grouped(groups: &[Share]) -> Vec<(&Current, Vec<&str>)> {
    // 排序用的轻重，越小越靠前。
    fn rank(current: &Current) -> u8 {
        match current {
            Current::Failed { .. } => 0,
            Current::Cancelled { .. } => 1,
            Current::NotRun(_) | Current::Partial { .. } | Current::Unknown(_) => 2,
            Current::GateSkipped { .. } => 3,
            Current::Executed => 4,
            // job 里的结论由 `job_current` 得出，它不分摊。
            Current::Shared(_) => unreachable!("分摊任务的 job 里不再分摊"),
        }
    }
    let mut ordered: Vec<&Share> = groups.iter().collect();
    ordered.sort_by_key(|group| rank(&group.current));
    let mut parts: Vec<(&Current, Vec<&str>)> = Vec::new();
    for group in ordered {
        match parts.iter_mut().find(|(found, _)| *found == &group.current) {
            Some((_, jobs)) => jobs.push(group.job.as_str()),
            None => parts.push((&group.current, vec![group.job.as_str()])),
        }
    }
    parts
}

/// 分摊的任务里比不了的那几份说法，按说法并成几组：那份说法、持有它的 job，
/// 以及它是否覆盖了这个任务的全部 job。
fn incomparable(groups: &[Share]) -> Vec<(&Current, Vec<&str>, bool)> {
    grouped(groups)
        .into_iter()
        .filter(|(current, _)| !kinds(current, groups).is_empty())
        .map(|(current, jobs)| {
            let every = jobs.len() == groups.len();
            (current, jobs, every)
        })
        .collect()
}

/// 分摊的任务里，一份被路径门跳过的说法为什么确认不了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Skip {
    /// 步骤被跳过，而同任务的别的 job 跑了。
    Mixed,
    /// 整个 job 被跳过。
    Whole,
}

impl Skip {
    /// 差异原因一列里写的理由。
    fn reason(self) -> &'static str {
        match self {
            Self::Mixed => {
                "被路径门跳过，而同任务的别的 job 执行了；几组共用同一个执行条件，确认不了这次跳过是什么决定的"
            }
            Self::Whole => {
                "整个 job 被跳过；四个组的 job 条件不读路径门，job 被跳过不是路径门的结果，确认不了"
            }
        }
    }

    /// 任务的差异不是比不了时，后面补的那半句里用来说明这种跳过为什么确认不
    /// 了的部分。
    fn note(self) -> &'static str {
        match self {
            Self::Mixed => "被路径门跳过而别的组执行了",
            Self::Whole => "整个 job 被跳过，不是路径门的结果",
        }
    }
}

/// 分摊的任务里，一份被跳过的说法为什么确认不了；能确认的返回空。`groups` 是
/// 这个任务的全部分组；单个 job 的任务没有分组，它整个 job 被路径门跳过是合
/// 法的。四个组的 job 条件不读路径门，整个 job 被跳过不是路径门的结果；四组
/// 共用同一个测试步骤条件，步骤被跳过而别的 job 跑了的记录不该出现。四个
/// job 都成功结束、测试步骤都被跳过，是非 Rust 变更的正常结果，能确认。
fn unconfirmed_skip(current: &Current, groups: &[Share]) -> Option<Skip> {
    match current {
        Current::GateSkipped { whole_job: true } if !groups.is_empty() => Some(Skip::Whole),
        Current::GateSkipped { .. } if groups.iter().any(|group| group.current.ran()) => {
            Some(Skip::Mixed)
        }
        _ => None,
    }
}

/// 一份说法比不了的三类里属于哪几类。分摊的任务里，确认不了的跳过（见
/// [`unconfirmed_skip`]）按无法确认处理。
fn kinds(current: &Current, groups: &[Share]) -> Vec<&'static str> {
    match current {
        Current::NotRun(_) => vec!["没执行到"],
        Current::Partial { .. } => vec!["部分执行"],
        Current::Unknown(_) => vec!["无法确认"],
        Current::GateSkipped { .. } if unconfirmed_skip(current, groups).is_some() => {
            vec!["无法确认"]
        }
        _ => Vec::new(),
    }
}

/// 一份说法比不了的原因；确认不了的跳过（见 [`unconfirmed_skip`]）写它的理由。
fn reason(current: &Current, groups: &[Share]) -> String {
    match unconfirmed_skip(current, groups) {
        Some(skip) => skip.reason().to_owned(),
        None => current.incomparable_reason(),
    }
}

/// 任务的现行执行。分摊到几个 job 的任务，每个 job 各有一个结论；几组说法完全
/// 相同也每个 job 留一份。
fn task_current(observed: &Observed, task: &ReplayTask) -> Current {
    current_of_jobs(observed, task.jobs, task.steps)
}

fn current_of_jobs(observed: &Observed, jobs: &[&str], steps: &[&str]) -> Current {
    let each = |job: &str| job_current(observed, job, steps);
    match jobs {
        [only] => each(only),
        [] => Current::Unknown("任务没有承载的 job".to_owned()),
        _ => Current::Shared(
            jobs.iter()
                .map(|job| Share {
                    job: (*job).to_owned(),
                    current: each(job),
                })
                .collect(),
        ),
    }
}

fn job_current(observed: &Observed, task_job: &str, task_steps: &[&str]) -> Current {
    let state = job_state(observed, task_job);
    // 整个 job 没被选中时没有步骤可读，只看 job 的结论与路径检测。
    if let Ok(JobState::Skipped) = state {
        let listed = find_job(observed, task_job).map(|found| found.steps.len());
        return match (listed, path_detection_succeeded(observed)) {
            (Ok(0), true) => Current::GateSkipped { whole_job: true },
            (Ok(0), false) => Current::Unknown(
                "job 被跳过，而路径检测没有成功，确认不了是不是路径门的决定".to_owned(),
            ),
            _ => Current::Unknown("job 被跳过，却列出了步骤，确认不了".to_owned()),
        };
    }
    let placed = placed_steps(observed, task_job, task_steps);
    let broke_at = find_job(observed, task_job)
        .map(|found| break_at(&found.steps))
        .unwrap_or_default();
    match (state, placed) {
        (Ok(state), Ok(steps)) => summarize(&state, &steps, broke_at),
        (Err(reason), _) | (_, Err(reason)) => Current::Unknown(reason),
    }
}

/// 被跳过的步骤按位置分两边：出事那一步之前的是条件不成立，之后的是没执行到。
/// 出事的那一步找不到时全算没执行到。
fn split_skipped(steps: &[Placed<'_>], broke_at: Option<usize>) -> (Vec<String>, Vec<String>) {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for step in steps
        .iter()
        .filter(|step| step.conclusion == Some("skipped"))
    {
        if broke_at.is_some_and(|at| step.at < at) {
            before.push(step.name.to_owned());
        } else {
            after.push(step.name.to_owned());
        }
    }
    (before, after)
}

/// 把任务的步骤连同承载 job 的状态合成现行执行的结论。
fn summarize(job: &JobState, steps: &[Placed<'_>], broke_at: Option<usize>) -> Current {
    if steps.is_empty() {
        return Current::Unknown("任务没有步骤".to_owned());
    }
    if let Some(reason) = steps.iter().find_map(|step| match step.conclusion {
        None => Some(format!("步骤「{}」没有结论", step.name)),
        Some("success" | "skipped" | "failure" | "cancelled" | "timed_out") => None,
        Some(other) => Some(format!("步骤「{}」的结论无法识别：{other}", step.name)),
    }) {
        return Current::Unknown(reason);
    }
    let named = |wanted: &[&str]| {
        steps
            .iter()
            .filter(|step| step.conclusion.is_some_and(|found| wanted.contains(&found)))
            .map(|step| step.name.to_owned())
            .collect::<Vec<_>>()
    };
    let failed = named(&["failure", "timed_out"]);
    let cancelled = named(&["cancelled"]);
    if !failed.is_empty() || !cancelled.is_empty() {
        // 出事的步骤有定论；同任务里被跳过的步骤按位置分。
        let (skipped, not_run) = split_skipped(steps, broke_at);
        let current = if failed.is_empty() {
            Current::Cancelled {
                steps: cancelled,
                not_run,
                skipped,
            }
        } else {
            Current::Failed {
                steps: failed,
                not_run,
                skipped,
            }
        };
        return current;
    }
    let skipped = named(&["skipped"]);
    if skipped.is_empty() {
        return Current::Executed;
    }
    let ran = named(&["success"]);
    if !ran.is_empty() {
        return Current::Partial { ran, skipped };
    }
    // 步骤全被跳过：job 成功结束就是条件不成立；job 里有步骤出事，要看任务
    // 排在出事的那一步之前还是之后；job 自己没跑或没结束，要看 job 的结论。
    match job {
        JobState::Success => Current::GateSkipped { whole_job: false },
        JobState::Broke { outcome, step } => match broke_at {
            Some(at) if steps.iter().all(|step| step.at < at) => {
                Current::GateSkipped { whole_job: false }
            }
            Some(at) => {
                let before: Vec<&str> = steps
                    .iter()
                    .filter(|step| step.at < at)
                    .map(|step| step.name)
                    .collect();
                let mut reason = format!("job 在「{step}」{}", outcome.label());
                if !before.is_empty() {
                    reason.push_str(&format!(
                        "；排在它前面的 {} 是被条件跳过的",
                        before.join("、")
                    ));
                }
                Current::NotRun(reason)
            }
            None => Current::Unknown(format!(
                "job 的结论是{}，但步骤结论里找不到出事的那一步，确认不了这些跳过是不是被它带过的",
                outcome.label()
            )),
        },
        JobState::Skipped => Current::Unknown("job 被跳过，却列出了步骤，确认不了".to_owned()),
        JobState::Unclear(reason) => Current::Unknown(reason.clone()),
    }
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
        TaskPackages::Site => [SITE_PACKAGE.to_owned()].into(),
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
    /// 两边范围相同，现行执行的每一步都有定论：都全量，或都不跑。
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
    /// 候选与现行同为全量，但现行执行出事之后任务没跑完：出事的步骤有定论，
    /// 没执行到的不算，不记作全量一致。分摊的任务里有 job 出事、又有 job 的
    /// 步骤没定论时也是这一种。
    Unfinished,
    /// 现行执行没执行到、部分执行或确认不了，比不了。分摊的任务里，跳过确认
    /// 不了的 job（[`Skip`]）也是这一种。
    Incomparable,
}

/// 一个 job（不分摊时就是任务本身）对照候选的差异。分摊的任务对每个 job 各算
/// 一次，再由 [`combined`] 合成。
fn difference(current: &Current, candidate: &Candidate, attribution: Attribution) -> Difference {
    match (current, candidate) {
        (current, _) if current.incomparable() => Difference::Incomparable,
        // 路径门跳过：候选要选就是现行漏跑，不选就是两边都不跑。
        (current, candidate) if !current.ran() && candidate.selected() => {
            Difference::CurrentSkipped
        }
        (current, _) if !current.ran() => Difference::Same,
        (_, Candidate::NotSelected) => Difference::CandidateSkipped,
        (current, Candidate::Full | Candidate::WholeWorkspace(_)) if current.incomplete() => {
            Difference::Unfinished
        }
        (_, Candidate::Full | Candidate::WholeWorkspace(_)) => Difference::Same,
        (current, Candidate::Narrowed(_)) if !current.broke() => Difference::Narrowed,
        (_, Candidate::Narrowed(_)) => match attribution {
            Attribution::Inside => Difference::Narrowed,
            Attribution::Outside => Difference::NarrowedMissed,
            Attribution::Unknown => Difference::CoverageUnproven,
        },
    }
}

/// 分摊的任务里一个 job 对照候选的说法：它的现行执行与它自己的差异。
struct Part<'a> {
    current: &'a Current,
    difference: Difference,
}

/// 分摊的任务里各个 job 的说法，按 job 的次序。确认不了的跳过（[`unconfirmed_skip`]）
/// 按比不了处理；那个 job 自己的结论原样留着，只是对照不出有定论的差异。
fn parts<'a>(
    groups: &'a [Share],
    candidate: &Candidate,
    attribution: Attribution,
) -> Vec<Part<'a>> {
    groups
        .iter()
        .map(|group| Part {
            difference: if unconfirmed_skip(&group.current, groups).is_some() {
                Difference::Incomparable
            } else {
                difference(&group.current, candidate, attribution)
            },
            current: &group.current,
        })
        .collect()
}

/// 分摊的任务里，跳过确认不了的那些 job，连同确认不了的原因。
fn unconfirmed(groups: &[Share]) -> Vec<(String, Skip)> {
    groups
        .iter()
        .filter_map(|group| {
            unconfirmed_skip(&group.current, groups).map(|skip| (group.job.clone(), skip))
        })
        .collect()
}

/// 各个 job 的说法合成任务的一个差异。有定论的漏选最要紧，先报它；然后是有
/// 失败而归属分不出的。候选不选这个任务时，有一个 job 跑了就是候选跳过。候选
/// 要跑时，有 job 出事、又有 job 的步骤没定论，是出事后没跑完；都没有才轮到
/// 比不了、现行漏跑、收窄与一致。只看各 job 差异的种类，与 job 的排列无关。
fn combined(parts: &[Part<'_>]) -> Difference {
    let has = |difference: Difference| parts.iter().any(|part| part.difference == difference);
    if has(Difference::NarrowedMissed) {
        return Difference::NarrowedMissed;
    }
    if has(Difference::CoverageUnproven) {
        return Difference::CoverageUnproven;
    }
    if has(Difference::CandidateSkipped) {
        return Difference::CandidateSkipped;
    }
    let broke = parts.iter().any(|part| part.current.broke());
    let unjudged = parts
        .iter()
        .any(|part| part.current.incomplete() || part.current.incomparable());
    if broke && unjudged {
        return Difference::Unfinished;
    }
    if has(Difference::Incomparable) {
        return Difference::Incomparable;
    }
    if has(Difference::CurrentSkipped) {
        return Difference::CurrentSkipped;
    }
    if has(Difference::Narrowed) {
        return Difference::Narrowed;
    }
    Difference::Same
}

struct Row {
    name: &'static str,
    current: Current,
    candidate: Candidate,
    reuse: Reuse,
    difference: Difference,
    /// 候选省掉的范围内有现行执行确认的失败、超时或取消。
    missed: bool,
    /// 证据完整，能计入样本。
    evidenced: bool,
    /// 分摊的任务里跳过确认不了的那些 job（[`Skip`]）。有这种 job 时这次记录
    /// 确认不了，证据不完整。
    unconfirmed: Vec<(String, Skip)>,
}

impl Row {
    /// 差异、漏选与证据完整性在这里一次定下。不分摊的任务只有一份说法；分摊的
    /// 任务每个 job 各有一份。漏选与证据完整性逐份说法得出，不由合成的差异反
    /// 推：有一份确认了失败就是漏选，别的 job 没执行到或确认不了不改变它；有
    /// 一份没有定论证据就不完整，出事的 job 另有定论也一样。确认不了的跳过的
    /// 那个 job 的说法按比不了处理，所以证据不完整，已确认的漏选不受影响。
    fn new(
        name: &'static str,
        current: Current,
        candidate: Candidate,
        reuse: Reuse,
        attribution: Attribution,
    ) -> Self {
        let (parts, unconfirmed): (Vec<Part<'_>>, Vec<(String, Skip)>) = match &current {
            Current::Shared(groups) => {
                (parts(groups, &candidate, attribution), unconfirmed(groups))
            }
            _ => (
                vec![Part {
                    current: &current,
                    difference: difference(&current, &candidate, attribution),
                }],
                Vec::new(),
            ),
        };
        Self {
            name,
            difference: combined(&parts),
            missed: parts
                .iter()
                .any(|part| missed(part.current, part.difference)),
            evidenced: parts.iter().all(|part| decided(part.difference)),
            unconfirmed,
            current,
            candidate,
            reuse,
        }
    }

    /// 候选省掉了现行执行里没有成功的部分：整项没选，或选了一部分而失败落在
    /// 被省掉的包里。
    fn missed(&self) -> bool {
        self.missed
    }

    /// 证据完整，能计入样本：没有覆盖未证实，没有出事后没跑完，也比得了。
    /// 漏不漏选都有定论。
    fn evidenced(&self) -> bool {
        self.evidenced
    }

    /// 差异原因一列。确认不了的跳过在比不了的原因里已经写了它；是别的差异时
    /// 在后面补一句，说明这一行为什么不计入样本。
    fn difference_text(&self) -> String {
        let text = match self.difference {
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
            Difference::Unfinished => {
                let label = if self.current.failed_hard() {
                    "失败"
                } else {
                    "取消"
                };
                format!(
                    "现行执行{label}后没跑完：{}，不记作全量一致",
                    self.current.unfinished_reason()
                )
            }
            Difference::Incomparable => self.current.incomparable_text(),
        };
        if self.difference == Difference::Incomparable || self.unconfirmed.is_empty() {
            return text;
        }
        let mut notes = Vec::new();
        for skip in [Skip::Mixed, Skip::Whole] {
            let jobs = self
                .unconfirmed
                .iter()
                .filter(|(_, found)| *found == skip)
                .map(|(job, _)| job.as_str())
                .collect::<Vec<_>>();
            if jobs.is_empty() {
                continue;
            }
            notes.push(format!(
                "{} {}，确认不了这次记录，不计入样本",
                jobs.join("、"),
                skip.note()
            ));
        }
        format!("{text}；{}", notes.join("；"))
    }
}

/// 一份说法里，候选省掉的范围内有没有现行执行确认的失败、超时或取消。
fn missed(current: &Current, difference: Difference) -> bool {
    match difference {
        Difference::NarrowedMissed => true,
        Difference::CandidateSkipped => current.broke(),
        Difference::Same
        | Difference::Narrowed
        | Difference::CoverageUnproven
        | Difference::CurrentSkipped
        | Difference::Unfinished
        | Difference::Incomparable => false,
    }
}

/// 一份说法有没有定论：漏不漏选都说得准，没有覆盖未证实，没有出事后没跑完，
/// 也比得了。
fn decided(difference: Difference) -> bool {
    matches!(
        difference,
        Difference::Same
            | Difference::Narrowed
            | Difference::NarrowedMissed
            | Difference::CandidateSkipped
            | Difference::CurrentSkipped
    )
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
            Some(Row::new(
                task.name,
                current,
                candidate,
                reuse(ReceiptCheck::NoSource),
                attribution,
            ))
        })
        .collect()
}

/// 回放结论的计数。summary 第一句与日志行读同一份，不各数一遍。按
/// [`Difference`] 穷尽匹配：差异多一种，这里不跟着添计数就编译不过，不会静默
/// 漏计，各差异之和恒为任务数。
#[derive(Default)]
struct ReplayCounts {
    same: usize,
    narrowed: usize,
    /// 覆盖未证实的任务名。
    unproven: Vec<&'static str>,
    narrowed_missed: usize,
    candidate_skipped: usize,
    current_skipped: usize,
    unfinished: usize,
    incomparable: usize,
    /// 证据不完整、不计入样本的任务数：覆盖未证实、没跑完、比不了。分组 job 的
    /// 跳过确认不了的任务算在比不了里。
    unevidenced: usize,
    /// 漏选的任务名，按任务顺序。
    missed: Vec<&'static str>,
}

impl ReplayCounts {
    fn from_rows(rows: &[Row]) -> Self {
        let mut counts = Self::default();
        for row in rows {
            match row.difference {
                Difference::Same => counts.same += 1,
                Difference::Narrowed => counts.narrowed += 1,
                Difference::CoverageUnproven => counts.unproven.push(row.name),
                Difference::NarrowedMissed => counts.narrowed_missed += 1,
                Difference::CandidateSkipped => counts.candidate_skipped += 1,
                Difference::CurrentSkipped => counts.current_skipped += 1,
                Difference::Unfinished => counts.unfinished += 1,
                Difference::Incomparable => counts.incomparable += 1,
            }
            if !row.evidenced() {
                counts.unevidenced += 1;
            }
            if row.missed() {
                counts.missed.push(row.name);
            }
        }
        counts
    }

    /// 任务数：各差异之和。
    fn tasks(&self) -> usize {
        self.same
            + self.narrowed
            + self.unproven.len()
            + self.narrowed_missed
            + self.candidate_skipped
            + self.current_skipped
            + self.unfinished
            + self.incomparable
    }

    /// 证据完整、能计入样本的任务数。
    fn evidenced(&self) -> usize {
        self.tasks() - self.unevidenced
    }
}

// ---------------------------------------------------------------------------
// summary
// ---------------------------------------------------------------------------

const TITLE: &str = "## 合并组逐任务影子回放（#1803，不改变门禁行为）";

/// 任务行连同第二张表一起渲染。生产路径在 `report_from` 里拼，这里只给用例用。
#[cfg(test)]
fn render(plan: &Plan, members: &BTreeSet<String>, observed: &Observed) -> String {
    render_rows(&replay(plan, members, observed, attribution()), observed)
}

/// 任务行的 summary。第二张表（计划任务之外的检查）要读 `observed`。
fn render_rows(rows: &[Row], observed: &Observed) -> String {
    let counts = ReplayCounts::from_rows(rows);
    // 比不了的任务按原因拆开：没执行到、部分执行、无法确认。分摊的任务里每个
    // 比不了的 job 各算一次，所以分项之和可以比比不了的任务数大。
    let kinds = ["没执行到", "部分执行", "无法确认"].map(|kind| {
        (
            kind,
            rows.iter()
                .filter(|row| row.difference == Difference::Incomparable)
                .flat_map(|row| row.current.incomparable_kinds())
                .filter(|found| *found == kind)
                .count(),
        )
    });
    let breakdown = if counts.incomparable > 0 {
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
        "{TITLE}\n\n现行执行取本次运行各 job 与步骤的结论和步骤的位置。逐任务 {} 项：一致 {}、收窄 {}、覆盖未证实 {}、候选跳过 {}（其中漏选 {}）、现行漏跑 {}、没跑完 {}、比不了 {}{breakdown}。\n\n",
        counts.tasks(),
        counts.same,
        counts.narrowed,
        counts.unproven.len(),
        counts.candidate_skipped,
        counts.missed.len(),
        counts.current_skipped,
        counts.unfinished,
        counts.incomparable,
    );
    if !counts.missed.is_empty() {
        out.push_str(&format!("⚠️ 漏选：{}。\n\n", counts.missed.join("、")));
    }
    if !counts.unproven.is_empty() {
        out.push_str(&format!(
            "覆盖未证实（候选收窄，现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里）：{}。\n\n",
            counts.unproven.join("、")
        ));
    }
    if counts.unevidenced > 0 {
        out.push_str(
            "有任务的证据不完整（覆盖未证实、没跑完、比不了，或分组 job 被跳过的原因确认不了），这次运行不计入零漏选的有效样本。\n\n",
        );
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
    let broke_at = find_job(observed, job)
        .map(|found| break_at(&found.steps))
        .unwrap_or_default();
    match (
        job_state(observed, job),
        placed_steps(observed, job, &[step]),
    ) {
        (Ok(state), Ok(steps)) => summarize(&state, &steps, broke_at),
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

/// 结论压成一行，进 job 日志。step summary 只在网页上渲染，接口与日志里都没
/// 有；按数量数样本（#1464）要能从日志里读出结论。计数与 summary 第一句同出
/// [`ReplayCounts`]；`evidenced` 是证据完整、能计入样本的任务数，等于 `tasks`
/// 才是零漏选的有效样本；`missed` 大于 0 时带上任务名。读不到现行执行时只有
/// `unavailable` 与原因，这次运行不计入样本。
fn replay_line(plan: &Plan, outcome: Result<&[Row], &str>) -> String {
    let mut out = format!(
        "queue-replay plan={}",
        if plan.full { "full" } else { "affected" }
    );
    match outcome {
        Ok(rows) => {
            let counts = ReplayCounts::from_rows(rows);
            out.push_str(&format!(
                " tasks={} same={} narrowed={} unproven={} narrowed_missed={} skipped={} current_skipped={} unfinished={} incomparable={} evidenced={} missed={}",
                counts.tasks(),
                counts.same,
                counts.narrowed,
                counts.unproven.len(),
                counts.narrowed_missed,
                counts.candidate_skipped,
                counts.current_skipped,
                counts.unfinished,
                counts.incomparable,
                counts.evidenced(),
                counts.missed.len(),
            ));
            if !counts.missed.is_empty() {
                out.push_str(&format!(" missed_tasks=\"{}\"", counts.missed.join("|")));
            }
        }
        Err(reason) => out.push_str(&unavailable(reason)),
    }
    out
}

/// 计划本身算不出来时的那一行。合并组上每次运行都要有一行结论，数样本时缺
/// 了行就按异常查，不能当成没有结论滑过去；任务表固定，任务数照报。
pub(super) fn failed_plan_line(reason: &str) -> String {
    format!("queue-replay plan=failed{}", unavailable(reason))
}

/// 没有结论的后半行：任务数照报，原因压成一行。
fn unavailable(reason: &str) -> String {
    format!(
        " tasks={} unavailable reason=\"{}\"",
        REPLAY_TASKS.len(),
        one_line(reason)
    )
}

/// 原因里的换行与连续空白压成一个空格，反斜杠与双引号转义成 `\\` 与 `\"`：
/// 结论只占一行，带引号的值能按通行写法原样解回来。
fn one_line(text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(character),
        }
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

    /// job 自己的 `if:`（不是步骤的）：从 `    if:` 行起到下一个 job 级键为止。写成别名
    /// （`if: *名字`）时取锚点那一段，读出来与字面写的同一个条件一样。
    fn job_condition(ci: &str, block: &str) -> String {
        let lines: Vec<&str> = block.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("    if:"))
            .unwrap_or_else(|| panic!("job 没有自己的条件：\n{block}"));
        let end = lines[start + 1..]
            .iter()
            .position(|line| line.starts_with("    ") && !line.starts_with("     "))
            .map_or(lines.len(), |offset| start + 1 + offset);
        let own = lines[start..end].join("\n");
        // 别名要占满整个值：`if: *名字`，后面没有别的。
        let alias = own
            .lines()
            .next()
            .and_then(|first| first.trim_start().strip_prefix("if: *"))
            .filter(|alias| !alias.is_empty() && !alias.contains(char::is_whitespace));
        let Some(alias) = alias else {
            return without_anchor(&own);
        };
        let lines: Vec<&str> = ci.lines().collect();
        let anchor = format!("&{alias}");
        let at = lines
            .iter()
            .position(|line| line.split_whitespace().any(|word| word == anchor))
            .unwrap_or_else(|| panic!("ci.yml 里没有锚点 {alias}"));
        let indent = |line: &str| line.len() - line.trim_start().len();
        let end = lines[at + 1..]
            .iter()
            .position(|line| indent(line) <= indent(lines[at]))
            .map_or(lines.len(), |offset| at + 1 + offset);
        without_anchor(&lines[at..end].join("\n"))
    }

    /// 条件的第一行带着锚点名（`if: &名字 >-`）时摘掉它，定义锚点的 job 与引用它的
    /// job 读出来一样。
    fn without_anchor(condition: &str) -> String {
        const HEAD: &str = "if: &";
        let (first, rest) = condition
            .split_once('\n')
            .map_or((condition, None), |(first, rest)| (first, Some(rest)));
        let Some(at) = first.find(HEAD) else {
            return condition.to_owned();
        };
        let name = at + HEAD.len();
        let Some(name_end) = first[name..].find(char::is_whitespace) else {
            return condition.to_owned();
        };
        let first = format!(
            "{}{}",
            &first[..at + "if: ".len()],
            first[name + name_end..].trim_start()
        );
        match rest {
            Some(rest) => format!("{first}\n{rest}"),
            None => first,
        }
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
            for job in task.jobs {
                let steps = jobs.entry(job).or_default();
                for step in task.steps {
                    if !steps.iter().any(|found| found.name == *step) {
                        steps.push(ObservedStep {
                            name: (*step).to_owned(),
                            conclusion: Some("success".to_owned()),
                        });
                    }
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

    /// 直接改 job 的结论，不动步骤。用来构造步骤结论与 job 结论对不上的观测。
    fn set_job_conclusion(observation: &mut Observed, job_name: &str, conclusion: &str) {
        let job = observation
            .jobs
            .iter_mut()
            .find(|found| found.name == job_name)
            .unwrap_or_else(|| panic!("观测里没有「{job_name}」"));
        job.conclusion = Some(conclusion.to_owned());
    }

    fn names(steps: &[&str]) -> Vec<String> {
        steps.iter().map(|step| (*step).to_owned()).collect()
    }

    /// 任务出事，每一步都有定论。
    fn failed(steps: &[&str]) -> Current {
        Current::Failed {
            steps: names(steps),
            not_run: Vec::new(),
            skipped: Vec::new(),
        }
    }

    /// 任务出事，同任务里排在后面的步骤没执行到。
    fn failed_after(steps: &[&str], not_run: &[&str]) -> Current {
        Current::Failed {
            steps: names(steps),
            not_run: names(not_run),
            skipped: Vec::new(),
        }
    }

    /// 任务被取消，同任务里排在后面的步骤没执行到。
    fn cancelled_after(steps: &[&str], not_run: &[&str]) -> Current {
        Current::Cancelled {
            steps: names(steps),
            not_run: names(not_run),
            skipped: Vec::new(),
        }
    }

    /// 一个步骤的结论；确认不了时返回原因。只在用例里直接取单步的结论，
    /// 生产路径走 `placed_steps`。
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

    /// 按给定顺序排列的几步，位置就是下标。
    fn placed(conclusions: &'static [(&'static str, &'static str)]) -> Vec<Placed<'static>> {
        conclusions
            .iter()
            .enumerate()
            .map(|(at, (name, conclusion))| Placed {
                name,
                at,
                conclusion: Some(*conclusion),
            })
            .collect()
    }

    /// 几步各在 job 步骤序列里的位置、名字与结论。
    fn placed_at(steps: &'static [(usize, &'static str, &'static str)]) -> Vec<Placed<'static>> {
        steps
            .iter()
            .map(|(at, name, conclusion)| Placed {
                name,
                at: *at,
                conclusion: Some(*conclusion),
            })
            .collect()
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

    /// 默认测试四个分组 job 的条目，结论都是成功。步骤取现行 ci.yml 的顺序：准备、
    /// 测试、统计，然后收尾；`marker` 是「Skip heavy Rust checks for non-Rust paths」
    /// 那一步，只有 rest 组有，排在统计之后。
    fn group_jobs(
        mut steps: Vec<(&'static str, &'static str)>,
        marker: (&'static str, &'static str),
    ) -> Vec<JobSpec<'static>> {
        steps.pop().expect("最后一步是收尾");
        TEST_GROUPS
            .iter()
            .enumerate()
            .map(|(index, &job)| {
                let mut own = steps.clone();
                if index + 1 == TEST_GROUPS.len() {
                    own.push(marker);
                }
                own.push(("Complete job", "success"));
                let steps: &[StepSpec<'static>] = own.leak();
                (job, "success", steps)
            })
            .collect()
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
        let lints: Vec<(&str, &str)> = [("Set up job", "success")]
            .into_iter()
            .chain(SKIPPED.iter().copied())
            .chain([
                ("Check formatting", "skipped"),
                ("Check clippy lints", "skipped"),
                ("Run workspace doctests", "skipped"),
                ("Check Bevy native example lints", "skipped"),
                ("Check clippy lints with all features", "skipped"),
                ("Show sccache statistics", "skipped"),
                ("Complete job", "success"),
            ])
            .collect();
        let groups = group_jobs(
            [("Set up job", "success")]
                .into_iter()
                .chain(SKIPPED.iter().copied())
                .chain([
                    ("Run workspace tests", "skipped"),
                    ("Show sccache statistics", "skipped"),
                    ("Complete job", "success"),
                ])
                .collect(),
            ("Skip heavy Rust checks for non-Rust paths", "success"),
        );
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
        let mut all: Vec<JobSpec<'_>> = vec![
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
            (LINTS, "success", &lints),
            (FEATURES, "skipped", &[]),
            (EVIDENCE, "success", &evidence),
            (PLACEMENT, "success", &placement),
            (URBAN, "success", &urban),
            (
                WEB_DEMO,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Checkout", "skipped"),
                    ("Set up Rust toolchain", "skipped"),
                    ("Cache Rust dependencies", "skipped"),
                    ("Check wasm32 lints", "skipped"),
                    ("Build and verify web demo", "skipped"),
                    (
                        "Skip web demo checks when the demo is not affected",
                        "success",
                    ),
                    ("Complete job", "success"),
                ],
            ),
            (
                SITE,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Checkout", "skipped"),
                    ("Build and verify site", "skipped"),
                    ("Skip site checks when the site is not affected", "success"),
                    ("Complete job", "success"),
                ],
            ),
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
        ];
        all.extend(groups);
        observed(&all)
    }

    /// 合并组运行 45953789580 的形状，按静态检查分到独立 job 之后的写法：lint job
    /// 的 Clippy、特性检查的执行证据 lint、placement 的 lint 与 Wire 审计失败，排在
    /// 它们后面的步骤都被带过。Clippy 出事不再带过默认检查，workspace 测试照常跑完；
    /// 证据、urban 与首页演示三个 job 成功。步骤名与顺序取现行 ci.yml 的。
    fn clippy_failure_run() -> Observed {
        const READY: &[(&str, &str)] = &[
            ("Set up job", "success"),
            ("Checkout", "success"),
            ("Set up Rust toolchain", "success"),
            ("Cache Rust dependencies", "success"),
            ("Configure sccache", "success"),
        ];
        let lints: Vec<(&str, &str)> = READY
            .iter()
            .copied()
            .chain([
                ("Check formatting", "success"),
                ("Check clippy lints", "failure"),
                ("Run workspace doctests", "skipped"),
                ("Check Bevy native example lints", "skipped"),
                ("Check clippy lints with all features", "skipped"),
                ("Show sccache statistics", "success"),
                ("Complete job", "success"),
            ])
            .collect();
        let groups = group_jobs(
            READY
                .iter()
                .copied()
                .chain([
                    ("Run workspace tests", "success"),
                    ("Show sccache statistics", "success"),
                    ("Complete job", "success"),
                ])
                .collect(),
            ("Skip heavy Rust checks for non-Rust paths", "skipped"),
        );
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
        let mut all: Vec<JobSpec<'_>> = vec![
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
            (LINTS, "failure", &lints),
            (FEATURES, "failure", &features),
            (EVIDENCE, "success", &evidence),
            (PLACEMENT, "failure", &placement),
            (URBAN, "success", &urban),
            (
                WEB_DEMO,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Checkout", "success"),
                    ("Set up Rust toolchain", "success"),
                    ("Cache Rust dependencies", "success"),
                    ("Check wasm32 lints", "success"),
                    ("Build and verify web demo", "success"),
                    (
                        "Skip web demo checks when the demo is not affected",
                        "skipped",
                    ),
                    ("Complete job", "success"),
                ],
            ),
            (
                SITE,
                "success",
                &[
                    ("Set up job", "success"),
                    ("Checkout", "success"),
                    ("Build and verify site", "success"),
                    ("Skip site checks when the site is not affected", "skipped"),
                    ("Complete job", "success"),
                ],
            ),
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
        ];
        all.extend(groups);
        observed(&all)
    }

    /// 全特性 Clippy 失败的运行：在 Clippy 失败的那次运行上，让 Clippy 与 doctest
    /// 都成功，只有 lint job 里排在最后的全特性 Clippy 失败。Bevy 那一步排在它前面，
    /// 仍然被跳过；默认检查的 workspace 测试本来就成功。
    fn all_features_clippy_failure_run() -> Observed {
        let mut observation = clippy_failure_run();
        for step in ["Check clippy lints", "Run workspace doctests"] {
            set_step(&mut observation, LINTS, step, "success");
        }
        set_step(
            &mut observation,
            LINTS,
            "Check clippy lints with all features",
            "failure",
        );
        observation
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
            for job in task.jobs {
                let steps = step_names(&ci, &job_block(&ci, job));
                for step in task.steps {
                    assert!(
                        steps.iter().any(|found| found == step),
                        "{job} 里没有步骤 {step}"
                    );
                }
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
        let heavy = TEST_GROUPS.iter().copied().chain([
            LINTS, FEATURES, EVIDENCE, PLACEMENT, URBAN, WEB_DEMO, SITE, WIRE,
        ]);
        for job in heavy {
            let rest = beyond_path_detection(&job_condition(&ci, &job_block(&ci, job)));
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
        // 别名写的条件按锚点那一段读，与字面写的同一个条件得出同样的结论。
        let aliased = "\
  anchor:
    name: Anchor
    if: &shared-condition >-
      ${{ !cancelled() &&
          (github.event_name != 'pull_request' || needs.pr-plan.result == 'success') }}
  alias:
    name: Alias
    if: *shared-condition
  last:
    name: Last
";
        let resolved = job_condition(aliased, &job_block(aliased, "Alias"));
        assert_eq!(
            resolved,
            "    if: >-\n      ${{ !cancelled() &&\n          (github.event_name != 'pull_request' || needs.pr-plan.result == 'success') }}"
        );
        assert!(beyond_path_detection(&resolved).is_empty());
        // 拒绝用例：锚点里读了别的东西，经别名引用的 job 同样剩下来。
        let reading_more =
            aliased.replace("!cancelled() &&", "!cancelled() && vars.SKIP == 'true' &&");
        let resolved = job_condition(&reading_more, &job_block(&reading_more, "Alias"));
        assert_eq!(beyond_path_detection(&resolved), "vars.SKIP");
    }

    #[test]
    #[should_panic(expected = "ci.yml 里没有锚点")]
    fn a_condition_alias_without_an_anchor_is_not_read_as_empty() {
        let dangling = "  a:\n    name: A\n    if: *nowhere\n";
        let resolved = job_condition(dangling, &job_block(dangling, "A"));
        assert!(beyond_path_detection(&resolved).is_empty());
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
            assert_eq!(alike(&row.current), Current::Executed, "{}", row.name);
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
            // 分摊到几个 job 的任务：每个 job 里那一步的命令都要与登记对得上。
            for job in task.jobs {
                let block = job_block(&ci, job);
                let commands: Vec<String> = task
                    .steps
                    .iter()
                    .map(|step| step_run(&block, step))
                    .collect();
                let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
                assert_eq!(
                    scope_error(task.scope, definition.note, &commands),
                    None,
                    "{}（{job}）",
                    task.name
                );
            }
        }
        // 只有 Wire 审计登记为扫描整个 workspace；默认测试的命令今天就把选中的
        // 包传进去，按包的任务登记为按包裁剪。
        let whole: Vec<&str> = REPLAY_TASKS
            .iter()
            .filter(|task| task.scope == Scope::WholeWorkspace)
            .map(|task| task.name)
            .collect();
        assert_eq!(whole, ["wire-audit"]);
        for job in TEST_GROUPS {
            let defaults = job_block(&ci, job);
            assert!(step_run(&defaults, "Run workspace tests").contains("\"$WORKSPACE_PACKAGES\""));
        }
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
                .any(|task| task.name == name && task.jobs == [FEATURES])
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
                alike(&row.current),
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

        // 有结论的任务照常单列：出事的那一步就是任务的步骤；两步骤的任务里
        // 排在它后面的那一步记为没执行到。
        for (name, expected) in [
            (
                "clippy-default",
                failed_after(
                    &["Check clippy lints"],
                    &["Check clippy lints with all features"],
                ),
            ),
            (
                "clippy-execution-evidence",
                failed(&["Check execution evidence lints"]),
            ),
            (
                "placement-fixtures",
                failed_after(
                    &["Check placement fixture lints"],
                    &["Run placement fixture tests"],
                ),
            ),
            (
                "wire-audit",
                failed_after(
                    &["Check wire toolchain audit"],
                    &["Check runtime architecture"],
                ),
            ),
        ] {
            assert_eq!(row(&rows, name).current, expected, "{name}");
        }
        // 被带过的步骤不是路径门跳过，而是没执行到；记下 job 在哪一步出的事。
        // 接口里它们与非 Rust 合并组上被跳过的步骤形状相同，见上一个用例。
        // Clippy 与 workspace 测试已经不在同一个 job 里，后者不再被它带过。
        for (name, broke) in [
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
            assert!(
                !row.current.ran() && !row.missed() && !row.evidenced(),
                "{name}"
            );
        }
        // 成功 job 里的任务不受别的 job 失败的影响。
        for name in [
            "test-default",
            "test-urban-evidence",
            "test-corridor-smoke",
            "test-urban-adapter",
        ] {
            let row = row(&rows, name);
            assert_eq!(alike(&row.current), Current::Executed, "{name}");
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
            "逐任务 {} 项：一致 0、收窄 0、覆盖未证实 1、候选跳过 9（其中漏选 3）、现行漏跑 0、没跑完 0、比不了 5（没执行到 5、部分执行 0、无法确认 0）。",
            TASKS.len()
        )));
        assert!(
            text.contains("⚠️ 漏选：clippy-execution-evidence、placement-fixtures、wire-audit。")
        );
        assert!(text.contains(
            "覆盖未证实（候选收窄，现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里）：clippy-default。"
        ));
        assert!(text.contains("这次运行不计入零漏选的有效样本"));
        // 日志行报同一次运行的同一批数：三个漏选连任务名一起报。
        assert_eq!(
            replay_line(&plan(false, selected), Ok(&rows)),
            format!(
                "queue-replay plan=affected tasks={} same=0 narrowed=0 unproven=1 narrowed_missed=0 skipped=9 current_skipped=0 unfinished=0 incomparable=5 evidenced={} missed=3 missed_tasks=\"clippy-execution-evidence|placement-fixtures|wire-audit\"",
                TASKS.len(),
                TASKS.len() - 6
            )
        );
        assert!(text.contains("| `test-default` | 执行成功 |"));
        assert!(text.contains(
            "| `clippy-default` | 失败：Check clippy lints（Check clippy lints with all features 没执行到） |"
        ));
    }

    #[test]
    fn a_gate_skip_before_a_later_failure_is_not_blamed_on_that_failure() {
        // 评审给的情形：默认检查里 Bevy 那一步先因自己的路径门跳过，排在最后的
        // 全特性 Clippy 才失败。后一步解释不了前一步的跳过。
        let observation = all_features_clippy_failure_run();
        let bevy_selected: &[(&str, &[&str])] = &[("compile-bevy-examples", &["laneflow-bevy"])];
        let rows = replay(
            &plan(false, bevy_selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let bevy = row(&rows, "compile-bevy-examples");
        assert_eq!(
            bevy.current,
            Current::GateSkipped { whole_job: false },
            "job 走到过这一步，跳过只能是它自己的条件"
        );
        assert_eq!(bevy.candidate, Candidate::Full);
        assert_eq!(bevy.difference, Difference::CurrentSkipped);
        assert_eq!(bevy.difference_text(), "现行漏跑：路径门没跑，候选要选");
        // 候选也不选它：两边都不跑，是一致。
        let rows = replay(
            &plan(false, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        assert_eq!(
            row(&rows, "compile-bevy-examples").difference,
            Difference::Same
        );
        // 同一个 job 里别的任务：排在出事那一步之前、执行了的步骤有定论。任务
        // 自己的每一步都有结论时照常比较，全量对全量记一致。
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let clippy = row(&rows, "clippy-default");
        assert_eq!(
            clippy.current,
            failed(&["Check clippy lints with all features"])
        );
        assert!(!clippy.current.incomplete());
        assert_eq!(clippy.difference, Difference::Same);
        assert_eq!(clippy.difference_text(), "一致：全量");
        for name in ["test-default", "test-doctest"] {
            assert_eq!(
                alike(&row(&rows, name).current),
                Current::Executed,
                "{name}"
            );
        }
        // 特性检查那边的失败与它无关，照旧。
        assert_eq!(
            row(&rows, "clippy-execution-evidence").difference,
            Difference::Same
        );
    }

    #[test]
    fn a_task_that_broke_before_finishing_is_not_a_full_match() {
        // 同一任务第一步出事、第二步被带过：出事的那一步有定论，没执行到的那
        // 一步不算，不能因为候选也是全量就记成「一致：全量」。
        let observation = clippy_failure_run();
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        for (name, broke, not_run) in [
            (
                "clippy-default",
                "Check clippy lints",
                "Check clippy lints with all features",
            ),
            (
                "placement-fixtures",
                "Check placement fixture lints",
                "Run placement fixture tests",
            ),
            (
                "wire-audit",
                "Check wire toolchain audit",
                "Check runtime architecture",
            ),
        ] {
            let row = row(&rows, name);
            assert_eq!(row.current, failed_after(&[broke], &[not_run]), "{name}");
            assert_eq!(
                row.current.text(),
                format!("失败：{broke}（{not_run} 没执行到）")
            );
            assert!(row.current.incomplete() && row.current.broke(), "{name}");
            assert_eq!(row.candidate, Candidate::Full, "{name}");
            assert_eq!(row.difference, Difference::Unfinished, "{name}");
            assert_eq!(
                row.difference_text(),
                "现行执行失败后没跑完：出事的步骤有定论，后面的步骤没执行到，不记作全量一致",
                "{name}"
            );
            assert!(!row.evidenced() && !row.missed(), "{name}");
        }
        // 同形的通过用例：只有一步的任务出了事，那一步就是它的全部，有定论。
        let evidence = row(&rows, "clippy-execution-evidence");
        assert_eq!(
            evidence.current,
            failed(&["Check execution evidence lints"])
        );
        assert!(!evidence.current.incomplete());
        assert_eq!(evidence.difference, Difference::Same);
        assert_eq!(evidence.difference_text(), "一致：全量");
        assert!(evidence.evidenced());

        // 整项被候选省掉时，出事的那一步仍记漏选；只选一部分时是覆盖未证实。
        let narrowed: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let rows = replay(
            &plan(false, narrowed),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        assert_eq!(
            row(&rows, "clippy-default").difference,
            Difference::CoverageUnproven
        );
        for name in ["placement-fixtures", "wire-audit"] {
            let row = row(&rows, name);
            assert_eq!(row.difference, Difference::CandidateSkipped, "{name}");
            assert!(row.missed(), "{name}");
            assert_eq!(
                row.difference_text(),
                "候选跳过，而现行执行没有成功：漏选",
                "{name}"
            );
        }

        // summary：单列没跑完，不计入零漏选的有效样本，不报漏选。
        let text = render(&plan(true, &[]), &members(), &observation);
        assert!(text.contains(&format!(
            "逐任务 {} 项：一致 7、收窄 0、覆盖未证实 0、候选跳过 0（其中漏选 0）、现行漏跑 0、没跑完 3、比不了 5（没执行到 5、部分执行 0、无法确认 0）。",
            TASKS.len()
        )));
        assert!(text.contains("这次运行不计入零漏选的有效样本"));
        assert!(!text.contains("⚠️"));
        assert!(text.contains(
            "| `wire-audit` | 失败：Check wire toolchain audit（Check runtime architecture 没执行到） | 全量 | 不复用：没有回执来源 | 现行执行失败后没跑完：出事的步骤有定论，后面的步骤没执行到，不记作全量一致 |"
        ));
        // 取消同理。
        let mut cancelled_run = all_successful();
        set_step(
            &mut cancelled_run,
            WIRE,
            "Check wire toolchain audit",
            "cancelled",
        );
        set_step(
            &mut cancelled_run,
            WIRE,
            "Check runtime architecture",
            "skipped",
        );
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &cancelled_run,
            Attribution::Unknown,
        );
        let wire = row(&rows, "wire-audit");
        assert_eq!(
            wire.current,
            cancelled_after(
                &["Check wire toolchain audit"],
                &["Check runtime architecture"],
            )
        );
        assert_eq!(
            wire.current.text(),
            "取消：Check wire toolchain audit（Check runtime architecture 没执行到）"
        );
        assert_eq!(wire.difference, Difference::Unfinished);
        assert_eq!(
            wire.difference_text(),
            "现行执行取消后没跑完：出事的步骤有定论，后面的步骤没执行到，不记作全量一致"
        );
    }

    #[test]
    fn when_the_broken_step_cannot_be_found_skips_in_that_job_are_unconfirmed() {
        // job 的结论是失败，步骤结论里却找不到出事的那一步：这些跳过是不是被
        // 它带过的，确认不了，不猜成路径门跳过，也不猜成没执行到。
        let mut observation = all_features_clippy_failure_run();
        set_step(
            &mut observation,
            LINTS,
            "Check clippy lints with all features",
            "skipped",
        );
        set_job_conclusion(&mut observation, LINTS, "failure");
        let bevy_selected: &[(&str, &[&str])] = &[("compile-bevy-examples", &["laneflow-bevy"])];
        let rows = replay(
            &plan(false, bevy_selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let bevy = row(&rows, "compile-bevy-examples");
        assert!(matches!(
            &bevy.current,
            Current::Unknown(reason) if reason.contains("找不到出事的那一步")
        ));
        assert_eq!(bevy.difference, Difference::Incomparable);
        assert!(!bevy.evidenced());
        // 有结论的步骤不受影响；一步成功一步被跳过的任务，跳过的来历说不清，
        // 是部分执行。
        assert_eq!(
            alike(&row(&rows, "test-default").current),
            Current::Executed
        );
        let clippy = row(&rows, "clippy-default");
        assert_eq!(
            clippy.current,
            Current::Partial {
                ran: names(&["Check clippy lints"]),
                skipped: names(&["Check clippy lints with all features"]),
            }
        );
        assert_eq!(clippy.difference, Difference::Incomparable);

        // 同一个 job 里有两步出事时，以最先出事的为准：排在它后面的 doctest
        // 是被带过的；任务自己的两步都出了事，两步都有定论。
        let mut failed_run = all_features_clippy_failure_run();
        set_step(&mut failed_run, LINTS, "Check clippy lints", "failure");
        set_step(&mut failed_run, LINTS, "Run workspace doctests", "skipped");
        // 仍有一处失败（全特性 Clippy），出事的位置找得到：Clippy 那一步先出事，
        // 排在它后面的 doctest 是被带过的。workspace 测试在另一个 job 里，照常成功。
        let rows = replay(
            &plan(true, &[]),
            &members(),
            &failed_run,
            Attribution::Unknown,
        );
        assert_eq!(
            row(&rows, "test-doctest").current,
            Current::NotRun("job 在「Check clippy lints」失败".to_owned())
        );
        assert_eq!(
            alike(&row(&rows, "test-default").current),
            Current::Executed
        );
        assert_eq!(
            row(&rows, "clippy-default").current,
            failed(&["Check clippy lints", "Check clippy lints with all features"])
        );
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
        assert!(text.contains("没跑完 0、比不了 1（没执行到 0、部分执行 1、无法确认 0）"));
        assert!(text.contains("这次运行不计入零漏选的有效样本"));
    }

    #[test]
    fn review_1839_unreached_group_cannot_be_a_complete_sample() {
        let mut observed = all_successful();
        let test = "Run workspace tests";
        set_step(&mut observed, TEST_GROUPS[0], test, "failure");
        let converter = observed
            .jobs
            .iter_mut()
            .find(|job| job.name == TEST_GROUPS[1])
            .unwrap();
        converter.steps.insert(
            0,
            ObservedStep {
                name: "Set up Rust toolchain".to_owned(),
                conclusion: Some("failure".to_owned()),
            },
        );
        set_step(&mut observed, TEST_GROUPS[1], test, "skipped");
        let full = plan(true, &[]);
        let rows = replay(&full, &members(), &observed, attribution());
        let default = row(&rows, "test-default");
        assert!(!default.evidenced(), "{}", replay_line(&full, Ok(&rows)));
    }

    #[test]
    fn review_1839_an_unobserved_group_must_not_erase_a_known_miss() {
        let mut observed = all_successful();
        set_step(
            &mut observed,
            TEST_GROUPS[0],
            "Run workspace tests",
            "failure",
        );
        observed.jobs.retain(|job| job.name != TEST_GROUPS[1]);
        let skip = plan(false, &[]);
        let rows = replay(&skip, &members(), &observed, attribution());
        let default = row(&rows, "test-default");
        assert!(default.missed(), "{}", replay_line(&skip, Ok(&rows)));
        assert!(!default.evidenced());
    }

    #[test]
    fn review_1839_mixed_group_misses_are_independent_of_group_order() {
        let skip = plan(false, &[]);
        let outcomes = [0, 3].map(|bad| {
            let mut observed = all_successful();
            set_step(
                &mut observed,
                TEST_GROUPS[bad],
                "Run workspace tests",
                "failure",
            );
            set_step(
                &mut observed,
                TEST_GROUPS[1],
                "Run workspace tests",
                "skipped",
            );
            let rows = replay(&skip, &members(), &observed, attribution());
            row(&rows, "test-default").missed()
        });
        assert_eq!(outcomes, [true, true]);
    }

    /// 分摊任务的结论：每个 job 的结论都原样留着，说得出是哪个 job 出的事、哪个
    /// job 没执行到或确认不了；几组说法完全相同时展示只写那一个结论。
    #[test]
    fn a_task_shared_by_several_jobs_keeps_what_each_job_said() {
        let task = REPLAY_TASKS
            .iter()
            .find(|task| task.name == "test-default")
            .expect("回放任务里有默认测试");
        let step: &'static str = "Run workspace tests";
        let without = |job: &str, observation: &mut Observed| {
            observation.jobs.retain(|found| found.name != job);
        };

        // 四组都成功：每个 job 一份说法，展示时并成一句。
        let current = task_current(&all_successful(), task);
        assert_eq!(
            current,
            shared(&[
                (TEST_GROUPS[0], Current::Executed),
                (TEST_GROUPS[1], Current::Executed),
                (TEST_GROUPS[2], Current::Executed),
                (TEST_GROUPS[3], Current::Executed),
            ])
        );
        assert_eq!(current.text(), "执行成功");

        // 两组各自失败：两个 job 的失败都留着。
        let mut observation = all_successful();
        for job in [TEST_GROUPS[0], TEST_GROUPS[2]] {
            set_step(&mut observation, job, step, "failure");
        }
        let current = task_current(&observation, task);
        assert_eq!(
            current,
            shared(&[
                (TEST_GROUPS[0], failed(&[step])),
                (TEST_GROUPS[1], Current::Executed),
                (TEST_GROUPS[2], failed(&[step])),
                (TEST_GROUPS[3], Current::Executed),
            ])
        );
        assert_eq!(
            current.text(),
            "失败：Run workspace tests（Rust default tests (runtime)、Rust default tests (compiler)）；\
             执行成功（Rust default tests (converter)、Rust default tests (rest)）"
        );

        // 一组失败、一组被取消：各说各的，失败排前。
        let mut observation = all_successful();
        set_step(&mut observation, TEST_GROUPS[0], step, "failure");
        set_step(&mut observation, TEST_GROUPS[1], step, "cancelled");
        assert_eq!(
            task_current(&observation, task).text(),
            "失败：Run workspace tests（Rust default tests (runtime)）；\
             取消：Run workspace tests（Rust default tests (converter)）；\
             执行成功（Rust default tests (compiler)、Rust default tests (rest)）"
        );

        // job 清单里缺一组：这一组确认不了，原因带着 job 名；其余三组的成功不把它
        // 算成执行成功。
        let mut observation = all_successful();
        without(TEST_GROUPS[3], &mut observation);
        assert_eq!(
            task_current(&observation, task),
            shared(&[
                (TEST_GROUPS[0], Current::Executed),
                (TEST_GROUPS[1], Current::Executed),
                (TEST_GROUPS[2], Current::Executed),
                (
                    TEST_GROUPS[3],
                    Current::Unknown("本次运行没有「Rust default tests (rest)」job".to_owned()),
                ),
            ])
        );

        // 一组的测试步骤被跳过、其余三组执行成功：跳过的那一组留着自己的说法。
        let mut observation = all_successful();
        set_step(&mut observation, TEST_GROUPS[1], step, "skipped");
        assert_eq!(
            task_current(&observation, task),
            shared(&[
                (TEST_GROUPS[0], Current::Executed),
                (TEST_GROUPS[1], Current::GateSkipped { whole_job: false }),
                (TEST_GROUPS[2], Current::Executed),
                (TEST_GROUPS[3], Current::Executed),
            ])
        );
        // 四组都跳过：任务被路径门跳过；每个 job 一份说法，展示也只写结论。
        let current = task_current(&non_rust_run(), task);
        assert_eq!(
            current,
            shared(&[
                (TEST_GROUPS[0], Current::GateSkipped { whole_job: false }),
                (TEST_GROUPS[1], Current::GateSkipped { whole_job: false }),
                (TEST_GROUPS[2], Current::GateSkipped { whole_job: false }),
                (TEST_GROUPS[3], Current::GateSkipped { whole_job: false }),
            ])
        );
        assert_eq!(current.text(), "跳过：步骤条件不成立");

        // 一组在准备阶段出事，测试步骤没执行到：任务没执行到，说得出是哪一组。
        let fell_over = [("Set up Rust toolchain", "failure"), (step, "skipped")];
        let fine = [("Set up Rust toolchain", "success"), (step, "success")];
        let observation = observed(&[
            (TEST_GROUPS[0], "failure", &fell_over),
            (TEST_GROUPS[1], "success", &fine),
            (TEST_GROUPS[2], "success", &fine),
            (TEST_GROUPS[3], "success", &fine),
        ]);
        assert_eq!(
            task_current(&observation, task),
            shared(&[
                (
                    TEST_GROUPS[0],
                    Current::NotRun("job 在「Set up Rust toolchain」失败".to_owned()),
                ),
                (TEST_GROUPS[1], Current::Executed),
                (TEST_GROUPS[2], Current::Executed),
                (TEST_GROUPS[3], Current::Executed),
            ])
        );
        assert_eq!(
            task_current(&observation, task).text(),
            "没执行到：job 在「Set up Rust toolchain」失败（Rust default tests (runtime)）；\
             执行成功（Rust default tests (converter)、Rust default tests (compiler)、\
             Rust default tests (rest)）"
        );
    }

    /// 分摊任务的结论：每个 job 一份。
    fn shared(each: &[(&str, Current)]) -> Current {
        Current::Shared(
            each.iter()
                .map(|(job, current)| Share {
                    job: (*job).to_owned(),
                    current: current.clone(),
                })
                .collect(),
        )
    }

    /// 断言用：分摊任务几组说法完全相同时，把它压成那一个结论，好与单个结论比较。
    fn alike(current: &Current) -> Current {
        match current {
            Current::Shared(groups)
                if groups
                    .windows(2)
                    .all(|pair| pair[0].current == pair[1].current) =>
            {
                groups[0].current.clone()
            }
            _ => current.clone(),
        }
    }

    /// 一个分组 job 的处境，用例按名字取。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum GroupState {
        /// 测试步骤成功。
        Ran,
        /// 测试步骤失败。
        Failed,
        /// 测试步骤超时，job 的结论也是超时。
        TimedOut,
        /// 测试步骤被取消。
        Cancelled,
        /// 测试步骤被条件跳过，job 成功结束。
        StepSkipped,
        /// 整个 job 没被路径门选中。
        JobSkipped,
        /// 准备步骤出事，测试步骤被带过：失败、超时、取消。
        PrepFailed,
        PrepTimedOut,
        PrepCancelled,
        /// job 清单里没有这个 job。
        Missing,
        /// job 还没结束。
        Running,
    }

    const TEST_STEP: &str = "Run workspace tests";
    const PREP: &str = "Set up Rust toolchain";

    /// 没有定论的处境：测试没执行到，或确认不了。
    const UNJUDGED: &[GroupState] = &[
        GroupState::PrepFailed,
        GroupState::PrepTimedOut,
        GroupState::PrepCancelled,
        GroupState::Missing,
        GroupState::Running,
    ];

    /// 一份四个分组 job 都成功的观测，路径检测也成功。
    fn groups_successful() -> Observed {
        let mut observation = all_successful();
        observation.jobs.push(ObservedJob {
            name: CHANGES.to_owned(),
            status: Some("completed".to_owned()),
            conclusion: Some("success".to_owned()),
            steps: Vec::new(),
        });
        observation
    }

    /// 把一个分组 job 换成给定的处境。
    fn group_in(observation: &mut Observed, job: &str, state: GroupState) {
        let test = |observation: &mut Observed, conclusion: &str| {
            set_step(observation, job, TEST_STEP, conclusion)
        };
        let replace = |observation: &mut Observed, status: &str, conclusion: Option<&str>| {
            let found = observation
                .jobs
                .iter_mut()
                .find(|found| found.name == job)
                .expect("观测里有分组 job");
            found.status = Some(status.to_owned());
            found.conclusion = conclusion.map(str::to_owned);
        };
        // 准备步骤插在最前面，出事之后测试步骤被带过。
        let prep = |observation: &mut Observed, conclusion: &str| {
            let found = observation
                .jobs
                .iter_mut()
                .find(|found| found.name == job)
                .expect("观测里有分组 job");
            found.steps.insert(
                0,
                ObservedStep {
                    name: PREP.to_owned(),
                    conclusion: Some(conclusion.to_owned()),
                },
            );
            found.conclusion = Some(conclusion.to_owned());
            test(observation, "skipped");
            set_job_conclusion(observation, job, conclusion);
        };
        match state {
            GroupState::Ran => {}
            GroupState::Failed => test(observation, "failure"),
            GroupState::TimedOut => {
                test(observation, "timed_out");
                set_job_conclusion(observation, job, "timed_out");
            }
            GroupState::Cancelled => test(observation, "cancelled"),
            GroupState::StepSkipped => test(observation, "skipped"),
            GroupState::JobSkipped => {
                let found = observation
                    .jobs
                    .iter_mut()
                    .find(|found| found.name == job)
                    .expect("观测里有分组 job");
                found.steps.clear();
                found.conclusion = Some("skipped".to_owned());
            }
            GroupState::PrepFailed => prep(observation, "failure"),
            GroupState::PrepTimedOut => prep(observation, "timed_out"),
            GroupState::PrepCancelled => prep(observation, "cancelled"),
            GroupState::Missing => {
                observation.jobs.retain(|found| found.name != job);
            }
            GroupState::Running => {
                replace(observation, "in_progress", None);
                observation
                    .jobs
                    .iter_mut()
                    .find(|found| found.name == job)
                    .expect("观测里有分组 job")
                    .steps[0]
                    .conclusion = None;
            }
        }
    }

    /// 四个分组 job 都成功、其中几组换成给定处境的观测。
    fn groups_in(states: &[(&str, GroupState)]) -> Observed {
        let mut observation = groups_successful();
        for (job, state) in states {
            group_in(&mut observation, job, *state);
        }
        observation
    }

    /// 默认测试任务的候选选测，三种各取其一：全量、不选、只选一个包。
    fn candidates() -> [Candidate; 3] {
        [
            Candidate::Full,
            Candidate::NotSelected,
            Candidate::Narrowed(vec!["laneflow-runtime".to_owned()]),
        ]
    }

    /// 默认测试任务在给定观测与候选下的回放行。
    fn group_row(observation: &Observed, candidate: &Candidate, attribution: Attribution) -> Row {
        let task = REPLAY_TASKS
            .iter()
            .find(|task| task.name == "test-default")
            .expect("回放任务里有默认测试");
        Row::new(
            task.name,
            task_current(observation, task),
            candidate.clone(),
            reuse(ReceiptCheck::NoSource),
            attribution,
        )
    }

    /// 四个 job 的全部排列。
    fn orders(jobs: &[&'static str]) -> Vec<Vec<&'static str>> {
        let mut all = Vec::new();
        for first in 0..4 {
            for second in 0..4 {
                for third in 0..4 {
                    for fourth in 0..4 {
                        let picked = [first, second, third, fourth];
                        if picked.iter().collect::<BTreeSet<_>>().len() == 4 {
                            all.push(vec![jobs[first], jobs[second], jobs[third], jobs[fourth]]);
                        }
                    }
                }
            }
        }
        all
    }

    /// 一个分组 job 出状况、其余三组成功时，任务的结论看这一组的处境：候选全量、
    /// 候选不选、候选只选一个包各是什么。
    #[test]
    fn one_group_in_trouble_decides_the_task_by_what_it_did() {
        use Difference::{CandidateSkipped, CoverageUnproven, Incomparable, Narrowed, Same};
        use GroupState::*;
        type Verdict = (Difference, bool, bool);
        let cases: &[(GroupState, Verdict, Verdict, Verdict)] = &[
            // 处境、候选全量、候选不选、候选只选一个包；每格是差异、漏选、证据完整。
            // 被跳过的两种与其后五种都没有确认的失败，所以不是漏选；候选不选时其余
            // 三组跑了，任务仍记作候选跳过。被跳过的两种与其余三组执行成功对不上：
            // 四组共用同一个执行条件，这种记录确认不了，证据不完整。
            (
                Ran,
                (Same, false, true),
                (CandidateSkipped, false, true),
                (Narrowed, false, true),
            ),
            (
                Failed,
                (Same, false, true),
                (CandidateSkipped, true, true),
                (CoverageUnproven, false, false),
            ),
            (
                TimedOut,
                (Same, false, true),
                (CandidateSkipped, true, true),
                (CoverageUnproven, false, false),
            ),
            (
                Cancelled,
                (Same, false, true),
                (CandidateSkipped, true, true),
                (CoverageUnproven, false, false),
            ),
            (
                StepSkipped,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
            (
                JobSkipped,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
            (
                PrepFailed,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
            (
                PrepTimedOut,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
            (
                PrepCancelled,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
            (
                Missing,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
            (
                Running,
                (Incomparable, false, false),
                (CandidateSkipped, false, false),
                (Incomparable, false, false),
            ),
        ];
        let mut checked = 0;
        for (state, full, skipped, narrowed) in cases {
            let observation = groups_in(&[(TEST_GROUPS[1], *state)]);
            for (candidate, expected) in candidates().into_iter().zip([full, skipped, narrowed]) {
                let row = group_row(&observation, &candidate, Attribution::Unknown);
                assert_eq!(
                    (row.difference, row.missed(), row.evidenced()),
                    *expected,
                    "{state:?}，候选 {candidate:?}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, cases.len() * 3);
    }

    /// 两组各有状况时漏选与证据完整性分别得出。候选不选默认测试：有一组确认了
    /// 失败、超时或取消，漏选就已确认，另一组没有定论不改变它；证据完不完整只看
    /// 有没有哪一组没有定论。另一组被路径门跳过时与出事的那组对不上：漏选照报，
    /// 证据不完整。
    #[test]
    fn a_confirmed_failure_is_a_miss_whatever_the_other_groups_say() {
        use GroupState::{Cancelled, Failed, JobSkipped, StepSkipped, TimedOut};
        let decided = [
            GroupState::Ran,
            GroupState::Failed,
            GroupState::TimedOut,
            GroupState::Cancelled,
        ];
        for broke in [Failed, TimedOut, Cancelled] {
            for other in UNJUDGED {
                let observation = groups_in(&[(TEST_GROUPS[0], broke), (TEST_GROUPS[2], *other)]);
                let row = group_row(&observation, &Candidate::NotSelected, Attribution::Unknown);
                assert_eq!(
                    row.difference,
                    Difference::CandidateSkipped,
                    "{broke:?} 与 {other:?}"
                );
                assert!(row.missed(), "{broke:?} 与 {other:?}");
                assert!(!row.evidenced(), "{broke:?} 与 {other:?}");
            }
            for other in decided {
                let observation = groups_in(&[(TEST_GROUPS[0], broke), (TEST_GROUPS[2], other)]);
                let row = group_row(&observation, &Candidate::NotSelected, Attribution::Unknown);
                assert!(row.missed() && row.evidenced(), "{broke:?} 与 {other:?}");
            }
            for skipped in [StepSkipped, JobSkipped] {
                let observation = groups_in(&[(TEST_GROUPS[0], broke), (TEST_GROUPS[2], skipped)]);
                let row = group_row(&observation, &Candidate::NotSelected, Attribution::Unknown);
                assert_eq!(
                    row.difference,
                    Difference::CandidateSkipped,
                    "{broke:?} 与 {skipped:?}"
                );
                assert!(row.missed() && !row.evidenced(), "{broke:?} 与 {skipped:?}");
                assert_eq!(
                    row.difference_text(),
                    format!(
                        "候选跳过，而现行执行没有成功：漏选；Rust default tests (compiler) {}，\
                         确认不了这次记录，不计入样本",
                        skip_of(skipped).note()
                    ),
                    "{broke:?} 与 {skipped:?}"
                );
            }
        }
    }

    /// 候选全量时，一组出了事、另一组没有定论：出事后没跑完，不记作全量一致；
    /// 没有一组出事而有的没有定论：比不了。两种都不计入样本，也都不是漏选。
    #[test]
    fn a_broken_group_beside_an_unjudged_one_is_unfinished_not_a_full_match() {
        use GroupState::{Cancelled, Failed, TimedOut};
        for broke in [Failed, TimedOut, Cancelled] {
            for other in UNJUDGED {
                let observation = groups_in(&[(TEST_GROUPS[0], broke), (TEST_GROUPS[1], *other)]);
                let row = group_row(&observation, &Candidate::Full, Attribution::Unknown);
                assert_eq!(
                    row.difference,
                    Difference::Unfinished,
                    "{broke:?} 与 {other:?}"
                );
                assert!(!row.missed() && !row.evidenced(), "{broke:?} 与 {other:?}");
                // 只有取消时说取消，有失败或超时就说失败。
                let label = if broke == Cancelled {
                    "取消"
                } else {
                    "失败"
                };
                assert_eq!(
                    row.difference_text(),
                    format!(
                        "现行执行{label}后没跑完：出事的步骤有定论，有的 job 没执行到或确认不了，不记作全量一致"
                    ),
                    "{broke:?} 与 {other:?}"
                );
            }
        }
        for first in UNJUDGED {
            for second in UNJUDGED {
                let observation = groups_in(&[(TEST_GROUPS[0], *first), (TEST_GROUPS[1], *second)]);
                let row = group_row(&observation, &Candidate::Full, Attribution::Unknown);
                assert_eq!(
                    row.difference,
                    Difference::Incomparable,
                    "{first:?} 与 {second:?}"
                );
                assert!(!row.missed() && !row.evidenced(), "{first:?} 与 {second:?}");
            }
        }
    }

    /// 四个分组 job 的排列不改变结论：任取两组的两种处境、三种候选，job 怎么排，
    /// 任务的差异、漏选与证据完整性都一样。
    #[test]
    fn group_verdicts_do_not_depend_on_how_the_jobs_are_ordered() {
        use GroupState::*;
        const STATES: &[GroupState] = &[
            Ran,
            Failed,
            TimedOut,
            Cancelled,
            StepSkipped,
            JobSkipped,
            PrepFailed,
            PrepTimedOut,
            PrepCancelled,
            Missing,
            Running,
        ];
        let orders = orders(TEST_GROUPS);
        assert_eq!(orders.len(), 24);
        let mut checked = 0;
        for first in STATES {
            for second in STATES {
                let observation = groups_in(&[(TEST_GROUPS[0], *first), (TEST_GROUPS[2], *second)]);
                for candidate in candidates() {
                    let mut verdicts = Vec::new();
                    for order in &orders {
                        let current = current_of_jobs(&observation, order, &[TEST_STEP]);
                        let row = Row::new(
                            "test-default",
                            current,
                            candidate.clone(),
                            reuse(ReceiptCheck::NoSource),
                            Attribution::Unknown,
                        );
                        verdicts.push((row.difference, row.missed(), row.evidenced()));
                    }
                    assert!(
                        verdicts[1..].iter().all(|verdict| *verdict == verdicts[0]),
                        "{first:?} 与 {second:?}，候选 {candidate:?}：{verdicts:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, STATES.len() * STATES.len() * 3);
    }

    /// 分组 job 的两种被跳过各自确认不了的原因。
    fn skip_of(state: GroupState) -> Skip {
        match state {
            GroupState::StepSkipped => Skip::Mixed,
            GroupState::JobSkipped => Skip::Whole,
            _ => unreachable!("只有被跳过的两种"),
        }
    }

    /// 一组被跳过、其余三组执行成功：步骤条件不成立时四组共用同一个执行条件，整个
    /// job 没被选中时 job 条件不读路径门，这种记录都不该出现。那个 job 的结论原样
    /// 留着，但按确认不了处理——候选要跑时比不了，候选不选时是候选跳过；三种候选
    /// 下证据都不完整，不计入样本，也不是漏选。换哪个 job 都一样。
    #[test]
    fn a_group_skipped_amid_groups_that_ran_cannot_be_evidenced() {
        use GroupState::{JobSkipped, StepSkipped};
        let narrowed = Candidate::Narrowed(vec!["laneflow-runtime".to_owned()]);
        // 两种跳过各自的理由与补注，写法钉住。
        assert_eq!(
            Skip::Mixed.reason(),
            "被路径门跳过，而同任务的别的 job 执行了；几组共用同一个执行条件，确认不了这次跳过是什么决定的"
        );
        assert_eq!(Skip::Mixed.note(), "被路径门跳过而别的组执行了");
        assert_eq!(
            Skip::Whole.reason(),
            "整个 job 被跳过；四个组的 job 条件不读路径门，job 被跳过不是路径门的结果，确认不了"
        );
        assert_eq!(Skip::Whole.note(), "整个 job 被跳过，不是路径门的结果");
        for skipped in [StepSkipped, JobSkipped] {
            let skipped_text = match skipped {
                StepSkipped => "跳过：步骤条件不成立",
                JobSkipped => "跳过：整个 job 的条件不成立",
                _ => unreachable!("只有这两种"),
            };
            for job in TEST_GROUPS.iter().copied() {
                let ran = TEST_GROUPS
                    .iter()
                    .filter(|found| **found != job)
                    .map(|found| (**found).to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                let observation = groups_in(&[(job, skipped)]);
                let mut checked = 0;
                for (candidate, difference, said) in [
                    (
                        Candidate::Full,
                        Difference::Incomparable,
                        format!("比不了：{job}：{}", skip_of(skipped).reason()),
                    ),
                    (
                        Candidate::NotSelected,
                        Difference::CandidateSkipped,
                        format!(
                            "候选跳过：现行执行了；{job} {}，确认不了这次记录，不计入样本",
                            skip_of(skipped).note()
                        ),
                    ),
                    (
                        narrowed.clone(),
                        Difference::Incomparable,
                        format!("比不了：{job}：{}", skip_of(skipped).reason()),
                    ),
                ] {
                    let row = group_row(&observation, &candidate, Attribution::Unknown);
                    assert_eq!(
                        (row.difference, row.missed(), row.evidenced()),
                        (difference, false, false),
                        "{skipped:?} 落在 {job}，候选 {candidate:?}"
                    );
                    assert_eq!(row.difference_text(), said, "{skipped:?} 落在 {job}");
                    assert_eq!(
                        row.current.text(),
                        format!("{skipped_text}（{job}）；执行成功（{ran}）"),
                        "{skipped:?} 落在 {job}"
                    );
                    checked += 1;
                }
                assert_eq!(checked, 3);
            }
        }
    }

    /// 一组出事、一组被跳过（步骤被跳过，或整个 job 没被选中）：漏选照报，证据不
    /// 完整。候选不选时是候选跳过加漏选。候选只选一个包时，失败落在省掉的包里就是
    /// 漏选，分不出落在哪边是覆盖未证实，落在保留的包里是比不了。候选全量时也是
    /// 比不了。
    #[test]
    fn a_confirmed_miss_survives_a_group_skipped_amid_groups_that_ran() {
        use GroupState::{Cancelled, Failed, JobSkipped, StepSkipped, TimedOut};
        let narrowed = Candidate::Narrowed(vec!["laneflow-runtime".to_owned()]);
        for broke in [Failed, TimedOut, Cancelled] {
            for skipped in [StepSkipped, JobSkipped] {
                let observation = groups_in(&[(TEST_GROUPS[0], broke), (TEST_GROUPS[1], skipped)]);
                let note = format!(
                    "Rust default tests (converter) {}，确认不了这次记录，不计入样本",
                    skip_of(skipped).note()
                );
                let why = format!(
                    "比不了：Rust default tests (converter)：{}",
                    skip_of(skipped).reason()
                );
                let cases = [
                    (
                        Candidate::Full,
                        Attribution::Unknown,
                        Difference::Incomparable,
                        false,
                        false,
                        why.clone(),
                    ),
                    (
                        Candidate::NotSelected,
                        Attribution::Unknown,
                        Difference::CandidateSkipped,
                        true,
                        false,
                        format!("候选跳过，而现行执行没有成功：漏选；{note}"),
                    ),
                    (
                        narrowed.clone(),
                        Attribution::Outside,
                        Difference::NarrowedMissed,
                        true,
                        false,
                        format!("候选省掉的范围里有现行执行的失败：漏选；{note}"),
                    ),
                    (
                        narrowed.clone(),
                        Attribution::Inside,
                        Difference::Incomparable,
                        false,
                        false,
                        why.clone(),
                    ),
                    (
                        narrowed.clone(),
                        Attribution::Unknown,
                        Difference::CoverageUnproven,
                        false,
                        false,
                        format!(
                            "覆盖未证实：现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里；{note}"
                        ),
                    ),
                ];
                let mut checked = 0;
                for (candidate, attribution, difference, missed, evidenced, said) in cases {
                    let row = group_row(&observation, &candidate, attribution);
                    assert_eq!(
                        (row.difference, row.missed(), row.evidenced()),
                        (difference, missed, evidenced),
                        "{broke:?} 与 {skipped:?}，候选 {candidate:?}，{attribution:?}"
                    );
                    assert_eq!(
                        row.difference_text(),
                        said,
                        "{broke:?} 与 {skipped:?}，候选 {candidate:?}，{attribution:?}"
                    );
                    checked += 1;
                }
                assert_eq!(checked, 5);
            }
        }
    }

    /// 四组的 job 都成功结束、测试步骤都被跳过：这是非 Rust 变更的正常结果，与单个
    /// job 时一样——候选要跑是现行漏跑，候选不选是一致，证据完整。展示只写结论。
    #[test]
    fn four_step_skips_in_successful_jobs_are_an_ordinary_path_gate_skip() {
        let narrowed = Candidate::Narrowed(vec!["laneflow-runtime".to_owned()]);
        let states = TEST_GROUPS
            .iter()
            .map(|job| (*job, GroupState::StepSkipped))
            .collect::<Vec<_>>();
        let observation = groups_in(&states);
        let mut checked = 0;
        for (candidate, difference, said) in [
            (
                Candidate::Full,
                Difference::CurrentSkipped,
                "现行漏跑：路径门没跑，候选要选",
            ),
            (Candidate::NotSelected, Difference::Same, "一致：都不跑"),
            (
                narrowed.clone(),
                Difference::CurrentSkipped,
                "现行漏跑：路径门没跑，候选要选",
            ),
        ] {
            let row = group_row(&observation, &candidate, Attribution::Unknown);
            assert_eq!(
                (row.difference, row.missed(), row.evidenced()),
                (difference, false, true),
                "候选 {candidate:?}"
            );
            assert_eq!(row.current.text(), "跳过：步骤条件不成立");
            assert_eq!(row.difference_text(), said);
            checked += 1;
        }
        assert_eq!(checked, 3);
    }

    /// 四组的 job 整个被跳过：四个组的 job 条件不读路径门，job 被跳过不是路径门的
    /// 结果。每个 job 的结论原样留着，但按确认不了处理——三种候选下都比不了，证据
    /// 不完整，不计入样本，也不是漏选；分项按 job 记四项无法确认。
    #[test]
    fn four_whole_jobs_skipped_together_cannot_be_evidenced() {
        let states = TEST_GROUPS
            .iter()
            .map(|job| (*job, GroupState::JobSkipped))
            .collect::<Vec<_>>();
        let observation = groups_in(&states);
        let mut checked = 0;
        for candidate in candidates() {
            let row = group_row(&observation, &candidate, Attribution::Unknown);
            assert_eq!(
                (row.difference, row.missed(), row.evidenced()),
                (Difference::Incomparable, false, false),
                "候选 {candidate:?}"
            );
            assert_eq!(row.current.text(), "跳过：整个 job 的条件不成立");
            assert_eq!(
                row.difference_text(),
                format!("比不了：{}", Skip::Whole.reason())
            );
            checked += 1;
        }
        assert_eq!(checked, 3);

        let full = plan(true, &[]);
        let rows = replay(&full, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&full, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(
            (
                counts["incomparable"].as_str(),
                counts["current_skipped"].as_str(),
                counts["evidenced"].as_str(),
                counts["missed"].as_str(),
            ),
            ("1", "0", "14", "0"),
            "{line}"
        );
        let text = render(&full, &members(), &observation);
        assert!(
            text.contains("现行漏跑 0、没跑完 0、比不了 1（没执行到 0、部分执行 0、无法确认 4）。"),
            "{text}"
        );
        assert!(
            text.contains("这次运行不计入零漏选的有效样本") && !text.contains("⚠️"),
            "{text}"
        );
    }

    /// 一个 job 整个被跳过、其余三个 job 成功结束而测试步骤被跳过：四组的 job 条件
    /// 相同，这种记录不该出现。那个 job 按确认不了处理，三种候选下都比不了，证据
    /// 不完整；其余三个 job 的步骤跳过不记无法确认。换哪个 job 都一样。
    #[test]
    fn a_whole_job_skipped_beside_three_step_skips_cannot_be_evidenced() {
        for whole in TEST_GROUPS.iter().copied() {
            let states = TEST_GROUPS
                .iter()
                .copied()
                .map(|job| {
                    (
                        job,
                        if job == whole {
                            GroupState::JobSkipped
                        } else {
                            GroupState::StepSkipped
                        },
                    )
                })
                .collect::<Vec<_>>();
            let observation = groups_in(&states);
            let mut checked = 0;
            for candidate in candidates() {
                let row = group_row(&observation, &candidate, Attribution::Unknown);
                assert_eq!(
                    (row.difference, row.missed(), row.evidenced()),
                    (Difference::Incomparable, false, false),
                    "{whole} 整个被跳过，候选 {candidate:?}"
                );
                assert_eq!(
                    row.difference_text(),
                    format!("比不了：{whole}：{}", Skip::Whole.reason()),
                    "{whole} 整个被跳过"
                );
                checked += 1;
            }
            assert_eq!(checked, 3);

            let full = plan(true, &[]);
            let text = render(&full, &members(), &observation);
            assert!(
                text.contains("比不了 1（没执行到 0、部分执行 0、无法确认 1）。"),
                "{whole} 整个被跳过：{text}"
            );
            let rest = TEST_GROUPS
                .iter()
                .filter(|found| **found != whole)
                .map(|found| (**found).to_string())
                .collect::<Vec<_>>()
                .join("、");
            let said = row(
                &replay(&full, &members(), &observation, Attribution::Unknown),
                "test-default",
            )
            .current
            .text();
            assert!(
                said.contains(&format!("跳过：整个 job 的条件不成立（{whole}）")),
                "{whole} 整个被跳过：{said}"
            );
            assert!(
                said.contains(&format!("跳过：步骤条件不成立（{rest}）")),
                "{whole} 整个被跳过：{said}"
            );
            assert_eq!(said.matches('；').count() + 1, 2, "{said}");
        }
    }

    /// 结论行与 summary：一组被路径门跳过、其余三组成功时，候选全量记一项比不了，
    /// 证据完整的任务数少一，这次运行不计入样本，不报漏选；候选不选时仍记候选跳
    /// 过，同样不计入样本；与一组失败同在时，候选不选报漏选，证据仍不完整。
    #[test]
    fn the_line_and_the_summary_keep_a_run_with_a_group_skipped_amid_ran_out_of_the_samples() {
        use GroupState::{Failed, StepSkipped};
        let (full, skip) = (plan(true, &[]), plan(false, &[]));

        let observation = groups_in(&[(TEST_GROUPS[1], StepSkipped)]);
        let rows = replay(&full, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&full, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(
            (
                counts["tasks"].as_str(),
                counts["same"].as_str(),
                counts["current_skipped"].as_str(),
                counts["incomparable"].as_str(),
                counts["evidenced"].as_str(),
                counts["missed"].as_str(),
            ),
            ("15", "14", "0", "1", "14", "0"),
            "{line}"
        );
        let text = render(&full, &members(), &observation);
        assert!(
            text.contains("现行漏跑 0、没跑完 0、比不了 1（没执行到 0、部分执行 0、无法确认 1）。"),
            "{text}"
        );
        assert!(text.contains("这次运行不计入零漏选的有效样本"), "{text}");
        assert!(!text.contains("⚠️"), "{text}");

        let rows = replay(&skip, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&skip, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(
            (
                counts["skipped"].as_str(),
                counts["incomparable"].as_str(),
                counts["evidenced"].as_str(),
                counts["missed"].as_str(),
            ),
            ("15", "0", "14", "0"),
            "{line}"
        );
        let text = render(&skip, &members(), &observation);
        assert!(text.contains("候选跳过 15（其中漏选 0）、"), "{text}");
        assert!(text.contains("这次运行不计入零漏选的有效样本"), "{text}");
        assert!(!text.contains("⚠️"), "{text}");
        assert!(
            text.contains(
                "| `test-default` | 跳过：步骤条件不成立（Rust default tests (converter)）；\
                 执行成功（Rust default tests (runtime)、Rust default tests (compiler)、\
                 Rust default tests (rest)） | 不选 | 不复用：没有回执来源 | \
                 候选跳过：现行执行了；Rust default tests (converter) 被路径门跳过而别的组执行了，\
                 确认不了这次记录，不计入样本 |"
            ),
            "{text}"
        );

        let observation = groups_in(&[(TEST_GROUPS[0], Failed), (TEST_GROUPS[1], StepSkipped)]);
        let rows = replay(&skip, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&skip, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(
            (
                counts["skipped"].as_str(),
                counts["evidenced"].as_str(),
                counts["missed"].as_str(),
            ),
            ("15", "14", "1"),
            "{line}"
        );
        let text = render(&skip, &members(), &observation);
        assert!(text.contains("候选跳过 15（其中漏选 1）、"), "{text}");
        assert!(text.contains("⚠️ 漏选：test-default。"), "{text}");
        assert!(text.contains("这次运行不计入零漏选的有效样本"), "{text}");
    }

    /// summary 里比不了的分项按 job 计：四组同一个原因没执行到，记四项；四组同因
    /// 的确认不了也是四项。原因相同的 job 在差异原因一列并在一起写，全部同因时只
    /// 写原因，与单个 job 的写法一样。
    #[test]
    fn the_summary_counts_incomparable_groups_per_job() {
        use GroupState::{Missing, PrepFailed, Running};
        let full = plan(true, &[]);
        // 一个 job 单独看时，现行执行一列怎么写、比不了的原因是什么。
        let word =
            |observation: &Observed, job: &str| job_current(observation, job, &[TEST_STEP]).text();
        let why = |observation: &Observed, job: &str| {
            job_current(observation, job, &[TEST_STEP]).incomparable_reason()
        };
        let said = |observation: &Observed| {
            render(&full, &members(), observation)
                .lines()
                .find(|line| line.starts_with("| `test-default` |"))
                .expect("表里有默认测试一行")
                .to_owned()
        };
        let row = |current: String, why: String| {
            format!("| `test-default` | {current} | 全量 | 不复用：没有回执来源 | 比不了：{why} |")
        };

        // 四组同因：四组都在准备阶段出事，测试步骤没执行到。
        let states = TEST_GROUPS
            .iter()
            .map(|job| (*job, PrepFailed))
            .collect::<Vec<_>>();
        let observation = groups_in(&states);
        let text = render(&full, &members(), &observation);
        assert!(
            text.contains("比不了 1（没执行到 4、部分执行 0、无法确认 0）。"),
            "{text}"
        );
        assert_eq!(
            said(&observation),
            row(
                word(&observation, TEST_GROUPS[0]),
                why(&observation, TEST_GROUPS[0])
            )
        );
        assert_eq!(
            (
                word(&observation, TEST_GROUPS[0]),
                why(&observation, TEST_GROUPS[0]),
            ),
            (
                format!("没执行到：job 在「{PREP}」失败"),
                format!("没执行到（job 在「{PREP}」失败）"),
            )
        );

        // 四组同因的确认不了：四组都还没结束。
        let states = TEST_GROUPS
            .iter()
            .map(|job| (*job, Running))
            .collect::<Vec<_>>();
        let observation = groups_in(&states);
        let text = render(&full, &members(), &observation);
        assert!(
            text.contains("比不了 1（没执行到 0、部分执行 0、无法确认 4）。"),
            "{text}"
        );
        assert!(why(&observation, TEST_GROUPS[0]).starts_with("现行执行无法确认（"));
        assert_eq!(
            said(&observation),
            row(
                word(&observation, TEST_GROUPS[0]),
                why(&observation, TEST_GROUPS[0])
            )
        );

        // 两组同因、两组各有一个原因：四项各记各的，同因的两个 job 并在一起。
        let observation = groups_in(&[
            (TEST_GROUPS[0], PrepFailed),
            (TEST_GROUPS[1], PrepFailed),
            (TEST_GROUPS[2], Missing),
            (TEST_GROUPS[3], Running),
        ]);
        let text = render(&full, &members(), &observation);
        assert!(
            text.contains("比不了 1（没执行到 2、部分执行 0、无法确认 2）。"),
            "{text}"
        );
        let why = |job: &str| why(&observation, job);
        let word = |job: &str| word(&observation, job);
        assert_eq!(why(TEST_GROUPS[0]), why(TEST_GROUPS[1]));
        assert!(why(TEST_GROUPS[0]) != why(TEST_GROUPS[2]));
        assert!(why(TEST_GROUPS[0]) != why(TEST_GROUPS[3]));
        assert!(why(TEST_GROUPS[2]) != why(TEST_GROUPS[3]));
        assert_eq!(
            said(&observation),
            format!(
                "| `test-default` | {}（{}）；{}（{}）；{}（{}） | 全量 | 不复用：没有回执来源 | \
                 比不了：{}：{}；{}：{}；{}：{} |",
                word(TEST_GROUPS[0]),
                TEST_GROUPS[0..2].join("、"),
                word(TEST_GROUPS[2]),
                TEST_GROUPS[2],
                word(TEST_GROUPS[3]),
                TEST_GROUPS[3],
                TEST_GROUPS[0..2].join("、"),
                why(TEST_GROUPS[0]),
                TEST_GROUPS[2],
                why(TEST_GROUPS[2]),
                TEST_GROUPS[3],
                why(TEST_GROUPS[3]),
            )
        );

        // 几组说法完全相同时，「没跑完」的半句与单个 job 的写法一样。
        let fell_over = failed_after(&[TEST_STEP], &["后面的一步"]);
        assert_eq!(
            shared(&[
                (TEST_GROUPS[0], fell_over.clone()),
                (TEST_GROUPS[1], fell_over.clone()),
            ])
            .unfinished_reason(),
            "出事的步骤有定论，后面的步骤没执行到"
        );
        assert_eq!(
            shared(&[
                (TEST_GROUPS[0], fell_over),
                (TEST_GROUPS[1], Current::Executed)
            ])
            .unfinished_reason(),
            "出事的步骤有定论，有的 job 没执行到或确认不了"
        );
    }

    /// 结论行与 summary：确认了的漏选照报，证据不完整的任务不计入样本；出事后
    /// 没跑完也是一样；各组自己的说法在表里都说得出。
    #[test]
    fn the_line_and_the_summary_report_a_miss_and_keep_the_run_out_of_the_samples() {
        // 独立评审的第二个反例：一组失败、一组缺记录，候选整项跳过。
        let mut observation = groups_successful();
        set_step(&mut observation, TEST_GROUPS[0], TEST_STEP, "failure");
        observation.jobs.retain(|job| job.name != TEST_GROUPS[1]);
        let skip = plan(false, &[]);
        let rows = replay(&skip, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&skip, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(counts["skipped"], "15", "{line}");
        assert_eq!(counts["evidenced"], "14", "{line}");
        assert_eq!(counts["missed"], "1", "{line}");
        assert_eq!(counts["missed_tasks"], "test-default", "{line}");
        let text = render(&skip, &members(), &observation);
        assert!(text.contains("候选跳过 15（其中漏选 1）、"), "{text}");
        assert!(text.contains("⚠️ 漏选：test-default。"), "{text}");
        assert!(text.contains("这次运行不计入零漏选的有效样本"), "{text}");
        assert!(
            text.contains(
                "| `test-default` | 失败：Run workspace tests（Rust default tests (runtime)）；\
                 无法确认：本次运行没有「Rust default tests (converter)」job\
                 （Rust default tests (converter)）；\
                 执行成功（Rust default tests (compiler)、Rust default tests (rest)） | \
                 不选 | 不复用：没有回执来源 | 候选跳过，而现行执行没有成功：漏选 |"
            ),
            "{text}"
        );

        // 独立评审的第一个反例：一组失败、一组没执行到，候选全量。
        let observation = groups_in(&[
            (TEST_GROUPS[0], GroupState::Failed),
            (TEST_GROUPS[1], GroupState::PrepFailed),
        ]);
        let full = plan(true, &[]);
        let rows = replay(&full, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&full, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(
            (
                counts["tasks"].as_str(),
                counts["same"].as_str(),
                counts["unfinished"].as_str(),
                counts["evidenced"].as_str(),
                counts["missed"].as_str(),
            ),
            ("15", "14", "1", "14", "0"),
            "{line}"
        );
        let text = render(&full, &members(), &observation);
        assert!(text.contains("没跑完 1、比不了 0。"), "{text}");
        assert!(text.contains("这次运行不计入零漏选的有效样本"), "{text}");
        assert!(!text.contains("⚠️"), "{text}");
        assert!(
            text.contains(
                "| `test-default` | 失败：Run workspace tests（Rust default tests (runtime)）；\
                 没执行到：job 在「Set up Rust toolchain」失败（Rust default tests (converter)）；\
                 执行成功（Rust default tests (compiler)、Rust default tests (rest)） | \
                 全量 | 不复用：没有回执来源 | \
                 现行执行失败后没跑完：出事的步骤有定论，有的 job 没执行到或确认不了，\
                 不记作全量一致 |"
            ),
            "{text}"
        );

        // 两组都比不了：任务只记一项，分项按 job 计，各报各的原因。
        let observation = groups_in(&[
            (TEST_GROUPS[0], GroupState::PrepFailed),
            (TEST_GROUPS[1], GroupState::Missing),
        ]);
        let rows = replay(&full, &members(), &observation, Attribution::Unknown);
        let line = replay_line(&full, Ok(&rows));
        let counts = fields(&line);
        assert_eq!(
            (
                counts["incomparable"].as_str(),
                counts["evidenced"].as_str()
            ),
            ("1", "14"),
            "{line}"
        );
        let text = render(&full, &members(), &observation);
        assert!(
            text.contains("比不了 1（没执行到 1、部分执行 0、无法确认 1）。"),
            "{text}"
        );
        assert!(
            text.contains(
                "| 比不了：Rust default tests (runtime)：没执行到（job 在「Set up Rust toolchain」失败）；\
                 Rust default tests (converter)：现行执行无法确认\
                 （本次运行没有「Rust default tests (converter)」job） |"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_narrowed_candidate_over_a_broken_full_run_is_coverage_unproven_until_the_failure_is_attributed()
     {
        let selected: &[(&str, &[&str])] = &[("test-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        set_step(
            &mut observation,
            TEST_GROUPS[0],
            "Run workspace tests",
            "failure",
        );
        let unknown = replay(
            &plan(false, selected),
            &members(),
            &observation,
            Attribution::Unknown,
        );
        let failed_row = row(&unknown, "test-default");
        // 分摊到四个 job 的任务：出事的那一组留着自己的结论，说得出是哪一组。
        assert_eq!(
            failed_row.current,
            shared(&[
                (TEST_GROUPS[0], failed(&["Run workspace tests"])),
                (TEST_GROUPS[1], Current::Executed),
                (TEST_GROUPS[2], Current::Executed),
                (TEST_GROUPS[3], Current::Executed),
            ])
        );
        assert_eq!(
            failed_row.candidate,
            Candidate::Narrowed(vec!["laneflow-runtime".to_owned()])
        );
        assert_eq!(failed_row.difference, Difference::CoverageUnproven);
        assert_eq!(
            failed_row.difference_text(),
            "覆盖未证实：现行全量执行失败、超时或取消，分不出失败在保留的还是省掉的包里"
        );
        assert!(!failed_row.missed() && !failed_row.evidenced());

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
                TEST_GROUPS[0],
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
        assert!(text.contains("收窄 0、覆盖未证实 1、候选跳过 14（其中漏选 0）"));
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
        assert_eq!(urban.current, failed(&["Run urban Adapter harness tests"]));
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
    fn step_groups_are_summarized_by_their_worst_step_their_positions_and_the_job_state() {
        let success = JobState::Success;
        let broke = JobState::Broke {
            outcome: Outcome::Failed,
            step: "别的步骤".to_owned(),
        };
        let cases = [
            // job 成功结束：跳过只能是条件不成立。
            (
                &success,
                placed(&[("a", "success"), ("b", "success")]),
                None,
                Current::Executed,
            ),
            (
                &success,
                placed(&[("a", "skipped"), ("b", "skipped")]),
                None,
                Current::GateSkipped { whole_job: false },
            ),
            (
                &success,
                placed(&[("a", "success"), ("b", "skipped")]),
                None,
                Current::Partial {
                    ran: names(&["a"]),
                    skipped: names(&["b"]),
                },
            ),
            // 出事的步骤是任务的步骤：它有定论；同任务里排在它之前的跳过是
            // 条件不成立，排在它之后的是没执行到。
            (
                &broke,
                placed(&[("a", "skipped"), ("b", "failure")]),
                Some(1),
                Current::Failed {
                    steps: names(&["b"]),
                    not_run: Vec::new(),
                    skipped: names(&["a"]),
                },
            ),
            (
                &broke,
                placed(&[("a", "failure"), ("b", "skipped")]),
                Some(0),
                failed_after(&["a"], &["b"]),
            ),
            (
                &broke,
                placed(&[("a", "cancelled"), ("b", "skipped")]),
                Some(0),
                Current::Cancelled {
                    steps: names(&["a"]),
                    not_run: names(&["b"]),
                    skipped: Vec::new(),
                },
            ),
            (
                &broke,
                placed(&[("a", "timed_out"), ("b", "failure")]),
                Some(0),
                failed(&["a", "b"]),
            ),
            // 出事的步骤不在任务里：任务的步骤全排在它之前，是路径门跳过；有
            // 排在它之后的，是没执行到，并写明前面的那些是被条件跳过的。
            (
                &broke,
                placed_at(&[(0, "a", "skipped"), (1, "b", "skipped")]),
                Some(5),
                Current::GateSkipped { whole_job: false },
            ),
            (
                &broke,
                placed_at(&[(3, "a", "skipped"), (4, "b", "skipped")]),
                Some(2),
                Current::NotRun("job 在「别的步骤」失败".to_owned()),
            ),
            (
                &broke,
                placed_at(&[(1, "a", "skipped"), (3, "b", "skipped")]),
                Some(2),
                Current::NotRun(
                    "job 在「别的步骤」失败；排在它前面的 a 是被条件跳过的".to_owned(),
                ),
            ),
            (
                &broke,
                placed_at(&[(1, "a", "success"), (3, "b", "skipped")]),
                Some(5),
                Current::Partial {
                    ran: names(&["a"]),
                    skipped: names(&["b"]),
                },
            ),
            // 出事的那一步在步骤结论里找不到：跳过是不是被带过的确认不了；任务
            // 自己有一步失败时，失败有定论，被跳过的记为没执行到。
            (
                &broke,
                placed(&[("a", "skipped"), ("b", "skipped")]),
                None,
                Current::Unknown(
                    "job 的结论是失败，但步骤结论里找不到出事的那一步，确认不了这些跳过是不是被它带过的"
                        .to_owned(),
                ),
            ),
            (
                &broke,
                placed(&[("a", "failure"), ("b", "skipped")]),
                None,
                failed_after(&["a"], &["b"]),
            ),
            // job 被跳过却列出了步骤，确认不了。
            (
                &JobState::Skipped,
                placed(&[("a", "skipped")]),
                None,
                Current::Unknown("job 被跳过，却列出了步骤，确认不了".to_owned()),
            ),
        ];
        for (job, steps, broke_at, expected) in cases {
            assert_eq!(summarize(job, &steps, broke_at), expected, "{steps:?}");
        }
        // 失败的 job 里，任务的步骤已经执行且有结论：以步骤为准。
        assert_eq!(
            summarize(&broke, &placed(&[("a", "success")]), Some(9)),
            Current::Executed
        );
        assert_eq!(
            summarize(&broke, &placed(&[("a", "failure")]), Some(0)),
            failed(&["a"])
        );
        assert_eq!(
            summarize(
                &JobState::Unclear("job 没有结论".to_owned()),
                &placed(&[("a", "success")]),
                None
            ),
            Current::Executed
        );
        assert_eq!(
            summarize(&success, &[], None),
            Current::Unknown("任务没有步骤".to_owned())
        );
        // 出事的位置取自 job 自己的步骤序列：成功的运行里没有；Clippy 失败的运行里
        // 默认检查没有出事的位置，lint job 的第 7 步是出事的那一步。
        assert_eq!(break_at(&all_successful().jobs[0].steps), None);
        let failed_run = clippy_failure_run();
        let job = |name: &str| {
            failed_run
                .jobs
                .iter()
                .find(|job| job.name == name)
                .unwrap_or_else(|| panic!("观测里有{name}"))
        };
        assert_eq!(break_at(&job(LINTS).steps), Some(6));
        for group in TEST_GROUPS {
            assert_eq!(break_at(&job(group).steps), None, "{group}");
        }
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
            {"name":"Rust lint checks","run_id":7,"run_attempt":2,"status":"completed","conclusion":"failure","steps":[
                {"name":"Run workspace doctests","status":"completed","conclusion":"skipped"},
                {"name":"Check clippy lints","status":"completed","conclusion":"failure"}]},
            {"name":"Placement fixture tests","run_id":7,"run_attempt":2,"status":"completed","conclusion":"failure","steps":[
                {"name":"Run placement fixture tests","status":"completed","conclusion":"failure"}]}
        ]}"##;
        let observed = parse_observed(text, &run()).expect("合法的 job 清单");
        assert_eq!(observed.jobs.len(), 2);
        assert_eq!(
            step_conclusion(&observed, LINTS, "Run workspace doctests"),
            Ok(Some("skipped"))
        );
        assert_eq!(
            step_conclusion(&observed, PLACEMENT, "Run placement fixture tests"),
            Ok(Some("failure"))
        );
        // job 的状态：没跑完的 job 里最先出事的步骤，就是让后面被带过的那一步；
        // 它的位置单独取。
        assert_eq!(
            job_state(&observed, LINTS),
            Ok(JobState::Broke {
                outcome: Outcome::Failed,
                step: "Check clippy lints".to_owned()
            })
        );
        assert_eq!(
            break_at(&observed.jobs[0].steps),
            Some(1),
            "步骤按执行顺序列出，排在出事那一步之前的 skipped 不是被它带过的"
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
        assert!(
            quiet.contains(
                "覆盖未证实 0、候选跳过 0（其中漏选 0）、现行漏跑 0、没跑完 0、比不了 0。"
            )
        );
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

    /// 日志行里的 `key=value`。
    fn fields(line: &str) -> BTreeMap<String, String> {
        assert_eq!(line.lines().count(), 1, "结论只能占一行：{line}");
        line.split(' ')
            .skip(1)
            .map(|field| {
                field
                    .split_once('=')
                    .unwrap_or_else(|| panic!("不是键值对：{field}"))
            })
            .map(|(key, value)| (key.to_owned(), value.trim_matches('"').to_owned()))
            .collect()
    }

    /// 按 logfmt 的通行写法解一个带引号的值：`\\` 是反斜杠、`\"` 是双引号，闭合
    /// 的引号必须是最后一个字符。别的转义、没闭合的引号、引号后面粘着东西，都
    /// 解不开。
    fn unquote(value: &str) -> Option<String> {
        if !value.starts_with('"') {
            return None;
        }
        let mut out = String::new();
        let mut escaped = false;
        for (index, character) in value.char_indices().skip(1) {
            if escaped {
                if !matches!(character, '\\' | '"') {
                    return None;
                }
                out.push(character);
                escaped = false;
            } else {
                match character {
                    '\\' => escaped = true,
                    '"' => return (index + 1 == value.len()).then_some(out),
                    _ => out.push(character),
                }
            }
        }
        None
    }

    /// 日志行与 summary 第一句读同一份计数：漏选连任务名一起报；证据完整的任务
    /// 数少于任务总数就不计入有效样本；读不到现行执行时只有 `unavailable` 与压成
    /// 一行的原因，不带任何计数。
    #[test]
    fn the_log_line_counts_what_the_summary_counts() {
        let tasks = TASKS.len();
        let categories = [
            "same",
            "narrowed",
            "unproven",
            "narrowed_missed",
            "skipped",
            "current_skipped",
            "unfinished",
            "incomparable",
        ];
        let whole_plan = plan(true, &[]);
        let quiet = replay_line(
            &whole_plan,
            Ok(&replay(
                &whole_plan,
                &members(),
                &all_successful(),
                Attribution::Unknown,
            )),
        );
        assert_eq!(
            quiet,
            format!(
                "queue-replay plan=full tasks={tasks} same={tasks} narrowed=0 unproven=0 narrowed_missed=0 skipped=0 current_skipped=0 unfinished=0 incomparable=0 evidenced={tasks} missed=0"
            )
        );

        // 候选跳过的任务里现行执行失败：漏选 1，带上任务名；这一行仍计入样本。
        let selected: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        set_step(
            &mut observation,
            URBAN,
            "Run urban Adapter harness tests",
            "failure",
        );
        let narrowed = plan(false, selected);
        let rows = replay(&narrowed, &members(), &observation, Attribution::Unknown);
        let once = replay_line(&narrowed, Ok(&rows));
        let flagged = fields(&once);
        assert_eq!(flagged["plan"], "affected");
        assert_eq!(flagged["tasks"], tasks.to_string());
        assert_eq!(flagged["narrowed"], "1");
        assert_eq!(flagged["narrowed_missed"], "0");
        assert_eq!(flagged["skipped"], (tasks - 1).to_string());
        assert_eq!(flagged["missed"], "1");
        assert_eq!(flagged["missed_tasks"], "test-urban-adapter");
        assert_eq!(flagged["evidenced"], tasks.to_string());

        // 两个任务漏选：计数是 2，任务名按任务顺序用竖线连起来。
        set_step(
            &mut observation,
            PLACEMENT,
            "Run placement fixture tests",
            "failure",
        );
        let twice = replay_line(
            &narrowed,
            Ok(&replay(
                &narrowed,
                &members(),
                &observation,
                Attribution::Unknown,
            )),
        );
        assert!(
            twice.ends_with("missed=2 missed_tasks=\"placement-fixtures|test-urban-adapter\""),
            "{twice}"
        );
        assert_eq!(fields(&twice)["evidenced"], tasks.to_string());

        // 候选收窄而现行全量执行失败：覆盖未证实，不计入有效样本，也不报漏选。
        let selected: &[(&str, &[&str])] = &[("test-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        set_step(
            &mut observation,
            TEST_GROUPS[0],
            "Run workspace tests",
            "failure",
        );
        let narrowed = plan(false, selected);
        let rows = replay(&narrowed, &members(), &observation, Attribution::Unknown);
        let unproven_line = replay_line(&narrowed, Ok(&rows));
        let unproven = fields(&unproven_line);
        assert_eq!(unproven["tasks"], tasks.to_string());
        assert_eq!(unproven["unproven"], "1");
        assert_eq!(unproven["missed"], "0");
        assert!(!unproven.contains_key("missed_tasks"), "{unproven_line}");

        // 同一次执行、失败确认落在候选省掉的包里：记作收窄而漏选，计入样本。
        let outside = replay_line(
            &narrowed,
            Ok(&replay(
                &narrowed,
                &members(),
                &observation,
                Attribution::Outside,
            )),
        );
        let attributed = fields(&outside);
        assert_eq!(attributed["narrowed"], "0");
        assert_eq!(attributed["narrowed_missed"], "1");
        assert_eq!(attributed["missed"], "1");
        assert_eq!(attributed["missed_tasks"], "test-default");
        assert_eq!(attributed["evidenced"], tasks.to_string());

        // 现行被路径门跳过而候选要选：现行漏跑 1，不是漏选，证据完整。
        let selected: &[(&str, &[&str])] = &[("placement-fixtures", &["laneflow-runtime"])];
        let mut observation = all_successful();
        for job in &mut observation.jobs {
            if job.name == PLACEMENT {
                for step in &mut job.steps {
                    step.conclusion = Some("skipped".to_owned());
                }
            }
        }
        let gated = plan(false, selected);
        let gated_line = replay_line(
            &gated,
            Ok(&replay(
                &gated,
                &members(),
                &observation,
                Attribution::Unknown,
            )),
        );
        let gate = fields(&gated_line);
        assert_eq!(gate["current_skipped"], "1");
        assert_eq!(gate["missed"], "0");
        assert_eq!(gate["evidenced"], tasks.to_string());

        // job 里一步出事：出事后没跑完的记 unfinished，被带过的记 incomparable，
        // 都不计入有效样本；候选仍是全量，所以不报漏选。
        let broken_line = replay_line(
            &whole_plan,
            Ok(&replay(
                &whole_plan,
                &members(),
                &clippy_failure_run(),
                Attribution::Unknown,
            )),
        );
        let broken = fields(&broken_line);
        assert_eq!(broken["tasks"], tasks.to_string());
        assert_eq!(broken["same"], "7");
        assert_eq!(broken["unfinished"], "3");
        assert_eq!(broken["incomparable"], "5");
        assert_eq!(broken["evidenced"], "7");
        assert_eq!(broken["missed"], "0");
        assert_eq!(broken["skipped"], "0");

        // 各差异之和是任务数；证据完整的任务加上三种不计入的也是任务数。
        for line in [
            &once,
            &twice,
            &unproven_line,
            &outside,
            &gated_line,
            &broken_line,
        ] {
            let parsed = fields(line);
            let number = |key: &str| parsed[key].parse::<usize>().unwrap();
            assert_eq!(number("tasks"), tasks, "{line}");
            assert_eq!(
                categories.iter().map(|key| number(key)).sum::<usize>(),
                tasks,
                "{line}"
            );
            assert_eq!(
                number("evidenced")
                    + number("unproven")
                    + number("unfinished")
                    + number("incomparable"),
                tasks,
                "{line}"
            );
        }
        for line in [&unproven_line, &broken_line] {
            assert!(
                fields(line)["evidenced"].parse::<usize>().unwrap() < tasks,
                "{line}"
            );
        }

        // 读不到现行执行：只有 unavailable 与压成一行的原因。
        let blind = replay_line(&whole_plan, Err("GitHub API 读取失败：\n  没有 \"权限\"\n"));
        assert_eq!(
            blind,
            format!(
                "queue-replay plan=full tasks={tasks} unavailable reason=\"GitHub API 读取失败： 没有 \\\"权限\\\"\""
            )
        );
        assert!(!blind.contains("same="));
    }

    /// 原因里的反斜杠与引号都转义：带引号的值按通行写法解回来，等于压成一行的
    /// 原因，引号后面也没有别的东西。只转义引号时产出的两种坏值解不开。
    #[test]
    fn a_quoted_reason_reads_back_with_ordinary_logfmt_rules() {
        for (reason, expected) in [
            (
                "GitHub API 读取失败：\n  没有 \"权限\"\n",
                "GitHub API 读取失败： 没有 \"权限\"",
            ),
            (
                r#"读不到 C:\work\"x"\ 下的 job"#,
                r#"读不到 C:\work\"x"\ 下的 job"#,
            ),
            ("路径以反斜杠结尾 \\", "路径以反斜杠结尾 \\"),
            ("  前后与中间  的空白\t\t压掉  ", "前后与中间 的空白 压掉"),
            ("", ""),
        ] {
            for line in [
                replay_line(&plan(true, &[]), Err(reason)),
                failed_plan_line(reason),
            ] {
                let decoded = unquote(line.split_once("reason=").unwrap().1)
                    .unwrap_or_else(|| panic!("解不开：{line}"));
                assert_eq!(decoded, expected, "{line}");
            }
        }

        // 只转义引号的旧写法会产出的坏值：`\\"` 让闭合引号提前，结尾的 `\"`
        // 让引号闭合不了。
        assert!(unquote(r#""路径\\"权限""#).is_none());
        assert!(unquote(r#""末尾是 \""#).is_none());
    }

    /// summary 与日志行出自同一次观测：读得到现行执行时两边都带结论，读不到时
    /// 两边都只说原因。
    #[test]
    fn the_report_sends_the_same_outcome_to_the_summary_and_the_log() {
        let seen = report_from(&plan(true, &[]), &members(), Ok(all_successful()));
        assert!(seen.markdown.starts_with(TITLE));
        assert!(seen.markdown.contains(&format!(
            "逐任务 {} 项：一致 {}",
            TASKS.len(),
            TASKS.len()
        )));
        assert!(seen.line.contains(&format!("same={} ", TASKS.len())));
        assert!(!seen.line.contains("unavailable"));

        // 两个任务漏选的运行：summary 第一句与 ⚠️ 一行说的任务，日志行里都有。
        let selected: &[(&str, &[&str])] = &[("clippy-default", &["laneflow-runtime"])];
        let mut observation = all_successful();
        set_step(
            &mut observation,
            URBAN,
            "Run urban Adapter harness tests",
            "failure",
        );
        set_step(
            &mut observation,
            PLACEMENT,
            "Run placement fixture tests",
            "failure",
        );
        let seen = report_from(&plan(false, selected), &members(), Ok(observation));
        assert!(seen.markdown.contains(&format!(
            "逐任务 {} 项：一致 0、收窄 1、覆盖未证实 0、候选跳过 {}（其中漏选 2）、现行漏跑 0、没跑完 0、比不了 0。",
            TASKS.len(),
            TASKS.len() - 1
        )));
        assert!(
            seen.markdown
                .contains("⚠️ 漏选：placement-fixtures、test-urban-adapter。")
        );
        assert!(!seen.markdown.contains("不计入"));
        assert_eq!(
            seen.line,
            format!(
                "queue-replay plan=affected tasks={} same=0 narrowed=1 unproven=0 narrowed_missed=0 skipped={} current_skipped=0 unfinished=0 incomparable=0 evidenced={} missed=2 missed_tasks=\"placement-fixtures|test-urban-adapter\"",
                TASKS.len(),
                TASKS.len() - 1,
                TASKS.len()
            )
        );

        let blind = report_from(
            &plan(true, &[]),
            &members(),
            Err("GitHub API 读取失败：没有权限".to_owned()),
        );
        assert!(blind.markdown.contains("⚠️ 现行执行无法确认"));
        assert_eq!(
            blind.line,
            format!(
                "queue-replay plan=full tasks={} unavailable reason=\"GitHub API 读取失败：没有权限\"",
                TASKS.len()
            )
        );
    }
}
