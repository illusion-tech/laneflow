//! LuST Scenario v2.0 converter（#253）。
//!
//! [`verify_source`] 核验固定源集，[`convert`] 按配置交付诊断报告或可执行制品。
//! 工作负载宿主用 [`read_route_catalog`] 读取与已安装路网配对的路线登记输入。

mod assessment;
mod audit;
mod catalog;
mod check_fault;
mod config;
mod convert;
mod curve_fault;
mod error;
mod lane_checks;
mod model_fault;
mod output;
mod rejection;
mod source;
mod sumo;

pub use assessment::{
    GroupAssessment, GroupAssessmentOptions, GroupOutcome, JunctionGeometry, assess_groups,
};
pub use audit::{
    RouteAudit, RouteAuditHost, audit_routes, audit_routes_with_geometry, audit_routes_with_profile,
};
pub use catalog::read_route_catalog;
pub use check_fault::CheckFault;
pub use config::{ConfigFault, DirectionProfile, GapAcceptance, SourceShapeRecovery};
pub use curve_fault::{ClampSource, CurveFault, TangentSource};
pub use error::Error;
pub(crate) use error::Result;
pub use model_fault::ModelFault;
pub use rejection::RejectionCode;
pub use source::{LUST_COMMIT, LUST_REPOSITORY, LUST_TAG, VerifiedSourceSet};

use std::path::Path;

use crate::{
    config::load_config_with_bytes,
    output::pipeline::{ConvertOutputPaths, convert_with_config as run_convert},
};

/// Verify the pinned LuST source set under `source_dir`.
///
/// # Errors
///
/// - `Error::MissingSourceFile` / `Error::SourceSizeMismatch` /
///   `Error::SourceDigestMismatch`：pinned 文件缺失、大小或 SHA-256 与
///   钉死值不符。
/// - `Error::SourceRevisionUnknown` / `Error::SourceRevisionMismatch`：
///   source checkout 的 revision 无法确定或与钉死值不符。
/// - `Error::Io`：读取 source 文件失败。
pub fn verify_source(source_dir: &Path) -> Result<VerifiedSourceSet> {
    crate::source::verify_source_dir(source_dir)
}

/// Verify pinned source and write the deterministic artifact set plus
/// provenance under the configured `output_dir`.
///
/// 默认交付全网不可行诊断清单。`delivery = "executable"` 要求先编译完整路网，
/// 再展开每条入选行程，成功时交付配对的 LFCA、LFPS、路线目录与静态制品包。
///
/// # Errors
///
/// - `Error::Toml` / `Error::Config`：config 解析或校验失败（含 config
///   bytes 与生效配置不一致）。
/// - `Error::MissingSourceFile` / `Error::SourceSizeMismatch` /
///   `Error::SourceDigestMismatch` / `Error::SourceChangedAfterVerification`
///   / `Error::SourceRevisionUnknown` / `Error::SourceRevisionMismatch`：
///   pinned LuST source 集验证或消费期 TOCTOU 重校验失败。
/// - `Error::XmlParse` / `Error::SourceContent`：来源文件解析失败。
/// - `Error::Model`：来源内容不符合转换器的约定，或转换失败。
/// - `Error::Curve`：车道的修复曲线不能发射。
/// - `Error::Compiler`：编译器拒绝了道路编辑源或路网，附编译器的诊断。
/// - `Error::Validation`：拓扑转换验收失败，或 publish 事务失败（含中断
///   恢复 fail-closed 与回滚不完整）。
/// - `Error::Context`：外层给以上报错补充了上下文。
/// - `Error::Json` / `Error::TomlSerialize`：report / manifest /
///   provenance 序列化失败。
/// - `Error::Io`：staging、publish 或备份恢复等文件系统操作失败。
pub fn convert(config_path: &Path) -> Result<ConvertOutputPaths> {
    let (config, config_bytes) = load_config_with_bytes(config_path)?;
    run_convert(&config, &config_bytes)
}
