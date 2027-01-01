//! 已知整批大小时共用增长策略。非入口决定与转移事件也支持未知长度的流式补写。
use crate::StepError;

/// 已知总数的并行输出只准备一次。当摊还申请可能超出实际需求时才精确重试。
#[inline]
pub(super) fn prepare<T>(out: &mut Vec<T>, additional: usize) -> bool {
    if additional <= out.capacity() - out.len() {
        return true;
    }
    grow_batch(out, additional, grow, exact)
}

/// 调用方已确认余量不足。当前各表的元素为 2..=1024 字节，按现有 Vec 的
/// 最小四项、随后翻倍估算精确申请能否更小。该启发式只决定是否重试，
/// 不依赖分配后的实际容量，也不要求标准库承诺增长倍数。
#[inline]
pub(super) fn grow_batch<T>(
    out: &mut Vec<T>,
    additional: usize,
    grow: impl FnOnce(&mut Vec<T>, usize) -> bool,
    exact: impl FnOnce(&mut Vec<T>, usize) -> bool,
) -> bool {
    grow(out, additional)
        || (out
            .len()
            .checked_add(additional)
            .is_some_and(|end| end < out.capacity().saturating_mul(2).max(4))
            && exact(out, additional))
}

#[cold]
fn grow<T>(out: &mut Vec<T>, additional: usize) -> bool {
    #[cfg(test)]
    if probe::reject(false, out.len(), additional) {
        return false;
    }
    out.try_reserve(additional).is_ok()
}

#[cold]
fn exact<T>(out: &mut Vec<T>, additional: usize) -> bool {
    #[cfg(test)]
    if probe::reject(true, out.len(), additional) {
        return false;
    }
    out.try_reserve_exact(additional).is_ok()
}

/// 正常遍历只在缓冲装满时检查缺口。拒绝后保持满表，继续验证和计数。
#[inline]
pub(super) fn append<T>(out: &mut Vec<T>, value: T, missing: &mut usize) {
    if out.len() == out.capacity() && (*missing > 0 || !grow(out, 1)) {
        *missing = missing.saturating_add(1);
    } else {
        out.push(value);
    }
}

/// 调用者已完成第一遍校验。只重跑冻结输入的只读枚举，既有批前前缀不在枚举内。
#[cold]
#[inline(never)]
pub(super) fn refill<T>(
    out: &mut Vec<T>,
    prefix: usize,
    missing: usize,
    allocation: StepError,
    invalid: StepError,
    replay: impl FnOnce(&mut dyn FnMut(T)) -> Result<(), StepError>,
) -> Result<(), StepError> {
    let required = out.len().checked_add(missing).ok_or(allocation)?;
    if !exact(out, missing) {
        return Err(allocation);
    }
    let mut skip = out.len() - prefix;
    let mut excess = false;
    replay(&mut |item| {
        if skip > 0 {
            skip -= 1;
        } else if out.len() < required {
            out.push(item);
        } else {
            excess = true;
        }
    })?;
    if excess || out.len() != required {
        return Err(invalid);
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod probe {
    use std::cell::Cell;

    #[derive(Default, Copy, Clone)]
    pub(crate) struct Limit {
        pub(crate) maximum: Option<usize>,
        pub(crate) grows: usize,
        pub(crate) exact: usize,
        pub(crate) last: (usize, usize),
    }

    thread_local! {
        pub(crate) static LIMIT: Cell<Limit> = Cell::default();
    }

    pub(super) fn reject(exact: bool, len: usize, additional: usize) -> bool {
        let mut p = LIMIT.get();
        let Some(maximum) = p.maximum else {
            return false;
        };
        if exact {
            p.exact += 1;
        } else {
            p.grows += 1;
        }
        p.last = (len, additional);
        LIMIT.set(p);
        !exact || len.saturating_add(additional) > maximum
    }
}

#[cfg(test)]
mod tests {
    use super::probe::{LIMIT, Limit};
    use super::*;

    #[test]
    fn known_batch_counts_from_length_and_never_splits_the_exact_request() {
        for (maximum, expected) in [(1012, true), (1011, false), (512, false)] {
            let mut out = vec![0_u64; 512];
            LIMIT.set(Limit {
                maximum: Some(maximum),
                ..Limit::default()
            });
            let result = prepare(&mut out, 500);
            let p = LIMIT.take();
            assert_eq!(result, expected);
            assert_eq!((p.grows, p.exact, p.last), (1, 1, (512, 500)));
            assert_eq!(out.len(), 512);
        }
    }

    #[test]
    fn exact_retry_requires_a_smaller_representable_request() {
        for (len, additional, attempts) in [
            (0, 3, 1),
            (0, 4, 0),
            (8, 7, 1),
            (8, 8, 0),
            (8, usize::MAX, 0),
        ] {
            let mut rows = vec![0_u64; len];
            LIMIT.set(Limit {
                maximum: Some(0),
                ..Limit::default()
            });
            assert!(!prepare(&mut rows, additional));
            let p = LIMIT.take();
            assert_eq!((p.grows, p.exact, p.last), (1, attempts, (len, additional)));
        }
    }

    #[test]
    fn refused_growth_preserves_entry_and_counts_only_the_unwritten_suffix() {
        let allocation = StepError::WaitingScratchAllocFailed;
        let invalid = StepError::WaitingInvariantViolation;
        for (max, count, expected) in [
            (7, 6, Ok(())),
            (6, 6, Err(allocation)),
            (7, 5, Err(invalid)),
            (7, 7, Err(invalid)),
        ] {
            let mut out = Vec::with_capacity(4);
            out.push(99_u64);
            let values = [1, 2, 3, 3, 2, 1, 6];
            let mut missing = 0;
            LIMIT.set(Limit {
                maximum: Some(max),
                ..Limit::default()
            });
            for &value in &values[..6] {
                append(&mut out, value, &mut missing);
            }
            assert_eq!(&out, &[99, 1, 2, 3]);
            assert_eq!(missing, 3);
            let result = refill(&mut out, 1, missing, allocation, invalid, |emit| {
                for &value in &values[..count] {
                    emit(value);
                }
                Ok(())
            });
            let p = LIMIT.take();
            assert_eq!((p.grows, p.exact, p.last), (1, 1, (4, 3)));
            assert_eq!(result, expected);
            if expected.is_ok() {
                assert_eq!(&out, &[99, 1, 2, 3, 3, 2, 1]);
            }
        }
    }

    #[test]
    fn refused_output_growth_matches_fresh_step_and_preserves_last_batch_on_failure() {
        use crate::TickInput;
        use crate::kernel::waiting::tests::multi_gate_world;
        for maximum in [usize::MAX, 0] {
            let mut reference = multi_gate_world(17);
            let mut world = multi_gate_world(17);
            let mut seen = [false; 2];
            for _ in 0..64 {
                let input = TickInput::new(100);
                let expected = reference.step(input).unwrap();
                let sequence = world.state.committed.observation_state_sequence;
                let conflicts = world.latest_conflict_decisions().to_vec();
                let before = world.capture_snapshot().unwrap();
                let decisions = world.latest_waiting_decisions().to_vec();
                let events = world.latest_transition_events().to_vec();
                LIMIT.set(Limit {
                    maximum: Some(maximum),
                    ..Limit::default()
                });
                let result = world.step(input);
                let p = LIMIT.take();
                if p.exact > 0 {
                    assert_eq!(p.grows, p.exact);
                }
                match result {
                    Err(error) => {
                        assert_eq!(maximum, 0);
                        assert!(p.exact > 0);
                        match error {
                            StepError::WaitingScratchAllocFailed => seen[0] = true,
                            StepError::ConflictScratchAllocFailed => seen[1] = true,
                            _ => panic!("{error:?}"),
                        }
                        assert_eq!(world.state.committed.observation_state_sequence, sequence);
                        assert_eq!(world.latest_conflict_decisions(), conflicts);
                        assert_eq!(world.capture_snapshot().unwrap(), before);
                        assert_eq!(world.latest_waiting_decisions(), decisions);
                        assert_eq!(world.latest_transition_events(), events);
                        assert_eq!(world.step(input).unwrap(), expected);
                    }
                    Ok(actual) => {
                        assert_eq!(actual, expected);
                        if p.exact > 0 {
                            seen[0] |= world
                                .latest_waiting_decisions()
                                .iter()
                                .any(|d| d.zone().is_none());
                            seen[1] |= !world.latest_transition_events().is_empty();
                        }
                    }
                }
                assert_eq!(
                    world.capture_snapshot().unwrap(),
                    reference.capture_snapshot().unwrap()
                );
                assert_eq!(
                    world.state.committed.observation_state_sequence,
                    sequence.checked_next().unwrap()
                );
                assert_eq!(
                    world.latest_conflict_decisions(),
                    reference.latest_conflict_decisions()
                );
                assert_eq!(
                    world.latest_waiting_decisions(),
                    reference.latest_waiting_decisions()
                );
                assert_eq!(
                    world.latest_transition_events(),
                    reference.latest_transition_events()
                );
            }
            assert_eq!(seen, [true, true]);
        }
    }
}
