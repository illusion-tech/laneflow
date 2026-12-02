//! 相邻车道间隔的规范来源顺序和贡献位置。宽度及支撑使用独立身份。
use super::boundary::{MemberEntry, Owner, RowSource, field, member_pair_index};
use super::{BoundaryStation, location::RoadEditingLocationFactory};
use crate::declaration::AuthoringWidthProfile;
use crate::{
    RoadEditingPropertyStep as Step, RoadEditingRelationKind as Relation,
    RoadEditingRelationOccurrence, RoadEditingStructKind as Struct, RoadEditingTableKind as Table,
};
use laneflow_road_editing_wire::{
    generated::lane_flow::road_editing::v1 as wire,
    runtime::{ForwardsUOffset, Vector},
};
use laneflow_static_contract::EntityKind;
use std::sync::Arc;

#[derive(Debug, PartialEq)]
pub(crate) struct Support {
    pub key: Box<str>,
    pub ends: [BoundaryStation; 2],
    pub source: RowSource,
}

impl Support {
    pub(crate) fn station_source(&self, i: usize) -> crate::SourceLocation {
        self.source.primary.with_property([
            field(Table::GapSupport, 1 + i as u16),
            Step::StructMember {
                structure: Struct::BoundaryStation,
                member_id: u8::from(matches!(self.ends[i], BoundaryStation::Fixed(_))),
            },
        ])
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Gap {
    pub left: u32,
    pub width: AuthoringWidthProfile,
    pub source: RowSource,
    pub support: Box<[Support]>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct GapRow {
    pub section_element: Option<u32>,
    pub declaration: Arc<Gap>,
    pub widths_mm: [u32; 2],
    /// 沿用来源的名称顺序。
    pub stations: Box<[[(u64, u32); 2]]>,
}

impl Owner<'_> {
    pub(super) fn gap_field(self) -> Step {
        match self {
            Self::Corridor(_) => field(Table::RoadCorridor, 11),
            Self::Section(_) => field(Table::RoadSection, 6),
        }
    }
}

impl<'a> Owner<'a> {
    pub(super) fn gaps(self) -> Vector<'a, ForwardsUOffset<wire::LaneGap<'a>>> {
        match self {
            Self::Corridor(c) => c.lane_gaps(),
            Self::Section(s) => s.lane_gaps(),
        }
    }
}

pub(super) fn left_index(members: &[MemberEntry<'_>], g: wire::LaneGap<'_>) -> Option<u32> {
    let kind = g.left().kind();
    if !matches!(
        kind,
        wire::BoundaryMemberKind::AuthoringLane | wire::BoundaryMemberKind::RoadSection
    ) || g.right().kind() != kind
    {
        return None;
    }
    member_pair_index(members, g.left(), g.right())
}

pub(super) fn lower(owner: Owner<'_>, loc: &RoadEditingLocationFactory) -> Box<[Arc<Gap>]> {
    if owner.gaps().is_empty() {
        return Box::new([]);
    }
    let mut members: Vec<_> = owner.members().collect();
    members.sort_unstable();
    let mut gaps: Vec<_> = owner
        .gaps()
        .iter()
        .map(|g| (left_index(&members, g).expect("checked lane gap"), g))
        .collect();
    gaps.sort_unstable_by_key(|(left, _)| *left);
    let (road, section) = owner.address();
    let parents = [road];
    let (kind, keys, key) = match section {
        Some(s) => (EntityKind::RoadSection, &parents[..], s),
        None => (EntityKind::RoadCorridor, &parents[..0], road),
    };
    let location = |relation, ordinal, path: &[Step]| {
        loc.owner_local(
            kind,
            keys,
            key,
            relation,
            RoadEditingRelationOccurrence::CanonicalSetOrdinal(ordinal),
            path,
            None,
        )
    };
    let mut support_ordinal = 0;
    gaps.into_iter()
        .enumerate()
        .map(|(i, (left, g))| {
            let at = |path: &[Step]| location(Relation::LaneGap, i as u32, path);
            let mut contributing = Vec::with_capacity(6);
            for side in 0..2 {
                for leaf in 0..2 {
                    contributing.push(at(&[
                        field(Table::LaneGap, side),
                        field(Table::BoundaryMember, leaf),
                    ]));
                }
            }
            for member_id in 0..2 {
                contributing.push(at(&[
                    field(Table::LaneGap, 2),
                    Step::StructMember {
                        structure: Struct::LinearWidthProfile,
                        member_id,
                    },
                ]));
            }
            let mut supports: Vec<_> = g.support().iter().collect();
            supports.sort_unstable_by_key(|s| s.local_key().as_bytes());
            let support = supports
                .into_iter()
                .map(|s| {
                    let ordinal = support_ordinal;
                    support_ordinal += 1;
                    let at = |path: &[Step]| location(Relation::GapSupport, ordinal, path);
                    let ends = [s.low(), s.high()]
                        .map(|end| BoundaryStation::from_wire(end).expect("checked gap support"));
                    let mut contributing = Vec::with_capacity(4);
                    for (i, end) in ends.iter().enumerate() {
                        let f = field(Table::GapSupport, 1 + i as u16);
                        for member_id in 0..=u8::from(matches!(end, BoundaryStation::Fixed(_))) {
                            contributing.push(at(&[
                                f,
                                Step::StructMember {
                                    structure: Struct::BoundaryStation,
                                    member_id,
                                },
                            ]));
                        }
                    }
                    Support {
                        key: s.local_key().into(),
                        ends,
                        source: RowSource {
                            primary: at(&[field(Table::GapSupport, 0)]),
                            contributing: contributing.into_boxed_slice(),
                        },
                    }
                })
                .collect();
            Arc::new(Gap {
                left,
                width: AuthoringWidthProfile {
                    start_width_meters: g.width().start_width_meters(),
                    end_width_meters: g.width().end_width_meters(),
                },
                source: RowSource {
                    primary: at(&[field(Table::LaneGap, 2)]),
                    contributing: contributing.into_boxed_slice(),
                },
                support,
            })
        })
        .collect()
}
