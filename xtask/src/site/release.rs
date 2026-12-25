//! 网站的发布请求与发布记录（docs/design/website.md §9.5、§9.6）。
//!
//! 每次部署在 GitHub Deployments 的 `site-release` 环境中新增一条记录，完整身份写在 `payload` 中，
//! 结果写为它的状态。发布工作流依次调用三个子命令：`plan` 在构建前确定要发布的内容并记下基线；
//! `begin` 在审批后重新读取记录，与基线相符才写入“部署中”；`finish` 写入结果。
//!
//! `begin` 到 `finish` 由工作流的并发组串行执行，中间没有其他发布。
//!
//! 重新运行会沿用发起时的核对规则与以前的审批，因此只有第一次运行能够写入“部署中”。部署 job 只接受本次
//! 运行写入的“部署中”，在结果不明时可以单独重新运行：这时其他请求都被拒绝，它部署的仍是审批过的制品。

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
/// 制品与来源记录的名称。
const ARTIFACTS: [&str; 2] = ["github-pages", "site-provenance"];
/// 能够发布的提交都含有这个文件：构建要用的 action 与页脚的提交链接都不晚于它加入。
const WORKFLOW: &str = ".github/workflows/site-release.yml";
const USAGE: &str = "用法（由发布工作流调用）：\n\
    release-site plan --commit <提交> --rollback-to <记录编号> --reason <原因> --rebuild <true|false>\n\
    release-site begin --request <JSON> --digest <制品摘要>\n\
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
    /// 当时在基线之后被放弃的记录，最新的在前。线上也可能是它们的内容。
    abandoned: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Released {
    number: u64,
    identity: Identity,
    digest: String,
}

/// 工作流的运行 ID，以及这是它的第几次运行。
#[derive(Clone, Copy)]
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
    /// 工作流的运行 ID。
    run: u64,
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
    /// 没有改变线上内容。
    Failed,
    /// 结果不明，由维护者放弃。
    Abandoned,
    /// “部署中”，或没有能判断结果的状态。
    Unsettled,
}

struct Entry {
    deployment: u64,
    record: Record,
}

/// 线上是 `released` 的内容；有被放弃的记录时，也可能是其中一条的内容。
struct Current<'e> {
    /// 最近一条成功的记录。
    released: Option<&'e Record>,
    /// 在它之后被放弃的记录，最新的在前。
    abandoned: Vec<&'e Record>,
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
            Some("failure") => State::Failed,
            Some("error") => State::Abandoned,
            _ => State::Unsettled,
        })
    }

    /// 线上内容来自哪些记录。最近一条成功的记录之后若有结果不明的，拒绝一切请求。
    fn current<'e>(&self, entries: &'e [Entry]) -> Result<Current<'e>, String> {
        let mut current = Current {
            released: None,
            abandoned: Vec::new(),
        };
        for entry in entries {
            match self.state(entry.deployment)? {
                State::Succeeded => {
                    current.released = Some(&entry.record);
                    break;
                }
                State::Failed => {}
                State::Abandoned => current.abandoned.push(&entry.record),
                State::Unsettled => {
                    return Err(format!(
                        "发布记录 #{} 停在“部署中”。如果它的运行已经结束，结果就是不明的，请按 \
                         docs/guides/website-release.md 的最后一节处理：{}/actions/runs/{}",
                        entry.record.number,
                        self.url(),
                        entry.record.run
                    ));
                }
            }
        }
        Ok(current)
    }

    fn mark(&self, deployment: u64, state: &str, run: u64) -> Result<(), String> {
        let status = json!({
            "state": state,
            "log_url": format!("{}/actions/runs/{run}", self.url()),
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
    prebuilt: Option<(String, u64)>,
}

/// `head` 是 `main` 的当前提交，`contains` 判断后一个提交的历史是否包含前一个。
fn plan(
    ledger: &Ledger<'_>,
    inputs: Inputs,
    head: &str,
    contains: &dyn Fn(&str, &str) -> Result<bool, String>,
) -> Result<Plan, String> {
    let entries = ledger.entries()?;
    let Current {
        released: baseline,
        abandoned,
    } = ledger.current(&entries)?;
    let (action, identity, prebuilt) = match (inputs.rollback_to, inputs.reason) {
        (None, None) if !inputs.rebuild => {
            let commit = inputs.commit.unwrap_or_else(|| head.to_owned());
            for record in baseline.iter().chain(&abandoned) {
                let earlier = &record.request.identity.home.commit;
                if !contains(earlier, &commit)? {
                    return Err(format!(
                        "发布记录 #{} 的提交是 {earlier}，{commit} 不是它之后的提交；要回到较早的版本，\
                         请发起回退",
                        record.number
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
            let prebuilt = (!inputs.rebuild && retained(ledger, record.run)?)
                .then(|| (record.digest.clone(), record.run));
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
            abandoned: numbers(&abandoned),
        },
        prebuilt,
    })
}

fn numbers(records: &[&Record]) -> Vec<u64> {
    records.iter().map(|record| record.number).collect()
}

/// 原运行的制品与来源记录都还在保留期内。
fn retained(ledger: &Ledger<'_>, run: u64) -> Result<bool, String> {
    #[derive(Deserialize)]
    struct Artifact {
        name: String,
        expired: bool,
    }
    #[derive(Deserialize)]
    struct Artifacts {
        artifacts: Vec<Artifact>,
    }
    let path = format!("actions/runs/{run}/artifacts?per_page={PAGE}");
    let found: Artifacts = ledger.github().json(&path, "旧制品的清单")?;
    Ok(ARTIFACTS.iter().all(|name| {
        found
            .artifacts
            .iter()
            .any(|artifact| artifact.name == *name && !artifact.expired)
    }))
}

/// 写入“部署中”的记录，返回部署 ID 与记录。`request` 与 `digest` 是审批过的内容。
fn begin(
    ledger: &Ledger<'_>,
    request: Request,
    digest: String,
    run: Run,
    actor: String,
) -> Result<Entry, String> {
    if run.attempt != 1 {
        return Err("重新运行的请求不能发布，请重新发起".to_owned());
    }
    let approved_by = approver(ledger, run.id)?;
    let entries = ledger.entries()?;
    let Current {
        released,
        abandoned,
    } = ledger.current(&entries)?;
    let current = released.map(|record| record.number);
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
    // 被放弃的部署也可能已经生效。在那之前构建的请求没有与它的提交核对过先后。
    if numbers(&abandoned) != request.abandoned {
        return Err("构建之后有部署被放弃：这次请求已经过时，请重新发起".to_owned());
    }
    let record = Record {
        schema: SCHEMA,
        number: entries.first().map_or(1, |entry| entry.record.number + 1),
        request,
        digest,
        run: run.id,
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
    ledger.mark(created.id, "in_progress", run.id)?;
    Ok(Entry {
        deployment: created.id,
        record,
    })
}

/// 批准这次请求的人。GitHub 按整个运行返回审批，不注明属于第几次运行，因此只能用于第一次运行。
fn approver(ledger: &Ledger<'_>, run: u64) -> Result<String, String> {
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
    let path = format!("actions/runs/{run}/approvals");
    let approvals: Vec<Approval> = ledger.github().json(&path, "审批记录")?;
    approvals
        .into_iter()
        .find(|approval| {
            approval.state == "approved"
                && approval
                    .environments
                    .iter()
                    .any(|environment| environment.name == ENVIRONMENT)
        })
        .map(|approval| approval.user.login)
        .ok_or_else(|| format!("本次运行没有 `{ENVIRONMENT}` 环境的审批，请检查它是否设置了审批人"))
}

/// 部署 job 最近一次的结论：它属于第几次运行，以及核对与部署两步各自的结果。job 中途消失时为空。
struct Outcome<'a> {
    attempt: Option<u64>,
    checked: &'a str,
    deployed: &'a str,
}

/// 写入结果。不能确定线上内容时保留“部署中”，后续请求都会被拒绝，直到重新部署成功。
fn finish(
    ledger: &Ledger<'_>,
    deployment: u64,
    outcome: &Outcome<'_>,
    run: u64,
) -> Result<String, String> {
    let path = format!("deployments/{deployment}");
    let found: Deployment = ledger.github().json(&path, "发布记录")?;
    let Record {
        number, run: began, ..
    } = entry(found)?.record;
    if ledger.state(deployment)? != State::Unsettled {
        return Err(format!("发布记录 #{number} 已有结果，不再改动"));
    }
    if began != run {
        return Err(format!("发布记录 #{number} 不是由这次运行写入的"));
    }
    let (state, result) = match (outcome.attempt, outcome.checked, outcome.deployed) {
        (Some(_), "success", "success") => ("success", "成功"),
        // 部署没有开始，线上内容不变。重新运行时不能这样判断：以前的部署可能已经生效。
        (Some(1), _, "skipped") => ("failure", "失败，线上网站没有变化"),
        _ => {
            return Err(format!(
                "不能确定部署是否生效，发布记录 #{number} 保留“部署中”。请单独重新运行 `Deploy`"
            ));
        }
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
            check_release_support(&root, &plan.request.identity.home.commit)?;
            append_step_outputs(&outputs(&plan)?)?;
            append_step_summary(&summary(&plan, &ledger.url()))
        }
        "begin" => {
            let [request, digest] = values(rest, ["--request", "--digest"])?;
            let request = serde_json::from_str(request)
                .map_err(|error| format!("发布请求解析失败: {error}"))?;
            let run = Run {
                id: number_of("GITHUB_RUN_ID")?,
                attempt: number_of("GITHUB_RUN_ATTEMPT")?,
            };
            let actor = environment("GITHUB_ACTOR")?;
            let begun = begin(&ledger, request, digest.to_owned(), run, actor)?;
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
            let result = finish(
                &ledger,
                parse(record, "--record")?,
                &outcome,
                number_of("GITHUB_RUN_ID")?,
            )?;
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

/// 环境变量中的数字。
fn number_of(name: &str) -> Result<u64, String> {
    parse(&environment(name)?, name)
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

/// 构建 job 使用目标提交中的 action，太早的提交没有它们。
fn check_release_support(root: &Path, commit: &str) -> Result<(), String> {
    if git(root, &["ls-tree", "--name-only", commit, WORKFLOW])?.is_empty() {
        return Err(format!(
            "{commit} 还没有发布工作流 `{WORKFLOW}`，不能发布；请选择加入它之后的提交"
        ));
    }
    Ok(())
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
    let (digest, run) = plan
        .prebuilt
        .as_ref()
        .map_or_else(Default::default, |(digest, run)| {
            (digest.clone(), run.to_string())
        });
    Ok(format!(
        "commit={}\nidentity={}\nrequest={}\nprebuilt={digest}\nprebuilt_run={run}\n",
        plan.request.identity.home.commit,
        line(serde_json::to_string(&plan.request.identity))?,
        line(serde_json::to_string(&plan.request))?,
    ))
}

/// 供审批人核对的摘要。差异用两点比较，直接对照两个提交：三点比较从共同祖先算起，回退到祖先时是空的。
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
                "#{}，[查看差异]({repository}/compare/{}..{commit})",
                released.number, released.identity.home.commit
            )
        },
    );
    let abandoned = plan
        .request
        .abandoned
        .iter()
        .map(|number| format!("- 记录 #{number} 的部署结果不明，已放弃，线上也可能是它的内容\n"))
        .collect::<String>();
    format!(
        "## 网站发布请求\n\n- 操作：{action}\n- 源码提交：[{commit}]({repository}/commit/{commit})\n- 当前记录：{baseline}\n{abandoned}"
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

        fn begin(&self, plan: &Plan, run: u64) -> Result<Entry, String> {
            self.begin_attempt(
                plan,
                Run {
                    id: run,
                    attempt: 1,
                },
            )
        }

        fn begin_attempt(&self, plan: &Plan, run: Run) -> Result<Entry, String> {
            let digest = format!("digest-{}", plan.request.identity.home.commit);
            let actor = "a".to_owned();
            begin(&self.ledger(), plan.request.clone(), digest, run, actor)
        }

        /// 第一次运行的部署 job 留下的结论。
        fn finish(&self, entry: &Entry, outcome: (&str, &str), run: u64) -> Result<String, String> {
            self.finish_attempt(entry, Some(1), outcome, run)
        }

        fn finish_attempt(
            &self,
            entry: &Entry,
            attempt: Option<u64>,
            (checked, deployed): (&str, &str),
            run: u64,
        ) -> Result<String, String> {
            let outcome = Outcome {
                attempt,
                checked,
                deployed,
            };
            finish(&self.ledger(), entry.deployment, &outcome, run)
        }

        /// 从请求到成功的完整过程。
        fn publish(&self, inputs: Inputs, run: u64) -> Entry {
            let plan = self.plan(inputs).unwrap();
            let entry = self.begin(&plan, run).unwrap();
            self.finish(&entry, DEPLOYED, run).unwrap();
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
        let entry = github.begin(&newer, 12).unwrap();
        github.finish(&entry, DEPLOYED, 12).unwrap();
        refused(github.begin(&older, 11), "已经过时");
        assert_eq!(github.states().len(), 2);
    }

    #[test]
    fn an_old_request_is_refused_even_if_its_baseline_is_current_again() {
        let github = approving();
        let first = github.publish(release("1"), 10);
        let old = github.plan(release("2")).unwrap();
        let entry = github.begin(&old, 11).unwrap();
        github.finish(&entry, DEPLOYED, 11).unwrap();
        let back = github.publish(rollback(1), 12);
        assert_eq!(
            back.record.request.identity, first.record.request.identity,
            "回退后的身份与旧请求的基线相同"
        );
        refused(github.begin(&old, 11), "已经过时");
        // 只重新运行 `Record result`：旧记录已有结果，不能再改。
        refused(github.finish(&entry, REFUSED, 11), "已有结果");
        assert_eq!(github.states(), ["in_progress success"; 3]);
    }

    #[test]
    fn only_the_first_attempt_of_an_approved_run_can_publish() {
        let mut github = approving();
        let plan = github.plan(release("1")).unwrap();
        // GitHub 仍返回第一次运行的审批，记录也没有变化。
        let rerun = github.begin_attempt(&plan, Run { id: 10, attempt: 2 });
        refused(rerun, "请重新发起");
        for unapproved in [vec![], vec!["rejected"]] {
            github.approvals = unapproved;
            refused(github.begin(&plan, 10), "没有 `site-release`");
        }
        assert!(github.states().is_empty());
    }

    #[test]
    fn an_unsettled_record_blocks_every_request() {
        let github = approving();
        github.publish(release("1"), 10);
        let waiting = github.plan(release("2")).unwrap();
        let stuck = github.plan(release("3")).unwrap();
        let stuck = github.begin(&stuck, 12).unwrap();
        for unclear in [(CHECKED, "failure"), (CHECKED, "cancelled"), ("", "")] {
            refused(github.finish(&stuck, unclear, 12), "保留“部署中”");
        }
        // 部署 job 中途消失；或重新运行时没有开始部署，不能据此认定第一次没有生效。
        for (attempt, outcome) in [(None, ("", "")), (Some(2), REFUSED)] {
            let result = github.finish_attempt(&stuck, attempt, outcome, 12);
            refused(result, "保留“部署中”");
        }
        refused(github.begin(&waiting, 11), "停在“部署中”");
        for inputs in [release("4"), rollback(1)] {
            refused(github.plan(inputs), "停在“部署中”");
        }

        // 重新运行部署 job，再部署一次同一份制品。
        github
            .finish_attempt(&stuck, Some(3), DEPLOYED, 12)
            .unwrap();
        refused(github.begin(&waiting, 11), "已经过时");
        let next = github.publish(release("4"), 13);
        assert_eq!(next.record.request.baseline.unwrap().number, 2);
    }

    #[test]
    fn an_inactive_status_does_not_settle_a_record() {
        let github = approving();
        let plan = github.plan(release("1")).unwrap();
        let entry = github.begin(&plan, 10).unwrap();
        let ledger = github.ledger();
        ledger.mark(entry.deployment, "inactive", 10).unwrap();
        refused(github.plan(release("1")), "停在“部署中”");
    }

    /// 等待审批期间，另一次部署由维护者写入结果。返回等待的请求与那条记录。
    fn settled_while_waiting(github: &Fake, state: &str) -> (Plan, Entry) {
        let waiting = github.plan(release("2")).unwrap();
        let other = github.plan(release("3")).unwrap();
        let other = github.begin(&other, 12).unwrap();
        refused(
            github.finish(&other, (CHECKED, "cancelled"), 12),
            "保留“部署中”",
        );
        github.ledger().mark(other.deployment, state, 12).unwrap();
        // 之后重新运行部署 job，也不能再改动它。
        let late = github.finish_attempt(&other, Some(2), DEPLOYED, 12);
        refused(late, "已有结果");
        (waiting, other)
    }

    #[test]
    fn an_abandoned_deployment_may_be_online() {
        for released in [false, true] {
            let github = approving();
            if released {
                github.publish(release("1"), 10);
            }
            let (waiting, abandoned) = settled_while_waiting(&github, "error");
            let abandoned = abandoned.record.number;
            // 它可能已经生效：以前的请求作废，普通发布也不能早于它。
            refused(github.begin(&waiting, 11), "有部署被放弃");
            refused(github.plan(release("2")), "不是它之后的提交");
            refused(github.plan(rollback(abandoned)), "没有成功");

            let plan = github.plan(release("3")).unwrap();
            assert_eq!(plan.request.abandoned, [abandoned]);
            assert!(summary(&plan, "").contains(&format!("记录 #{abandoned} 的部署结果不明")));
            let next = github.begin(&plan, 13).unwrap();
            github.finish(&next, DEPLOYED, 13).unwrap();
            let baseline = next.record.request.baseline;
            assert_eq!(baseline.map(|record| record.number), released.then_some(1));

            // 重新发布成功后，线上内容又能确定。
            let after = github.publish(release("4"), 14).record.request;
            assert_eq!(after.baseline.unwrap().number, next.record.number);
            assert!(after.abandoned.is_empty());
        }
    }

    #[test]
    fn an_abandoned_deployment_can_be_followed_by_a_rollback() {
        let github = approving();
        github.publish(release("1"), 10);
        settled_while_waiting(&github, "error");
        let back = github.publish(rollback(1), 13);
        assert_eq!(back.record.request.identity.home.commit, "1");
        assert_eq!(back.record.request.abandoned, [2]);
    }

    #[test]
    fn a_failed_deployment_leaves_waiting_requests_valid() {
        let github = approving();
        github.publish(release("1"), 10);
        let (waiting, _) = settled_while_waiting(&github, "failure");
        let entry = github.begin(&waiting, 11).unwrap();
        assert_eq!(entry.record.number, 3);
    }

    #[test]
    fn a_record_without_a_status_is_unsettled() {
        let github = Fake {
            failing_write: Some(2),
            ..approving()
        };
        let plan = github.plan(release("1")).unwrap();
        refused(github.begin(&plan, 10), "无法写入");
        assert_eq!(github.states(), [""]);
        refused(github.plan(release("1")), "停在“部署中”");
    }

    #[test]
    fn a_refused_deployment_is_recorded_as_failed_and_keeps_the_current_site() {
        let github = approving();
        github.publish(release("1"), 10);
        let plan = github.plan(release("2")).unwrap();
        let entry = github.begin(&plan, 11).unwrap();
        github.finish(&entry, REFUSED, 11).unwrap();
        assert_eq!(github.states()[1], "in_progress failure");
        let next = github.publish(release("2"), 12);
        assert_eq!(next.record.number, 3);
        assert_eq!(next.record.request.baseline.unwrap().number, 1);
        refused(github.plan(rollback(2)), "没有成功");
    }

    #[test]
    fn a_result_that_was_not_written_can_be_written_later() {
        let github = Fake {
            failing_write: Some(3),
            ..approving()
        };
        let plan = github.plan(release("1")).unwrap();
        let entry = github.begin(&plan, 10).unwrap();
        refused(github.finish(&entry, DEPLOYED, 10), "无法写入");
        refused(github.finish(&entry, DEPLOYED, 11), "不是由这次运行写入");
        // 只重新运行 `Record result`，部署 job 的结论仍来自第一次运行。
        github.finish(&entry, DEPLOYED, 10).unwrap();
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
        let both = |expired| vec![("github-pages", expired), ("site-provenance", expired)];
        for (artifacts, reused) in [
            (both(false), true),
            (both(true), false),
            (both(false)[..1].to_vec(), false),
        ] {
            github.artifacts = artifacts;
            let plan = github.plan(rollback(1)).unwrap();
            assert_eq!(plan.request.identity.home.commit, "1");
            let expected = reused.then(|| ("digest-1".to_owned(), 10));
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
        let entry = github.begin(&plan, 10).unwrap();
        github.finish(&entry, DEPLOYED, 10).unwrap();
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
    fn the_summary_compares_the_current_commit_with_the_requested_one() {
        let github = approving();
        let summary = |inputs| summary(&github.plan(inputs).unwrap(), "https://x/o/r");
        assert!(summary(release("1")).contains("首次发布"));
        github.publish(release("1"), 10);
        assert!(summary(release("2")).contains("(https://x/o/r/compare/1..2)"));
        github.publish(release("2"), 11);
        assert!(summary(rollback(1)).contains("(https://x/o/r/compare/2..1)"));
    }

    #[test]
    fn commits_without_the_release_workflow_are_refused() {
        let root = workspace_root().unwrap();
        assert_eq!(check_release_support(&root, "HEAD"), Ok(()));
        // Git 内置的空目录树。
        let empty = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
        refused(check_release_support(&root, empty), "不能发布");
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
        assert_eq!(outputs.lines().count(), 5);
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
