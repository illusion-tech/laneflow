//! 主干默认测试复用的两份事实与前置判定（#1786）。
//!
//! [`SuccessReceipt`] 是成功回执：一次成功的完整默认测试的来源身份、有效配置与
//! 完整结果。[`ExpectedEvidence`] 是预期证据：不执行测试也能得到的本轮有效配置与
//! 可执行测试清单。[`judge`] 只比较这两者，不读日志、不访问网络——影子阶段的预期
//! 证据取自 `main` 已完成的默认测试日志，前置判定启用后取自本轮环境与
//! `cargo nextest list`，判定本身不变；预期证据取自步骤启动时的环境时，环境变量按
//! [`judge_declared`] 比。任何一项对不上都是回退，不产出部分成立的结论。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub(super) const RECEIPT_FORMAT: &str = "laneflow.workspace-default-tests-receipt";
pub(super) const RECEIPT_SCHEMA: u32 = 1;
/// 回执允许的来源事件。只有合并组会在与 `main` 相同的提交上跑过完整默认测试。
pub(super) const ALLOWED_EVENTS: [&str; 1] = ["merge_group"];

/// 完整默认测试的范围：包选择、Cargo 构建参数与 nextest 过滤条件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Scope {
    /// 步骤环境 `WORKSPACE_PACKAGES`，完整默认测试恒为 `*`。
    pub packages: String,
    /// `cargo nextest` 的构建参数。
    pub cargo_args: Vec<String>,
    /// nextest 的过滤表达式。
    pub nextest_filter: String,
}

/// 回执与预期证据必须逐项一致的有效配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Configuration {
    /// runner 镜像与版本，取自 runner 初始化日志的 `Image:` 与 `Version:` 两行。
    pub runner: [String; 2],
    /// 实际执行的 rustc 与 Cargo 的版本行。
    pub rustc: String,
    pub cargo: String,
    /// 实际安装并使用的 cargo-nextest 版本。
    pub nextest: String,
    /// 默认测试步骤的启动命令行。
    pub command: String,
    pub scope: Scope,
    /// 步骤环境里以 `RUST`、`CARGO_`、`NEXTEST_` 开头的变量。
    pub environment: BTreeMap<String, String>,
}

/// 回执的来源：哪个 workflow run 的哪次尝试、哪个 job、在哪个检出上产出。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Source {
    pub repository: String,
    /// workflow 文件在仓库里的路径。
    pub workflow_path: String,
    pub workflow_id: u64,
    pub run_id: u64,
    pub run_attempt: u64,
    /// 触发这次运行的事件。
    pub event: String,
    /// 实际检出的提交，40 位十六进制。
    pub head_sha: String,
    /// 运行所在的分支；合并组是 `gh-readonly-queue/main/…`。
    pub head_branch: String,
    pub job_id: u64,
}

/// 完整默认测试的结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct TestResults {
    /// 逐项通过的用例：非空，按字典序且不重复。完整性靠这两点成立，判定时核对。
    pub passed: Vec<String>,
    /// 未执行的用例数量。
    pub skipped: usize,
    /// 实际执行秒数，只用于报告，不参与比较。
    pub elapsed_seconds: f64,
}

/// 一次成功的完整默认测试（成功回执）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct SuccessReceipt {
    pub format: String,
    pub schema: u32,
    pub source: Source,
    pub configuration: Configuration,
    pub results: TestResults,
}

impl SuccessReceipt {
    pub(super) fn new(source: Source, configuration: Configuration, results: TestResults) -> Self {
        Self {
            format: RECEIPT_FORMAT.to_owned(),
            schema: RECEIPT_SCHEMA,
            source,
            configuration,
            results,
        }
    }
}

/// 不执行测试也能得到的预期证据：本轮的有效配置与可执行测试清单。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct ExpectedEvidence {
    pub repository: String,
    pub workflow_path: String,
    pub head_sha: String,
    pub configuration: Configuration,
    /// 可执行的用例清单：非空，按字典序且不重复。回执的通过清单必须与它逐项一致。
    pub executable: Vec<String>,
    /// 不执行的用例数量。
    pub skipped: usize,
}

/// 回退的原因。每项对应一处必须一致的事实，报告与后续度量按它归类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    Format,
    Repository,
    Workflow,
    Event,
    HeadSha,
    RunnerImage,
    Rustc,
    Cargo,
    Nextest,
    Command,
    Scope,
    Environment,
    PassedCases,
    ResultsShape,
    SkippedCount,
}

impl Reason {
    pub(super) fn describe(self) -> &'static str {
        match self {
            Self::Format => "回执格式或版本",
            Self::Repository => "仓库",
            Self::Workflow => "workflow",
            Self::Event => "来源事件",
            Self::HeadSha => "检出提交",
            Self::RunnerImage => "runner 镜像或版本",
            Self::Rustc => "rustc 版本",
            Self::Cargo => "Cargo 版本",
            Self::Nextest => "nextest 版本",
            Self::Command => "默认测试命令",
            Self::Scope => "默认测试范围（包、Cargo 参数或过滤条件）",
            Self::Environment => "构建与测试环境",
            Self::PassedCases => "通过用例清单",
            Self::ResultsShape => "通过用例清单（须非空、有序、不重复）",
            Self::SkippedCount => "跳过用例数量",
        }
    }
}

impl Reason {
    /// 全部原因。名字互不相同，写进日志行再读回时靠它认。
    pub(super) const EVERY: [Self; 15] = [
        Self::Format,
        Self::Repository,
        Self::Workflow,
        Self::Event,
        Self::HeadSha,
        Self::RunnerImage,
        Self::Rustc,
        Self::Cargo,
        Self::Nextest,
        Self::Command,
        Self::Scope,
        Self::Environment,
        Self::PassedCases,
        Self::ResultsShape,
        Self::SkippedCount,
    ];

    /// 写进日志行的名字，与序列化用的 snake_case 相同。
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Repository => "repository",
            Self::Workflow => "workflow",
            Self::Event => "event",
            Self::HeadSha => "head_sha",
            Self::RunnerImage => "runner_image",
            Self::Rustc => "rustc",
            Self::Cargo => "cargo",
            Self::Nextest => "nextest",
            Self::Command => "command",
            Self::Scope => "scope",
            Self::Environment => "environment",
            Self::PassedCases => "passed_cases",
            Self::ResultsShape => "results_shape",
            Self::SkippedCount => "skipped_count",
        }
    }

    /// 从日志行的名字读回原因；不认识的名字不算原因。
    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::EVERY.into_iter().find(|reason| reason.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Reusable,
    Fallback(Vec<Reason>),
}

/// 环境变量怎么比。其余各项两种比法相同。
///
/// 回执里的环境读自 Actions 的步骤头：runner 交给默认测试那一步的变量里，名字带
/// `RUST`、`CARGO_`、`NEXTEST_` 的那些。事后判定两侧都读步骤头，逐项相等。前置判定的
/// 预期一侧读的是本步骤启动时、调用 cargo 之前存下的环境：步骤头的变量都在，值相同，
/// 另有 runner 机器自带的、步骤头不印的。所以前置只比回执里有的那几项，每一项都要在
/// 本轮同名同值；本轮多出来的不比。同一提交的 workflow 声明相同，步骤头里有哪些变量
/// 两边一致，这样比与事后判定的逐项相等等价。回执里有的变量在本轮被改了值或者不见了，
/// 照常回退。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Environment {
    Exact,
    ReceiptOnly,
}

impl Configuration {
    /// `self` 是回执一侧。
    pub(super) fn differences(&self, other: &Self, environment: Environment) -> Vec<Reason> {
        let environment_differs = match environment {
            Environment::Exact => self.environment != other.environment,
            Environment::ReceiptOnly => self
                .environment
                .iter()
                .any(|(name, value)| other.environment.get(name) != Some(value)),
        };
        [
            (Reason::RunnerImage, self.runner != other.runner),
            (Reason::Rustc, self.rustc != other.rustc),
            (Reason::Cargo, self.cargo != other.cargo),
            (Reason::Nextest, self.nextest != other.nextest),
            (Reason::Command, self.command != other.command),
            (Reason::Scope, self.scope != other.scope),
            (Reason::Environment, environment_differs),
        ]
        .into_iter()
        .filter_map(|(reason, differs)| differs.then_some(reason))
        .collect()
    }
}

/// 前置判定：回执格式有效、来源事件在允许范围内、两边的用例清单都完整（非空、
/// 有序、不重复），且与预期证据逐项一致，才是可复用。清单相等本身证明不了完整：
/// 两边同样为空或带同样的重复项时也会相等。
pub(super) fn judge(receipt: &SuccessReceipt, expected: &ExpectedEvidence) -> Verdict {
    compare(receipt, expected, Environment::Exact)
}

/// 给前置判定用：与 [`judge`] 相同，只是环境变量按 [`Environment::ReceiptOnly`] 比。
pub(super) fn judge_declared(receipt: &SuccessReceipt, expected: &ExpectedEvidence) -> Verdict {
    compare(receipt, expected, Environment::ReceiptOnly)
}

fn compare(
    receipt: &SuccessReceipt,
    expected: &ExpectedEvidence,
    environment: Environment,
) -> Verdict {
    let mut reasons = Vec::new();
    if receipt.format != RECEIPT_FORMAT || receipt.schema != RECEIPT_SCHEMA {
        reasons.push(Reason::Format);
    }
    if receipt.source.repository != expected.repository {
        reasons.push(Reason::Repository);
    }
    if receipt.source.workflow_path != expected.workflow_path {
        reasons.push(Reason::Workflow);
    }
    if !ALLOWED_EVENTS.contains(&receipt.source.event.as_str()) {
        reasons.push(Reason::Event);
    }
    if receipt.source.head_sha != expected.head_sha {
        reasons.push(Reason::HeadSha);
    }
    reasons.extend(
        receipt
            .configuration
            .differences(&expected.configuration, environment),
    );
    if !complete(&receipt.results.passed) || !complete(&expected.executable) {
        reasons.push(Reason::ResultsShape);
    }
    if receipt.results.passed != expected.executable {
        reasons.push(Reason::PassedCases);
    }
    if receipt.results.skipped != expected.skipped {
        reasons.push(Reason::SkippedCount);
    }
    if reasons.is_empty() {
        Verdict::Reusable
    } else {
        Verdict::Fallback(reasons)
    }
}

/// 用例清单完整：非空，且严格递增（按字典序、不重复）。
fn complete(cases: &[String]) -> bool {
    !cases.is_empty() && cases.windows(2).all(|pair| pair[0] < pair[1])
}

/// 写进 job 日志的结论行的开头：`workspace-test-reuse <键>=<值>…`。两个影子各写一行，
/// 事后影子读前置判定的那一行并排报告，收数脚本按行统计。
pub(super) const LINE_HEAD: &str = "workspace-test-reuse";

/// 值只由字母、数字和 `_ . | + - / : @` 组成时可以不加引号。
fn bare(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.|+-/:@".contains(&byte))
}

/// 一行 `键=值`：能不加引号的原样写，否则加双引号并把反斜杠与双引号转义，控制字符
/// 换成空格。写出来的行用 [`read_line`] 读得回。
pub(super) fn log_line(fields: &[(&str, &str)]) -> String {
    let mut line = String::from(LINE_HEAD);
    for (key, value) in fields {
        line.push(' ');
        line.push_str(key);
        line.push('=');
        if bare(value) {
            line.push_str(value);
        } else {
            line.push('"');
            for character in value.chars() {
                match character {
                    '\\' => line.push_str("\\\\"),
                    '"' => line.push_str("\\\""),
                    other if other.is_control() => line.push(' '),
                    other => line.push(other),
                }
            }
            line.push('"');
        }
    }
    line
}

/// 读回 [`log_line`] 写的一行。头对不上、键不合规矩、裸值带着本该加引号的字符、引号
/// 不成对、转义不认识或键重复，都不算一行结论。
pub(super) fn read_line(line: &str) -> Option<BTreeMap<String, String>> {
    let mut rest = line.strip_prefix(LINE_HEAD)?.strip_prefix(' ')?;
    let mut fields = BTreeMap::new();
    while !rest.is_empty() {
        let equals = rest.find('=')?;
        let key = &rest[..equals];
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        {
            return None;
        }
        rest = &rest[equals + 1..];
        let (value, tail) = match rest.strip_prefix('"') {
            Some(quoted) => {
                let mut value = String::new();
                let mut characters = quoted.chars();
                let mut closed = false;
                while let Some(character) = characters.next() {
                    match character {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match characters.next() {
                            Some('\\') => value.push('\\'),
                            Some('"') => value.push('"'),
                            _ => return None,
                        },
                        other if other.is_control() => return None,
                        other => value.push(other),
                    }
                }
                closed.then_some((value, characters.as_str()))?
            }
            None => {
                let end = rest.find(' ').unwrap_or(rest.len());
                let value = &rest[..end];
                if !bare(value) {
                    return None;
                }
                (value.to_owned(), &rest[end..])
            }
        };
        rest = tail.strip_prefix(' ').unwrap_or(tail);
        if fields.insert(key.to_owned(), value).is_some() {
            return None;
        }
    }
    Some(fields)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn source() -> Source {
        Source {
            repository: "illusion-tech/laneflow".to_owned(),
            workflow_path: ".github/workflows/ci.yml".to_owned(),
            workflow_id: 7,
            run_id: 100,
            run_attempt: 1,
            event: "merge_group".to_owned(),
            head_sha: "0ebc8a2f1cf5d31120038cc9963df4ae3b866b20".to_owned(),
            head_branch: "gh-readonly-queue/main/pr-1-abc".to_owned(),
            job_id: 500,
        }
    }

    fn configuration() -> Configuration {
        Configuration {
            runner: [
                "Image: ubuntu-26.04".to_owned(),
                "Version: 20261116.88.1".to_owned(),
            ],
            rustc: "rustc 1.99.1 (58cf8f9c3 2026-10-13)".to_owned(),
            cargo: "cargo 1.99.1 (5f94df478 2026-08-27)".to_owned(),
            nextest: "0.9.145".to_owned(),
            command: "##[group]Run cargo run --quiet --locked -p xtask -- run-workspace-tests"
                .to_owned(),
            scope: Scope {
                packages: "*".to_owned(),
                cargo_args: vec!["--workspace".to_owned()],
                nextest_filter: "not (binary(corridor_traffic_smoke))".to_owned(),
            },
            environment: [(
                "RUSTFLAGS".to_owned(),
                "-C link-arg=-fuse-ld=lld".to_owned(),
            )]
            .into_iter()
            .collect(),
        }
    }

    fn receipt() -> SuccessReceipt {
        SuccessReceipt::new(
            source(),
            configuration(),
            TestResults {
                passed: vec!["a test::first".to_owned(), "b test::second".to_owned()],
                skipped: 118,
                elapsed_seconds: 319.483,
            },
        )
    }

    fn expected() -> ExpectedEvidence {
        ExpectedEvidence {
            repository: "illusion-tech/laneflow".to_owned(),
            workflow_path: ".github/workflows/ci.yml".to_owned(),
            head_sha: "0ebc8a2f1cf5d31120038cc9963df4ae3b866b20".to_owned(),
            configuration: configuration(),
            executable: vec!["a test::first".to_owned(), "b test::second".to_owned()],
            skipped: 118,
        }
    }

    #[test]
    fn judge_reuses_only_when_every_fact_matches() {
        assert_eq!(judge(&receipt(), &expected()), Verdict::Reusable);
        // 执行秒数只用于报告：两边不同不影响判定。
        let mut slower = receipt();
        slower.results.elapsed_seconds = 999.0;
        assert_eq!(judge(&slower, &expected()), Verdict::Reusable);
        // 回执里记下来的 run、attempt、分支与 job 不参与比较：它们是来源的身份，
        // 由产出回执时经 Actions 查证，不是两边要一致的事实。
        let mut elsewhere = receipt();
        elsewhere.source.run_id = 200;
        elsewhere.source.run_attempt = 3;
        elsewhere.source.job_id = 900;
        assert_eq!(judge(&elsewhere, &expected()), Verdict::Reusable);
        // 回执自身的资格：格式或版本不认识、来源事件不在允许范围内，都不复用。
        let mut other_schema = receipt();
        other_schema.schema = RECEIPT_SCHEMA + 1;
        assert_eq!(
            judge(&other_schema, &expected()),
            Verdict::Fallback(vec![Reason::Format])
        );
        let mut other_format = receipt();
        other_format.format = "laneflow.something-else".to_owned();
        assert_eq!(
            judge(&other_format, &expected()),
            Verdict::Fallback(vec![Reason::Format])
        );
        for event in ["push", "pull_request", "schedule", ""] {
            let mut wrong_event = receipt();
            wrong_event.source.event = event.to_owned();
            assert_eq!(
                judge(&wrong_event, &expected()),
                Verdict::Fallback(vec![Reason::Event]),
                "{event:?}"
            );
        }
    }

    #[test]
    fn judge_names_each_mismatch_and_collects_all_of_them() {
        type Change = Box<dyn Fn(&mut ExpectedEvidence)>;
        let cases: Vec<(&str, Change, Vec<Reason>)> = vec![
            (
                "仓库",
                Box::new(|e: &mut ExpectedEvidence| e.repository = "someone/laneflow".to_owned()),
                vec![Reason::Repository],
            ),
            (
                "workflow",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.workflow_path = ".github/workflows/other.yml".to_owned()
                }),
                vec![Reason::Workflow],
            ),
            (
                "检出提交",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.head_sha = "6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97".to_owned()
                }),
                vec![Reason::HeadSha],
            ),
            (
                "runner 镜像或版本",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.configuration.runner[1] = "Version: 20261130.1.1".to_owned()
                }),
                vec![Reason::RunnerImage],
            ),
            (
                "rustc",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.configuration.rustc = "rustc 1.99.0 (a)".to_owned()
                }),
                vec![Reason::Rustc],
            ),
            (
                "Cargo",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.configuration.cargo = "cargo 1.99.0 (b)".to_owned()
                }),
                vec![Reason::Cargo],
            ),
            (
                "nextest",
                Box::new(|e: &mut ExpectedEvidence| e.configuration.nextest = "0.9.146".to_owned()),
                vec![Reason::Nextest],
            ),
            (
                "命令",
                Box::new(|e: &mut ExpectedEvidence| e.configuration.command.push(' ')),
                vec![Reason::Command],
            ),
            (
                "范围",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.configuration.scope.packages = "laneflow-runtime".to_owned()
                }),
                vec![Reason::Scope],
            ),
            (
                "环境",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.configuration
                        .environment
                        .insert("NEXTEST_TEST_THREADS".to_owned(), "1".to_owned());
                }),
                vec![Reason::Environment],
            ),
            (
                "通过清单多一项",
                Box::new(|e: &mut ExpectedEvidence| e.executable.push("c test::third".to_owned())),
                vec![Reason::PassedCases],
            ),
            (
                "通过清单少一项",
                Box::new(|e: &mut ExpectedEvidence| {
                    e.executable.pop();
                }),
                vec![Reason::PassedCases],
            ),
            (
                "通过清单换一项",
                Box::new(|e: &mut ExpectedEvidence| e.executable[1] = "b test::other".to_owned()),
                vec![Reason::PassedCases],
            ),
            (
                "跳过数量",
                Box::new(|e: &mut ExpectedEvidence| e.skipped = 117),
                vec![Reason::SkippedCount],
            ),
        ];
        for (label, change, reasons) in cases {
            let mut changed = expected();
            change(&mut changed);
            assert_eq!(
                judge(&receipt(), &changed),
                Verdict::Fallback(reasons.clone()),
                "{label}"
            );
        }
        // 报告按原因归类时用到的名字。
        assert_eq!(
            [
                Reason::Format,
                Reason::Event,
                Reason::Scope,
                Reason::PassedCases,
            ]
            .map(Reason::describe),
            [
                "回执格式或版本",
                "来源事件",
                "默认测试范围（包、Cargo 参数或过滤条件）",
                "通过用例清单"
            ]
        );
        // 多处同时不同：逐项列出，不只剩第一条。
        let mut several = expected();
        several.head_sha = "6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97".to_owned();
        several.configuration.nextest = "0.9.146".to_owned();
        several.skipped = 0;
        assert_eq!(
            judge(&receipt(), &several),
            Verdict::Fallback(vec![Reason::HeadSha, Reason::Nextest, Reason::SkippedCount])
        );
    }

    #[test]
    fn the_step_side_is_judged_only_on_what_the_receipt_declares() {
        // 预期一侧多出来的：runner 机器自带的、步骤头不印的变量。
        let mut step = expected();
        for (name, value) in [
            ("CARGO_HOME", "/home/runner/.cargo"),
            (
                "CARGO_TARGET_DIR",
                "/home/runner/work/laneflow/laneflow/target",
            ),
        ] {
            step.configuration
                .environment
                .insert(name.to_owned(), value.to_owned());
        }
        assert_eq!(judge_declared(&receipt(), &step), Verdict::Reusable);
        // 事后判定两侧都读步骤头，照旧逐项比：多出来的算不一致。
        assert_eq!(
            judge(&receipt(), &step),
            Verdict::Fallback(vec![Reason::Environment])
        );

        // 回执里有的变量，本轮换了值、不见了，都回退。
        let mut changed = expected();
        changed
            .configuration
            .environment
            .insert("RUSTFLAGS".to_owned(), "-C opt-level=3".to_owned());
        assert_eq!(
            judge_declared(&receipt(), &changed),
            Verdict::Fallback(vec![Reason::Environment])
        );
        let mut missing = expected();
        missing.configuration.environment.clear();
        assert_eq!(
            judge_declared(&receipt(), &missing),
            Verdict::Fallback(vec![Reason::Environment])
        );
        // 只在回执里有的变量（比如工具链步骤导出、步骤头里带着的那个）也要在本轮找到。
        let mut toolchain = receipt();
        toolchain
            .configuration
            .environment
            .insert("RUSTUP_TOOLCHAIN".to_owned(), "1.99.1".to_owned());
        assert_eq!(
            judge_declared(&toolchain, &expected()),
            Verdict::Fallback(vec![Reason::Environment])
        );
        let mut same = expected();
        same.configuration
            .environment
            .insert("RUSTUP_TOOLCHAIN".to_owned(), "1.99.1".to_owned());
        assert_eq!(judge_declared(&toolchain, &same), Verdict::Reusable);
        // 值变了就回退：步骤头里是 `1.99.1`，本轮读到的却是 rustup 的代理改写过的、
        // 带主机后缀的全名，说明环境取晚了。
        let mut rewritten = expected();
        rewritten.configuration.environment.insert(
            "RUSTUP_TOOLCHAIN".to_owned(),
            "1.99.1-x86_64-unknown-linux-gnu".to_owned(),
        );
        assert_eq!(
            judge_declared(&toolchain, &rewritten),
            Verdict::Fallback(vec![Reason::Environment])
        );
        // 其余各项照常比，环境多出来的变量不掩盖它们。
        let mut other_rustc = step.clone();
        other_rustc.configuration.rustc = "rustc 1.99.0 (a)".to_owned();
        assert_eq!(
            judge_declared(&receipt(), &other_rustc),
            Verdict::Fallback(vec![Reason::Rustc])
        );
    }

    type Lists = Box<dyn Fn(&mut SuccessReceipt, &mut ExpectedEvidence)>;

    fn set(list: &[&str]) -> Vec<String> {
        list.iter().map(|case| (*case).to_owned()).collect()
    }

    #[test]
    fn judge_rejects_incomplete_case_lists_even_when_both_sides_match() {
        // 两边同样不完整时清单相等，相等证明不了完整默认测试真的跑过。
        let both = |cases: &[&str]| {
            let cases = set(cases);
            Box::new(
                move |receipt: &mut SuccessReceipt, expected: &mut ExpectedEvidence| {
                    receipt.results.passed = cases.clone();
                    expected.executable = cases.clone();
                },
            ) as Lists
        };
        let cases = vec![
            ("两边都空", both(&[]), vec![Reason::ResultsShape]),
            (
                "两边带相同的重复项",
                both(&["a test::first", "a test::first"]),
                vec![Reason::ResultsShape],
            ),
            (
                "两边同样无序",
                both(&["b test::second", "a test::first"]),
                vec![Reason::ResultsShape],
            ),
            (
                "只有回执为空",
                Box::new(|receipt: &mut SuccessReceipt, _: &mut ExpectedEvidence| {
                    receipt.results.passed.clear();
                }),
                vec![Reason::ResultsShape, Reason::PassedCases],
            ),
            (
                "只有预期为空",
                Box::new(|_: &mut SuccessReceipt, expected: &mut ExpectedEvidence| {
                    expected.executable.clear();
                }),
                vec![Reason::ResultsShape, Reason::PassedCases],
            ),
            (
                "回执带重复项而预期不带",
                Box::new(|receipt: &mut SuccessReceipt, _: &mut ExpectedEvidence| {
                    receipt.results.passed =
                        set(&["a test::first", "a test::first", "b test::second"]);
                }),
                vec![Reason::ResultsShape, Reason::PassedCases],
            ),
        ];
        for (label, change, reasons) in cases {
            let (mut receipt, mut expected) = (receipt(), expected());
            change(&mut receipt, &mut expected);
            assert_eq!(
                judge(&receipt, &expected),
                Verdict::Fallback(reasons),
                "{label}"
            );
        }
        // 同形的通过用例：一项或多项，有序不重复。
        let mut single = receipt();
        single.results.passed = set(&["a test::first"]);
        let mut single_expected = expected();
        single_expected.executable = set(&["a test::first"]);
        assert_eq!(judge(&single, &single_expected), Verdict::Reusable);
        assert_eq!(judge(&receipt(), &expected()), Verdict::Reusable);
    }

    #[test]
    fn receipt_carries_its_format_schema_and_facts_through_json() {
        let receipt = receipt();
        let json = serde_json::to_value(&receipt).expect("回执可序列化");
        assert_eq!(json["format"], RECEIPT_FORMAT);
        assert_eq!(json["schema"], RECEIPT_SCHEMA);
        assert_eq!(json["source"]["event"], "merge_group");
        assert_eq!(
            json["source"]["head_sha"],
            "0ebc8a2f1cf5d31120038cc9963df4ae3b866b20"
        );
        assert_eq!(json["configuration"]["scope"]["packages"], "*");
        assert_eq!(json["results"]["passed"].as_array().map(Vec::len), Some(2));
        let back: SuccessReceipt = serde_json::from_value(json).expect("回执可反序列化");
        assert_eq!(back, receipt);
    }

    #[test]
    fn reasons_are_stable_snake_case_names() {
        let json =
            serde_json::to_value([Reason::RunnerImage, Reason::PassedCases]).expect("可序列化");
        assert_eq!(json, serde_json::json!(["runner_image", "passed_cases"]));
        // 日志行里的名字与序列化的一致，能互相转换；名字互不相同。
        let names = Reason::EVERY.map(|reason| reason.name());
        let unique = names.iter().copied().collect::<BTreeSet<&str>>().len();
        assert_eq!(unique, names.len());
        for reason in Reason::EVERY {
            assert_eq!(Reason::from_name(reason.name()), Some(reason));
            assert_eq!(
                serde_json::to_value(reason).expect("可序列化"),
                serde_json::json!(reason.name())
            );
        }
        for unknown in ["RunnerImage", "", "runner image", "runner_image "] {
            assert_eq!(Reason::from_name(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn log_lines_quote_only_what_needs_quoting_and_read_back() {
        let line = log_line(&[
            ("postjudge", "reusable"),
            ("reasons", "runner_image|passed_cases"),
            ("executable", "3746"),
            ("reason", "未找到同提交的合并组 CI"),
            ("path", "a \"quoted\" path\\with\\backslashes"),
            ("empty", ""),
        ]);
        assert_eq!(
            line,
            "workspace-test-reuse postjudge=reusable reasons=runner_image|passed_cases executable=3746 \
             reason=\"未找到同提交的合并组 CI\" "
                .to_owned()
                + r#"path="a \"quoted\" path\\with\\backslashes" empty="""#,
        );
        let fields = read_line(&line).expect("读回");
        assert_eq!(fields["postjudge"], "reusable");
        assert_eq!(fields["reasons"], "runner_image|passed_cases");
        assert_eq!(fields["executable"], "3746");
        assert_eq!(fields["reason"], "未找到同提交的合并组 CI");
        assert_eq!(fields["path"], "a \"quoted\" path\\with\\backslashes");
        assert_eq!(fields["empty"], "");
        // 控制字符不进日志行：换成空格，读回时同样拒绝。
        let flattened = log_line(&[("reason", "第一行\n第二行\r\t缩进")]);
        assert_eq!(
            flattened,
            "workspace-test-reuse reason=\"第一行 第二行  缩进\""
        );
        assert_eq!(
            read_line(&flattened).expect("读回")["reason"],
            "第一行 第二行  缩进"
        );
        assert_eq!(
            read_line("workspace-test-reuse reason=\"第一行\n第二行\""),
            None
        );
        // 只有头、没有字段，不算一行结论。
        assert_eq!(read_line(LINE_HEAD), None);
    }

    #[test]
    fn log_lines_reject_shapes_that_would_not_read_back_unambiguously() {
        let bad = [
            "postjudge=reusable",
            "workspace-test-reusepostjudge=reusable",
            "workspace-test-reuse =reusable",
            "workspace-test-reuse Postjudge=reusable",
            "workspace-test-reuse postjudge",
            "workspace-test-reuse postjudge=",
            "workspace-test-reuse postjudge=\"reusable",
            "workspace-test-reuse postjudge=\"rear\\\"",
            "workspace-test-reuse postjudge=\"a\\nb\"",
            "workspace-test-reuse postjudge=a\"b",
            "workspace-test-reuse postjudge=re=usable",
            "workspace-test-reuse postjudge=reusable  reasons=x",
            "workspace-test-reuse postjudge=reusable postjudge=fallback",
        ];
        for line in bad {
            assert_eq!(read_line(line), None, "{line:?}");
        }
        // 同形的通过：不带引号的值里可以带斜杠、加号、冒号与竖线，读回原样；带等号的
        // 值不能不带引号，否则读回时分不清哪边是键。
        let line = log_line(&[
            ("path", "a/b+c:d@e.f_g-h"),
            ("command", "a=b:c"),
            ("reasons", "a|b"),
        ]);
        assert_eq!(
            line,
            "workspace-test-reuse path=a/b+c:d@e.f_g-h command=\"a=b:c\" reasons=a|b"
        );
        let fields = read_line(&line).expect("读回");
        assert_eq!(fields["path"], "a/b+c:d@e.f_g-h");
        assert_eq!(fields["command"], "a=b:c");
        assert_eq!(fields["reasons"], "a|b");
    }
}
