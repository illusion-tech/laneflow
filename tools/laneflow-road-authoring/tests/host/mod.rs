use std::{num::NonZeroU32, sync::Arc};

use laneflow_compiler::profile_set::compile_profile_set;
use laneflow_format::{FormatLimits, check_post_emission_bundle};
use laneflow_road_authoring::Receipt;
use laneflow_runtime::{
    CommittedNetworkSource, CutoverPreflightLimits, CutoverTransactionLimits, EditableDiffBase,
    ExecutionConfig, LfcaOriginBinding, MigrationPolicyKind, NetworkRevisionCutoverDescriptor,
    RoadEditingState, RoadEditingStateModule, SemanticDiffOriginBinding, TrafficWorld, WorldConfig,
    WorldConfigInput, WorldId, WorldInstallInput, WorldPolicySelection,
};
use laneflow_static_contract::SEMANTIC_DIFF_FORMAT_VERSION;
use laneflow_static_network::{CheckedParticipantProfileSet, SharedNetworkRevision};

pub(super) fn editable(publication: &Receipt<'_>) -> CommittedNetworkSource {
    let network = publication.publication().network();
    let artifact = publication
        .publication()
        .objects()
        .canonical_artifact()
        .bytes();
    let module = publication.modules()[0];
    let state = RoadEditingState::try_new(vec![RoadEditingStateModule::new(
        module.expected_source_document_key().into(),
        module.source_bytes().to_vec(),
    )])
    .unwrap();
    let diff_base =
        EditableDiffBase::try_new(artifact.to_vec(), *network.canonical_origin()).unwrap();
    CommittedNetworkSource::Editable { state, diff_base }
}

pub fn install(publication: &Receipt<'_>) -> TrafficWorld {
    let objects = publication.publication().objects();
    let network = publication.publication().network();
    let world = install_with_source(network, editable(publication));
    check_corrupted_object(objects, network);
    world
}

fn install_with_source(
    network: &Arc<SharedNetworkRevision>,
    source: CommittedNetworkSource,
) -> TrafficWorld {
    let limits = FormatLimits::HARD;
    let data = compile_profile_set("fixture/empty", &[], limits).unwrap();
    let profiles = Arc::new(CheckedParticipantProfileSet::read(data.bytes(), limits).unwrap());
    install_configured(network, source, profiles, WorldPolicySelection::NotRequired)
}

pub(super) fn install_configured(
    network: &Arc<SharedNetworkRevision>,
    source: CommittedNetworkSource,
    profiles: Arc<CheckedParticipantProfileSet>,
    policy_selection: WorldPolicySelection,
) -> TrafficWorld {
    let config = WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 4,
        route_capacity: 4,
        route_edge_occurrence_capacity: 64,
        route_conflict_occurrence_capacity: 8,
        fixed_delta_time_ms: 100,
    })
    .unwrap();
    TrafficWorld::install(WorldInstallInput {
        revision: Arc::clone(network),
        profiles,
        config,
        source,
        execution: ExecutionConfig::new(NonZeroU32::MIN),
        world_id: WorldId::new(1),
        policy_selection,
    })
    .unwrap()
}

fn check_corrupted_object(
    objects: &laneflow_compiler::PortablePublicationCandidate,
    network: &SharedNetworkRevision,
) {
    let limits = FormatLimits::HARD;
    let artifact = objects.canonical_artifact().bytes();
    let mut corrupt = artifact.to_vec();
    corrupt[0] ^= 1;
    assert!(EditableDiffBase::try_new(corrupt.clone(), *network.canonical_origin()).is_err());
    assert!(
        check_post_emission_bundle(
            corrupt.as_slice(),
            objects.source_map().bytes(),
            objects.semantic_diff().bytes(),
            objects.expected_semantic_diff_base(),
            limits,
        )
        .is_err()
    );
}

pub fn cutover(world: &mut TrafficWorld, target: &Receipt<'_>) {
    let old = world.revision();
    let old_source = world.committed_source().clone();
    let diff = target.publication().objects().semantic_diff();
    let descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(*old.canonical_origin()),
        LfcaOriginBinding::from_canonical_origin(
            *target.publication().network().canonical_origin(),
        ),
        Some(SemanticDiffOriginBinding::new(
            SEMANTIC_DIFF_FORMAT_VERSION,
            diff.digest(),
            diff.byte_length(),
        )),
        MigrationPolicyKind::CrossRevisionDirect,
        world.world_binding(),
    );
    let limits = CutoverPreflightLimits::new(1_048_576);
    let transaction = CutoverTransactionLimits::default();

    // 工具交付不能跳过宿主准入。先错交旧来源，再对同一世界使用正确的目标。
    assert!(matches!(
        world.prepare_cross_revision_cutover(
            Arc::clone(target.publication().network()),
            old_source.clone(),
            &descriptor,
            diff.bytes(),
            &limits,
            &transaction,
        ),
        Err(laneflow_runtime::CutoverError::TargetSourceRevisionMismatch)
    ));
    assert!(Arc::ptr_eq(&world.revision(), &old));
    assert_eq!(world.committed_source(), &old_source);
    let source = editable(target);
    let prepared = world
        .prepare_cross_revision_cutover(
            Arc::clone(target.publication().network()),
            source.clone(),
            &descriptor,
            diff.bytes(),
            &limits,
            &transaction,
        )
        .unwrap();
    assert!(Arc::ptr_eq(&world.revision(), &old));
    let commit = prepared.commit(world).unwrap();
    assert_eq!(commit.world_generation, world.world_generation());
    assert!(Arc::ptr_eq(
        &world.revision(),
        target.publication().network()
    ));
    assert_eq!(world.committed_source(), &source);
}

/// 宿主从 LFRE 独立编译、建网与安装，检验附加提交条件的职责边界。
pub fn direct_install(
    module: laneflow_compiler::road_editing::RoadEditingModuleInput<'_>,
    options: laneflow_road_authoring::BuildOptions<'_>,
) -> laneflow_compiler::PortablePublicationCandidate {
    use laneflow_compiler::{
        CompilationUnitBuilder, Compiler, PortableDiffBase, emit_portable_candidate,
    };
    use laneflow_runtime::PublishedLfcaReference;

    let mut unit = CompilationUnitBuilder::new(options.profile);
    unit.add_road_editing_module(module).unwrap();
    let output = Compiler::new().compile(unit.build().unwrap()).unwrap();
    let objects = emit_portable_candidate(
        &output,
        options.provenance,
        options.format,
        PortableDiffBase::Genesis,
    )
    .unwrap();
    let bundle = check_post_emission_bundle(
        objects.canonical_artifact().bytes(),
        objects.source_map().bytes(),
        objects.semantic_diff().bytes(),
        objects.expected_semantic_diff_base(),
        options.format,
    )
    .unwrap();
    let network = laneflow_static_network::build_shared_network_revision(
        bundle.canonical_network_input(),
        options.network,
    )
    .unwrap();
    let origin = network.canonical_origin();
    let reference = PublishedLfcaReference::new(
        "fixture://direct",
        origin.canonical_artifact_digest(),
        origin.canonical_artifact_byte_length(),
        origin.network_revision(),
    )
    .unwrap();
    let world = install_with_source(&network, CommittedNetworkSource::Published { reference });
    assert_eq!(
        world.revision().network_revision(),
        objects.network_revision()
    );
    objects
}
