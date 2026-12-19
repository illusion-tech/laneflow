//! 已核实独立的 workflow（合同 §6 的「workflow 自身」按字面落实，#1802）。
//!
//! 注册表 `[triggers].independent_workflows` 里的文件改了，不改变 CI 的 Rust 检查
//! 怎么跑，归类时判为不适用。其余 workflow 仍由 `triggers.full` 的
//! `.github/workflows/**` 兜底全量，包括以后新增或改名的。本模块守住清单的边界：
//! 条目只能是从全量触发器里摘出来的字面路径，CI workflow 自身不得入列，`full`
//! 必须继续兜住 workflow 目录与 composite action 目录。ci.yml 的路径门与清单一致、
//! ci.yml 的本地调用闭包不入列，由本模块的测试逐项核对。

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

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    fn read(relative: &str) -> String {
        std::fs::read_to_string(repo_root().join(relative))
            .unwrap_or_else(|error| panic!("读不到 {relative}：{error}"))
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

    /// ci.yml 路径门里与 workflow 有关的事实。
    #[derive(Debug)]
    struct PathGate {
        quantifier: Option<String>,
        /// rust 过滤器的全部模式（不含引号）。
        patterns: Vec<String>,
    }

    impl PathGate {
        fn excluded(&self) -> Vec<&str> {
            let mut excluded: Vec<_> = self
                .patterns
                .iter()
                .filter_map(|pattern| pattern.strip_prefix('!'))
                .collect();
            excluded.sort_unstable();
            excluded
        }

        /// 按 `some-with-excludes` 判断一个路径是否让 rust 过滤器命中。只认
        /// `.github/**` 下的写法（字面路径与目录级 `/**`），其余模式与这次收窄无关。
        fn matches(&self, path: &str) -> bool {
            let matches = |pattern: &str| {
                pattern == path
                    || pattern
                        .strip_suffix("/**")
                        .is_some_and(|prefix| path.starts_with(prefix))
            };
            self.patterns.iter().any(|pattern| matches(pattern))
                && !self
                    .patterns
                    .iter()
                    .filter_map(|pattern| pattern.strip_prefix('!'))
                    .any(matches)
        }
    }

    fn indent_of(line: &str) -> usize {
        line.len() - line.trim_start().len()
    }

    /// 从 ci.yml 文本里取出 dorny 路径检测步骤的 `predicate-quantifier` 与 rust
    /// 过滤器模式。结构的任何前提不成立都报错，不猜。
    fn path_gate(ci: &str) -> Result<PathGate, String> {
        let lines: Vec<&str> = ci.lines().collect();
        let step = lines
            .iter()
            .position(|line| line.trim_start().starts_with("uses: dorny/paths-filter@"))
            .ok_or("ci.yml 没有 dorny/paths-filter 步骤")?;
        let step_indent = indent_of(lines[step]);
        // 步骤到下一个兄弟键（缩进更浅，或同一缩进的新列表项）为止；`id:`、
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
            .find_map(|line| line.trim().strip_prefix("predicate-quantifier:"))
            .map(|value| value.trim().trim_matches(['\'', '"']).to_owned());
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
            let pattern = trimmed
                .strip_prefix("- ")
                .ok_or_else(|| format!("rust 过滤器里有无法解析的行：{trimmed}"))?;
            patterns.push(pattern.trim_matches(['\'', '"']).to_owned());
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
    fn ci_path_gate_excludes_exactly_the_registry_list_under_some_with_excludes() {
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
        assert_eq!(gate.excluded(), listed, "路径门的排除清单与注册表不一致");
        assert!(
            gate.excluded()
                .iter()
                .all(|pattern| pattern.starts_with(WORKFLOWS)),
            "排除只用来摘出 workflow，别的路径不许排除"
        );
        assert!(gate.patterns.contains(&".github/workflows/**".to_owned()));
        assert!(gate.patterns.contains(&".github/actions/**".to_owned()));
    }

    #[test]
    fn ci_path_gate_lets_unlisted_workflow_changes_through() {
        let gate = path_gate(&read(CI_WORKFLOW)).unwrap();
        for path in LISTED {
            assert!(!gate.matches(path), "{path}");
        }
        let unlisted = [
            ".github/workflows/ci.yml",
            ".github/workflows/fuzz.yml",
            ".github/workflows/new.yml",
            ".github/workflows/codeql-renamed.yml",
            ".github/workflows/codeql.yaml",
            ".github/actions/setup-rust/action.yml",
            ".github/actions/new/action.yaml",
        ];
        for path in unlisted {
            assert!(gate.matches(path), "{path}");
        }
        // 不受 rust 过滤器管的路径照旧不命中；排除按文件算，不按变更算。
        assert!(!gate.matches("docs/design/x.md"));
    }

    #[test]
    fn path_gate_parser_rejects_structures_it_cannot_read() {
        // 与 ci.yml 同形的步骤骨架：`uses:`、`id:`、`with:` 同层，`with:` 在最后。
        let step = |with: &str| {
            format!(
                "      - name: Detect\n        uses: dorny/paths-filter@sha\n        id: filter\n        with:\n{with}\n      - name: Next\n        run: 'x'\n"
            )
        };
        let filters = "          filters: |\n            rust:\n              - 'crates/**'\n";
        assert_eq!(path_gate(&step(filters)).unwrap().quantifier, None);
        let excluded = "          predicate-quantifier: 'some-with-excludes'\n          filters: |\n            rust:\n              - '.github/workflows/**'\n              - '!.github/workflows/codeql.yml'\n            bevy:\n              - 'crates/laneflow-bevy/**'\n";
        let gate = path_gate(&step(excluded)).unwrap();
        assert_eq!(gate.quantifier.as_deref(), Some("some-with-excludes"));
        assert_eq!(gate.excluded(), [".github/workflows/codeql.yml"]);
        assert_eq!(gate.patterns.len(), 2, "bevy 的条目不混进来");

        let rejected = [
            (
                "jobs:\n  a:\n    steps:\n      - run: 'x'\n",
                "没有 dorny/paths-filter",
            ),
            (
                "      - name: Detect\n        uses: dorny/paths-filter@sha\n        id: filter\n",
                "with",
            ),
            (&step("          filters: x\n"), "字面块"),
            (
                &step("          filters: |\n            bevy:\n              - 'x'\n"),
                "没有 rust",
            ),
            (&step("          filters: |\n            rust:\n"), "是空的"),
            (
                &step("          filters: |\n            rust:\n              ? 'x'\n"),
                "无法解析",
            ),
        ];
        for (text, expected) in rejected {
            let error = path_gate(text).err().unwrap_or_default();
            assert!(error.contains(expected), "{expected}：{error}");
        }
    }

    /// 一个 workflow 直接或间接引用的本地 workflow 与 composite action。
    #[derive(Debug, Default, PartialEq, Eq)]
    struct LocalCalls {
        /// 入口在内，按发现顺序。
        workflows: Vec<String>,
        actions: BTreeSet<String>,
    }

    /// `uses:` 里的本地引用，改成仓库相对路径：`.github/workflows/<x>` 或
    /// `.github/actions/<name>`。按行认 `uses:` 键（允许它是列表项的第一个键），
    /// 注释行不算；外部 action 与别的本地路径不收。
    fn local_uses(text: &str) -> Vec<String> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                line.strip_prefix("- ")
                    .unwrap_or(line)
                    .strip_prefix("uses:")
            })
            .map(|value| value.trim().trim_matches(['\'', '"']))
            .filter_map(|value| value.strip_prefix("./"))
            .map(|path| path.split('@').next().unwrap_or(path).to_owned())
            .filter(|path| path.starts_with(".github/"))
            .collect()
    }

    /// 从 `entry` 出发的本地调用闭包。读不到被引用的文件，或 composite action
    /// 目录里没有 action.yml，都报错。
    fn local_call_closure(
        read: &dyn Fn(&str) -> Option<String>,
        entry: &str,
    ) -> Result<LocalCalls, String> {
        let mut calls = LocalCalls {
            workflows: vec![entry.to_owned()],
            actions: BTreeSet::new(),
        };
        let mut index = 0;
        while index < calls.workflows.len() {
            let from = calls.workflows[index].clone();
            let text = read(&from).ok_or_else(|| format!("读不到 `{from}`"))?;
            for path in local_uses(&text) {
                if path.starts_with(WORKFLOWS) {
                    if !calls.workflows.contains(&path) {
                        calls.workflows.push(path);
                    }
                } else if read(&format!("{path}/action.yml")).is_none()
                    && read(&format!("{path}/action.yaml")).is_none()
                {
                    return Err(format!("`{from}` 引用的 composite action `{path}` 不存在"));
                } else {
                    calls.actions.insert(path);
                }
            }
            index += 1;
        }
        Ok(calls)
    }

    /// 守卫本体：CI 的本地调用闭包里的 workflow 不能出现在独立清单里。
    fn independence_violations(calls: &LocalCalls, independent: &[String]) -> Vec<String> {
        calls
            .workflows
            .iter()
            .filter(|workflow| independent.contains(workflow))
            .cloned()
            .collect()
    }

    fn action_file(path: &str) -> Option<String> {
        (path == ".github/actions/existing/action.yml")
            .then(|| "runs:\n  using: composite\n".to_owned())
    }

    #[test]
    fn ci_local_call_closure_exists_and_stays_out_of_the_independent_list() {
        let registry = Registry::parse(REGISTRY_TOML).expect("内置注册表须可解析");
        let root = repo_root();
        let disk = |path: &str| std::fs::read_to_string(root.join(path)).ok();
        let calls = local_call_closure(&disk, CI_WORKFLOW).unwrap();
        assert_eq!(
            calls.workflows,
            [CI_WORKFLOW],
            "仓库里目前没有本地 workflow 互相调用"
        );
        assert!(!calls.actions.is_empty());
        assert!(
            independence_violations(&calls, &registry.independent_workflows).is_empty(),
            "ci.yml 直接或间接调用的 workflow 不能列为独立：{:?}",
            calls.workflows
        );
        // CI 用到的 composite action 改动仍然全量：目录在 full 里，也在路径门里。
        let gate = path_gate(&read(CI_WORKFLOW)).unwrap();
        for action in &calls.actions {
            let file = format!("{action}/action.yml");
            assert!(
                registry
                    .full
                    .iter()
                    .any(|pattern| glob_match(pattern, &file)),
                "{file}"
            );
            assert!(gate.matches(&file), "{file}");
        }
    }

    /// 用固定的 workflow 文本与一个存在的 composite action 顶替仓库文件。
    type Disk<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

    fn from_disk<'a>(pairs: &'a [(&'a str, &'a str)]) -> Disk<'a> {
        let files: BTreeMap<&str, &str> = pairs.iter().copied().collect();
        Box::new(move |path: &str| {
            files
                .get(path)
                .map(|text| (*text).to_owned())
                .or_else(|| action_file(path))
        })
    }

    fn reference_error(text: &str) -> String {
        local_call_closure(&from_disk(&[(CI_WORKFLOW, text)]), CI_WORKFLOW)
            .err()
            .unwrap_or_default()
    }

    #[test]
    fn closure_guard_rejects_direct_and_indirect_calls_into_the_list() {
        let listed: Vec<String> = LISTED.iter().map(|entry| (*entry).to_owned()).collect();
        let (direct, indirect) = (
            from_disk(&[
                (
                    CI_WORKFLOW,
                    "        uses: ./.github/workflows/schema-codegen.yml\n",
                ),
                (".github/workflows/schema-codegen.yml", ""),
            ]),
            from_disk(&[
                (CI_WORKFLOW, "  - uses: ./.github/workflows/mid.yml\n"),
                (
                    ".github/workflows/mid.yml",
                    "  - uses: \"./.github/workflows/evidence.yml\"\n  - uses: ./.github/actions/existing\n",
                ),
                (".github/workflows/evidence.yml", ""),
            ]),
        );
        let (via_direct, via_indirect) = (
            local_call_closure(&direct, CI_WORKFLOW).unwrap(),
            local_call_closure(&indirect, CI_WORKFLOW).unwrap(),
        );
        assert_eq!(
            via_direct.workflows,
            [CI_WORKFLOW, ".github/workflows/schema-codegen.yml"]
        );
        assert_eq!(via_direct.actions, BTreeSet::new());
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
            BTreeSet::from([".github/actions/existing".to_owned()])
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
                "  - uses: ./.github/actions/existing\n",
            ),
        ]);
        let calls = local_call_closure(&allowed, CI_WORKFLOW).unwrap();
        assert!(independence_violations(&calls, &listed).is_empty());

        assert!(reference_error("        uses: ./.github/workflows/nope.yml\n").contains("读不到"));
        assert!(
            reference_error("        uses: ./.github/actions/nope\n").contains("composite action")
        );
        let uses = local_uses(
            "        uses: actions/checkout@v4\n        uses: ./tools/x\n        uses: ./.github/actions/existing\n        uses: './.github/workflows/a.yml'\n",
        );
        assert_eq!(
            uses.iter().map(String::as_str).collect::<Vec<_>>(),
            [".github/actions/existing", ".github/workflows/a.yml"],
            "外部 action 与别的本地路径不收"
        );
    }
}
