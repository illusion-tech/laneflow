//! 每个外包覆盖整个后轴站位区间和整族车体。两侧独立取笛卡尔积，不同步两车时刻。
use super::*;
use curve::{Surface, dot, metres, offset};
use readback::{Chord, Route};
use source::Layout;

/// LFRE 的一个原生段参数区间与实际 LFCA 弦的单调对应，两端都包括在内。
#[derive(Clone, Debug, PartialEq)]
pub struct Correspondence {
    /// LFRE 连接线程序中的段号。
    pub segment: u32,
    /// 在该来源段内的归一化参数。
    pub parameters: [f64; 2],
    /// LFCA 弦端点对应的路线进度，从门量起。
    pub progress_mm: [f64; 2],
    /// 相同参数下的位置、切向、行程等连续误差界。
    pub bounds: NativeChordBounds,
}

/// 单条路径的证明。站位从停止线量起，单位毫米。
#[derive(Clone, Debug, PartialEq)]
pub struct PathProof {
    /// 本路径的总长上限。
    pub max_length_mm: u32,
    /// 借道条件，普通流缺席。
    pub steering: Option<BorrowedSteering>,
    /// 后轴开始转向的下界。
    pub start_mm: i64,
    /// 后轴回正终点上界 A。
    pub unwind_mm: i64,
    /// 出口起点 E。
    pub exit_mm: i64,
    /// 最远通行段终点 C。
    pub clear_mm: i64,
    /// 沿全部道路延续的行程比上界，每百万份。
    pub ratio_ppm: Vec<u32>,
    /// 每条边的起点以及末边终点，从完整前驱开始。
    pub stations_mm: Vec<i64>,
    edges: Vec<LaneEdgeId>,
    speeds_mm_s: Vec<u32>,
    /// 由两份几何逐弦核对的转向区间。
    pub correspondence: Vec<Correspondence>,
    entry: usize,
    exit: usize,
}
impl PathProof {
    /// 与逐边站位和行程比一一对应的路线，包含停止线错位产生的前后延续。
    #[must_use]
    pub fn route_edges(&self) -> &[LaneEdgeId] {
        &self.edges
    }

    /// 只取进口、内部和出口边，供机动出现匹配。
    #[must_use]
    pub fn maneuver_edges(&self) -> &[LaneEdgeId] {
        &self.edges[self.entry..=self.exit]
    }

    pub(super) fn anchor(&self, s: i64) -> Result<PathAnchorInput> {
        let stations = &self.stations_mm[self.entry..=self.exit + 1];
        match stations.binary_search(&s) {
            Ok(n) => Ok(PathAnchorInput::edge_boundary(n as u32)),
            Err(n) if n > 0 && n < stations.len() => Ok(PathAnchorInput::interior(
                (n - 1) as u32,
                (s - stations[n - 1]) as f64 / 1_000.,
            )?),
            _ => Err(Failure::Stale),
        }
    }
    pub(super) fn distance(&self, at: usize, add: u32) -> Result<i64> {
        let s = &self.stations_mm[self.entry..=self.exit + 1];
        let start = *s.get(at).ok_or(Failure::Stale)?;
        let end = start + i64::from(add);
        if add != 0 && s.get(at + 1).is_none_or(|&v| end >= v) {
            return Err(Failure::Stale);
        }
        Ok(end)
    }
}

/// 每组共同保护的双方站位。通行段统一从各自机动门开始。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    /// 本次输入中的路径序号。
    pub pair: [usize; 2],
    /// 可能接触的车头下界。
    pub first: [i64; 2],
    /// 可能接触的车尾闭上界。
    pub last: [i64; 2],
    /// 两侧实际清空点，含同路径跟入所需的延伸。
    pub end: [i64; 2],
}

/// 同时约束两种到达次序。尺寸范围独立取值，不按总长删去组合。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairProof {
    /// 路径对，含借道路径自身。
    pub pair: [usize; 2],
    /// 各方实际使用的尺寸范围。
    pub coverage: [PassageCoverage; 2],
    /// 由几何或跟车排除的区间上的分离下界。没有排除区间时缺席。
    pub separation_um: Option<u64>,
    /// 是否在同一直线上使用了借道跟车的 1 mm 净距。
    pub following: bool,
    /// 两路口共用车道上的普通纵向占用。可相切，不计作正净距。
    pub shared_lane: bool,
    /// 其余位置的车头下界和车尾闭上界，分别对两侧量取。
    pub contacts: Option<[[i64; 2]; 2]>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Protection {
    pub paths: Vec<PathProof>,
    pub flows: Vec<streams::Flow>,
    pub zones: Vec<Zone>,
    pub pairs: Vec<PairProof>,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Before,
    Bend,
    After,
    Through,
}
struct Cell {
    a: [f64; 2],
    b: [f64; 2],
    tangent: [f64; 2],
    part: Part,
    range: [i64; 2],
    error: f64,
    car: DesignVehicle,
    // 与进口或出口共用的直线在规范进度上没有足以耗尽 1 mm 净距的误差。
    aligned: bool,
}
const X: [f64; 2] = [1., 0.];
const Z: [f64; 2] = [0., 1.];
fn lateral([x, z]: [f64; 2]) -> [f64; 2] {
    [z, -x]
}
impl Cell {
    // 米。前伸、后悬独立取上限，奇数宽度保留半毫米。误差计入实际弦切向和曲线包络。
    fn project(&self, axis: [f64; 2]) -> [f64; 2] {
        let a = dot(self.a, axis);
        let b = dot(self.b, axis);
        let d = dot(self.tangent, axis);
        let f = metres(self.car.front_mm) * d;
        let r = -metres(self.car.rear_mm) * d;
        let w =
            0.5 * metres(self.car.width_mm) * dot(lateral(self.tangent), axis).abs() + self.error;
        [a.min(b) + f.min(r) - w, a.max(b) + f.max(r) + w]
    }
    fn separation_um(&self, other: &Self) -> u64 {
        for axis in [
            X,
            Z,
            self.tangent,
            lateral(self.tangent),
            other.tangent,
            lateral(other.tangent),
        ] {
            let a = self.project(axis);
            let b = other.project(axis);
            let gap = (a[0] - b[1]).max(b[0] - a[1]);
            // 投影已经外扩。再扣一微米，覆盖单位轴归一和微米换算误差。
            let lower = ((gap * 1e6).floor() as u64).saturating_sub(1);
            if lower != 0 {
                return lower;
            }
        }
        0
    }
    // 对禁入矩形还须试车身的纵、横轴。任一轴有严格正间距就能排除整个区间。
    // 否则只知道两个保守外包重叠，不能由此断言真实车身已侵入。
    fn overlap(&self, rect: Rectangle, margin: f64) -> f64 {
        let min = rect.min.map(|x| f64::from(x) / 1_000. - margin);
        let max = rect.max.map(|x| f64::from(x) / 1_000. + margin);
        let mut depth = f64::INFINITY;
        for axis in [X, Z, self.tangent, lateral(self.tangent)] {
            let [lo, hi] = self.project(axis);
            let x = [min[0] * axis[0], max[0] * axis[0]];
            let z = [min[1] * axis[1], max[1] * axis[1]];
            let lower = x[0].min(x[1]) + z[0].min(z[1]);
            let upper = x[0].max(x[1]) + z[0].max(z[1]);
            depth = depth.min(upper - lo).min(hi - lower);
            if depth < 0. {
                break;
            }
        }
        depth
    }

    fn check(&self, j: &Junction, i: usize, budget: &mut Budget) -> Result<()> {
        budget.charge(i, 1 + j.obstacles.len() as u64)?;
        let mut depth = f64::NEG_INFINITY;
        for (d, axis) in [X, Z].into_iter().enumerate() {
            let [lo, hi] = self.project(axis);
            if let Some(p) = j.plateau {
                let half = metres(p.half_extent_mm);
                // 转弯时整车必须留在等高区。直行越过端面时整幅包络只许进入本机动的直路。
                for (outside, side) in [(lo < -half, -half), (hi > half, half)] {
                    if !outside {
                        continue;
                    }
                    let [a, b] = self.project(lateral(axis));
                    let width = super::source::LANE_HALF_WIDTH_MM as f64 / 1_000.;
                    let m = j.paths[i];
                    if self.part == Part::Bend
                        || ![m.entry, m.exit].into_iter().any(|r| {
                            let road = &j.roads[r];
                            let center = dot(road.at(0.), lateral(axis));
                            road.at(0.)[d] == side
                                && self.tangent == road.heading.vector()
                                && a > center - width
                                && b < center + width
                        })
                    {
                        return Err(Failure::Geometry(i));
                    }
                }
            }
            depth = depth
                .max(f64::from(j.pavement.min[d]) / 1_000. - lo)
                .max(hi - f64::from(j.pavement.max[d]) / 1_000.);
        }
        for &hole in &j.obstacles {
            depth = depth.max(self.overlap(hole, 0.));
        }
        self.clear(i, depth)
    }

    fn access(&self, j: &Junction, i: usize, p: &PathProof, budget: &mut Budget) -> Result<()> {
        // 通行段可以越过出口。只在普通路段完全接管后才可忽略远端的合法窗口。
        if self.range[1] + i64::from(self.car.front_mm) < 0
            || self.range[0] - i64::from(self.car.rear_mm) > p.exit_mm.max(p.clear_mm)
        {
            return Ok(());
        }
        budget.charge(i, j.accesses.len() as u64)?;
        let v = j.design.default_vehicle;
        let radius = metres(v.front_mm.max(v.rear_mm)) + metres(v.width_mm) * 0.5;
        for access in &j.accesses {
            self.clear(i, self.overlap(access.trace, radius))?;
        }
        Ok(())
    }

    fn clear(&self, i: usize, depth: f64) -> Result<()> {
        if depth >= 0. {
            return Err(Failure::Intrusion(
                i,
                self.range,
                (depth * 1_000.).floor() as u64 + 1,
            ));
        }
        Ok(())
    }
}

fn span(c: &Chord, base: i64) -> [i64; 2] {
    [
        base + c.along[0].lo.floor() as i64,
        base + c.along[1].hi.ceil() as i64,
    ]
}
fn unwind_shortfall(a: i64, e: i64, r: u32) -> u64 {
    (a - e - i64::from(r)).max(0) as u64
}
fn speed_bound(ratio: u32, speed: u32, margin: u32) -> u64 {
    let v = speed
        .saturating_add(margin)
        .min(laneflow_static_contract::MAX_SPEED_MM_S);
    (u64::from(v) * u64::from(ratio)).div_ceil(1_000_000)
}

fn path(
    j: &Junction,
    i: usize,
    surface: Surface,
    layout: &Layout,
    route: &Route,
    budget: &mut Budget,
) -> Result<(PathProof, Vec<Cell>)> {
    let m = j.paths[i];
    let v = m.vehicle;
    let connector = &layout.connectors[i];
    let turn = connector.bend;
    let mut at = -route.edges[..=route.entry]
        .iter()
        .map(|e| i64::from(e.length))
        .sum::<i64>();
    let mut stations = vec![at];
    for e in &route.edges {
        at += i64::from(e.length);
        stations.push(at);
    }
    let exit = stations[route.exit];
    let mut start = None;
    let mut unwind = 0;
    let mut ratios = Vec::new();
    let mut correspondence = Vec::new();
    let mut cells = Vec::new();
    let k = turn.map_or(0., |s| (1. / s.minimum_rear_radius_m).next_up());
    let surface_travel = surface.travel_factor(v, k);
    for (n, e) in route.edges.iter().enumerate() {
        let graded = layout.crest.is_some_and(|c| c.edges.contains(&e.id));
        let ramp = graded || (j.plateau.is_some() && (n <= route.entry || n >= route.exit));
        // 外接带内只沿直线行驶，sqrt(1 + 0.005²) < 1.000013。所有转弯留在等高区。
        let travel = if ramp { 1.000_013 } else { surface_travel };
        let mut ratio = 1_f64;
        for c in &e.chords {
            let s = span(c, stations[n]);
            let exact = super::super::native_curve::Scalar::exact;
            let factor = |distance: f64| {
                (exact(distance) * exact(travel) * exact(1_000.) / exact(c.minimum_progress_mm)).hi
            };
            let [a, b] = c.endpoints;
            let delta = [b[0] - a[0], b[1] - a[1]];
            let distance = ((exact(b[0]) - exact(a[0])).square()
                + (exact(b[1]) - exact(a[1])).square())
            .sqrt();
            let length = distance.value;
            let along = c.along.map(|x| x.value);
            let ds = along[1] - along[0];
            if !(length > 0. && ds > 0.) {
                return Err(Failure::Geometry(i));
            }
            let mut tangent = delta.map(|d| d / length);
            let angular = (tangent[0] - c.direction[0]).abs() + (tangent[1] - c.direction[1]).abs();
            // 限制在公里级局部框架，1 微米覆盖投影、插值与点积的 binary64 运算误差。
            let lever = metres(v.front_mm.max(v.rear_mm)) + 0.5 * metres(v.width_mm);
            let mut error = 1e-6 + lever * angular;
            let part = if let Some((segment, parameters, bounds)) = c.native {
                start.get_or_insert(s[0]);
                unwind = s[1];
                correspondence.push(Correspondence {
                    segment,
                    parameters,
                    progress_mm: along.map(|x| stations[n] as f64 + x),
                    bounds,
                });
                if bounds.travel_distance[0] <= 0. || bounds.speed[0] <= 0. {
                    return Err(Failure::Geometry(i));
                }
                // 按各自弦上的归一化参数对应。两端闭合，折点的两条切向各算一次。
                error += bounds.position_error
                    + lever * (bounds.heading_error + 2. * surface.slope * surface.slope);
                ratio = ratio.max(factor(bounds.travel_distance[1]));
                Part::Bend
            } else {
                let before = turn.is_none() || start.is_none();
                // 普通边、内部直线的整毫米来源长度已在读回时核实。连接线只对整条边
                // 归一化进度，不能把首尾直线的读回弦长当成量化前的来源长度。
                let source_m = if e.id == connector.id {
                    connector.straight_m[usize::from(!before)]
                } else if ramp {
                    // 纵坡的水平投影为直线。每根弦按自身的水平端点对应，不能重复计整条边。
                    distance.hi
                } else {
                    (exact(f64::from(e.length)) / exact(1_000.)).hi
                };
                ratio = ratio.max(factor(source_m));
                let road = if before { m.entry } else { m.exit };
                let heading = j.roads[road].heading.vector();
                let drift = (tangent[0] - heading[0]).abs() + (tangent[1] - heading[1]).abs();
                if drift > 1e-6 {
                    return Err(Failure::Geometry(i));
                }
                error += 0.000_3 + lever * drift;
                tangent = heading;
                if turn.is_none() {
                    Part::Through
                } else if before {
                    Part::Before
                } else {
                    Part::After
                }
            };
            ratio = ratio.max(factor(distance.hi));
            let reference = if part == Part::After { exit } else { 0 };
            let base = if part == Part::After {
                j.roads[m.exit].at(0.)
            } else {
                j.roads[m.entry].at(0.)
            };
            // 直道上纵坡只会缩短车身的水平投影。两车在同一轴上各自的纵向偏差
            // 必须严格小于半毫米。线性映射取端点极值，另给角度和数值运算留余量。
            let aligned = part != Part::Bend
                && [a, b].into_iter().zip(along).all(|(p, d)| {
                    let expected = offset(
                        base,
                        tangent,
                        ((stations[n] - reference) as f64 + d) / 1_000.,
                    );
                    let drift =
                        (tangent[0] - c.direction[0]).abs() + (tangent[1] - c.direction[1]).abs();
                    (p[0] - expected[0]).abs() + (p[1] - expected[1]).abs() + drift * lever
                        < 0.000_45
                });
            let count = (ds / 2_000.).ceil() as u32;
            budget.charge(i, count.into())?;
            for l in 0..count {
                let [lo, hi] = [l, l + 1].map(|x| f64::from(x) / f64::from(count));
                let range = [
                    if l == 0 {
                        s[0]
                    } else {
                        stations[n] + (along[0] + lo * ds).floor() as i64
                    },
                    if l + 1 == count {
                        s[1]
                    } else {
                        stations[n] + (along[0] + hi * ds).ceil() as i64
                    },
                ];
                let cell = Cell {
                    a: offset(a, delta, lo),
                    b: offset(a, delta, hi),
                    tangent,
                    part,
                    range,
                    error,
                    car: v,
                    aligned,
                };
                cell.check(j, i, budget)?;
                if let Some(crest) = layout.crest.filter(|_| !graded) {
                    // 只有这对物理边经过坡面。任何其他机动的扫掠若触及坡段，则无独立等高依据。
                    budget.charge(i, 1)?;
                    cell.clear(i, cell.overlap(crest.strip, 0.))?;
                }
                cells.push(cell);
            }
        }
        let units = (ratio.next_up() * 1_000_000.).ceil();
        if !units.is_finite() || units > f64::from(u32::MAX) {
            return Err(Failure::Geometry(i));
        }
        ratios.push(units as u32);
    }
    if turn.is_some() {
        // 最后一个原生段之后的弦已经逐一核对出口切向，读回也核对了各边接缝。
        // 作者可把零曲率直线的一段纳入回正，不能截短原生段或直接指定 A。
        if let Shape::Right {
            straightening_mm, ..
        } = m.shape
        {
            unwind += i64::from(straightening_mm);
        }
        start.ok_or(Failure::Geometry(i))?;
    }
    let edges = route.edges.iter().map(|e| e.id).collect();
    Ok((
        PathProof {
            max_length_mm: v.length_mm,
            edges,
            speeds_mm_s: route.edges.iter().map(|e| e.speed).collect(),
            correspondence,
            steering: connector.turn(),
            start_mm: start.unwrap_or(0),
            unwind_mm: unwind,
            exit_mm: exit,
            clear_mm: 0,
            ratio_ppm: ratios,
            stations_mm: stations,
            entry: route.entry,
            exit: route.exit,
        },
        cells,
    ))
}

impl PathProof {
    fn check_speed(
        &mut self,
        j: &Junction,
        i: usize,
        route: &Route,
        steering: BorrowedSteering,
        budget: &mut Budget,
    ) -> Result<()> {
        let min = i64::from(j.design.minimums.front_mm);
        let max = i64::from(j.paths[i].vehicle.front_mm);
        let stations = &self.stations_mm;
        // 对每条前杠所在边反推后轴可能覆盖的闭区间，包含接缝两侧与回正直线。
        // 从下游往上游核对，前伸量为正，读取的后轴换算界始终是原始值。
        let mut upper = 0;
        for (n, edge) in route.edges.iter().enumerate().rev() {
            let lo = (stations[n] - max).max(self.start_mm);
            let hi = (stations[n + 1] - min).min(self.unwind_mm);
            if lo > hi {
                continue;
            }
            let first = stations[1..].partition_point(|&s| s < lo);
            let end = stations[..=n].partition_point(|&s| s <= hi);
            let rear = self.ratio_ppm.get(first..end).ok_or(Failure::Stale)?;
            budget.charge(i, rear.len() as u64)?;
            let ratio = *rear.iter().max().ok_or(Failure::Stale)?;
            self.ratio_ppm[n] = self.ratio_ppm[n].max(ratio);
            upper = upper.max(speed_bound(
                self.ratio_ppm[n],
                edge.speed,
                j.speed_margin_mm_s,
            ));
        }
        // 一条机动只声明一个验证限速，须报告整段转向中最严的要求。
        if upper > u64::from(steering.verified_speed_mm_s) {
            return Err(Failure::Speed(i, upper, steering.verified_speed_mm_s));
        }
        Ok(())
    }
}

fn shortfall(
    j: &Junction,
    road: usize,
    pair: [usize; 2],
    need_mm: u64,
    bound_mm: i64,
) -> Shortfall {
    Shortfall {
        road,
        pair,
        need_mm,
        bound_mm,
        fixed: j.roads[road].fixed,
    }
}
fn setback(first: i64) -> u64 {
    (1 - first).max(0) as u64
}

fn common_straight(a: &Cell, b: &Cell, shared_entry: bool, shared_exit: bool) -> bool {
    use Part::*;
    a.aligned
        && b.aligned
        && a.tangent == b.tangent
        && ((shared_entry
            && matches!(a.part, Before | Through)
            && matches!(b.part, Before | Through))
            || (shared_exit
                && matches!(a.part, After | Through)
                && matches!(b.part, After | Through)))
}

// 同一路径按前车车尾达到 min(C,E) 即可能交接。门上及交接后都不能借预约排除。
// 直线交接仅使用借道跟车合同中的 1 mm，不能用车型车距或叠放间距。
fn following(leader_tail: i64, follower_head: i64, c: i64, e: i64) -> bool {
    follower_head > 0 && leader_tail < c.min(e)
}

// 两侧都完整检查本地机动。仅在比较不同路口时，按连接段中点分配重复的直线扫过。
// 仍可能伸入原路口的车身不得删去。跨过中点的闭区间在两侧同时保留。
fn local_span(j: &Junction, layout: &Layout, i: usize, exit: i64) -> [i64; 2] {
    let m = j.paths[i];
    let half = |r: usize| i64::from(j.roads[r].outside_mm.div_ceil(2));
    let lo = if layout.links.shared(m.entry) {
        -half(m.entry).max(i64::from(m.vehicle.front_mm))
    } else {
        i64::MIN
    };
    let hi = if layout.links.shared(m.exit) {
        exit + half(m.exit).max(i64::from(m.vehicle.rear_mm))
    } else {
        i64::MAX
    };
    [lo, hi]
}

// 只有整车落在同一条已核对的有向直线上才交给普通纵向占用。
// 任一端的外摆、另一车道或反向车道都不能靠这项排除。
fn shared_lane(
    j: &Junction,
    layout: &Layout,
    indices: [usize; 2],
    exits: [i64; 2],
    cells: [&Cell; 2],
) -> bool {
    if !cells.iter().all(|c| c.aligned) || cells[0].tangent != cells[1].tangent {
        return false;
    }
    (0..2).any(|a| {
        let b = 1 - a;
        let road = j.paths[indices[a]].exit;
        if layout.links.destination(road) != j.paths[indices[b]].entry {
            return false;
        }
        let len = i64::from(j.roads[road].outside_mm);
        [(cells[a], exits[a]), (cells[b], -len)]
            .into_iter()
            .all(|(c, start)| {
                c.range[0] - i64::from(c.car.rear_mm) >= start
                    && c.range[1] + i64::from(c.car.front_mm) <= start + len
            })
    })
}

// 若整车仍在连接直线内，另一端的每个本地机动已同该直线完整复核。
// 只消去对同一外部边的重复核对。与该边直接相接的走法仍须检查交接。
fn covered_at_other_end(
    j: &Junction,
    layout: &Layout,
    i: usize,
    other: usize,
    exit: i64,
    c: &Cell,
) -> bool {
    let m = j.paths[i];
    let p = j.paths[other];
    let head = c.range[1] + i64::from(c.car.front_mm);
    let tail = c.range[0] - i64::from(c.car.rear_mm);
    let upstream = layout.links.origin(m.entry);
    let downstream = layout.links.destination(m.exit);
    c.aligned
        && ((j.roads[upstream].junction == j.owner(other)
            && p.exit != upstream
            && tail >= -i64::from(j.roads[m.entry].outside_mm)
            && head <= 0)
            || (j.roads[downstream].junction == j.owner(other)
                && p.entry != downstream
                && tail >= exit
                && head <= exit + i64::from(j.roads[m.exit].outside_mm)))
}

fn pair(
    j: &Junction,
    layout: &Layout,
    indices: [usize; 2],
    exits: [i64; 2],
    a: &[Cell],
    b: &[Cell],
    budget: &mut Budget,
) -> Result<PairProof> {
    let [i, k] = indices;
    let [left, right] = indices.map(|p| j.paths[p]);
    let shared_entry = left.entry == right.entry;
    let shared_exit = left.exit == right.exit;
    let mut first = [i64::MAX; 2];
    let mut last = [i64::MIN; 2];
    let min = j.design.minimums;
    let mut lower = u64::MAX;
    let mut following = false;
    let mut shared = false;
    let different = j.owner(i) != j.owner(k);
    let spans = [0, 1].map(|n| local_span(j, layout, indices[n], exits[n]));
    let outside = |c: &Cell, n: usize| c.range[1] < spans[n][0] || c.range[0] > spans[n][1];
    budget.counts.pairs += 1;
    for (n, x) in a.iter().enumerate() {
        let start = if i == k { n } else { 0 };
        budget.charge(i, (b.len() - start) as u64)?;
        for y in &b[start..] {
            if different && (outside(x, 0) || outside(y, 1)) {
                continue;
            }
            let gap = x.separation_um(y);
            if gap > 0 {
                lower = lower.min(gap);
                continue;
            }
            if different {
                if shared_lane(j, layout, indices, exits, [x, y]) {
                    shared = true;
                    continue;
                }
                if covered_at_other_end(j, layout, i, k, exits[0], x)
                    || covered_at_other_end(j, layout, k, i, exits[1], y)
                {
                    continue;
                }
                return Err(Failure::CrossJunction(indices, [x.range, y.range]));
            }
            let merge = common_straight(x, y, false, shared_exit);
            if merge || common_straight(x, y, shared_entry, false) {
                let ordinary = [left, right].map(|m| !matches!(m.shape, Shape::Right { .. }));
                if ordinary.contains(&true) {
                    if ordinary[0] == ordinary[1] {
                        return Err(Failure::Following(indices));
                    }
                    // 两车都已整车进入同一直线时，普通跟车可相切。不能给这部分
                    // 记正净距。跨过 E 的外包在 E 处分情况，只有仍在汇入的后车
                    // 对已在出口的前车才按 1 mm 交接。
                    if merge
                        && [x, y]
                            .into_iter()
                            .zip(exits)
                            .all(|(c, e)| c.range[0] - i64::from(c.car.rear_mm) >= e)
                    {
                        continue;
                    }
                    // 仅在同进口才可用门前跟车，从门后第一个整数站位开始保护。
                    // 汇入直线可能延伸到另一侧门前，仍要按最早车头检查停止线。
                    if merge
                        || [x, y]
                            .iter()
                            .all(|c| c.range[1] + i64::from(c.car.front_mm) > 0)
                    {
                        for (side, c) in [x, y].into_iter().enumerate() {
                            let head = if merge {
                                c.range[0] + i64::from(min.front_mm)
                            } else {
                                1
                            };
                            first[side] = first[side].min(head);
                            let tail = c.range[1] - i64::from(min.rear_mm);
                            // 即便进出口都相同，也只能在出口端使用车尾到 E 的交接。
                            let until = if merge {
                                tail.min(exits[side] - 1)
                            } else {
                                tail
                            };
                            last[side] = last[side].max(until);
                        }
                    }
                }
                // 两端各留 450 微米，余下 100 微米再扣两侧计算余量。
                lower = lower.min(98);
                following = true;
                continue;
            }
            for (side, c) in [x, y].into_iter().enumerate() {
                // 上限仅用于排除不相交。求首末站位时要独立换回两个下限。
                first[side] = first[side].min(c.range[0] + i64::from(min.front_mm));
                last[side] = last[side].max(c.range[1] - i64::from(min.rear_mm));
            }
        }
    }
    Ok(PairProof {
        pair: indices,
        coverage: indices.map(|p| j.paths[p].vehicle.coverage(min, PassageOrigin::Tool)),
        separation_um: (lower != u64::MAX).then_some(lower),
        following,
        shared_lane: shared,
        contacts: (first[0] != i64::MAX).then_some([first, last]),
    })
}

impl Signal {
    pub(super) fn check_clearance(&self, i: usize, path: &PathProof) -> Result<()> {
        let c = self
            .clearance
            .get(i)
            .ok_or(Failure::Missing("黄灯清空依据"))?;
        let controller = &self.controllers[usize::from(self.path_groups[i].0)];
        let [_, yellow, red] = controller.phases_ms;
        // 每组的黄灯后只计紧邻的全红。偏移会让最晚授权拍末落入全红。
        let latest = u64::from(yellow) + u64::from(controller.offset_ms % self.step_ms);
        if u64::from(c.entry_ms) < latest {
            return Err(Failure::Timing(i, latest - u64::from(c.entry_ms)));
        }
        let distance = i64::from(c.distance_mm);
        if distance < path.clear_mm + i64::from(path.max_length_mm)
            || distance > *path.stations_mm.last().ok_or(Failure::Stale)?
            || c.progress_mm == 0
        {
            return Err(Failure::Missing("配时覆盖的清空距离或逐拍进度"));
        }
        let step = u64::from(self.step_ms);
        // 逐边否决不可能兑现的最低进度。限速和转向证明的单拍速度余量都不能
        // 用来承诺最低速度。保证来自作者对所有合法越门状态及后续命令的包络。
        for (n, &speed) in path.speeds_mm_s.iter().enumerate().skip(path.entry + 1) {
            if path.stations_mm[n] >= distance {
                break;
            }
            let maximum = u64::from(speed) * step / 1_000;
            if u64::from(c.progress_mm) > maximum {
                return Err(Failure::Progress(i, path.edges[n], c.progress_mm, maximum));
            }
        }
        let steps = u64::from(c.lost_steps) + u64::from(c.distance_mm.div_ceil(c.progress_mm));
        let clear = steps
            .checked_mul(step)
            .ok_or(Failure::Missing("清空时间范围"))?;
        if clear > u64::from(c.clear_ms) {
            return Err(Failure::Timing(i, clear - u64::from(c.clear_ms)));
        }
        let required = u64::from(c.entry_ms) + u64::from(c.clear_ms);
        let available = u64::from(yellow) + u64::from(red);
        if required > available {
            return Err(Failure::Timing(i, required - available));
        }
        Ok(())
    }
}

pub(super) fn prove(
    j: &Junction,
    surface: Surface,
    layout: &Layout,
    routes: &[Route],
    budget: &mut Budget,
) -> Result<Protection> {
    let mut paths = Vec::new();
    let mut cells = Vec::new();
    let mut missing = Vec::new();
    let mut shortage = None;
    for (i, route) in routes.iter().enumerate() {
        let (p, c) = path(j, i, surface, layout, route, budget)?;
        if p.steering.is_some() {
            let need = unwind_shortfall(p.unwind_mm, p.exit_mm, j.design.minimums.rear_mm);
            if need > 0 {
                missing.push(shortfall(
                    j,
                    j.paths[i].exit,
                    [i, i],
                    need,
                    p.unwind_mm - p.exit_mm,
                ));
            }
            // 给定的延续过短可以量出缺口。先收齐本轮所有边界调整，再检查限速。
            let m = j.paths[i];
            let start = p.start_mm + i64::from(j.design.minimums.front_mm);
            let end = p.unwind_mm + i64::from(m.vehicle.front_mm);
            let last = *p.stations_mm.last().ok_or(Failure::Stale)?;
            if start < p.stations_mm[0] {
                shortage.get_or_insert(Failure::Space(m.entry, (p.stations_mm[0] - start) as u64));
            }
            if end > last {
                shortage.get_or_insert(Failure::Space(m.exit, (end - last) as u64));
            }
        }
        paths.push(p);
        cells.push(c);
    }
    let mut zones = Vec::new();
    let mut pairs = Vec::new();
    let mut same = Vec::new();
    for i in 0..paths.len() {
        for k in i..paths.len() {
            if i == k && paths[i].steering.is_none() {
                continue;
            }
            let indices = [i, k];
            let exits = indices.map(|n| paths[n].exit_mm);
            let proof = pair(j, layout, indices, exits, &cells[i], &cells[k], budget)?;
            let contacts = proof.contacts;
            pairs.push(proof);
            let Some([first, last]) = contacts else {
                if j.paths[i].entry == j.paths[k].entry && i != k {
                    return Err(Failure::Following(indices));
                }
                continue;
            };
            let mut zone = Zone {
                pair: indices,
                first,
                last,
                end: last.map(|v| (v + 1).max(1)),
            };
            // 汇入前不能凭两条不同的边恰好共线交还跟车，须保护到达实际共用出口。
            if i != k && j.paths[i].exit == j.paths[k].exit {
                for (side, p) in indices.into_iter().enumerate() {
                    zone.end[side] = zone.end[side].max(paths[p].exit_mm);
                    // 在后车车尾到 E 前，前杠加 1 mm 必须仍在共同边内。
                    // 分段过早会把接触投到下一条边，不能再依靠本出口的净距。
                    if paths[i].steering.is_some() != paths[k].steering.is_some() {
                        let road = j.paths[p].exit;
                        let path = &paths[p];
                        let available = path.stations_mm[path.exit + 1] - path.exit_mm;
                        let need = i64::from(path.max_length_mm) + 1;
                        if available < need {
                            return Err(
                                layout.roads[road][0].short(road, (need - available) as u64)
                            );
                        }
                    }
                }
            }
            for (side, p) in indices.into_iter().enumerate() {
                let first = zone.first[side];
                if first <= 0 {
                    missing.push(shortfall(
                        j,
                        j.paths[p].entry,
                        indices,
                        setback(first),
                        first,
                    ));
                }
                let limit = if i == k {
                    paths[p].exit_mm
                } else {
                    paths[p].stations_mm[paths[p].exit + 1]
                };
                if zone.end[side] > limit {
                    missing.push(shortfall(
                        j,
                        j.paths[p].exit,
                        indices,
                        (zone.end[side] - limit) as u64,
                        zone.last[side] - paths[p].exit_mm,
                    ));
                }
            }
            if i == k {
                same.push(zone);
            } else {
                zones.push(zone);
            }
        }
    }
    Shortfall::check(missing)?;
    if let Some(e) = shortage {
        return Err(e);
    }
    for (i, p) in paths.iter_mut().enumerate() {
        if let Some(steering) = p.steering {
            p.check_speed(j, i, &routes[i], steering, budget)?;
        }
    }
    for own in &same {
        let i = own.pair[0];
        let need = own.end[0].max(own.end[1]);
        // 同一流不虚构第二个参与者。把同路径所需保护并入实际持有最久的一段。
        let (z, s) = zones
            .iter()
            .enumerate()
            .filter_map(|(n, z)| z.pair.iter().position(|k| *k == i).map(|side| (n, side)))
            .max_by_key(|&(n, side)| zones[n].end[side])
            .ok_or(Failure::Following([i, i]))?;
        zones[z].end[s] = zones[z].end[s].max(need);
    }
    for zone in &zones {
        for (n, &i) in zone.pair.iter().enumerate() {
            paths[i].clear_mm = paths[i].clear_mm.max(zone.end[n]);
        }
    }
    for own in &same {
        let i = own.pair[0];
        let p = &paths[i];
        if !following(
            own.last[0].max(own.last[1]),
            own.first[0].min(own.first[1]),
            p.clear_mm,
            p.exit_mm,
        ) {
            return Err(Failure::Following([i, i]));
        }
    }
    if let Some(index) = j.corridor_crossing {
        // 同一条物理边在上游从出口正向计量，在下游从停止线反向计量。
        for &(road, low, high) in &j.accesses[index].sides {
            let next = layout.links.destination(road);
            let length = i64::from(j.roads[road].outside_mm);
            budget.charge(road, paths.len() as u64)?;
            for (p, m) in paths.iter().zip(&j.paths) {
                let car = i64::from(p.max_length_mm);
                if m.exit == road {
                    if p.stations_mm[p.exit + 1] - p.exit_mm != length {
                        return Err(Failure::Stale);
                    }
                    let need = p.clear_mm.max(p.exit_mm) + car - p.exit_mm - i64::from(low);
                    if need > 0 {
                        return Err(Failure::Space(road, need as u64));
                    }
                }
                if m.entry == next {
                    if -p.stations_mm[p.entry] != length {
                        return Err(Failure::Stale);
                    }
                    let need = car + i64::from(high) - length;
                    if need > 0 {
                        return Err(Failure::Space(next, need as u64));
                    }
                }
            }
        }
    }
    // 本工具的连接段仅有普通后继。下一道门恰在整段的末端，短分段不能截断门距。
    for (i, p) in paths.iter().enumerate() {
        let road = j.paths[i].exit;
        let next = layout.links.destination(road);
        if next == road || p.clear_mm == 0 {
            continue;
        }
        let distance = *p.stations_mm.last().ok_or(Failure::Stale)?;
        let need = p.clear_mm + i64::from(p.max_length_mm);
        budget.charge(i, j.paths.len() as u64)?;
        if need > distance {
            let k = j
                .paths
                .iter()
                .position(|m| m.entry == next)
                .ok_or(Failure::Stale)?;
            return Err(Failure::GateSpace(
                [i, k],
                [road, next],
                (need - distance) as u64,
            ));
        }
    }
    for (i, p) in paths.iter().enumerate() {
        let m = j.paths[i];
        // 借道跟车的 1 mm 从后车进入进口边才有保证。若最后一次分段太近，
        // 前车刚越门时车尾可能还在前驱，不能在那里排除零净距相切。
        if p.steering.is_some() {
            let need = i64::from(m.vehicle.front_mm) + i64::from(m.vehicle.rear_mm);
            let approach = -p.stations_mm[p.entry];
            if approach < need {
                let last = &layout.roads[m.entry][p.entry];
                return Err(last.short(m.entry, (need - approach) as u64));
            }
        }
        for cell in &cells[i] {
            cell.access(j, i, p, budget)?;
        }
        let d = p.clear_mm + i64::from(m.vehicle.length_mm);
        for (road, need, got) in [
            (
                m.entry,
                i64::from(m.vehicle.front_mm.max(m.vehicle.length_mm)),
                -p.stations_mm[0],
            ),
            (
                m.exit,
                d.max(p.exit_mm + i64::from(m.vehicle.rear_mm)),
                *p.stations_mm.last().ok_or(Failure::Stale)?,
            ),
        ] {
            let need = need + i64::from(j.roads[road].reserve_mm);
            if need > got {
                return Err(Failure::Space(road, (need - got) as u64));
            }
        }
    }
    Ok(Protection {
        paths,
        flows: streams::build(j, &zones, budget)?,
        zones,
        pairs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_contact_and_unwind_rounding() {
        assert_eq!([-8_385, 0, 1].map(setback), [8_386, 1, 0]);
        assert_eq!(unwind_shortfall(14_000, 13_100, 900), 0);
        assert_eq!(unwind_shortfall(14_000, 13_099, 900), 1);
        assert_eq!(speed_bound(1_010_000, 10_000, 0), 10_100);
        assert_eq!(speed_bound(1_010_000, 10_000, 1), 10_102);
    }

    #[test]
    fn waiting_on_the_gate_and_the_first_shareable_position_are_unprotected() {
        for (c, e) in [(9_000, 10_000), (10_000, 10_000), (11_000, 10_000)] {
            let release = c.min(e);
            assert!(!following(release - 1, -1, c, e));
            assert!(!following(release - 1, 0, c, e));
            assert!(following(release - 1, 1, c, e));
            assert!(!following(release, 1, c, e));
            assert!(!following(release + 1, 1, c, e));
        }
    }
}
