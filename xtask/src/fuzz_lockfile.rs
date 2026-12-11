//! fuzz 锁文件跟随根锁文件（#1734）：`fuzz/` 是独立 workspace，自有 `fuzz/Cargo.lock`，
//! Dependabot 只维护根目录。fuzz 锁文件中的外部包（带 `source` 的条目）若在根锁文件中
//! 也有同名外部包，则同一条记录（版本、source、checksum）必须出现在根锁文件中；只有
//! fuzz 使用的 crate 与 path 包不受约束。
//!
//! [`run`]（`check-fuzz-lockfile`）由 `Dependency policy` 必过检查运行；规则见
//! `docs/governance/dependency-security.md` §5.2。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::Deserialize;

use crate::toolchain_pinning::workspace_root;

const ROOT_LOCKFILE: &str = "Cargo.lock";
const FUZZ_LOCKFILE: &str = "fuzz/Cargo.lock";
const FUZZ_MANIFEST: &str = "fuzz/Cargo.toml";

#[derive(Deserialize)]
struct Lockfile {
    #[serde(default)]
    package: Vec<Package>,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
struct Package {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

/// 检查结果：发现清单为空表示通过；两个计数只用于通过时的汇报。
#[derive(Debug)]
struct Report {
    findings: Vec<String>,
    shared: usize,
    fuzz_only: usize,
}

/// `check-fuzz-lockfile` 入口：逐项列出不跟随根锁文件的 fuzz 条目，有任一发现即失败。
pub(crate) fn run() -> Result<(), String> {
    let repo = workspace_root()?;
    let root = parse(ROOT_LOCKFILE, &read_string(&repo.join(ROOT_LOCKFILE))?)?;
    let fuzz = parse(FUZZ_LOCKFILE, &read_string(&repo.join(FUZZ_LOCKFILE))?)?;
    let report = check(&root, &fuzz);
    if report.findings.is_empty() {
        println!(
            "fuzz 锁文件检查通过：{} 个共有 crate 与根锁文件一致，{} 个 crate 只有 fuzz 使用。",
            report.shared, report.fuzz_only
        );
        return Ok(());
    }
    Err(format!(
        "fuzz 锁文件检查未通过：{FUZZ_LOCKFILE} 中与 {ROOT_LOCKFILE} 共有的 crate 须锁定根锁文件中的同一版本（规则见 docs/governance/dependency-security.md §5.2）：\n{}\n先同步上游的 crate，它连带升级的依赖会随之消除；每次同步后复跑本检查。",
        report.findings.join("\n")
    ))
}

fn parse(owner: &str, text: &str) -> Result<Vec<Package>, String> {
    toml::from_str::<Lockfile>(text)
        .map(|lockfile| lockfile.package)
        .map_err(|error| format!("无法解析 {owner}：{error}"))
}

fn check(root: &[Package], fuzz: &[Package]) -> Report {
    let mut root_by_name: BTreeMap<&str, Vec<&Package>> = BTreeMap::new();
    for package in root.iter().filter(|package| package.source.is_some()) {
        root_by_name.entry(&package.name).or_default().push(package);
    }
    let mut findings = Vec::new();
    let mut shared = BTreeSet::new();
    let mut fuzz_only = BTreeSet::new();
    for package in fuzz.iter().filter(|package| package.source.is_some()) {
        let Some(candidates) = root_by_name.get(package.name.as_str()) else {
            fuzz_only.insert(package.name.as_str());
            continue;
        };
        shared.insert(package.name.as_str());
        if candidates.contains(&package) {
            continue;
        }
        findings.push(describe(package, candidates));
    }
    Report {
        findings,
        shared: shared.len(),
        fuzz_only: fuzz_only.len(),
    }
}

fn describe(package: &Package, candidates: &[&Package]) -> String {
    let name = &package.name;
    let version = &package.version;
    if let Some(same_version) = candidates
        .iter()
        .find(|candidate| candidate.version == *version)
    {
        return format!(
            "- {name} {version}：source 或 checksum 与 {ROOT_LOCKFILE} 不一致（fuzz：{} / {}；根：{} / {}）",
            shown(&package.source),
            shown(&package.checksum),
            shown(&same_version.source),
            shown(&same_version.checksum),
        );
    }
    let versions: Vec<&str> = candidates
        .iter()
        .map(|candidate| candidate.version.as_str())
        .collect();
    let command = |target: &str| {
        format!(
            "cargo update --manifest-path {FUZZ_MANIFEST} -p {name}@{version} --precise {target}"
        )
    };
    match versions.as_slice() {
        [target] => format!(
            "- {name}：fuzz 锁定 {version}，{ROOT_LOCKFILE} 锁定 {target}；同步：{}",
            command(target)
        ),
        _ => format!(
            "- {name}：fuzz 锁定 {version}，{ROOT_LOCKFILE} 锁定 {}，任一均不相同；按 fuzz 侧的版本要求选定其中之一后同步：{}",
            versions.join("、"),
            command("<版本>")
        ),
    }
}

fn shown(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("（缺失）")
}

fn read_string(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("无法读取 {}：{error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

    fn external(name: &str, version: &str, checksum: &str) -> String {
        format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{REGISTRY}\"\nchecksum = \"{checksum}\"\n\n"
        )
    }

    fn local(name: &str) -> String {
        format!("[[package]]\nname = \"{name}\"\nversion = \"0.0.0\"\n\n")
    }

    fn lockfile(entries: &[String]) -> String {
        format!("version = 4\n\n{}", entries.concat())
    }

    fn report(root: &[String], fuzz: &[String]) -> Report {
        check(
            &parse(ROOT_LOCKFILE, &lockfile(root)).unwrap(),
            &parse(FUZZ_LOCKFILE, &lockfile(fuzz)).unwrap(),
        )
    }

    #[test]
    fn shared_crates_matching_the_root_pass_and_fuzz_only_crates_are_free() {
        let report = report(
            &[
                external("a", "1.0.0", "aa"),
                external("b", "2.0.0", "bb"),
                local("m"),
            ],
            &[
                external("a", "1.0.0", "aa"),
                external("only-fuzz", "0.4.0", "ff"),
                local("m"),
                local("laneflow-fuzz"),
            ],
        );
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!((report.shared, report.fuzz_only), (1, 1));
    }

    #[test]
    fn a_shared_crate_behind_the_root_names_the_sync_command() {
        let report = report(
            &[external("blake3", "1.8.9", "new")],
            &[external("blake3", "1.8.7", "old")],
        );
        assert_eq!(
            report.findings,
            [format!(
                "- blake3：fuzz 锁定 1.8.7，{ROOT_LOCKFILE} 锁定 1.8.9；同步：cargo update --manifest-path {FUZZ_MANIFEST} -p blake3@1.8.7 --precise 1.8.9"
            )]
        );
    }

    #[test]
    fn a_root_with_several_versions_accepts_any_of_them() {
        let root = [
            external("windows-sys", "0.59.0", "s59"),
            external("windows-sys", "0.61.2", "s61"),
        ];
        assert!(
            report(&root, &[external("windows-sys", "0.61.2", "s61")])
                .findings
                .is_empty()
        );
        let findings = report(&root, &[external("windows-sys", "0.52.0", "s52")]).findings;
        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("0.59.0、0.61.2"), "{}", findings[0]);
        assert!(findings[0].contains("--precise <版本>"), "{}", findings[0]);
    }

    #[test]
    fn the_same_version_with_another_checksum_is_reported() {
        let findings = report(
            &[external("sha2", "0.11.3", "root-sum")],
            &[external("sha2", "0.11.3", "fuzz-sum")],
        )
        .findings;
        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("root-sum"), "{}", findings[0]);
        assert!(findings[0].contains("fuzz-sum"), "{}", findings[0]);
    }

    #[test]
    fn a_path_package_in_the_root_does_not_make_a_fuzz_crate_shared() {
        let report = report(&[local("serde")], &[external("serde", "1.0.0", "ss")]);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!((report.shared, report.fuzz_only), (0, 1));
    }

    #[test]
    fn an_unparsable_lockfile_names_the_file() {
        let error = parse(FUZZ_LOCKFILE, "[[package]\n").unwrap_err();
        assert!(
            error.starts_with(&format!("无法解析 {FUZZ_LOCKFILE}")),
            "{error}"
        );
    }
}
