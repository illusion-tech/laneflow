//! 制品的身份：源码提交，以及完整静态目录的摘要（docs/design/website.md §9.5）。

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{captured, unreadable};

/// 站点根目录中的身份文件，也是页脚显示的提交的来源。
pub(super) const FILE: &str = "identity.json";
/// 构建前写出，页面从这里读取。
pub(super) const SOURCE: &str = "target/site/identity.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    pub(super) home: Home,
    /// 文档门户上线前为空。
    pub(super) docs: Option<Docs>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Home {
    pub(super) commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Docs {
    /// 首次 Alpha 前没有版本号。
    pub(super) version: Option<String>,
    pub(super) commit: String,
}

impl Identity {
    /// 日常构建取当前提交，不反映未提交的修改。
    pub(super) fn of_head(root: &Path) -> Result<Self, String> {
        let commit = head(root)?;
        Ok(Self {
            home: Home { commit },
            docs: None,
        })
    }

    /// 发布时，检出的内容须正是身份所指的提交。
    pub(super) fn check_checkout(&self, root: &Path) -> Result<(), String> {
        let head = head(root)?;
        if head != self.home.commit {
            return Err(format!(
                "检出的提交是 {head}，与发布身份 {} 不同",
                self.home.commit
            ));
        }
        let changes = git(root, &["status", "--porcelain"])?;
        if changes.is_empty() {
            Ok(())
        } else {
            Err(format!("检出的内容有修改，不能发布:\n{changes}"))
        }
    }

    pub(super) fn render(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self)
            .map(|json| json + "\n")
            .map_err(|error| format!("无法写出站点身份: {error}"))
    }
}

fn head(root: &Path) -> Result<String, String> {
    git(root, &["rev-parse", "HEAD"])
}

pub(super) fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    captured(Command::new("git").current_dir(root).args(args))
        .map(|output| output.trim_end().to_owned())
}

/// 按路径排序列出每个文件及其 SHA-256，格式与 `sha256sum` 相同。制品摘要是这份清单的 SHA-256，
/// 发布 job 用 `sha256sum` 重新计算。
pub(super) fn manifest(dist: &Path, files: &BTreeSet<String>) -> Result<String, String> {
    files
        .iter()
        .map(|file| {
            let path = dist.join(file);
            let content = fs::read(&path).map_err(|error| unreadable(&path, &error))?;
            Ok(format!("{}  {file}\n", sha256(&content)))
        })
        .collect()
}

pub(super) fn sha256(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
