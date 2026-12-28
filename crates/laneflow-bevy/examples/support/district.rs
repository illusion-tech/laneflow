//! 启动时在进程内生成一片连通城区的路网，不写文件。
use std::{error::Error, sync::Arc};

use laneflow_compiler::{
    CompileProfile, PortableDiffBase, PortableEmissionProvenance, emit_portable_candidate,
};
use laneflow_format::FormatLimits;
use laneflow_static_network::{
    CheckedParticipantProfileSet, SharedNetworkBuildLimits, SharedNetworkRevision,
};
use laneflow_urban_generator::{Scale, UrbanConfig, compile_source, generate_source};

use super::scene_loader;

const CONFIG: &str = include_str!("../../../../examples/config/cn-urban.toml");
/// 生成器的车道宽（米）。
pub(super) const LANE_WIDTH: f32 = 3.5;
const BUILD_LIMITS: SharedNetworkBuildLimits =
    SharedNetworkBuildLimits::new(512 * 1_024 * 1_024, 128 * 1_024 * 1_024);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Size {
    /// 1 公里 × 1.25 公里，20 个路口。
    #[default]
    Small,
    /// 100 个路口。
    Large,
}

impl Size {
    const fn scale(self) -> Scale {
        match self {
            Self::Small => Scale::Fixture,
            Self::Large => Scale::TenThousand,
        }
    }
}

/// 城区的路网，和可以在上面行驶的车型。
pub(super) struct District {
    pub revision: Arc<SharedNetworkRevision>,
    pub profiles: Arc<CheckedParticipantProfileSet>,
}

pub(super) fn network(size: Size) -> Result<District, Box<dyn Error>> {
    let mut config = UrbanConfig::parse(CONFIG)?;
    // 配置里一个信号周期有两分钟；示例缩短到一分半，不用等太久就能看到变灯。
    config.signals.through_quanta = 40;
    config.signals.left_quanta = 24;
    let profile = CompileProfile::single_network_1m_stable_entities();
    let source = generate_source(&config, size.scale(), profile)?;
    let output = compile_source(&source)?;
    let provenance = PortableEmissionProvenance::try_new("laneflow-bevy-district-v1")
        .map_err(|error| format!("{error:?}"))?;
    let candidate = emit_portable_candidate(
        &output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .map_err(|error| format!("{error:?}"))?;
    let artifact = candidate.canonical_artifact().bytes();
    Ok(District {
        revision: scene_loader::shared_revision_within(artifact, BUILD_LIMITS)?,
        profiles: scene_loader::shared_profiles(source.profiles.bytes())?,
    })
}
