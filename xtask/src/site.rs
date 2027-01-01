//! 官网的构建、核对与发布（docs/design/website.md §8、§9，docs/governance/dependency-security.md §9）。
//!
//! `check-site` 从锁文件安装依赖，构建静态目录 `site/dist/`，写入第三方声明与站点身份，再核对目录中
//! 的内容。回退到仍在保留期的旧制品时只核对，不重新构建。

mod browser;
mod fonts;
mod identity;
mod license;
mod notices;
mod pages;
mod release;
mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::de::DeserializeOwned;

use crate::toolchain_pinning::workspace_root;
use crate::web_demo::{self, captured, run};
use identity::Identity;

pub(crate) use release::run as release;

const DIST: &str = "site/dist";
const PROVENANCE: &str = "target/site/provenance.json";
/// 制品清单，见 `identity::manifest`。
const MANIFEST: &str = "target/site/SHA256SUMS";
const REGISTRY: &str = "xtask/data/site.toml";
/// 允许的许可证随本程序编译。发布较早的提交时，程序来自当前的 `main`，因此按现行范围核对。
const DISTRIBUTED_POLICY: &str = include_str!("../../deny.toml");
const BUILD_ONLY_POLICY: &str = include_str!("../data/site.toml");
/// 网站链接到的仓库文件。
const DOCUMENTS: &str = "site/src/documents.json";
const NOTICES: &str = "third-party-notices.txt";
const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };
/// 静态图与录屏的单个上限（docs/design/website.md §5.5）。
const MAX_IMAGE_BYTES: u64 = 300_000;
const MAX_CLIP_BYTES: u64 = 4_000_000;
const IMAGE_EXTENSIONS: [&str; 7] = ["avif", "gif", "jpeg", "jpg", "png", "svg", "webp"];
/// GitHub Pages 的整站上限。
const MAX_SITE_BYTES: u64 = 1_000_000_000;
const USAGE: &str = "用法：cargo run --locked -p xtask -- check-site [--identity <身份 JSON> [--prebuilt <制品摘要>]]";

/// `check-site` 的参数，只有发布工作流使用。
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    /// 发布身份。省略时取当前提交。
    identity: Option<Identity>,
    /// `site/dist/` 中已有制品的摘要：只核对，不重新构建。
    prebuilt: Option<String>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self::default();
        for pair in args.chunks(2) {
            match pair {
                [name, json] if name == "--identity" => {
                    let identity = serde_json::from_str(json)
                        .map_err(|error| format!("发布身份解析失败: {error}"))?;
                    options.identity = Some(identity);
                }
                [name, digest] if name == "--prebuilt" => options.prebuilt = Some(digest.clone()),
                _ => return Err(USAGE.to_owned()),
            }
        }
        if options.prebuilt.is_some() && options.identity.is_none() {
            return Err(USAGE.to_owned());
        }
        Ok(options)
    }
}

pub(crate) fn check(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let root = workspace_root()?;
    let identity = match options.identity {
        Some(identity) => {
            identity.check_checkout(&root)?;
            identity
        }
        None => Identity::of_head(&root)?,
    };
    let site = root.join("site");
    let dist = root.join(DIST);
    let distributed = distributed_licenses(DISTRIBUTED_POLICY)?;
    let policy: sources::Registry = toml::from_str(BUILD_ONLY_POLICY)
        .map_err(|error| format!("`{REGISTRY}` 解析失败: {error}"))?;
    let registry: sources::Registry = parse_toml(&root.join(REGISTRY))?;
    let lockfile: sources::Lockfile = parse_json(&site.join("package-lock.json"))?;
    report(lockfile.check(&distributed, &policy.build_only_licenses))?;

    npm(&site, &["ci", "--ignore-scripts"])?;
    npm(&site, &["audit", "--audit-level=high"])?;
    if let Some(expected) = &options.prebuilt {
        let digest = write_manifest(&root, &dist)?;
        if digest != *expected {
            return Err(format!("制品摘要应为 {expected}，实际为 {digest}"));
        }
    } else {
        web_demo::build_output(&root)?;
        write(&root.join(identity::SOURCE), &identity.render()?)?;
        npm(&site, &["run", "check"])?;
        npm(&site, &["run", "build"])?;
    }

    // 这两个文件不经过 Astro，来源记录里没有它们。
    let mut files = relative_files(&dist)?;
    files.remove(NOTICES);
    files.remove(identity::FILE);
    let provenance: sources::Provenance = parse_json(&root.join(PROVENANCE))?;
    let own = provenance
        .values()
        .flatten()
        .map(String::as_str)
        .filter(|source| sources::is_own(source))
        .collect();
    report(fonts::check(&root, &registry.fonts, &own))?;
    report(sources::check_copies(
        &root,
        &own,
        &site.join("node_modules"),
    )?)?;
    let packages = sources::check(&files, &provenance, &lockfile, &registry, &distributed)
        .or_else(|problems| report(problems).map(|()| BTreeSet::new()))?;

    let mut components = Vec::new();
    for package in &packages {
        components.push(notices::npm(&site, package)?);
        components.extend(notices::fragments(&root, package, &registry, &distributed)?);
    }
    components.extend(notices::copied(&root, &registry, &distributed)?);
    components.extend(notices::crates(&root, &distributed)?);
    components.extend(notices::standard_library(&root, &registry)?);
    for font in &registry.fonts {
        components.push(font.notice(&root)?);
    }
    let generated = [
        (NOTICES, notices::render(&components)),
        (identity::FILE, identity.render()?),
    ];
    for (file, content) in generated {
        let path = dist.join(file);
        if options.prebuilt.is_none() {
            write(&path, &content)?;
        } else if read(&path)? != content {
            return Err(format!(
                "制品中的 `{file}` 与现行规则生成的内容不同，请改为重新构建"
            ));
        }
    }

    let files = relative_files(&dist)?;
    let html = html_pages(&dist, &files)?;
    let mut problems = check_sizes(&dist, &files)?;
    problems.extend(pages::check(&html, &files, &root, &identity));
    problems.extend(fonts::check_characters(&root, &registry.fonts, &html)?);
    report(problems)?;
    browser::check(&dist, &identity.home.commit)?;
    let digest = write_manifest(&root, &dist)?;
    println!(
        "网站核对通过：{} 个文件，第三方声明列出 {} 个组件\n源码提交 {}\n制品摘要 {digest}",
        files.len(),
        components.len(),
        identity.home.commit
    );
    Ok(())
}

/// 写出当前提交的身份，供 `npm run dev` 与 `npm run build` 读取。
pub(crate) fn write_identity(root: &Path) -> Result<(), String> {
    write(
        &root.join(identity::SOURCE),
        &Identity::of_head(root)?.render()?,
    )
}

/// 写出制品清单，返回制品摘要。
fn write_manifest(root: &Path, dist: &Path) -> Result<String, String> {
    let manifest = identity::manifest(dist, &relative_files(dist)?)?;
    write(&root.join(MANIFEST), &manifest)?;
    Ok(identity::sha256(manifest.as_bytes()))
}

/// 网站链接到的仓库文件都存在。只改文档时不执行 `check-site`，因此由 `check-docs` 调用。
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
            "网站链接的文件不存在，须同时更新 `{DOCUMENTS}`: {}",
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
fn distributed_licenses(policy: &str) -> Result<BTreeSet<String>, String> {
    let policy: toml::Value =
        toml::from_str(policy).map_err(|error| format!("`deny.toml` 解析失败: {error}"))?;
    let allowed: BTreeSet<_> = policy["licenses"]["allow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|license| license.as_str().map(str::to_owned))
        .collect();
    if allowed.is_empty() {
        return Err("`deny.toml` 没有允许的许可证".to_owned());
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
        let limit = match extension.as_ref() {
            "mp4" => MAX_CLIP_BYTES,
            image if IMAGE_EXTENSIONS.contains(&image) => MAX_IMAGE_BYTES,
            _ => continue,
        };
        if size > limit {
            problems.push(format!("`{file}` 为 {size} 字节，超过上限 {limit} 字节"));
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
/// 静态目录中的全部文件。上传产物的 action 会略去以点开头的路径，并把链接换成它指向的内容，部署前重算的
/// 摘要就会不同，因此两者都不接受。
fn relative_files(directory: &Path) -> Result<BTreeSet<String>, String> {
    files_below(directory)?
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(directory).unwrap_or(&path);
            let name = relative
                .to_str()
                .map(|name| name.replace('\\', "/"))
                .ok_or_else(|| format!("文件名不是 UTF-8: `{}`", path.display()))?;
            if path.is_symlink() || name.split('/').any(|part| part.starts_with('.')) {
                return Err(format!("静态目录中不能有链接或以点开头的路径: `{name}`"));
            }
            Ok(name)
        })
        .collect()
}

/// 目录以外的全部条目，不进入链接指向的目录。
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
            } else {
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

fn write(path: &Path, content: &str) -> Result<(), String> {
    fs::write(path, content).map_err(|error| format!("无法写入 `{}`: {error}", path.display()))
}

fn unreadable(path: &Path, error: &std::io::Error) -> String {
    format!("无法读取 `{}`: {error}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prebuilt_site_is_checked_against_a_given_identity() {
        let parse = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(ToString::to_string).collect();
            Options::parse(&args)
        };
        let identity = r#"{"home":{"commit":"1"},"docs":null}"#;
        assert_eq!(parse(&[]), Ok(Options::default()));
        let prebuilt = parse(&["--identity", identity, "--prebuilt", "2"]).unwrap();
        assert_eq!(prebuilt.identity.unwrap().home.commit, "1");
        assert_eq!(prebuilt.prebuilt.as_deref(), Some("2"));
        for wrong in [
            &["--prebuilt", "2"][..],
            &["--identity"],
            &["--identity", "{}"],
            &["--other", "1"],
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn the_manifest_lists_files_the_way_sha256sum_does() {
        let dist =
            std::env::temp_dir().join(format!("laneflow-site-manifest-{}", std::process::id()));
        fs::create_dir_all(dist.join("zh")).unwrap();
        for file in ["zh/index.html", "index.html", "_a.js"] {
            fs::write(dist.join(file), "").unwrap();
        }
        let files = relative_files(&dist).unwrap();
        let manifest = identity::manifest(&dist, &files).unwrap();
        fs::remove_dir_all(&dist).unwrap();
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(
            manifest,
            format!("{empty}  _a.js\n{empty}  index.html\n{empty}  zh/index.html\n")
        );
    }

    #[test]
    fn hidden_paths_are_not_published() {
        let dist =
            std::env::temp_dir().join(format!("laneflow-site-hidden-{}", std::process::id()));
        for (directory, file) in [(".well-known", "a.txt"), ("zh", ".a")] {
            fs::create_dir_all(dist.join(directory)).unwrap();
            fs::write(dist.join(directory).join(file), "").unwrap();
            let files = relative_files(&dist);
            fs::remove_dir_all(&dist).unwrap();
            assert!(
                files.unwrap_err().contains(&format!("{directory}/{file}")),
                "{file}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_published() {
        let dist = std::env::temp_dir().join(format!("laneflow-site-links-{}", std::process::id()));
        fs::create_dir_all(&dist).unwrap();
        fs::write(dist.join("a.html"), "").unwrap();
        std::os::unix::fs::symlink(dist.join("a.html"), dist.join("b.html")).unwrap();
        let files = relative_files(&dist);
        fs::remove_dir_all(&dist).unwrap();
        assert!(files.unwrap_err().contains("`b.html`"));
    }

    #[test]
    fn oversized_images_and_clips_are_reported() {
        let dist = std::env::temp_dir().join(format!("laneflow-site-sizes-{}", std::process::id()));
        fs::create_dir_all(dist.join("zh")).unwrap();
        for (file, size) in [
            ("ok.webp", MAX_IMAGE_BYTES),
            ("zh/large.webp", MAX_IMAGE_BYTES + 1),
            ("large.wasm", MAX_IMAGE_BYTES + 1),
            ("ok.mp4", MAX_CLIP_BYTES),
            ("large.mp4", MAX_CLIP_BYTES + 1),
        ] {
            fs::File::create(dist.join(file))
                .and_then(|created| created.set_len(size))
                .unwrap();
        }
        let files = relative_files(&dist).unwrap();
        let problems = check_sizes(&dist, &files).unwrap();
        fs::remove_dir_all(&dist).unwrap();
        assert_eq!(files.len(), 5);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("large.mp4"), "{problems:?}");
        assert!(problems[1].contains("zh/large.webp"), "{problems:?}");
    }
}
