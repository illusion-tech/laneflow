use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::encoding::{canonical_json, config_bytes, digest, hex};
use crate::state::initial_state;
use crate::{Case, Error, Identity, lane_change_window, network, network_lane_change, plan};

/// 调用者声明的设计来源与生成实现提交，不参与交通输入摘要。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub source_commit: String,
    pub generator_commit: String,
}

impl Provenance {
    fn validate(&self) -> Result<(), Error> {
        for commit in [&self.source_commit, &self.generator_commit] {
            if commit.len() != 40
                || !commit
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err(Error::Invalid("提交标识必须为 40 位小写十六进制".into()));
            }
        }
        Ok(())
    }
}

/// 文件完整性记录；摘要覆盖精确文件字节。
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileRecord {
    pub name: String,
    pub byte_length: u64,
    pub digest: String,
}

/// 规范输入包的身份、计数与四个文件记录。
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub identity: Identity,
    pub source_commit: String,
    pub generator_commit: String,
    pub config_digest: String,
    /// 与独立 LFPS 对应的配置集标识。外层文件摘要另行覆盖完整字节。
    pub profile_set_id: String,
    pub counts: BTreeMap<String, u32>,
    pub files: Vec<FileRecord>,
}

impl Manifest {
    /// 核对声明的输入身份、来源提交与规范文件清单。文件内容由目录核验入口读回。
    ///
    /// # Errors
    /// 来源、格式、身份或文件长度及摘要字段不合法时返回错误。
    pub fn validate(&self) -> Result<(), Error> {
        self.identity.validate()?;
        self.provenance().validate()?;
        let valid_digest = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        if self.format != "lf-synth-manifest-2"
            || !valid_digest(&self.config_digest)
            || !valid_digest(&self.profile_set_id)
            || self.files.iter().map(|f| f.name.as_str()).ne([
                "input-plan.json",
                "network.lfca",
                "profiles.lfps",
                "state.json",
            ])
            || self
                .files
                .iter()
                .any(|f| f.byte_length == 0 || !valid_digest(&f.digest))
        {
            return Err(Error::Invalid(
                "manifest 格式、文件清单、长度或摘要不符".into(),
            ));
        }
        Ok(())
    }

    fn provenance(&self) -> Provenance {
        Provenance {
            source_commit: self.source_commit.clone(),
            generator_commit: self.generator_commit.clone(),
        }
    }
}

/// 已从冻结合同构造的五文件输入包，包含清单。
#[derive(Debug)]
pub struct Bundle {
    manifest: Manifest,
    files: BTreeMap<String, Vec<u8>>,
}

impl Bundle {
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// 返回精确文件名与精确字节，不包含本机路径。
    #[must_use]
    pub fn files(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.files
    }

    /// 写入一个全新目录，逐文件回读比较，manifest 最后写入。
    ///
    /// # Errors
    /// 目录已存在、写入失败或回读不符时返回错误；保留不完整目录供诊断，不覆盖旧文件。
    pub fn write_new(&self, directory: &Path) -> Result<(), Error> {
        fs::create_dir(directory)?;
        for name in [
            "network.lfca",
            "profiles.lfps",
            "state.json",
            "input-plan.json",
            "manifest.json",
        ] {
            let bytes = &self.files[name];
            let path = directory.join(name);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            if read_bounded(&path, limit(name))? != *bytes {
                return Err(Error::Invalid(format!("写后回读不符：{name}")));
            }
        }
        Ok(())
    }
}

/// 从正式身份生成已通过编译器后发射检查的规范输入包。
///
/// # Errors
/// 非法身份、来源格式、编译/发射/受检验证或编码失败时返回错误。
pub fn generate(identity: Identity, provenance: Provenance) -> Result<Bundle, Error> {
    identity.validate()?;
    provenance.validate()?;
    generate_inputs(identity, provenance)
}

pub(crate) fn generate_inputs(identity: Identity, provenance: Provenance) -> Result<Bundle, Error> {
    let mut files = BTreeMap::new();
    // L1 走独立发射面（LFCA 嵌入发射调用点行号，`network.rs` 必须逐字保持）。
    let cells = identity.cells();
    let (network_bytes, sections, geometry_points) = if identity.lane_change().is_some() {
        network_lane_change::compile(&identity)?
    } else {
        (network::compile(&identity)?, Vec::new(), cells * 416)
    };
    let windows = lane_change_window::handoff_windows(&network_bytes, &identity, &sections)?;
    files.insert("network.lfca".into(), network_bytes);
    let profiles = if identity.lane_change().is_some() {
        network_lane_change::profiles()?
    } else {
        network::profiles()?
    };
    files.insert("profiles.lfps".into(), profiles.bytes().to_vec());
    files.insert(
        "state.json".into(),
        canonical_json(&initial_state(&identity, &windows)?)?,
    );
    files.insert(
        "input-plan.json".into(),
        canonical_json(&plan::input_plan(&identity))?,
    );
    let lane_change = identity.lane_change();
    let clusters = lane_change.map_or(0, |params| params.clusters);
    let changers = lane_change.map_or(0, |params| {
        params.clusters.saturating_mul(params.changers_per_cluster)
    });
    let cell_maneuver = cells * u32::from(lane_change.is_none());
    let active = match &identity.case {
        Case::W1 | Case::W4 => identity.scale * 3 / 4 + changers,
        Case::LaneChange(_) => identity.scale * 3 / 4 + changers,
        Case::W2 => identity.scale,
        Case::W3 => identity.scale / 4,
    };
    let counts = [
        ("cells", cells),
        ("individuals", identity.scale + changers),
        ("routes", cells * 4 + changers),
        ("edges", cells * 8 + 8 * clusters),
        ("controllers", cell_maneuver),
        ("groups", cell_maneuver * 4),
        ("gates", cell_maneuver * 4 + 2 * clusters),
        ("stop_lines", cell_maneuver * 4 + 2 * clusters),
        ("junctions", cell_maneuver * 4 + clusters),
        ("movements", cell_maneuver * 4 + 2 * clusters),
        ("maneuver_paths", cell_maneuver * 4 + 2 * clusters),
        ("facilities", cells),
        ("spaces", identity.scale),
        ("geometry_points", geometry_points),
        ("active", active),
        ("parked", identity.scale - active + changers),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), value))
    .collect();
    let manifest = Manifest {
        format: "lf-synth-manifest-2".into(),
        config_digest: hex(&digest(&config_bytes(&identity)?)),
        profile_set_id: format!("{:x}", profiles.id().as_digest()),
        identity,
        source_commit: provenance.source_commit,
        generator_commit: provenance.generator_commit,
        counts,
        files: files
            .iter()
            .map(|(name, bytes): (&String, &Vec<u8>)| FileRecord {
                name: name.clone(),
                byte_length: bytes.len() as u64,
                digest: hex(&digest(bytes)),
            })
            .collect(),
    };
    files.insert("manifest.json".into(), canonical_json(&manifest)?);
    Ok(Bundle { manifest, files })
}

fn limit(name: &str) -> u64 {
    match name {
        "manifest.json" => 65_536,
        "input-plan.json" => 4 * 1_024 * 1_024,
        "state.json" => 64 * 1_024 * 1_024,
        "profiles.lfps" => 1_024 * 1_024,
        "network.lfca" => 256 * 1_024 * 1_024,
        _ => 0,
    }
}

fn read_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() || metadata.len() > max_bytes {
        return Err(Error::Invalid(format!(
            "非普通文件或超限：{}",
            path.display()
        )));
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::Invalid(format!("读取期间超限：{}", path.display())));
    }
    Ok(bytes)
}

/// 检查目录、精确文件摘要和规范编码，再按同身份重新编译比较全部字节。
///
/// # Errors
/// 目录非法、文件篡改/缺失/超限、编码不规范或不符合冻结生成合同都会被拒绝。
pub fn verify_directory(directory: &Path) -> Result<Bundle, Error> {
    let mut names = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    if names
        != [
            "input-plan.json",
            "manifest.json",
            "network.lfca",
            "profiles.lfps",
            "state.json",
        ]
    {
        return Err(Error::Invalid("目录必须恰有五个规范文件".into()));
    }
    let manifest_bytes = read_bounded(&directory.join("manifest.json"), limit("manifest.json"))?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
    manifest.validate()?;
    let provenance = manifest.provenance();
    if canonical_json(&manifest)? != manifest_bytes {
        return Err(Error::Invalid("manifest 编码不符".into()));
    }
    let mut actual = BTreeMap::new();
    for record in &manifest.files {
        let bytes = read_bounded(&directory.join(&record.name), limit(&record.name))?;
        if bytes.len() as u64 != record.byte_length || hex(&digest(&bytes)) != record.digest {
            return Err(Error::Invalid(format!(
                "文件长度或摘要不符：{}",
                record.name
            )));
        }
        actual.insert(record.name.clone(), bytes);
    }
    let profiles = laneflow_static_network::CheckedParticipantProfileSet::read(
        &actual["profiles.lfps"],
        laneflow_format::FormatLimits::HARD,
    )
    .map_err(|e| Error::Invalid(format!("LFPS 校验失败：{e}")))?;
    if manifest.profile_set_id != format!("{:x}", profiles.id().as_digest()) {
        return Err(Error::Invalid("清单与配置集标识不符".into()));
    }
    actual.insert("manifest.json".into(), manifest_bytes);
    let expected = generate(manifest.identity, provenance)?;
    for (name, bytes) in expected.files() {
        if actual.get(name) != Some(bytes) {
            return Err(Error::Invalid(format!("与规范重建不符：{name}")));
        }
    }
    Ok(expected)
}
