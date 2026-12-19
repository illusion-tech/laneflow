//! 已核实独立的 workflow（合同 §6 的「workflow 自身」按字面落实，#1802）。
//!
//! 注册表 `[triggers].independent_workflows` 里的文件被普通修改时，不改变 CI 的
//! Rust 检查怎么跑，归类时判为不适用；新增、删除、改名、复制与没有状态证据的
//! 路径清单都不豁免。其余 workflow 仍由 `triggers.full` 的 `.github/workflows/**`
//! 兜底全量，包括以后新增或改名的。本模块守住清单的边界：条目只能是从全量
//! 触发器里摘出来的字面路径，CI workflow 自身不得入列，`full` 必须继续兜住
//! workflow 目录与 composite action 目录。ci.yml 的路径门与清单一致、排除只认
//! 普通修改、ci.yml 的本地调用闭包（经 workflow 与 composite action，两种同提交
//! 写法都算）里没有清单内的 workflow，可达的本地依赖都落在被覆盖的目录里，
//! 由本模块的测试逐项核对。

pub(super) const WORKFLOWS: &str = ".github/workflows/";
pub(super) const CI_WORKFLOW: &str = ".github/workflows/ci.yml";

/// 没有列出的 workflow 与 composite action：必须仍被某个全量触发器兜住。
pub(super) const UNLISTED_PROBES: [&str; 2] = [
    ".github/workflows/__unlisted__.yml",
    ".github/actions/__unlisted__/action.yml",
];

/// 清单条目不合格的原因；合格返回 `None`。
pub(super) fn entry_error(entry: &str) -> Option<&'static str> {
    let Some(name) = entry.strip_prefix(WORKFLOWS) else {
        return Some("不是 .github/workflows/ 下的文件");
    };
    if entry == CI_WORKFLOW {
        return Some("是 CI workflow 自身，必须全量");
    }
    if entry.contains(['*', '?', '[', ']', '{', '}', '!', '\\'])
        || entry.contains("//")
        || entry.ends_with('/')
    {
        return Some("只能是字面路径，不含通配符");
    }
    let is_file = !name.is_empty()
        && !name.starts_with('.')
        && !name.contains('/')
        && [".yml", ".yaml"]
            .iter()
            .any(|suffix| name.ends_with(suffix) && name.len() > suffix.len());
    (!is_file).then_some("须指向 .github/workflows/ 目录里的一个 .yml 或 .yaml 文件")
}

/// 没有被任何全量触发器兜住的探针。不为空说明 `triggers.full` 不再兜底 workflow
/// 或 composite action 目录，未列出的变化会落成不跑。
pub(super) fn uncovered_probes(full: &[String]) -> Vec<&'static str> {
    UNLISTED_PROBES
        .into_iter()
        .filter(|probe| !full.iter().any(|pattern| super::glob_match(pattern, probe)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use super::super::{REGISTRY_TOML, Registry, glob_match};
    use super::*;

    const LISTED: [&str; 5] = [
        ".github/workflows/codeql.yml",
        ".github/workflows/evidence.yml",
        ".github/workflows/lust-baseline.yml",
        ".github/workflows/portable-exact-bytes.yml",
        ".github/workflows/schema-codegen.yml",
    ];
    const SAME_REPO: &str = "illusion-tech/laneflow";
    /// 同一个仓库、大小写不同：GitHub 的仓主名与仓名不区分大小写。
    const SAME_REPO_DIFFERENT_CASE: &str = "Illusion-Tech/LaneFlow";
    /// dorny 认得的变更状态（`src/file.ts` 的 `ChangeStatus`），加上 GitHub 在超大
    /// PR 上直接给出的 `changed`、`unchanged`。
    const STATUSES: [&str; 8] = [
        "added",
        "copied",
        "deleted",
        "modified",
        "renamed",
        "unmerged",
        "changed",
        "unchanged",
    ];

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    fn read(relative: &str) -> String {
        std::fs::read_to_string(repo_root().join(relative))
            .unwrap_or_else(|error| panic!("读不到 {relative}：{error}"))
    }

    /// 本仓库的 `owner/repo`（小写）。runner 上取 `GITHUB_REPOSITORY`，本地取
    /// `origin` 地址；都取不出干净的两段时返回 `None`，调用方按「取不到仓名」
    /// 保守处理。
    fn same_repo_slug() -> Option<String> {
        std::env::var("GITHUB_REPOSITORY")
            .ok()
            .and_then(|slug| slug_of(&slug))
            .or_else(|| {
                let output = std::process::Command::new("git")
                    .current_dir(repo_root())
                    .args(["config", "--get", "remote.origin.url"])
                    .output()
                    .ok()?;
                slug_of(&String::from_utf8(output.stdout).ok()?)
            })
    }

    /// GitHub 的仓主名与仓名：字母或数字开头，只含字母、数字、`.`、`-`、`_`。
    fn is_name(name: &str) -> bool {
        !name.is_empty()
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    }

    /// 从远端地址或 `owner/repo` 取小写的 `owner/repo`。认三种写法：
    /// `https://[用户名或令牌@]host[:端口]/owner/repo[.git]`、
    /// `ssh://[用户@]host[:端口]/owner/repo[.git]`、`[用户@]host:owner/repo[.git]`
    /// （SCP 形，host 可以是 SSH 别名）。scheme、用户名、host 都不进 owner。
    /// 取不出干净的两段就返回 `None`：本地路径、多出的路径段、带非法字符的
    /// 都算。
    fn slug_of(url: &str) -> Option<String> {
        let trimmed = url.trim().trim_end_matches('/');
        // 末尾的 `.git`（不分大小写）不算仓名的一部分。
        let tail = trimmed.get(trimmed.len().saturating_sub(4)..);
        let trimmed = match (tail, trimmed.get(..trimmed.len().saturating_sub(4))) {
            (Some(tail), Some(stem)) if tail.eq_ignore_ascii_case(".git") => stem,
            _ => trimmed,
        };
        let trimmed = trimmed.trim_end_matches('/');
        let path = if let Some((_, after_scheme)) = trimmed.split_once("://") {
            after_scheme.split_once('/')?.1
        } else if let Some((host, after_host)) = trimmed.split_once(':') {
            // SCP 形的 host 里没有斜杠。
            if host.contains('/') {
                return None;
            }
            after_host
        } else {
            trimmed
        };
        let (owner, repo) = path.split_once('/')?;
        (is_name(owner) && is_name(repo)).then(|| {
            format!(
                "{}/{}",
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase()
            )
        })
    }

    /// 清单里追加一个条目后的注册表文本。
    fn registry_with(entry: &str) -> String {
        REGISTRY_TOML.replacen(
            "independent_workflows = [\n",
            &format!("independent_workflows = [\n    {entry},\n"),
            1,
        )
    }

    #[test]
    fn registry_list_is_valid_and_names_existing_files() {
        let registry = Registry::parse(REGISTRY_TOML).expect("内置注册表须可解析");
        let listed: Vec<&str> = registry
            .independent_workflows
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(listed, LISTED);
        for entry in &registry.independent_workflows {
            assert!(
                repo_root().join(entry).is_file(),
                "清单里的文件须存在：{entry}"
            );
        }
        assert_eq!(uncovered_probes(&registry.full), Vec::<&str>::new());
    }

    #[test]
    fn registry_rejects_invalid_entries_and_a_full_list_that_stops_covering() {
        let without = |line: &str| REGISTRY_TOML.replace(&format!("{line},\n"), "");
        let cases = [
            (
                "full 不再兜住 workflow 目录",
                without("\".github/workflows/**\""),
                "__unlisted__.yml",
            ),
            (
                "full 不再兜住 composite action 目录",
                without("\".github/actions/**\""),
                "__unlisted__",
            ),
            (
                "通配符",
                registry_with("\".github/workflows/*.yml\""),
                "字面路径",
            ),
            (
                "目录外的路径",
                registry_with("\"docs/x.md\""),
                "不是 .github/workflows/",
            ),
            (
                "CI workflow 自身",
                registry_with("\".github/workflows/ci.yml\""),
                "CI workflow 自身",
            ),
            (
                "重复条目",
                registry_with("\".github/workflows/codeql.yml\""),
                "重复",
            ),
            (
                "子目录",
                registry_with("\".github/workflows/a/b.yml\""),
                "一个 .yml",
            ),
            ("空条目", registry_with("\"\""), "不是 .github/workflows/"),
            (
                "别的扩展名",
                registry_with("\".github/workflows/evidence.yml.txt\""),
                "一个 .yml",
            ),
        ];
        for (label, text, expected) in cases {
            let error = Registry::parse(&text).err().unwrap_or_default();
            assert!(
                !error.is_empty() && error.contains(expected),
                "{label}：{error}"
            );
        }
        // 把目录级兜底换成逐个列出：清单里的条目都还被兜着，但没列出的 workflow
        // 会落成不跑，注册表照样拒绝。
        let enumerated = REGISTRY_TOML.replace(
            "\".github/workflows/**\",\n",
            &LISTED
                .iter()
                .map(|entry| format!("    \"{entry}\",\n"))
                .collect::<String>(),
        );
        let error = Registry::parse(&enumerated).err().unwrap_or_default();
        assert!(
            error.contains("__unlisted__.yml"),
            "逐个列出 workflow 时未列出的一律全量，注册表须拒绝：{error}"
        );
        assert_eq!(
            uncovered_probes(&["Cargo.toml".to_owned()]),
            UNLISTED_PROBES,
            "两个探针都要有人兜"
        );
    }

    /// ci.yml 路径门里的一条模式：可选的变更状态限定，加模式本身。
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Pattern {
        /// 限定生效的变更状态；为空表示不限。
        statuses: Vec<String>,
        text: String,
    }

    /// ci.yml 路径检测步骤里与 rust 过滤器有关的事实。
    #[derive(Debug)]
    struct PathGate {
        quantifier: Option<String>,
        patterns: Vec<Pattern>,
    }

    impl PathGate {
        /// `!` 开头的排除条目，按文本排序。
        fn exclusions(&self) -> Vec<&Pattern> {
            let mut exclusions: Vec<_> = self
                .patterns
                .iter()
                .filter(|pattern| pattern.text.starts_with('!'))
                .collect();
            exclusions.sort_by_key(|pattern| pattern.text.clone());
            exclusions
        }

        /// 按 dorny v4.0.3 的 `some-with-excludes` 判断一个带状态的文件是否让
        /// rust 过滤器命中：先命中一条在该状态下生效的包含条目，且没有任何一条
        /// 在该状态下生效的排除条目命中。只认 `.github/**` 下的写法（字面路径与
        /// 目录级 `/**`），其余模式与这次收窄无关。状态传空串表示 dorny 认不出
        /// 的状态（git 的类型变化 `T`）。
        fn matches(&self, path: &str, status: &str) -> bool {
            let applies = |pattern: &Pattern| {
                pattern.statuses.is_empty() || pattern.statuses.iter().any(|s| s == status)
            };
            let hit = |text: &str| {
                text == path
                    || text
                        .strip_suffix("/**")
                        .is_some_and(|prefix| path.starts_with(prefix))
            };
            self.patterns
                .iter()
                .filter(|pattern| !pattern.text.starts_with('!') && applies(pattern))
                .any(|pattern| hit(&pattern.text))
                && !self
                    .patterns
                    .iter()
                    .filter(|pattern| pattern.text.starts_with('!') && applies(pattern))
                    .any(|pattern| hit(&pattern.text[1..]))
        }
    }

    fn indent_of(line: &str) -> usize {
        line.len() - line.trim_start().len()
    }

    /// 过滤器列表的一项：`'模式'`，或带变更状态限定的 `modified: '模式'`（dorny
    /// 的写法，状态可用 `|` 并列）。
    fn parse_item(item: &str) -> Result<Pattern, String> {
        let unquote = |value: &str| {
            value
                .trim()
                .trim_matches(|c| c == '\'' || c == '"')
                .to_owned()
        };
        if item.starts_with(['\'', '"']) {
            return Ok(Pattern {
                statuses: Vec::new(),
                text: unquote(item),
            });
        }
        let Some((key, value)) = item.split_once(':') else {
            return Err(format!("rust 过滤器里有无法解析的行：{item}"));
        };
        let statuses: Vec<String> = key
            .split('|')
            .map(|status| status.trim().to_lowercase())
            .collect();
        if statuses.is_empty()
            || statuses
                .iter()
                .any(|status| !STATUSES.contains(&status.as_str()))
        {
            return Err(format!("rust 过滤器里的状态限定无法识别：{item}"));
        }
        Ok(Pattern {
            statuses,
            text: unquote(value),
        })
    }

    /// 从 workflow 文本里取出 dorny 路径检测步骤的 `predicate-quantifier` 与
    /// rust 过滤器模式。结构的任何前提不成立都报错，不猜。
    fn path_gate(ci: &str) -> Result<PathGate, String> {
        let lines: Vec<&str> = ci.lines().collect();
        let step = lines
            .iter()
            .position(|line| line.trim_start().starts_with("uses: dorny/paths-filter@"))
            .ok_or("没有 dorny/paths-filter 步骤")?;
        let step_indent = indent_of(lines[step]);
        // 步骤到下一个兄弟键为止：缩进更浅的行，或同一缩进的新列表项。`id:`、
        // `with:` 与 `uses:` 是同一层。
        let end = lines
            .iter()
            .enumerate()
            .skip(step + 1)
            .find(|(_, line)| {
                !line.trim().is_empty()
                    && (indent_of(line) < step_indent
                        || (indent_of(line) == step_indent && line.trim_start().starts_with("- ")))
            })
            .map_or(lines.len(), |(index, _)| index);
        let block = &lines[step + 1..end];
        let with = block
            .iter()
            .position(|line| line.trim() == "with:")
            .ok_or("dorny 步骤没有 with 块")?;
        let with_indent = indent_of(block[with]);
        let quantifier = block[with + 1..]
            .iter()
            .take_while(|line| line.trim().is_empty() || indent_of(line) > with_indent)
            .find_map(|line| {
                line.trim()
                    .strip_prefix("predicate-quantifier:")
                    .map(|value| value.trim().trim_matches(['\'', '"']).to_owned())
            });
        let filters = block
            .iter()
            .position(|line| line.trim() == "filters: |")
            .ok_or("dorny 步骤的 filters 不是字面块")?;
        let filters_indent = indent_of(block[filters]);
        let rust = block[filters + 1..]
            .iter()
            .position(|line| line.trim() == "rust:")
            .ok_or("filters 里没有 rust")?
            + filters
            + 1;
        let rust_indent = indent_of(block[rust]);
        if rust_indent != filters_indent + 2 {
            return Err("filters 里 rust 的缩进不是预期的一级".to_owned());
        }
        let mut patterns = Vec::new();
        for line in &block[rust + 1..] {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            if trimmed.is_empty() || indent_of(line) <= rust_indent {
                break;
            }
            patterns.push(parse_item(
                trimmed
                    .strip_prefix("- ")
                    .ok_or_else(|| format!("rust 过滤器里有无法解析的行：{trimmed}"))?,
            )?);
        }
        if patterns.is_empty() {
            return Err("rust 过滤器是空的".to_owned());
        }
        Ok(PathGate {
            quantifier,
            patterns,
        })
    }

    #[test]
    fn ci_path_gate_excludes_exactly_the_registry_list_and_only_for_modifications() {
        let registry = Registry::parse(REGISTRY_TOML).expect("内置注册表须可解析");
        let gate = path_gate(&read(CI_WORKFLOW)).unwrap();
        assert_eq!(
            gate.quantifier.as_deref(),
            Some("some-with-excludes"),
            "排除规则只在 some-with-excludes 下生效"
        );
        let listed: Vec<&str> = registry
            .independent_workflows
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(listed, LISTED);
        let exclusions = gate.exclusions();
        let texts: Vec<&str> = exclusions
            .iter()
            .map(|pattern| &pattern.text[1..])
            .collect();
        assert_eq!(texts, listed, "路径门的排除清单与注册表不一致");
        for pattern in exclusions {
            assert_eq!(
                pattern.statuses,
                ["modified"],
                "排除只认普通修改：{}",
                pattern.text
            );
        }
        // 目录级兜底条目不带状态限定：未列出的 workflow 与所有 composite action
        // 在任何状态下都命中。
        for text in [".github/workflows/**", ".github/actions/**"] {
            let catch_all = gate
                .patterns
                .iter()
                .find(|pattern| pattern.text == text)
                .unwrap_or_else(|| panic!("rust 过滤器缺目录级兜底：{text}"));
            assert!(catch_all.statuses.is_empty(), "{text}");
        }
        for path in LISTED {
            assert!(!gate.matches(path, "modified"), "{path}");
            // 其余状态与认不出的状态照常命中。
            for status in STATUSES
                .into_iter()
                .filter(|status| *status != "modified")
                .chain([""])
            {
                assert!(gate.matches(path, status), "{path} 状态 {status:?}");
            }
        }
        let unlisted = [
            ".github/workflows/ci.yml",
            ".github/workflows/fuzz.yml",
            ".github/workflows/new.yml",
            ".github/workflows/codeql-renamed.yml",
            ".github/workflows/codeql.yaml",
            ".github/workflows/nested/codeql.yml",
            ".github/actions/setup-rust/action.yml",
            ".github/actions/new/action.yaml",
        ];
        for path in unlisted {
            for status in STATUSES.into_iter().chain([""]) {
                assert!(gate.matches(path, status), "{path} 状态 {status:?}");
            }
        }
        // 不受 rust 过滤器管的路径在任何状态下都不命中。
        for path in ["docs/design/x.md", ".github/PULL_REQUEST_TEMPLATE.md"] {
            for status in STATUSES {
                assert!(!gate.matches(path, status), "{path} 状态 {status}");
            }
        }
    }

    #[test]
    fn path_gate_parser_rejects_structures_it_cannot_read() {
        // 与 ci.yml 同形的步骤骨架：`uses:`、`id:`、`with:` 同层。
        let step = |with: &str| {
            format!(
                "      - name: Detect\n        uses: dorny/paths-filter@sha\n        id: filter\n        with:\n{with}\n      - name: Next\n        run: 'x'\n"
            )
        };
        let filters = "          filters: |\n            rust:\n              - 'crates/**'\n";
        assert_eq!(path_gate(&step(filters)).unwrap().quantifier, None);
        let excluded = "          # 注释\n          predicate-quantifier: 'some-with-excludes'\n          filters: |\n            rust:\n              # 注释\n              - '.github/workflows/**'\n              - modified: '!.github/workflows/codeql.yml'\n              - added|deleted: 'crates/x.rs'\n            bevy:\n              - 'crates/laneflow-bevy/**'\n";
        let gate = path_gate(&step(excluded)).unwrap();
        assert_eq!(gate.quantifier.as_deref(), Some("some-with-excludes"));
        assert_eq!(
            gate.exclusions(),
            [&Pattern {
                statuses: vec!["modified".to_owned()],
                text: "!.github/workflows/codeql.yml".to_owned(),
            }]
        );
        assert_eq!(gate.patterns.len(), 3, "bevy 的条目不混进来");
        assert_eq!(gate.patterns[2].statuses, ["added", "deleted"]);

        let rejected = [
            (
                "jobs:\n  a:\n    steps:\n      - run: 'x'\n".to_owned(),
                "没有 dorny/paths-filter",
            ),
            (
                "      - name: Detect\n        uses: dorny/paths-filter@sha\n        id: filter\n"
                    .to_owned(),
                "没有 with 块",
            ),
            (step("          filters: x\n"), "不是字面块"),
            (
                step("          filters: |\n            bevy:\n              - 'x'\n"),
                "没有 rust",
            ),
            (step("          filters: |\n            rust:\n"), "是空的"),
            (
                step("          filters: |\n            rust:\n              ? 'x'\n"),
                "无法解析",
            ),
            (
                step("          filters: |\n            rust:\n              - sometimes: 'x'\n"),
                "状态限定无法识别",
            ),
        ];
        for (text, expected) in rejected {
            let error = path_gate(&text).err().unwrap_or_default();
            assert!(error.contains(expected), "{expected}：{error}");
        }
    }

    /// `uses:` 引用解析后的本地落点。
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Local {
        Workflow(String),
        Action(String),
    }

    impl Local {
        /// `.github/workflows/` 顶层的一个文件，或 `.github/actions/` 下的一个
        /// 目录。
        fn from_path(path: &str) -> Option<Local> {
            let is_file = |name: &str| !name.is_empty() && !name.contains('/');
            if path.strip_prefix(WORKFLOWS).is_some_and(is_file) {
                return Some(Local::Workflow(path.to_owned()));
            }
            path.strip_prefix(".github/actions/")
                .filter(|name| !name.is_empty())
                .map(|_| Local::Action(path.to_owned()))
        }
    }

    /// `owner/repo/.github/workflows/…@ref` 形式的 reusable workflow 引用：仓名
    /// 与引用。
    fn remote_workflow(value: &str) -> Option<(String, &str)> {
        let (target, at) = value.split_once('@')?;
        let (owner, rest) = target.split_once('/')?;
        let (repo, path) = rest.split_once('/')?;
        path.starts_with(".github/workflows/")
            .then(|| (format!("{owner}/{repo}"), at))
    }

    fn is_commit_sha(value: &str) -> bool {
        value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    /// 是否同一个仓库：GitHub 的仓主名与仓名不区分大小写。
    fn is_same_repo(same: &str, slug: &str) -> bool {
        same.eq_ignore_ascii_case(slug)
    }

    /// 解析一行 `uses:` 的值。`./` 与 `$/` 开头是本地引用，相对仓库根，返回落点；
    /// 外仓 action、固定到提交 SHA 的 reusable workflow 与 Docker 镜像不涉及当前
    /// 提交里的文件，返回 `None`。判不了的返回错误：值不是单行字面量（块标量、
    /// 锚点、别名、标签、集合、表达式；带引号的值没有在这一行里用同一个引号成对
    /// 闭合；带转义的双引号字面量）、本地引用不在 workflow 或 composite action
    /// 目录下、本地引用带了 `@ref`、同仓 reusable workflow 用了可变引用。
    /// `same_repo` 是本仓库的 `owner/repo`，比较不分大小写；取不到时为 `None`，
    /// 此时任何 `owner/repo/.github/workflows/…@可变引用` 都按可能是同仓处理。
    fn reference(raw: &str, same_repo: Option<&str>) -> Result<Option<Local>, String> {
        let value = literal(raw)?;
        if value.is_empty()
            || value.starts_with(['>', '|', '&', '*', '!', '[', '{'])
            || value.contains("${{")
        {
            return Err(format!(
                "`uses:` 的值 `{value}` 不是单行字面量，核对不了它调用的本地文件"
            ));
        }
        if let Some(path) = value
            .strip_prefix("./")
            .or_else(|| value.strip_prefix("$/"))
        {
            if value.contains('@') {
                return Err(format!("本地引用 `{value}` 不能带 `@ref`"));
            }
            return Local::from_path(path).map(Some).ok_or_else(|| {
                format!("本地引用 `{value}` 不在 .github/workflows 顶层或 .github/actions 下，计划器与路径门都不覆盖")
            });
        }
        if value.starts_with("docker://") {
            return Ok(None);
        }
        if let Some((slug, at)) = remote_workflow(value)
            && same_repo.is_none_or(|same| is_same_repo(same, &slug))
            && !is_commit_sha(at)
        {
            return Err(match same_repo {
                Some(_) => format!(
                    "同仓 reusable workflow `{value}` 用了可变引用：清单豁免只对当前提交成立"
                ),
                None => format!(
                    "可能是同仓的 reusable workflow `{value}` 用了可变引用：取不到仓名，不能当成外仓跳过"
                ),
            });
        }
        Ok(None)
    }

    /// `uses:` 冒号后面的字面量：去掉行尾注释与成对的引号。带引号的值必须在这
    /// 一行里用同一个引号成对闭合，闭合之后只能是空白或注释；值换到了下一行、
    /// 两个引号不一样、引号里还有引号，按行都读不出完整的路径，报错。双引号里
    /// 的反斜杠是转义（`"\x2e/…"`、`"./…\u002d…"`、`"…\u0040v4"`），解码后才是它指向
    /// 的地方，按行读不出来，同样报错；单引号与不加引号时反斜杠就是字面量。
    fn literal(raw: &str) -> Result<&str, String> {
        let raw = raw.trim();
        let Some(quote @ ('\'' | '"')) = raw.chars().next() else {
            return Ok(raw.split(" #").next().unwrap_or(raw).trim());
        };
        let rest = &raw[quote.len_utf8()..];
        let unclosed = || {
            format!(
                "`uses:` 的值 `{raw}` 带引号，引号要在这一行里成对闭合、\
                 闭合之后只能是注释，才是单行字面量"
            )
        };
        let (inner, tail) = rest.split_once(quote).ok_or_else(unclosed)?;
        let tail = tail.trim_start();
        if !(tail.is_empty() || tail.starts_with('#')) {
            return Err(unclosed());
        }
        if quote == '"' && inner.contains('\\') {
            return Err(format!(
                "`uses:` 的值 `{raw}` 是带转义的双引号字面量，解码后才是它指向的地方，按行读不出"
            ));
        }
        Ok(inner)
    }

    /// 文本里全部 `uses:` 的本地落点，按出现顺序。只认一种写法：行首的 `uses`
    /// 键（允许它是列表项的第一个键，也允许键与冒号之间有空白，YAML 的块映射
    /// 如此），值是单行字面量。其余写法一律报错而不是跳过，跳过会让本地依赖从
    /// 闭包里消失：
    ///
    /// - `uses` 这个词出现在键的位置（后面隔着空白跟着冒号或引号）却不是上面的
    ///   写法：带引号的键、flow 集合里的键、挂着锚点的键、显式键；
    /// - 键是带转义的双引号字面量（`"\u0075ses":`）或别名（`*key: …`、
    ///   `? *key`）：YAML 解码后它可能是 `uses`，词面上找不到这个词；
    /// - 带引号的值没有在这一行里成对闭合：值换到了下一行、两个引号不一样；
    /// - 值是带转义的双引号字面量（`"\x2e/.github/actions/x"`、`"./x\u002dy"`）：
    ///   解码后可能是本地引用，按行读到的是转义前的样子；
    /// - 带前导斜杠的动作或 workflow 文件路径（`./…`、`$/…`、
    ///   `owner/repo/.github/workflows/…`）出现在别的行上：别名当键、值换到了
    ///   下一行、脚本里的路径。
    ///
    /// 注释行不算；用别名引用整步（`- *name`）不用管，它的 `uses:` 在锚点定义处
    /// 已经读到。workflow 的 job 与 step、composite action 的 step 是同一套规则：
    /// `./` 与 `$/` 都相对仓库根。
    fn local_uses(text: &str, same_repo: Option<&str>) -> Result<Vec<Local>, String> {
        let mut locals = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let node = line.strip_prefix("- ").unwrap_or(line);
            let explicit_key = node
                .strip_prefix("? ")
                .is_some_and(|key| key.trim().trim_matches(['\'', '"']) == "uses");
            let key = node
                .strip_prefix("uses")
                .map(|rest| rest.trim_start_matches([' ', '\t']))
                .and_then(|rest| rest.strip_prefix(':'));
            if let Some(value) = key {
                locals.extend(reference(value, same_repo)?);
            } else if explicit_key || mentions_key(node, "uses") {
                return Err(format!("`uses` 写成了按行认不出的形式：`{line}`"));
            } else if escapes_key(node) {
                return Err(format!(
                    "键是带转义的双引号字面量，词面上认不出它是不是 `uses`：`{line}`"
                ));
            } else if aliases_key(node) {
                return Err(format!("键是别名，认不出它是不是 `uses`：`{line}`"));
            } else if let Some(found) = LOCAL_REFERENCE
                .iter()
                .copied()
                .find(|prefix| line.contains(prefix))
            {
                return Err(format!(
                    "这一行带着动作或 workflow 文件的路径 `{found}…`，却不是行首 `uses` 键的写法，\
                     核对不了它调用的是不是当前提交里的文件：`{line}`"
                ));
            }
        }
        Ok(locals)
    }

    /// 显式键的 `? ` 前缀去掉之后的节点。显式键的冒号与值在下一行，键后面可以
    /// 什么都不跟。
    fn without_explicit(node: &str) -> (bool, &str) {
        match node.strip_prefix("? ") {
            Some(rest) => (true, rest.trim_start()),
            None => (false, node),
        }
    }

    /// 键后面是否就是值的开始：跟着冒号；显式键可以到行尾为止。
    fn value_follows(explicit: bool, tail: &str) -> bool {
        let tail = tail.trim_start();
        explicit && tail.is_empty() || tail.starts_with(':')
    }

    /// 节点是不是带转义的双引号键（`"\u0075ses": …`）：YAML 解码后它可能是 `uses`，
    /// 词面上却找不到这个词。没有转义的引号键词面上就是键本身，不归这里管。
    fn escapes_key(node: &str) -> bool {
        let (explicit, node) = without_explicit(node);
        let Some((key, tail)) = node.strip_prefix('"').and_then(|rest| rest.split_once('"')) else {
            return false;
        };
        key.contains('\\') && value_follows(explicit, tail)
    }

    /// 节点是不是别名当键（`*key: …`、`*key : …`、`? *key`）：别名指向的标量可能是
    /// `uses`，词面上却找不到这个词。用别名引用整步（`- *name`）后面不跟冒号，
    /// 不归这里管。
    fn aliases_key(node: &str) -> bool {
        let (explicit, node) = without_explicit(node);
        let Some(rest) = node.strip_prefix('*') else {
            return false;
        };
        let name = rest.split([' ', '\t', ':']).next().unwrap_or_default();
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            && value_follows(explicit, &rest[name.len()..])
    }

    /// 带前导斜杠的动作或 workflow 文件路径的起头。`./…` 与 `$/…` 的本地引用、
    /// `owner/repo/.github/workflows/…` 的 reusable workflow 引用都含它；路径
    /// 过滤条目（`.github/actions/**`）前面是引号，不含。
    const LOCAL_REFERENCE: [&str; 2] = ["/.github/actions/", "/.github/workflows/"];

    /// 文本里是否把 `key` 当键提到：`key` 的后面隔着空白跟着 `:`、`'` 或 `"`，
    /// 前面不紧挨字母、数字、`-`、`_`（`reuses:` 不算）。
    fn mentions_key(text: &str, key: &str) -> bool {
        text.match_indices(key).any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after = text[at + key.len()..]
                .trim_start_matches([' ', '\t'])
                .chars()
                .next();
            !before.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                && after.is_some_and(|c| matches!(c, ':' | '\'' | '"'))
        })
    }

    /// 一个 workflow 直接或间接引用的本地 workflow 与 composite action。
    #[derive(Debug, Default, PartialEq, Eq)]
    struct LocalCalls {
        /// 入口在内，按发现顺序。
        workflows: Vec<String>,
        actions: BTreeSet<String>,
        /// 读过的 composite action 定义文件。
        action_files: BTreeSet<String>,
    }

    /// 求本地调用闭包：读入口 workflow，把它引用的本地 workflow 与 composite
    /// action 逐个读出来继续找，直到没有新的。读不到被引用的文件、composite
    /// action 目录里没有 action.yml、出现判不了的引用，都报错。
    fn local_call_closure(
        read: &dyn Fn(&str) -> Option<String>,
        same_repo: Option<&str>,
        entry: &str,
    ) -> Result<LocalCalls, String> {
        let mut calls = LocalCalls {
            workflows: vec![entry.to_owned()],
            ..LocalCalls::default()
        };
        let mut next_workflow = 0;
        let mut pending = Vec::new();
        loop {
            let text = if let Some(from) = calls.workflows.get(next_workflow).cloned() {
                next_workflow += 1;
                read(&from).ok_or_else(|| format!("读不到 `{from}`"))?
            } else if let Some(action) = pending.pop() {
                ["action.yml", "action.yaml"]
                    .into_iter()
                    .find_map(|name| {
                        let file = format!("{action}/{name}");
                        read(&file).map(|text| (file, text))
                    })
                    .map(|(file, text)| {
                        calls.action_files.insert(file);
                        text
                    })
                    .ok_or_else(|| format!("composite action `{action}` 没有 action.yml"))?
            } else {
                break;
            };
            for local in local_uses(&text, same_repo)? {
                match local {
                    Local::Workflow(path) => {
                        if !calls.workflows.contains(&path) {
                            calls.workflows.push(path);
                        }
                    }
                    Local::Action(path) => {
                        if calls.actions.insert(path.clone()) {
                            pending.push(path);
                        }
                    }
                }
            }
        }
        Ok(calls)
    }

    /// 守卫本体：调用闭包里的 workflow 不能出现在独立清单里。
    fn independence_violations(calls: &LocalCalls, independent: &[String]) -> Vec<String> {
        calls
            .workflows
            .iter()
            .filter(|workflow| independent.contains(workflow))
            .cloned()
            .collect()
    }

    /// 用固定的 workflow 与 composite action 文本顶替仓库文件。
    fn from_disk(pairs: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        let files: BTreeMap<&str, &str> = pairs.iter().copied().collect();
        move |path: &str| files.get(path).map(|text| (*text).to_owned())
    }

    /// 仓库里一个目录下的全部文件（递归），仓库相对路径，正斜杠，排序。
    fn files_under(directory: &str) -> Vec<String> {
        fn visit(directory: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let path = directory.join(entry.file_name());
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    visit(&path, out);
                } else {
                    out.push(
                        path.strip_prefix(repo_root())
                            .expect("目录在仓库内")
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        let mut out = Vec::new();
        visit(&repo_root().join(directory), &mut out);
        out.sort();
        out
    }

    #[test]
    fn ci_local_call_closure_exists_covers_its_dependencies_and_stays_out_of_the_list() {
        let registry = Registry::parse(REGISTRY_TOML).expect("内置注册表须可解析");
        let root = repo_root();
        let disk = |path: &str| std::fs::read_to_string(root.join(path)).ok();
        let calls = local_call_closure(&disk, same_repo_slug().as_deref(), CI_WORKFLOW).unwrap();
        assert_eq!(
            calls.workflows,
            [CI_WORKFLOW],
            "ci.yml 目前不调用别的 workflow"
        );
        assert!(
            !calls.actions.is_empty() && calls.action_files.len() == calls.actions.len(),
            "每个被调用的 composite action 都读到了定义文件：{calls:?}"
        );
        assert!(
            independence_violations(&calls, &registry.independent_workflows).is_empty(),
            "ci.yml 直接或间接调用的 workflow 不能列为独立：{:?}",
            calls.workflows
        );
        // 可达的本地依赖——调用闭包里的 workflow、被调用的 composite action 目录下
        // 的全部文件——计划器的全量触发器与 ci.yml 的路径门都兜住，任何变更状态都
        // 命中。
        let gate = path_gate(&read(CI_WORKFLOW)).unwrap();
        let mut reachable = calls.workflows.clone();
        for action in &calls.actions {
            assert!(action.starts_with(".github/actions/"), "{action}");
            let files = files_under(action);
            assert!(!files.is_empty(), "{action} 下没有文件");
            reachable.extend(files);
        }
        for file in &reachable {
            assert!(
                registry
                    .full
                    .iter()
                    .any(|pattern| glob_match(pattern, file)),
                "计划器兜不住 {file}"
            );
            for status in STATUSES {
                assert!(
                    gate.matches(file, status),
                    "路径门兜不住 {file} 状态 {status}"
                );
            }
        }
    }

    /// 入口 workflow 只调用外层 composite action。
    const CALLS_EXISTING: &str = "jobs:
  a:
    steps:
      - uses: ./.github/actions/outer
";
    /// 外层 composite 用 `$/` 写法调用内层，内层只用外部 action；注释掉的引用
    /// 不算。
    const OUTER_STEPS: &str = "runs:
  using: composite
  steps:
    - uses: $/.github/actions/inner
    # - uses: ./.github/actions/commented-out
    - uses: actions/cache/restore@55cc8345
";
    const INNER_STEPS: &str = "runs:
  using: composite
  steps:
    - uses: actions/cache/save@55cc8345
";

    #[test]
    fn closure_guard_rejects_direct_and_indirect_calls_into_the_list() {
        let listed: Vec<String> = LISTED.iter().map(|entry| (*entry).to_owned()).collect();
        let (direct, indirect) = (
            from_disk(&[
                (
                    CI_WORKFLOW,
                    "jobs:\n  a:\n    uses: $/.github/workflows/schema-codegen.yml\n",
                ),
                (".github/workflows/schema-codegen.yml", ""),
            ]),
            from_disk(&[
                (CI_WORKFLOW, CALLS_EXISTING),
                (
                    ".github/actions/outer/action.yml",
                    "runs:\n  using: composite\n  steps:\n    - uses: ./.github/workflows/mid.yml\n",
                ),
                (
                    ".github/workflows/mid.yml",
                    "  - uses: \"./.github/workflows/evidence.yml\"\n  - uses: ./.github/actions/inner\n",
                ),
                (".github/workflows/evidence.yml", ""),
                (".github/actions/inner/action.yml", INNER_STEPS),
            ]),
        );
        let (via_direct, via_indirect) = (
            local_call_closure(&direct, Some(SAME_REPO), CI_WORKFLOW).unwrap(),
            local_call_closure(&indirect, Some(SAME_REPO), CI_WORKFLOW).unwrap(),
        );
        assert_eq!(
            via_direct.workflows,
            [CI_WORKFLOW, ".github/workflows/schema-codegen.yml"]
        );
        assert!(via_direct.actions.is_empty());
        assert_eq!(
            via_indirect.workflows,
            [
                CI_WORKFLOW,
                ".github/workflows/mid.yml",
                ".github/workflows/evidence.yml"
            ]
        );
        assert_eq!(
            via_indirect.actions,
            BTreeSet::from([
                ".github/actions/inner".to_owned(),
                ".github/actions/outer".to_owned()
            ])
        );
        assert_eq!(
            independence_violations(&via_direct, &listed),
            [".github/workflows/schema-codegen.yml"],
            "直接调用独立清单里的 workflow：违例"
        );
        assert_eq!(
            independence_violations(&via_indirect, &listed),
            [".github/workflows/evidence.yml"],
            "经中间 workflow 间接调用：同样违例"
        );
        // 同形的通过用例：只调用不在清单里的 workflow 与已存在的 composite action。
        let allowed = from_disk(&[
            (CI_WORKFLOW, "  - uses: ./.github/workflows/mid.yml\n"),
            (
                ".github/workflows/mid.yml",
                "  - uses: ./.github/actions/outer\n",
            ),
            (".github/actions/outer/action.yml", OUTER_STEPS),
            (".github/actions/inner/action.yml", INNER_STEPS),
        ]);
        let calls = local_call_closure(&allowed, Some(SAME_REPO), CI_WORKFLOW).unwrap();
        assert_eq!(
            calls.actions,
            BTreeSet::from([
                ".github/actions/inner".to_owned(),
                ".github/actions/outer".to_owned()
            ]),
            "composite action 里引用的 composite action 也进闭包"
        );
        assert_eq!(
            calls.action_files,
            BTreeSet::from([
                ".github/actions/inner/action.yml".to_owned(),
                ".github/actions/outer/action.yml".to_owned()
            ])
        );
        assert!(independence_violations(&calls, &listed).is_empty());

        let error = |text: &'static str| {
            local_call_closure(
                &from_disk(&[(CI_WORKFLOW, text)]),
                Some(SAME_REPO),
                CI_WORKFLOW,
            )
            .err()
            .unwrap_or_default()
        };
        assert!(error("        uses: ./.github/workflows/nope.yml\n").contains("读不到"));
        assert!(error("        uses: ./.github/actions/nope\n").contains("action.yml"));
    }

    #[test]
    fn closure_guard_follows_composites_and_rejects_uncovered_nested_actions() {
        // 二级 composite 落在被覆盖的目录里：通过。action.yaml 也认，注释掉的引用
        // 不算。
        let covered = from_disk(&[
            (CI_WORKFLOW, CALLS_EXISTING),
            (".github/actions/outer/action.yaml", OUTER_STEPS),
            (".github/actions/inner/action.yml", INNER_STEPS),
        ]);
        let calls = local_call_closure(&covered, Some(SAME_REPO), CI_WORKFLOW).unwrap();
        assert_eq!(calls.workflows, [CI_WORKFLOW]);
        assert_eq!(
            calls.actions,
            BTreeSet::from([
                ".github/actions/inner".to_owned(),
                ".github/actions/outer".to_owned()
            ])
        );
        assert_eq!(
            calls.action_files,
            BTreeSet::from([
                ".github/actions/inner/action.yml".to_owned(),
                ".github/actions/outer/action.yaml".to_owned(),
            ])
        );
        // 二级 composite 落在没有被覆盖的目录：拒绝。
        let uncovered = from_disk(&[
            (CI_WORKFLOW, CALLS_EXISTING),
            (".github/actions/outer/action.yml", OUTER_STEPS),
            (
                ".github/actions/inner/action.yml",
                "runs:\n  using: composite\n  steps:\n    - uses: ./tools/ci-helper\n",
            ),
        ]);
        let error = local_call_closure(&uncovered, Some(SAME_REPO), CI_WORKFLOW)
            .err()
            .unwrap_or_default();
        assert!(
            error.contains("tools/ci-helper") && error.contains("都不覆盖"),
            "{error}"
        );
    }

    #[test]
    fn uses_references_accept_both_same_commit_forms_and_classify_remote_ones() {
        let same = Some(SAME_REPO);
        let sha = "172239021f7ba04fe7327647b213799853a9eb89";
        for value in [
            "./.github/workflows/schema-codegen.yml",
            "$/.github/workflows/schema-codegen.yml",
            "'./.github/workflows/schema-codegen.yml'",
        ] {
            assert_eq!(
                reference(value, same),
                Ok(Some(Local::Workflow(
                    ".github/workflows/schema-codegen.yml".to_owned()
                ))),
                "{value}"
            );
        }
        for value in [
            "./.github/actions/setup-rust",
            "$/.github/actions/setup-rust",
        ] {
            assert_eq!(
                reference(value, same),
                Ok(Some(Local::Action(".github/actions/setup-rust".to_owned()))),
                "{value}"
            );
        }
        // 外仓 action、外仓 reusable workflow、Docker 镜像、同仓固定到提交的
        // reusable workflow：调用的不是当前提交里的文件，不进闭包。仓名不分大小写：
        // 大小写不同的同仓固定引用照旧放行，只差大小写的别的仓库仍是外仓。
        let pinned = format!("{SAME_REPO}/.github/workflows/schema-codegen.yml@{sha}");
        for value in [
            "actions/checkout@v4",
            "octo-org/another-repo/.github/workflows/x.yml@main",
            "octo-org/another-repo/.github/actions/x@main",
            "docker://alpine:3.8",
            pinned.as_str(),
            &format!("{SAME_REPO_DIFFERENT_CASE}/.github/workflows/schema-codegen.yml@{sha}"),
            "octo-org/LaneFlow/.github/workflows/x.yml@main",
        ] {
            assert_eq!(reference(value, same), Ok(None), "{value}");
        }
        // 取不到仓名时：固定到提交的 reusable workflow 照旧放行，外仓 action 与
        // Docker 镜像不涉及 workflow 目录，也不受影响。
        for value in [
            "actions/checkout@v4",
            "docker://alpine:3.8",
            pinned.as_str(),
        ] {
            assert_eq!(reference(value, None), Ok(None), "取不到仓名：{value}");
        }
        let rejected = [
            (
                format!("{SAME_REPO}/.github/workflows/schema-codegen.yml@main"),
                same,
                "同仓 reusable workflow",
            ),
            // 仓主名与仓名不区分大小写：大小写不同的同仓可变引用同样报错。
            (
                format!("{SAME_REPO_DIFFERENT_CASE}/.github/workflows/schema-codegen.yml@main"),
                same,
                "同仓 reusable workflow",
            ),
            (
                "octo-org/another-repo/.github/workflows/x.yml@v1".to_owned(),
                None,
                "取不到仓名，不能当成外仓跳过",
            ),
            (
                "./.github/workflows/x.yml@main".to_owned(),
                same,
                "不能带 `@ref`",
            ),
            ("./tools/ci-helper".to_owned(), same, "都不覆盖"),
            ("$/.github/scripts/x".to_owned(), same, "都不覆盖"),
            (
                "./.github/workflows/nested/x.yml".to_owned(),
                same,
                "都不覆盖",
            ),
            ("./.github/actions/".to_owned(), same, "都不覆盖"),
            (
                "./.github/actions/${{ matrix.dir }}".to_owned(),
                same,
                "不是单行字面量",
            ),
            // 别名、锚点、标签、flow 集合当值：不是单行字面量，不能当成非本地跳过。
            ("*plan-checkout".to_owned(), same, "不是单行字面量"),
            (
                "&checkout ./.github/actions/inner".to_owned(),
                same,
                "不是单行字面量",
            ),
            (
                "!!str ./.github/actions/inner".to_owned(),
                same,
                "不是单行字面量",
            ),
            (
                "[./.github/actions/inner]".to_owned(),
                same,
                "不是单行字面量",
            ),
            (
                "{ uses: ./.github/actions/inner }".to_owned(),
                same,
                "不是单行字面量",
            ),
            (">-".to_owned(), same, "不是单行字面量"),
            // 引号没有成对闭合：两个引号不一样、只开了口、引号里还有引号。
            (
                "\"./.github/actions/setup-rust'".to_owned(),
                same,
                "成对闭合",
            ),
            ("'./.github/actions/setup-rust".to_owned(), same, "成对闭合"),
            (
                "\"./.github/actions/setup-\\\"rust\"".to_owned(),
                same,
                "成对闭合",
            ),
            // 带转义的双引号字面量：YAML 解码后才是真正的引用，按行读到的是转义
            // 前的样子——`"\x2e/…"` 词面上不以 `./` 开头，曾被当成非本地跳过。
            (
                "\"\\x2e/.github/actions/setup-rust\"".to_owned(),
                same,
                "带转义的双引号字面量",
            ),
            (
                "\"./.github/actions/setup\\u002drust\"".to_owned(),
                same,
                "带转义的双引号字面量",
            ),
            (
                "\"actions/checkout\\u0040v4\"".to_owned(),
                same,
                "带转义的双引号字面量",
            ),
            (
                "\"\\u002e/.github/workflows/x.yml\"".to_owned(),
                same,
                "带转义的双引号字面量",
            ),
        ];
        for (value, slug, expected) in rejected {
            let error = reference(&value, slug).err().unwrap_or_default();
            assert!(error.contains(expected), "{value}：{error}");
        }
        // 同形的通过用例：单引号与不加引号时反斜杠就是字面量，读出来什么就是什么
        // （落点存不存在由调用闭包另行核对）；双引号里没有转义的照常读出。
        assert_eq!(
            reference("'./.github/actions/setup\\u002drust'", same),
            Ok(Some(Local::Action(
                ".github/actions/setup\\u002drust".to_owned()
            )))
        );
        assert_eq!(
            reference("./.github/actions/setup\\u002drust", same),
            Ok(Some(Local::Action(
                ".github/actions/setup\\u002drust".to_owned()
            )))
        );
        assert_eq!(
            reference("\"./.github/actions/setup-rust\"", same),
            Ok(Some(Local::Action(".github/actions/setup-rust".to_owned())))
        );
        // 同形的通过用例：别的仓库的可变引用与本仓库无关，不报错。
        assert_eq!(
            reference("octo-org/another-repo/.github/workflows/x.yml@main", same),
            Ok(None)
        );
        // 引号在这一行里成对闭合，闭合之后的注释里有什么都不要紧。
        assert_eq!(
            reference("'./.github/actions/setup-rust' # it's local", same),
            Ok(Some(Local::Action(".github/actions/setup-rust".to_owned())))
        );
        // 按行取 `uses:`：`uses:` 可以不是列表项的第一个键，行尾注释与引号不算
        // 引用的一部分，注释行不算。
        let calls = local_uses(
            "      - name: Detect\n        uses: dorny/paths-filter@sha # v4.0.3\n      - uses: $/.github/actions/setup-rust\n      # - uses: ./.github/actions/commented-out\n      - uses: './.github/workflows/a.yml'\n        with: { key: value }\n",
            same,
        )
        .unwrap();
        assert_eq!(
            calls,
            [
                Local::Action(".github/actions/setup-rust".to_owned()),
                Local::Workflow(".github/workflows/a.yml".to_owned()),
            ]
        );
        assert_eq!(
            local_uses("      - uses: actions/checkout@v4\n", same).unwrap(),
            Vec::<Local>::new()
        );
        assert!(
            local_uses("      - uses: ./tools/ci-helper\n", same)
                .unwrap_err()
                .contains("都不覆盖")
        );
    }

    #[test]
    fn repo_slug_comes_from_https_ssh_and_scp_origins_without_case() {
        let expected = Some("illusion-tech/laneflow".to_owned());
        for url in [
            "https://github.com/illusion-tech/laneflow.git",
            "https://github.com/illusion-tech/laneflow",
            "https://github.com/illusion-tech/laneflow/",
            "https://github.com/illusion-tech/laneflow.git/",
            "https://x-access-token:ghs_x@github.com/illusion-tech/laneflow.git",
            "ssh://git@github.com/illusion-tech/laneflow.git",
            "ssh://git@github.com:22/illusion-tech/laneflow.git",
            "git@github.com:illusion-tech/laneflow.git",
            "github:illusion-tech/laneflow",
            "  https://GitHub.com/Illusion-Tech/LaneFlow.GIT/  ",
            "Illusion-Tech/LaneFlow",
        ] {
            assert_eq!(slug_of(url), expected, "{url}");
        }
        // 取不出干净的两段：用户名、host、scheme 不能留在 owner 里；本地路径、
        // 多出的路径段与非法字符都不算。
        for url in [
            "",
            "https://github.com",
            "https://github.com/",
            "ssh://git@github.com",
            "git@github.com:",
            "git@github.com:illusion-tech",
            "https://github.com/illusion-tech/laneflow/tree/main",
            "https://github.com/illusion-tech/laneflow.git/extra",
            "git@github.com:illusion-tech/laneflow/extra",
            "C:\\work\\laneflow",
            "/home/user/laneflow",
            "../laneflow",
            "illusion-tech/",
            "/laneflow",
            "https://github.com/-illusion/laneflow",
            "https://github.com/illusion-tech/lane flow",
        ] {
            assert_eq!(slug_of(url), None, "{url}");
        }
        // 比较不分大小写；名字不同的仓库不是同一个。
        assert!(is_same_repo(
            "illusion-tech/laneflow",
            "Illusion-Tech/LaneFlow"
        ));
        assert!(!is_same_repo(
            "illusion-tech/laneflow",
            "illusion-tech/laneflow2"
        ));
        assert!(!is_same_repo("illusion-tech/laneflow", "octo-org/laneflow"));
    }

    /// 仓库里现有的写法：锚点定义整步，后面用别名引用整步。
    const ANCHORED_STEPS: &str = "    steps:
      - &checkout
        name: Checkout
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
      - *checkout
      - &toolchain
        name: Set up Rust toolchain
        uses: ./.github/actions/setup-rust
      - *toolchain
      - name: Detect
        uses: dorny/paths-filter@ceb8a2b8f2d89434be7ff52d3de7ec3738c5cc9d # v4.0.3
";

    #[test]
    fn uses_in_shapes_the_line_parser_cannot_read_are_rejected_not_skipped() {
        let same = Some(SAME_REPO);
        // 仓库现有的正常写法：别名引用整步不碍事，锚点定义处的 `uses:` 读得到。
        assert_eq!(
            local_uses(ANCHORED_STEPS, same).unwrap(),
            [Local::Action(".github/actions/setup-rust".to_owned())]
        );
        // 词里带 uses（Reuses、Check uses）不是键；紧挨着词的字母、连字符、
        // 下划线同样把它隔在键之外。
        assert_eq!(
            local_uses(
                "      - name: Reuses the cache\n        run: echo because\n      - name: Check uses\n        run: echo done\n",
                same
            )
            .unwrap(),
            Vec::<Local>::new()
        );
        assert_eq!(
            local_uses(
                "      - reuses: 1\n        re-uses : 2\n        x_uses\t: 3\n",
                same
            )
            .unwrap(),
            Vec::<Local>::new()
        );
        // 同形的通过用例：双引号里没有转义的照常读出落点。
        assert_eq!(
            local_uses("        uses: \"./.github/actions/setup-rust\"\n", same).unwrap(),
            [setup_rust()]
        );
        // 认不出的写法一律报错，哪怕引用的目标本身在覆盖范围内。
        let rejected = [
            (
                "      - \"uses\": ./.github/actions/setup-rust\n",
                "\"uses\"",
            ),
            ("      - 'uses': ./.github/actions/setup-rust\n", "'uses'"),
            (
                "      - { name: Setup, uses: ./.github/actions/setup-rust }\n",
                "{ name: Setup",
            ),
            (
                "    steps: [{ uses: ./.github/actions/setup-rust }]\n",
                "steps: [{ uses",
            ),
            (
                "        ? uses\n        : ./.github/actions/setup-rust\n",
                "? uses",
            ),
            ("        uses: *toolchain\n", "*toolchain"),
            (
                "        uses: &toolchain ./.github/actions/setup-rust\n",
                "&toolchain",
            ),
            (
                "        uses: !!str ./.github/actions/setup-rust\n",
                "!!str",
            ),
            (
                "        uses:\n          ./.github/actions/setup-rust\n",
                "不是单行字面量",
            ),
            (
                "        uses: |-\n          ./.github/actions/setup-rust\n",
                "|-",
            ),
            // 值是带转义的双引号字面量：YAML 解码后就是上面的本地引用，按行读到
            // 的却是转义前的样子，曾因此被当成非本地跳过。
            (
                "        uses: \"\\x2e/.github/actions/setup-rust\"\n",
                "带转义的双引号字面量",
            ),
            (
                "        uses: \"./.github/actions/setup\\u002drust\"\n",
                "带转义的双引号字面量",
            ),
        ];
        for (text, expected) in rejected {
            let error = local_uses(text, same).err().unwrap_or_default();
            assert!(error.contains(expected), "{text:?}：{error}");
        }
    }

    /// 本地引用 `./.github/actions/setup-rust` 的落点，写法不同、所指相同。
    fn setup_rust() -> Local {
        Local::Action(".github/actions/setup-rust".to_owned())
    }

    #[test]
    fn whitespace_between_the_key_and_the_colon_is_the_same_key() {
        let same = Some(SAME_REPO);
        // YAML 的块映射允许键与冒号之间有空白，等同于规范写法，照样读进闭包。
        for text in [
            "      - uses : ./.github/actions/setup-rust\n",
            "        uses\t: ./.github/actions/setup-rust\n",
            "      - uses   : ./.github/actions/setup-rust # 备注\n",
            "      - uses : \"./.github/actions/setup-rust\" # 备注\n",
        ] {
            assert_eq!(local_uses(text, same).unwrap(), [setup_rust()], "{text:?}");
        }
        assert_eq!(
            local_uses(
                "      - uses : $/.github/workflows/schema-codegen.yml\n",
                same
            )
            .unwrap(),
            [Local::Workflow(
                ".github/workflows/schema-codegen.yml".to_owned()
            )]
        );
        // 外仓引用照旧不进闭包。
        assert_eq!(
            local_uses("      - uses : actions/checkout@v4\n", same).unwrap(),
            Vec::<Local>::new()
        );
        // 词里带 uses、后面隔着别的词才出现冒号的，不是键。
        assert_eq!(
            local_uses("      - name: Setup uses a tool: yes\n", same).unwrap(),
            Vec::<Local>::new()
        );
        // 同样隔着空白，但键带了引号、落在集合里或挂着锚点：认不出，报错。值是
        // 外仓引用时也报错——拦它的是键的写法，不是兜底的路径。
        for (text, expected) in [
            (
                "      - \"uses\" : ./.github/actions/setup-rust\n",
                "\"uses\" :",
            ),
            ("      - \"uses\" : actions/checkout@v4\n", "\"uses\" :"),
            ("      - 'uses'\t: actions/checkout@v4\n", "'uses'\t:"),
            (
                "      - 'uses' : ./.github/actions/setup-rust\n",
                "'uses' :",
            ),
            (
                "      - { name: Setup, uses : ./.github/actions/setup-rust }\n",
                "uses :",
            ),
            (
                "      - { name: Setup, uses : actions/checkout@v4 }\n",
                "uses :",
            ),
            (
                "      - { name: Setup, uses\t: actions/checkout@v4 }\n",
                "uses\t:",
            ),
            (
                "      - &key uses : ./.github/actions/setup-rust\n",
                "&key uses :",
            ),
            ("      - &key uses : actions/checkout@v4\n", "&key uses :"),
            (
                "        ? uses : ./.github/actions/setup-rust\n",
                "? uses :",
            ),
            ("        ? uses : actions/checkout@v4\n", "? uses :"),
        ] {
            let error = local_uses(text, same).err().unwrap_or_default();
            assert!(error.contains(expected), "{text:?}：{error}");
        }
    }

    #[test]
    fn a_local_reference_path_outside_a_uses_key_is_rejected() {
        let same = Some(SAME_REPO);
        // 兜底：带前导斜杠的动作或 workflow 文件路径出现在不是规范 `uses` 键的行
        // 上——别的键的值、值换到了下一行、脚本里的路径、同仓 reusable workflow
        // 的引用。按行读不出它在用哪个文件，一并拦下。
        for (text, expected) in [
            (
                "      - needs: ./.github/actions/setup-rust\n",
                "动作或 workflow 文件的路径",
            ),
            (
                "      - needs:\n          ./.github/actions/setup-rust\n",
                "动作或 workflow 文件的路径",
            ),
            (
                "      - with:\n            path: illusion-tech/laneflow/.github/workflows/schema-codegen.yml@main\n",
                "动作或 workflow 文件的路径",
            ),
            (
                "        cat ./.github/actions/setup-rust/action.yml\n",
                "动作或 workflow 文件的路径",
            ),
            (
                "        run: echo \"./.github/actions/setup-rust\" # 备注\n",
                "动作或 workflow 文件的路径",
            ),
        ] {
            let error = local_uses(text, same).err().unwrap_or_default();
            assert!(error.contains(expected), "{text:?}：{error}");
        }
        // 键是转义拼出的双引号字面量或别名：YAML 解码后就是 `uses`，词面上找不到
        // 这个词；路径也用表达式拼时，兜底的路径也对不上，只能按键的写法拦。
        for (text, expected) in [
            (
                "      - \"\\u0075ses\": ./.github/actions/setup-rust\n",
                "转义",
            ),
            (
                "      - \"\\u0075ses\": ./.github/${{ matrix.action }}\n",
                "转义",
            ),
            (
                "        ? \"\\u0075ses\"\n        : ./.github/${{ matrix.action }}\n",
                "转义",
            ),
            (
                "      - \"\\u0075ses\":\n          ./.github/actions/setup-rust\n",
                "转义",
            ),
            ("      - *key : ./.github/actions/setup-rust\n", "别名"),
            ("      - *key : ./.github/${{ matrix.action }}\n", "别名"),
            ("      - *key: ./.github/${{ matrix.action }}\n", "别名"),
            (
                "      - *key :\n          ./.github/${{ matrix.action }}\n",
                "别名",
            ),
            (
                "        ? *key\n        : ./.github/${{ matrix.action }}\n",
                "别名",
            ),
            (
                "      - *key : illusion-tech/laneflow/.github/workflows/schema-codegen.yml@main\n",
                "别名",
            ),
        ] {
            let error = local_uses(text, same).err().unwrap_or_default();
            assert!(error.contains(expected), "{text:?}：{error}");
        }
        // 引号括起来的值要在这一行里成对闭合：值换到了下一行、两个引号不一样、
        // 引号里还有引号、闭合之后还跟着别的东西，按行都读不出完整的路径。
        for text in [
            "        uses: \"./.github/actions/setup-rust\n",
            "        uses: './.github/actions/setup-rust\n          '\n",
            "        uses: \"./.github/actions/setup-rust'\n",
            "        uses: \"./.github/actions/setup-\\\"rust\"\n",
            "        uses: \"./.github/actions/setup-rust\" extra\n",
            "        uses: \"actions/checkout@v4\" extra\n",
            "        uses : \"\n",
        ] {
            let error = local_uses(text, same).err().unwrap_or_default();
            assert!(error.contains("成对闭合"), "{text:?}：{error}");
        }
        // 同形的通过用例：路径过滤条目不带前导斜杠，不是引用；注释行不算；
        // 没有转义的引号键与引号括起来的字符串值不是键；用别名引用整步、脚本里
        // 以星号开头的行不是键；规范写法的行与这一行里闭合的引号值照常读到，
        // 闭合之后的注释里有什么都不要紧。
        let benign = concat!(
            "      - '.github/actions/**'\n",
            "      - \".github/workflows/ci.yml\"\n",
            "      # 见 ./.github/actions/setup-rust\n",
            "      - \"label\"\n",
            "      - \"C:\\\\path\\\\to\\\\x\"\n",
            "        \"note\": \"C:\\\\path\"\n",
            "      - *checkout\n",
            "      - *toolchain\n",
            "        **/*.rs: keep\n",
            "        run: echo \"it's fine\"\n",
        );
        assert_eq!(local_uses(benign, same).unwrap(), Vec::<Local>::new());
        assert_eq!(
            local_uses("        ? \"label\"\n        : value\n", same).unwrap(),
            Vec::<Local>::new()
        );
        for text in [
            "        uses: \"./.github/actions/setup-rust\"\n",
            "        uses: './.github/actions/setup-rust'\n",
            "        uses: \"./.github/actions/setup-rust\" # it's local\n",
        ] {
            assert_eq!(local_uses(text, same).unwrap(), [setup_rust()], "{text:?}");
        }
    }
}
