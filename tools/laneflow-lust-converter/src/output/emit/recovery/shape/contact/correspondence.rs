//! 发布域的两个投影端点必须落在同一来源区间内。严格递增使内部点也满足包含。
use super::*;
use crate::output::report::ContactMap;

struct Bound {
    at: f64,
    low: f64,
    high: f64,
}

#[derive(Default)]
pub(super) struct Limits {
    bounds: Vec<Bound>,
    needs_map: bool,
}

pub(super) fn radial_coverage(area: &SingleContact, axis: usize) -> bool {
    area.radial && (area.source[axis] == [0., 1.]) == (area.published[axis] == [0., 1.])
}

impl Limits {
    pub(super) fn add(&mut self, area: &SingleContact, axis: usize) {
        let source = area.source[axis];
        let published = area.published[axis];
        if radial_coverage(area, axis) {
            return;
        }
        let [low, high] = source;
        // 两边几何完全一致时恒等对应总是有效。若第三条车道要求改变对应，
        // fit 仍须同时满足来源内界与读回外界。
        self.needs_map |= !area.unchanged && (published[0] < low || published[1] > high);
        self.bounds
            .extend(published.map(|at| Bound { at, low, high }));
    }

    pub(super) fn needs_map(&self) -> bool {
        self.needs_map
    }

    pub(super) fn fit(self, trace: &Trace) -> Checked<ContactMap> {
        if trace.external_length_m.is_some() {
            return Err(Rejection::NewOverlap);
        }
        let mut bounds = self.bounds;
        bounds.extend([0., 1.].map(|at| Bound {
            at,
            low: at,
            high: at,
        }));
        bounds.sort_by(|a, b| a.at.total_cmp(&b.at));
        bounds.dedup_by(|b, a| {
            if a.at != b.at {
                return false;
            }
            a.low = a.low.max(b.low);
            a.high = a.high.min(b.high);
            true
        });
        // 同站位取交集。向前收紧下界，向后收紧上界，再逐点取最接近原分数的值。
        for i in 1..bounds.len() {
            bounds[i].low = bounds[i].low.max(bounds[i - 1].low.next_up());
        }
        for i in (1..bounds.len()).rev() {
            bounds[i - 1].high = bounds[i - 1].high.min(bounds[i].high.next_down());
        }
        let mut knots = Vec::with_capacity(bounds.len());
        for b in bounds {
            if b.low > b.high {
                return Err(Rejection::NewOverlap);
            }
            knots.push([b.at.clamp(b.low, b.high), b.at]);
        }
        let deviation = source_shape::measure(&trace.source, &trace.published, &knots)
            .map_err(|_| Rejection::Unproven)?;
        if deviation.upper_m > source_shape::MAX_DEVIATION_M {
            return Err(Rejection::Unproven);
        }
        Ok(ContactMap {
            knots,
            upper_m: deviation.upper_m,
            source_fraction: deviation.source_fraction,
            candidate_fraction: deviation.candidate_fraction,
        })
    }
}
