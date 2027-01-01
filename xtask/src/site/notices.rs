//! 随网站分发的第三方声明（docs/governance/dependency-security.md §9.1）。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use html5gum::{Token, Tokenizer};

use super::identity::sha256;
use super::sources::{Fragment, NpmPackage, Registry, check_embedded};
use super::{captured, license, unreadable};

const DEMO_PACKAGE: &str = "laneflow-web-demo";
const WASM_TARGET: &str = "wasm32-unknown-unknown";
/// 核对记录中 Rust 标准库的名称。
const RUST_STD: &str = "rust-std";
/// 工具链自带的标准库许可证说明，与各平台的 `rustc` 一起安装。
const STD_DOCUMENT: &str = "share/doc/rust/COPYRIGHT-library.html";
const STD_LICENSES: &str = "share/doc/rust/licenses";
/// 许可证原文的文件名开头。
const LICENSES: [&str; 4] = ["LICENSE", "LICENCE", "COPYING", "UNLICENSE"];
/// 须一并保留的版权与 NOTICE，不能代替许可证原文。
const ATTRIBUTIONS: [&str; 2] = ["COPYRIGHT", "NOTICE"];

pub(super) struct Component {
    title: String,
    license: String,
    /// 出处的网址。名称与版本已经说明来源的组件不另写。
    sources: Vec<String>,
    /// 文件名与原文。
    texts: Vec<(String, String)>,
}

impl Component {
    pub(super) fn font(name: &str, license: &str, text: &str) -> Result<Self, String> {
        let component = Self {
            title: format!("{name} (font, subset)"),
            license: license.to_owned(),
            sources: Vec::new(),
            texts: vec![("LICENSE".to_owned(), normalised(text))],
        };
        component.licensed()
    }

    fn has_license(&self) -> bool {
        self.texts
            .iter()
            .any(|(name, text)| starts_with_any(name, &LICENSES) && !text.is_empty())
    }

    fn licensed(self) -> Result<Self, String> {
        if self.has_license() {
            Ok(self)
        } else {
            Err(format!("{} 没有附带许可证原文", self.title))
        }
    }
}

pub(super) fn npm(site: &Path, package: &NpmPackage) -> Result<Component, String> {
    let title = format!("{} {} (npm)", package.name, package.version);
    let component = Component {
        title,
        license: package.license.clone(),
        sources: Vec::new(),
        texts: license_files(&site.join(&package.directory))?,
    };
    component.licensed()
}

/// 打包进脚本的 npm 包中，取自他处而保留下来的代码。包自己的许可证不能代替它们的许可证。
pub(super) fn fragments(
    root: &Path,
    package: &NpmPackage,
    registry: &Registry,
    allowed: &BTreeSet<String>,
) -> Result<Vec<Component>, String> {
    registry
        .embedded
        .iter()
        .filter(|record| record.component == package.name)
        .flat_map(|record| &record.fragments)
        .map(|fragment| {
            let title = format!(
                "{} (adapted in {} {})",
                fragment.name, package.name, package.version
            );
            registered(root, title, fragment, allowed)
        })
        .collect()
}

/// 直接写在网站源码中、取自他处的内容。
pub(super) fn copied(
    root: &Path,
    registry: &Registry,
    allowed: &BTreeSet<String>,
) -> Result<Vec<Component>, String> {
    registry
        .copied
        .iter()
        .map(|fragment| registered(root, fragment.name.clone(), fragment, allowed))
        .collect()
}

/// 一处登记过的第三方内容。许可证须在允许范围内，并写明出处、附上原文。
fn registered(
    root: &Path,
    title: String,
    fragment: &Fragment,
    allowed: &BTreeSet<String>,
) -> Result<Component, String> {
    let Fragment {
        name: _,
        license,
        text,
        sources,
    } = fragment;
    if !license::permitted(license, allowed)? {
        return Err(format!("{title} 的许可证 {license} 不在允许范围内"));
    }
    if sources.is_empty() {
        return Err(format!("{title} 没有写明出处"));
    }
    let component = Component {
        title,
        license: license.clone(),
        sources: sources.clone(),
        texts: vec![("LICENSE".to_owned(), read_text(&root.join(text))?)],
    };
    component.licensed()
}

/// `.wasm` 所含的外部 crate：演示 crate 在 wasm32 上的普通依赖，不含只在编译时运行的过程宏。
pub(super) fn crates(root: &Path, allowed: &BTreeSet<String>) -> Result<Vec<Component>, String> {
    let tree = captured(
        Command::new("cargo")
            .current_dir(root)
            .args(["tree", "--locked", "-p", DEMO_PACKAGE])
            .args(["--target", WASM_TARGET, "-e", "normal,no-proc-macro"])
            .args(["--prefix", "none", "--format", "{p}"]),
    )?;
    let metadata = captured(
        Command::new("cargo")
            .current_dir(root)
            .args(["metadata", "--locked", "--format-version", "1"])
            .args(["--filter-platform", WASM_TARGET]),
    )?;
    let metadata: serde_json::Value = serde_json::from_str(&metadata)
        .map_err(|error| format!("cargo metadata 的输出解析失败: {error}"))?;
    let mut components = Vec::new();
    for (name, version) in external_crates(&tree) {
        let title = format!("{name} {version} (crate)");
        let package = metadata["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|package| package["name"] == name && package["version"] == version)
            .ok_or_else(|| format!("cargo metadata 没有 {title}"))?;
        let license = package["license"]
            .as_str()
            .ok_or_else(|| format!("{title} 没有声明许可证"))?;
        if !license::permitted(license, allowed)? {
            return Err(format!("{title} 的许可证 {license} 不在允许范围内"));
        }
        let manifest = package["manifest_path"].as_str().unwrap_or_default();
        let directory = Path::new(manifest).parent().unwrap_or(Path::new(""));
        let mut component = Component {
            title,
            license: license.to_owned(),
            sources: Vec::new(),
            texts: license_files(directory)?,
        };
        if !component.has_license() && license == "Apache-2.0" {
            // 上游没有附带原文。Apache-2.0 的原文固定，用本仓库的一份。
            let text = read_text(&root.join("LICENSE"))?;
            component.texts.insert(0, ("LICENSE".to_owned(), text));
        }
        components.push(component.licensed()?);
    }
    if components.is_empty() {
        return Err(format!("没有列出 {DEMO_PACKAGE} 的外部依赖"));
    }
    Ok(components)
}

/// `cargo tree` 的行形如 `名称 v版本`，重复出现的带 `(*)`，仓库内的包带路径。
fn external_crates(tree: &str) -> BTreeSet<(&str, &str)> {
    tree.lines()
        .filter_map(|line| line.trim_end_matches(" (*)").split_once(" v"))
        .filter(|(_, version)| !version.contains(' '))
        .collect()
}

/// 编译进 `.wasm` 的标准库，以及它在 wasm32 上链接的外部 crate。
pub(super) fn standard_library(root: &Path, registry: &Registry) -> Result<Vec<Component>, String> {
    let sysroot = captured(
        Command::new("rustc")
            .current_dir(root)
            .args(["--print", "sysroot"]),
    )?;
    let sysroot = Path::new(sysroot.trim());
    let version = crate::toolchain_pinning::pinned_channel(root)?;
    let path = sysroot.join(STD_DOCUMENT);
    let document = fs::read(&path).map_err(|error| unreadable(&path, &error))?;
    let digest = sha256(&document);
    if let Some(problem) = check_embedded(registry, RUST_STD, &version, &digest) {
        return Err(problem);
    }
    let StdDocument { own, crates } = read_std_document(&document);

    let mut texts = Vec::new();
    for (name, text) in files_in(&sysroot.join(STD_LICENSES))? {
        if own.contains(name.trim_end_matches(".txt")) {
            texts.push((name, text));
        }
    }
    if texts.is_empty() || crates.is_empty() {
        return Err(format!("没有读出 `{}` 的内容", path.display()));
    }
    texts.insert(0, ("COPYRIGHT-library.html".to_owned(), own));
    let mut components = vec![Component {
        title: format!("Rust standard library {version}"),
        license: "Apache-2.0 OR MIT, with the exceptions listed in its notice".to_owned(),
        sources: Vec::new(),
        texts,
    }];

    let libraries = sysroot.join(format!("lib/rustlib/{WASM_TARGET}/lib"));
    let linked: BTreeSet<String> = fs::read_dir(&libraries)
        .map_err(|error| unreadable(&libraries, &error))?
        .filter_map(|entry| linked_crate(&entry.ok()?.file_name().to_string_lossy()))
        .collect();
    for mut component in crates {
        if linked
            .iter()
            .any(|name| is_version_of(&component.title, name))
        {
            component.title.push_str(" (Rust standard library)");
            components.push(component.licensed()?);
        }
    }
    Ok(components)
}

/// 编译产物 `libcfg_if-<哈希>.rlib` 对应的 crate 名。
fn linked_crate(file: &str) -> Option<String> {
    let stem = file.strip_prefix("lib")?.strip_suffix(".rlib")?;
    stem.rsplit_once('-').map(|(name, _)| name.to_owned())
}

/// 说明按 `名称-版本` 列出 crate；编译产物的名称以 `_` 代替 `-`。
fn is_version_of(title: &str, name: &str) -> bool {
    title
        .replace('-', "_")
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|version| version.starts_with(|first: char| first.is_ascii_digit()))
}

struct StdDocument {
    /// 标准库自身源码的说明。
    own: String,
    crates: Vec<Component>,
}

/// 说明分为两节：标准库自身的源码，以及逐个列出原文的外部 crate。
fn read_std_document(html: &[u8]) -> StdDocument {
    let mut own = String::new();
    let mut crates: Vec<Component> = Vec::new();
    let mut section = Vec::new();
    // 当前文字所在的元素：标题、文件名、原文与普通段落分别处理。
    let mut element = Vec::new();
    let mut text = String::new();
    let mut file = String::new();
    for Ok(token) in Tokenizer::new(html) {
        match token {
            Token::String(string) => text.push_str(&String::from_utf8_lossy(&string)),
            Token::StartTag(tag) => {
                let name = tag.name.to_vec();
                if [&b"h2"[..], b"h3", b"summary", b"pre", b"p"].contains(&name.as_slice()) {
                    text.clear();
                    element = name;
                }
                if *tag.name == *b"h2" {
                    section = tag
                        .attributes
                        .get(b"id".as_slice())
                        .map(|id| id.to_vec())
                        .unwrap_or_default();
                }
            }
            Token::EndTag(tag) if *tag.name == *element => {
                let content = std::mem::take(&mut text);
                let line = content.split_whitespace().collect::<Vec<_>>().join(" ");
                match (section.as_slice(), element.as_slice(), crates.last_mut()) {
                    (b"in-tree-files", b"p", _) => {
                        let _ = writeln!(own, "{line}");
                    }
                    (b"out-of-tree-dependencies", b"h3", _) => crates.push(Component {
                        title: line.trim_start_matches("📦 ").to_owned(),
                        license: String::new(),
                        sources: Vec::new(),
                        texts: Vec::new(),
                    }),
                    (_, b"summary", _) => file = line,
                    (_, b"pre", Some(component)) => component
                        .texts
                        .push((std::mem::take(&mut file), normalised(&content))),
                    (_, b"p", Some(component)) => {
                        if let Some(license) = line.strip_prefix("License: ") {
                            component.license = license.to_owned();
                        }
                    }
                    _ => {}
                }
                element.clear();
            }
            _ => {}
        }
    }
    StdDocument { own, crates }
}

/// 目录顶层的许可证、版权与 NOTICE 文件。
fn license_files(directory: &Path) -> Result<Vec<(String, String)>, String> {
    let mut files = files_in(directory)?;
    files.retain(|(name, _)| {
        starts_with_any(name, &LICENSES) || starts_with_any(name, &ATTRIBUTIONS)
    });
    Ok(files)
}

fn starts_with_any(name: &str, prefixes: &[&str]) -> bool {
    let name = name.to_ascii_uppercase();
    prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// 目录顶层的全部文件，按名称排序。
fn files_in(directory: &Path) -> Result<Vec<(String, String)>, String> {
    let entries = fs::read_dir(directory).map_err(|error| unreadable(directory, &error))?;
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|error| unreadable(directory, &error))?.path();
        if path.is_file() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            files.push((name.into_owned(), read_text(&path)?));
        }
    }
    files.sort();
    Ok(files)
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read(path)
        .map(|bytes| normalised(&String::from_utf8_lossy(&bytes)))
        .map_err(|error| unreadable(path, &error))
}

/// 统一换行，去掉首尾空行；保留首行缩进，它是原文排版的一部分。
fn normalised(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.trim_start_matches('\n').trim_end().to_owned()
}

/// 先列出组件，再列出原文；相同的原文只写一次，注明适用的组件。
pub(super) fn render(components: &[Component]) -> String {
    let mut texts: Vec<(&str, Vec<String>)> = Vec::new();
    let mut known: BTreeMap<&str, usize> = BTreeMap::new();
    let mut output = String::from(
        "Third-party notices for the LaneFlow website\n\
         LaneFlow 网站的第三方声明\n\n\
         The pages, scripts and WebAssembly of this website contain the components\n\
         listed below, or were generated by them. The full texts follow the list.\n\
         本网站的页面、脚本与 WebAssembly 含有下列组件，或由它们生成。原文列在清单之后。\n\n",
    );
    for component in components {
        let mut numbers = Vec::new();
        for (file, text) in &component.texts {
            let index = *known.entry(text).or_insert_with(|| {
                texts.push((text, Vec::new()));
                texts.len() - 1
            });
            texts[index].1.push(format!("{}: {file}", component.title));
            numbers.push(format!("[{}]", index + 1));
        }
        let _ = writeln!(output, "* {}\n  {}", component.title, component.license);
        for source in &component.sources {
            let _ = writeln!(output, "  {source}");
        }
        let _ = writeln!(output, "  {}", numbers.join(" "));
    }
    for (index, (text, used_by)) in texts.iter().enumerate() {
        let rule = "=".repeat(78);
        let _ = write!(output, "\n{rule}\n[{}]\n", index + 1);
        for user in used_by {
            let _ = writeln!(output, "{user}");
        }
        let _ = writeln!(output, "{rule}\n\n{text}");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_external_crates_are_listed() {
        let tree = "laneflow-web-demo v0.0.0 (/repo/tools/laneflow-web-demo)\n\
                    toml v1.2.3+spec-1.1.0\n\
                    blake3 v1.8.9 (*)\n\
                    blake3 v1.8.9\n";
        assert_eq!(
            external_crates(tree).into_iter().collect::<Vec<_>>(),
            [("blake3", "1.8.9"), ("toml", "1.2.3+spec-1.1.0")]
        );
    }

    #[test]
    fn notice_does_not_replace_the_license_text() {
        let site =
            std::env::temp_dir().join(format!("laneflow-site-notices-{}", std::process::id()));
        let directory = site.join("node_modules/a");
        fs::create_dir_all(&directory).expect("应能创建目录");
        let write = |name: &str, text: &str| {
            fs::write(directory.join(name), text).expect("应能写入文件");
        };
        let package = NpmPackage {
            directory: "node_modules/a".to_owned(),
            name: "a".to_owned(),
            version: "1.0.0".to_owned(),
            license: "Apache-2.0".to_owned(),
        };
        let rejected = "a 1.0.0 (npm) 没有附带许可证原文";

        write("COPYRIGHT", "Copyright A");
        write("NOTICE.txt", "Notice A");
        assert_eq!(npm(&site, &package).err().as_deref(), Some(rejected));
        write("LICENSE", "\n");
        assert_eq!(npm(&site, &package).err().as_deref(), Some(rejected));
        write("LICENSE", "License text");
        let texts = npm(&site, &package).map(|component| component.texts);
        let _ = fs::remove_dir_all(&site);
        let texts = texts.expect("有许可证原文时应通过");
        let names: Vec<_> = texts.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["COPYRIGHT", "LICENSE", "NOTICE.txt"]);
    }

    #[test]
    fn kept_fragments_are_listed_with_their_own_license() {
        let root =
            std::env::temp_dir().join(format!("laneflow-site-fragments-{}", std::process::id()));
        fs::create_dir_all(&root).expect("应能创建目录");
        let package = |name: &str| NpmPackage {
            directory: format!("node_modules/{name}"),
            name: name.to_owned(),
            version: "1.0.0".to_owned(),
            license: "MIT".to_owned(),
        };
        let registry = |license: &str, sources: &str| -> Registry {
            toml::from_str(&format!(
                "build_only_licenses = []\n[[embedded]]\ncomponent = \"a\"\nversion = \"1.0.0\"\n\
                 digest = \"\"\ncontents = \"b\"\n[[embedded.fragments]]\nname = \"b\"\n\
                 license = \"{license}\"\ntext = \"b.txt\"\nsources = [{sources}]\n"
            ))
            .expect("登记应能解析")
        };
        let source = "\"https://example.com/b\"";
        let allowed = BTreeSet::from(["Apache-2.0".to_owned(), "MIT".to_owned()]);
        let list =
            |name: &str, registry: &Registry| fragments(&root, &package(name), registry, &allowed);
        let complete = registry("Apache-2.0", source);
        let title = "b (adapted in a 1.0.0)";

        assert!(list("a", &complete).is_err(), "缺少许可证文件");
        fs::write(root.join("b.txt"), "\n").expect("应能写入文件");
        let empty = list("a", &complete).err();
        assert_eq!(empty, Some(format!("{title} 没有附带许可证原文")));
        fs::write(root.join("b.txt"), "Copyright B\n").expect("应能写入文件");
        let listed = list("a", &complete);
        let other = list("c", &complete);
        let unsourced = list("a", &registry("MIT", "")).err();
        let forbidden = list("a", &registry("GPL-3.0-only", source)).err();
        let _ = fs::remove_dir_all(&root);
        let output = render(&listed.expect("登记完整时应通过"));
        let entry = format!("* {title}\n  Apache-2.0\n  https://example.com/b\n  [1]\n");
        assert!(output.contains(&entry), "{output}");
        assert!(output.contains(&format!("{title}: LICENSE\n")), "{output}");
        assert!(output.contains("\n\nCopyright B\n"), "{output}");
        assert!(other.expect("没有内嵌代码").is_empty());
        assert_eq!(unsourced, Some(format!("{title} 没有写明出处")));
        let forbidden = forbidden.unwrap_or_default();
        assert!(forbidden.contains("GPL-3.0-only"), "{forbidden}");
    }

    #[test]
    fn content_copied_into_the_sources_is_listed() {
        let root =
            std::env::temp_dir().join(format!("laneflow-site-copied-{}", std::process::id()));
        fs::create_dir_all(&root).expect("应能创建目录");
        let list = |license: &str| {
            let registry: Registry = toml::from_str(&format!(
                "build_only_licenses = []\n[[copied]]\nname = \"a 1.0.0\"\nlicense = \"{license}\"\n\
                 text = \"a.txt\"\nsources = [\"https://example.com/a\"]\n"
            ))
            .expect("登记应能解析");
            copied(&root, &registry, &BTreeSet::from(["MIT".to_owned()]))
        };
        let untexted = list("MIT");
        fs::write(root.join("a.txt"), "Copyright A\n").expect("应能写入文件");
        let (listed, forbidden) = (list("MIT"), list("CC0-1.0"));
        let _ = fs::remove_dir_all(&root);
        assert!(untexted.is_err(), "缺少许可证文件");
        assert!(forbidden.is_err(), "许可证不在允许范围内");
        let output = render(&listed.expect("登记完整时应通过"));
        assert!(
            output.contains("* a 1.0.0\n  MIT\n  https://example.com/a\n  [1]\n"),
            "{output}"
        );
    }

    #[test]
    fn std_crates_are_matched_by_name_and_version() {
        assert_eq!(
            linked_crate("libcfg_if-b873516b.rlib"),
            Some("cfg_if".to_owned())
        );
        assert_eq!(linked_crate("libcfg_if-b873516b.rmeta"), None);
        assert!(is_version_of("cfg-if-1.0.4", "cfg_if"));
        assert!(is_version_of("hashbrown-0.17.1", "hashbrown"));
        assert!(!is_version_of("rand-core-0.9.5", "rand"));
        assert!(!is_version_of("rand-0.9.5", "rand_core"));
    }

    #[test]
    fn std_document_is_split_into_own_files_and_crates() {
        let html = r#"<h2 id="in-tree-files">In-tree files</h2>
            <div><p><b>File/Directory:</b> <code>.</code></p>
            <p><b>License:</b> Apache-2.0 OR MIT</p></div>
            <h2 id="out-of-tree-dependencies">Out-of-tree dependencies</h2>
            <p>The following licenses</p>
            <h3>📦 cfg-if-1.0.4</h3>
            <p><b>License:</b> MIT OR Apache-2.0</p>
            <p><b>Notices:</b>
            <details><summary><code>LICENSE-MIT</code></summary><pre>
  Copyright (c) A &#60;a@example.com&#62;

  Permission</pre></details></p>"#;
        let StdDocument { own, crates } = read_std_document(html.as_bytes());
        assert_eq!(own, "File/Directory: .\nLicense: Apache-2.0 OR MIT\n");
        let [component] = crates.as_slice() else {
            panic!("应有一个 crate");
        };
        assert_eq!(component.title, "cfg-if-1.0.4");
        assert_eq!(component.license, "MIT OR Apache-2.0");
        assert_eq!(
            component.texts,
            [(
                "LICENSE-MIT".to_owned(),
                "  Copyright (c) A <a@example.com>\n\n  Permission".to_owned()
            )]
        );
    }

    #[test]
    fn identical_texts_are_written_once() {
        let component = |title: &str, text: &str| Component {
            title: title.to_owned(),
            license: "MIT".to_owned(),
            sources: Vec::new(),
            texts: vec![("LICENSE".to_owned(), text.to_owned())],
        };
        let output = render(&[
            component("a 1.0.0", "shared text"),
            component("b 1.0.0", "shared text"),
            component("c 1.0.0", "other text"),
        ]);
        assert_eq!(output.matches("shared text").count(), 1);
        assert!(
            output.contains("a 1.0.0: LICENSE\nb 1.0.0: LICENSE\n"),
            "{output}"
        );
        assert!(output.contains("* c 1.0.0\n  MIT\n  [2]\n"), "{output}");
    }
}
