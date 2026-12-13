//! 同一入口分流的共用车道、接合点与占用准入资格。

use crate::ModelFault;
use std::collections::{BTreeMap, HashSet};

use laneflow_compiler::GeometryDirectionProfile;
use laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS;
use laneflow_static_network::SharedNetworkRevision;

use crate::{
    Result,
    convert::arrival::Arrivals,
    output::{
        emit::{
            LaneCuts,
            junction_passages::{PassageGeometry, prove_fork_contact},
        },
        geom::{junction_curve::longer_chord_candidates, junction_sweep::SweepSurface},
        model::{ManeuverPath, SpatialPackage, TrafficPackage},
    },
};

use super::{
    JunctionReplacement, JunctionSplice, JunctionStation, Point, SourcePart, append_fragment,
    arclength, attachment_anchor, canonical_vehicle_bodies, chord, cut_polyline, edge_key,
    fragment_id, invalid, locate, read_passage_edges,
};

const SWEEP_WORK_PER_PROOF: usize = 1_000_000;

#[derive(Debug)]
pub(in crate::output::emit) struct ForkRetry {
    pub(super) paths: [String; 2],
    pub(super) entry_lane: String,
    offset_m: u32,
}

impl ForkRetry {
    pub(super) fn from_readback(
        ids: &[String; 2],
        traffic: &TrafficPackage,
        revision: &SharedNetworkRevision,
        cuts: &LaneCuts,
    ) -> Result<Option<Self>> {
        let [Some(a), Some(b)] = ids.each_ref().map(|id| path(traffic, id)) else {
            return Ok(None);
        };
        let [Some(a_owner), Some(b_owner)] = [a, b].map(|path| {
            traffic
                .movements
                .iter()
                .find(|movement| movement.id == path.movement_id)
                .map(|movement| &movement.junction_id)
        }) else {
            return Ok(None);
        };
        if a_owner != b_owner
            || a.entry_edge_id != b.entry_edge_id
            || a.exit_edge_id == b.exit_edge_id
        {
            return Ok(None);
        }
        let entry_lane = &a.entry_edge_id;
        if traffic
            .maneuver_paths
            .iter()
            .filter(|path| &path.entry_edge_id == entry_lane)
            .count()
            != 2
            || traffic
                .signals
                .stop_lines
                .iter()
                .any(|stop| &stop.edge_id == entry_lane)
            || traffic
                .signals
                .maneuver_gates
                .iter()
                .any(|gate| ids.contains(&gate.maneuver_path_id))
        {
            return Ok(None);
        }
        let bodies = canonical_vehicle_bodies(traffic)?;
        let left = read_passage_edges(revision, cuts, a)?;
        let right = read_passage_edges(revision, cuts, b)?;
        let [l, r] = [(a, &left), (b, &right)].map(|(path, edges)| PassageGeometry {
            id: &path.id,
            edges,
            vehicles: &bodies,
        });
        let proof = prove_fork_contact(l, r, &mut 4_000_000)?;
        let first_front = proof.bumper_stations_mm().map(|row| row.first_front_mm);
        let before_split =
            u64::from(left[0].length_mm).saturating_sub(first_front[0].min(first_front[1]));
        // 取首次可能接触上游的首个整米候选。发射后再按实际分段复核门位。
        let offset_m = (before_split / 1_000 + 1) as u32;
        Ok(Some(Self {
            paths: ids.clone(),
            entry_lane: entry_lane.clone(),
            offset_m,
        }))
    }

    /// 连续曲线及其规范弦共用初选余下的车身扫掠额度。
    pub(super) fn replan(
        &self,
        replacements: &mut [JunctionReplacement],
        traffic: &TrafficPackage,
        spatial: &SpatialPackage,
        direction: GeometryDirectionProfile,
        remaining: &mut BTreeMap<String, usize>,
    ) -> Result<bool> {
        let [Some(a), Some(b)] = self.paths.each_ref().map(|id| {
            replacements
                .iter()
                .position(|replacement| &replacement.path_id == id)
        }) else {
            return Ok(false);
        };
        let mut qualified = Vec::with_capacity(2);
        for index in [a, b] {
            let replacement = &replacements[index];
            let Some(rings) = &replacement.sweep_surface else {
                return Ok(false);
            };
            let Some(path) = path(traffic, &replacement.path_id) else {
                return Ok(false);
            };
            let anchor = |id: &str, at| {
                let edge = spatial
                    .edges
                    .iter()
                    .find(|row| row.traffic_edge_id == id)
                    .ok_or_else(|| {
                        invalid(
                            ModelFault::RegenerationPlanInconsistent,
                            id,
                            "missing fork attachment lane",
                        )
                    })?;
                attachment_anchor(&edge.centerline.points, at, id)
            };
            let entry = anchor(&path.entry_edge_id, replacement.entry)?;
            let exit = anchor(&path.exit_edge_id, replacement.exit)?;
            let work = remaining.entry(path.id.clone()).or_default();
            let available = (*work).min(SWEEP_WORK_PER_PROOF);
            let mut allowance = available;
            let surface = SweepSurface::prepare(rings, &mut allowance);
            *work -= available - allowance;
            let Ok(surface) = surface else {
                return Ok(false);
            };
            let mut selected = None;
            for (curve, points) in longer_chord_candidates(entry, exit, direction) {
                if *work == 0 {
                    break;
                }
                let available = (*work).min(SWEEP_WORK_PER_PROOF);
                let mut allowance = available;
                let result = surface
                    .certify_centerline(curve.controls(), &mut allowance)
                    .and_then(|()| surface.certify_centerline_chords(&points, &mut allowance));
                *work -= available - allowance;
                if result.is_ok() {
                    selected = Some((points, curve.controls()));
                    break;
                }
            }
            let Some(candidate) = selected else {
                return Ok(false);
            };
            qualified.push(candidate);
        }
        for (index, (points, curve)) in [a, b].into_iter().zip(qualified) {
            replacements[index].points = points;
            replacements[index].curves = vec![curve];
        }
        Ok(true)
    }

    pub(super) fn retain_approach(
        &self,
        traffic: &mut TrafficPackage,
        spatial: &mut SpatialPackage,
        internal: &mut HashSet<String>,
        splice: &mut JunctionSplice,
        arrivals: &Arrivals,
    ) -> Result<String> {
        let id = &self.entry_lane;
        let lane_index = traffic
            .lane_graph
            .edges
            .iter()
            .position(|lane| &lane.id == id)
            .ok_or_else(|| {
                invalid(
                    ModelFault::RegenerationPlanInconsistent,
                    id,
                    "missing fork approach lane",
                )
            })?;
        let spatial_index = spatial
            .edges
            .iter()
            .position(|edge| &edge.traffic_edge_id == id)
            .ok_or_else(|| {
                invalid(
                    ModelFault::RegenerationPlanInconsistent,
                    id,
                    "missing fork approach geometry",
                )
            })?;
        let lane = traffic.lane_graph.edges[lane_index].clone();
        let road = lane.road.as_ref().ok_or_else(|| {
            invalid(
                ModelFault::AttachmentInvalid,
                id,
                "fork approach must be external",
            )
        })?;
        let points = &spatial.edges[spatial_index].centerline.points;
        let total = arclength(points);
        let station = station_before_end(points, total, self.offset_m).ok_or_else(|| {
            invalid(
                ModelFault::AttachmentInvalid,
                id,
                "no upstream fork gate station",
            )
        })?;
        let gate = locate(points, station, id)?;
        let first = locate(
            points,
            JunctionStation {
                chord: 0,
                fraction: 0.0,
            },
            id,
        )?;
        let last = locate(
            points,
            JunctionStation {
                chord: points.len() - 2,
                fraction: 1.0,
            },
            id,
        )?;
        let [from_m, to_m] = splice
            .source_parts
            .get(id)
            .map_or([0.0, lane.length], |part| [part.from_m, part.to_m]);
        let gate_m = from_m + (to_m - from_m) * gate.along / total;
        if arrivals
            .roads
            .get(road)
            .and_then(|row| row.vehicles_at.last_key_value())
            .is_some_and(|(&position, _)| f64::from(position) / 1_000.0 >= gate_m)
        {
            return Err(invalid(
                ModelFault::AttachmentInvalid,
                id,
                "fork gate would omit a source arrival",
            ));
        }
        let before = cut_polyline(points, first, gate);
        let after = cut_polyline(points, gate, last);
        let name = fragment_id("fork-common", id);
        let mut keys = traffic
            .lane_graph
            .edges
            .iter()
            .map(|lane| edge_key(&lane.id))
            .collect();
        append_fragment(traffic, spatial, internal, &mut keys, &lane, &name, after)?;
        traffic
            .lane_graph
            .edges
            .last_mut()
            .expect("appended approach")
            .length = to_m - gate_m;
        traffic.lane_graph.edges[lane_index].length = gate_m - from_m;
        spatial.edges[spatial_index].centerline.points = before;
        spatial.edges[spatial_index].source_end_before_weld = None;
        splice.source_parts.insert(
            id.clone(),
            SourcePart {
                lane: id.clone(),
                from_m,
                to_m: gate_m,
            },
        );
        splice.source_parts.insert(
            name.clone(),
            SourcePart {
                lane: id.clone(),
                from_m: gate_m,
                to_m,
            },
        );
        for path in &mut traffic.maneuver_paths {
            if self.paths.contains(&path.id) {
                path.internal_edge_ids.insert(0, name.clone());
            }
        }
        Ok(name)
    }
}

fn path<'a>(traffic: &'a TrafficPackage, id: &str) -> Option<&'a ManeuverPath> {
    traffic.maneuver_paths.iter().find(|path| path.id == id)
}

fn station_before_end(points: &[Point], total: f64, offset_m: u32) -> Option<JunctionStation> {
    let target = total - f64::from(offset_m);
    if target <= f64::from(SPATIAL_MIN_SEGMENT_LENGTH_METERS) {
        return None;
    }
    let mut end = 0.0;
    for (index, span) in points.windows(2).enumerate() {
        let start = end;
        let length = chord(span[0], span[1]);
        end += length;
        if target >= start && target < end {
            return Some(JunctionStation {
                chord: index,
                fraction: (target - start) / length,
            });
        }
    }
    None
}
