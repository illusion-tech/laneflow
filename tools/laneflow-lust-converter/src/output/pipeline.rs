//! End-to-end convert packaging: report, licenses, tar, provenance.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use crate::{
    CheckFault, ConfigFault, Error, Result,
    config::LustConverterConfig,
    convert::{DEFAULT_FIXED_DELTA_MS, inputs::VerifiedInputs, topology::convert_static_with_due},
    output::{
        digest::{hex_sha256, sha256_digest},
        model::{ManifestCounts, ManifestFileDigest, ManifestToml},
        provenance::{
            BuildInvocation, BuildProvenanceInput, LicenseArtifacts, RawOutputDigests,
            ReleaseAssetUrls, SemanticConfig, SemanticProvenanceInput, build_build_provenance,
            build_semantic_provenance, embedded_notice_bytes, embedded_odbl_bytes,
        },
        report::build_static_report,
        tar::{TarMember, write_deterministic_ustar},
    },
    source::{PINNED_SOURCE_FILES, VerifiedSourceSet, read_verified, verify_source_dir},
};

const PROFILES_LFPS_NAME: &str = "profiles.lfps";
const NETWORK_LFCA_NAME: &str = "network.lfca";
const ROUTES_NAME: &str = "routes.toml";
const MANIFEST_NAME: &str = "manifest.toml";
const REPORT_NAME: &str = "lust-conversion-report.json";
/// 诊断清单交付物（G1 验收重划；与全网验收测试同一渲染器、同一基线逐字节
/// 一致，文件名与验收落盘 issue253-infeasible-survey.md 保持一致）。
const SURVEY_NAME: &str = "issue253-infeasible-survey.md";
const SOURCE_TAR_NAME: &str = "lust-source.tar";
const STATIC_TAR_NAME: &str = "lust-static.tar";
const SEMANTIC_NAME: &str = "lust-semantic-provenance.json";
const BUILD_NAME: &str = "lust-build-provenance.json";
const LICENSE_NAME: &str = "LICENSE.md";
const ODBL_NAME: &str = "ODbL-1.0.txt";
const NOTICE_NAME: &str = "NOTICE";
/// 备份阶段完成标记（写在备份目录内）：装入开始前写入，中断恢复据此
/// 区分崩溃形态（见 `recover_interrupted_publish`）。
const BACKUP_COMPLETE_MARKER: &str = ".backup-complete";
/// 备份事务所有权标记（写在备份目录内）：创建备份后、任何 rename 之前
/// 写入。残留目录仅凭命名形态不足以证明是本 converter 的事务——无标记
/// 的撞名目录可能是无关产物，恢复/删除它会造成数据损失（#253）。
const BACKUP_OWNER_MARKER: &str = ".backup-owner";
const BACKUP_OWNER_MAGIC: &[u8] = b"laneflow-lust-converter publish backup\n";
/// staging 事务所有权标记（写在 staging 目录内）：创建后、任何产物写入
/// 之前落笔。残留 staging 仅凭命名形态不足以证明是本 converter 的目录
/// ——无标记的撞名目录可能是无关产物，清理不得删除（#253，与备份目录
/// 同一认证思路；staging 无标记只跳过不删，不像备份那样 fail-closed：
/// 它不是恢复语义的歧义状态，也不阻塞本次转换）。
const STAGING_OWNER_MARKER: &str = ".staging-owner";
const STAGING_OWNER_MAGIC: &[u8] = b"laneflow-lust-converter staging\n";

/// Paths written by a successful convert.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConvertOutputPaths {
    pub output_dir: PathBuf,
    /// fail-fast 路径产出；诊断模式（G1 重划）不交付 network.lfca，为 None。
    pub network_lfca: Option<PathBuf>,
    pub profiles_lfps: Option<PathBuf>,
    /// fail-fast 路径产出；诊断模式（#253 L1）不产出 routes.toml，为 None。
    pub routes: Option<PathBuf>,
    pub manifest: PathBuf,
    pub conversion_report: PathBuf,
    pub infeasibility_survey: Option<PathBuf>,
    pub source_tar: PathBuf,
    /// 诊断模式不产出 static tar（static bundle 不交付），为 None。
    pub static_tar: Option<PathBuf>,
    pub semantic_provenance: PathBuf,
    pub build_provenance: PathBuf,
}

/// Verify pinned source and emit the deterministic artifact set + provenance
/// under `output_dir`（诊断模式交付 survey/source tar 等，不产出 static
/// bundle；`ConvertOutputPaths` 的 Option 字段按模式为 None）。
pub fn convert_with_config(
    config: &LustConverterConfig,
    config_toml_bytes: &[u8],
) -> Result<ConvertOutputPaths> {
    // #253 Q7：公开入口校验 config——空 output_dir 会让 join 落进 CWD，M2
    // 的排除产物清除可能误删无关文件（load_config 路径已校验，构造式入口
    // 在此补齐）。
    config.validate()?;
    // #253 Q8：provenance 的 config digest 对**生效**配置求值——重解析
    // bytes 并与传入 config 比对，不一致 fail-closed（调用方须走
    // bytes→config 单一路径构造）。
    let reparsed: LustConverterConfig = toml::from_slice(config_toml_bytes).map_err(Error::Toml)?;
    if reparsed != *config {
        return Err(ConfigFault::BytesMismatch.into());
    }
    // 中断恢复先于一切可失败操作：source 验证、转换、provenance、staging
    // 任一失败都到不了 publish——上次运行在 swap 中途被杀时，在此恢复
    // output_dir 的旧交付集。备份覆盖两种交付模式的受管文件。
    let deliverables: Vec<(&'static str, &'static str)> =
        deliverable_names(config.delivery == crate::config::Delivery::Diagnostic)
            .into_iter()
            .map(|name| (name, name))
            .collect();
    // 持锁前把 output_dir 锚定到稳定绝对路径：入口 cwd 是绝对化回退的
    // 基准，避免相对 output_dir 被进程级 set_current_dir 漂移改指。
    let entry_cwd = std::env::current_dir().map_err(|source| {
        CheckFault::WorkingDirectoryUnavailable.because(format!(
            "could not determine the process current directory: {source}"
        ))
    })?;
    let anchor = output_anchor(&config.output_dir, &entry_cwd);
    // 解析后的锚点也必须是具名目录：词法校验只拒字面根路径，output_dir
    // 可以是指向 `/`/`C:\` 的 symlink——锚点无文件名时锁与事务目录会
    // 退化为 cwd 相对（不同 cwd 的转换各持各锁却发布进同一根）。
    if anchor.file_name().is_none() {
        return Err(CheckFault::OutputAtFilesystemRoot.because(format!(
            "output_dir {} resolves to filesystem root {} — refusing to transact at a root",
            config.output_dir.display(),
            anchor.display()
        )));
    }
    // 排他锁覆盖 恢复→发布 全程：两进程并发同 output_dir 时，后者会把
    // 前者的在途备份误判为中断事务并恢复，造成新旧产物混杂。进程退出
    // 由 OS 自动放锁，崩溃不留死锁；锁文件是 output_dir 的兄弟点文件，
    // 不进入交付集。
    let _output_lock = acquire_output_lock(&anchor)?;
    recover_interrupted_publish(&anchor, &deliverables)?;
    // 崩溃遗留的 staging 目录随恢复一并清理——内容是纯新产物副本，
    // 不是任何事物的唯一副本；删除失败不阻塞本次转换。
    remove_stale_staging(&anchor);
    // #253：交付契约只含常规文件——symlink/目录形态的受管产物会让 swap
    // 的 rename 备份与 copy 回滚归还不同产物集；在任何转换开销之前
    // fail-closed（publish 前还会复检，覆盖入口之后的 TOCTOU 窗口）。
    ensure_regular_managed_artifacts(&anchor, &managed_names(&deliverables))?;
    // #253：构建身份（converter checkout 实时 HEAD）在昂贵转换之前
    // 解析——checkout 被移动/删除时不白跑完整转换才在 provenance
    // 阶段失败。
    let converter_commit = resolve_converter_commit(config)?;
    let verified = verify_source_dir(&config.source_dir)?;
    convert_verified(
        config,
        config_toml_bytes,
        &verified,
        &anchor,
        &entry_cwd,
        converter_commit,
    )
}

fn convert_verified(
    config: &LustConverterConfig,
    config_toml_bytes: &[u8],
    verified: &VerifiedSourceSet,
    anchor: &Path,
    entry_cwd: &Path,
    converter_commit: String,
) -> Result<ConvertOutputPaths> {
    let mut inputs = VerifiedInputs::read(
        verified,
        config.delivery,
        config.direction_profile,
        config.source_shape_recovery,
    )?;
    inputs.options.gap_acceptance = config.gap_acceptance;
    inputs.options.regenerate_junction_geometry =
        config.delivery == crate::config::Delivery::Executable;
    let poly_xml = read_verified(verified, "scenario/lust.poly.xml")?;
    let license_md = read_verified(verified, "LICENSE.md")?;

    let static_artifacts = convert_static_with_due(
        &inputs.network,
        &inputs.signals,
        &inputs.profiles,
        &inputs.vehicles,
        &inputs.options,
        inputs.source.clone(),
    )?;
    // 诊断交付物：与全网验收测试同一渲染器（InfeasibilityReport::rendered），
    // 同一基线下逐字节一致。
    let survey = static_artifacts
        .topology
        .infeasibility_report
        .as_ref()
        .map(|report| report.rendered.as_bytes());

    // 清单仅索引本次实际生成的文件。
    let diagnostic = static_artifacts.topology.infeasibility_report.is_some();
    let manifest = build_manifest_toml(&static_artifacts, diagnostic)?;

    let report = build_static_report(
        &static_artifacts,
        &inputs.network,
        &manifest,
        crate::sumo::parse_parking_polygon_count(&poly_xml)?,
        inputs.options.require_lust_population_count,
    )?;

    let licenses = LicenseArtifacts {
        license_md: license_md.into_bytes(),
        odbl: embedded_odbl_bytes().to_vec(),
        notice: embedded_notice_bytes().to_vec(),
    };

    // 打包前释放解析后的来源对象，避免与重读的源包成员并存。
    drop(inputs);
    drop(poly_xml);
    let source_tar = build_source_tar(verified)?;
    // #253 K1：全部 pinned 文件消费完毕，revision 重校验——检查与消费之间
    // checkout 被切换（即便 pinned 字节保留、digest 全过）也使 provenance
    // 的 revision 声称失真；漂移即 fail-closed。重校验走验证记录里已锚定
    // 的绝对路径，不受进程级 cwd 漂移影响。
    crate::source::recheck_source_revision(verified.source_dir())?;
    let static_tar = if diagnostic {
        None
    } else {
        Some(write_deterministic_ustar(&[
            TarMember {
                path: NETWORK_LFCA_NAME.to_owned(),
                contents: static_artifacts.topology.network_lfca.clone(),
            },
            TarMember {
                path: PROFILES_LFPS_NAME.to_owned(),
                contents: static_artifacts.topology.profiles_lfps.clone(),
            },
            TarMember {
                path: ROUTES_NAME.to_owned(),
                contents: static_artifacts
                    .routes_toml
                    .clone()
                    .expect("fail-fast mode delivers routes.toml"),
            },
            TarMember {
                path: MANIFEST_NAME.to_owned(),
                contents: manifest.clone(),
            },
            TarMember {
                path: REPORT_NAME.to_owned(),
                contents: report.clone(),
            },
            TarMember {
                path: LICENSE_NAME.to_owned(),
                contents: licenses.license_md.clone(),
            },
            TarMember {
                path: ODBL_NAME.to_owned(),
                contents: licenses.odbl.clone(),
            },
            TarMember {
                path: NOTICE_NAME.to_owned(),
                contents: licenses.notice.clone(),
            },
        ])?)
    };

    let release_urls = ReleaseAssetUrls {
        source_bundle_url: config.source_bundle_url.clone(),
        static_bundle_url: config.static_bundle_url.clone(),
    };
    let semantic = build_semantic_provenance(&SemanticProvenanceInput {
        semantic_config: semantic_config(config, diagnostic),
        licenses: licenses.clone(),
        release_urls,
        source_tar: &source_tar,
        static_tar: static_tar.as_deref(),
        network_lfca_bytes: (!diagnostic)
            .then_some(static_artifacts.topology.network_lfca.as_slice()),
        profiles_lfps_bytes: (!diagnostic)
            .then_some(static_artifacts.topology.profiles_lfps.as_slice()),
        infeasibility_survey_bytes: survey,
        routes_toml_bytes: static_artifacts.routes_toml.as_deref(),
        manifest_bytes: manifest.as_slice(),
        conversion_report_bytes: report.as_slice(),
    })?;

    // converter_commit 由公开入口在转换前解析（checkout 缺失 fail-fast，
    // 不白跑转换）。认证对象必须是产出本二进制的 lockfile：编译期内嵌
    // （运行时回读会在源码树移动/删除/切换版本后认证错对象甚至直接失败）。
    let cargo_lock_sha256 = hex_sha256(CARGO_LOCK_BYTES);
    let build = build_build_provenance(&BuildProvenanceInput {
        converter_commit,
        // 记录仓库 pin 的构建工具链：rust-toolchain.toml 由 rustup 在任意
        // checkout 副本内强制，内嵌值即实际构建工具链（仓库禁 build 脚本，
        // 构建期捕获 `rustc --version` 不在选项内——钉死而非自称）。
        rust_version: pinned_rust_toolchain_channel()?,
        cargo_lock_sha256,
        config_digest: sha256_digest(config_toml_bytes),
        semantic_provenance_digest: sha256_digest(&semantic),
        invocation: BuildInvocation {
            command: "convert",
            require_lust_location_anchors: true,
            require_lust_population_count: true,
        },
        raw_output_digests: RawOutputDigests {
            network_lfca: (!diagnostic)
                .then(|| sha256_digest(&static_artifacts.topology.network_lfca)),
            profiles_lfps: (!diagnostic)
                .then(|| sha256_digest(&static_artifacts.topology.profiles_lfps)),
            routes_toml: static_artifacts
                .routes_toml
                .as_ref()
                .map(|bytes| sha256_digest(bytes)),
            manifest_toml: sha256_digest(&manifest),
            conversion_report: sha256_digest(&report),
            source_tar: sha256_digest(source_tar.bytes()),
            static_tar: static_tar.as_ref().map(|tar| sha256_digest(tar)),
            infeasibility_survey: survey.map(sha256_digest),
        },
    })?;

    // #253 T2：stage-then-publish——全部产物先写 output_dir 旁的 staging
    // 目录，全部写成功后再替换进 output_dir。转换中途失败时交付集合不被
    // 污染（旧文件保持原样）；排除产物清除挪到 publish 阶段先执行。
    // staging 挂在入口持锁锚点旁（不重解析 output_dir——见 publish_outputs
    // 的 anchor 契约；符号链接跨盘时词法 parent 会让 rename 跨设备失败）。
    let staging = staging_dir(anchor);
    // 排他新建：同名路径（pid 复用残留/撞名/symlink）必是外来物——
    // 本 converter 的带标记残留已在入口清掉。
    create_dir_exclusive(&staging, CheckFault::StagingPathOccupied)?;
    // 所有权标记先于一切产物写入：残留 staging 目录据此认证
    // （remove_stale_staging 不删无标记的撞名目录）。
    write_staging_owner_marker(&staging)?;

    let stage_outputs = || -> Result<Vec<(&'static str, &'static str)>> {
        let bytes_by_name: [(&'static str, Option<&[u8]>); 13] = [
            (
                NETWORK_LFCA_NAME,
                (!diagnostic).then_some(static_artifacts.topology.network_lfca.as_slice()),
            ),
            (
                PROFILES_LFPS_NAME,
                (!diagnostic).then_some(static_artifacts.topology.profiles_lfps.as_slice()),
            ),
            (ROUTES_NAME, static_artifacts.routes_toml.as_deref()),
            (MANIFEST_NAME, Some(manifest.as_slice())),
            (REPORT_NAME, Some(report.as_slice())),
            (SURVEY_NAME, survey),
            (SOURCE_TAR_NAME, Some(source_tar.bytes())),
            (STATIC_TAR_NAME, static_tar.as_deref()),
            (SEMANTIC_NAME, Some(semantic.as_slice())),
            (BUILD_NAME, Some(build.as_slice())),
            (LICENSE_NAME, Some(licenses.license_md.as_slice())),
            (ODBL_NAME, Some(licenses.odbl.as_slice())),
            (NOTICE_NAME, Some(licenses.notice.as_slice())),
        ];
        let mut written = Vec::with_capacity(bytes_by_name.len());
        // 交付名列表的唯一事实来源是 deliverable_names——中断恢复的早期
        // 调用与 staged 名单由此保持一致。
        for name in deliverable_names(diagnostic) {
            let bytes = bytes_by_name
                .iter()
                .find(|(entry, _)| *entry == name)
                .and_then(|(_, bytes)| *bytes)
                .expect("deliverable must have staged bytes");
            write_file(&staging.join(name), bytes)?;
            written.push((name, name));
        }
        Ok(written)
    };
    let staged = match stage_outputs() {
        Ok(staged) => staged,
        Err(error) => {
            // 失败：output_dir 原样保留，清理 staging。
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
    };

    let publish = publish_outputs(&staging, anchor, &staged);
    let staging_removed = fs::remove_dir_all(&staging).is_ok();
    publish?;

    // 返回路径以词法 output_dir 拼接（保持调用方视角），但交付实际落在
    // 入口持锁锚点上——output_dir 符号链接若在转换中途被改指，词法路径会
    // 指向未写入的新目标。返回前校验别名仍解析到同一锚点，漂移即
    // fail-closed 并指明实际落位。
    let current_anchor = output_anchor(&config.output_dir, entry_cwd);
    if current_anchor != *anchor {
        return Err(CheckFault::OutputAnchorMoved.because(format!(
            "delivery published at locked anchor {}, but output_dir {} now resolves to {} — reconcile the symlink before consuming the outputs",
            anchor.display(),
            config.output_dir.display(),
            current_anchor.display()
        )));
    }

    // 成功路径的清理失败不得静默（与备份清理同策：不在成功路径静默
    // 埋雷）：残留 staging 带所有权标记，下次运行的 best-effort 清理
    // 通常收得掉；删不动（如 Windows 文件锁持续）时同进程重试会在
    // 排他新建处撞上同名路径——first caller 必须立即知道位置。排在
    // 漂移复检之后：交付落位争议的优先级高于事务目录清理。
    if !staging_removed {
        return Err(CheckFault::StagingLeftBehind.because(format!(
            "delivery published, but staging cleanup failed; staging preserved at {} — remove it manually if the next run cannot clear it",
            staging.display()
        )));
    }

    let paths = ConvertOutputPaths {
        output_dir: config.output_dir.clone(),
        network_lfca: (!diagnostic).then(|| config.output_dir.join(NETWORK_LFCA_NAME)),
        profiles_lfps: (!diagnostic).then(|| config.output_dir.join(PROFILES_LFPS_NAME)),
        routes: static_artifacts
            .routes_toml
            .as_ref()
            .map(|_| config.output_dir.join(ROUTES_NAME)),
        manifest: config.output_dir.join(MANIFEST_NAME),
        conversion_report: config.output_dir.join(REPORT_NAME),
        infeasibility_survey: diagnostic.then(|| config.output_dir.join(SURVEY_NAME)),
        source_tar: config.output_dir.join(SOURCE_TAR_NAME),
        static_tar: static_tar
            .as_ref()
            .map(|_| config.output_dir.join(STATIC_TAR_NAME)),
        semantic_provenance: config.output_dir.join(SEMANTIC_NAME),
        build_provenance: config.output_dir.join(BUILD_NAME),
    };
    Ok(paths)
}

/// 语义配置子集（configDigest 输入）：诊断模式不交付 static bundle
/// （static_tar 为 None），未发射资产的 URL 不得进入语义摘要——否则仅
/// 改动该闲置 URL 就会改变逐字节相同诊断交付的 configDigest（跨构建
/// 比对身份）。
fn semantic_config(config: &LustConverterConfig, diagnostic: bool) -> SemanticConfig {
    SemanticConfig {
        delivery: (!diagnostic).then_some(crate::config::Delivery::Executable),
        direction_profile: (config.direction_profile != crate::config::DirectionProfile::default())
            .then_some(config.direction_profile),
        source_shape_recovery: config.source_shape_recovery.enabled(diagnostic),
        gap_acceptance: config.gap_acceptance.filter(|_| !diagnostic),
        source_bundle_url: config.source_bundle_url.clone(),
        static_bundle_url: if diagnostic {
            None
        } else {
            config.static_bundle_url.clone()
        },
    }
}

/// output_dir 的排他转换锁（兄弟文件 `.lock-<name>`，同卷）：覆盖
/// 恢复→发布 全程，防止并发 convert 把对方的在途备份误判为中断事务。
/// 锁本体由 OS 管理（进程退出即放），崩溃残留的锁文件不影响下次运行。
fn acquire_output_lock(anchor: &Path) -> Result<fs::File> {
    let name = txn_name(anchor);
    let parent = anchor.parent().map(Path::to_path_buf).unwrap_or_default();
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(&parent).map_err(|source| Error::Io {
            path: parent.clone(),
            source,
        })?;
    }
    let lock_path = parent.join(format!(".lock-{name}"));
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| Error::Io {
            path: lock_path.clone(),
            source,
        })?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::Error(source) => Error::Io {
            path: lock_path.clone(),
            source,
        },
        std::fs::TryLockError::WouldBlock => CheckFault::OutputLocked.because(format!(
            "another convert process holds the output lock for {} (lock file: {})",
            anchor.display(),
            lock_path.display()
        )),
    })?;
    Ok(file)
}

/// staging 目录：output_dir 的兄弟目录 `.staging-<pid>-<name>`（同卷，
/// 保证 publish 的 rename 可用）。
fn staging_dir(output_dir: &Path) -> PathBuf {
    let name = txn_name(output_dir);
    let parent = output_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    parent.join(format!(".staging-{}-{name}", std::process::id()))
}

/// staging 所有权标记写入（排他新建后立即调用，先于一切产物）：残留
/// staging 目录据此认证（remove_stale_staging 不删无标记的撞名目录）。
/// 写失败（如卷满）必须归还刚排他新建的空目录——无标记残留既不被入口
/// 清理，又让同进程重试（同 pid 同名路径）在排他新建处永远撞墙。目录
/// 此刻必为空（标记是首个写入）：remove_dir 删不动即现场异常，保留
/// 目录并归还原始错误（备份侧同类失败由 restore_backup→clear_backup
/// 收敛，无此泄漏）。
fn write_staging_owner_marker(staging: &Path) -> Result<()> {
    if let Err(source) = fs::write(staging.join(STAGING_OWNER_MARKER), STAGING_OWNER_MAGIC) {
        // fs::write 可能已创建/部分写入标记才失败（如 ENOSPC）：先删可能
        // 残缺的标记再归还目录——目录内容此刻只有我们刚写的标记，无外来
        // 物；标记删不动则保留现场交人工（remove_dir 失败同理）。
        let _ = fs::remove_file(staging.join(STAGING_OWNER_MARKER));
        let _ = fs::remove_dir(staging);
        return Err(Error::Io {
            path: staging.join(STAGING_OWNER_MARKER),
            source,
        });
    }
    Ok(())
}

/// 事务路径（锁/staging/backup 及残留发现）使用的 output 目录名。必须
/// 对原名**可逆**：`to_string_lossy` 会把非 UTF-8 名（Windows 未配对
/// 代理项、Unix 任意字节）里的非法字节折叠成 U+FFFD，两个不同目录
/// 折叠后撞名——一侧崩溃残留的 `.backup-*` 会被另一侧同名转换认证、
/// 误恢复进错误 output 并删除原备份。规则：UTF-8 名原样保留（`%`
/// 转义为 `%25`）；非 UTF-8 名逐字节 `%XX` 编码（自同编码字节，
/// 两平台都是原名的单射）。无文件名时回退 `output`（调用方已拒根）。
/// 编码结果有长度上界：`.staging-<pid>-`/`.lock-` 前缀要占约 20 字节，
/// 而文件名单组件上限常见 255——长名经 `%` 三倍膨胀后会
/// ENAMETOOLONG。超预算时截断并缀原名的 sha256 摘要：短名保持可读
/// 可逆，长名定长且仍随原名区分。
fn txn_name(output_dir: &Path) -> String {
    const MAX_TXN_NAME: usize = 128;
    let name = output_dir
        .file_name()
        .unwrap_or_else(|| OsStr::new("output"));
    let encoded = match name.to_str() {
        Some(valid) => valid.replace('%', "%25"),
        None => {
            let mut encoded = String::with_capacity(name.len() * 3);
            for byte in name.as_encoded_bytes() {
                encoded.push_str(format!("%{byte:02X}").as_str());
            }
            encoded
        }
    };
    if encoded.len() <= MAX_TXN_NAME {
        return encoded;
    }
    // `~` + 16 位十六进制摘要占 17 字节；截断点须在字符边界且不得落在
    // %XX/%25 三元组中间（编码里 % 必为三元组之首）。
    let mut end = MAX_TXN_NAME - 17;
    while !encoded.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = encoded.as_bytes();
    while end > 0 && (bytes[end - 1] == b'%' || (end > 1 && bytes[end - 2] == b'%')) {
        end -= 1;
    }
    let digest = hex_sha256(name.as_encoded_bytes());
    format!("{}~{}", &encoded[..end], &digest[..16])
}

/// 排他新建事务目录（staging/backup 共用）：同名路径已存在（残留、撞名、
/// symlink）一律 fail-closed——收编无关目录会把它的内容随收尾
/// remove_dir_all 一起删掉，symlink 更会把事务写去 output_dir 之外。
/// 入口的恢复与清理已清掉本 converter 的带标记残留，走到这里的同名
/// 路径必是外来物。symlink_metadata 预检给出明确报错；create_dir 的
/// AlreadyExists 错误用于拒绝预检之后、创建之前出现的同名路径。
fn create_dir_exclusive(path: &Path, fault: CheckFault) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        return Err(fault.because(format!(
            "transaction directory {} already exists — refusing to adopt an unowned path; inspect and remove it manually",
            path.display()
        )));
    }
    fs::create_dir(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// staging/backup 的锚定路径：output_dir 若是（跨盘）符号链接，词法
/// parent 会把 staging/backup 放在链接侧，publish 的 rename 跨设备失败
/// （EXDEV）。存在则解析到真实路径；尚不存在则解析**最近的已存在祖先**
/// 再拼回缺失组件——只试直接 parent 会在中间祖先也不存在时（如
/// `link/new/out`，`link` 为符号链接）退回词法路径：锁与 staging 穿透
/// symlink 的当前目标，发布后整链 canonicalize 与词法锚点不一致（成功
/// 发布后误报 anchor 漂移），中途重定向更可发布到锁外。全链不可解析时
/// 相对 `base`（入口 cwd）绝对化——锚点必须全程绝对且稳定：相对回退会
/// 被进程级 set_current_dir 漂移改指，锁在旧 cwd 下持有而 staging/publish
/// 在新 cwd 下解析（可能发布进错误目录并与那边的 converter 竞争）。
fn output_anchor(output_dir: &Path, base: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(output_dir) {
        return resolved;
    }
    let mut missing = Vec::new();
    let mut cursor = output_dir;
    while let Some(parent) = cursor.parent() {
        let Some(name) = cursor.file_name() else {
            break;
        };
        missing.push(name.to_owned());
        if let Ok(resolved_parent) = fs::canonicalize(parent) {
            let mut anchor = resolved_parent;
            for name in missing.iter().rev() {
                anchor.push(name);
            }
            return anchor;
        }
        cursor = parent;
    }
    base.join(output_dir)
}

/// 交付文件名（staged 名单的唯一事实来源；诊断模式不交付 network.lfca / profiles.lfps /
/// routes.toml / static tar）。中断恢复的早期调用与 stage_outputs 共用。
fn deliverable_names(diagnostic: bool) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(12);
    if !diagnostic {
        names.push(NETWORK_LFCA_NAME);
        names.push(PROFILES_LFPS_NAME);
        names.push(ROUTES_NAME);
    }
    names.extend([MANIFEST_NAME, REPORT_NAME]);
    if diagnostic {
        names.push(SURVEY_NAME);
    }
    names.push(SOURCE_TAR_NAME);
    if !diagnostic {
        names.push(STATIC_TAR_NAME);
    }
    names.extend([
        SEMANTIC_NAME,
        BUILD_NAME,
        LICENSE_NAME,
        ODBL_NAME,
        NOTICE_NAME,
    ]);
    names
}

/// publish（#253 U2 事务式）：先把 output_dir 现有交付文件与排除产物移入
/// 备份区（staging 旁的 `.backup-<pid>-<name>`，同卷），再逐个移入新文件；
/// 任一步失败从备份区恢复旧集合并 fail-closed，成功后清备份（排除产物随
/// 备份丢弃——M2 语义；诊断模式 on success 不恢复它们，on failure 恢复）。
/// Windows：rename 不覆盖、目录不可整体替换，全部逐文件进行。
///
/// 中断恢复：进程在 swap 中途被杀时残留的 `.backup-*` 目录由
/// `recover_interrupted_publish` 在本函数开头处理。回滚不完整时保留备份
/// 目录（旧交付集的唯一副本可能在其中）并在错误信息中指明。成功后的备份
/// 清理失败同样报错（残留带标记备份会让下次运行 fail-closed 报歧义，不在
/// 成功路径静默埋雷）。
///
/// `anchor` 必须是入口已持锁的解析锚点（`output_anchor` 在持锁前解析
/// 一次）：转换全程不再对可变的 output_dir 重解析——否则 symlink 中途
/// 改指会让 staging/publish 落到新目标，而排他锁仍护旧目标。
fn publish_outputs(
    staging: &Path,
    anchor: &Path,
    staged: &[(&'static str, &'static str)],
) -> Result<()> {
    fs::create_dir_all(anchor).map_err(|source| Error::Io {
        path: anchor.to_path_buf(),
        source,
    })?;
    recover_interrupted_publish(anchor, staged)?;
    // 恢复之后、任何 rename 之前复检受管产物形态——入口预检之后、
    // 转换期间被换成 symlink/目录时在此 fail-closed，不进入 swap。
    ensure_regular_managed_artifacts(anchor, &managed_names(staged))?;
    let backup = backup_dir(anchor);
    // 排他新建：同名路径（pid 复用残留/撞名/symlink）必是外来物——
    // 恢复已处理或拒绝了本 converter 的带标记残留。
    create_dir_exclusive(&backup, CheckFault::BackupPathOccupied)?;
    let mut installed = Vec::new();
    let publish_error = match swap_outputs(staging, anchor, &backup, staged, &mut installed) {
        Ok(()) => {
            // 成功清理失败（典型如 Windows 临时文件锁）保留备份并立即报错
            // 指明位置：残留带标记备份会让下次运行 fail-closed 报歧义，不在
            // 成功路径静默埋雷。
            if clear_backup(&backup, staged) {
                return Ok(());
            }
            return Err(CheckFault::BackupLeftBehind.because(format!(
                "delivery published, but backup cleanup failed; backup preserved at {} — inspect and remove it manually before the next run",
                backup.display()
            )));
        }
        Err(error) => error,
    };
    match restore_backup(anchor, &backup, staged, &installed) {
        Ok(()) => {
            // 恢复完成后才允许清备份：回滚不完整时备份是旧交付集的唯一副本。
            // 清理失败不得静默丢弃：残留带标记备份会让下次运行把已恢复现场
            // 误判为歧义状态并拒绝自动恢复——first caller 必须知道需要人工
            // 清理（与成功路径 cleanup 失败同策）。
            if clear_backup(&backup, staged) {
                return Err(publish_error);
            }
            Err(CheckFault::RolledBackBackupLeftBehind.because(format!(
                "publication failed: {publish_error}; rollback succeeded but backup cleanup \
                 failed; backup preserved at {} — inspect and remove it manually before \
                 the next run",
                backup.display()
            )))
        }
        Err(failures) => Err(CheckFault::RollbackIncomplete.because(format!(
            "publication failed: {publish_error}; rollback incomplete ({failures}); backup preserved at {} (next run retries recovery)",
            backup.display()
        ))),
    }
}

/// 备份清理（成功路径与回滚成功分支共用）：**先吊销所有权标记**，再逐个
/// 删除备份内受管文件，再删完成标记与目录——清理一旦开始，备份条目就
/// 可能不再完整（前面的已删、后面的失败），「备份缺条目 ⟺ 运行前不
/// 存在」判据随之失真，自动恢复会把已恢复的旧文件误删；吊销后残留
/// 备份过不了恢复的所有权认证，fail-closed 交人工。吊销失败（非
/// NotFound）即短路：带标记的备份残留本就会让下次运行报歧义。
/// 受管文件删不动（典型如 Windows 临时文件锁）即短路返回 false，目录
/// 保留在原位，调用方报错指明位置。完成标记缺失视为已移除：备份阶段
/// 中途失败时它本就没写入，NotFound 不是清理失败（否则普通 rename
/// 失败会被叠加一条虚假的清理失败，并留下备份目录）。
fn clear_backup(backup: &Path, staged: &[(&'static str, &'static str)]) -> bool {
    match fs::remove_file(backup.join(BACKUP_OWNER_MARKER)) {
        Ok(()) => {}
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let mut ok = true;
    for name in managed_names(staged) {
        let path = backup.join(name);
        // 仅 NotFound 视为条目已缺席；EIO/EACCES 等按清理失败处理——误判
        // 缺席会继续删完成标记，一旦 remove_dir_all 因残留条目失败，无
        // 标记备份会让下次恢复误判崩溃形态（把旧文件 copy 回新交付集）。
        match path.symlink_metadata() {
            Ok(_) => {
                if fs::remove_file(&path).is_err() {
                    ok = false;
                }
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => ok = false,
        }
    }
    if !ok {
        return false;
    }
    let marker_removed = match fs::remove_file(backup.join(BACKUP_COMPLETE_MARKER)) {
        Ok(()) => true,
        Err(source) => source.kind() == std::io::ErrorKind::NotFound,
    };
    marker_removed && fs::remove_dir_all(backup).is_ok()
}

fn backup_dir(output_dir: &Path) -> PathBuf {
    let name = txn_name(output_dir);
    let parent = output_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    parent.join(format!(".backup-{}-{name}", std::process::id()))
}

fn swap_outputs(
    staging: &Path,
    output_dir: &Path,
    backup: &Path,
    staged: &[(&'static str, &'static str)],
    installed: &mut Vec<&'static str>,
) -> Result<()> {
    // 所有权标记先于一切 rename：残留备份目录据此认证（见
    // recover_interrupted_publish 的 fail-closed 分支）。
    fs::write(backup.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).map_err(|source| {
        Error::Io {
            path: backup.join(BACKUP_OWNER_MARKER),
            source,
        }
    })?;
    // 备份现存：交付名 ∪ 排除名。元数据错误不等于无旧文件：只有
    // NotFound 才跳过备份，EIO/EACCES 等 fail-closed——跳过备份后的
    // rename（Unix 覆盖语义）会无备份地吃掉旧交付物。
    for name in managed_names(staged) {
        let dest = output_dir.join(name);
        match dest.symlink_metadata() {
            Ok(_) => {
                fs::rename(&dest, backup.join(name)).map_err(|source| Error::Io {
                    path: dest.clone(),
                    source,
                })?;
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(Error::Io { path: dest, source }),
        }
    }
    // 备份阶段完成标记——装入开始前写入；崩溃恢复据此区分中断形态。
    fs::write(backup.join(BACKUP_COMPLETE_MARKER), b"").map_err(|source| Error::Io {
        path: backup.join(BACKUP_COMPLETE_MARKER),
        source,
    })?;
    // 移入新文件，记录实际装入成功的名字——回滚只删这些，不动未触及的旧文件。
    for (name, _) in staged {
        let from = staging.join(name);
        let to = output_dir.join(name);
        fs::rename(&from, &to).map_err(|source| Error::Io {
            path: from.clone(),
            source,
        })?;
        installed.push(name);
    }
    Ok(())
}

/// 受管文件名：交付名 ∪ 排除产物名（M2）。
fn managed_names(staged: &[(&'static str, &'static str)]) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = staged.iter().map(|(name, _)| *name).collect();
    for excluded in [
        NETWORK_LFCA_NAME,
        PROFILES_LFPS_NAME,
        STATIC_TAR_NAME,
        ROUTES_NAME,
        SURVEY_NAME,
    ] {
        if !names.contains(&excluded) {
            names.push(excluded);
        }
    }
    names
}

/// 受管交付物形态预检（#253）：交付契约只含常规文件。swap 备份的 rename
/// 保留 symlink 本体，而失败回滚的 copy 会穿透 symlink 在原位留下常规
/// 文件——「回滚成功」却归还了不同的产物集，甚至把 output_dir 之外的
/// 数据复制进交付集。发现 symlink/目录形态即 fail-closed 交人工处置，
/// 在任何 rename 之前执行（convert 入口与 publish 前各一次，覆盖
/// TOCTOU 窗口）。
fn ensure_regular_managed_artifacts(output_dir: &Path, managed: &[&'static str]) -> Result<()> {
    for name in managed {
        let path = output_dir.join(name);
        // 仅 NotFound 视为不存在（无可检对象）；EIO/EACCES 等 fail-closed
        // ——跳过预检会让非常规形态溜进 swap。
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(Error::Io { path, source }),
        };
        if !metadata.file_type().is_file() {
            return Err(CheckFault::ManagedOutputNotRegular.because(format!(
                "managed deliverable {} is not a regular file (symlink or directory) — refusing to publish; resolve it manually before re-running",
                path.display()
            )));
        }
    }
    Ok(())
}

/// 中断恢复：上次运行在 swap 中途被杀会留下 `.backup-<pid>-<name>` 残留。
/// 不变量：所有权标记先于一切 rename 写入，备份阶段逐文件先于一切装入，
/// 备份完成后才写完成标记——据此认证事务归属、区分两种崩溃形态并确定性
/// 恢复。无所有权标记的撞名目录不恢复、不删除，fail-closed 交人工（备份
/// 保留）；恢复失败或存在多个残留时同样 fail-closed。
fn recover_interrupted_publish(
    output_dir: &Path,
    staged: &[(&'static str, &'static str)],
) -> Result<()> {
    let stale = find_stale_backups(output_dir)?;
    if stale.is_empty() {
        return Ok(());
    }
    // 恢复目标目录可能尚不存在（上次运行在创建 output_dir 前就被杀）。
    fs::create_dir_all(output_dir).map_err(|source| Error::Io {
        path: output_dir.to_path_buf(),
        source,
    })?;
    if stale.len() > 1 {
        return Err(CheckFault::MultipleStaleBackups.because(format!(
            "multiple stale backup directories next to {}: {} — resolve manually before re-running",
            output_dir.display(),
            stale
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let backup = &stale[0];
    // 认证残留目录是本 converter 的事务：命名形态撞车的无关目录（可能
    // 装着无关内容）不恢复、不删除——恢复会 copy 撞名文件进 output，
    // 收尾的 remove_dir_all 更会删掉整个目录。fail-closed 交人工。
    let owner = backup.join(BACKUP_OWNER_MARKER);
    if fs::read(&owner)
        .map(|bytes| bytes != BACKUP_OWNER_MAGIC)
        .unwrap_or(true)
    {
        return Err(CheckFault::BackupUnowned.because(format!(
            "{} matches the backup naming pattern but carries no converter ownership marker — not touching it; inspect and remove it manually",
            backup.display()
        )));
    }
    // 备份条目是恢复的 copy 源：symlink 条目会被 copy 穿透——把 symlink
    // 目标（可能在 output_dir 之外）的字节作为常规文件写回交付集。发现
    // 即 fail-closed 交人工处置，不做静默恢复。
    for name in managed_names(staged) {
        let entry = backup.join(name);
        // 仅 NotFound 视为无条目；其他元数据错误 fail-closed——放行会让
        // 恢复的 copy 穿透可能的 symlink，把 output_dir 之外的字节写回
        // 交付集。
        let is_symlink = match entry.symlink_metadata() {
            Ok(metadata) => metadata.file_type().is_symlink(),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => false,
            Err(source) => {
                return Err(Error::Io {
                    path: entry.clone(),
                    source,
                });
            }
        };
        if is_symlink {
            return Err(CheckFault::BackupEntrySymlink.because(format!(
                "stale backup entry {} is a symlink; automatic recovery would follow it — inspect and resolve {} manually before re-running",
                entry.display(),
                backup.display()
            )));
        }
    }
    let marker = backup.join(BACKUP_COMPLETE_MARKER);
    // 元数据错误不等于标记缺失：仅 NotFound 按备份阶段中断处理；EIO/
    // EACCES 等 fail-closed（备份保留）——误判会把装入阶段中断当备份
    // 阶段中断恢复：已装入的新文件不清除，与恢复回来的旧文件混杂成
    // 不可回滚的现场，备份随后还会被删。
    let install_interrupted = match marker.symlink_metadata() {
        Ok(_) => true,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => false,
        Err(source) => {
            return Err(Error::Io {
                path: marker.clone(),
                source,
            });
        }
    };
    if install_interrupted {
        // 完成标记不记录交付模式。任一模式已完整落位时，无法区分装入末尾崩溃
        // 与成功后的清理失败。即使重试切换模式，也保留现场。
        let retry_is_diagnostic = staged.iter().any(|&(name, _)| name == SURVEY_NAME);
        if contains_all_outputs(output_dir, staged.iter().map(|&(name, _)| name))?
            || contains_all_outputs(output_dir, deliverable_names(!retry_is_diagnostic))?
        {
            return Err(CheckFault::BackupAmbiguous.because(format!(
                "stale backup {} coexists with a complete output set; cannot tell an interrupted publish from a failed cleanup — inspect and remove the backup manually",
                backup.display()
            )));
        }
        // 标记保证所有旧受管文件均已备份。恢复时检查两种模式的并集，
        // 有备份的归还旧字节，其余仍在 output 中的受管文件均来自中断的装入。
        restore_backup(output_dir, backup, staged, &managed_names(staged)).map_err(|failures| {
            CheckFault::PublishRecoveryIncomplete.because(format!(
                "recovery from interrupted publish incomplete ({failures}); backup preserved at {}",
                backup.display()
            ))
        })?;
    } else {
        // 中断于备份阶段：装入从未发生，只恢复备份内容，output_dir 里
        // 尚未备份的旧文件原样保留。
        restore_backup(output_dir, backup, staged, &[]).map_err(|failures| {
            CheckFault::BackupRecoveryIncomplete.because(format!(
                "recovery from interrupted backup incomplete ({failures}); backup preserved at {}",
                backup.display()
            ))
        })?;
    }
    let _ = fs::remove_file(&marker);
    fs::remove_dir_all(backup).map_err(|source| Error::Io {
        path: backup.clone(),
        source,
    })?;
    Ok(())
}

fn contains_all_outputs(
    output_dir: &Path,
    names: impl IntoIterator<Item = &'static str>,
) -> Result<bool> {
    for name in names {
        let path = output_dir.join(name);
        match path.symlink_metadata() {
            Ok(_) => {}
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(source) => return Err(Error::Io { path, source }),
        }
    }
    Ok(true)
}

/// 找 output_dir 旁的残留备份目录：`.backup-<纯数字 pid>-<name>`。
fn find_stale_backups(output_dir: &Path) -> Result<Vec<PathBuf>> {
    let name = txn_name(output_dir);
    let parent = output_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let suffix = format!("-{name}");
    let mut found = Vec::new();
    let entries = match fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(source) => {
            return Err(Error::Io {
                path: parent.clone(),
                source,
            });
        }
    };
    for entry in entries {
        let entry = entry.map_err(|source| Error::Io {
            path: parent.clone(),
            source,
        })?;
        // 类型检查错误不等于「非目录」：EIO 时静默跳过会让残留备份对
        // 恢复隐身——publish 直接在可能残缺的旧 output 上覆盖，残留
        // 备份之后还可能被恢复回新交付集。恢复路径 fail-closed。
        let is_dir = entry
            .file_type()
            .map(|kind| kind.is_dir())
            .map_err(|source| Error::Io {
                path: entry.path(),
                source,
            })?;
        if !is_dir {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if stale_dir_name_matches(&file_name, ".backup-", &suffix) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// 匹配 `.<前缀>-<纯数字 pid>-<name>` 形态的残留目录名。
fn stale_dir_name_matches(file_name: &str, prefix: &str, suffix: &str) -> bool {
    file_name
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()))
}

/// 清理残留 staging 目录（`.staging-<pid>-<name>`）：进程在 staging 创建
/// 后、publish 完成前被杀就会留下——内容是纯新产物副本（旧交付集的唯一
/// 副本在备份区，不在此处），删除安全。只删带所有权标记的目录：命名形态
/// 撞车的无关目录零触碰。尽力而为：删除失败留待下次运行重试，不阻塞本次
/// 转换。
fn remove_stale_staging(anchor: &Path) {
    let name = txn_name(anchor);
    let parent = anchor.parent().map(Path::to_path_buf).unwrap_or_default();
    let suffix = format!("-{name}");
    let Ok(entries) = fs::read_dir(&parent) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if !stale_dir_name_matches(&file_name, ".staging-", &suffix) {
            continue;
        }
        // 所有权认证：无标记的撞名目录不是本 converter 的 staging，不删。
        let path = entry.path();
        if fs::read(path.join(STAGING_OWNER_MARKER))
            .map(|bytes| bytes == STAGING_OWNER_MAGIC)
            .unwrap_or(false)
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// 失败恢复：备份区有的文件逐个**复制**回 output_dir（新文件若已落位先删）；
/// installed 名单（实际装入成功）里无备份对应物的文件删除。恢复用 copy
/// 而非 rename：备份条目在恢复提交（调用方删标记与目录）前不被消耗——
/// 恢复中途被杀/部分失败时备份仍完整，重试幂等，「备份缺条目 ⟺ 运行前
/// 不存在」的 installed 判据因此恒成立（move 语义下已归还的旧文件会被
/// 下次恢复误判为新装入而删除）。任一文件恢复失败即收集进 Err——调用方
/// 据此保留备份目录（旧交付集唯一副本在其中），不再无条件清理。
fn restore_backup(
    output_dir: &Path,
    backup: &Path,
    staged: &[(&'static str, &'static str)],
    installed: &[&'static str],
) -> std::result::Result<(), String> {
    let mut failures: Vec<String> = Vec::new();
    for name in managed_names(staged) {
        let from = backup.join(name);
        let to = output_dir.join(name);
        // 元数据错误不等于条目缺失：只有 NotFound 才按「无备份条目」走
        // installed 分支；EIO/EACCES 等按恢复失败处理（备份保留）——否则
        // 会删掉已装入的新文件却从不恢复旧文件，收尾 clear_backup 把旧
        // 交付集的唯一副本清掉。
        let backed_up = match from.symlink_metadata() {
            Ok(_) => true,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => false,
            Err(source) => {
                failures.push(format!("inspect {}: {source}", from.display()));
                continue;
            }
        };
        if backed_up {
            // 旧文件：新文件若已落位先删，再从备份恢复。
            if let Err(source) = fs::remove_file(&to)
                && source.kind() != std::io::ErrorKind::NotFound
            {
                failures.push(format!("remove {}: {source}", to.display()));
                continue;
            }
            if let Err(source) = fs::copy(&from, &to) {
                failures.push(format!("restore {}: {source}", to.display()));
            }
        } else if installed.contains(&name) {
            // #253 V1：本次新装入、运行前不存在的文件——失败路径必须删除，
            // 保证错误返回时 output_dir 完全回到运行前状态。判据是实际装入
            // 名单而非 staged 名单：备份阶段中途失败时，尚未轮到的文件无
            // 备份条目却还带着运行前的旧文件，误删会丢掉旧交付集。
            // to 的元数据错误同样不等于「已不存在」：查不动必须记失败。
            match to.symlink_metadata() {
                Ok(_) => {
                    if let Err(source) = fs::remove_file(&to) {
                        failures.push(format!("remove installed {}: {source}", to.display()));
                    }
                }
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    failures.push(format!("inspect installed {}: {source}", to.display()));
                }
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// 由已验证 source 集构建确定性 source tar（#253 T3：返回类型级绑定的
/// `VerifiedSourceTar`——provenance 的 pinned source 断言只接受验证路径产物）。
pub(crate) fn build_source_tar(
    verified: &VerifiedSourceSet,
) -> Result<crate::output::provenance::VerifiedSourceTar> {
    let mut members = Vec::with_capacity(PINNED_SOURCE_FILES.len() + 2);
    for pinned in PINNED_SOURCE_FILES {
        // read_verified 在消费时重哈希与验证记录比对（#253 C2）：
        // 验证后、打包前被换的字节在此 fail-closed，不会静默进入 lust-source.tar。
        let contents = read_verified(verified, pinned.relative_path)?.into_bytes();
        members.push(TarMember {
            path: pinned.relative_path.to_owned(),
            contents,
        });
    }
    // LICENSE.md is already in PINNED_SOURCE_FILES; still add ODbL + NOTICE.
    members.push(TarMember {
        path: ODBL_NAME.to_owned(),
        contents: embedded_odbl_bytes().to_vec(),
    });
    members.push(TarMember {
        path: NOTICE_NAME.to_owned(),
        contents: embedded_notice_bytes().to_vec(),
    });
    let bytes = write_deterministic_ustar(&members)?;
    Ok(crate::output::provenance::VerifiedSourceTar { bytes })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// 构建期 workspace `Cargo.lock` 字节。`include_bytes!` 让 cargo 把它计入
/// 重编译依赖：lockfile 一变二进制即重建，provenance 认证的依赖集合与产出
/// 该二进制的构建永远一致（二进制脱离源码树运行也不漂移）。
const CARGO_LOCK_BYTES: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"));

/// 构建期内嵌的仓库根 `rust-toolchain.toml`：rustup 在任何 checkout 副本内
/// 强制其 channel——记录该 pin 即记录实际构建工具链（仓库 wire 审计禁
/// build 脚本，`rustc --version` 的构建期捕获不在选项内）。
const RUST_TOOLCHAIN_TOML: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../rust-toolchain.toml"
));

/// 内嵌 pin 文件的 `toolchain.channel`（provenance 的 rust_version 唯一
/// 来源）。文件由本仓库维护且格式固定；解析失败 fail-closed，不退回任何
/// 声明值。
fn pinned_rust_toolchain_channel() -> Result<&'static str> {
    RUST_TOOLCHAIN_TOML
        .lines()
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix("channel")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
                .and_then(|value| value.trim().strip_prefix('"'))
                .and_then(|value| value.strip_suffix('"'))
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ConfigFault::ToolchainChannelMissing.into())
}

/// 记录的 converter commit 锚定源码 checkout 的实时 HEAD：config/env 的
/// 透传值只作校验——笔误/陈旧/伪造 SHA 与 HEAD 不符即 fail-closed；缺省
/// 时直接记录 HEAD。checkout 不可解析同样 fail-closed（构建身份不能确立
/// 时不产出 provenance）。（wire 审计禁 build 脚本，构建期嵌入 commit
/// 不在选项内；HEAD 解析与 LuST 来源校验共用 `checkout_revision`。）
fn resolve_converter_commit(config: &LustConverterConfig) -> Result<String> {
    let converter_checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let head = crate::source::verify::checkout_revision(&converter_checkout)?;
    let supplied = config
        .converter_commit
        .as_ref()
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| {
            std::env::var("LANEFLOW_CONVERTER_COMMIT")
                .ok()
                .filter(|value| !value.is_empty())
        });
    if let Some(supplied) = supplied
        && !supplied.eq_ignore_ascii_case(&head)
    {
        return Err(ConfigFault::CommitMismatch { supplied, head }.into());
    }
    Ok(head)
}

/// 清单用长度和 SHA-256 标识诊断清单，或配对可执行的 LFCA、LFPS 和路线目录。
pub(crate) fn build_manifest_toml(
    artifacts: &crate::convert::topology::StaticConversionArtifacts,
    diagnostic: bool,
) -> Result<Vec<u8>> {
    let counts = &artifacts.topology.counts;
    let mut files = BTreeMap::new();
    let mut insert = |name: &str, bytes: &[u8]| {
        files.insert(
            name.to_owned(),
            ManifestFileDigest {
                bytes: u64::try_from(bytes.len()).expect("artifact size fits u64"),
                sha256: sha256_digest(bytes),
            },
        );
    };
    if diagnostic {
        insert(
            SURVEY_NAME,
            artifacts
                .topology
                .infeasibility_report
                .as_ref()
                .expect("diagnostic mode delivers the survey")
                .rendered
                .as_bytes(),
        );
    } else {
        insert(NETWORK_LFCA_NAME, &artifacts.topology.network_lfca);
        insert(PROFILES_LFPS_NAME, &artifacts.topology.profiles_lfps);
    }
    if let Some(routes_toml) = &artifacts.routes_toml {
        insert(ROUTES_NAME, routes_toml);
    }
    let manifest = ManifestToml {
        manifest_version: 1,
        generator: "laneflow-lust-converter",
        fixed_step_ms: DEFAULT_FIXED_DELTA_MS,
        counts: ManifestCounts {
            lane_edges: counts.lane_edges,
            junctions: counts.junctions,
            movements: counts.movements,
            maneuver_paths: counts.maneuver_paths,
            vehicle_profiles: counts.vehicle_profiles,
            signal_controllers: counts.signal_controllers,
            signal_groups: counts.signal_groups,
            stop_lines: counts.stop_lines,
            maneuver_gates: counts.maneuver_gates,
            routes: artifacts.route_count as u64,
            population_records: artifacts.population_record_count as u64,
            parking_registry_empty: counts.parking_registry_empty,
        },
        files,
    };
    let text = toml::to_string_pretty(&manifest).map_err(|source| Error::TomlSerialize {
        document: "manifest.toml",
        source,
    })?;
    Ok(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        BACKUP_COMPLETE_MARKER, BACKUP_OWNER_MAGIC, BACKUP_OWNER_MARKER, CARGO_LOCK_BYTES,
        MANIFEST_NAME, REPORT_NAME, RUST_TOOLCHAIN_TOML, STAGING_OWNER_MAGIC, STAGING_OWNER_MARKER,
        SURVEY_NAME, acquire_output_lock, backup_dir, convert_with_config, create_dir_exclusive,
        pinned_rust_toolchain_channel, publish_outputs, remove_stale_staging,
        resolve_converter_commit, restore_backup, semantic_config, swap_outputs, txn_name,
    };
    #[cfg(unix)]
    use super::{output_anchor, staging_dir, write_staging_owner_marker};
    use crate::{CheckFault, ConfigFault, Error};

    #[test]
    fn publish_outputs_replaces_files_and_clears_excluded() {
        // #253 T2：publish 先清排除产物，再逐文件替换——staging 内容进
        // output_dir，stale 排除产物被清除。
        let root = std::env::temp_dir().join(format!("lust-publish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join("manifest.toml"), b"old-manifest").expect("old");
        std::fs::write(output.join("network.lfca"), b"stale").expect("stale");
        std::fs::write(output.join(super::PROFILES_LFPS_NAME), b"stale").expect("stale");
        std::fs::write(staging.join("manifest.toml"), b"new-manifest").expect("new");
        std::fs::write(staging.join("issue253-infeasible-survey.md"), b"survey").expect("sv");

        publish_outputs(
            &staging,
            &output,
            &[(MANIFEST_NAME, MANIFEST_NAME), (SURVEY_NAME, SURVEY_NAME)],
        )
        .expect("publish");

        assert_eq!(
            std::fs::read(output.join("manifest.toml")).expect("read"),
            b"new-manifest"
        );
        assert!(output.join("issue253-infeasible-survey.md").exists());
        assert!(!output.join("network.lfca").exists(), "排除产物已清除");
        assert!(!output.join(super::PROFILES_LFPS_NAME).exists());
        std::fs::write(staging.join("network.lfca"), b"new network").unwrap();
        std::fs::write(staging.join(super::PROFILES_LFPS_NAME), b"new profiles").unwrap();
        let executable = &[
            (super::NETWORK_LFCA_NAME, super::NETWORK_LFCA_NAME),
            (super::PROFILES_LFPS_NAME, super::PROFILES_LFPS_NAME),
            (MANIFEST_NAME, MANIFEST_NAME),
        ];
        assert!(publish_outputs(&staging, &output, executable).is_err());
        assert_eq!(std::fs::read(output.join(SURVEY_NAME)).unwrap(), b"survey");
        std::fs::write(staging.join("network.lfca"), b"new network").unwrap();
        std::fs::write(staging.join(super::PROFILES_LFPS_NAME), b"new profiles").unwrap();
        std::fs::write(staging.join(MANIFEST_NAME), b"executable").unwrap();
        publish_outputs(&staging, &output, executable).unwrap();
        assert!(!output.join(SURVEY_NAME).exists());
        assert_eq!(
            std::fs::read(output.join(super::NETWORK_LFCA_NAME)).unwrap(),
            b"new network"
        );
        assert_eq!(
            std::fs::read(output.join(super::PROFILES_LFPS_NAME)).unwrap(),
            b"new profiles"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_outputs_failure_removes_newly_installed_files() {
        // #253 V1：失败路径须删除「本次新装入、运行前不存在」的文件——
        // output_dir 完全回到运行前状态。
        let root =
            std::env::temp_dir().join(format!("lust-publish-newfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join("manifest.toml"), b"old-manifest").expect("old");
        // report.json 是**新交付**（运行前不存在）；staging 缺 survey 文件——
        // 失败确定发生在移入阶段（manifest 与 report.json 已装入），不依赖
        // Windows 目录 rename 语义。
        std::fs::write(staging.join("manifest.toml"), b"new-manifest").expect("new");
        std::fs::write(staging.join("report.json"), b"new-report").expect("new report");

        let result = publish_outputs(
            &staging,
            &output,
            &[
                (MANIFEST_NAME, MANIFEST_NAME),
                (REPORT_NAME, REPORT_NAME),
                (SURVEY_NAME, SURVEY_NAME),
            ],
        );
        assert!(result.is_err());
        assert!(
            !output.join("report.json").exists(),
            "新装入的文件在失败路径必须被删除"
        );
        assert_eq!(
            std::fs::read(output.join("manifest.toml")).expect("read"),
            b"old-manifest"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_outputs_failure_restores_original_set() {
        // #253 U2 事务式：中途失败从备份区恢复旧集合——manifest 回到旧内容，
        // survey 旧文件未被新文件替换，排除产物（network.lfca）原样恢复。
        let root = std::env::temp_dir().join(format!("lust-publish-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join("manifest.toml"), b"old-manifest").expect("old");
        std::fs::write(output.join("network.lfca"), b"stale-lfca").expect("stale");
        std::fs::write(output.join(SURVEY_NAME), b"old-survey").expect("old survey");
        // staging 只写 manifest——装入阶段在 survey 上缺源文件失败，触发恢复。
        std::fs::write(staging.join("manifest.toml"), b"new-manifest").expect("new");

        let result = publish_outputs(
            &staging,
            &output,
            &[(MANIFEST_NAME, MANIFEST_NAME), (SURVEY_NAME, SURVEY_NAME)],
        );
        assert!(result.is_err(), "replace 失败必须 fail-closed");
        assert_eq!(
            std::fs::read(output.join("manifest.toml")).expect("read"),
            b"old-manifest",
            "已移入的新文件必须被恢复为旧内容"
        );
        assert_eq!(
            std::fs::read(output.join("network.lfca")).expect("read"),
            b"stale-lfca",
            "排除产物在失败路径也必须恢复"
        );
        assert_eq!(
            std::fs::read(output.join(SURVEY_NAME)).expect("read"),
            b"old-survey",
            "未轮到的旧文件必须原样恢复"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_failure_mid_backup_keeps_untouched_files() {
        // 备份阶段中途失败：尚未轮到的文件无备份条目却仍带着运行前的旧
        // 文件——回滚不得把它当新装入文件删除（判据是实际装入名单，而非
        // staged 名单）。publish 层的同类注入现在会先经过中断恢复，因此
        // 本测试直接驱动 swap_outputs/restore_backup。
        //
        // manifest 的备份目标放**目录**占位：rename 文件到已存在目录在
        // 所有平台确定性失败，备份循环在第一个名字就中断。占位目录是注入
        // 产物——真实备份中断不会留下这种条目（交付物均为常规文件），且
        // copy 语义的恢复无法归还目录——驱动 restore 前清掉它，只留真实
        // 中断现场（备份区为空）。本测试的断言只针对未触及的 report。
        let root =
            std::env::temp_dir().join(format!("lust-swap-backup-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        let backup = root.join("backup");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&backup).expect("backup");
        std::fs::write(output.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(output.join(REPORT_NAME), b"old-report").expect("old report");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");
        std::fs::write(staging.join(REPORT_NAME), b"new-report").expect("new report");
        std::fs::create_dir_all(backup.join(MANIFEST_NAME)).expect("squat");

        let staged = [(MANIFEST_NAME, MANIFEST_NAME), (REPORT_NAME, REPORT_NAME)];
        let mut installed = Vec::new();
        let result = swap_outputs(&staging, &output, &backup, &staged, &mut installed);
        assert!(result.is_err(), "备份阶段失败必须 fail-closed");
        assert!(installed.is_empty(), "移入阶段未发生");
        std::fs::remove_dir_all(backup.join(MANIFEST_NAME)).expect("clear squat");
        restore_backup(&output, &backup, &staged, &installed).expect("restore");

        assert_eq!(
            std::fs::read(output.join(REPORT_NAME)).expect("read"),
            b"old-report",
            "备份阶段未触及的旧文件不得被回滚删除"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recovery_preserves_the_previous_delivery_across_mode_changes() {
        for interrupted_diagnostic in [false, true] {
            for complete in [false, true] {
                let root = std::env::temp_dir().join(format!(
                    "lust-cross-mode-{}-{interrupted_diagnostic}-{complete}",
                    std::process::id()
                ));
                let output = root.join("out");
                let backup = backup_dir(&output);
                std::fs::create_dir_all(&output).unwrap();
                std::fs::create_dir_all(&backup).unwrap();
                std::fs::write(backup.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).unwrap();
                std::fs::write(backup.join(BACKUP_COMPLETE_MARKER), b"").unwrap();
                let original = super::deliverable_names(!interrupted_diagnostic);
                for name in &original {
                    std::fs::write(backup.join(name), b"previous").unwrap();
                }
                let interrupted = super::deliverable_names(interrupted_diagnostic);
                let exclusive = if interrupted_diagnostic {
                    SURVEY_NAME
                } else {
                    super::NETWORK_LFCA_NAME
                };
                for name in &interrupted {
                    if complete || *name == exclusive {
                        std::fs::write(output.join(name), b"new").unwrap();
                    }
                }
                let retry: Vec<_> = original.iter().map(|&name| (name, name)).collect();
                let result = super::recover_interrupted_publish(&output, &retry);
                if complete {
                    assert_eq!(
                        result.unwrap_err().check_fault(),
                        Some((CheckFault::BackupAmbiguous, vec![]))
                    );
                    assert!(backup.join(BACKUP_OWNER_MARKER).exists());
                    assert_eq!(std::fs::read(output.join(exclusive)).unwrap(), b"new");
                } else {
                    result.unwrap();
                    assert!(!output.join(exclusive).exists());
                    for name in &original {
                        assert_eq!(std::fs::read(output.join(name)).unwrap(), b"previous");
                    }
                    assert!(!backup.exists());
                }
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[test]
    fn publish_outputs_recovers_crash_during_install() {
        // 装入阶段中断（残留备份有标记）：恢复旧集并删除新装入文件，
        // 随后本次 publish 正常完成、残留备份被清理。
        let root =
            std::env::temp_dir().join(format!("lust-publish-crash-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        // 上次运行崩溃现场：旧 manifest 与排除产物在备份区（带标记），
        // output 里只有装入一半的新 report。
        let stale = backup_dir(&output);
        std::fs::create_dir_all(&stale).expect("stale");
        std::fs::write(stale.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        std::fs::write(stale.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(stale.join("network.lfca"), b"stale-lfca").expect("lfca");
        std::fs::write(stale.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");
        std::fs::write(output.join(REPORT_NAME), b"crashed-report").expect("crashed");
        // 本次运行的新交付。
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");
        std::fs::write(staging.join(REPORT_NAME), b"new-report").expect("new report");

        publish_outputs(
            &staging,
            &output,
            &[(MANIFEST_NAME, MANIFEST_NAME), (REPORT_NAME, REPORT_NAME)],
        )
        .expect("publish");

        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"new-manifest"
        );
        assert_eq!(
            std::fs::read(output.join(REPORT_NAME)).expect("read"),
            b"new-report"
        );
        assert!(!output.join("network.lfca").exists(), "排除产物已清除");
        assert!(!stale.exists(), "残留备份目录已清理");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_outputs_recovers_crash_during_backup_without_touching_old_files() {
        // 备份阶段中断（残留备份无标记）：只恢复备份内容，output_dir 里
        // 未备份的旧文件原样保留——即便本次 publish 随后失败回滚，旧
        // 文件也不丢。
        let root =
            std::env::temp_dir().join(format!("lust-publish-crash-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        // 崩溃现场：旧 manifest 已进备份区（无标记），旧 report
        // 还没轮到备份、留在 output。
        let stale = backup_dir(&output);
        std::fs::create_dir_all(&stale).expect("stale");
        std::fs::write(stale.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        std::fs::write(stale.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(output.join(REPORT_NAME), b"old-report").expect("old report");
        // 本次运行只 stage manifest——装入 report 时失败，走回滚。
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");

        let result = publish_outputs(
            &staging,
            &output,
            &[(MANIFEST_NAME, MANIFEST_NAME), (REPORT_NAME, REPORT_NAME)],
        );
        assert!(result.is_err());
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "恢复 + 回滚后 manifest 必须回到旧内容"
        );
        assert_eq!(
            std::fs::read(output.join(REPORT_NAME)).expect("read"),
            b"old-report",
            "备份阶段中断时未备份的旧文件不得被动到"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_outputs_fails_closed_on_multiple_stale_backups() {
        // 多个残留备份目录：状态歧义，fail-closed 交人工，output 不动。
        let root =
            std::env::temp_dir().join(format!("lust-publish-multistale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join("manifest.toml"), b"old-manifest").expect("old");
        std::fs::write(staging.join("manifest.toml"), b"new-manifest").expect("new");
        let first = root.join(".backup-99999991-out");
        let second = root.join(".backup-99999992-out");
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        std::fs::write(first.join("manifest.toml"), b"older").expect("older");

        let result = publish_outputs(&staging, &output, &[(MANIFEST_NAME, MANIFEST_NAME)]);
        let message = match result {
            Err(Error::Validation {
                fault: CheckFault::MultipleStaleBackups,
                message,
                ..
            }) => message,
            other => panic!("expected validation error, got {other:?}"),
        };
        assert!(message.contains(".backup-99999991-out"), "{message}");
        assert!(message.contains(".backup-99999992-out"), "{message}");
        assert_eq!(
            std::fs::read(output.join("manifest.toml")).expect("read"),
            b"old-manifest",
            "歧义状态下 output 必须原样保留"
        );
        assert!(first.exists() && second.exists(), "残留目录保留待人工处理");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_outputs_fails_closed_on_ambiguous_stale_backup() {
        // 残留备份有标记但 output 交付集完整：无法区分「装入末尾崩溃」
        // 与「成功后清理失败」——fail-closed，绝不静默回滚可能成功的交付。
        let root =
            std::env::temp_dir().join(format!("lust-publish-ambiguous-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join("manifest.toml"), b"current-manifest").expect("current");
        std::fs::write(staging.join("manifest.toml"), b"new-manifest").expect("new");
        let stale = backup_dir(&output);
        std::fs::create_dir_all(&stale).expect("stale");
        std::fs::write(stale.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        std::fs::write(stale.join("manifest.toml"), b"previous-manifest").expect("prev");
        std::fs::write(stale.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");

        let result = publish_outputs(&staging, &output, &[(MANIFEST_NAME, MANIFEST_NAME)]);
        let error = result.expect_err("publication must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::BackupAmbiguous, vec![])),
            "{error}"
        );
        assert_eq!(
            std::fs::read(output.join("manifest.toml")).expect("read"),
            b"current-manifest",
            "歧义状态下 output 必须原样保留，不得回滚"
        );
        assert!(stale.join("manifest.toml").exists(), "备份保留待人工检查");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_rejects_unauthenticated_backup_dir() {
        // #253：命名形态撞车的无关目录（无所有权标记）不是本 converter 的
        // 事务——不恢复、不删除，fail-closed 交人工；无关内容零触碰（否则
        // 恢复会 copy 撞名文件进 output，收尾的 remove_dir_all 更会删掉
        // 整个无关目录）。
        let root = std::env::temp_dir().join(format!("lust-unauth-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");
        let foreign = root.join(".backup-99999994-out");
        std::fs::create_dir_all(&foreign).expect("foreign");
        std::fs::write(foreign.join(MANIFEST_NAME), b"foreign-manifest").expect("foreign file");
        std::fs::write(foreign.join("unrelated.txt"), b"keep me").expect("unrelated");

        let error = publish_outputs(&staging, &output, &[(MANIFEST_NAME, MANIFEST_NAME)])
            .expect_err("unauthenticated backup dir must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::BackupUnowned, vec![])),
            "{error}"
        );
        assert_eq!(
            std::fs::read(foreign.join("unrelated.txt")).expect("read"),
            b"keep me",
            "无关目录内容零触碰"
        );
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "output 原样保留"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_outputs_preserves_backup_when_rollback_fails() {
        // 回滚自身失败（新装入文件被占用等）：备份必须保留——它是旧交付
        // 集的唯一副本；错误信息指明备份位置。
        let root =
            std::env::temp_dir().join(format!("lust-publish-rollback-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join("manifest.toml"), b"old-manifest").expect("old");
        // staging 里 manifest.toml 是**目录**：装入成功（rename 目录），
        // 但回滚时 remove_file 对目录失败 → 恢复不完整。survey 缺 staging
        // 文件 → 装入阶段在 manifest 之后失败。
        std::fs::create_dir(staging.join("manifest.toml")).expect("dir");

        let result = publish_outputs(
            &staging,
            &output,
            &[(MANIFEST_NAME, MANIFEST_NAME), (SURVEY_NAME, SURVEY_NAME)],
        );
        let error = result.expect_err("publication must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::RollbackIncomplete, vec![])),
            "{error}"
        );
        let backup = backup_dir(&output);
        assert_eq!(
            std::fs::read(backup.join("manifest.toml")).expect("read"),
            b"old-manifest",
            "旧交付集的唯一副本必须保留在备份区"
        );
        assert!(
            output.join("manifest.toml").is_dir(),
            "回滚失败的现场不被破坏"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_rollback_preserves_backup_entries_for_retry() {
        // 回滚恢复用 copy 而非 rename：备份条目在恢复提交（调用方删标记
        // 与目录）前不被消耗。场景：回滚中途失败（manifest 无法归还），
        // 但 report 已先成功归还——move 语义下 report 的备份条目被消耗，
        // 下次重试恢复时「备份缺条目 ⟺ 运行前不存在」判据失效，会把
        // output 里已归还的旧 report 误判为新装入文件删除，旧交付集丢
        // 文件。copy 语义下两条备份条目都完整保留，重试幂等。
        let root = std::env::temp_dir().join(format!("lust-rollback-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(output.join(REPORT_NAME), b"old-report").expect("old report");
        // staging 里 manifest.toml 是**目录**：装入成功（rename 目录），
        // 但回滚时 remove_file 对目录失败 → 恢复不完整。report 缺 staging
        // 文件 → 装入阶段在 manifest 之后失败，触发回滚。staged 顺序
        // manifest 在前：回滚先撞到失败的 manifest，report 随后成功归还。
        std::fs::create_dir(staging.join(MANIFEST_NAME)).expect("dir");

        let result = publish_outputs(
            &staging,
            &output,
            &[(MANIFEST_NAME, MANIFEST_NAME), (REPORT_NAME, REPORT_NAME)],
        );
        let error = result.expect_err("publication must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::RollbackIncomplete, vec![])),
            "{error}"
        );

        let backup = backup_dir(&output);
        assert_eq!(
            std::fs::read(backup.join(REPORT_NAME)).expect("read"),
            b"old-report",
            "已成功归还的备份条目不得被消耗——重试恢复还要用它"
        );
        assert_eq!(
            std::fs::read(backup.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "未能归还的备份条目必须保留"
        );
        assert_eq!(
            std::fs::read(output.join(REPORT_NAME)).expect("read"),
            b"old-report",
            "output 里的旧 report 已归还"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn convert_recovers_interrupted_publish_before_source_verification() {
        // 中断恢复先于一切可失败操作：上次运行在 swap 中途被杀（残留带
        // 标记的备份），本次即便 source 验证就失败、根本到不了 publish，
        // output_dir 的旧交付集也已先恢复。
        let root =
            std::env::temp_dir().join(format!("lust-convert-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        std::fs::create_dir_all(&output).expect("output");
        // 崩溃现场：旧 manifest 在备份区（带标记），output 里只有装入
        // 一半的新 report。
        let stale = backup_dir(&output);
        std::fs::create_dir_all(&stale).expect("stale");
        std::fs::write(stale.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        std::fs::write(stale.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(stale.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");
        std::fs::write(output.join(REPORT_NAME), b"crashed-report").expect("crashed");

        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("E:/nonexistent-lust"),
            output_dir: output.clone(),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let toml = format!(
            "source_dir = 'E:/nonexistent-lust'\noutput_dir = '{}'\n",
            output.display()
        );
        let result = convert_with_config(&config, toml.as_bytes());
        assert!(
            matches!(result, Err(Error::MissingSourceFile { .. })),
            "source 验证失败: {result:?}"
        );
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "恢复必须发生在 source 验证之前"
        );
        assert!(
            !output.join(REPORT_NAME).exists(),
            "装入一半的新文件已被恢复删除"
        );
        assert!(!stale.exists(), "残留备份目录已清理");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diagnostic_semantic_config_omits_static_bundle_url() {
        // 诊断模式不交付 static bundle：即便配置了 URL 也须排除在语义摘要
        // 之外（未发射资产的 URL 不得参与 configDigest）；fail-fast 模式保留。
        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("unused"),
            output_dir: PathBuf::from("unused"),
            converter_commit: None,
            source_bundle_url: Some("https://example.invalid/source.tar".to_owned()),
            static_bundle_url: Some("https://example.invalid/static.tar".to_owned()),
        };
        let diagnostic = semantic_config(&config, true);
        assert_eq!(diagnostic.static_bundle_url, None);
        assert_eq!(
            diagnostic.source_bundle_url.as_deref(),
            Some("https://example.invalid/source.tar")
        );
        let fail_fast = semantic_config(&config, false);
        assert_eq!(
            fail_fast.static_bundle_url.as_deref(),
            Some("https://example.invalid/static.tar")
        );
    }

    #[test]
    fn convert_fail_closed_when_output_lock_held() {
        // 另一进程（此处以同进程第二个句柄模拟）持有 output 锁时，
        // convert 在恢复/验证之前 fail-closed。
        let root = std::env::temp_dir().join(format!("lust-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        std::fs::create_dir_all(&output).expect("output");
        let guard = acquire_output_lock(&output).expect("first lock");

        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("E:/nonexistent-lust"),
            output_dir: output.clone(),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let toml = format!(
            "source_dir = 'E:/nonexistent-lust'\noutput_dir = '{}'\n",
            output.display()
        );
        let result = convert_with_config(&config, toml.as_bytes());
        assert!(
            matches!(
                &result,
                Err(Error::Validation {
                    fault: CheckFault::OutputLocked,
                    ..
                })
            ),
            "持锁冲突必须 fail-closed: {result:?}"
        );
        drop(guard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_rejects_non_regular_managed_artifact() {
        // #253：受管交付物是目录（非常规文件）时 publish 在任何 rename
        // 之前 fail-closed——swap 的 rename 备份与 copy 回滚对非常规形态
        // 会归还不同的产物集。output 原样保留，备份区不创建。
        let root = std::env::temp_dir().join(format!("lust-nonregular-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(output.join(MANIFEST_NAME)).expect("dir as old artifact");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("staged");
        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];

        let error = publish_outputs(&staging, &output, &staged)
            .expect_err("non-regular artifact must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::ManagedOutputNotRegular, vec![])),
            "{error}"
        );
        assert!(output.join(MANIFEST_NAME).is_dir(), "原现场不被破坏");
        assert!(
            !backup_dir(&output).exists(),
            "任何 rename 之前拒绝——备份区不创建"
        );
        assert!(staging.join(MANIFEST_NAME).exists(), "staging 内容未被消耗");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn publish_fails_closed_on_artifact_metadata_error() {
        // 形态预检的元数据错误（EACCES 注入 EIO 同类）不等于「无受管
        // 产物」：fail-closed 于任何 rename 之前，不进入 swap。
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("lust-artifact-metaerr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(output.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o000))
            .expect("seal output");

        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];
        let error = publish_outputs(&staging, &output, &staged)
            .expect_err("artifact metadata error must fail closed");
        assert!(matches!(&error, Error::Io { .. }), "{error:?}");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o755))
            .expect("unseal output");
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "旧交付物原样保留"
        );
        assert!(!backup_dir(&output).exists(), "任何 rename 之前拒绝");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_backup_reports_failure_for_directory_entry() {
        // 清理失败契约：备份内受管名是目录时 remove_file 必败，clear_backup
        // 返回 false（调用方保留备份并报错指明位置），备份内容保留。
        let root = std::env::temp_dir().join(format!("lust-clear-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let backup = root.join("backup");
        std::fs::create_dir_all(backup.join(MANIFEST_NAME)).expect("dir entry");
        std::fs::write(backup.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");
        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];

        assert!(!super::clear_backup(&backup, &staged));
        assert!(
            backup.join(BACKUP_COMPLETE_MARKER).exists(),
            "清理失败时备份保留"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_backup_tolerates_missing_complete_marker() {
        // 备份阶段中途失败时完成标记本就没写入——回滚成功后的清理不得把
        // NotFound 误报为清理失败（否则普通 rename 失败被叠加一条虚假的
        // 清理失败，并留下备份目录）。缺失视为已移除。
        let root = std::env::temp_dir().join(format!("lust-clear-nomarker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let backup = root.join("backup");
        std::fs::create_dir_all(&backup).expect("backup");
        std::fs::write(backup.join(MANIFEST_NAME), b"old-manifest").expect("entry");
        std::fs::write(backup.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];

        assert!(
            super::clear_backup(&backup, &staged),
            "无完成标记的备份应可正常清理"
        );
        assert!(!backup.exists(), "清理后备份目录不存在");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn clear_backup_retains_complete_marker_on_metadata_error() {
        // 备份条目的元数据错误（EACCES 注入 EIO 同类）不等于条目已缺席：
        // 必须按清理失败短路——完成标记保留，备份形态对下次恢复不失真。
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("lust-clear-metaerr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let backup = root.join("backup");
        std::fs::create_dir_all(&backup).expect("backup");
        std::fs::write(backup.join(MANIFEST_NAME), b"old-manifest").expect("entry");
        std::fs::write(backup.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o000))
            .expect("seal backup");

        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];
        assert!(
            !super::clear_backup(&backup, &staged),
            "元数据错误必须按清理失败处理"
        );
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o755))
            .expect("unseal backup");
        assert!(
            backup.join(BACKUP_COMPLETE_MARKER).exists(),
            "完成标记必须保留"
        );
        assert_eq!(
            std::fs::read(backup.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "备份条目零触碰"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_backup_revokes_ownership_before_entry_removal() {
        // 清理即吊销所有权：清理中途失败（目录条目让 remove_file 必败）时，
        // 所有权标记必须已被删除——残留备份过不了恢复的所有权认证，自动
        // 恢复 fail-closed 交人工；完成标记保留、已删条目不恢复（部分清理
        // 现场如实保留）。
        let root = std::env::temp_dir().join(format!("lust-clear-revoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let backup = root.join("backup");
        std::fs::create_dir_all(backup.join(REPORT_NAME)).expect("dir entry");
        std::fs::write(backup.join(MANIFEST_NAME), b"old-manifest").expect("entry");
        std::fs::write(backup.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        std::fs::write(backup.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");
        let staged = [(MANIFEST_NAME, MANIFEST_NAME), (REPORT_NAME, REPORT_NAME)];

        assert!(!super::clear_backup(&backup, &staged));
        assert!(
            !backup.join(BACKUP_OWNER_MARKER).exists(),
            "清理失败前所有权标记必须已吊销"
        );
        assert!(
            backup.join(BACKUP_COMPLETE_MARKER).exists(),
            "清理失败时完成标记保留"
        );
        assert!(
            !backup.join(MANIFEST_NAME).exists(),
            "已删条目不恢复（部分清理现场如实保留）"
        );
        assert!(backup.join(REPORT_NAME).exists(), "删不动的条目保留在原位");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_staging_dirs_are_removed() {
        // 崩溃遗留的 staging 目录（纯新产物副本）被清理——只认带所有权
        // 标记的目录；无标记的撞名目录（可能是无关产物）、非数字 pid 段
        // 与无关目录一律不动。
        let root = std::env::temp_dir().join(format!("lust-stale-staging-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        std::fs::create_dir_all(&output).expect("output");
        let stale = root.join(".staging-99999993-out");
        std::fs::create_dir_all(&stale).expect("stale");
        std::fs::write(stale.join(STAGING_OWNER_MARKER), STAGING_OWNER_MAGIC).expect("owner");
        std::fs::write(stale.join("manifest.toml"), b"staged").expect("write");
        let foreign = root.join(".staging-99999995-out");
        std::fs::create_dir_all(&foreign).expect("foreign");
        std::fs::write(foreign.join("unrelated.txt"), b"keep me").expect("unrelated");
        let non_numeric = root.join(".staging-abc-out");
        std::fs::create_dir_all(&non_numeric).expect("non-numeric");
        let unrelated = root.join("other");
        std::fs::create_dir_all(&unrelated).expect("unrelated");

        remove_stale_staging(&output);

        assert!(!stale.exists(), "带所有权标记的残留 staging 已清理");
        assert!(foreign.exists(), "无标记的撞名目录零触碰");
        assert!(non_numeric.exists(), "非数字 pid 段不匹配，不动");
        assert!(unrelated.exists(), "无关目录不动");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn create_dir_exclusive_rejects_existing_path() {
        // #253：事务目录（staging/backup）排他新建——同名路径已存在即是
        // 外来物，fail-closed 不收编（收编会把外来内容随收尾
        // remove_dir_all 一起删掉）。新路径正常创建。
        let root =
            std::env::temp_dir().join(format!("lust-exclusive-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let existing = root.join("existing");
        std::fs::create_dir_all(&existing).expect("existing");
        std::fs::write(existing.join("keep.txt"), b"keep").expect("keep");

        let error = create_dir_exclusive(&existing, CheckFault::StagingPathOccupied)
            .expect_err("existing path must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::StagingPathOccupied, vec![])),
            "{error}"
        );
        assert_eq!(
            std::fs::read(existing.join("keep.txt")).expect("read"),
            b"keep",
            "外来内容零触碰"
        );

        let fresh = root.join("fresh");
        create_dir_exclusive(&fresh, CheckFault::StagingPathOccupied).expect("fresh path creates");
        assert!(fresh.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn staging_marker_write_failure_reclaims_dir() {
        // #253：排他新建成功后标记写失败（卷满等，此处以目录只读注入）必须
        // 归还空目录——无标记残留不被入口清理（remove_stale_staging 只认
        // 标记），同进程重试（同 pid 同名路径）会在排他新建处永远撞墙。
        // remove_dir 只需父目录可写，staging 自身只读不妨碍归还。
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("lust-staging-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o555)).expect("ro");

        let error = write_staging_owner_marker(&staging).expect_err("marker write must fail");
        match &error {
            Error::Io { path, .. } => {
                assert_eq!(*path, staging.join(STAGING_OWNER_MARKER), "{path:?}")
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!staging.exists(), "排他新建的空目录必须归还");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn staging_marker_write_failure_removes_partial_marker() {
        // fs::write 可能已创建/部分写入标记才失败（ENOSPC 等，此处以只读
        // 占位文件注入「标记已存在但写失败」）：归还目录前必须先删可能
        // 残缺的标记——残留带残缺标记的目录既不被入口清理（魔数认证不过），
        // 又让同进程重试在排他新建处永远撞墙。
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("lust-staging-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).expect("staging");
        let marker = staging.join(STAGING_OWNER_MARKER);
        std::fs::write(&marker, b"").expect("placeholder");
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o444)).expect("ro");

        let error = write_staging_owner_marker(&staging).expect_err("marker write must fail");
        assert!(matches!(&error, Error::Io { .. }), "{error:?}");
        assert!(!staging.exists(), "残缺标记已删，空目录已归还");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn txn_name_preserves_utf8_and_escapes_percent() {
        // UTF-8 名原样保留（% 转义）；无文件名的根/空前缀回退 output。
        assert_eq!(txn_name(Path::new("out")), "out");
        assert_eq!(txn_name(Path::new("/some/中文 目录")), "中文 目录");
        assert_eq!(txn_name(Path::new("/some/100% 确定")), "100%25 确定");
        assert_eq!(txn_name(Path::new("/")), "output");
    }

    #[cfg(unix)]
    #[test]
    fn txn_name_encodes_non_utf8_names_injectively() {
        // 非 UTF-8 名（Unix 任意字节）逐字节 %XX 编码：两个仅非法字节
        // 不同的目录 lossy 折叠后撞名（同一个 U+FFFD 替换名），编码后
        // 必须可区分——否则一侧的残留备份会被另一侧转换误认证。
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let first = PathBuf::from(OsStr::from_bytes(b"bad\xffname"));
        let second = PathBuf::from(OsStr::from_bytes(b"bad\xfename"));
        assert_eq!(
            Path::new(&first).file_name().unwrap().to_string_lossy(),
            Path::new(&second).file_name().unwrap().to_string_lossy(),
            "前提：lossy 折叠确实撞名"
        );
        assert_ne!(txn_name(&first), txn_name(&second));
        // 编码形态与任何字面 UTF-8 名不撞：字面名里的 % 已被转义。
        let spoof = Path::new("bad%FFname");
        assert_ne!(txn_name(&first), txn_name(spoof));
    }

    #[test]
    fn txn_name_bounds_long_names() {
        // 合法长名经 % 三倍膨胀后可能顶破组件上限（84 个 % → 252 字节，
        // 加 .lock- 前缀 258 > 255，ENAMETOOLONG）：超预算截断 + 摘要
        // 后缀区分原始名称，截断点不得落在 %25 三元组中间，同前缀不同尾部仍可区分。
        let long = format!("/some/{}", "%".repeat(84));
        let name = txn_name(Path::new(&long));
        assert!(name.len() <= 128, "{name} len {}", name.len());
        let (prefix, digest) = name.split_once('~').expect("digest suffix");
        assert_eq!(prefix.len() % 3, 0, "截断不得切开 %25 三元组: {prefix}");
        assert_eq!(digest.len(), 16);
        let other = format!("/some/{}", "%".repeat(83));
        let other_name = txn_name(Path::new(&other));
        assert!(other_name.len() <= 128);
        assert_ne!(name, other_name, "同前缀不同尾部靠摘要区分");
        // 短名不受影响（不进入摘要回退）。
        assert!(!txn_name(Path::new("out")).contains('~'));
    }

    #[cfg(unix)]
    #[test]
    fn restore_backup_preserves_backup_on_metadata_error() {
        // 元数据错误不等于条目缺失：备份目录不可搜（EACCES 注入 EIO 同类）
        // 时恢复必须记失败并保留备份——已装入的新文件不得被删除（旧交付
        // 集唯一副本在备份里，靠它恢复）。
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("lust-restore-metaerr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let backup = root.join("backup");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&backup).expect("backup");
        std::fs::write(backup.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(output.join(MANIFEST_NAME), b"new-manifest").expect("new");
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o000))
            .expect("seal backup");

        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];
        let failures = restore_backup(&output, &backup, &staged, &[MANIFEST_NAME])
            .expect_err("metadata error must fail");
        // 失败记录指明查不动的是备份条目；删除和恢复的失败记录写的是输出文件。
        let entry = backup.join(MANIFEST_NAME);
        assert!(
            failures.contains(&entry.display().to_string()),
            "{failures}"
        );
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"new-manifest",
            "查不动备份条目时已装入的新文件必须保留"
        );
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o755))
            .expect("unseal backup");
        assert_eq!(
            std::fs::read(backup.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "备份条目零触碰"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn swap_fails_closed_on_dest_metadata_error() {
        // 备份循环的 dest 元数据错误（EACCES 注入 EIO 同类）fail-closed：
        // 跳过备份会让 rename 无备份地吃掉旧交付物。错误后旧文件原样。
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("lust-swap-metaerr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        let backup = root.join("backup");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&backup).expect("backup");
        std::fs::write(output.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o000))
            .expect("seal output");

        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];
        let mut installed = Vec::new();
        let error = swap_outputs(&staging, &output, &backup, &staged, &mut installed)
            .expect_err("dest metadata error must fail closed");
        assert!(matches!(&error, Error::Io { .. }), "{error:?}");
        assert!(installed.is_empty(), "装入未发生");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o755))
            .expect("unseal output");
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "旧交付物原样保留"
        );
        assert!(
            !backup.join(MANIFEST_NAME).exists(),
            "失败前不得有备份 rename"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn create_dir_exclusive_rejects_symlink() {
        // symlink 到无关目录同样拒绝——create_dir_all 会穿透它把事务写到
        // output_dir 之外。
        let root =
            std::env::temp_dir().join(format!("lust-exclusive-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("real");
        let link = root.join("link");
        std::fs::create_dir_all(&real).expect("real");
        std::fs::write(real.join("keep.txt"), b"keep").expect("keep");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let error = create_dir_exclusive(&link, CheckFault::BackupPathOccupied)
            .expect_err("symlink path must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::BackupPathOccupied, vec![])),
            "{error}"
        );
        assert_eq!(
            std::fs::read(real.join("keep.txt")).expect("read"),
            b"keep",
            "symlink 目标零触碰"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn publish_rejects_symlinked_backup_path() {
        // #253：备份路径是指向无关目录的 symlink——find_stale_backups 的
        // file_type 不穿透 symlink（进不了恢复列表），排他新建在此拒绝已存在的备份路径：
        // fail-closed 于任何 rename 之前，symlink 目标零触碰。
        let root = std::env::temp_dir().join(format!("lust-backup-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        let foreign = root.join("foreign");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&foreign).expect("foreign");
        std::fs::write(output.join(MANIFEST_NAME), b"old-manifest").expect("old");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");
        std::fs::write(foreign.join("unrelated.txt"), b"keep me").expect("unrelated");
        std::os::unix::fs::symlink(&foreign, backup_dir(&output)).expect("symlink backup path");

        let error = publish_outputs(&staging, &output, &[(MANIFEST_NAME, MANIFEST_NAME)])
            .expect_err("symlinked backup path must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::BackupPathOccupied, vec![])),
            "{error}"
        );
        assert_eq!(
            std::fs::read(foreign.join("unrelated.txt")).expect("read"),
            b"keep me",
            "symlink 目标零触碰"
        );
        assert_eq!(
            std::fs::read(output.join(MANIFEST_NAME)).expect("read"),
            b"old-manifest",
            "output 原样保留"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn convert_rejects_anchor_resolving_to_root() {
        // #253：output_dir 是指向文件系统根的 symlink 时，词法校验查不出，
        // 但解析后的锚点没有文件名——锁与事务目录会退化为 cwd 相对。
        // 持锁前 fail-closed。
        let root = std::env::temp_dir().join(format!("lust-anchor-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let link = root.join("link");
        std::os::unix::fs::symlink("/", &link).expect("symlink to root");

        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("/nonexistent-lust"),
            output_dir: link.clone(),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let toml = format!(
            "source_dir = '/nonexistent-lust'\noutput_dir = '{}'\n",
            link.display()
        );
        let error = convert_with_config(&config, toml.as_bytes())
            .expect_err("root anchor must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::OutputAtFilesystemRoot, vec![])),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn publish_outputs_resolves_symlinked_output_dir() {
        // output_dir 是符号链接：调用方先锚定（生产路径在持锁前解析一次），
        // staging/backup 落在真实目录旁，publish 的 rename 不跨设备（词法
        // parent 方案在链接与目标跨盘时必 EXDEV）。
        let root =
            std::env::temp_dir().join(format!("lust-publish-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("real");
        let link = root.join("link");
        std::fs::create_dir_all(&real).expect("real");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let anchor = output_anchor(&link, &root);
        let staging = staging_dir(&anchor);
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("new");

        publish_outputs(&staging, &anchor, &[(MANIFEST_NAME, MANIFEST_NAME)]).expect("publish");

        assert_eq!(
            std::fs::read(real.join(MANIFEST_NAME)).expect("read"),
            b"new-manifest",
            "交付必须落到符号链接的真实目标"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn output_anchor_resolves_nearest_existing_ancestor() {
        // output_dir 的直接 parent 也不存在（link/new/out，link 为符号链接）：
        // 锚点必须解析最近的已存在祖先（link → real）再拼回缺失组件，不能
        // 退回穿透 symlink 的词法路径——否则发布后整链 canonicalize 与词法
        // 锚点必然不一致（成功发布后误报漂移），symlink 中途重定向更会发布
        // 到锁外。
        let root =
            std::env::temp_dir().join(format!("lust-anchor-ancestor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("real");
        let link = root.join("link");
        std::fs::create_dir_all(&real).expect("real");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let output = link.join("new").join("out");
        let anchor = output_anchor(&output, &root);

        let resolved_link = std::fs::canonicalize(&link).expect("canonical link");
        assert_eq!(anchor, resolved_link.join("new").join("out"));
        assert!(
            !anchor
                .components()
                .any(|component| component.as_os_str() == "link"),
            "锚点不得穿透词法 symlink 组件: {}",
            anchor.display()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cargo_lock_bytes_embed_workspace_lockfile() {
        // 内嵌字节即构建时 workspace Cargo.lock：include 路径漂移立刻红
        // （测试在 checkout 内运行，运行时文件与构建时读取对象一致）。
        let on_disk =
            std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock"))
                .expect("workspace Cargo.lock");
        assert!(!CARGO_LOCK_BYTES.is_empty());
        assert_eq!(CARGO_LOCK_BYTES, on_disk.as_slice());
    }

    #[test]
    fn rust_toolchain_pin_is_embedded_and_parseable() {
        // provenance 的 rust_version 唯一来源是仓库根 rust-toolchain.toml 的
        // pin channel（构建期内嵌，rustup 在 checkout 内强制）。内嵌文本须与
        // checkout 内的文件一致，channel 须是三段式版本号——记录值不与 pin 脱节。
        let on_disk = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rust-toolchain.toml"),
        )
        .expect("workspace rust-toolchain.toml");
        assert_eq!(RUST_TOOLCHAIN_TOML, on_disk);
        let channel = pinned_rust_toolchain_channel().expect("channel");
        let parts: Vec<&str> = channel.split('.').collect();
        assert_eq!(parts.len(), 3, "channel {channel} 须为三段式版本号");
        assert!(
            parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())),
            "channel {channel} 须为三段式版本号"
        );
    }

    #[test]
    fn direction_profile_participates_in_semantic_identity() {
        use crate::config::LustConverterConfig;
        let parse = |tail: &str| {
            toml::from_str::<LustConverterConfig>(&format!(
                "source_dir = 'src'\noutput_dir = 'out'\n{tail}"
            ))
            .unwrap()
        };
        for diagnostic in [true, false] {
            let semantic = |config: &LustConverterConfig| {
                serde_json::to_value(semantic_config(config, diagnostic)).unwrap()
            };
            let implicit = semantic(&parse(""));
            assert_eq!(implicit, semantic(&parse("direction_profile = '2deg'")));
            assert_eq!(
                implicit,
                semantic(&parse("source_shape_recovery = 'strict'"))
            );
            assert!(implicit.get("sourceShapeRecovery").is_none());
            let wider = semantic(&parse("source_shape_recovery = '50cm'"));
            if diagnostic {
                assert_eq!(implicit, wider);
            } else {
                assert_eq!(wider["sourceShapeRecovery"], "50cm");
            }
            assert!(implicit.get("directionProfile").is_none());
            assert_eq!(
                semantic(&parse("direction_profile = '5deg'"))["directionProfile"],
                "5deg"
            );
        }
    }

    #[test]
    fn converter_commit_defaults_to_checkout_head() {
        // 缺省时记录 converter 源码 checkout 的实时 HEAD——构建身份锚定
        // 源码树本身，不再依赖 config/env 透传（也就不存在忘传/传错）。
        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("E:/nonexistent-lust"),
            output_dir: PathBuf::from("E:/nonexistent-out"),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let head = resolve_converter_commit(&config).expect("checkout head");
        assert_eq!(head.len(), 40);
        assert!(head.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn converter_commit_mismatch_fails_closed() {
        // 透传值只作一致性校验：与 checkout HEAD 不符（笔误/陈旧/伪造）
        // 即 fail-closed——provenance 不得声称与源码树无关的 commit。
        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("E:/nonexistent-lust"),
            output_dir: PathBuf::from("E:/nonexistent-out"),
            converter_commit: Some("0".repeat(40)),
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let error = resolve_converter_commit(&config).expect_err("stale commit must fail");
        match error {
            Error::Config(ConfigFault::CommitMismatch { supplied, .. }) => {
                assert_eq!(supplied, "0".repeat(40));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn convert_with_config_rejects_invalid_config() {
        // #253 Q7：公开入口先 validate config——空 output_dir 会让 join 落进
        // CWD，M2 的排除产物清除可能误删无关文件。
        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("E:/nonexistent-lust"),
            output_dir: PathBuf::new(),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let error = convert_with_config(&config, b"").expect_err("empty output_dir");
        match error {
            Error::Config(fault) => assert_eq!(fault, ConfigFault::OutputDirEmpty),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn convert_with_config_rejects_mismatched_toml_bytes() {
        // #253 Q8：config_toml_bytes 必须与生效 config 一致——provenance 的
        // config digest 对实际生效的配置求值。
        let config = crate::config::LustConverterConfig {
            delivery: crate::config::Delivery::Diagnostic,
            direction_profile: crate::config::DirectionProfile::default(),
            source_shape_recovery: Default::default(),
            gap_acceptance: None,
            source_dir: PathBuf::from("E:/nonexistent-lust"),
            output_dir: PathBuf::from("E:/nonexistent-out"),
            converter_commit: None,
            source_bundle_url: None,
            static_bundle_url: None,
        };
        let mismatched = b"source_dir = 'E:/other'
output_dir = 'E:/nonexistent-out'
";
        let error = convert_with_config(&config, mismatched).expect_err("mismatched config bytes");
        match error {
            Error::Config(fault) => assert_eq!(fault, ConfigFault::BytesMismatch),
            other => panic!("unexpected error: {other}"),
        }
    }

    // ---- ADR 0034 §2：钉版可核验包装器（#1074）。契约见
    // docs/adr/0034-pinned-compiler-cache-wrapper-trust.md。----

    /// 包装器自报版本钉版（sccache release v0.19.0）。
    const PINNED_WRAPPER_VERSION: &str = "sccache 0.19.0";

    /// 钉版包装器二进制 SHA-256（release 资产解出的 `sccache` 可执行文件本身）。
    /// 与 `.github/workflows/ci.yml` 中 sccache 下载步骤的 `sha256`（压缩包资产摘要）
    /// 互为镜像、互相指认防漂移：同一钉版 release 的两段锚——资产摘要锚定来源，
    /// 此处锚定运行期实际执行的字节。Linux 资产 `sccache-v0.19.0-x86_64-unknown-linux-musl`
    /// 的资产摘要 `aa73c727…b9dd`；Windows 资产 `sccache-v0.19.0-x86_64-pc-windows-msvc`
    /// 的资产摘要 `28be8c61…cbeac1`。其余平台无钉版常量：存在包装器即 fail-closed。
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    const PINNED_WRAPPER_BINARY_SHA256: Option<&str> =
        Some("0b44834be857e21b026f7db49a7762023fedb5eb5ed60725a66f698d8d79a34b");
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    const PINNED_WRAPPER_BINARY_SHA256: Option<&str> =
        Some("ba5542107b245431e37011110c1929d635e3a8e52cc98d35c4b01d0aa328b5a5");
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    const PINNED_WRAPPER_BINARY_SHA256: Option<&str> = None;

    /// 包装器没有通过核验的原因。
    #[derive(Debug, thiserror::Error)]
    enum WrapperFault {
        #[error("包装器未验明正身：路径不可解析（{0:?}），检查 fail-closed")]
        Unresolved(std::ffi::OsString),
        #[error("包装器未验明正身：无法读取文件（{0}），检查 fail-closed")]
        Unreadable(std::io::Error),
        #[error(
            "包装器未验明正身：文件 SHA-256 与仓库钉版常量不匹配（实际 {actual}），检查 fail-closed"
        )]
        DigestMismatch { actual: String },
        #[error("包装器未验明正身：无法执行 --version（{0}），检查 fail-closed")]
        NotRunnable(std::io::Error),
        #[error(
            "包装器未验明正身：自报版本与钉版 {expected} 不一致（{report:?}），检查 fail-closed"
        )]
        VersionMismatch { expected: String, report: String },
    }

    /// 解析包装器文件路径：带路径分隔符按路径取，裸名按 PATH 扫描（Windows 依次
    /// 尝试原名与 `.exe`/`.cmd`/`.bat` 变体）。不可解析即 `Err`（ADR 0034 §2 第 1 步
    /// fail-closed，不猜测、不降级）。
    fn resolve_wrapper_file(wrapper: &std::ffi::OsStr) -> Result<PathBuf, WrapperFault> {
        let raw = Path::new(wrapper);
        let direct = if raw.components().count() > 1 || raw.is_absolute() {
            raw.is_file().then(|| raw.to_path_buf())
        } else {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths).find_map(|dir| {
                    // Windows 追加扩展名变体；非 Windows 无追加，`mut` 只在 Windows 需要。
                    #[cfg_attr(not(windows), allow(unused_mut))]
                    let mut options = vec![dir.join(raw)];
                    #[cfg(windows)]
                    for ext in ["exe", "cmd", "bat"] {
                        let mut name = raw.as_os_str().to_os_string();
                        name.push(".");
                        name.push(ext);
                        options.push(dir.join(name));
                    }
                    options.into_iter().find(|path| path.is_file())
                })
            })
        };
        direct.ok_or_else(|| WrapperFault::Unresolved(wrapper.to_os_string()))
    }

    /// 验明正身（ADR 0034 §2 第 1–3 步）：解析路径 → 文件 SHA-256 对仓库钉版常量 →
    /// `--version` 自报逐行对钉版。任一步不可完成即 `Err`（沿用原 fail-closed 语义，
    /// 信息注明「包装器未验明正身」）。判定链逻辑由下方 fixture 测试覆盖；真实钉版常量与
    /// 真实包装器的正例在挂载 `RUSTC_WRAPPER` 的 CI 构建 job 实测。
    fn verify_pinned_wrapper(
        wrapper: &std::ffi::OsStr,
        expected_sha256: &str,
        expected_version: &str,
    ) -> Result<(), WrapperFault> {
        let path = resolve_wrapper_file(wrapper)?;
        let bytes = std::fs::read(&path).map_err(WrapperFault::Unreadable)?;
        let actual = crate::output::digest::hex_sha256(&bytes);
        if actual != expected_sha256 {
            return Err(WrapperFault::DigestMismatch { actual });
        }
        let output = std::process::Command::new(&path)
            .arg("--version")
            .output()
            .map_err(WrapperFault::NotRunnable)?;
        let report = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || report.trim() != expected_version {
            return Err(WrapperFault::VersionMismatch {
                expected: expected_version.to_owned(),
                report: report.into_owned(),
            });
        }
        Ok(())
    }

    #[test]
    fn build_compiler_matches_pinned_toolchain() {
        // #253：provenance 的 rust_version 记录仓库 pin，但覆盖构建编译器
        // 会让记录失真。测试进程由实际构建工具链编译，在此按 cargo 同口径
        // 解析编译器——RUSTC 环境变量 > PATH（rustup 代理按
        // RUSTUP_TOOLCHAIN/rust-toolchain.toml 解析）；仓库 wire 审计已禁
        // cargo config 的 [build] 编译器替换键，覆盖面只剩环境变量。
        // ADR 0034 §2（#1074）契约修订：RUSTC_WRAPPER 类包装器不再一律拒绝，
        // 改为验明正身（路径解析 → 文件 SHA-256 对钉版常量 → --version 自报对
        // 钉版）；任一步不可完成仍 fail-closed，信息注明「包装器未验明正身」。
        // 检查新增信任面仅为钉版且验明正身的缓存包装器（ADR 0034 §2 末段）。
        for var in ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"] {
            if let Some(wrapper) = std::env::var_os(var) {
                let pinned = PINNED_WRAPPER_BINARY_SHA256
                    .expect("本平台无钉版包装器常量；存在包装器即 fail-closed");
                verify_pinned_wrapper(&wrapper, pinned, PINNED_WRAPPER_VERSION)
                    .unwrap_or_else(|error| panic!("{var}: {error}"));
            }
        }
        let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let output = std::process::Command::new(&compiler)
            .arg("--version")
            .output()
            .expect("run build compiler --version");
        assert!(output.status.success());
        let version = String::from_utf8(output.stdout).expect("compiler version utf8");
        let channel = pinned_rust_toolchain_channel().expect("pinned channel");
        assert!(
            version.starts_with(&format!("rustc {channel} ")),
            "build compiler must match the pinned toolchain {channel}: {version}"
        );
    }

    /// 写一个自报固定版本行的假包装器 fixture（unix：sh 脚本；windows：.cmd）。
    fn write_fake_wrapper(dir: &Path, version_line: &str) -> PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("fake-sccache");
            std::fs::write(&path, format!("#!/bin/sh\necho \"{version_line}\"\n"))
                .expect("write fake wrapper");
            let mut permissions = std::fs::metadata(&path)
                .expect("fake wrapper metadata")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).expect("chmod fake wrapper");
            path
        }
        #[cfg(windows)]
        {
            let path = dir.join("fake-sccache.cmd");
            std::fs::write(&path, format!("@echo {version_line}\r\n")).expect("write fake wrapper");
            path
        }
    }

    fn wrapper_fixture_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("lust-wrapper-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("fake wrapper temp dir");
        root
    }

    #[test]
    fn pinned_wrapper_rejects_unresolvable_path() {
        // ADR 0034 §2 第 1 步：路径不可解析即 fail-closed。
        let error = verify_pinned_wrapper(
            std::ffi::OsStr::new("no-such-sccache-wrapper-1074"),
            PINNED_WRAPPER_BINARY_SHA256.unwrap_or("00"),
            PINNED_WRAPPER_VERSION,
        )
        .expect_err("unresolvable wrapper must fail closed");
        assert!(matches!(error, WrapperFault::Unresolved(_)), "{error}");
    }

    #[test]
    fn pinned_wrapper_rejects_digest_mismatch() {
        // ADR 0034 §2 第 2 步：文件摘要与钉版常量不符即 fail-closed。
        let root = wrapper_fixture_dir("digest");
        let wrapper = write_fake_wrapper(&root, PINNED_WRAPPER_VERSION);
        let error = verify_pinned_wrapper(
            wrapper.as_os_str(),
            "0000000000000000000000000000000000000000000000000000000000000000",
            PINNED_WRAPPER_VERSION,
        )
        .expect_err("digest mismatch must fail closed");
        assert!(
            matches!(error, WrapperFault::DigestMismatch { .. }),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_wrapper_rejects_version_mismatch() {
        // ADR 0034 §2 第 3 步：摘要相符但自报版本不符即 fail-closed。
        let root = wrapper_fixture_dir("version");
        let wrapper = write_fake_wrapper(&root, "sccache 0.0.0-not-pinned");
        let bytes = std::fs::read(&wrapper).expect("read fake wrapper");
        let own = crate::output::digest::hex_sha256(&bytes);
        let error = verify_pinned_wrapper(wrapper.as_os_str(), &own, PINNED_WRAPPER_VERSION)
            .expect_err("version mismatch must fail closed");
        assert!(
            matches!(error, WrapperFault::VersionMismatch { .. }),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_wrapper_accepts_matching_identity_fixture() {
        // 判定链正例（注入钉版）：摘要与自报均与注入常量一致即放行。真实钉版
        // 常量 + 真实 sccache 的正例只能在挂载 RUSTC_WRAPPER 的 CI 构建 job 实测
        // （本 PR 的 Rust checks / Placement fixture tests / Urban harness tests）。
        let root = wrapper_fixture_dir("accept");
        let wrapper = write_fake_wrapper(&root, PINNED_WRAPPER_VERSION);
        let bytes = std::fs::read(&wrapper).expect("read fake wrapper");
        let own = crate::output::digest::hex_sha256(&bytes);
        verify_pinned_wrapper(wrapper.as_os_str(), &own, PINNED_WRAPPER_VERSION)
            .expect("matching fixture must pass");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn publish_rejects_symlink_managed_artifact() {
        // #253：受管交付物是 symlink 时 publish 在任何 rename 之前
        // fail-closed——否则 swap 的 rename 备份保留 link 本体、失败回滚
        // 的 copy 穿透它在原位留下常规文件，「回滚成功」却归还不同产物集。
        let root =
            std::env::temp_dir().join(format!("lust-symlink-artifact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        let outside = root.join("outside");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(&outside, b"outside-data").expect("outside");
        std::os::unix::fs::symlink(&outside, output.join(MANIFEST_NAME)).expect("symlink");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("staged");
        let staged = [(MANIFEST_NAME, MANIFEST_NAME)];

        let error = publish_outputs(&staging, &output, &staged)
            .expect_err("symlink artifact must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::ManagedOutputNotRegular, vec![])),
            "{error}"
        );
        assert!(
            output
                .join(MANIFEST_NAME)
                .symlink_metadata()
                .expect("symlink")
                .file_type()
                .is_symlink(),
            "symlink 本体不被触碰"
        );
        assert_eq!(
            std::fs::read(&outside).expect("read"),
            b"outside-data",
            "symlink 目标不被读写"
        );
        assert!(!backup_dir(&output).exists(), "任何 rename 之前拒绝");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn recover_rejects_symlink_backup_entry() {
        // #253：残留备份里的 symlink 条目是恢复的 copy 源——copy 穿透会把
        // output_dir 之外的字节写回交付集。发现即 fail-closed，备份保留
        // 交人工处置。
        let root = std::env::temp_dir().join(format!("lust-symlink-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let output = root.join("out");
        let staging = root.join("staging");
        let outside = root.join("outside");
        std::fs::create_dir_all(&output).expect("output");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(&outside, b"outside-data").expect("outside");
        let stale = backup_dir(&output);
        std::fs::create_dir_all(&stale).expect("stale");
        std::fs::write(stale.join(BACKUP_OWNER_MARKER), BACKUP_OWNER_MAGIC).expect("owner");
        std::os::unix::fs::symlink(&outside, stale.join(MANIFEST_NAME)).expect("symlink entry");
        std::fs::write(stale.join(BACKUP_COMPLETE_MARKER), b"").expect("marker");
        std::fs::write(staging.join(MANIFEST_NAME), b"new-manifest").expect("staged");

        let error = publish_outputs(&staging, &output, &[(MANIFEST_NAME, MANIFEST_NAME)])
            .expect_err("symlink backup entry must fail closed");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::BackupEntrySymlink, vec![])),
            "{error}"
        );
        assert!(
            stale.join(BACKUP_COMPLETE_MARKER).exists(),
            "备份保留待人工处置"
        );
        assert_eq!(
            std::fs::read(&outside).expect("read"),
            b"outside-data",
            "symlink 目标不被读写"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
