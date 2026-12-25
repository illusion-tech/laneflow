//! `Rust checks` 汇总对四个默认测试分组的逐组核对。核对写在 ci.yml 的表达式里，这里读
//! 真实的 ci.yml，按位置核对每一段，并配拒绝用例：少核对一组、位置错开、把「两边都没有
//! 清单」当成相同，都要被报出。
//!
//! 汇总第一步（`Verify required Rust jobs`）各段的取值规则：
//! - 前十一段是各 job 的结论；
//! - 接下来四段是四个分组各自的测试步骤结论。范围里有包时必须是 success，范围是空集时是
//!   skipped。只看 job 结论时，job 成功而测试步骤被跳过发现不了；
//! - 再下来四段只在没有 PR 计划、范围是完整 workspace 的事件上出现（push、merge_group、
//!   定时、手工）：逐组核对本组回报的覆盖清单与本组的全部包逐字相同。PR 上覆盖得全不全
//!   由第二步负责：四组拼起来的清单必须与计划的回执逐字相同。
//!
//! `HAS_SCOPE` 必须与分组 job 测试步骤的条件同真同假，否则要么把应当执行的组放过，要么把
//! 合法的跳过拦下。步骤的条件是 `WORKSPACE_PACKAGES` 非空且不是 `[]`；这个变量在 PR 上
//! 就是计划给出的清单，其余事件是判到 Rust 改动时的 `*`，否则是 `[]`。两种事件分开看，
//! 每一种下两个条件都由同一个输出决定。

use std::path::Path;

/// 四个分组 job 的键，顺序与 xtask 的分组表相同：汇总的段与拼接的顺序都按它。
const GROUP_JOBS: [&str; 4] = [
    "rust-tests-runtime",
    "rust-tests-converter",
    "rust-tests-compiler",
    "rust-tests-rest",
];

/// 首页演示应当执行的条件，汇总的 HAS_WEB_DEMO 与 job 的 RUN_WEB_DEMO 都是它。合并队列上
/// 没有计划回执可比，两边一起漏跑时只有这里能发现。
const WEB_DEMO_SCOPE: &str = "(github.event_name != 'pull_request' && needs.changes.outputs.rust == 'true') || \
     (github.event_name == 'pull_request' && needs.pr-plan.outputs.web_demo == 'true')";
/// 网站检查应当执行的条件，汇总的 HAS_SITE 与 job 的 RUN_SITE 都是它。
const SITE_SCOPE: &str = "(github.event_name != 'pull_request' && \
     (needs.changes.outputs.rust == 'true' || needs.changes.outputs.site == 'true')) || \
     (github.event_name == 'pull_request' && needs.pr-plan.outputs.site == 'true')";
/// `Rust checks` 里与分组有关的四段文本。汇总的段靠它们取值，改了任何一个都要重新核对
/// 上面写的取值规则。
const HAS_SCOPE: &str = "(github.event_name != 'pull_request' && needs.changes.outputs.rust == 'true') || \
     (github.event_name == 'pull_request' && needs.pr-plan.outputs.workspace_packages != '' && \
     needs.pr-plan.outputs.workspace_packages != '[]')";
const FULL_COVERAGE: &str =
    "github.event_name != 'pull_request' && needs.changes.outputs.rust == 'true'";
const WORKSPACE_PACKAGES: &str = "(github.event_name != 'pull_request' && \
     (needs.changes.outputs.rust == 'true' && '*' || '[]')) || needs.pr-plan.outputs.workspace_packages";
const STEP_CONDITION: &str = "env.WORKSPACE_PACKAGES != '' && env.WORKSPACE_PACKAGES != '[]'";
const GROUP_PACKAGES_OUTPUT: &str =
    "group_packages: ${{ steps.workspace_tests.outputs.group_packages }}";

fn read() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/ci.yml");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("读不到 ci.yml：{error}"))
}

/// 把连续的空白收成一个空格。
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_job_key(line: &str) -> bool {
    line.strip_prefix("  ").is_some_and(|rest| {
        !rest.starts_with(' ')
            && rest.ends_with(':')
            && rest
                .trim_end_matches(':')
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

/// 一个 job 的文本：从它的键到下一个 job 键。
fn job_block(ci: &str, key: &str) -> Result<String, String> {
    let lines: Vec<&str> = ci.lines().collect();
    let start = lines
        .iter()
        .position(|line| *line == format!("  {key}:"))
        .ok_or_else(|| format!("ci.yml 里没有 job `{key}`"))?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, line)| is_job_key(line))
        .map_or(lines.len(), |(index, _)| index);
    Ok(lines[start..end].join("\n"))
}

/// 一段折叠标量（`键: >-`，续行缩进更深）的文本：折行处是一个空格，首尾空白去掉。
/// 折行都落在表达式内部，表达式里的换行与缩进不改变它的值。
fn folded(block: &str, key: &str) -> Result<String, String> {
    let prefix = format!("{key}: >-");
    let lines: Vec<&str> = block.lines().collect();
    let (start, indent, first) = lines
        .iter()
        .enumerate()
        .find_map(|(index, line)| {
            let trimmed = line.trim_start();
            trimmed
                .strip_prefix(&prefix)
                .map(|rest| (index, line.len() - trimmed.len(), rest))
        })
        .ok_or_else(|| format!("没有 `{key}: >-`"))?;
    let mut parts = vec![first.trim()];
    for line in &lines[start + 1..] {
        if line.len() - line.trim_start().len() <= indent {
            break;
        }
        parts.push(line.trim());
    }
    Ok(parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" "))
}

/// 把文本里的每个 `${{ … }}` 换成记号 `@序号@`，返回骨架与各表达式（空白已收拢）。
fn skeleton(text: &str) -> (String, Vec<String>) {
    let mut rest = text;
    let mut frame = String::new();
    let mut blocks = Vec::new();
    while let Some(at) = rest.find("${{") {
        frame.push_str(&rest[..at]);
        let after = &rest[at + 3..];
        let end = after
            .find("}}")
            .unwrap_or_else(|| panic!("表达式没有闭合：{after}"));
        blocks.push(squeeze(&after[..end]));
        frame.push_str(&format!("@{}@", blocks.len() - 1));
        rest = &after[end + 2..];
    }
    frame.push_str(rest);
    (frame, blocks)
}

/// 本组覆盖清单与本组全部包的核对：两份清单相等，且全部包的清单本身在。
fn comparison(job: &str) -> String {
    format!(
        "(needs.{job}.outputs.covered_packages == needs.{job}.outputs.group_packages && \
         needs.{job}.outputs.group_packages != '')"
    )
}

/// 删掉包含 `needle` 的那个 `${{ … }}`，连同它前面的分隔符 `/`。
fn drop_expression(ci: &str, needle: &str) -> String {
    let at = ci
        .find(needle)
        .unwrap_or_else(|| panic!("ci.yml 里找不到 {needle}"));
    let mut start = ci[..at]
        .rfind("${{")
        .unwrap_or_else(|| panic!("{needle} 不在表达式里"));
    let end = at
        + ci[at..]
            .find("}}")
            .unwrap_or_else(|| panic!("{needle} 所在的表达式没有闭合"))
        + 2;
    if ci[..start].ends_with('/') {
        start -= 1;
    }
    format!("{}{}", &ci[..start], &ci[end..])
}

fn note(failures: &mut Vec<String>, ok: bool, message: String) {
    if !ok {
        failures.push(message);
    }
}

fn one<T>(result: Result<T, String>) -> Result<T, Vec<String>> {
    result.map_err(|message| vec![message])
}

/// 核对汇总与分组 job 的现行文本，不合格的项全部返回。
fn check(ci: &str) -> Result<(), Vec<String>> {
    let rust = one(job_block(ci, "rust"))?;
    let runtime = one(job_block(ci, GROUP_JOBS[0]))?;
    let mut failures = Vec::new();

    // 汇总要读到四个分组 job 的输出，它们必须都在前置里。
    let needs = one(rust
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("needs: ["))
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| "`Rust checks` 没有 needs 清单".to_owned()))?;
    let needs: Vec<&str> = needs.split(',').map(str::trim).collect();
    for job in GROUP_JOBS {
        note(
            &mut failures,
            needs.contains(&job),
            format!("`Rust checks` 的前置里没有 `{job}`，读不到它的输出"),
        );
    }

    // 两个定义都在 job 级：步骤的 env 里引用不到同级的键。
    for (name, expected) in [
        ("HAS_SCOPE", HAS_SCOPE),
        ("FULL_COVERAGE", FULL_COVERAGE),
        ("HAS_WEB_DEMO", WEB_DEMO_SCOPE),
        ("HAS_SITE", SITE_SCOPE),
    ] {
        let defined = rust.lines().find_map(|line| {
            line.strip_prefix("      NAME: ${{".replace("NAME", name).as_str())
                .and_then(|rest| rest.strip_suffix("}}"))
        });
        note(
            &mut failures,
            defined.is_some_and(|text| squeeze(text) == squeeze(expected)),
            format!(
                "`{name}` 应定义在 job 级，值为 `{}`；现在是 {:?}",
                squeeze(expected),
                defined.map(squeeze)
            ),
        );
    }

    let web_demo = one(job_block(ci, "web-demo"))?;
    let (frame, scope) = skeleton(&one(folded(&web_demo, "RUN_WEB_DEMO"))?);
    note(
        &mut failures,
        frame == "@0@" && scope.as_slice() == [squeeze(WEB_DEMO_SCOPE).as_str()],
        format!("首页演示 job 的 RUN_WEB_DEMO 应与 HAS_WEB_DEMO 相同；现在是 `{scope:?}`"),
    );

    let site = one(job_block(ci, "site"))?;
    let (frame, scope) = skeleton(&one(folded(&site, "RUN_SITE"))?);
    note(
        &mut failures,
        frame == "@0@" && scope.as_slice() == [squeeze(SITE_SCOPE).as_str()],
        format!("网站 job 的 RUN_SITE 应与 HAS_SITE 相同；现在是 `{scope:?}`"),
    );

    // HAS_SCOPE 与测试步骤的条件同不同真同假，取决于下面两段文本：步骤的条件，以及
    // WORKSPACE_PACKAGES 在两种事件下各取什么。
    let (scope_frame, scope) = skeleton(&one(folded(&runtime, "WORKSPACE_PACKAGES"))?);
    note(
        &mut failures,
        // 整个值就是一个表达式（骨架只剩它的记号），内容与预期逐字相同。
        scope_frame == "@0@" && scope.as_slice() == [squeeze(WORKSPACE_PACKAGES).as_str()],
        format!(
            "分组 job 的 WORKSPACE_PACKAGES 应为 `{}`；现在是 `{scope:?}`",
            squeeze(WORKSPACE_PACKAGES)
        ),
    );
    let condition = one(runtime
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("if: &rust-workspace-tests "))
        .ok_or_else(|| "分组 job 的测试步骤没有用锚点 `rust-workspace-tests` 写条件".to_owned()))?;
    note(
        &mut failures,
        squeeze(condition) == STEP_CONDITION,
        format!("分组 job 测试步骤的条件应为 `{STEP_CONDITION}`；现在是 `{condition}`"),
    );
    for job in GROUP_JOBS {
        let block = one(job_block(ci, job))?;
        // 测试步骤的条件只有 runtime 组写锚点，其余三组是它的别名。
        let condition = if job == GROUP_JOBS[0] {
            block.contains("if: &rust-workspace-tests ")
        } else {
            block
                .lines()
                .any(|line| line.trim() == "if: *rust-workspace-tests")
        };
        note(
            &mut failures,
            condition,
            format!("`{job}` 的测试步骤没有沿用共用的条件"),
        );
        // 输出清单同理：全部包的清单写在共用的那份里，其余三组整份引用它。
        let outputs = block.contains(GROUP_PACKAGES_OUTPUT)
            || block
                .lines()
                .any(|line| line.trim() == "outputs: *rust-test-outputs");
        note(
            &mut failures,
            outputs,
            format!("`{job}` 没有输出共用的那份清单，读不到 `group_packages`"),
        );
    }
    // 汇总的段按分组表的顺序排，每个 job 跑的组名要与它在这个顺序里的位置对应。
    for (index, job) in GROUP_JOBS.iter().enumerate() {
        let block = one(job_block(ci, job))?;
        let group = format!("--group {}", super::groups::GROUPS[index].name);
        note(
            &mut failures,
            block.contains(&group),
            format!(
                "`{job}` 按 `{}` 运行，与它在汇总里的位置不对应",
                group.trim()
            ),
        );
    }

    let (expected, e) = skeleton(&one(folded(&rust, "EXPECTED"))?);
    let (observed, o) = skeleton(&one(folded(&rust, "OBSERVED"))?);
    note(
        &mut failures,
        expected
            == "success/@0@/success/success/success/success/@1@/success/success/success/success/@2@/@3@/@4@@5@@6@",
        format!(
            "期望值的段与表达式的位置应是 `success/事件/四组 success/特性/四段 success/步骤结论/首页演示/网站`；现在是 `{expected}`"
        ),
    );
    note(
        &mut failures,
        observed
            == "@0@/@1@/@2@/@3@/@4@/@5@/@6@/@7@/@8@/@9@/@10@/@11@/@12@/@13@/@14@/@15@/@16@@17@@18@",
        format!(
            "观测值的段与表达式的位置应是 `十一个 job 结论/六个步骤结论/覆盖核对`；现在是 `{observed}`"
        ),
    );
    if e.len() != 7 || o.len() != 19 {
        return Err(failures);
    }
    note(
        &mut failures,
        e[0] == "github.event_name == 'pull_request' && 'success' || 'skipped'",
        format!("第二段（PR 计划）的期望：{}", e[0]),
    );
    note(
        &mut failures,
        e[2] == "env.HAS_SCOPE == 'true' && 'success/success/success/success' || \
                 'skipped/skipped/skipped/skipped'",
        format!("四个步骤结论的期望：{}", e[2]),
    );
    note(
        &mut failures,
        e[3] == "env.HAS_WEB_DEMO == 'true' && 'success' || 'skipped'",
        format!("首页演示步骤结论的期望：{}", e[3]),
    );
    note(
        &mut failures,
        e[4] == "env.HAS_SITE == 'true' && 'success' || 'skipped'",
        format!("网站步骤结论的期望：{}", e[4]),
    );
    note(
        &mut failures,
        e[5] == "env.FULL_COVERAGE == 'true' && '/true/true/true/true' || ''",
        format!("覆盖核对的期望：{}", e[5]),
    );
    let mut results = vec!["changes", "pr-plan"];
    results.extend(GROUP_JOBS);
    results.extend([
        "rust-features",
        "format-derived",
        "rust-lints",
        "web-demo",
        "site",
    ]);
    for (index, job) in results.iter().enumerate() {
        note(
            &mut failures,
            o[index] == format!("needs.{job}.result"),
            format!(
                "第 {} 段应是 `{job}` 的结论；现在是 {}",
                index + 1,
                o[index]
            ),
        );
    }
    for (index, job) in GROUP_JOBS.iter().enumerate() {
        note(
            &mut failures,
            o[11 + index] == format!("needs.{job}.outputs.workspace_tests"),
            format!(
                "第 {} 段应是 `{job}` 的测试步骤结论；现在是 {}",
                index + 12,
                o[11 + index]
            ),
        );
    }
    note(
        &mut failures,
        o[15] == "needs.web-demo.outputs.web_demo",
        format!("第 16 段应是首页演示核对步骤的结论；现在是 {}", o[15]),
    );
    note(
        &mut failures,
        o[16] == "needs.site.outputs.site",
        format!("第 17 段应是网站核对步骤的结论；现在是 {}", o[16]),
    );
    let comparisons = GROUP_JOBS
        .iter()
        .map(|job| comparison(job))
        .collect::<Vec<_>>()
        .join(", ");
    note(
        &mut failures,
        o[17]
            == format!(
                "env.FULL_COVERAGE == 'true' && format('/{{0}}/{{1}}/{{2}}/{{3}}', {comparisons}) || ''"
            ),
        format!("覆盖核对：{}", o[17]),
    );
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

#[test]
fn the_aggregator_checks_every_group_step_by_step() {
    if let Err(failures) = check(&read()) {
        panic!("汇总对四个分组的核对不符：\n{}", failures.join("\n"));
    }
}

#[test]
fn a_dropped_or_misplaced_group_check_is_reported() {
    let real = read();
    let converter = job_block(&real, "rust-tests-converter").unwrap();
    let step_expectation = "env.HAS_SCOPE == 'true' && 'success/success/success/success' || \
                            'skipped/skipped/skipped/skipped'";
    let cases = [
        (
            "少核对 compiler 组的测试步骤结论",
            drop_expression(
                &real,
                "needs.rust-tests-compiler.outputs.workspace_tests }}",
            ),
        ),
        (
            "期望值里四个组的步骤结论只写三个",
            real.replace(
                "'success/success/success/success' ||",
                "'success/success/success' ||",
            ),
        ),
        (
            "范围里有包时也接受步骤被跳过",
            real.replace(step_expectation, "'skipped/skipped/skipped/skipped'"),
        ),
        (
            "范围是空集时也要求步骤执行",
            real.replace(step_expectation, "'success/success/success/success'"),
        ),
        (
            "HAS_SCOPE 丢掉没有计划的事件",
            real.replacen(
                "(github.event_name != 'pull_request' && needs.changes.outputs.rust == 'true') || \
                 (github.event_name",
                "(github.event_name",
                1,
            ),
        ),
        (
            "HAS_SCOPE 不排除空清单",
            real.replacen(
                " && needs.pr-plan.outputs.workspace_packages != '[]'",
                "",
                1,
            ),
        ),
        (
            "HAS_SCOPE 没有定义在 job 级",
            real.replacen("      HAS_SCOPE: ${{", "      # HAS_SCOPE: ${{", 1),
        ),
        (
            "覆盖核对少一组",
            real.replace(
                "needs.rust-tests-rest.outputs.covered_packages == \
                 needs.rust-tests-rest.outputs.group_packages",
                "true",
            ),
        ),
        (
            "两边都没有清单也算相同",
            real.replace(
                " && needs.rust-tests-converter.outputs.group_packages != ''",
                "",
            ),
        ),
        (
            "覆盖清单拿自己比自己",
            real.replacen(
                "needs.rust-tests-compiler.outputs.covered_packages == \
                 needs.rust-tests-compiler.outputs.group_packages &&",
                "needs.rust-tests-compiler.outputs.covered_packages == \
                 needs.rust-tests-compiler.outputs.covered_packages &&",
                1,
            ),
        ),
        (
            "一组拿另一组的清单比",
            real.replacen(
                "needs.rust-tests-runtime.outputs.covered_packages == \
                 needs.rust-tests-runtime.outputs.group_packages &&",
                "needs.rust-tests-runtime.outputs.covered_packages == \
                 needs.rust-tests-rest.outputs.group_packages &&",
                1,
            ),
        ),
        (
            "覆盖核对改到 PR 上也做",
            real.replacen(
                "env.FULL_COVERAGE == 'true' && format(",
                "env.HAS_SCOPE == 'true' && format(",
                1,
            ),
        ),
        (
            "不核对首页演示的步骤结论",
            drop_expression(&real, "needs.web-demo.outputs.web_demo }}/${{"),
        ),
        (
            "不核对网站的步骤结论",
            drop_expression(&real, "needs.site.outputs.site }}${{"),
        ),
        (
            "网站 job 在合并队列上只看 rust 过滤器",
            real.replacen(
                "             (needs.changes.outputs.rust == 'true' || needs.changes.outputs.site == 'true')) ||\n",
                "             needs.changes.outputs.rust == 'true') ||\n",
                1,
            ),
        ),
        (
            "首页演示 job 在没有计划的事件上不执行",
            real.replacen(
                "${{ (github.event_name != 'pull_request' && needs.changes.outputs.rust == 'true') ||\n",
                "${{ false ||\n",
                1,
            ),
        ),
        (
            "HAS_WEB_DEMO 丢掉没有计划的事件",
            real.replacen(
                "HAS_WEB_DEMO: ${{ (github.event_name != 'pull_request' && \
                 needs.changes.outputs.rust == 'true') || ",
                "HAS_WEB_DEMO: ${{ ",
                1,
            ),
        ),
        (
            "前十一段少一段，后面跟着错位",
            drop_expression(&real, "needs.rust-lints.result"),
        ),
        (
            "期望值少一段 success",
            real.replacen(
                "}}/success/success/success/success/${{ env.HAS_SCOPE",
                "}}/success/success/success/${{ env.HAS_SCOPE",
                1,
            ),
        ),
        (
            "分组 job 不输出本组的全部包",
            real.replacen(GROUP_PACKAGES_OUTPUT, "", 1),
        ),
        (
            "汇总的前置少一个分组 job",
            real.replacen(
                "rust-tests-compiler, rust-tests-rest, rust-features",
                "rust-tests-compiler, rust-features",
                1,
            ),
        ),
        (
            "测试步骤的条件变了，与 HAS_SCOPE 不再同真同假",
            real.replacen(
                "if: &rust-workspace-tests env.WORKSPACE_PACKAGES != '' && \
                 env.WORKSPACE_PACKAGES != '[]'",
                "if: &rust-workspace-tests env.WORKSPACE_PACKAGES != ''",
                1,
            ),
        ),
        (
            "一个分组 job 改用自己的输出清单",
            real.replacen(
                &converter,
                &converter.replace("outputs: *rust-test-outputs", "outputs: {}"),
                1,
            ),
        ),
        (
            "两个分组 job 的组名对调",
            real.replace("--group runtime", "--group swapped")
                .replace("--group converter", "--group runtime")
                .replace("--group swapped", "--group converter"),
        ),
    ];
    for (label, mutated) in cases {
        assert_ne!(mutated, real, "{label}：用例自身失败，替换没有生效");
        assert!(check(&mutated).is_err(), "{label}：改坏之后没有被报出");
    }
}

/// 同形的通过用例：只动注释和表达式内部的折行，各段的值都不变。
#[test]
fn comments_and_reflow_inside_expressions_still_pass() {
    let real = read();
    let reflowed = real.replacen(
        "}}/success/success/success/success/${{ env.HAS_SCOPE == 'true' && 'success/success/success/success'",
        "}}/success/success/success/success/${{\n              env.HAS_SCOPE == 'true' && 'success/success/success/success'",
        1,
    );
    let commented = reflowed.replacen(
        "      FULL_COVERAGE: ${{",
        "      # 说明：范围是完整 workspace 时逐组核对覆盖清单。\n      FULL_COVERAGE: ${{",
        1,
    );
    assert_ne!(reflowed, real);
    assert_ne!(commented, reflowed);
    if let Err(failures) = check(&reflowed) {
        panic!("折行之后不符：{failures:?}");
    }
    if let Err(failures) = check(&commented) {
        panic!("加注释之后不符：{failures:?}");
    }
}
