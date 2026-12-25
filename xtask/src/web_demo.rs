//! 官网首页演示的浏览器构建与核对（docs/design/website.md §5）。
//!
//! `build-web-demo` 生成 `target/site/demo/`：`.wasm`、`wasm-bindgen` 生成的接口文件，以及
//! 同一提交的原生程序给出的摘要；它也写出页脚读取的站点身份。`check-web-demo` 生成演示后启动
//! 无界面浏览器，装载这个目录里的模块，经生成的接口重新推进核对负载，与原生摘要逐个种子比较。

use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Deserialize;

const PACKAGE: &str = "laneflow-web-demo";
const LIBRARY: &str = "laneflow_web_demo";
const NATIVE_BINARY: &str = "laneflow-web-demo-native";
const BROWSER_TEST: &str = "browser";
const WASM_TARGET: &str = "wasm32-unknown-unknown";
const PROFILE: &str = "web-demo";
const OUTPUT_DIR: &str = "target/site/demo";
const NATIVE_DIGESTS_FILE: &str = "native-digests.json";
const NATIVE_DIGESTS_ENV: &str = "LANEFLOW_WEB_DEMO_NATIVE_DIGESTS";
/// 访客下载的 `.wasm` 与接口文件按 gzip 9 级压缩后的合计上限。
const MAX_COMPRESSED_BYTES: usize = 1_000_000;
/// 首页核对的固定负载（docs/design/website.md §5.4）。与演示 crate 的常量分开写：原生程序
/// 少跑或标错时在这里失败，不会两边一起变。
const VERIFY_VEHICLES: u32 = 100;
const VERIFY_TICKS: u32 = 6_000;
const VERIFY_SEEDS: [u32; 5] = [0, 1, 2, 3, 4];
/// 浏览器测试的总时限（秒）；默认的 20 秒在负载较高的 CI 机器上余量不足。
const BROWSER_TIMEOUT_SECONDS: &str = "180";

/// 原生程序的输出，页面读取同一份文件。
#[derive(Deserialize)]
struct NativeDigests {
    vehicles: u32,
    ticks: u32,
    runs: Vec<NativeRun>,
}

#[derive(Deserialize)]
struct NativeRun {
    seed: u32,
    digest: String,
}

pub(crate) fn build(args: &[String]) -> Result<(), String> {
    let root = checked_root(args, "build-web-demo")?;
    build_output(&root)?;
    crate::site::write_identity(&root)
}

pub(crate) fn check(args: &[String]) -> Result<(), String> {
    let root = checked_root(args, "check-web-demo")?;
    let native_digests = build_output(&root)?;
    let test = cargo_artifact(
        cargo(&root)
            .args(["test", "--no-run", "--test", BROWSER_TEST])
            .args(["--profile", PROFILE, "--target", WASM_TARGET])
            .env(NATIVE_DIGESTS_ENV, native_digests),
        BROWSER_TEST,
        "wasm",
    )?;
    // 测试服务器从当前目录提供文件：浏览器导入的就是刚生成的模块。
    run(Command::new("wasm-bindgen-test-runner")
        .arg(test)
        .current_dir(root.join(OUTPUT_DIR))
        .env("WASM_BINDGEN_TEST_TIMEOUT", BROWSER_TIMEOUT_SECONDS))?;
    println!(
        "首页演示核对通过：{} 个种子的浏览器摘要与原生程序相同",
        VERIFY_SEEDS.len()
    );
    Ok(())
}

pub(crate) fn checked_root(args: &[String], command: &str) -> Result<PathBuf, String> {
    if !args.is_empty() {
        return Err(format!("用法：cargo run --locked -p xtask -- {command}"));
    }
    crate::toolchain_pinning::workspace_root()
}

/// 构建访客下载的文件与原生摘要，核对体积与摘要的身份，返回摘要文件的内容。
pub(crate) fn build_output(root: &Path) -> Result<String, String> {
    check_bindgen_version(root)?;
    let wasm = cargo_artifact(
        // 只有浏览器需要 cdylib，清单里不声明：其余构建与 Wire 审计面对的是普通的库。
        cargo(root)
            .args(["rustc", "--lib", "--crate-type", "cdylib"])
            .args(["--profile", PROFILE, "--target", WASM_TARGET]),
        LIBRARY,
        "wasm",
    )?;
    let native = cargo_artifact(
        cargo(root).args(["build", "--bin", NATIVE_BINARY, "--release"]),
        NATIVE_BINARY,
        std::env::consts::EXE_EXTENSION,
    )?;

    let output = root.join(OUTPUT_DIR);
    if let Err(error) = fs::remove_dir_all(&output)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("无法清理 `{OUTPUT_DIR}`: {error}"));
    }
    run(Command::new("wasm-bindgen")
        .args(["--target", "web"])
        .args(["--remove-name-section", "--remove-producers-section"])
        .arg("--out-dir")
        .arg(&output)
        .arg(&wasm))?;
    check_size(&output)?;

    let json = captured(&mut Command::new(native))?;
    check_native_digests(&json)?;
    let path = output.join(NATIVE_DIGESTS_FILE);
    fs::write(&path, &json).map_err(|error| format!("无法写入 `{}`: {error}", path.display()))?;
    Ok(json)
}

/// 命令行工具与库的版本必须相同，否则生成的接口可能与模块不符。
fn check_bindgen_version(root: &Path) -> Result<(), String> {
    let lockfile = fs::read_to_string(root.join("Cargo.lock"))
        .map_err(|error| format!("无法读取 Cargo.lock: {error}"))?;
    let locked = locked_version(&lockfile, "wasm-bindgen")?;
    let hint = format!("请安装 wasm-bindgen {locked}（含 wasm-bindgen-test-runner）并放入 PATH");
    let reported = captured(Command::new("wasm-bindgen").arg("--version"))
        .map_err(|error| format!("{error}\n{hint}"))?;
    if reported.split_whitespace().nth(1) == Some(locked.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "PATH 中的工具是 `{}`，与 Cargo.lock 不符；{hint}",
            reported.trim()
        ))
    }
}

fn locked_version(lockfile: &str, name: &str) -> Result<String, String> {
    let lockfile: toml::Value =
        toml::from_str(lockfile).map_err(|error| format!("Cargo.lock 解析失败: {error}"))?;
    let versions: Vec<_> = lockfile["package"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| package["name"].as_str() == Some(name))
        .filter_map(|package| package["version"].as_str())
        .collect();
    match versions.as_slice() {
        [version] => Ok((*version).to_owned()),
        _ => Err(format!(
            "Cargo.lock 应恰好有一个 {name}，实际为 {versions:?}"
        )),
    }
}

fn check_size(output: &Path) -> Result<(), String> {
    let mut total = 0;
    for name in [format!("{LIBRARY}_bg.wasm"), format!("{LIBRARY}.js")] {
        let path = output.join(&name);
        let bytes =
            fs::read(&path).map_err(|error| format!("无法读取 `{}`: {error}", path.display()))?;
        let compressed = gzip_len(&bytes)?;
        println!(
            "{name}：{} 字节，gzip 9 级后 {compressed} 字节",
            bytes.len()
        );
        total += compressed;
    }
    check_budget(total)
}

fn check_budget(total: usize) -> Result<(), String> {
    if total <= MAX_COMPRESSED_BYTES {
        println!("首页演示的下载体积为 {total} 字节，上限 {MAX_COMPRESSED_BYTES} 字节");
        Ok(())
    } else {
        Err(format!(
            "首页演示的下载体积为 {total} 字节，超过上限 {MAX_COMPRESSED_BYTES} 字节（docs/design/website.md §5.5）"
        ))
    }
}

fn gzip_len(bytes: &[u8]) -> Result<usize, String> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(bytes)
        .and_then(|()| encoder.finish())
        .map(|compressed| compressed.len())
        .map_err(|error| format!("gzip 压缩失败: {error}"))
}

/// 摘要文件必须恰好是约定的负载：车辆数、拍数与按顺序排列的种子都相符，每个种子一个摘要。
fn check_native_digests(json: &str) -> Result<(), String> {
    let digests: NativeDigests =
        serde_json::from_str(json).map_err(|error| format!("原生摘要解析失败: {error}"))?;
    if (digests.vehicles, digests.ticks) != (VERIFY_VEHICLES, VERIFY_TICKS) {
        return Err(format!(
            "原生摘要应为 {VERIFY_VEHICLES} 辆车推进 {VERIFY_TICKS} 拍，实际为 {} 辆车、{} 拍",
            digests.vehicles, digests.ticks
        ));
    }
    let seeds: Vec<_> = digests.runs.iter().map(|run| run.seed).collect();
    if seeds != VERIFY_SEEDS {
        return Err(format!(
            "原生摘要的种子应依次为 {VERIFY_SEEDS:?}，实际为 {seeds:?}"
        ));
    }
    for run in &digests.runs {
        if run.digest.len() != 64 || !run.digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("种子 {} 的原生摘要格式不符", run.seed));
        }
    }
    Ok(())
}

/// 执行一条 Cargo 构建命令，从它的消息里读出产物路径，不假设目标目录的布局。
fn cargo_artifact(command: &mut Command, target: &str, extension: &str) -> Result<PathBuf, String> {
    let messages = captured(
        command
            .args(["--locked", "-p", PACKAGE])
            .args(["--message-format", "json-render-diagnostics"]),
    )?;
    artifact_path(&messages, target, extension)
        .ok_or_else(|| format!("cargo 没有报告 `{target}` 的产物"))
}

fn artifact_path(messages: &str, target: &str, extension: &str) -> Option<PathBuf> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact" && message["target"]["name"] == target
        })
        .flat_map(|message| {
            message["filenames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|name| name.as_str().map(PathBuf::from))
                .collect::<Vec<_>>()
        })
        .find(|path| path.extension().unwrap_or_default() == OsStr::new(extension))
}

fn cargo(root: &Path) -> Command {
    let mut command = Command::new("cargo");
    command.current_dir(root);
    command
}

pub(crate) fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|error| format!("无法运行 `{program}`: {error}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("`{program}` 失败（{status}）"))
}

/// 运行命令并取回标准输出；标准错误直接显示。
pub(crate) fn captured(command: &mut Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("无法运行 `{program}`: {error}"))?;
    if !output.status.success() {
        return Err(format!("`{program}` 失败（{}）", output.status));
    }
    String::from_utf8(output.stdout)
        .map_err(|error| format!("`{program}` 的输出不是 UTF-8: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_version_requires_exactly_one_entry() {
        let one = "[[package]]\nname = \"wasm-bindgen\"\nversion = \"0.2.130\"\n";
        assert_eq!(locked_version(one, "wasm-bindgen").unwrap(), "0.2.130");
        assert!(locked_version(one, "js-sys").is_err());
        assert!(locked_version(&one.repeat(2), "wasm-bindgen").is_err());
    }

    #[test]
    fn budget_accepts_the_limit_and_rejects_one_more_byte() {
        assert!(check_budget(MAX_COMPRESSED_BYTES).is_ok());
        let error = check_budget(MAX_COMPRESSED_BYTES + 1).unwrap_err();
        assert!(error.contains("1000001"), "{error}");
    }

    #[test]
    fn native_digests_must_describe_the_agreed_load() {
        let json = |vehicles: u32, ticks: u32, seeds: &[u32], digest: &str| {
            let runs: Vec<_> = seeds
                .iter()
                .map(|seed| serde_json::json!({ "seed": seed, "digest": digest }))
                .collect();
            serde_json::json!({ "vehicles": vehicles, "ticks": ticks, "runs": runs }).to_string()
        };
        let digest = "0a".repeat(32);
        assert_eq!(
            check_native_digests(&json(100, 6_000, &[0, 1, 2, 3, 4], &digest)),
            Ok(())
        );
        for (label, wrong) in [
            ("车辆数", json(50, 6_000, &[0, 1, 2, 3, 4], &digest)),
            ("拍数", json(100, 60, &[0, 1, 2, 3, 4], &digest)),
            ("缺种子", json(100, 6_000, &[0, 1, 2, 3], &digest)),
            ("空清单", json(100, 6_000, &[], &digest)),
            ("重复", json(100, 6_000, &[0, 1, 2, 3, 3], &digest)),
            ("顺序", json(100, 6_000, &[1, 0, 2, 3, 4], &digest)),
            ("多种子", json(100, 6_000, &[0, 1, 2, 3, 4, 5], &digest)),
            ("摘要格式", json(100, 6_000, &[0, 1, 2, 3, 4], "0a")),
            ("缺字段", r#"{"runs":[]}"#.to_owned()),
            ("不是 JSON", String::new()),
        ] {
            assert!(check_native_digests(&wrong).is_err(), "{label}");
        }
    }

    #[test]
    fn artifact_is_selected_by_target_and_extension() {
        let messages = concat!(
            r#"{"reason":"compiler-artifact","target":{"name":"other"},"filenames":["a/other.wasm"]}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"name":"laneflow_web_demo"},"filenames":["a/liblaneflow_web_demo.rlib","a/laneflow_web_demo.wasm"]}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"name":"laneflow-web-demo-native"},"filenames":["a/laneflow-web-demo-native"]}"#,
            "\n",
        );
        let find = |target, extension| artifact_path(messages, target, extension);
        assert_eq!(
            find(LIBRARY, "wasm"),
            Some(PathBuf::from("a/laneflow_web_demo.wasm"))
        );
        assert_eq!(
            find(NATIVE_BINARY, ""),
            Some(PathBuf::from("a/laneflow-web-demo-native"))
        );
        assert_eq!(find(LIBRARY, "exe"), None);
    }
}
