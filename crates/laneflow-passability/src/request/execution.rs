//! 按清单顺序分配不相交的区间。每个执行组一次只处理一个工况，按最大单项保留暂存。
//! 各组直接写最终的证据存储，合并时只需把组内下标换成全局下标。
use std::{num::NonZeroUsize, thread};

use super::{Prepared, Report, Request, run, status};
use crate::{
    Action, Cancellation, Error, Execution, Limits, MotionReport, RequestLimits, Trial,
    TrialReport,
    budget::{Reservation, motion_capacity},
    reuse,
    scope::{Catalog, check, storage},
};
use laneflow_static_network::SharedNetworkRevision;

const MAX_WORKERS: usize = (RequestLimits::MAX.scratch_bytes / Limits::MAX.scratch_bytes) as usize;

#[derive(Debug)]
pub(super) struct Group<'a> {
    len: usize,
    pub start: usize,
    pub motions: Vec<MotionReport<'a>>,
}

// 预留分组索引和归并时的线程句柄。即使改用串行，同一清单的公共额度也不变。
pub(super) fn reserve_groups(reservation: &mut Reservation, count: usize) -> Result<(), Error> {
    let groups = count.min(MAX_WORKERS);
    reservation.public::<Group<'_>>(groups)?;
    reservation.public::<thread::ScopedJoinHandle<'_, Result<(), Error>>>(groups.saturating_sub(1))
}

#[derive(Clone, Copy)]
struct Inputs<'a, 'b> {
    network: &'a SharedNetworkRevision,
    trials: &'a [Trial<'a>],
    catalog: &'b Catalog,
    previous: Option<&'b Report<'b>>,
    stop: &'b Cancellation,
}

impl<'a> Inputs<'a, '_> {
    fn solve(
        self,
        items: &mut [Execution],
        rows: &mut [TrialReport],
        group: &mut Group<'a>,
    ) -> Result<(), Error> {
        check(self.stop)?;
        for (item, row) in items.iter_mut().zip(rows) {
            check(self.stop)?;
            if let Action::Reused { previous } = item.action {
                let old = self.previous.ok_or(Error::WrongBaseline)?;
                item.foreign_obstacle = old.execution[previous].foreign_obstacle;
                *row = old.entries[previous];
                row.start = group.motions.len();
                for motion in old.motions(previous).ok_or(Error::WrongBaseline)? {
                    check(self.stop)?;
                    group
                        .motions
                        .push(reuse::copy_motion(self.network, motion, self.stop)?);
                }
            } else {
                *row = run(
                    self.network,
                    self.catalog,
                    item,
                    self.trials[item.input_index],
                    *row,
                    self.stop,
                    &mut group.motions,
                )?;
                if row.unbound_visit.is_some() && row.selected == crate::Verdict::Pass {
                    row.selected = crate::Verdict::Unproven;
                }
                item.executed_work = row.work;
            }
        }
        check(self.stop)
    }
}

pub(super) fn execute<'a>(
    prepared: Prepared<'a, '_>,
    source: reuse::Source<'_>,
    workers: NonZeroUsize,
) -> Result<Report<'a>, Error> {
    let Prepared {
        mut report,
        bindings,
        stop,
    } = prepared;
    check(stop)?;
    let trials = match report.request {
        Request::Disabled => return Ok(report),
        Request::Trials(t) => t,
        Request::Full(plan) => plan.trials,
        Request::Selected(filter) => filter.plan.trials,
    };
    let previous = reuse::prepare(&mut report, source, &bindings, stop)?;
    let inputs = Inputs {
        network: report.network,
        catalog: &report.catalog,
        trials,
        previous,
        stop,
    };
    let count = report.execution.len();
    let largest = report.reserved.used.scratch_bytes;
    let slots = report
        .reserved
        .limits
        .scratch_bytes
        .checked_div(largest)
        .unwrap_or(1);
    let groups = workers
        .get()
        .min(MAX_WORKERS)
        .min(slots as usize)
        .min(count);
    // 预检保证至少有一份暂存。零暂存只能交付状态行。
    report.reserved.used.scratch_bytes = largest * groups as u32;
    report.entries = storage(count)?;
    report.evidence = storage(groups)?;
    let mut begin = 0;
    for left in (1..=groups).rev() {
        let end = begin + (count - begin).div_ceil(left);
        let mut capacity = 0;
        for item in &report.execution[begin..end] {
            check(stop)?;
            let trial = &trials[item.input_index];
            let mut row = status(trial);
            if let Some(binding) = bindings.get(item.input_index) {
                row.unbound_visit = binding.unbound;
                row.surface_issue = binding.surface;
            }
            if row.surface_issue.is_none() {
                capacity += motion_capacity(trial);
            }
            report.entries.push(row);
        }
        report.evidence.push(Group {
            len: end - begin,
            start: 0,
            motions: storage(capacity)?,
        });
        begin = end;
    }
    drop(bindings);
    if groups == 1 {
        inputs.solve(
            &mut report.execution,
            &mut report.entries,
            &mut report.evidence[0],
        )?;
        return Ok(report);
    }
    thread::scope(|scope| {
        let mut handles = storage(groups - 1)?;
        let mut items = report.execution.as_mut_slice();
        let mut rows = report.entries.as_mut_slice();
        let mut result = Ok(());
        for (i, group) in report.evidence.iter_mut().enumerate() {
            let n = group.len;
            let (work, rest) = items.split_at_mut(n);
            items = rest;
            let (output, rest) = rows.split_at_mut(n);
            rows = rest;
            if i + 1 == groups {
                result = inputs.solve(work, output, group);
            } else {
                match thread::Builder::new()
                    .spawn_scoped(scope, move || inputs.solve(work, output, group))
                {
                    Ok(task) => handles.push(task),
                    Err(_) => {
                        result = Err(Error::Worker);
                        break;
                    }
                }
            }
        }
        // 所有已启动的线程均须结束。发生多个错误时按清单顺序返回首个。
        for handle in handles.into_iter().rev() {
            result = handle.join().unwrap_or(Err(Error::Worker)).and(result);
        }
        result
    })?;

    let mut offset = 0;
    let mut rows = report.entries.as_mut_slice();
    for group in &mut report.evidence {
        group.start = offset;
        let (chunk, rest) = rows.split_at_mut(group.len);
        rows = rest;
        for row in chunk {
            check(stop)?;
            row.start += offset;
        }
        offset += group.motions.len();
    }
    check(stop)?;
    Ok(report)
}
