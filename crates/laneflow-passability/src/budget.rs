//! 清单、报告和求证工作按请求累计。整份报告与每工况的待处理栈分别限额。
use crate::{Error, Limits, MotionReport, ReportLimit, Trial, TrialReport, WindowStep};

/// 预检拒绝的维度。单工况执行中耗尽的额度另见工况报告。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    Trials,
    Work,
    Rows,
    Bytes,
    Scratch,
}

impl std::fmt::Display for Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Trials => "工况数",
            Self::Work => "求证工作量",
            Self::Rows => "清单与报告行数",
            Self::Bytes => "清单与报告字节数",
            Self::Scratch => "暂存字节数",
        })
    }
}

/// 一次请求的总限额，默认使用 [Self::MAX]。预检也用此类型返回逻辑预留量。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestLimits {
    /// 包括筛选前的全部工况。
    pub trials: usize,
    /// 所有选中工况的工作额度之和。
    pub work: u64,
    /// 包括公共清单和全部工况报告。
    pub rows: u64,
    /// 包括所有变长字段预留，单位为字节。
    pub bytes: u64,
    /// 请求内同时使用的逻辑暂存字节。预检时只需能容纳最大的单工况。
    pub scratch_bytes: u32,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self::MAX
    }
}

impl RequestLimits {
    const ZERO: Self = Self {
        trials: 0,
        work: 0,
        rows: 0,
        bytes: 0,
        scratch_bytes: 0,
    };

    /// 调用方可逐项调低。显式指定上限可避免把零误作不限。
    pub const MAX: Self = Self {
        trials: 65_536,
        work: 1_073_741_824,
        rows: 4_194_304,
        bytes: 512 << 20,
        scratch_bytes: 64 << 20,
    };

    fn check(&self, used: Self) -> Result<(), Error> {
        if used.trials > self.trials {
            Err(Error::Budget(Resource::Trials))
        } else if used.work > self.work {
            Err(Error::Budget(Resource::Work))
        } else if used.rows > self.rows {
            Err(Error::Budget(Resource::Rows))
        } else if used.bytes > self.bytes {
            Err(Error::Budget(Resource::Bytes))
        } else if used.scratch_bytes > self.scratch_bytes {
            Err(Error::Budget(Resource::Scratch))
        } else {
            Ok(())
        }
    }
}

// 固定格式的一条运动包含轮迹、扫过、诊断和十三项余量。状态行单独保留。
const MOTION_ROWS: u32 = 16;
const MOTION_BYTES: u32 = 4_096;
const STATUS_BYTES: u32 = 512;
const _: () = assert!(size_of::<MotionReport<'_>>() <= MOTION_BYTES as usize);
const _: () = assert!(size_of::<TrialReport>() <= STATUS_BYTES as usize);
// 即使需要两条运动，每条也至少能容纳一个主体窗。
const _: () = assert!(2 * (MOTION_ROWS + 1) < Limits::MAX.rows);
const _: () = assert!(
    STATUS_BYTES + 2 * (MOTION_BYTES + size_of::<WindowStep<'_>>() as u32) <= Limits::MAX.bytes
);

#[derive(Clone, Copy)]
pub(crate) struct Reservation {
    pub limits: RequestLimits,
    pub used: RequestLimits,
}

impl Default for Reservation {
    fn default() -> Self {
        Self {
            limits: RequestLimits::MAX,
            used: RequestLimits::ZERO,
        }
    }
}

impl Reservation {
    pub fn new(limits: RequestLimits, trials: usize) -> Result<Self, Error> {
        RequestLimits::MAX.check(limits)?;
        let used = RequestLimits {
            trials,
            ..RequestLimits::ZERO
        };
        limits.check(used)?;
        Ok(Self { limits, used })
    }

    pub fn public<T>(&mut self, count: usize) -> Result<(), Error> {
        let bytes = count
            .checked_mul(size_of::<T>())
            .ok_or(Error::Budget(Resource::Bytes))?;
        self.add(count as u64, bytes as u64)
    }

    pub fn add(&mut self, rows: u64, bytes: u64) -> Result<(), Error> {
        self.used.rows = self
            .used
            .rows
            .checked_add(rows)
            .ok_or(Error::Budget(Resource::Rows))?;
        self.used.bytes = self
            .used
            .bytes
            .checked_add(bytes)
            .ok_or(Error::Budget(Resource::Bytes))?;
        self.limits.check(self.used)
    }

    pub fn validate(limits: Limits, lanes: usize) -> Result<(), Error> {
        if limits.work > Limits::MAX.work {
            return Err(Error::Budget(Resource::Work));
        }
        if !(1..=Limits::MAX.rows).contains(&limits.rows) || lanes as u64 > RequestLimits::MAX.rows
        {
            return Err(Error::Budget(Resource::Rows));
        }
        if !(STATUS_BYTES..=Limits::MAX.bytes).contains(&limits.bytes) {
            return Err(Error::Budget(Resource::Bytes));
        }
        if limits.scratch_bytes > Limits::MAX.scratch_bytes {
            return Err(Error::Budget(Resource::Scratch));
        }
        Ok(())
    }

    pub fn reserve(&mut self, limits: Limits, lanes: usize) -> Result<(), Error> {
        Self::validate(limits, lanes)?;
        self.used.work = self
            .used
            .work
            .checked_add(u64::from(limits.work))
            .ok_or(Error::Budget(Resource::Work))?;
        self.used.scratch_bytes = self.used.scratch_bytes.max(limits.scratch_bytes);
        // 每条车道按 8 字节保守预留。validate 已限制车道数量。
        self.add(
            1 + lanes as u64 + u64::from(limits.rows),
            size_of::<Trial<'_>>() as u64 + 8 * lanes as u64 + u64::from(limits.bytes),
        )
    }
}

fn motion_count(t: &Trial<'_>) -> u32 {
    1 + u32::from(matches!(t.strategy, crate::Strategy::VariableBody(_)))
}

/// 每条运动须同时写下 n 个主体窗和 n - 1 个切口。按产品上限统一规划，
/// 调低调用额度只能使交付受限，不能改变运动或切口位置。
pub(crate) fn main_window_capacity(t: &Trial<'_>) -> u64 {
    let motions = motion_count(t);
    let rows = Limits::MAX.rows - 1 - motions * MOTION_ROWS;
    let bytes = Limits::MAX.bytes - STATUS_BYTES - motions * MOTION_BYTES;
    let steps = rows.min(bytes / size_of::<WindowStep<'_>>() as u32) / motions;
    u64::from(steps.div_ceil(2))
}

pub(crate) fn motion_capacity(t: &Trial<'_>) -> usize {
    if t.limits.scratch_bytes < t.strategy.scratch_bytes() {
        return 0;
    }
    motion_count(t)
        .min((t.limits.rows - 1) / MOTION_ROWS)
        .min((t.limits.bytes - STATUS_BYTES) / MOTION_BYTES) as usize
}

pub(crate) fn detail_limit(limits: Limits, count: u32, windows: u64) -> Option<ReportLimit> {
    let rows = 1 + u64::from(count) * u64::from(MOTION_ROWS);
    let bytes = u64::from(STATUS_BYTES) + u64::from(count) * u64::from(MOTION_BYTES);
    if rows > u64::from(limits.rows) || windows > u64::from(limits.rows) - rows {
        Some(ReportLimit::Rows)
    } else if bytes + windows * size_of::<WindowStep<'_>>() as u64 > u64::from(limits.bytes) {
        Some(ReportLimit::Bytes)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_reserved_for_the_whole_request_before_measurement() {
        let reserve = |n: usize, work: u32| {
            let mut reservation = Reservation::new(RequestLimits::MAX, n)?;
            for _ in 0..n {
                reservation.reserve(
                    Limits {
                        work,
                        ..Limits::MAX
                    },
                    1,
                )?;
            }
            Ok::<_, Error>(reservation.used.work)
        };
        assert_eq!(
            reserve(1_024, Limits::MAX.work),
            Ok(RequestLimits::MAX.work)
        );
        assert_eq!(
            reserve(1_025, Limits::MAX.work),
            Err(Error::Budget(Resource::Work))
        );
        assert_eq!(reserve(5_400, 198_841), Ok(1_073_741_400));
        assert_eq!(reserve(5_400, 198_842), Err(Error::Budget(Resource::Work)));
    }

    #[test]
    fn status_minimum_and_each_hard_limit_are_checked_independently() {
        let minimum = Limits {
            work: 0,
            rows: 1,
            bytes: 512,
            scratch_bytes: 0,
        };
        assert_eq!(Reservation::validate(minimum, 1), Ok(()));
        let max = Limits::MAX;
        for (limits, resource) in [
            (Limits { rows: 0, ..minimum }, Resource::Rows),
            (
                Limits {
                    bytes: 511,
                    ..minimum
                },
                Resource::Bytes,
            ),
            (
                Limits {
                    rows: max.rows + 1,
                    ..max
                },
                Resource::Rows,
            ),
            (
                Limits {
                    bytes: max.bytes + 1,
                    ..max
                },
                Resource::Bytes,
            ),
            (
                Limits {
                    work: max.work + 1,
                    ..max
                },
                Resource::Work,
            ),
            (
                Limits {
                    scratch_bytes: max.scratch_bytes + 1,
                    ..max
                },
                Resource::Scratch,
            ),
        ] {
            assert_eq!(
                Reservation::validate(limits, 1),
                Err(Error::Budget(resource))
            );
        }
        let max = RequestLimits::MAX;
        assert!(Reservation::new(max, max.trials).is_ok());
        assert!(matches!(
            Reservation::new(max, max.trials + 1),
            Err(Error::Budget(Resource::Trials))
        ));
        for (limits, resource) in [
            (
                RequestLimits {
                    trials: max.trials + 1,
                    ..max
                },
                Resource::Trials,
            ),
            (
                RequestLimits {
                    rows: max.rows + 1,
                    ..max
                },
                Resource::Rows,
            ),
            (
                RequestLimits {
                    bytes: max.bytes + 1,
                    ..max
                },
                Resource::Bytes,
            ),
            (
                RequestLimits {
                    work: max.work + 1,
                    ..max
                },
                Resource::Work,
            ),
            (
                RequestLimits {
                    scratch_bytes: max.scratch_bytes + 1,
                    ..max
                },
                Resource::Scratch,
            ),
        ] {
            assert!(matches!(Reservation::new(limits, 1), Err(Error::Budget(d)) if d == resource));
        }
    }

    #[test]
    fn manifest_and_report_do_not_wrap_or_borrow_from_another_dimension() {
        let mut r = Reservation::default();
        r.reserve(Limits::MAX, 1).unwrap();
        r.add(
            RequestLimits::MAX.rows - r.used.rows,
            RequestLimits::MAX.bytes - r.used.bytes,
        )
        .unwrap();
        for delta in [1, u64::MAX] {
            let mut copy = r;
            assert_eq!(copy.add(delta, 0), Err(Error::Budget(Resource::Rows)));
            let mut copy = r;
            assert_eq!(copy.add(0, delta), Err(Error::Budget(Resource::Bytes)));
        }
        assert_eq!(
            Reservation::default().public::<u64>(usize::MAX),
            Err(Error::Budget(Resource::Bytes))
        );
        assert_eq!(
            Reservation::default().reserve(Limits::MAX, usize::MAX),
            Err(Error::Budget(Resource::Rows))
        );
        assert_eq!(
            detail_limit(Limits::MAX, u32::MAX, 0),
            Some(ReportLimit::Rows)
        );
        assert_eq!(
            detail_limit(Limits::MAX, 1, u64::MAX),
            Some(ReportLimit::Rows)
        );
    }
}
