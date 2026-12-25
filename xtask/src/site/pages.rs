//! 核对构建出的页面：安全策略、站内链接与锚点、404 页面（docs/design/website.md §6.2、§7.2）。

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use html5gum::emitters::default::DefaultEmitter;
use html5gum::{StartTag, Token, Tokenizer};

use super::identity::Identity;

/// 站点地址。每个页面的规范地址须以它开头，因此与 `site/astro.config.ts` 不一致时检查失败。
pub(super) const ORIGIN: &str = "https://laneflow.illusiontech.cn";
const REPOSITORY: &str = "https://github.com/illusion-tech/laneflow/";
const NOT_FOUND: &str = "404.html";
/// 404 页面须能回到的两个首页。
const HOMES: [&str; 2] = ["/", "/zh/"];
/// 这几项不会沿用 `default-src`，须逐项写出。
const CLOSED_DIRECTIVES: [&str; 3] = ["default-src", "base-uri", "form-action"];
const URL_ATTRIBUTES: [&str; 7] = [
    "href", "src", "srcset", "poster", "data", "action", "content",
];

#[derive(Default)]
struct Page {
    ids: BTreeSet<String>,
    /// 元素名与它引用的地址。
    links: BTreeSet<(String, String)>,
    canonical: Option<String>,
    problems: Vec<String>,
}

/// `pages` 是静态目录中全部 HTML 文件的内容，`files` 是全部文件，`root` 是仓库根。
pub(super) fn check(
    pages: &BTreeMap<String, String>,
    files: &BTreeSet<String>,
    root: &Path,
    identity: &Identity,
) -> Vec<String> {
    let source = format!("{REPOSITORY}commit/{}", identity.home.commit);
    let parsed: BTreeMap<_, _> = pages
        .iter()
        .map(|(file, html)| (file.as_str(), parse(html)))
        .collect();
    let mut problems = Vec::new();
    for (file, page) in &parsed {
        let mut found = page.problems.clone();
        if *file == NOT_FOUND {
            for home in HOMES {
                if !page.links.contains(&("a".to_owned(), home.to_owned())) {
                    found.push(format!("没有链接到 `{home}`"));
                }
            }
        } else {
            let expected = format!("{ORIGIN}/{}", file.trim_end_matches("index.html"));
            if page.canonical.as_ref() != Some(&expected) {
                found.push(format!("规范地址应为 `{expected}`"));
            }
            if !page.links.contains(&("a".to_owned(), source.clone())) {
                found.push(format!("页脚没有链接到源码提交 `{source}`"));
            }
        }
        for (tag, url) in &page.links {
            if let Err(problem) = resolve(file, tag, url, &parsed, files, root) {
                found.push(format!("<{tag}> 的地址 `{url}` {problem}"));
            }
        }
        problems.extend(
            found
                .into_iter()
                .map(|problem| format!("`{file}`：{problem}")),
        );
    }
    if !parsed.contains_key(NOT_FOUND) {
        problems.push(format!("缺少 {NOT_FOUND}"));
    }
    problems
}

fn resolve(
    from: &str,
    tag: &str,
    url: &str,
    pages: &BTreeMap<&str, Page>,
    files: &BTreeSet<String>,
    root: &Path,
) -> Result<(), &'static str> {
    let local = url.strip_prefix(ORIGIN).unwrap_or(url);
    if let Some(anchor) = local.strip_prefix('#') {
        return has_anchor(&pages[from], anchor);
    }
    if local.starts_with('/') && !local.starts_with("//") {
        let (path, anchor) = local.split_once('#').unwrap_or((local, ""));
        let mut file = path[1..].to_owned();
        if path.ends_with('/') {
            file.push_str("index.html");
        }
        if !files.contains(&file) {
            return Err("在网站中不存在");
        }
        return match pages.get(file.as_str()) {
            Some(page) => has_anchor(page, anchor),
            None => Ok(()),
        };
    }
    if tag != "a" {
        return Err("不是本站的资源");
    }
    if let Some(path) = url.strip_prefix(REPOSITORY).and_then(|rest| {
        rest.strip_prefix("blob/main/")
            .or(rest.strip_prefix("tree/main/"))
    }) {
        let path = path.split_once('#').map_or(path, |(path, _)| path);
        return if root.join(path).exists() {
            Ok(())
        } else {
            Err("在仓库中不存在")
        };
    }
    if url.starts_with("https://") {
        Ok(())
    } else {
        Err("既不是以 `/` 开头的站内地址，也不是 https 地址")
    }
}

fn has_anchor(page: &Page, anchor: &str) -> Result<(), &'static str> {
    if anchor.is_empty() || page.ids.contains(anchor) {
        Ok(())
    } else {
        Err("指向不存在的锚点")
    }
}

fn parse(html: &str) -> Page {
    let mut page = Page::default();
    let mut policy = None;
    // 脚本与样式中的文字不当作标签。
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    for Ok(token) in Tokenizer::new_with_emitter(html, emitter) {
        let Token::StartTag(tag) = token else {
            continue;
        };
        let name = String::from_utf8_lossy(&tag.name).into_owned();
        // 策略只约束它之后的内容，因此必须先于任何脚本、样式与资源。
        if policy.is_none() && ["script", "style", "link", "img", "body"].contains(&name.as_str()) {
            page.problems.push(format!("<{name}> 之前没有安全策略"));
            policy = Some(());
        }
        if attribute(&tag, "http-equiv")
            .is_some_and(|value| value.eq_ignore_ascii_case("content-security-policy"))
            && policy.replace(()).is_none()
        {
            check_policy(
                &attribute(&tag, "content").unwrap_or_default(),
                &mut page.problems,
            );
        }
        check_inline(&name, &tag, &mut page.problems);
        page.ids.extend(attribute(&tag, "id"));
        if name == "link" && attribute(&tag, "rel").as_deref() == Some("canonical") {
            page.canonical = attribute(&tag, "href");
        }
        for key in URL_ATTRIBUTES {
            let Some(value) = attribute(&tag, key) else {
                continue;
            };
            match key {
                "srcset" => page.links.extend(
                    value
                        .split(',')
                        .filter_map(|candidate| candidate.split_whitespace().next())
                        .map(|url| (name.clone(), url.to_owned())),
                ),
                "content" if !value.starts_with("https://") => {}
                _ => {
                    page.links.insert((name.clone(), value));
                }
            }
        }
    }
    page
}

fn attribute(tag: &StartTag<()>, name: &str) -> Option<String> {
    tag.attributes
        .get(name.as_bytes())
        .map(|value| String::from_utf8_lossy(value).into_owned())
}

/// 策略不放行内联内容。浏览器会静默忽略它们，所以在这里报告。
fn check_inline(name: &str, tag: &StartTag<()>, problems: &mut Vec<String>) {
    if name == "style" || (name == "script" && attribute(tag, "src").is_none()) {
        problems.push(format!("含有内联的 <{name}>"));
    }
    for key in tag.attributes.keys() {
        let key = String::from_utf8_lossy(key);
        if key == "style" || key.starts_with("on") {
            problems.push(format!("<{name}> 含有内联的 `{key}`"));
        }
    }
}

/// 与浏览器一致：指令名不区分 ASCII 大小写，重复的指令只有第一条生效。
fn check_policy(policy: &str, problems: &mut Vec<String>) {
    let mut directives: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for directive in policy.split(';') {
        let mut words = directive.split_ascii_whitespace();
        let Some(name) = words.next() else {
            continue;
        };
        match directives.entry(name.to_ascii_lowercase()) {
            Entry::Occupied(first) => problems.push(format!("安全策略的 {} 重复", first.key())),
            Entry::Vacant(place) => {
                place.insert(words.collect());
            }
        }
    }
    for name in CLOSED_DIRECTIVES {
        if directives
            .get(name)
            .is_none_or(|sources| *sources != ["'none'"])
        {
            problems.push(format!("安全策略的 {name} 应为 'none'"));
        }
    }
    for (name, sources) in &directives {
        for source in sources {
            let permitted = match *source {
                "'self'" | "'none'" => true,
                "'wasm-unsafe-eval'" => name == "script-src",
                _ => false,
            };
            if !permitted {
                problems.push(format!("安全策略的 {name} 不应放行 {source}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site::identity::Home;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const POLICY: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; \
                          img-src 'self'; base-uri 'none'; form-action 'none'";

    fn page(path: &str, policy: &str, body: &str) -> String {
        format!(
            "<!doctype html><html><head>\
             <meta http-equiv=\"content-security-policy\" content=\"{policy}\">\
             <link rel=\"canonical\" href=\"{ORIGIN}{path}\">\
             <script type=\"module\" src=\"/a.js\"></script>\
             </head><body id=\"top\">{body}\
             <footer><a href=\"{REPOSITORY}commit/{COMMIT}\">Built from</a></footer></body></html>"
        )
    }

    fn identity() -> Identity {
        Identity {
            home: Home {
                commit: COMMIT.to_owned(),
            },
            docs: None,
        }
    }

    fn not_found(body: &str) -> String {
        format!("<meta http-equiv=\"content-security-policy\" content=\"{POLICY}\">{body}")
    }

    /// 只替换首页，其余文件保持正确。
    fn problems(home: String) -> Vec<String> {
        let pages: BTreeMap<_, _> = [
            ("index.html", home),
            (
                "zh/index.html",
                page("/zh/", POLICY, "<h2 id=\"same\">一致</h2>"),
            ),
            (
                NOT_FOUND,
                not_found("<a href=\"/\">Home</a><a href=\"/zh/\">首页</a>"),
            ),
        ]
        .map(|(file, html)| (file.to_owned(), html))
        .into();
        let mut files: BTreeSet<_> = pages.keys().cloned().collect();
        files.extend(["a.js", "b.webp"].map(str::to_owned));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        check(&pages, &files, root, &identity())
    }

    #[test]
    fn valid_links_and_policy_are_accepted() {
        let body = "<a href=\"#top\">1</a><a href=\"/zh/#same\">2</a>\
                    <img src=\"/b.webp\" srcset=\"/b.webp 1x, /b.webp 2x\">\
                    <a href=\"https://github.com/illusion-tech/laneflow/blob/main/README.md#x\">3</a>\
                    <a href=\"https://example.com/\">4</a>";
        assert_eq!(problems(page("/", POLICY, body)), Vec::<String>::new());
    }

    #[test]
    fn broken_links_are_reported() {
        for body in [
            "<a href=\"#missing\">锚点</a>",
            "<a href=\"/zh/#missing\">另一页的锚点</a>",
            "<a href=\"/missing/\">页面</a>",
            "<a href=\"zh/\">相对地址</a>",
            "<a href=\"http://example.com/\">明文</a>",
            "<a href=\"//example.com/\">省略协议</a>",
            "<a href=\"https://github.com/illusion-tech/laneflow/blob/main/missing.md\">仓库文件</a>",
            "<img src=\"https://example.com/b.webp\">",
            "<img src=\"/b.webp\" srcset=\"/b.webp 1x, /missing.webp 2x\">",
        ] {
            let found = problems(page("/", POLICY, body));
            assert_eq!(found.len(), 1, "{body}: {found:?}");
        }
    }

    #[test]
    fn inline_content_is_reported() {
        for body in [
            "<script>run()</script>",
            "<style>p { color: red }</style>",
            "<p style=\"color: red\"></p>",
            "<p onclick=\"run()\"></p>",
        ] {
            let found = problems(page("/", POLICY, body));
            assert_eq!(found.len(), 1, "{body}: {found:?}");
        }
    }

    #[test]
    fn weak_or_late_policies_are_reported() {
        for policy in [
            POLICY.replace("'self' 'wasm", "'self' 'unsafe-inline' 'wasm"),
            POLICY.replace("img-src 'self'", "img-src *"),
            POLICY.replace("img-src 'self'", "img-src 'wasm-unsafe-eval'"),
            POLICY.replace("default-src 'none'", "default-src 'self'"),
            POLICY.replace("; base-uri 'none'", ""),
        ] {
            let found = problems(page("/", &policy, ""));
            assert_eq!(found.len(), 1, "{policy}: {found:?}");
        }
        let late = page("/", POLICY, "").replace("<head>", "<head><script src=\"/a.js\"></script>");
        assert_eq!(problems(late).len(), 1);
    }

    #[test]
    fn policies_are_read_the_way_browsers_read_them() {
        let upper = POLICY.replace("default-src", "Default-Src");
        assert_eq!(problems(page("/", &upper, "")), [""; 0]);
        for (extra, count) in [
            ("default-src 'none'", 1),
            ("Default-Src 'none'", 1),
            // 生效的是前一条，因此它放行的来源也要报告。
            ("default-src 'self'", 2),
        ] {
            let found = problems(page("/", &format!("{extra}; {POLICY}"), ""));
            assert_eq!(found.len(), count, "{extra}: {found:?}");
        }
        let hidden = problems(page("/", &format!("{POLICY}; img-src *"), ""));
        assert_eq!(hidden.len(), 1, "{hidden:?}");
    }

    #[test]
    fn every_page_names_its_own_address() {
        assert_eq!(problems(page("/zh/", POLICY, "")).len(), 1);
    }

    #[test]
    fn every_page_shows_the_commit_it_was_built_from() {
        for footer in ["", "Built from"] {
            let html = page("/", POLICY, "").replace(COMMIT, footer);
            assert_eq!(problems(html).len(), 1, "{footer}");
        }
    }

    #[test]
    fn the_not_found_page_leads_to_both_languages() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let only = |html: Option<String>| {
            let pages: BTreeMap<_, _> = html
                .into_iter()
                .map(|html| (NOT_FOUND.to_owned(), html))
                .collect();
            let files = ["index.html", "zh/index.html"].map(str::to_owned).into();
            check(&pages, &files, root, &identity()).len()
        };
        assert_eq!(only(None), 1);
        assert_eq!(only(Some(not_found("<a href=\"/\">Home</a>"))), 1);
    }
}
