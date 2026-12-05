use super::*;

#[test]
fn closure_joins_owners_incidents_and_asymmetric_spatial_dependencies() {
    let vars = BTreeMap::from([
        ("a", &[1][..]),
        ("b", &[2, 4][..]),
        ("c", &[2][..]),
        ("d", &[3][..]),
        ("e", &[5][..]),
    ]);
    let groups = components(
        &vars,
        &[BTreeSet::from(["a", "b"])],
        |id| id == "active",
        |mut group, added| {
            group.edges.extend(added);
            group.edges.insert("fixed");
            if added.contains("a") {
                group.paths.insert("user");
                group.groups.insert("signal");
                group.failed.insert("a");
            }
            if added.contains("d") {
                group.edges.insert("active");
            }
            if added.contains("active") {
                group.edges.insert("c");
            }
            Ok(group)
        },
    )
    .unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups[0].edges,
        BTreeSet::from(["a", "b", "c", "d", "active", "fixed"])
    );
    assert_eq!(groups[0].paths, BTreeSet::from(["user"]));
    assert_eq!(groups[0].groups, BTreeSet::from(["signal"]));
    assert_eq!(groups[0].failed, BTreeSet::from(["a"]));
    assert_eq!(groups[1].edges, BTreeSet::from(["e", "fixed"]));
    let joint = StrictJoint {
        used: vec![10, 250, 2, 1, 3, 1],
        ..Default::default()
    };
    // b、c 共用第 2 次记录，只计一次。b 还参与过第 4 次，不能漏算。
    assert_eq!(joint.spent(&vars, &groups[0]), 256);
    assert_eq!(joint.spent(&vars, &groups[1]), 1);
}

fn pool() -> &'static [Candidate] {
    static POOL: std::sync::OnceLock<Vec<Candidate>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        geom::recovery::internal_candidates(
            &[
                [1130.85, 0., 1157.42],
                [1130.12, 0., 1155.7],
                [1129.98, 0., 1154.36],
                [1129.84, 0., 1153.03],
                [1129.10, 0., 1151.32],
            ],
            [
                Some([-0.4517856020203612, 0., -0.8921265436063989]),
                Some([-0.536432091661486, 0., -0.8439434880581064]),
            ],
            GeometryDirectionProfile::Compact5Deg,
            Some([false; 2]),
            || false,
            &mut None,
        )
        .unwrap()
    })
}

#[test]
fn native_trial_requires_frozen_original_winners_and_a_distinct_program() {
    let pool = pool();
    let internal = HashSet::from(["a".to_owned(), "b".to_owned()]);
    let mut pending = Pending::default();
    pending.remember("a", None, pool);
    let mut selected = BTreeMap::from([("a", vec![pool[0].clone()]), ("road", pool.to_vec())]);
    assert_eq!(
        pending.frozen_alternatives(&selected, &internal),
        BTreeSet::from(["a"])
    );
    selected.insert("b", vec![pool[0].clone()]);
    assert!(pending.frozen_alternatives(&selected, &internal).is_empty());
    pending.remember("b", None, &pool[..1]);
    assert_eq!(
        pending.frozen_alternatives(&selected, &internal),
        BTreeSet::from(["a"])
    );
    selected.insert("b", vec![pool[1].clone()]);
    assert!(pending.frozen_alternatives(&selected, &internal).is_empty());
    selected.remove("b");
    selected.insert("a", pool.to_vec());
    assert!(pending.frozen_alternatives(&selected, &internal).is_empty());
}

#[test]
fn only_alternative_programs_are_marked_for_full_spatial_review() {
    let pool = pool();
    let current = &pool[1];
    let alternatives = options(current, pool, true);
    let both = options(current, pool, false);
    assert!(same(&both[0], current));
    assert_eq!(both.len(), pool.len());
    assert_eq!(alternatives.len(), pool.len() - 1);
    for (candidate, other) in alternatives.iter().zip(&both[1..]) {
        assert!(same(candidate, other) && candidate.observation.strict_branch);
        assert_ne!(candidate.repaired.program, current.repaired.program);
        let mut restored = candidate.clone();
        restored.observation.strict_branch = false;
        assert!(pool.iter().any(|p| same(p, &restored)));
    }
    assert!(pool.iter().all(ordinary));
}

#[test]
fn a_failed_round_cannot_publish_a_neighbor_pool_or_charge_the_next_winner() {
    let pool = pool();
    let mut joint = StrictJoint::default();
    let selected = BTreeMap::from([("a".into(), pool[0].clone()), ("b".into(), pool[1].clone())]);
    let stale = Pending(BTreeMap::from([
        ("a".into(), pool.to_vec()),
        ("b".into(), vec![pool[0].clone()]),
    ]));
    assert!(joint.commit(stale, &selected, 200).is_err());
    assert!(joint.original.is_empty());
    assert!(joint.used.is_empty());
    let live = Pending(BTreeMap::from([("b".into(), pool.to_vec())]));
    joint.commit(live, &selected, 201).unwrap();
    assert!(!joint.original.contains_key("a") && joint.original.contains_key("b"));
    assert_eq!(joint.used, [201]);
    assert_eq!(joint.original["b"].searches, [0]);
}

#[test]
fn another_recovery_in_the_component_cannot_hide_an_ordinary_inner_pool() {
    let pool = pool();
    let mut pending = Pending::default();
    pending.remember("ordinary", Some([false; 2]), pool);
    pending.remember("augmented", Some([false, true]), pool);
    pending.remember("replaced", None, pool);
    let mut changed = pool[0].clone();
    changed.observation.strict_branch = true;
    let selected = BTreeMap::from([
        ("ordinary".into(), pool[0].clone()),
        ("augmented".into(), pool[0].clone()),
        ("replaced".into(), changed),
    ]);
    let mut joint = StrictJoint::default();
    joint.commit(pending, &selected, 3).unwrap();
    assert_eq!(joint.original.len(), 1);
    assert_eq!(joint.original["ordinary"].pool.len(), pool.len());
    assert_eq!(joint.used, [3]);
}
