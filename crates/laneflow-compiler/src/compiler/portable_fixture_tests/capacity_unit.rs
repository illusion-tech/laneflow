//! 规范路网容量用例的测试路网：每个容量维度都大于 0。

use super::*;

/// 完整空间路网的两个模块，另加一处分流。
pub(crate) fn all_capacity_dimensions_fixture_unit() -> CompilationUnit {
    let limits = fixture_profile();
    let conflict_source = portable_fixture_full_spatial_conflict_source(&limits);
    let mut builder = CompilationUnitBuilder::new(limits);
    builder
        .add_synthetic_module(portable_fixture_full_spatial_module())
        .unwrap()
        .add_road_editing_module(
            editing::RoadEditingModuleInput::try_new(
                "portable-full-spatial-conflict.document",
                conflict_source.as_bytes(),
                None,
            )
            .unwrap(),
        )
        .unwrap()
        .add_synthetic_module(crate::diverging_branch::tests::oblique_module())
        .unwrap();
    builder.build().unwrap()
}
