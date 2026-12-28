use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

const PORTABLE_FIXTURE_ROOT: &str = "crates/laneflow-compiler/tests/fixtures/portable";
const WIRE_AUDIT_PATH: &str = "xtask/src/wire_audit.rs";
const RUNTIME_DIGEST_PATH: &str =
    "crates/laneflow-runtime/src/kernel/tests/performance_profile/runtime_profile_evidence.rs";
const ROAD_EDITING_PIN_NAME: &str = "ROAD_EDITING_GENERATED_RS_SHA256";
const RUNTIME_SNAPSHOT_PIN_NAME: &str = "RUNTIME_SNAPSHOT_GENERATED_RS_SHA256";

const GENERATOR_TESTS: [&str; 12] = [
    "dump_portable_full_spatial_when_requested",
    "policy_reference_fixture_matches_frozen_bytes",
    "policy_diff_fixed_bytes_cover_all_four_complete_member_values",
    "lfcp_v2_exact_bytes_are_deterministic",
    "dump_portable_change_set_when_requested",
    "dump_portable_migration_when_requested",
    "dump_portable_noop_when_requested",
    "dump_portable_variants_when_requested",
    "policy_source_fixture_matches_frozen_wire",
    "runtime_full_spatial_policy_fixture_is_reproducible",
    "shared_policy_fixture_closes_and_is_declaration_order_invariant",
    "world_policy_boundary_fixtures_are_reproducible",
];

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
    if mode == Mode::Write {
        write_portable_bindings(&root.join(PORTABLE_FIXTURE_ROOT), &mut failures);
    }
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
    let check_root = root.join("target/format-derived-check");
    if mode == Mode::Check {
        if let Err(error) = fs::remove_dir_all(&check_root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failures.push(format!("无法清理 `{}`: {error}", check_root.display()));
            return;
        }
        if let Err(error) = fs::create_dir_all(&check_root) {
            failures.push(format!("无法创建 `{}`: {error}", check_root.display()));
            return;
        }
    }
    let mut command = compiler_test_command(root);
    command.arg("--").args(GENERATOR_TESTS);
    command
        .env("LANEFLOW_DUMP_FORMAT_DERIVED", "1")
        .env_remove("DUMP_PORTABLE")
        .env_remove("DUMP_W3_POLICY");
    if mode == Mode::Check {
        command.env("LANEFLOW_FORMAT_DERIVED_OUTPUT_DIR", &check_root);
    } else {
        command.env_remove("LANEFLOW_FORMAT_DERIVED_OUTPUT_DIR");
    }
    match command.output() {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let missing: Vec<_> = GENERATOR_TESTS
                .iter()
                .filter(|name| {
                    !stdout.lines().any(|line| {
                        line.contains(&format!("::{name} "))
                            && line.split_whitespace().next_back() == Some("ok")
                    })
                })
                .copied()
                .collect();
            if !missing.is_empty() {
                failures.push(format!("以下登记生成器未实际执行：{}", missing.join(", ")));
            }
        }
        Ok(output) => failures.push(format!(
            "格式 fixture 生成阶段失败（exit={}）：\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(error) => failures.push(format!("格式 fixture 生成阶段无法执行: {error}")),
    }
    if mode == Mode::Check {
        write_portable_bindings(&check_root, failures);
        compare_portable_trees(root, &check_root, failures);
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
        let actual = match pin_value(&source, &name) {
            Ok(actual) => actual,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        if actual != digest && mode == Mode::Check {
            failures.push(format!(
                "`{RUNTIME_DIGEST_PATH}` 常量 `{name}` 过期：actual={actual} expected={digest}"
            ));
        }
        match replace_pin(&expected, &name, &digest) {
            Ok(next) => expected = next,
            Err(error) => failures.push(error),
        }
    }
    if expected == source {
        return;
    }
    if mode == Mode::Write
        && let Err(error) = fs::write(&path, expected)
    {
        failures.push(format!("无法写入 `{RUNTIME_DIGEST_PATH}`: {error}"));
    }
}

fn write_portable_bindings(fixture_root: &Path, failures: &mut Vec<String>) {
    let directories = match fixture_directories(fixture_root) {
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
        if let Err(error) = fs::write(&path, &expected) {
            failures.push(format!("无法写入 `{}`: {error}", path.display()));
        }
    }
}

fn compare_portable_trees(root: &Path, generated_root: &Path, failures: &mut Vec<String>) {
    let checked_root = root.join(PORTABLE_FIXTURE_ROOT);
    let generated_directories = match fixture_directories(generated_root) {
        Ok(directories) => directories,
        Err(error) => {
            failures.push(error);
            return;
        }
    };
    let checked_directories = match fixture_directories(&checked_root) {
        Ok(directories) => directories,
        Err(error) => {
            failures.push(error);
            return;
        }
    };
    let mut generated_files = Vec::new();
    for directory in generated_directories {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                failures.push(format!("无法读取 `{}`: {error}", directory.display()));
                continue;
            }
        };
        generated_files.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
    }
    let generated_files = generated_files
        .into_iter()
        .map(|path| {
            (
                path.strip_prefix(generated_root).unwrap().to_path_buf(),
                path,
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut checked_files = Vec::new();
    for directory in checked_directories {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                failures.push(format!("无法读取 `{}`: {error}", directory.display()));
                continue;
            }
        };
        checked_files.extend(
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name().and_then(|name| name.to_str()) == Some("bindings.txt")
                        || matches!(
                            path.extension().and_then(|value| value.to_str()),
                            Some("lfca" | "lfsm" | "lfsd" | "lfps" | "hex")
                        )
                }),
        );
    }
    let checked_files = checked_files
        .into_iter()
        .map(|path| {
            (
                path.strip_prefix(&checked_root).unwrap().to_path_buf(),
                path,
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    for (relative, generated) in &generated_files {
        match checked_files.get(relative) {
            Some(checked) => match (
                read_portable_object(checked),
                read_portable_object(generated),
            ) {
                (Ok(actual), Ok(expected)) if actual == expected => {}
                (Ok(actual), Ok(expected)) => failures.push(format!(
                    "`{}` 过期：actual={} expected={}",
                    checked.display(),
                    portable_summary(&actual),
                    portable_summary(&expected)
                )),
                (Err(error), _) => {
                    failures.push(format!("无法读取 `{}`: {error}", checked.display()))
                }
                (_, Err(error)) => {
                    failures.push(format!("无法读取 `{}`: {error}", generated.display()))
                }
            },
            None => failures.push(format!(
                "生成项 `{}` 在检入 fixture 中缺失",
                relative.display()
            )),
        }
    }
    for (relative, checked) in checked_files {
        if !generated_files.contains_key(&relative) {
            failures.push(format!("登记项 `{}` 未由任何生成器产生", checked.display()));
        }
    }
}

fn portable_summary(bytes: &[u8]) -> String {
    format!(
        "length={} sha256={}",
        bytes.len(),
        hex(Sha256::digest(bytes).as_slice())
    )
}

fn read_portable_object(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    if path.extension().and_then(|value| value.to_str()) == Some("hex") {
        decode_hex(&bytes, path)
    } else {
        Ok(bytes)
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
                Some("lfca" | "lfsm" | "lfsd" | "lfps" | "hex")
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
        let actual = match pin_value(&source, name) {
            Ok(actual) => actual,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        if actual != digest && mode == Mode::Check {
            failures.push(format!(
                "`{WIRE_AUDIT_PATH}` 常量 `{name}` 过期：actual={actual} expected={digest}"
            ));
        }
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
    if mode == Mode::Write
        && let Err(error) = fs::write(&source_path, expected)
    {
        failures.push(format!("无法写入 `{WIRE_AUDIT_PATH}`: {error}"));
    }
}

fn pin_value<'a>(source: &'a str, name: &str) -> Result<&'a str, String> {
    let range = pin_value_range(source, name)?;
    Ok(&source[range])
}

fn replace_pin(source: &str, name: &str, digest: &str) -> Result<String, String> {
    let range = pin_value_range(source, name)?;
    let mut result = source.to_owned();
    result.replace_range(range, digest);
    Ok(result)
}

fn pin_value_range(source: &str, name: &str) -> Result<Range<usize>, String> {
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
    Ok(value_start + 1..value_end)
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
    use super::{decode_hex, read_portable_object, replace_pin};
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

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

    #[test]
    fn hex_object_reads_semantic_bytes() {
        let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "laneflow-format-derived-{sequence}-{}.hex",
            std::process::id()
        ));
        fs::write(&path, b"4c46\n4350").unwrap();
        assert_eq!(read_portable_object(&path).unwrap(), b"LFCP");
        fs::remove_file(path).unwrap();
    }
}
