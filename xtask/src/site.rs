//! 官网的构建与核对（docs/design/website.md §8、docs/governance/dependency-security.md §9）。
//!
//! `check-site` 从锁文件安装依赖，构建静态目录 `site/dist/`，写入第三方声明，再核对目录中的
//! 内容。

mod browser;
mod license;
mod notices;
mod pages;
mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::de::DeserializeOwned;

use crate::web_demo::{self, captured, run};

const DIST: &str = "site/dist";
const PROVENANCE: &str = "target/site/provenance.json";
const REGISTRY: &str = "xtask/data/site.toml";
/// 首页链接到的仓库文件。
const DOCUMENTS: &str = "site/src/home/documents.json";
const NOTICES: &str = "third-party-notices.txt";
const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };
/// 首页静态图的单张上限（docs/design/website.md §5.5）。
const MAX_IMAGE_BYTES: u64 = 300_000;
const IMAGE_EXTENSIONS: [&str; 7] = ["avif", "gif", "jpeg", "jpg", "png", "svg", "webp"];
/// GitHub Pages 的整站上限。
const MAX_SITE_BYTES: u64 = 1_000_000_000;

pub(crate) fn check(args: &[String]) -> Result<(), String> {
    let root = web_demo::checked_root(args, "check-site")?;
    let site = root.join("site");
    let registry: sources::Registry = parse_toml(&root.join(REGISTRY))?;
    let distributed = distributed_licenses(&root.join("deny.toml"))?;
    let lockfile: sources::Lockfile = parse_json(&site.join("package-lock.json"))?;
    report(lockfile.check(&distributed, &registry.build_only_licenses))?;

    npm(&site, &["ci", "--ignore-scripts"])?;
    npm(&site, &["audit", "--audit-level=high"])?;
    web_demo::build_output(&root)?;
    npm(&site, &["run", "check"])?;
    npm(&site, &["run", "build"])?;

    let dist = root.join(DIST);
    let files = relative_files(&dist)?;
    let provenance: sources::Provenance = parse_json(&root.join(PROVENANCE))?;
    let own = provenance
        .values()
        .flatten()
        .map(String::as_str)
        .filter(|source| sources::is_own(source))
        .collect();
    report(sources::check_copies(
        &root,
        &own,
        &site.join("node_modules"),
    )?)?;
    let packages = sources::check(&files, &provenance, &lockfile, &registry, &distributed)
        .or_else(|problems| report(problems).map(|()| BTreeSet::new()))?;

    let mut components = packages
        .iter()
        .map(|package| notices::npm(&site, package))
        .collect::<Result<Vec<_>, _>>()?;
    components.extend(notices::crates(&root, &distributed)?);
    components.extend(notices::standard_library(&root, &registry)?);
    let path = dist.join(NOTICES);
    fs::write(&path, notices::render(&components))
        .map_err(|error| format!("无法写入 `{}`: {error}", path.display()))?;

    let files = relative_files(&dist)?;
    let mut problems = check_sizes(&dist, &files)?;
    problems.extend(pages::check(&html_pages(&dist, &files)?, &files, &root));
    report(problems)?;
    browser::check(&dist)?;
    println!(
        "网站核对通过：{} 个文件，第三方声明列出 {} 个组件",
        files.len(),
        components.len()
    );
    Ok(())
}

/// 首页链接到的仓库文件都存在。只改文档时不执行 `check-site`，因此由 `check-docs` 调用。
pub(crate) fn check_documents(root: &Path) -> Result<(), String> {
    let documents: BTreeMap<String, String> = parse_json(&root.join(DOCUMENTS))?;
    let missing: Vec<_> = documents
        .into_values()
        .filter(|path| !root.join(path).is_file())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "首页链接的文件不存在，须同时更新 `{DOCUMENTS}`: {}",
            missing.join("、")
        ))
    }
}

fn npm(site: &Path, args: &[&str]) -> Result<(), String> {
    run(Command::new(NPM).current_dir(site).args(args))
        .map_err(|error| format!("{error}：npm {}", args.join(" ")))
}

fn report(problems: Vec<String>) -> Result<(), String> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("网站核对失败:\n- {}", problems.join("\n- ")))
    }
}

/// 随网站分发的内容与 Cargo 依赖使用同一份允许列表。
fn distributed_licenses(path: &Path) -> Result<BTreeSet<String>, String> {
    let policy: toml::Value = parse_toml(path)?;
    let allowed: BTreeSet<_> = policy["licenses"]["allow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|license| license.as_str().map(str::to_owned))
        .collect();
    if allowed.is_empty() {
        return Err(format!("`{}` 没有允许的许可证", path.display()));
    }
    Ok(allowed)
}

fn check_sizes(dist: &Path, files: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let mut problems = Vec::new();
    let mut total = 0;
    for file in files {
        let path = dist.join(file);
        let size = fs::metadata(&path)
            .map_err(|error| unreadable(&path, &error))?
            .len();
        total += size;
        let extension = path.extension().unwrap_or_default().to_string_lossy();
        if size > MAX_IMAGE_BYTES && IMAGE_EXTENSIONS.contains(&extension.as_ref()) {
            problems.push(format!(
                "图片 `{file}` 为 {size} 字节，超过上限 {MAX_IMAGE_BYTES} 字节"
            ));
        }
    }
    println!("整站大小为 {total} 字节，上限 {MAX_SITE_BYTES} 字节");
    if total > MAX_SITE_BYTES {
        problems.push(format!("整站大小超过上限 {MAX_SITE_BYTES} 字节"));
    }
    Ok(problems)
}

fn html_pages(dist: &Path, files: &BTreeSet<String>) -> Result<BTreeMap<String, String>, String> {
    files
        .iter()
        .filter(|file| file.ends_with(".html"))
        .map(|file| Ok((file.clone(), read(&dist.join(file))?)))
        .collect()
}

/// 目录中全部文件的相对路径，以 `/` 分隔。
fn relative_files(directory: &Path) -> Result<BTreeSet<String>, String> {
    files_below(directory)?
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(directory).unwrap_or(&path);
            relative
                .to_str()
                .map(|name| name.replace('\\', "/"))
                .ok_or_else(|| format!("文件名不是 UTF-8: `{}`", path.display()))
        })
        .collect()
}

fn files_below(directory: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut waiting = vec![directory.to_owned()];
    while let Some(directory) = waiting.pop() {
        let entries = fs::read_dir(&directory).map_err(|error| unreadable(&directory, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| unreadable(&directory, &error))?;
            let kind = entry
                .file_type()
                .map_err(|error| unreadable(&entry.path(), &error))?;
            if kind.is_dir() {
                waiting.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    Ok(files)
}

fn parse_json<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    serde_json::from_str(&read(path)?)
        .map_err(|error| format!("`{}` 解析失败: {error}", path.display()))
}

fn parse_toml<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    toml::from_str(&read(path)?).map_err(|error| format!("`{}` 解析失败: {error}", path.display()))
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| unreadable(path, &error))
}

fn unreadable(path: &Path, error: &std::io::Error) -> String {
    format!("无法读取 `{}`: {error}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_images_are_reported() {
        let dist = std::env::temp_dir().join(format!("laneflow-site-sizes-{}", std::process::id()));
        fs::create_dir_all(dist.join("zh")).unwrap();
        for (file, size) in [
            ("ok.webp", MAX_IMAGE_BYTES),
            ("zh/large.webp", MAX_IMAGE_BYTES + 1),
            ("large.wasm", MAX_IMAGE_BYTES + 1),
        ] {
            fs::File::create(dist.join(file))
                .and_then(|created| created.set_len(size))
                .unwrap();
        }
        let files = relative_files(&dist).unwrap();
        let problems = check_sizes(&dist, &files).unwrap();
        fs::remove_dir_all(&dist).unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("zh/large.webp"), "{problems:?}");
    }
}
