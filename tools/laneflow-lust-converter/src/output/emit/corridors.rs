//! LuST 平行直线车道共用走廊。只有来源全段与派生中心线吻合时才提供跨越许可。

use super::{LaneCuts, edge_key, edge_ref, geom, re};
use crate::{
    Error, Result,
    output::model::{LaneEdge, SpatialEdge},
};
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
        let length = dx.hypot(dz);
        (length > 0.0).then(|| Self {
            origin,
            heading: [dx / length, dz / length],
            length,
        })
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
            if lateral_error.hypot(point[1] - self.origin[1]) > tolerance
                || last.is_some_and(|previous| station <= previous)
                || (last.is_none() && station.abs().hypot(lateral_error) > tolerance)
            {
                return false;
            }
            last = Some(station);
        }
        // 各段及路口钳制均与基线平行；排除折角或修复曲线在两个采样点之间偏转。
        let parallel = |delta: [f64; 3]| {
            let norm = delta[0].hypot(delta[2]);
            norm > 0.0
                && delta[0] * dx + delta[2] * dz > 0.0
                && (delta[2] * dx - delta[0] * dz).hypot(delta[1]) <= norm * 1e-9
        };
        let Some(end) = points.last() else {
            return false;
        };
        let expected = [
            self.origin[0] + dx * self.length - dz * offset,
            self.origin[2] + dz * self.length + dx * offset,
        ];
        (end[0] - expected[0]).hypot(end[2] - expected[1]) <= tolerance
            && points
                .windows(2)
                .all(|p| parallel(std::array::from_fn(|i| p[1][i] - p[0][i])))
            && [clamps.at_start(&lane.id), clamps.at_finish(&lane.id)]
                .into_iter()
                .flatten()
                .all(parallel)
    }
}

/// 每组只由参考车道发射声明。其他成员仍通过各自原始边身份接入路口。
pub(super) fn parallel_groups<'a>(
    edges: &'a [LaneEdge],
    curves: &HashMap<&str, &SpatialEdge>,
    clamps: &geom::BoundaryClamps,
) -> Result<HashMap<&'a str, Option<Vec<&'a LaneEdge>>>> {
    let mut roads = BTreeMap::<&str, Vec<&LaneEdge>>::new();
    for edge in edges {
        if !edge.width.is_finite() || edge.width <= 0.0 {
            return Err(Error::SumoModel(format!(
                "lane {:?} has invalid width {}",
                edge.id, edge.width
            )));
        }
        if let Some(road) = &edge.road {
            roads.entry(road).or_default().push(edge);
        }
    }
    let mut groups = HashMap::new();
    for mut lanes in roads.into_values() {
        lanes.sort_by_key(|lane| lane.index);
        let mut start = 0;
        while start < lanes.len() {
            let first = lanes[start];
            let Some(shape) = curves.get(first.id.as_str()) else {
                start += 1;
                continue;
            };
            let points = &shape.centerline.points;
            let mut end = start + 1;
            if let Some(line) = Straight::from_shape(points)
                .filter(|line| first.passenger.allowed && line.matches(points, 0.0, clamps, first))
            {
                let mut offset = 0.0;
                while let Some(next) = lanes.get(end) {
                    let previous = lanes[end - 1];
                    offset += (previous.width + next.width) / 2.0;
                    let Some(shape) = curves.get(next.id.as_str()) else {
                        break;
                    };
                    if !next.passenger.allowed
                        || previous.index.checked_add(1) != Some(next.index)
                        || !line.matches(&shape.centerline.points, offset, clamps, next)
                    {
                        break;
                    }
                    end += 1;
                }
            }
            if end - start > 1 {
                groups.insert(first.id.as_str(), Some(lanes[start..end].to_vec()));
                for lane in &lanes[start + 1..end] {
                    groups.insert(lane.id.as_str(), None);
                }
            }
            start = end;
        }
    }
    Ok(groups)
}

pub(super) fn add_corridor(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    frame: &re::CanonicalFrameReference,
    geometry: re::RoadEditingCurveProgram,
    lanes: &[&LaneEdge],
    cuts: &LaneCuts,
) -> Result<()> {
    let key = edge_key(&lanes[0].id);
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
        &key,
        frame.clone(),
        geometry,
    )?)?;
    builder.add_declaration(re::RoadEditingDeclaration::RoadCorridor(
        re::RoadCorridorInput::try_new(
            &corridor_key,
            re::RoadAlignmentReference::try_new(&key)?,
            0.0,
            re::RoadEditingStationEnd::AlignmentEnd,
            section.clone(),
            members[0].clone(),
            vec![re::RoadEditingCorridorElement::RoadSection(section.clone())],
        )?
        .with_cross_section(re::CrossSectionCoverage::Complete, Vec::new()),
    ))?;
    let mut rules = Vec::new();
    for (index, pair) in lanes.windows(2).enumerate() {
        // 转换后的 +Z 指北。相对源方向向左（高下标）是从结构左成员向右跨越。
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
        .with_boundary_extents(rules),
    ))?;
    for lane in lanes {
        builder.add_declaration(re::RoadEditingDeclaration::AuthoringLane(
            cuts.split(
                &lane.id,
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
