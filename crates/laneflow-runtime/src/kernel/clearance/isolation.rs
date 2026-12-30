//! 清空与排队 §4.4。按目标修订构建一次，供本次专项验证的所有门核对，不随世界保存。
use super::ClearanceError::{self, Allocation, Source};
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, ParkingFacilityOrdinal, ParkingSpaceOrdinal, RoadCorridorOrdinal,
};
use laneflow_static_network::{BoundaryOwner, BoundaryPayload, SharedNetworkRevision};

pub(super) struct Facilities {
    parking: Vec<LaneEdgeOrdinal>,
    crossings: Vec<RoadCorridorOrdinal>,
}

impl Facilities {
    pub(super) fn read(revision: &SharedNetworkRevision) -> Result<Self, ClearanceError> {
        let traffic = revision.traffic();
        let counts = traffic.entity_counts();
        let relations = traffic.relations();
        // 独立车位不在设施成员表中。停车目标和重新驶入道路都可能改变队列。
        let mut parking = Vec::new();
        for i in 0..counts.count(EntityKind::ParkingSpace) {
            let space = relations
                .parking_space(ParkingSpaceOrdinal::from_raw(i))
                .ok_or(Source)?;
            parking.try_reserve(2).map_err(|_| Allocation)?;
            parking.extend([space.entry().0, space.exit().0]);
        }
        for i in 0..counts.count(EntityKind::ParkingFacility) {
            let facility = relations
                .parking_facility(ParkingFacilityOrdinal::from_raw(i))
                .ok_or(Source)?;
            for anchors in [facility.virtual_entries(), facility.virtual_exits()] {
                parking.try_reserve(anchors.len()).map_err(|_| Allocation)?;
                parking.extend(anchors.iter().map(|a| a.lane_edge()));
            }
        }
        parking.sort_unstable();
        parking.dedup();

        let mapping = revision.station_mapping();
        let mut crossings = Vec::new();
        if mapping.has_crossing_permits() {
            for row in mapping.boundary_extents() {
                if !matches!(row.payload, Some(BoundaryPayload::Rule { effect: 1, .. })) {
                    continue;
                }
                // 不按方向、当前车辆、相邻区段或许可的名义端点裁剪。
                let corridor = match row.owner {
                    BoundaryOwner::Corridor(c) => c,
                    BoundaryOwner::Section(s) => relations.section_corridor(s).ok_or(Source)?,
                };
                if corridor != row.corridor {
                    return Err(Source);
                }
                crossings.try_reserve(1).map_err(|_| Allocation)?;
                crossings.push(corridor);
            }
            if crossings.is_empty() {
                return Err(Source);
            }
            crossings.sort_unstable();
            crossings.dedup();
        }
        Ok(Self { parking, crossings })
    }

    /// 还须由调用者逐边确认路线前后封闭，防止外部停车和横移沿纵向影响路径。
    pub(super) fn check_edge(
        &self,
        revision: &SharedNetworkRevision,
        edge: LaneEdgeOrdinal,
        internal: bool,
    ) -> Option<()> {
        if self.parking.binary_search(&edge).is_ok() {
            return None;
        }
        if self.crossings.is_empty() {
            return Some(());
        }
        let relations = revision.traffic().relations();
        let Some(lane) = relations.lane_edge_authoring_lane(edge) else {
            // 无车道也无站位映射的显式内部边不能充当横移两侧的车道。
            return (internal
                && revision
                    .station_mapping()
                    .edge_end_station_mm(edge)
                    .is_none())
            .then_some(());
        };
        let corridor = relations.section_corridor(relations.authoring_section(lane)?)?;
        self.crossings
            .binary_search(&corridor)
            .is_err()
            .then_some(())
    }
}

#[test]
fn a_standalone_space_excludes_both_anchor_edges_and_only_those_edges() {
    use laneflow_compiler::{
        LaneEdgeInput, LaneEdgeReference, ParkingLaneAnchorInput, ParkingSpaceGeometryInput,
        ParkingSpaceInput,
    };
    let revision = crate::kernel::placement_admission_tests::revision("city/isolated-space", |b| {
        for lane_edge_key in ["entry", "exit", "remote"] {
            b.add_lane_edge(LaneEdgeInput {
                lane_edge_key,
                length_meters: 100.,
                speed_limit_meters_per_second: 5.,
                successors: &[],
            })
            .unwrap();
        }
        b.add_parking_space(ParkingSpaceInput {
            parking_space_key: "independent",
            parking_facility: None,
            entry: ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("entry"),
                progress_meters: 20.,
            },
            exit: ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("exit"),
                progress_meters: 30.,
            },
            geometry: ParkingSpaceGeometryInput {
                lateral_offset_meters: 3.,
                heading_offset_radians: 0.,
                length_meters: 5.,
                width_meters: 2.4,
            },
        })
        .unwrap();
    });
    let traffic = revision.traffic();
    assert_eq!(
        traffic.entity_counts().count(EntityKind::ParkingFacility),
        0
    );
    let space = traffic
        .relations()
        .parking_space(ParkingSpaceOrdinal::from_raw(0))
        .unwrap();
    let anchors = [space.entry().0, space.exit().0];
    assert_ne!(anchors[0], anchors[1]);
    let index = Facilities::read(&revision).unwrap();
    for edge in (0..3).map(LaneEdgeOrdinal::from_raw) {
        assert_eq!(
            index.check_edge(&revision, edge, false).is_none(),
            anchors.contains(&edge)
        );
    }
}
