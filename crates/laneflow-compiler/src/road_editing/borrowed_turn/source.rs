//! 从道路端口重建完整 LFRE。草案和正式候选共用输入构造，只有后者写入保护与策略。
use super::curve::{Connector, edge_in, line, metres};
use super::sweep::Protection;
use super::*;
use crate::{
    GateInterpretation, GateProhibition, GeometryAccuracyProfile, GeometryDirectionProfile,
    ManeuverDirection, RegulationIdentity,
};
use RoadEditingDeclaration as D;
use laneflow_static_contract::{MIN_LANE_EDGE_LENGTH_MM, SignalAspect};
use std::collections::BTreeMap;
type Builder<'a> = RoadEditingSourceModuleBuilder<'a>;
// 与发射的等宽车道共用同一尺寸。
pub(super) const LANE_HALF_WIDTH_MM: i64 = 1_750;

struct Crossing {
    left: usize,
    right: usize,
    stations: [u32; 2],
}

pub(super) struct Layout {
    pub crest: Option<crest::Crest>,
    pub roads: Vec<Vec<Part>>,
    pub connectors: Vec<Connector>,
    pub links: connected::Links,
    pub entry: Vec<bool>,
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Part {
    pub key: String,
    pub id: LaneEdgeId,
    pub stations: [i64; 2],
    pub ramp: Option<plateau::Ramp>,
    cut_by: [usize; 2],
    separate: bool,
}

impl Part {
    pub fn short(&self, road: usize, need_mm: u64) -> Failure {
        Failure::ShortSection {
            road,
            stations_mm: self.stations,
            cut_by: self.cut_by,
            need_mm,
        }
    }

    fn check_length(&self, road: usize) -> Result<()> {
        // 直线沿坐标轴，规范化后的弦长就是两个 binary32 主轴坐标之差的绝对值。
        // 边长下限可以取等，空间弦长下限不能取等，恰好 100 mm 时须按实际坐标判断。
        let [a, b] = self.stations;
        let edge = u64::from(MIN_LANE_EDGE_LENGTH_MM).saturating_sub(a.abs_diff(b));
        let chord = curve::extension_mm(a.min(b) as f64 / 1_000., a.max(b) as f64 / 1_000.);
        if edge.max(chord) > 0 {
            return Err(self.short(road, edge.max(chord)));
        }
        Ok(())
    }
}

impl Layout {
    pub fn build(j: &Junction, surface: curve::Surface, budget: &mut Budget) -> Result<Self> {
        let mut roles = vec![None; j.roads.len()];
        for (i, m) in j.paths.iter().enumerate() {
            budget.charge(i, 1)?;
            for (r, entry) in [(m.entry, true), (m.exit, false)] {
                if r >= roles.len() || roles[r].replace(entry).is_some_and(|was| was != entry) {
                    return Err(Failure::Topology(i));
                }
            }
            if j.roads[m.entry].junction != j.roads[m.exit].junction || j.paths[..i].contains(m) {
                return Err(Failure::Topology(i));
            }
        }
        let entry = roles
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or(Failure::Missing("未编制的接入车道"))?;
        let links = connected::Links::build(j, &entry, budget)?;
        let separate = j
            .corridor_crossing
            .map(|index| {
                let access = j
                    .accesses
                    .get(index)
                    .filter(|a| !a.parking)
                    .ok_or(Failure::Missing("连接车道横移包络"))?;
                let [(a, ..), (b, ..)] = access.sides[..] else {
                    return Err(Failure::Stale);
                };
                if [a, b].iter().any(|&i| entry[i] || !links.shared(i))
                    || links.destination(a) == links.destination(b)
                    || j.roads[a].junction != j.roads[b].junction
                    || j.roads[links.destination(a)].junction
                        != j.roads[links.destination(b)].junction
                {
                    return Err(Failure::Missing("同一对相连路口的两条出口"));
                }
                Ok([a, b])
            })
            .transpose()?;
        let mut roads = Vec::new();
        for (i, r) in j.roads.iter().enumerate() {
            budget.charge(i, j.roads.len() as u64)?;
            let axis = usize::from(r.heading.vector()[0] == 0.);
            let direction = r.heading.vector()[axis] as i64;
            let here = i64::from(r.boundary_mm[axis]);
            let end =
                here + if entry[i] { -direction } else { direction } * i64::from(r.outside_mm);
            let mut cuts = BTreeMap::from([(here, i), (end, i)]);
            for (k, s) in j
                .roads
                .iter()
                .enumerate()
                .filter(|(_, s)| s.corridor == r.corridor)
            {
                if s.heading.vector()[axis] == 0. {
                    return Err(Failure::Topology(k));
                }
                let at = i64::from(s.boundary_mm[axis]);
                let far = at
                    + s.heading.vector()[axis] as i64
                        * if entry[k] { -1 } else { 1 }
                        * i64::from(s.outside_mm);
                for cut in [at, far] {
                    if cut > here.min(end) && cut < here.max(end) {
                        cuts.entry(cut).or_insert(k);
                    }
                }
            }
            let mut ordered: Vec<_> = cuts.into_iter().collect();
            if direction < 0 {
                ordered.reverse();
            }
            let ramp = if let Some(p) = j.plateau {
                budget.charge(i, i as u64 + 1)?;
                Some(p.ramp(j, i, entry[i], ordered.len())?)
            } else {
                None
            };
            let mut parts = Vec::new();
            for (n, ab) in ordered.windows(2).enumerate() {
                let key = format!("road-{}-{n}", links.origin(i));
                let separate = separate.is_some_and(|s| s.contains(&links.origin(i)));
                parts.push(Part {
                    id: edge_in(if separate { CORRIDOR } else { DOCUMENT }, &key)?,
                    separate,
                    key,
                    stations: [ab[0].0, ab[1].0],
                    ramp,
                    cut_by: [ab[0].1, ab[1].1],
                });
            }
            roads.push(parts);
        }
        // 先核对整轮的接入和走廊。可调整的几何不足不能掩盖另一条道路的错接。
        Self::check_windows(j, &entry, &links, budget)?;
        for (road, chain) in roads.iter().enumerate() {
            for section in chain {
                section.check_length(road)?;
            }
        }
        let mut connectors = Vec::new();
        let mut missing = Vec::new();
        for (i, m) in j.paths.iter().enumerate() {
            j.design
                .default_vehicle
                .check_tightening(j.design.minimums, m.vehicle)
                .map_err(|_| Failure::Geometry(i))?;
            match curve::connect(j, surface, i, budget) {
                Ok(mut c) => {
                    if let Some(authored) = j.authored_curves.get(&i) {
                        // 位置、切向、曲率、过渡、接缝标志及全部端点须与独立求解相符。
                        // 此后实际写入作者的程序。两遍编制都从 LFRE 回读并逐弦检查。
                        if c.curve.as_ref() != Some(authored) {
                            return Err(Failure::Geometry(i));
                        }
                        c.curve = Some(authored.clone());
                    }
                    connectors.push(c);
                }
                Err(Failure::Adjust(mut d)) => missing.append(&mut d),
                Err(e) => return Err(e),
            }
        }
        Shortfall::check(missing)?;
        if connectors.iter().all(|c| c.turn().is_none()) {
            return Err(Failure::Missing("借道右转"));
        }
        Ok(Self {
            crest: crest::Crest::build(j, &roads, budget)?,
            links,
            roads,
            connectors,
            entry,
        })
    }

    // 两侧的站位从各自的边界量起。用同一世界坐标核对整个窗口，
    // 包括错开的停止线、反向车道以及已经退出道路区段的内部边。
    fn check_windows(
        j: &Junction,
        entry: &[bool],
        links: &connected::Links,
        budget: &mut Budget,
    ) -> Result<()> {
        let v = j.design.default_vehicle;
        let radius = i64::from(v.front_mm.max(v.rear_mm)) + i64::from(v.width_mm.div_ceil(2));
        let mut shortage = None;
        for (index, a) in j.accesses.iter().enumerate() {
            for &(r, start, end) in &a.sides {
                let need = (radius - i64::from(start))
                    .max(i64::from(end) + radius - i64::from(j.roads[r].outside_mm));
                if need > 0 {
                    shortage.get_or_insert(Failure::Space(r, need as u64));
                }
            }
            if a.parking {
                continue;
            }
            if j.crossing == Some(index) || j.corridor_crossing == Some(index) {
                // 两条直行包络间的空隙可能正好被斜行的车角扫到。与第三车道检查共用
                // 后轴轨迹和设计车外扩量，先转到 i64，闭合禁入区相切也不放行。
                budget.charge(index, 1 + j.obstacles.len() as u64)?;
                let lo = a.trace.min.map(|x| i64::from(x) - radius);
                let hi = a.trace.max.map(|x| i64::from(x) + radius);
                if (0..2).any(|d| {
                    lo[d] <= i64::from(j.pavement.min[d]) || hi[d] >= i64::from(j.pavement.max[d])
                }) {
                    return Err(Failure::CrossingClearance {
                        access: index,
                        obstacle: None,
                    });
                }
                if let Some(hole) = j.obstacles.iter().position(|h| {
                    (0..2).all(|d| lo[d] <= i64::from(h.max[d]) && hi[d] >= i64::from(h.min[d]))
                }) {
                    return Err(Failure::CrossingClearance {
                        access: index,
                        obstacle: Some(hole),
                    });
                }
            }
            let [(from, ..), (to, ..)] = a.sides[..] else {
                return Err(Failure::Missing("横移两侧窗口"));
            };
            budget.charge(from, j.roads.len() as u64)?;
            let source = &j.roads[from];
            let target = &j.roads[to];
            let axis = usize::from(source.heading.vector()[0] == 0.);
            let x = source.boundary_mm[1 - axis];
            let y = target.boundary_mm[1 - axis];
            if source.corridor != target.corridor || source.heading != target.heading || x == y {
                return Err(Failure::Topology(to));
            }
            let lo = i64::from(a.trace.min[axis]) - radius;
            let hi = i64::from(a.trace.max[axis]) + radius;
            let left = i64::from(a.trace.min[1 - axis]) - radius - LANE_HALF_WIDTH_MM;
            let right = i64::from(a.trace.max[1 - axis]) + radius + LANE_HALF_WIDTH_MM;
            for (r, road) in j.roads.iter().enumerate() {
                if road.corridor != source.corridor {
                    continue;
                }
                let boundary = i64::from(road.boundary_mm[axis]);
                let sign = if entry[r] { -1 } else { 1 };
                let outward = sign * road.heading.vector()[axis] as i64;
                let outer = boundary + outward * i64::from(road.outside_mm);
                if links.origin(r) == links.origin(from) || links.origin(r) == links.origin(to) {
                    let need = (boundary.min(outer) - lo).max(hi - boundary.max(outer));
                    if need > 0 {
                        shortage.get_or_insert(Failure::Space(r, need as u64));
                    }
                } else if (left..=right).contains(&i64::from(road.boundary_mm[1 - axis])) {
                    let inner = boundary - outward * i64::from(road.internal_mm);
                    if inner.min(outer) <= hi && inner.max(outer) >= lo {
                        return Err(Failure::Topology(r));
                    }
                }
            }
        }
        shortage.map_or(Ok(()), Err)
    }

    pub(super) fn parking_point(&self, j: &Junction, p: ParkingPoint) -> Result<(&Part, u32)> {
        let a = j
            .accesses
            .get(p.access)
            .filter(|a| a.parking)
            .ok_or(Failure::Missing("停车出入轨迹"))?;
        let [(road, lo, hi)] = a.sides[..] else {
            return Err(Failure::Stale);
        };
        let r = &j.roads[road];
        let inward = self.entry[road];
        // 车头到后轴的合法范围必须全部落在同一包络。不能只用当前 LFPS 样车。
        let front = i64::from(p.front_mm);
        let min = i64::from(j.design.minimums.front_mm);
        let max = i64::from(j.design.default_vehicle.front_mm);
        let (from, to) = if inward {
            (front + min, front + max)
        } else {
            (front - max, front - min)
        };
        if from < i64::from(lo) || to > i64::from(hi) || j.grade_rate != 0. {
            return Err(Failure::Missing("停车锚点后轴包络或平面站位"));
        }
        let axis = usize::from(r.heading.vector()[0] == 0.);
        let dir = r.heading.vector()[axis] as i64;
        let at = i64::from(r.boundary_mm[axis]) + if inward { -dir } else { dir } * front;
        for part in &self.roads[road] {
            let [start, end] = part.stations;
            if start.min(end) < at && at < start.max(end) {
                return Ok((
                    part,
                    u32::try_from(at.abs_diff(start)).map_err(|_| Failure::Stale)?,
                ));
            }
        }
        Err(Failure::Missing("停车锚点所在的完整道路段"))
    }

    fn crossing(&self, j: &Junction, index: Option<usize>) -> Result<Option<Crossing>> {
        let Some(index) = index else {
            return Ok(None);
        };
        let access = j
            .accesses
            .get(index)
            .filter(|a| !a.parking)
            .ok_or(Failure::Missing("指定的横移包络"))?;
        let [(left, l, h), (right, lo, hi)] = access.sides[..] else {
            return Err(Failure::Stale);
        };
        let a = &j.roads[left];
        let b = &j.roads[right];
        // 只支持两条等长、对齐的直线道路。不得用错位分段另一侧的许可填补断点。
        let [dx, dz] = a.heading.vector();
        if j.grade_rate != 0.
            || self.links.origin(left) != left
            || self.links.origin(right) != right
            || self.entry[left] != self.entry[right]
            || a.outside_mm != b.outside_mm
            || self.roads[left].len() != 1
            || self.roads[right].len() != 1
            || [l, h] != [lo, hi]
            || l >= h
            || i64::from(b.boundary_mm[0]) - i64::from(a.boundary_mm[0])
                != -dz as i64 * 2 * LANE_HALF_WIDTH_MM
            || i64::from(b.boundary_mm[1]) - i64::from(a.boundary_mm[1])
                != dx as i64 * 2 * LANE_HALF_WIDTH_MM
        {
            return Err(Failure::Topology(right));
        }
        let stations = if self.entry[left] {
            [a.outside_mm - h as u32, a.outside_mm - l as u32]
        } else {
            [l as u32, h as u32]
        };
        Ok(Some(Crossing {
            left,
            right,
            stations,
        }))
    }

    fn boundary(&self, i: usize) -> &str {
        let chain = &self.roads[i];
        &chain[if self.entry[i] { chain.len() - 1 } else { 0 }].key
    }

    pub fn profile(&self, mut limits: CompileProfile) -> CompileProfile {
        limits.turns = Some(Arc::new(Declarations(
            self.connectors
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.turn().map(|t| (format!("path-{i}"), c.id, t)))
                .collect(),
        )));
        limits
    }

    fn boundary_reference(&self, i: usize) -> Result<LaneEdgeReference> {
        let key = self.boundary(i);
        Ok(if self.roads[i][0].separate {
            LaneEdgeReference::imported(CORRIDOR, vec![], key)?
        } else {
            LaneEdgeReference::local(key)?
        })
    }

    fn roads<'a>(
        &self,
        j: &Junction,
        b: &mut Builder<'a>,
        mut corridor: Option<&mut Builder<'a>>,
    ) -> Result<()> {
        let local = self.crossing(j, j.crossing)?;
        if let Some(c) = &local
            && (self.roads[c.left][0].separate || self.roads[c.right][0].separate)
        {
            return Err(Failure::Missing("横移车道重复编制"));
        }
        let separate = self.crossing(j, j.corridor_crossing)?;
        let lane_width = (LANE_HALF_WIDTH_MM * 2) as f64 / 1_000.;
        let mut junctions = BTreeMap::<_, (Vec<_>, Vec<_>)>::new();
        for (i, parts) in self.roads.iter().enumerate() {
            let r = &j.roads[i];
            let axis = usize::from(r.heading.vector()[0] == 0.);
            let pos = |station: i64| {
                let mut p = r.at(0.);
                p[axis] = station as f64 / 1_000.;
                p
            };
            let inlet = self.links.destination(i);
            // 共用车道的进口只声明本端停止线、边界和内部边。
            let external = if self.links.origin(i) == i {
                parts.as_slice()
            } else {
                &[]
            };
            for (n, part) in external.iter().enumerate() {
                let key = &part.key;
                let [a, z] = part.stations.map(pos);
                let mut next = Vec::new();
                if let Some(part) = parts.get(n + 1) {
                    next.push(LaneEdgeReference::local(&part.key)?);
                } else if self.entry[inlet] {
                    // 经过内部边的跳转由机动路径给出，普通直连还须在车道图中声明。
                    for (path, connector) in j.paths.iter().zip(&self.connectors) {
                        if path.entry == inlet && connector.curve.is_none() {
                            if part.separate {
                                return Err(Failure::Missing("独立走廊出口需要完整下游机动"));
                            }
                            next.push(self.boundary_reference(path.exit)?);
                        }
                    }
                }
                let (b, crossing) = if part.separate {
                    (corridor.as_deref_mut().ok_or(Failure::Stale)?, &separate)
                } else {
                    (&mut *b, &local)
                };
                let paired = crossing.as_ref().filter(|c| c.left == i);
                if crossing.as_ref().is_some_and(|c| c.right == i) {
                    // 车道和区段随左侧走向一起编制，边仍用自己的身份、限速及机动。
                    b.add_declaration(D::LaneEdge(LaneEdgeInput::try_new(
                        key,
                        metres(r.speed_mm_s),
                        next,
                        None,
                    )?))?;
                    continue;
                }
                let section = RoadSectionReference::owner_scoped(vec![key.clone()], "section")?;
                let lane = AuthoringLaneReference::owner_scoped(
                    vec![key.clone(), "section".into()],
                    "lane",
                )?;
                b.add_alignment(RoadAlignmentInput::try_new(
                    key,
                    if j.corridor_crossing.is_some() && !part.separate {
                        CanonicalFrameReference::imported(CORRIDOR, vec![], "frame")?
                    } else {
                        CanonicalFrameReference::local("frame")?
                    },
                    match (part.ramp, self.crest.filter(|c| c.left == i)) {
                        (Some(ramp), None) => ramp.program()?,
                        (None, Some(crest)) => crest.program()?,
                        (None, None) => line(a, z)?,
                        _ => return Err(Failure::Stale),
                    },
                )?)?;
                let mut corridor = RoadCorridorInput::try_new(
                    key,
                    RoadAlignmentReference::try_new(key)?,
                    0.,
                    RoadEditingStationEnd::AlignmentEnd,
                    section.clone(),
                    lane.clone(),
                    vec![RoadEditingCorridorElement::RoadSection(section.clone())],
                )?;
                let mut lanes = vec![lane.clone()];
                let mut boundaries = Vec::new();
                if let Some(pair) = paired {
                    let right = AuthoringLaneReference::owner_scoped(
                        vec![key.clone(), "section".into()],
                        "right",
                    )?;
                    lanes.push(right.clone());
                    let [low, high] = pair.stations.map(|s| BoundaryStation::Fixed(metres(s)));
                    boundaries.push(BoundaryExtentInput {
                        left: BoundaryMemberInput::AuthoringLane(lane),
                        right: BoundaryMemberInput::AuthoringLane(right),
                        kind: BoundaryExtentKind::Rule,
                        local_key: "cross".into(),
                        low,
                        high,
                        payload: Some(BoundaryPayloadInput::CrossingRule {
                            directions: 3,
                            effect: 1,
                        }),
                        canvas_selection: None,
                    });
                }
                if paired.is_some() || part.ramp.is_some() {
                    corridor = corridor.with_cross_section(CrossSectionCoverage::Complete, vec![]);
                }
                b.add_declaration(D::RoadCorridor(corridor))?;
                b.add_declaration(D::RoadSection(
                    RoadSectionInput::try_new(
                        "section",
                        "motorLane",
                        lanes,
                        RoadCorridorReference::local(key)?,
                    )?
                    .with_boundary_extents(boundaries),
                ))?;
                let mut add_lane = |name: &str, edge: &str| -> Result<()> {
                    let mut input = AuthoringLaneInput::try_new(
                        name,
                        LaneEdgeReference::local(edge)?,
                        RoadEditingLaneDirection::Forward,
                        LinearWidthProfile::try_new(lane_width, lane_width)?,
                        None,
                        section.clone(),
                    )?;
                    if paired.is_some() || part.ramp.is_some() {
                        input = input.with_wheel_support(Some(true));
                    }
                    b.add_declaration(D::AuthoringLane(input))?;
                    Ok(())
                };
                add_lane("lane", key)?;
                if let Some(pair) = paired {
                    add_lane("right", self.boundary(pair.right))?;
                }
                b.add_declaration(D::LaneEdge(LaneEdgeInput::try_new(
                    key,
                    metres(r.speed_mm_s),
                    next,
                    None,
                )?))?;
            }
            let edge = self.boundary_reference(i)?;
            if self.entry[i] {
                b.add_declaration(D::StopLine(StopLineInput::try_new(
                    format!("stop-{i}"),
                    edge.clone(),
                )?))?;
            }
            let (boundary, internal) = junctions.entry(r.junction).or_default();
            boundary.push(edge);
            if r.internal_mm > 0 {
                let key = format!("inside-{i}");
                let d = f64::from(r.internal_mm);
                let [a, z] = if self.entry[i] { [0., d] } else { [-d, 0.] };
                b.add_declaration(D::LaneEdge(LaneEdgeInput::try_new(
                    &key,
                    metres(r.speed_mm_s),
                    vec![],
                    Some(line(r.at(a), r.at(z))?),
                )?))?;
                internal.push(LaneEdgeReference::local(key)?);
            }
        }
        for (i, c) in self.connectors.iter().enumerate() {
            let Some(curve) = &c.curve else { continue };
            b.add_declaration(D::LaneEdge(LaneEdgeInput::try_new(
                &c.key,
                metres(j.paths[i].speed_mm_s),
                vec![],
                Some(curve.clone()),
            )?))?;
            let (_, internal) = junctions.get_mut(&j.owner(i)).ok_or(Failure::Stale)?;
            internal.push(LaneEdgeReference::local(&c.key)?);
        }
        for (owner, (boundary, internal)) in junctions {
            b.add_declaration(D::Junction(JunctionInput::try_new(
                Junction::key(owner),
                boundary,
                internal,
            )?))?;
        }
        Ok(())
    }

    pub fn write(
        &self,
        j: &Junction,
        protection: Option<&Protection>,
        limits: &CompileProfile,
    ) -> Result<Sources> {
        let mut corridor = if let Some(i) = j.corridor_crossing {
            let mut digest = sha2::Sha256::new();
            digest.update(CORRIDOR);
            digest.update(RULE.to_le_bytes());
            j.bind_crest(&mut digest);
            let access = &j.accesses[i];
            for &(id, from, to) in &access.sides {
                let r = &j.roads[id];
                digest.update((id as u64).to_le_bytes());
                digest.update([r.heading as u8]);
                for value in r.boundary_mm.into_iter().chain([from, to]) {
                    digest.update(value.to_le_bytes());
                }
                for value in [r.junction, r.corridor, r.outside_mm, r.speed_mm_s] {
                    digest.update(value.to_le_bytes());
                }
            }
            for value in access.trace.min.into_iter().chain(access.trace.max) {
                digest.update(value.to_le_bytes());
            }
            let header = RoadEditingModuleHeader::try_new(
                j.design,
                CORRIDOR,
                CORRIDOR,
                vec![],
                RoadEditingProvenance::generated(
                    TOOL,
                    digest.finalize().into(),
                    sha2::Sha256::digest(RULE.to_le_bytes()).into(),
                    None,
                    "connected corridor",
                )?,
            )?;
            Some(Builder::new(
                header,
                GeometryAccuracyProfile::Fine2Cm,
                GeometryDirectionProfile::Smooth1Deg,
                limits,
            )?)
        } else {
            None
        };
        let mut header = RoadEditingModuleHeader::try_new(
            j.design,
            DOCUMENT,
            DOCUMENT,
            if corridor.is_some() {
                vec![CORRIDOR.to_owned()]
            } else {
                vec![]
            },
            RoadEditingProvenance::generated(
                TOOL,
                j.digest(),
                sha2::Sha256::digest(RULE.to_le_bytes()).into(),
                None,
                "right turn verification",
            )?,
        )?;
        if protection.is_some() {
            header = header.with_passage_proof(PassageProof::pending(TOOL, RULE)?);
        }
        let mut b = Builder::new(
            header,
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
            limits,
        )?;
        corridor
            .as_mut()
            .unwrap_or(&mut b)
            .add_declaration(D::CanonicalFrame(CanonicalFrameInput::try_new("frame")?))?;
        b.add_declaration(D::ParticipantClass(ParticipantClassInput::try_new(
            "motor",
        )?))?;
        self.roads(j, &mut b, corridor.as_mut())?;
        if let Some(pool) = &j.parking {
            let anchors = |points: &[ParkingPoint]| {
                points
                    .iter()
                    .map(|&p| {
                        let (part, mm) = self.parking_point(j, p)?;
                        Ok(ParkingLaneAnchor::try_new(
                            if part.separate {
                                LaneEdgeReference::imported(CORRIDOR, vec![], &part.key)?
                            } else {
                                LaneEdgeReference::local(&part.key)?
                            },
                            metres(mm),
                        )?)
                    })
                    .collect::<Result<Vec<_>>>()
            };
            b.add_declaration(D::ParkingFacility(
                ParkingFacilityInput::try_new("parking")?.with_virtual_capacity(
                    pool.capacity,
                    anchors(&pool.entries)?,
                    anchors(&pool.exits)?,
                ),
            ))?;
        }
        if let Some(signal) = &j.signal {
            for (id, controller) in signal.controllers.iter().enumerate() {
                add_signal(&mut b, id, controller, signal.groups(id))?;
            }
        }
        let mut gates = Vec::new();
        let mut streams = Vec::new();
        let mut gaps = BTreeMap::new();
        if let Some(p) = protection {
            for (z, zone) in p.zones.iter().enumerate() {
                let [a, b_owner] = zone.pair.map(|i| j.owner(i));
                if a != b_owner {
                    return Err(Failure::Stale);
                }
                b.add_declaration(D::ConflictZone(ConflictZoneInput::try_new(
                    format!("zone-{z}"),
                    JunctionReference::local(Junction::key(a))?,
                )?))?;
            }
        }
        for (i, m) in j.paths.iter().enumerate() {
            let owner = Junction::key(j.owner(i));
            let junction = JunctionReference::local(&owner)?;
            let movement = format!("movement-{i}");
            let key = format!("path-{i}");
            let owners = vec![owner.clone(), movement.clone()];
            let path = ManeuverPathReference::owner_scoped(owners, &key)?;
            let direction = if self.connectors[i].bend.is_some() {
                ManeuverDirection::Right
            } else {
                ManeuverDirection::Straight
            };
            b.add_declaration(D::Movement(
                MovementInput::try_new(
                    &movement,
                    junction.clone(),
                    format!("in-{}", m.entry),
                    format!("out-{}", m.exit),
                )?
                .with_turn_direction(direction),
            ))?;
            let mut inside = Vec::new();
            if j.roads[m.entry].internal_mm != 0 {
                inside.push(LaneEdgeReference::local(format!("inside-{}", m.entry))?);
            }
            if self.connectors[i].curve.is_some() {
                inside.push(LaneEdgeReference::local(&self.connectors[i].key)?);
            }
            if j.roads[m.exit].internal_mm != 0 {
                inside.push(LaneEdgeReference::local(format!("inside-{}", m.exit))?);
            }
            b.add_declaration(D::ManeuverPath(
                ManeuverPathInput::try_new(
                    &key,
                    MovementReference::owner_scoped(vec![owner.clone()], &movement)?,
                    self.boundary_reference(m.entry)?,
                    inside,
                    self.boundary_reference(m.exit)?,
                )?
                .with_design_vehicle(m.vehicle),
            ))?;
            let control = if let Some(plan) = &j.signal {
                let (id, g) = plan.path_groups[i];
                let key = Signal::group_key(id.into(), g.into());
                RoadEditingSignalControl::SignalGroup(SignalGroupReference::local(key)?)
            } else {
                RoadEditingSignalControl::None
            };
            b.add_declaration(D::ManeuverGate(ManeuverGateInput::try_new(
                "admit",
                path.clone(),
                0,
                StopLineReference::local(format!("stop-{}", m.entry))?,
                control,
            )?))?;
            let Some(p) = protection else { continue };
            let gate =
                ManeuverGateReference::owner_scoped(vec![owner.clone(), movement, key], "admit")?;
            let (kind, ban) = if j.signal.is_some() {
                (GateInterpretation::PermissiveGroup, GateProhibition::OnRed)
            } else {
                (GateInterpretation::Uncontrolled, GateProhibition::None)
            };
            gates.push(PolicyGateRuleInput::try_new(
                format!("gate-{i}"),
                gate.clone(),
                None,
                kind,
                ban,
                vec!["basis".into()],
            )?);
            for flow in p.flows.iter().filter(|flow| flow.path == i) {
                let mut passages = Vec::new();
                for &(z, side) in &flow.passages {
                    let zone = &p.zones[z];
                    passages.push(ConflictPassageInput::new(
                        m.vehicle.coverage(j.design.minimums, PassageOrigin::Tool),
                        ConflictZoneReference::owner_scoped(
                            vec![owner.clone()],
                            format!("zone-{z}"),
                        )?,
                        PathAnchorInput::gate(gate.clone()),
                        p.paths[i].anchor(zone.end[side])?,
                    ));
                }
                let targets = flow
                    .targets
                    .iter()
                    .map(|&peer| stream(&owner, &p.flows[peer]))
                    .collect::<Result<Vec<_>>>()?;
                let gap = flow.gap();
                if let Some(key) = &gap {
                    let [a, c, d] = j.gap(i).map(u64::from);
                    gaps.insert(
                        key.clone(),
                        PolicyGapProfileInput::try_new(key, "1", a, c, d)?,
                    );
                }
                b.add_declaration(D::ParticipantStream(ParticipantStreamInput::try_new(
                    flow.key(),
                    junction.clone(),
                    path.clone(),
                    passages,
                )?))?;
                streams.push(PolicyStreamRuleInput::try_new(
                    format!("rule-{i}-{}", flow.local),
                    stream(&owner, flow)?,
                    None,
                    flow.priority,
                    targets,
                    gap,
                    vec!["basis".into()],
                )?);
            }
        }
        if protection.is_some() {
            let basis = PolicyEvidenceInput::try_new(
                "basis",
                "repository:docs/design/borrowed-lane-turns.md#protection",
                None,
            )?;
            b.add_declaration(D::RightOfWayPolicySet(RightOfWayPolicySetInput::try_new(
                "rules",
                RegulationIdentity::try_new("engineering", "borrowed-right-1")?,
                vec![basis],
                gaps.into_values().collect(),
                streams,
                gates,
            )?))?;
        }
        let mut buffer = RoadEditingSourceWriter::new(limits).write(b.finish()?)?;
        let corridor = corridor
            .map(|builder| RoadEditingSourceWriter::new(limits).write(builder.finish()?))
            .transpose()?;
        if protection.is_some() {
            let input = corridor
                .as_ref()
                .map(|c| {
                    RoadEditingModuleInput::try_new(CORRIDOR, c.as_bytes(), None)
                        .map_err(|_| Failure::Stale)
                })
                .transpose()?;
            buffer.bind_with_corridor(DOCUMENT, limits, input)?;
        }
        Ok(Sources {
            main: buffer,
            corridor,
        })
    }
}
use sha2::Digest;
fn stream(owner: &str, flow: &streams::Flow) -> Result<ParticipantStreamReference> {
    Ok(ParticipantStreamReference::owner_scoped(
        vec![owner.into()],
        flow.key(),
    )?)
}
fn add_signal(b: &mut Builder<'_>, id: usize, plan: &Controller, count: usize) -> Result<()> {
    let controller = Signal::controller_key(id);
    let mut groups = Vec::new();
    for g in 0..count {
        let key = Signal::group_key(id, g);
        groups.push(SignalGroupReference::local(key.clone())?);
        b.add_declaration(D::SignalGroup(SignalGroupInput::try_new(key)?))?;
    }
    let mut phases = Vec::new();
    for i in 0..3 * groups.len() {
        let aspect = [SignalAspect::Green, SignalAspect::Yellow, SignalAspect::Red][i % 3];
        let key = format!("phase-{i}");
        phases.push(SignalPhaseReference::owner_scoped(
            vec![controller.clone()],
            &key,
        )?);
        let mut states = Vec::new();
        for (g, group) in groups.iter().enumerate() {
            let value = if i / 3 == g {
                aspect
            } else {
                SignalAspect::Red
            };
            states.push(RoadEditingSignalPhaseState::try_new(group.clone(), value)?);
        }
        b.add_declaration(D::SignalPhase(SignalPhaseInput::try_new(
            key,
            plan.phases_ms[i % 3].into(),
            states,
            SignalControllerReference::local(&controller)?,
        )?))?;
    }
    b.add_declaration(D::SignalController(SignalControllerInput::try_new(
        controller,
        plan.offset_ms.into(),
        groups,
        phases,
    )?))?;
    Ok(())
}

impl Junction {
    fn bind_crest(&self, hash: &mut sha2::Sha256) {
        if self.corridor_rise_mm != 0 {
            hash.update(b"corridor-crest-v1");
            hash.update(self.corridor_rise_mm.to_le_bytes());
        }
    }

    // 固定宽度小端编码，变长项先写个数。来源中不能由几何倒推出的资料也参加绑定。
    pub(super) fn digest(&self) -> [u8; 32] {
        let mut hash = sha2::Sha256::new();
        hash.update(TOOL);
        self.bind_crest(&mut hash);
        if let Some(p) = self.plateau {
            hash.update(b"level-junction-v1");
            hash.update(p.half_extent_mm.to_le_bytes());
            hash.update(p.rise_mm.to_le_bytes());
        }
        macro_rules! fields {
            ($($x:expr),+ $(,)?) => {{ $(hash.update(($x).to_le_bytes());)+ }};
        }
        let vehicle = |v: DesignVehicle| [v.width_mm, v.front_mm, v.rear_mm, v.length_mm];
        fields!(
            RULE,
            self.id,
            self.grade_rate,
            self.speed_margin_mm_s,
            self.design.minimums.front_mm,
            self.design.minimums.rear_mm
        );
        for x in vehicle(self.design.default_vehicle)
            .into_iter()
            .chain(self.gaps_ms)
        {
            fields!(x);
        }
        fields!(self.connections.len() as u64);
        for c in &self.connections {
            fields!(c.exit as u64, c.entry as u64);
        }
        fields!(self.roads.len() as u64);
        for r in &self.roads {
            fields!(
                r.corridor,
                r.junction,
                r.boundary_mm[0],
                r.boundary_mm[1],
                r.heading as u8,
                r.outside_mm,
                r.internal_mm,
                r.speed_mm_s,
                r.reserve_mm,
                u8::from(r.fixed)
            );
        }
        fields!(self.paths.len() as u64);
        for m in &self.paths {
            fields!(m.entry as u64, m.exit as u64, m.speed_mm_s);
            for x in vehicle(m.vehicle) {
                fields!(x);
            }
            match m.shape {
                Shape::Straight => fields!(0_u8),
                Shape::OrdinaryRight {
                    radius_mm,
                    transition_mm,
                } => fields!(2_u8, radius_mm, transition_mm),
                Shape::Right {
                    radius_mm,
                    transition_mm,
                    straightening_mm,
                    verified_mm_s,
                } => fields!(
                    1_u8,
                    radius_mm,
                    transition_mm,
                    straightening_mm,
                    verified_mm_s
                ),
            }
        }
        // 合法程序由上面的道路、机动与本规则版本唯一确定，另绑定输入来源。
        fields!(self.authored_curves.len() as u64);
        for &i in self.authored_curves.keys() {
            fields!(i as u64);
        }
        fields!(self.obstacles.len() as u64, self.accesses.len() as u64);
        for r in std::iter::once(&self.pavement)
            .chain(&self.obstacles)
            .chain(self.accesses.iter().map(|a| &a.trace))
        {
            fields!(r.min[0], r.min[1], r.max[0], r.max[1]);
        }
        for a in &self.accesses {
            fields!(u8::from(a.parking), a.sides.len() as u64);
            for &(r, start, end) in &a.sides {
                fields!(r as u64, start, end);
            }
        }
        fields!(self.crossing.map_or(u64::MAX, |index| index as u64));
        fields!(self.corridor_crossing.map_or(u64::MAX, |i| i as u64));
        fields!(u8::from(self.parking.is_some()));
        if let Some(pool) = &self.parking {
            fields!(pool.capacity);
            for points in [&pool.entries, &pool.exits] {
                fields!(points.len() as u64);
                for p in points {
                    fields!(p.access as u64, p.front_mm);
                }
            }
        }
        fields!(self.ordinary_streams.len() as u64);
        for s in &self.ordinary_streams {
            fields!(s.path as u64, s.priority);
            for ids in [&s.partners, &s.yield_to] {
                fields!(ids.len() as u64);
                for &i in ids {
                    fields!(i as u64);
                }
            }
        }
        fields!(self.gap_overrides.len() as u64);
        for (&i, &[a, b, c]) in &self.gap_overrides {
            fields!(i as u64, a, b, c);
        }
        fields!(u8::from(self.signal.is_some()));
        if let Some(s) = &self.signal {
            fields!(s.controllers.len() as u64);
            for c in &s.controllers {
                for x in c.phases_ms {
                    fields!(x);
                }
                fields!(c.offset_ms);
            }
            fields!(s.step_ms, s.clearance.len() as u64);
            for &(id, g) in &s.path_groups {
                fields!(id, g);
            }
            for c in &s.clearance {
                fields!(
                    c.entry_ms,
                    c.clear_ms,
                    c.distance_mm,
                    c.lost_steps,
                    c.progress_mm
                );
            }
        }
        hash.finalize().into()
    }
}
