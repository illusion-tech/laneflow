use std::alloc::System;

use laneflow_compiler::{
    CanonicalFrameInput, CompilationOutput, CompilationUnitBuilder, CompileProfile, Compiler,
    PortableDiffBase, PortableEmissionProvenance, SourceModuleHeader, SourceModuleHeaderInput,
    SyntheticModuleBuilder, check_portable_policy_diff, check_portable_policy_sources,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, preflight_object_values};
use laneflow_static_contract::PortableObjectKind;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn output(modules: u32, frames_per_module: u32) -> CompilationOutput {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let mut unit = CompilationUnitBuilder::new(limits.clone());
    for module in 0..modules {
        let namespace = format!("review/module-{module:05}");
        // 文档 key 顺序与模块规范顺序相反，不能按原文档向量直接二分。
        let document = format!("review/document-{:05}", modules - module);
        let header = SourceModuleHeader::new(
            SourceModuleHeaderInput {
                vehicle_design: laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
                authoring_namespace_id: &namespace,
                source_document_key: &document,
                generator_build_id: "review-resource-test",
                parameters_and_inputs_digest: [1; 32],
                frontend_options_digest: [2; 32],
                random_seed: None,
                provenance: "repository:laneflow",
            },
            &limits,
        )
        .unwrap();
        let mut builder = SyntheticModuleBuilder::new(header, &limits).unwrap();
        for frame in 0..frames_per_module {
            builder
                .add_canonical_frame(CanonicalFrameInput {
                    canonical_frame_key: &format!("frame-{frame:05}"),
                    lane_edge_geometries: &[],
                })
                .unwrap();
        }
        unit.add_synthetic_module(builder.finish().unwrap())
            .unwrap();
    }
    Compiler::new().compile(unit.build().unwrap()).unwrap()
}

// 分配统计在独立 integration test 二进制的唯一测试中执行，避免其他测试线程污染。
#[test]
fn policy_checkers_bound_indexes_and_resolve_many_nonlexicographic_documents() {
    let provenance = PortableEmissionProvenance::try_new("review-resource-test").unwrap();
    let small = CompileProfile::single_network_10k_stable_entities();
    // #1288：旧 P100 暂存常量只容纳 4,011 个稳定实体；暂存改为计入宿主存续预算后，
    // P100 的单侧与双侧检查索引都应放得下。
    for count in [4_000, 8_000] {
        let output = output(1, count);
        let candidate = emit_portable_candidate(
            &output,
            &provenance,
            FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .unwrap();
        let artifact = candidate.canonical_artifact().bytes();
        let region = Region::new(GLOBAL);
        check_portable_policy_diff(
            PortableDiffBase::Genesis,
            artifact,
            candidate.semantic_diff().bytes(),
            FormatLimits::HARD,
            small.consumer_policy(),
        )
        .unwrap();
        let stats = region.change();
        assert!(stats.bytes_allocated > 0);
        assert_eq!(stats.bytes_allocated, stats.bytes_deallocated);

        let base = preflight_object_values(
            artifact,
            PortableObjectKind::CanonicalArtifact,
            FormatLimits::HARD,
        )
        .unwrap();
        let no_op = emit_portable_candidate(
            &output,
            &provenance,
            FormatLimits::HARD,
            PortableDiffBase::Artifact(base),
        )
        .unwrap();
        let region = Region::new(GLOBAL);
        check_portable_policy_diff(
            PortableDiffBase::Artifact(base),
            artifact,
            no_op.semantic_diff().bytes(),
            FormatLimits::HARD,
            small.consumer_policy(),
        )
        .unwrap();
        let stats = region.change();
        assert!(stats.bytes_allocated > 0);
        assert_eq!(stats.bytes_allocated, stats.bytes_deallocated);
    }
    let many_modules = output(1_024, 1);
    let candidate = emit_portable_candidate(
        &many_modules,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .unwrap();
    assert_eq!(
        many_modules.source_map_input().source_modules().len(),
        1_024
    );
    check_portable_policy_sources(
        candidate.canonical_artifact().bytes(),
        many_modules.source_map_input(),
        candidate.source_map().bytes(),
        FormatLimits::HARD,
        CompileProfile::single_network_1m_stable_entities().consumer_policy(),
    )
    .unwrap();
}
