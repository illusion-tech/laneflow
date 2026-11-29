use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PORTABLE_FIXTURE_ROOT: &str = "crates/laneflow-compiler/tests/fixtures/portable";
const WIRE_AUDIT_PATH: &str = "xtask/src/wire_audit.rs";
const RUNTIME_DIGEST_PATH: &str =
    "crates/laneflow-runtime/src/kernel/tests/performance_profile/runtime_profile_evidence.rs";
const ROAD_EDITING_PIN_NAME: &str = "ROAD_EDITING_GENERATED_RS_SHA256";
const RUNTIME_SNAPSHOT_PIN_NAME: &str = "RUNTIME_SNAPSHOT_GENERATED_RS_SHA256";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Check,
    Write,
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let mode = match args {
        [mode] if mode == "--check" => Mode::Check,
        [mode] if mode == "--write" => Mode::Write,
        _ => {
            return Err(
                "用法：cargo run --locked -p xtask -- format-derived --check|--write".to_string(),
            );
        }
    };
    let root = workspace_root()?;
    let mut failures = Vec::new();

    run_portable_checks(&root, mode, &mut failures);
    check_runtime_digests(&root, mode, &mut failures);
    check_portable_bindings(&root, mode, &mut failures);
    check_wire_pins(&root, mode, &mut failures);

    if failures.is_empty() {
        let action = match mode {
            Mode::Check => "检查",
            Mode::Write => "重新生成",
        };
        println!(
            "格式派生值{action}已完成：portable fixture、运行时摘要、bindings.txt 与 wire SHA-256 钉版一致"
        );
        Ok(())
    } else {
        let mut message = format!("格式派生值有 {} 项未通过：\n", failures.len());
        for failure in failures {
            let _ = writeln!(message, "- {failure}");
        }
        Err(message)
    }
}

fn workspace_root() -> Result<PathBuf, String> {
    let current = std::env::current_dir().map_err(|error| format!("无法解析当前目录: {error}"))?;
    for path in ["Cargo.toml", "Cargo.lock", PORTABLE_FIXTURE_ROOT] {
        if !current.join(path).exists() {
            return Err(format!("必须从 LaneFlow 仓库根目录运行；缺少 `{path}`"));
        }
    }
    Ok(current)
}

fn run_portable_checks(root: &Path, mode: Mode, failures: &mut Vec<String>) {
    let mut command = compiler_test_command(root);
    if mode == Mode::Write {
        command
            .arg("regenerate_format_derived_")
            .env("DUMP_PORTABLE", "1")
            .env("DUMP_W3_POLICY", "1");
    }
    match command.output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => failures.push(format!(
            "laneflow-compiler portable 回归失败（exit={}）：\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(error) => failures.push(format!("laneflow-compiler portable 回归无法执行: {error}")),
    }
}

fn compiler_test_command(root: &Path) -> Command {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let mut command = Command::new(cargo);
    command
        .current_dir(root)
        .args(["test", "--locked", "-p", "laneflow-compiler", "--lib"]);
    command
}

fn check_runtime_digests(root: &Path, mode: Mode, failures: &mut Vec<String>) {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(cargo)
        .current_dir(root)
        .args([
            "test",
            "--locked",
            "-p",
            "laneflow-runtime",
            "--features",
            "placement-fixtures",
            "--test",
            "runtime_profile_evidence",
            "dump_format_derived_runtime_digests_when_requested",
            "--",
            "--nocapture",
        ])
        .env("LANEFLOW_DUMP_FORMAT_DERIVED", "1")
        .output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            failures.push(format!(
                "运行时派生摘要生成失败（exit={}）：\n{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
            return;
        }
        Err(error) => {
            failures.push(format!("运行时派生摘要无法执行: {error}"));
            return;
        }
    };
    let mut digests = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(pair) = line.strip_prefix("format-derived-digest ")
            && let Some((name, digest)) = pair.split_once('=')
        {
            digests.push((name.to_owned(), digest.to_owned()));
        }
    }
    if digests.len() != 4 {
        failures.push(format!(
            "运行时派生摘要输出不完整：预期 4 项，实际 {}\n{}",
            digests.len(),
            String::from_utf8_lossy(&output.stdout).trim()
        ));
        return;
    }
    let path = root.join(RUNTIME_DIGEST_PATH);
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) => {
            failures.push(format!("无法读取 `{RUNTIME_DIGEST_PATH}`: {error}"));
            return;
        }
    };
    let mut expected = source.clone();
    for (name, digest) in digests {
        match replace_pin(&expected, &name, &digest) {
            Ok(next) => expected = next,
            Err(error) => failures.push(error),
        }
    }
    if expected == source {
        return;
    }
    if mode == Mode::Write {
        if let Err(error) = fs::write(&path, expected) {
            failures.push(format!("无法写入 `{RUNTIME_DIGEST_PATH}`: {error}"));
        }
    } else {
        failures.push(format!(
            "`{RUNTIME_DIGEST_PATH}` 的运行时状态摘要过期；请运行 format-derived --write"
        ));
    }
}

fn check_portable_bindings(root: &Path, mode: Mode, failures: &mut Vec<String>) {
    let fixture_root = root.join(PORTABLE_FIXTURE_ROOT);
    let directories = match fixture_directories(&fixture_root) {
        Ok(directories) => directories,
        Err(error) => {
            failures.push(error);
            return;
        }
    };
    for directory in directories {
        let expected = match render_bindings(&directory) {
            Ok(expected) => expected,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        let path = directory.join("bindings.txt");
        if mode == Mode::Write {
            if let Err(error) = fs::write(&path, &expected) {
                failures.push(format!("无法写入 `{}`: {error}", path.display()));
            }
        } else {
            match fs::read(&path) {
                Ok(actual) if actual == expected.as_bytes() => {}
                Ok(actual) => failures.push(format!(
                    "`{}` 过期：预期 {}，实际 {}",
                    path.display(),
                    expected.trim_end(),
                    String::from_utf8_lossy(&actual).trim_end()
                )),
                Err(error) => failures.push(format!("缺少 `{}`: {error}", path.display())),
            }
        }
    }
}

fn fixture_directories(root: &Path) -> Result<Vec<PathBuf>, String> {
    let entries =
        fs::read_dir(root).map_err(|error| format!("无法读取 `{}`: {error}", root.display()))?;
    let mut directories = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    directories.sort();
    Ok(directories)
}

fn render_bindings(directory: &Path) -> Result<String, String> {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("无法读取 `{}`: {error}", directory.display()))?;
    let mut files = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|value| value.to_str()),
                Some("lfca" | "lfsm" | "lfsd" | "hex")
            )
        })
        .collect::<Vec<_>>();
    files.sort();
    if files.is_empty() {
        return Err(format!(
            "`{}` 没有可登记的 portable fixture",
            directory.display()
        ));
    }
    let mut report = String::new();
    for path in files {
        let bytes =
            fs::read(&path).map_err(|error| format!("无法读取 `{}`: {error}", path.display()))?;
        let object = if path.extension().and_then(|value| value.to_str()) == Some("hex") {
            decode_hex(&bytes, &path)?
        } else {
            bytes
        };
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| format!("fixture 名称不是 UTF-8: {}", path.display()))?;
        writeln!(
            report,
            "{name} length={} sha256={}",
            object.len(),
            hex(Sha256::digest(&object).as_slice())
        )
        .map_err(|error| format!("无法格式化 bindings: {error}"))?;
    }
    Ok(report)
}

fn decode_hex(bytes: &[u8], path: &Path) -> Result<Vec<u8>, String> {
    let digits = bytes
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect::<Vec<_>>();
    if digits.len() % 2 != 0 {
        return Err(format!("`{}` 含奇数个 hex digit", path.display()));
    }
    let mut result = Vec::with_capacity(digits.len() / 2);
    for pair in digits.as_chunks::<2>().0 {
        let value = |byte: u8| {
            (byte as char)
                .to_digit(16)
                .ok_or_else(|| format!("`{}` 含非 hex 字符", path.display()))
        };
        result.push(((value(pair[0])? << 4) | value(pair[1])?) as u8);
    }
    Ok(result)
}

fn check_wire_pins(root: &Path, mode: Mode, failures: &mut Vec<String>) {
    let source_path = root.join(WIRE_AUDIT_PATH);
    let source = match fs::read_to_string(&source_path) {
        Ok(source) => source,
        Err(error) => {
            failures.push(format!("无法读取 `{WIRE_AUDIT_PATH}`: {error}"));
            return;
        }
    };
    let families = [
        (
            ROAD_EDITING_PIN_NAME,
            "crates/laneflow-road-editing-wire/src/generated/road-editing_generated.rs",
        ),
        (
            RUNTIME_SNAPSHOT_PIN_NAME,
            "crates/laneflow-runtime-snapshot-wire/src/generated/runtime-snapshot_generated.rs",
        ),
    ];
    let mut expected = source.clone();
    for (name, relative_path) in families {
        let bytes = match fs::read(root.join(relative_path)) {
            Ok(bytes) => bytes,
            Err(error) => {
                failures.push(format!("无法读取 `{relative_path}`: {error}"));
                continue;
            }
        };
        let canonical = match crate::schema_codegen::canonical_generated_source(&bytes) {
            Ok(canonical) => canonical,
            Err(error) => {
                failures.push(format!("`{relative_path}` 不能规范化为 LF: {error}"));
                continue;
            }
        };
        let digest = hex(Sha256::digest(&canonical).as_slice());
        expected = match replace_pin(&expected, name, &digest) {
            Ok(expected) => expected,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
    }
    if expected == source {
        return;
    }
    if mode == Mode::Write {
        if let Err(error) = fs::write(&source_path, expected) {
            failures.push(format!("无法写入 `{WIRE_AUDIT_PATH}`: {error}"));
        }
    } else {
        failures.push(format!(
            "`{WIRE_AUDIT_PATH}` 的 wire SHA-256 钉版过期；请运行 format-derived --write"
        ));
    }
}

fn replace_pin(source: &str, name: &str, digest: &str) -> Result<String, String> {
    let start = source
        .find(&format!("const {name}: &str"))
        .ok_or_else(|| format!("Rust 源码缺少字符串常量 `{name}`"))?;
    let declaration_end = start
        + source[start..]
            .find(';')
            .ok_or_else(|| format!("Rust 源码中 `{name}` 缺少声明结束符"))?;
    let value_start = start
        + source[start..]
            .find('"')
            .ok_or_else(|| format!("Rust 源码中 `{name}` 缺少值"))?;
    if value_start > declaration_end {
        return Err(format!("Rust 源码中 `{name}` 的值越过声明范围"));
    }
    let value_end = value_start
        + 1
        + source[value_start + 1..]
            .find('"')
            .ok_or_else(|| format!("Rust 源码中 `{name}` 缺少结束引号"))?;
    let mut result = source.to_owned();
    result.replace_range(value_start + 1..value_end, digest);
    Ok(result)
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{decode_hex, replace_pin};
    use std::path::Path;

    #[test]
    fn decodes_hex_with_whitespace() {
        assert_eq!(
            decode_hex(b"4c 46\n43 50", Path::new("fixture.hex")).unwrap(),
            b"LFCP"
        );
    }

    #[test]
    fn replaces_only_named_pin() {
        let source = "const FIRST: &str =\n    \"old\";\nconst SECOND: &str =\n    \"keep\";\n";
        assert_eq!(
            replace_pin(source, "FIRST", "new").unwrap(),
            "const FIRST: &str =\n    \"new\";\nconst SECOND: &str =\n    \"keep\";\n"
        );
    }
}
