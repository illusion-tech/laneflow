//! 分流邻接关系行数的容量负载：一万个稳定实体内，每个分流点有三条分支。

use super::compiler_api::*;

pub(super) const FORKS: u32 = 2_499;

/// 差异场景所用的变体。除 `Disjoint` 外，稳定身份都与 `Base` 相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DivergingVariant {
    Base,
    /// 全部车道边的限速和几何都改变，连接关系不变。
    Changed,
    /// 每个分流点的中、右两条分支改接到别的分流点，全部分流邻接行随之改变。
    Reconnected,
    /// 两侧身份完全不相交。
    Disjoint,
}

impl DivergingVariant {
    pub(super) const ALL: [Self; 4] =
        [Self::Base, Self::Changed, Self::Reconnected, Self::Disjoint];
}

/// 分流点排成网格，坐标不超出单个坐标系的范围。
pub(super) fn assemble_diverging_network(
    variant: DivergingVariant,
    limits: CompileProfile,
) -> CompilationUnitBuilder {
    let namespace = if variant == DivergingVariant::Disjoint {
        "city/diverging-dense-disjoint"
    } else {
        "city/diverging-dense"
    };
    let changed = variant == DivergingVariant::Changed;
    let header = SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: road_editing::NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: namespace,
            source_document_key: &format!("{namespace}.document"),
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [0x11; 32],
            frontend_options_digest: [0x22; 32],
            random_seed: None,
            provenance: "repository:laneflow",
        },
        &limits,
    )
    .unwrap();
    let mut module = SyntheticModuleBuilder::new(header, &limits).unwrap();
    module
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road",
            extends: None,
        })
        .unwrap()
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "delivery",
            extends: Some(ParticipantClassReference::local("road")),
        })
        .unwrap();
    let speed_limit_meters_per_second = if changed { 12.0 } else { 10.0 };
    let mut edges = Vec::new();
    for fork in 0..FORKS {
        let (x, z) = ((fork % 50) as f32 * 60.0, (fork / 50) as f32 * 40.0);
        let entry = format!("fork-{fork}");
        // 改接时，中、右两条分支分别取自其后第一、第二个分流点，并移到本分流点的位置。
        // 每条分支仍只接一个进口，实体、连接和几何点的总数都不变。
        let branches = [("left", 10.0, 0), ("through", 0.0, 1), ("right", -10.0, 2)].map(
            |(name, offset, shift)| {
                let owner = if variant == DivergingVariant::Reconnected {
                    (fork + shift) % FORKS
                } else {
                    fork
                };
                (format!("fork-{owner}-{name}"), offset)
            },
        );
        let successors = branches
            .each_ref()
            .map(|(key, _)| LaneEdgeReference::local(key));
        module
            .add_lane_edge(LaneEdgeInput {
                lane_edge_key: &entry,
                length_meters: 20.0,
                speed_limit_meters_per_second,
                successors: &successors,
            })
            .unwrap();
        for (key, offset) in &branches {
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: key,
                    length_meters: f64::from(400.0 + offset * offset).sqrt(),
                    speed_limit_meters_per_second,
                    successors: &[],
                })
                .unwrap();
        }
        let y = if changed { 0.25 } else { 0.0 };
        let point = |x, z| CanonicalPoint3F32Input { x, y, z };
        edges.push((entry, [point(x, z), point(x + 20.0, z)]));
        for (key, offset) in branches {
            edges.push((key, [point(x + 20.0, z), point(x + 40.0, z + offset)]));
        }
    }
    let geometries: Vec<_> = edges
        .iter()
        .map(|(key, points)| LaneEdgeGeometryInput {
            lane_edge: LaneEdgeReference::local(key),
            centerline_points: points,
        })
        .collect();
    module
        .add_canonical_frame(CanonicalFrameInput {
            canonical_frame_key: "frame",
            lane_edge_geometries: &geometries,
        })
        .unwrap();
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_synthetic_module(module.finish().unwrap()).unwrap();
    unit
}
