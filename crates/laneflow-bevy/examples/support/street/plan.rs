//! 从共享路网修订读出画街景需要的结构：哪些车道相接成路口，路口有几条臂，
//! 每条进口车道往哪里走、由哪个信号组放行。
use std::collections::{BTreeMap, BTreeSet};

use bevy_math::Vec3;
use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverPathOrdinal};
use laneflow_static_network::SharedNetworkRevision;

use super::line;

/// 同一条臂上两条车道离开路口的方向最多相差的角度（余弦）。
const SAME_ARM_COS: f32 = 0.9;
/// 同一条臂上相邻车道中心的最大间隔（米），容得下中央分隔带。
const ARM_GAP: f32 = 20.0;
/// 路口内连接两条路径的车道不超过这么长（米）；更长的是绕回同一路口的路。
const LONGEST_LINK: f32 = 10.0;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Turn {
    Left,
    Through,
    Right,
}

/// 一盏灯放行之后，车能走到哪里。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Go {
    /// 只到路口中间的等待区，再看下一盏。
    Wait,
    Turn(Turn),
}

/// 一盏灯：管哪几道停止线，放行之后去哪里。
#[derive(Clone, Debug, Default)]
pub(crate) struct Lamp {
    /// 停止线在这些车道的末端。
    pub stops: BTreeSet<usize>,
    pub goes: BTreeSet<Go>,
}

#[derive(Debug)]
pub(crate) struct Lane {
    pub line: Vec<Vec3>,
    /// 在路口里面，不属于任何一条路。
    pub is_inner: bool,
    /// 末端有停止线。
    pub has_stop: bool,
}

/// 一条车道与路口相接的位置。
#[derive(Clone, Debug)]
pub(crate) struct Mouth {
    pub lane: usize,
    pub at: Vec3,
    /// 在臂上的横向位置，以离开路口方向的右侧为正。
    pub lateral: f32,
    pub is_entry: bool,
    pub turns: BTreeSet<Turn>,
    /// 从这条车道通过路口要看的灯，每盏对应一道停止线：它在哪条车道的末端，归哪个信号组管。
    /// 等待区尽头的停止线在路口里面，不在这条车道上。
    pub signals: BTreeMap<(usize, u32), Lamp>,
}

impl Mouth {
    /// 这条车道自己的停止线由信号灯控制。
    pub fn is_signalled(&self) -> bool {
        self.signals.keys().any(|(stop, _)| *stop == self.lane)
    }
}

/// 路口的一条臂：同一方向上的全部进口与出口车道，按横向位置从小到大排列。
#[derive(Debug)]
pub(crate) struct Arm {
    /// 离开路口的方向。
    pub out: Vec3,
    pub right: Vec3,
    pub mouths: Vec<Mouth>,
}

impl Arm {
    pub fn entries(&self) -> impl Iterator<Item = &Mouth> {
        self.mouths.iter().filter(|mouth| mouth.is_entry)
    }

    /// 臂两侧路缘与路口相接的两点。
    pub fn corners(&self, half: f32) -> [Vec3; 2] {
        let (first, last) = (&self.mouths[0], &self.mouths[self.mouths.len() - 1]);
        [first.at - self.right * half, last.at + self.right * half]
    }
}

/// 穿过路口的一条机动路径，只含路口内的部分。
#[derive(Debug)]
pub(crate) struct Crossing {
    pub from: usize,
    pub to: usize,
    pub line: Vec<Vec3>,
}

#[derive(Debug)]
pub(crate) struct Junction {
    /// 按方位角排列，相邻两条臂之间是一段路缘。
    pub arms: Vec<Arm>,
    pub crossings: Vec<Crossing>,
    /// 等待区所在的一段路径。
    pub waiting: Vec<Vec<Vec3>>,
    pub centre: Vec3,
}

#[derive(Debug)]
pub(crate) struct Plan {
    /// 与路网的车道边一一对应。
    pub lanes: Vec<Lane>,
    pub junctions: Vec<Junction>,
}

/// 从进口车道到出口车道的一次通过。
#[derive(Clone)]
struct Passage {
    junction: u32,
    /// 首尾是路口外的车道，中间在路口里面。
    lanes: Vec<usize>,
    /// 依次经过的停止线：在哪条车道的末端，归哪个信号组管。
    stops: Vec<(usize, u32)>,
    waiting: Vec<Vec<usize>>,
}

#[derive(Default)]
struct Draft {
    mouths: BTreeMap<(usize, bool), Mouth>,
    outs: BTreeMap<(usize, bool), Vec3>,
    crossings: Vec<Crossing>,
    waiting: BTreeSet<Vec<usize>>,
}

impl Plan {
    pub fn read(revision: &SharedNetworkRevision) -> Result<Self, String> {
        let mut lanes = lanes(revision)?;
        let (links, passages) = join(passages(revision)?, &lanes);
        for link in links {
            lanes[link].is_inner = true;
        }
        let mut drafts: BTreeMap<u32, (Draft, Vec<usize>)> = BTreeMap::new();
        for passage in passages {
            let (draft, inside) = drafts.entry(passage.junction).or_default();
            draft.add(&lanes, &passage);
            inside.extend(&passage.lanes[1..passage.lanes.len() - 1]);
        }
        let mut junctions = Vec::new();
        for (draft, inside) in drafts.into_values() {
            let junction = draft.finish(&lanes);
            if junction.arms.len() > 2 {
                junctions.push(junction);
                continue;
            }
            // 只有两条臂的是汇入或分流：按路段画，不当成路口。
            for lane in inside {
                lanes[lane].is_inner = false;
            }
        }
        Ok(Self { lanes, junctions })
    }
}

fn passages(revision: &SharedNetworkRevision) -> Result<Vec<Passage>, String> {
    let traffic = revision.traffic();
    let relations = traffic.relations();
    let mut passages = Vec::new();
    for raw in 0..traffic.maneuvers().maneuver_path_count() {
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(raw))
            .ok_or("机动路径缺失")?;
        let lanes: Vec<usize> = path.edges().iter().map(|edge| edge.index()).collect();
        let mut inside = path.edges().iter();
        let Some(junction) = inside.find_map(|&edge| relations.lane_edge_junction(edge)) else {
            continue;
        };
        let mut stops = Vec::new();
        for &gate in path.maneuver_gates() {
            let Some(group) = relations.gate_signal_group(gate) else {
                continue;
            };
            let stop = relations
                .maneuver_gate(gate)
                .and_then(|gate| relations.stop_line(gate.stop_line()))
                .ok_or("机动门没有停止线")?;
            stops.push((stop.edge().index(), group.raw()));
        }
        let waiting = path.waiting_zones().iter().filter_map(|&zone| {
            let zone = relations.waiting_zone(zone)?;
            let entry = relations.maneuver_gate(zone.entry_gate())?;
            let release = relations.maneuver_gate(zone.release_gate())?;
            let from = entry.transition_index() as usize + 1;
            Some(
                lanes
                    .get(from..=release.transition_index() as usize)?
                    .to_vec(),
            )
        });
        passages.push(Passage {
            junction: junction.raw(),
            waiting: waiting.collect(),
            stops,
            lanes,
        });
    }
    Ok(passages)
}

/// 有的路径在路口中间分成两条，用一小段路口外的车道相连（例如等待区之后）。
/// 把它们接成一次完整的通过，并返回这些连接用的车道。
fn join(passages: Vec<Passage>, lanes: &[Lane]) -> (BTreeSet<usize>, Vec<Passage>) {
    let first = |passage: &Passage| passage.lanes[0];
    let last = |passage: &Passage| passage.lanes[passage.lanes.len() - 1];
    let starts: BTreeSet<_> = passages
        .iter()
        .map(|one| (one.junction, first(one)))
        .collect();
    let links: BTreeSet<usize> = passages
        .iter()
        .filter(|one| starts.contains(&(one.junction, last(one))))
        .map(last)
        .filter(|&lane| line::length(&lanes[lane].line) < LONGEST_LINK)
        .collect();
    let joined = passages
        .iter()
        .filter(|one| !links.contains(&first(one)))
        .flat_map(|one| {
            if !links.contains(&last(one)) {
                return vec![one.clone()];
            }
            let rest = passages.iter().filter(|other| first(other) == last(one));
            rest.map(|other| {
                let mut whole = one.clone();
                whole.lanes.extend(&other.lanes[1..]);
                whole.stops.extend(&other.stops);
                whole.waiting.extend(other.waiting.iter().cloned());
                whole
            })
            .collect()
        })
        .collect();
    (links, joined)
}

fn lanes(revision: &SharedNetworkRevision) -> Result<Vec<Lane>, String> {
    let traffic = revision.traffic();
    let pose = revision
        .spatial()
        .and_then(|spatial| spatial.lane_pose())
        .ok_or("路网没有车道中心线")?;
    (0..traffic.lane_edge_count())
        .map(LaneEdgeOrdinal::from_raw)
        .map(|edge| {
            let geometry = pose.lane_geometry(edge).ok_or("车道缺少中心线")?;
            let points = geometry.points().iter();
            let line = line::tidy(points.map(|p| Vec3::new(p.x, p.y, p.z)).collect());
            if line.len() < 2 {
                return Err("车道中心线过短".into());
            }
            Ok(Lane {
                line,
                is_inner: traffic.relations().lane_edge_junction(edge).is_some(),
                has_stop: traffic.relations().stop_line_for_edge(edge).is_some(),
            })
        })
        .collect()
}

impl Draft {
    fn add(&mut self, lanes: &[Lane], passage: &Passage) {
        let (from, to) = (passage.lanes[0], passage.lanes[passage.lanes.len() - 1]);
        let (entry, exit) = (&lanes[from].line, &lanes[to].line);
        let ahead = line::heading(entry, entry.len() - 1);
        let after = line::heading(exit, 0);
        self.outs.insert((from, true), -ahead);
        self.outs.insert((to, false), after);
        let bend = line::right_of(ahead).dot(after);
        let turn = if ahead.dot(after) > 0.0 && bend.abs() < 0.5 {
            Turn::Through
        } else if bend < 0.0 {
            Turn::Left
        } else {
            Turn::Right
        };
        let mouth = |lane, at, is_entry| Mouth {
            lane,
            at,
            lateral: 0.0,
            is_entry,
            turns: BTreeSet::new(),
            signals: BTreeMap::new(),
        };
        self.mouths
            .entry((to, false))
            .or_insert_with(|| mouth(to, exit[0], false));
        let entry = self
            .mouths
            .entry((from, true))
            .or_insert_with(|| mouth(from, entry[entry.len() - 1], true));
        entry.turns.insert(turn);
        // 相连的停止线归同一个信号组时共用一盏灯：灯在路口对面，越过第一道线之后看的还是它。
        let shown = passage.stops.chunk_by(|a, b| a.1 == b.1);
        let count = shown.clone().count();
        for (index, stops) in shown.enumerate() {
            let is_last = index + 1 == count;
            let lamp = entry.signals.entry(stops[0]).or_default();
            lamp.stops.extend(stops.iter().map(|(lane, _)| *lane));
            lamp.goes
                .insert(if is_last { Go::Turn(turn) } else { Go::Wait });
        }
        self.crossings.push(Crossing {
            from,
            to,
            line: join_lines(lanes, &passage.lanes[1..passage.lanes.len() - 1]),
        });
        self.waiting.extend(passage.waiting.iter().cloned());
    }

    fn finish(self, lanes: &[Lane]) -> Junction {
        let count = self.mouths.len().max(1) as f32;
        let centre = self.mouths.values().map(|mouth| mouth.at).sum::<Vec3>() / count;
        let mut arms: Vec<Arm> = Vec::new();
        for (key, mut mouth) in self.mouths {
            let out = self.outs[&key];
            let arm = arms.iter_mut().find(|arm| {
                arm.out.dot(out) > SAME_ARM_COS
                    && arm
                        .mouths
                        .iter()
                        .any(|other| (other.at - mouth.at).dot(arm.right).abs() < ARM_GAP)
            });
            if let Some(arm) = arm {
                mouth.lateral = mouth.at.dot(arm.right);
                arm.mouths.push(mouth);
            } else {
                let right = line::right_of(out);
                mouth.lateral = mouth.at.dot(right);
                arms.push(Arm {
                    out,
                    right,
                    mouths: vec![mouth],
                });
            }
        }
        for arm in &mut arms {
            arm.mouths.sort_by(|a, b| a.lateral.total_cmp(&b.lateral));
        }
        arms.sort_by(|a, b| {
            let angle = |arm: &Arm| {
                let sum: Vec3 = arm.mouths.iter().map(|mouth| mouth.at - centre).sum();
                libm::atan2f(sum.z, sum.x)
            };
            angle(a).total_cmp(&angle(b))
        });
        Junction {
            arms,
            crossings: self.crossings,
            waiting: self
                .waiting
                .iter()
                .map(|zone| join_lines(lanes, zone))
                .collect(),
            centre,
        }
    }
}

fn join_lines(lanes: &[Lane], parts: &[usize]) -> Vec<Vec3> {
    line::tidy(
        parts
            .iter()
            .flat_map(|&lane| &lanes[lane].line)
            .copied()
            .collect(),
    )
}
