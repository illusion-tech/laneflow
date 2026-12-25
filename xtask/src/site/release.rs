//! 网站的发布请求与发布记录（docs/design/website.md §9.5、§9.6）。
//!
//! 每次部署在 GitHub Deployments 的 `site-release` 环境中新增一条记录，完整身份写在 `payload` 中，
//! 结果写为它的状态。发布工作流依次调用三个子命令：`plan` 在构建前确定要发布的内容并记下基线；
//! `begin` 在审批后重新读取记录，与基线相符才写入“部署中”；`finish` 写入结果。
//!
//! `begin` 到 `finish` 由工作流的并发组串行执行，中间没有其他发布。

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::identity::{Home, Identity, git};
use super::pages::ORIGIN;
use crate::ci_plan::{append_step_outputs, append_step_summary};
use crate::github_api::{GhCli, Github, Writer};
use crate::toolchain_pinning::workspace_root;

/// 审批所在的环境，也是发布记录所在的环境。
const ENVIRONMENT: &str = "site-release";
const PAGE: usize = 100;
/// 记录的格式版本。
const SCHEMA: u32 = 1;
/// 制品与来源记录的名称，后面接构建它的运行次数：重新运行后，同一次运行里会有多份。
const ARTIFACTS: [&str; 2] = ["github-pages-", "site-provenance-"];
const USAGE: &str = "用法（由发布工作流调用）：\n\
    release-site plan --commit <提交> --rollback-to <记录编号> --reason <原因> --rebuild <true|false>\n\
    release-site begin --request <JSON> --digest <制品摘要> --build-attempt <运行次数> --approval-attempt <运行次数>\n\
    release-site finish --record <部署 ID> --deploy-attempt <运行次数> --checked <步骤结果> --deployed <步骤结果>";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Release,
    Rollback { target: u64, reason: String },
}

/// 一次发布请求，构建前确定，审批的就是它。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: Action,
    identity: Identity,
    /// 构建开始时最近一条成功的记录；首次发布为空。
    baseline: Option<Released>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Released {
    number: u64,
    identity: Identity,
    digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    id: u64,
    attempt: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    /// 从 1 开始，每次部署加 1，回退也不例外。
    number: u64,
    request: Request,
    /// 完整静态目录的 SHA-256。
    digest: String,
    run: Run,
    /// 制品由第几次运行构建。只重新运行审批与发布时，它早于 `run.attempt`。
    build_attempt: u64,
    requested_by: String,
    approved_by: String,
}

#[derive(Deserialize)]
struct Deployment {
    id: u64,
    payload: Value,
}

#[derive(Deserialize)]
struct Status {
    id: u64,
    state: String,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Succeeded,
    Failed,
    /// “部署中”，或没有能判断结果的状态。
    Unsettled,
}

struct Entry {
    deployment: u64,
    record: Record,
}

struct Ledger<'a> {
    repository: &'a str,
    api: &'a dyn Writer,
}

impl Ledger<'_> {
    fn github(&self) -> Github<'_> {
        Github {
            repository: self.repository,
            transport: self.api,
        }
    }

    fn url(&self) -> String {
        format!("https://github.com/{}", self.repository)
    }

    /// 全部记录，最新的在前。读不懂的记录不跳过：编号与当前版本都要从它们得出。
    fn entries(&self) -> Result<Vec<Entry>, String> {
        let mut entries = Vec::new();
        for page in 1.. {
            let path = format!("deployments?environment={ENVIRONMENT}&per_page={PAGE}&page={page}");
            let deployments: Vec<Deployment> = self.github().json(&path, "发布记录")?;
            let last = deployments.len() < PAGE;
            for deployment in deployments {
                entries.push(entry(deployment)?);
            }
            if last {
                break;
            }
        }
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.record.number));
        if let Some(pair) = entries
            .windows(2)
            .find(|pair| pair[0].record.number == pair[1].record.number)
        {
            return Err(format!("发布记录 #{} 重复", pair[0].record.number));
        }
        Ok(entries)
    }

    fn state(&self, deployment: u64) -> Result<State, String> {
        let path = format!("deployments/{deployment}/statuses?per_page={PAGE}");
        let statuses: Vec<Status> = self.github().json(&path, "发布记录的状态")?;
        // `inactive` 只表示后来有别的部署取代了它，不改变当时的结果。
        let latest = statuses
            .iter()
            .filter(|status| status.state != "inactive")
            .max_by_key(|status| status.id);
        Ok(match latest.map(|status| status.state.as_str()) {
            Some("success") => State::Succeeded,
            Some("failure" | "error") => State::Failed,
            _ => State::Unsettled,
        })
    }

    /// 最近一条成功的记录。它之后若有结果不明的记录，线上内容就不能确定，拒绝一切请求。
    fn released<'e>(&self, entries: &'e [Entry]) -> Result<Option<&'e Record>, String> {
        for entry in entries {
            match self.state(entry.deployment)? {
                State::Succeeded => return Ok(Some(&entry.record)),
                State::Failed => {}
                State::Unsettled => {
                    return Err(format!(
                        "发布记录 #{} 停在“部署中”，结果不明。请对照线上的 identity.json 补全它的\
                         结果，再重新发起请求：{}/deployments/{ENVIRONMENT}",
                        entry.record.number,
                        self.url()
                    ));
                }
            }
        }
        Ok(None)
    }

    fn mark(&self, deployment: u64, state: &str, run: Run) -> Result<(), String> {
        let status = json!({
            "state": state,
            "log_url": format!("{}/actions/runs/{}/attempts/{}", self.url(), run.id, run.attempt),
            "environment_url": ORIGIN,
            // 默认会给以前的记录都加上 `inactive`，部署页面就看不出它们当时的结果。
            "auto_inactive": false,
        });
        let endpoint = format!(
            "repos/{}/deployments/{deployment}/statuses",
            self.repository
        );
        self.api
            .post(&endpoint, &status.to_string(), "发布记录的状态")
            .map(|_| ())
    }
}

fn entry(deployment: Deployment) -> Result<Entry, String> {
    // 写入时是对象；GitHub 对早期数据会返回字符串。
    let payload = match deployment.payload {
        Value::String(text) => serde_json::from_str(&text),
        payload => Ok(payload),
    };
    let record = payload
        .and_then(serde_json::from_value::<Record>)
        .map_err(|error| format!("部署 {} 不是有效的发布记录: {error}", deployment.id))?;
    if record.schema != SCHEMA {
        return Err(format!(
            "发布记录 #{} 的格式版本是 {}，本程序只支持 {SCHEMA}",
            record.number, record.schema
        ));
    }
    Ok(Entry {
        deployment: deployment.id,
        record,
    })
}

#[derive(Default)]
struct Inputs {
    commit: Option<String>,
    rollback_to: Option<u64>,
    reason: Option<String>,
    rebuild: bool,
}

/// `prebuilt` 是可以直接取回的旧制品：它的摘要，以及构建它的运行。
#[derive(Debug)]
struct Plan {
    request: Request,
    prebuilt: Option<(String, Run)>,
}

/// `head` 是 `main` 的当前提交，`contains` 判断后一个提交的历史是否包含前一个。
fn plan(
    ledger: &Ledger<'_>,
    inputs: Inputs,
    head: &str,
    contains: &dyn Fn(&str, &str) -> Result<bool, String>,
) -> Result<Plan, String> {
    let entries = ledger.entries()?;
    let baseline = ledger.released(&entries)?;
    let (action, identity, prebuilt) = match (inputs.rollback_to, inputs.reason) {
        (None, None) if !inputs.rebuild => {
            let commit = inputs.commit.unwrap_or_else(|| head.to_owned());
            if let Some(record) = baseline {
                let current = &record.request.identity.home.commit;
                if !contains(current, &commit)? {
                    return Err(format!(
                        "当前发布的是 {current}，{commit} 不是它之后的提交；要回到较早的版本，请发起回退"
                    ));
                }
            }
            let identity = Identity {
                home: Home { commit },
                // 没有指定文档版本时沿用当前的文档身份。
                docs: baseline.and_then(|record| record.request.identity.docs.clone()),
            };
            (Action::Release, identity, None)
        }
        (None, _) => return Err("只有回退才填写原因或要求重新构建".to_owned()),
        (Some(_), None) => return Err("回退须写明原因".to_owned()),
        (Some(_), Some(_)) if inputs.commit.is_some() => {
            return Err("回退的提交取自目标记录，不能另外指定".to_owned());
        }
        (Some(target), Some(reason)) => {
            let entry = entries
                .iter()
                .find(|entry| entry.record.number == target)
                .ok_or_else(|| format!("没有发布记录 #{target}"))?;
            if ledger.state(entry.deployment)? != State::Succeeded {
                return Err(format!("发布记录 #{target} 没有成功，不能作为回退目标"));
            }
            let record = &entry.record;
            let build = Run {
                id: record.run.id,
                attempt: record.build_attempt,
            };
            let prebuilt = (!inputs.rebuild && retained(ledger, build)?)
                .then(|| (record.digest.clone(), build));
            let action = Action::Rollback { target, reason };
            (action, record.request.identity.clone(), prebuilt)
        }
    };
    let commit = &identity.home.commit;
    if !contains(commit, head)? {
        return Err(format!("{commit} 没有合入 main，不能发布"));
    }
    let baseline = baseline.map(|record| Released {
        number: record.number,
        identity: record.request.identity.clone(),
        digest: record.digest.clone(),
    });
    Ok(Plan {
        request: Request {
            action,
            identity,
            baseline,
        },
        prebuilt,
    })
}

/// 原运行的制品与来源记录都还在保留期内。
fn retained(ledger: &Ledger<'_>, run: Run) -> Result<bool, String> {
    #[derive(Deserialize)]
    struct Artifact {
        name: String,
        expired: bool,
    }
    #[derive(Deserialize)]
    struct Artifacts {
        artifacts: Vec<Artifact>,
    }
    let path = format!("actions/runs/{}/artifacts?per_page={PAGE}", run.id);
    let found: Artifacts = ledger.github().json(&path, "旧制品的清单")?;
    Ok(ARTIFACTS.iter().all(|prefix| {
        let name = format!("{prefix}{}", run.attempt);
        found
            .artifacts
            .iter()
            .any(|artifact| artifact.name == name && !artifact.expired)
    }))
}

/// 构建与审批两个 job 交给发布的内容。
struct Approved {
    request: Request,
    digest: String,
    build_attempt: u64,
    approval_attempt: u64,
}

/// 写入“部署中”的记录，返回部署 ID 与记录。
fn begin(
    ledger: &Ledger<'_>,
    approved: Approved,
    run: Run,
    actor: String,
) -> Result<Entry, String> {
    let Approved {
        request,
        digest,
        build_attempt,
        approval_attempt,
    } = approved;
    if approval_attempt != run.attempt {
        return Err(format!(
            "审批属于第 {approval_attempt} 次运行，当前是第 {} 次；请重新发起请求",
            run.attempt
        ));
    }
    let approved_by = approver(ledger, run)?;
    let entries = ledger.entries()?;
    let current = ledger.released(&entries)?.map(|record| record.number);
    let baseline = request.baseline.as_ref().map(|record| record.number);
    if current != baseline {
        let name =
            |number: Option<u64>| number.map_or("无".to_owned(), |number| format!("#{number}"));
        return Err(format!(
            "构建时的当前记录是{}，现在是{}：这次请求已经过时，请重新发起",
            name(baseline),
            name(current)
        ));
    }
    let record = Record {
        schema: SCHEMA,
        number: entries.first().map_or(1, |entry| entry.record.number + 1),
        request,
        digest,
        run,
        build_attempt,
        requested_by: actor,
        approved_by,
    };
    let body = json!({
        "ref": record.request.identity.home.commit,
        "environment": ENVIRONMENT,
        "description": format!("Site release #{}", record.number),
        "payload": record,
        "production_environment": true,
        "auto_merge": false,
        // 提交在合入 main 时已通过检查，制品刚刚核对过。
        "required_contexts": [],
    });
    let endpoint = format!("repos/{}/deployments", ledger.repository);
    let created = ledger.api.post(&endpoint, &body.to_string(), "发布记录")?;
    let created: Deployment = serde_json::from_str(&created)
        .map_err(|error| format!("GitHub 没有返回新建的发布记录: {error}"))?;
    ledger.mark(created.id, "in_progress", run)?;
    Ok(Entry {
        deployment: created.id,
        record,
    })
}

/// 批准这次请求的人。
///
/// GitHub 按整个运行返回审批，不注明属于第几次运行，也没有时间，因此一次运行只接受一次审批。环境此时
/// 须设有审批人：否则审批 job 会自动通过，留下的可能是以前某次运行的审批。
fn approver(ledger: &Ledger<'_>, run: Run) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Rule {
        #[serde(rename = "type")]
        kind: String,
    }
    #[derive(Deserialize)]
    struct Environment {
        #[serde(default)]
        protection_rules: Vec<Rule>,
    }
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    #[derive(Deserialize)]
    struct User {
        login: String,
    }
    #[derive(Deserialize)]
    struct Approval {
        state: String,
        environments: Vec<Named>,
        user: User,
    }
    let path = format!("environments/{ENVIRONMENT}");
    let environment: Environment = ledger.github().json(&path, "审批环境的设置")?;
    if !environment
        .protection_rules
        .iter()
        .any(|rule| rule.kind == "required_reviewers")
    {
        return Err(format!("`{ENVIRONMENT}` 环境没有设置审批人"));
    }
    let path = format!("actions/runs/{}/approvals", run.id);
    let approvals: Vec<Approval> = ledger.github().json(&path, "审批记录")?;
    let mut approvals = approvals.into_iter().filter(|approval| {
        approval.state == "approved"
            && approval
                .environments
                .iter()
                .any(|environment| environment.name == ENVIRONMENT)
    });
    match (approvals.next(), approvals.next()) {
        (Some(approval), None) => Ok(approval.user.login),
        (None, _) => Err(format!("本次运行没有 `{ENVIRONMENT}` 环境的审批")),
        (Some(_), Some(_)) => {
            Err("这次运行以前已经审批过，不能再次使用；请重新发起请求".to_owned())
        }
    }
}

/// 部署 job 的结论：它的运行次数，以及核对与部署两步各自的结果。job 中途消失时为空。
struct Outcome<'a> {
    attempt: Option<u64>,
    checked: &'a str,
    deployed: &'a str,
}

/// 写入结果。不能确定线上内容时保留“部署中”，后续请求都会被拒绝，直到维护者补全。
fn finish(
    ledger: &Ledger<'_>,
    deployment: u64,
    outcome: &Outcome<'_>,
    run: Run,
) -> Result<String, String> {
    let path = format!("deployments/{deployment}");
    let found: Deployment = ledger.github().json(&path, "发布记录")?;
    let Record {
        number, run: began, ..
    } = entry(found)?.record;
    if ledger.state(deployment)? != State::Unsettled {
        return Err(format!("发布记录 #{number} 已有结果，不再改动"));
    }
    let unclear = format!(
        "不能确定部署是否生效，发布记录 #{number} 保留“部署中”。请对照线上的 identity.json 补全它的结果"
    );
    let Some(attempt) = outcome.attempt else {
        return Err(format!("部署 job 没有留下结论。{unclear}"));
    };
    if began.id != run.id || attempt != began.attempt {
        return Err(format!(
            "部署 job 与发布记录 #{number} 不属于同一次运行，记录保留“部署中”"
        ));
    }
    let (state, result) = match (outcome.checked, outcome.deployed) {
        ("success", "success") => ("success", "成功"),
        // 部署没有开始，线上内容不变。
        (_, "skipped") => ("failure", "失败，线上网站没有变化"),
        _ => return Err(unclear),
    };
    ledger.mark(deployment, state, run)?;
    Ok(format!("发布记录 #{number}：{result}"))
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let repository = environment("GITHUB_REPOSITORY")?;
    let ledger = Ledger {
        repository: &repository,
        api: &GhCli,
    };
    match command.as_str() {
        "plan" => {
            let [commit, rollback_to, reason, rebuild] =
                values(rest, ["--commit", "--rollback-to", "--reason", "--rebuild"])?;
            let root = workspace_root()?;
            let head = git(&root, &["rev-parse", "HEAD"])?;
            let inputs = Inputs {
                commit: given(commit)
                    .map(|commit| full_commit(&root, commit))
                    .transpose()?,
                rollback_to: given(rollback_to)
                    .map(|number| parse(number.trim_start_matches('#'), "--rollback-to"))
                    .transpose()?,
                reason: given(reason).map(str::to_owned),
                rebuild: rebuild == "true",
            };
            let plan = plan(&ledger, inputs, &head, &|ancestor, commit| {
                is_ancestor(&root, ancestor, commit)
            })?;
            append_step_outputs(&outputs(&plan)?)?;
            append_step_summary(&summary(&plan, &ledger.url()))
        }
        "begin" => {
            let [request, digest, build_attempt, approval_attempt] = values(
                rest,
                [
                    "--request",
                    "--digest",
                    "--build-attempt",
                    "--approval-attempt",
                ],
            )?;
            let approved = Approved {
                request: serde_json::from_str(request)
                    .map_err(|error| format!("发布请求解析失败: {error}"))?,
                digest: digest.to_owned(),
                build_attempt: parse(build_attempt, "--build-attempt")?,
                approval_attempt: parse(approval_attempt, "--approval-attempt")?,
            };
            let begun = begin(&ledger, approved, this_run()?, environment("GITHUB_ACTOR")?)?;
            append_step_outputs(&format!("record={}\n", begun.deployment))?;
            append_step_summary(&format!("发布记录 #{}", begun.record.number))
        }
        "finish" => {
            let [record, attempt, checked, deployed] = values(
                rest,
                ["--record", "--deploy-attempt", "--checked", "--deployed"],
            )?;
            let outcome = Outcome {
                attempt: given(attempt)
                    .map(|attempt| parse(attempt, "--deploy-attempt"))
                    .transpose()?,
                checked,
                deployed,
            };
            let result = finish(&ledger, parse(record, "--record")?, &outcome, this_run()?)?;
            append_step_summary(&result)
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// 按名称取出全部参数，每个恰好出现一次。值可以为空：没有填写的工作流输入就是空字符串。
fn values<'a, const N: usize>(
    args: &'a [String],
    names: [&str; N],
) -> Result<[&'a str; N], String> {
    if args.len() != 2 * N {
        return Err(USAGE.to_owned());
    }
    let mut found = [""; N];
    for (value, name) in found.iter_mut().zip(names) {
        *value = args
            .chunks(2)
            .find(|pair| pair[0] == name)
            .map(|pair| pair[1].as_str())
            .ok_or(USAGE)?;
    }
    Ok(found)
}

fn given(value: &str) -> Option<&str> {
    Some(value.trim()).filter(|value| !value.is_empty())
}

fn parse(value: &str, name: &str) -> Result<u64, String> {
    value
        .parse()
        .map_err(|_| format!("{name} 应为数字，实际为 `{value}`"))
}

fn environment(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("缺少环境变量 {name}"))
}

fn this_run() -> Result<Run, String> {
    Ok(Run {
        id: parse(&environment("GITHUB_RUN_ID")?, "GITHUB_RUN_ID")?,
        attempt: parse(&environment("GITHUB_RUN_ATTEMPT")?, "GITHUB_RUN_ATTEMPT")?,
    })
}

/// 只接受完整的提交 ID：分支名会移动，缩写可能有歧义。
fn full_commit(root: &Path, commit: &str) -> Result<String, String> {
    if commit.len() != 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("提交应为完整的 40 位 ID，实际为 `{commit}`"));
    }
    git(
        root,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )
}

fn is_ancestor(root: &Path, ancestor: &str, commit: &str) -> Result<bool, String> {
    let status = Command::new("git")
        .current_dir(root)
        .args(["merge-base", "--is-ancestor", ancestor, commit])
        .status()
        .map_err(|error| format!("无法运行 `git`: {error}"))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("无法比较 {ancestor} 与 {commit}")),
    }
}

fn outputs(plan: &Plan) -> Result<String, String> {
    let line = |value: Result<String, serde_json::Error>| {
        value.map_err(|error| format!("无法写出发布请求: {error}"))
    };
    let (digest, run) = plan.prebuilt.as_ref().map_or_else(
        || (String::new(), String::new()),
        |(digest, run)| (digest.clone(), run.id.to_string()),
    );
    let attempt = plan
        .prebuilt
        .as_ref()
        .map_or_else(String::new, |(_, run)| run.attempt.to_string());
    Ok(format!(
        "commit={}\nidentity={}\nrequest={}\nprebuilt={digest}\nprebuilt_run={run}\nprebuilt_attempt={attempt}\n",
        plan.request.identity.home.commit,
        line(serde_json::to_string(&plan.request.identity))?,
        line(serde_json::to_string(&plan.request))?,
    ))
}

/// 供审批人核对的摘要。
fn summary(plan: &Plan, repository: &str) -> String {
    let commit = &plan.request.identity.home.commit;
    let action = match &plan.request.action {
        Action::Release => "发布".to_owned(),
        Action::Rollback { target, reason } => {
            let source = if plan.prebuilt.is_some() {
                "使用当时的制品"
            } else {
                "重新构建"
            };
            format!("回退到记录 #{target}，{source}。原因：{reason}")
        }
    };
    let baseline = plan.request.baseline.as_ref().map_or_else(
        || "无，这是首次发布".to_owned(),
        |released| {
            format!(
                "#{}，[查看差异]({repository}/compare/{}...{commit})",
                released.number, released.identity.home.commit
            )
        },
    );
    format!(
        "## 网站发布请求\n\n- 操作：{action}\n- 源码提交：[{commit}]({repository}/commit/{commit})\n- 当前记录：{baseline}\n"
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::github_api::Transport;
    use crate::site::identity::Docs;

    /// 内存中的 GitHub：部署、状态、审批与产物。
    #[derive(Default)]
    struct Fake {
        /// `payload` 与按时间排列的状态，下标加 1 是部署 ID。
        deployments: RefCell<Vec<(Value, Vec<String>)>>,
        /// 名称与是否过期。
        artifacts: Vec<(&'static str, bool)>,
        /// 依次给出的 `site-release` 审批。
        approvals: Vec<&'static str>,
        without_reviewers: bool,
        unavailable: bool,
        /// 第几次写入失败。
        failing_write: Option<usize>,
        writes: RefCell<usize>,
    }

    /// 每次运行都由 `b` 批准一次的 GitHub。
    fn approving() -> Fake {
        Fake {
            approvals: vec!["approved"],
            ..Fake::default()
        }
    }

    impl Transport for Fake {
        fn get(&self, endpoint: &str, subject: &str) -> Result<String, String> {
            if self.unavailable {
                return Err(format!("GitHub API 无法读取{subject}"));
            }
            let path = endpoint.strip_prefix("repos/o/r/").unwrap();
            let (path, query) = path.split_once('?').unwrap_or((path, ""));
            let deployments = self.deployments.borrow();
            let segments: Vec<_> = path.split('/').collect();
            let answer = match segments.as_slice() {
                ["deployments"] => {
                    assert!(query.starts_with("environment=site-release&per_page=100&page="));
                    let page: usize = query.rsplit_once('=').unwrap().1.parse().unwrap();
                    let newest_first = (1..=deployments.len()).rev();
                    newest_first
                        .skip((page - 1) * PAGE)
                        .take(PAGE)
                        .map(|id| json!({ "id": id, "payload": deployments[id - 1].0 }))
                        .collect()
                }
                ["deployments", id] => {
                    let id: usize = id.parse().unwrap();
                    json!({ "id": id, "payload": deployments[id - 1].0 })
                }
                ["deployments", id, "statuses"] => deployments[id.parse::<usize>().unwrap() - 1]
                    .1
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(id, state)| json!({ "id": id, "state": state }))
                    .collect(),
                ["environments", "site-release"] => {
                    let branches = json!({ "type": "branch_policy" });
                    let reviewers = json!({ "type": "required_reviewers", "reviewers": [] });
                    let rules = if self.without_reviewers {
                        vec![branches]
                    } else {
                        vec![branches, reviewers]
                    };
                    json!({ "protection_rules": rules })
                }
                ["actions", "runs", _, "approvals"] => {
                    let approval = |state, environment, login| {
                        json!({ "state": state, "environments": [{ "name": environment }],
                                "user": { "login": login } })
                    };
                    let own = self.approvals.iter();
                    std::iter::once(approval("approved", "other", "a"))
                        .chain(own.map(|state| approval(state, ENVIRONMENT, "b")))
                        .collect()
                }
                ["actions", "runs", _, "artifacts"] => {
                    let artifacts: Vec<_> = self
                        .artifacts
                        .iter()
                        .map(|(name, expired)| json!({ "name": name, "expired": expired }))
                        .collect();
                    json!({ "artifacts": artifacts })
                }
                _ => panic!("{endpoint}"),
            };
            Ok(answer.to_string())
        }
    }

    impl Writer for Fake {
        fn post(&self, endpoint: &str, body: &str, subject: &str) -> Result<String, String> {
            *self.writes.borrow_mut() += 1;
            if self.failing_write == Some(*self.writes.borrow()) {
                return Err(format!("GitHub API 无法写入{subject}"));
            }
            let body: Value = serde_json::from_str(body).unwrap();
            let path = endpoint.strip_prefix("repos/o/r/deployments").unwrap();
            let mut deployments = self.deployments.borrow_mut();
            if path.is_empty() {
                assert_eq!(body["required_contexts"], json!([]));
                assert_eq!(body["auto_merge"], false);
                deployments.push((body["payload"].clone(), Vec::new()));
                let id = deployments.len();
                return Ok(json!({ "id": id, "payload": body["payload"] }).to_string());
            }
            assert_eq!(body["auto_inactive"], false);
            let id: usize = path
                .trim_matches('/')
                .trim_end_matches("/statuses")
                .parse()
                .unwrap();
            let state = body["state"].as_str().unwrap().to_owned();
            deployments[id - 1].1.push(state);
            Ok("{}".to_owned())
        }
    }

    const CHECKED: &str = "success";
    const DEPLOYED: (&str, &str) = (CHECKED, "success");
    const REFUSED: (&str, &str) = ("failure", "skipped");

    impl Fake {
        fn ledger(&self) -> Ledger<'_> {
            Ledger {
                repository: "o/r",
                api: self,
            }
        }

        /// 提交写成数字，较大的是较小的后代；`main` 是 9。
        fn plan(&self, inputs: Inputs) -> Result<Plan, String> {
            plan(&self.ledger(), inputs, "9", &|ancestor, commit| {
                Ok(ancestor <= commit)
            })
        }

        fn begin(&self, plan: &Plan, run: Run) -> Result<Entry, String> {
            let approved = Approved {
                request: plan.request.clone(),
                digest: format!("digest-{}", plan.request.identity.home.commit),
                build_attempt: 1,
                approval_attempt: run.attempt,
            };
            begin(&self.ledger(), approved, run, "a".to_owned())
        }

        fn finish(
            &self,
            entry: &Entry,
            (checked, deployed): (&str, &str),
            run: Run,
        ) -> Result<String, String> {
            let outcome = Outcome {
                attempt: Some(run.attempt),
                checked,
                deployed,
            };
            finish(&self.ledger(), entry.deployment, &outcome, run)
        }

        /// 从请求到成功的完整过程。
        fn publish(&self, inputs: Inputs, run: u64) -> Entry {
            let plan = self.plan(inputs).unwrap();
            let entry = self.begin(&plan, attempt(run, 1)).unwrap();
            self.finish(&entry, DEPLOYED, attempt(run, 1)).unwrap();
            entry
        }

        fn states(&self) -> Vec<String> {
            let deployments = self.deployments.borrow();
            deployments
                .iter()
                .map(|(_, states)| states.join(" "))
                .collect()
        }
    }

    fn attempt(id: u64, attempt: u64) -> Run {
        Run { id, attempt }
    }

    fn release(commit: &str) -> Inputs {
        Inputs {
            commit: Some(commit.to_owned()),
            ..Inputs::default()
        }
    }

    fn rollback(target: u64) -> Inputs {
        Inputs {
            rollback_to: Some(target),
            reason: Some("页面错误".to_owned()),
            ..Inputs::default()
        }
    }

    fn refused<T>(result: Result<T, String>, reason: &str) {
        match result {
            Ok(_) => panic!("应当拒绝：{reason}"),
            Err(error) => assert!(error.contains(reason), "{error}"),
        }
    }

    #[test]
    fn releases_are_numbered_and_describe_the_whole_identity() {
        let github = approving();
        let first = github.publish(release("1"), 10);
        assert_eq!(first.record.number, 1);
        assert_eq!(first.record.request.baseline, None);
        assert_eq!(first.record.approved_by, "b");

        let second = github.publish(Inputs::default(), 11);
        assert_eq!(second.record.number, 2);
        assert_eq!(second.record.request.identity.home.commit, "9");
        let baseline = second.record.request.baseline.unwrap();
        assert_eq!((baseline.number, baseline.digest.as_str()), (1, "digest-1"));
        assert_eq!(github.states(), ["in_progress success"; 2]);
    }

    #[test]
    fn older_requests_are_refused_when_approvals_arrive_out_of_order() {
        let github = approving();
        github.publish(release("1"), 10);
        let older = github.plan(release("2")).unwrap();
        let newer = github.plan(release("3")).unwrap();
        let entry = github.begin(&newer, attempt(12, 1)).unwrap();
        github.finish(&entry, DEPLOYED, attempt(12, 1)).unwrap();
        refused(github.begin(&older, attempt(11, 1)), "已经过时");
        assert_eq!(github.states().len(), 2);
    }

    #[test]
    fn rerunning_an_old_job_is_refused_even_if_its_baseline_is_current_again() {
        let github = approving();
        let first = github.publish(release("1"), 10);
        let old = github.plan(release("2")).unwrap();
        let entry = github.begin(&old, attempt(11, 1)).unwrap();
        github.finish(&entry, DEPLOYED, attempt(11, 1)).unwrap();
        let back = github.publish(rollback(1), 12);
        assert_eq!(
            back.record.request.identity, first.record.request.identity,
            "回退后的身份与旧请求的基线相同"
        );
        refused(github.begin(&old, attempt(11, 2)), "已经过时");
        // 只重新运行部署之后的 job：旧记录已有结果，不能再改。
        refused(github.finish(&entry, REFUSED, attempt(11, 2)), "已有结果");
        assert_eq!(github.states(), ["in_progress success"; 3]);
    }

    #[test]
    fn a_run_is_approved_exactly_once() {
        let mut github = approving();
        let plan = github.plan(release("1")).unwrap();
        // 只重新运行发布：审批属于上一次运行。
        let approved = Approved {
            request: plan.request.clone(),
            digest: String::new(),
            build_attempt: 1,
            approval_attempt: 1,
        };
        let again = begin(&github.ledger(), approved, attempt(10, 2), String::new());
        refused(again, "请重新发起");
        // 全部重新运行：GitHub 仍返回以前的审批，两次分不开。
        github.approvals = vec!["approved", "approved"];
        refused(github.begin(&plan, attempt(10, 2)), "已经审批过");
        github.approvals = vec!["rejected"];
        refused(github.begin(&plan, attempt(10, 1)), "没有 `site-release`");
        assert!(github.states().is_empty());

        github.approvals = vec!["rejected", "approved"];
        assert!(github.begin(&plan, attempt(10, 2)).is_ok());
    }

    #[test]
    fn an_environment_without_reviewers_is_refused() {
        let mut github = approving();
        let plan = github.plan(release("1")).unwrap();
        // 审批人在两次运行之间被移除：第二次自动通过，留下的是第一次的审批。
        github.without_reviewers = true;
        refused(github.begin(&plan, attempt(10, 2)), "没有设置审批人");
        assert!(github.states().is_empty());
    }

    #[test]
    fn an_unsettled_record_blocks_every_request() {
        let github = approving();
        github.publish(release("1"), 10);
        let waiting = github.plan(release("2")).unwrap();
        let stuck = github.plan(release("3")).unwrap();
        let stuck = github.begin(&stuck, attempt(12, 1)).unwrap();
        for unclear in [(CHECKED, "failure"), (CHECKED, "cancelled"), ("", "")] {
            refused(
                github.finish(&stuck, unclear, attempt(12, 1)),
                "保留“部署中”",
            );
        }
        let vanished = Outcome {
            attempt: None,
            checked: "",
            deployed: "",
        };
        let vanished = finish(
            &github.ledger(),
            stuck.deployment,
            &vanished,
            attempt(12, 1),
        );
        refused(vanished, "没有留下结论");
        // 部署 job 重新运行时自己拒绝，不能据此认定上一次没有生效。
        refused(
            github.finish(&stuck, REFUSED, attempt(12, 2)),
            "不属于同一次运行",
        );
        refused(github.begin(&waiting, attempt(11, 1)), "停在“部署中”");
        for inputs in [release("4"), rollback(1)] {
            refused(github.plan(inputs), "停在“部署中”");
        }

        // 标为 `inactive` 不算补全；补全结果后可以继续。
        let mark = |state| {
            github
                .ledger()
                .mark(stuck.deployment, state, attempt(1, 1))
                .unwrap();
        };
        mark("inactive");
        refused(github.plan(release("4")), "停在“部署中”");
        mark("failure");
        assert_eq!(github.publish(release("4"), 13).record.number, 3);
    }

    #[test]
    fn a_record_without_a_status_is_unsettled() {
        let github = Fake {
            failing_write: Some(2),
            ..approving()
        };
        let plan = github.plan(release("1")).unwrap();
        refused(github.begin(&plan, attempt(10, 1)), "无法写入");
        assert_eq!(github.states(), [""]);
        refused(github.plan(release("1")), "停在“部署中”");
    }

    #[test]
    fn a_refused_deployment_is_recorded_as_failed_and_keeps_the_current_site() {
        let github = approving();
        github.publish(release("1"), 10);
        let plan = github.plan(release("2")).unwrap();
        let entry = github.begin(&plan, attempt(11, 1)).unwrap();
        github.finish(&entry, REFUSED, attempt(11, 1)).unwrap();
        assert_eq!(github.states()[1], "in_progress failure");
        let next = github.publish(release("2"), 12);
        assert_eq!(next.record.number, 3);
        assert_eq!(next.record.request.baseline.unwrap().number, 1);
        refused(github.plan(rollback(2)), "没有成功");
    }

    #[test]
    fn a_result_that_was_not_written_can_be_written_by_a_later_attempt() {
        let github = Fake {
            failing_write: Some(3),
            ..approving()
        };
        let plan = github.plan(release("1")).unwrap();
        let entry = github.begin(&plan, attempt(10, 1)).unwrap();
        // 只重新运行 `Record result`，部署 job 的结论仍来自第一次运行。
        let outcome = Outcome {
            attempt: Some(1),
            checked: CHECKED,
            deployed: "success",
        };
        let write = |run| finish(&github.ledger(), entry.deployment, &outcome, run);
        refused(write(attempt(10, 1)), "无法写入");
        refused(write(attempt(11, 1)), "不属于同一次运行");
        write(attempt(10, 2)).unwrap();
        assert_eq!(github.states(), ["in_progress success"]);
    }

    #[test]
    fn releases_only_move_forward_within_main() {
        let github = approving();
        github.publish(release("5"), 10);
        refused(github.plan(release("4")), "请发起回退");
        assert!(github.plan(release("5")).is_ok());
        let unmerged = plan(&github.ledger(), release("7"), "6", &|ancestor, commit| {
            Ok(ancestor <= commit)
        });
        refused(unmerged, "没有合入 main");
    }

    #[test]
    fn rollbacks_name_a_target_and_a_reason() {
        let github = approving();
        github.publish(release("1"), 10);
        refused(github.plan(rollback(7)), "没有发布记录 #7");
        let without_reason = Inputs {
            reason: None,
            ..rollback(1)
        };
        refused(github.plan(without_reason), "写明原因");
        let with_commit = Inputs {
            commit: Some("1".to_owned()),
            ..rollback(1)
        };
        refused(github.plan(with_commit), "不能另外指定");
        let without_target = Inputs {
            rollback_to: None,
            ..rollback(1)
        };
        refused(github.plan(without_target), "只有回退");
    }

    #[test]
    fn rollbacks_reuse_the_earlier_site_while_it_is_retained() {
        let mut github = approving();
        github.publish(release("1"), 10);
        github.publish(release("2"), 11);
        let both = |expired| vec![("github-pages-1", expired), ("site-provenance-1", expired)];
        for (artifacts, reused) in [
            (both(false), true),
            (both(true), false),
            (both(false)[..1].to_vec(), false),
            (
                vec![("github-pages-2", false), ("site-provenance-2", false)],
                false,
            ),
        ] {
            github.artifacts = artifacts;
            let plan = github.plan(rollback(1)).unwrap();
            assert_eq!(plan.request.identity.home.commit, "1");
            let expected = reused.then(|| ("digest-1".to_owned(), attempt(10, 1)));
            assert_eq!(plan.prebuilt, expected);
        }
        github.artifacts = both(false);
        let rebuild = Inputs {
            rebuild: true,
            ..rollback(1)
        };
        assert_eq!(github.plan(rebuild).unwrap().prebuilt, None);
        let back = github.publish(rollback(1), 12);
        assert_eq!(back.record.number, 3);
    }

    #[test]
    fn updating_the_homepage_keeps_the_docs_identity() {
        let github = approving();
        let docs = Docs {
            version: Some("0.1.0-alpha.1".to_owned()),
            commit: "1".to_owned(),
        };
        let mut plan = github.plan(release("1")).unwrap();
        plan.request.identity.docs = Some(docs.clone());
        let entry = github.begin(&plan, attempt(10, 1)).unwrap();
        github.finish(&entry, DEPLOYED, attempt(10, 1)).unwrap();
        let next = github.publish(release("2"), 11);
        assert_eq!(next.record.request.identity.docs, Some(docs));
        assert_eq!(next.record.request.identity.home.commit, "2");
    }

    #[test]
    fn unreadable_ledgers_refuse_instead_of_starting_over() {
        let github = Fake {
            unavailable: true,
            ..approving()
        };
        refused(github.plan(release("1")), "无法读取");
        let github = approving();
        github
            .deployments
            .borrow_mut()
            .push((json!({}), Vec::new()));
        refused(github.plan(release("1")), "不是有效的发布记录");
        let github = approving();
        github.publish(release("1"), 10);
        let duplicate = github.deployments.borrow()[0].clone();
        github.deployments.borrow_mut().push(duplicate);
        refused(github.plan(release("2")), "#1 重复");
    }

    #[test]
    fn records_are_read_beyond_the_first_page() {
        let github = approving();
        for run in 0..=PAGE as u64 {
            github.publish(release("1"), run);
        }
        let plan = github.plan(release("2")).unwrap();
        assert_eq!(plan.request.baseline.unwrap().number, PAGE as u64 + 1);
        assert!(github.plan(rollback(1)).is_ok());
    }

    #[test]
    fn outputs_stay_on_one_line_each() {
        let github = approving();
        github.publish(release("1"), 10);
        let inputs = Inputs {
            reason: Some("第一行\n第二行".to_owned()),
            ..rollback(1)
        };
        let plan = github.plan(inputs).unwrap();
        let outputs = outputs(&plan).unwrap();
        assert_eq!(outputs.lines().count(), 6);
        let request = outputs
            .lines()
            .find_map(|line| line.strip_prefix("request="))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Request>(request).unwrap(),
            plan.request
        );
    }

    #[test]
    fn arguments_are_given_by_name_and_may_be_empty() {
        let args = ["--b", "", "--a", "1"].map(str::to_owned);
        assert_eq!(values(&args, ["--a", "--b"]), Ok(["1", ""]));
        assert!(values(&args[..2], ["--a", "--b"]).is_err());
        assert!(values(&args, ["--a", "--c"]).is_err());
    }
}
