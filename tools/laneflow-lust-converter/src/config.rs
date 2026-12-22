//! Converter TOML configuration.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use crate::{Error, Result};

/// On-disk configuration for convert / future check commands.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LustConverterConfig {
    /// 默认交付固定源调查。可执行模式须先通过几何编译与完整入选人口的路线校验。
    #[serde(default)]
    pub delivery: Delivery,
    /// 整次转换使用同一几何方向档，默认 2°。
    #[serde(default)]
    pub direction_profile: DirectionProfile,
    /// 可执行模式对原失败边启用的来源几何恢复规则。
    #[serde(default)]
    pub source_shape_recovery: SourceShapeRecovery,
    /// 可执行模式编制来源让行所用的间隙接受参数。没有缺省值，未选择时含让行义务的转换拒绝。
    #[serde(default)]
    pub gap_acceptance: Option<GapAcceptance>,
    /// Absolute or relative path to a LuST Scenario checkout root.
    pub source_dir: PathBuf,
    /// Directory that will receive static / report outputs.
    pub output_dir: PathBuf,
    /// Optional assertion of the converter git commit: verified against the
    /// source checkout HEAD (mismatch fails closed); when unset the checkout
    /// HEAD is recorded (`LANEFLOW_CONVERTER_COMMIT` acts as the same assertion).
    #[serde(default)]
    pub converter_commit: Option<String>,
    /// Optional GitHub Release URL for the source tar asset.
    #[serde(default)]
    pub source_bundle_url: Option<String>,
    /// Optional GitHub Release URL for the static tar asset.
    #[serde(default)]
    pub static_bundle_url: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    #[default]
    Diagnostic,
    Executable,
}

/// 转换器接受的几何方向档，同时用于完整路网转换和逐车验收。
#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
pub enum DirectionProfile {
    /// 默认档，规范折线相邻方向最多相差 2°。
    #[default]
    #[serde(rename = "2deg")]
    Balanced2Deg,
    /// 显式可选档，规范折线相邻方向最多相差 5°。
    #[serde(rename = "5deg")]
    Compact5Deg,
}

impl DirectionProfile {
    pub(crate) fn compiler_profile(self) -> laneflow_compiler::GeometryDirectionProfile {
        match self {
            Self::Balanced2Deg => laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
            Self::Compact5Deg => laneflow_compiler::GeometryDirectionProfile::Compact5Deg,
        }
    }
}

impl std::str::FromStr for DirectionProfile {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

/// 几何恢复时允许的来源偏差，独立于编译器的规范折线方向和精度档。
#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
pub enum SourceShapeRecovery {
    /// 按现行的稠密参考及双向拟合规则恢复。
    #[default]
    #[serde(rename = "strict")]
    Strict,
    /// 严格恢复失败后，可尝试同分数来源偏差上界为 500 mm 的候选。
    #[serde(rename = "50cm")]
    Within50Cm,
}

impl SourceShapeRecovery {
    /// 仅返回实际生效的扩展选项，严格模式沿用既有配置身份。
    pub(crate) fn enabled(self, diagnostic: bool) -> Option<Self> {
        (!diagnostic && self != Self::Strict).then_some(self)
    }
}

impl std::str::FromStr for SourceShapeRecovery {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

/// 具名的间隙接受参数。来源没有等价的固定数值，须由转换配置选定。
#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, Eq, PartialEq)]
pub enum GapAcceptance {
    /// 路权策略登记的 `urban-conservative`，工程参考值。
    #[serde(rename = "urban-conservative-v1")]
    UrbanConservativeV1,
}

impl GapAcceptance {
    pub(crate) const fn parameters(
        self,
    ) -> crate::output::emit::junction_regeneration::GapParameters<'static> {
        match self {
            Self::UrbanConservativeV1 => {
                crate::output::emit::junction_regeneration::GapParameters {
                    name: "urban-conservative",
                    version: "urban-conservative-v1",
                    lead_ms: 5_000,
                    lag_ms: 2_000,
                    clearance_ms: 500,
                }
            }
        }
    }
}

impl std::str::FromStr for GapAcceptance {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

/// 配置不成立的原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigFault {
    #[error("source_dir must not be empty")]
    SourceDirEmpty,
    #[error("output_dir must not be empty")]
    OutputDirEmpty,
    #[error("output_dir must not contain '..' components: {}", .0.display())]
    OutputDirHasParent(PathBuf),
    #[error(
        "output_dir must name a directory (filesystem root or '.' is not allowed): {}",
        .0.display()
    )]
    OutputDirUnnamed(PathBuf),
    #[error("converter config {} is not valid UTF-8", .0.display())]
    NotUtf8(PathBuf),
    /// 传入的 TOML 字节与生效的配置不一致。
    #[error("config_toml_bytes does not match the LustConverterConfig passed to convert")]
    BytesMismatch,
    #[error("embedded rust-toolchain.toml lacks toolchain.channel")]
    ToolchainChannelMissing,
    /// 给出的转换器提交号与源码检出的 HEAD 不符。
    #[error(
        "converter_commit {supplied:?} does not match converter checkout HEAD {head:?} — \
         fix the stale/typo value (build provenance must identify the actual source)"
    )]
    CommitMismatch { supplied: String, head: String },
}

impl LustConverterConfig {
    /// Validate required fields after TOML deserialize.
    pub fn validate(&self) -> Result<()> {
        if self.source_dir.as_os_str().is_empty() {
            return Err(ConfigFault::SourceDirEmpty.into());
        }
        if self.output_dir.as_os_str().is_empty() {
            return Err(ConfigFault::OutputDirEmpty.into());
        }
        // #253：output_dir 拒绝 `..` 组件——发布锚点按词法拼回尚不存在的
        // 缺失组件，含 `..` 的词法锚点与发布后的 canonical 路径必然不等
        // （合法转换会在交付完成后误报锚点漂移）；`..` 穿过 symlink 时的
        // 真实目标也无法词法判定。相对路径仍支持，含 `..` 的一律
        // fail-closed，请调用方写规范化路径。
        if self
            .output_dir
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(ConfigFault::OutputDirHasParent(self.output_dir.clone()).into());
        }
        // #253：文件系统根（`/`、`C:\` 等）与 `.` 没有文件名——锁/staging/
        // 备份会退化为 cwd 相对的 `.lock-output` 等路径，不同 cwd 启动的
        // 两个转换各持各锁却发布进同一目录，事务位置失去意义（rename 还
        // 可能跨文件系统）。fail-closed，请命名一个具体目录。
        if self.output_dir.file_name().is_none() {
            return Err(ConfigFault::OutputDirUnnamed(self.output_dir.clone()).into());
        }
        Ok(())
    }
}

/// Load and validate converter TOML from `path`.
///
/// 当前仅验收测试消费（生产入口 `convert` 走 `load_config_with_bytes` 以
/// 同时取得 config digest 字节）；新增生产调用方时去掉 `cfg(test)` 即可。
#[cfg(test)]
pub fn load_config(path: &Path) -> Result<LustConverterConfig> {
    let text = fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let config: LustConverterConfig = toml::from_str(&text)?;
    config.validate()?;
    Ok(config)
}

/// Load config together with the exact TOML bytes used for config digest.
pub fn load_config_with_bytes(path: &Path) -> Result<(LustConverterConfig, Vec<u8>)> {
    let bytes = fs::read(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| ConfigFault::NotUtf8(path.to_path_buf()))?;
    let config: LustConverterConfig = toml::from_str(text)?;
    config.validate()?;
    Ok((config, bytes))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{ConfigFault, LustConverterConfig};
    use crate::Error;

    #[test]
    fn direction_profile_is_explicit_and_closed() {
        use super::DirectionProfile::{Balanced2Deg, Compact5Deg};
        let base = "source_dir = 'src'\noutput_dir = 'out'\n";
        for (setting, expected) in [
            ("", Balanced2Deg),
            ("2deg", Balanced2Deg),
            ("5deg", Compact5Deg),
        ] {
            let text = if setting.is_empty() {
                base.to_owned()
            } else {
                format!("{base}direction_profile = '{setting}'")
            };
            assert_eq!(
                toml::from_str::<LustConverterConfig>(&text)
                    .unwrap()
                    .direction_profile,
                expected
            );
        }
        for invalid in ["'1deg'", "'auto'", "5"] {
            assert!(
                toml::from_str::<LustConverterConfig>(&format!(
                    "{base}direction_profile = {invalid}"
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn source_shape_recovery_accepts_only_explicit_modes() {
        use super::SourceShapeRecovery::{self, Strict, Within50Cm};

        let base = "source_dir = 'src'\noutput_dir = 'out'\ndelivery = 'executable'\n";
        let parse = |tail: &str| toml::from_str::<LustConverterConfig>(&format!("{base}{tail}"));
        assert_eq!(parse("").unwrap().source_shape_recovery, Strict);
        for (name, mode) in [("strict", Strict), ("50cm", Within50Cm)] {
            assert_eq!(name.parse::<SourceShapeRecovery>().unwrap(), mode);
            let config = parse(&format!("source_shape_recovery = '{name}'")).unwrap();
            assert_eq!(config.source_shape_recovery, mode);
            assert_eq!(config.direction_profile, super::DirectionProfile::default());
        }
        for value in ["'auto'", "'500mm'", "0.5", "true"] {
            assert!(parse(&format!("source_shape_recovery = {value}")).is_err());
        }
    }

    #[test]
    fn gap_acceptance_has_no_default_and_is_closed() {
        use super::GapAcceptance::{self, UrbanConservativeV1};

        let base = "source_dir = 'src'\noutput_dir = 'out'\ndelivery = 'executable'\n";
        let parse = |tail: &str| toml::from_str::<LustConverterConfig>(&format!("{base}{tail}"));
        assert_eq!(parse("").unwrap().gap_acceptance, None);
        let name = "urban-conservative-v1";
        assert_eq!(name.parse::<GapAcceptance>().unwrap(), UrbanConservativeV1);
        assert_eq!(
            parse(&format!("gap_acceptance = '{name}'"))
                .unwrap()
                .gap_acceptance,
            Some(UrbanConservativeV1)
        );
        assert_eq!(UrbanConservativeV1.parameters().version, name);
        for value in ["'urban-conservative'", "'default'", "5000", "true"] {
            assert!(parse(&format!("gap_acceptance = {value}")).is_err());
        }
    }

    #[test]
    fn validate_rejects_parent_dir_components_in_output_dir() {
        // #253：含 `..` 的 output_dir 让词法发布锚点与发布后的 canonical
        // 路径必然不等——合法转换会在交付完成后误报锚点漂移；validate 直接
        // fail-closed。
        let config = LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("src"),
            output_dir: PathBuf::from("new/../out"),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let error = config.validate().expect_err("'..' must fail validation");
        match error {
            Error::Config(fault) => assert_eq!(
                fault,
                ConfigFault::OutputDirHasParent(PathBuf::from("new/../out"))
            ),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn validate_rejects_root_and_current_dir_output() {
        // #253：文件系统根与 `.` 没有文件名——锁/staging/备份会退化为 cwd
        // 相对路径，不同 cwd 的转换各持各锁却发布进同一目录。一律拒绝。
        for output_dir in ["/", "."] {
            let config = LustConverterConfig {
                delivery: crate::config::Delivery::Diagnostic,
                direction_profile: crate::config::DirectionProfile::default(),
                source_shape_recovery: Default::default(),
                gap_acceptance: None,
                source_dir: PathBuf::from("src"),
                output_dir: PathBuf::from(output_dir),
                converter_commit: None,
                source_bundle_url: None,
                static_bundle_url: None,
            };
            let error = match config.validate() {
                Err(error) => error,
                Ok(()) => panic!("{output_dir:?} must fail validation"),
            };
            match error {
                Error::Config(fault) => assert_eq!(
                    fault,
                    ConfigFault::OutputDirUnnamed(PathBuf::from(output_dir))
                ),
                other => panic!("unexpected error: {other}"),
            }
        }
    }
}
