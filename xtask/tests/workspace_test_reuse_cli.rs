//! 两个默认测试复用影子命令的进程级行为：结论行进 stdout，报告进 step summary，取不到
//! 证据时照样成功退出。判定逻辑在 `ci_plan::workspace_test_*` 的单元测试里。

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "laneflow-workspace-test-reuse-cli-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("sandbox");
        Self { root }
    }

    /// 在读不到 GitHub CLI 的环境里跑 xtask：PATH 上只有 rustc 所在的目录与本沙箱。
    /// xtask 启动时先核对工具链，所以要留 rustc；读不到 GitHub CLI 时两个命令都该把
    /// 「取不到证据」写成回退，而不是让影子 job 失败。
    fn xtask(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .current_dir(&self.root)
            .args(args)
            .env("PATH", path_with_only_rustc(&self.root))
            .env("GITHUB_REPOSITORY", "illusion-tech/laneflow")
            .env("GITHUB_STEP_SUMMARY", self.root.join("summary.md"))
            .output()
            .expect("xtask")
    }

    fn summary(&self) -> String {
        fs::read_to_string(self.root.join("summary.md"))
            .expect("step summary")
            .trim_end()
            .to_owned()
    }

    /// workflow 在调用 cargo 之前存下的步骤环境（`env -0` 的形状）所在的路径，命令行的
    /// 第三个参数。
    fn step_env(&self) -> String {
        let path = self.root.join("step-env");
        fs::write(&path, b"PATH=/usr/bin\0RUSTFLAGS=-C debuginfo=0\0").expect("step env");
        path.display().to_string()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // 只清理本测试通过 create_dir 独占创建的沙箱。
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn path_with_only_rustc(sandbox: &Path) -> OsString {
    let rustc = if cfg!(windows) { "rustc.exe" } else { "rustc" };
    let directory = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path).find(|directory| directory.join(rustc).is_file())
        })
        .expect("PATH 上找得到 rustc");
    std::env::join_paths([directory, sandbox.to_path_buf()]).expect("PATH 可拼接")
}

const LINE: &str = "workspace-test-reuse";
const UNAVAILABLE: &str = "无法启动 GitHub CLI";

#[test]
fn reuse_cli_prejudgement_reports_an_unreadable_github_as_a_fallback() {
    let sandbox = Sandbox::new();
    let output = sandbox.xtask(&[
        "prejudge-workspace-test-reuse",
        "900",
        "1",
        &sandbox.step_env(),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // runner 上报告进 step summary，stdout 是结论行加一行报告首行，给读日志的人看。
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{LINE} prejudge=unavailable reason=\"{UNAVAILABLE}\"\n回退。{UNAVAILABLE}\n")
    );
    assert_eq!(
        sandbox.summary(),
        format!("### workspace 默认测试复用前置判定（影子）\n\n回退。{UNAVAILABLE}")
    );
}

#[test]
fn reuse_cli_audit_reports_an_unreadable_github_as_a_fallback() {
    let sandbox = Sandbox::new();
    let output = sandbox.xtask(&["audit-workspace-test-reuse", "900", "1"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{LINE} postjudge=unavailable reason=\"{UNAVAILABLE}\"\n回退。{UNAVAILABLE}\n")
    );
    assert_eq!(
        sandbox.summary(),
        format!("### workspace 默认测试复用影子判定\n\n回退。{UNAVAILABLE}")
    );
}

#[test]
fn reuse_cli_without_a_step_summary_the_report_goes_to_stdout() {
    let sandbox = Sandbox::new();
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(&sandbox.root)
        .args([
            "prejudge-workspace-test-reuse",
            "900",
            "1",
            &sandbox.step_env(),
        ])
        .env("PATH", path_with_only_rustc(&sandbox.root))
        .env("GITHUB_REPOSITORY", "illusion-tech/laneflow")
        .env_remove("GITHUB_STEP_SUMMARY")
        .output()
        .expect("xtask");
    assert!(output.status.success());
    // 本地干跑：报告直接印到 stdout，结论行仍是第一行，报告首行不重复印。
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "{LINE} prejudge=unavailable reason=\"{UNAVAILABLE}\"\n\
             ### workspace 默认测试复用前置判定（影子）\n\n回退。{UNAVAILABLE}\n\n\n"
        )
    );
}

#[test]
fn reuse_cli_both_commands_need_a_run_id_and_an_attempt() {
    let sandbox = Sandbox::new();
    for command in [
        "prejudge-workspace-test-reuse",
        "audit-workspace-test-reuse",
    ] {
        for (args, expected) in [
            (&[][..], "需要 workflow run ID"),
            (&["900"][..], "需要 workflow run ID"),
            (&["x", "1"][..], "无效的 workflow run ID"),
            (&["900", "x"][..], "无效的 workflow run attempt"),
        ] {
            let mut argv = vec![command];
            argv.extend_from_slice(args);
            // 前置判定的第三个参数是步骤环境文件的路径；run ID 与 attempt 先核对，给它
            // 一个占位。
            if command == "prejudge-workspace-test-reuse" && args.len() == 2 {
                argv.push("step-env");
            }
            let output = sandbox.xtask(&argv);
            assert_eq!(output.status.code(), Some(1), "{command} {args:?}");
            assert!(output.stdout.is_empty(), "{command} {args:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(expected), "{command} {args:?}：{stderr}");
        }
    }
    // 前置判定还要知道步骤环境存在哪里；事后判定不读它。
    let output = sandbox.xtask(&["prejudge-workspace-test-reuse", "900", "1"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("需要 workflow run ID、attempt 与步骤环境文件的路径"),
        "{stderr}"
    );
    // 参数不全就不写报告。
    assert!(!sandbox.root.join("summary.md").exists());
}
