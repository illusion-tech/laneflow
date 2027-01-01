use super::*;
use laneflow_static_contract::{ConflictZoneOrdinal, ParticipantStreamOrdinal};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[derive(Default, Clone, Copy)]
pub(super) struct Probe {
    pub(super) full_part: Option<usize>,
    pub(super) drop_part: Option<usize>,
    pub(super) drop_count: Option<usize>,
    pub(super) drop_fill: Option<usize>,
    limit: Option<usize>,
    requests: usize,
    exact: usize,
    fail_required: bool,
    check: Option<(usize, usize, usize)>,
}

thread_local! {pub(super) static PROBE:Cell<Probe>=Cell::default();}
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.set(Probe::default());
    }
}

impl Probe {
    pub(super) fn reject_growth(
        mut self,
        len: usize,
        capacity: usize,
        additional: usize,
        exact: bool,
    ) -> bool {
        self.requests += 1;
        self.exact += usize::from(exact);
        PROBE.set(self);
        let goal = len.saturating_add(additional);
        let request = if exact {
            goal
        } else {
            goal.max(capacity.saturating_mul(2)).max(4)
        };
        self.limit.is_some_and(|limit| request > limit)
    }
}
pub(super) fn required(len: usize, n: usize, capacity: usize) -> Result<(), StepError> {
    let mut p = PROBE.get();
    assert!(n > capacity);
    p.check = Some((len, n, capacity));
    PROBE.set(p);
    if p.fail_required { Err(FULL) } else { Ok(()) }
}

fn addr(i: u32) -> Address {
    Address::new(
        ConflictZoneOrdinal::from_raw(0),
        ParticipantStreamOrdinal::from_raw(0),
        i,
    )
}
const ERROR: u32 = u32::MAX;
struct Rows {
    rows: &'static [&'static [u32]],
    visits: AtomicUsize,
    replacement: Option<&'static [u32]>,
}
impl Rows {
    fn new(rows: &'static [&'static [u32]]) -> Self {
        Self {
            rows,
            visits: AtomicUsize::new(0),
            replacement: None,
        }
    }
}
impl Source for Rows {
    fn visit<E: From<ConflictInvariant>>(
        &self,
        i: usize,
        emit: &mut impl FnMut(Address) -> Result<(), E>,
    ) -> Result<(), E> {
        let pass = self.visits.fetch_add(1, Relaxed) / self.rows.len();
        let row = if pass == 0 {
            self.rows[i]
        } else {
            self.replacement.unwrap_or(self.rows[i])
        };
        for &v in row {
            if v == ERROR {
                return Err(ConflictInvariant.into());
            }
            emit(addr(v))?;
        }
        Ok(())
    }
}
const POOL: &ExecutionResources = &ExecutionResources::Caller;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Path {
    Serial,
    Single,
    Counted,
}
const PATHS: [Path; 3] = [Path::Serial, Path::Single, Path::Counted];
impl Path {
    fn run(self, source: &Rows, out: &mut Vec<Address>) -> Result<(), StepError> {
        assert!(out.is_empty());
        let n = source.rows.len();
        let result = match self {
            Self::Serial => serial(source, n, out),
            Self::Single => {
                let mut slots = Vec::new();
                slots.resize_with(n, TargetPart::default);
                single(POOL, source, n, 1, &mut slots, out).and_then(|complete| {
                    if complete {
                        Ok(())
                    } else {
                        counted(POOL, source, n, 1, out)
                    }
                })
            }
            Self::Counted => counted(POOL, source, n, 1, out),
        };
        finish(out, result)
    }
}

#[test]
fn batch_counts_duplicates_before_dedup_and_retries_only_missing_positions() {
    let _reset = Reset;
    for path in PATHS {
        // 段间空行，最后一车在同一重复地址之后继续发出新地址。
        for (cap, limit) in [(4, 5), (4, 4), (5, 5)] {
            let rows = Rows::new(&[&[3, 2], &[], &[2, 2, 1]]);
            let mut out = Vec::with_capacity(cap);
            PROBE.set(Probe {
                limit: Some(limit),
                ..Probe::default()
            });
            let result = path.run(&rows, &mut out);
            let p = PROBE.get();
            let growth = cap == 4;
            assert_eq!(
                p.check,
                growth.then_some((if path == Path::Serial { 4 } else { 0 }, 5, 4))
            );
            assert_eq!((p.requests, p.exact), if growth { (2, 1) } else { (0, 0) });
            let second = limit == 5 && (path == Path::Counted || path == Path::Serial && growth);
            assert_eq!(rows.visits.load(Relaxed), if second { 6 } else { 3 });
            if limit == 4 {
                assert_eq!(result, Err(FULL));
                assert!(out.is_empty());
                PROBE.set(Probe::default());
                path.run(&rows, &mut out).unwrap();
            } else {
                result.unwrap();
            }
            assert_eq!(out, [addr(1), addr(2), addr(3)]);
            out.clear();
            PROBE.set(Probe {
                limit: Some(0),
                fail_required: true,
                ..Probe::default()
            });
            path.run(&Rows::new(&[&[], &[], &[]]), &mut out).unwrap();
            assert!(out.is_empty());
            assert_eq!(PROBE.get().requests, 0);
        }
    }
}

#[test]
fn later_walk_failure_beats_growth_even_in_the_same_vehicle() {
    let _reset = Reset;
    for path in PATHS {
        for limit in [4, 8] {
            let mut out = Vec::with_capacity(4);
            PROBE.set(Probe {
                limit: Some(limit),
                fail_required: true,
                ..Probe::default()
            });
            let rows = Rows::new(&[&[2, 3], &[1, 3, 2, ERROR]]);
            assert_eq!(path.run(&rows, &mut out), Err(INVALID));
            assert!(out.is_empty());
            assert_eq!(PROBE.get().requests, usize::from(path == Path::Serial));
            assert_eq!(PROBE.get().check, None);
            assert_eq!(out.capacity() > 4, path == Path::Serial && limit == 8);
        }
        PROBE.set(Probe {
            limit: Some(4),
            fail_required: true,
            ..Probe::default()
        });
        let mut out = Vec::with_capacity(4);
        assert_eq!(
            path.run(&Rows::new(&[&[2, 3], &[1, 3, 2]]), &mut out),
            Err(FULL)
        );
        assert!(PROBE.get().check.is_some());
        assert_eq!(PROBE.get().exact, 0);
        assert!(out.is_empty());
    }
}

#[test]
fn private_failure_recounts_and_missing_parts_cannot_reuse_old_delivery() {
    let _reset = Reset;
    let mut out = Vec::new();
    let rows = Rows::new(&[&[2, 1], &[], &[3]]);
    PROBE.set(Probe {
        full_part: Some(0),
        ..Probe::default()
    });
    Path::Single.run(&rows, &mut out).unwrap();
    assert_eq!(rows.visits.load(Relaxed), 9);
    assert_eq!(out, [addr(1), addr(2), addr(3)]);
    out.clear();
    let mut parts = [
        TargetPart::default(),
        TargetPart::default(),
        TargetPart::default(),
    ];
    let bad = Rows::new(&[&[2, ERROR], &[], &[3]]);
    PROBE.set(Probe::default());
    assert_eq!(single(POOL, &bad, 3, 1, &mut parts, &mut out), Err(INVALID));
    for dropped in [2, 1, 0] {
        PROBE.set(Probe {
            drop_part: Some(dropped),
            ..Probe::default()
        });
        assert_eq!(
            single(POOL, &rows, 3, 1, &mut parts, &mut out),
            Err(INVALID)
        );
        assert!(out.is_empty());
    }
    PROBE.set(Probe {
        full_part: Some(0),
        drop_part: Some(1),
        ..Probe::default()
    });
    let earlier = Rows::new(&[&[2, ERROR], &[], &[3]]);
    assert_eq!(
        single(POOL, &earlier, 3, 1, &mut parts, &mut out),
        Err(INVALID)
    );
    assert_eq!(earlier.visits.load(Relaxed), 2);

    PROBE.set(Probe {
        full_part: Some(0),
        ..Probe::default()
    });
    let later = Rows::new(&[&[2], &[], &[ERROR]]);
    assert_eq!(
        single(POOL, &later, 3, 1, &mut parts, &mut out),
        Err(INVALID)
    );
    assert_eq!(later.visits.load(Relaxed), 3);
    assert!(out.is_empty());
    assert_eq!(PROBE.get().requests, 0);
}

#[test]
fn count_overflow_waits_for_errors_and_fill_must_deliver_even_empty_slices() {
    let _reset = Reset;
    let mut out = Vec::new();
    let huge = Some(Ok(usize::MAX - 1));
    assert_eq!(
        count_total(&[huge, Some(Ok(2)), Some(Err(ConflictInvariant))]),
        Err(INVALID)
    );
    let total = count_total(&[huge, Some(Ok(2))]).unwrap();
    assert_eq!(prepare(&mut out, total), Err(FULL));
    for p in [
        Probe {
            drop_count: Some(1),
            ..Probe::default()
        },
        Probe {
            drop_fill: Some(1),
            ..Probe::default()
        },
        Probe {
            drop_fill: Some(2),
            ..Probe::default()
        },
    ] {
        PROBE.set(p);
        assert_eq!(
            Path::Counted.run(&Rows::new(&[&[2], &[], &[1]]), &mut out),
            Err(INVALID)
        );
        assert!(out.is_empty());
    }
}

#[test]
fn second_pass_rejects_short_long_and_invalid_output_before_publication() {
    let _reset = Reset;
    for path in [Path::Counted, Path::Serial] {
        for changed in [
            &[1, 1, 1, 2][..],
            &[1, 1, 1, 2, 3, 4],
            &[1, 1, 1, 2, 3, ERROR],
        ] {
            let mut rows = Rows::new(&[&[1, 1, 1, 2, 3]]);
            rows.replacement = Some(changed);
            let mut out = Vec::with_capacity(4);
            PROBE.set(Probe {
                limit: Some(5),
                ..Probe::default()
            });
            assert_eq!(path.run(&rows, &mut out), Err(INVALID));
            assert!(out.is_empty());
            assert_eq!(out.capacity(), 5);
        }
    }
}
