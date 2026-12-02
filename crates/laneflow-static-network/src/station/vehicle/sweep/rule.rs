use super::*;
use crate::station::vehicle::pose::PoseRate;
use crate::station::vehicle::surface::{Projection, dot};

fn anchors(e: &BoundaryExtent) -> [I; 2] {
    std::array::from_fn(|i| {
        I::meters(e.stations_nm()[i]).with_error(I::meters(e.errors_nm()[i]).hi)
    })
}
fn overlaps(s: I, [lo, hi]: [I; 2]) -> bool {
    s.hi >= lo.lo && s.lo < hi.hi
}
fn covers(s: I, [lo, hi]: [I; 2]) -> bool {
    s.lo >= lo.hi && s.hi < hi.lo
}

enum Permission<'a> {
    Allow,
    Deny(Option<&'a str>),
    Unknown,
}
fn permission<'a>(
    extents: &'a [BoundaryExtent],
    permits: &[CrossingPermit],
    station: I,
    direction: u8,
    work: &mut Work,
) -> Result<Permission<'a>, Failure> {
    let mut possible_allow = false;
    let mut possible_deny = false;
    for e in extents {
        work.charge()?;
        if let Some(BoundaryPayload::Rule { directions, effect }) = e.payload
            && directions & direction != 0
        {
            let a = anchors(e);
            if overlaps(station, a) {
                if effect == 2 {
                    if covers(station, a) {
                        return Ok(Permission::Deny(Some(e.local_key())));
                    }
                    possible_deny = true;
                } else {
                    possible_allow = true;
                }
            }
        }
    }
    if !possible_allow {
        return Ok(Permission::Deny(None));
    }
    if possible_deny {
        return Ok(Permission::Unknown);
    }
    // 规范允许区间互不相交，至多一段可能包含该站位区间。每取一个索引节点计一次。
    let start = partition(permits, |p| p.direction < direction, work)?;
    let own = &permits[start..];
    let own = &own[..partition(own, |p| p.direction == direction, work)?];
    let i = partition(own, |p| p.stations_m[0] <= station.lo, work)?;
    if i == 0 {
        return Ok(Permission::Unknown);
    }
    // 读取命中的规范区间另计一次。
    work.charge()?;
    Ok(if station.hi < own[i - 1].stations_m[1] {
        Permission::Allow
    } else {
        Permission::Unknown
    })
}

/// 构建允许区间所用的暂存，容量由调用方按规则行数预留。
pub(crate) struct PermitScratch {
    rows: Vec<PermitRow>,
    ends: Vec<u32>,
    segments: Vec<[f64; 2]>,
}

#[derive(Clone, Copy)]
pub(crate) struct PermitRow {
    // 原始低、高锚点站位，单位纳米。
    raw: [u64; 2],
    // 按误差向内收后的半开范围，单位米；可能为空。
    effective: [f64; 2],
    // 已与某段允许范围连通。有效范围非空的行总是连通。
    live: bool,
    // 连通覆盖到达的高端：非空行取有效范围高端；经锚点桥接的空行取进入覆盖的终点与
    // 自身保守高端中的较大者。
    covered_to: f64,
}

impl PermitScratch {
    /// 每条规则行至多占用的暂存字节。
    pub(crate) const BYTES_PER_RULE: usize =
        size_of::<PermitRow>() + size_of::<u32>() + 2 * size_of::<[f64; 2]>();

    pub(crate) fn new(rows: Vec<PermitRow>, ends: Vec<u32>, segments: Vec<[f64; 2]>) -> Self {
        Self {
            rows,
            ends,
            segments,
        }
    }
}

/// 把同一结构边界的命名区间按两个跨越方向合并为规范允许区间，按方向、低端站位依次交给 `emit`。
///
/// 允许行按两端误差向内收。两行共用同一锚点时在该截面交接，即使站位有误差也没有空隙：
/// 按锚点站位升序，从已连通且止于该锚点的行，桥接到起于该锚点的行。共用锚点只消除这个
/// 内部接缝的误差，桥接段止于下游行自身的保守高端；有效范围为空的行可以参与连接，但不把
/// 它的内收低端当作已证覆盖。结果与命名区间的存储顺序无关，并包含旧版逐轮扩张能证明的
/// 全部区间。
pub(crate) fn push_crossing_permits(
    group: &[BoundaryExtent],
    scratch: &mut PermitScratch,
    emit: &mut dyn FnMut(CrossingPermit),
) {
    let Some(first) = group.first() else {
        return;
    };
    let PermitScratch {
        rows,
        ends,
        segments,
    } = scratch;
    for direction in [1, 2] {
        rows.clear();
        ends.clear();
        segments.clear();
        for e in group {
            if let Some(BoundaryPayload::Rule {
                directions,
                effect: 1,
            }) = e.payload
                && directions & direction != 0
            {
                let [lo, hi] = anchors(e);
                rows.push(PermitRow {
                    raw: e.stations_nm(),
                    effective: [lo.hi, hi.lo],
                    live: lo.hi < hi.lo,
                    covered_to: hi.lo,
                });
            }
        }
        rows.sort_unstable_by_key(|r| r.raw);
        ends.extend((0..rows.len()).map(|i| i as u32));
        ends.sort_unstable_by_key(|&i| rows[i as usize].raw[1]);
        // 止于某锚点的行，其低端锚点更小，处理该锚点时连通性已经确定。
        let (mut i, mut e) = (0, 0);
        while i < rows.len() {
            let anchor = rows[i].raw[0];
            let j = i + rows[i..].iter().take_while(|r| r.raw[0] == anchor).count();
            while e < ends.len() && rows[ends[e] as usize].raw[1] < anchor {
                e += 1;
            }
            let from = ends[e..]
                .iter()
                .map(|&k| rows[k as usize])
                .take_while(|r| r.raw[1] == anchor)
                .filter(|r| r.live)
                .map(|r| r.covered_to)
                .reduce(f64::min);
            if let Some(from) = from {
                let to = rows[i..j]
                    .iter()
                    .map(|r| r.effective[1])
                    .fold(f64::NEG_INFINITY, f64::max);
                for r in &mut rows[i..j] {
                    if !r.live {
                        r.live = true;
                        r.covered_to = from.max(r.effective[1]);
                    }
                }
                if from < to {
                    segments.push([from, to]);
                }
            }
            i = j;
        }
        segments.extend(
            rows.iter()
                .filter(|r| r.effective[0] < r.effective[1])
                .map(|r| r.effective),
        );
        segments.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        let mut current: Option<[f64; 2]> = None;
        for &[lo, hi] in segments.iter() {
            match &mut current {
                // 半开区间首尾相接时也连续。
                Some(c) if lo <= c[1] => c[1] = c[1].max(hi),
                _ => {
                    if let Some(c) = current.replace([lo, hi]) {
                        emit(CrossingPermit {
                            owner: first.owner,
                            left_index: first.left_index,
                            direction,
                            stations_m: c,
                        });
                    }
                }
            }
        }
        if let Some(c) = current {
            emit(CrossingPermit {
                owner: first.owner,
                left_index: first.left_index,
                direction,
                stations_m: c,
            });
        }
    }
}

// 从后轴到任一真实触点积分 ∇F。触点的三个车体坐标 x 满足
// 0 ∈ F(后轴)+Σkᵢxᵢ，其中 kᵢ 包住整条积分线上的 ∇F·车体轴ᵢ。
// 逐个解出可收紧的坐标，各做一次区间交；保留下来的范围包含全部可能触点。
fn touch_coordinates(
    offset: I,
    coefficients: Vector,
    mut coords: Vector,
    work: &mut Work,
) -> Result<Option<Vector>, Failure> {
    for (i, coefficient) in coefficients.into_iter().enumerate() {
        if coefficient.lo <= 0. && coefficient.hi >= 0. {
            continue;
        }
        work.charge()?;
        let residual = (0..3)
            .filter(|&j| j != i)
            .fold(offset, |sum, j| sum + coefficients[j] * coords[j]);
        let Some(bound) = coords[i].intersect(-residual / coefficient) else {
            return Ok(None);
        };
        coords[i] = bound;
    }
    Ok(Some(coords))
}

fn directions(rate: &PoseRate, grad: Horizontal, coords: Vector) -> u8 {
    let mut signed = dot(grad, horizontal(rate.rear));
    for (coordinate, derivative) in coords.into_iter().zip([rate.forward, rate.left, rate.up]) {
        signed = signed + coordinate * dot(grad, horizontal(derivative));
    }
    if signed.hi < 0. {
        1
    } else if signed.lo > 0. {
        2
    } else {
        3
    }
}

fn allowed<'a>(
    s: Seam<'a>,
    station: I,
    mask: u8,
    work: &mut Work,
) -> Result<Permission<'a>, Failure> {
    let mut any_allow = false;
    let mut any_deny = false;
    let mut key = None;
    for bit in [1, 2] {
        if mask & bit != 0 {
            match permission(s.extents, s.permits, station, bit, work)? {
                Permission::Unknown => return Ok(Permission::Unknown),
                Permission::Allow => any_allow = true,
                Permission::Deny(k) => {
                    any_deny = true;
                    key = key.or(k);
                }
            }
        }
    }
    Ok(match (any_allow, any_deny) {
        (true, false) => Permission::Allow,
        (false, true) => Permission::Deny(key),
        _ => Permission::Unknown,
    })
}

/// 最新修订中，已注册站位闭区间内每一点都须确实获准沿所选方向跨越。
pub(in crate::station::vehicle) fn window_permission(
    extents: &[BoundaryExtent],
    permits: &[CrossingPermit],
    stations: [u64; 2],
    direction: u8,
) -> Result<(), Failure> {
    let interval = I::meters(stations[0]).hull(I::meters(stations[1]));
    match permission(
        extents,
        permits,
        interval,
        direction,
        &mut Work::new(SWEEP_WORK_LIMIT),
    )? {
        Permission::Allow => Ok(()),
        Permission::Deny(_) | Permission::Unknown => Err(Failure::Binding),
    }
}

#[derive(Clone, Copy)]
pub(in crate::station::vehicle) enum BodyBoundary {
    /// 整车到结构边界的有符号横向偏移严格同号。
    Separated(I),
    MayTouch {
        region: Projection,
        rear_offset: I,
        coefficients: Vector,
    },
}

impl BoundaryLine {
    pub(in crate::station::vehicle) fn enclose_body(
        self,
        c: &Candidate<'_, '_>,
        pose: &Pose,
        coords: Vector,
        work: &mut Work,
    ) -> Result<BodyBoundary, Failure> {
        let [a, b, z] = coords;
        let box_xz = horizontal(pose.point(a, b, z));
        let origin = horizontal(pose.rear);
        let region = c.surface.project(box_xz, work)?;
        let signed = region.lateral - self.lateral(c, region.station);
        if signed.lo > 0. || signed.hi < 0. {
            return Ok(BodyBoundary::Separated(signed));
        }
        // 车底可能高于后轴。求梯度的区域须覆盖后轴到每个车身点的整条线段。
        let from_rear = std::array::from_fn(|i| box_xz[i].hull(origin[i]));
        let gradient_region = if from_rear == box_xz {
            region
        } else {
            c.surface.project(from_rear, work)?
        };
        let rear = c.surface.project(origin, work)?;
        let rear_offset = rear.lateral - self.lateral(c, rear.station);
        // 按车体前、左、上三个轴积分，保留每个方向与其局部坐标的对应关系。
        let grad = gradient_region.boundary_gradient(self.slope(c));
        let coefficients =
            [pose.forward, pose.left, pose.up].map(|axis| dot(grad, horizontal(axis)));
        let signed = (0..3).fold(rear_offset, |sum, i| sum + coefficients[i] * coords[i]);
        if signed.lo > 0. || signed.hi < 0. {
            return Ok(BodyBoundary::Separated(signed));
        }
        Ok(BodyBoundary::MayTouch {
            region,
            rear_offset,
            coefficients,
        })
    }
}

pub(super) fn check<'a>(
    c: &Candidate<'a, '_>,
    body: &Body<'_>,
    s: Seam<'a>,
    range: [u64; 2],
    work: &mut Work,
) -> Result<Verdict<'a>, Failure> {
    work.charge()?;
    let ranges = body.shape.ranges();
    let BodyBoundary::MayTouch {
        region: p,
        rear_offset,
        coefficients,
    } = s.line.enclose_body(c, body.pose, ranges, work)?
    else {
        return Ok(Verdict::Clear(None));
    };
    let Some(touch) = touch_coordinates(rear_offset, coefficients, ranges, work)? else {
        return Ok(Verdict::Clear(None));
    };
    let [a, b, z] = touch;
    // 用同一组可能触点同时求站位和运动方向，再查该站位的单向许可。
    let region = if touch == ranges {
        p
    } else {
        c.surface
            .project(horizontal(body.pose.point(a, b, z)), work)?
    };
    let slope = s.line.slope(c);
    let grad = region.boundary_gradient(slope);
    let (h, dh) = body.motion.heading()?;
    let rate = body.pose.rates(c.query.axles, body.motion.v, h, dh)?;
    let mask = directions(&rate, grad, touch);
    if matches!(allowed(s, region.station, mask, work)?, Permission::Allow) {
        return Ok(Verdict::Clear(None));
    }
    // 命名禁止区间的中点若确定在车身内，可直接在该触点核对禁止方向。
    let [[rear, front], [right, left], [bottom, top]] = body.shape.extents();
    for e in s.extents {
        work.charge()?;
        if let Some(BoundaryPayload::Rule {
            directions: forbidden,
            effect: 2,
        }) = e.payload
            && forbidden & mask != 0
            && overlaps(region.station, anchors(e))
        {
            let nm = e.stations_nm()[0] + (e.stations_nm()[1] - e.stations_nm()[0]) / 2;
            let station = I::meters(nm);
            if !covers(station, anchors(e)) {
                continue;
            }
            let (center, h) = obstacle::frame(c, nm, 0, work)?;
            let point = crate::station::vehicle::surface::shifted(
                horizontal(center),
                [h[1], -h[0]],
                s.line.lateral(c, station),
            );
            let t = horizontal(body.pose.forward);
            let b = horizontal(body.pose.left);
            let det = |v: Horizontal, w: Horizontal| v[1] * w[0] - v[0] * w[1];
            for z in [bottom, top] {
                let origin = horizontal(body.vertex([0., 0., z]));
                let delta = std::array::from_fn(|i| point[i] - origin[i]);
                let a = det(delta, b) / body.pose.up[1];
                let y = det(t, delta) / body.pose.up[1];
                if a.lo >= rear && a.hi <= front && y.lo >= right && y.hi <= left {
                    let local = mask & directions(&rate, grad, [a, y, I::point(z)]);
                    if local == 0 || forbidden & local != local {
                        continue;
                    }
                    return Ok(Verdict::Denied {
                        boundary: BoundaryHit {
                            key: Some(e.local_key()),
                            ..s.id
                        },
                        at_nm: range[0],
                        touch_station_m: station.bounds(),
                    });
                }
            }
        }
    }
    // 同一车身横线的两端分处标线两侧时，至少有一个真实触点。
    // 用该横线仍可能触线的部分，核对站位与方向。
    for a in [front, rear, (front + rear) * 0.5] {
        for z in [bottom, top] {
            work.charge()?;
            let endpoint = |b| horizontal(body.vertex([a, b, z]));
            let l = endpoint(left);
            let r = endpoint(right);
            let pl = c.surface.project(l, work)?;
            let pr = c.surface.project(r, work)?;
            let dl = pl.lateral - s.line.lateral(c, pl.station);
            let dr = pr.lateral - s.line.lateral(c, pr.station);
            if (dl.lo >= 0. && dr.hi <= 0.) || (dr.lo >= 0. && dl.hi <= 0.) {
                let coords = [I::point(a), touch[1], I::point(z)];
                let span = c.surface.project(
                    horizontal(body.pose.point(coords[0], coords[1], coords[2])),
                    work,
                )?;
                let local = mask & directions(&rate, span.boundary_gradient(slope), coords);
                if local != 0
                    && let Permission::Deny(key) = allowed(s, span.station, local, work)?
                {
                    return Ok(Verdict::Denied {
                        boundary: BoundaryHit { key, ..s.id },
                        at_nm: range[0],
                        touch_station_m: span.station.bounds(),
                    });
                }
            }
        }
    }
    Ok(Verdict::Unproven {
        range_nm: range,
        boundary: Some(s.id),
        reason: Failure::Boundary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn low_endpoint_is_included_and_high_endpoint_is_excluded() {
        let a = [I::point(12.), I::point(18.)];
        assert!(covers(a[0], a));
        assert!(!overlaps(a[1], a));
        let observation = I::point(18.).with_error(0.01);
        assert!(overlaps(observation, a) && !covers(observation, a));
    }

    use laneflow_static_contract::{RoadCorridorOrdinal, RoadSectionOrdinal};

    const OWNER: BoundaryOwner = BoundaryOwner::Section(RoadSectionOrdinal::from_raw(0));

    fn rule(
        key: &str,
        stations_mm: [u64; 2],
        error_mm: u32,
        directions: u8,
        effect: u8,
    ) -> BoundaryExtent {
        let mut name = [0; 53];
        name[..key.len()].copy_from_slice(key.as_bytes());
        BoundaryExtent {
            owner: OWNER,
            corridor: RoadCorridorOrdinal::from_raw(0),
            left_index: 0,
            kind: 1,
            stations_mm,
            errors_mm: [error_mm; 2],
            payload: Some(BoundaryPayload::Rule { directions, effect }),
            name,
            name_len: key.len() as u8,
        }
    }

    /// 命名区间按局部键排列后求规范允许区间，与构建期相同。
    fn build(mut rows: Vec<BoundaryExtent>) -> (Vec<BoundaryExtent>, Vec<CrossingPermit>) {
        rows.sort_by(|a, b| a.local_key().cmp(b.local_key()));
        let n = rows.len();
        let mut scratch = PermitScratch::new(
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(2 * n),
        );
        let mut out = Vec::new();
        push_crossing_permits(&rows, &mut scratch, &mut |p| out.push(p));
        assert!(out.len() <= 4 * n);
        (rows, out)
    }

    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    enum Verdict {
        Allow,
        Deny,
        Unknown,
    }

    fn judge(
        rows: &[BoundaryExtent],
        permits: &[CrossingPermit],
        mm: [u64; 2],
        direction: u8,
    ) -> Verdict {
        let station = I::meters(mm[0] * 1_000_000).hull(I::meters(mm[1] * 1_000_000));
        match permission(
            rows,
            permits,
            station,
            direction,
            &mut Work::new(SWEEP_WORK_LIMIT),
        ) {
            Ok(Permission::Allow) => Verdict::Allow,
            Ok(Permission::Deny(_)) => Verdict::Deny,
            Ok(Permission::Unknown) => Verdict::Unknown,
            Err(e) => panic!("{e:?}"),
        }
    }

    /// 改用规范允许区间之前的逐轮扩张判定，仅作对照。
    fn previous(extents: &[BoundaryExtent], station: I, direction: u8) -> Verdict {
        let mut possible_allow = false;
        let mut possible_deny = false;
        let mut allow = false;
        for e in extents {
            if let Some(BoundaryPayload::Rule { directions, effect }) = e.payload
                && directions & direction != 0
            {
                let a = anchors(e);
                if overlaps(station, a) {
                    if effect == 2 {
                        if covers(station, a) {
                            return Verdict::Deny;
                        }
                        possible_deny = true;
                    } else {
                        possible_allow = true;
                        allow |= covers(station, a);
                    }
                }
            }
        }
        if !possible_allow {
            return Verdict::Deny;
        }
        if possible_deny {
            return Verdict::Unknown;
        }
        if allow {
            return Verdict::Allow;
        }
        let mut reach = station.lo;
        let mut end_anchor = None;
        loop {
            let before = end_anchor;
            for e in extents {
                if let Some(BoundaryPayload::Rule {
                    directions,
                    effect: 1,
                }) = e.payload
                    && directions & direction != 0
                {
                    let [lo, hi] = anchors(e);
                    if (lo.hi <= reach || end_anchor == Some(e.stations_nm()[0])) && hi.lo > reach {
                        reach = hi.lo;
                        end_anchor = Some(e.stations_nm()[1]);
                        if reach > station.hi {
                            return Verdict::Allow;
                        }
                    }
                }
            }
            if end_anchor == before {
                return Verdict::Unknown;
            }
        }
    }

    #[test]
    fn rules_sharing_an_anchor_join_regardless_of_local_key_order() {
        // 甲、乙共用 10 米锚点；丙终点更远一毫米，原判定按键序先选中它便丢失连接。
        let rows = |keys: [&str; 3]| {
            vec![
                rule(keys[0], [0, 10_000], 1, 3, 1),
                rule(keys[1], [10_000, 20_000], 1, 3, 1),
                rule(keys[2], [0, 10_001], 1, 3, 1),
            ]
        };
        let station = I::meters(2_000_000_000).hull(I::meters(18_000_000_000));
        for keys in [["a", "b", "c"], ["b", "c", "a"]] {
            let (rows, permits) = build(rows(keys));
            assert_eq!(
                judge(&rows, &permits, [2_000, 18_000], 1),
                Verdict::Allow,
                "{keys:?}"
            );
            assert_eq!(
                window_permission(&rows, &permits, [2_000_000_000, 18_000_000_000], 2),
                Ok(())
            );
        }
        let (rows, _) = build(rows(["b", "c", "a"]));
        assert_eq!(previous(&rows, station, 1), Verdict::Unknown);
    }

    #[test]
    fn a_bridged_empty_rule_extends_only_to_its_own_conservative_high_end() {
        // 乙内收后为空；甲、乙共用 10 米锚点，但乙的高端 10.001 米仍有 1 毫米误差。
        let (rows, permits) = build(vec![
            rule("a", [0, 10_000], 1, 3, 1),
            rule("b", [10_000, 10_001], 1, 3, 1),
        ]);
        assert_eq!(judge(&rows, &permits, [2_000, 9_999], 1), Verdict::Allow);
        assert_ne!(judge(&rows, &permits, [2_000, 10_000], 1), Verdict::Allow);
        assert_ne!(judge(&rows, &permits, [2_000, 10_001], 1), Verdict::Allow);
        // 中间连续两条空行：内部锚点共用，只有链外两端保留误差。
        let (rows, permits) = build(vec![
            rule("a", [0, 10_000], 1, 3, 1),
            rule("b", [10_000, 10_001], 1, 3, 1),
            rule("c", [10_001, 10_002], 1, 3, 1),
            rule("d", [10_002, 20_000], 1, 3, 1),
        ]);
        assert_eq!(judge(&rows, &permits, [2_000, 19_998], 1), Verdict::Allow);
        assert_ne!(judge(&rows, &permits, [2_000, 19_999], 1), Verdict::Allow);
        // 链尾连续两条空行：允许至 10.001 米之前，10.001 米本身不能证明。
        let (rows, permits) = build(vec![
            rule("a", [0, 10_000], 1, 3, 1),
            rule("b", [10_000, 10_001], 1, 3, 1),
            rule("c", [10_001, 10_002], 1, 3, 1),
        ]);
        assert_eq!(judge(&rows, &permits, [2_000, 10_000], 1), Verdict::Allow);
        assert_ne!(judge(&rows, &permits, [2_000, 10_001], 1), Verdict::Allow);
    }

    #[test]
    fn many_chained_rules_are_judged_without_exhausting_the_work_limit() {
        // 200 条首尾相接、键序与站位相反的允许规则；原判定需约 4 万次计数。
        let rows: Vec<_> = (0..200u64)
            .map(|i| {
                rule(
                    &format!("r{:03}", 199 - i),
                    [300 * i, 300 * (i + 1)],
                    1,
                    3,
                    1,
                )
            })
            .collect();
        let (rows, permits) = build(rows);
        assert_eq!(permits.len(), 2);
        assert_eq!(
            window_permission(&rows, &permits, [2_000_000, 59_000_000_000], 1),
            Ok(())
        );
        // 逐行检查禁止行 200 次，加上规范区间索引逐节点计数；额度恰满可判，少一次即耗尽。
        let station = I::meters(2_000_000).hull(I::meters(59_000_000_000));
        let mut work = Work::new(SWEEP_WORK_LIMIT);
        assert!(matches!(
            permission(&rows, &permits, station, 1, &mut work),
            Ok(Permission::Allow)
        ));
        // 200 行逐行检查；两段规范区间上按方向定位各 2 次、按站位定位 1 次；读取命中区间 1 次。
        let used = work.used;
        assert_eq!(used, 200 + 2 + 2 + 1 + 1);
        assert!(matches!(
            permission(&rows, &permits, station, 1, &mut Work::new(used)),
            Ok(Permission::Allow)
        ));
        assert!(matches!(
            permission(&rows, &permits, station, 1, &mut Work::new(used - 1)),
            Err(Failure::WorkLimit)
        ));
    }

    #[test]
    fn reading_the_matched_permit_is_charged_to_the_work_limit() {
        // 一条单向允许规则只派生一段规范区间：逐行检查 1 次，三次单元素定位各 1 次，
        // 读取命中区间 1 次，共 5 次。
        let (rows, permits) = build(vec![rule("a", [0, 10_000], 1, 1, 1)]);
        assert_eq!(permits.len(), 1);
        let station = I::meters(2_000_000_000).hull(I::meters(8_000_000_000));
        assert!(matches!(
            permission(&rows, &permits, station, 1, &mut Work::new(5)),
            Ok(Permission::Allow)
        ));
        assert!(matches!(
            permission(&rows, &permits, station, 1, &mut Work::new(4)),
            Err(Failure::WorkLimit)
        ));
    }

    /// 与实现无关的必要条件：允许的窗口须落在原始允许并集的某个连续分量内，且离开该分量
    /// 两端至少各自锚点的误差，并不与方向相符的禁止行（按误差外扩）重叠。单位毫米。
    fn plausible(specs: &[(usize, [u64; 2], u32, u8, u8)], w: [u64; 2], direction: u8) -> bool {
        let applies = |d: u8| d & direction != 0;
        if specs.iter().any(|&(_, [lo, hi], err, d, e)| {
            e == 2 && applies(d) && w[1] + u64::from(err) >= lo && w[0] < hi + u64::from(err)
        }) {
            return false;
        }
        let mut allow: Vec<_> = specs
            .iter()
            .filter(|&&(_, _, _, d, e)| e == 1 && applies(d))
            .map(|&(_, st, err, _, _)| (st, err))
            .collect();
        allow.sort_by_key(|&(st, _)| st);
        let mut components: Vec<([u64; 2], [u32; 2])> = Vec::new();
        for ([lo, hi], err) in allow {
            match components.last_mut() {
                Some(([l, h], [el, e])) if lo <= *h => {
                    // 同一低端的多行取最小误差。
                    if lo == *l {
                        *el = (*el).min(err);
                    }
                    if hi > *h {
                        *h = hi;
                        *e = err;
                    } else if hi == *h {
                        *e = (*e).min(err);
                    }
                }
                _ => components.push(([lo, hi], [err, err])),
            }
        }
        components
            .iter()
            .any(|&([lo, hi], [el, eh])| w[0] >= lo + u64::from(el) && w[1] + u64::from(eh) < hi)
    }

    #[test]
    fn canonical_permits_extend_the_previous_judgement_and_ignore_storage_order() {
        // 小规模随机规则集：允许、禁止交错，锚点取自少量共同站位。
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let anchors_mm: [u64; 8] = [0, 1_000, 1_001, 1_002, 2_000, 3_000, 3_500, 4_000];
        // 端点取 100 毫米格点，以及各锚点和其前后 1 毫米。
        let mut ends: Vec<u64> = (0..=40).map(|i| i * 100).collect();
        for &a in &anchors_mm {
            ends.extend([a.saturating_sub(1), a, a + 1]);
        }
        ends.sort_unstable();
        ends.dedup();
        let windows: Vec<[u64; 2]> = ends
            .iter()
            .enumerate()
            .flat_map(|(i, &a)| ends[i..].iter().map(move |&b| [a, b]))
            .collect();
        let mut extended = 0;
        for _ in 0..2_000 {
            let count = 1 + next(5) as usize;
            let mut specs = Vec::new();
            for k in 0..count {
                let a = next(anchors_mm.len() as u64 - 1) as usize;
                let b = a + 1 + next((anchors_mm.len() - a - 1) as u64) as usize;
                let effect = if next(4) == 0 { 2 } else { 1 };
                let directions = [1, 2, 3][next(3) as usize];
                let error = next(2) as u32;
                specs.push((k, [anchors_mm[a], anchors_mm[b]], error, directions, effect));
            }
            let make = |order: &[usize]| {
                specs
                    .iter()
                    .map(|&(k, st, err, d, e)| rule(&format!("k{}", order[k]), st, err, d, e))
                    .collect::<Vec<_>>()
            };
            let identity: Vec<usize> = (0..count).collect();
            let reversed: Vec<usize> = (0..count).rev().collect();
            let (rows, permits) = build(make(&identity));
            let (rows_r, permits_r) = build(make(&reversed));
            for direction in [1, 2] {
                for &w in &windows {
                    let v = judge(&rows, &permits, w, direction);
                    assert_eq!(
                        v,
                        judge(&rows_r, &permits_r, w, direction),
                        "{specs:?} {w:?}"
                    );
                    if v == Verdict::Allow {
                        assert!(
                            plausible(&specs, w, direction),
                            "{specs:?} {w:?} {direction}"
                        );
                    }
                    let station = I::meters(w[0] * 1_000_000).hull(I::meters(w[1] * 1_000_000));
                    for order in [&rows, &rows_r] {
                        let old = previous(order, station, direction);
                        match old {
                            Verdict::Allow => assert_eq!(v, Verdict::Allow, "{specs:?} {w:?}"),
                            Verdict::Deny => assert_eq!(v, Verdict::Deny, "{specs:?} {w:?}"),
                            Verdict::Unknown => extended += usize::from(v == Verdict::Allow),
                        }
                    }
                }
            }
        }
        // 随机集合中确有原判定因键序未证、规范区间判允许的窗口。
        assert!(extended > 0);
    }
}
