//! 主干默认测试复用的前置判定影子（#1786 第二批）。
//!
//! 在默认测试执行之前出结论。预期证据只取自本轮：`cargo nextest list` 给出的可执行
//! 清单与跳过数量，本步骤启动时的环境里构建与测试相关的变量（workflow 在调用 cargo
//! 之前用 `env -0` 把它存成文件，路径由命令行给出；回执里的环境读自步骤头，这里只比
//! 回执里有的那几项，见 [`judge_declared`]），工具链自报的版本，runner 的镜像信息，
//! 以及检出的 workflow 里默认测试步骤的命令。回执沿用第一批：经 Actions 查证合并组
//! 那次运行后从它的日志取 [`SuccessReceipt`]，再由 [`judge_declared`] 比较。
//!
//! 影子不门禁：默认测试照常执行，本命令只出报告。结论写进步骤 summary，另往
//! job 日志写一行 `workspace-test-reuse prejudge=…`，事后影子把它并排写进自己的报告。
//! 默认测试按组拆分后（#1464）本判定不适用，与事后影子一样：认出分组 job 就在
//! 找合并组、构建测试之前结束，见 [`reuse::split_run`]。

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;

use super::workspace_test_receipt::{
    Configuration, ExpectedEvidence, Reason, Scope, SuccessReceipt, Verdict, judge_declared,
};
use super::workspace_test_reuse::{self as reuse, Compared, Facts, Run};
use super::{append_step_summary, workspace_tests};
use crate::github_api::{GhCli, Github};

const OS_RELEASE: &str = "/etc/os-release";

/// 本轮能取到的事实。生产环境读步骤启动时存下的环境文件、文件与命令输出；用例里换成
/// 登记好的回答。
trait Probes {
    /// 一次命令的标准输出；命令没有成功时带上标准错误的末尾。
    fn output(&self, program: &str, args: &[&str]) -> Result<String, String>;
    fn read(&self, path: &str) -> Result<String, String>;
    fn variable(&self, name: &str) -> Option<String>;
    /// 本步骤启动时的环境，原样；留哪些由 [`prefixed_environment`] 决定。
    fn environment(&self) -> Result<Vec<(OsString, OsString)>, String>;
}

/// 命令行给出的那个路径上，workflow 在调用 cargo 之前存下的步骤环境。
struct Local {
    environment_file: PathBuf,
}

impl Probes for Local {
    fn output(&self, program: &str, args: &[&str]) -> Result<String, String> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("无法运行 {program}：{error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(2000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            return Err(format!(
                "{program} {} 没有成功：{}",
                args.join(" "),
                tail.trim()
            ));
        }
        String::from_utf8(output.stdout)
            .map_err(|_| format!("{program} {} 的标准输出不是 UTF-8", args.join(" ")))
    }

    fn read(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|error| format!("无法读取 {path}：{error}"))
    }

    fn variable(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    }

    fn environment(&self) -> Result<Vec<(OsString, OsString)>, String> {
        let path = self.environment_file.display();
        let bytes = std::fs::read(&self.environment_file)
            .map_err(|error| format!("无法读取 {path}：{error}"))?;
        step_environment(&bytes).map_err(|reason| format!("{path} 不是步骤环境的记录：{reason}"))
    }
}

/// `env -0` 的输出：每条是「名字=值」，条与条之间用 NUL 分隔，最后一条后面也有。任何
/// 一条读不出名字都整份不认，不产出缺了一条的环境。不是 UTF-8 的字节换成替换字符，
/// 这样的值与回执里的对不上，只会让判定回退。
fn step_environment(bytes: &[u8]) -> Result<Vec<(OsString, OsString)>, String> {
    const UNTERMINATED: &str = "最后一条后面没有 NUL";
    const NO_EQUALS: &str = "有一条记录没有等号";
    const NO_NAME: &str = "有一条记录没有名字";
    let Some(records) = bytes.strip_suffix(b"\0") else {
        return Err(UNTERMINATED.to_owned());
    };
    String::from_utf8_lossy(records)
        .split('\0')
        .map(|record| {
            let (name, value) = record.split_once('=').ok_or_else(|| NO_EQUALS.to_owned())?;
            if name.is_empty() {
                return Err(NO_NAME.to_owned());
            }
            Ok((name.to_owned().into(), value.to_owned().into()))
        })
        .collect()
}

/// 这次判定必须发生在命令行给出的那个 `main` push 里：job 的环境变量与检出都要对得上。
fn confirm_this_run(
    probes: &dyn Probes,
    main: &Run,
    run_id: u64,
    attempt: u64,
) -> Result<(), String> {
    let expected = [
        ("GITHUB_RUN_ID", run_id.to_string()),
        ("GITHUB_RUN_ATTEMPT", attempt.to_string()),
        ("GITHUB_EVENT_NAME", "push".to_owned()),
        ("GITHUB_REF", "refs/heads/main".to_owned()),
        ("GITHUB_SHA", main.head_sha.clone()),
    ];
    for (name, value) in expected {
        match probes.variable(name) {
            Some(found) if found == value => {}
            Some(found) => {
                return Err(format!(
                    "环境变量 {name} 是 {found:?}，与命令行给出的运行对不上"
                ));
            }
            None => return Err(format!("缺少环境变量 {name}")),
        }
    }
    let head = probes.output("git", &["rev-parse", "HEAD"])?;
    if head.trim() != main.head_sha {
        return Err("检出的提交与 Actions 运行的提交对不上".to_owned());
    }
    Ok(())
}

/// `cargo nextest list` 的参数：与默认测试相同的构建参数与过滤条件。
fn list_args() -> Vec<String> {
    let mut args = vec![
        "nextest".to_owned(),
        "list".to_owned(),
        "--locked".to_owned(),
    ];
    args.extend(workspace_tests::workspace_args());
    args.extend([
        "-E".to_owned(),
        workspace_tests::DEFAULT_FILTER.to_owned(),
        "--message-format".to_owned(),
        "json".to_owned(),
    ]);
    args
}

/// 本轮的预期证据。`cargo nextest list` 会先把测试二进制构建出来，所以这里读到的是
/// 真正能执行的清单，不是从日志里推测的。
fn expected(
    probes: &dyn Probes,
    main: &Run,
    repository: &str,
) -> Result<(ExpectedEvidence, Vec<String>), String> {
    let list = list_args();
    let list = list.iter().map(String::as_str).collect::<Vec<_>>();
    let (executable, skipped) = executable_from_list(&probes.output("cargo", &list)?)?;
    let configuration = Configuration {
        runner: runner_lines(
            &probes.read(OS_RELEASE)?,
            probes.variable("ImageVersion").as_deref(),
        )?,
        rustc: tool_version(&probes.output("rustc", &["--version"])?, "rustc")?,
        cargo: tool_version(&probes.output("cargo", &["--version"])?, "cargo")?,
        nextest: nextest_version(&probes.output("cargo", &["nextest", "--version"])?)?,
        command: format!(
            "##[group]Run {}",
            default_test_command(&probes.read(reuse::WORKFLOW_PATH)?)?
        ),
        scope: Scope {
            packages: workspace_tests::ALL.to_owned(),
            cargo_args: workspace_tests::workspace_args(),
            nextest_filter: workspace_tests::DEFAULT_FILTER.to_owned(),
        },
        environment: prefixed_environment(probes.environment()?.into_iter()),
    };
    let notes = vec![format!(
        "- 预期证据取自本轮：可执行 {} 项用例、跳过 {} 项（`cargo nextest list`）；runner「{}」「{}」；{}；{}；nextest {}；环境变量取自本步骤启动时、调用 cargo 之前存下的文件。",
        executable.len(),
        skipped,
        configuration.runner[0],
        configuration.runner[1],
        configuration.rustc,
        configuration.cargo,
        configuration.nextest,
    )];
    Ok((
        ExpectedEvidence {
            repository: repository.to_owned(),
            workflow_path: reuse::WORKFLOW_PATH.to_owned(),
            head_sha: main.head_sha.clone(),
            configuration,
            executable,
            skipped,
        },
        notes,
    ))
}

/// 报告里写明环境变量比了哪些：回执的步骤头里有的那几项。本步骤启动时的环境里另有的
/// 一些不比（runner 机器自带的、步骤头不印的），只写名字。
fn environment_report(
    theirs: &BTreeMap<String, String>,
    ours: &BTreeMap<String, String>,
) -> String {
    if theirs.is_empty() {
        return "- 回执的步骤头里没有构建与测试相关的环境变量，环境变量没有比的。".to_owned();
    }
    fn names<'a>(names: impl Iterator<Item = &'a String>) -> String {
        names.cloned().collect::<Vec<_>>().join("、")
    }
    let extra: Vec<&String> = ours
        .keys()
        .filter(|name| !theirs.contains_key(*name))
        .collect();
    let mut line = format!("- 环境变量只比回执里有的：{}。", names(theirs.keys()));
    if !extra.is_empty() {
        line.push_str(&format!(
            "本步骤启动时的环境里另有 {} 个回执里没有的，不比（runner 机器自带的）：{}。",
            extra.len(),
            names(extra.into_iter())
        ));
    }
    line
}

/// 对不上时把两边的事实并排写出：环境变量只写名字，不写值。
fn differences(
    receipt: &SuccessReceipt,
    expected: &ExpectedEvidence,
    reasons: &[Reason],
) -> Vec<String> {
    let has = |reason| reasons.contains(&reason);
    let mut lines = Vec::new();
    let (theirs, ours) = (&receipt.configuration, &expected.configuration);
    if has(Reason::RunnerImage) {
        lines.push(format!(
            "- runner：合并组「{}」「{}」，本轮「{}」「{}」。",
            theirs.runner[0], theirs.runner[1], ours.runner[0], ours.runner[1]
        ));
    }
    for (reason, label, theirs, ours) in [
        (Reason::Rustc, "rustc", &theirs.rustc, &ours.rustc),
        (Reason::Cargo, "Cargo", &theirs.cargo, &ours.cargo),
        (Reason::Nextest, "nextest", &theirs.nextest, &ours.nextest),
        (
            Reason::Command,
            "默认测试命令",
            &theirs.command,
            &ours.command,
        ),
    ] {
        if has(reason) {
            lines.push(format!("- {label}：合并组「{theirs}」，本轮「{ours}」。"));
        }
    }
    if has(Reason::Environment) {
        let differs =
            |name: &str, value: &str| ours.environment.get(name).map(String::as_str) != Some(value);
        let names = theirs
            .environment
            .iter()
            .filter(|(name, value)| differs(name, value))
            .map(|(name, _)| name.clone())
            .collect::<BTreeSet<_>>();
        lines.push(format!(
            "- 回执里的构建与测试环境变量：{} 在本轮的值不同，或本轮没有。",
            names.into_iter().collect::<Vec<_>>().join("、")
        ));
    }
    if has(Reason::PassedCases) {
        let only = |left: &[String], right: &[String]| {
            left.iter()
                .filter(|case| right.binary_search(case).is_err())
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
        };
        lines.push(format!(
            "- 用例清单：合并组通过 {} 项，本轮可执行 {} 项；只在合并组里有的前几项：{}；只在本轮里有的前几项：{}。",
            receipt.results.passed.len(),
            expected.executable.len(),
            only(&receipt.results.passed, &expected.executable).join("、"),
            only(&expected.executable, &receipt.results.passed).join("、")
        ));
    }
    if has(Reason::SkippedCount) {
        lines.push(format!(
            "- 跳过的用例：合并组 {} 项，本轮 {} 项。",
            receipt.results.skipped, expected.skipped
        ));
    }
    lines
}

fn prejudge(
    github: &Github<'_>,
    probes: &dyn Probes,
    run_id: u64,
    attempt: u64,
    details: &mut Vec<String>,
) -> reuse::Outcome {
    let mut facts = Facts::default();
    reuse::conclude(
        prejudge_inner(github, probes, run_id, attempt, details, &mut facts),
        facts,
    )
}

fn prejudge_inner(
    github: &Github<'_>,
    probes: &dyn Probes,
    run_id: u64,
    attempt: u64,
    details: &mut Vec<String>,
    facts: &mut Facts,
) -> Result<Compared, String> {
    let main = reuse::main_run(github, run_id, attempt)?;
    confirm_this_run(probes, &main, run_id, attempt)?;
    details.push(format!("- 提交 `{}`。", main.head_sha));
    // 默认测试已按组拆分时不适用：在找合并组、构建测试之前结束。
    let split = reuse::split_run(github, &main)?;
    if !split.is_empty() {
        let names = split.iter().map(String::as_str).collect::<Vec<_>>();
        details.push(reuse::noting_split(&names));
        return Ok(Compared::NotApplicable(reuse::SPLIT_NOTICE));
    }
    let receipt = reuse::source_receipt(github, &main, details)?;
    facts.source = Some((receipt.source.run_id, receipt.source.run_attempt));
    let (expected, notes) = expected(probes, &main, github.repository)?;
    facts.executable = Some(expected.executable.len());
    facts.skipped = Some(expected.skipped);
    details.extend(notes);
    details.push(environment_report(
        &receipt.configuration.environment,
        &expected.configuration.environment,
    ));
    match judge_declared(&receipt, &expected) {
        Verdict::Reusable => {
            details.push(format!(
                "- 通过的 {} 项用例逐项一致，两边均跳过 {} 项。",
                expected.executable.len(),
                expected.skipped
            ));
            Ok(Compared::Reusable(
                "可复用。提交、本轮的有效配置和可执行测试清单与合并组的成功回执一致。",
            ))
        }
        Verdict::Fallback(reasons) => {
            details.extend(differences(&receipt, &expected, &reasons));
            Ok(Compared::Fallback(reasons))
        }
    }
}

/// 清单里该是对象的一层。逐层确认而不是反序列化进派生的结构体：后者会把数组当成
/// 缺席的字段凑出默认值，一份空清单就是这样被认成读到了的。
fn object(
    value: &serde_json::Value,
) -> Result<&serde_json::Map<String, serde_json::Value>, String> {
    value
        .as_object()
        .ok_or_else(|| "cargo nextest list 的输出不是可识别的清单".to_owned())
}

/// 从清单取可执行用例与跳过数量。用例按日志里 PASS 行的样子记：二进制 id、空格、
/// 用例名，按字典序。不执行的只认 `ignored`，它对应 Summary 行里的 `skipped`；清单的
/// 形状与 nextest 0.9.145 实际打印的不同、用例出现别的状态或原因、读出的用例数与
/// 清单自己报的 `test-count` 对不上，都整份不认，不猜它算哪边。
fn executable_from_list(list: &str) -> Result<(Vec<String>, usize), String> {
    const UNRECOGNISED: &str = "cargo nextest list 的输出不是可识别的清单";
    let value: serde_json::Value =
        serde_json::from_str(list.trim()).map_err(|_| UNRECOGNISED.to_owned())?;
    let listed = object(&value)?;
    let reported = listed
        .get("test-count")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| UNRECOGNISED.to_owned())?;
    let suites = listed
        .get("rust-suites")
        .ok_or_else(|| UNRECOGNISED.to_owned())?;
    let mut executable = Vec::new();
    let mut skipped = 0;
    for (binary, suite) in object(suites)? {
        let suite = object(suite)?;
        // 被过滤条件整份排除的二进制记成 `skipped`，没有用例；其余是 `listed`。
        match suite.get("status").and_then(serde_json::Value::as_str) {
            Some("listed" | "skipped") => {}
            _ => {
                return Err(format!(
                    "cargo nextest list 的输出里二进制 {binary} 的状态无法归类"
                ));
            }
        }
        let cases = suite
            .get("testcases")
            .ok_or_else(|| UNRECOGNISED.to_owned())?;
        for (name, case) in object(cases)? {
            let matched = case
                .as_object()
                .and_then(|case| case.get("filter-match"))
                .and_then(|matched| matched.as_object());
            let status = matched
                .and_then(|matched| matched.get("status"))
                .and_then(serde_json::Value::as_str);
            let reason = matched
                .and_then(|matched| matched.get("reason"))
                .and_then(serde_json::Value::as_str);
            match (status, reason) {
                (Some("matches"), None) => executable.push(format!("{binary} {name}")),
                (Some("mismatch"), Some("ignored")) => skipped += 1,
                _ => {
                    return Err(format!("可执行清单里有无法归类的用例：{binary} {name}"));
                }
            }
        }
    }
    executable.sort_unstable();
    let read = (executable.len() + skipped) as u64;
    if read != reported {
        return Err(format!(
            "cargo nextest list 报告 {reported} 项用例，清单里读出 {read} 项"
        ));
    }
    if executable.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("可执行清单里有重复的用例".to_owned());
    }
    Ok((executable, skipped))
}

/// 日志头里的两行 runner 信息。`Image:` 行按 `/etc/os-release` 的 `ID` 与 `VERSION_ID`
/// 拼，`Version:` 行是镜像版本 `ImageVersion`；任一项缺失或不唯一都不猜。
fn runner_lines(os_release: &str, image_version: Option<&str>) -> Result<[String; 2], String> {
    let field = |name: &str| -> Result<String, String> {
        let mut values = os_release
            .lines()
            .filter_map(|line| line.strip_prefix(name))
            .map(|value| value.trim().trim_matches('"').to_owned())
            .filter(|value| !value.is_empty());
        let value = values
            .next()
            .ok_or_else(|| format!("{OS_RELEASE} 里没有 {name}"))?;
        if values.next().is_some() || value.chars().any(char::is_whitespace) {
            return Err(format!("{OS_RELEASE} 里的 {name} 无法唯一确认"));
        }
        Ok(value)
    };
    let id = field("ID=")?;
    let version = field("VERSION_ID=")?;
    let image = image_version.ok_or("缺少环境变量 ImageVersion")?;
    if image.is_empty()
        || image
            .chars()
            .any(|character| character.is_whitespace() || character == '"')
    {
        return Err("环境变量 ImageVersion 无法唯一确认".to_owned());
    }
    Ok([
        format!("Image: {id}-{version}"),
        format!("Version: {image}"),
    ])
}

/// 本步骤启动时的环境里以 `RUST`、`CARGO_`、`NEXTEST_` 开头的变量，原样保留。比哪些由
/// [`judge_declared`] 决定：只比回执里有的，所以这里不剔任何变量；多出来的在报告里写着
/// 名字。
fn prefixed_environment(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> BTreeMap<String, String> {
    vars.filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| {
            reuse::ENV_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect()
}

fn dotted_version(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('.')
        && !token.ends_with('.')
        && token.split('.').count() >= 2
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
}

/// `rustc --version`、`cargo --version` 的第一行：工具名加版本号，整行保留，与日志里
/// 工具链步骤打印的一样。
fn tool_version(output: &str, tool: &str) -> Result<String, String> {
    let line = output.lines().next().unwrap_or_default().trim();
    let mut tokens = line.split_whitespace();
    let recognised = tokens.next() == Some(tool)
        && tokens.next().is_some_and(dotted_version)
        && line.starts_with(&format!("{tool} "));
    recognised
        .then(|| line.to_owned())
        .ok_or_else(|| format!("无法从 {tool} 的输出读出版本"))
}

/// `cargo nextest --version` 里第一个三段式版本号。
fn nextest_version(output: &str) -> Result<String, String> {
    output
        .split_whitespace()
        .find(|token| dotted_version(token))
        .map(str::to_owned)
        .ok_or_else(|| "无法从 cargo nextest 的输出读出版本".to_owned())
}

/// 检出的 workflow 里默认测试步骤的 `run`。只认恰有一个这样的步骤、恰有一行字面量
/// `run:`；块标量或带表达式的写法读不出 runner 展开后的文本，一律报错。
fn default_test_command(workflow: &str) -> Result<String, String> {
    const NAME: &str = "name: Run workspace tests";
    let lines: Vec<&str> = workflow.lines().map(str::trim_start).collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&index| {
            let line = lines[index].trim_end();
            line.strip_prefix("- ").unwrap_or(line) == NAME
        })
        .collect();
    let [start] = starts.as_slice() else {
        return Err(if starts.is_empty() {
            "workflow 里找不到默认测试步骤"
        } else {
            "workflow 里默认测试步骤不止一个"
        }
        .to_owned());
    };
    let runs: Vec<&str> = lines[start + 1..]
        .iter()
        .take_while(|line| !line.starts_with("- "))
        .filter_map(|line| line.strip_prefix("run:"))
        .collect();
    let [run] = runs.as_slice() else {
        return Err(if runs.is_empty() {
            "默认测试步骤没有 run"
        } else {
            "默认测试步骤的 run 不止一行"
        }
        .to_owned());
    };
    let command = run.trim();
    if command.is_empty() || command.starts_with('|') || command.starts_with('>') {
        Err("默认测试步骤的 run 是空的或是块标量，读不出文本".to_owned())
    } else if command.contains("${{") {
        Err("默认测试步骤的 run 带表达式，读不出展开后的文本".to_owned())
    } else {
        Ok(command.to_owned())
    }
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [run_id, attempt, environment_file] = args else {
        return Err(
            "prejudge-workspace-test-reuse 需要 workflow run ID、attempt 与步骤环境文件的路径"
                .to_owned(),
        );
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
    let outcome = prejudge(
        &github,
        &Local {
            environment_file: PathBuf::from(environment_file),
        },
        run_id,
        attempt,
        &mut details,
    );
    let decision = reuse::framed(&outcome.decision);
    // 结论行进 job 日志，事后影子与收数脚本按行读。
    println!("{}", reuse::conclusion_line("prejudge", &outcome));
    if std::env::var_os("GITHUB_STEP_SUMMARY").is_some() {
        println!("{decision}");
    }
    let report = format!(
        "### workspace 默认测试复用前置判定（影子）\n\n{decision}\n\n{}",
        details.join("\n")
    );
    append_step_summary(&report)
}

#[cfg(test)]
mod tests {
    use super::super::workspace_test_reuse::tests::{
        CANDIDATES, Canned, GROUP_JOBS, GROUP_LOG, LOG, MAIN_JOBS, REPOSITORY, Responses, SHA,
        responses, split_main_jobs,
    };
    use super::super::workspace_test_reuse::{Outcome, State};
    use super::*;

    /// 本轮事实的登记回答。不改就是与合并组回执一致的样子。
    struct Fixed {
        outputs: BTreeMap<String, String>,
        files: BTreeMap<String, String>,
        variables: BTreeMap<String, String>,
        /// 本步骤启动时的环境里带 `RUST`、`CARGO_`、`NEXTEST_` 前缀的那些。
        process: BTreeMap<String, String>,
        /// 步骤环境文件读不到，或不是 `env -0` 的形状。
        broken_environment: bool,
    }

    fn key(program: &str, args: &[&str]) -> String {
        let mut words = vec![program];
        words.extend(args.iter().copied());
        words.join(" ")
    }

    fn list_key() -> String {
        let list = list_args();
        key(
            "cargo",
            &list.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }

    impl Probes for Fixed {
        fn output(&self, program: &str, args: &[&str]) -> Result<String, String> {
            self.outputs
                .get(&key(program, args))
                .cloned()
                .ok_or_else(|| format!("{program} 没有登记的回答"))
        }

        fn read(&self, path: &str) -> Result<String, String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| format!("没有登记 {path}"))
        }

        fn variable(&self, name: &str) -> Option<String> {
            self.variables.get(name).cloned()
        }

        fn environment(&self) -> Result<Vec<(OsString, OsString)>, String> {
            if self.broken_environment {
                return Err("无法读取 step-env：系统找不到指定的文件。 (os error 2)".to_owned());
            }
            Ok(self
                .process
                .iter()
                .map(|(name, value)| (name.clone().into(), value.clone().into()))
                .collect())
        }
    }

    const RUSTC: &str = "rustc 1.99.1 (58cf8f9c3 2026-10-13)";
    const CARGO: &str = "cargo 1.99.1 (5f94df478 2026-08-27)";
    const NEXTEST_OUTPUT: &str =
        "cargo-nextest 0.9.145 (00af4550e 2026-09-16)\nrelease: 0.9.145\ncommit-hash: 00af4550\n";
    const OS_RELEASE_TEXT: &str = "\
NAME=\"Ubuntu\"
ID=ubuntu
PRETTY_NAME=\"Ubuntu 26.04.1 LTS\"
VERSION_ID=\"26.04\"
";
    const WORKFLOW: &str = "\
jobs:
  rust-defaults:
    name: Rust default checks
    steps:
      - name: Check formatting
        shell: bash
        run: cargo fmt --all -- --check

      - name: Run workspace tests
        id: workspace_tests
        if: env.WORKSPACE_PACKAGES != '' && env.WORKSPACE_PACKAGES != '[]'
        shell: bash
        run: cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\"

      - name: Run workspace doctests
        run: cargo test --workspace --doc --locked
";

    /// `cargo nextest list` 的输出，形状与 0.9.145 的一致。
    fn list_json(passed: &[&str], ignored: usize) -> String {
        let mut cases = serde_json::Map::new();
        for name in passed {
            cases.insert(
                (*name).to_owned(),
                serde_json::json!({"filter-match": {"status": "matches"}}),
            );
        }
        for index in 0..ignored {
            cases.insert(
                format!("ignored::case_{index}"),
                serde_json::json!({"filter-match": {"status": "mismatch", "reason": "ignored"}}),
            );
        }
        serde_json::json!({
            "rust-build-meta": {"target-directory": "/home/runner/work/laneflow/laneflow/target"},
            "test-count": passed.len() + ignored,
            "rust-suites": {"laneflow-example": {"status": "listed", "testcases": cases}},
        })
        .to_string()
    }

    fn this_round() -> Fixed {
        let mut outputs = BTreeMap::from([
            (key("rustc", &["--version"]), format!("{RUSTC}\n")),
            (key("cargo", &["--version"]), format!("{CARGO}\n")),
            (
                key("cargo", &["nextest", "--version"]),
                NEXTEST_OUTPUT.to_owned(),
            ),
            (key("git", &["rev-parse", "HEAD"]), format!("{SHA}\n")),
        ]);
        outputs.insert(list_key(), list_json(&["test::first", "test::second"], 91));
        Fixed {
            outputs,
            files: BTreeMap::from([
                (OS_RELEASE.to_owned(), OS_RELEASE_TEXT.to_owned()),
                (reuse::WORKFLOW_PATH.to_owned(), WORKFLOW.to_owned()),
            ]),
            variables: BTreeMap::from([
                ("GITHUB_RUN_ID".to_owned(), "900".to_owned()),
                ("GITHUB_RUN_ATTEMPT".to_owned(), "1".to_owned()),
                ("GITHUB_EVENT_NAME".to_owned(), "push".to_owned()),
                ("GITHUB_REF".to_owned(), "refs/heads/main".to_owned()),
                ("GITHUB_SHA".to_owned(), SHA.to_owned()),
                ("ImageVersion".to_owned(), "20261116.88.1".to_owned()),
            ]),
            process: BTreeMap::from([
                // 回执的步骤头里有的三个：两个是 job 声明的，一个是缓存步骤导出的。
                ("RUSTC_WRAPPER".to_owned(), "sccache".to_owned()),
                (
                    "RUSTFLAGS".to_owned(),
                    "-C link-arg=-fuse-ld=lld".to_owned(),
                ),
                ("CARGO_INCREMENTAL".to_owned(), "0".to_owned()),
                // 本步骤的环境里有、回执的步骤头里没有的：比如 runner 机器自带的。
                ("CARGO_HOME".to_owned(), "/home/runner/.cargo".to_owned()),
            ]),
            broken_environment: false,
        }
    }

    fn prejudged(local: &Fixed, responses: &Responses) -> (Outcome, Vec<String>) {
        let github = Github {
            repository: REPOSITORY,
            transport: &Canned { responses },
        };
        let mut details = Vec::new();
        let outcome = prejudge(&github, local, 900, 1, &mut details);
        (outcome, details)
    }

    #[test]
    fn prejudge_reuses_when_this_round_matches_the_merge_group_receipt() {
        let (outcome, details) = prejudged(&this_round(), &responses());
        assert_eq!(outcome.state, State::Reusable);
        assert_eq!(
            outcome.decision,
            Ok("可复用。提交、本轮的有效配置和可执行测试清单与合并组的成功回执一致。")
        );
        let report = details.join("\n");
        assert!(report.contains("actions/runs/100/job/500"), "{report}");
        assert!(!report.contains("actions/runs/900/job/501"), "{report}");
        assert!(
            report.contains(&format!(
                "预期证据取自本轮：可执行 2 项用例、跳过 91 项（`cargo nextest list`）；\
                 runner「Image: ubuntu-26.04」「Version: 20261116.88.1」；{RUSTC}；{CARGO}；\
                 nextest 0.9.145；环境变量取自本步骤启动时、调用 cargo 之前存下的文件。"
            )),
            "{report}"
        );
        // 回执的步骤头里只有三个；本步骤的环境里另有一个，不比，但写着名字。
        assert!(
            report.contains(
                "- 环境变量只比回执里有的：CARGO_INCREMENTAL、RUSTC_WRAPPER、RUSTFLAGS。\
                 本步骤启动时的环境里另有 1 个回执里没有的，不比（runner 机器自带的）：CARGO_HOME。"
            ),
            "{report}"
        );
        assert!(
            report.contains("通过的 2 项用例逐项一致，两边均跳过 91 项。"),
            "{report}"
        );
        assert_eq!(
            reuse::conclusion_line("prejudge", &outcome),
            "workspace-test-reuse prejudge=reusable source_run=100 source_attempt=1 executable=2 skipped=91"
        );
        assert_eq!(
            outcome.facts,
            Facts {
                source: Some((100, 1)),
                executable: Some(2),
                skipped: Some(91),
                prejudge: None,
            }
        );
    }

    #[test]
    fn prejudge_reports_not_applicable_when_the_default_tests_are_split_into_groups() {
        // 在取证据之前结束：除了确认自己所在的运行，什么命令都不跑、什么文件都不读。
        let mut local = this_round();
        local.outputs.clear();
        local
            .outputs
            .insert(key("git", &["rev-parse", "HEAD"]), format!("{SHA}\n"));
        local.files.clear();
        let mut split = responses();
        split.insert(MAIN_JOBS.to_owned(), split_main_jobs(false));
        // 也不找合并组、不读它的 job 与日志。
        for unread in [CANDIDATES, GROUP_JOBS, GROUP_LOG] {
            split.remove(unread);
        }
        let (outcome, details) = prejudged(&local, &split);
        assert_eq!(outcome.decision, Ok(reuse::SPLIT_NOTICE));
        assert_eq!(outcome.state, State::NotApplicable(reuse::SPLIT_NOTICE));
        assert_eq!(outcome.facts, Facts::default());
        assert_eq!(
            details,
            [
                format!("- 提交 `{SHA}`。"),
                "- 默认测试由分组 job 承担：Rust default tests (runtime)、Rust default tests (converter)、\
                 Rust default tests (compiler)、Rust default tests (rest)。"
                    .to_owned(),
            ]
        );
        assert_eq!(
            reuse::conclusion_line("prejudge", &outcome),
            format!(
                "workspace-test-reuse prejudge=not_applicable reason=\"{}\"",
                reuse::SPLIT_NOTICE
            )
        );
    }

    #[test]
    fn extra_variables_in_this_round_are_not_compared() {
        let mut local = this_round();
        for (name, value) in [
            ("NEXTEST_TEST_THREADS", "1"),
            ("CARGO_BUILD_JOBS", "2"),
            ("RUSTDOCFLAGS", "-D warnings"),
        ] {
            local.process.insert(name.to_owned(), value.to_owned());
        }
        let (outcome, details) = prejudged(&local, &responses());
        assert_eq!(outcome.state, State::Reusable);
        let report = details.join("\n");
        assert!(!report.contains("回执里的构建与测试环境变量"), "{report}");
        assert!(
            report.contains(
                "本步骤启动时的环境里另有 4 个回执里没有的，不比（runner 机器自带的）：\
                 CARGO_BUILD_JOBS、CARGO_HOME、NEXTEST_TEST_THREADS、RUSTDOCFLAGS。"
            ),
            "{report}"
        );
        // 回执的步骤头里一个都没有时另起一句，不写「只比：。」。
        let mut responses = responses();
        responses.insert(GROUP_LOG.to_owned(), header_log(&[]));
        let (_, details) = prejudged(&local, &responses);
        assert!(
            details
                .join("\n")
                .contains("- 回执的步骤头里没有构建与测试相关的环境变量，环境变量没有比的。"),
            "{}",
            details.join("\n")
        );
    }

    #[test]
    fn the_step_environment_is_read_from_what_env_wrote_before_cargo() {
        // `env -0` 的形状：名字=值，NUL 分隔，最后一条后面也有 NUL。
        let read = |bytes: &[u8]| {
            step_environment(bytes).map(|vars| {
                vars.into_iter()
                    .map(|(name, value)| {
                        (
                            name.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            read(b"PATH=/usr/bin\0RUSTFLAGS=-C debuginfo=2\0").unwrap(),
            [
                ("PATH".to_owned(), "/usr/bin".to_owned()),
                ("RUSTFLAGS".to_owned(), "-C debuginfo=2".to_owned()),
            ]
        );
        // 值里的等号、换行、NUL 以外的字符原样保留；空值也是一条。
        assert_eq!(
            read(b"A=a=b\n c\0EMPTY=\0").unwrap(),
            [
                ("A".to_owned(), "a=b\n c".to_owned()),
                ("EMPTY".to_owned(), String::new()),
            ]
        );
        // 不是 UTF-8 的字节换成替换字符，不因它出错。
        assert_eq!(
            read(b"RUSTFLAGS=a\xFFb\0").unwrap(),
            [("RUSTFLAGS".to_owned(), "a\u{fffd}b".to_owned())]
        );
        // 认不出的整份不认，原因写得出来。
        for (bytes, reason) in [
            (&b""[..], "最后一条后面没有 NUL"),
            (b"PATH=/usr/bin", "最后一条后面没有 NUL"),
            (b"PATH=/usr/bin\0RUSTFLAGS\0", "有一条记录没有等号"),
            (b"PATH=/usr/bin\0\0", "有一条记录没有等号"),
            (b"=x\0", "有一条记录没有名字"),
        ] {
            assert_eq!(step_environment(bytes).unwrap_err(), reason, "{bytes:?}");
        }
    }

    #[test]
    fn the_local_probes_read_the_environment_file_not_the_process_environment() {
        let path =
            std::env::temp_dir().join(format!("laneflow-xtask-step-env-{}", std::process::id()));
        std::fs::write(&path, b"PATH=/usr/bin\0RUSTFLAGS=-C debuginfo=0\0")
            .expect("写步骤环境文件");
        let local = Local {
            environment_file: path.clone(),
        };
        let names = |local: &Local| {
            local
                .environment()
                .expect("读步骤环境文件")
                .into_iter()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        // 只有文件里的两条；测试进程自己的环境里远不止这些。
        assert_eq!(names(&local), ["PATH", "RUSTFLAGS"]);
        std::fs::write(&path, b"PATH=/usr/bin\0RUSTFLAGS\0").expect("改写步骤环境文件");
        let error = local.environment().unwrap_err();
        assert!(
            error.ends_with("不是步骤环境的记录：有一条记录没有等号"),
            "{error}"
        );
        std::fs::remove_file(&path).expect("删步骤环境文件");
        assert!(
            local.environment().unwrap_err().starts_with("无法读取 "),
            "{:?}",
            local.environment()
        );
    }

    /// 真实的 `env -0` 写出来的东西读得回。只在有它的系统上跑。
    #[cfg(unix)]
    #[test]
    fn the_real_env_command_output_reads_back() {
        let output = std::process::Command::new("env")
            .arg("-0")
            .env("RUSTFLAGS", "-C debuginfo=0")
            .env("CARGO_INCREMENTAL", "0")
            .output()
            .expect("无法运行 env");
        assert!(output.status.success());
        let kept = prefixed_environment(
            step_environment(&output.stdout)
                .expect("读回 env -0 的输出")
                .into_iter(),
        );
        assert_eq!(kept["RUSTFLAGS"], "-C debuginfo=0");
        assert_eq!(kept["CARGO_INCREMENTAL"], "0");
    }

    /// 照 workflow 的顺序起一遍真实的启动链：先把步骤的环境存成 `env -0` 形状的文件
    /// （调用 cargo 之前），再经 `cargo run`（本机有 rustup 时还有它的代理）启动一个只
    /// 打印自己进程环境的小程序。
    struct Launch(std::path::PathBuf);

    impl Launch {
        fn new() -> Self {
            const CRATE: &str = "laneflow-xtask-launch-probe";
            const PRINT: &str = r#"fn main() {
    for (name, value) in std::env::vars_os() {
        println!("{}\u{1f}{}\u{1e}", name.to_string_lossy(), value.to_string_lossy());
    }
}
"#;
            let root = std::env::temp_dir().join(format!(
                "laneflow-xtask-launch-probe-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(root.join("src")).expect("建临时 crate");
            std::fs::write(
                root.join("Cargo.toml"),
                format!("[package]\nname = \"{CRATE}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n"),
            )
            .expect("写临时 crate 的清单");
            std::fs::write(root.join("src").join("main.rs"), PRINT).expect("写临时 crate 的源码");
            Self(root)
        }

        /// 步骤的环境：父进程环境里构建与测试相关的变量先清掉（`RUSTUP_*` 与
        /// `CARGO_HOME` 留着，工具链要靠它们找到），再加上 workflow 声明给这一步的
        /// `declared`，相当于步骤头里的那些。
        fn step_environment(&self, declared: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
            let kept = |name: &str| {
                // Windows 的进程环境里有 `=C:=C:\…` 这类名字以等号开头的内部变量，Linux
                // 上的 `env -0` 不会打印这种名字，这里照它跳过。
                if name.starts_with('=') {
                    return false;
                }
                let prefixed = reuse::ENV_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix));
                !prefixed || name.starts_with("RUSTUP_") || name == "CARGO_HOME"
            };
            let mut vars: Vec<_> = std::env::vars_os()
                .filter(|(name, _)| kept(&name.to_string_lossy()))
                .collect();
            vars.extend(
                declared
                    .iter()
                    .map(|(name, value)| ((*name).to_owned().into(), (*value).to_owned().into())),
            );
            vars
        }

        /// 调用 cargo 之前存下的那份，`env -0` 的形状。
        fn saved(&self, declared: &[(&str, &str)]) -> Vec<u8> {
            let mut bytes = Vec::new();
            for (name, value) in self.step_environment(declared) {
                bytes.extend(name.to_string_lossy().as_bytes());
                bytes.push(b'=');
                bytes.extend(value.to_string_lossy().as_bytes());
                bytes.push(0);
            }
            bytes
        }

        /// 同一个环境经真实的 `cargo run` 启动后，小程序眼里的环境。
        fn launched(&self, declared: &[(&str, &str)]) -> BTreeMap<String, String> {
            let mut command = std::process::Command::new("cargo");
            command
                .args(["run", "--quiet", "--offline"])
                .current_dir(&self.0)
                .env_clear()
                .envs(self.step_environment(declared));
            let output = command.output().expect("无法运行 cargo");
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(
                output.status.success(),
                "cargo run 没有成功：{}\n{stdout}",
                String::from_utf8_lossy(&output.stderr)
            );
            // 每条记录是「名字、单元分隔符、值、记录分隔符、换行」。
            prefixed_environment(
                stdout
                    .split('\u{1e}')
                    .filter_map(|record| record.trim_start_matches('\n').split_once('\u{1f}'))
                    .map(|(name, value)| {
                        (
                            name.to_owned().into(),
                            value.trim_end_matches('\n').to_owned().into(),
                        )
                    }),
            )
        }
    }

    impl Drop for Launch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 回执读的步骤头：`declared` 是 workflow 声明给默认测试这一步的变量。
    fn header_log(declared: &[(&str, &str)]) -> String {
        let old = [
            "  RUSTC_WRAPPER: sccache\n",
            "  RUSTFLAGS: -C link-arg=-fuse-ld=lld\n",
            "  CARGO_INCREMENTAL: 0\n",
        ];
        let mut log = LOG.to_owned();
        for line in old {
            log = log.replace(line, "");
        }
        let mut header = String::new();
        for (name, value) in declared {
            header.push_str("  ");
            header.push_str(name);
            header.push_str(": ");
            header.push_str(value);
            header.push('\n');
        }
        log.replace(
            "  WORKSPACE_PACKAGES: *\n",
            &format!("  WORKSPACE_PACKAGES: *\n{header}"),
        )
    }

    /// 环境是在调用 cargo 之前存的，存的与回执的步骤头是同一个位置：同一份声明不因
    /// 启动链写进来或改写的变量回退，声明的变量换了值、少了一个才回退。真实的启动链在
    /// 这里走一遍，为的是看清启动之后的环境确实与存下的不同。
    #[test]
    fn the_environment_saved_before_cargo_survives_the_launch_chain() {
        let mut declared = vec![("RUSTFLAGS", "-C debuginfo=0"), ("CARGO_INCREMENTAL", "0")];
        // 测试进程自己带着 rustup 的代理给的 `RUSTUP_TOOLCHAIN` 时也声明上：步骤头里
        // 就有它（工具链步骤导出的），存下的值须与步骤头相同，不是代理改写过的。
        let toolchain = std::env::var("RUSTUP_TOOLCHAIN").ok();
        if let Some(toolchain) = &toolchain {
            declared.push(("RUSTUP_TOOLCHAIN", toolchain.as_str()));
        }
        let mut responses = responses();
        responses.insert(GROUP_LOG.to_owned(), header_log(&declared));
        let launch = Launch::new();
        let read_back = |declared: &[(&str, &str)]| {
            prefixed_environment(
                step_environment(&launch.saved(declared))
                    .expect("读回存下的环境")
                    .into_iter(),
            )
        };
        let saved = read_back(&declared);

        // 存下的就是声明的那些，与回执的步骤头逐项相同。
        for (name, value) in &declared {
            assert_eq!(saved.get(*name).map(String::as_str), Some(*value), "{name}");
        }
        let (outcome, details) = prejudged(
            &Fixed {
                process: saved.clone(),
                ..this_round()
            },
            &responses,
        );
        assert_eq!(outcome.state, State::Reusable);
        let report = details.join("\n");
        let compared = report
            .lines()
            .find(|line| line.starts_with("- 环境变量只比回执里有的："))
            .unwrap_or_default();
        assert!(
            compared.starts_with("- 环境变量只比回执里有的：CARGO_INCREMENTAL、RUSTFLAGS"),
            "{report}"
        );

        // 同一个环境经真实的启动链启动后，小程序眼里的环境比存下的多：cargo 写给被运行
        // 的 crate 的那几组。读那份就不是同一个位置了。
        let launched = launch.launched(&declared);
        for injected in ["CARGO_MANIFEST_DIR", "CARGO_PKG_NAME"] {
            assert!(
                launched.contains_key(injected) && !saved.contains_key(injected),
                "存下的 {saved:?}\n启动后 {launched:?}"
            );
        }

        // 主动改构建环境：声明的变量换值，与上一次的回执比。
        let changed: Vec<_> = declared
            .iter()
            .copied()
            .map(|(name, value)| {
                if name == "RUSTFLAGS" {
                    (name, "-C debuginfo=1")
                } else {
                    (name, value)
                }
            })
            .collect();
        let (outcome, details) = prejudged(
            &Fixed {
                process: read_back(&changed),
                ..this_round()
            },
            &responses,
        );
        assert_eq!(outcome.state, State::Fallback(vec![Reason::Environment]));
        assert!(
            details
                .join("\n")
                .contains("回执里的构建与测试环境变量：RUSTFLAGS 在本轮的值不同，或本轮没有。")
        );

        // 少一个声明的变量。
        let missing: Vec<_> = declared
            .iter()
            .copied()
            .filter(|(name, _)| *name != "CARGO_INCREMENTAL")
            .collect();
        let (outcome, details) = prejudged(
            &Fixed {
                process: read_back(&missing),
                ..this_round()
            },
            &responses,
        );
        assert_eq!(outcome.state, State::Fallback(vec![Reason::Environment]));
        assert!(details.join("\n").contains(
            "回执里的构建与测试环境变量：CARGO_INCREMENTAL 在本轮的值不同，或本轮没有。"
        ));
    }

    #[test]
    fn prejudge_requires_the_judgement_to_sit_in_the_given_run() {
        type Change = Box<dyn Fn(&mut Fixed)>;
        let cases: Vec<(&str, Change, &str)> = vec![
            (
                "没有运行 ID",
                Box::new(|l| drop(l.variables.remove("GITHUB_RUN_ID"))),
                "缺少环境变量 GITHUB_RUN_ID",
            ),
            (
                "运行 ID 不同",
                Box::new(|l| {
                    l.variables
                        .insert("GITHUB_RUN_ID".to_owned(), "901".to_owned());
                }),
                "环境变量 GITHUB_RUN_ID 是 \"901\"，与命令行给出的运行对不上",
            ),
            (
                "是第 2 次尝试",
                Box::new(|l| {
                    l.variables
                        .insert("GITHUB_RUN_ATTEMPT".to_owned(), "2".to_owned());
                }),
                "环境变量 GITHUB_RUN_ATTEMPT 是 \"2\"，与命令行给出的运行对不上",
            ),
            (
                "是定时全量",
                Box::new(|l| {
                    l.variables
                        .insert("GITHUB_EVENT_NAME".to_owned(), "schedule".to_owned());
                }),
                "环境变量 GITHUB_EVENT_NAME 是 \"schedule\"，与命令行给出的运行对不上",
            ),
            (
                "不在 main",
                Box::new(|l| {
                    l.variables
                        .insert("GITHUB_REF".to_owned(), "refs/heads/ci/x".to_owned());
                }),
                "环境变量 GITHUB_REF 是 \"refs/heads/ci/x\"，与命令行给出的运行对不上",
            ),
            (
                "运行的提交不同",
                Box::new(|l| {
                    l.variables.insert(
                        "GITHUB_SHA".to_owned(),
                        "6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97".to_owned(),
                    );
                }),
                "环境变量 GITHUB_SHA 是 \"6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97\"，与命令行给出的运行对不上",
            ),
            (
                "检出的提交不同",
                Box::new(|l| {
                    l.outputs.insert(
                        key("git", &["rev-parse", "HEAD"]),
                        "6ed1fe7d54f6646b6a9f984effad57ad1e5d7f97\n".to_owned(),
                    );
                }),
                "检出的提交与 Actions 运行的提交对不上",
            ),
        ];
        for (label, change, expected) in cases {
            let mut local = this_round();
            change(&mut local);
            let (outcome, details) = prejudged(&local, &responses());
            assert_eq!(
                outcome.state,
                State::Unavailable(expected.to_owned()),
                "{label}"
            );
            assert_eq!(outcome.decision, Err(expected.to_owned()), "{label}");
            assert_eq!(outcome.facts, Facts::default(), "{label}");
            // 停在确认之前：没有提交行，也没有来源链接。
            assert!(details.is_empty(), "{label}\n{}", details.join("\n"));
            let line = reuse::conclusion_line("prejudge", &outcome);
            assert!(
                line.starts_with("workspace-test-reuse prejudge=unavailable reason=\""),
                "{label}：{line}"
            );
            assert!(!line.contains("source_run="), "{label}：{line}");
        }
    }

    #[test]
    fn prejudge_names_each_fact_that_differs_from_the_receipt() {
        type Change = Box<dyn Fn(&mut Fixed)>;
        let cases: Vec<(&str, Change, Vec<Reason>, &str)> = vec![
            (
                "runner 镜像版本",
                Box::new(|l| {
                    l.variables
                        .insert("ImageVersion".to_owned(), "20261116.202.1".to_owned());
                }),
                vec![Reason::RunnerImage],
                "runner：合并组「Image: ubuntu-26.04」「Version: 20261116.88.1」，本轮「Image: ubuntu-26.04」「Version: 20261116.202.1」。",
            ),
            (
                "runner 系统版本",
                Box::new(|l| {
                    l.files.insert(
                        OS_RELEASE.to_owned(),
                        OS_RELEASE_TEXT
                            .replace("VERSION_ID=\"26.04\"", "VERSION_ID=\"25.10\"")
                            .to_owned(),
                    );
                }),
                vec![Reason::RunnerImage],
                "本轮「Image: ubuntu-25.10」「Version: 20261116.88.1」。",
            ),
            (
                "rustc",
                Box::new(|l| {
                    l.outputs.insert(
                        key("rustc", &["--version"]),
                        "rustc 1.99.0 (a)\n".to_owned(),
                    );
                }),
                vec![Reason::Rustc],
                "rustc：合并组「rustc 1.99.1 (58cf8f9c3 2026-10-13)」，本轮「rustc 1.99.0 (a)」。",
            ),
            (
                "Cargo",
                Box::new(|l| {
                    l.outputs.insert(
                        key("cargo", &["--version"]),
                        "cargo 1.99.0 (b)\n".to_owned(),
                    );
                }),
                vec![Reason::Cargo],
                "Cargo：合并组「cargo 1.99.1 (5f94df478 2026-08-27)」，本轮「cargo 1.99.0 (b)」。",
            ),
            (
                "nextest",
                Box::new(|l| {
                    l.outputs.insert(
                        key("cargo", &["nextest", "--version"]),
                        NEXTEST_OUTPUT.replace("0.9.145", "0.9.146").to_owned(),
                    );
                }),
                vec![Reason::Nextest],
                "nextest：合并组「0.9.145」，本轮「0.9.146」。",
            ),
            (
                "默认测试命令",
                Box::new(|l| {
                    l.files.insert(
                        reuse::WORKFLOW_PATH.to_owned(),
                        WORKFLOW
                            .replace(
                                "run-workspace-tests \"$WORKSPACE_PACKAGES\"",
                                "run-workspace-tests \"$WORKSPACE_PACKAGES\" --verbose",
                            )
                            .to_owned(),
                    );
                }),
                vec![Reason::Command],
                "本轮「##[group]Run cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\" --verbose」。",
            ),
            (
                "环境变量的值不同",
                Box::new(|l| {
                    l.process.insert(
                        "RUSTFLAGS".to_owned(),
                        "-C link-arg=-fuse-ld=gold".to_owned(),
                    );
                }),
                vec![Reason::Environment],
                "回执里的构建与测试环境变量：RUSTFLAGS 在本轮的值不同，或本轮没有。",
            ),
            (
                "本轮少一个环境变量",
                Box::new(|l| drop(l.process.remove("CARGO_INCREMENTAL"))),
                vec![Reason::Environment],
                "回执里的构建与测试环境变量：CARGO_INCREMENTAL 在本轮的值不同，或本轮没有。",
            ),
            (
                "可执行清单少一项",
                Box::new(|l| {
                    l.outputs
                        .insert(list_key(), list_json(&["test::first"], 91));
                }),
                vec![Reason::PassedCases],
                "用例清单：合并组通过 2 项，本轮可执行 1 项；只在合并组里有的前几项：laneflow-example test::second；只在本轮里有的前几项：。",
            ),
            (
                "可执行清单多一项",
                Box::new(|l| {
                    l.outputs.insert(
                        list_key(),
                        list_json(&["test::first", "test::second", "test::third"], 91),
                    );
                }),
                vec![Reason::PassedCases],
                "合并组通过 2 项，本轮可执行 3 项",
            ),
            (
                "跳过的数量不同",
                Box::new(|l| {
                    l.outputs
                        .insert(list_key(), list_json(&["test::first", "test::second"], 90));
                }),
                vec![Reason::SkippedCount],
                "跳过的用例：合并组 91 项，本轮 90 项。",
            ),
        ];
        for (label, change, reasons, detail) in cases {
            let mut local = this_round();
            change(&mut local);
            let (outcome, details) = prejudged(&local, &responses());
            assert_eq!(outcome.state, State::Fallback(reasons.clone()), "{label}");
            let names = reasons
                .iter()
                .map(|reason| reason.describe())
                .collect::<Vec<_>>()
                .join("、");
            assert_eq!(
                outcome.decision,
                Err(format!("{names}与本次预期不一致或无法确认。")),
                "{label}"
            );
            let report = details.join("\n");
            assert!(report.contains(detail), "{label}\n{report}");
            // 来源与数量照记，结论行列出原因。
            assert!(
                report.contains("actions/runs/100/job/500"),
                "{label}\n{report}"
            );
            // `|` 是不用加引号的字符，原因清单直接写；后面照记来源与数量。
            let listed = reasons
                .iter()
                .map(|reason| reason.name())
                .collect::<Vec<_>>()
                .join("|");
            let line = reuse::conclusion_line("prejudge", &outcome);
            assert_eq!(
                line,
                format!(
                    "workspace-test-reuse prejudge=fallback reasons={listed} source_run=100 \
                     source_attempt=1 executable={executable} skipped={skipped}",
                    executable = outcome.facts.executable.unwrap(),
                    skipped = outcome.facts.skipped.unwrap(),
                ),
                "{label}"
            );
            // 读得回，读回的原因清单与判定给出的一致。
            let fields = super::super::workspace_test_receipt::read_line(&line).expect("读回");
            assert_eq!(fields["reasons"], listed, "{label}");
        }
    }

    #[test]
    fn prejudge_is_unavailable_when_a_local_fact_cannot_be_read() {
        type Change = Box<dyn Fn(&mut Fixed)>;
        let cases: Vec<(&str, Change, &str)> = vec![
            (
                "清单读不到",
                Box::new(|l| drop(l.outputs.remove(&list_key()))),
                "cargo 没有登记的回答",
            ),
            (
                "清单不是 JSON",
                Box::new(|l| {
                    l.outputs
                        .insert(list_key(), "error: no such subcommand".to_owned());
                }),
                "cargo nextest list 的输出不是可识别的清单",
            ),
            (
                "清单里有别的过滤结果",
                Box::new(|l| {
                    l.outputs.insert(
                        list_key(),
                        r#"{"test-count":1,"rust-suites":{"laneflow-example":{"status":"listed","testcases":{"test::first":{"filter-match":{"status":"mismatch","reason":"default-filter"}}}}}}"#.to_owned(),
                    );
                }),
                "可执行清单里有无法归类的用例：laneflow-example test::first",
            ),
            (
                "清单里的用例没有过滤结果",
                Box::new(|l| {
                    l.outputs.insert(
                        list_key(),
                        r#"{"test-count":1,"rust-suites":{"laneflow-example":{"status":"listed","testcases":{"test::first":{}}}}}"#
                            .to_owned(),
                    );
                }),
                "可执行清单里有无法归类的用例：laneflow-example test::first",
            ),
            (
                "清单里没有用例表",
                Box::new(|l| {
                    l.outputs.insert(list_key(), "{}".to_owned());
                }),
                "cargo nextest list 的输出不是可识别的清单",
            ),
            (
                "清单是数组",
                Box::new(|l| {
                    l.outputs.insert(list_key(), "[]".to_owned());
                }),
                "cargo nextest list 的输出不是可识别的清单",
            ),
            (
                "清单报的用例数对不上",
                Box::new(|l| {
                    l.outputs.insert(
                        list_key(),
                        list_json(&["test::first"], 91)
                            .replace("\"test-count\":92", "\"test-count\":93"),
                    );
                }),
                "cargo nextest list 报告 93 项用例，清单里读出 92 项",
            ),
            (
                "系统信息里没有 ID",
                Box::new(|l| {
                    l.files.insert(
                        OS_RELEASE.to_owned(),
                        OS_RELEASE_TEXT.replace("ID=ubuntu\n", "").to_owned(),
                    );
                }),
                "/etc/os-release 里没有 ID=",
            ),
            (
                "系统信息里 VERSION_ID 不唯一",
                Box::new(|l| {
                    l.files.insert(
                        OS_RELEASE.to_owned(),
                        format!("{OS_RELEASE_TEXT}VERSION_ID=\"26.04.1\"\n"),
                    );
                }),
                "/etc/os-release 里的 VERSION_ID= 无法唯一确认",
            ),
            (
                "没有镜像版本",
                Box::new(|l| drop(l.variables.remove("ImageVersion"))),
                "缺少环境变量 ImageVersion",
            ),
            (
                "rustc 的输出认不出",
                Box::new(|l| {
                    l.outputs
                        .insert(key("rustc", &["--version"]), "rustc\n".to_owned());
                }),
                "无法从 rustc 的输出读出版本",
            ),
            (
                "Cargo 的输出认不出",
                Box::new(|l| {
                    l.outputs
                        .insert(key("cargo", &["--version"]), "cargo version 1\n".to_owned());
                }),
                "无法从 cargo 的输出读出版本",
            ),
            (
                "nextest 的输出认不出",
                Box::new(|l| {
                    l.outputs
                        .insert(key("cargo", &["nextest", "--version"]), "".to_owned());
                }),
                "无法从 cargo nextest 的输出读出版本",
            ),
            (
                "workflow 里没有默认测试步骤",
                Box::new(|l| {
                    l.files.insert(
                        reuse::WORKFLOW_PATH.to_owned(),
                        WORKFLOW
                            .replace("name: Run workspace tests", "name: Run tests")
                            .to_owned(),
                    );
                }),
                "workflow 里找不到默认测试步骤",
            ),
            (
                "workflow 里默认测试步骤不止一个",
                Box::new(|l| {
                    l.files.insert(
                        reuse::WORKFLOW_PATH.to_owned(),
                        format!(
                            "{WORKFLOW}      - name: Run workspace tests\n        run: cargo test\n"
                        ),
                    );
                }),
                "workflow 里默认测试步骤不止一个",
            ),
            (
                "默认测试步骤的 run 是块标量",
                Box::new(|l| {
                    l.files.insert(
                        reuse::WORKFLOW_PATH.to_owned(),
                        WORKFLOW.replace(
                            "run: cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\"",
                            "run: |\n  cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\"",
                        ).to_owned(),
                    );
                }),
                "默认测试步骤的 run 是空的或是块标量，读不出文本",
            ),
            (
                "默认测试步骤的 run 带表达式",
                Box::new(|l| {
                    l.files.insert(
                        reuse::WORKFLOW_PATH.to_owned(),
                        WORKFLOW
                            .replace(
                                "\"$WORKSPACE_PACKAGES\"",
                                "\"${{ env.WORKSPACE_PACKAGES }}\"",
                            )
                            .to_owned(),
                    );
                }),
                "默认测试步骤的 run 带表达式，读不出展开后的文本",
            ),
            (
                "workflow 读不到",
                Box::new(|l| drop(l.files.remove(reuse::WORKFLOW_PATH))),
                "没有登记 .github/workflows/ci.yml",
            ),
            (
                "系统信息读不到",
                Box::new(|l| drop(l.files.remove(OS_RELEASE))),
                "没有登记 /etc/os-release",
            ),
            (
                "步骤环境文件读不到",
                Box::new(|l| l.broken_environment = true),
                "无法读取 step-env：系统找不到指定的文件。 (os error 2)",
            ),
        ];
        for (label, change, expected) in cases {
            let mut local = this_round();
            change(&mut local);
            let (outcome, details) = prejudged(&local, &responses());
            // 一项事实读不到就整份不认。
            assert_eq!(
                outcome.state,
                State::Unavailable(expected.to_owned()),
                "{label}"
            );
            assert_eq!(outcome.decision, Err(expected.to_owned()), "{label}");
            let report = details.join("\n");
            assert!(!report.contains("项用例逐项一致"), "{label}\n{report}");
            // 来源已确认的保留链接与数量；停在本轮事实之前的只有链接。
            let linked = report.contains("/actions/runs/100/job/500");
            assert!(
                linked == !report.is_empty(),
                "{label}：确认过来源的回退报告须保留合并组 job 链接\n{report}"
            );
        }
    }

    #[test]
    fn the_unavailable_cases_actually_leave_a_trace_of_the_source() {
        // 上面那条用例只核对了「有内容就有链接」；这里核对两类各自的形状。
        let mut local = this_round();
        drop(local.outputs.remove(&list_key()));
        let (outcome, details) = prejudged(&local, &responses());
        assert_eq!(outcome.facts.source, Some((100, 1)));
        assert!(
            details
                .iter()
                .any(|line| line.contains("/actions/runs/100/job/500"))
        );
        let mut responses = responses();
        responses.remove(CANDIDATES);
        let (outcome, details) = prejudged(&this_round(), &responses);
        assert_eq!(
            outcome.state,
            State::Unavailable("GitHub API 无法读取同提交的合并组运行".to_owned())
        );
        assert_eq!(outcome.facts.source, None);
        assert_eq!(
            details,
            ["- 提交 `0ebc8a2f1cf5d31120038cc9963df4ae3b866b20`。"]
        );
    }

    #[test]
    fn the_list_uses_the_build_arguments_and_filter_of_the_default_tests() {
        // 与 `run-workspace-tests` 跑 nextest 时的参数一一对应，只换了子命令、去掉
        // `--no-tests fail` 并改成 JSON 输出。
        assert_eq!(
            list_args(),
            [
                "nextest",
                "list",
                "--locked",
                "--workspace",
                "--exclude",
                "laneflow-urban-harness",
                "--exclude",
                "laneflow-urban-generator",
                "-E",
                "not (binary(corridor_traffic_smoke))",
                "--message-format",
                "json",
            ]
            .map(String::from)
        );
    }

    #[test]
    fn the_list_is_read_by_the_names_nextest_prints_in_pass_lines() {
        let list = list_json(&["b::test::second", "a::test::first"], 3);
        assert_eq!(
            executable_from_list(&format!("  {list}\n")).unwrap(),
            (
                vec![
                    "laneflow-example a::test::first".to_owned(),
                    "laneflow-example b::test::second".to_owned(),
                ],
                3,
            ),
        );
        // 拼出来的行按整行排序。二进制 id 与用例名各自有序不等于拼起来有序：`a` 的
        // `x z` 排在 `a x` 的 `y` 前面，拼出来却是 `a x z` 在 `a x y` 后面。
        let interleaved = serde_json::json!({
            "test-count": 2,
            "rust-suites": {
                "a": {"status": "listed", "testcases": {"x z": {"filter-match": {"status": "matches"}}}},
                "a x": {"status": "listed", "testcases": {"y": {"filter-match": {"status": "matches"}}}},
            },
        });
        assert_eq!(
            executable_from_list(&interleaved.to_string()).unwrap(),
            (vec!["a x y".to_owned(), "a x z".to_owned()], 0)
        );
        // 别的二进制、没有用例、被过滤条件整份排除的二进制、带构建信息的清单都读得懂。
        // 形状取自 nextest 0.9.145 在主干上的实际输出。
        let two = serde_json::json!({
            "rust-build-meta": {"target-directory": "/x/target"},
            "test-count": 3,
            "rust-suites": {
                "b-pkg": {
                    "binary-id": "b-pkg", "binary-name": "b", "kind": "lib", "status": "listed",
                    "testcases": {"zeta": {"kind": "test", "ignored": false, "filter-match": {"status": "matches"}}},
                },
                "a-pkg::bin": {"status": "listed", "testcases": {
                    "alpha": {"filter-match": {"status": "matches"}},
                    "beta": {"kind": "test", "ignored": true, "filter-match": {"status": "mismatch", "reason": "ignored"}},
                }},
                "empty-pkg": {"status": "listed", "testcases": {}},
                "filtered-out": {"status": "skipped", "testcases": {}},
            },
        });
        assert_eq!(
            executable_from_list(&two.to_string()).unwrap(),
            (
                vec!["a-pkg::bin alpha".to_owned(), "b-pkg zeta".to_owned()],
                1,
            ),
        );
        // 认不出的形状一律不认，不产出部分成立的清单。
        let suite = |status: &str| {
            format!(
                "{{\"test-count\": 1, \"rust-suites\": {{\"a\": {{\"status\": \"{status}\", \
                 \"testcases\": {{\"t\": {{\"filter-match\": {{\"status\": \"matches\"}}}}}}}}}}}}"
            )
        };
        for bad in [
            "",
            "[]",
            "{}",
            "{\"rust-suites\": {}}",
            "{\"test-count\": 1}",
            "{\"test-count\": \"1\", \"rust-suites\": {}}",
            "{\"rust-suites\": []}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": []}}",
            &suite("LISTED"),
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"testcases\": {\"t\": {\"filter-match\": {\"status\": \"matches\"}}}}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": []}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": []}}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {\"filter-match\": {\"status\": \"matches\", \"reason\": \"ignored\"}}}}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {\"filter-match\": {\"status\": \"MISMATCH\"}}}}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {\"filter-match\": {\"status\": \"mismatch\"}}}}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {\"filter-match\": {\"status\": \"mismatch\", \"reason\": \"partition\"}}}}}}",
            "{\"test-count\": 1, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {}}}}}",
            "{\"test-count\": 2, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {\"filter-match\": {\"status\": \"matches\"}}}}}}",
            "{\"test-count\": 0, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"t\": {\"filter-match\": {\"status\": \"matches\"}}}}}}",
            // 二进制 id 与用例名拼出同一行：`a b c` 出现两次。
            "{\"test-count\": 2, \"rust-suites\": {\"a\": {\"status\": \"listed\", \"testcases\": {\"b c\": {\"filter-match\": {\"status\": \"matches\"}}}}, \"a b\": {\"status\": \"listed\", \"testcases\": {\"c\": {\"filter-match\": {\"status\": \"matches\"}}}}}}",
            "{\"test-count\": 1, \"rust-suites\": {}, \"extra\": 1",
        ] {
            assert!(executable_from_list(bad).is_err(), "{bad}");
        }
        // 被过滤条件整份排除的二进制没有用例，读出的是空清单。
        assert_eq!(
            executable_from_list(
                "{\"test-count\": 0, \"rust-suites\": {\"a\": {\"status\": \"skipped\", \"testcases\": {}}}}"
            )
            .unwrap(),
            (Vec::new(), 0)
        );
        // 没有任何可执行用例是读到了空清单，由判定去拒绝。
        assert_eq!(
            executable_from_list("{\"test-count\": 0, \"rust-suites\": {}}").unwrap(),
            (Vec::new(), 0)
        );
    }

    #[test]
    fn runner_lines_come_from_os_release_and_the_image_version() {
        assert_eq!(
            runner_lines(OS_RELEASE_TEXT, Some("20261116.88.1")).unwrap(),
            [
                "Image: ubuntu-26.04".to_owned(),
                "Version: 20261116.88.1".to_owned(),
            ]
        );
        for (release, image) in [
            ("", Some("1")),
            ("ID=ubuntu\n", Some("1")),
            ("VERSION_ID=26.04\n", Some("1")),
            ("ID=ubuntu\nID=debian\nVERSION_ID=1\n", Some("1")),
            ("ID=ubuntu\nVERSION_ID=1\nVERSION_ID=2\n", Some("1")),
            ("ID=\"ubuntu\n", Some("1")),
            ("ID=ubuntu\nVERSION_ID=26.04\n", None),
            ("ID=ubuntu\nVERSION_ID=26.04\n", Some("")),
            ("ID=ubuntu\nVERSION_ID=26.04\n", Some("2026 11")),
            ("ID=ubuntu\nVERSION_ID=26.04\n", Some("2026\"11")),
        ] {
            assert!(
                runner_lines(release, image).is_err(),
                "{release:?} {image:?}"
            );
        }
    }

    #[test]
    fn the_environment_keeps_every_build_and_test_variable() {
        let vars = [
            ("RUSTFLAGS", "a"),
            ("RUSTC_WRAPPER", "sccache"),
            ("RUSTUP_TOOLCHAIN", "1.99.1"),
            ("CARGO_INCREMENTAL", "0"),
            ("CARGO_HOME", "/home/runner/.cargo"),
            (
                "CARGO_TARGET_DIR",
                "/home/runner/work/laneflow/laneflow/target",
            ),
            ("NEXTEST_TEST_THREADS", "1"),
            ("SCCACHE_GHA_RW_MODE", "READ_WRITE"),
            ("ACTIONS_RUNTIME_TOKEN", "secret"),
            ("PATH", "/usr/bin"),
            // 别的启动方式里会出现的：cargo 给被运行的 crate 的、rustup 给 cargo 的。取值
            // 是钉版工具链的 cargo run 在最小 crate 上实际注入的那些。一个都不剔，比哪些
            // 由 judge_declared 决定。`CARGO` 不带下划线，不在前缀里。
            (
                "CARGO_MANIFEST_DIR",
                "/home/runner/work/laneflow/laneflow/xtask",
            ),
            (
                "CARGO_MANIFEST_PATH",
                "/home/runner/work/laneflow/laneflow/xtask/Cargo.toml",
            ),
            ("CARGO_PKG_NAME", "xtask"),
            ("CARGO_PKG_VERSION", "0.0.0"),
            ("CARGO_PKG_VERSION_MAJOR", "0"),
            ("CARGO_PKG_RUST_VERSION", ""),
            ("RUSTUP_HOME", "/home/runner/.rustup"),
            ("RUSTUP_TOOLCHAIN_SOURCE", "rust-toolchain-file"),
            ("RUST_RECURSION_COUNT", "1"),
        ];
        let kept = prefixed_environment(
            vars.iter()
                .map(|(name, value)| (name.to_string().into(), value.to_string().into())),
        );
        assert_eq!(
            kept.keys().collect::<Vec<_>>(),
            [
                "CARGO_HOME",
                "CARGO_INCREMENTAL",
                "CARGO_MANIFEST_DIR",
                "CARGO_MANIFEST_PATH",
                "CARGO_PKG_NAME",
                "CARGO_PKG_RUST_VERSION",
                "CARGO_PKG_VERSION",
                "CARGO_PKG_VERSION_MAJOR",
                "CARGO_TARGET_DIR",
                "NEXTEST_TEST_THREADS",
                "RUSTC_WRAPPER",
                "RUSTFLAGS",
                "RUSTUP_HOME",
                "RUSTUP_TOOLCHAIN",
                "RUSTUP_TOOLCHAIN_SOURCE",
                "RUST_RECURSION_COUNT",
            ]
        );
        assert_eq!(kept["RUSTFLAGS"], "a");
        assert_eq!(kept["CARGO_PKG_RUST_VERSION"], "");
        // 不是 UTF-8 的变量跳过，不因它出错。
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let broken = [
                (
                    std::ffi::OsString::from("RUSTFLAGS"),
                    std::ffi::OsString::from("a"),
                ),
                (
                    std::ffi::OsString::from_vec(vec![0xff]),
                    std::ffi::OsString::from("b"),
                ),
                (
                    std::ffi::OsString::from("CARGO_X"),
                    std::ffi::OsString::from_vec(vec![0xff]),
                ),
            ];
            assert_eq!(prefixed_environment(broken.into_iter()).len(), 1);
        }
    }

    #[test]
    fn tool_versions_are_read_from_the_first_line_and_nextest_from_any_token() {
        assert_eq!(
            tool_version(&format!("  {RUSTC}\nhost: x\n"), "rustc").unwrap(),
            RUSTC
        );
        assert_eq!(tool_version(&format!("{CARGO}\n"), "cargo").unwrap(), CARGO);
        for (output, tool) in [
            ("", "rustc"),
            ("rustc\n", "rustc"),
            ("rustc 1\n", "rustc"),
            ("rustc 1.x (a)\n", "rustc"),
            ("rustcnightly 1.99.1\n", "rustc"),
            ("cargo 1.99.1 (b)\n", "rustc"),
            ("nightly rustc 1.99.1\n", "rustc"),
        ] {
            assert!(tool_version(output, tool).is_err(), "{output:?}");
        }
        assert_eq!(nextest_version(NEXTEST_OUTPUT).unwrap(), "0.9.145");
        assert_eq!(
            nextest_version("cargo nextest 0.9.145\n").unwrap(),
            "0.9.145"
        );
        for output in ["", "cargo-nextest\n", "cargo nextest\n", "release: 9\n"] {
            assert!(nextest_version(output).is_err(), "{output:?}");
        }
    }

    #[test]
    fn the_default_test_command_is_the_single_literal_run_of_that_step() {
        assert_eq!(
            default_test_command(WORKFLOW).unwrap(),
            "cargo run --quiet --locked -p xtask -- run-workspace-tests \"$WORKSPACE_PACKAGES\""
        );
        // 步骤带锚点、`name` 另起一行时同样认；步骤之后的别的 `run` 不算。
        let anchored = "\
      - &tests
        name: Run workspace tests
        run: cargo nextest run
      - name: Later
        run: echo done
";
        assert_eq!(default_test_command(anchored).unwrap(), "cargo nextest run");
        // 步骤名带尾随空白照样认：编辑器会留下它，不影响是哪一步。
        let trailing = "      - name: Run workspace tests \n        run: cargo test\n";
        assert_eq!(default_test_command(trailing).unwrap(), "cargo test");
        for (workflow, why) in [
            ("", "找不到"),
            ("jobs: {}\n", "找不到"),
            (
                "      - name: Run workspace tests (full)\n        run: cargo test\n",
                "找不到",
            ),
            (
                "      - name: Run workspace tests\n        uses: actions/checkout@v4\n",
                "没有 run",
            ),
            ("      - name: Run workspace tests\n", "没有 run"),
            (
                "      - name: Run workspace tests\n        run: |\n  cargo test\n",
                "块标量",
            ),
            (
                "      - name: Run workspace tests\n        run: >-\n  cargo test\n",
                "块标量",
            ),
            (
                "      - name: Run workspace tests\n        run:\n",
                "块标量",
            ),
            (
                "      - name: Run workspace tests\n        run: cargo test \"${{ env.X }}\"\n",
                "带表达式",
            ),
            (
                "      - name: Run workspace tests\n        run: cargo test\n        run: cargo test\n",
                "不止一行",
            ),
            (
                "      - name: Run workspace tests\n        run: cargo test\n      - name: Run workspace tests\n        run: cargo test\n",
                "不止一个",
            ),
            (
                "      - name: Run workspace tests\n        run : cargo test\n",
                "没有 run",
            ),
        ] {
            let error = default_test_command(workflow).unwrap_err();
            assert!(error.contains(why), "{workflow:?}：{error}");
        }
    }
}
