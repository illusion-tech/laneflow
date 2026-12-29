//! `Harness` / `Model` 只接受 ART 目录中已登记的精确 ID（#1125、#1128）。
//!
//! 目录的正本与登记流程在 ART，由 `agent-run-registry` 在编译时嵌入，版本由 `Cargo.lock`
//! 固定，校验时不联网（#1735）。候选只用于诊断，不会被接受或改写。

use agent_run_registry::{RegistryError, Unregistered, harnesses, models};

pub(crate) fn validate_harness_id(value: &str) -> Result<(), String> {
    harnesses()
        .map_err(|error| unusable("执行框架", &error))?
        .check(value)
        .map_err(|error| rejection("Harness", "会话入口", "6.2", &error))
}

pub(crate) fn validate_model_id(value: &str) -> Result<(), String> {
    models()
        .map_err(|error| unusable("模型", &error))?
        .check(value)
        .map_err(|error| rejection("Model", "模型", "6.1", &error))
}

/// 目录本身无效时拒绝，不放行。
fn unusable(registry: &str, error: &RegistryError) -> String {
    format!("`agent-run-registry` 的{registry}目录无效：{error}")
}

fn rejection(key: &str, subject: &str, section: &str, error: &Unregistered) -> String {
    let mut message = format!(
        "`{key}: {}` 未登记为规范 ID；请核对实际{subject}。新 ID 须先在 ART 登记并发版，再升级本仓库的 `agent-run-registry`；参见 docs/reference/commit-convention.md 第 {section}、6.3 节",
        error.value
    );
    if !error.candidates.is_empty() {
        message.push_str(&format!(
            "\n请按实际{subject}选择（候选不会自动接受或改写）："
        ));
        for id in &error.candidates {
            message.push_str(&format!("\n  {key}: {id}"));
        }
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_ids_are_accepted_exactly() {
        for id in [
            "openai/codex/cli",
            "openai/codex/web",
            "openai/codex/desktop",
            "openai/codex/ide-extension",
            "anysphere/cursor/ide",
            "deepseek/harness/desktop",
            "t3tools/t3code/desktop",
        ] {
            assert_eq!(validate_harness_id(id), Ok(()));
        }
        for id in [
            "anthropic/claude-opus-5-5",
            "inclusionai/ling-3.3-flash",
            "openai/gpt-6.1-sol",
            "openai/gpt-6.3-astra",
            "tencent/hy4.1-flash",
            "xiaomi/mimo-v2.6-pro",
            "xiaomi/mimo-v2.6-pro-ultraspeed",
        ] {
            assert_eq!(validate_model_id(id), Ok(()));
        }
    }

    #[test]
    fn ambiguous_harness_names_list_every_candidate() {
        let error = validate_harness_id("Codex").expect_err("hint rejected");
        for surface in ["cli", "web", "desktop", "ide-extension"] {
            assert!(
                error.contains(&format!("\n  Harness: openai/codex/{surface}")),
                "{error}"
            );
        }
    }

    #[test]
    fn case_variants_short_names_and_aliases_only_suggest() {
        let error = validate_harness_id("OPENAI/CODEX/CLI").expect_err("case variant rejected");
        assert!(
            error.ends_with("：\n  Harness: openai/codex/cli"),
            "{error}"
        );
        for (value, id) in [
            ("OPENAI/GPT-6.1-SOL", "openai/gpt-6.1-sol"),
            ("claude-opus-5-5", "anthropic/claude-opus-5-5"),
            ("claude-opus-5.5", "anthropic/claude-opus-5-5"),
        ] {
            let error = validate_model_id(value).expect_err("candidate rejected");
            assert!(error.ends_with(&format!("：\n  Model: {id}")), "{error}");
        }
    }

    #[test]
    fn unknown_ids_point_to_registration_without_candidates() {
        for value in [
            "openai/codex/ide",
            "anysphere/cursor/ide-extension",
            "deepseek/harness/cli",
            "new/agent/cli",
            "unknown",
            "other",
            " openai/codex/cli",
            "openai/codex/cli ",
        ] {
            let error = validate_harness_id(value).expect_err("unregistered rejected");
            assert!(error.contains("先在 ART 登记"), "{error}");
            assert!(!error.contains('\n'), "{error}");
        }
        for value in ["GPT-6", "lab/new-model", " openai/gpt-6.1-sol"] {
            let error = validate_model_id(value).expect_err("unregistered rejected");
            assert!(error.contains("先在 ART 登记"), "{error}");
            assert!(!error.contains('\n'), "{error}");
        }
    }
}
