//! 将原连接的通行权与实际信号相位、同相来车及内门占用证据绑定。

use crate::ModelFault;
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
};

use crate::{
    Result,
    convert::signals::{SignalArmAuthority, SignalGreenAuthority},
    output::model::Signals,
    sumo::SUMO_ID_PREFIX,
};

use super::{RequestBindings, SourceContinuationEvidence, SourceRequestEvidence, invalid};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PhaseAspect {
    Red,
    Yellow,
    ProtectedGreen,
    PermissiveGreen,
}

struct BoundPhase<'a> {
    id: &'a str,
    duration_ms: u64,
    aspect: PhaseAspect,
}

struct BoundArm<'a> {
    source: &'a SignalArmAuthority,
    phases: Vec<BoundPhase<'a>>,
}

fn bind_arms<'a>(
    signals: &'a Signals,
    retained_groups: &HashSet<String>,
    phase_authority: &'a [SignalArmAuthority],
) -> Result<HashMap<&'a str, BoundArm<'a>>> {
    let controllers: HashMap<_, _> = signals
        .controllers
        .iter()
        .map(|controller| (controller.id.as_str(), controller))
        .collect();
    let mut arms = HashMap::new();
    for arm in phase_authority
        .iter()
        .filter(|arm| retained_groups.contains(&arm.signal_group_id))
    {
        let path = arm.maneuver_path_id.as_str();
        let owner = format!("{SUMO_ID_PREFIX}{}", arm.controller_id);
        let controller = controllers
            .get(owner.as_str())
            .filter(|controller| controller.group_ids.contains(&arm.signal_group_id))
            .ok_or_else(|| {
                invalid(
                    ModelFault::SourceSignalEvidence,
                    path,
                    "source arm signal group does not belong to its controller",
                )
            })?;
        if controller.phases.len() != arm.phase_green_authority.len() {
            return Err(invalid(
                ModelFault::SourceSignalEvidence,
                path,
                "source arm does not cover the controller's phases",
            ));
        }
        let mut phases = Vec::with_capacity(controller.phases.len());
        for (phase, authority) in controller.phases.iter().zip(&arm.phase_green_authority) {
            let mut matching = phase
                .states
                .iter()
                .filter(|row| row.group_id == arm.signal_group_id);
            let lamp = matching.next().map(|row| row.aspect);
            let aspect = match (lamp, authority) {
                (Some("green"), Some(SignalGreenAuthority::Protected)) => {
                    PhaseAspect::ProtectedGreen
                }
                (Some("green"), Some(SignalGreenAuthority::Permissive)) => {
                    PhaseAspect::PermissiveGreen
                }
                (Some("yellow"), None) => PhaseAspect::Yellow,
                (Some("red"), None) => PhaseAspect::Red,
                _ => {
                    return Err(invalid(
                        ModelFault::SourceSignalEvidence,
                        path,
                        &format!(
                            "source green authority does not match the adopted lamp in phase {:?}",
                            phase.id
                        ),
                    ));
                }
            };
            if matching.next().is_some() {
                return Err(invalid(
                    ModelFault::SourceSignalEvidence,
                    path,
                    &format!("duplicate group state in phase {:?}", phase.id),
                ));
            }
            phases.push(BoundPhase {
                id: &phase.id,
                duration_ms: phase.duration_ms,
                aspect,
            });
        }
        if arms
            .insert(
                path,
                BoundArm {
                    source: arm,
                    phases,
                },
            )
            .is_some()
        {
            return Err(invalid(
                ModelFault::SourceSignalEvidence,
                path,
                "duplicate source phase authority for maneuver",
            ));
        }
    }
    Ok(arms)
}

/// 同一控制器方可按相位位置对照。独立控制器与无信号对手保留未对齐的身份。
fn same_phase_targets(
    bound_arms: &HashMap<&str, BoundArm<'_>>,
    subject: &BoundArm<'_>,
    index: usize,
    target_paths: &[&str],
) -> String {
    let mut protected = Vec::new();
    let mut permissive = Vec::new();
    let mut yellow = Vec::new();
    let mut red = Vec::new();
    let mut unaligned = Vec::new();
    for &target in target_paths {
        let Some(arm) = bound_arms
            .get(target)
            .filter(|arm| arm.source.controller_id == subject.source.controller_id)
        else {
            unaligned.push(target);
            continue;
        };
        let links = match arm.phases[index].aspect {
            PhaseAspect::ProtectedGreen => &mut protected,
            PhaseAspect::PermissiveGreen => &mut permissive,
            PhaseAspect::Yellow => &mut yellow,
            PhaseAspect::Red => &mut red,
        };
        links.push(arm.source.link_index);
    }
    format!(
        "protected links {protected:?}, permissive links {permissive:?}, yellow links {yellow:?}, red links {red:?}, unaligned paths {unaligned:?}"
    )
}

/// 来源许可绿没有可执行的相位准入。每条这样的机动交给 `report` 一次，由它决定是否
/// 在这一处停止。
pub(super) fn require_executable_admission(
    signals: &Signals,
    retained_groups: &HashSet<String>,
    phase_authority: &[SignalArmAuthority],
    requests: Option<&RequestBindings>,
    report: &mut dyn FnMut(crate::Error) -> Result<()>,
) -> Result<()> {
    let arms = bind_arms(signals, retained_groups, phase_authority)?;
    // 沿原控制源的顺序诊断，避免索引查找顺序改变首个阻断。
    for subject in phase_authority
        .iter()
        .filter_map(|source| arms.get(source.maneuver_path_id.as_str()))
        .filter(|arm| {
            arm.phases
                .iter()
                .any(|phase| phase.aspect == PhaseAspect::PermissiveGreen)
        })
    {
        report(permissive_green(subject, &arms, requests))?;
    }
    Ok(())
}

fn permissive_green(
    subject: &BoundArm<'_>,
    arms: &HashMap<&str, BoundArm<'_>>,
    requests: Option<&RequestBindings>,
) -> crate::Error {
    let path = &subject.source.maneuver_path_id;
    let mut reason = format!(
        "source permissive green requires executable phase admission authority (controller {:?}, link {}, source green phases)",
        subject.source.controller_id, subject.source.link_index,
    );
    let Some(requests) = requests else {
        return invalid(ModelFault::PermissiveGreenUnqualified, path, &reason)
            .rejected(crate::RejectionCode::SourcePermissiveGreen, [path.as_str()]);
    };
    let continuation = requests.source_continuation(path);
    let parent_targets = match requests.source_request(path) {
        SourceRequestEvidence::Complete(request)
            if request.pairs.iter().all(|pair| {
                !pair.source_yields || (!pair.target_yields && pair.source_foe && pair.target_foe)
            }) =>
        {
            Some(
                request
                    .pairs
                    .into_iter()
                    .filter(|pair| pair.source_yields)
                    .map(|pair| pair.target_path_id)
                    .collect::<Vec<_>>(),
            )
        }
        _ => None,
    };
    for (index, phase) in subject.phases.iter().enumerate().filter(|(_, phase)| {
        matches!(
            phase.aspect,
            PhaseAspect::ProtectedGreen | PhaseAspect::PermissiveGreen
        )
    }) {
        let parent = parent_targets.as_ref().map_or_else(
            || "unbound".to_owned(),
            |targets| same_phase_targets(arms, subject, index, targets),
        );
        let _ = write!(
            reason,
            " | {:?} {:?}, {} ms, parent targets {parent}",
            phase.id, phase.aspect, phase.duration_ms
        );
        if let SourceContinuationEvidence::Complete(stages) = continuation {
            for stage in stages {
                let paths = stage
                    .approach_path_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                let approaches = same_phase_targets(arms, subject, index, &paths);
                let _ = write!(
                    reason,
                    ", interior {:?} approaches {approaches}",
                    stage.junction_id
                );
            }
        }
    }
    match continuation {
        SourceContinuationEvidence::Complete(stages) => {
            for stage in stages {
                let _ = write!(
                    reason,
                    " | source interior continuation from {:?} to {:?} with {} approaching paths and {} source lanes requiring occupancy checks",
                    stage.preceding_lane_id,
                    stage.continuation_lane_id,
                    stage.approach_path_ids.len(),
                    stage.occupied_lanes.len(),
                );
            }
        }
        SourceContinuationEvidence::Unbound => {
            reason.push_str(" | unbound source interior continuation")
        }
        SourceContinuationEvidence::Absent => {}
    }
    invalid(ModelFault::PermissiveGreenUnqualified, path, &reason)
        .rejected(crate::RejectionCode::SourcePermissiveGreen, [path.as_str()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        convert::{
            junction::{StubWeldGate, normalize_junctions},
            signals::convert_signals,
        },
        source::verify::prepare_verified_lust_inputs,
        sumo::{parse_sumo_network_xml, parse_tll_static_xml},
    };

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_source_keeps_the_distinct_10130_lamps_and_admission_phases() {
        let checkout =
            std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&checkout).unwrap();
        let network = parse_sumo_network_xml(source.net_xml()).unwrap();
        let programs = parse_tll_static_xml(source.tll_xml()).unwrap();
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted).unwrap();
        let requests = RequestBindings::new(&network, &topology);
        let converted = convert_signals(&network, &programs, &topology.path_by_connection).unwrap();
        let controller = converted
            .signals
            .controllers
            .iter()
            .find(|controller| controller.id == "sumo:-10130")
            .unwrap();
        let groups = controller.group_ids.iter().cloned().collect();
        let arms = bind_arms(&converted.signals, &groups, &converted.phase_authority).unwrap();
        assert_eq!(arms.len(), 16);
        let subject = arms
            .values()
            .find(|arm| arm.source.link_index == 12)
            .unwrap();
        assert!(
            subject
                .source
                .maneuver_path_id
                .ends_with("::-10130_12_0.:-10130_18_0")
        );
        assert_eq!(
            subject
                .phases
                .iter()
                .map(|phase| (phase.duration_ms, phase.aspect))
                .collect::<Vec<_>>(),
            [
                (31_000, PhaseAspect::PermissiveGreen),
                (4_000, PhaseAspect::PermissiveGreen),
                (6_000, PhaseAspect::ProtectedGreen),
                (4_000, PhaseAspect::Yellow),
                (31_000, PhaseAspect::Red),
                (4_000, PhaseAspect::Red),
                (6_000, PhaseAspect::Red),
                (4_000, PhaseAspect::Red),
            ],
        );
        let path = &subject.source.maneuver_path_id;
        let SourceContinuationEvidence::Complete([stage]) = requests.source_continuation(path)
        else {
            panic!("missing source continuation stage")
        };
        let approach = stage
            .approach_path_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let [can_approach, yellow, red] =
            [0, 1, 2].map(|index| same_phase_targets(&arms, subject, index, &approach));
        assert!(
            can_approach.contains("protected links [0, 1, 2, 3]"),
            "{can_approach}"
        );
        assert!(yellow.contains("yellow links [0, 1, 2, 3]"), "{yellow}");
        assert!(red.contains("red links [0, 1, 2, 3]"), "{red}");
        let occupied = stage
            .occupied_lanes
            .iter()
            .map(|lane| lane.lane_id.as_str())
            .collect::<Vec<_>>();
        assert!(occupied.contains(&"sumo::-10130_17_0"));
        assert_eq!(occupied.len(), 8);

        let mut altered_authority = converted.phase_authority.clone();
        let altered = altered_authority
            .iter_mut()
            .find(|arm| arm.maneuver_path_id == *path)
            .unwrap();
        altered.phase_green_authority[3] = Some(SignalGreenAuthority::Protected);
        let error = bind_arms(&converted.signals, &groups, &altered_authority)
            .err()
            .expect("yellow accepted a green authority");
        assert_eq!(
            error.model_fault(),
            Some((ModelFault::SourceSignalEvidence, vec![path.as_str()])),
            "{error}"
        );
        assert!(error.to_string().contains("sumo:-10130:phase-3"), "{error}");
    }
}
