//! 用首次失败制品的固定外道读回筛选局部接点。

use crate::output::{
    emit::junction_regeneration::JunctionStation,
    proximity::{self, Lane},
};

use super::{
    InteractionTrace, Point, TraceGeometry,
    trace::{InteractionTraces, TraceEdge, source_connector_for_attachments},
};

#[derive(Debug)]
pub(crate) struct FixedExternalContact {
    pub(crate) path_id: String,
    pub(crate) owner_id: String,
    pub(crate) peer_id: String,
    maneuver_source: Vec<TraceEdge>,
    peer_source: Vec<Point>,
    peer_published: Vec<Point>,
    peer_source_width_m: f64,
    peer_published_width_m: f64,
    connector_width_m: f64,
}

impl FixedExternalContact {
    pub(super) fn from_readback(
        traces: &InteractionTraces,
        left: &InteractionTrace<'_>,
        right: &InteractionTrace<'_>,
    ) -> Option<Self> {
        let (connector, peer) = match (left.maneuver, right.maneuver) {
            (true, false) => (left, right),
            (false, true) => (right, left),
            _ => return None,
        };
        if connector.start.0 == peer.id || connector.end.0 == peer.id {
            return None;
        }
        let maneuver = &traces.maneuvers[connector.id];
        Some(Self {
            path_id: connector.id.to_owned(),
            owner_id: maneuver.owner_id.clone(),
            peer_id: peer.id.to_owned(),
            maneuver_source: maneuver.source.clone(),
            peer_source: peer.source.points.clone(),
            peer_published: peer.published.points.clone(),
            peer_source_width_m: peer.source.width,
            peer_published_width_m: peer.published.width,
            connector_width_m: connector.published.width,
        })
    }

    /// 预筛使用首次实编读回的对侧几何。最终仍须联合编译和完整读回。
    pub(crate) fn accepts(
        &self,
        entry: JunctionStation,
        exit: JunctionStation,
        points: &[Point],
        work: &mut usize,
    ) -> bool {
        let Ok(edges) = source_connector_for_attachments(&self.maneuver_source, entry, exit) else {
            return false;
        };
        let Ok(source) = TraceGeometry::new(&self.path_id, &edges) else {
            return false;
        };
        if !source.uniform_width {
            return false;
        }
        let published: Vec<_> = points
            .iter()
            .map(|p| p.map(|value| f64::from(value as f32)))
            .collect();
        proximity::pair_with_widths(
            Lane {
                source: &source.points,
                published: &published,
                width_m: source.width,
            },
            Lane {
                source: &self.peer_source,
                published: &self.peer_published,
                width_m: self.peer_source_width_m,
            },
            [self.connector_width_m, self.peer_published_width_m],
            work,
        )
        .is_ok_and(|proof| {
            proof.source_clearance_m > 0.0
                && proof.published_clearance_m > 0.0
                && proof.meetings.is_empty()
        })
    }
}
