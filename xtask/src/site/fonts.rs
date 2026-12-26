//! 随网站分发的字体（docs/governance/dependency-security.md §9.1）。字体都是上游字体的子集，逐个登记在
//! `xtask/data/site.toml` 中；登记的许可证只适用于字体。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use html5gum::emitters::default::DefaultEmitter;
use html5gum::{Token, Tokenizer};
use serde::Deserialize;

use super::identity::sha256;
use super::notices::Component;
use super::{read, unreadable};

/// 字体唯一允许的许可证，以及它的原文中一定出现的标题。
const LICENSE: &str = "OFL-1.1";
const LICENSE_TITLE: &str = "SIL OPEN FONT LICENSE Version 1.1";
const EXTENSIONS: [&str; 4] = ["otf", "ttf", "woff", "woff2"];
/// 使用中文字体子集的页面，以及脚本运行中才显示的文字。
const PAGES: [&str; 2] = ["index.html", "zh/index.html"];
const STRINGS: &str = "site/src/demo/strings.ts";

/// 一个字体子集。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Font {
    /// 在仓库中的路径。
    path: String,
    name: String,
    version: String,
    /// 子集文件的 SHA-256。
    digest: String,
    /// 上游文件与生成子集时的取舍。
    origin: String,
    /// 许可证原文在仓库中的路径。
    license: String,
    /// 中文字体只含用到的字，逐个列出。
    #[serde(default)]
    characters: String,
}

/// 用到的字体都已登记，登记的内容与文件相符。`own` 是仓库自有的全部源文件。
pub(super) fn check(root: &Path, fonts: &[Font], own: &BTreeSet<&str>) -> Vec<String> {
    let mut problems: Vec<_> = own
        .iter()
        .filter(|source| is_font(source) && !fonts.iter().any(|font| font.path == **source))
        .map(|source| format!("字体 `{source}` 没有登记在 xtask/data/site.toml 中"))
        .collect();
    for font in fonts {
        if let Err(problem) = font.check(root) {
            problems.push(problem);
        }
    }
    problems
}

fn is_font(source: &str) -> bool {
    Path::new(source)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| EXTENSIONS.contains(&extension))
}

impl Font {
    fn check(&self, root: &Path) -> Result<(), String> {
        let path = root.join(&self.path);
        let bytes = fs::read(&path).map_err(|error| unreadable(&path, &error))?;
        let digest = sha256(&bytes);
        if digest != self.digest {
            return Err(format!(
                "字体 `{}` 的登记已过期：登记 {}，实际为 {digest}",
                self.path, self.digest
            ));
        }
        if self.origin.trim().is_empty() {
            return Err(format!("字体 `{}` 没有写明来源", self.path));
        }
        if !read(&root.join(&self.license))?.contains(LICENSE_TITLE) {
            return Err(format!("`{}` 不是 {LICENSE} 的原文", self.license));
        }
        Ok(())
    }

    pub(super) fn notice(&self, root: &Path) -> Result<Component, String> {
        Component::font(
            &format!("{} {}", self.name, self.version),
            LICENSE,
            &read(&root.join(&self.license))?,
        )
    }
}

/// 首页显示的汉字与全角标点都在子集里。缺少的字会由访客系统的字体显示，与旁边的字粗细不一。
pub(super) fn check_characters(
    root: &Path,
    fonts: &[Font],
    pages: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let subsets: BTreeSet<char> = fonts
        .iter()
        .flat_map(|font| font.characters.chars())
        .collect();
    if subsets.is_empty() {
        return Ok(Vec::new());
    }
    let mut shown = strings(&read(&root.join(STRINGS))?);
    for page in PAGES {
        shown.push_str(&visible_text(pages.get(page).map_or("", String::as_str)));
    }
    let missing: BTreeSet<char> = shown
        .chars()
        .filter(|character| is_chinese(*character) && !subsets.contains(character))
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let missing: String = missing.into_iter().collect();
    Ok(vec![format!(
        "中文字体的子集缺少这些字，须按 site/README.md 重新生成：{missing}"
    )])
}

/// 与 `site/src/styles/home.css` 中字体的 `unicode-range` 一致。
fn is_chinese(character: char) -> bool {
    matches!(character, '\u{3000}'..='\u{303f}' | '\u{4e00}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}')
}

/// 页面中的文字，不含标签与属性；脚本与样式在单独的文件里。
fn visible_text(html: &str) -> String {
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut text = String::new();
    for Ok(token) in Tokenizer::new_with_emitter(html, emitter) {
        if let Token::String(string) = token {
            text.push_str(&String::from_utf8_lossy(&string));
        }
    }
    text
}

/// 源文件去掉注释行。
fn strings(source: &str) -> String {
    source
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            !["//", "/*", "*"]
                .iter()
                .any(|start| line.starts_with(start))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &str = "site/src/fonts/a.woff2";

    fn font(digest: &str, origin: &str, license: &str) -> Font {
        Font {
            path: FONT.to_owned(),
            name: "A".to_owned(),
            version: "1.0".to_owned(),
            digest: digest.to_owned(),
            origin: origin.to_owned(),
            license: license.to_owned(),
            characters: "首页，".to_owned(),
        }
    }

    /// 仓库里只有一个字体文件与它的许可证。
    fn with_root<T>(name: &str, run: impl FnOnce(&Path) -> T) -> T {
        let root =
            std::env::temp_dir().join(format!("laneflow-site-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("site/src/fonts")).unwrap();
        fs::create_dir_all(root.join("site/src/demo")).unwrap();
        fs::write(root.join(FONT), "font").unwrap();
        fs::write(
            root.join("OFL.txt"),
            format!("Copyright A\n{LICENSE_TITLE}\n"),
        )
        .unwrap();
        fs::write(root.join("MIT.txt"), "MIT License").unwrap();
        fs::write(root.join(STRINGS), "// 注释\n  play: '首',\n").unwrap();
        let result = run(&root);
        fs::remove_dir_all(&root).unwrap();
        result
    }

    #[test]
    fn fonts_need_a_current_record_with_the_font_license() {
        let digest = sha256(b"font");
        let own = [FONT, "site/src/a.ts"].into();
        with_root("fonts", |root| {
            let registered = [font(&digest, "上游", "OFL.txt")];
            assert_eq!(check(root, &registered, &own), Vec::<String>::new());
            for (label, fonts) in [
                ("没有登记", vec![]),
                ("文件已改变", vec![font("00", "上游", "OFL.txt")]),
                ("没有来源", vec![font(&digest, " ", "OFL.txt")]),
                ("其他许可证", vec![font(&digest, "上游", "MIT.txt")]),
                ("缺少许可证原文", vec![font(&digest, "上游", "missing.txt")]),
            ] {
                assert_eq!(check(root, &fonts, &own).len(), 1, "{label}");
            }
        });
    }

    #[test]
    fn characters_missing_from_the_subset_are_listed() {
        let fonts = [font("", "", "")];
        let pages = |text: &str| {
            [(
                "zh/index.html".to_owned(),
                format!("<p title=\"提示\">{text}<!-- 注释 --></p>"),
            )]
            .into()
        };
        with_root("characters", |root| {
            assert_eq!(
                check_characters(root, &fonts, &pages("首页，A")),
                Ok(Vec::new())
            );
            let problems = check_characters(root, &fonts, &pages("首页。站")).unwrap();
            assert_eq!(problems.len(), 1);
            assert!(problems[0].ends_with("：。站"), "{problems:?}");
            assert_eq!(check_characters(root, &[], &pages("站")), Ok(Vec::new()));
        });
    }
}
