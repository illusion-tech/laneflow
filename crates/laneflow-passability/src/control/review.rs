//! 只接受排除原因和位置，不接受搜索器缩过的可达域、分支表或已查标志。
use super::{
    ActiveBody, Chain, Domain, Exclusion, ExclusionResult, Failure, MAX_SCHEDULES,
    MeasurementBudget, MotionReport, SEARCH_DEPTH, SharedNetworkRevision, TrackOutcome, Trial,
    Verdict, reach,
};

pub(super) fn verify(
    net: &SharedNetworkRevision,
    trial: &Trial<'_>,
    active: ActiveBody<'_>,
    reference: &MotionReport<'_>,
    claims: &[Option<Exclusion>; MAX_SCHEDULES],
    budget: &mut MeasurementBudget<'_>,
) -> Result<bool, Failure> {
    let length = trial.track.trace.length_mm();
    let continuous = matches!(reference.geometry.tracks.outcome, TrackOutcome::Covered(_));
    let (required, rest) = claims.split_at(active.schedules());
    if rest.iter().any(Option::is_some) {
        return Ok(false);
    }
    for (index, claim) in required.iter().copied().enumerate() {
        budget.charge()?;
        let Some(claim) = claim else {
            return Ok(false);
        };
        let mut chain = Chain::new(active, index, length);
        let reason = chain.propagate(active, net, trial, reference, budget)?;
        if let Some(reason) = reason {
            if reason != claim || length == 0 || !continuous {
                return Ok(false);
            }
            continue;
        }
        if length > 0 && !continuous && claim != Exclusion::SoleReference {
            return Ok(false);
        }
        let checked = match claim {
            Exclusion::Boundary { .. } | Exclusion::Rate { .. } => false,
            Exclusion::SoleReference => {
                chain.only_zero(active) && reference.verdict == Verdict::Fail
            }
            Exclusion::Domain { knot, leaves } => {
                let k = usize::from(knot);
                k < chain.len
                    && matches!(
                        reach::exclude(net,trial,chain.ends[k],chain.outer[k],chain.plan,budget)?,
                        ExclusionResult::All(n) if n==leaves && n>0
                    )
            }
            Exclusion::Disconnected { leaves } => verify_tree(net, trial, chain, leaves, budget)?,
        };
        if !checked {
            return Ok(false);
        }
    }
    Ok(true)
}

// 依次重建按规则切开的两个闭子域。这里只复查必要条件，从不试探运动或按试探结果剪枝。
fn verify_tree(
    net: &SharedNetworkRevision,
    trial: &Trial<'_>,
    root: Chain,
    expected: u32,
    budget: &mut MeasurementBudget<'_>,
) -> Result<bool, Failure> {
    let mut stack: super::Branches = [(root, 0); SEARCH_DEPTH + 1];
    let mut pending = 1;
    let mut leaves = 0;
    while pending > 0 {
        budget.charge()?;
        pending -= 1;
        let (mut parent, depth) = stack[pending];
        if parent.tighten(budget)?.is_some() || parent.impossible_at_knot(net, trial, budget)? {
            leaves += 1;
            if leaves > expected {
                return Ok(false);
            }
            continue;
        }
        if depth >= SEARCH_DEPTH {
            return Ok(false);
        }
        let Some([low, high]) = parent.split(trial.body, budget)? else {
            return Ok(false);
        };
        let n = parent.len;
        if !partition(
            &parent.outer[..n],
            &low.outer[..n],
            &high.outer[..n],
            budget,
        )? {
            return Ok(false);
        }
        // 子域仅能收窄一个分量，速率上界、时刻和模式继承自已复核的父域。
        parent.outer = high.outer;
        stack[pending] = (parent, depth + 1);
        parent.outer = low.outer;
        stack[pending + 1] = (parent, depth + 1);
        pending += 2;
    }
    Ok(leaves == expected && leaves > 0)
}

fn partition(
    parent: &[Domain],
    low: &[Domain],
    high: &[Domain],
    budget: &mut MeasurementBudget<'_>,
) -> Result<bool, Failure> {
    if parent.len() != low.len() || parent.len() != high.len() {
        return Ok(false);
    }
    let mut split = false;
    for ((&p, &a), &b) in parent.iter().zip(low).zip(high) {
        for ((range, left), right) in p.into_iter().zip(a).zip(b) {
            budget.charge()?;
            if range == left && range == right {
                continue;
            }
            if split
                || left[0] != range[0]
                || right[1] != range[1]
                || left[1] != right[0]
                || !(range[0] < left[1] && left[1] < range[1])
            {
                return Ok(false);
            }
            split = true;
        }
    }
    Ok(split)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cancellation;
    #[test]
    fn both_subdomains_must_cover_the_same_parent_without_cutting_another_axis() {
        let stop = Cancellation::default();
        let mut budget = MeasurementBudget::new(100, &stop);
        let parent = [[[0., 1.]; 3]; 2];
        let mut left = parent;
        let mut right = parent;
        left[1][2][1] = 0.5;
        right[1][2][0] = 0.5;
        assert!(partition(&parent, &left, &right, &mut budget).unwrap());
        assert!(!partition(&parent, &left, &right[..1], &mut budget).unwrap());
        assert!(!partition(&parent, &left, &left, &mut budget).unwrap());
        right[1][2][0] = 0.5_f64.next_up();
        assert!(!partition(&parent, &left, &right, &mut budget).unwrap());
        right[1][2][0] = 0.5;
        right[0][0][0] = 0.4;
        left[0][0][1] = 0.4;
        assert!(!partition(&parent, &left, &right, &mut budget).unwrap());
    }
}
