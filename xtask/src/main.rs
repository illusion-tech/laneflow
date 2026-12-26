mod ci_plan;
mod codeql_receipt;
mod commit_checks;
mod diagnostics;
mod digest_probe;
mod doc_checks;
mod format_derived;
mod fuzz_lockfile;
mod github_api;
mod markdown_fence;
mod markdown_tables;
mod measurement;
mod runtime_architecture;
mod schema_codegen;
mod site;
mod text_width;
mod toolchain_pinning;
mod vehicle_pack;
mod web_demo;
mod wire_audit;

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run(env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let command = args.first().map(String::as_str);
    // 命令不再用 `+<版本>` 选工具链，改由 rustup 按 rust-toolchain.toml 选用；这里在
    // 每个命令启动前核对实际 rustc。钉版检查命令自己报告环境偏离，不被抢先拦下；网站的发布
    // 记录在没有检出仓库的 job 中读写，不使用工具链。
    if let Some(command) = command
        && command != "check-toolchain-pinning"
        && command != "release-site"
    {
        toolchain_pinning::require_active_toolchain(&toolchain_pinning::workspace_root()?)?;
    }
    match command {
        Some("ci-plan") => ci_plan::run(&args[1..]),
        Some("codeql-receipt") => codeql_receipt::run(&args[1..]),
        Some("run-workspace-tests") => ci_plan::run_workspace_tests(&args[1..]),
        Some("audit-workspace-test-reuse") => ci_plan::workspace_test_reuse::run(&args[1..]),
        Some("prejudge-workspace-test-reuse") => {
            ci_plan::workspace_test_prejudge::run(&args[1..])
        }
        Some("check-commit-messages") => commit_checks::check_commit_messages(args.get(1).map(String::as_str)),
        Some("check-commit-message-file") => {
            let path = args.get(1).ok_or(
                "缺少 commit message 文件路径，例如: cargo run --locked -p xtask -- check-commit-message-file .git/COMMIT_EDITMSG",
            )?;
            commit_checks::check_commit_message_file(path)
        }
        Some("check-docs") => doc_checks::run(&args[1..]),
        Some("check-toolchain-pinning") => toolchain_pinning::run(),
        Some("check-fuzz-lockfile") => fuzz_lockfile::run(),
        Some("generate-doc-indexes") => doc_checks::catalog::generate(&args[1..]),
        Some("generate-glossary") => doc_checks::terminology::generate(&args[1..]),
        Some("export-docs") => doc_checks::catalog::export(&args[1..]),
        Some("format-derived") => format_derived::run(&args[1..]),
        Some("format-md-tables") => markdown_tables::run(&args[1..]),
        Some("check-road-editing-codegen") => schema_codegen::run(&schema_codegen::ROAD_EDITING, &args[1..]),
        Some("check-runtime-snapshot-codegen") => {
            schema_codegen::run(&schema_codegen::RUNTIME_SNAPSHOT, &args[1..])
        }
        Some("check-wire-audit") => wire_audit::run(),
        Some("check-runtime-architecture") => runtime_architecture::run(),
        Some("build-measurement") => measurement::build_measurement(&args[1..]),
        Some("check-binary-paths") => measurement::check_binary_paths(&args[1..]),
        Some("classify-digest-probe") => digest_probe::run(&args[1..]),
        Some("build-web-demo") => web_demo::build(&args[1..]),
        Some("check-web-demo") => web_demo::check(&args[1..]),
        Some("pack-vehicles") => vehicle_pack::run(&args[1..]),
        Some("check-site") => site::check(&args[1..]),
        Some("release-site") => site::release(&args[1..]),
        Some(command) => Err(format!("未知 xtask 命令: {command}")),
        None => Err(
            "缺少 xtask 命令。可用命令: ci-plan, codeql-receipt, run-workspace-tests, audit-workspace-test-reuse, prejudge-workspace-test-reuse, check-commit-messages, check-commit-message-file, check-docs, check-toolchain-pinning, check-fuzz-lockfile, generate-doc-indexes, generate-glossary, export-docs, format-derived, format-md-tables, check-road-editing-codegen, check-runtime-snapshot-codegen, check-wire-audit, check-runtime-architecture, build-measurement, check-binary-paths, classify-digest-probe, build-web-demo, check-web-demo, pack-vehicles, check-site, release-site"
                .to_string(),
        ),
    }
}
