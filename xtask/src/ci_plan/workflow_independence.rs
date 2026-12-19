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

    /// 本仓库的 `owner/repo`，取 `origin` 地址的最后两段；取不到返回 `None`。
    fn same_repo_slug() -> Option<String> {
        let output = std::process::Command::new("git")
            .current_dir(repo_root())
            .args(["config", "--get", "remote.origin.url"])
            .output()
            .ok()?;
        let url = String::from_utf8(output.stdout).ok()?;
        let mut segments = url.trim().trim_end_matches(".git").rsplit('/');
        let repo = segments.next()?;
        let owner = segments.next()?;
        (!owner.is_empty() && !repo.is_empty()).then(|| format!("{owner}/{repo}"))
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

    /// 解析一行 `uses:` 的值。`./` 与 `$/` 开头是本地引用，相对仓库根，返回落点；
    /// 外仓 action、固定到提交 SHA 的 reusable workflow 与 Docker 镜像不涉及当前
    /// 提交里的文件，返回 `None`。判不了的返回错误：值不是单行字面量、本地引用不在
    /// workflow 或 composite action 目录下、本地引用带了 `@ref`、同仓 reusable
    /// workflow 用了可变引用。`same_repo` 是本仓库的 `owner/repo`；取不到时为
    /// `None`，此时任何 `owner/repo/.github/workflows/…@可变引用` 都按可能是同仓
    /// 处理。
    fn reference(value: &str, same_repo: Option<&str>) -> Result<Option<Local>, String> {
        let value = value.split(" #").next().unwrap_or(value).trim();
        let value = value
            .strip_prefix(['\'', '"'])
            .and_then(|inner| inner.strip_suffix(['\'', '"']))
            .unwrap_or(value);
        if value.is_empty() || value.starts_with(['>', '|']) || value.contains("${{") {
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
            && same_repo.is_none_or(|same| same == slug)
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

    /// 文本里全部 `uses:` 的本地落点，按出现顺序。按行认 `uses:` 键（允许它是
    /// 列表项的第一个键），注释行不算。workflow 的 job 与 step、composite action
    /// 的 step 是同一套规则：`./` 与 `$/` 都相对仓库根。
    fn local_uses(text: &str, same_repo: Option<&str>) -> Result<Vec<Local>, String> {
        let mut locals = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some(value) = line
                .strip_prefix("- ")
                .unwrap_or(line)
                .strip_prefix("uses:")
            else {
                continue;
            };
            locals.extend(reference(value, same_repo)?);
        }
        Ok(locals)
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
        // reusable workflow：调用的不是当前提交里的文件，不进闭包。
        let pinned = format!("{SAME_REPO}/.github/workflows/schema-codegen.yml@{sha}");
        for value in [
            "actions/checkout@v4",
            "octo-org/another-repo/.github/workflows/x.yml@main",
            "octo-org/another-repo/.github/actions/x@main",
            "docker://alpine:3.8",
            pinned.as_str(),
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
        ];
        for (value, slug, expected) in rejected {
            let error = reference(&value, slug).err().unwrap_or_default();
            assert!(error.contains(expected), "{value}：{error}");
        }
        // 同形的通过用例：别的仓库的可变引用与本仓库无关，不报错。
        assert_eq!(
            reference("octo-org/another-repo/.github/workflows/x.yml@main", same),
            Ok(None)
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
}
