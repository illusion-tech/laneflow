use std::sync::Arc;

use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, PortableDiffBase, PortableEmissionProvenance,
    PortablePublicationCandidate, check_portable_candidate, emit_portable_candidate,
    road_editing::RoadEditingModuleInput,
};
use laneflow_format::{FormatLimits, preflight_object_values};
use laneflow_static_contract::PortableObjectKind;
use laneflow_static_network::{
    SharedNetworkBuildOptions, SharedNetworkRevision, build_shared_network_revision,
};

use crate::{Authoring, Error};

/// 保留原有三层限额。验证策略不参与编译、发射或建网。
pub struct BuildOptions<'a> {
    pub profile: CompileProfile,
    pub provenance: &'a PortableEmissionProvenance,
    pub format: FormatLimits,
    pub network: SharedNetworkBuildOptions<'a>,
}

/// 同一次编制的完整来源和受检修订。提交前仅开放制定清单所需的路网只读查询。
pub struct Candidate<'a> {
    pub(crate) modules: &'a [RoadEditingModuleInput<'a>],
    pub(crate) objects: PortablePublicationCandidate,
    pub(crate) network: Arc<SharedNetworkRevision>,
    pub(crate) format: FormatLimits,
}

impl Candidate<'_> {
    #[must_use]
    pub fn network(&self) -> &SharedNetworkRevision {
        &self.network
    }
}

impl Authoring<'_> {
    /// 从全部 LFRE 模块建立新候选。开始编辑即作废旧候选，即使新编辑编译失败。
    /// 后续差异始终相对最后一次成功提交的 LFCA 生成。
    ///
    /// # Errors
    /// 模块准入、编译、旧制品预检、发射、三对象成套检查或建网失败时保留原发布。
    pub fn prepare<'a>(
        &mut self,
        modules: &'a [RoadEditingModuleInput<'a>],
        options: BuildOptions<'_>,
    ) -> Result<Candidate<'a>, Error> {
        self.discard();
        let mut unit = CompilationUnitBuilder::new(options.profile);
        for &module in modules {
            unit.add_road_editing_module(module)
                .map_err(Error::Compile)?;
        }
        let output = Compiler::new()
            .compile(unit.build().map_err(Error::Compile)?)
            .map_err(Error::Compile)?;
        let base = match self.published() {
            None => PortableDiffBase::Genesis,
            Some(previous) => PortableDiffBase::Artifact(
                preflight_object_values(
                    previous.objects().canonical_artifact().bytes(),
                    PortableObjectKind::CanonicalArtifact,
                    options.format,
                )
                .map_err(Error::Base)?,
            ),
        };
        let objects = emit_portable_candidate(&output, options.provenance, options.format, base)
            .map_err(Error::Emit)?;
        drop(output);
        // 克隆只共享同一次封存的对象。检查和生成发布描述符均不接受外部重配的字节。
        let checked = check_portable_candidate(objects.clone(), options.format)
            .map_err(Error::Publication)?;
        let network =
            build_shared_network_revision(checked.canonical_network_input(), options.network)
                .map_err(Error::Build)?;
        self.candidate = Some(Arc::clone(&network));
        Ok(Candidate {
            modules,
            objects,
            network,
            format: options.format,
        })
    }
}
