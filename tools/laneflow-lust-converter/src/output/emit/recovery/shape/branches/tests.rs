use super::*;

fn path(id: &str, chain: &[&str]) -> ManeuverPath {
    let last = chain.len() - 1;
    ManeuverPath {
        id: id.into(),
        movement_id: id.into(),
        entry_edge_id: chain[0].into(),
        internal_edge_ids: chain[1..last].iter().map(|s| (*s).into()).collect(),
        exit_edge_id: chain[last].into(),
    }
}

fn trace(points: &[[f64; 2]]) -> Trace {
    let source: Vec<_> = points.iter().map(|&[x, z]| [x, 0., z]).collect();
    Trace {
        bounds: Bounds::new(source.iter().copied(), 1.).unwrap(),
        published: source.clone(),
        source,
        external_length_m: None,
        width_m: 1.,
    }
}

#[test]
fn a_footprint_failure_preserves_a_proven_change_on_any_branch_segment() {
    let mut a = trace(&[[0., 0.], [2., 0.]]);
    let mut b = trace(&[[0., 0.], [1., 0.002], [2., 0.009]]);
    a.width_m = 3.2;
    b.width_m = 3.2;
    b.published[1][2] -= 0.0044;
    assert!(matches!(
        proximity::pair(a.view(), b.view(), &mut 100_000),
        Err(proximity::Rejection::Unproven)
    ));
    for owner in ["entry", "independent-entry"] {
        let paths = [
            path("left", &["entry", "first-a", "a", "exit-a"]),
            path("right", &[owner, "first-b", "b", "exit-b"]),
        ];
        let branches = Branches::new(&paths, |id| id == "a");
        let error = branches.neighbor_error(
            ["a", "b"],
            [&a, &b],
            proximity::Rejection::Unproven,
            &mut 100_000,
        );
        assert_eq!(
            matches!(
                error,
                Error::Validation {
                    stage: BRANCH_MEETINGS,
                    ..
                }
            ),
            owner == "entry",
        );
    }
}

fn paths() -> [ManeuverPath; 3] {
    [
        path("turn", &["in", "a", "b", "out"]),
        path("split", &["in", "side"]),
        path("merge", &["other", "out"]),
    ]
}

#[test]
fn direct_chain_without_branches_has_no_geometry_users() {
    let paths = (0..1_000)
        .map(|i| {
            path(
                &i.to_string(),
                &[&format!("lane{i}"), &format!("lane{}", i + 1)],
            )
        })
        .collect::<Vec<_>>();
    let branches = Branches::new(&paths, |_| true);
    assert!(branches.groups.is_empty());
    assert!(branches.users(&paths, None).unwrap().is_empty());
}

#[test]
fn new_end_choices_belong_only_to_users_of_the_relaxed_road() {
    let paths = [
        path("turn", &["entry", "first", "last", "exit"]),
        path("split", &["entry", "straight", "other"]),
        path("merge", &["elsewhere", "sibling", "exit"]),
    ];
    assert!(branch_ends(&paths, &BTreeSet::new()).is_empty());
    let ends = branch_ends(&paths, &BTreeSet::from(["entry"]));
    assert_eq!(ends["first"], [true, false]);
    assert_eq!(ends["last"], [false, true]);
    assert_eq!(ends["straight"], [true, false]);
    assert!(!ends.contains_key("sibling"));
}

#[test]
fn repeated_middle_edge_comparisons_reuse_the_empty_result_but_cannot_prove_a_split() {
    let paths = paths();
    let requests = Default::default();
    let mut check = meetings::Check::new(&paths, &requests);
    let a = trace(&[[1., 0.], [5., 0.]]);
    let b = trace(&[[1., 0.5], [5., 0.5]]);
    let mut remaining = 1000;
    compare("a", ["a", "b"], [&a, &b], &mut remaining, &mut check).unwrap();
    assert!(remaining < 1000);
    let ends = compare("a", ["b", "a"], [&b, &a], &mut 0, &mut check).unwrap();
    assert!(!Side::Split.present(ends));
    assert!(!Side::Merge.present(ends));
}

#[test]
fn require_exact_users_at_both_ends_without_transitive_expansion() {
    let local = paths();
    let mut full = local.to_vec();
    full.push(path("remote", &["far", "side"]));
    full.push(path("next", &["out", "next-road"]));
    let branches = Branches::new(&full, |id| id == "b");
    assert_eq!(
        branches.users(&local, None).unwrap(),
        BTreeSet::from(["turn", "split", "merge"])
    );
    assert!(branches.users(&local[1..], None).is_err());
    let neighbors = RefCell::new(ArrivalNeighbors::default());
    assert!(branches.users(&local[..1], Some(&neighbors)).is_err());
    assert_eq!(
        neighbors.into_inner().paths,
        BTreeSet::from(["merge".into(), "split".into()])
    );
    let mut wrong = local.clone();
    wrong[0].internal_edge_ids.reverse();
    let neighbors = RefCell::new(ArrivalNeighbors::default());
    assert!(branches.users(&wrong[..1], Some(&neighbors)).is_err());
    assert!(neighbors.into_inner().paths.is_empty());
    let mut wrong = local.clone();
    wrong[1].movement_id = "turn".into();
    assert!(branches.users(&wrong, None).is_err());
    let mut duplicate = local.to_vec();
    duplicate.push(local[1].clone());
    assert!(branches.users(&duplicate, None).is_err());
}

#[test]
fn a_changed_second_edge_pays_for_both_direct_branches() {
    let paths = paths();
    let branches = Branches::new(&paths, |id| id == "b");
    let mut traces = BTreeMap::from([
        ("a", trace(&[[0., 0.], [2., 0.]])),
        ("b", trace(&[[2., 0.], [4., 0.]])),
        ("side", trace(&[[0., 0.], [2., 0.2]])),
        ("other", trace(&[[2., 0.2], [4., 0.]])),
    ]);
    let mut budget = BTreeMap::from([("b".to_owned(), 10_000)]);
    let requests = Default::default();
    let mut topology = meetings::Check::new(&paths, &requests);
    branches.check(&traces, &mut budget, &mut topology).unwrap();
    assert!(topology.recorded("a", "side").unwrap().split);
    assert!(topology.recorded("b", "other").unwrap().merge);
    let spent = 10_000 - budget["b"];
    assert!(spent > 0);
    let verify = |traces: &BTreeMap<&str, Trace>, remaining| {
        let mut budget = BTreeMap::from([("b".to_owned(), remaining)]);
        branches.check(
            traces,
            &mut budget,
            &mut meetings::Check::new(&paths, &requests),
        )
    };
    assert!(verify(&traces, spent).is_ok());
    assert!(verify(&traces, spent - 1).is_err());
    assert!(
        branches
            .check(&traces, &mut BTreeMap::new(), &mut topology)
            .is_err()
    );
    // 合流点和交会次数未变，两条入弦的左右顺序却颠倒了。
    traces.get_mut("other").unwrap().published[0][2] = -0.2;
    assert!(verify(&traces, 10_000).is_err());
    traces.remove("other");
    assert!(verify(&traces, 10_000).is_err());
}

#[test]
fn an_exit_adjustment_must_not_hide_an_extra_crossing_at_the_entrance() {
    // -29006 的简化分流。两条内边均未启用恢复，出口的使用方仍须核对入口。
    let paths = [
        path("turn", &["in", "a", "out"]),
        path("straight", &["in", "b", "other"]),
    ];
    let branches = Branches::new(&paths, |id| id == "out");
    let mut traces = BTreeMap::from([
        ("a", trace(&[[0., 0.], [0.3, 0.0022], [0.5956, 0.0022]])),
        ("b", trace(&[[0., 0.], [1., 0.]])),
    ]);
    let verify = |traces: &BTreeMap<&str, Trace>| {
        let mut budget = BTreeMap::from([("out".to_owned(), 10_000)]);
        branches.check(
            traces,
            &mut budget,
            &mut meetings::Check::new(&paths, &Default::default()),
        )
    };
    assert!(verify(&traces).is_ok());
    // 中间折点横移 4.4 mm，分流后在 x = 0.4478 m 再交一次。
    traces.get_mut("a").unwrap().published[1][2] = -0.0022;
    assert!(verify(&traces).is_err());
}

#[test]
fn a_preserved_split_cannot_hide_crossings_on_the_second_internal_edge() {
    let paths = [
        path("turn", &["in", "first", "second", "out"]),
        path("straight", &["in", "b", "other"]),
    ];
    let branches = Branches::new(&paths, |id| id == "out");
    let mut traces = BTreeMap::from([
        ("in", trace(&[[-1., 0.], [0., 0.]])),
        ("first", trace(&[[0., 0.], [2., 0.004]])),
        (
            "second",
            trace(&[
                [2., 0.004],
                [2.2, 0.004],
                [3., 0.004],
                [4., 0.004],
                [20., 0.004],
            ]),
        ),
        ("out", trace(&[[20., 0.004], [21., 0.004]])),
        ("b", trace(&[[0., 0.], [8., 0.]])),
        ("other", trace(&[[8., 0.], [10., 0.]])),
    ]);
    let verify = |traces: &BTreeMap<&str, Trace>| {
        let mut budget = BTreeMap::from([("out".to_owned(), 10_000)]);
        branches.check(
            traces,
            &mut budget,
            &mut meetings::Check::new(&paths, &Default::default()),
        )
    };
    assert!(verify(&traces).is_ok());
    // 保留分流、全部接点和端弦。第二段的中间折点横移 6 mm，往返穿越 b。
    traces.get_mut("second").unwrap().published[2][2] = -0.002;
    assert!(verify(&traces).is_err());
}

#[test]
fn strict_conflicts_preserve_direction_and_separate_exhaustion_from_counterexamples() {
    let paths = [
        path("left", &["in", "a", "out"]),
        path("right", &["in", "b", "other"]),
        path("extra", &["in", "c", "third"]),
    ];
    let branches = Branches::new(&paths, |id| id == "a");
    // A、B 都从同一接点出发，在内部横穿一次。发布后两次交会的方向都反了。
    let mut traces = BTreeMap::from([
        ("a", trace(&[[0., 0.], [4., 0.]])),
        ("b", trace(&[[0., 0.], [1., 0.2], [4., -0.2]])),
        ("c", trace(&[[0., 0.], [1., 0.4], [4., 0.8]])),
    ]);
    let collect = |traces: &BTreeMap<&str, Trace>, remaining| {
        branches.conflicts(
            traces,
            &mut BTreeMap::from([(String::from("a"), remaining)]),
            &mut meetings::Check::new(&paths, &Default::default()),
        )
    };
    assert!(collect(&traces, 10_000).unwrap().is_empty());
    for p in &mut traces.get_mut("b").unwrap().published {
        p[2] *= -1.;
    }
    traces.get_mut("c").unwrap().published[1][2] = -0.4;
    let pairs = [["a", "b"], ["a", "c"]].map(|ids| BTreeSet::from(ids.map(String::from)));
    assert_eq!(collect(&traces, 10_000).unwrap(), pairs);
    assert!(collect(&traces, 0).is_err());
    traces.remove("c");
    assert!(collect(&traces, 10_000).is_err());
}

#[test]
fn dense_reversals_share_the_branch_budget_and_finish_needs_only_one_witness() {
    let neighbors: Vec<_> = (0..512).map(|i| format!("neighbor-{i:03}")).collect();
    let mut paths = vec![path("turn", &["stem", "a", "exit"])];
    paths.extend(neighbors.iter().map(|id| path(id, &["stem", id])));
    let mut a = trace(&[[0., 0.], [5., 0.]]);
    a.published = vec![
        [0., 0., 0.],
        [0.5, 0., 0.],
        [1., 0., 1.],
        [4., 0., 1.],
        [5., 0., 0.],
    ];
    let mut traces = BTreeMap::from([("a", a), ("exit", trace(&[[5., 0.], [6., 0.]]))]);
    for (i, id) in neighbors.iter().enumerate() {
        // 每条固定邻边保持分流和一次横穿。两版横穿站位整体反序。
        let offset = i as f64 / 1_024.;
        let source = 2.25 + offset;
        let published = 3. - offset;
        let delta = published - source;
        traces.insert(
            id,
            trace(&[
                [0., 0.],
                [source - delta * 0.5, -0.5],
                [published + delta * 0.5, 1.5],
            ]),
        );
    }
    let requests = Default::default();
    for owner in ["a", "exit"] {
        let branches = Branches::new(&paths, |id| id == owner);
        let verify = |allowance| {
            let mut budgets = BTreeMap::from([(owner.to_owned(), allowance)]);
            let mut topology = meetings::Check::new(&paths, &requests);
            assert!(
                branches
                    .conflicts(&traces, &mut budgets, &mut topology)
                    .unwrap()
                    .is_empty()
            );
            (topology, budgets)
        };
        let (_, budgets) = verify(GEOMETRY_BUDGET);
        let spent = GEOMETRY_BUDGET - budgets[owner];
        let (topology, mut budgets) = verify(spent);
        assert_eq!(budgets[owner], 0);
        let error = topology.order_conflicts(&mut budgets).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("crossing order work budget exhausted")
        );

        // 余量够排序和验证一项反证，装不下 130,816 组反转。
        let (topology, mut budgets) = verify(spent + 40_000);
        let error = topology.order_conflicts(&mut budgets).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("crossing order work budget exhausted")
        );
        let (topology, mut budgets) = verify(spent + 40_000);
        assert!(matches!(
            topology.finish(&mut budgets),
            Err(Error::Validation {
                stage: BRANCH_MEETINGS,
                ..
            })
        ));
    }
}
