//! 在同一份预算里串起实际出现、共边和两段完整横移。
//! 普通段使用本算例经作者确认的完整路面，横移还须落在发布的两条路幅内。
use super::*;

fn sections(count: u32, length: f64) -> impl Iterator<Item = [f64; 2]> {
    let at = move |i| f64::from(i) * length / f64::from(count);
    (0..count).map(move |n| [at(n), at(n + 1)])
}

#[derive(Debug, PartialEq)]
enum Gap {
    Tracks,
    Sweep,
    Join,
    Occurrence,
    Window,
    Support,
    Envelope,
}

type Result<T> = std::result::Result<T, Gap>;

struct Budget(Limits);
impl Budget {
    fn take(&mut self, tracks: u32, sweep: u32) -> Result<()> {
        self.0.tracks = self.0.tracks.checked_sub(tracks).ok_or(Gap::Tracks)?;
        self.0.sweep = self.0.sweep.checked_sub(sweep).ok_or(Gap::Sweep)?;
        Ok(())
    }
}

fn joins(end: Point, start: Point) -> Result<()> {
    if end
        .into_iter()
        .zip(start)
        .all(|(a, b)| (a - b).abs() <= 1e-9)
    {
        Ok(())
    } else {
        Err(Gap::Join)
    }
}

impl Visit {
    // 独立按真实轴距、轮距和车头前伸二分求交，核对当前版本返回的过线包络。
    fn check_front(self, [a, b]: [u64; 2]) {
        let path = self.path();
        let (mut lo, mut hi) = (0_f64, self.plan.length());
        for _ in 0..36 {
            let s = lo.midpoint(hi);
            if path.rigid(s).point(self.plan.body().front, 0., 0.)[1] > SEAM {
                lo = s;
            } else {
                hi = s;
            }
        }
        let station = path.rigid(lo).point(self.plan.body().front, 0., 0.)[0] * 1_000.;
        assert!((a as f64..=b as f64).contains(&station));
        eprintln!(
            "出现 {} 后轴 {:?} 前杠过线 {station:.3} mm",
            self.source, self.rear
        );
    }

    // 从实际制品读回左车道中心线、路面端点及误差和两侧路幅。仅对这组精确的
    // 直线常宽截面使用独立解析式。单侧缺失、未知误差或不连续均不得进入这条证明。
    fn check_surface(self, w: &TrafficWorld, budget: &mut Budget) -> Result<()> {
        let root = w.revision();
        let b = self.binding;
        let map = root.station_mapping();
        budget.take(2, 2)?;
        if b.revision() != root.network_revision()
            || !b.increasing()
            || map.corridor_domain(b.corridor()).unwrap().length_mm()
                != u64::from(self.plan.link_mm())
        {
            return Err(Gap::Occurrence);
        }
        for (e, ends) in b
            .window()
            .edges
            .into_iter()
            .zip([[1750, -1750], [-1750, -5250]])
        {
            budget.take(2, 1)?;
            let lane = root
                .traffic()
                .relations()
                .lane_edge_authoring_lane(e)
                .ok_or(Gap::Support)?;
            let band = map.lane_footprint(lane).ok_or(Gap::Support)?;
            if !(band.supports_wheel && band.ends_mm == [ends; 2] && band.error_mm == 0) {
                return Err(Gap::Support);
            }
        }
        let mut start = 0;
        for row in map.surface_spans(b.corridor()) {
            budget.take(1, 1)?;
            let [(x, _), (y, _)] = row.stations_mm;
            if x != start
                || y <= x
                || row.frame != b.frame()
                || row.corridor != b.corridor()
                || (self.surface.rise() != 0.
                    && [26_000, 38_000, 50_000, 62_000, 74_000]
                        .into_iter()
                        .any(|s| x < s && s < y))
            {
                return Err(Gap::Join);
            }
            // 末端水平段由空间弧长归一到整数毫米，只有沿程位置及其导数可偏移。
            let tail = self.surface.rise() != 0. && x >= 74_000;
            let limits = if tail {
                [0.0003, 0.00007, 0.0003, 0.002, 0.006]
            } else {
                [1e-9; 5]
            };
            if row
                .derivative_errors
                .into_iter()
                .zip(limits)
                .any(|(e, cap)| !(0.0..=cap).contains(&e))
            {
                return Err(Gap::Support);
            }
            for ((station, error), jet) in row.stations_mm.into_iter().zip(row.jets) {
                let s = station as f64 / 1_000.;
                let [h, d, dd] = self.surface.jet(s);
                let truth = [ORIGIN - s, h, 3.5, -1., d, 0., 0., dd, 0.];
                if error > 1
                    || jet.into_iter().zip(truth).enumerate().any(|(i, (p, v))| {
                        let tol = if self.surface.rise() == 0. {
                            0.
                        } else if tail && i % 3 == 0 {
                            0.0001
                        } else {
                            1e-9
                        };
                        !p.is_finite() || (f64::from(p) - v).abs() > tol
                    })
                {
                    return Err(Gap::Support);
                }
            }
            start = y;
        }
        if start != u64::from(self.plan.link_mm()) {
            return Err(Gap::Join);
        }
        Ok(())
    }

    fn continuous(self, vehicle: Body, access: &Access, budget: &mut Budget) -> Result<u32> {
        let shift = self.path();
        let [s, e] = self.rear;
        let [min, max] = self.plan.window();
        if access.sides.len() != 2
            || !access
                .sides
                .iter()
                .all(|&(_, l, h)| [i64::from(l), i64::from(h)] == [min as i64, max as i64])
            || s < min
            || e > max
            || e.checked_sub(s) != Some(self.plan.length_mm())
        {
            return Err(Gap::Window);
        }
        let lo = access.trace.min.map(|v| f64::from(v) / 1_000.);
        let hi = access.trace.max.map(|v| f64::from(v) / 1_000.);
        // 后轴沿 s、z 都单调，初末两点给出整个轨迹的外包。
        for d in [0., self.plan.length()] {
            let [s, z] = shift.at(d).rear;
            if !(lo[0]..=hi[0]).contains(&(ORIGIN - s)) || !(lo[1]..=hi[1]).contains(&z) {
                return Err(Gap::Window);
            }
        }
        // 半程极值由 span 显式纳入，不依赖分段点命中。
        let mut envelope = true;
        let mut lateral = f64::INFINITY;
        for [lo, hi] in sections(96, self.plan.length()) {
            budget.take(5, 2)?;
            let span = shift.span(lo, hi);
            if !span.wheels_for(vehicle).into_iter().all(|bounds| {
                let heights = self.surface.range(bounds[0]);
                self.plan.inside(bounds)
                    && *heights.start() >= -0.024001
                    && *heights.end() <= 0.024001
            }) {
                return Err(Gap::Support);
            }
            let body = span.body_for(vehicle);
            envelope &= self.plan.inside(body);
            let [l, r] = body[1];
            lateral = lateral.min(l + 1.75).min(5.25 - r);
        }
        if !envelope {
            return Err(Gap::Envelope);
        }
        // 数值保护已随外包计入，再向下取整。这里报告的是横移参数域内的横向余量下界。
        Ok((lateral * 1_000_000.).floor() as u32)
    }

    fn preview(
        self,
        w: &TrafficWorld,
        route: &crate::BoundRouteHandoff,
        profile: VehicleProfileOrdinal,
        source: u32,
        budget: &mut Budget,
    ) -> Result<[u64; 2]> {
        budget.take(1, 1)?;
        let trial = crate::RouteHandoffTrial {
            profile: w.profiles().profile_set().get(profile).unwrap().id(),
            station_window_mm: self.plan.window(),
            rear_stations_mm: self.rear,
            speed_m_s: 5.,
            limits: budget.0,
        };
        let p = w
            .preview_route_handoff_at(route, source, &trial)
            .map_err(|_| Gap::Occurrence)?;
        let geometry = p.report.geometry.ok_or(Gap::Window)?;
        budget.take(
            geometry.tracks.work,
            geometry.sweep.work + p.report.work + p.side_access_work + p.stop_line_work,
        )?;
        if geometry.tracks.unchecked_mm.is_some() {
            return Err(Gap::Tracks);
        }
        if geometry.sweep.unchecked_mm.is_some() {
            return Err(Gap::Sweep);
        }
        if !geometry.feasible()
            || geometry.tracks.covered_prefix_mm != self.plan.length_mm()
            || geometry.sweep.covered_prefix_mm != self.plan.length_mm()
        {
            return Err(Gap::Envelope);
        }
        match p.report.outcome {
            HandoffOutcome::Located {
                stations_mm,
                addresses,
                ..
            } if source == self.source
                && addresses.map(|a| a.edge) == self.binding.window().edges =>
            {
                Ok(stations_mm)
            }
            HandoffOutcome::OutsideWindow { .. } => Err(Gap::Window),
            _ => Err(Gap::Occurrence),
        }
    }
}

// 只对经重放的同一块无孔支承面使用水平凸包判据。直行、圆弧和回旋线原线、LFCA
// 弦以及折点朝向都在圆盘内。半径分别取到最远车轮、最远车角的距离，覆盖任意朝向。
struct Course<'a> {
    pavement: Rectangle,
    trace: &'a Trace,
    world: &'a TrafficWorld,
    trial: &'a Trial,
    profile: VehicleProfileOrdinal,
    coupling: Option<crate::BoundRouteHandoff>,
    access: &'a Access,
}

#[derive(Debug, PartialEq)]
struct Proof {
    lateral_um: Vec<u32>,
    used: Limits,
    intervals: usize,
    crossings: Vec<[u64; 2]>,
}

impl<'a> Course<'a> {
    fn read(j: &'a Junction, trial: &'a Trial, world: &'a TrafficWorld, trace: &'a Trace) -> Self {
        assert!(j.grade_rate == 0. && j.plateau.is_none() && j.obstacles.is_empty());
        assert_eq!(
            Profile::read(trial).rise(),
            f64::from(j.corridor_rise_mm) / 1000.
        );
        let state = world.vehicle(trace.vehicle).unwrap();
        let car = world.profiles().get(state.profile).unwrap().geometry();
        let body = trace.body;
        assert_eq!(car.reference_height_mm, 350);
        assert_eq!([car.bottom_height_mm, car.top_height_mm], [-150, 1150]);
        assert_eq!(
            [
                car.wheelbase_mm,
                car.track_width_mm,
                car.rear_overhang_mm,
                car.width_mm
            ]
            .map(|v| f64::from(v) / 1_000.),
            [body.wheelbase, body.track, body.rear, body.width]
        );
        let windows = world.route_handoff_windows(state.route()).unwrap();
        let coupling = if windows.is_empty() {
            None
        } else {
            let route = RouteRegisterInput::new(world.route_edges(state.route()).unwrap().to_vec());
            let occurrences = windows
                .iter()
                .map(|&(source_index, b)| {
                    let win = b.window();
                    crate::RouteHandoffOccurrence {
                        revision: b.revision(),
                        source_index,
                        owner: win.owner,
                        left_index: win.left_index,
                        stations_mm: win.stations_mm,
                    }
                })
                .collect::<Vec<_>>();
            let bound = world.bind_route_handoffs(&route, &occurrences).unwrap();
            assert_eq!(bound.windows(), windows);
            Some(bound)
        };
        Self {
            pavement: j.pavement,
            trace,
            world,
            trial,
            profile: state.profile,
            coupling,
            access: &j.accesses[j.corridor_crossing.unwrap()],
        }
    }

    fn ordinary(
        &self,
        leg: &Leg,
        range: [i64; 2],
        cursor: &mut Option<Point>,
        budget: &mut Budget,
    ) -> Result<usize> {
        let body = self.trace.body;
        let wheels = libm::hypot(body.wheelbase, body.track / 2.);
        let corners = libm::hypot(body.front.max(body.rear), body.width / 2.);
        let [lo, hi] = range.map(|s| s as f64);
        let mut end = lo;
        let mut count = 0;
        for c in leg.track.chords() {
            budget.take(1, 1)?;
            let a = lo.max(c.from);
            let b = hi.min(c.to);
            if b <= a {
                continue;
            }
            budget.take(1, 1)?;
            if end != a {
                return Err(Gap::Join);
            }
            let first = if a == c.from { c.start } else { c.point(a) };
            let last = if b == c.to { c.end } else { c.point(b) };
            if let Some(p) = *cursor {
                // 仅横移后目标进口的第一段可有空间里程换算差。先严格核对交接的整数站位。
                if self.trace.grade_margin > 0.
                    && count == 0
                    && matches!(leg.path, 2 | 9)
                    && lo < 0.
                {
                    joins(
                        p,
                        [
                            ORIGIN
                                - (lo - self.trial.paths()[leg.path].stations_mm[0] as f64)
                                    / 1_000.,
                            0.,
                        ],
                    )?;
                    joins(c.direction, [-1., 0.])?;
                    self.join_shift(p, first)?;
                } else {
                    joins(p, first)?;
                }
            }
            let covered = |r: f64| {
                let reach = r + c.error + 0.000_301 + self.trace.grade_margin;
                (0..2).all(|i| {
                    first[i].min(last[i]) - reach > f64::from(self.pavement.min[i]) / 1_000.
                        && first[i].max(last[i]) + reach < f64::from(self.pavement.max[i]) / 1_000.
                })
            };
            if !covered(wheels) {
                return Err(Gap::Support);
            }
            if !covered(corners) {
                return Err(Gap::Envelope);
            }
            *cursor = Some(last);
            end = b;
            count += 1;
        }
        if count == 0 || end != hi {
            return Err(Gap::Join);
        }
        Ok(count)
    }

    fn prove(&self, visits: &[Visit], limits: Limits) -> Result<Proof> {
        assert!(limits.tracks <= Limits::STANDARD.tracks && limits.sweep <= Limits::STANDARD.sweep);
        let mut budget = Budget(limits);
        let mut crossings = Vec::new();
        let mut lateral_um = Vec::new();
        let mut intervals = 0;
        let mut cursor = None;
        let mut begin = self.trace.start_mm;
        for (i, leg) in self.trace.legs.iter().enumerate() {
            budget.take(1, 1)?;
            let p = &self.trial.paths()[leg.path];
            let end = *p.stations_mm.last().unwrap();
            let Some(next) = self.trace.legs.get(i + 1) else {
                let last = end - (self.trace.body.front * 1_000.).round() as i64;
                intervals += self.ordinary(leg, [begin, last], &mut cursor, &mut budget)?;
                break;
            };
            let upstream = leg.first + p.route_edges().len() - 1;
            let q = &self.trial.paths()[next.path];
            if next.first == upstream {
                // 上游出口也是下游进口。相同的整条物理边只覆盖一次。
                if p.route_edges().last() != q.route_edges().first()
                    || end - p.exit_mm != -q.stations_mm[0]
                    || q.stations_mm[1] != 0
                {
                    return Err(Gap::Join);
                }
                intervals += self.ordinary(leg, [begin, end], &mut cursor, &mut budget)?;
                begin = 0;
                continue;
            }
            let &visit = visits.get(crossings.len()).ok_or(Gap::Occurrence)?;
            let route = self.coupling.as_ref().ok_or(Gap::Occurrence)?;
            if next.first != upstream + 1
                || visit.source as usize != upstream
                || route.boundary_at(visit.source) != Some(&visit.binding)
            {
                return Err(Gap::Occurrence);
            }
            let link = i64::from(visit.plan.link_mm());
            if end - p.exit_mm != link || q.stations_mm[..2] != [-link, 0] {
                return Err(Gap::Join);
            }
            visit.check_surface(self.world, &mut budget)?;
            let [s, e] = visit.rear.map(|v| v as i64);
            intervals += self.ordinary(leg, [begin, p.exit_mm + s], &mut cursor, &mut budget)?;
            let point = |s: i64, z| [ORIGIN - s as f64 / 1_000., z];
            self.join_shift(cursor.unwrap(), point(s, 3.5))?;
            // 外接段向西，五次轨迹两端斜率与曲率均为零。
            for c in [leg.track.chords().last().unwrap(), &next.track.chords()[0]] {
                joins(c.direction, [-1., 0.])?;
            }
            lateral_um.push(visit.continuous(self.trace.body, self.access, &mut budget)?);
            crossings.push(visit.preview(
                self.world,
                route,
                self.profile,
                visit.source,
                &mut budget,
            )?);
            cursor = Some(point(e, 0.));
            begin = q.stations_mm[0] + e;
        }
        if crossings.len() != visits.len()
            || crossings.len() != self.coupling.as_ref().map_or(0, |r| r.windows().len())
        {
            return Err(Gap::Occurrence);
        }
        let used = Limits {
            tracks: limits.tracks - budget.0.tracks,
            sweep: limits.sweep - budget.0.sweep,
        };
        Ok(Proof {
            lateral_um,
            used,
            intervals,
            crossings,
        })
    }

    fn join_shift(&self, a: Point, b: Point) -> Result<()> {
        if self.trace.grade_margin > 0. && (a[0] - b[0]).abs() <= 0.0002 && a[1] == b[1] {
            return Ok(());
        }
        joins(a, b)
    }
}

impl Crossings {
    // 仅在前次横移已清尾且正式切换已重绑全部登记窗口的对照中调用。
    // 每一版都从当前根读回全路线，旧版的稠密序号不得用于新版。
    pub fn verify_revision(
        &self,
        j: &Junction,
        t: &Trial,
        w: &TrafficWorld,
        origin: VehicleState,
        n: usize,
    ) {
        assert_eq!(self.visits.len(), n);
        let trace = Trace::read(w, t, origin, CIRCUIT, self.plan.body());
        let course = Course::read(j, t, w, &trace);
        let bound = course.coupling.as_ref().unwrap();
        let current = *self.visits.last().unwrap();
        let area = if let &[mut first, second] = self.visits.as_slice() {
            assert_ne!(first.binding.revision(), second.binding.revision());
            assert_eq!(
                course.prove(&self.visits, Limits::STANDARD),
                Err(Gap::Occurrence)
            );
            let rebound = *bound.boundary_at(first.source).unwrap();
            assert_eq!(
                first.binding.window().stations_mm,
                rebound.window().stations_mm
            );
            first.binding = rebound;
            first.surface = Profile::read(t);
            let proof = course.prove(&[first, second], Limits::STANDARD).unwrap();
            eprintln!("重绑后全程 {proof:?}");
            first.check_front(proof.crossings[0]);
            proof.crossings[1]
        } else {
            let mut budget = Budget(Limits::STANDARD);
            current.check_surface(w, &mut budget).unwrap();
            current
                .continuous(trace.body, course.access, &mut budget)
                .unwrap();
            current
                .preview(w, bound, course.profile, current.source, &mut budget)
                .unwrap()
        };
        current.check_front(area);
        eprintln!("第 {n} 次换版后核对出现 {} 过线 {area:?}", current.source);
    }

    pub(in super::super) fn verify(
        &self,
        j: &Junction,
        t: &Trial,
        w: &TrafficWorld,
        traces: &[Trace; 3],
    ) {
        let &[first, second] = self.visits.as_slice() else {
            panic!("未完成两次横移")
        };
        assert!(self.previous.is_none());
        assert_eq!(first.binding.window().edges, second.binding.window().edges);
        assert!(first.source < second.source);
        for (i, trace) in traces.iter().enumerate() {
            let course = Course::read(j, t, w, trace);
            let visits = if i == 0 { self.visits.as_slice() } else { &[] };
            let prove = |limits| course.prove(visits, limits);
            let proof = prove(Limits::STANDARD).unwrap();
            let Limits { tracks, sweep } = proof.used;
            assert_eq!(prove(proof.used).unwrap(), proof);
            assert_eq!(
                prove(Limits {
                    tracks: tracks - 1,
                    sweep
                }),
                Err(Gap::Tracks)
            );
            assert_eq!(
                prove(Limits {
                    tracks,
                    sweep: sweep - 1
                }),
                Err(Gap::Sweep)
            );
            eprintln!("路线 {i} 机动数={} {proof:?}", trace.legs.len());
            if i != 0 {
                continue;
            }
            if first.surface.rise() != 0. {
                // 两版具有完全相同的两侧窗口和水平参考线，漏读高程仍必须失败。
                let level = Visit {
                    surface: Profile::default(),
                    ..first
                };
                assert_eq!(
                    level.check_surface(w, &mut Budget(Limits::STANDARD)),
                    Err(Gap::Support)
                );
            }
            assert_eq!(proof.lateral_um.len(), 2);
            assert!(proof.lateral_um.iter().all(|&um| um > 0));
            self.check_holes(j, t, first.path(), proof.used);
            if self.plan == Plan::Car {
                first.bus_counterexample(&course, &traces[2]);
            }
            // 1 mm 站位余量和数值外扩都计入。首段取车尾刚好能证实在窗内
            // 的整数位置，第二段取前角能证实在窗内的最后一个整数位置。
            let pad: u64 = if first.surface.rise() == 0. { 0 } else { 4 };
            let [min, max] = match self.plan {
                Plan::Car => [25_752 + pad, 41_248 - pad],
                Plan::Bus => [25_402 + pad, 30_498 - pad],
            };
            let moved = |visit: Visit, start| Visit {
                rear: [start, start + self.plan.length_mm()],
                ..visit
            };
            let tight = [moved(first, min), moved(second, max)];
            let ok = course.prove(&tight, Limits::STANDARD).unwrap();
            for (visit, area) in tight.iter().zip(ok.crossings) {
                visit.check_front(area);
            }
            assert_eq!(
                course.prove(&[moved(first, min - 1), tight[1]], Limits::STANDARD),
                Err(Gap::Envelope)
            );
            assert_eq!(
                course.prove(&[tight[0], moved(second, max + 1)], Limits::STANDARD),
                Err(Gap::Envelope)
            );
            eprintln!(
                "双端临界 {:?} 后轴起点 [{min}, {max}] 外移 1 mm 车身拒绝 轮迹 {} 扫掠 {}",
                self.plan, ok.used.tracks, ok.used.sweep
            );
            // 第二次过 A，前轮仍有支承但前角超出站位窗口。继续后移则前轮也越界。
            let cases = match self.plan {
                Plan::Car => [(42_000, Gap::Envelope), (43_000, Gap::Support)],
                Plan::Bus => [(32_000, Gap::Envelope), (35_000, Gap::Support)],
            };
            for (start, reason) in cases {
                let late = Visit {
                    rear: [start, start + self.plan.length_mm()],
                    ..second
                };
                assert_eq!(course.prove(&[first, late], Limits::STANDARD), Err(reason));
            }
            // 下游首弦即使只错接 1 毫米，也不能由另一圈的完整记录补足。
            let last = trace.legs.last().unwrap();
            let end = second.rear[1] as i64;
            let mut cursor = Some([ORIGIN - end as f64 / 1000., 0.]);
            assert_eq!(
                course.ordinary(
                    last,
                    [end - i64::from(self.plan.link_mm()) + 1, 0],
                    &mut cursor,
                    &mut Budget(Limits::STANDARD)
                ),
                Err(Gap::Join)
            );
            assert_eq!(
                course.prove(&[second, first], Limits::STANDARD),
                Err(Gap::Occurrence)
            );
            assert_eq!(
                course.prove(&[first], Limits::STANDARD),
                Err(Gap::Occurrence)
            );
            for (one, other) in [(first, second), (second, first)] {
                let wrong = one.preview(
                    w,
                    course.coupling.as_ref().unwrap(),
                    course.profile,
                    other.source,
                    &mut Budget(Limits::STANDARD),
                );
                assert_eq!(wrong, Err(Gap::Window));
            }
            for (visit, area) in visits.iter().zip(proof.crossings) {
                visit.check_front(area);
            }
        }
    }

    fn check_holes(&self, j: &Junction, t: &Trial, path: Shift, used: Limits) {
        // 两条直行车身之间的缝隙。正向重算说明障碍完整落在车身里。
        let vehicle = path.plan.body();
        let [at, x, z] = match path.plan {
            Plan::Car => [8.4, 3.7, -0.93],
            Plan::Bus => [18., 4.5, 0.],
        };
        let between = hole(path, at, x, z, 5);
        for [a, b] in local_corners(path.at(at), between) {
            assert!(
                (0.0..vehicle.front - BODY_PAD).contains(&a)
                    && b.abs() < vehicle.width / 2. - BODY_PAD
            );
        }
        assert!(between.min[1] > 1_275 && between.max[1] < 2_225);
        let profile = CompileProfile::single_network_1m_stable_entities();
        let mut budget = Budget(Limits::STANDARD);
        budget.take(used.tracks, used.sweep).unwrap();
        for rect in [between, self.needle.unwrap()] {
            // 正向覆盖仍按 96 段。障碍从四个闭区间开始，只有未证分离的分支再细分。
            // 不因已有车角扫到障碍而跳过其他段的四轮检查。
            let mut contact = false;
            for range in sections(4, path.plan.length()) {
                contact |= check_span(path, range, rect, &mut budget, 8).unwrap();
            }
            assert!(contact);
            let mut blocked = j.clone();
            blocked.obstacles.push(rect);
            let rejected = |r| {
                matches!(
                    r,
                    Err(turn::Failure::CrossingClearance {
                        access: 0,
                        obstacle: Some(0)
                    })
                )
            };
            assert!(rejected(turn::verify(
                std::slice::from_ref(&blocked),
                &profile,
                u64::MAX
            )));
            assert!(rejected(turn::replay(
                &blocked,
                t.objects(),
                &profile,
                u64::MAX
            )));
            eprintln!("横移禁入区 {rect:?} 四轮分离，整车拒绝");
        }
        eprintln!(
            "含两处禁入区复核 轮迹={} 扫掠={}",
            Limits::STANDARD.tracks - budget.0.tracks,
            Limits::STANDARD.sweep - budget.0.sweep
        );
        // 障碍恰在右后轮上。经细分仍不能证明分离，不得只凭车身结论放行。
        let wheel = hole(path, 12., 0., -vehicle.track / 2., 5);
        assert_eq!(
            check_span(path, [11.875, 12.1875], wheel, &mut budget, 8),
            Err(Gap::Support)
        );
        eprintln!(
            "另含轮上障碍拒绝 轮迹={} 扫掠={}",
            Limits::STANDARD.tracks - budget.0.tracks,
            Limits::STANDARD.sweep - budget.0.sweep
        );
    }
}

impl Visit {
    // 换用同一世界里的公交。另一个候选有自己的整份预算，不占用小车的第二次横移。
    fn bus_counterexample(self, course: &Course<'_>, trace: &Trace) {
        let w = course.world;
        let bus = w.vehicle(trace.vehicle).unwrap();
        let mut budget = Budget(Limits::STANDARD);
        self.check_surface(w, &mut budget).unwrap();
        // 站位查询覆盖了四轮、转向和清单内障碍，但不能据此声明整个车身留在双车道路幅内。
        let stations = self
            .preview(
                w,
                course.coupling.as_ref().unwrap(),
                bus.profile,
                self.source,
                &mut budget,
            )
            .unwrap();
        let path = self.path();
        let at = self.plan.length() * 0.72;
        let mut split = None;
        for vehicle in [BUS, Body { track: 1.6, ..BUS }] {
            assert_eq!(
                self.continuous(vehicle, course.access, &mut budget),
                Err(Gap::Envelope)
            );
            // 只凭外包不能断言越界。取实际右前角在参考高度处的水平投影作见证。
            budget.take(5, 2).unwrap();
            let rigid = path.rigid_for(vehicle, at);
            path.verify_rate(vehicle, at, &rigid);
            let [s, z] = rigid.point(vehicle.front, -vehicle.width / 2., 0.);
            assert!((25.001..74.999).contains(&s) && z < -1.75 - 0.368);
            let [a, b, ..] = rigid.pose.wheels;
            let diff = (a[1] - b[1]).abs();
            if let Some(wide) = split
                && self.surface.rise() != 0.
            {
                assert!(wide > diff && diff > 0.);
            }
            split = Some(diff);
            eprintln!(
                "公交横移对照 轮距 {:.1} m 后轮高差 {:.3} mm 右前角超出双车道路幅 {:.3} mm",
                vehicle.track,
                diff * 1_000.,
                (-1.75 - z) * 1_000.
            );
        }
        // 即使两端车身各给 4 毫米投影误差，也可把任意合格的横移长度上界放宽为 40.12 米。
        // 在 t=0.72，右前角向外伸出量 R(p) 的导数符号为 sign(front-half*p)。
        // 故 p≥p_min 时取两端的较小值，p→∞ 时 R(p)→front。见 §5.4。
        budget.take(1, 1).unwrap();
        // 使用后轴试算的完整站位窗口。登记的前杠过线子窗口不决定这段长度。
        assert!(
            course
                .access
                .sides
                .iter()
                .all(|&(_, lo, hi)| [lo, hi] == [25_000, 75_000])
        );
        let max_length = 40.12;
        assert!(50. - BUS.front - BUS.rear + 2. * BODY_PAD < max_length);
        let t = at / self.plan.length();
        let p = 105. * t * t * (1. - t) * (1. - t) / max_length;
        let reach = ((BUS.front * p + BUS.width / 2.) / libm::hypot(1., p)).min(BUS.front);
        let over = reach - path.at(at).rear[1] - 1.75 - BODY_PAD;
        assert!(over > 0.036);
        eprintln!(
            "公交试算过线 {stations:?} 长度不超过 {max_length} m 时越幅下界 {:.3} mm 轮迹={} 扫掠={}",
            over * 1000.,
            Limits::STANDARD.tracks - budget.0.tracks,
            Limits::STANDARD.sweep - budget.0.sweep
        );
    }
}

// 外包相交时只收紧这段轮迹。每次尝试均先计费，两个闭区间不能遗漏中点。
fn check_span(
    path: Shift,
    [lo, hi]: Point,
    rect: Rectangle,
    budget: &mut Budget,
    depth: u8,
) -> Result<bool> {
    budget.take(5, 2)?;
    let span = path.span(lo, hi);
    if span.wheels().into_iter().all(|w| !overlap(w, rect)) {
        return Ok(overlap(span.body(), rect));
    }
    if depth == 0 {
        return Err(Gap::Support);
    }
    let mid = lo.midpoint(hi);
    let a = check_span(path, [lo, mid], rect, budget, depth - 1)?;
    let b = check_span(path, [mid, hi], rect, budget, depth - 1)?;
    Ok(a || b)
}
