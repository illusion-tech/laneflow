//! 修订号和清单位置由两侧分别绑定。仅比较内容时，不能用浮点数值相等代替逐位相等。
use crate::{
    Cancellation, Coupling, Domain, Error, FullNetwork, Modes, Strategy, Trial, Via, scope::check,
};
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{BodyEnvelope, RearAxleTrace},
};

fn bits<const N: usize>(v: [f64; N]) -> [u64; N] {
    v.map(f64::to_bits)
}
fn domain(v: Domain) -> [[u64; 2]; 3] {
    v.map(bits)
}
fn body(v: BodyEnvelope) -> [u64; 5] {
    bits([
        v.rear_overhang_m,
        v.front_from_rear_m,
        v.half_width_m,
        v.heights_m[0],
        v.heights_m[1],
    ])
}
fn trace(a: RearAxleTrace, b: RearAxleTrace) -> bool {
    match (a, b) {
        (RearAxleTrace::Line(x), RearAxleTrace::Line(y)) => {
            x.length_mm == y.length_mm
                && bits(x.start_xz_m) == bits(y.start_xz_m)
                && bits(x.heading_xz) == bits(y.heading_xz)
        }
        (RearAxleTrace::Corridor(x), RearAxleTrace::Corridor(y)) => {
            x.stations_mm == y.stations_mm
                && bits(x.from_m) == bits(y.from_m)
                && bits(x.to_m) == bits(y.to_m)
        }
        _ => false,
    }
}

fn strategy(a: Strategy<'_>, b: Strategy<'_>, stop: &Cancellation) -> Result<bool, Error> {
    let (x, y) = match (a, b) {
        (Strategy::FixedReference, Strategy::FixedReference) => return Ok(true),
        (Strategy::VariableBody(x), Strategy::VariableBody(y)) => (x, y),
        _ => return Ok(false),
    };
    if (x.source, x.model, x.load) != (y.source, y.model, y.load)
        || bits(x.speed_m_s) != bits(y.speed_m_s)
        || bits(x.rates) != bits(y.rates)
        || domain(x.domain) != domain(y.domain)
        || domain(x.entry) != domain(y.entry)
        || domain(x.exit) != domain(y.exit)
        || x.protected.map(body) != y.protected.map(body)
    {
        return Ok(false);
    }
    match (x.modes, y.modes) {
        (Modes::Single, Modes::Single) => Ok(true),
        (Modes::Alternatives(xs), Modes::Alternatives(ys)) if xs.len() == ys.len() => {
            for (a, b) in xs.iter().zip(ys) {
                check(stop)?;
                if a.id != b.id || a.phases.len() != b.phases.len() {
                    return Ok(false);
                }
                for (c, d) in a.phases.iter().zip(b.phases) {
                    if c.end_mm != d.end_mm || domain(c.domain) != domain(d.domain) {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn fixed(t: &Trial<'_>) -> [u64; 8] {
    let a = t.track.axles;
    let s = t.steering;
    let Coupling::IndependentAxles { front_m, rear_m } = t.coupling;
    bits([
        a.wheelbase_m,
        a.half_track_m,
        a.reference_height_m,
        s.max_angle_rad,
        s.max_rate_rad_s,
        s.speed_m_s,
        front_m,
        rear_m,
    ])
}

fn same_trial(a: &Trial<'_>, b: &Trial<'_>, stop: &Cancellation) -> Result<bool, Error> {
    let (p, q) = (a.track, b.track);
    let space = |t: &Trial<'_>| {
        t.surroundings
            .map(|v| (v.source, v.frame, domain(v.interior_m)))
    };
    let wheels = |t: &Trial<'_>| {
        t.wheels
            .map(|v| bits([v.zero_m[0], v.zero_m[1], v.compression_m, v.droop_m]))
    };
    if a.key != b.key
        || a.basis != b.basis
        || a.source != b.source
        || a.limits != b.limits
        || p.corridor != q.corridor
        || p.frame != q.frame
        || p.station_window_mm != q.station_window_mm
        || !trace(p.trace, q.trace)
        || fixed(a) != fixed(b)
        || p.traversable_lanes.len() != q.traversable_lanes.len()
        || body(a.body) != body(b.body)
        || domain(a.underside_m) != domain(b.underside_m)
        || wheels(a) != wheels(b)
        || space(a) != space(b)
    {
        return Ok(false);
    }
    for (u, v) in p.traversable_lanes.iter().zip(q.traversable_lanes) {
        check(stop)?;
        if u != v {
            return Ok(false);
        }
    }
    strategy(a.strategy, b.strategy, stop)
}

pub(super) struct Item<'a> {
    pub network: &'a SharedNetworkRevision,
    pub plan: &'a FullNetwork<'a>,
    pub index: usize,
}

pub(super) fn same(a: Item<'_>, b: Item<'_>, stop: &Cancellation) -> Result<bool, Error> {
    let (x, y) = (&a.plan.trials[a.index], &b.plan.trials[b.index]);
    if !same_trial(x, y, stop)? {
        return Ok(false);
    }
    let (u, v) = (
        a.plan.journeys[a.index].visits,
        b.plan.journeys[b.index].visits,
    );
    if u.len() != v.len() {
        return Ok(false);
    }
    let (left, right) = (a.network.identity(), b.network.identity());
    for (p, q) in u.iter().zip(v) {
        check(stop)?;
        if p != q
            || left.stable_id(p.edge) != right.stable_id(q.edge)
            || a.network.station_mapping().edge_stations_mm(p.edge)
                != b.network.station_mapping().edge_stations_mm(q.edge)
        {
            return Ok(false);
        }
        if let Some(Via::Maneuver { path, .. }) = p.incoming
            && left.stable_id(path) != right.stable_id(path)
        {
            return Ok(false);
        }
    }
    Ok(true)
}
