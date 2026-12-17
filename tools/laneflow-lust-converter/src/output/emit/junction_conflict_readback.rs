//! 从最终制品读出全部冲突区，与计划的让行和占用互斥逐个对照。

use std::collections::{BTreeMap, HashMap};

use laneflow_compiler::road_editing as re;
use laneflow_static_contract::{
    ConflictZoneOrdinal, EntityKind, LaneEdgeOrdinal, ParticipantStreamOrdinal,
    RightOfWayPolicySetOrdinal,
};
use laneflow_static_network::{ConflictPathAnchor, SharedNetworkRevision};

use super::{
    junction_exclusions::ProtectedPairs,
    junction_yield::{ConflictRelation, ConflictSide, JunctionConflict},
};
use crate::{CheckFault, Error, Result};

/// 一侧的机动，以及它准入所用的门在机动上的转换下标。
type Stage<'a> = (&'a str, u32);

/// 一侧的通道区间，以及这一侧是否让另一侧先行。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Passage {
    entry: ConflictPathAnchor,
    exit: ConflictPathAnchor,
    yields: bool,
}

/// 各冲突区的两侧，按机动排序。两侧都不让行的是占用互斥。
#[derive(Debug, Default, PartialEq)]
pub(super) struct Conflicts<'a>(BTreeMap<[Stage<'a>; 2], [Passage; 2]>);

impl<'a> Conflicts<'a> {
    pub(super) fn planned(conflicts: &[JunctionConflict<'a>]) -> Result<Self> {
        let mut rows = Self::default();
        for JunctionConflict { passages, relation } in conflicts {
            let side = |side: &ConflictSide<'a>, yields| -> Result<_> {
                let passage = Passage {
                    entry: anchor(&side.entry)?,
                    exit: anchor(&side.exit)?,
                    yields,
                };
                Ok(((side.stage.path, side.stage.transition), passage))
            };
            rows.insert([
                side(&passages.first, *relation == ConflictRelation::Yield)?,
                side(&passages.second, false)?,
            ])?;
        }
        Ok(rows)
    }

    /// `paths` 给出参与冲突的各条机动在制品里的车道边。
    ///
    /// # Errors
    /// 冲突区的一侧不是其中的机动，两侧不是恰好两条流，或没有策略适用时返回错误。
    pub(super) fn published(
        revision: &SharedNetworkRevision,
        paths: &HashMap<Vec<LaneEdgeOrdinal>, &'a str>,
    ) -> Result<Self> {
        let (traffic, network) = (revision.traffic(), revision.conflict());
        let policy = revision
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0));
        let mut rows = Self::default();
        for zone in 0..traffic.entity_counts().count(EntityKind::ConflictZone) {
            let zone = ConflictZoneOrdinal::from_raw(zone);
            let unexpected = |reason: &str| mismatch([format!("{zone:?}")], reason);
            let Some(&[a, b]) = network
                .conflict_zone(zone)
                .map(|view| view.participant_streams())
            else {
                return Err(unexpected("a zone does not join exactly two streams"));
            };
            let side = |stream: ParticipantStreamOrdinal, rival: ParticipantStreamOrdinal| {
                let view = network.participant_stream(stream)?;
                let path = traffic.maneuvers().maneuver_path(view.maneuver_path())?;
                let id = *paths.get(path.edges())?;
                let mut passages = view
                    .passages()
                    .iter()
                    .enumerate()
                    .filter(|(_, passage)| passage.conflict_zone() == zone);
                let (index, passage) = passages.next()?;
                if passages.next().is_some() {
                    return None;
                }
                let gate = traffic
                    .relations()
                    .maneuver_gate(passage.admission_gate())?;
                let policy = policy?;
                let mut yields = policy.stream_classes(stream).iter().map(|row| {
                    let (_, targets) = policy.yield_targets(stream, row.class(), index as u32)?;
                    Some(targets.iter().any(|target| target.stream() == rival))
                });
                let first = yields.next()??;
                yields.all(|other| other == Some(first)).then_some((
                    (id, gate.transition_index()),
                    Passage {
                        entry: passage.entry(),
                        exit: passage.exit(),
                        yields: first,
                    },
                ))
            };
            let (Some(a), Some(b)) = (side(a, b), side(b, a)) else {
                return Err(unexpected(
                    "a zone has no complete maneuver, gate or policy",
                ));
            };
            rows.insert([a, b])?;
        }
        Ok(rows)
    }

    /// # Errors
    /// 制品多出、缺少或改变了任何一个冲突区时返回错误。
    pub(super) fn verify(&self, planned: &Self) -> Result<()> {
        let keys = planned.0.keys().chain(self.0.keys());
        for key in keys {
            if planned.0.get(key) != self.0.get(key) {
                return Err(mismatch(
                    key.map(|(path, _)| path),
                    &format!(
                        "planned {:?}, published {:?}",
                        planned.0.get(key),
                        self.0.get(key)
                    ),
                ));
            }
        }
        Ok(())
    }

    /// 占用互斥的机动对。
    pub(super) fn exclusions(&self) -> ProtectedPairs {
        let mut pairs = ProtectedPairs::default();
        for ([(a, _), (b, _)], passages) in &self.0 {
            if passages.iter().all(|passage| !passage.yields) {
                pairs.insert(a, b);
            }
        }
        pairs
    }

    fn insert(&mut self, mut sides: [(Stage<'a>, Passage); 2]) -> Result<()> {
        sides.sort_by_key(|(stage, _)| *stage);
        let key = sides.map(|(stage, _)| stage);
        if self.0.insert(key, sides.map(|(_, row)| row)).is_some() {
            return Err(mismatch(
                key.map(|(path, _)| path),
                "two zones for one pair of gates",
            ));
        }
        Ok(())
    }
}

/// 制品以整毫米记录区间端点。
fn anchor(input: &re::PathAnchorInput) -> Result<ConflictPathAnchor> {
    match *input {
        re::PathAnchorInput::EdgeBoundary { boundary_index } => {
            Ok(ConflictPathAnchor::EdgeBoundary(boundary_index))
        }
        re::PathAnchorInput::Interior {
            path_edge_index,
            progress_meters,
        } => Ok(ConflictPathAnchor::Interior {
            path_edge_index,
            progress_millimetres: (progress_meters * 1_000.0).round() as u32,
        }),
        re::PathAnchorInput::Gate(_) => {
            Err(mismatch(["plan"], "a passage ends at an unresolved gate"))
        }
    }
}

fn mismatch<S: Into<String>>(subjects: impl IntoIterator<Item = S>, reason: &str) -> Error {
    let subjects: Vec<String> = subjects.into_iter().map(Into::into).collect();
    let message = format!("{subjects:?}: {reason}");
    CheckFault::PublishedConflictMismatch.at(subjects, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::emit::junction_yield::{ConflictPassages, ConflictStage};

    fn conflict<'a>(
        relation: ConflictRelation,
        [first, second]: [&'a str; 2],
    ) -> JunctionConflict<'a> {
        let side = |path, exit_m| ConflictSide {
            stage: ConflictStage {
                path,
                transition: 0,
            },
            entry: re::PathAnchorInput::EdgeBoundary { boundary_index: 1 },
            exit: re::PathAnchorInput::Interior {
                path_edge_index: 1,
                progress_meters: exit_m,
            },
        };
        JunctionConflict {
            passages: ConflictPassages {
                first: side(first, 4.2),
                second: side(second, 6.5),
                region: Vec::new(),
            },
            relation,
        }
    }

    fn rows<'a>(conflicts: &[(ConflictRelation, [&'a str; 2])]) -> Conflicts<'a> {
        let conflicts: Vec<_> = conflicts
            .iter()
            .map(|&(relation, pair)| conflict(relation, pair))
            .collect();
        Conflicts::planned(&conflicts).unwrap()
    }

    #[test]
    fn a_missing_or_mispaired_zone_is_not_accepted() {
        use ConflictRelation::{OccupancyOnly, Yield};

        let planned = rows(&[(OccupancyOnly, ["a", "b"]), (OccupancyOnly, ["c", "d"])]);
        planned.verify(&planned).unwrap();
        let exclusions = planned.exclusions();
        assert!(exclusions.contains("b", "a") && exclusions.contains("c", "d"));
        assert!(!exclusions.contains("a", "c"));
        for published in [
            rows(&[]),
            rows(&[(OccupancyOnly, ["a", "b"])]),
            // 数量相同，配错了对。
            rows(&[(OccupancyOnly, ["a", "c"]), (OccupancyOnly, ["b", "d"])]),
            rows(&[(Yield, ["a", "b"]), (OccupancyOnly, ["c", "d"])]),
            rows(&[
                (OccupancyOnly, ["a", "b"]),
                (OccupancyOnly, ["c", "d"]),
                (OccupancyOnly, ["a", "d"]),
            ]),
        ] {
            let error = published.verify(&planned).unwrap_err();
            assert_eq!(
                error.check_fault().map(|(fault, _)| fault),
                Some(CheckFault::PublishedConflictMismatch),
                "{published:?}"
            );
        }
        // 让行的方向也在对照之内，让行的机动对不算互斥。
        let yields = rows(&[(Yield, ["a", "b"])]);
        assert!(!yields.exclusions().contains("a", "b"));
        assert!(rows(&[(Yield, ["b", "a"])]).verify(&yields).is_err());
    }
}
