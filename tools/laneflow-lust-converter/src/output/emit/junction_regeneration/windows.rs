//! 比较重生成前后静态换道窗口在原车道站位上的覆盖。

#[cfg(test)]
mod tests;

use crate::ModelFault;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Bound::{Excluded, Included},
};

use laneflow_compiler::GeometryDirectionProfile;
use laneflow_static_network::{SharedNetworkRevision, vehicle::HandoffTargetsError};

use super::{JunctionTrialSource, invalid};
use crate::{
    Result,
    convert::routes::compiled::{checked_revision, edge_ordinal, profile_class},
    output::{
        emit::{EdgeGeometry, LaneCuts, RecoveryMode, compile_graph, corridors, edge_key, geom},
        model::{
            LaneEdge, LaneGraph, Parking, Signals, SpatialPackage, TrafficPackage, VehicleProfile,
        },
    },
};

pub(crate) struct SourceWindowBaseline<'a> {
    affected: Vec<&'a LaneEdge>,
    profiles: &'a [VehicleProfile],
    windows: Windows<'a>,
}

impl<'a> SourceWindowBaseline<'a> {
    pub(crate) fn collect(
        (original, spatial): (&'a TrafficPackage, &SpatialPackage),
        source: JunctionTrialSource<'_>,
        direction: GeometryDirectionProfile,
    ) -> Result<Self> {
        let approaches: HashSet<_> = original
            .maneuver_paths
            .iter()
            .flat_map(|path| [path.entry_edge_id.as_str(), path.exit_edge_id.as_str()])
            .collect();
        let roads: HashSet<_> = original
            .lane_graph
            .edges
            .iter()
            .filter(|lane| approaches.contains(lane.id.as_str()))
            .filter_map(|lane| lane.road.as_deref())
            .collect();
        let affected: Vec<_> = original
            .lane_graph
            .edges
            .iter()
            .filter(|lane| {
                lane.road
                    .as_deref()
                    .is_some_and(|road| roads.contains(road))
            })
            .collect();
        let curves = spatial
            .edges
            .iter()
            .map(|edge| (edge.traffic_edge_id.as_str(), edge))
            .collect();
        let clamps = geom::boundary_clamps(&original.maneuver_paths, &curves)?;
        let internal_lanes: HashSet<String> = original
            .lane_graph
            .edges
            .iter()
            .filter(|lane| lane.road.is_none())
            .map(|lane| lane.id.clone())
            .collect();
        let geometry = EdgeGeometry {
            mapping_neighbors: None,
            full_traffic: original,
            requests: None,
            enable_shape: false,
            curves: &curves,
            regeneration: None,
            approaches: &approaches,
            internal_lanes: &internal_lanes,
            clamps: &clamps,
            keys: &HashMap::new(),
            arrival_programs: None,
            pinned_layout: source.pinned_layout,
            direction,
        };
        // 先按完整兄弟车道识别共享组，仅编译能提供原窗口的外部车道。
        // 原内部边可能无法编译，并不妨碍取出原来可执行的换道窗口。
        let groups =
            corridors::parallel_groups(affected.iter().copied(), geometry, source.arrivals)?;
        let baseline_lanes: Vec<_> = affected
            .iter()
            .copied()
            .filter(|lane| groups.contains_key(lane.id.as_str()))
            .collect();
        let before = if baseline_lanes.is_empty() {
            BTreeMap::new()
        } else {
            let control = TrafficPackage {
                format_version: original.format_version,
                units: original.units.clone(),
                lane_graph: LaneGraph {
                    edges: baseline_lanes.iter().map(|lane| (*lane).clone()).collect(),
                },
                junctions: Vec::new(),
                movements: Vec::new(),
                maneuver_paths: Vec::new(),
                vehicle_profiles: original.vehicle_profiles.clone(),
                signals: Signals {
                    stop_lines: Vec::new(),
                    maneuver_gates: Vec::new(),
                    groups: Vec::new(),
                    controllers: Vec::new(),
                },
                parking: Parking {
                    areas: Vec::new(),
                    spaces: Vec::new(),
                },
                dropped_point_stub_edges: 0,
            };
            let (artifact, control_cuts) = compile_graph(
                &control,
                geometry,
                None,
                &[],
                &RecoveryMode::Assignment(&[]),
                &HashSet::new(),
                source.arrivals,
            )?;
            let baseline = checked_revision(&artifact.network_lfca)?;
            read(
                &baseline,
                &control_cuts,
                &baseline_lanes,
                &original.vehicle_profiles,
            )?
        };
        Ok(Self {
            affected,
            profiles: &original.vehicle_profiles,
            windows: before,
        })
    }

    /// 两侧车道均保留每个原窗口的最早及最晚来源站位。
    pub(crate) fn required_extents(&self) -> BTreeMap<&'a str, [f64; 2]> {
        let mut extents: BTreeMap<&str, [f64; 2]> = BTreeMap::new();
        for (&[from, to, _], coverage) in &self.windows {
            for interval in &coverage.intervals {
                let starts = coverage.axes.stations(interval.lo);
                let ends = coverage.axes.stations(interval.hi);
                for (index, lane) in [from, to].into_iter().enumerate() {
                    let [lo, hi] = extents.entry(lane).or_insert([starts[index], ends[index]]);
                    *lo = lo.min(starts[index]);
                    *hi = hi.max(ends[index]);
                }
            }
        }
        extents
    }

    pub(super) fn verify(
        &self,
        published: &SharedNetworkRevision,
        published_cuts: &LaneCuts,
    ) -> Result<()> {
        let after = read(published, published_cuts, &self.affected, self.profiles)?;
        require_coverage(&self.windows, &after, LOST)
            .and_then(|()| require_coverage(&after, &self.windows, ADDED))
            .map_err(|error| {
                error.rejected(
                    crate::RejectionCode::LaneChangeWindowChanged,
                    std::iter::empty::<String>(),
                )
            })
    }
}

type Windows<'a> = BTreeMap<[&'a str; 3], Coverage>;

/// 来源有、发布后缺失的换道窗口。
const LOST: (ModelFault, &str) = (
    ModelFault::LaneChangeWindowLost,
    "lost source station coverage",
);
/// 来源没有、发布后多出的换道窗口。
const ADDED: (ModelFault, &str) = (
    ModelFault::LaneChangeWindowAdded,
    "added source station coverage",
);

/// `comparison` 的换道窗口须覆盖 `reference` 的全部站位，否则按给出的类别报错。
fn require_coverage(
    reference: &Windows<'_>,
    comparison: &Windows<'_>,
    (fault, reason): (ModelFault, &str),
) -> Result<()> {
    for (key @ [from, to, profile], expected) in reference {
        if comparison
            .get(key)
            .is_none_or(|actual| !actual.covers(expected))
        {
            return Err(invalid(
                fault,
                from,
                &format!("published lane-change window to {to:?} {reason} for {profile:?}"),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
struct SourceAxes {
    members: [[f64; 2]; 2],
    length_mm: u64,
}

impl SourceAxes {
    fn stations(self, mark_mm: u64) -> [f64; 2] {
        let fraction = mark_mm as f64 / self.length_mm as f64;
        self.members.map(|[lo, hi]| lo + fraction * (hi - lo))
    }

    fn pairs(self, [from, to]: [f64; 2]) -> bool {
        let [[a, b], [c, d]] = self.members;
        let forward = (from - a) * (d - c);
        let reverse = (to - c) * (b - a);
        // 只计仿射求值与乘积的浮点舍入，不扩大实际站位覆盖。
        let scale = (from.abs() + a.abs()) * (d.abs() + c.abs())
            + (to.abs() + c.abs()) * (b.abs() + a.abs());
        (forward - reverse).abs() <= (8.0 * f64::EPSILON) * scale
    }
}

#[derive(Clone, Copy)]
struct Interval {
    lo: u64,
    hi: u64,
    open_end: bool,
}

struct Coverage {
    axes: SourceAxes,
    intervals: Vec<Interval>,
}

impl Coverage {
    fn covers(&self, earlier: &Self) -> bool {
        earlier.intervals.iter().all(|old| {
            if self.axes == earlier.axes {
                return self.intervals.iter().any(|current| {
                    current.lo <= old.lo
                        && (old.hi < current.hi
                            || (old.hi == current.hi && (!current.open_end || old.open_end)))
                });
            }
            let start = earlier.axes.stations(old.lo);
            let end = earlier.axes.stations(old.hi);
            // 两端都须对应同一对来源站位。两条仿射轴之间的对应随后覆盖整个区间。
            self.axes.pairs(start)
                && self.axes.pairs(end)
                && self.intervals.iter().any(|current| {
                    let lower = self.axes.stations(current.lo);
                    let upper = self.axes.stations(current.hi);
                    (0..2).all(|side| {
                        lower[side] <= start[side]
                            && (end[side] < upper[side]
                                || (end[side] == upper[side]
                                    && (!current.open_end || old.open_end)))
                    })
                })
        })
    }

    fn merge(&mut self) {
        self.intervals.sort_unstable_by_key(|row| row.lo);
        let mut merged: Vec<Interval> = Vec::new();
        for row in self.intervals.drain(..) {
            if let Some(end) = merged.last_mut().filter(|end| row.lo <= end.hi) {
                if row.hi > end.hi {
                    end.hi = row.hi;
                    end.open_end = row.open_end;
                } else if row.hi == end.hi {
                    end.open_end &= row.open_end;
                }
            } else {
                merged.push(row);
            }
        }
        self.intervals = merged;
    }
}

fn read<'a>(
    revision: &SharedNetworkRevision,
    cuts: &LaneCuts,
    lanes: &[&'a LaneEdge],
    profiles: &'a [VehicleProfile],
) -> Result<Windows<'a>> {
    let profiles = profiles
        .iter()
        .map(|profile| {
            profile_class(revision, &profile.id)
                .map(|class| (profile.id.as_str(), class))
                .ok_or_else(|| {
                    invalid(
                        ModelFault::PublishedReadbackIncomplete,
                        &profile.id,
                        "missing lane-change profile in checked LFCA",
                    )
                })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut by_edge = BTreeMap::new();
    for lane in lanes {
        let Some(domain) = cuts.handoff_domain(&lane.id) else {
            continue;
        };
        let tail = edge_key(&lane.id);
        for key in cuts
            .lane(&lane.id)
            .iter()
            .map(|cut| cut.key.as_str())
            .chain([tail.as_str()])
        {
            let edge = edge_ordinal(revision, key).ok_or_else(|| {
                invalid(
                    ModelFault::PublishedReadbackIncomplete,
                    &lane.id,
                    "missing LFCA lane-change fragment",
                )
            })?;
            by_edge.insert(edge, (lane.id.as_str(), domain));
        }
    }
    let mut windows = BTreeMap::new();
    for (edge, (from, source_domain)) in &by_edge {
        for &(profile, class) in &profiles {
            let targets = match revision.handoff_targets(*edge, Some(class)) {
                Ok(targets) => targets,
                Err(HandoffTargetsError::Unavailable | HandoffTargetsError::SourceDenied) => {
                    continue;
                }
                Err(_) => {
                    return Err(invalid(
                        ModelFault::PublishedReadbackIncomplete,
                        from,
                        "cannot read LFCA lane-change targets",
                    ));
                }
            };
            for target in targets {
                let (to, target_domain) = by_edge.get(&target.edges()[1]).ok_or_else(|| {
                    invalid(
                        ModelFault::LaneChangeWindowAdded,
                        from,
                        "LFCA lane-change target is outside the source sibling set",
                    )
                })?;
                for interval in target.allowed_stations_mm() {
                    let binding = revision
                        .bind_route_handoff_window(
                            revision.network_revision(),
                            target.window(interval),
                        )
                        .map_err(|_| {
                            invalid(
                                ModelFault::PublishedReadbackIncomplete,
                                from,
                                "cannot bind LFCA lane-change window",
                            )
                        })?;
                    let domain = revision
                        .station_mapping()
                        .corridor_domain(binding.corridor())
                        .filter(|domain| {
                            domain.origin_mm() == 0
                                && domain.length_mm() > 0
                                && binding.increasing()
                        })
                        .ok_or_else(|| {
                            invalid(
                                ModelFault::LaneChangeWindowUnproven,
                                from,
                                "unproved lane-change station axis",
                            )
                        })?;
                    let axes = SourceAxes {
                        members: [*source_domain, *target_domain],
                        length_mm: domain.length_mm(),
                    };
                    let coverage =
                        windows
                            .entry([*from, *to, profile])
                            .or_insert_with(|| Coverage {
                                axes,
                                intervals: Vec::new(),
                            });
                    if coverage.axes != axes {
                        return Err(invalid(
                            ModelFault::LaneChangeWindowUnproven,
                            from,
                            "more than one axis for a source lane-change pair",
                        ));
                    }
                    let [Included(lo), high] = binding.common_stations_mm() else {
                        return Err(invalid(
                            ModelFault::LaneChangeWindowUnproven,
                            from,
                            "unproved lane-change start station",
                        ));
                    };
                    let (hi, open_end) = match high {
                        Included(hi) => (hi, false),
                        Excluded(hi) => (hi, true),
                        _ => {
                            return Err(invalid(
                                ModelFault::LaneChangeWindowUnproven,
                                from,
                                "unproved lane-change end station",
                            ));
                        }
                    };
                    coverage.intervals.push(Interval { lo, hi, open_end });
                }
            }
        }
    }
    // 到达切点归下游片段，合并相接区间但不掩盖开端或实际空隙。
    for coverage in windows.values_mut() {
        coverage.merge();
    }
    Ok(windows)
}
