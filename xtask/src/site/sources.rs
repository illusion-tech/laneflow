//! 核对静态目录中每个文件的来源（docs/governance/dependency-security.md §9.1）。
//!
//! 来源记录由 `site/build/provenance.ts` 在构建时写出，只列出每个输出文件用到的源文件；是否
//! 允许在这里判断。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::fonts::Font;
use super::{identity, license};

/// 静态目录中的文件到它用到的源文件，路径都用 `/` 分隔。
pub(super) type Provenance = BTreeMap<String, Vec<String>>;

const NODE_MODULES: &str = "node_modules/";
/// 仓库自有的素材与源码，以及页面显示的工具链版本。`site/public/` 不在其中：放在那里的文件不经过
/// 打包，来源无从核对。
const OWN_SOURCES: [&str; 3] = ["site/src/", "assets/brand/", "rust-toolchain.toml"];
/// 构建前由 xtask 写出的内容：演示与站点身份。演示含有的 Rust crate 由依赖图确定，见 `notices`。
const GENERATED_SOURCES: [&str; 2] = ["target/site/demo/", identity::SOURCE];

/// `xtask/data/site.toml`：无法从构建得出、须由人登记的内容。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registry {
    /// 只在构建时使用的包另外允许的许可证。
    pub(super) build_only_licenses: BTreeSet<String>,
    #[serde(default)]
    pub(super) generated: Vec<Generated>,
    #[serde(default)]
    pub(super) embedded: Vec<Embedded>,
    /// 直接写在 `site/src/` 中、取自他处的内容，例如图标的图形。
    #[serde(default)]
    pub(super) copied: Vec<Fragment>,
    #[serde(default)]
    pub(super) fonts: Vec<Font>,
}

/// 构建工具直接写入静态目录、没有源文件可对应的文件。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Generated {
    pub(super) path: String,
    pub(super) package: String,
}

/// 预编译内容的核对记录：版本与摘要任一项改变后须重新核对。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Embedded {
    pub(super) component: String,
    pub(super) version: String,
    pub(super) digest: String,
    /// 核对结论：内嵌了哪些第三方内容，许可证是什么。
    pub(super) contents: String,
    /// 保留在制品中、取自他处的代码。组件自己的许可证说明已经列出的不重复登记。
    #[serde(default)]
    pub(super) fragments: Vec<Fragment>,
}

/// 取自他处的一处内容，在第三方声明中单独列出。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fragment {
    pub(super) name: String,
    pub(super) license: String,
    /// 许可证原文在仓库中的路径，含版权声明。
    pub(super) text: String,
    /// 出处的网址。
    pub(super) sources: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct Lockfile {
    packages: BTreeMap<String, LockedPackage>,
}

#[derive(Deserialize)]
struct LockedPackage {
    version: Option<String>,
    resolved: Option<String>,
    integrity: Option<String>,
    license: Option<String>,
}

/// 随网站分发的 npm 包。
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct NpmPackage {
    /// 锁文件中的键，也是它相对 `site/` 的安装目录。
    pub(super) directory: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) license: String,
}

impl Lockfile {
    /// 全部依赖都来自 npm 官方 registry、带完整性摘要，许可证属于允许的范围。
    pub(super) fn check(
        &self,
        distributed: &BTreeSet<String>,
        build_only: &BTreeSet<String>,
    ) -> Vec<String> {
        let allowed = distributed.union(build_only).cloned().collect();
        let mut problems = Vec::new();
        for (directory, package) in self.packages.iter().filter(|(key, _)| !key.is_empty()) {
            let registry = package
                .resolved
                .as_deref()
                .is_some_and(|url| url.starts_with("https://registry.npmjs.org/"));
            if !registry || package.integrity.is_none() {
                problems.push(format!(
                    "`{directory}` 不是来自 npm 官方 registry 的锁定版本"
                ));
            }
            if let Err(problem) = check_license(directory, package, &allowed) {
                problems.push(problem);
            }
        }
        problems
    }

    /// 源文件所属的包：取路径中最内层的 `node_modules`。
    fn owner(&self, source: &str) -> Option<&str> {
        let inside = source.strip_prefix("site/")?;
        let start = inside.rfind(NODE_MODULES)? + NODE_MODULES.len();
        self.key(&inside[..start + package_length(&inside[start..])])
    }

    /// 没有打包进来的模块所属的包，例如 `shiki/langs` 属于 `shiki`。
    fn external(&self, module: &str) -> Option<&str> {
        let package = &module[..package_length(module)];
        self.key(&format!("{NODE_MODULES}{package}"))
    }

    fn key(&self, directory: &str) -> Option<&str> {
        self.packages
            .get_key_value(directory)
            .map(|(key, _)| key.as_str())
    }

    fn distributed(
        &self,
        directory: &str,
        allowed: &BTreeSet<String>,
    ) -> Result<NpmPackage, String> {
        let package = &self.packages[directory];
        let license = check_license(directory, package, allowed)?;
        Ok(NpmPackage {
            directory: directory.to_owned(),
            name: package_name(directory).to_owned(),
            version: package.version.clone().unwrap_or_default(),
            license,
        })
    }
}

fn package_name(directory: &str) -> &str {
    directory
        .rfind(NODE_MODULES)
        .map_or(directory, |start| &directory[start + NODE_MODULES.len()..])
}

/// 路径开头的包名 `name` 或 `@scope/name` 的长度。
fn package_length(path: &str) -> usize {
    let scope = if path.starts_with('@') {
        path.find('/').map_or(0, |slash| slash + 1)
    } else {
        0
    };
    path[scope..]
        .find('/')
        .map_or(path.len(), |slash| scope + slash)
}

fn check_license(
    directory: &str,
    package: &LockedPackage,
    allowed: &BTreeSet<String>,
) -> Result<String, String> {
    let license = package
        .license
        .as_ref()
        .ok_or_else(|| format!("`{directory}` 没有声明许可证"))?;
    match license::permitted(license, allowed) {
        Ok(true) => Ok(license.clone()),
        Ok(false) => Err(format!("`{directory}` 的许可证 {license} 不在允许范围内")),
        Err(error) => Err(format!("`{directory}`：{error}")),
    }
}

pub(super) fn is_own(source: &str) -> bool {
    OWN_SOURCES.iter().any(|prefix| source.starts_with(prefix))
}

/// 逐个文件核对来源，返回随网站分发的 npm 包。
pub(super) fn check(
    files: &BTreeSet<String>,
    provenance: &Provenance,
    lockfile: &Lockfile,
    registry: &Registry,
    allowed: &BTreeSet<String>,
) -> Result<BTreeSet<NpmPackage>, Vec<String>> {
    let mut problems = Vec::new();
    let mut directories = BTreeSet::new();
    let mut bundled = BTreeSet::new();
    for file in files {
        if let Some(generated) = registry.generated.iter().find(|entry| entry.path == *file) {
            let directory = format!("{NODE_MODULES}{}", generated.package);
            match lockfile.key(&directory) {
                Some(directory) => {
                    directories.insert(directory);
                }
                None => problems.push(format!("`{file}` 登记的 {} 没有安装", generated.package)),
            }
            continue;
        }
        let sources = provenance.get(file).map_or(&[][..], Vec::as_slice);
        if sources.is_empty() {
            problems.push(format!("`{file}` 没有登记来源"));
        }
        for source in sources {
            if is_own(source)
                || GENERATED_SOURCES
                    .iter()
                    .any(|prefix| source.starts_with(prefix))
            {
                continue;
            }
            let owner = match source.strip_prefix("external:") {
                Some(module) => lockfile.external(module),
                None => lockfile.owner(source),
            };
            match owner {
                Some(directory) => {
                    directories.insert(directory);
                    // 页面由服务端渲染的代码生成，不含包里的文件；其余文件直接带有包的代码。
                    if !file.ends_with(".html") {
                        bundled.insert(directory);
                    }
                }
                None => problems.push(format!("`{file}` 的来源 `{source}` 不属于仓库或已锁定的包")),
            }
        }
    }
    for directory in bundled {
        let package = &lockfile.packages[directory];
        problems.extend(check_embedded(
            registry,
            package_name(directory),
            package.version.as_deref().unwrap_or_default(),
            package.integrity.as_deref().unwrap_or_default(),
        ));
    }
    let mut packages = BTreeSet::new();
    for directory in directories {
        match lockfile.distributed(directory, allowed) {
            Ok(package) => {
                packages.insert(package);
            }
            Err(problem) => problems.push(format!("随网站分发的 {problem}")),
        }
    }
    if problems.is_empty() {
        Ok(packages)
    } else {
        Err(problems)
    }
}

/// 预编译内容须有版本与摘要都相符的核对记录。
pub(super) fn check_embedded(
    registry: &Registry,
    component: &str,
    version: &str,
    digest: &str,
) -> Option<String> {
    let Some(record) = registry
        .embedded
        .iter()
        .find(|record| record.component == component)
    else {
        return Some(format!(
            "{component} {version} 随网站分发，但 xtask/data/site.toml 没有它的核对记录"
        ));
    };
    if record.contents.trim().is_empty() {
        return Some(format!("{component} 的核对记录没有写明内嵌内容"));
    }
    (record.version != version || record.digest != digest).then(|| {
        format!(
            "{component} 的核对记录已过期：登记 {} {}，实际为 {version} {digest}",
            record.version, record.digest
        )
    })
}

/// 仓库自有的文件不得是依赖包中文件的副本：换个目录不改变它的来源。
pub(super) fn check_copies(
    root: &Path,
    sources: &BTreeSet<&str>,
    modules: &Path,
) -> Result<Vec<String>, String> {
    let mut own: BTreeMap<u64, Vec<(&str, Vec<u8>)>> = BTreeMap::new();
    for source in sources {
        let path = root.join(source);
        let bytes = fs::read(&path).map_err(|error| super::unreadable(&path, &error))?;
        own.entry(bytes.len() as u64)
            .or_default()
            .push((source, bytes));
    }
    let mut problems = Vec::new();
    // 依赖包的命令是指向包内文件的链接。
    let files = super::files_below(modules)?;
    for path in files.into_iter().filter(|path| !path.is_symlink()) {
        let size = fs::metadata(&path)
            .map_err(|error| super::unreadable(&path, &error))?
            .len();
        let Some(candidates) = own.get(&size) else {
            continue;
        };
        let bytes = fs::read(&path).map_err(|error| super::unreadable(&path, &error))?;
        for (source, _) in candidates.iter().filter(|(_, own)| *own == bytes) {
            problems.push(format!(
                "`{source}` 是依赖包文件 `{}` 的副本",
                path.display()
            ));
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTEGRITY: &str = "sha512-AAAA";

    fn lockfile() -> Lockfile {
        let package = |license: &str| {
            serde_json::json!({
                "version": "1.2.3",
                "resolved": "https://registry.npmjs.org/x/-/x-1.2.3.tgz",
                "integrity": INTEGRITY,
                "license": license,
            })
        };
        serde_json::from_value(serde_json::json!({ "packages": {
            "": { "version": "0.0.0" },
            "node_modules/plain": package("MIT"),
            "node_modules/@scope/tool": package("Apache-2.0"),
            "node_modules/plain/node_modules/inner": package("MPL-2.0"),
            "node_modules/strong": package("GPL-3.0-only"),
        }}))
        .unwrap()
    }

    fn registry(extra: &str) -> Registry {
        toml::from_str(&format!("build_only_licenses = [\"MPL-2.0\"]\n{extra}")).unwrap()
    }

    fn allowed() -> BTreeSet<String> {
        ["MIT", "Apache-2.0"].map(str::to_owned).into()
    }

    fn run(file: &str, sources: &[&str], registry: &Registry) -> Result<Vec<String>, Vec<String>> {
        let provenance = [(
            file.to_owned(),
            sources.iter().map(|source| (*source).to_owned()).collect(),
        )]
        .into();
        let files = [file.to_owned()].into();
        check(&files, &provenance, &lockfile(), registry, &allowed())
            .map(|packages| packages.into_iter().map(|package| package.name).collect())
    }

    #[test]
    fn pages_may_use_the_repository_and_permitted_packages() {
        assert_eq!(
            run(
                "index.html",
                &[
                    "site/src/pages/index.astro",
                    "assets/brand/laneflow-mark.svg",
                    "rust-toolchain.toml",
                    "target/site/demo/native-digests.json",
                    "site/node_modules/@scope/tool/dist/a.js",
                    "external:plain/part/a",
                    "external:@scope/tool",
                    "external:@scope/tool/part",
                ],
                &registry(""),
            ),
            Ok(vec!["@scope/tool".to_owned(), "plain".to_owned()])
        );
    }

    #[test]
    fn unregistered_sources_are_rejected() {
        let none = registry("");
        for (label, file, sources) in [
            ("复制到 public/ 的文件没有来源", "copied.js", &[][..]),
            ("public/ 不是自有来源", "a.js", &["site/public/a.js"][..]),
            ("仓库外的文件", "a.js", &["../elsewhere/a.js"][..]),
            (
                "构建工具的虚拟模块",
                "a.js",
                &["virtual:vite/helper.js"][..],
            ),
            ("没有锁定的包", "index.html", &["external:missing"][..]),
            (
                "名称相近的包",
                "index.html",
                &["external:plain-other/part"][..],
            ),
            (
                "只允许构建时使用",
                "index.html",
                &["site/node_modules/plain/node_modules/inner/a.js"][..],
            ),
            (
                "强 copyleft",
                "index.html",
                &["site/node_modules/strong/a.js"][..],
            ),
        ] {
            assert!(run(file, sources, &none).is_err(), "{label}");
        }
    }

    #[test]
    fn generated_files_are_registered_with_an_installed_package() {
        let entry = |package: &str| {
            registry(&format!(
                "[[generated]]\npath = \"map.xml\"\npackage = \"{package}\"\n"
            ))
        };
        assert_eq!(
            run("map.xml", &[], &entry("plain")),
            Ok(vec!["plain".to_owned()])
        );
        assert!(run("map.xml", &[], &entry("missing")).is_err());
        assert!(run("other.xml", &[], &entry("plain")).is_err());
    }

    #[test]
    fn bundled_packages_need_a_current_record() {
        let record = |version: &str, digest: &str, contents: &str| {
            registry(&format!(
                "[[embedded]]\ncomponent = \"plain\"\nversion = \"{version}\"\ndigest = \"{digest}\"\ncontents = \"{contents}\"\n"
            ))
        };
        let source = &["site/node_modules/plain/dist/a.js"];
        assert!(run("a.js", source, &record("1.2.3", INTEGRITY, "无")).is_ok());
        for (label, registry) in [
            ("缺少记录", registry("")),
            ("版本过期", record("1.2.2", INTEGRITY, "无")),
            ("摘要过期", record("1.2.3", "sha512-BBBB", "无")),
            ("没有结论", record("1.2.3", INTEGRITY, "")),
        ] {
            assert!(run("a.js", source, &registry).is_err(), "{label}");
        }
    }

    #[test]
    fn locked_packages_come_from_the_official_registry_with_known_licenses() {
        let build_only = ["MPL-2.0".to_owned()].into();
        assert_eq!(
            lockfile().check(&allowed(), &build_only),
            ["`node_modules/strong` 的许可证 GPL-3.0-only 不在允许范围内"]
        );
        let odd: Lockfile = serde_json::from_value(serde_json::json!({ "packages": {
            "node_modules/git": { "resolved": "git+https://example.com/a.git", "license": "MIT" },
            "node_modules/silent": {
                "resolved": "https://registry.npmjs.org/s.tgz", "integrity": INTEGRITY
            },
        }}))
        .unwrap();
        assert_eq!(odd.check(&allowed(), &build_only).len(), 2);
    }

    #[test]
    fn copies_of_dependency_files_are_found_by_content() {
        let root =
            std::env::temp_dir().join(format!("laneflow-site-copies-{}", std::process::id()));
        let modules = root.join("site/node_modules/plain");
        fs::create_dir_all(&modules).unwrap();
        fs::create_dir_all(root.join("site/src")).unwrap();
        fs::write(modules.join("a.js"), "export const a = 1;").unwrap();
        fs::write(root.join("site/src/copy.js"), "export const a = 1;").unwrap();
        fs::write(root.join("site/src/own.js"), "export const a = 2;").unwrap();
        let sources = ["site/src/copy.js", "site/src/own.js"].into();
        let problems = check_copies(&root, &sources, &root.join("site/node_modules")).unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("site/src/copy.js"), "{problems:?}");
    }
}
