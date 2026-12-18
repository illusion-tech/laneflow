//! 成员清单按内容分级（合同 §3.1、§6，#1784）。
//!
//! 分级只回答一个问题：这次改动是否只由可收窄的追加构成。可收窄的
//! 追加只改变改动包自己的构建——新增非默认 feature（只引用既有的 feature
//! 与依赖，不带来新的依赖声明；不与可选依赖同名，也不首次用 `dep:x` 引用
//! 可选依赖，那会让 Cargo 不再生成它的隐式 feature）、新增测试 / 示例 /
//! 基准目标（不顶替基线里已有的目标，含 Cargo 自动发现的）、白名单内的
//! 包元数据键。既有键的任何改动或删除、首次出现的 `default`、依赖声明、
//! `[lib]`、二进制目标，以及解析不清的情况，一律判全量。允许哪些键是
//! 注册表数据。
//!
//! 判定只看结构：基线清单必须原样包含在候选清单里，数组只允许在末尾追加。
//! 新增的叶子再逐个对照可收窄的范围。写法差异（行内表与标准表、键的
//! 先后）不影响结论。

use std::collections::BTreeSet;

use toml::{Table, Value};

use super::ManifestRules;

/// 新增目标里可以收窄的类型；其余（bin、lib）写进注册表也无效。
pub(super) const NARROWABLE_TARGET_KINDS: &[&str] = &["test", "example", "bench"];

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ManifestGrade {
    /// 只含可收窄的追加；内容是逐条说明，写进计划 summary。
    Narrowable(Vec<String>),
    /// 仍然全量；内容是哪一处导致。
    Full(String),
}

/// 判断新增目标时要用到的基线事实，按需读取；读不到时返回 `Err`，
/// 调用方判全量。
pub(super) struct BaseFacts<'a> {
    /// 基线提交里包目录下某个子目录（`tests`、`examples`、`benches`）里的
    /// 文件，包内相对路径（`tests/x.rs`、`tests/x/main.rs`）。Cargo 从这些
    /// 目录自动发现目标。
    pub files: &'a dyn Fn(&str) -> Result<BTreeSet<String>, String>,
    /// 根清单 `[workspace.package] edition`；成员写 `edition.workspace = true`
    /// 时 edition 继承自它。
    pub workspace_edition: &'a dyn Fn() -> Result<Option<String>, String>,
}

pub(super) fn grade(
    rules: &ManifestRules,
    base: &str,
    head: &str,
    facts: &BaseFacts,
) -> ManifestGrade {
    let old: Table = match toml::from_str(base) {
        Ok(value) => value,
        Err(error) => return ManifestGrade::Full(format!("基线清单无法解析：{error}")),
    };
    let new: Table = match toml::from_str(head) {
        Ok(value) => value,
        Err(error) => return ManifestGrade::Full(format!("候选清单无法解析：{error}")),
    };
    let mut additions = Vec::new();
    if let Err(reason) = retain_old(&old, &new, &[], &mut additions) {
        return ManifestGrade::Full(reason);
    }
    let mut notes = Vec::with_capacity(additions.len());
    for (path, value) in &additions {
        match classify_addition(rules, &old, path, value, facts) {
            Ok(note) => notes.push(note),
            Err(reason) => return ManifestGrade::Full(reason),
        }
    }
    // 基线里的隐式 feature 一个都不能少。追加的内容里能让它消失的只有一种
    // 写法还没被上面拦下：新 feature 首次用 `dep:x` 引用某个可选依赖。
    // （同名的新 feature 在 `new_feature` 里判全量。）
    if let Some(name) = implicit_features(&old)
        .difference(&implicit_features(&new))
        .next()
    {
        return ManifestGrade::Full(format!(
            "基线里的隐式 feature `{name}` 在候选清单里消失了：features 表里新增了对它的 `dep:{name}` 引用，依赖方的 `{name}/…` 引用与已有目标的 `required-features` 随之失效"
        ));
    }
    ManifestGrade::Narrowable(notes)
}

/// 新增叶子在清单里的位置：表键，或数组下标。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Key(String),
    Index(usize),
}

fn show(path: &[Seg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            Seg::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            Seg::Index(index) => out.push_str(&format!("[{index}]")),
        }
    }
    out
}

fn child(prefix: &[Seg], seg: Seg) -> Vec<Seg> {
    let mut path = prefix.to_vec();
    path.push(seg);
    path
}

/// 基线表必须原样包含在候选表里；多出来的键记入 `additions`。
fn retain_old(
    old: &Table,
    new: &Table,
    prefix: &[Seg],
    additions: &mut Vec<(Vec<Seg>, Value)>,
) -> Result<(), String> {
    for (key, before) in old.iter() {
        let Some(after) = new.get(key) else {
            return Err(format!(
                "删除了 `{}`",
                show(&child(prefix, Seg::Key(key.to_owned())))
            ));
        };
        retain_value(before, after, prefix, key, additions)?;
    }
    for (key, value) in new.iter() {
        if !old.contains_key(key) {
            additions.push((child(prefix, Seg::Key(key.to_owned())), value.clone()));
        }
    }
    Ok(())
}

fn retain_value(
    before: &Value,
    after: &Value,
    prefix: &[Seg],
    key: &str,
    additions: &mut Vec<(Vec<Seg>, Value)>,
) -> Result<(), String> {
    let path = child(prefix, Seg::Key(key.to_owned()));
    match (before, after) {
        (Value::Table(a), Value::Table(b)) => retain_old(a, b, &path, additions),
        // 数组只允许在末尾追加：既有元素逐位不变，顺序调换也算改动。
        (Value::Array(a), Value::Array(b))
            if a.len() <= b.len() && a.iter().zip(b).all(|(x, y)| x == y) =>
        {
            for (index, extra) in b.iter().enumerate().skip(a.len()) {
                additions.push((child(&path, Seg::Index(index)), extra.clone()));
            }
            Ok(())
        }
        _ if before == after => Ok(()),
        _ => Err(format!("改动了既有的 `{}`", show(&path))),
    }
}

/// 清单里的依赖表：根上的三张，加各 target 段里的三张。
fn dependency_tables(manifest: &Table) -> Vec<&Table> {
    const SECTIONS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut roots = vec![manifest];
    if let Some(Value::Table(targets)) = manifest.get("target") {
        roots.extend(targets.values().filter_map(Value::as_table));
    }
    let mut tables = Vec::new();
    for root in roots {
        for section in SECTIONS {
            if let Some(Value::Table(table)) = root.get(section) {
                tables.push(table);
            }
        }
    }
    tables
}

/// 清单里声明的依赖名，用于核对新 feature 的引用是否指向既有依赖。
/// 重命名的依赖按清单里的键名计。
fn declared_dependencies(manifest: &Table) -> BTreeSet<String> {
    dependency_tables(manifest)
        .into_iter()
        .flat_map(|table| table.keys().cloned())
        .collect()
}

/// 可选依赖的键名。
fn optional_dependencies(manifest: &Table) -> BTreeSet<String> {
    dependency_tables(manifest)
        .into_iter()
        .flatten()
        .filter(|(_, value)| {
            value
                .as_table()
                .and_then(|table| table.get("optional"))
                .and_then(Value::as_bool)
                == Some(true)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Cargo 会为清单生成的隐式 feature：每个可选依赖一个同名的，除非已有同名
/// 的显式 feature，或 features 表里任何地方用 `dep:x` 引用过它。`x?/f` 这类
/// 弱引用不算。两版清单的这一集合要一样多：少一个，依赖方的 `x/…` 引用与
/// 已有目标的 `required-features` 就失效了， Cargo 会跳过那些目标。
fn implicit_features(manifest: &Table) -> BTreeSet<String> {
    let empty = Table::new();
    let features = manifest
        .get("features")
        .and_then(Value::as_table)
        .unwrap_or(&empty);
    let referenced: BTreeSet<&str> = features
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|item| item.strip_prefix("dep:"))
        .collect();
    optional_dependencies(manifest)
        .into_iter()
        .filter(|name| !features.contains_key(name) && !referenced.contains(name.as_str()))
        .collect()
}

/// feature 列表的一项是否只指向既有的东西：既有 feature、既有的可选依赖
/// （`dep:x`）、既有依赖的某个 feature（`x/f`、`x?/f`）。
fn references_existing(item: &str, features: &Table, dependencies: &BTreeSet<String>) -> bool {
    if features.contains_key(item) {
        return true;
    }
    if let Some(dependency) = item.strip_prefix("dep:") {
        return dependencies.contains(dependency);
    }
    match item.split_once('/') {
        Some((dependency, _)) => dependencies.contains(dependency.trim_end_matches('?')),
        None => false,
    }
}

/// 基线清单里所有目标（lib、bin、test、example、bench）的 `required-features`
/// 引用到的名字。
fn required_feature_names(manifest: &Table) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut collect = |target: &Table| {
        if let Some(Value::Array(required)) = target.get("required-features") {
            names.extend(required.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    };
    for kind in ["lib", "bin", "test", "example", "bench"] {
        match manifest.get(kind) {
            Some(Value::Table(target)) => collect(target),
            Some(Value::Array(targets)) => {
                for target in targets.iter().filter_map(Value::as_table) {
                    collect(target);
                }
            }
            _ => {}
        }
    }
    names
}

fn classify_addition(
    rules: &ManifestRules,
    old: &Table,
    path: &[Seg],
    value: &Value,
    facts: &BaseFacts,
) -> Result<String, String> {
    // 既有的 feature 与 `default` 都没动（动了在 `retain_old` 已判全量），
    // 所以落到 `features` 下的新增键一定是新 feature，也不会被默认启用——
    // 首次出现的 `default` 除外。与可选依赖同名也除外：基线里有隐式 feature 时
    // 等于改写依赖方已经在启用的 feature；没有时本可收窄，保守起见一律全量。
    // 这些都会波及闭包之外共享依赖的包。
    let new_feature = |old: &Table, name: &str, value: &Value| -> Result<String, String> {
        if name == "default" {
            return Err("新增了 `features.default`".to_owned());
        }
        if optional_dependencies(old).contains(name) {
            return Err(format!(
                "新增的 feature `{name}` 与既有可选依赖同名：基线里有隐式 feature 时等于改写依赖方可能已在启用的 feature"
            ));
        }
        // 基线里已有目标的 required-features 引用着这个名字（悬空引用）：新
        // feature 一出现，那个目标就从「不满足」变成可能运行。
        if required_feature_names(old).contains(name) {
            return Err(format!(
                "新增的 feature `{name}` 是基线里某个目标的 required-features 已经引用的名字，那个目标的运行条件会变"
            ));
        }
        let items = value
            .as_array()
            .ok_or_else(|| format!("新增的 feature `{name}` 不是列表"))?;
        let empty = Table::new();
        let features = old
            .get("features")
            .and_then(Value::as_table)
            .unwrap_or(&empty);
        let dependencies = declared_dependencies(old);
        for item in items {
            let Some(item) = item.as_str() else {
                return Err(format!("新增的 feature `{name}` 含非字符串项"));
            };
            if !references_existing(item, features, &dependencies) {
                return Err(format!(
                    "新增的 feature `{name}` 引用了 `{item}`，它不是既有的 feature 或依赖"
                ));
            }
        }
        Ok(format!("新增非默认 feature `{name}`"))
    };
    let narrowable_kind = |kind: &str| rules.new_target_kinds.iter().any(|allowed| allowed == kind);
    match path {
        // 既有的 `[[test]]` 这类数组在末尾多出的一个目标。
        [Seg::Key(kind), Seg::Index(_)] if narrowable_kind(kind) => {
            new_target(rules, old, kind, value, facts)
        }
        // 清单里第一次出现的目标数组：逐个元素核对。
        [Seg::Key(kind)] if narrowable_kind(kind) => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("`{kind}` 不是目标数组"))?;
            let mut notes = Vec::new();
            for item in items {
                notes.push(new_target(rules, old, kind, item, facts)?);
            }
            Ok(notes.join("、"))
        }
        [Seg::Key(section), Seg::Key(name)] if section == "features" => {
            new_feature(old, name, value)
        }
        // 清单里第一次出现 features 表：里面的键都是新 feature，彼此不能引用。
        [Seg::Key(section)] if section == "features" => {
            let features = value.as_table().ok_or("新增的 features 不是表")?;
            let mut notes = Vec::new();
            for (name, list) in features {
                notes.push(new_feature(old, name, list)?);
            }
            Ok(notes.join("、"))
        }
        [Seg::Key(package), rest @ ..] if package == "package" => {
            let allowed = match rest.first() {
                Some(Seg::Key(key)) if key == "metadata" => true,
                Some(Seg::Key(key)) => rules.package_metadata_keys.iter().any(|k| k == key),
                _ => false,
            };
            if allowed {
                Ok(format!("新增包元数据 `{}`", show(path)))
            } else {
                Err(format!("新增了 `{}`", show(path)))
            }
        }
        _ => Err(format!("新增了 `{}`", show(path))),
    }
}

/// 可收窄的目标种类，以及 Cargo 自动发现它们的包目录。
const TARGET_DIRECTORIES: [(&str, &str); 3] = [
    ("test", "tests"),
    ("example", "examples"),
    ("bench", "benches"),
];

/// 一个新增目标的核对：必须是表，键都在白名单内，并且不与基线里已有的
/// 目标（显式声明的、Cargo 自动发现的）同名或同路径。
fn new_target(
    rules: &ManifestRules,
    old: &Table,
    kind: &str,
    value: &Value,
    facts: &BaseFacts,
) -> Result<String, String> {
    let table = value
        .as_table()
        .ok_or_else(|| format!("`[{kind}]` 的新增元素不是目标表"))?;
    if let Some(unlisted) = table.keys().find(|key| {
        !rules
            .target_keys
            .iter()
            .any(|allowed| allowed.as_str() == *key)
    }) {
        return Err(format!(
            "新增的 `{kind}` 目标带了未列入白名单的键 `{unlisted}`"
        ));
    }
    let name = table.get("name").and_then(Value::as_str);
    let path = match table.get("path").and_then(Value::as_str) {
        Some(path) => Some(package_path(path).ok_or_else(|| {
            format!("新增的 `{kind}` 目标的 path `{path}` 含 `..` 或反斜杠，无法确认它是不是新目标")
        })?),
        None => None,
    };
    if name.is_none() && path.is_none() {
        return Err(format!(
            "新增的 `{kind}` 目标既没有 name 也没有 path，无法确认它是不是新目标"
        ));
    }
    let label = name.or(path.as_deref()).unwrap_or("(未命名)");
    check_new_target(old, kind, name, path.as_deref(), facts)
        .map_err(|reason| format!("新增的 `{kind}` 目标 `{label}` {reason}"))?;
    Ok(format!("新增{kind}目标 `{label}`"))
}

/// 目标的 `path` 归一成包内相对路径：`/` 分隔，去掉空段与 `.`。Cargo 比较
/// 路径时按分量比，`..` 比不出结果，反斜杠只在 Windows 上算分隔符：这两种
/// 写法返回 `None`，调用方判全量。
fn package_path(path: &str) -> Option<String> {
    if path.contains('\\') || path.split('/').any(|segment| segment == "..") {
        return None;
    }
    Some(
        path.split('/')
            .filter(|segment| !segment.is_empty() && *segment != ".")
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// Cargo 在包的 `tests` / `examples` / `benches` 目录下自动发现的目标：只看
/// 这一层，`<名字>.rs` 与含 `main.rs` 的 `<名字>/`，点开头的条目不算。
/// 返回（名称，包内相对路径）。
fn inferred_targets(directory: &str, files: &BTreeSet<String>) -> Vec<(String, String)> {
    let prefix = format!("{directory}/");
    files
        .iter()
        .filter_map(|path| {
            let inner = path.strip_prefix(&prefix)?;
            let mut rest = inner.split('/');
            let first = rest.next()?;
            if first.starts_with('.') {
                return None;
            }
            match (rest.next(), rest.next()) {
                (None, None) => first
                    .strip_suffix(".rs")
                    .map(|name| (name.to_owned(), path.clone())),
                (Some("main.rs"), None) => Some((first.to_owned(), path.clone())),
                _ => None,
            }
        })
        .collect()
}

/// 新增的显式目标不能是基线里已有的目标（合同 §6：已有目标的定义不变）。
/// Cargo 按种类把显式声明与自动发现的目标合并，同名或同路径的自动目标被
/// 显式的顶替，运行条件（`required-features`、`test`）随之而变；与基线里
/// 显式声明的目标重名则是 Cargo 直接报错。2015 edition 下显式声明一出现，
/// 其余自动发现的目标会全部关掉。
fn check_new_target(
    old: &Table,
    kind: &str,
    name: Option<&str>,
    path: Option<&str>,
    facts: &BaseFacts,
) -> Result<(), String> {
    let (_, directory) = *TARGET_DIRECTORIES
        .iter()
        .find(|(allowed, _)| *allowed == kind)
        .ok_or_else(|| format!("的种类 `{kind}` 不在可收窄的范围里"))?;
    // 自动发现开关按目录名拼：autotests、autoexamples、autobenches。
    let flag = format!("auto{directory}");
    let autodiscover = old
        .get("package")
        .and_then(|package| package.get(&flag))
        .and_then(Value::as_bool);
    let explicit: Vec<(Option<&str>, Option<String>)> = old
        .get(kind)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
        .map(|target| {
            (
                target.get("name").and_then(Value::as_str),
                target
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(package_path),
            )
        })
        .collect();
    for (existing_name, existing_path) in &explicit {
        if name.is_some_and(|name| Some(name) == *existing_name)
            || path.is_some_and(|path| Some(path) == existing_path.as_deref())
        {
            return Err("与基线里显式声明的目标同名或同路径".to_owned());
        }
    }
    let inferred = if autodiscover == Some(false) {
        Vec::new()
    } else {
        let files = (facts.files)(directory)
            .map_err(|error| format!("所在包的基线目录清单读不到：{error}"))?;
        inferred_targets(directory, &files)
    };
    for (existing_name, existing_path) in &inferred {
        if name == Some(existing_name) || path == Some(existing_path) {
            return Err(format!(
                "与基线里 Cargo 自动发现的 `{kind}` 目标 `{existing_name}`（`{existing_path}`）同名或同路径，显式声明会顶替它"
            ));
        }
    }
    if explicit.is_empty()
        && autodiscover.is_none()
        && !inferred.is_empty()
        && legacy_edition(old, facts)?
    {
        return Err(
            "所在包是 2015 edition：显式声明一出现，Cargo 就不再自动发现其余目标".to_owned(),
        );
    }
    Ok(())
}

/// 基线清单所在的包是不是 2015 edition；没写 edition 时 Cargo 按 2015 算。
fn legacy_edition(old: &Table, facts: &BaseFacts) -> Result<bool, String> {
    let edition = match old
        .get("package")
        .and_then(|package| package.get("edition"))
    {
        None => return Ok(true),
        Some(Value::String(edition)) => edition.clone(),
        Some(Value::Table(inherit))
            if inherit.get("workspace").and_then(Value::as_bool) == Some(true) =>
        {
            (facts.workspace_edition)()?.ok_or_else(|| {
                "的 edition 继承自 workspace，基线的根清单里没有 `workspace.package.edition`"
                    .to_owned()
            })?
        }
        Some(_) => return Err("的 `package.edition` 写法无法确认".to_owned()),
    };
    Ok(edition == "2015")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn rules() -> ManifestRules {
        super::super::Registry::parse(super::super::REGISTRY_TOML)
            .expect("内置注册表须可解析")
            .manifest
    }

    const BASE: &str = r#"
[package]
name = "laneflow-leaf"
version = "0.1.0"
edition = "2021"
description = "leaf"

[features]
default = ["std"]
std = []
allocation = ["dep:stats_alloc", "laneflow-runtime/execution-evidence"]

[dependencies]
laneflow-runtime = { path = "../runtime" }
stats_alloc = { version = "0.2", optional = true }

[dev-dependencies]
serde_json = "1"

[lints.rust]
unsafe_code = "allow"
"#;

    /// 按给定的基线事实分级：包目录里有这些文件（包内相对路径），
    /// workspace 的 edition 是这个值（或读不到）。
    fn around(
        base: &str,
        head: &str,
        files: &[(&str, &[&str])],
        workspace_edition: Result<&str, &str>,
    ) -> ManifestGrade {
        let files: BTreeMap<&str, BTreeSet<String>> = files
            .iter()
            .map(|(directory, names)| {
                (
                    *directory,
                    names.iter().map(|name| (*name).to_owned()).collect(),
                )
            })
            .collect();
        let list = move |directory: &str| {
            Ok::<BTreeSet<String>, String>(files.get(directory).cloned().unwrap_or_default())
        };
        let edition = move || match workspace_edition {
            Ok(edition) => Ok::<Option<String>, String>(Some(edition.to_owned())),
            Err(error) => Err(error.to_owned()),
        };
        super::grade(
            &rules(),
            base,
            head,
            &BaseFacts {
                files: &list,
                workspace_edition: &edition,
            },
        )
    }

    /// 基线里没有会被自动发现的文件，workspace 是 2024 edition。
    fn grade(base: &str, head: &str) -> ManifestGrade {
        around(base, head, &[], Ok("2024"))
    }

    fn full_reason(graded: ManifestGrade) -> String {
        match graded {
            ManifestGrade::Full(reason) => reason,
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
    }

    fn narrow(head: impl AsRef<str>) -> Vec<String> {
        match grade(BASE, head.as_ref()) {
            ManifestGrade::Narrowable(notes) => notes,
            ManifestGrade::Full(reason) => panic!("应可收窄，却判了全量：{reason}"),
        }
    }

    fn full(head: impl AsRef<str>, expected: &str) {
        match grade(BASE, head.as_ref()) {
            ManifestGrade::Full(reason) => assert!(reason.contains(expected), "{reason}"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
    }

    #[test]
    fn unchanged_manifest_has_no_additions() {
        assert_eq!(grade(BASE, BASE), ManifestGrade::Narrowable(Vec::new()));
    }

    #[test]
    fn new_non_default_feature_narrows_only_when_it_references_existing_things() {
        // #1481 的形态：新 feature 只启用既有的可选依赖。
        assert_eq!(
            narrow(BASE.replace(
                "[features]\n",
                "[features]\nverification-cost-counts = [\"dep:stats_alloc\"]\n"
            )),
            ["新增非默认 feature `verification-cost-counts`"]
        );
        let head = BASE.replace(
            "[features]\n",
            "[features]\ntracing = [\"std\", \"laneflow-runtime/motion-trace\", \"stats_alloc?/detailed\"]\n",
        );
        assert_eq!(narrow(head), ["新增非默认 feature `tracing`"]);
        // 既不是既有 feature，也不是 `x/f` 形态的依赖引用。
        let head = BASE.replace("[features]\n", "[features]\nbad = [\"laneflow-runtime\"]\n");
        full(&head, "引用了 `laneflow-runtime`");
        let head = BASE.replace("[features]\n", "[features]\nbad = [\"not-a-feature\"]\n");
        full(&head, "引用了 `not-a-feature`");
    }

    #[test]
    fn new_feature_with_a_new_dependency_declaration_stays_full() {
        let head = BASE
            .replace(
                "stats_alloc = { version = \"0.2\", optional = true }",
                "stats_alloc = { version = \"0.2\", optional = true }\nnew-crate = { version = \"1\", optional = true }",
            )
            .replace("allocation = [", "with-new = [\"dep:new-crate\"]\nallocation = [");
        full(&head, "新增了 `dependencies.new-crate`");
    }

    #[test]
    fn first_default_and_implicit_feature_override_stay_full() {
        // 原先没有 default：首次出现就改变了默认配置，共享依赖的 feature
        // 合并结果随之而变。
        let no_default = BASE.replace("default = [\"std\"]\n", "");
        assert!(!no_default.contains("default"), "{no_default}");
        let head = no_default.replace("std = []", "std = []\ndefault = [\"allocation\"]");
        match grade(&no_default, &head) {
            ManifestGrade::Full(reason) => assert_eq!(reason, "新增了 `features.default`"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
        let without_features = BASE.replace(
            "[features]\ndefault = [\"std\"]\nstd = []\nallocation = [\"dep:stats_alloc\", \"laneflow-runtime/execution-evidence\"]\n",
            "",
        );
        assert!(!without_features.contains("features"), "{without_features}");
        let head = without_features.clone() + "\n[features]\ndefault = [\"std\"]\nstd = []\n";
        match grade(&without_features, &head) {
            ManifestGrade::Full(reason) => assert_eq!(reason, "新增了 `features.default`"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
        // 与可选依赖同名的新 feature 一律全量。基线里有隐式 feature 时（features
        // 表没有用 `dep:` 引用过它）等于改写它：依赖方清单里写着的
        // `x/stats_alloc` 会连带启用别的东西。
        let implicit = BASE.replace("\"dep:stats_alloc\"", "\"stats_alloc\"");
        assert_ne!(implicit, BASE);
        assert!(!implicit.contains("dep:"), "{implicit}");
        let head = implicit.replace(
            "[features]\n",
            "[features]\nstats_alloc = [\"laneflow-runtime/execution-evidence\"]\n",
        );
        let why = full_reason(around(&implicit, &head, &[], Ok("2024")));
        assert!(why.contains("与既有可选依赖同名"), "{why}");
        // 已被 `dep:` 引用过、没有隐式 feature 的可选依赖，起同名也保守判全量。
        let head = BASE.replace(
            "[features]\n",
            "[features]\nstats_alloc = [\"laneflow-runtime/execution-evidence\"]\n",
        );
        let why = full_reason(around(BASE, &head, &[], Ok("2024")));
        assert!(why.contains("与既有可选依赖同名"), "{why}");
    }

    /// 评审给的反例：可选依赖在基线里有隐式 feature，已有目标的
    /// required-features 引用它。新 feature 首次写入 `dep:x`，Cargo 就不再
    /// 生成这个隐式 feature，那个目标即使没启用新 feature 也会被跳过。
    #[test]
    fn dep_reference_that_retires_an_implicit_feature_stays_full() {
        let leaf = "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nserde = { version = \"1\", optional = true }\n\n[[test]]\nname = \"roundtrip\"\nrequired-features = [\"serde\"]\n\n[features]\ndefault = [\"serde/derive\"]\n";
        let head = leaf.replace("[features]\n", "[features]\njson = [\"dep:serde\"]\n");
        let reason = full_reason(around(leaf, &head, &[], Ok("2024")));
        assert!(
            reason.contains("隐式 feature `serde` 在候选清单里消失了"),
            "{reason}"
        );
        // features 表是这次才出现的：逐个元素核对过之后同样要查隐式 feature。
        let bare = leaf.replace("[features]\ndefault = [\"serde/derive\"]\n", "");
        assert!(!bare.contains("[features]"), "{bare}");
        let head = bare.to_owned() + "\n[features]\njson = [\"dep:serde\"]\n";
        let reason = full_reason(around(&bare, &head, &[], Ok("2024")));
        assert!(reason.contains("隐式 feature `serde`"), "{reason}");
        // 基线里的弱引用 `serde?/…` 不取消隐式 feature，挡不住这次消失。
        let weak = leaf.replace(
            "default = [\"serde/derive\"]\n",
            "default = [\"serde/derive\"]\ncheap = [\"serde?/alloc\"]\n",
        );
        let head = weak.replace("[features]\n", "[features]\njson = [\"dep:serde\"]\n");
        let reason = full_reason(around(&weak, &head, &[], Ok("2024")));
        assert!(reason.contains("隐式 feature `serde`"), "{reason}");
        // 对照：基线里已经用过 `dep:serde`，隐式 feature 本来就不存在，再引用
        // 一次、或追加一个不同名的 feature，都不改变什么。
        let used = leaf.replace(
            "default = [\"serde/derive\"]\n",
            "default = [\"serde/derive\"]\nfast = [\"dep:serde\"]\n",
        );
        let head = used.replace("[features]\n", "[features]\njson = [\"dep:serde\"]\n");
        assert_eq!(
            around(&used, &head, &[], Ok("2024")),
            ManifestGrade::Narrowable(vec!["新增非默认 feature `json`".to_owned()])
        );
        let head = used.replace("[features]\n", "[features]\nyaml = [\"serde/derive\"]\n");
        assert_eq!(
            around(&used, &head, &[], Ok("2024")),
            ManifestGrade::Narrowable(vec!["新增非默认 feature `yaml`".to_owned()])
        );
    }

    /// 三种目标的自动发现开关：autotests、autoexamples、autobenches。开关名
    /// 按目录名拼，拼错会把关掉自动发现的新目标误报成顶替已有目标。
    #[test]
    fn autodiscovery_switches_are_read_for_every_target_kind() {
        let files: &[(&str, &[&str])] = &[
            ("tests", &["tests/adapter.rs"]),
            ("examples", &["examples/demo.rs"]),
            ("benches", &["benches/speed.rs"]),
        ];
        for (kind, flag, name, path) in [
            ("test", "autotests", "adapter", "tests/adapter.rs"),
            ("example", "autoexamples", "demo", "examples/demo.rs"),
            ("bench", "autobenches", "speed", "benches/speed.rs"),
        ] {
            let declared = format!("[[{kind}]]\nname = \"{name}\"\npath = \"{path}\"\n");
            // 基线关掉了自动发现：显式声明顶替不了谁。
            let off = format!(
                "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{flag} = false\n"
            );
            assert_eq!(
                around(&off, &format!("{off}{declared}"), files, Ok("2024")),
                ManifestGrade::Narrowable(vec![format!("新增{kind}目标 `{name}`")]),
                "{kind}：基线关掉了自动发现"
            );
            // 开关显式打开：同名同路径的显式目标顶替自动发现的那个。
            let on = format!(
                "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{flag} = true\n"
            );
            let reason = full_reason(around(&on, &format!("{on}{declared}"), files, Ok("2024")));
            assert!(
                reason.contains(&format!("自动发现的 `{kind}` 目标 `{name}`")),
                "{kind}：{reason}"
            );
        }
    }

    /// 基线里已有目标的 required-features 悬空引用着某个名字（Cargo 只警告）：
    /// 新 feature 与它同名，那个目标就从「不满足」变成可能运行，运行条件变了。
    #[test]
    fn new_feature_named_by_an_existing_targets_required_features_stays_full() {
        let gated = BASE.replace(
            "[lints.rust]",
            "[[test]]\nname = \"gated\"\npath = \"src/gated.rs\"\nrequired-features = [\"flag\"]\n\n[[bench]]\nname = \"curve\"\nharness = false\nrequired-features = [\"flag\"]\n\n[lints.rust]",
        );
        assert_ne!(gated, BASE);
        let head = gated.replace("[features]\n", "[features]\nflag = [\"std\"]\n");
        let reason = full_reason(around(&gated, &head, &[], Ok("2024")));
        assert!(
            reason.contains("required-features 已经引用的名字"),
            "{reason}"
        );
        // 对照：新 feature 与既有目标的 required-features 无关时照旧可收窄。
        let head = gated.replace("[features]\n", "[features]\nunrelated = [\"std\"]\n");
        assert_eq!(
            around(&gated, &head, &[], Ok("2024")),
            ManifestGrade::Narrowable(vec!["新增非默认 feature `unrelated`".to_owned()])
        );
    }

    /// #1784 的验收样本：#1501 整单因 workflow 与计划器同改而全量，这里
    /// 只看它两份清单差异里相关的段，都应是可收窄的追加。
    #[test]
    fn issue_1501_manifest_diffs_are_narrowable_additions() {
        let runtime_base = "[features]\nplacement-fixtures = []\nmotion-kernel-evidence = []\nexecution-evidence = []\n\n[dependencies]\nblake3 = \"1.8\"\n";
        let runtime_head = runtime_base.replace(
            "execution-evidence = []\n",
            "execution-evidence = []\n# 默认关闭。#1500 只读运动诊断，记录选定车辆的停止查询与运动求值；宿主构建不要打开。\nmotion-trace = []\n",
        );
        assert_eq!(
            grade(runtime_base, &runtime_head),
            ManifestGrade::Narrowable(vec!["新增非默认 feature `motion-trace`".to_owned()])
        );
        let scenario_base = "[features]\nplacement-fixtures = [\"laneflow-runtime/placement-fixtures\"]\n\n[dependencies]\nlaneflow-runtime = { version = \"0.0.0\", path = \"../laneflow-runtime\" }\n";
        let scenario_head = scenario_base.replace(
            "[features]\nplacement-fixtures = [\"laneflow-runtime/placement-fixtures\"]\n",
            "[features]\nplacement-fixtures = [\"laneflow-runtime/placement-fixtures\"]\nmotion-trace = [\"laneflow-runtime/motion-trace\"]\n\n[[test]]\nname = \"signalized_corridor_yellow_trace\"\nrequired-features = [\"motion-trace\"]\n",
        );
        assert_eq!(
            grade(scenario_base, &scenario_head),
            ManifestGrade::Narrowable(vec![
                "新增非默认 feature `motion-trace`".to_owned(),
                "新增test目标 `signalized_corridor_yellow_trace`".to_owned(),
            ])
        );
    }

    #[test]
    fn first_ever_target_array_and_features_table_are_graded_element_by_element() {
        // 清单里原先没有 `[[bench]]`。
        assert_eq!(
            narrow(BASE.to_owned() + "\n[[bench]]\nname = \"speed\"\nharness = false\n"),
            ["新增bench目标 `speed`"]
        );
        full(
            BASE.to_owned() + "\n[[test]]\nname = \"odd\"\ncrate-type = [\"bin\"]\n",
            "未列入白名单的键 `crate-type`",
        );
        // 原先没有 features 表：新 feature 只能引用既有依赖，彼此不能引用。
        // 这份基线里 stats_alloc 有隐式 feature，新 feature 只能引用依赖的某个
        // feature；写 `dep:stats_alloc` 会让隐式 feature 消失，见下。
        let without_features = BASE.replace(
            "[features]\ndefault = [\"std\"]\nstd = []\nallocation = [\"dep:stats_alloc\", \"laneflow-runtime/execution-evidence\"]\n",
            "",
        );
        assert!(!without_features.contains("features"), "{without_features}");
        let added = "\n[features]\ncosts = [\"laneflow-runtime/execution-evidence\"]\n";
        let head = without_features.clone() + added;
        assert_eq!(
            grade(&without_features, &head),
            ManifestGrade::Narrowable(vec!["新增非默认 feature `costs`".to_owned()])
        );
        let head = head + "full = [\"costs\"]\n";
        match grade(&without_features, &head) {
            ManifestGrade::Full(reason) => assert!(reason.contains("引用了 `costs`"), "{reason}"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
        let head = without_features.clone() + "\n[features]\ncosts = [\"dep:stats_alloc\"]\n";
        let why = full_reason(around(&without_features, &head, &[], Ok("2024")));
        assert!(
            why.contains("隐式 feature `stats_alloc` 在候选清单里消失了"),
            "{why}"
        );
    }

    #[test]
    fn new_test_example_and_bench_targets_narrow_but_bin_and_lib_do_not() {
        // #1481 的形态：既有的 `[[test]]` 之后再追加一个。
        let one_test = BASE.replace(
            "[lints.rust]",
            "[[test]]\nname = \"harness\"\npath = \"src/harness_tests.rs\"\n\n[lints.rust]",
        );
        let two_tests = one_test.replace(
            "[lints.rust]",
            "[[test]]\nname = \"verification_cost\"\npath = \"src/verification_cost_tests.rs\"\n\n[lints.rust]",
        );
        assert_eq!(
            grade(&one_test, &two_tests),
            ManifestGrade::Narrowable(vec!["新增test目标 `verification_cost`".to_owned()])
        );
        assert_eq!(
            narrow(
                BASE.to_owned()
                    + "\n[[example]]\nname = \"demo\"\nrequired-features = [\"allocation\"]\n"
            ),
            ["新增example目标 `demo`"]
        );
        assert_eq!(
            narrow(BASE.to_owned() + "\n[[bench]]\nname = \"speed\"\nharness = false\n"),
            ["新增bench目标 `speed`"]
        );
        full(
            BASE.to_owned() + "\n[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n",
            "新增了 `bin",
        );
        full(
            BASE.to_owned() + "\n[lib]\ndoctest = false\n",
            "新增了 `lib",
        );
        // 目标带了白名单之外的键。
        full(
            BASE.to_owned() + "\n[[test]]\nname = \"odd\"\ncrate-type = [\"bin\"]\n",
            "未列入白名单的键 `crate-type`",
        );
    }

    /// Urban harness 的形态：两个显式声明的测试目标，`tests/` 下另有 Cargo
    /// 自动发现的测试文件。
    const URBAN: &str = "[package]\nname = \"laneflow-urban-harness\"\nversion = \"0.0.0\"\nedition.workspace = true\n\n[[test]]\nname = \"harness\"\npath = \"src/harness_tests.rs\"\n\n[[test]]\nname = \"verification_cost\"\npath = \"src/verification_cost_tests.rs\"\n";
    const URBAN_FILES: &[(&str, &[&str])] = &[(
        "tests",
        &[
            "tests/adapter.rs",
            "tests/save_resume.rs",
            "tests/sustained.rs",
        ],
    )];

    /// 评审给的反例：追加的 `[[test]]` 与 Cargo 自动发现的 `tests/adapter.rs`
    /// 同名同路径，键都在白名单内，但 `required-features` 让专项用的
    /// `--features adapter` 跑不到它。已有目标的运行条件变了，判全量。
    #[test]
    fn appended_target_that_replaces_an_existing_target_stays_full() {
        let appended = |table: &str| format!("{URBAN}\n{table}");
        for (table, expected) in [
            (
                "[[test]]\nname = \"adapter\"\npath = \"tests/adapter.rs\"\nrequired-features = [\"allocation\"]\n",
                "自动发现的 `test` 目标 `adapter`",
            ),
            // 没有 path：按名字顶替。
            (
                "[[test]]\nname = \"adapter\"\nrequired-features = [\"allocation\"]\n",
                "自动发现的 `test` 目标 `adapter`",
            ),
            // 换了名字、同一个文件：按路径顶替。
            (
                "[[test]]\nname = \"adapter_suite\"\npath = \"tests/adapter.rs\"\n",
                "自动发现的 `test` 目标 `adapter`",
            ),
            (
                "[[test]]\npath = \"./tests/adapter.rs\"\n",
                "自动发现的 `test` 目标 `adapter`",
            ),
            // 与基线里显式声明的目标重名、同路径：Cargo 直接报错。
            (
                "[[test]]\nname = \"harness\"\npath = \"src/other.rs\"\n",
                "与基线里显式声明的目标同名或同路径",
            ),
            (
                "[[test]]\nname = \"harness_again\"\npath = \"src/harness_tests.rs\"\n",
                "与基线里显式声明的目标同名或同路径",
            ),
            // 说不清的：既没有 name 也没有 path；路径带 `..`。
            (
                "[[test]]\nrequired-features = [\"allocation\"]\n",
                "既没有 name 也没有 path",
            ),
            (
                "[[test]]\nname = \"elsewhere\"\npath = \"tests/../tests/adapter.rs\"\n",
                "含 `..` 或反斜杠",
            ),
        ] {
            let graded = around(URBAN, &appended(table), URBAN_FILES, Ok("2024"));
            let reason = full_reason(graded);
            assert!(reason.contains(expected), "{table}：{reason}");
        }
        // 真正的新目标照旧可收窄（#1481 的形态：`src/` 下的测试入口）。
        assert_eq!(
            around(
                URBAN,
                &appended(
                    "[[test]]\nname = \"cost_curves\"\npath = \"src/cost_curves_tests.rs\"\n"
                ),
                URBAN_FILES,
                Ok("2024"),
            ),
            ManifestGrade::Narrowable(vec!["新增test目标 `cost_curves`".to_owned()])
        );
        // 基线关掉了自动发现：显式声明顶替不了谁。
        let no_auto = URBAN.replace(
            "edition.workspace = true\n",
            "edition.workspace = true\nautotests = false\n",
        );
        assert_ne!(no_auto, URBAN);
        assert_eq!(
            around(
                &no_auto,
                &format!("{no_auto}\n[[test]]\nname = \"adapter\"\npath = \"tests/adapter.rs\"\n"),
                URBAN_FILES,
                Ok("2024"),
            ),
            ManifestGrade::Narrowable(vec!["新增test目标 `adapter`".to_owned()])
        );
    }

    /// 2015 edition 下显式声明一出现，其余自动发现的目标全部关掉；目录清单
    /// 与 workspace 的 edition 读不到时也判全量。
    #[test]
    fn first_explicit_target_in_a_2015_package_and_unreadable_facts_stay_full() {
        let files: &[(&str, &[&str])] = &[("tests", &["tests/a.rs"])];
        let append =
            |base: &str| format!("{base}\n[[test]]\nname = \"new\"\npath = \"src/new_tests.rs\"\n");
        let bare = "[package]\nname = \"old\"\nversion = \"0.1.0\"\n";
        // 没写 edition（Cargo 按 2015 算），或写了 2015。
        for base in [bare, &format!("{bare}edition = \"2015\"\n")] {
            let graded = around(base, &append(base), files, Ok("2024"));
            let reason = full_reason(graded);
            assert!(reason.contains("2015 edition"), "{base}：{reason}");
        }
        // 显式打开自动发现，或基线里已有显式声明的目标：其余自动发现的本来
        // 就在，不受影响。
        for base in [
            format!("{bare}edition = \"2015\"\nautotests = true\n"),
            format!(
                "{bare}edition = \"2015\"\n\n[[test]]\nname = \"first\"\npath = \"src/first.rs\"\n"
            ),
        ] {
            assert_eq!(
                around(&base, &append(&base), files, Ok("2024")),
                ManifestGrade::Narrowable(vec!["新增test目标 `new`".to_owned()]),
                "{base}"
            );
        }
        // edition 继承 workspace：根清单是 2024 就不受影响；是 2015、或读不到，
        // 判全量。
        let inherit = format!("{bare}edition.workspace = true\n");
        assert_eq!(
            around(&inherit, &append(&inherit), files, Ok("2024")),
            ManifestGrade::Narrowable(vec!["新增test目标 `new`".to_owned()])
        );
        let graded = around(&inherit, &append(&inherit), files, Ok("2015"));
        assert!(full_reason(graded).contains("2015 edition"));
        let graded = around(&inherit, &append(&inherit), files, Err("没有差异基线"));
        assert!(full_reason(graded).contains("没有差异基线"));
        // 目录清单读不到：说不清就全量。
        let list = |_directory: &str| Err::<BTreeSet<String>, String>("没有差异基线".to_owned());
        let edition = || Ok::<Option<String>, String>(Some("2024".to_owned()));
        let graded = super::grade(
            &rules(),
            &inherit,
            &append(&inherit),
            &BaseFacts {
                files: &list,
                workspace_edition: &edition,
            },
        );
        let reason = full_reason(graded);
        assert!(reason.contains("基线目录清单读不到"), "{reason}");
        assert!(reason.contains("没有差异基线"), "{reason}");
    }

    #[test]
    fn whitelisted_package_metadata_narrows() {
        // 评审给的反例形态：在文件末尾追加 metadata（原先没有这一张表）。
        assert_eq!(
            narrow(BASE.to_owned() + "\n[package.metadata.docs.rs]\nall-features = true\n"),
            ["新增包元数据 `package.metadata`"]
        );
        assert_eq!(
            narrow(BASE.replace(
                "description = \"leaf\"",
                "description = \"leaf\"\nkeywords = [\"a\", \"b\"]\ncategories = [\"simulation\"]"
            )),
            [
                "新增包元数据 `package.categories`",
                "新增包元数据 `package.keywords`"
            ]
        );
    }

    #[test]
    fn edits_to_existing_keys_and_build_configuration_stay_full() {
        full(
            BASE.replace("version = \"0.1.0\"", "version = \"0.2.0\""),
            "改动了既有的 `package.version`",
        );
        full(
            BASE.replace("edition = \"2021\"", "edition = \"2024\""),
            "改动了既有的 `package.edition`",
        );
        full(
            BASE.replace("description = \"leaf\"", "description = \"leaf tool\""),
            "改动了既有的 `package.description`",
        );
        full(
            BASE.replace("default = [\"std\"]", "default = [\"std\", \"allocation\"]"),
            "新增了 `features.default[1]`",
        );
        full(
            BASE.replace(
                "laneflow-runtime = { path = \"../runtime\" }",
                "laneflow-runtime = { path = \"../runtime\", features = [\"execution-evidence\"] }",
            ),
            "新增了 `dependencies.laneflow-runtime.features`",
        );
        let with_dev = BASE.replace(
            "[dev-dependencies]\nserde_json = \"1\"",
            "[dev-dependencies]\nserde_json = \"1\"\nserde = \"1\"",
        );
        full(&with_dev, "新增了 `dev-dependencies.serde`");
        full(
            BASE.replace("unsafe_code = \"allow\"\n", ""),
            "删除了 `lints.rust.unsafe_code`",
        );
        full(
            BASE.replace("stats_alloc = { version = \"0.2\", optional = true }\n", ""),
            "删除了 `dependencies.stats_alloc`",
        );
        // 元数据键白名单之外的 package 键。
        full(
            BASE.replace(
                "description = \"leaf\"",
                "description = \"leaf\"\nbuild = \"build.rs\"",
            ),
            "新增了 `package.build`",
        );
        full(
            BASE.replace(
                "description = \"leaf\"",
                "description = \"leaf\"\nrust-version = \"1.85\"",
            ),
            "新增了 `package.rust-version`",
        );
    }

    #[test]
    fn unparseable_or_non_table_manifests_stay_full() {
        full("this is not toml", "候选清单无法解析");
        match grade("x = [", BASE) {
            ManifestGrade::Full(reason) => assert!(reason.contains("基线清单无法解析"), "{reason}"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
        match grade(BASE, "[package]\nname = \"x\"\nname = \"y\"") {
            ManifestGrade::Full(reason) => assert!(reason.contains("候选清单无法解析"), "{reason}"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
        // 基线是空文档而候选有内容：全部算新增，逐个对照。
        match grade("", "a = 1") {
            ManifestGrade::Full(reason) => assert_eq!(reason, "新增了 `a`"),
            ManifestGrade::Narrowable(notes) => panic!("应判全量，却收窄了：{notes:?}"),
        }
    }

    #[test]
    fn registry_cannot_widen_target_kinds_to_bin_or_lib() {
        let text = super::super::REGISTRY_TOML.replace(
            "new_target_kinds = [\"test\", \"example\", \"bench\"]",
            "new_target_kinds = [\"test\", \"bin\"]",
        );
        assert_ne!(text, super::super::REGISTRY_TOML, "测试依赖注册表里的写法");
        match super::super::Registry::parse(&text) {
            Err(error) => assert!(error.contains("manifest.new_target_kinds"), "{error}"),
            Ok(_) => panic!("bin 不可收窄，注册表应判无效"),
        }
    }

    #[test]
    fn formatting_and_key_order_do_not_change_the_grade() {
        // 同一份内容换个写法：键的先后、多出的空行与注释。
        let rewritten = r#"
# 说明
[package]
edition = "2021"
name = "laneflow-leaf"
description = "leaf"
version = "0.1.0"

[lints.rust]
unsafe_code = "allow"

[dev-dependencies]
serde_json = "1"

[features]
allocation = ["dep:stats_alloc", "laneflow-runtime/execution-evidence"]
default = ["std"]
std = []

[dependencies]
laneflow-runtime = { path = "../runtime" }
stats_alloc = { version = "0.2", optional = true }
"#;
        assert_eq!(
            grade(BASE, rewritten),
            ManifestGrade::Narrowable(Vec::new())
        );
        // 数组顺序调换不算追加。
        full(
            BASE.replace("default = [\"std\"]", "default = [\"allocation\", \"std\"]"),
            "改动了既有的 `features.default`",
        );
    }
}
