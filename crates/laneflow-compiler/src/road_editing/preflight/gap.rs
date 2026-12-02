use super::*;
use crate::road_editing::{
    BoundaryStation,
    boundary::{Owner, field},
    gap,
    model::local_key_valid,
};
use crate::{RoadEditingRelationKind as Relation, RoadEditingTableKind as Table};

pub(super) fn plan(owner: Owner<'_>) -> Plan {
    let count = owner
        .gaps()
        .iter()
        .map(|g| g.support().len())
        .max()
        .unwrap_or(0);
    Plan::ZERO
        .array::<(&str, usize)>(count)
        .array::<(u32, usize)>(owner.gaps().len())
}

pub(super) fn validate(
    owner: Owner<'_>,
    scope: wire::CrossSectionCoverage,
    ns: &str,
    doc: &str,
    imports: StringVector<'_>,
    usage: &mut RoadEditingPreflightCounts,
    limits: &PreflightScratch<'_>,
) -> Result<(), DiagnosticBundle> {
    let gaps = owner.gaps();
    if gaps.is_empty() {
        return Ok(());
    }
    let err = |name, relation, ordinal, path: &[_]| {
        invalid_combination(name, doc).with_fallback_primary_location(
            super::super::location::RoadEditingLocationFactory::invalid_owner_relation(
                ns, doc, owner, relation, ordinal, path,
            ),
        )
    };
    if scope != wire::CrossSectionCoverage::Complete {
        return Err(err(
            "laneGap.coverage",
            Relation::LaneGap,
            None,
            &[owner.gap_field()],
        ));
    }
    usage.require_relation_capacity(gaps.len(), limits)?;
    usage.charge_relation(gaps.len());
    let mut members = limits.collect(owner.members())?;
    members.sort_unstable();
    let mut keys = limits.collect(
        gaps.iter()
            .enumerate()
            .map(|(i, g)| (gap::left_index(&members, g).unwrap_or(u32::MAX), i)),
    )?;
    keys.sort_unstable();
    let mut support_ordinal = 0;
    for (i, &(left, wire_index)) in keys.iter().enumerate() {
        if left == u32::MAX
            || i > 0 && keys[i - 1].0 == left
            || keys.get(i + 1).is_some_and(|k| k.0 == left)
        {
            return Err(err(
                "laneGap.members",
                Relation::LaneGap,
                None,
                &[owner.gap_field()],
            ));
        }
        let g = gaps.get(wire_index);
        for m in [g.left(), g.right()] {
            usage.charge_reference(
                m.entity_reference(),
                if m.kind() == wire::BoundaryMemberKind::AuthoringLane {
                    3
                } else {
                    2
                },
                false,
                "laneGap.member",
                ns,
                imports,
                limits,
                doc,
            )?;
        }
        let width = [g.width().start_width_meters(), g.width().end_width_meters()];
        if !width.iter().all(|w| w.is_finite() && *w >= 0.) || width == [0.; 2] {
            return Err(err(
                "laneGap.width",
                Relation::LaneGap,
                Some(i as u32),
                &[field(Table::LaneGap, 2)],
            ));
        }
        let support = g.support();
        usage.require_relation_capacity(support.len(), limits)?;
        usage.charge_relation(support.len());
        usage.typed_ast_record_count = usage
            .typed_ast_record_count
            .saturating_add(3 + support.len() as u64);
        let mut names =
            limits.collect(support.iter().enumerate().map(|(j, s)| (s.local_key(), j)))?;
        names.sort_unstable();
        for (j, &(name, index)) in names.iter().enumerate() {
            if j > 0 && names[j - 1].0 == name || names.get(j + 1).is_some_and(|k| k.0 == name) {
                return Err(err(
                    "gapSupport.localKey",
                    Relation::LaneGap,
                    Some(i as u32),
                    &[field(Table::LaneGap, 3)],
                ));
            }
            let at = |name, id| {
                err(
                    name,
                    Relation::GapSupport,
                    Some(support_ordinal),
                    &[field(Table::GapSupport, id)],
                )
            };
            if !local_key_valid(name) {
                return Err(at("gapSupport.localKey", 0));
            }
            usage.charge_token(name, "gapSupport.localKey", limits, doc)?;
            let s = support.get(index);
            let lo = BoundaryStation::from_wire(s.low()).map_err(|_| at("gapSupport.low", 1))?;
            let hi = BoundaryStation::from_wire(s.high()).map_err(|_| at("gapSupport.high", 2))?;
            if matches!((lo,hi),(BoundaryStation::Fixed(a),BoundaryStation::Fixed(b)) if a>=b) {
                return Err(at("gapSupport.high", 2));
            }
            support_ordinal += 1;
        }
    }
    Ok(())
}
