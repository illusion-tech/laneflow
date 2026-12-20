//! CodeQL 分析回执（#1804 第一批）：从一次 CodeQL 运行取事实，按语言绑成回执，
//! 并比较 PR 与合并组两侧是否同树。只读，不改任何门禁；第一批不接进 CI，只在
//! 本地或手工回放时运行，为「合并组按语言复用 CodeQL 分析」的 G1 准备证据。
//!
//! 回执绑定的事实全部取自接口与 job 日志，不读 workflow 文件去推断：
//!
//! - 实际检出的提交：检出后 `git log -1 --format=%H` 的下一行；源码树是它的 tree。
//! - 分析是否真实执行：`Initialize CodeQL` 与 `Analyze` 两步都成功，日志里有加载
//!   的查询与上传结果。skip 分支、失败、取消、空的代码扫描分析都不产出回执。
//! - 扫描范围、build mode、配置、固定的 action：`init` 与 `analyze` 两步的实际输入、
//!   步骤标题里的 action 提交号、日志里生效的配置内容。
//! - runner、CLI bundle 与查询包：job 日志开头的镜像与版本、CodeQL CLI 版本、
//!   action 版本、`Recording pack reference` 行里的查询包版本。
//! - 代码扫描分析按引用分页取全（PR 是 `refs/pull/<号>/merge`，合并组是组分支），再
//!   绑到挂在检出的提交上、类别相同、又是这个 job 的时间窗里上传的那一条。同一个
//!   提交的上传只留最新一次，旧 attempt 的被重跑顶替后就绑不到，结果不比。
//!
//! 比较时两侧的运行各要是谁的：PR 合并后运行清单里不再带 PR 号，头提交上也可能有
//! 别的 PR 的运行，PR 一侧的归属只认 job 日志里检出命令拉的 `refs/pull/<号>/merge`；
//! 预期语言清单里两侧运行都没有的语言也各占一行，不让它悄悄消失。
//!
//! 两侧同树时分析方式仍有两处不同：PR 事件上多做一步按 diff 的分析（它还会往生效
//! 配置里追加一段过滤），合并组上算了基线。回执把它们记成字段并单列，不并进
//! 「一致」；比较配置内容时只去掉日志写明做了这一阶段、又正好追加在末尾的那段。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::github_api::{GhCli, Github};

const WORKFLOW: &str = ".github/workflows/codeql.yml";
/// 同一路径作为接口里的 workflow 标识时要整体转义，否则斜杠被当成路径的各段。
const WORKFLOW_ID: &str = ".github%2Fworkflows%2Fcodeql.yml";
const USAGE: &str = "用法: cargo run --locked -p xtask -- codeql-receipt <run|compare|summarize> \
[--repo owner/name] [--run <运行号> [--attempt <次序>]] [--pull <PR 号> --languages rust,actions] \
[--input <JSONL>] [--markdown]";

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let environment = std::env::var("GITHUB_REPOSITORY").ok();
    run_with(args, environment.as_deref())
}

/// `environment` 是环境变量 `GITHUB_REPOSITORY` 的取值。只有要读 GitHub 的 `run` 与
/// `compare` 需要仓库；`summarize` 只读本地的 JSONL，没有仓库参数照样跑。
fn run_with(args: &[String], environment: Option<&str>) -> Result<(), String> {
    let options = parse(args)?;
    let repository = if matches!(options.command.as_str(), "run" | "compare") {
        Some(
            options
                .repository
                .clone()
                .or_else(|| {
                    environment
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                })
                .ok_or_else(|| {
                    format!("缺少 --repo owner/name（或 GITHUB_REPOSITORY）。{USAGE}")
                })?,
        )
    } else {
        None
    };
    let github = repository.as_deref().map(|repository| Github {
        repository,
        transport: &GhCli,
    });
    println!("{}", execute(&options, github.as_ref())?);
    Ok(())
}

/// 命令行里认得的选项。
#[derive(Debug, PartialEq, Eq)]
struct Options {
    command: String,
    repository: Option<String>,
    run_id: Option<u64>,
    attempt: Option<u64>,
    pull: Option<u64>,
    /// `compare` 的预期语言清单：workflow 应当分析的语言，逐个核对。
    languages: Option<BTreeSet<String>>,
    input: Option<String>,
    markdown: bool,
}

/// 子命令之后的部分：第一个词是子命令，其余都是 `--名字 取值` 或 `--markdown`。
fn parse(args: &[String]) -> Result<Options, String> {
    let [command, rest @ ..] = args else {
        return Err(USAGE.to_owned());
    };
    let mut options = Options {
        command: command.clone(),
        repository: None,
        run_id: None,
        attempt: None,
        pull: None,
        languages: None,
        input: None,
        markdown: false,
    };
    let mut index = 0;
    while index < rest.len() {
        let flag = rest[index].as_str();
        match flag {
            "--markdown" => {
                options.markdown = true;
                index += 1;
            }
            "--run" => {
                options.run_id = Some(number(rest, index, flag)?);
                index += 2;
            }
            "--attempt" => {
                options.attempt = Some(number(rest, index, flag)?);
                index += 2;
            }
            "--pull" => {
                options.pull = Some(number(rest, index, flag)?);
                index += 2;
            }
            "--languages" => {
                options.languages = Some(languages(&text(rest, index, flag)?)?);
                index += 2;
            }
            "--repo" => {
                options.repository = Some(text(rest, index, flag)?);
                index += 2;
            }
            "--input" => {
                options.input = Some(text(rest, index, flag)?);
                index += 2;
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(options)
}

/// `rest[index]` 是开关，取值在下一个位置。
fn value<'a>(rest: &'a [String], index: usize, flag: &str) -> Result<&'a String, String> {
    rest.get(index + 1)
        .ok_or_else(|| format!("{flag} 缺少取值。{USAGE}"))
}

fn number(rest: &[String], index: usize, flag: &str) -> Result<u64, String> {
    let value = value(rest, index, flag)?;
    value
        .parse::<u64>()
        .map_err(|_| format!("{flag} `{value}` 不是数字"))
}

fn text(rest: &[String], index: usize, flag: &str) -> Result<String, String> {
    value(rest, index, flag).cloned()
}

/// `--languages` 的取值：逗号分隔，去掉首尾空白，空的报错，重复的只算一个。
fn languages(value: &str) -> Result<BTreeSet<String>, String> {
    let mut languages = BTreeSet::new();
    for language in value.split(',') {
        let language = language.trim();
        if language.is_empty() {
            return Err(format!("--languages `{value}` 里有空的语言"));
        }
        languages.insert(language.to_owned());
    }
    Ok(languages)
}

/// 按选项取数，产出要打印的正文。要读 GitHub 的两个子命令没有客户端就报错。
fn execute(options: &Options, github: Option<&Github<'_>>) -> Result<String, String> {
    let github =
        || github.ok_or_else(|| format!("缺少 --repo owner/name（或 GITHUB_REPOSITORY）。{USAGE}"));
    match options.command.as_str() {
        "run" => {
            let run_id = options
                .run_id
                .ok_or_else(|| format!("run 需要 --run。{USAGE}"))?;
            let mut run = fetch_run(github()?, run_id)?;
            if let Some(attempt) = options.attempt {
                run.run_attempt = attempt;
            }
            let analyses = analyse_run(github()?, &run, None)?;
            to_json(&analyses)
        }
        "compare" => {
            let pull = options
                .pull
                .ok_or_else(|| format!("compare 需要 --pull。{USAGE}"))?;
            // 预期语言清单不给就不比：只看两侧运行里出现过的语言，两边都缺的语言
            // 会悄悄消失。
            let expected = options
                .languages
                .as_ref()
                .ok_or_else(|| format!("compare 需要 --languages。{USAGE}"))?;
            let comparison = compare_pull(github()?, pull, expected)?;
            if options.markdown {
                Ok(comparison.markdown())
            } else {
                to_json(&comparison)
            }
        }
        "summarize" => {
            let input = options
                .input
                .as_deref()
                .ok_or_else(|| format!("summarize 需要 --input。{USAGE}"))?;
            let text = std::fs::read_to_string(input)
                .map_err(|error| format!("无法读取 {input}：{error}"))?;
            Ok(summarize(&text)?.markdown())
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|error| format!("无法序列化：{error}"))
}

fn digest(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// ---------------------------------------------------------------------------
// 回执
// ---------------------------------------------------------------------------

/// 一次运行的身份，输出里原样带出，便于回查。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct RunRef {
    pub(crate) id: u64,
    pub(crate) attempt: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Runner {
    pub(crate) image: String,
    pub(crate) image_version: String,
    pub(crate) runner_version: String,
}

/// `init` 与 `analyze` 两步各自固定的 action 提交号，以及日志里报的 action 版本。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Action {
    pub(crate) init: String,
    pub(crate) analyze: String,
    pub(crate) version: String,
}

/// 两个步骤的实际输入。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Inputs {
    pub(crate) languages: String,
    pub(crate) build_mode: String,
    /// `init` 的 `config-file` 输入；没给就是没给。
    pub(crate) config_file: Option<String>,
    pub(crate) category: String,
    pub(crate) upload: String,
    pub(crate) skip_queries: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Pack {
    pub(crate) name: String,
    pub(crate) version: String,
}

/// PR 事件上多做的按 diff 的分析阶段。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum DiffInformed {
    /// 不是 PR 事件，日志写明没做。
    NotPullRequest,
    /// 是 PR 事件，但没有预先算好的 diff 范围，跳过了这一阶段。
    NoRanges,
    Ranges {
        ranges: u64,
        files: u64,
    },
    /// 日志里读不出做了没做。
    Unknown,
}

/// 合并组上算、PR 上不算的基线。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Baseline {
    Calculated,
    NotCalculated,
    Unknown,
}

/// 分析方式：两侧同树时也会不同的两处。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Mode {
    pub(crate) diff_informed: DiffInformed,
    pub(crate) baseline: Baseline,
}

/// 出这次分析的工具。skip 分支上传的空 SARIF 不带版本，接口给的是空。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Tool {
    pub(crate) name: String,
    pub(crate) version: Option<String>,
}

/// 代码扫描里这次分析留下的记录：挂在检出的提交上、这个 job 的时间窗里上传的那一条。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct ScanRecord {
    pub(crate) id: u64,
    pub(crate) commit_sha: String,
    pub(crate) category: String,
    pub(crate) results_count: Option<u64>,
    pub(crate) rules_count: Option<u64>,
    pub(crate) tool: Tool,
    pub(crate) created_at: String,
}

/// 一个语言的一份回执：能证明「这个提交的这棵树上做过一次这样的分析」的事实。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Receipt {
    pub(crate) schema: u32,
    pub(crate) repository: String,
    pub(crate) run: RunRef,
    pub(crate) event: String,
    pub(crate) language: String,
    /// PR 事件上检出的 `refs/pull/<号>/merge` 里的号，取自 job 日志里的检出命令；
    /// 别的事件没有。
    pub(crate) pull_number: Option<u64>,
    pub(crate) job: u64,
    pub(crate) checkout_commit: String,
    pub(crate) source_tree: String,
    pub(crate) runner: Runner,
    pub(crate) action: Action,
    pub(crate) inputs: Inputs,
    /// 日志里生效的配置内容（action 合成之后的）与它的摘要。
    pub(crate) config: String,
    pub(crate) config_digest: String,
    pub(crate) cli_version: String,
    pub(crate) packs: Vec<Pack>,
    pub(crate) queries_loaded: u32,
    /// 加载的查询集合的摘要：路径去掉工具缓存目录前缀，排序去重后逐行。
    pub(crate) queries_digest: String,
    pub(crate) mode: Mode,
    /// 代码扫描里绑到这次 job 的那条记录。查不到不等于没上传：合并组的组分支合并后
    /// 删除，分析也会过期；重跑会顶替旧的上传。绑不到时留空，结果对照不比，原因
    /// 写在 `code_scanning_note`。
    pub(crate) code_scanning: Option<ScanRecord>,
    #[serde(default)]
    pub(crate) code_scanning_note: Option<String>,
}

impl Receipt {
    /// 回执里会影响分析结果的字段逐项比较。检出提交与源码树由调用方单独比，
    /// 分析方式两侧本来就不同，另列。
    fn binding_differences(&self, other: &Self) -> Vec<String> {
        let mut differences = Vec::new();
        let mut note = |field: &str, left: String, right: String| {
            if left != right {
                differences.push(format!("{field}：{left} 对 {right}"));
            }
        };
        note(
            "runner 镜像",
            format!("{} {}", self.runner.image, self.runner.image_version),
            format!("{} {}", other.runner.image, other.runner.image_version),
        );
        note(
            "runner 版本",
            self.runner.runner_version.clone(),
            other.runner.runner_version.clone(),
        );
        note(
            "action init",
            self.action.init.clone(),
            other.action.init.clone(),
        );
        note(
            "action analyze",
            self.action.analyze.clone(),
            other.action.analyze.clone(),
        );
        note(
            "action 版本",
            self.action.version.clone(),
            other.action.version.clone(),
        );
        note(
            "languages",
            self.inputs.languages.clone(),
            other.inputs.languages.clone(),
        );
        note(
            "build mode",
            self.inputs.build_mode.clone(),
            other.inputs.build_mode.clone(),
        );
        note(
            "config",
            self.inputs.config_file.clone().unwrap_or_default(),
            other.inputs.config_file.clone().unwrap_or_default(),
        );
        note(
            "upload",
            self.inputs.upload.clone(),
            other.inputs.upload.clone(),
        );
        note(
            "skip-queries",
            self.inputs.skip_queries.to_string(),
            other.inputs.skip_queries.to_string(),
        );
        note(
            "配置内容",
            brief(&digest(comparable_config(self))),
            brief(&digest(comparable_config(other))),
        );
        note(
            "CodeQL CLI",
            self.cli_version.clone(),
            other.cli_version.clone(),
        );
        note("查询包", packs_text(&self.packs), packs_text(&other.packs));
        note(
            "加载的查询",
            format!("{} 条 {}", self.queries_loaded, brief(&self.queries_digest)),
            format!(
                "{} 条 {}",
                other.queries_loaded,
                brief(&other.queries_digest)
            ),
        );
        differences
    }

    fn mode_differences(&self, other: &Self) -> Vec<String> {
        let mut differences = Vec::new();
        if self.mode.diff_informed != other.mode.diff_informed {
            differences.push(format!(
                "按 diff 的分析：{} 对 {}",
                diff_text(&self.mode.diff_informed),
                diff_text(&other.mode.diff_informed)
            ));
        }
        if self.mode.baseline != other.mode.baseline {
            differences.push(format!(
                "基线：{} 对 {}",
                baseline_text(&self.mode.baseline),
                baseline_text(&other.mode.baseline)
            ));
        }
        differences
    }
}

fn brief(text: &str) -> String {
    text.chars().take(12).collect()
}

/// 按 diff 的分析阶段会往生效配置末尾追加的这一段过滤：PR 一侧有，合并组一侧没有。
/// 它属于分析方式，已单列，比较配置内容时不算。
const DIFF_INFORMED_FILTER: &str =
    "query-filters:\n  - exclude:\n      tags: exclude-from-incremental";

/// 配置内容拿来比较时的样子。没有配置时 action 打印的是 `{}`，按空算。那段追加的
/// 过滤只在日志写明做了按 diff 的分析、配置又正好以它结尾时去掉；别处出现的相同
/// 行、没做这一阶段却带着的，都是配置自己的内容，原样参与比较。
fn comparable_config(receipt: &Receipt) -> &str {
    let config = receipt.config.trim_end();
    if config.trim() == "{}" {
        return "";
    }
    let appended = matches!(receipt.mode.diff_informed, DiffInformed::Ranges { .. })
        .then(|| config.strip_suffix(DIFF_INFORMED_FILTER))
        .flatten();
    appended.map_or(config, |rest| rest.strip_suffix('\n').unwrap_or(rest))
}

fn packs_text(packs: &[Pack]) -> String {
    packs
        .iter()
        .map(|pack| format!("{}@{}", pack.name, pack.version))
        .collect::<Vec<_>>()
        .join(",")
}

fn diff_text(mode: &DiffInformed) -> String {
    match mode {
        DiffInformed::NotPullRequest => "没做（不是 PR 事件）".to_owned(),
        DiffInformed::NoRanges => "跳过（没有预先算好的 diff 范围）".to_owned(),
        DiffInformed::Ranges { ranges, files } => format!("做了（{ranges} 段，{files} 个文件）"),
        DiffInformed::Unknown => "读不出".to_owned(),
    }
}

fn baseline_text(mode: &Baseline) -> &'static str {
    match mode {
        Baseline::Calculated => "算了",
        Baseline::NotCalculated => "没算",
        Baseline::Unknown => "读不出",
    }
}

/// 一个语言上的分析：真实做过才有回执，否则只有不产出的原因。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
// 一次运行里每个语言一个值，个数是个位数；为回执的大小去装箱徒增一层间接。
#[allow(clippy::large_enum_variant)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Analysis {
    Real {
        receipt: Receipt,
    },
    NotReal {
        language: String,
        reason: String,
        /// 这个 job 的日志里检出的是哪个 PR 的合并引用；不是 PR 事件、日志取不到
        /// 或者里面没有 PR 号，就是没有。
        pull_number: Option<u64>,
    },
}

impl Analysis {
    fn language(&self) -> &str {
        match self {
            Analysis::Real { receipt } => &receipt.language,
            Analysis::NotReal { language, .. } => language,
        }
    }

    fn pull_number(&self) -> Option<u64> {
        match self {
            Analysis::Real { receipt } => receipt.pull_number,
            Analysis::NotReal { pull_number, .. } => *pull_number,
        }
    }
}

// ---------------------------------------------------------------------------
// 两侧比较
// ---------------------------------------------------------------------------

/// 判为不等价时缺的是哪一样。命中率报告要把失败与缺失分开列，所以按来源分类。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Missing {
    /// PR 头提交上没有 CodeQL 运行。
    PullRun,
    /// PR 头提交上更新的 CodeQL 运行确认不了属于哪个 PR（日志取不到、没有 Analyze
    /// job）：它可能就是这个 PR 更新的一次运行，不拿更旧的运行比。
    PullRunUnattributed,
    /// PR 头提交上的 CodeQL 运行都证实是别的 PR 的。
    PullRunForeign,
    /// 合并提交上没有合并组的 CodeQL 运行。
    GroupRun,
    /// 两侧都没有这个语言的真实分析：没有 job，或者都走了 skip 分支。
    Neither,
    /// PR 一侧没有真实分析（skip、失败、取消、读不出）。
    PullNotReal,
    /// 合并组一侧没有真实分析。
    GroupNotReal,
}

impl Missing {
    fn text(self) -> &'static str {
        match self {
            Missing::PullRun => "PR 头提交上没有 CodeQL 运行",
            Missing::PullRunUnattributed => "PR 头提交上有确认不了归属的 CodeQL 运行",
            Missing::PullRunForeign => "PR 头提交上的 CodeQL 运行都是别的 PR 的",
            Missing::GroupRun => "合并提交上没有合并组的 CodeQL 运行",
            Missing::Neither => "两侧都没有真实分析",
            Missing::PullNotReal => "PR 一侧没有真实分析",
            Missing::GroupNotReal => "合并组一侧没有真实分析",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    SameTree,
    DifferentTree,
    NotEquivalent,
}

/// 一个语言的判定。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct LanguageVerdict {
    pub(crate) language: String,
    pub(crate) pull_tree: Option<String>,
    pub(crate) group_tree: Option<String>,
    pub(crate) pull_run: Option<RunRef>,
    pub(crate) group_run: Option<RunRef>,
    pub(crate) verdict: Verdict,
    /// 两侧都有回执时，会影响分析结果的字段的差异。
    pub(crate) differences: Vec<String>,
    /// 两侧都有回执时，分析方式上的差异（不改变判定）。
    pub(crate) mode_differences: Vec<String>,
    /// 两侧代码扫描里这次分析的记录；查不到的一侧留空。早先的逐 PR 脚本没有这两项，
    /// 读的时候按没有处理。
    #[serde(default)]
    pub(crate) pull_scanning: Option<ScanRecord>,
    #[serde(default)]
    pub(crate) group_scanning: Option<ScanRecord>,
    /// 没有回执的原因。
    pub(crate) reason: Option<String>,
    pub(crate) missing: Option<Missing>,
}

/// 两侧的代码扫描记录都在时的结果对照。它不是回执的差异，是同树两侧分析方式的
/// 差别落在结果上的样子。
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Same,
    Different(String),
    /// 至少一侧的结果数或规则数读不到：读不到不等于一致，比不了就不比。
    Unknown,
}

impl LanguageVerdict {
    fn outcome(&self) -> Option<Outcome> {
        let (pull, group) = (self.pull_scanning.as_ref()?, self.group_scanning.as_ref()?);
        let (Some(pull_results), Some(group_results)) = (pull.results_count, group.results_count)
        else {
            return Some(Outcome::Unknown);
        };
        let (Some(pull_rules), Some(group_rules)) = (pull.rules_count, group.rules_count) else {
            return Some(Outcome::Unknown);
        };
        if pull_results == group_results && pull_rules == group_rules {
            Some(Outcome::Same)
        } else {
            Some(Outcome::Different(format!(
                "代码扫描结果：PR {}，合并组 {}",
                results_text(pull),
                results_text(group)
            )))
        }
    }
}

fn results_text(scan: &ScanRecord) -> String {
    let count = |value: Option<u64>| value.map_or("未知".to_owned(), |value| value.to_string());
    format!(
        "{} 条结果、{} 条规则",
        count(scan.results_count),
        count(scan.rules_count)
    )
}

/// 一个 PR 的两侧比较。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Comparison {
    pub(crate) schema: u32,
    pub(crate) repository: String,
    pub(crate) pull: u64,
    pub(crate) pull_head: String,
    pub(crate) merge_commit: String,
    pub(crate) pull_run: Option<RunRef>,
    pub(crate) group_run: Option<RunRef>,
    pub(crate) languages: Vec<LanguageVerdict>,
    pub(crate) verdict: Verdict,
    /// 判为不等价时缺的是哪一样。
    pub(crate) missing: Option<Missing>,
}

impl Comparison {
    fn new(repository: &str, pull: u64, pull_head: &str, merge_commit: &str) -> Self {
        Comparison {
            schema: 1,
            repository: repository.to_owned(),
            pull,
            pull_head: pull_head.to_owned(),
            merge_commit: merge_commit.to_owned(),
            pull_run: None,
            group_run: None,
            languages: Vec::new(),
            verdict: Verdict::NotEquivalent,
            missing: None,
        }
    }

    /// 给人看的逐语言判定。
    fn markdown(&self) -> String {
        let mut lines = vec![format!("#{}：{}", self.pull, verdict_text(self.verdict))];
        for language in &self.languages {
            let name = language.language.as_str();
            let trees = match (&language.pull_tree, &language.group_tree) {
                (Some(left), Some(right)) => {
                    format!("PR 树 {}，合并组树 {}。", short(left), short(right))
                }
                _ => String::new(),
            };
            let reason = language
                .reason
                .as_ref()
                .map(|reason| format!("{reason}。"))
                .unwrap_or_default();
            lines.push(format!(
                "- {}：{}。{trees}{reason}",
                name,
                verdict_text(language.verdict)
            ));
            for difference in &language.differences {
                lines.push(format!("  - 回执不一致：{difference}"));
            }
            for difference in &language.mode_differences {
                lines.push(format!("  - 分析方式不同：{difference}"));
            }
            match language.outcome() {
                Some(Outcome::Different(outcome)) => {
                    lines.push(format!("  - 结果不同：{outcome}"));
                }
                Some(Outcome::Unknown) => {
                    lines.push("  - 结果对照：有一侧的结果数或规则数读不出，比不了".to_owned())
                }
                Some(Outcome::Same) | None => {}
            }
        }
        lines.join("\n")
    }

    fn finish(&mut self) {
        self.verdict = overall(&self.languages);
        self.missing = overall_missing(&self.languages);
    }
}

fn verdict_text(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::SameTree => "同树",
        Verdict::DifferentTree => "不同树",
        Verdict::NotEquivalent => "不等价",
    }
}

fn short(oid: &str) -> String {
    oid.chars().take(9).collect()
}

fn overall(languages: &[LanguageVerdict]) -> Verdict {
    if languages.is_empty() || languages.iter().any(|language| language.missing.is_some()) {
        Verdict::NotEquivalent
    } else if languages
        .iter()
        .any(|language| language.verdict == Verdict::DifferentTree)
    {
        Verdict::DifferentTree
    } else {
        Verdict::SameTree
    }
}

/// 缺的那样按 `Missing` 的声明顺序取第一个：先看运行在不在，再看分析真不真实。
fn overall_missing(languages: &[LanguageVerdict]) -> Option<Missing> {
    languages
        .iter()
        .filter_map(|language| language.missing)
        .min()
}

/// 比较一个已合并 PR 的两侧，`expected` 是 workflow 应当分析的语言。配对规则：
/// PR 一侧取头提交上最后一次证实属于这个 PR 的 CodeQL 运行（比它更新的运行有
/// 确认不了归属的，就不比，不拿更旧的顶上），合并组一侧取合并提交上最后一次
/// 合并组运行；哪一侧没有运行就判不等价。预期语言清单里两侧运行都没有的语言也
/// 各占一行，记成两侧都没有，不让它悄悄消失。
fn compare_pull(
    github: &Github<'_>,
    pull: u64,
    expected: &BTreeSet<String>,
) -> Result<Comparison, String> {
    let request: Pull = github.json(&format!("pulls/{pull}"), "PR")?;
    // 没合并的 PR 也带着测试合并提交，它不是样本。
    if !request.merged {
        return Err(format!("PR #{pull} 没有合并，不能比较两侧"));
    }
    let Some(merge_commit) = request.merge_commit_sha.clone() else {
        return Err(format!("PR #{pull} 已合并却没有合并提交，不能比较两侧"));
    };
    let mut comparison = Comparison::new(github.repository, pull, &request.head.sha, &merge_commit);
    let pull_candidates = newest_first(
        github,
        &format!(
            "actions/workflows/{WORKFLOW_ID}/runs?event=pull_request&head_sha={}&per_page=20",
            request.head.sha
        ),
    )?;
    let group_run = newest_run(
        github,
        &format!(
            "actions/workflows/{WORKFLOW_ID}/runs?event=merge_group&head_sha={merge_commit}&per_page=20"
        ),
    )?;
    let pull_side = own_run(github, pull, &request.head.reference, pull_candidates)?;
    comparison.pull_run = pull_side.run.clone();
    comparison.group_run = group_run.as_ref().map(reference);
    let group = match &group_run {
        Some(run) => Side {
            run: Some(reference(run)),
            missing: None,
            analyses: analyse_run(github, run, None)?,
        },
        None => Side::missing(Missing::GroupRun, "合并组一侧没有 CodeQL 运行"),
    };
    comparison.languages = compare_languages(&pull_side, &group, expected);
    comparison.finish();
    Ok(comparison)
}

fn reference(run: &Run) -> RunRef {
    RunRef {
        id: run.id,
        attempt: run.run_attempt,
    }
}

/// 一侧拿来比较的东西：有运行就是它的身份与分析，没有就是缺的原因。
struct Side {
    run: Option<RunRef>,
    missing: Option<(Missing, String)>,
    analyses: Vec<Analysis>,
}

impl Side {
    fn missing(missing: Missing, reason: &str) -> Self {
        Side {
            run: None,
            missing: Some((missing, reason.to_owned())),
            analyses: Vec::new(),
        }
    }
}

/// 运行清单自带的归属证据，不依赖 job 日志：`pull_requests` 里有这个 PR 就是它的，
/// 只有别的 PR、或者分支名与这个 PR 的头分支不同，就是别的 PR 的。都没有（PR
/// 合并后 `pull_requests` 是空的）就什么都证明不了。头分支在运行之后改过名时，
/// 改名前的那次运行会按别的 PR 的处理，宁可少比一次。
fn listed_owner(run: &Run, pull: u64, head_branch: &str) -> Option<bool> {
    let listed: Vec<u64> = run.pull_requests.iter().map(|item| item.number).collect();
    if listed.contains(&pull) {
        Some(true)
    } else if !listed.is_empty() || run.head_branch != head_branch {
        Some(false)
    } else {
        None
    }
}

/// PR 一侧的运行与分析。头提交上的 CodeQL 运行不一定属于这个 PR（同一个头提交
/// 可以是不同目标分支的 PR），`candidates` 从新的到旧的逐个看：证实是别的 PR 的
/// 跳过；证实是这个 PR 的就是它。归属先看清单自带的证据，再看 job 日志里的检出
/// 命令（skip 分支的 job 也有这一行）。有候选确认不了归属时停下，记成不可比——它
/// 可能就是这个 PR 更新的一次运行，不拿更旧的运行当最新。候选全是别的 PR 的另记
/// 一类，原因里带上。
fn own_run(
    github: &Github<'_>,
    pull: u64,
    head_branch: &str,
    candidates: Vec<Run>,
) -> Result<Side, String> {
    if candidates.is_empty() {
        return Ok(Side::missing(Missing::PullRun, "PR 一侧没有 CodeQL 运行"));
    }
    let mut foreign = Vec::new();
    for run in candidates {
        if listed_owner(&run, pull, head_branch) == Some(false) {
            foreign.push(format!("运行 {} 是别的 PR 的", run.id));
            continue;
        }
        let analyses = analyse_run(github, &run, Some(pull))?;
        let seen: BTreeSet<u64> = analyses.iter().filter_map(Analysis::pull_number).collect();
        if seen.contains(&pull) || listed_owner(&run, pull, head_branch) == Some(true) {
            return Ok(Side {
                run: Some(reference(&run)),
                missing: None,
                analyses,
            });
        }
        if seen.is_empty() {
            let why = analyses
                .iter()
                .find_map(|analysis| match analysis {
                    Analysis::NotReal { reason, .. } => Some(reason.as_str()),
                    Analysis::Real { .. } => None,
                })
                .unwrap_or("没有 Analyze job");
            return Ok(Side::missing(
                Missing::PullRunUnattributed,
                &format!(
                    "PR 头提交上的 CodeQL 运行 {} 确认不了属于哪个 PR，不拿更旧的运行比：{why}",
                    run.id
                ),
            ));
        }
        foreign.push(format!(
            "运行 {} 检出的是 {} 的合并引用",
            run.id,
            seen.iter()
                .map(|number| format!("PR #{number}"))
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    Ok(Side::missing(
        Missing::PullRunForeign,
        &format!(
            "PR 头提交上的 CodeQL 运行都是别的 PR 的：{}",
            foreign.join("；")
        ),
    ))
}

/// 一组条件下 CodeQL 运行的候选，新的在前。没有就是没有，不猜。
fn newest_first(github: &Github<'_>, path: &str) -> Result<Vec<Run>, String> {
    let runs: Runs = github.json(path, "CodeQL 运行清单")?;
    let mut runs: Vec<Run> = runs
        .workflow_runs
        .into_iter()
        .filter(|run| run.path == WORKFLOW)
        .collect();
    runs.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then(right.id.cmp(&left.id))
    });
    Ok(runs)
}

/// 一组条件下最新的 CodeQL 运行。
fn newest_run(github: &Github<'_>, path: &str) -> Result<Option<Run>, String> {
    Ok(newest_first(github, path)?.into_iter().next())
}

/// 逐语言的判定：预期语言清单加上两侧运行里出现过的语言，各占一行。
fn compare_languages(
    pull: &Side,
    group: &Side,
    expected: &BTreeSet<String>,
) -> Vec<LanguageVerdict> {
    let mut languages = expected.clone();
    languages.extend(pull.analyses.iter().map(|a| a.language().to_owned()));
    languages.extend(group.analyses.iter().map(|a| a.language().to_owned()));
    languages
        .into_iter()
        .map(|language| compare_language(&language, pull, group))
        .collect()
}

/// 一侧的分析里这个语言的那一份。
fn analysis_for<'a>(analyses: &'a [Analysis], language: &str) -> Option<&'a Analysis> {
    analyses
        .iter()
        .find(|analysis| analysis.language() == language)
}

fn compare_language(language: &str, pull: &Side, group: &Side) -> LanguageVerdict {
    let mut verdict = LanguageVerdict {
        language: language.to_owned(),
        pull_tree: None,
        group_tree: None,
        pull_run: None,
        group_run: None,
        verdict: Verdict::NotEquivalent,
        differences: Vec::new(),
        mode_differences: Vec::new(),
        pull_scanning: None,
        group_scanning: None,
        reason: None,
        missing: None,
    };
    let mut absent = |missing: Missing, reason: &str| {
        verdict.missing = Some(missing);
        verdict.reason = Some(reason.to_owned());
    };
    if let Some((missing, reason)) = &pull.missing {
        absent(*missing, reason);
        return verdict;
    }
    if let Some((missing, reason)) = &group.missing {
        absent(*missing, reason);
        return verdict;
    }
    match (
        analysis_for(&pull.analyses, language),
        analysis_for(&group.analyses, language),
    ) {
        (None, None) => absent(Missing::Neither, "两侧都没有这个语言的 job"),
        (None, Some(_)) => absent(Missing::PullNotReal, "PR 一侧没有这个语言的 job"),
        (Some(_), None) => absent(Missing::GroupNotReal, "合并组一侧没有这个语言的 job"),
        (Some(Analysis::NotReal { reason, .. }), Some(Analysis::NotReal { reason: other, .. })) => {
            absent(
                Missing::Neither,
                &format!("PR 一侧：{reason}；合并组一侧：{other}"),
            )
        }
        (Some(Analysis::NotReal { reason, .. }), _) => {
            absent(Missing::PullNotReal, &format!("PR 一侧：{reason}"))
        }
        (_, Some(Analysis::NotReal { reason, .. })) => {
            absent(Missing::GroupNotReal, &format!("合并组一侧：{reason}"))
        }
        (Some(Analysis::Real { receipt: left }), Some(Analysis::Real { receipt: right })) => {
            verdict.pull_tree = Some(left.source_tree.clone());
            verdict.group_tree = Some(right.source_tree.clone());
            verdict.pull_run = Some(left.run.clone());
            verdict.group_run = Some(right.run.clone());
            verdict.differences = left.binding_differences(right);
            verdict.mode_differences = left.mode_differences(right);
            verdict.pull_scanning = left.code_scanning.clone();
            verdict.group_scanning = right.code_scanning.clone();
            verdict.verdict = if left.source_tree == right.source_tree {
                Verdict::SameTree
            } else {
                Verdict::DifferentTree
            };
        }
    }
    verdict
}

// ---------------------------------------------------------------------------
// 取数：一次运行，一个语言的 job
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    run_attempt: u64,
    event: String,
    path: String,
    head_branch: String,
    created_at: String,
    /// 运行清单自带的 PR 号。PR 合并后这里是空的，什么都证明不了。
    #[serde(default)]
    pull_requests: Vec<RunPull>,
}

#[derive(Deserialize)]
struct RunPull {
    number: u64,
}

#[derive(Deserialize)]
struct Pull {
    head: PullRef,
    /// 已合并的 PR 上是合并提交。没合并的 PR 也带着测试合并提交，所以是不是
    /// 合并过只看 `merged`。
    merge_commit_sha: Option<String>,
    #[serde(default)]
    merged: bool,
}

#[derive(Deserialize)]
struct PullRef {
    sha: String,
    /// PR 头分支的名字，与 `pull_request` 运行的 `head_branch` 对得上。
    #[serde(rename = "ref")]
    reference: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    name: String,
    conclusion: Option<String>,
    steps: Vec<Step>,
    /// 这个 job 的时间窗，结果的上传落在里面。接口给的是同一格式的 UTC 时间，
    /// 字典序就是时间先后。
    started_at: Option<String>,
    completed_at: Option<String>,
}

#[derive(Deserialize)]
struct Step {
    name: String,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct Commit {
    tree: Tree,
}

#[derive(Deserialize)]
struct Tree {
    sha: String,
}

/// `code-scanning/analyses`（返回的是数组）的一项。字段齐全的原始文档另有两个计数字段，这里只取
/// 回执要用的。
#[derive(Deserialize)]
struct Scan {
    id: u64,
    commit_sha: String,
    category: String,
    results_count: Option<u64>,
    rules_count: Option<u64>,
    tool: Tool,
    created_at: String,
}

fn fetch_run(github: &Github<'_>, id: u64) -> Result<Run, String> {
    let run: Run = github.json(&format!("actions/runs/{id}"), "CodeQL 运行")?;
    Ok(run)
}

/// 取一次运行里每个 `Analyze (<语言>)` job 的分析。读不到运行或 job 清单时整次
/// 报错；单个语言读不出回执只让这个语言没有回执。`expected_pull` 给了时每个 job
/// 先核对它检出的是不是那个 PR 的合并引用。
fn analyse_run(
    github: &Github<'_>,
    run: &Run,
    expected_pull: Option<u64>,
) -> Result<Vec<Analysis>, String> {
    let jobs: Jobs = github.json(
        &format!(
            "actions/runs/{}/attempts/{}/jobs?per_page=100",
            run.id, run.run_attempt
        ),
        "CodeQL 运行的 job 清单",
    )?;
    Ok(jobs
        .jobs
        .iter()
        .filter(|job| job.name.starts_with("Analyze ("))
        .map(|job| analyse_job(github, run, job, expected_pull))
        .collect())
}

/// 代码扫描里这次分析的状态：按引用取全部分析，按检出的提交与类别筛，再绑到这个
/// job 的时间窗里上传的那一条。
enum ScanState {
    Recorded(ScanRecord),
    /// 这个引用下一份分析都没有（或取不到引用）：查不到不等于没上传。
    Absent,
    /// 有分析，但没有挂在检出的提交上。
    Elsewhere,
    /// 挂在检出的提交上，却一条规则都没有：空的 SARIF 不是分析证据。
    Empty,
    /// 挂在检出提交上的记录不是这个 job 时间窗里上传的。同一个提交、类别、引用
    /// 只留最新一次上传，重跑会顶替旧的那次：借不到自己那次，结果不可比。
    Replaced {
        created_at: String,
        window: String,
    },
    /// 时间窗里落在检出提交上的不止一条，分不清是哪一条。
    Ambiguous(usize),
    /// 读不到这个 job 的时间窗，没法确认是哪一次上传。
    NoWindow,
}

/// 一个 `Analyze (<语言>)` job 的分析。日志只取一次：`expected_pull` 给了时先看它
/// 确认这个 job 检出的是那个 PR 的合并引用，不是的没有回执；真实分析的事实也从
/// 它读。
fn analyse_job(github: &Github<'_>, run: &Run, job: &Job, expected_pull: Option<u64>) -> Analysis {
    let language = job
        .name
        .strip_prefix("Analyze (")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(&job.name)
        .to_owned();
    let step = |name: &str| {
        job.steps
            .iter()
            .find(|step| step.name == name)
            .and_then(|step| step.conclusion.as_deref())
            .unwrap_or("没有这一步")
            .to_owned()
    };
    let skipped = step("Skip CodeQL analysis for non-source paths") == "success";
    let ran = job.conclusion.as_deref() == Some("success")
        && step("Initialize CodeQL") == "success"
        && step("Analyze") == "success";
    let log = github.job_log(job.id);
    let pull_number = log.as_ref().ok().and_then(|log| pull_number_in(log));
    let not_real = |reason: String| Analysis::NotReal {
        language: language.clone(),
        reason,
        pull_number,
    };
    // 要求了归属而这个 job 证明不了：检出了别的 PR 的合并引用、读不出 PR 号，或者
    // 日志取不到。
    let foreign = match expected_pull {
        Some(expected) if pull_number != Some(expected) => Some(expected),
        _ => None,
    };
    if let Some(expected) = foreign {
        return not_real(match pull_number {
            Some(other) => {
                format!("检出的是 PR #{other} 的合并引用，不是 PR #{expected} 的")
            }
            None => match log.as_ref() {
                Err(error) => format!(
                    "读不出 job {} 的日志，确认不了属于 PR #{expected}：{error}",
                    job.id
                ),
                Ok(_) => format!(
                    "job {} 的日志里读不出检出的 PR 号，确认不了属于 PR #{expected}",
                    job.id
                ),
            },
        });
    }
    if skipped {
        return not_real("skip 分支：路径检测判定没有适用的源码路径，没有执行分析".to_owned());
    }
    if !ran {
        return not_real(format!(
            "没有成功执行：job {}，Initialize CodeQL {}，Analyze {}",
            job.conclusion.as_deref().unwrap_or("没有结论"),
            step("Initialize CodeQL"),
            step("Analyze")
        ));
    }
    let log = match log {
        Ok(log) => log,
        Err(reason) => return not_real(format!("读不出 job {} 的日志：{reason}", job.id)),
    };
    let facts = match JobFacts::parse(&log, &language) {
        Ok(facts) => facts,
        Err(reason) => return not_real(format!("job {} 的{reason}", job.id)),
    };
    let Some(source_tree) = tree_of(github, &facts.checkout_commit) else {
        return not_real(format!("取不到检出提交 {} 的源码树", facts.checkout_commit));
    };
    let scan_ref = scan_ref(run, &facts).unwrap_or_else(|| "（取不到引用）".to_owned());
    let (code_scanning, code_scanning_note) = match scan_state(github, run, &facts, job) {
        Ok(state) => match state {
            ScanState::Recorded(record) => (Some(record), None),
            ScanState::Absent => (
                None,
                Some(format!("代码扫描的 {scan_ref} 下一份分析都没有")),
            ),
            ScanState::Elsewhere => {
                return not_real(format!(
                    "代码扫描的 {scan_ref} 下没有挂在检出提交 {} 上的分析",
                    facts.checkout_commit
                ));
            }
            ScanState::Empty => {
                return not_real("代码扫描里这次分析一条规则都没有，是空的 SARIF".to_owned());
            }
            ScanState::Replaced { created_at, window } => (
                None,
                Some(format!(
                    "挂在检出提交上的记录创建于 {created_at}，不在这个 job 的时间窗（{window}）里，是另一次上传的"
                )),
            ),
            ScanState::Ambiguous(count) => (
                None,
                Some(format!(
                    "这个 job 的时间窗里有 {count} 条挂在检出提交上的记录，分不清是哪一条"
                )),
            ),
            ScanState::NoWindow => (
                None,
                Some("读不到这个 job 的时间窗，确认不了是哪一次上传".to_owned()),
            ),
        },
        Err(reason) => return not_real(reason),
    };
    Analysis::Real {
        receipt: Receipt {
            schema: 1,
            repository: github.repository.to_owned(),
            run: RunRef {
                id: run.id,
                attempt: run.run_attempt,
            },
            event: run.event.clone(),
            language,
            pull_number: facts.pull_number,
            job: job.id,
            checkout_commit: facts.checkout_commit,
            source_tree,
            runner: facts.runner,
            action: facts.action,
            inputs: facts.inputs,
            config: facts.config,
            config_digest: facts.config_digest,
            cli_version: facts.cli_version,
            packs: facts.packs,
            queries_loaded: facts.queries_loaded,
            queries_digest: facts.queries_digest,
            mode: Mode {
                diff_informed: facts.diff_informed,
                baseline: facts.baseline,
            },
            code_scanning,
            code_scanning_note,
        },
    }
}

/// 检出提交的 tree。提交对象取不到（比如合并快照已被回收）就是取不到。
fn tree_of(github: &Github<'_>, commit: &str) -> Option<String> {
    let commit: Commit = github
        .json(&format!("git/commits/{commit}"), "检出提交")
        .ok()?;
    (commit.tree.sha.len() == 40 && commit.tree.sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(commit.tree.sha)
}

/// 这次分析挂在代码扫描的哪个引用下：PR 事件是 `refs/pull/<号>/merge`，其余事件
/// 是运行头所在的分支。PR 号取自 job 日志里的检出命令。
fn scan_ref(run: &Run, facts: &JobFacts) -> Option<String> {
    match run.event.as_str() {
        "pull_request" => facts
            .pull_number
            .map(|number| format!("refs/pull/{number}/merge")),
        _ => Some(format!("refs/heads/{}", run.head_branch)),
    }
}

/// 一个引用下的代码扫描分析，分页取全：接口新的在前、每页最多 100 条，取到不满
/// 一页为止。只看第一页时，这个引用下后来的记录一多，挂在这次提交上的那条就落到
/// 后面去了。
fn all_scans(github: &Github<'_>, scan_ref: &str) -> Result<Vec<Scan>, String> {
    const PER_PAGE: usize = 100;
    const MAX_PAGES: usize = 100;
    let mut scans = Vec::new();
    for page in 1..=MAX_PAGES {
        let batch: Vec<Scan> = github.json(
            &format!("code-scanning/analyses?ref={scan_ref}&per_page={PER_PAGE}&page={page}"),
            "代码扫描分析",
        )?;
        let full = batch.len() == PER_PAGE;
        scans.extend(batch);
        if !full {
            return Ok(scans);
        }
    }
    Err(format!(
        "代码扫描的 {scan_ref} 下超过 {} 条分析，取不全",
        PER_PAGE * MAX_PAGES
    ))
}

/// 这个 job 的时间窗，写成接口给的原样时间。
fn window(job: &Job) -> Option<(String, String)> {
    Some((job.started_at.clone()?, job.completed_at.clone()?))
}

/// 接口给的时间取到秒（`YYYY-MM-DDTHH:MM:SS`）：后面带不带小数秒，都能按字典序
/// 比先后。
fn to_the_second(time: &str) -> &str {
    time.get(..19).unwrap_or(time)
}

fn scan_state(
    github: &Github<'_>,
    run: &Run,
    facts: &JobFacts,
    job: &Job,
) -> Result<ScanState, String> {
    let Some(scan_ref) = scan_ref(run, facts) else {
        return Ok(ScanState::Absent);
    };
    let scans = all_scans(github, &scan_ref)?;
    // 接口的 `language` 过滤实测不生效，按类别在本地筛。同一个提交上另一种语言的
    // 记录会落进这个 job 的时间窗（两个 job 并行），所以类别和时间窗都要对上。
    let mut mine: Vec<&Scan> = scans
        .iter()
        .filter(|scan| {
            scan.commit_sha == facts.checkout_commit && scan.category == facts.inputs.category
        })
        .collect();
    mine.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    let Some(newest) = mine.first() else {
        return Ok(if scans.is_empty() {
            ScanState::Absent
        } else {
            ScanState::Elsewhere
        });
    };
    let Some((start, end)) = window(job) else {
        return Ok(ScanState::NoWindow);
    };
    let inside: Vec<&Scan> = mine
        .iter()
        .copied()
        .filter(|scan| {
            to_the_second(&scan.created_at) >= to_the_second(&start)
                && to_the_second(&scan.created_at) <= to_the_second(&end)
        })
        .collect();
    let [scan] = inside.as_slice() else {
        return Ok(if inside.is_empty() {
            ScanState::Replaced {
                created_at: newest.created_at.clone(),
                window: format!("{start} 到 {end}"),
            }
        } else {
            ScanState::Ambiguous(inside.len())
        });
    };
    if scan.rules_count == Some(0) {
        return Ok(ScanState::Empty);
    }
    Ok(ScanState::Recorded(ScanRecord {
        id: scan.id,
        commit_sha: scan.commit_sha.clone(),
        category: scan.category.clone(),
        results_count: scan.results_count,
        rules_count: scan.rules_count,
        tool: scan.tool.clone(),
        created_at: scan.created_at.clone(),
    }))
}

// ---------------------------------------------------------------------------
// job 日志
// ---------------------------------------------------------------------------

/// 一个 `Analyze (<语言>)` job 的日志里能读到的事实。
pub(crate) struct JobFacts {
    pub(crate) checkout_commit: String,
    /// PR 事件上检出的 `refs/pull/<号>/merge` 里的号；别的事件没有。
    pub(crate) pull_number: Option<u64>,
    pub(crate) runner: Runner,
    pub(crate) action: Action,
    pub(crate) inputs: Inputs,
    pub(crate) config: String,
    pub(crate) config_digest: String,
    pub(crate) cli_version: String,
    pub(crate) packs: Vec<Pack>,
    pub(crate) queries_loaded: u32,
    pub(crate) queries_digest: String,
    pub(crate) diff_informed: DiffInformed,
    pub(crate) baseline: Baseline,
}

impl JobFacts {
    /// 日志按行读。哪一项读不出就报哪一项，不拿默认值顶：回执里的事实要么读到
    /// 了，要么这份回执不产出。`language` 是 job 名里的语言，日志里的语言与
    /// build mode 输入要同它对得上。
    pub(crate) fn parse(log: &str, language: &str) -> Result<Self, String> {
        let cleaned: Vec<String> = log.split('\n').map(clean).collect();
        let lines: Vec<&str> = cleaned.iter().map(String::as_str).collect();
        let checkout_commit = after_command(&lines, "git log -1 --format=%H")
            .filter(|value| is_oid(value))
            .ok_or("日志里读不出实际检出的提交")?;
        let pull_number = lines.iter().find_map(|line| pull_number(line));
        let image = group(&lines, "Runner Image").ok_or("日志里读不出 runner 镜像")?;
        let runner_version = lines
            .iter()
            .find_map(|line| {
                line.strip_prefix("Current runner version: '")
                    .and_then(|rest| rest.strip_suffix('\''))
            })
            .ok_or("日志里读不出 runner 版本")?;
        let runner = Runner {
            image: field(&image, "Image: ")
                .ok_or("日志里读不出 runner 镜像名")?
                .to_owned(),
            image_version: field(&image, "Version: ")
                .ok_or("日志里读不出 runner 镜像版本")?
                .to_owned(),
            runner_version: runner_version.to_owned(),
        };
        let (init, init_sha) = step_block(&lines, "init")?;
        let (analyze, analyze_sha) = step_block(&lines, "analyze")?;
        let init_with = section(&init, "with:");
        let analyze_with = section(&analyze, "with:");
        let analyze_env = section(&analyze, "env:");
        let languages = input(&init_with, "languages", "init 的 languages 输入")?;
        let build_mode = input(&init_with, "build-mode", "init 的 build-mode 输入")?;
        let category = input(&analyze_with, "category", "analyze 的 category 输入")?;
        let upload = input(&analyze_with, "upload", "analyze 的 upload 输入")?;
        let skip_queries = match input(
            &analyze_with,
            "skip-queries",
            "analyze 的 skip-queries 输入",
        )? {
            "true" => true,
            "false" => false,
            other => return Err(format!("analyze 的 skip-queries 输入认不出：{other}")),
        };
        let version = input(
            &analyze_env,
            "CODEQL_ACTION_VERSION",
            "analyze 的环境变量 CODEQL_ACTION_VERSION",
        )?;
        let config = group(&lines, "Augmented user configuration file contents")
            .ok_or("日志里读不出生效的配置内容")?
            .join("\n");
        let cli_version = lines
            .iter()
            .find_map(|line| line.strip_prefix("Using CodeQL CLI version "))
            .and_then(|rest| rest.split(' ').next())
            .ok_or("日志里读不出 CodeQL CLI 版本")?;
        let packs = packs(&lines);
        if packs.is_empty() {
            return Err("日志里读不出查询包".to_owned());
        }
        let (queries_loaded, queries) = loaded_queries(&lines)?;
        let init_line = lines
            .iter()
            .find(|line| line.starts_with("[command]") && line.contains("codeql database init "))
            .ok_or("日志里读不出 database init 命令")?;
        let logged_language = init_line
            .split_whitespace()
            .find_map(|token| token.strip_prefix("--language="))
            .ok_or("日志里读不出 database init 的语言")?;
        if logged_language != language {
            return Err(format!(
                "database init 的语言是 {logged_language}，与 job 名里的 {language} 不一致"
            ));
        }
        if !init_line.contains(&format!("--build-mode={build_mode}")) {
            return Err(format!(
                "database init 的 build mode 与 init 输入的 {build_mode} 不一致"
            ));
        }
        if !lines
            .iter()
            .any(|line| line.starts_with("Successfully uploaded results"))
        {
            return Err("日志里没有上传成功的结果".to_owned());
        }
        Ok(Self {
            checkout_commit: checkout_commit.to_owned(),
            pull_number,
            runner,
            action: Action {
                init: init_sha,
                analyze: analyze_sha,
                version: version.to_owned(),
            },
            inputs: Inputs {
                languages: languages.to_owned(),
                build_mode: build_mode.to_owned(),
                config_file: init_with
                    .iter()
                    .find(|(name, _)| *name == "config-file")
                    .map(|&(_, value)| value.to_owned()),
                category: category.to_owned(),
                upload: upload.to_owned(),
                skip_queries,
            },
            config: config.clone(),
            config_digest: digest(&config),
            cli_version: cli_version.to_owned(),
            packs,
            queries_loaded,
            queries_digest: digest(&queries_digest_input(&queries)),
            diff_informed: diff_informed(&lines),
            baseline: baseline(init_line),
        })
    }
}

/// 去掉行首的时间戳、行尾的回车与终端控制序列。
fn clean(line: &str) -> String {
    let line = line.strip_prefix('\u{feff}').unwrap_or(line);
    let start = match line.find("Z ") {
        Some(at)
            if line[..at].bytes().all(|byte| {
                byte.is_ascii_digit()
                    || byte == b'-'
                    || byte == b'T'
                    || byte == b':'
                    || byte == b'.'
            }) =>
        {
            at + 2
        }
        _ => 0,
    };
    let mut text = String::with_capacity(line.len());
    let mut rest = line[start..].chars().peekable();
    while let Some(character) = rest.next() {
        if character != '\x1b' {
            text.push(character);
            continue;
        }
        // `ESC [ … m`：读到参数结束的那一个字母为止。
        if rest.peek() == Some(&'[') {
            rest.next();
            for next in rest.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    text.trim_end_matches('\r').to_owned()
}

fn is_oid(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 某条命令之后的第一行非空内容。
fn after_command<'a>(lines: &[&'a str], command: &str) -> Option<&'a str> {
    let at = lines.iter().position(|line| line.ends_with(command))?;
    lines[at + 1..]
        .iter()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim())
}

/// `##[group]<标题>` 到对应的 `##[endgroup]` 的正文。
fn group<'a>(lines: &[&'a str], title: &str) -> Option<Vec<&'a str>> {
    let header = format!("##[group]{title}");
    let start = lines.iter().position(|line| *line == header)?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| *line == "##[endgroup]")?
        + start
        + 1;
    Some(lines[start + 1..end].to_vec())
}

/// 某个 codeql-action 步骤的组：标题形如 `##[group]Run github/codeql-action/<名字>@<提交号>`。
fn step_block<'a>(lines: &[&'a str], step: &str) -> Result<(Vec<&'a str>, String), String> {
    let header = format!("##[group]Run github/codeql-action/{step}@");
    let start = lines
        .iter()
        .position(|line| line.starts_with(&header))
        .ok_or_else(|| format!("日志里读不出 {step} 步骤"))?;
    let sha = lines[start][header.len()..].trim().to_owned();
    if !is_oid(&sha) {
        return Err(format!(
            "{step} 步骤的 action 没有固定到 40 位的提交号：{sha}"
        ));
    }
    let end = lines[start + 1..]
        .iter()
        .position(|line| *line == "##[endgroup]")
        .ok_or_else(|| format!("日志里 {step} 步骤的组没有结束"))?
        + start
        + 1;
    Ok((lines[start + 1..end].to_vec(), sha))
}

/// `with:` 或 `env:` 之后形如 `  名字: 值` 的行；缩进更深的多行值不算。
fn section<'a>(block: &[&'a str], name: &str) -> Vec<(&'a str, &'a str)> {
    let Some(start) = block.iter().position(|line| *line == name) else {
        return Vec::new();
    };
    block[start + 1..]
        .iter()
        .filter_map(|line| {
            let rest = line.strip_prefix("  ")?;
            if rest.starts_with(' ') {
                return None;
            }
            let (key, value) = rest.split_once(": ")?;
            (!key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'))
            .then_some((key, value))
        })
        .collect()
}

/// 某个输入的取值；没有这一项就读不出。
/// 某个输入的取值；没有这一项就读不出。
fn input<'a>(entries: &[(&'a str, &'a str)], key: &str, what: &str) -> Result<&'a str, String> {
    entries
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| *value)
        .ok_or_else(|| format!("日志里读不出{what}"))
}

fn field<'a>(block: &[&'a str], prefix: &str) -> Option<&'a str> {
    block.iter().find_map(|line| line.strip_prefix(prefix))
}

fn pull_number(line: &str) -> Option<u64> {
    let at = line.find("refs/remotes/pull/")?;
    let rest = &line[at + "refs/remotes/pull/".len()..];
    let (digits, _) = rest.split_once("/merge")?;
    digits.parse().ok()
}

/// 整份日志里检出的是哪个 PR 的合并引用。
fn pull_number_in(log: &str) -> Option<u64> {
    log.split('\n').find_map(|line| pull_number(&clean(line)))
}

/// 日志里 `Recording pack reference <包> at <目录>/<版本>.` 的查询包，按首次出现的顺序。
fn packs(lines: &[&str]) -> Vec<Pack> {
    let mut packs: Vec<Pack> = Vec::new();
    for line in lines {
        let Some(rest) = line.strip_prefix("Recording pack reference ") else {
            continue;
        };
        let Some((name, path)) = rest.split_once(" at ") else {
            continue;
        };
        let Some(path) = path.strip_suffix('.') else {
            continue;
        };
        let Some((directory, version)) = path.rsplit_once('/') else {
            continue;
        };
        if version.is_empty() || !directory.ends_with(&format!("/{name}")) {
            continue;
        }
        if !packs.iter().any(|pack| pack.name == name) {
            packs.push(Pack {
                name: name.to_owned(),
                version: version.to_owned(),
            });
        }
    }
    packs
}

/// `[i/N] Loaded …` 的行：序号要连续，最后一行的总数要与条数相同。返回条数与
/// 加载的查询（`Loaded ` 之后、句末的点之前的内容）。
fn loaded_queries(lines: &[&str]) -> Result<(u32, Vec<String>), String> {
    let mut count = 0u32;
    let mut total = None;
    let mut queries = Vec::new();
    for line in lines {
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some((index, rest)) = rest.split_once('/') else {
            continue;
        };
        let Some((denominator, rest)) = rest.split_once(']') else {
            continue;
        };
        let Some(path) = rest.strip_prefix(" Loaded ") else {
            continue;
        };
        let (Ok(index), Ok(denominator)) = (index.parse::<u32>(), denominator.parse::<u32>())
        else {
            continue;
        };
        if index != count + 1 {
            return Err(format!("加载的查询序号从 {count} 跳到 {index}"));
        }
        count = index;
        total = Some(denominator);
        queries.push(path.trim_end_matches('.').to_owned());
    }
    match total {
        Some(total) if count == total && count > 0 => Ok((count, queries)),
        Some(total) if count > 0 => {
            Err(format!("日志报加载 {total} 条查询，数出来只有 {count} 条"))
        }
        _ => Err("日志里读不出加载的查询".to_owned()),
    }
}

/// 加载的查询集合的摘要输入：路径里工具缓存目录带着 CLI 版本，去掉它，取 `qlpacks`
/// 之后的部分；排序去重后逐行。
fn queries_digest_input(queries: &[String]) -> String {
    let mut paths: Vec<&str> = queries
        .iter()
        .map(|query| {
            query
                .split_once("/codeql/qlpacks/")
                .map(|(_, rest)| rest)
                .unwrap_or(query)
        })
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths.join("\n")
}

fn diff_informed(lines: &[&str]) -> DiffInformed {
    for line in lines {
        if let Some(rest) = line.strip_prefix("Persisted ") {
            let ranges = || {
                let (ranges, rest) = rest.split_once(" diff range(s) across ")?;
                let (files, _) = rest.split_once(" file(s).")?;
                Some(DiffInformed::Ranges {
                    ranges: ranges.parse().ok()?,
                    files: files.parse().ok()?,
                })
            };
            if let Some(ranges) = ranges() {
                return ranges;
            }
        }
        if line
            .starts_with("No precomputed diff ranges found; skipping diff-informed analysis stage.")
        {
            return DiffInformed::NoRanges;
        }
        if line.starts_with(
            "Not performing diff-informed analysis because we are not analyzing a pull request.",
        ) {
            return DiffInformed::NotPullRequest;
        }
    }
    DiffInformed::Unknown
}

fn baseline(init_line: &str) -> Baseline {
    if init_line.contains(" --calculate-language-specific-baseline") {
        Baseline::Calculated
    } else if init_line.contains(" --no-calculate-baseline") {
        Baseline::NotCalculated
    } else {
        Baseline::Unknown
    }
}

// ---------------------------------------------------------------------------
// 样本汇总
// ---------------------------------------------------------------------------

/// `compare` 逐个 PR 留下的一行：成功时带比较结果，失败时带原因。
#[derive(Deserialize)]
pub(crate) struct SampleLine {
    pull: u64,
    ok: bool,
    #[serde(default)]
    comparison: Option<Comparison>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct LanguageCount {
    pub(crate) same_tree: usize,
    /// 同树里回执完全一致与回执有差异的各多少。
    pub(crate) receipt_same: usize,
    pub(crate) receipt_differs: usize,
    pub(crate) different_tree: usize,
    pub(crate) not_equivalent: usize,
}

/// 一批 PR 的命中率：同树、不同树、不等价各多少，不等价按缺的是什么分开，
/// 比较失败的 PR 逐个列出。样本就是给进来的全部 PR，不挑。
#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Summary {
    pub(crate) pulls: usize,
    pub(crate) compared: usize,
    pub(crate) failed: BTreeMap<u64, String>,
    pub(crate) same_tree: usize,
    pub(crate) different_tree: usize,
    pub(crate) not_equivalent: BTreeMap<String, usize>,
    pub(crate) by_language: BTreeMap<String, LanguageCount>,
    /// 同树但回执有差异时，差在哪些字段上（按字段计数，一个语言可以差多项）。
    pub(crate) difference_fields: BTreeMap<String, usize>,
    /// 同树的语言里两侧代码扫描记录都在的有多少，其中结果数与规则数一致、
    /// 不一致、有一侧读不出各多少。
    pub(crate) results_compared: usize,
    pub(crate) results_same: usize,
    pub(crate) results_differ: usize,
    pub(crate) results_unknown: usize,
}

pub(crate) fn summarize(text: &str) -> Result<Summary, String> {
    let mut summary = Summary::default();
    // 行号按文件里的物理行报，空行跳过。
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let sample: SampleLine = serde_json::from_str(line)
            .map_err(|error| format!("第 {} 行不是比较结果：{error}", index + 1))?;
        summary.pulls += 1;
        if !sample.ok {
            summary
                .failed
                .insert(sample.pull, sample.reason.unwrap_or_default());
            continue;
        }
        let comparison = sample
            .comparison
            .filter(|comparison| comparison.pull == sample.pull && comparison.schema == 1)
            .ok_or_else(|| format!("第 {} 行（PR #{}）没有比较结果", index + 1, sample.pull))?;
        summary.compared += 1;
        match comparison.verdict {
            Verdict::SameTree => summary.same_tree += 1,
            Verdict::DifferentTree => summary.different_tree += 1,
            Verdict::NotEquivalent => {
                let kind = comparison
                    .missing
                    .ok_or_else(|| format!("PR #{} 判了不等价却没有说明缺的是什么", sample.pull))?;
                *summary
                    .not_equivalent
                    .entry(kind.text().to_owned())
                    .or_default() += 1;
            }
        }
        for language in &comparison.languages {
            let count = summary
                .by_language
                .entry(language.language.clone())
                .or_default();
            match language.verdict {
                Verdict::SameTree => {
                    count.same_tree += 1;
                    if language.differences.is_empty() {
                        count.receipt_same += 1;
                    } else {
                        count.receipt_differs += 1;
                    }
                    for difference in &language.differences {
                        let field = difference.split('：').next().unwrap_or_default();
                        *summary
                            .difference_fields
                            .entry(field.to_owned())
                            .or_default() += 1;
                    }
                    if let Some(outcome) = language.outcome() {
                        summary.results_compared += 1;
                        match outcome {
                            Outcome::Same => summary.results_same += 1,
                            Outcome::Different(_) => summary.results_differ += 1,
                            Outcome::Unknown => summary.results_unknown += 1,
                        }
                    }
                }
                Verdict::DifferentTree => count.different_tree += 1,
                Verdict::NotEquivalent => count.not_equivalent += 1,
            }
        }
    }
    if summary.pulls == 0 {
        return Err("样本是空的".to_owned());
    }
    Ok(summary)
}

impl Summary {
    fn markdown(&self) -> String {
        // 占比四舍五入到一位小数：先放大一千倍再除，避免浮点；没有比较成功的就是 0。
        let percent = |part: usize| {
            let permille = (part * 1000 + self.compared / 2)
                .checked_div(self.compared)
                .unwrap_or(0);
            format!("{}.{:01}%", permille / 10, permille % 10)
        };
        let mut lines = vec![format!(
            "样本 {} 个已合并 PR：比较成功 {}，比较失败 {}。",
            self.pulls,
            self.compared,
            self.failed.len()
        )];
        lines.push(format!(
            "比较成功的里：同树 {}（{}），不同树 {}，不等价 {}。",
            self.same_tree,
            percent(self.same_tree),
            self.different_tree,
            self.not_equivalent.values().sum::<usize>()
        ));
        for kind in [
            Missing::PullRun,
            Missing::PullRunUnattributed,
            Missing::PullRunForeign,
            Missing::GroupRun,
            Missing::Neither,
            Missing::PullNotReal,
            Missing::GroupNotReal,
        ] {
            lines.push(format!(
                "- {}：{}",
                kind.text(),
                self.not_equivalent.get(kind.text()).copied().unwrap_or(0)
            ));
        }
        let receipt_same: usize = self
            .by_language
            .values()
            .map(|count| count.receipt_same)
            .sum();
        let receipt_differs: usize = self
            .by_language
            .values()
            .map(|count| count.receipt_differs)
            .sum();
        lines.push(format!(
            "同树的里回执完全一致 {}，回执有差异 {}。",
            receipt_same, receipt_differs
        ));
        if self.results_compared > 0 {
            lines.push(format!(
                "两侧代码扫描记录都在的同树语言 {} 个：结果一致 {}，不一致 {}，计数读不出 {}。",
                self.results_compared, self.results_same, self.results_differ, self.results_unknown
            ));
        }
        if !self.difference_fields.is_empty() {
            lines.push("回执有差异的字段（按语言计数）：".to_owned());
            for (field, times) in &self.difference_fields {
                lines.push(format!("- {field}：{times}"));
            }
        }
        if !self.by_language.is_empty() {
            lines.push("逐语言（同树 / 不同树 / 不等价）：".to_owned());
            for (language, count) in &self.by_language {
                lines.push(format!(
                    "- {}：{} / {} / {}",
                    language, count.same_tree, count.different_tree, count.not_equivalent
                ));
            }
        }
        if !self.failed.is_empty() {
            lines.push("比较失败的 PR：".to_owned());
            for (pull, reason) in &self.failed {
                lines.push(format!("- #{pull}：{reason}"));
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;
    use crate::github_api::Transport;

    /// 对日志夹具做的一种破坏。
    type Damage = fn(&mut Vec<String>);

    const PREFIX: &str = "repos/illusion-tech/laneflow/";
    const HEAD: &str = "1f2dbfcab71ebfa56d7ce2ed9c9726c5d3ecfce6";
    const MERGE: &str = "5c73287f2c49633227ddae07a06ccf87558ce0ef";
    const CHECKOUT: &str = "0ec777feb51bd476c4ffe6cca112f3fb3f621f12";
    const GROUP_HEAD: &str = "3949564069dfab896ab63a414db4aa2684426291";
    const GROUP_BRANCH: &str =
        "gh-readonly-queue/main/pr-1798-3949564069dfab896ab63a414db4aa2684426291";
    const TREE: &str = "4a931f8515adaa7dd349af4deb990aab07e59069";
    const OTHER_TREE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const OTHER_OID: &str = "1111111111111111111111111111111111111111";
    const PIN: &str = "819595899d1cfe1cc8699600736abce75d59edb3";
    const PACKS: &str =
        "/opt/hostedtoolcache/CodeQL/2.27.7/x64/codeql/qlpacks/codeql/rust-queries/0.1.48";
    const INIT: &str = "[command]/opt/hostedtoolcache/CodeQL/2.27.7/x64/codeql/codeql database init --force-overwrite --db-cluster /home/runner/work/_temp/codeql_databases --source-root=/home/runner/work/laneflow/laneflow --no-calculate-baseline --extractor-include-aliases --language=rust --codescanning-config=/home/runner/work/_temp/user-config.yaml --build-mode=none";

    /// 夹具里加载的三条查询，去掉工具缓存目录前缀、排序后的样子。
    const QUERIES: &str = concat!(
        "codeql/rust-queries/0.1.48/queries/security/CWE-079/XSS.qlx\n",
        "codeql/rust-queries/0.1.48/queries/security/CWE-327/BrokenCryptoAlgorithm.qlx\n",
        "codeql/rust-queries/0.1.48/queries/summary/SummaryStats.qlx"
    );

    /// PR 事件上一次 rust 分析的日志骨架，行序与真实日志一致。
    fn pull_log() -> Vec<String> {
        [
            "Current runner version: '2.338.2'",
            "##[group]Runner Image Provisioner",
            "Hosted Compute Agent",
            "Version: 20261207.648",
            "##[endgroup]",
            "##[group]Runner Image",
            "Image: ubuntu-26.04",
            "Version: 20261214.36.1",
            "Included Software: https://github.com/actions/runner-images/blob/ubuntu26/20261214.36/images/ubuntu/Ubuntu2604-Readme.md",
            "##[endgroup]",
            "##[group]Checking out the ref",
            "[command]/usr/bin/git checkout --progress --force refs/remotes/pull/1798/merge",
            "##[endgroup]",
            "[command]/usr/bin/git log -1 --format=%H",
            CHECKOUT,
            &format!("##[group]Run github/codeql-action/init@{PIN}"),
            "with:",
            "  build-mode: none",
            "  languages: rust",
            "  config-file: ./.github/codeql/config.yml",
            "  token: ***",
            "  matrix: {",
            "    \"language\": \"rust\",",
            "    \"build-mode\": \"none\"",
            "  }",
            "##[endgroup]",
            "Using CodeQL CLI version 2.27.7 from toolcache at /opt/hostedtoolcache/CodeQL/2.27.7/x64",
            "Computing PR diff ranges...",
            "Persisted 20 diff range(s) across 6 file(s).",
            "##[group]Augmented user configuration file contents",
            "name: LaneFlow CodeQL",
            "paths-ignore:",
            "  - '**/tests/**'",
            "  - '**/tests.rs'",
            "query-filters:",
            "  - exclude:",
            "      tags: exclude-from-incremental",
            "##[endgroup]",
            INIT,
            &format!("##[group]Run github/codeql-action/analyze@{PIN}"),
            "with:",
            "  category: /language:rust",
            "  output: ../results",
            "  upload: always",
            "  skip-queries: false",
            "env:",
            "  CODEQL_ACTION_VERSION: 4.39.6",
            "  CODEQL_ACTION_ANALYSIS_KEY: .github/workflows/codeql.yml:analyze",
            "##[endgroup]",
            &format!("Recording pack reference codeql/rust-queries at {PACKS}."),
            &format!("[1/3] Loaded {PACKS}/queries/security/CWE-327/BrokenCryptoAlgorithm.qlx."),
            &format!("[2/3] Loaded {PACKS}/queries/security/CWE-079/XSS.qlx."),
            &format!("[3/3] Loaded {PACKS}/queries/summary/SummaryStats.qlx."),
            "Successfully uploaded results",
        ]
        .iter()
        .map(|line| (*line).to_owned())
        .collect()
    }

    /// 合并组上同一个分析的日志：检出组分支、没有 diff 范围、配置里没有过滤、
    /// 算了基线。这几处不同正好是两侧分析方式的差别。
    fn group_log() -> Vec<String> {
        let mut log = pull_log();
        replace_line(
            &mut log,
            "[command]/usr/bin/git checkout --progress --force refs/remotes/pull/1798/merge",
            &format!(
                "[command]/usr/bin/git checkout --progress --force -B {GROUP_BRANCH} refs/remotes/origin/{GROUP_BRANCH}"
            ),
        );
        replace_line(&mut log, CHECKOUT, GROUP_HEAD);
        replace_line(
            &mut log,
            "Computing PR diff ranges...",
            "Not performing diff-informed analysis because we are not analyzing a pull request.",
        );
        remove_line(&mut log, "Persisted 20 diff range(s) across 6 file(s).");
        for line in [
            "query-filters:",
            "  - exclude:",
            "      tags: exclude-from-incremental",
        ] {
            remove_line(&mut log, line);
        }
        replace_line(
            &mut log,
            INIT,
            &INIT.replace(
                "--no-calculate-baseline",
                "--calculate-language-specific-baseline --sublanguage-file-coverage",
            ),
        );
        log
    }

    fn replace_line(log: &mut [String], from: &str, to: &str) {
        let line = log
            .iter_mut()
            .find(|line| line == &from)
            .unwrap_or_else(|| panic!("日志里有这一行：{from}"));
        *line = to.to_owned();
    }

    fn remove_line(log: &mut Vec<String>, line: &str) {
        let at = log
            .iter()
            .position(|item| item == line)
            .unwrap_or_else(|| panic!("日志里有这一行：{line}"));
        log.remove(at);
    }

    fn remove_where(log: &mut Vec<String>, predicate: impl Fn(&str) -> bool) {
        log.retain(|line| !predicate(line));
    }

    /// 给每行加上真实日志里的时间戳与回车，首行带 BOM，`git log` 那一行带颜色。
    fn stamp(log: &[String]) -> String {
        let mut text = String::from("\u{feff}");
        for line in log {
            let line = if line.contains("git log -1") {
                format!("\x1b[36;1m{line}\x1b[0m")
            } else {
                line.clone()
            };
            text.push_str("2026-12-18T21:03:18.7448356Z ");
            text.push_str(&line);
            text.push_str("\r\n");
        }
        text
    }

    fn read_facts(log: &[String], language: &str) -> Result<JobFacts, String> {
        JobFacts::parse(&stamp(log), language)
    }

    // ----- 日志 ---------------------------------------------------------------

    #[test]
    fn a_real_analysis_reads_every_bound_fact_from_the_log() {
        let facts = read_facts(&pull_log(), "rust").unwrap();
        assert_eq!(facts.checkout_commit, CHECKOUT);
        assert_eq!(facts.pull_number, Some(1798));
        assert_eq!(
            facts.runner,
            Runner {
                image: "ubuntu-26.04".to_owned(),
                image_version: "20261214.36.1".to_owned(),
                runner_version: "2.338.2".to_owned(),
            }
        );
        assert_eq!(
            facts.action,
            Action {
                init: PIN.to_owned(),
                analyze: PIN.to_owned(),
                version: "4.39.6".to_owned(),
            }
        );
        assert_eq!(
            facts.inputs,
            Inputs {
                languages: "rust".to_owned(),
                build_mode: "none".to_owned(),
                config_file: Some("./.github/codeql/config.yml".to_owned()),
                category: "/language:rust".to_owned(),
                upload: "always".to_owned(),
                skip_queries: false,
            }
        );
        assert_eq!(facts.cli_version, "2.27.7");
        assert_eq!(
            facts.packs,
            [Pack {
                name: "codeql/rust-queries".to_owned(),
                version: "0.1.48".to_owned(),
            }]
        );
        assert_eq!(facts.queries_loaded, 3);
        assert_eq!(facts.queries_digest, digest(QUERIES));
        assert_eq!(
            facts.diff_informed,
            DiffInformed::Ranges {
                ranges: 20,
                files: 6
            }
        );
        assert_eq!(facts.baseline, Baseline::NotCalculated);
        assert!(
            facts
                .config
                .starts_with("name: LaneFlow CodeQL\npaths-ignore:")
        );
        assert!(facts.config.contains("tags: exclude-from-incremental"));
        assert_eq!(facts.config_digest, digest(&facts.config));
    }

    #[test]
    fn a_merge_group_analysis_is_read_the_same_way_with_its_own_mode() {
        let facts = read_facts(&group_log(), "rust").unwrap();
        assert_eq!(facts.checkout_commit, GROUP_HEAD);
        assert_eq!(facts.pull_number, None);
        assert_eq!(facts.diff_informed, DiffInformed::NotPullRequest);
        assert_eq!(facts.baseline, Baseline::Calculated);
        assert!(!facts.config.contains("query-filters"));
        assert_eq!(facts.queries_loaded, 3);
        assert_eq!(
            facts.inputs,
            read_facts(&pull_log(), "rust").unwrap().inputs
        );
    }

    #[test]
    fn a_pull_request_without_diff_ranges_skips_the_diff_informed_stage() {
        let mut log = pull_log();
        replace_line(
            &mut log,
            "Computing PR diff ranges...",
            "No precomputed diff ranges found; skipping diff-informed analysis stage.",
        );
        remove_line(&mut log, "Persisted 20 diff range(s) across 6 file(s).");
        assert_eq!(
            read_facts(&log, "rust").unwrap().diff_informed,
            DiffInformed::NoRanges
        );
        // 两句都读不到时不猜：记成读不出，比较时单列。
        remove_line(
            &mut log,
            "No precomputed diff ranges found; skipping diff-informed analysis stage.",
        );
        assert_eq!(
            read_facts(&log, "rust").unwrap().diff_informed,
            DiffInformed::Unknown
        );
    }

    #[test]
    fn a_fact_that_cannot_be_read_stops_the_receipt_instead_of_defaulting() {
        let cases: [(&str, Damage, &str); 21] = [
            (
                "检出命令后面没有提交号",
                |log| remove_line(log, CHECKOUT),
                "实际检出的提交",
            ),
            (
                "提交号不是 40 位",
                |log| replace_line(log, CHECKOUT, "0ec777f"),
                "实际检出的提交",
            ),
            (
                "没有 runner 镜像名",
                |log| remove_line(log, "Image: ubuntu-26.04"),
                "runner 镜像名",
            ),
            (
                "没有 runner 镜像版本",
                |log| remove_line(log, "Version: 20261214.36.1"),
                "runner 镜像版本",
            ),
            (
                "没有 runner 版本",
                |log| remove_line(log, "Current runner version: '2.338.2'"),
                "runner 版本",
            ),
            (
                "init 固定的是标签",
                |log| {
                    replace_line(
                        log,
                        &format!("##[group]Run github/codeql-action/init@{PIN}"),
                        "##[group]Run github/codeql-action/init@v3",
                    )
                },
                "没有固定到 40 位的提交号",
            ),
            (
                "没有 analyze 步骤",
                |log| {
                    remove_line(
                        log,
                        &format!("##[group]Run github/codeql-action/analyze@{PIN}"),
                    )
                },
                "读不出 analyze 步骤",
            ),
            (
                "没有 upload 输入",
                |log| remove_line(log, "  upload: always"),
                "analyze 的 upload 输入",
            ),
            (
                "没有 skip-queries 输入",
                |log| remove_line(log, "  skip-queries: false"),
                "analyze 的 skip-queries 输入",
            ),
            (
                "skip-queries 认不出",
                |log| replace_line(log, "  skip-queries: false", "  skip-queries: yes"),
                "skip-queries 输入认不出",
            ),
            (
                "没有 action 版本",
                |log| remove_line(log, "  CODEQL_ACTION_VERSION: 4.39.6"),
                "CODEQL_ACTION_VERSION",
            ),
            (
                "没有生效的配置",
                |log| remove_line(log, "##[group]Augmented user configuration file contents"),
                "生效的配置内容",
            ),
            (
                "没有 CLI 版本",
                |log| {
                    remove_line(
                        log,
                        "Using CodeQL CLI version 2.27.7 from toolcache at /opt/hostedtoolcache/CodeQL/2.27.7/x64",
                    )
                },
                "CodeQL CLI 版本",
            ),
            (
                "没有查询包",
                |log| remove_where(log, |line| line.starts_with("Recording pack reference ")),
                "查询包",
            ),
            (
                "一条查询都没加载",
                |log| {
                    remove_where(log, |line| {
                        line.starts_with('[') && line.contains("] Loaded ")
                    })
                },
                "读不出加载的查询",
            ),
            (
                "加载的查询序号断了",
                |log| {
                    remove_line(
                        log,
                        &format!("[2/3] Loaded {PACKS}/queries/security/CWE-079/XSS.qlx."),
                    )
                },
                "序号从 1 跳到 3",
            ),
            (
                "加载的条数与总数对不上",
                |log| {
                    replace_line(
                        log,
                        &format!("[3/3] Loaded {PACKS}/queries/summary/SummaryStats.qlx."),
                        &format!("[3/5] Loaded {PACKS}/queries/summary/SummaryStats.qlx."),
                    )
                },
                "日志报加载 5 条查询，数出来只有 3 条",
            ),
            (
                "没有 database init",
                |log| remove_where(log, |line| line.contains("codeql database init ")),
                "database init 命令",
            ),
            (
                "日志里的语言与 job 名不一致",
                |log| {
                    replace_line(
                        log,
                        INIT,
                        &INIT.replace("--language=rust", "--language=actions"),
                    )
                },
                "与 job 名里的 rust 不一致",
            ),
            (
                "命令里的 build mode 与输入不一致",
                |log| {
                    replace_line(
                        log,
                        INIT,
                        &INIT.replace("--build-mode=none", "--build-mode=autobuild"),
                    )
                },
                "build mode 与 init 输入的 none 不一致",
            ),
            (
                "没有上传成功的结果",
                |log| remove_line(log, "Successfully uploaded results"),
                "没有上传成功的结果",
            ),
        ];
        for (label, damage, expected) in cases {
            let mut log = pull_log();
            damage(&mut log);
            let error = read_facts(&log, "rust").err().unwrap_or_default();
            assert!(error.contains(expected), "{label}：{error}");
        }
        // 配置组里只剩过滤一段时，读到的就是这一段，不拿整份用户配置去顶。
        let mut log = pull_log();
        for line in [
            "name: LaneFlow CodeQL",
            "paths-ignore:",
            "  - '**/tests/**'",
            "  - '**/tests.rs'",
        ] {
            remove_line(&mut log, line);
        }
        assert_eq!(
            read_facts(&log, "rust").unwrap().config,
            "query-filters:\n  - exclude:\n      tags: exclude-from-incremental"
        );
    }

    // ----- 取数 ---------------------------------------------------------------

    /// 固定应答的传输：登记了的端点给应答，没登记的报错；记下请求过的端点。
    struct Canned {
        responses: BTreeMap<String, Result<String, String>>,
        requested: RefCell<Vec<String>>,
    }

    impl Canned {
        /// 什么都没登记的传输：任何请求都报错。
        fn empty() -> Self {
            Canned::new(Vec::<(String, Result<String, String>)>::new())
        }

        /// `responses` 的路径相对 `repos/<仓库>/`。
        fn new<P: AsRef<str>>(responses: Vec<(P, Result<String, String>)>) -> Self {
            Canned {
                responses: responses
                    .into_iter()
                    .map(|(path, response)| (format!("{PREFIX}{}", path.as_ref()), response))
                    .collect(),
                requested: RefCell::new(Vec::new()),
            }
        }

        fn github(&self) -> Github<'_> {
            Github {
                repository: "illusion-tech/laneflow",
                transport: self,
            }
        }

        fn requested(&self) -> Vec<String> {
            self.requested
                .borrow()
                .iter()
                .map(|endpoint| endpoint.strip_prefix(PREFIX).unwrap_or(endpoint).to_owned())
                .collect()
        }
    }

    impl Transport for Canned {
        fn get(&self, endpoint: &str, _subject: &str) -> Result<String, String> {
            self.requested.borrow_mut().push(endpoint.to_owned());
            self.responses
                .get(endpoint)
                .cloned()
                .unwrap_or_else(|| Err(format!("没有登记 {endpoint}")))
        }
    }

    const JOB: u64 = 12;
    /// 夹具里 job 的默认时间窗，包住夹具里所有真实记录的创建时间。
    const JOB_START: &str = "2026-12-18T21:03:18Z";
    const JOB_END: &str = "2026-12-18T21:40:00Z";

    fn job_doc(
        id: u64,
        name: &str,
        conclusion: Option<&str>,
        steps: &[(String, String)],
    ) -> String {
        job_doc_between(id, name, conclusion, steps, Some(JOB_START), Some(JOB_END))
    }

    /// `started_at` 给 `None` 时文档里不带时间窗。
    fn job_doc_between(
        id: u64,
        name: &str,
        conclusion: Option<&str>,
        steps: &[(String, String)],
        started_at: Option<&str>,
        completed_at: Option<&str>,
    ) -> String {
        let steps = steps
            .iter()
            .map(|(name, conclusion)| format!(r#"{{"name":"{name}","conclusion":"{conclusion}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let conclusion = match conclusion {
            Some(conclusion) => format!("\"{conclusion}\""),
            None => "null".to_owned(),
        };
        let field = |name: &str, value: Option<&str>| match value {
            Some(value) => format!(r#","{name}":"{value}""#),
            None => String::new(),
        };
        format!(
            r#"{{"id":{id},"name":"{name}","conclusion":{conclusion},"steps":[{steps}]{}{}}}"#,
            field("started_at", started_at),
            field("completed_at", completed_at)
        )
    }

    fn jobs_doc(jobs: &[String]) -> String {
        format!("{{\"jobs\":[{}]}}", jobs.join(","))
    }

    const REAL_STEPS: [(&str, &str); 6] = [
        ("Fail closed when path detection did not succeed", "skipped"),
        ("Checkout", "success"),
        ("Initialize CodeQL", "success"),
        ("Analyze", "success"),
        ("Skip CodeQL analysis for non-source paths", "skipped"),
        ("Upload skip SARIF", "skipped"),
    ];

    const JOBS: &str = "actions/runs/50387765505/attempts/1/jobs?per_page=100";
    const LOG: &str = "actions/jobs/12/logs";
    const SCANS_PULL: &str = "code-scanning/analyses?ref=refs/pull/1798/merge&per_page=100&page=1";
    const SCANS_GROUP: &str = "code-scanning/analyses?ref=refs/heads/gh-readonly-queue/main/pr-1798-3949564069dfab896ab63a414db4aa2684426291&per_page=100&page=1";

    fn run_doc(id: u64, event: &str, head_branch: &str, created_at: &str) -> String {
        format!(
            r#"{{"id":{id},"run_attempt":1,"event":"{event}","path":".github/workflows/codeql.yml","head_branch":"{head_branch}","created_at":"{created_at}"}}"#
        )
    }

    fn run(id: u64, event: &str, head_branch: &str) -> Run {
        serde_json::from_str(&run_doc(id, event, head_branch, "2026-12-18T21:02:47Z")).unwrap()
    }

    const COMMIT_PULL: &str = "git/commits/0ec777feb51bd476c4ffe6cca112f3fb3f621f12";
    const COMMIT_GROUP: &str = "git/commits/3949564069dfab896ab63a414db4aa2684426291";

    /// 一条代码扫描分析记录。
    fn scan_doc(
        id: u64,
        commit: &str,
        category: &str,
        rules: u64,
        results: u64,
        created: &str,
    ) -> String {
        format!(
            concat!(
                r#"{{"id":{id},"commit_sha":"{commit}","category":"{category}","results_count":{results},"#,
                r#""rules_count":{rules},"created_at":"{created}","#,
                r#""tool":{{"name":"CodeQL","version":"2.27.7"}}}}"#
            ),
            id = id,
            commit = commit,
            category = category,
            rules = rules,
            results = results,
            created = created,
        )
    }

    /// 这个引用下的代码扫描分析：一条挂在别的提交上，一条挂在 `commit` 上、报
    /// `results` 条结果。
    fn scans_doc(commit: &str, category: &str, rules: u64, results: u64) -> String {
        format!(
            "[{},{}]",
            scan_doc(
                1,
                "0000000000000000000000000000000000000000",
                "/language:rust",
                27,
                0,
                "2026-12-18T20:00:00Z"
            ),
            scan_doc(2, commit, category, rules, results, "2026-12-18T21:11:59Z")
        )
    }

    /// 一次真实分析配齐的应答：job 清单、日志、检出提交、代码扫描分析。路径相对
    /// `repos/<仓库>/`。
    fn real_responses(event: &str, log: &[String]) -> Vec<(&'static str, Result<String, String>)> {
        let (checkout, scans) = if event == "pull_request" {
            (CHECKOUT, SCANS_PULL)
        } else {
            (GROUP_HEAD, SCANS_GROUP)
        };
        vec![
            (
                JOBS,
                Ok(jobs_doc(&[job_doc(
                    JOB,
                    "Analyze (rust)",
                    Some("success"),
                    &steps_with(&[], &[]),
                )])),
            ),
            (LOG, Ok(stamp(log))),
            // 两个检出提交都登记，取哪个由日志决定。
            (
                COMMIT_PULL,
                Ok(format!(
                    r#"{{"sha":"{CHECKOUT}","tree":{{"sha":"{TREE}"}}}}"#
                )),
            ),
            (
                COMMIT_GROUP,
                Ok(format!(
                    r#"{{"sha":"{GROUP_HEAD}","tree":{{"sha":"{TREE}"}}}}"#
                )),
            ),
            (scans, Ok(scans_doc(checkout, "/language:rust", 27, 0))),
        ]
    }

    fn analyse<P: AsRef<str>>(
        event: &str,
        responses: Vec<(P, Result<String, String>)>,
    ) -> (Vec<Analysis>, Canned) {
        let canned = Canned::new(responses);
        let analyses = analyse_run(
            &canned.github(),
            &run(50387765505, event, GROUP_BRANCH),
            None,
        )
        .unwrap();
        (analyses, canned)
    }

    fn not_real_reason(analysis: &Analysis) -> &str {
        match analysis {
            Analysis::NotReal { reason, .. } => reason,
            Analysis::Real { .. } => panic!("应当没有回执：{analysis:?}"),
        }
    }

    /// 第一次下载日志失败、之后都成功的传输。
    struct Flaky<'a> {
        canned: &'a Canned,
        failed_once: Cell<bool>,
    }

    impl Transport for Flaky<'_> {
        fn get(&self, endpoint: &str, subject: &str) -> Result<String, String> {
            if endpoint.ends_with("/logs") && !self.failed_once.replace(true) {
                self.canned.requested.borrow_mut().push(endpoint.to_owned());
                return Err("瞬时失败".to_owned());
            }
            self.canned.get(endpoint, subject)
        }
    }

    #[test]
    fn a_log_download_that_fails_once_is_retried_once() {
        let canned = Canned::new(real_responses("pull_request", &pull_log()));
        let github = Github {
            repository: "illusion-tech/laneflow",
            transport: &Flaky {
                canned: &canned,
                failed_once: Cell::new(false),
            },
        };
        let analyses = analyse_run(
            &github,
            &run(50387765505, "pull_request", PULL_BRANCH),
            None,
        )
        .unwrap();
        assert!(matches!(analyses[0], Analysis::Real { .. }), "{analyses:?}");
        assert_eq!(
            canned
                .requested()
                .iter()
                .filter(|endpoint| endpoint.as_str() == LOG)
                .count(),
            2
        );
    }

    #[test]
    fn a_real_analysis_binds_the_tree_runner_action_config_cli_and_packs() {
        let (analyses, canned) =
            analyse("pull_request", real_responses("pull_request", &pull_log()));
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(receipt.schema, 1);
        assert_eq!(receipt.repository, "illusion-tech/laneflow");
        assert_eq!(receipt.event, "pull_request");
        assert_eq!(receipt.language, "rust");
        assert_eq!(receipt.checkout_commit, CHECKOUT);
        assert_eq!(receipt.source_tree, TREE);
        assert_eq!(
            receipt.run,
            RunRef {
                id: 50387765505,
                attempt: 1
            }
        );
        assert_eq!(receipt.action.init, PIN);
        assert_eq!(receipt.queries_loaded, 3);
        assert_eq!(receipt.queries_digest, digest(QUERIES));
        assert_eq!(
            receipt.mode.diff_informed,
            DiffInformed::Ranges {
                ranges: 20,
                files: 6
            }
        );
        assert_eq!(
            receipt.code_scanning.as_ref().map(|scan| scan.rules_count),
            Some(Some(27))
        );
        assert_eq!(
            canned.requested(),
            vec![
                JOBS.to_owned(),
                LOG.to_owned(),
                COMMIT_PULL.to_owned(),
                SCANS_PULL.to_owned(),
            ]
        );
        // 输出成 JSON 再读回来，字段名与分析方式的标签原样保留。
        let text = serde_json::to_string(receipt).unwrap();
        assert!(
            text.contains(r#""diff_informed":{"kind":"ranges","ranges":20,"files":6}"#),
            "{text}"
        );
        assert!(text.contains(r#""source_tree":"4a931f8515adaa7dd349af4deb990aab07e59069""#));
        let back: Receipt = serde_json::from_str(&text).unwrap();
        assert_eq!(&back, receipt);
    }

    #[test]
    fn a_merge_group_receipt_uses_the_group_branch_for_code_scanning() {
        let (analyses, canned) =
            analyse("merge_group", real_responses("merge_group", &group_log()));
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(receipt.checkout_commit, GROUP_HEAD);
        assert_eq!(receipt.source_tree, TREE);
        assert_eq!(receipt.mode.baseline, Baseline::Calculated);
        assert_eq!(canned.requested()[3], SCANS_GROUP);
        // 合并组的组分支删除后查不到分析：查不到不等于没上传，回执照出。
        let mut responses = real_responses("merge_group", &group_log());
        responses[4] = (SCANS_GROUP, Ok("[]".to_owned()));
        let (analyses, _) = analyse("merge_group", responses);
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(receipt.code_scanning, None);
    }

    #[test]
    fn a_pull_request_log_that_does_not_say_which_pull_reads_no_code_scanning() {
        // 读不出 PR 号就取不到引用：不去猜，不查代码扫描，回执照出、这一项留空。
        let mut log = pull_log();
        remove_where(&mut log, |line| line.contains("refs/remotes/pull/"));
        let responses = vec![
            (JOBS, Ok(jobs_doc(&[real_job(JOB, "rust")]))),
            (LOG, Ok(stamp(&log))),
            (
                COMMIT_PULL,
                Ok(format!(
                    r#"{{"sha":"{CHECKOUT}","tree":{{"sha":"{TREE}"}}}}"#
                )),
            ),
        ];
        let (analyses, canned) = analyse("pull_request", responses);
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(receipt.code_scanning, None);
        assert_eq!(
            canned.requested(),
            [JOBS, LOG, COMMIT_PULL].map(String::from)
        );
    }

    #[test]
    fn a_skip_branch_job_has_no_receipt_and_reads_only_the_log_for_the_pull_number() {
        // 日志只为读出检出的是哪个 PR 的合并引用；没有它，skip 的原因照样报得出。
        // 下载失败会重试一次，所以取不到日志时日志请求两回。
        for (response, pull_number, log_requests) in [
            (Some(Ok(stamp(&pull_log()))), Some(1798), 1),
            (Some(Err("下载超时".to_owned())), None, 2),
            (None, None, 2),
        ] {
            let jobs = (
                JOBS,
                Ok(jobs_doc(&[job_doc(
                    JOB,
                    "Analyze (rust)",
                    Some("success"),
                    &skip_steps(),
                )])),
            );
            let responses = match response {
                Some(response) => vec![jobs, (LOG, response)],
                None => vec![jobs],
            };
            let canned = Canned::new(responses);
            let analyses = analyse_run(
                &canned.github(),
                &run(50387765505, "pull_request", "design/x"),
                None,
            )
            .unwrap();
            assert_eq!(
                analyses,
                [Analysis::NotReal {
                    language: "rust".to_owned(),
                    reason: "skip 分支：路径检测判定没有适用的源码路径，没有执行分析".to_owned(),
                    pull_number,
                }]
            );
            let requested = canned.requested();
            assert_eq!(requested[0], JOBS);
            assert!(
                requested[1..].iter().all(|endpoint| endpoint == LOG),
                "{requested:?}"
            );
            assert_eq!(requested.len(), 1 + log_requests, "{requested:?}");
        }
    }

    #[test]
    fn a_job_that_did_not_run_both_steps_successfully_has_no_receipt() {
        for (conclusion, expected) in [
            (Some("failure"), "job failure"),
            (Some("cancelled"), "job cancelled"),
            (None, "job 没有结论"),
        ] {
            let canned = Canned::new(vec![(
                JOBS,
                Ok(jobs_doc(&[job_doc(
                    JOB,
                    "Analyze (rust)",
                    conclusion,
                    &steps_with(&[], &[]),
                )])),
            )]);
            let analyses = analyse_run(
                &canned.github(),
                &run(50387765505, "pull_request", "b"),
                None,
            )
            .unwrap();
            assert!(
                not_real_reason(&analyses[0]).contains(expected),
                "{analyses:?}"
            );
            // 日志没有登记，取不到会重试一次。
            assert_eq!(
                canned.requested(),
                [JOBS.to_owned(), LOG.to_owned(), LOG.to_owned()]
            );
        }
        // Analyze 这一步没成功时，哪怕 job 成功也不算；没有这一步也不算。
        for (steps, expected) in [
            (
                steps_with(&[("Analyze", "failure")], &[]),
                "Analyze failure",
            ),
            (steps_with(&[], &["Analyze"]), "Analyze 没有这一步"),
            (
                steps_with(&[("Initialize CodeQL", "skipped")], &[]),
                "Initialize CodeQL skipped",
            ),
        ] {
            let canned = Canned::new(vec![(
                JOBS,
                Ok(jobs_doc(&[job_doc(
                    JOB,
                    "Analyze (rust)",
                    Some("success"),
                    &steps,
                )])),
            )]);
            let analyses = analyse_run(
                &canned.github(),
                &run(50387765505, "pull_request", "b"),
                None,
            )
            .unwrap();
            assert!(
                not_real_reason(&analyses[0]).contains(expected),
                "{analyses:?}"
            );
            // 日志没有登记，取不到会重试一次。
            assert_eq!(
                canned.requested(),
                [JOBS.to_owned(), LOG.to_owned(), LOG.to_owned()]
            );
        }
    }

    #[test]
    fn a_job_that_checked_out_another_pulls_merge_ref_is_not_this_pulls_analysis() {
        // 归属只认日志里的检出命令：同一份 job 清单，日志里检出的是 PR #1799 的合并
        // 引用时没有回执，原因里带那个号；读不出 PR 号、日志取不到时也说清楚。
        let jobs = || {
            (
                JOBS,
                Ok(jobs_doc(&[job_doc(
                    JOB,
                    "Analyze (rust)",
                    Some("success"),
                    &steps_with(&[], &[]),
                )])),
            )
        };
        let mut other_pull = pull_log();
        replace_line(
            &mut other_pull,
            "[command]/usr/bin/git checkout --progress --force refs/remotes/pull/1798/merge",
            "[command]/usr/bin/git checkout --progress --force refs/remotes/pull/1799/merge",
        );
        for (log, expected, pull_number, log_requests) in [
            (
                Ok(stamp(&other_pull)),
                "检出的是 PR #1799 的合并引用，不是 PR #1798 的",
                Some(1799),
                1,
            ),
            (
                Ok(stamp(&group_log())),
                "job 12 的日志里读不出检出的 PR 号，确认不了属于 PR #1798",
                None,
                1,
            ),
            (
                Err("下载超时".to_owned()),
                "读不出 job 12 的日志，确认不了属于 PR #1798：下载超时",
                None,
                // 下载失败重试一次。
                2,
            ),
        ] {
            let canned = Canned::new(vec![jobs(), (LOG, log)]);
            let run = run(50387765505, "pull_request", "b");
            let analyses = analyse_run(&canned.github(), &run, Some(1798)).unwrap();
            assert_eq!(
                analyses,
                [Analysis::NotReal {
                    language: "rust".to_owned(),
                    reason: expected.to_owned(),
                    pull_number,
                }]
            );
            let requested = canned.requested();
            assert_eq!(requested[0], JOBS);
            assert!(
                requested[1..].iter().all(|endpoint| endpoint == LOG),
                "{requested:?}"
            );
            assert_eq!(requested.len(), 1 + log_requests, "{requested:?}");
        }
        // 不要求归属时，日志里检出的是 PR #1799 也照常出回执，号记在回执里。
        let canned = Canned::new(real_responses("pull_request", &other_pull));
        let analyses = analyse_run(
            &canned.github(),
            &run(50387765505, "pull_request", "b"),
            None,
        )
        .unwrap();
        assert_eq!(analyses[0].pull_number(), Some(1799));
    }

    /// 真实执行的步骤清单：`changed` 里的步骤换掉结论，`removed` 里的步骤删掉。
    fn steps_with(changed: &[(&str, &str)], removed: &[&str]) -> Vec<(String, String)> {
        REAL_STEPS
            .iter()
            .filter(|(step, _)| !removed.contains(step))
            .map(|(step, conclusion)| {
                let conclusion = changed
                    .iter()
                    .find(|(name, _)| name == step)
                    .map(|(_, conclusion)| *conclusion)
                    .unwrap_or(conclusion);
                ((*step).to_owned(), conclusion.to_owned())
            })
            .collect()
    }

    /// skip 分支上的步骤清单。
    fn skip_steps() -> Vec<(String, String)> {
        [
            ("Fail closed when path detection did not succeed", "skipped"),
            ("Checkout", "success"),
            ("Initialize CodeQL", "skipped"),
            ("Analyze", "skipped"),
            ("Skip CodeQL analysis for non-source paths", "success"),
            ("Synthesize skip SARIF", "success"),
            ("Upload skip SARIF", "success"),
        ]
        .iter()
        .map(|(name, conclusion)| ((*name).to_owned(), (*conclusion).to_owned()))
        .collect()
    }

    #[test]
    fn a_receipt_needs_the_log_the_commit_and_a_readable_scan() {
        let good = real_responses("pull_request", &pull_log());
        let mut log = pull_log();
        remove_line(&mut log, "Successfully uploaded results");
        let no_upload = stamp(&log);
        // 读不出回执的四条来路：日志里读不出事实、日志下载失败、检出提交取不到、
        // 代码扫描读不了。
        for (label, responses, expected) in [
            (
                "日志里没有上传结果",
                {
                    let mut responses = good.clone();
                    responses[1] = (LOG, Ok(no_upload));
                    responses
                },
                "没有上传成功的结果",
            ),
            (
                "日志下载失败",
                {
                    let mut responses = good.clone();
                    responses[1] = (LOG, Err("下载超时".to_owned()));
                    responses
                },
                "读不出 job 12 的日志",
            ),
            (
                "检出提交取不到",
                good.iter()
                    .filter(|(path, _)| *path != COMMIT_PULL)
                    .cloned()
                    .collect(),
                "取不到检出提交",
            ),
            (
                "检出提交的树不是 40 位",
                {
                    let mut responses = good.clone();
                    responses[2] = (
                        COMMIT_PULL,
                        Ok(format!(r#"{{"sha":"{CHECKOUT}","tree":{{"sha":"abc"}}}}"#)),
                    );
                    responses
                },
                "取不到检出提交",
            ),
            (
                "代码扫描读不了",
                {
                    let mut responses = good.clone();
                    responses[4] = (SCANS_PULL, Err("没有权限".to_owned()));
                    responses
                },
                "没有权限",
            ),
        ] {
            let (analyses, _) = analyse("pull_request", responses);
            assert!(
                not_real_reason(&analyses[0]).contains(expected),
                "{label}：{analyses:?}"
            );
        }
        // 代码扫描里有这个引用下的分析，但不是这次分析的：空的 SARIF、挂在别的
        // 提交上、类别不对，都没有回执。
        let other = "1111111111111111111111111111111111111111";
        for (label, scans, expected) in [
            (
                "空的 SARIF",
                scans_doc(CHECKOUT, "/language:rust", 0, 0),
                "空的 SARIF",
            ),
            (
                "挂在别的提交上",
                scans_doc(other, "/language:rust", 27, 0),
                "没有挂在检出提交",
            ),
            (
                "类别不对",
                scans_doc(CHECKOUT, "/language:actions", 17, 0),
                "没有挂在检出提交",
            ),
        ] {
            let mut responses = good.clone();
            responses[4] = (SCANS_PULL, Ok(scans));
            let (analyses, _) = analyse("pull_request", responses);
            assert!(
                not_real_reason(&analyses[0]).contains(expected),
                "{label}：{analyses:?}"
            );
        }
        // 这个引用下一份分析都没有：查不到不等于没上传，回执照出，记录留空并写明原因。
        let mut responses = good.clone();
        responses[4] = (SCANS_PULL, Ok("[]".to_owned()));
        let (analyses, _) = analyse("pull_request", responses);
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(receipt.code_scanning, None);
        assert_eq!(
            receipt.code_scanning_note.as_deref(),
            Some("代码扫描的 refs/pull/1798/merge 下一份分析都没有")
        );
    }

    /// 一次真实分析的应答：job 文档换成 `job`，代码扫描按页给。
    fn with_scans(job: String, pages: &[(usize, &str)]) -> Vec<(String, Result<String, String>)> {
        let mut responses = vec![
            (JOBS.to_owned(), Ok(jobs_doc(&[job]))),
            (LOG.to_owned(), Ok(stamp(&pull_log()))),
            (
                COMMIT_PULL.to_owned(),
                Ok(format!(
                    r#"{{"sha":"{CHECKOUT}","tree":{{"sha":"{TREE}"}}}}"#
                )),
            ),
        ];
        for (page, body) in pages {
            responses.push((
                format!("code-scanning/analyses?ref={PULL_REF}&per_page=100&page={page}"),
                Ok((*body).to_owned()),
            ));
        }
        responses
    }

    /// 一次成功执行的 rust job 的文档。
    fn real_job_doc() -> String {
        job_doc(
            JOB,
            "Analyze (rust)",
            Some("success"),
            &steps_with(&[], &[]),
        )
    }

    fn scan_of(responses: Vec<(String, Result<String, String>)>) -> Receipt {
        let (analyses, _) = analyse("pull_request", responses);
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("应当有回执：{analyses:?}");
        };
        receipt.clone()
    }

    #[test]
    fn a_scan_record_is_bound_to_this_job_by_category_and_time_window() {
        let record = |id: u64, category: &str, created: &str| {
            scan_doc(id, CHECKOUT, category, 27, 0, created)
        };
        // 同一个提交上：actions 的记录也落在这个 job 的时间窗里（两个 job 并行），
        // 上一次重跑留下的记录比窗口早，这次 job 自己的那条在窗口里——只认最后一条。
        let scans = format!(
            "[{},{},{}]",
            record(10, "/language:actions", "2026-12-18T21:03:54Z"),
            record(11, "/language:rust", "2026-12-18T20:11:59Z"),
            record(12, "/language:rust", "2026-12-18T21:11:59Z")
        );
        let receipt = scan_of(with_scans(real_job_doc(), &[(1, &scans)]));
        assert_eq!(
            receipt.code_scanning,
            Some(ScanRecord {
                id: 12,
                commit_sha: CHECKOUT.to_owned(),
                category: "/language:rust".to_owned(),
                results_count: Some(0),
                rules_count: Some(27),
                tool: Tool {
                    name: "CodeQL".to_owned(),
                    version: Some("2.27.7".to_owned()),
                },
                created_at: "2026-12-18T21:11:59Z".to_owned(),
            })
        );
        assert_eq!(receipt.code_scanning_note, None);
        // 查旧 attempt 时它的上传已经被重跑顶替：只剩窗口之前的那条，不借，结果不可比。
        let older = job_doc_between(
            JOB,
            "Analyze (rust)",
            Some("success"),
            &steps_with(&[], &[]),
            Some("2026-12-18T19:00:00Z"),
            Some("2026-12-18T19:20:00Z"),
        );
        let only_old = format!("[{}]", record(11, "/language:rust", "2026-12-18T20:11:59Z"));
        let receipt = scan_of(with_scans(older, &[(1, &only_old)]));
        assert_eq!(receipt.code_scanning, None);
        assert_eq!(
            receipt.code_scanning_note.as_deref(),
            Some(
                "挂在检出提交上的记录创建于 2026-12-18T20:11:59Z，\
                 不在这个 job 的时间窗（2026-12-18T19:00:00Z 到 2026-12-18T19:20:00Z）里，是另一次上传的"
            )
        );
        // 窗口里有两条挂在检出提交上的：分不清，也不借。
        let twice = format!(
            "[{},{}]",
            record(13, "/language:rust", "2026-12-18T21:11:59Z"),
            record(12, "/language:rust", "2026-12-18T21:12:00Z")
        );
        let receipt = scan_of(with_scans(real_job_doc(), &[(1, &twice)]));
        assert_eq!(receipt.code_scanning, None);
        assert_eq!(
            receipt.code_scanning_note.as_deref(),
            Some("这个 job 的时间窗里有 2 条挂在检出提交上的记录，分不清是哪一条")
        );
        // 读不到 job 的时间窗：同样不借。
        let no_window = job_doc_between(
            JOB,
            "Analyze (rust)",
            Some("success"),
            &steps_with(&[], &[]),
            None,
            None,
        );
        let own = format!("[{}]", record(12, "/language:rust", "2026-12-18T21:11:59Z"));
        let receipt = scan_of(with_scans(no_window, &[(1, &own)]));
        assert_eq!(receipt.code_scanning, None);
        assert_eq!(
            receipt.code_scanning_note.as_deref(),
            Some("读不到这个 job 的时间窗，确认不了是哪一次上传")
        );
        // 记录的时间带小数秒：按秒比，不因为小数点排在字母前面就判成窗口之外。
        let fresh = format!(
            "[{}]",
            record(14, "/language:rust", "2026-12-18T21:03:18.900Z")
        );
        let receipt = scan_of(with_scans(real_job_doc(), &[(1, &fresh)]));
        assert_eq!(receipt.code_scanning.as_ref().map(|scan| scan.id), Some(14));
    }

    #[test]
    fn the_scan_history_is_read_to_the_last_page() {
        // 第一页满 100 条，都挂在别的提交上；这次分析的那条在第二页。
        let filler = (0..100)
            .map(|at| {
                scan_doc(
                    1000 + at,
                    OTHER_OID,
                    "/language:rust",
                    27,
                    0,
                    "2026-12-18T20:00:00Z",
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let mine = scan_doc(2, CHECKOUT, "/language:rust", 27, 0, "2026-12-18T21:11:59Z");
        let first = format!("[{filler}]");
        let second = format!(
            "[{},{}]",
            scan_doc(
                1,
                OTHER_OID,
                "/language:rust",
                27,
                0,
                "2026-12-18T20:00:00Z"
            ),
            mine
        );
        let (analyses, canned) = analyse(
            "pull_request",
            with_scans(real_job_doc(), &[(1, &first), (2, &second)]),
        );
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(receipt.code_scanning.as_ref().map(|scan| scan.id), Some(2));
        // 第二页不满一页就停，没有第三页。
        let pages: Vec<String> = canned
            .requested()
            .into_iter()
            .filter(|endpoint| endpoint.starts_with("code-scanning/"))
            .collect();
        assert_eq!(
            pages,
            [
                "code-scanning/analyses?ref=refs/pull/1798/merge&per_page=100&page=1",
                "code-scanning/analyses?ref=refs/pull/1798/merge&per_page=100&page=2",
            ]
        );
    }

    #[test]
    fn a_page_with_a_skip_record_that_has_no_tool_version_still_yields_the_receipt() {
        // PR 先走了 skip 分支、后来才有源码改动：引用下留着不带版本的 skip 记录。
        let skip = format!(
            r#"{{"id":9,"commit_sha":"{OTHER_OID}","category":"/language:rust","results_count":0,"rules_count":0,"created_at":"2026-12-18T20:00:00Z","tool":{{"name":"CodeQL","guid":null,"version":null}}}}"#
        );
        let mine = scan_doc(2, CHECKOUT, "/language:rust", 27, 0, "2026-12-18T21:11:59Z");
        let receipt = scan_of(with_scans(
            real_job_doc(),
            &[(1, &format!("[{skip},{mine}]"))],
        ));
        assert_eq!(
            receipt.code_scanning.as_ref().map(|scan| scan.tool.clone()),
            Some(Tool {
                name: "CodeQL".to_owned(),
                version: Some("2.27.7".to_owned()),
            })
        );
    }

    #[test]
    fn only_the_filter_appended_by_the_diff_informed_stage_is_left_out_of_the_config() {
        let pull = receipt("pull_request", &pull_log());
        let group = receipt("merge_group", &group_log());
        // 做了按 diff 的分析、配置正好以那段过滤结尾：去掉它，剩下的与合并组一侧相同。
        assert!(pull.config.ends_with(DIFF_INFORMED_FILTER));
        assert_eq!(comparable_config(&pull), comparable_config(&group));
        assert_eq!(
            comparable_config(&pull),
            "name: LaneFlow CodeQL\npaths-ignore:\n  - '**/tests/**'\n  - '**/tests.rs'"
        );
        // 项目自己的过滤在追加的那段之前：去掉的只是末尾那一段，自己的原样保留。
        let own = "query-filters:\n  - exclude:\n      tags: my-own-tag";
        let with = |config: &str, base: &Receipt| Receipt {
            config: config.to_owned(),
            config_digest: digest(config),
            ..base.clone()
        };
        assert_eq!(
            comparable_config(&with(
                &format!("name: a\n{own}\n{DIFF_INFORMED_FILTER}"),
                &pull
            )),
            format!("name: a\n{own}")
        );
        // 自己的过滤两侧不同：去掉追加的那段之后差异还在，照常报出来。
        let theirs = "query-filters:\n  - exclude:\n      tags: their-own-tag";
        let differences = with(&format!("name: a\n{own}\n{DIFF_INFORMED_FILTER}"), &pull)
            .binding_differences(&with(&format!("name: a\n{theirs}"), &group));
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert!(differences[0].starts_with("配置内容："), "{differences:?}");
        // 没做按 diff 的分析却带着这段过滤：是配置自己的内容，与不带它的一侧就是不同。
        let mut log = pull_log();
        replace_line(
            &mut log,
            "Computing PR diff ranges...",
            "No precomputed diff ranges found; skipping diff-informed analysis stage.",
        );
        remove_line(&mut log, "Persisted 20 diff range(s) across 6 file(s).");
        let carried = receipt("pull_request", &log);
        assert_eq!(comparable_config(&carried), carried.config);
        let differences = carried.binding_differences(&with("name: LaneFlow CodeQL", &group));
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert!(differences[0].starts_with("配置内容："), "{differences:?}");
        // 那段过滤不在末尾（后面还有别的内容）：认不出是追加的，整段保留。
        let mid = with(&format!("name: a\n{DIFF_INFORMED_FILTER}\npaths: x"), &pull);
        assert_eq!(comparable_config(&mid), mid.config);
        // 只有一段追加的过滤与没有配置（action 打印 `{}`）是一回事。
        assert_eq!(
            with(DIFF_INFORMED_FILTER, &pull).binding_differences(&with("{}", &group)),
            Vec::<String>::new()
        );
        // 合并组一侧没做按 diff 的分析，带着这三行不会被去掉。
        assert_eq!(
            comparable_config(&with(DIFF_INFORMED_FILTER, &group)),
            DIFF_INFORMED_FILTER
        );
    }

    // ----- 比较 ---------------------------------------------------------------

    fn receipt(event: &str, log: &[String]) -> Receipt {
        let (analyses, _) = analyse(event, real_responses(event, log));
        let Analysis::Real { receipt } = analyses.into_iter().next().unwrap() else {
            panic!("应当有回执");
        };
        receipt
    }

    #[test]
    fn receipts_are_compared_field_by_field() {
        let pull = receipt("pull_request", &pull_log());
        let group = receipt("merge_group", &group_log());
        // 把合并组的回执换成 PR 一侧的配置：它的日志写明没做按 diff 的分析，末尾那段
        // 过滤就是配置自己的内容，不去掉，与去掉了追加段的 PR 一侧不一致。
        let carried = Receipt {
            config: pull.config.clone(),
            config_digest: pull.config_digest.clone(),
            ..group.clone()
        };
        let differences = pull.binding_differences(&carried);
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert!(differences[0].starts_with("配置内容："), "{differences:?}");
        assert!(!pull.mode_differences(&carried).is_empty());
        // PR 一侧的生效配置多出按 diff 的分析阶段追加的那段过滤：原始摘要不同，
        // 但那不算配置内容的差异。
        assert_ne!(pull.config_digest, group.config_digest);
        assert_eq!(pull.binding_differences(&group), Vec::<String>::new());
        // 两侧都没有配置文件：PR 一侧只剩追加的过滤，合并组一侧是 `{}`，算一致。
        let with_config = |config: &str, base: &Receipt| Receipt {
            config: config.to_owned(),
            config_digest: digest(config),
            ..base.clone()
        };
        assert_eq!(
            with_config(DIFF_INFORMED_FILTER, &pull)
                .binding_differences(&with_config("{}", &group)),
            Vec::<String>::new()
        );
        // 配置里别的行不同才算配置内容不一致。
        let differences = pull.binding_differences(&Receipt {
            config: "name: other".to_owned(),
            config_digest: digest("name: other"),
            ..group.clone()
        });
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert!(differences[0].starts_with("配置内容："), "{differences:?}");
        // CLI 与查询包升了版本。
        let differences = group.binding_differences(&Receipt {
            cli_version: "2.28.0".to_owned(),
            packs: vec![Pack {
                name: "codeql/rust-queries".to_owned(),
                version: "0.2.0".to_owned(),
            }],
            ..group.clone()
        });
        assert_eq!(differences.len(), 2, "{differences:?}");
        assert!(
            differences.contains(&"CodeQL CLI：2.27.7 对 2.28.0".to_owned()),
            "{differences:?}"
        );
        assert!(
            differences.contains(
                &"查询包：codeql/rust-queries@0.1.48 对 codeql/rust-queries@0.2.0".to_owned()
            ),
            "{differences:?}"
        );
        // 加载的查询集合不同也单列，条数相同也一样。
        let other_queries = digest("codeql/rust-queries/0.1.48/queries/other.qlx");
        let differences = group.binding_differences(&Receipt {
            queries_digest: other_queries.clone(),
            ..group.clone()
        });
        assert_eq!(
            differences,
            [format!(
                "加载的查询：3 条 {} 对 3 条 {}",
                brief(&group.queries_digest),
                brief(&other_queries)
            )]
        );
        // runner 镜像版本随时间变，也是回执的一部分。
        let differences = group.binding_differences(&Receipt {
            runner: Runner {
                image_version: "20261220.1.1".to_owned(),
                ..group.runner.clone()
            },
            ..group.clone()
        });
        assert_eq!(
            differences,
            ["runner 镜像：ubuntu-26.04 20261214.36.1 对 ubuntu-26.04 20261220.1.1"]
        );
    }

    #[test]
    fn every_bound_field_is_reported_on_its_own() {
        let group = receipt("merge_group", &group_log());
        let with = |change: fn(&mut Receipt)| {
            let mut changed = group.clone();
            change(&mut changed);
            changed
        };
        for (label, changed, expected) in [
            (
                "runner 版本",
                with(|receipt| receipt.runner.runner_version = "2.339.0".to_owned()),
                "runner 版本：2.338.2 对 2.339.0".to_owned(),
            ),
            (
                "action init",
                with(|receipt| receipt.action.init = OTHER_OID.to_owned()),
                format!("action init：{PIN} 对 {OTHER_OID}"),
            ),
            (
                "action analyze",
                with(|receipt| receipt.action.analyze = OTHER_OID.to_owned()),
                format!("action analyze：{PIN} 对 {OTHER_OID}"),
            ),
            (
                "action 版本",
                with(|receipt| receipt.action.version = "4.39.7".to_owned()),
                "action 版本：4.39.6 对 4.39.7".to_owned(),
            ),
            (
                "languages",
                with(|receipt| receipt.inputs.languages = "rust,actions".to_owned()),
                "languages：rust 对 rust,actions".to_owned(),
            ),
            (
                "build mode",
                with(|receipt| receipt.inputs.build_mode = "autobuild".to_owned()),
                "build mode：none 对 autobuild".to_owned(),
            ),
            (
                "config",
                with(|receipt| receipt.inputs.config_file = Some("./other.yml".to_owned())),
                "config：./.github/codeql/config.yml 对 ./other.yml".to_owned(),
            ),
            (
                "upload",
                with(|receipt| receipt.inputs.upload = "never".to_owned()),
                "upload：always 对 never".to_owned(),
            ),
            (
                "skip-queries",
                with(|receipt| receipt.inputs.skip_queries = true),
                "skip-queries：false 对 true".to_owned(),
            ),
            (
                "CodeQL CLI",
                with(|receipt| receipt.cli_version = "2.28.0".to_owned()),
                "CodeQL CLI：2.27.7 对 2.28.0".to_owned(),
            ),
            (
                "查询包",
                with(|receipt| receipt.packs[0].version = "0.2.0".to_owned()),
                "查询包：codeql/rust-queries@0.1.48 对 codeql/rust-queries@0.2.0".to_owned(),
            ),
            (
                "加载的查询条数",
                with(|receipt| receipt.queries_loaded = 4),
                format!(
                    "加载的查询：3 条 {} 对 4 条 {}",
                    brief(&group.queries_digest),
                    brief(&group.queries_digest)
                ),
            ),
        ] {
            assert_eq!(group.binding_differences(&changed), [expected], "{label}");
        }
    }

    #[test]
    fn the_verdict_separates_same_tree_from_receipt_differences() {
        let pull_receipt = receipt("pull_request", &pull_log());
        let group_receipt = receipt("merge_group", &group_log());
        let left = Analysis::Real {
            receipt: pull_receipt,
        };
        let right = Analysis::Real {
            receipt: group_receipt.clone(),
        };
        let verdict_of = |pull: &Analysis, group: &Analysis| {
            compare_language(
                "rust",
                &side_of(std::slice::from_ref(pull)),
                &side_of(std::slice::from_ref(group)),
            )
        };
        // 同树、回执一致；分析方式的两处不同单列，不改变判定。
        let verdict = verdict_of(&left, &right);
        assert_eq!(verdict.verdict, Verdict::SameTree);
        assert_eq!(verdict.missing, None);
        assert_eq!(verdict.pull_tree.as_deref(), Some(TREE));
        assert_eq!(verdict.group_tree.as_deref(), Some(TREE));
        assert_eq!(verdict.differences, Vec::<String>::new());
        assert_eq!(
            verdict.mode_differences,
            [
                "按 diff 的分析：做了（20 段，6 个文件） 对 没做（不是 PR 事件）".to_owned(),
                "基线：没算 对 算了".to_owned(),
            ]
        );
        // 两侧的代码扫描记录随判定带出；结果相同就没有「结果不同」。
        let scan = |commit: &str, results: u64| ScanRecord {
            id: 2,
            commit_sha: commit.to_owned(),
            category: "/language:rust".to_owned(),
            results_count: Some(results),
            rules_count: Some(27),
            tool: Tool {
                name: "CodeQL".to_owned(),
                version: Some("2.27.7".to_owned()),
            },
            created_at: "2026-12-18T21:11:59Z".to_owned(),
        };
        assert_eq!(verdict.pull_scanning, Some(scan(CHECKOUT, 0)));
        assert_eq!(verdict.group_scanning, Some(scan(GROUP_HEAD, 0)));
        assert_eq!(verdict.outcome(), Some(Outcome::Same));
        // 结果数不同才报：单列在分析方式之后，不改变判定。
        let one_more = Analysis::Real {
            receipt: Receipt {
                code_scanning: Some(scan(GROUP_HEAD, 1)),
                ..group_receipt.clone()
            },
        };
        let verdict = verdict_of(&left, &one_more);
        assert_eq!(verdict.verdict, Verdict::SameTree);
        assert_eq!(
            verdict.outcome(),
            Some(Outcome::Different(
                "代码扫描结果：PR 0 条结果、27 条规则，合并组 1 条结果、27 条规则".to_owned()
            ))
        );
        // 一侧查不到就不比。
        let unrecorded = Analysis::Real {
            receipt: Receipt {
                code_scanning: None,
                code_scanning_note: Some("重跑顶替了".to_owned()),
                ..group_receipt.clone()
            },
        };
        let verdict = verdict_of(&left, &unrecorded);
        assert_eq!(verdict.group_scanning, None);
        assert_eq!(verdict.outcome(), None);
        // 规则数不同也报。
        let fewer_rules = Analysis::Real {
            receipt: Receipt {
                code_scanning: Some(ScanRecord {
                    rules_count: Some(26),
                    ..scan(GROUP_HEAD, 0)
                }),
                ..group_receipt.clone()
            },
        };
        let verdict = verdict_of(&left, &fewer_rules);
        assert_eq!(
            verdict.outcome(),
            Some(Outcome::Different(
                "代码扫描结果：PR 0 条结果、27 条规则，合并组 0 条结果、26 条规则".to_owned()
            ))
        );
        // 树不同就是不同树，回执一致不一致都不改变判定。
        let elsewhere = Analysis::Real {
            receipt: Receipt {
                source_tree: OTHER_TREE.to_owned(),
                ..group_receipt
            },
        };
        let verdict = verdict_of(&left, &elsewhere);
        assert_eq!(verdict.verdict, Verdict::DifferentTree);
        assert_eq!(verdict.missing, None);
        // 一侧没有回执就是不等价，缺的是哪一侧分开记。
        let skipped = Analysis::NotReal {
            language: "rust".to_owned(),
            reason: "skip 分支：没有执行分析".to_owned(),
            pull_number: Some(1798),
        };
        for (pull, group, missing, expected) in [
            (
                &skipped,
                &right,
                Missing::PullNotReal,
                "PR 一侧：skip 分支：没有执行分析",
            ),
            (
                &left,
                &skipped,
                Missing::GroupNotReal,
                "合并组一侧：skip 分支：没有执行分析",
            ),
            (
                &skipped,
                &skipped,
                Missing::Neither,
                "PR 一侧：skip 分支：没有执行分析；合并组一侧：skip 分支：没有执行分析",
            ),
        ] {
            let verdict = verdict_of(pull, group);
            assert_eq!(verdict.verdict, Verdict::NotEquivalent);
            assert_eq!(verdict.missing, Some(missing));
            assert_eq!(verdict.reason.as_deref(), Some(expected));
        }
    }

    /// 两侧都有运行、分析是 `analyses` 的那一侧。
    fn side_of(analyses: &[Analysis]) -> Side {
        Side {
            run: None,
            missing: None,
            analyses: analyses.to_vec(),
        }
    }

    /// 只有 rust 的预期语言清单。
    fn rust() -> BTreeSet<String> {
        BTreeSet::from(["rust".to_owned()])
    }

    #[test]
    fn missing_runs_and_missing_jobs_are_recorded_by_what_is_missing() {
        let real = Analysis::Real {
            receipt: receipt("pull_request", &pull_log()),
        };
        // PR 一侧整个运行都没有。
        let no_pull_run = Side::missing(Missing::PullRun, "PR 一侧没有 CodeQL 运行");
        let languages =
            compare_languages(&no_pull_run, &side_of(std::slice::from_ref(&real)), &rust());
        assert_eq!(languages.len(), 1);
        assert_eq!(languages[0].language, "rust");
        assert_eq!(languages[0].missing, Some(Missing::PullRun));
        assert_eq!(
            languages[0].reason.as_deref(),
            Some("PR 一侧没有 CodeQL 运行")
        );
        // 合并组一侧没有运行，PR 一侧有分析。
        let no_group_run = Side::missing(Missing::GroupRun, "合并组一侧没有 CodeQL 运行");
        let languages = compare_languages(
            &side_of(std::slice::from_ref(&real)),
            &no_group_run,
            &rust(),
        );
        assert_eq!(languages[0].missing, Some(Missing::GroupRun));
        // 两侧都没有运行：预期语言清单上的语言各占一行，都记成缺运行，整体仍判
        // 不等价，汇总也认得。
        let languages = compare_languages(
            &no_pull_run,
            &no_group_run,
            &BTreeSet::from(["actions".to_owned(), "rust".to_owned()]),
        );
        assert_eq!(languages.len(), 2);
        assert!(
            languages
                .iter()
                .all(|language| language.missing == Some(Missing::PullRun)),
            "{languages:?}"
        );
        let mut comparison = Comparison::new("illusion-tech/laneflow", 1798, HEAD, MERGE);
        comparison.languages = languages;
        comparison.finish();
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::PullRun));
        // 两侧都有运行、一侧缺这个语言的 job。
        let empty = side_of(&[]);
        let languages = compare_languages(&empty, &side_of(std::slice::from_ref(&real)), &rust());
        assert_eq!(languages[0].missing, Some(Missing::PullNotReal));
        assert_eq!(
            languages[0].reason.as_deref(),
            Some("PR 一侧没有这个语言的 job")
        );
        let languages = compare_languages(&side_of(std::slice::from_ref(&real)), &empty, &rust());
        assert_eq!(languages[0].missing, Some(Missing::GroupNotReal));
        // 两侧的运行里都没有这个语言的 job：记成两侧都没有，不归到某一侧头上。
        let languages = compare_languages(&empty, &empty, &rust());
        assert_eq!(languages.len(), 1);
        assert_eq!(languages[0].missing, Some(Missing::Neither));
        assert_eq!(
            languages[0].reason.as_deref(),
            Some("两侧都没有这个语言的 job")
        );
        let skipped = Analysis::NotReal {
            language: "rust".to_owned(),
            reason: "skip".to_owned(),
            pull_number: Some(1798),
        };
        let languages = compare_languages(
            &side_of(std::slice::from_ref(&skipped)),
            &side_of(std::slice::from_ref(&skipped)),
            &rust(),
        );
        assert_eq!(languages[0].missing, Some(Missing::Neither));
        let mut comparison = Comparison::new("illusion-tech/laneflow", 1798, HEAD, MERGE);
        comparison.languages = languages;
        comparison.finish();
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::Neither));
        // 两侧都有回执时整体判定随树走。
        let group = Analysis::Real {
            receipt: receipt("merge_group", &group_log()),
        };
        let languages = compare_languages(
            &side_of(std::slice::from_ref(&real)),
            &side_of(std::slice::from_ref(&group)),
            &rust(),
        );
        let mut comparison = Comparison::new("illusion-tech/laneflow", 1798, HEAD, MERGE);
        comparison.languages = languages;
        comparison.finish();
        assert_eq!(comparison.verdict, Verdict::SameTree);
        assert_eq!(comparison.missing, None);
        assert!(
            comparison
                .markdown()
                .starts_with("#1798：同树\n- rust：同树。PR 树 4a931f851，合并组树 4a931f851。")
        );
    }

    #[test]
    fn the_missing_kind_of_a_comparison_is_the_first_one_in_declaration_order() {
        // 先看运行在不在，再看分析真不真实，与语言排序无关。
        let real = Analysis::Real {
            receipt: receipt("pull_request", &pull_log()),
        };
        let skipped = Analysis::NotReal {
            language: "actions".to_owned(),
            reason: "skip".to_owned(),
            pull_number: None,
        };
        let group = side_of(std::slice::from_ref(&real));
        let absent_run = compare_languages(
            &group,
            &Side::missing(Missing::GroupRun, "合并组一侧没有 CodeQL 运行"),
            &rust(),
        )
        .remove(0);
        // PR 一侧 actions 只有 skip 的 job，合并组一侧没有这个语言的 job。
        let pull = [real.clone(), skipped];
        let absent_analysis = compare_languages(&side_of(&pull), &group, &rust()).remove(0);
        assert_eq!(absent_analysis.missing, Some(Missing::GroupNotReal));
        assert_eq!(absent_run.missing, Some(Missing::GroupRun));
        let comparison = compared(5, vec![absent_analysis, absent_run]);
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::GroupRun));
    }

    // ----- 命令行与子命令 -----------------------------------------------------

    fn options(args: &[&str]) -> Result<Options, String> {
        parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    }

    fn command(args: &[&str], canned: &Canned) -> Result<String, String> {
        execute(&options(args)?, Some(&canned.github()))
    }

    #[test]
    fn options_are_read_from_the_command_line() {
        assert_eq!(
            options(&[
                "compare",
                "--pull",
                "1798",
                "--markdown",
                "--repo",
                "illusion-tech/laneflow"
            ]),
            Ok(Options {
                command: "compare".to_owned(),
                repository: Some("illusion-tech/laneflow".to_owned()),
                run_id: None,
                attempt: None,
                pull: Some(1798),
                languages: None,
                input: None,
                markdown: true,
            })
        );
        assert_eq!(
            options(&["run", "--run", "50387765505", "--attempt", "2"]),
            Ok(Options {
                command: "run".to_owned(),
                repository: None,
                run_id: Some(50387765505),
                attempt: Some(2),
                pull: None,
                languages: None,
                input: None,
                markdown: false,
            })
        );
        // 预期语言清单：逗号分隔，去首尾空白，重复的只算一个。
        assert_eq!(
            options(&[
                "compare",
                "--pull",
                "1798",
                "--languages",
                " rust , actions,rust"
            ]),
            Ok(Options {
                command: "compare".to_owned(),
                repository: None,
                run_id: None,
                attempt: None,
                pull: Some(1798),
                languages: Some(BTreeSet::from(["actions".to_owned(), "rust".to_owned()])),
                input: None,
                markdown: false,
            })
        );
        assert_eq!(
            options(&["summarize", "--input", "samples.jsonl"]),
            Ok(Options {
                command: "summarize".to_owned(),
                repository: None,
                run_id: None,
                attempt: None,
                pull: None,
                languages: None,
                input: Some("samples.jsonl".to_owned()),
                markdown: false,
            })
        );
        for (args, expected) in [
            (vec![], USAGE.to_owned()),
            (vec!["run", "--pull"], format!("--pull 缺少取值。{USAGE}")),
            (
                vec!["run", "--pull", "abc"],
                "--pull `abc` 不是数字".to_owned(),
            ),
            (
                vec!["compare", "--input"],
                format!("--input 缺少取值。{USAGE}"),
            ),
            (
                vec!["compare", "--languages", "rust,"],
                "--languages `rust,` 里有空的语言".to_owned(),
            ),
            (vec!["run", "--markdown", "--verbose"], USAGE.to_owned()),
        ] {
            assert_eq!(options(&args).unwrap_err(), expected, "{args:?}");
        }
    }

    #[test]
    fn a_subcommand_refuses_to_run_without_what_it_needs() {
        let canned = Canned::empty();
        for (args, needed) in [
            (vec!["run"], "run 需要 --run"),
            (vec!["compare"], "compare 需要 --pull"),
            (
                vec!["compare", "--pull", "1798"],
                "compare 需要 --languages",
            ),
            (vec!["summarize"], "summarize 需要 --input"),
        ] {
            let error = command(&args, &canned).unwrap_err();
            assert!(
                error.starts_with(&format!("{needed}。")),
                "{args:?}：{error}"
            );
            assert!(error.ends_with(USAGE), "{args:?}：{error}");
        }
        assert_eq!(
            command(&["bogus", "--run", "1"], &canned).unwrap_err(),
            USAGE
        );
        assert!(canned.requested().is_empty());
    }

    #[test]
    fn summarize_needs_no_repository_while_the_github_reading_subcommands_do() {
        let path = std::env::temp_dir().join(format!(
            "laneflow-codeql-receipt-no-repository-{}.jsonl",
            std::process::id()
        ));
        let line = sample(
            1798,
            &compared(1798, vec![language(Verdict::SameTree, Vec::new())]),
        );
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let input = path.to_str().unwrap();
        let owned = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        // 文档里的写法：没有环境变量，也没有 --repo。
        assert_eq!(
            run_with(&owned(&["summarize", "--input", input]), None),
            Ok(())
        );
        assert!(
            execute(&options(&["summarize", "--input", input]).unwrap(), None)
                .unwrap()
                .starts_with("样本 1 个已合并 PR：比较成功 1"),
        );
        // 读 GitHub 的两个子命令没有仓库就不跑；环境变量是空的也一样。
        let missing = format!("缺少 --repo owner/name（或 GITHUB_REPOSITORY）。{USAGE}");
        assert_eq!(
            run_with(&owned(&["run", "--run", "1"]), None).unwrap_err(),
            missing
        );
        assert_eq!(
            run_with(&owned(&["run", "--run", "1"]), Some("")).unwrap_err(),
            missing
        );
        assert_eq!(
            execute(&options(&["run", "--run", "1"]).unwrap(), None).unwrap_err(),
            missing
        );
        assert_eq!(
            execute(
                &options(&["compare", "--pull", "1798", "--languages", "rust"]).unwrap(),
                None,
            )
            .unwrap_err(),
            missing
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_run_command_reads_the_latest_attempt_unless_one_is_given() {
        let own = "actions/runs/50387765505";
        let doc = run_doc(
            50387765505,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T21:02:47Z",
        );
        let mut responses = vec![(own, Ok(doc.clone()))];
        responses.extend(real_responses("pull_request", &pull_log()));
        let canned = Canned::new(responses);
        let output = command(&["run", "--run", "50387765505"], &canned).unwrap();
        assert_eq!(
            canned.requested()[..2],
            [own.to_owned(), JOBS.to_owned()][..]
        );
        let analyses: Vec<Analysis> = serde_json::from_str(&output).unwrap();
        assert_eq!(
            analyses,
            [Analysis::Real {
                receipt: receipt("pull_request", &pull_log())
            }]
        );
        // 指定了次序：job 清单按那一次的重跑取，回执里记的也是这一次。
        let mut responses = vec![(own, Ok(doc))];
        responses.extend(real_responses("pull_request", &pull_log()));
        responses[1] = (
            "actions/runs/50387765505/attempts/2/jobs?per_page=100",
            Ok(jobs_doc(&[real_job(JOB, "rust")])),
        );
        let canned = Canned::new(responses);
        let output = command(&["run", "--run", "50387765505", "--attempt", "2"], &canned).unwrap();
        let analyses: Vec<Analysis> = serde_json::from_str(&output).unwrap();
        let Analysis::Real { receipt } = &analyses[0] else {
            panic!("{analyses:?}");
        };
        assert_eq!(
            receipt.run,
            RunRef {
                id: 50387765505,
                attempt: 2
            }
        );
        assert_eq!(
            canned.requested()[1],
            "actions/runs/50387765505/attempts/2/jobs?per_page=100"
        );
    }

    #[test]
    fn the_compare_command_prints_markdown_or_json_and_summarize_reads_a_file() {
        let canned = Canned::new(merged());
        let markdown = command(
            &[
                "compare",
                "--pull",
                "1798",
                "--languages",
                "rust",
                "--markdown",
            ],
            &canned,
        )
        .unwrap();
        assert!(
            markdown
                .starts_with("#1798：同树\n- rust：同树。PR 树 4a931f851，合并组树 4a931f851。\n"),
            "{markdown}"
        );
        // 回执一致就没有「回执不一致」的行；分析方式的两处不同各占一行。
        assert_eq!(markdown.lines().count(), 4, "{markdown}");
        assert!(!markdown.contains("回执不一致"), "{markdown}");
        assert!(
            markdown.contains("  - 分析方式不同：按 diff 的分析："),
            "{markdown}"
        );
        assert!(markdown.contains("  - 分析方式不同：基线："), "{markdown}");
        // 两侧代码扫描的结果数不同时多一行「结果不同」，判定不变。
        let mut responses = merged();
        let (_, group_scans) = responses.last_mut().unwrap();
        *group_scans = Ok(scans_doc(GROUP_HEAD, "/language:rust", 27, 1));
        let markdown = command(
            &[
                "compare",
                "--pull",
                "1798",
                "--languages",
                "rust",
                "--markdown",
            ],
            &Canned::new(responses),
        )
        .unwrap();
        assert_eq!(markdown.lines().count(), 5, "{markdown}");
        assert!(
            markdown.ends_with(
                "  - 结果不同：代码扫描结果：PR 0 条结果、27 条规则，合并组 1 条结果、27 条规则"
            ),
            "{markdown}"
        );
        let json = command(
            &["compare", "--pull", "1798", "--languages", "rust"],
            &canned,
        )
        .unwrap();
        let comparison: Comparison = serde_json::from_str(&json).unwrap();
        assert_eq!(comparison.pull, 1798);
        assert_eq!(comparison.verdict, Verdict::SameTree);
        assert_eq!(
            comparison.pull_run,
            Some(RunRef {
                id: PULL_RUN,
                attempt: 1
            })
        );

        let path = std::env::temp_dir().join(format!(
            "laneflow-codeql-receipt-compare-{}.jsonl",
            std::process::id()
        ));
        let line = sample(
            1798,
            &compared(1798, vec![language(Verdict::SameTree, Vec::new())]),
        );
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let output = command(&["summarize", "--input", path.to_str().unwrap()], &canned).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            output.lines().next(),
            Some("样本 1 个已合并 PR：比较成功 1，比较失败 0。")
        );
        let error =
            command(&["summarize", "--input", path.to_str().unwrap()], &canned).unwrap_err();
        assert!(error.starts_with("无法读取 "), "{error}");
    }

    // ----- 配对 -------------------------------------------------------------

    const PULLS: &str = "pulls/1798";
    const PULL_RUNS: &str = concat!(
        "actions/workflows/.github%2Fworkflows%2Fcodeql.yml/runs?event=pull_request",
        "&head_sha=1f2dbfcab71ebfa56d7ce2ed9c9726c5d3ecfce6&per_page=20"
    );
    const GROUP_RUNS: &str = concat!(
        "actions/workflows/.github%2Fworkflows%2Fcodeql.yml/runs?event=merge_group",
        "&head_sha=5c73287f2c49633227ddae07a06ccf87558ce0ef&per_page=20"
    );
    const PULL_BRANCH: &str = "ci/1798-example";
    /// 代码扫描里两侧分析各挂的引用：PR 是 `refs/pull/<号>/merge`，合并组是组分支。
    const PULL_REF: &str = "refs/pull/1798/merge";
    const GROUP_REF: &str =
        "refs/heads/gh-readonly-queue/main/pr-1798-3949564069dfab896ab63a414db4aa2684426291";
    const PULL_RUN: u64 = 50387765505;
    const OLDER_PULL_RUN: u64 = 50389000000;
    const LATER_RUN_OF_ANOTHER_WORKFLOW: u64 = 50388000000;
    const GROUP_RUN: u64 = 50388500000;
    const PULL_JOB: u64 = 155457525721;
    const GROUP_JOB: u64 = 155466905875;

    fn runs_doc(runs: &[String]) -> String {
        format!(r#"{{"workflow_runs":[{}]}}"#, runs.join(","))
    }

    /// 一次运行自己的文档，`path` 是它所属的 workflow。
    fn run_doc_at(id: u64, event: &str, head_branch: &str, created_at: &str, path: &str) -> String {
        format!(
            r#"{{"id":{id},"run_attempt":1,"event":"{event}","path":"{path}","head_branch":"{head_branch}","created_at":"{created_at}"}}"#
        )
    }

    /// 一次运行自己的文档，另带运行清单里的 PR 号（没合并的 PR 才有）。
    fn run_doc_listed(
        id: u64,
        event: &str,
        head_branch: &str,
        created_at: &str,
        path: &str,
        pulls: &[u64],
    ) -> String {
        let pulls = pulls
            .iter()
            .map(|number| format!(r#"{{"number":{number}}}"#))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{"id":{id},"run_attempt":1,"event":"{event}","path":"{path}","head_branch":"{head_branch}","created_at":"{created_at}","pull_requests":[{pulls}]}}"#
        )
    }

    /// PR 的文档。没合并的 PR 接口照样给测试合并提交，所以 `merge` 与 `merged`
    /// 分开给。
    fn pull_doc(merge: Option<&str>, merged: bool) -> String {
        let merge = match merge {
            Some(merge) => format!("\"{merge}\""),
            None => "null".to_owned(),
        };
        format!(
            r#"{{"head":{{"sha":"{HEAD}","ref":"{PULL_BRANCH}"}}, "merge_commit_sha":{merge}, "merged":{merged}}}"#
        )
    }

    /// 把 rust 的日志改成另一种语言的：job 日志里语言出现在 init 的命令行上。
    fn log_for(log: &[String], language: &str) -> Vec<String> {
        log.iter()
            .map(|line| line.replace("--language=rust", &format!("--language={language}")))
            .collect()
    }

    fn real_job(id: u64, language: &str) -> String {
        job_doc(
            id,
            &format!("Analyze ({language})"),
            Some("success"),
            &steps_with(&[], &[]),
        )
    }

    /// 一次运行里 `jobs` 这几个 Analyze job 配齐的应答：job 清单、每个 job 的日志、
    /// 检出提交、代码扫描分析。`reference` 是代码扫描里这次分析挂的引用。
    fn side(
        run: u64,
        jobs: &[(u64, &str)],
        log: &[String],
        checkout: &str,
        tree: &str,
        reference: &str,
    ) -> Vec<(String, Result<String, String>)> {
        let mut responses = vec![(
            format!("actions/runs/{run}/attempts/1/jobs?per_page=100"),
            Ok(jobs_doc(
                &jobs
                    .iter()
                    .map(|(id, language)| real_job(*id, language))
                    .collect::<Vec<_>>(),
            )),
        )];
        for (id, language) in jobs {
            responses.push((
                format!("actions/jobs/{id}/logs"),
                Ok(stamp(&log_for(log, language))),
            ));
        }
        responses.push((
            format!("git/commits/{checkout}"),
            Ok(format!(
                r#"{{"sha":"{checkout}","tree":{{"sha":"{tree}"}}}}"#
            )),
        ));
        responses.push((
            format!("code-scanning/analyses?ref={reference}&per_page=100&page=1"),
            Ok(scans_doc(checkout, "/language:rust", 27, 0)),
        ));
        responses
    }

    /// PR 一侧的运行清单：`extra` 是另外加进去的运行。
    fn pull_runs_doc(extra: &[String]) -> String {
        let mut runs = extra.to_vec();
        runs.extend([
            run_doc_at(
                OLDER_PULL_RUN,
                "pull_request",
                PULL_BRANCH,
                "2026-12-18T20:00:00Z",
                WORKFLOW,
            ),
            // 同一个头提交上别的 workflow 跑得更晚，但不是 CodeQL。
            run_doc_at(
                LATER_RUN_OF_ANOTHER_WORKFLOW,
                "pull_request",
                PULL_BRANCH,
                "2026-12-18T23:00:00Z",
                ".github/workflows/ci.yml",
            ),
            run_doc_at(
                PULL_RUN,
                "pull_request",
                PULL_BRANCH,
                "2026-12-18T21:00:00Z",
                WORKFLOW,
            ),
        ]);
        runs_doc(&runs)
    }

    /// PR 文档与两侧的运行清单：PR 一侧除那次 CodeQL 运行外，还有一次更早的（运行号
    /// 反而更大，所以不能按运行号挑）和一次别的 workflow 的；合并组一侧一次。
    fn head_entries() -> Vec<(String, Result<String, String>)> {
        vec![
            (PULLS.to_owned(), Ok(pull_doc(Some(MERGE), true))),
            (PULL_RUNS.to_owned(), Ok(pull_runs_doc(&[]))),
            (
                GROUP_RUNS.to_owned(),
                Ok(runs_doc(&[run_doc_at(
                    GROUP_RUN,
                    "merge_group",
                    GROUP_BRANCH,
                    "2026-12-18T22:00:00Z",
                    WORKFLOW,
                )])),
            ),
        ]
    }

    fn group_side(tree: &str) -> Vec<(String, Result<String, String>)> {
        side(
            GROUP_RUN,
            &[(GROUP_JOB, "rust")],
            &group_log(),
            GROUP_HEAD,
            tree,
            GROUP_REF,
        )
    }

    /// PR 侧与合并组侧都真实分析过、同一棵树。
    fn merged() -> Vec<(String, Result<String, String>)> {
        head_entries()
            .into_iter()
            .chain(side(
                PULL_RUN,
                &[(PULL_JOB, "rust")],
                &pull_log(),
                CHECKOUT,
                TREE,
                PULL_REF,
            ))
            .chain(group_side(TREE))
            .collect()
    }

    #[test]
    fn a_merged_pull_is_compared_by_its_last_codeql_run_on_each_side() {
        let canned = Canned::new(merged());
        let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
        assert_eq!(comparison.pull, 1798);
        assert_eq!(comparison.pull_head, HEAD);
        assert_eq!(comparison.merge_commit, MERGE);
        assert_eq!(
            comparison.pull_run,
            Some(RunRef {
                id: PULL_RUN,
                attempt: 1
            })
        );
        assert_eq!(
            comparison.group_run,
            Some(RunRef {
                id: GROUP_RUN,
                attempt: 1
            })
        );
        assert_eq!(comparison.verdict, Verdict::SameTree);
        assert_eq!(comparison.missing, None);
        assert_eq!(comparison.languages.len(), 1);
        assert_eq!(comparison.languages[0].pull_run, comparison.pull_run);
        assert_eq!(comparison.languages[0].group_run, comparison.group_run);
        // 取数顺序：PR 文档、两侧运行清单（workflow 标识整体转义），再逐侧取
        // job 清单、日志、检出提交、代码扫描。
        assert_eq!(
            canned.requested(),
            vec![
                PULLS.to_owned(),
                PULL_RUNS.to_owned(),
                GROUP_RUNS.to_owned(),
                format!("actions/runs/{PULL_RUN}/attempts/1/jobs?per_page=100"),
                format!("actions/jobs/{PULL_JOB}/logs"),
                format!("git/commits/{CHECKOUT}"),
                SCANS_PULL.to_owned(),
                format!("actions/runs/{GROUP_RUN}/attempts/1/jobs?per_page=100"),
                format!("actions/jobs/{GROUP_JOB}/logs"),
                format!("git/commits/{GROUP_HEAD}"),
                SCANS_GROUP.to_owned(),
            ]
        );
    }

    #[test]
    fn a_tie_on_created_time_is_broken_by_the_larger_run_id() {
        // 清单里另有一次创建时间相同的 CodeQL 运行，运行号更小、排在前面：取运行号
        // 大的那次，两侧都是。
        let tied_pull = run_doc_at(
            PULL_RUN - 1,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T21:00:00Z",
            WORKFLOW,
        );
        let tied_group = run_doc_at(
            GROUP_RUN - 1,
            "merge_group",
            GROUP_BRANCH,
            "2026-12-18T22:00:00Z",
            WORKFLOW,
        );
        let mut responses = merged();
        let own_pull = pull_runs_doc(&[]).replace("[", &format!("[{tied_pull},"));
        let own_group = format!(
            r#"{{"workflow_runs":[{},{}]}}"#,
            tied_group,
            run_doc_at(
                GROUP_RUN,
                "merge_group",
                GROUP_BRANCH,
                "2026-12-18T22:00:00Z",
                WORKFLOW
            )
        );
        for (path, body) in &mut responses {
            if path == PULL_RUNS {
                *body = Ok(own_pull.clone());
            }
            if path == GROUP_RUNS {
                *body = Ok(own_group.clone());
            }
        }
        let comparison = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap();
        assert_eq!(
            comparison.pull_run,
            Some(RunRef {
                id: PULL_RUN,
                attempt: 1
            })
        );
        assert_eq!(
            comparison.group_run,
            Some(RunRef {
                id: GROUP_RUN,
                attempt: 1
            })
        );
        assert_eq!(comparison.verdict, Verdict::SameTree);
    }

    #[test]
    fn an_open_pull_is_not_compared() {
        // 没合并的 PR 接口照样给测试合并提交：带着它也不入样本，更不去查运行。
        for merge in [None, Some(MERGE)] {
            let canned = Canned::new(vec![(PULLS, Ok(pull_doc(merge, false)))]);
            let error = compare_pull(&canned.github(), 1798, &rust()).unwrap_err();
            assert_eq!(error, "PR #1798 没有合并，不能比较两侧");
            assert_eq!(canned.requested(), [PULLS.to_owned()]);
        }
    }

    #[test]
    fn a_side_without_a_run_is_not_equivalent_and_reads_nothing_on_that_side() {
        // PR 头提交上没有 CodeQL 运行：只取合并组一侧。
        let mut responses = head_entries();
        responses[1] = (PULL_RUNS.to_owned(), Ok(runs_doc(&[])));
        let group_side = group_side(TREE);
        responses.extend(group_side);
        let canned = Canned::new(responses);
        let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
        assert_eq!(comparison.pull_run, None);
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::PullRun));
        // 合并组一侧有 rust 的分析：语言就从它来，PR 一侧整个缺。
        assert_eq!(
            comparison.languages,
            [LanguageVerdict {
                language: "rust".to_owned(),
                pull_tree: None,
                group_tree: None,
                pull_run: None,
                group_run: None,
                verdict: Verdict::NotEquivalent,
                differences: Vec::new(),
                mode_differences: Vec::new(),
                pull_scanning: None,
                group_scanning: None,
                reason: Some("PR 一侧没有 CodeQL 运行".to_owned()),
                missing: Some(Missing::PullRun),
            }]
        );
        assert_eq!(
            canned.requested(),
            vec![
                PULLS.to_owned(),
                PULL_RUNS.to_owned(),
                GROUP_RUNS.to_owned(),
                format!("actions/runs/{GROUP_RUN}/attempts/1/jobs?per_page=100"),
                format!("actions/jobs/{GROUP_JOB}/logs"),
                format!("git/commits/{GROUP_HEAD}"),
                SCANS_GROUP.to_owned(),
            ]
        );
        // 合并提交上没有合并组的 CodeQL 运行：只取 PR 一侧。
        let mut responses = head_entries();
        responses[2] = (GROUP_RUNS.to_owned(), Ok(runs_doc(&[])));
        responses.extend(side(
            PULL_RUN,
            &[(PULL_JOB, "rust")],
            &pull_log(),
            CHECKOUT,
            TREE,
            PULL_REF,
        ));
        let canned = Canned::new(responses);
        let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
        assert_eq!(comparison.group_run, None);
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::GroupRun));
        assert_eq!(
            comparison.languages[0].reason.as_deref(),
            Some("合并组一侧没有 CodeQL 运行")
        );
        assert_eq!(
            canned.requested(),
            vec![
                PULLS.to_owned(),
                PULL_RUNS.to_owned(),
                GROUP_RUNS.to_owned(),
                format!("actions/runs/{PULL_RUN}/attempts/1/jobs?per_page=100"),
                format!("actions/jobs/{PULL_JOB}/logs"),
                format!("git/commits/{CHECKOUT}"),
                SCANS_PULL.to_owned(),
            ]
        );
    }

    #[test]
    fn a_language_only_one_side_analysed_is_not_equivalent() {
        // 合并组那次运行多分析了 actions，PR 那次只有 rust：缺的语言判不等价，
        // 有的语言照常比较，整体随缺的那一项。
        let actions_job = GROUP_JOB + 1;
        let responses = head_entries()
            .into_iter()
            .chain(side(
                PULL_RUN,
                &[(PULL_JOB, "rust")],
                &pull_log(),
                CHECKOUT,
                TREE,
                PULL_REF,
            ))
            .chain(side(
                GROUP_RUN,
                &[(GROUP_JOB, "rust"), (actions_job, "actions")],
                &group_log(),
                GROUP_HEAD,
                TREE,
                GROUP_REF,
            ))
            .collect();
        let canned = Canned::new(responses);
        let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
        let languages = comparison
            .languages
            .iter()
            .map(|language| language.language.as_str())
            .collect::<Vec<_>>();
        assert_eq!(languages, ["actions", "rust"]);
        assert_eq!(comparison.languages[0].verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.languages[0].missing, Some(Missing::PullNotReal));
        assert_eq!(
            comparison.languages[0].reason.as_deref(),
            Some("PR 一侧没有这个语言的 job")
        );
        assert_eq!(comparison.languages[1].verdict, Verdict::SameTree);
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::PullNotReal));
        assert_eq!(
            comparison.markdown().lines().take(3).collect::<Vec<_>>(),
            [
                "#1798：不等价",
                "- actions：不等价。PR 一侧没有这个语言的 job。",
                "- rust：同树。PR 树 4a931f851，合并组树 4a931f851。",
            ]
        );
    }

    /// 同一个头提交、同一个分支上另一次 CodeQL 运行：更晚，但检出的是 PR #1799 的
    /// 合并引用（同头不同目标分支的 PR）。分支名与运行清单都分不出它，只有日志能。
    const FOREIGN_RUN: u64 = 50388900000;
    const FOREIGN_JOB: u64 = 155470000000;

    fn foreign_run_doc() -> String {
        run_doc_at(
            FOREIGN_RUN,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T21:30:00Z",
            WORKFLOW,
        )
    }

    /// PR #1799 的日志：检出命令拉的是它的合并引用，其余与 PR #1798 的相同。
    fn other_pull_log() -> Vec<String> {
        let mut log = pull_log();
        replace_line(
            &mut log,
            "[command]/usr/bin/git checkout --progress --force refs/remotes/pull/1798/merge",
            "[command]/usr/bin/git checkout --progress --force refs/remotes/pull/1799/merge",
        );
        log
    }

    #[test]
    fn a_run_of_another_pull_on_the_same_head_commit_does_not_displace_this_pulls_run() {
        // 运行清单不按 PR 号筛（PR 合并后清单里没有 PR 号）：同一个头提交上更晚的
        // 那次属于 PR #1799，跳过它，取属于这个 PR 的最后一次。
        let mut responses = head_entries();
        responses[1] = (
            PULL_RUNS.to_owned(),
            Ok(pull_runs_doc(&[foreign_run_doc()])),
        );
        responses.extend(side(
            FOREIGN_RUN,
            &[(FOREIGN_JOB, "rust")],
            &other_pull_log(),
            CHECKOUT,
            TREE,
            PULL_REF,
        ));
        responses.extend(merged().into_iter().skip(3));
        let canned = Canned::new(responses);
        let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
        assert_eq!(
            comparison.pull_run,
            Some(RunRef {
                id: PULL_RUN,
                attempt: 1
            })
        );
        assert_eq!(comparison.verdict, Verdict::SameTree);
        // 先看新的那次：它的 job 清单与日志读过、确认不属于这个 PR，才轮到下一次。
        let requested = canned.requested();
        assert_eq!(
            requested[..5],
            [
                PULLS.to_owned(),
                PULL_RUNS.to_owned(),
                GROUP_RUNS.to_owned(),
                format!("actions/runs/{FOREIGN_RUN}/attempts/1/jobs?per_page=100"),
                format!("actions/jobs/{FOREIGN_JOB}/logs"),
            ][..]
        );
        assert_eq!(
            requested[5],
            format!("actions/runs/{PULL_RUN}/attempts/1/jobs?per_page=100")
        );
        assert_eq!(requested.len(), 13, "{requested:?}");
    }

    #[test]
    fn a_newer_run_whose_owner_cannot_be_confirmed_is_not_replaced_by_an_older_one() {
        // 更新的那次确认不了归属（日志取不到、日志里没有 PR 号、没有 Analyze job）：
        // 它可能就是这个 PR 更新的一次运行，不拿更旧的那次当最新，记成不可比。
        let newer = run_doc_at(
            FOREIGN_RUN,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T21:30:00Z",
            WORKFLOW,
        );
        let unreadable =
            format!("读不出 job {FOREIGN_JOB} 的日志，确认不了属于 PR #1798：下载超时");
        for (jobs, log, why) in [
            (
                jobs_doc(&[real_job(FOREIGN_JOB, "rust")]),
                Some(Err("下载超时".to_owned())),
                unreadable.as_str(),
            ),
            (
                jobs_doc(&[real_job(FOREIGN_JOB, "rust")]),
                Some(Ok(stamp(&group_log()))),
                format!("job {FOREIGN_JOB} 的日志里读不出检出的 PR 号，确认不了属于 PR #1798")
                    .as_str(),
            ),
            (jobs_doc(&[]), None, "没有 Analyze job"),
        ] {
            let mut responses = head_entries();
            responses[1] = (
                PULL_RUNS.to_owned(),
                Ok(runs_doc(&[
                    newer.clone(),
                    run_doc_at(
                        PULL_RUN,
                        "pull_request",
                        PULL_BRANCH,
                        "2026-12-18T21:00:00Z",
                        WORKFLOW,
                    ),
                ])),
            );
            responses.push((
                format!("actions/runs/{FOREIGN_RUN}/attempts/1/jobs?per_page=100"),
                Ok(jobs.clone()),
            ));
            if let Some(log) = &log {
                responses.push((format!("actions/jobs/{FOREIGN_JOB}/logs"), log.clone()));
            }
            responses.extend(merged().into_iter().skip(3));
            let canned = Canned::new(responses);
            let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
            assert_eq!(comparison.pull_run, None, "{why}");
            assert_eq!(comparison.verdict, Verdict::NotEquivalent);
            assert_eq!(comparison.missing, Some(Missing::PullRunUnattributed));
            let expected = format!(
                "PR 头提交上的 CodeQL 运行 {FOREIGN_RUN} 确认不了属于哪个 PR，不拿更旧的运行比：{why}"
            );
            assert_eq!(
                comparison.languages[0].reason.as_deref(),
                Some(expected.as_str())
            );
            // 停在确认不了的那次：更旧的、属于这个 PR 的运行没有再去读。
            assert!(
                !canned
                    .requested()
                    .iter()
                    .any(|endpoint| endpoint.starts_with(&format!("actions/runs/{PULL_RUN}/"))),
                "{:?}",
                canned.requested()
            );
            let summary = summarize(&sample(1798, &comparison)).unwrap();
            assert_eq!(
                summary.not_equivalent,
                BTreeMap::from([("PR 头提交上有确认不了归属的 CodeQL 运行".to_owned(), 1)])
            );
        }
    }

    #[test]
    fn the_run_listing_can_prove_or_disprove_ownership_without_the_logs() {
        // 运行清单自带的证据不依赖日志：清单里只有别的 PR、或者分支名不同，就是别的
        // PR 的，连 job 都不去读；清单里有这个 PR，就是它的，日志取不到也认。
        let older = run_doc_at(
            PULL_RUN,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T21:00:00Z",
            WORKFLOW,
        );
        for (label, newer) in [
            (
                "清单里是别的 PR",
                run_doc_listed(
                    FOREIGN_RUN,
                    "pull_request",
                    PULL_BRANCH,
                    "2026-12-18T21:30:00Z",
                    WORKFLOW,
                    &[1799],
                ),
            ),
            (
                "分支名不同",
                run_doc_at(
                    FOREIGN_RUN,
                    "pull_request",
                    "ci/1799-example",
                    "2026-12-18T21:30:00Z",
                    WORKFLOW,
                ),
            ),
        ] {
            let mut responses = head_entries();
            responses[1] = (PULL_RUNS.to_owned(), Ok(runs_doc(&[newer, older.clone()])));
            responses.extend(merged().into_iter().skip(3));
            let canned = Canned::new(responses);
            let comparison = compare_pull(&canned.github(), 1798, &rust()).unwrap();
            assert_eq!(
                comparison.pull_run,
                Some(RunRef {
                    id: PULL_RUN,
                    attempt: 1
                }),
                "{label}"
            );
            assert!(
                !canned
                    .requested()
                    .iter()
                    .any(|endpoint| endpoint.contains(&format!("actions/runs/{FOREIGN_RUN}/"))),
                "{label}：{:?}",
                canned.requested()
            );
        }
        // 清单里有这个 PR：日志取不到也认它的，回执读不出的原因照常带到语言行上。
        let listed = run_doc_listed(
            FOREIGN_RUN,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T21:30:00Z",
            WORKFLOW,
            &[1798],
        );
        let mut responses = head_entries();
        responses[1] = (PULL_RUNS.to_owned(), Ok(runs_doc(&[listed, older])));
        responses.push((
            format!("actions/runs/{FOREIGN_RUN}/attempts/1/jobs?per_page=100"),
            Ok(jobs_doc(&[real_job(FOREIGN_JOB, "rust")])),
        ));
        responses.push((
            format!("actions/jobs/{FOREIGN_JOB}/logs"),
            Err("下载超时".to_owned()),
        ));
        responses.extend(merged().into_iter().skip(3));
        let comparison = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap();
        assert_eq!(
            comparison.pull_run,
            Some(RunRef {
                id: FOREIGN_RUN,
                attempt: 1
            })
        );
        assert_eq!(comparison.missing, Some(Missing::PullNotReal));
        let expected =
            format!("PR 一侧：读不出 job {FOREIGN_JOB} 的日志，确认不了属于 PR #1798：下载超时");
        assert_eq!(
            comparison.languages[0].reason.as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn a_pull_whose_runs_are_all_another_pulls_is_not_compared_as_its_own() {
        // 候选一次日志里检出的是 PR #1799，一次清单里就是别的 PR：都证实不属于这个 PR。
        let listed = run_doc_listed(
            OLDER_PULL_RUN,
            "pull_request",
            PULL_BRANCH,
            "2026-12-18T20:00:00Z",
            WORKFLOW,
            &[1799],
        );
        let mut responses = head_entries();
        responses[1] = (
            PULL_RUNS.to_owned(),
            Ok(runs_doc(&[foreign_run_doc(), listed])),
        );
        responses.extend(side(
            FOREIGN_RUN,
            &[(FOREIGN_JOB, "rust")],
            &other_pull_log(),
            CHECKOUT,
            TREE,
            PULL_REF,
        ));
        responses.extend(merged().into_iter().skip(3));
        let comparison = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap();
        assert_eq!(comparison.pull_run, None);
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::PullRunForeign));
        assert_eq!(
            comparison.languages[0].reason.as_deref(),
            Some(
                "PR 头提交上的 CodeQL 运行都是别的 PR 的：\
                 运行 50388900000 检出的是 PR #1799 的合并引用；\
                 运行 50389000000 是别的 PR 的"
            )
        );
        let summary = summarize(&sample(1798, &comparison)).unwrap();
        assert_eq!(
            summary.not_equivalent,
            BTreeMap::from([("PR 头提交上的 CodeQL 运行都是别的 PR 的".to_owned(), 1)])
        );
    }

    #[test]
    fn a_language_expected_but_absent_from_both_runs_is_recorded_and_still_summarisable() {
        // 预期 rust 与 actions，两侧运行都只分析了 rust：缺的语言记成两侧都没有，
        // 整体不等价；汇总照常出数。
        let expected = BTreeSet::from(["actions".to_owned(), "rust".to_owned()]);
        let comparison = compare_pull(&Canned::new(merged()).github(), 1798, &expected).unwrap();
        let absent = &comparison.languages[0];
        assert_eq!(absent.language, "actions");
        assert_eq!(absent.verdict, Verdict::NotEquivalent);
        assert_eq!(absent.missing, Some(Missing::Neither));
        assert_eq!(absent.reason.as_deref(), Some("两侧都没有这个语言的 job"));
        assert_eq!(comparison.languages[1].verdict, Verdict::SameTree);
        assert_eq!(comparison.verdict, Verdict::NotEquivalent);
        assert_eq!(comparison.missing, Some(Missing::Neither));
        let summary = summarize(&sample(1798, &comparison)).unwrap();
        assert_eq!(
            summary.by_language["actions"],
            LanguageCount {
                not_equivalent: 1,
                ..LanguageCount::default()
            }
        );
        // 两侧运行都在、却一个 Analyze job 都没有：没有 job 能证明运行属于这个 PR，
        // 预期语言各占一行记成确认不了归属，汇总不整批拒绝。
        let responses = vec![
            (PULLS.to_owned(), Ok(pull_doc(Some(MERGE), true))),
            (
                PULL_RUNS.to_owned(),
                Ok(runs_doc(&[run_doc_at(
                    PULL_RUN,
                    "pull_request",
                    PULL_BRANCH,
                    "2026-12-18T21:00:00Z",
                    WORKFLOW,
                )])),
            ),
            (
                GROUP_RUNS.to_owned(),
                Ok(runs_doc(&[run_doc_at(
                    GROUP_RUN,
                    "merge_group",
                    GROUP_BRANCH,
                    "2026-12-18T22:00:00Z",
                    WORKFLOW,
                )])),
            ),
            (
                format!("actions/runs/{PULL_RUN}/attempts/1/jobs?per_page=100"),
                Ok(jobs_doc(&[])),
            ),
            (
                format!("actions/runs/{GROUP_RUN}/attempts/1/jobs?per_page=100"),
                Ok(jobs_doc(&[])),
            ),
        ];
        let comparison = compare_pull(&Canned::new(responses).github(), 1798, &expected).unwrap();
        assert_eq!(
            comparison
                .languages
                .iter()
                .map(|language| language.language.as_str())
                .collect::<Vec<_>>(),
            ["actions", "rust"]
        );
        assert_eq!(comparison.missing, Some(Missing::PullRunUnattributed));
        assert!(
            comparison
                .languages
                .iter()
                .all(|language| language.missing == Some(Missing::PullRunUnattributed)),
            "{:?}",
            comparison.languages
        );
        let summary = summarize(&sample(1798, &comparison)).unwrap();
        assert_eq!(
            summary.not_equivalent,
            BTreeMap::from([("PR 头提交上有确认不了归属的 CodeQL 运行".to_owned(), 1)])
        );
        assert_eq!(summary.by_language.len(), 2);
    }

    #[test]
    fn counts_that_cannot_be_read_are_not_reported_as_equal() {
        // PR 一侧那条记录的结果数读不到：不算一致，也不算不一致；判定照旧，汇总里单列。
        let unknown = format!(
            r#"{{"id":3,"commit_sha":"{CHECKOUT}","category":"/language:rust","results_count":null,"rules_count":27,"created_at":"2026-12-18T21:11:59Z","tool":{{"name":"CodeQL","version":"2.27.7"}}}}"#
        );
        let mut responses = merged();
        for (path, body) in &mut responses {
            if path.as_str() == SCANS_PULL {
                *body = Ok(format!("[{unknown}]"));
            }
        }
        let comparison = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap();
        assert_eq!(comparison.verdict, Verdict::SameTree);
        assert_eq!(comparison.languages[0].outcome(), Some(Outcome::Unknown));
        let markdown = comparison.markdown();
        assert!(
            markdown.ends_with("  - 结果对照：有一侧的结果数或规则数读不出，比不了"),
            "{markdown}"
        );
        let summary = summarize(&sample(1798, &comparison)).unwrap();
        assert_eq!(
            (
                summary.results_compared,
                summary.results_same,
                summary.results_differ,
                summary.results_unknown
            ),
            (1, 0, 0, 1)
        );
    }

    #[test]
    fn a_different_tree_on_the_merge_group_side_is_reported_as_such() {
        let responses = head_entries()
            .into_iter()
            .chain(side(
                PULL_RUN,
                &[(PULL_JOB, "rust")],
                &pull_log(),
                CHECKOUT,
                TREE,
                PULL_REF,
            ))
            .chain(group_side(OTHER_TREE))
            .collect();
        let comparison = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap();
        assert_eq!(comparison.verdict, Verdict::DifferentTree);
        assert_eq!(comparison.missing, None);
        assert_eq!(comparison.languages[0].pull_tree.as_deref(), Some(TREE));
        assert_eq!(
            comparison.languages[0].group_tree.as_deref(),
            Some(OTHER_TREE)
        );
        assert_eq!(comparison.markdown().lines().next(), Some("#1798：不同树"));
        assert_eq!(
            comparison.markdown().lines().nth(1),
            Some("- rust：不同树。PR 树 4a931f851，合并组树 bbbbbbbbb。")
        );
    }

    #[test]
    fn an_unreadable_document_stops_the_comparison() {
        for (at, body, expected) in [
            (0, Err("限流".to_owned()), "限流"),
            (
                1,
                Ok("not json".to_owned()),
                "CodeQL 运行清单的 Actions 元数据格式无法识别",
            ),
        ] {
            let mut responses = merged();
            responses[at].1 = body;
            let error = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap_err();
            assert_eq!(error, expected);
        }
        // PR 一侧的 job 清单读不了也一样，不拿空清单顶。
        let mut responses = merged();
        responses[3].1 = Err("限流".to_owned());
        let error = compare_pull(&Canned::new(responses).github(), 1798, &rust()).unwrap_err();
        assert_eq!(error, "限流");
    }

    // ----- 汇总 -------------------------------------------------------------

    /// 两侧同一个真实分析的比较结果，按需改判定与差异。
    fn language(verdict: Verdict, differences: Vec<String>) -> LanguageVerdict {
        let real = Analysis::Real {
            receipt: receipt("pull_request", &pull_log()),
        };
        let mut language = compare_language(
            "rust",
            &side_of(std::slice::from_ref(&real)),
            &side_of(std::slice::from_ref(&real)),
        );
        language.verdict = verdict;
        language.differences = differences;
        language
    }

    fn compared(pull: u64, languages: Vec<LanguageVerdict>) -> Comparison {
        let mut comparison = Comparison::new("illusion-tech/laneflow", pull, HEAD, MERGE);
        comparison.languages = languages;
        comparison.finish();
        comparison
    }

    /// 回放的逐 PR 脚本留下的一行：`compare --pull` 的输出加上 PR 号与成败。
    fn sample(pull: u64, comparison: &Comparison) -> String {
        serde_json::to_string(&serde_json::json!({
            "pull": pull,
            "ok": true,
            "comparison": comparison,
        }))
        .unwrap()
    }

    fn failure(pull: u64, reason: &str) -> String {
        serde_json::to_string(&serde_json::json!({ "pull": pull, "ok": false, "reason": reason }))
            .unwrap()
    }

    #[test]
    fn a_batch_is_summarised_with_failures_and_missing_sides_listed() {
        let same = compared(1796, vec![language(Verdict::SameTree, Vec::new())]);
        let differs = compared(
            1798,
            vec![language(
                Verdict::SameTree,
                vec![
                    "配置内容：a 对 b".to_owned(),
                    "CodeQL CLI：1 对 2".to_owned(),
                ],
            )],
        );
        let other = compared(1793, vec![language(Verdict::DifferentTree, Vec::new())]);
        let real = Analysis::Real {
            receipt: receipt("pull_request", &pull_log()),
        };
        let missing = compared(
            1788,
            compare_languages(
                &side_of(std::slice::from_ref(&real)),
                &Side::missing(Missing::GroupRun, "合并组一侧没有 CodeQL 运行"),
                &rust(),
            ),
        );
        // #1791 两侧的代码扫描结果数不同（同树、回执一致时才会比到这一项）。
        let mut found = language(Verdict::SameTree, Vec::new());
        found.group_scanning.as_mut().unwrap().results_count = Some(1);
        let again = compared(1791, vec![found]);
        // #1790 合并组一侧的代码扫描记录查不到：回执照比，结果不比。
        let mut unrecorded = language(Verdict::SameTree, Vec::new());
        unrecorded.group_scanning = None;
        let unrecorded = compared(1790, vec![unrecorded]);
        let text = [
            sample(1798, &differs),
            String::new(),
            sample(1796, &same),
            sample(1791, &again),
            sample(1790, &unrecorded),
            failure(1800, "GitHub API 无法读取 PR"),
            sample(1793, &other),
            sample(1788, &missing),
        ]
        .join("\n");
        let summary = summarize(&text).unwrap();
        assert_eq!((summary.pulls, summary.compared), (7, 6));
        assert_eq!(
            summary.failed,
            BTreeMap::from([(1800, "GitHub API 无法读取 PR".to_owned())])
        );
        assert_eq!((summary.same_tree, summary.different_tree), (4, 1));
        assert_eq!(
            summary.not_equivalent,
            BTreeMap::from([(Missing::GroupRun.text().to_owned(), 1)])
        );
        assert_eq!(
            summary.by_language,
            BTreeMap::from([(
                "rust".to_owned(),
                LanguageCount {
                    same_tree: 4,
                    receipt_same: 3,
                    receipt_differs: 1,
                    different_tree: 1,
                    not_equivalent: 1,
                }
            )])
        );
        assert_eq!(
            (
                summary.results_compared,
                summary.results_same,
                summary.results_differ
            ),
            (3, 2, 1)
        );
        assert_eq!(
            summary.difference_fields,
            BTreeMap::from([("CodeQL CLI".to_owned(), 1), ("配置内容".to_owned(), 1)])
        );
        assert_eq!(
            summary.markdown(),
            [
                "样本 7 个已合并 PR：比较成功 6，比较失败 1。",
                "比较成功的里：同树 4（66.7%），不同树 1，不等价 1。",
                "- PR 头提交上没有 CodeQL 运行：0",
                "- PR 头提交上有确认不了归属的 CodeQL 运行：0",
                "- PR 头提交上的 CodeQL 运行都是别的 PR 的：0",
                "- 合并提交上没有合并组的 CodeQL 运行：1",
                "- 两侧都没有真实分析：0",
                "- PR 一侧没有真实分析：0",
                "- 合并组一侧没有真实分析：0",
                "同树的里回执完全一致 3，回执有差异 1。",
                "两侧代码扫描记录都在的同树语言 3 个：结果一致 2，不一致 1，计数读不出 0。",
                "回执有差异的字段（按语言计数）：",
                "- CodeQL CLI：1",
                "- 配置内容：1",
                "逐语言（同树 / 不同树 / 不等价）：",
                "- rust：4 / 1 / 1",
                "比较失败的 PR：",
                "- #1800：GitHub API 无法读取 PR",
            ]
            .join("\n")
        );
    }

    #[test]
    fn the_share_is_rounded_to_one_decimal_and_is_zero_when_nothing_compared() {
        let same = |pull| compared(pull, vec![language(Verdict::SameTree, Vec::new())]);
        let other = compared(3, vec![language(Verdict::DifferentTree, Vec::new())]);
        let text = [sample(1, &same(1)), sample(2, &same(2)), sample(3, &other)].join("\n");
        let summary = summarize(&text).unwrap();
        assert!(
            summary
                .markdown()
                .contains("同树 2（66.7%），不同树 1，不等价 0。"),
            "{}",
            summary.markdown()
        );
        let summary = summarize(&failure(9, "超时")).unwrap();
        assert_eq!((summary.pulls, summary.compared), (1, 0));
        assert!(
            summary
                .markdown()
                .contains("同树 0（0.0%），不同树 0，不等价 0。"),
            "{}",
            summary.markdown()
        );
        // 失败的行没有原因时记空串，不丢这一行。
        let summary = summarize(r#"{"pull":5,"ok":false}"#).unwrap();
        assert_eq!(summary.failed, BTreeMap::from([(5, String::new())]));
    }

    #[test]
    fn a_sample_line_that_does_not_carry_a_comparison_is_rejected() {
        let same = compared(1796, vec![language(Verdict::SameTree, Vec::new())]);
        assert_eq!(summarize("").unwrap_err(), "样本是空的");
        assert_eq!(summarize("\n  \n").unwrap_err(), "样本是空的");
        // 行号按文件里的物理行报。
        let error = summarize(&format!("{}\n\nnot json", sample(1796, &same))).unwrap_err();
        assert!(error.starts_with("第 3 行不是比较结果："), "{error}");
        // 成功的行必须带比较结果，且结果里的 PR 号与行里的一致。
        assert_eq!(
            summarize(r#"{"pull":5,"ok":true}"#).unwrap_err(),
            "第 1 行（PR #5）没有比较结果"
        );
        assert_eq!(
            summarize(&sample(4, &same)).unwrap_err(),
            "第 1 行（PR #4）没有比较结果"
        );
        // 判了不等价就得说明缺的是什么。预期语言清单必给之后比较结果不会再一行
        // 都没有；守卫仍在，手工构造的空结果照样拒绝。
        let mut nothing = Comparison::new("illusion-tech/laneflow", 7, HEAD, MERGE);
        nothing.finish();
        assert_eq!(
            summarize(&sample(7, &nothing)).unwrap_err(),
            "PR #7 判了不等价却没有说明缺的是什么"
        );
    }
}
