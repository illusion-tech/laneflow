//! 保持 Cargo workspace 默认测试配置，由 nextest 精确选择执行范围。

use std::process::Command;

use super::{append_step_outputs, append_step_summary};

#[cfg(test)]
mod aggregator;
mod build;
mod groups;

pub(super) const EXCLUDED_PACKAGES: &[&str] =
    &["laneflow-urban-harness", "laneflow-urban-generator"];
pub(super) const ALL: &str = "*";
pub(super) const EMPTY: &str = "[]";
pub(super) const DEFAULT_FILTER: &str = "not (binary(corridor_traffic_smoke))";
// nextest 0.9.145 的 NO_TESTS_RUN，区别于测试、构建或过滤表达式失败。
const NO_TESTS_RUN: i32 = 4;

fn valid_package(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}

/// 计划里的默认测试包清单。按分组的固定顺序排列：各组回报的覆盖清单按组拼接后
/// 与它逐字相等。
pub(super) fn scope(full: bool, packages: &[String]) -> Result<String, String> {
    if full {
        Ok(ALL.to_owned())
    } else if packages.is_empty() {
        Ok(EMPTY.to_owned())
    } else {
        let names: Vec<&str> = packages.iter().map(String::as_str).collect();
        Ok(groups::canonical(&names)?.join(" "))
    }
}

fn filterset(scope: &str) -> Result<String, String> {
    if scope == ALL {
        return Ok(DEFAULT_FILTER.to_owned());
    }
    let mut terms = Vec::new();
    for name in scope.split(' ') {
        if !valid_package(name) || EXCLUDED_PACKAGES.contains(&name) {
            return Err(format!("默认测试收到无效包名：{name:?}"));
        }
        terms.push(format!("package(={name})"));
    }
    Ok(format!("({}) & {DEFAULT_FILTER}", terms.join(" | ")))
}

pub(super) fn workspace_args() -> Vec<String> {
    let mut args = vec!["--workspace".to_owned()];
    for name in EXCLUDED_PACKAGES {
        args.extend(["--exclude".to_owned(), (*name).to_owned()]);
    }
    args
}

fn nextest_args<'a>(filter: &'a str, build: &'a [String]) -> Vec<&'a str> {
    let mut args = vec!["nextest", "run", "--locked"];
    args.extend(build.iter().map(String::as_str));
    args.extend(["-E", filter, "--no-tests", "fail"]);
    args
}

fn nextest(scope: &str) -> Result<i32, String> {
    let filter = filterset(scope)?;
    let mut args = workspace_args();
    if scope != ALL {
        match build::select(scope, &args) {
            Ok(selection) => {
                eprintln!("{}", selection.summary);
                append_step_summary(&selection.summary)?;
                args = selection.args;
            }
            Err(reason) => {
                eprintln!("保留完整 workspace 构建：{reason}");
                append_step_summary(&format!(
                    "默认测试保留完整 workspace 构建。{}。",
                    reason.lines().next().unwrap_or_default()
                ))?;
            }
        }
    }
    eprintln!("workspace 默认测试的 Cargo 构建参数：{}", args.join(" "));
    eprintln!("workspace 默认测试的 nextest 过滤条件：{filter}");
    Command::new("cargo")
        .args(nextest_args(&filter, &args))
        .status()
        .map_err(|error| format!("无法运行 cargo nextest：{error}"))?
        .code()
        .ok_or_else(|| "cargo nextest 被中断".to_owned())
}

fn execute(scope: &str, mut run: impl FnMut(&str) -> Result<i32, String>) -> Result<&str, String> {
    let status = run(scope)?;
    if status == 0 {
        return Ok(scope);
    }
    if status == NO_TESTS_RUN && scope != ALL {
        eprintln!("选中的包没有可执行的默认测试，回退到完整 workspace 默认测试");
        let status = run(ALL)?;
        if status == 0 {
            return Ok(ALL);
        }
        return Err(format!(
            "全量回退的 workspace 默认测试失败，退出码 {status}"
        ));
    }
    Err(format!("workspace 默认测试失败，退出码 {status}"))
}

/// `run-workspace-tests <范围>`，或再加 `--group <分组名>` 只跑该组在本轮范围内的包。
fn parse_args(args: &[String]) -> Result<(&str, Option<&'static groups::Group>), String> {
    match args {
        [scope] => Ok((scope.as_str(), None)),
        [scope, flag, name] if flag == "--group" => Ok((scope.as_str(), Some(groups::find(name)?))),
        _ => Err(
            "run-workspace-tests 需要一个参数（* 或以空格分隔的包名），可以再加 --group 与分组名"
                .to_owned(),
        ),
    }
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (planned, group) = parse_args(args)?;
    let scope = match group {
        // 分组 job 只跑本组在本轮范围内的包；范围内没有本组的包时什么都不做，覆盖清单留空。
        Some(group) => {
            // 本组的全部包不论范围如何都写出去：汇总在没有计划回执的事件上拿它当覆盖的预期。
            if std::env::var_os("GITHUB_OUTPUT").is_some() {
                append_step_outputs(&group_packages_output(group))?;
            }
            let scope = groups::restrict(planned, group)?;
            if scope == EMPTY {
                append_step_summary(&format!(
                    "默认测试分组 `{}` 在本轮范围内没有包，未执行默认测试。",
                    group.name
                ))?;
                if std::env::var_os("GITHUB_OUTPUT").is_some() {
                    append_step_outputs("covered_packages=\n")?;
                }
                return Ok(());
            }
            scope
        }
        None => planned.to_owned(),
    };
    let executed = execute(&scope, nextest)?;
    if executed != scope {
        append_step_summary(&format!(
            "默认测试包 `{scope}` 未选中可执行测试，已改跑完整 workspace 默认测试并通过。"
        ))?;
    }
    // 只在 nextest 成功后发布本次已覆盖的责任，包括完整默认套件覆盖所选包的情况。
    if std::env::var_os("GITHUB_OUTPUT").is_some() {
        append_step_outputs(&format!("covered_packages={}\n", covered_packages(&scope)))?;
    }
    Ok(())
}

/// 覆盖清单的写法：完整范围写成全部默认测试包的固定顺序清单，不写 `*`，计划的回执
/// 用同一写法；其余照抄执行范围。
pub(super) fn covered_packages(scope: &str) -> String {
    if scope == ALL {
        groups::default_packages()
    } else {
        scope.to_owned()
    }
}

/// 分组 job 的另一份输出：本组在分组表里的全部包。没有计划回执的事件上范围是完整
/// workspace，汇总拿它与本组回报的覆盖清单逐字比较。
fn group_packages_output(group: &groups::Group) -> String {
    format!("group_packages={}\n", group.packages.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_target_selection_preserves_workspace_exclusions_and_test_filters() {
        let selected = filterset("laneflow-synth-harness xtask").unwrap();
        assert_eq!(
            selected,
            "(package(=laneflow-synth-harness) | package(=xtask)) & not (binary(corridor_traffic_smoke))"
        );
        let expected_prefix = [
            "nextest",
            "run",
            "--locked",
            "--workspace",
            "--exclude",
            "laneflow-urban-harness",
            "--exclude",
            "laneflow-urban-generator",
        ];
        let workspace = workspace_args();
        for filter in [DEFAULT_FILTER, selected.as_str()] {
            let args = nextest_args(filter, &workspace);
            assert_eq!(args[..expected_prefix.len()], expected_prefix);
            assert_eq!(
                args[expected_prefix.len()..],
                ["-E", filter, "--no-tests", "fail"]
            );
        }
        let narrowed = [
            "-p",
            "laneflow-synth-harness",
            "-p",
            "xtask",
            "--features",
            "sha2/default",
        ]
        .map(str::to_owned);
        let args = nextest_args(&selected, &narrowed);
        assert_eq!(&args[..3], ["nextest", "run", "--locked"]);
        assert_eq!(&args[3..9], narrowed);
        assert_eq!(&args[9..], ["-E", &selected, "--no-tests", "fail"]);
        for invalid in ["", EMPTY, "a) | all()", "x\nb", "laneflow-urban-harness"] {
            assert!(filterset(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn only_a_filtered_no_tests_exit_retries_the_full_complement() {
        let mut calls = Vec::new();
        let executed = execute("leaf", |scope| {
            calls.push(scope.to_owned());
            Ok(if calls.len() == 1 { NO_TESTS_RUN } else { 0 })
        })
        .unwrap();
        assert_eq!(executed, ALL);
        assert_eq!(calls, ["leaf", ALL]);
        let mut failed_calls = 0;
        assert!(
            execute("leaf", |_| {
                failed_calls += 1;
                Ok(100)
            })
            .is_err()
        );
        assert_eq!(failed_calls, 1);
        assert!(execute("leaf", |_| Ok(NO_TESTS_RUN)).is_err());
        let mut full_calls = 0;
        assert!(
            execute(ALL, |_| {
                full_calls += 1;
                Ok(NO_TESTS_RUN)
            })
            .is_err()
        );
        assert_eq!(full_calls, 1);
    }

    #[test]
    fn covered_packages_spells_the_full_scope_as_the_fixed_package_list() {
        let full = covered_packages(ALL);
        let names: Vec<&str> = full.split(' ').collect();
        assert_eq!(full, groups::default_packages());
        assert_eq!(
            names
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            names.len()
        );
        assert_eq!(names.first(), Some(&"laneflow-runtime"));
        assert_eq!(names.last(), Some(&"xtask"));
        assert!(!full.contains('*'));
        for scope in [EMPTY, "laneflow-runtime", "laneflow-synth-harness xtask"] {
            assert_eq!(covered_packages(scope), scope);
        }
    }

    #[test]
    fn the_group_flag_selects_one_named_group() {
        let args = |list: &[&str]| list.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let full = args(&["*"]);
        let (scope, group) = parse_args(&full).unwrap();
        assert_eq!((scope, group.is_none()), ("*", true));
        let narrowed = args(&["laneflow-runtime xtask", "--group", "compiler"]);
        let (scope, group) = parse_args(&narrowed).unwrap();
        assert_eq!(scope, "laneflow-runtime xtask");
        assert_eq!(group.map(|group| group.name), Some("compiler"));
        for bad in [
            args(&[]),
            args(&["*", "--group"]),
            args(&["*", "--group", "compiler", "--group", "rest"]),
            args(&["*", "--groups", "compiler"]),
            args(&["*", "--group", "nope"]),
            args(&["*", "--group", ""]),
            args(&["*", "--group", "Runtime"]),
            args(&["*", "--group", "laneflow-urban-harness"]),
        ] {
            assert!(parse_args(&bad).is_err(), "{bad:?}");
        }
    }

    /// 分组 job 写出的全部包：是分组表里这一组的包，也正是完整范围下这一组会回报的
    /// 覆盖清单。汇总在没有计划回执的事件上比较的就是这两样。
    #[test]
    fn a_group_reports_its_whole_table_entry_as_the_expected_coverage() {
        let mut all = Vec::new();
        for group in groups::GROUPS {
            assert_eq!(
                group_packages_output(group),
                format!("group_packages={}\n", group.packages.join(" "))
            );
            assert_eq!(
                group_packages_output(group),
                format!(
                    "group_packages={}\n",
                    covered_packages(&groups::restrict(ALL, group).unwrap())
                )
            );
            all.extend(group.packages.iter().copied());
        }
        assert_eq!(all.join(" "), groups::default_packages());
    }
}
