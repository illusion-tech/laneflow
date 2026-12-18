//! 计划器路径的闭合检查（只供测试；合同 §6 的「计划器代码及其依赖」）。
//!
//! 注册表 `planner.paths` 里的文件一变就全量，前提是它装得下计划器的全部
//! 依赖：依赖里漏了一个模块，之后只改那个模块就会按普通 xtask 源码收窄。
//! 这里从计划器根模块出发，要求模块的源码文件逐个都在计划器路径里；已
//! 覆盖的文件再收集它引用到的 crate 根下模块，直到不再增加。
//!
//! 引用按本仓的模块约定收集，不做完整的名字解析：
//!
//! - 路径 `crate::m::…`，以及到达 crate 根的 `super` 链（`super` 的个数
//!   等于所在模块的深度，内联模块块每层加一）。
//! - `use` 树的普通、分组、别名与通配写法。syn 的访问器对 `UsePath` 只走
//!   `ident` 与子树，`use` 的路径不会进入 `visit_path`，须单独摊平。
//! - 宏实参里的路径 syn 不解析，在 token 层补查其中以 `crate` 或 `super`
//!   开头的整条路径。
//! - `pub(crate)` 这类可见性里的 `crate` 不是引用。
//!
//! 下面几样按路径闭合不了，出现即判违例：指向 crate 根里非模块条目的
//! 路径与根上的内联模块（内容在 `main.rs` 里）、`#[path]`（含 `cfg_attr`
//! 转发）、`include!`、根模块里的宏定义、`#[macro_use]`（含 `cfg_attr`
//! 转发）与 `extern crate`。`include_str!` / `include_bytes!` 的目标文件
//! 须在计划器路径或全量触发器里。

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use syn::visit::Visit;

use super::{UNPARSED_INCLUDE, collect_file_inputs, glob_match};

/// 计划器的根模块文件。注册表的计划器路径必须包含它，否则这道检查空转。
const PLANNER_ROOT: &str = "xtask/src/ci_plan.rs";
const PLANNER_MODULE: &str = "ci_plan";
/// crate 根模块文件。
const CRATE_ROOT: &str = "xtask/src/main.rs";

/// 闭合检查，返回违例清单，空即闭合。`sources` 是 xtask 的全部 Rust 源码
/// （仓库相对路径 → 文本）。
pub(super) fn closure_errors<P: AsRef<str>, F: AsRef<str>>(
    planner_paths: &[P],
    full_triggers: &[F],
    sources: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if !covers(planner_paths, PLANNER_ROOT) {
        errors.push(format!(
            "注册表的计划器路径须包含 {PLANNER_ROOT}，否则这道检查空转"
        ));
        return errors;
    }
    let root = match syn::parse_file(sources.get(CRATE_ROOT).map(String::as_str).unwrap_or("")) {
        Ok(file) => file,
        Err(error) => {
            errors.push(format!("{CRATE_ROOT} 缺失或无法解析：{error}"));
            return errors;
        }
    };
    let mut root_checks = RootChecks::default();
    root_checks.visit_file(&root);
    errors.extend(mem::take(&mut root_checks.problems));

    // 从计划器根模块出发；待查模块按名字排序，违例的先后稳定。
    let mut queue = BTreeSet::from([PLANNER_MODULE.to_owned()]);
    let mut checked = BTreeSet::new();
    while let Some(module) = queue.iter().next().cloned() {
        queue.remove(&module);
        if !checked.insert(module.clone()) {
            continue;
        }
        let files = module_files(sources, &module);
        if files.is_empty() {
            errors.push(format!("模块 `{module}` 在 `xtask/src` 下没有源码文件"));
        }
        for path in files {
            if !covers(planner_paths, path) {
                errors.push(format!(
                    "模块 `{module}` 的源码 `{path}` 不在注册表的计划器路径里"
                ));
                continue;
            }
            let text = &sources[path];
            let parsed = match syn::parse_file(text) {
                Ok(file) => file,
                Err(error) => {
                    errors.push(format!("{path} 无法解析：{error}"));
                    continue;
                }
            };
            let mut references = References::new(module_depth(path), &root_checks);
            references.visit_file(&parsed);
            errors.extend(
                mem::take(&mut references.problems)
                    .into_iter()
                    .map(|problem| format!("{path}：{problem}")),
            );
            // `include_str!` / `include_bytes!` 的目标（含嵌在其他宏实参里的）。
            for target in collect_file_inputs(&parsed, false) {
                if target == UNPARSED_INCLUDE {
                    errors.push(format!(
                        "{path}：`include_str!` / `include_bytes!` 的实参不是字面量，目标闭合不了"
                    ));
                } else {
                    match resolve_relative(path, &target) {
                        Some(resolved)
                            if covers(planner_paths, &resolved)
                                || covers(full_triggers, &resolved) => {}
                        Some(resolved) => errors.push(format!(
                            "{path}：嵌入的 `{resolved}` 不在计划器路径或全量触发器里"
                        )),
                        None => errors.push(format!("{path}：嵌入路径 `{target}` 越出仓库根")),
                    }
                }
            }
            queue.extend(references.modules.iter().cloned());
        }
    }
    errors
}

/// 任一模式命中该路径。
fn covers<P: AsRef<str>>(patterns: &[P], path: &str) -> bool {
    patterns
        .iter()
        .any(|pattern| glob_match(pattern.as_ref(), path))
}

/// `xtask/src/<模块>.rs` 与 `xtask/src/<模块>/**` 下的全部源码文件。
fn module_files<'a>(sources: &'a BTreeMap<String, String>, module: &str) -> Vec<&'a str> {
    let single = format!("xtask/src/{module}.rs");
    let directory = format!("xtask/src/{module}/");
    sources
        .keys()
        .map(String::as_str)
        .filter(|path| *path == single || path.starts_with(&directory))
        .collect()
}

/// 文件所在模块的深度：crate 根为 0，`ci_plan.rs` 为 1，`ci_plan/x.rs` 与
/// `ci_plan/x/mod.rs` 为 2。多少个 `super` 才到达 crate 根由它决定。
fn module_depth(path: &str) -> usize {
    let relative = path
        .strip_prefix("xtask/src/")
        .unwrap_or_else(|| panic!("不在 `xtask/src` 下：{path}"));
    if relative == "main.rs" {
        return 0;
    }
    let (directories, file) = relative.rsplit_once('/').unwrap_or(("", relative));
    let directories = if directories.is_empty() {
        0
    } else {
        directories.split('/').count()
    };
    directories + usize::from(file != "mod.rs")
}

/// include 的字面量相对源文件目录解析为仓库相对路径（纯词法）。
fn resolve_relative(source: &str, literal: &str) -> Option<String> {
    let mut stack: Vec<&str> = source.split('/').collect();
    stack.pop();
    for segment in literal.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    (!stack.is_empty()).then(|| stack.join("/"))
}

/// crate 根模块（`main.rs`）的事实：根上声明了哪些模块，以及根上有哪些
/// 按文本作用域生效、无法按路径闭合的东西。
#[derive(Default)]
struct RootChecks {
    /// 根上声明为独立文件的模块名。
    modules: BTreeSet<String>,
    /// 根上写成内联块（`mod x { … }`）的模块名：内容就在根文件里。
    inline_modules: BTreeSet<String>,
    problems: Vec<String>,
}

impl<'ast> Visit<'ast> for RootChecks {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        let mut kinds = Vec::new();
        forwarded_kinds(&attribute.meta, &mut kinds);
        for kind in kinds {
            let problem = match kind {
                "macro_use" => {
                    format!(
                        "{CRATE_ROOT} 用了 `#[macro_use]`（含 `cfg_attr` 转发）：宏按文本作用域对其后声明的模块可见，闭合不了"
                    )
                }
                "path" => {
                    format!(
                        "{CRATE_ROOT} 用 `#[path]` 声明模块（含 `cfg_attr` 转发）：模块文件的位置不在本检查的约定里"
                    )
                }
                _ => format!("{CRATE_ROOT} 的 `cfg_attr` 内容无法解析，闭合不了"),
            };
            self.problems.push(problem);
        }
        if let syn::Meta::List(list) = &attribute.meta
            && has_bare_include(&list.tokens)
        {
            self.problems.push(format!(
                "{CRATE_ROOT} 里用了 `include!`：引入的源码按文本作用域生效，闭合不了"
            ));
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.ident.is_some() {
            self.problems.push(format!(
                "{CRATE_ROOT} 里定义了宏：按文本作用域对其后声明的模块可见，闭合不了"
            ));
        }
        syn::visit::visit_item_macro(self, item);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        let name = match &item.rename {
            Some((_, rename)) => format!("{} as {rename}", item.ident),
            None => item.ident.to_string(),
        };
        self.problems.push(format!(
            "{CRATE_ROOT} 里声明了 `extern crate {name}`：改名的 crate 路径不经过 `crate::`，本检查看不到"
        ));
    }

    fn visit_macro(&mut self, macro_item: &'ast syn::Macro) {
        let is_include = macro_item
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "include");
        if is_include || has_bare_include(&macro_item.tokens) {
            self.problems.push(format!(
                "{CRATE_ROOT} 里用了 `include!`：引入的源码按文本作用域生效，闭合不了"
            ));
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        let name = item.ident.to_string();
        if item.content.is_some() {
            self.inline_modules.insert(name);
        } else {
            self.modules.insert(name);
        }
    }
}

/// 一条属性元数据里直接出现、或经 `cfg_attr` 转发出来的 `path` 与
/// `macro_use`。`#[cfg_attr(unix, path = "x.rs")]` 在 Linux 上就是
/// `#[path]`，按同样的理由处理；`cfg_attr` 可以嵌套。转发内容解析不了时
/// 记 `unparsed`。
fn forwarded_kinds(meta: &syn::Meta, kinds: &mut Vec<&'static str>) {
    match meta {
        syn::Meta::Path(path) => {
            if path.is_ident("macro_use") {
                kinds.push("macro_use");
            }
        }
        syn::Meta::NameValue(name_value) => {
            if name_value.path.is_ident("path") {
                kinds.push("path");
            }
        }
        syn::Meta::List(list) => {
            if list.path.is_ident("macro_use") {
                kinds.push("macro_use");
            }
            if list.path.is_ident("cfg_attr") {
                match list.parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                ) {
                    Ok(forwarded) => {
                        for meta in forwarded {
                            forwarded_kinds(&meta, kinds);
                        }
                    }
                    Err(_) => kinds.push("unparsed"),
                }
            }
        }
    }
}

/// 计划器某个源码文件引用到的 crate 根下模块。
struct References<'a> {
    /// 所在模块的深度：crate 根为 0，`ci_plan.rs` 为 1，`ci_plan/x.rs` 为 2。
    depth: usize,
    /// 所处内联模块块的层数：`mod tests { … }` 里的 `super` 多一层才到根。
    inline: usize,
    root: &'a RootChecks,
    /// 引用到的根下模块名。
    modules: BTreeSet<String>,
    problems: Vec<String>,
}

impl<'a> References<'a> {
    fn new(depth: usize, root: &'a RootChecks) -> Self {
        Self {
            depth,
            inline: 0,
            root,
            modules: BTreeSet::new(),
            problems: Vec::new(),
        }
    }

    /// 一条完整的路径段链。以 `crate` 或到达 crate 根的 `super` 链开头时，
    /// 看根下紧跟的名字。
    fn note(&mut self, segments: &[String]) {
        let rest: &[String] = match segments.first().map(String::as_str) {
            Some("crate") => &segments[1..],
            Some("super") => {
                let supers = segments
                    .iter()
                    .take_while(|segment| segment.as_str() == "super")
                    .count();
                if supers != self.depth + self.inline {
                    return;
                }
                &segments[supers..]
            }
            _ => return,
        };
        let Some(name) = rest.first() else {
            self.problems.push(
                "引用了 crate 根的整体（`crate::*`），根模块 `xtask/src/main.rs` 须在计划器路径里"
                    .to_owned(),
            );
            return;
        };
        if self.root.inline_modules.contains(name) {
            self.problems.push(format!(
                "引用了根上的内联模块 `{name}`，它的内容在 `{CRATE_ROOT}` 里"
            ));
        } else if self.root.modules.contains(name) {
            self.modules.insert(name.clone());
        } else {
            self.problems.push(format!(
                "引用了 crate 根里的条目 `{name}`，它定义或重导出在 `{CRATE_ROOT}` 里"
            ));
        }
    }

    /// 把 `use` 树摊平成一条条完整的段链。syn 3 的 `use` 树是右嵌套的单段
    /// 链（`crate::helper::x` 是 `Path{crate, Path{helper, Name{x}}}`），分组
    /// 里每一项接着外层的段继续。
    fn use_leaves(&mut self, tree: &syn::UseTree, segments: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(segment) => {
                segments.push(segment.ident.to_string());
                self.use_leaves(&segment.tree, segments);
                segments.pop();
            }
            syn::UseTree::Name(leaf) => self.note_name(segments, &leaf.ident),
            syn::UseTree::Rename(leaf) => self.note_name(segments, &leaf.ident),
            syn::UseTree::Glob(_) => self.note(segments),
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.use_leaves(item, segments);
                }
            }
        }
    }

    /// 段链再加一个名字。
    fn note_name(&mut self, segments: &[String], name: &syn::Ident) {
        let mut segments = segments.to_vec();
        segments.push(name.to_string());
        self.note(&segments);
    }
}

impl<'ast> Visit<'ast> for References<'_> {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        let mut kinds = Vec::new();
        forwarded_kinds(&attribute.meta, &mut kinds);
        if kinds.contains(&"path") {
            self.problems.push(
                "`#[path]`（含 `cfg_attr` 转发）引入的模块不在本检查的约定里，改用常规 `mod` 声明"
                    .to_owned(),
            );
        }
        syn::visit::visit_attribute(self, attribute);
    }

    fn visit_visibility(&mut self, _visibility: &'ast syn::Visibility) {
        // `pub(crate)`、`pub(in …)` 是可见性，不是对 crate 根的引用。
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let inline = item.content.is_some();
        self.inline += usize::from(inline);
        syn::visit::visit_item_mod(self, item);
        self.inline -= usize::from(inline);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.use_leaves(&item.tree, &mut Vec::new());
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        self.note(&segments);
        syn::visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, macro_item: &'ast syn::Macro) {
        // 按路径调用的宏（`crate::m::macro_name!()`）与宏实参里的路径。
        let segments: Vec<String> = macro_item
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        self.note(&segments);
        let is_call = |name: &str| {
            macro_item
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == name)
        };
        if is_call("include") || has_bare_include(&macro_item.tokens) {
            self.problems
                .push("`include!` 引入的源码不在本检查的约定里".to_owned());
        }
        let mut paths = Vec::new();
        rooted_paths_in_tokens(&macro_item.tokens, &mut paths);
        for segments in paths {
            self.note(&segments);
        }
    }

    fn visit_meta_list(&mut self, meta: &'ast syn::MetaList) {
        if has_bare_include(&meta.tokens) {
            self.problems
                .push("`include!` 引入的源码不在本检查的约定里".to_owned());
        }
        let mut paths = Vec::new();
        rooted_paths_in_tokens(&meta.tokens, &mut paths);
        for segments in paths {
            self.note(&segments);
        }
        syn::visit::visit_meta_list(self, meta);
    }
}

/// token 流里有没有 `include!(…)` 调用（标识符、`!`、一个分组），递归进
/// 各个分组。嵌在其他宏实参或属性里的 `include!` syn 不解析。
fn has_bare_include(tokens: &proc_macro2::TokenStream) -> bool {
    let tokens: Vec<proc_macro2::TokenTree> = tokens.clone().into_iter().collect();
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            proc_macro2::TokenTree::Group(group) => {
                if has_bare_include(&group.stream()) {
                    return true;
                }
                index += 1;
            }
            proc_macro2::TokenTree::Ident(ident) if *ident == "include" => {
                let call = matches!(
                    tokens.get(index + 1),
                    Some(proc_macro2::TokenTree::Punct(punct)) if punct.as_char() == '!'
                ) && matches!(
                    tokens.get(index + 2),
                    Some(proc_macro2::TokenTree::Group(_))
                );
                if call {
                    return true;
                }
                index += 1;
            }
            _ => index += 1,
        }
    }
    false
}

/// token 流里每一条以 `crate` 或 `super` 开头的完整路径（`ident(::ident)*`），
/// 递归进各个分组。宏实参与属性列表里的路径 syn 不解析，到达 crate 根的
/// `super` 链和 `crate::` 路径一样要收；`crate::{…}` 这类没有紧随名字的
/// 写法不在此列。
fn rooted_paths_in_tokens(tokens: &proc_macro2::TokenStream, paths: &mut Vec<Vec<String>>) {
    let tokens: Vec<proc_macro2::TokenTree> = tokens.clone().into_iter().collect();
    let ident_at = |index: usize| match tokens.get(index) {
        Some(proc_macro2::TokenTree::Ident(ident)) => Some(ident.to_string()),
        _ => None,
    };
    let is_colon = |index: usize| {
        matches!(
            tokens.get(index),
            Some(proc_macro2::TokenTree::Punct(punct)) if punct.as_char() == ':'
        )
    };
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            proc_macro2::TokenTree::Group(group) => {
                rooted_paths_in_tokens(&group.stream(), paths);
                index += 1;
            }
            proc_macro2::TokenTree::Ident(_) => {
                let mut segments = Vec::new();
                let mut cursor = index;
                while let Some(segment) = ident_at(cursor) {
                    segments.push(segment);
                    if is_colon(cursor + 1)
                        && is_colon(cursor + 2)
                        && ident_at(cursor + 3).is_some()
                    {
                        cursor += 3;
                    } else {
                        cursor += 1;
                        break;
                    }
                }
                let rooted = matches!(
                    segments.first().map(String::as_str),
                    Some("crate" | "super")
                );
                if rooted {
                    paths.push(segments);
                }
                index = cursor;
            }
            _ => index += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|pattern| (*pattern).to_owned()).collect()
    }

    fn texts(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
            .collect()
    }

    /// 计划器根模块的内容是 `planner`；crate 根声明了 `helper` 与 `other`。
    fn fixture(planner: &str) -> BTreeMap<String, String> {
        texts(&[
            (
                "xtask/src/main.rs",
                "mod ci_plan;\nmod helper;\nmod other;\nfn main() {}\n",
            ),
            (PLANNER_ROOT, planner),
            ("xtask/src/helper.rs", "pub fn calculate() {}\n"),
            ("xtask/src/other.rs", "pub fn other() {}\n"),
        ])
    }

    const ONLY_PLANNER: &[&str] = &["xtask/src/ci_plan.rs", "xtask/src/ci_plan/**"];
    /// 计划器与 `helper`、`other` 的根文件都已登记。
    const REGISTERED: &[&str] = &[
        "xtask/src/ci_plan.rs",
        "xtask/src/ci_plan/**",
        "xtask/src/helper.rs",
        "xtask/src/other.rs",
    ];
    const NO_TRIGGERS: &[&str] = &[];

    fn uncovered(module: &str) -> String {
        format!("模块 `{module}` 的源码 `xtask/src/{module}.rs` 不在注册表的计划器路径里")
    }

    #[test]
    fn every_use_tree_form_of_an_unregistered_module_is_rejected() {
        // syn 的访问器看不到 use 的路径：普通、分组、别名、通配与只导入模块本身。
        for planner in [
            "use crate::helper::calculate;\npub fn run() { calculate(); }\n",
            "use crate::{helper::calculate};\npub fn run() { calculate(); }\n",
            "use crate::helper as h;\npub fn run() { h::calculate(); }\n",
            "pub use crate::helper;\n",
            "use crate::helper::*;\n",
        ] {
            let errors = closure_errors(&paths(ONLY_PLANNER), NO_TRIGGERS, &fixture(planner));
            assert_eq!(errors, vec![uncovered("helper")], "{planner}");
        }
        // 分组里并列的其他模块各自算数，违例按模块名排序。
        let errors = closure_errors(
            &paths(ONLY_PLANNER),
            NO_TRIGGERS,
            &fixture("use crate::{other::other, helper::calculate};\n"),
        );
        assert_eq!(errors, vec![uncovered("helper"), uncovered("other")]);
        // 登记之后全部通过，路径写法同样认。
        let errors = closure_errors(
            &paths(REGISTERED),
            NO_TRIGGERS,
            &fixture(
                "use crate::{helper, other::other};\nfn f() { crate::helper::calculate(); helper::calculate(); }\n",
            ),
        );
        assert_eq!(errors, Vec::<String>::new());
    }

    #[test]
    fn every_file_of_a_referenced_module_must_be_covered() {
        // 模块根文件已登记，目录里的子模块没有：逐个文件核对，一个命中不能放过其余。
        let mut sources = fixture("use crate::helper::calculate;\n");
        sources.extend(texts(&[
            ("xtask/src/helper/extra.rs", "pub fn extra() {}\n"),
            ("xtask/src/helper/nested/more.rs", "pub fn more() {}\n"),
        ]));
        let errors = closure_errors(&paths(REGISTERED), NO_TRIGGERS, &sources);
        assert_eq!(
            errors,
            vec![
                "模块 `helper` 的源码 `xtask/src/helper/extra.rs` 不在注册表的计划器路径里",
                "模块 `helper` 的源码 `xtask/src/helper/nested/more.rs` 不在注册表的计划器路径里",
            ]
        );
        // 补上目录之后通过。
        let mut covered = paths(REGISTERED);
        covered.push("xtask/src/helper/**".to_owned());
        let errors = closure_errors(&covered, NO_TRIGGERS, &sources);
        assert_eq!(errors, Vec::<String>::new());
    }

    #[test]
    fn modules_reached_through_a_covered_module_are_followed() {
        // helper 已登记，它自己引用了未登记的 other：依赖继续追下去。
        let mut sources = fixture("use crate::helper::calculate;\n");
        sources.insert(
            "xtask/src/helper.rs".to_owned(),
            "use crate::other::other;\npub fn calculate() { other(); }\n".to_owned(),
        );
        let errors = closure_errors(
            &paths(&[
                "xtask/src/ci_plan.rs",
                "xtask/src/ci_plan/**",
                "xtask/src/helper.rs",
            ]),
            NO_TRIGGERS,
            &sources,
        );
        assert_eq!(errors, vec![uncovered("other")]);
    }

    #[test]
    fn super_chains_reaching_the_crate_root_count_as_references() {
        let mut sources = fixture("mod a;\n");
        sources.insert(
            "xtask/src/ci_plan/a.rs".to_owned(),
            "use super::super::helper::calculate;\n".to_owned(),
        );
        let errors = closure_errors(&paths(ONLY_PLANNER), NO_TRIGGERS, &sources);
        assert_eq!(
            errors,
            vec![uncovered("helper")],
            "深度 2 的文件里两个 super 到达 crate 根"
        );

        // 深度不够的 super 留在计划器内部；内联模块块里要多一个才到根。
        let sources = texts(&[
            ("xtask/src/main.rs", "mod ci_plan;\nfn main() {}\n"),
            (
                PLANNER_ROOT,
                "pub struct Marker;\nmod tests {\n    use super::Marker;\n    use super::super::*;\n}\n",
            ),
        ]);
        let errors = closure_errors(&paths(ONLY_PLANNER), NO_TRIGGERS, &sources);
        assert_eq!(
            errors,
            vec![format!(
                "{PLANNER_ROOT}：引用了 crate 根的整体（`crate::*`），根模块 `xtask/src/main.rs` 须在计划器路径里"
            )],
            "`use super::Marker` 不算；内联块里的 `super::super::*` 等于 `crate::*`"
        );
    }

    #[test]
    fn root_items_and_inline_root_modules_are_rejected() {
        // 指向根里非模块条目的路径：依赖的是 main.rs。
        for planner in [
            "use crate::glob_match;\n",
            "pub use crate::*;\n",
            "use crate::{helper::calculate, run};\n",
        ] {
            let errors = closure_errors(&paths(REGISTERED), NO_TRIGGERS, &fixture(planner));
            assert_eq!(errors.len(), 1, "{planner}：{errors:?}");
            assert!(errors[0].contains(CRATE_ROOT), "{planner}：{errors:?}");
        }
        // 根上的内联模块：内容就在 main.rs 里。
        let mut sources = fixture("use crate::inline_mod::f;\n");
        sources.insert(
            CRATE_ROOT.to_owned(),
            "mod ci_plan;\npub mod inline_mod { pub fn f() {} }\nfn main() {}\n".to_owned(),
        );
        let errors = closure_errors(&paths(REGISTERED), NO_TRIGGERS, &sources);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("根上的内联模块 `inline_mod`"),
            "{errors:?}"
        );
    }

    #[test]
    fn text_scoped_things_in_the_crate_root_are_rejected() {
        for (root, expected) in [
            (
                "mod ci_plan;\nmacro_rules! shout { () => {}; }\nfn main() {}\n",
                "定义了宏",
            ),
            (
                "#[macro_use]\nmod helper;\nmod ci_plan;\nfn main() {}\n",
                "`#[macro_use]`",
            ),
            (
                "#[path = \"planner/ci_plan.rs\"]\nmod ci_plan;\nfn main() {}\n",
                "`#[path]` 声明模块（含 `cfg_attr` 转发）",
            ),
            // `cfg_attr` 转发出来的 path / macro_use 与直接写等同，可以嵌套。
            (
                "#[cfg_attr(unix, path = \"helper_unix.rs\")]\nmod helper;\nmod ci_plan;\nfn main() {}\n",
                "`#[path]` 声明模块（含 `cfg_attr` 转发）",
            ),
            (
                "#[cfg_attr(all(unix, debug_assertions), cfg_attr(feature = \"x\", path = \"helper_unix.rs\"))]\nmod helper;\nmod ci_plan;\nfn main() {}\n",
                "`#[path]` 声明模块（含 `cfg_attr` 转发）",
            ),
            (
                "#[cfg_attr(unix, macro_use)]\nmod helper;\nmod ci_plan;\nfn main() {}\n",
                "`#[macro_use]`（含 `cfg_attr` 转发）",
            ),
            // 根上的 include!：引入的宏对随后声明的模块生效。
            (
                "include!(\"macros.rs\");\nmod ci_plan;\nmod helper;\nfn main() {}\n",
                "`include!`",
            ),
            (
                "#[cfg_attr(unix, doc = include!(\"macros.rs\"))]\nmod helper;\nmod ci_plan;\nfn main() {}\n",
                "`include!`",
            ),
            (
                "extern crate self as xtask_root;\nmod ci_plan;\nmod helper;\nfn main() {}\n",
                "`extern crate self as xtask_root`",
            ),
        ] {
            let mut sources = fixture("pub fn run() {}\n");
            sources.insert(CRATE_ROOT.to_owned(), root.to_owned());
            let errors = closure_errors(&paths(REGISTERED), NO_TRIGGERS, &sources);
            assert!(
                errors.iter().any(|error| error.contains(expected)),
                "{root}：{errors:?}"
            );
        }
        // 干净的根模块，以及只转发与闭合无关属性的 cfg_attr，都不产生违例。
        for root in [
            "mod ci_plan;\nmod helper;\nmod other;\nfn main() {}\n",
            "#[cfg_attr(unix, doc = \"unix only\")]\n#[cfg_attr(all(unix, feature = \"path\"), allow(dead_code))]\nmod helper;\nmod ci_plan;\nmod other;\nfn main() {}\n",
        ] {
            let mut sources = fixture("use crate::helper::calculate;\n");
            sources.insert(CRATE_ROOT.to_owned(), root.to_owned());
            let errors = closure_errors(&paths(REGISTERED), NO_TRIGGERS, &sources);
            assert_eq!(errors, Vec::<String>::new(), "{root}");
        }
    }

    #[test]
    fn source_loading_directives_need_a_registered_target() {
        let planner = paths(ONLY_PLANNER);
        let full = paths(&["xtask/data/ci-extra-inputs.toml"]);
        // 目标已登记为全量触发器：通过。
        assert_eq!(
            closure_errors(
                &planner,
                &full,
                &fixture(
                    "const REGISTRY: &str = include_str!(\"../data/ci-extra-inputs.toml\");\n",
                ),
            ),
            Vec::<String>::new()
        );
        for (text, expected) in [
            (
                "#[path = \"../helper.rs\"]\nmod helper;\n",
                "`#[path]`（含 `cfg_attr` 转发）引入的模块不在本检查的约定里",
            ),
            (
                "#[cfg_attr(unix, path = \"unix.rs\")]\nmod platform;\n",
                "`#[path]`（含 `cfg_attr` 转发）引入的模块不在本检查的约定里",
            ),
            (
                "mod wrapped {\n    include!(\"../helper.rs\");\n}\n",
                "`include!` 引入的源码不在本检查的约定里",
            ),
            (
                "fn f() { assert_eq!(include!(\"../helper.rs\"), \"\"); }\n",
                "`include!` 引入的源码不在本检查的约定里",
            ),
            (
                "const DYNAMIC: &str = include_str!(concat!(env!(\"X\"), \"/y.toml\"));\n",
                "`include_str!` / `include_bytes!` 的实参不是字面量",
            ),
            (
                "const OTHER: &str = include_str!(\"../data/other.toml\");\n",
                "嵌入的 `xtask/data/other.toml` 不在计划器路径或全量触发器里",
            ),
            (
                "const ESCAPE: &str = include_str!(\"../../../../etc/passwd\");\n",
                "嵌入路径 `../../../../etc/passwd` 越出仓库根",
            ),
        ] {
            let errors = closure_errors(&planner, &full, &fixture(text));
            assert_eq!(errors.len(), 1, "{text}：{errors:?}");
            assert!(errors[0].contains(expected), "{text}：{errors:?}");
        }
    }

    #[test]
    fn crate_paths_inside_macro_arguments_count_as_references() {
        // syn 不解析宏实参里的路径，token 层补查；注释与字面量里的不算。
        let errors = closure_errors(
            &paths(ONLY_PLANNER),
            NO_TRIGGERS,
            &fixture(
                "// crate::helper 出现在注释里\nconst NOTE: &str = \"crate::helper\";\npub fn f() { assert!(crate::helper::calculate() > 0); }\n",
            ),
        );
        assert_eq!(errors, vec![uncovered("helper")]);
        // 登记之后通过；宏实参里指向根条目的路径同样算依赖 main.rs。
        let errors = closure_errors(
            &paths(REGISTERED),
            NO_TRIGGERS,
            &fixture("pub fn f() { assert!(crate::run()); }\n"),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains(CRATE_ROOT), "{errors:?}");
    }

    #[test]
    fn super_paths_inside_macro_arguments_count_as_references() {
        // 深度 1 的计划器根模块：一个 super 就到 crate 根，内联块里要两个。
        for planner in [
            "pub fn run() -> String { format!(\"{}\", super::helper::enabled()) }\n",
            "pub fn run() { assert!(super::helper::calculate() > 0); }\n",
            "mod wrapped {\n    pub fn f() -> bool { super::super::helper::enabled() }\n}\n",
        ] {
            let errors = closure_errors(&paths(ONLY_PLANNER), NO_TRIGGERS, &fixture(planner));
            assert_eq!(errors, vec![uncovered("helper")], "{planner}");
        }
        // 深度 2 的文件要两个 super 才到根；只有一个的留在计划器内部，不算引用。
        let mut sources = fixture("mod a;\nmod b;\n");
        sources.extend(texts(&[
            (
                "xtask/src/ci_plan/a.rs",
                "pub fn a() -> String { format!(\"{}\", super::super::helper::enabled()) }\n",
            ),
            (
                "xtask/src/ci_plan/b.rs",
                "pub fn b() -> bool { assert!(super::STAYS_INSIDE); }\n",
            ),
        ]));
        let errors = closure_errors(&paths(ONLY_PLANNER), NO_TRIGGERS, &sources);
        assert_eq!(errors, vec![uncovered("helper")]);
    }

    #[test]
    fn planner_files_outside_the_paths_and_a_missing_planner_root_are_rejected() {
        // 计划器根模块目录里有文件没被计划器路径覆盖。
        let mut sources = fixture("pub fn run() {}\n");
        sources.insert(
            "xtask/src/ci_plan/loose.rs".to_owned(),
            "pub fn loose() {}\n".to_owned(),
        );
        let errors = closure_errors(
            &paths(&["xtask/src/ci_plan.rs", "xtask/src/ci_plan/a.rs"]),
            NO_TRIGGERS,
            &sources,
        );
        assert_eq!(
            errors,
            vec!["模块 `ci_plan` 的源码 `xtask/src/ci_plan/loose.rs` 不在注册表的计划器路径里"]
        );
        // 计划器路径里没有根模块文件：检查空转，直接判违例。
        assert_eq!(
            closure_errors(&paths(&["xtask/src/ci_plan/**"]), NO_TRIGGERS, &sources),
            vec![format!(
                "注册表的计划器路径须包含 {PLANNER_ROOT}，否则这道检查空转"
            )]
        );
    }

    #[test]
    fn module_depth_counts_named_files_but_not_mod_rs() {
        for (path, depth) in [
            ("xtask/src/main.rs", 0),
            ("xtask/src/ci_plan.rs", 1),
            ("xtask/src/ci_plan/mod.rs", 1),
            ("xtask/src/ci_plan/a.rs", 2),
            ("xtask/src/ci_plan/a/mod.rs", 2),
            ("xtask/src/ci_plan/a/b.rs", 3),
            ("xtask/src/ci_plan/a/b/c/mod.rs", 4),
        ] {
            assert_eq!(module_depth(path), depth, "{path}");
        }
    }
}
