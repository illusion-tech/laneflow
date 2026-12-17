//! LuST 平行直线车道共用走廊。只有来源全段与派生中心线吻合时才提供跨越许可。

use super::{EdgeGeometry, LaneCuts, edge_key, edge_ref, geom, re};
use crate::ModelFault;
use crate::{Result, output::model::LaneEdge};
use laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS;
use std::collections::{BTreeMap, HashMap};

#[cfg(test)]
mod historical_offset;

struct Straight {
    origin: [f64; 3],
    heading: [f64; 2],
    length: f64,
}

impl Straight {
    fn from_shape(points: &[[f64; 3]]) -> Option<Self> {
        let origin = *points.first()?;
        let end = points.last()?;
        let dx = end[0] - origin[0];
        let dz = end[2] - origin[2];
        let length = libm::hypot(dx, dz);
        (length > 0.0).then(|| Self {
            origin,
            heading: [dx / length, dz / length],
            length,
        })
    }

    fn parallel(&self, delta: [f64; 3]) -> bool {
        let [dx, dz] = self.heading;
        let norm = libm::hypot(delta[0], delta[2]);
        norm > 0.
            && delta[0] * dx + delta[2] * dz > 0.
            && libm::hypot(delta[2] * dx - delta[0] * dz, delta[1]) <= norm * 1e-9
    }

    fn matches(
        &self,
        points: &[[f64; 3]],
        offset: f64,
        clamps: &geom::BoundaryClamps,
        lane: &LaneEdge,
    ) -> bool {
        let [dx, dz] = self.heading;
        let tolerance = f64::from(SPATIAL_JOIN_POSITION_TOLERANCE_METERS);
        if (lane.length - self.length).abs() > tolerance {
            return false;
        }
        let mut last = None;
        for point in points {
            let x = point[0] - self.origin[0];
            let z = point[2] - self.origin[2];
            let station = x * dx + z * dz;
            let lateral_error = z * dx - x * dz - offset;
            if libm::hypot(lateral_error, point[1] - self.origin[1]) > tolerance
                || last.is_some_and(|previous| station <= previous)
                || (last.is_none() && libm::hypot(station.abs(), lateral_error) > tolerance)
            {
                return false;
            }
            last = Some(station);
        }
        // 各段及所接路口内车道均与基线平行；排除折角或路口连接在车道端点处偏转。
        let Some(end) = points.last() else {
            return false;
        };
        let expected = [
            self.origin[0] + dx * self.length - dz * offset,
            self.origin[2] + dz * self.length + dx * offset,
        ];
        libm::hypot(end[0] - expected[0], end[2] - expected[1]) <= tolerance
            && points
                .windows(2)
                .all(|p| self.parallel(std::array::from_fn(|i| p[1][i] - p[0][i])))
            && [
                clamps.junction_at_start(&lane.id),
                clamps.junction_at_finish(&lane.id),
            ]
            .into_iter()
            .flatten()
            .all(|v| self.parallel(v))
    }
}

mod historical;
use historical::Clip;

pub(super) struct Group<'a> {
    pub(super) lanes: Vec<&'a LaneEdge>,
    gap: f64,
    clip: Option<Clip>,
}

impl Group<'_> {
    pub(super) fn emit(
        &self,
        builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
        frame: &re::CanonicalFrameReference,
        geometry: re::RoadEditingCurveProgram,
        inputs: EdgeGeometry<'_>,
        arrivals: &super::Arrivals,
        cuts: &mut LaneCuts,
    ) -> Result<()> {
        let key = edge_key(&self.lanes[0].id);
        if let Some(clip) = &self.clip {
            return clip.emit(builder, frame, self, cuts, arrivals);
        }
        let mut offset = 0.;
        for (i, lane) in self.lanes.iter().enumerate() {
            if i > 0 {
                offset += (self.lanes[i - 1].width + lane.width) * 0.5 + self.gap;
            }
            let spatial = inputs.curves[lane.id.as_str()];
            cuts.record_handoff_domain(&lane.id, inputs.source_interval(lane));
            if let Some(part) = inputs.retained_part(&lane.id) {
                cuts.map_retained_lane(arrivals, lane, spatial, (&geometry, &key, offset), part)?;
            } else {
                cuts.map_lane(arrivals, lane, spatial, &geometry, &key, offset)?;
            }
        }
        add_corridor(builder, frame, geometry, self, cuts, &key, 0)
    }
}

pub(super) fn parallel_groups<'a>(
    edges: impl IntoIterator<Item = &'a LaneEdge>,
    inputs: EdgeGeometry<'_>,
    arrivals: &super::Arrivals,
) -> Result<HashMap<&'a str, Option<Group<'a>>>> {
    let EdgeGeometry {
        curves,
        clamps,
        pinned_layout: pinned,
        ..
    } = inputs;
    let mut roads = BTreeMap::<&str, Vec<&LaneEdge>>::new();
    for edge in edges {
        if !edge.width.is_finite() || edge.width <= 0. {
            return Err(ModelFault::LaneWidthInvalid.at(
                [edge.id.to_string()],
                format!("lane {:?} has invalid width {}", edge.id, edge.width),
            ));
        }
        if let Some(road) = &edge.road {
            roads.entry(road).or_default().push(edge);
        }
    }
    let mut groups = HashMap::new();
    let unclamped = geom::BoundaryClamps::default();
    for mut road in roads.into_values() {
        road.sort_by_key(|l| l.index);
        let mut start = 0;
        while let Some(first) = road.get(start).copied() {
            let rest = &road[start..];
            start += 1;
            let Some(shape) = curves.get(first.id.as_str()) else {
                continue;
            };
            let points = &shape.centerline.points;
            let Some(line) = Straight::from_shape(points) else {
                continue;
            };
            if !first.passenger.allowed {
                continue;
            }
            for gap in [0., 0.10] {
                if gap > 0. && !pinned {
                    break;
                }
                let ends = if gap == 0. { clamps } else { &unclamped };
                if !line.matches(points, 0., ends, first) {
                    continue;
                }
                let mut offset = 0.;
                let mut n = 1;
                for pair in rest.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    offset += (a.width + b.width) * 0.5 + gap;
                    if !b.passenger.allowed
                        || a.index.checked_add(1) != Some(b.index)
                        || !curves
                            .get(b.id.as_str())
                            .is_some_and(|s| line.matches(&s.centerline.points, offset, ends, b))
                    {
                        break;
                    }
                    n += 1;
                }
                if n < 2 {
                    continue;
                }
                let lanes = &rest[..n];
                let clip = if gap > 0.
                    && lanes.iter().any(|lane| {
                        [
                            clamps.junction_at_start(&lane.id),
                            clamps.junction_at_finish(&lane.id),
                        ]
                        .into_iter()
                        .flatten()
                        .any(|v| !line.parallel(v))
                    }) {
                    let Some(clip) = Clip::fit(&line, lanes, inputs, arrivals, gap) else {
                        continue;
                    };
                    Some(clip)
                } else {
                    None
                };
                groups.insert(
                    first.id.as_str(),
                    Some(Group {
                        lanes: lanes.to_vec(),
                        gap,
                        clip,
                    }),
                );
                for lane in &lanes[1..] {
                    groups.insert(lane.id.as_str(), None);
                }
                start += n - 1;
                break;
            }
        }
    }
    Ok(groups)
}

pub(super) fn add_corridor(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    frame: &re::CanonicalFrameReference,
    geometry: re::RoadEditingCurveProgram,
    group: &Group<'_>,
    cuts: &LaneCuts,
    key: &str,
    part: usize,
) -> Result<()> {
    let lanes = &group.lanes;
    let corridor_key = format!("{key}.road");
    let section = re::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section")?;
    let members = lanes
        .iter()
        .map(|edge| {
            re::AuthoringLaneReference::owner_scoped(
                vec![corridor_key.clone(), "section".into()],
                format!("lane-{}", edge.index),
            )
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    builder.add_alignment(re::RoadAlignmentInput::try_new(
        key,
        frame.clone(),
        geometry,
    )?)?;
    builder.add_declaration(re::RoadEditingDeclaration::RoadCorridor(
        re::RoadCorridorInput::try_new(
            &corridor_key,
            re::RoadAlignmentReference::try_new(key)?,
            0.0,
            re::RoadEditingStationEnd::AlignmentEnd,
            section.clone(),
            members[0].clone(),
            vec![re::RoadEditingCorridorElement::RoadSection(section.clone())],
        )?
        .with_cross_section(re::CrossSectionCoverage::Complete, Vec::new()),
    ))?;
    let mut rules = Vec::new();
    let mut gaps = Vec::new();
    for (index, pair) in lanes.windows(2).enumerate() {
        // 转换后的 +Z 指北。相对源方向向左（高下标）是从结构左成员向右跨越。
        if group.gap > 0. {
            gaps.push(re::LaneGapInput {
                left: re::BoundaryMemberInput::AuthoringLane(members[index].clone()),
                right: re::BoundaryMemberInput::AuthoringLane(members[index + 1].clone()),
                width: re::LinearWidthProfile::try_new(group.gap, group.gap)?,
                support: vec![re::GapSupportInput {
                    local_key: format!("sumo026-paved-{}-{}", pair[0].index, pair[1].index).into(),
                    low: re::BoundaryStation::CorridorEndpoint,
                    high: re::BoundaryStation::CorridorEndpoint,
                }],
            });
        }
        let allowed = crate::sumo::net::Crossing::Allowed;
        let directions = u8::from(pair[0].passenger.change_left == allowed)
            | (u8::from(pair[1].passenger.change_right == allowed) << 1);
        if directions == 0 || !pair[0].passenger.allowed || !pair[1].passenger.allowed {
            continue;
        }
        rules.push(re::BoundaryExtentInput {
            left: re::BoundaryMemberInput::AuthoringLane(members[index].clone()),
            right: re::BoundaryMemberInput::AuthoringLane(members[index + 1].clone()),
            kind: re::BoundaryExtentKind::Rule,
            local_key: format!("cross-{}-{}", pair[0].index, pair[1].index).into(),
            low: re::BoundaryStation::CorridorEndpoint,
            high: re::BoundaryStation::CorridorEndpoint,
            payload: Some(re::BoundaryPayloadInput::CrossingRule {
                directions,
                effect: 1,
            }),
            canvas_selection: None,
        });
    }
    builder.add_declaration(re::RoadEditingDeclaration::RoadSection(
        re::RoadSectionInput::try_new(
            "section",
            "motorLane",
            members,
            re::RoadCorridorReference::local(&corridor_key)?,
        )?
        .with_boundary_extents(rules)
        .with_lane_gaps(gaps),
    ))?;
    for lane in lanes {
        builder.add_declaration(re::RoadEditingDeclaration::AuthoringLane(
            cuts.split_part(
                &lane.id,
                part,
                re::AuthoringLaneInput::try_new(
                    format!("lane-{}", lane.index),
                    edge_ref(&edge_key(&lane.id))?,
                    re::RoadEditingLaneDirection::Forward,
                    re::LinearWidthProfile::try_new(lane.width, lane.width)?,
                    None,
                    section.clone(),
                )?
                .with_wheel_support(Some(true)),
            )?,
        ))?;
    }
    Ok(())
}
