use std::sync::Arc;

use laneflow_compiler::{
    AccessRuleInput, AccessRuleTargetInput, JunctionInput, JunctionReference, LaneEdgeInput,
    LaneEdgeReference, ManeuverPathInput, ManeuverPathReference, MovementInput, MovementReference,
    ParticipantClassInput, ParticipantClassReference, VehicleProfileInput,
    derive_canonical_stable_id_v1,
};
use laneflow_static_contract::{AccessEffect, EntityKindMarker, Ordinal, OrdinalKind, StableId};
use laneflow_static_network::SharedNetworkRevision;

use super::compiled_fixture::{add_standard_profiles, compile_revision, iidm};

pub(super) fn ordinal<K: EntityKindMarker + OrdinalKind>(
    revision: &SharedNetworkRevision,
    key: &str,
) -> Ordinal<K> {
    let id = derive_canonical_stable_id_v1(K::KIND, "city/runtime-coverage", key).unwrap();
    revision
        .identity()
        .ordinal(StableId::from_untyped(id))
        .expect(key)
}

pub(super) fn junction(reverse: bool, denied_edge: Option<&str>) -> Arc<SharedNetworkRevision> {
    compile_revision(|module| {
        add_standard_profiles(module);
        let freight = ParticipantClassReference::local("freight");
        module
            .add_participant_class(ParticipantClassInput {
                participant_class_key: "freight",
                extends: None,
            })
            .unwrap();
        module
            .add_vehicle_profile(VehicleProfileInput {
                vehicle_profile_key: "truck",
                participant_class: freight,
                geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
                iidm: iidm(),
            })
            .unwrap();

        let mut edges: [(&str, &[&str]); 9] = [
            ("approach", &["entry"]),
            (
                "entry",
                &["ordinary-a", "ordinary-b", "shared", "direct-exit"],
            ),
            ("ordinary-a", &[]),
            ("ordinary-b", &[]),
            ("direct-exit", &[]),
            ("shared", &["short", "long"]),
            ("short", &["exit"]),
            ("long", &["shared", "exit"]),
            ("exit", &[]),
        ];
        if reverse {
            edges.reverse();
        }
        for (name, next) in edges {
            let mut successors: Vec<_> =
                next.iter().copied().map(LaneEdgeReference::local).collect();
            if reverse {
                successors.reverse();
            }
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: name,
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 12.0,
                    successors: &successors,
                })
                .unwrap();
        }
        module
            .add_junction(JunctionInput {
                junction_key: "junction",
            })
            .unwrap();
        module
            .add_movement(MovementInput {
                movement_key: "through",
                junction: JunctionReference::local("junction"),
                directed_entry_approach_key: "west",
                directed_exit_approach_key: "east",
                turn_direction: None,
            })
            .unwrap();
        let mut paths: [(&str, &[&str], &str, AccessEffect); 3] = [
            ("shortcut", &["shared", "short"], "exit", AccessEffect::Deny),
            (
                "detour",
                &["shared", "long", "shared", "long"],
                "exit",
                AccessEffect::Allow,
            ),
            ("direct", &[], "direct-exit", AccessEffect::Deny),
        ];
        if reverse {
            paths.reverse();
        }
        for (key, internal, exit, effect) in paths {
            let internal: Vec<_> = internal
                .iter()
                .copied()
                .map(LaneEdgeReference::local)
                .collect();
            module
                .add_maneuver_path(ManeuverPathInput {
                    maneuver_path_key: key,
                    movement: MovementReference::local("through"),
                    entry_edge: LaneEdgeReference::local("entry"),
                    internal_edges: &internal,
                    exit_edge: LaneEdgeReference::local(exit),
                })
                .unwrap();
            module
                .add_access_rule(AccessRuleInput {
                    access_rule_key: key,
                    target: AccessRuleTargetInput::ManeuverPath(ManeuverPathReference::local(key)),
                    effect,
                    participant_classes: &[freight],
                    regulation: None,
                    priority: 0,
                })
                .unwrap();
        }
        if let Some(key) = denied_edge {
            module
                .add_access_rule(AccessRuleInput {
                    access_rule_key: "deny-edge",
                    target: AccessRuleTargetInput::LaneEdge(LaneEdgeReference::local(key)),
                    effect: AccessEffect::Deny,
                    participant_classes: &[freight],
                    regulation: None,
                    priority: 0,
                })
                .unwrap();
        }
    })
}
