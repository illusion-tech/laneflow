use std::process::Command;

use super::body::BODY_MAX_CHARS;
use super::git::{commit_range_from_event, merge_group_event_payload, push_event_payload};
use super::title::{DEPENDABOT_AUTHOR_EMAIL, DEPENDABOT_AUTHOR_NAME, valid_conventional_title};
use super::*;
use crate::text_width::display_width;

/// 测试用入口：按合同校验整条提交信息，一条诊断一行（不含原文与标记，便于断言）。
fn validate_message(commit_hash: &str, message: &str) -> Vec<String> {
    let title = message.lines().next().unwrap_or_default();
    let short_hash = commit_hash.chars().take(12).collect::<String>();
    validate_message_diagnostics(message, false)
        .into_iter()
        .map(|diagnostic| match diagnostic.line() {
            Some(line) => format!("{short_hash} {title}: 第 {line} 行: {}", diagnostic.message),
            None => format!("{short_hash} {title}: {}", diagnostic.message),
        })
        .collect()
}

const VALID_MESSAGE: &str = "\
docs(governance): 对齐提交规范

Refs: #23
";

const LEGACY_G3_MESSAGE: &str = "\
docs(governance): 对齐提交规范

Gate: G3 Candidate
Slice: governance
Impact: core-api=none; data-format=none; adapter-api=none
Scope: 以 Conventional Commits 标题格式重写提交规范
Validation: cargo test --workspace --locked
Docs: updated

Refs: #23
";

const BREAKING_MESSAGE: &str = "\
feat(runtime)!: 调整 tick API

tick 间隔改由调用方显式传入，避免默认值掩盖宿主帧率。

BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。

Refs: #12
";

#[test]
fn accepts_conventional_title_and_refs_footer() {
    assert!(validate_message("0123456789abcdef", VALID_MESSAGE).is_empty());
}

#[test]
fn rejects_issue_reference_in_title() {
    let message = "\
docs(runtime): #1272 停止目标速度归约第一批

Refs: #1272
";

    let errors = validate_message("0123456789abcdef", message);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("标题不得出现"));
}

#[test]
fn rejects_parenthesized_issue_reference_in_title() {
    let message = "\
docs(synth): F2/F3/F4 评审修复（#1233）

Refs: #1233
";

    let errors = validate_message("0123456789abcdef", message);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("标题不得出现"));
}

#[test]
fn rejects_title_description_over_forty_chars() {
    let message = format!("docs(runtime): {}\n\nRefs: #23\n", "一".repeat(41));

    let errors = validate_message("0123456789abcdef", &message);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("超过 40 个字符"), "{errors:?}");
}

#[test]
fn accepts_title_description_at_forty_chars() {
    let message = format!("docs(runtime): {}\n\nRefs: #23\n", "一".repeat(40));

    assert!(validate_message("0123456789abcdef", &message).is_empty());
}

#[test]
fn rejects_title_dash_segmentation() {
    let message = "\
ci: 影子批次接线——计划器在真实 CI 运行并输出对照计划

Refs: #23
";

    let errors = validate_message("0123456789abcdef", message);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("破折号"), "{errors:?}");
}

#[test]
fn accepts_long_dependabot_title_under_length_exemption() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump github/codeql-action/analyze from 4.37.8 to 4.37.9\n",
    );

    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn rejects_dependabot_style_dash_title() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde——从 1.0 到 2.0\n",
    );

    assert!(
        errors.iter().any(|error| error.contains("破折号")),
        "{errors:?}"
    );
}

#[test]
fn accepts_title_hash_without_digits() {
    let message = "\
docs(governance): 井号 # 后无数字的标题不受影响

Refs: #23
";

    assert!(validate_message("0123456789abcdef", message).is_empty());
}

#[test]
fn ignores_legacy_g3_body_fields() {
    assert!(validate_message("0123456789abcdef", LEGACY_G3_MESSAGE).is_empty());
}

#[test]
fn accepts_commit_message_with_crlf_line_endings() {
    let message = VALID_MESSAGE.replace('\n', "\r\n");

    assert!(validate_message("0123456789abcdef", &message).is_empty());
}

#[test]
fn accepts_commit_message_with_lone_cr_line_endings() {
    let message = VALID_MESSAGE.replace('\n', "\r");

    assert!(validate_message("0123456789abcdef", &message).is_empty());
}

#[test]
fn accepts_breaking_change_with_bang_and_footer() {
    assert!(validate_message("0123456789abcdef", BREAKING_MESSAGE).is_empty());
}

#[test]
fn rejects_breaking_bang_without_breaking_change_footer() {
    let message = BREAKING_MESSAGE.replace(
        "\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
        "",
    );

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("必须提供")));
}

#[test]
fn rejects_breaking_change_footer_without_bang() {
    let message = BREAKING_MESSAGE.replace("feat(runtime)!:", "feat(runtime):");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(
        errors
            .iter()
            .any(|error| error.contains("必须与标题 `!` 同时使用"))
    );
}

#[test]
fn rejects_empty_breaking_change_footer() {
    let message = BREAKING_MESSAGE.replace(
        "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
        "BREAKING CHANGE: ",
    );

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("格式不正确")));
}

#[test]
fn rejects_breaking_change_after_issue_footer() {
    let message = BREAKING_MESSAGE.replace(
        "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\n\nRefs: #12",
        "Refs: #12\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
    );

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("最后一个非空行")));
}

#[test]
fn rejects_multiple_breaking_change_footers() {
    let message = BREAKING_MESSAGE.replace(
        "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。",
        "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\nBREAKING CHANGE: 第二条破坏性说明",
    );

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("格式不正确")));
}

#[test]
fn accepts_valid_commit_message_file() {
    let path = temp_message_path("valid");
    std::fs::write(&path, VALID_MESSAGE).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

    std::fs::remove_file(&path).expect("test commit message should be removed");
    assert!(result.is_ok());
}

#[test]
fn accepts_valid_commit_message_file_with_git_comments() {
    let path = temp_message_path("valid-with-comments");
    let message = format!(
        "{VALID_MESSAGE}\n# Please enter the commit message for your changes.\n  # On branch docs/23-conventional-commits\n# Changes to be committed:\n"
    );
    std::fs::write(&path, message).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

    std::fs::remove_file(&path).expect("test commit message should be removed");
    assert!(result.is_ok());
}

#[test]
fn rejects_non_comment_line_after_issue_footer_in_commit_message_file() {
    let path = temp_message_path("invalid-after-footer");
    let message = VALID_MESSAGE.replace(
        "Refs: #23\n",
        "Refs: #23\nnot a Git comment\n# This comment should be ignored\n",
    );
    std::fs::write(&path, message).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

    std::fs::remove_file(&path).expect("test commit message should be removed");
    let error = result.expect_err("non-comment content after issue footer should fail");
    assert!(error.contains("最后一个非空行"));
}

#[test]
fn rejects_invalid_commit_message_file() {
    let path = temp_message_path("invalid");
    std::fs::write(&path, "update files\n").expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

    std::fs::remove_file(&path).expect("test commit message should be removed");
    let error = result.expect_err("invalid commit message should fail");
    assert!(error.contains("标题不符合 Conventional Commits"));
}

#[test]
fn rejects_legacy_title() {
    let message = VALID_MESSAGE.replace("docs(governance): 对齐提交规范", "LF-23: 对齐提交规范");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("标题不符合")));
}

#[test]
fn accepts_current_component_scopes_and_omitted_scope() {
    for title in [
        "feat(runtime): 实现 fixed-step tick",
        "refactor(static-network): 统一共享路网索引",
        "feat(compiler): 接入新的编译遍",
        "docs(design): 冻结运行时契约",
        "docs(governance): 对齐提交规范",
        "chore: 清理维护脚本",
    ] {
        assert!(valid_conventional_title(title), "should accept `{title}`");
    }
}

#[test]
fn rejects_invalid_scope_syntax() {
    for title in [
        "feat(): scope 不能为空",
        "feat(Runtime): scope 不能包含大写字母",
        "feat(_runtime): scope 不能以下划线开头",
        "feat(runtime/ui): scope 不能包含斜杠",
    ] {
        assert!(!valid_conventional_title(title), "should reject `{title}`");
    }
}

#[test]
fn rejects_non_numeric_issue_reference() {
    let message = VALID_MESSAGE.replace("Refs: #23", "Refs: #abc");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("格式不正确")));
}

#[test]
fn accepts_pending_issue_reason() {
    let message = VALID_MESSAGE.replace(
        "Refs: #23",
        "Refs: pending, initial repository governance bootstrap",
    );

    assert!(validate_message("0123456789abcdef", &message).is_empty());
}

#[test]
fn rejects_pending_without_reason() {
    let message = VALID_MESSAGE.replace("Refs: #23", "Refs: pending");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("格式不正确")));
}

#[test]
fn rejects_pending_without_space_after_comma() {
    let message = VALID_MESSAGE.replace("Refs: #23", "Refs: pending,missing space");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("格式不正确")));
}

#[test]
fn accepts_closes_issue_reference() {
    let message = VALID_MESSAGE.replace("Refs: #23", "Closes: #23");

    assert!(validate_message("0123456789abcdef", &message).is_empty());
}

#[test]
fn rejects_closes_pending_reason() {
    let message = VALID_MESSAGE.replace(
        "Refs: #23",
        "Closes: pending, initial repository governance bootstrap",
    );

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("格式不正确")));
}

#[test]
fn rejects_missing_issue_footer() {
    let message = VALID_MESSAGE.replace("\nRefs: #23\n", "\n");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("缺少 `Refs:`")));
}

#[test]
fn rejects_issue_reference_outside_footer_block() {
    let message =
        VALID_MESSAGE.replace("Refs: #23\n", "Refs: #23\n\nNote: footer must stay last\n");

    let errors = validate_message("0123456789abcdef", &message);

    assert!(errors.iter().any(|error| error.contains("最后一个非空行")));
}

#[test]
fn accepts_breaking_change_bang() {
    assert!(valid_conventional_title("feat(runtime)!: 调整 tick API"));
}

#[test]
fn accepts_dependabot_dependency_commit_without_refs_footer() {
    assert!(is_allowed_dependabot_commit(
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde from 1.0.227 to 1.0.228\n"
    ));
}

#[test]
fn rejects_human_commit_that_mimics_dependabot_title() {
    assert!(!is_allowed_dependabot_commit(
        "LaneFlow Maintainer",
        "maintainer@example.com",
        "build(deps): bump serde from 1.0.227 to 1.0.228\n"
    ));
}

#[test]
fn rejects_dependabot_commit_outside_dependency_scope() {
    assert!(!is_allowed_dependabot_commit(
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "fix(runtime): change runtime behavior\n"
    ));
}

#[test]
fn extracts_top_level_push_event_payload_fields() {
    let payload = r#"{
        "head_commit": {
            "message": "commit message mentions \"before\" and \"after\""
        },
        "commits": [
            {
                "before": "nested-before",
                "after": "nested-after"
            }
        ],
        "before": "abc",
        "after": "def"
    }"#;
    let event = push_event_payload(payload).expect("payload should parse");

    assert_eq!(event.before.as_deref(), Some("abc"));
    assert_eq!(event.after.as_deref(), Some("def"));
}

#[test]
fn extracts_nested_merge_group_payload_fields() {
    let payload = r#"{
        "base_sha": "outer-base",
        "head_sha": "outer-head",
        "merge_group": {
            "base_sha": "abc",
            "head_sha": "def"
        }
    }"#;
    let event = merge_group_event_payload(payload).expect("payload should parse");

    assert_eq!(event.merge_group.base_sha.as_deref(), Some("abc"));
    assert_eq!(event.merge_group.head_sha.as_deref(), Some("def"));
}

#[test]
fn local_run_requires_explicit_commit_range() {
    let error = commit_range_from_event(None, None, None, None).unwrap_err();

    assert!(error.contains("显式传入 commit rev-range"));
}

#[test]
fn unsupported_event_requires_explicit_commit_range() {
    let error =
        commit_range_from_event(Some("workflow_dispatch"), None, Some("def"), None).unwrap_err();

    assert!(error.contains("显式传入 rev-range"));
}

#[test]
fn pull_request_event_uses_base_branch_range() {
    let range =
        commit_range_from_event(Some("pull_request"), Some("main"), Some("def"), None).unwrap();

    assert_eq!(range, "origin/main..HEAD");
}

#[test]
fn merge_group_event_uses_payload_range() {
    let payload = r#"{
        "merge_group": {
            "base_sha": "abc",
            "head_sha": "def"
        }
    }"#;

    let range =
        commit_range_from_event(Some("merge_group"), None, Some("def"), Some(payload)).unwrap();

    assert_eq!(range, "abc..def");
}

#[test]
fn merge_group_event_requires_payload() {
    let error = commit_range_from_event(Some("merge_group"), None, Some("def"), None).unwrap_err();

    assert!(error.contains("GITHUB_EVENT_PATH payload"));
}

#[test]
fn merge_group_event_rejects_zero_base_sha() {
    let payload = r#"{
        "merge_group": {
            "base_sha": "0000000000000000000000000000000000000000",
            "head_sha": "def"
        }
    }"#;

    let error =
        commit_range_from_event(Some("merge_group"), None, Some("def"), Some(payload)).unwrap_err();

    assert!(error.contains("merge_group.base_sha"));
}

#[test]
fn merge_group_event_rejects_github_sha_mismatch() {
    let payload = r#"{
        "merge_group": {
            "base_sha": "abc",
            "head_sha": "def"
        }
    }"#;

    let error = commit_range_from_event(Some("merge_group"), None, Some("other"), Some(payload))
        .unwrap_err();

    assert!(error.contains("与 GITHUB_SHA `other` 不一致"));
}

#[test]
fn push_event_uses_before_after_range() {
    let payload = r#"{
        "head_commit": {
            "message": "commit message mentions \"before\" and \"after\""
        },
        "nested": {
            "before": "nested-before",
            "after": "nested-after"
        },
        "before": "abc",
        "after": "def"
    }"#;

    let range = commit_range_from_event(Some("push"), None, None, Some(payload)).unwrap();

    assert_eq!(range, "abc..def");
}

#[test]
fn push_event_with_zero_before_checks_tip_commit_only() {
    let payload = r#"{"before":"0000000000000000000000000000000000000000","after":"def"}"#;

    let range = commit_range_from_event(Some("push"), None, None, Some(payload)).unwrap();

    assert_eq!(range, "def^!");
}

#[test]
fn push_event_without_payload_checks_github_sha_only() {
    let range = commit_range_from_event(Some("push"), None, Some("def"), None).unwrap();

    assert_eq!(range, "def^!");
}

fn message_with_body(body: &str) -> String {
    format!("docs(governance): 对齐提交规范\n\n{body}\nRefs: #23\n")
}

fn assert_accepted(message: &str) {
    let errors = validate_message("0123456789abcdef", message);
    assert!(errors.is_empty(), "{message:?} => {errors:?}");
}

fn assert_rejected(message: &str, needle: &str) {
    let errors = validate_message("0123456789abcdef", message);
    assert!(
        errors.iter().any(|error| error.contains(needle)),
        "{message:?} => {errors:?}, missing {needle:?}"
    );
}

#[test]
fn accepts_human_coauthors_and_paired_ai_trailers() {
    for message in [
        message_with_body("Co-authored-by: Ada Lovelace <ada@example.com>"),
        message_with_body("Co-Authored-By: Ada Lovelace <ada@example.com>"),
        message_with_body("Co-authored-by: Claudette Morel <claudette@example.com>"),
        message_with_body("Co-authored-by: Researcher <researcher@openai.com>"),
        message_with_body("Co-authored-by: Ada Lovelace <ada@cursor.com>"),
        message_with_body("Harness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol"),
        message_with_body(
            "Co-authored-by: Ada Lovelace <ada@example.com>\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5",
        ),
        "feat(runtime)!: 调整 tick API\n\ntick 间隔改由调用方显式传入。\n\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nRefs: #12\n".to_string(),
        VALID_MESSAGE.to_string(),
    ] {
        assert_accepted(&message);
    }
}

#[test]
fn t3_commits_identify_the_desktop_entry_point() {
    assert_accepted(&message_with_body(
        "Harness: t3tools/t3code/desktop\nModel: openai/gpt-6.3-astra",
    ));
    for harness in ["T3 Code", "t3tools/t3code", "T3TOOLS/T3CODE/DESKTOP"] {
        assert_rejected(
            &message_with_body(&format!("Harness: {harness}\nModel: openai/gpt-6.3-astra")),
            "未登记为规范 ID",
        );
    }
}

#[test]
fn rejects_noncanonical_harness_ids_in_commit_messages() {
    for value in [
        "Codex",
        "Codex Desktop",
        "OPENAI/CODEX/DESKTOP",
        "openai/codex",
        "openai/codex/ide",
        "new/agent/cli",
        "unknown",
        "other",
    ] {
        assert_rejected(
            &message_with_body(&format!("Harness: {value}\nModel: openai/gpt-6.1-sol")),
            "未登记为规范 ID",
        );
    }
}

#[test]
fn dependabot_exception_does_not_exempt_harness_registration() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump dependency\n\nHarness: Codex\nModel: openai/gpt-6.1-sol\n",
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("`Harness: Codex` 未登记")),
        "{errors:?}"
    );
    assert!(
        errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
        "{errors:?}"
    );
}

#[test]
fn rejects_noncanonical_model_ids_in_commit_messages() {
    for (value, hint) in [
        ("claude-opus-5.5", "anthropic/claude-opus-5-5"),
        ("OPENAI/GPT-6.1-SOL", "openai/gpt-6.1-sol"),
        ("kimi-code/k3", "moonshotai/kimi-k3"),
        ("GPT-6", "未登记为规范 ID"),
        ("lab/unregistered-model", "未登记为规范 ID"),
    ] {
        assert_rejected(
            &message_with_body(&format!("Harness: openai/codex/desktop\nModel: {value}")),
            hint,
        );
    }
}

#[test]
fn model_registration_applies_to_file_and_range_validation() {
    let path = temp_message_path("registered-model");
    for (value, accepted) in [
        ("openai/gpt-6.1-sol", true),
        ("aleph-alpha/bienenelfe-1", true),
        ("bienenelfe-1", false),
        ("ALEPH-ALPHA/BIENENELFE-1", false),
        ("gpt-6.1-sol", false),
        ("openai/unregistered-model", false),
    ] {
        let message = message_with_body(&format!("Harness: openai/codex/desktop\nModel: {value}"));
        std::fs::write(&path, &message).expect("write test message");
        let file_result = check_commit_message_file(path.to_str().unwrap());
        let range_errors =
            commit_message_errors("0123456789abcdef", "Human", "human@example.com", &message);
        assert_eq!(file_result.is_ok(), accepted, "{value}: {file_result:?}");
        assert_eq!(
            range_errors.is_empty(),
            accepted,
            "{value}: {range_errors:?}"
        );
    }
    std::fs::remove_file(path).expect("remove test message");
}

#[test]
fn dependabot_exception_does_not_exempt_model_registration() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump dependency\n\nHarness: openai/codex/desktop\nModel: unknown-model\n",
    );
    assert!(
        errors.iter().any(|error| error.contains("未登记为规范 ID")),
        "{errors:?}"
    );
    assert!(
        errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
        "{errors:?}"
    );
}

#[test]
fn rejects_lowercase_harness_and_model_keys() {
    assert_rejected(
        &message_with_body("harness: Cursor\nmodel: openai/gpt-6.1-sol"),
        "键名大小写必须精确",
    );
}

#[test]
fn rejects_space_before_attribution_colon() {
    assert_rejected(
        &message_with_body("Harness : Codex CLI\nModel : GPT-5.6"),
        "冒号必须紧跟键名",
    );
}

#[test]
fn accepts_trailers_after_markdown_divider() {
    assert_accepted("docs(governance): 对齐提交规范\n\n正文\n\n---\n\nRefs: #23\n");
}

#[test]
fn parses_trailers_when_host_git_config_changes_separators() {
    if std::env::var_os("LANEFLOW_TRAILER_ISOLATION_CHILD").is_some() {
        assert_accepted(VALID_MESSAGE);
        return;
    }

    let output = Command::new(std::env::current_exe().expect("test binary path"))
        .args([
            "--exact",
            "parses_trailers_when_host_git_config_changes_separators",
            "--test-threads=1",
        ])
        .env("LANEFLOW_TRAILER_ISOLATION_CHILD", "1")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "trailer.separators")
        .env("GIT_CONFIG_VALUE_0", "=")
        .env("GIT_CONFIG_KEY_1", "trailer.refs.key")
        .env("GIT_CONFIG_VALUE_1", "Ticket")
        .output()
        .expect("isolation child should spawn");

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn rejects_ai_coauthor_hidden_before_human_trailer_block() {
    assert_rejected(
        "docs(governance): 对齐提交规范\n\nCo-authored-by: Codex <noreply@openai.com>\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nRefs: #23\n",
        "不得标注 AI 工具",
    );
}

#[test]
fn accepts_human_coauthor_after_breaking_change_without_ai_attribution() {
    assert_accepted(
        "feat(runtime)!: 调整 tick API\n\ntick 间隔改由调用方显式传入。\n\nBREAKING CHANGE: 调用方必须显式传入 tick 间隔。\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nRefs: #12\n",
    );
}

#[test]
fn rejects_unclosed_ai_coauthor_address() {
    assert_rejected(
        &message_with_body("Co-authored-by: <noreply@openai.com"),
        "不得标注 AI 工具",
    );
}

#[test]
fn does_not_treat_unclosed_human_address_as_ai_tool() {
    let errors = validate_message(
        "0123456789abcdef",
        &message_with_body("Co-authored-by: <ada@example.com"),
    );

    assert!(
        errors
            .iter()
            .all(|error| !error.contains("不得标注 AI 工具")),
        "{errors:?}"
    );
}

#[test]
fn rejects_folded_ai_coauthor() {
    assert_rejected(
        "docs(governance): 对齐提交规范\n\nCo-authored-by:\n Codex <noreply@openai.com>\nRefs: #23\n",
        "不得标注 AI 工具",
    );
}

#[test]
fn rejects_indented_trailer_block() {
    assert_rejected(
        "docs(governance): 对齐提交规范\n\n Co-authored-by: Ada <ada@example.com>\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nRefs: #23\n",
        "没有把提交末尾认成 trailer",
    );
}

#[test]
fn rejects_ai_tool_coauthors_with_rewrite_hint() {
    for trailer in [
        "Co-Authored-By: Claude Opus 4.7 (1M context) <noreply@anthropic.com>",
        "Co-authored-by: Codex <noreply@openai.com>",
        "Co-authored-by: Cursor <cursoragent@cursor.com>",
        "Co-authored-by: Copilot <175728472+Copilot@users.noreply.github.com>",
        "co-authored-by: Assistant <noreply@openai.com>",
        "Co-authored-by: cursoragent@cursor.com",
    ] {
        assert_rejected(&message_with_body(trailer), "不得标注 AI 工具");
    }
}

#[test]
fn rejects_ai_tool_coauthor_even_with_harness_model_pair() {
    assert_rejected(
        &message_with_body(
            "Co-authored-by: Codex <noreply@openai.com>\nHarness: openai/codex/cli\nModel: openai/gpt-6.1-sol",
        ),
        "不得标注 AI 工具",
    );
}

#[test]
fn rejects_unpaired_harness_or_model() {
    assert_rejected(
        &message_with_body("Harness: anysphere/cursor/ide"),
        "必须成对出现",
    );
    assert_rejected(
        &message_with_body("Model: openai/gpt-6.1-sol"),
        "必须成对出现",
    );
}

#[test]
fn rejects_empty_harness_or_model_value() {
    assert_rejected(
        &message_with_body("Harness:\nModel: openai/gpt-6.1-sol"),
        "`Harness:` 必须写成",
    );
    assert_rejected(
        &message_with_body("Harness:   \nModel: openai/gpt-6.1-sol"),
        "`Harness:` 必须写成",
    );
    assert_rejected(
        &message_with_body("Harness: anysphere/cursor/ide\nModel:"),
        "`Model:` 必须写成",
    );
    assert_rejected(
        &message_with_body("Harness: anysphere/cursor/ide\nModel:   "),
        "`Model:` 必须写成",
    );
}

#[test]
fn rejects_harness_model_that_are_not_adjacent() {
    assert_rejected(
        &message_with_body("Harness: anysphere/cursor/ide\n\nModel: openai/gpt-6.1-sol"),
        "必须成对出现",
    );
    assert_rejected(
        &message_with_body("Model: openai/gpt-6.1-sol\nHarness: anysphere/cursor/ide"),
        "必须紧邻",
    );
}

#[test]
fn rejects_repeated_harness_or_model() {
    assert_rejected(
        &message_with_body(
            "Harness: anysphere/cursor/ide\nHarness: anthropic/claude-code/cli\nModel: openai/gpt-6.1-sol",
        ),
        "`Harness:` 只能出现一次",
    );
    assert_rejected(
        &message_with_body(
            "Harness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nModel: other-model",
        ),
        "`Model:` 只能出现一次",
    );
}

#[test]
fn rejects_harness_model_after_issue_footer() {
    assert_rejected(
        &format!("{VALID_MESSAGE}Harness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\n"),
        "必须位于 `Refs:` / `Closes:` 之前",
    );
}

#[test]
fn rejects_breaking_change_inside_attribution_trailer_block() {
    let message = BREAKING_MESSAGE.replace(
        "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\n\nRefs: #12",
        "BREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填，调用方必须显式传入 tick 间隔。\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nRefs: #12",
    );

    assert_rejected(&message, "trailer 段之前必须有空行");
}

#[test]
fn rejects_attribution_trailer_without_leading_blank_line() {
    assert_rejected(
        "docs(governance): 对齐提交规范\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\nRefs: #23\n",
        "trailer 段之前必须有空行",
    );
}

#[test]
fn rejects_coauthored_by_with_space_before_colon() {
    assert_rejected(
        &message_with_body("Co-authored-by : Codex <noreply@openai.com>"),
        "不得标注 AI 工具",
    );
}

#[test]
fn rejects_made_with_cursor_trailer() {
    assert_rejected(&message_with_body("Made-with: Cursor"), "`Made-with:`");
    assert_rejected(&message_with_body("Made-with : Cursor"), "`Made-with:`");
}

#[test]
fn rejects_unparsed_malformed_dependabot_footer_followed_by_junk() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs: malformed\njunk\n",
    );

    assert!(
        errors.iter().any(|error| error.contains("格式不正确")),
        "{errors:?}"
    );
    assert!(
        errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
        "{errors:?}"
    );
}

#[test]
fn rejects_spaced_malformed_dependabot_issue_footer() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs : malformed\n",
    );

    assert!(
        errors.iter().any(|error| error.contains("格式不正确")),
        "{errors:?}"
    );
    assert!(
        errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
        "{errors:?}"
    );
}

#[test]
fn rejects_malformed_dependabot_issue_footer() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs: malformed\n",
    );

    assert!(
        errors.iter().any(|error| error.contains("格式不正确")),
        "{errors:?}"
    );
}

#[test]
fn rejects_dependabot_issue_footer_that_is_not_last() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde from 1.0.227 to 1.0.228\n\nRefs: #12\njunk\n",
    );

    assert!(
        errors.iter().any(|error| error.contains("最后一个非空行")),
        "{errors:?}"
    );
}

#[test]
fn accepts_dependabot_message_without_issue_footer() {
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        "build(deps): bump serde from 1.0.227 to 1.0.228\n",
    );

    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn rejects_ai_tool_coauthor_on_dependabot_commit() {
    let message = "build(deps): bump serde from 1.0.227 to 1.0.228\n\nCo-authored-by: Codex <noreply@openai.com>\n";
    let errors = commit_message_errors(
        "0123456789abcdef",
        DEPENDABOT_AUTHOR_NAME,
        DEPENDABOT_AUTHOR_EMAIL,
        message,
    );

    assert!(
        errors
            .iter()
            .any(|error| error.contains("不得标注 AI 工具")),
        "{errors:?}"
    );
    assert!(
        errors.iter().all(|error| !error.contains("缺少 `Refs:`")),
        "{errors:?}"
    );
}

#[test]
fn rejects_blank_line_inside_attribution_trailer_block() {
    assert_rejected(
        "docs(governance): 对齐提交规范\n\nHarness: anysphere/cursor/ide\nModel: openai/gpt-6.1-sol\n\nRefs: #23\n",
        "中间不能空行",
    );
}

/// hook 不再改写文件：超宽正文行提交时非零退出，且文件内容与提交前逐字节一致。
#[test]
fn hook_does_not_rewrite_the_message_file() {
    let path = temp_message_path("no-rewrite");
    let message = format!(
        "fix(governance): 保留正文原样\n\n{}\n\nRefs: #1536\n",
        "字".repeat(60)
    );
    std::fs::write(&path, &message).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
    let after = std::fs::read_to_string(&path).expect("message should be read back");
    std::fs::remove_file(&path).expect("test commit message should be removed");

    assert!(result.is_err(), "超宽行应被拒绝");
    assert_eq!(after, message, "hook 不得改写提交信息");
}

/// 空文件、纯注释、单换行、剪刀线开头都不得 panic，应正常给出诊断。
#[test]
fn empty_and_comment_only_messages_do_not_panic() {
    for content in [
        String::new(),
        "\n".to_string(),
        "# 只有注释\n".to_string(),
        "# ------------------------ >8 ------------------------\ndiff\n".to_string(),
    ] {
        let path = temp_message_path("empty-message");
        std::fs::write(&path, &content).expect("test commit message should be written");
        let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
        std::fs::remove_file(&path).expect("test commit message should be removed");
        assert!(result.is_err(), "空输入应给出诊断而非崩溃: {content:?}");
        assert!(result.err().is_some_and(|e| !e.contains("panicked")));
    }
}

/// 夹带路径或 `A/B` 的无空格中文长句不得被当成 URL/路径整行豁免。
#[test]
fn inline_path_does_not_exempt_cjk_prose() {
    let line = "检查A/B配置，当前运行时会根据道路的实际连接关系重新计算后继路径并拒绝所有无法到达目标车道的输入，因此需要在提交前检查配置的一致性。";
    assert!(display_width(line) > 72);
    assert!(display_width(line) > 72);
    let message = format!("fix: 配置检查\n\n{line}\n\nRefs: #1\n");
    let errors = validate_message("0123456789abcdef", &message);
    assert!(
        errors.iter().any(|e| e.contains("超过 72 列")),
        "{errors:?}"
    );
}

/// trailer 错误指认实际违规行，不把合法行（如合法 Refs）当成错误行。
#[test]
fn trailer_diagnostic_points_at_the_offending_line() {
    // 行序：1 标题、2 空、3 正文、4 空、5 Harness、6 `model:`、7 Refs。
    // 定位必须落在第 6 行，而不是合法 `Refs:` 行。
    let message = "docs: 更新规范\n\n正文说明。\n\nHarness: openai/codex/cli\nmodel: openai/gpt-6-astra\nRefs: #1660\n";
    let errors = commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
    let hit = errors
        .iter()
        .find(|e| e.contains("键名大小写必须精确"))
        .unwrap_or_else(|| panic!("缺少大小写诊断: {errors:?}"));
    assert!(hit.contains("第 6 行"), "{hit}");
    assert!(
        !errors.iter().any(|e| e.contains("Refs: #1660")),
        "不应回显合法 Refs 行: {errors:?}"
    );
}

/// 正文里的同值示例不得抢占真正 footer 的位置。
#[test]
fn footer_lookup_ignores_same_value_example_in_body() {
    let message =
        "docs: 更新规范\n\n下面是错误写法的示例：\n\n```text\nRefs: wrong\n```\n\nRefs: wrong\n";
    let errors = commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
    let hits: Vec<&String> = errors.iter().filter(|e| e.contains("格式不正确")).collect();
    assert!(!hits.is_empty(), "{errors:?}");
    for hit in hits {
        assert!(hit.contains("第 9 行"), "应指真实 footer: {hit}");
        assert!(!hit.contains("第 6 行"), "不应指代码示例: {hit}");
    }
}

/// 值错误指认对应字段行，不回退到合法 Refs 行。
#[test]
fn value_error_points_at_its_own_field() {
    let message = "docs: 更新规范\n\nHarness: openai/codex/cli\nModel: openai/unregistered-model\nRefs: #1660\n";
    let errors = commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
    let hit = errors
        .iter()
        .find(|e| e.contains("未登记为规范 ID"))
        .unwrap_or_else(|| panic!("缺少 Model 登记诊断: {errors:?}"));
    assert!(hit.contains("第 4 行"), "{hit}");
    assert!(hit.contains("Model: openai/unregistered-model"), "{hit}");
    assert!(!hit.contains("Refs: #1660"), "{hit}");
}

/// 同段多条 trailer 错误各指各行，不聚到同一行。
#[test]
fn multiple_trailer_errors_each_locate_their_own_line() {
    let message =
        "docs: 更新规范\n\nharness: openai/codex/cli\nmodel: openai/gpt-6-astra\nRefs: #1660\n";
    let errors = commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
    let harness = errors
        .iter()
        .find(|e| e.contains("`Harness:` 键名大小写必须精确"))
        .unwrap_or_else(|| panic!("缺少 Harness 诊断: {errors:?}"));
    let model = errors
        .iter()
        .find(|e| e.contains("`Model:` 键名大小写必须精确"))
        .unwrap_or_else(|| panic!("缺少 Model 诊断: {errors:?}"));
    assert!(harness.contains("第 3 行"), "{harness}");
    assert!(model.contains("第 4 行"), "{model}");
}

/// CI 投影保留原文与标记，不只给一句纯文本。
#[test]
fn ci_projection_keeps_source_and_marker() {
    let message = format!("fix: 校验诊断\n\n{}\n\nRefs: #1\n", "字".repeat(60));
    let errors = commit_message_errors("426372911b97bed9", "Human", "human@example.com", &message);

    assert!(
        errors.iter().any(|e| e.contains("超过 72 列")),
        "{errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.contains('字')),
        "CI 应保留原文: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.contains('^')),
        "CI 应保留标记: {errors:?}"
    );
}

/// trailer 类违规指认到末尾 trailer 段的具体行。
#[test]
fn trailer_errors_locate_the_offending_line() {
    let message = "docs: 更新规范\n\n正文说明。\n\nRefs: wrong\n";
    let errors = commit_message_errors("426372911b97bed9", "Human", "human@example.com", message);

    assert!(
        errors.iter().any(|e| e.contains("第 5 行")),
        "应指认 Refs 所在行: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.contains("Refs: wrong")),
        "应回显原文: {errors:?}"
    );
}

/// 正文超 800 字符时指认首次越界的正文行，而不是回显标题。
#[test]
fn body_length_diagnostic_points_at_body() {
    let paragraph = "字".repeat(36);
    let body = vec![paragraph.as_str(); BODY_MAX_CHARS / 36 + 1].join("\n");
    let message = format!("fix: 正文超长\n\n{body}\n\nRefs: #1\n");
    let errors = commit_message_errors("426372911b97bed9", "Human", "human@example.com", &message);

    let hit = errors
        .iter()
        .find(|e| e.contains("正文超过 800"))
        .unwrap_or_else(|| panic!("缺少超长诊断: {errors:?}"));
    assert!(hit.contains("第 2") || hit.contains("第 3"), "{hit}");
    // 正文行应回显，且不应把标题当原文回显（诊断头部的 title 前缀是 commit 身份，不算）。
    assert!(
        errors.iter().any(|e| e.contains('字')),
        "应回显越界正文行: {errors:?}"
    );
    let source_lines: Vec<&String> = errors.iter().filter(|e| e.starts_with("  ")).collect();
    assert!(
        !source_lines.iter().any(|e| e.contains("fix: 正文超长")),
        "不应回显标题: {errors:?}"
    );
}

#[test]
fn hook_reports_overwide_line_with_rustc_style_diagnostic() {
    let path = temp_message_path("overwide-diagnostic");
    let overwide = format!("{}\n", "字".repeat(60));
    let message = format!("fix(governance): 保留正文原样\n\n{overwide}\nRefs: #1536\n");
    std::fs::write(&path, &message).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
    let rendered = result.err().unwrap_or_default();
    std::fs::remove_file(&path).expect("test commit message should be removed");

    assert!(rendered.contains("第 3 行"), "{rendered}");
    assert!(rendered.contains("超过 72 列"), "{rendered}");
    assert!(rendered.contains("请自行折行"), "{rendered}");
    assert!(rendered.contains(&"字".repeat(20)), "{rendered}");
}

/// 注释行不计入行号：诊断要指回原文件坐标，而不是剥离注释后的坐标。
#[test]
fn hook_line_numbers_point_at_the_original_file() {
    let path = temp_message_path("line-mapping");
    let message = format!(
        "fix: 校验诊断\n\n# 请填写原因\n{}\n\nRefs: #1660\n",
        "字".repeat(60)
    );
    std::fs::write(&path, &message).expect("test commit message should be written");

    let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
        .err()
        .unwrap_or_default();
    std::fs::remove_file(&path).expect("test commit message should be removed");

    // 超宽行在**原文件**是第 4 行（第 3 行是注释）。
    assert!(rendered.contains("第 4 行"), "{rendered}");
    assert!(!rendered.contains("第 3 行"), "{rendered}");
}

/// 标题三类违规都有同风格诊断，且标记落在标题内。
#[test]
fn hook_reports_title_violations_with_location() {
    let cases = [
        ("feat(runtime): #1272 停止目标速度归约", "标题不得出现"),
        ("ci: 影子批次接线——计划器在真实 CI 运行", "标题不用破折号"),
    ];
    for (title, expected) in cases {
        let path = temp_message_path("title-diagnostic");
        let message = format!("{title}\n\n正文说明。\n\nRefs: #1\n");
        std::fs::write(&path, &message).expect("test commit message should be written");
        let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
            .err()
            .unwrap_or_default();
        std::fs::remove_file(&path).expect("test commit message should be removed");

        assert!(rendered.contains("第 1 行"), "{title}: {rendered}");
        assert!(rendered.contains(expected), "{title}: {rendered}");
    }

    // 标题 description 超 40 字符：标记超出部分，而非整段。
    let path = temp_message_path("title-length");
    let title = format!("feat(runtime): {}", "一".repeat(45));
    let message = format!("{title}\n\n正文说明。\n\nRefs: #1\n");
    std::fs::write(&path, &message).expect("test commit message should be written");
    let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
        .err()
        .unwrap_or_default();
    std::fs::remove_file(&path).expect("test commit message should be removed");
    assert!(rendered.contains("超过 40 个字符"), "{rendered}");
    assert!(rendered.contains("第 1 行"), "{rendered}");
}

/// 两位数行号时 gutter 仍对齐：源码行与标记行的竖线同列。
#[test]
fn hook_aligns_gutter_for_two_digit_line_numbers() {
    let path = temp_message_path("gutter-align");
    let mut message = String::from("fix: 对齐检查\n\n");
    // 前 9 行用合规短行把目标行顶到第 10 行。
    for _ in 0..9 {
        message.push_str("短行。\n");
    }
    message.push_str(&format!("{}\n\nRefs: #1\n", "字".repeat(60)));
    std::fs::write(&path, &message).expect("test commit message should be written");

    let rendered = check_commit_message_file(path.to_str().expect("path should be UTF-8"))
        .err()
        .unwrap_or_default();
    std::fs::remove_file(&path).expect("test commit message should be removed");

    assert!(rendered.contains("第 12 行"), "{rendered}");
    let lines: Vec<&str> = rendered.lines().collect();
    let source = lines
        .iter()
        .find(|line| line.contains("| 字字"))
        .unwrap_or_else(|| panic!("缺少源码行: {rendered}"));
    let caret = lines
        .iter()
        .find(|line| line.contains("^"))
        .unwrap_or_else(|| panic!("缺少标记行: {rendered}"));
    let bar = source.find('|').expect("源码行竖线");
    assert_eq!(caret.find('|'), Some(bar), "竖线未对齐:\n{rendered}");
}

/// 宽度合规的提交仍通过，文件同样不被改写。
#[test]
fn hook_accepts_wrapped_message_without_rewrite() {
    let path = temp_message_path("wrapped-ok");
    let message = format!(
        "fix(governance): 保留正文原样\n\n{}\n{}\n\nRefs: #1536\n",
        "字".repeat(36),
        "字".repeat(36)
    );
    std::fs::write(&path, &message).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));
    let after = std::fs::read_to_string(&path).expect("message should be read back");
    std::fs::remove_file(&path).expect("test commit message should be removed");

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(after, message);
}

#[test]
fn rejects_ai_tool_coauthor_in_commit_message_file() {
    let path = temp_message_path("ai-coauthor");
    let message = VALID_MESSAGE.replace(
        "Refs: #23\n",
        "Co-authored-by: Codex <noreply@openai.com>\nRefs: #23\n",
    );
    std::fs::write(&path, message).expect("test commit message should be written");

    let result = check_commit_message_file(path.to_str().expect("path should be UTF-8"));

    std::fs::remove_file(&path).expect("test commit message should be removed");
    let error = result.expect_err("AI tool co-author should fail");
    assert!(error.contains("不得标注 AI 工具"));
}

/// 末尾混合段内存在非法与合法多个候选时，取值错误必须指向非法候选自身，
/// 不得落到另一个合法候选上；位置错误仍指向末尾段最后一个候选。
#[test]
fn unparsed_footer_value_error_points_to_offending_candidate() {
    let message = "docs: 更新规范\n\nRefs: wrong\nRefs: #1660\n以上只是说明。\n";
    let errors = commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);

    let value_error = errors
        .iter()
        .find(|error| error.contains("格式不正确"))
        .unwrap_or_else(|| panic!("应报告格式错误: {errors:?}"));
    assert!(
        value_error.contains("第 3 行"),
        "应指第 3 行: {value_error}"
    );
    assert!(
        value_error.contains("Refs: wrong"),
        "应回显第 3 行原文: {value_error}"
    );
    assert!(
        value_error.contains("      ^^^^^"),
        "应标记取值 wrong: {value_error}"
    );

    let position_error = errors
        .iter()
        .find(|error| error.contains("最后一个非空行"))
        .unwrap_or_else(|| panic!("应报告位置错误: {errors:?}"));
    assert!(
        position_error.contains("第 4 行"),
        "位置错误应指第 4 行: {position_error}"
    );
}

/// 末尾混合段内存在多个非法候选时，逐条各自指向对应行号。
#[test]
fn unparsed_multiple_invalid_footer_candidates_each_locate_their_own_line() {
    let message = "docs: 更新规范\n\nRefs: bad1\nCloses: bad2\n以上只是说明。\n";
    let errors = commit_message_errors("0123456789abcdef", "Human", "human@example.com", message);
    let value_errors: Vec<&String> = errors
        .iter()
        .filter(|error| error.contains("格式不正确"))
        .collect();

    assert_eq!(value_errors.len(), 2, "{errors:?}");
    assert!(value_errors[0].contains("第 3 行"), "{value_errors:?}");
    assert!(value_errors[0].contains("Refs: bad1"), "{value_errors:?}");
    assert!(value_errors[1].contains("第 4 行"), "{value_errors:?}");
    assert!(value_errors[1].contains("Closes: bad2"), "{value_errors:?}");
}

const VALID_AGENT_RUN: &str = "run_01kbg8m2q4r6t8v9x0z2b4d6f8";

#[test]
fn accepts_valid_agent_run_trailer_after_harness_and_model() {
    let message = format!(
        "docs(governance): 接入运行引用\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nAgent-Run: {VALID_AGENT_RUN}\nRefs: #1684\n"
    );

    assert!(
        validate_message("0123456789abcdef", &message).is_empty(),
        "{:?}",
        validate_message("0123456789abcdef", &message)
    );
}

#[test]
fn accepts_valid_agent_run_with_coauthor_and_breaking_change() {
    let message = "feat(runtime)!: 调整 tick API\n\ntick 间隔改由调用方显式传入，避免默认值掩盖宿主帧率。\n\nBREAKING CHANGE: TickInput.delta_time_ms 从可选改为必填。\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nAgent-Run: run_7zzzzzzzzzzzzzzzzzzzzzzzzz\nRefs: #1684\n";

    assert!(
        validate_message("0123456789abcdef", message).is_empty(),
        "{:?}",
        validate_message("0123456789abcdef", message)
    );
}

#[test]
fn accepts_ai_commit_without_optional_agent_run() {
    let message = "\
docs(governance): 省略可选运行引用

Harness: anthropic/claude-code/cli
Model: anthropic/claude-opus-5-5
Refs: #1684
";

    assert!(validate_message("0123456789abcdef", message).is_empty());
}

#[test]
fn rejects_standalone_agent_run_without_harness_and_model() {
    let message =
        format!("docs(governance): 孤立运行引用\n\nAgent-Run: {VALID_AGENT_RUN}\nRefs: #1684\n");

    let errors = validate_message("0123456789abcdef", &message);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("第 3 行") && error.contains("仅在存在成对")),
        "{errors:?}"
    );
}

#[test]
fn rejects_duplicate_agent_run_trailers() {
    let message = format!(
        "docs(governance): 重复运行引用\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nAgent-Run: {VALID_AGENT_RUN}\nAgent-Run: run_01kbg8m2q4r6t8v9x0z2b4d6f9\nRefs: #1684\n"
    );

    let errors = validate_message("0123456789abcdef", &message);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("`Agent-Run:` 只能出现一次")),
        "{errors:?}"
    );
}

#[test]
fn rejects_misplaced_agent_run_trailers() {
    let before_harness = format!(
        "docs(governance): 错位运行引用\n\nAgent-Run: {VALID_AGENT_RUN}\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &before_harness);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("必须紧跟在 `Model:` 的下一行")),
        "{errors:?}"
    );

    let between_harness_and_model = format!(
        "docs(governance): 夹在中间\n\nHarness: anthropic/claude-code/cli\nAgent-Run: {VALID_AGENT_RUN}\nModel: anthropic/claude-opus-5-5\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &between_harness_and_model);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("`Harness:` 必须紧邻写在 `Model:` 的前一行")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("必须紧跟在 `Model:` 的下一行")),
        "{errors:?}"
    );

    let gap_after_model = format!(
        "docs(governance): 中间插入其他字段\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nCo-authored-by: Ada Lovelace <ada@example.com>\nAgent-Run: {VALID_AGENT_RUN}\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &gap_after_model);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("必须紧跟在 `Model:` 的下一行")),
        "{errors:?}"
    );

    let prose_between_model_and_agent_run = format!(
        "docs(governance): 检查运行尾注位置\n\nSigned-off-by: Alice <alice@example.com>\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\n这一行隔开了模型与运行编号。\nAgent-Run: {VALID_AGENT_RUN}\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &prose_between_model_and_agent_run);
    assert!(
        errors.iter().any(
            |error| error.contains("第 7 行") && error.contains("必须紧跟在 `Model:` 的下一行")
        ),
        "{errors:?}"
    );

    let after_refs = format!(
        "docs(governance): 写在 Refs 之后\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nRefs: #1684\nAgent-Run: {VALID_AGENT_RUN}\n"
    );
    let errors = validate_message("0123456789abcdef", &after_refs);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("`Agent-Run:` 必须位于 `Refs:` / `Closes:` 之前")),
        "{errors:?}"
    );
}

#[test]
fn rejects_non_canonical_agent_run_key_and_formatting() {
    let wrong_case = format!(
        "docs(governance): 大小写错误\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nagent-run: {VALID_AGENT_RUN}\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &wrong_case);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("`Agent-Run:` 键名大小写必须精确")),
        "{errors:?}"
    );

    let space_before_colon = format!(
        "docs(governance): 冒号前有空格\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nAgent-Run : {VALID_AGENT_RUN}\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &space_before_colon);
    assert!(
        errors.iter().any(|error| error.contains("写法不规范")),
        "{errors:?}"
    );

    let outside_trailer_block = format!(
        "docs(governance): 写在正文段落\n\nAgent-Run: {VALID_AGENT_RUN}\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nRefs: #1684\n"
    );
    let errors = validate_message("0123456789abcdef", &outside_trailer_block);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("第 3 行") && error.contains("没有被 Git 认成 trailer")),
        "{errors:?}"
    );
}

#[test]
fn rejects_invalid_agent_run_values_with_span() {
    let cases = [
        ("bad_01kbg8m2q4r6t8v9x0z2b4d6f8", "必须以 `run_` 开头"),
        (
            "run_01kbg8m2q4r6t8v9x0z2b4d6f",
            "总长度必须为 30 个 ASCII 字节",
        ),
        (
            "run_01kbg8m2q4r6t8v9x0z2b4d6f89",
            "总长度必须为 30 个 ASCII 字节",
        ),
        ("run_01KBG8M2Q4R6T8V9X0Z2B4D6F8", "小写 Crockford Base32"),
        ("run_01kbg8m2q4r6t8v9x0z2b4d6fi", "小写 Crockford Base32"),
        ("run_01kbg8m2q4r6t8v9x0z2b4d6fl", "小写 Crockford Base32"),
        ("run_01kbg8m2q4r6t8v9x0z2b4d6fo", "小写 Crockford Base32"),
        ("run_01kbg8m2q4r6t8v9x0z2b4d6fu", "小写 Crockford Base32"),
        ("run_80000000000000000000000000", "首字符必须为 `0`–`7`"),
        ("run_z0000000000000000000000000", "首字符必须为 `0`–`7`"),
    ];

    for (invalid_id, expected_fragment) in cases {
        let message = format!(
            "docs(governance): 非法运行 ID\n\nHarness: anthropic/claude-code/cli\nModel: anthropic/claude-opus-5-5\nAgent-Run: {invalid_id}\nRefs: #1684\n"
        );
        let rendered =
            commit_message_errors("0123456789abcdef", "Human", "human@example.com", &message);
        let hit = rendered
            .iter()
            .find(|error| error.contains(expected_fragment))
            .unwrap_or_else(|| {
                panic!("{invalid_id}: 期望包含 {expected_fragment:?}，实际: {rendered:?}")
            });
        assert!(hit.contains("第 5 行"), "{invalid_id}: {hit}");
        assert!(
            hit.contains(&"^".repeat(invalid_id.len())),
            "{invalid_id}: {hit}"
        );
    }
}

fn temp_message_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("laneflow-xtask-{name}-{}.txt", std::process::id()))
}
