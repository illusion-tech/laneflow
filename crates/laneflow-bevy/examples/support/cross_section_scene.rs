use std::{error::Error, path::Path, sync::Arc};

use laneflow_bevy::LaneFlowRoadSurface;
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, PortableDiffBase, PortableEmissionProvenance,
    emit_portable_candidate, road_editing::RoadEditingModuleInput,
};
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_static_contract::{CanonicalFrameOrdinal, RoadCorridorOrdinal};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};

/// 默认展示仓库内跨语言 LFRE fixture，也可用指定的 LFCA。
pub fn revision(path: Option<&Path>) -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    if let Some(path) = path {
        return from_lfca(&std::fs::read(path)?);
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../laneflow-compiler/tests/fixtures/lfre-crosslang/cpp_writer_complete.lfre");
    from_lfre("roads/crosslang-writer", &std::fs::read(path)?)
}

pub fn from_lfre(
    document: &str,
    source: &[u8],
) -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let mut builder =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    builder.add_road_editing_module(RoadEditingModuleInput::try_new(document, source, None)?)?;
    let compiled = Compiler::new()
        .compile(builder.build()?)
        .map_err(|e| format!("{e:?}"))?;
    let provenance =
        PortableEmissionProvenance::try_new("bevy-cross-section").map_err(|e| format!("{e:?}"))?;
    let candidate = emit_portable_candidate(
        &compiled,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .map_err(|e| format!("{e:?}"))?;
    from_lfca(candidate.canonical_artifact().bytes())
}

fn from_lfca(bytes: &[u8]) -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let checked =
        check_canonical_network_input(bytes, FormatLimits::HARD).map_err(|e| format!("{e:?}"))?;
    Ok(build_shared_network_revision(
        checked,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 << 20, 16 << 20),
        ),
    )
    .map_err(|e| format!("{e:?}"))?)
}

pub fn bind(
    root: &SharedNetworkRevision,
    corridor: u32,
    frame: u32,
) -> Result<LaneFlowRoadSurface<'_>, Box<dyn Error>> {
    LaneFlowRoadSurface::bind(
        root,
        root.network_revision(),
        CanonicalFrameOrdinal::from_raw(frame),
        RoadCorridorOrdinal::from_raw(corridor),
    )
    .ok_or_else(|| "指定修订没有该走廊与框架的完整路面".into())
}
