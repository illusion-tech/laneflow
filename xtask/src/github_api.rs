//! 经 GitHub CLI 读 GitHub API。合并组逐任务回放、默认测试复用与 CodeQL 回执
//! 共用这一处，不在各模块里各留一份调用。

use std::process::Command;

use serde::de::DeserializeOwned;

/// 读取 GitHub API 的一条路径。生产经 GitHub CLI；测试给固定应答。
pub(crate) trait Transport {
    fn get(&self, endpoint: &str, subject: &str) -> Result<String, String>;
}

pub(crate) struct GhCli;

impl Transport for GhCli {
    fn get(&self, endpoint: &str, subject: &str) -> Result<String, String> {
        let mut command = Command::new("gh");
        command.args(["api", endpoint]);
        if endpoint.ends_with("/logs") {
            // Runner 日志含终端颜色控制序列，子进程输出只供解析。
            command.arg("--allow-escape-sequences");
        }
        let result = command
            .output()
            .map_err(|_| "无法启动 GitHub CLI".to_owned())?;
        // 下载日志时 HTTP 错误可携带有时限的下载地址。
        if !result.status.success() {
            return Err(format!("GitHub API 无法读取{subject}"));
        }
        String::from_utf8(result.stdout).map_err(|_| format!("{subject}不是有效的 UTF-8"))
    }
}

/// 指向一个仓库的客户端，路径相对 `repos/<仓库>/`。
pub(crate) struct Github<'a> {
    pub(crate) repository: &'a str,
    pub(crate) transport: &'a dyn Transport,
}

impl Github<'_> {
    pub(crate) fn get(&self, path: &str, subject: &str) -> Result<String, String> {
        self.transport
            .get(&format!("repos/{}/{}", self.repository, path), subject)
    }

    pub(crate) fn json<T: DeserializeOwned>(&self, path: &str, subject: &str) -> Result<T, String> {
        serde_json::from_str(&self.get(path, subject)?)
            .map_err(|_| format!("{subject}的 Actions 元数据格式无法识别"))
    }

    /// 下载一个 job 的日志。偶发瞬时失败，重试一次。
    pub(crate) fn job_log(&self, job: u64) -> Result<String, String> {
        let path = format!("actions/jobs/{job}/logs");
        let subject = format!(" job {job} 的日志");
        self.get(&path, &subject)
            .or_else(|_| self.get(&path, &subject))
    }
}
