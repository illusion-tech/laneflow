//! 固定同一候选和工况，分别核对工作预检、实际执行、报告和并发暂存。
use std::num::NonZeroUsize;

use super::*;
use laneflow_passability::{Limits, RequestLimits, Resource, Search};
use laneflow_static_network::vehicle::RearAxleTrace;

#[test]
fn full_plan_checks_both_strategies_at_the_authoring_boundary() {
    compare(1);
}

#[test]
#[ignore = "手动复算 5,400 个工况的生产查询额度"]
fn compare_5400_reservations() {
    compare(300);
}

#[derive(Clone, Copy, Debug)]
enum Allocation {
    Maximum,
    Over,
    Equal,
    Grouped,
    Exact,
    Tight,
}

fn compare(journeys: u64) {
    use Allocation::{Equal, Exact, Grouped, Maximum, Over, Tight};
    const EQUAL: u32 = (RequestLimits::MAX.work / 5_400) as u32;
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let net = candidate.network();
    let mut body = active();
    body.model = 18;
    let mut trials = Vec::new();
    for journey in 1..=journeys {
        for model in 1..=18 {
            let mut t = trial(net);
            t.key.journey = journey;
            t.key.model = model;
            let RearAxleTrace::Corridor(ref mut trace) = t.track.trace else {
                unreachable!()
            };
            // 同一中段不同的横向偏移。两端仅用作延续，保留真实覆盖缺口。
            let offset = (journey as f64 - 150.) * 0.001;
            trace.from_m = [offset; 2];
            trace.to_m = [offset; 2];
            if model == body.model {
                t.strategy = Strategy::VariableBody(&body);
                t.body.heights_m[0] = -0.56;
                t.underside_m[1] = [-0.550_5; 2];
            } else {
                t.track.axles.wheelbase_m = [2.6, 4.2, 6.][model as usize % 3];
                t.body.front_from_rear_m = t.track.axles.wheelbase_m + 0.8;
                t.underside_m[1] = [-0.55 + model as f64 * 0.000_001; 2];
            }
            trials.push(t);
        }
    }
    let mut cases = Plan::new(net, trials);
    cases.fleet.sort();
    cases.fleet.dedup();
    let mut reference = None;
    let mut observed = [0_u32; 2];
    for policy in [Maximum, Over, Equal, Grouped, Exact, Tight] {
        let reject = matches!(policy, Maximum | Over);
        if journeys == 1 && reject {
            continue;
        }
        // 先用等额预留取得两个策略组的峰值。仅校准同一清单，不推断其他输入的上限。
        let [fixed, variable] = match policy {
            Maximum => [Limits::MAX.work; 2],
            Over => [EQUAL + 1; 2],
            Equal => [EQUAL; 2],
            Grouped => observed.map(u32::next_power_of_two),
            Exact => observed,
            Tight => [observed[0], observed[1] - 1],
        };
        let grouped = matches!(policy, Grouped | Exact | Tight);
        let parallel = if grouped { 4 } else { 1 };
        for t in &mut cases.trials {
            let active = t.key.model == body.model;
            t.limits.work = if active { variable } else { fixed };
            if grouped {
                t.limits.rows = if active { 33 } else { 17 };
                t.limits.bytes = if active { 8_704 } else { 4_608 };
                t.limits.scratch_bytes = t.strategy.scratch_bytes();
            }
        }
        let paths = cases.journeys();
        let plan = cases.full(&paths);
        let job = tool
            .start(
                &candidate,
                Validation {
                    scope: Scope::Full(&plan),
                    condition: Condition::BlockOnFailure,
                },
            )
            .unwrap();
        let work = journeys * (17 * u64::from(fixed) + u64::from(variable));
        let result = job.run_with(RequestLimits::MAX, NonZeroUsize::new(parallel).unwrap());
        if reject {
            assert!(matches!(
                result,
                Err(Error::Analysis(AnalysisError::Budget(Resource::Work)))
            ));
            assert!(work > RequestLimits::MAX.work);
            println!("{policy:?} work={work} rejected=Work");
            continue;
        }
        let review = result.unwrap();
        let r = review.report();
        assert_eq!(r.reservation().work, work);
        assert_eq!(r.workers(), parallel);
        assert_eq!(r.entries().len(), journeys as usize * 18);
        assert!(r.coverage().iter().any(|row| row.is_gap()));
        let mut executed = 0_u64;
        let mut peak = [0; 2];
        let mut unproven = 0;
        for (row, item) in r.entries().iter().zip(r.execution()) {
            assert_eq!(item.executed_work, row.work);
            assert_eq!(row.unbound_visit, None);
            let active = row.key.model == body.model;
            executed += u64::from(row.work);
            let maximum = &mut peak[usize::from(active)];
            *maximum = (*maximum).max(row.work);
            if row.selected == Verdict::Unproven {
                unproven += 1;
            }
        }
        println!(
            "{policy:?} per_trial=[{fixed},{variable}] reserved={:?} workers={} executed={executed} peak={peak:?} unproven={unproven}",
            r.reservation(),
            r.workers()
        );
        for row in r.entries() {
            if row.key.model == body.model && matches!(policy, Tight) {
                assert_eq!(row.search, Search::WorkLimit);
                assert_eq!(row.selected, Verdict::Unproven);
            } else {
                assert_eq!(row.selected, Verdict::Pass, "{row:?}");
            }
        }
        assert!(tool.published().is_none());
        if grouped {
            assert!(work < journeys * 18 * u64::from(EQUAL));
        }
        match policy {
            Equal => {
                observed = peak;
                reference = Some(r.entries().to_vec());
            }
            Grouped | Exact => assert_eq!(r.entries(), reference.as_deref().unwrap()),
            Tight => {
                assert_eq!(unproven, journeys);
                assert_eq!(tool.assess(&review, &[]).unwrap(), Decision::Confirm);
            }
            Maximum | Over => unreachable!(),
        }
    }
}
