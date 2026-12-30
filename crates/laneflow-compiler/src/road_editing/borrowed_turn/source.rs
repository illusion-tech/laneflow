//! 从道路端口重建完整 LFRE。草案和正式候选共用输入构造，只有后者写入保护与策略。
use super::curve::{Connector, edge_id, line, metres};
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
const LANE_HALF_WIDTH_MM: i64 = 1_750;

pub(super) struct Layout {
    pub roads: Vec<Vec<Part>>,
    pub connectors: Vec<Connector>,
    pub entry: Vec<bool>,
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Part {
    pub key: String,
    pub id: LaneEdgeId,
    pub stations: [i64; 2],
    cut_by: [usize; 2],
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
            if j.paths[..i].contains(m) {
                return Err(Failure::Topology(i));
            }
        }
        let entry = roles
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or(Failure::Missing("未编制的接入车道"))?;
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
            let mut parts = Vec::new();
            for (n, ab) in ordered.windows(2).enumerate() {
                let key = format!("road-{i}-{n}");
                parts.push(Part {
                    id: edge_id(&key)?,
                    key,
                    stations: [ab[0].0, ab[1].0],
                    cut_by: [ab[0].1, ab[1].1],
                });
            }
            roads.push(parts);
        }
        // 先核对整轮的接入和走廊。可调整的几何不足不能掩盖另一条道路的错接。
        Self::check_windows(j, &entry, budget)?;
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
                Ok(c) => connectors.push(c),
                Err(Failure::Adjust(mut d)) => missing.append(&mut d),
                Err(e) => return Err(e),
            }
        }
        Shortfall::check(missing)?;
        if connectors.iter().all(|c| c.turn.is_none()) {
            return Err(Failure::Missing("借道右转"));
        }
        Ok(Self {
            roads,
            connectors,
            entry,
        })
    }

    // 两侧的站位从各自的边界量起。用同一世界坐标核对整个窗口，
    // 包括错开的停止线、反向车道以及已经退出道路区段的内部边。
    fn check_windows(j: &Junction, entry: &[bool], budget: &mut Budget) -> Result<()> {
        let v = j.design.default_vehicle;
        let radius = i64::from(v.front_mm.max(v.rear_mm)) + i64::from(v.width_mm.div_ceil(2));
        let mut shortage = None;
        for a in &j.accesses {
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
                if r == from || r == to {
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

    fn boundary(&self, i: usize) -> &str {
        let chain = &self.roads[i];
        &chain[if self.entry[i] { chain.len() - 1 } else { 0 }].key
    }

    pub fn profile(&self, mut limits: CompileProfile) -> CompileProfile {
        limits.turns = Some(Arc::new(Declarations(
            self.connectors
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.turn.map(|t| (format!("path-{i}"), c.id, t)))
                .collect(),
        )));
        limits
    }

    fn roads(&self, j: &Junction, b: &mut Builder<'_>) -> Result<()> {
        let lane_width = (LANE_HALF_WIDTH_MM * 2) as f64 / 1_000.;
        let mut boundary = Vec::new();
        let mut internal = Vec::new();
        for (i, parts) in self.roads.iter().enumerate() {
            let r = &j.roads[i];
            let axis = usize::from(r.heading.vector()[0] == 0.);
            let pos = |station: i64| {
                let mut p = r.at(0.);
                p[axis] = station as f64 / 1_000.;
                p
            };
            for (n, part) in parts.iter().enumerate() {
                let key = &part.key;
                let [a, z] = part.stations.map(pos);
                // 隔离路网不颁发横移许可。被切开的各车道单独成段，不能推导跨缺口的邻接。
                let section = RoadSectionReference::owner_scoped(vec![key.clone()], "section")?;
                let lane = AuthoringLaneReference::owner_scoped(
                    vec![key.clone(), "section".into()],
                    "lane",
                )?;
                b.add_alignment(RoadAlignmentInput::try_new(
                    key,
                    CanonicalFrameReference::local("frame")?,
                    line(a, z)?,
                )?)?;
                b.add_declaration(D::RoadCorridor(RoadCorridorInput::try_new(
                    key,
                    RoadAlignmentReference::try_new(key)?,
                    0.,
                    RoadEditingStationEnd::AlignmentEnd,
                    section.clone(),
                    lane.clone(),
                    vec![RoadEditingCorridorElement::RoadSection(section.clone())],
                )?))?;
                b.add_declaration(D::RoadSection(RoadSectionInput::try_new(
                    "section",
                    "motorLane",
                    vec![lane],
                    RoadCorridorReference::local(key)?,
                )?))?;
                b.add_declaration(D::AuthoringLane(AuthoringLaneInput::try_new(
                    "lane",
                    LaneEdgeReference::local(key)?,
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(lane_width, lane_width)?,
                    None,
                    section,
                )?))?;
                let next = parts
                    .get(n + 1)
                    .map(|next| LaneEdgeReference::local(&next.key))
                    .transpose()?
                    .into_iter()
                    .collect();
                b.add_declaration(D::LaneEdge(LaneEdgeInput::try_new(
                    key,
                    metres(r.speed_mm_s),
                    next,
                    None,
                )?))?;
            }
            let edge = LaneEdgeReference::local(self.boundary(i))?;
            if self.entry[i] {
                b.add_declaration(D::StopLine(StopLineInput::try_new(
                    format!("stop-{i}"),
                    edge.clone(),
                )?))?;
            }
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
            b.add_declaration(D::LaneEdge(LaneEdgeInput::try_new(
                &c.key,
                metres(j.paths[i].speed_mm_s),
                vec![],
                Some(c.curve.clone()),
            )?))?;
            internal.push(LaneEdgeReference::local(&c.key)?);
        }
        b.add_declaration(D::Junction(JunctionInput::try_new(
            "junction", boundary, internal,
        )?))?;
        Ok(())
    }

    pub fn write(
        &self,
        j: &Junction,
        protection: Option<&Protection>,
        limits: &CompileProfile,
    ) -> Result<OwnedRoadEditingSourceBuffer> {
        let mut header = RoadEditingModuleHeader::try_new(
            j.design,
            DOCUMENT,
            DOCUMENT,
            vec![],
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
        b.add_declaration(D::CanonicalFrame(CanonicalFrameInput::try_new("frame")?))?;
        b.add_declaration(D::ParticipantClass(ParticipantClassInput::try_new(
            "motor",
        )?))?;
        self.roads(j, &mut b)?;
        if let Some(signal) = &j.signal {
            add_signal(&mut b, signal)?;
        }
        let mut gates = Vec::new();
        let mut streams = Vec::new();
        let mut gaps = Vec::new();
        let junction = JunctionReference::local("junction")?;
        if let Some(p) = protection {
            for z in 0..p.zones.len() {
                b.add_declaration(D::ConflictZone(ConflictZoneInput::try_new(
                    format!("zone-{z}"),
                    junction.clone(),
                )?))?;
            }
        }
        for (i, m) in j.paths.iter().enumerate() {
            let movement = format!("movement-{i}");
            let key = format!("path-{i}");
            let owners = vec!["junction".into(), movement.clone()];
            let path = ManeuverPathReference::owner_scoped(owners, &key)?;
            let direction = if self.connectors[i].turn.is_some() {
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
            inside.push(LaneEdgeReference::local(&self.connectors[i].key)?);
            if j.roads[m.exit].internal_mm != 0 {
                inside.push(LaneEdgeReference::local(format!("inside-{}", m.exit))?);
            }
            b.add_declaration(D::ManeuverPath(
                ManeuverPathInput::try_new(
                    &key,
                    MovementReference::owner_scoped(vec!["junction".into()], &movement)?,
                    LaneEdgeReference::local(self.boundary(m.entry))?,
                    inside,
                    LaneEdgeReference::local(self.boundary(m.exit))?,
                )?
                .with_design_vehicle(m.vehicle),
            ))?;
            let control = if j.signal.is_some() {
                RoadEditingSignalControl::SignalGroup(SignalGroupReference::local("go")?)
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
            let gate = ManeuverGateReference::owner_scoped(
                vec!["junction".into(), movement, key],
                "admit",
            )?;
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
            let mut passages = Vec::new();
            let mut targets = Vec::new();
            for (z, zone) in p.zones.iter().enumerate() {
                if let Some(side) = zone.pair.iter().position(|k| *k == i) {
                    let partner = zone.pair[1 - side];
                    if self.connectors[i].turn.is_some() && self.connectors[partner].turn.is_none()
                    {
                        targets.push(stream(partner)?);
                    }
                    passages.push(ConflictPassageInput::new(
                        m.vehicle.coverage(j.design.minimums, PassageOrigin::Tool),
                        ConflictZoneReference::owner_scoped(
                            vec!["junction".into()],
                            format!("zone-{z}"),
                        )?,
                        PathAnchorInput::gate(gate.clone()),
                        p.paths[i].anchor(zone.end[side])?,
                    ));
                }
            }
            if passages.is_empty() {
                continue;
            }
            let gap = (!targets.is_empty()).then(|| "borrow".to_owned());
            if gap.is_some() && gaps.is_empty() {
                let [a, c, d] = j.gaps_ms.map(u64::from);
                gaps.push(PolicyGapProfileInput::try_new("borrow", "1", a, c, d)?);
            }
            b.add_declaration(D::ParticipantStream(ParticipantStreamInput::try_new(
                format!("flow-{i}"),
                junction.clone(),
                path,
                passages,
            )?))?;
            streams.push(PolicyStreamRuleInput::try_new(
                format!("rule-{i}"),
                stream(i)?,
                None,
                i32::from(self.connectors[i].turn.is_none()),
                targets,
                gap,
                vec!["basis".into()],
            )?);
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
                gaps,
                streams,
                gates,
            )?))?;
        }
        let mut buffer = RoadEditingSourceWriter::new(limits).write(b.finish()?)?;
        if protection.is_some() {
            buffer.bind_verified_passages(DOCUMENT, limits)?;
        }
        Ok(buffer)
    }
}
use sha2::Digest;
fn stream(i: usize) -> Result<ParticipantStreamReference> {
    Ok(ParticipantStreamReference::owner_scoped(
        vec!["junction".into()],
        format!("flow-{i}"),
    )?)
}
fn add_signal(b: &mut Builder<'_>, plan: &Signal) -> Result<()> {
    let group = SignalGroupReference::local("go")?;
    b.add_declaration(D::SignalGroup(SignalGroupInput::try_new("go")?))?;
    let mut phases = Vec::new();
    for (i, aspect) in [SignalAspect::Green, SignalAspect::Yellow, SignalAspect::Red]
        .into_iter()
        .enumerate()
    {
        let key = format!("phase-{i}");
        phases.push(SignalPhaseReference::owner_scoped(
            vec!["signal".into()],
            &key,
        )?);
        let state = RoadEditingSignalPhaseState::try_new(group.clone(), aspect)?;
        b.add_declaration(D::SignalPhase(SignalPhaseInput::try_new(
            key,
            plan.phases_ms[i].into(),
            vec![state],
            SignalControllerReference::local("signal")?,
        )?))?;
    }
    b.add_declaration(D::SignalController(SignalControllerInput::try_new(
        "signal",
        0,
        vec![group],
        phases,
    )?))?;
    Ok(())
}

impl Junction {
    // 固定宽度小端编码，变长项先写个数。来源中不能由几何倒推出的资料也参加绑定。
    pub(super) fn digest(&self) -> [u8; 32] {
        let mut hash = sha2::Sha256::new();
        hash.update(TOOL);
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
        fields!(u8::from(self.signal.is_some()));
        if let Some(s) = &self.signal {
            for x in s.phases_ms {
                fields!(x);
            }
            fields!(s.step_ms, s.clearance.len() as u64);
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
