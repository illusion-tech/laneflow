//! 受来源信号控制的入口门在各相位的通行等级，以及制品读回后的核对。

use std::collections::{BTreeMap, HashMap, HashSet};

use laneflow_compiler::GateInterpretation;
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, ManeuverGateOrdinal, RightOfWayPolicySetOrdinal,
};
use laneflow_static_network::SharedNetworkRevision;

use crate::{
    CheckFault, ModelFault, Result,
    convert::signals::{SignalArmAuthority, SignalGreenAuthority},
    output::{
        model::{ManeuverGate, Signals},
        report::YieldingGreenPhase,
    },
    sumo::SUMO_ID_PREFIX,
};

use super::invalid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PhaseAspect {
    Red,
    Yellow,
    ProtectedGreen,
    PermissiveGreen,
}

struct BoundPhase<'a> {
    id: &'a str,
    #[cfg(test)]
    duration_ms: u64,
    aspect: PhaseAspect,
}

struct BoundArm<'a> {
    controller: &'a str,
    #[cfg(test)]
    source: &'a SignalArmAuthority,
    phases: Vec<BoundPhase<'a>>,
}

/// 一道受来源信号控制的入口门在各相位的通行等级。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::output::emit) struct SignalAdmission {
    pub controller_id: String,
    /// 按控制器的相位顺序给出相位身份和等级。黄灯和红灯没有等级。
    phases: Vec<(String, Option<SignalGreenAuthority>)>,
    pub yielding_greens: Vec<YieldingGreenPhase>,
}

impl SignalAdmission {
    /// 取得该等级的绿灯相位。
    pub fn phases_at(&self, level: SignalGreenAuthority) -> Vec<&str> {
        self.phases
            .iter()
            .filter(|(_, found)| *found == Some(level))
            .map(|(id, _)| id.as_str())
            .collect()
    }

    pub fn interpretation(&self) -> GateInterpretation {
        let has = |level| self.phases.iter().any(|(_, found)| *found == Some(level));
        match (
            has(SignalGreenAuthority::Protected),
            has(SignalGreenAuthority::Permissive),
        ) {
            (true, true) => GateInterpretation::PhasedGroup,
            (false, true) => GateInterpretation::PermissiveGroup,
            (true, false) => GateInterpretation::ProtectedGroup,
            // 没有绿灯相位的门从不放行，两种等级没有差别。
            (false, false) => GateInterpretation::ProtectedGroup,
        }
    }

    /// 两道门是否可能同时受保护。不同控制器的相位没有同步关系，两侧各有保护相位时即算可能。
    pub fn both_protected(&self, other: &Self) -> bool {
        let [ours, theirs] =
            [self, other].map(|gate| gate.phases_at(SignalGreenAuthority::Protected));
        if self.controller_id == other.controller_id {
            ours.iter().any(|phase| theirs.contains(phase))
        } else {
            !ours.is_empty() && !theirs.is_empty()
        }
    }
}

/// 在停止线处让行的机动和它让的机动。
#[derive(Clone, Copy)]
pub(super) struct EntryYield<'a> {
    pub yielding: &'a str,
    pub priority: &'a str,
    /// 对方在内部机动门让行。它的入口转红后，车辆仍可能停在路口内。
    pub waits_inside: bool,
}

/// 各受控机动的入口门等级，以机动身份为键。
///
/// 受保护的门跳过让行间隙求值，所以让行对象可能驶入或通过的保护绿改为许可。
///
/// # Errors
/// 来源通行权与所采用的灯色不一致时返回错误。
pub(super) fn signal_admissions<'a>(
    signals: &Signals,
    phase_authority: &[SignalArmAuthority],
    entry_yields: impl IntoIterator<Item = EntryYield<'a>>,
) -> Result<HashMap<String, SignalAdmission>> {
    let groups = signals
        .maneuver_gates
        .iter()
        .filter_map(|gate| gate.signal_control.group_id().map(str::to_owned))
        .collect();
    let arms = bind_arms(signals, &groups, phase_authority)?;
    let mut rivals = BTreeMap::<&str, Vec<EntryYield<'_>>>::new();
    for entry in entry_yields {
        rivals.entry(entry.yielding).or_default().push(entry);
    }
    let mut admissions = HashMap::with_capacity(arms.len());
    for (&path, arm) in &arms {
        let mut yielding_greens = Vec::new();
        let phases = arm
            .phases
            .iter()
            .enumerate()
            .map(|(index, phase)| {
                let level = match phase.aspect {
                    PhaseAspect::ProtectedGreen => {
                        let yield_to: Vec<_> = rivals
                            .get(path)
                            .into_iter()
                            .flatten()
                            .filter(|rival| {
                                rival.waits_inside || may_enter(&arms, arm, index, rival.priority)
                            })
                            .map(|rival| rival.priority.to_owned())
                            .collect();
                        if yield_to.is_empty() {
                            Some(SignalGreenAuthority::Protected)
                        } else {
                            yielding_greens.push(YieldingGreenPhase {
                                phase: phase.id.to_owned(),
                                yield_to,
                            });
                            Some(SignalGreenAuthority::Permissive)
                        }
                    }
                    PhaseAspect::PermissiveGreen => Some(SignalGreenAuthority::Permissive),
                    PhaseAspect::Yellow | PhaseAspect::Red => None,
                };
                (phase.id.to_owned(), level)
            })
            .collect();
        admissions.insert(
            path.to_owned(),
            SignalAdmission {
                controller_id: arm.controller.to_owned(),
                phases,
                yielding_greens,
            },
        );
    }
    Ok(admissions)
}

/// `rival` 在 `arm` 的第 `index` 个相位是否可能驶入。`arm` 紧接其后的黄灯沿用这个绿灯的等级，
/// 一并计入。不受信号控制或属于另一控制器的机动没有可对照的相位，按可能驶入处理。
fn may_enter(
    arms: &HashMap<&str, BoundArm<'_>>,
    arm: &BoundArm<'_>,
    index: usize,
    rival: &str,
) -> bool {
    let Some(rival) = arms
        .get(rival)
        .filter(|rival| rival.controller == arm.controller)
    else {
        return true;
    };
    let count = arm.phases.len();
    let yellows = (1..count)
        .map(|step| (index + step) % count)
        .take_while(|&phase| arm.phases[phase].aspect == PhaseAspect::Yellow);
    std::iter::once(index)
        .chain(yellows)
        .any(|phase| rival.phases[phase].aspect != PhaseAspect::Red)
}

/// 核对来源通行权覆盖所用信号组的全部相位，并与灯色一致。
pub(super) fn check_phase_authority(
    signals: &Signals,
    retained_groups: &HashSet<String>,
    phase_authority: &[SignalArmAuthority],
) -> Result<()> {
    bind_arms(signals, retained_groups, phase_authority).map(drop)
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
                #[cfg(test)]
                duration_ms: phase.duration_ms,
                aspect,
            });
        }
        if arms
            .insert(
                path,
                BoundArm {
                    controller: &controller.id,
                    #[cfg(test)]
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

/// 计划的等级与制品的第一处差异。`level_at` 给出制品在某个相位的有效解释。没有计划的门须不受
/// 控制。
fn level_difference(
    planned: Option<&SignalAdmission>,
    published: GateInterpretation,
    level_at: impl Fn(usize) -> Option<GateInterpretation>,
) -> Option<String> {
    let expected = planned.map_or(
        GateInterpretation::Uncontrolled,
        SignalAdmission::interpretation,
    );
    if published != expected {
        return Some(format!("planned {expected:?}, published {published:?}"));
    }
    let phases = planned.map_or(&[][..], |admission| &admission.phases);
    phases
        .iter()
        .enumerate()
        .find_map(|(position, (phase, level))| {
            let level = match (*level)? {
                SignalGreenAuthority::Protected => GateInterpretation::ProtectedGroup,
                SignalGreenAuthority::Permissive => GateInterpretation::PermissiveGroup,
            };
            let found = level_at(position);
            (found != Some(level))
                .then(|| format!("phase {phase:?} planned {level:?}, published {found:?}"))
        })
}

/// 从制品逐门核对解释和各绿灯相位的等级。`paths` 给出各机动在制品里的车道边。
///
/// # Errors
/// 制品缺少计划的门、多出没有计划的门，或门的解释与计划不同时返回错误。
pub(super) fn verify_published_gates(
    revision: &SharedNetworkRevision,
    paths: &HashMap<Vec<LaneEdgeOrdinal>, &str>,
    gates: &[ManeuverGate],
    admissions: &HashMap<String, SignalAdmission>,
) -> Result<()> {
    let mismatch = |subject: String, reason: &str| {
        let message = format!("published gate {subject:?}: {reason}");
        CheckFault::PublishedGateLevelMismatch.at([subject], message)
    };
    let mut planned: HashMap<_, _> = gates
        .iter()
        .map(|gate| {
            (
                (gate.maneuver_path_id.as_str(), gate.transition_index),
                gate.signal_control.group_id().is_some(),
            )
        })
        .collect();
    let traffic = revision.traffic();
    let policy = revision
        .policy()
        .policy(RightOfWayPolicySetOrdinal::from_raw(0))
        .ok_or_else(|| mismatch("policy".to_owned(), "missing right-of-way policy"))?;
    for raw in 0..traffic.entity_counts().count(EntityKind::ManeuverGate) {
        let ordinal = ManeuverGateOrdinal::from_raw(raw);
        let found = traffic
            .relations()
            .maneuver_gate(ordinal)
            .and_then(|view| {
                let path = traffic.maneuvers().maneuver_path(view.path())?;
                Some((*paths.get(path.edges())?, view.transition_index()))
            })
            .and_then(|key| Some((key.0, planned.remove(&key)?)));
        let Some((id, signalled)) = found else {
            return Err(mismatch(format!("{ordinal:?}"), "no planned gate"));
        };
        let admission = if signalled {
            let admission = admissions
                .get(id)
                .ok_or_else(|| mismatch(id.to_owned(), "missing planned signal admission"))?;
            Some(admission)
        } else {
            None
        };
        // 机动经过禁止小客车的车道时，没有类别可以进入，这道门也就没有规则单元，等级不起作用。允许
        // 进入而缺少规则的门，共享路网在构建时已经拒绝。
        for rule in policy.gate_classes(ordinal) {
            let level_at = |position| policy.gate_interpretation_at(*rule, position);
            if let Some(reason) = level_difference(admission, rule.interpretation(), level_at) {
                return Err(mismatch(id.to_owned(), &reason));
            }
        }
    }
    if let Some((id, _)) = planned.into_keys().min() {
        return Err(mismatch(id.to_owned(), "planned gate is missing"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        convert::{
            junction::{
                RequestBindings, StubWeldGate, normalize_junctions,
                requests::SourceContinuationEvidence,
            },
            signals::convert_signals,
        },
        source::verify::prepare_verified_lust_inputs,
        sumo::{parse_sumo_network_xml, parse_tll_static_xml},
    };

    #[test]
    fn a_published_level_that_differs_from_the_plan_is_found() {
        use GateInterpretation::{PermissiveGroup, PhasedGroup, ProtectedGroup, Uncontrolled};
        use SignalGreenAuthority::{Permissive, Protected};

        let admission = SignalAdmission {
            controller_id: "sumo:K".to_owned(),
            phases: [Some(Permissive), Some(Protected), None, None]
                .into_iter()
                .enumerate()
                .map(|(index, level)| (format!("sumo:K:phase-{index}"), level))
                .collect(),
            yielding_greens: Vec::new(),
        };
        let difference = |interpretation, levels: [GateInterpretation; 4]| {
            level_difference(Some(&admission), interpretation, |position| {
                levels.get(position).copied()
            })
        };
        // 黄灯和红灯的有效解释不在核对之内。
        let levels = [
            PermissiveGroup,
            ProtectedGroup,
            ProtectedGroup,
            PermissiveGroup,
        ];
        assert_eq!(difference(PhasedGroup, levels), None);
        for interpretation in [ProtectedGroup, PermissiveGroup, Uncontrolled] {
            assert!(difference(interpretation, levels).is_some());
        }
        let swapped = [
            ProtectedGroup,
            PermissiveGroup,
            ProtectedGroup,
            PermissiveGroup,
        ];
        let reason = difference(PhasedGroup, swapped).unwrap();
        assert!(reason.contains("sumo:K:phase-0"), "{reason}");
        assert!(level_difference(Some(&admission), PhasedGroup, |_| None).is_some());
        // 没有计划等级的门须不受控制。
        assert_eq!(level_difference(None, Uncontrolled, |_| None), None);
        assert!(level_difference(None, ProtectedGroup, |_| None).is_some());
    }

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
        let approaching: Vec<_> = stage
            .approach_path_ids
            .iter()
            .map(|id| &arms[id.as_str()])
            .collect();
        let mut links: Vec<_> = approaching
            .iter()
            .map(|arm| arm.source.link_index)
            .collect();
        links.sort_unstable();
        assert_eq!(links, [0, 1, 2, 3]);
        for (index, aspect) in [
            PhaseAspect::ProtectedGreen,
            PhaseAspect::Yellow,
            PhaseAspect::Red,
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                approaching
                    .iter()
                    .all(|arm| arm.phases[index].aspect == aspect)
            );
        }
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
