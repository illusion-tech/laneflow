//! 固定接点的两条合流连接联选。

use std::collections::BTreeMap;

use laneflow_compiler::GeometryDirectionProfile;
use laneflow_static_contract::RoadVehicleGeometry;

use crate::{
    Result,
    output::{
        emit::junction_regeneration::{JunctionReplacement, attachment_anchor},
        geom::{
            junction_curve::{Curve, longer_chord_candidates},
            junction_sweep::{SweepSurface, vehicle_bodies},
        },
        model::{SpatialPackage, TrafficPackage},
        proximity::{Lane, MergeProbe, Rejection, source_merge_start},
    },
};

use super::{
    InteractionTrace, Point, TraceGeometry, WORK_LIMIT, invalid,
    pair::{PairRejection, PairTopology, compare_pair},
};

const SWEEP_WORK_PER_PROOF: usize = 1_000_000;
const PAIR_ATTEMPTS: usize = 128;

#[derive(Debug)]
pub(in crate::output::emit) struct MergeRetry {
    pub(in crate::output::emit) paths: [String; 2],
    source: [Vec<Point>; 2],
    source_widths: [f64; 2],
    published_widths: [f64; 2],
    onset: [f64; 2],
}

impl MergeRetry {
    pub(super) fn from_readback(
        rows: [&InteractionTrace<'_>; 2],
        source: [&TraceGeometry; 2],
        topology: PairTopology,
        reason: PairRejection,
    ) -> Option<Self> {
        if !rows.iter().all(|row| row.maneuver)
            || !topology.shared_end
            || topology.shared_start
            || topology.a_then_b
            || topology.b_then_a
            || topology.source_conflict
            || !matches!(
                reason,
                PairRejection::Geometry(
                    Rejection::Unproven | Rejection::ChangedMeetings | Rejection::NewOverlap
                )
            )
        {
            return None;
        }
        let source_widths = source.map(|geometry| geometry.width);
        let mut work = WORK_LIMIT;
        let onset = source_merge_start(
            source.map(|geometry| geometry.points.as_slice()),
            source_widths,
            &mut work,
        )
        .ok()?;
        Some(Self {
            paths: rows.map(|row| row.id.to_owned()),
            source: source.map(|geometry| geometry.points.clone()),
            source_widths,
            published_widths: rows.map(|row| row.published.width),
            onset,
        })
    }

    pub(in crate::output::emit) fn replan(
        &self,
        replacements: &mut [JunctionReplacement],
        traffic: &TrafficPackage,
        spatial: &SpatialPackage,
        direction: GeometryDirectionProfile,
        remaining_sweep_work: &mut BTreeMap<String, usize>,
    ) -> Result<bool> {
        let [Some(a), Some(b)] = self
            .paths
            .each_ref()
            .map(|id| replacements.iter().position(|row| row.path_id == *id))
        else {
            return Ok(false);
        };
        let bodies = vehicle_bodies(&traffic.vehicle_profiles)?;
        if bodies.is_empty() {
            return Ok(false);
        }
        let mut ranking_work = WORK_LIMIT;
        let source = (traffic, spatial);
        let [left, right] = [a, b].map(|index| &replacements[index]);
        let Some(mut left) = self.pool(
            0,
            left,
            source,
            direction,
            &mut ranking_work,
            remaining_sweep_work
                .entry(self.paths[0].clone())
                .or_default(),
        )?
        else {
            return Ok(false);
        };
        let Some(mut right) = self.pool(
            1,
            right,
            source,
            direction,
            &mut ranking_work,
            remaining_sweep_work
                .entry(self.paths[1].clone())
                .or_default(),
        )?
        else {
            return Ok(false);
        };
        let mut ranked = Vec::new();
        'pairs: for (i, left) in left.candidates.iter().enumerate() {
            for (j, right) in right.candidates.iter().enumerate() {
                let Ok(distance) = left.probe.separation(&right.probe, &mut ranking_work) else {
                    break 'pairs;
                };
                ranked.push((distance, i, j));
            }
        }
        ranked.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let topology = PairTopology {
            shared_end: true,
            ..PairTopology::default()
        };
        let mut work = WORK_LIMIT;
        let mut attempts = 0;
        let mut selected = None;
        for (_, i, j) in ranked {
            if right.candidates[j].proved == Some(false)
                || !left.proves(i, &bodies)
                || !right.proves(j, &bodies)
            {
                continue;
            }
            let published = [
                &left.candidates[i].canonical,
                &right.candidates[j].canonical,
            ];
            let [lane_a, lane_b] = std::array::from_fn(|axis| Lane {
                source: &self.source[axis],
                published: published[axis],
                width_m: self.source_widths[axis],
            });
            match compare_pair(lane_a, lane_b, self.published_widths, topology, &mut work) {
                Ok(_) => {
                    selected = Some([
                        std::mem::take(&mut left.candidates[i].points),
                        std::mem::take(&mut right.candidates[j].points),
                    ]);
                    break;
                }
                Err(PairRejection::Geometry(Rejection::Budget)) => break,
                Err(_) => {}
            }
            attempts += 1;
            if attempts == PAIR_ATTEMPTS {
                break;
            }
        }
        remaining_sweep_work.insert(self.paths[0].clone(), left.work);
        remaining_sweep_work.insert(self.paths[1].clone(), right.work);
        let Some([left_points, right_points]) = selected else {
            return Ok(false);
        };
        replacements[a].points = left_points;
        replacements[b].points = right_points;
        Ok(true)
    }

    fn pool<'a>(
        &self,
        axis: usize,
        replacement: &'a JunctionReplacement,
        (traffic, spatial): (&TrafficPackage, &SpatialPackage),
        direction: GeometryDirectionProfile,
        ranking_work: &mut usize,
        sweep_work: &mut usize,
    ) -> Result<Option<CandidatePool<'a>>> {
        let Some(rings) = &replacement.sweep_surface else {
            return Ok(None);
        };
        let limit = (*sweep_work).min(SWEEP_WORK_PER_PROOF);
        let mut allowance = limit;
        let surface = SweepSurface::prepare(rings, &mut allowance);
        *sweep_work -= limit - allowance;
        let Ok(surface) = surface else {
            return Ok(None);
        };
        let path = traffic
            .maneuver_paths
            .iter()
            .find(|path| path.id == replacement.path_id)
            .ok_or_else(|| invalid(&replacement.path_id, "missing merge path"))?;
        let anchor = |id: &str, station| {
            let lane = spatial
                .edges
                .iter()
                .find(|edge| edge.traffic_edge_id == id)
                .ok_or_else(|| invalid(id, "missing merge attachment"))?;
            attachment_anchor(&lane.centerline.points, station, id)
        };
        let start = anchor(&path.entry_edge_id, replacement.entry)?;
        let end = anchor(&path.exit_edge_id, replacement.exit)?;
        let mut candidates = Vec::new();
        for (curve, points) in longer_chord_candidates(start, end, direction) {
            let canonical: Vec<_> = points
                .iter()
                .map(|point| point.map(|value| f64::from(value as f32)))
                .collect();
            let Ok(probe) = MergeProbe::new(
                &canonical,
                self.published_widths[axis],
                self.onset[axis],
                ranking_work,
            ) else {
                continue;
            };
            candidates.push(Candidate {
                curve,
                points,
                canonical,
                probe,
                proved: None,
            });
        }
        Ok(Some(CandidatePool {
            candidates,
            surface,
            speed_m_s: replacement.speed_m_s,
            work: *sweep_work,
        }))
    }
}

struct Candidate {
    curve: Curve,
    points: Vec<Point>,
    canonical: Vec<Point>,
    probe: MergeProbe,
    proved: Option<bool>,
}

struct CandidatePool<'a> {
    candidates: Vec<Candidate>,
    surface: SweepSurface<'a>,
    speed_m_s: f64,
    work: usize,
}

impl CandidatePool<'_> {
    fn proves(&mut self, index: usize, bodies: &[(u32, RoadVehicleGeometry)]) -> bool {
        let candidate = &mut self.candidates[index];
        *candidate.proved.get_or_insert_with(|| {
            bodies.iter().all(|&(length, body)| {
                let budget = self.work.min(SWEEP_WORK_PER_PROOF);
                let mut work = budget;
                let proof = self
                    .surface
                    .certify(
                        candidate.curve.controls(),
                        body,
                        length,
                        self.speed_m_s,
                        &mut work,
                    )
                    .and_then(|()| {
                        self.surface.certify_candidate_chords(
                            &candidate.points,
                            body,
                            length,
                            &mut work,
                        )
                    });
                self.work -= budget - work;
                proof.is_ok()
            })
        })
    }
}
