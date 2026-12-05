use super::*;

fn trace(a: [f64; 2], b: [f64; 2]) -> Trace {
    let source = vec![[a[0], 0., a[1]], [b[0], 0., b[1]]];
    Trace {
        bounds: Bounds::new(source.iter().copied(), 1.).unwrap(),
        published: source.clone(),
        source,
        external_length_m: None,
        width_m: 1.,
    }
}

fn path(id: &str, inner: &[&str]) -> ManeuverPath {
    ManeuverPath {
        id: id.into(),
        movement_id: id.into(),
        entry_edge_id: format!("{id}/entry"),
        exit_edge_id: format!("{id}/exit"),
        internal_edge_ids: inner.iter().map(|s| (*s).into()).collect(),
    }
}

#[test]
fn contact_must_reach_the_same_unique_crossing_with_all_source_users() {
    let paths = [path("p", &["a", "b"]), path("q", &["c", "d"])];
    let mut traces = BTreeMap::from([
        ("a", trace([-5., 0.], [0., 0.])),
        ("b", trace([0., 0.], [5., 0.])),
        ("c", trace([0.4, -5.], [0.4, -0.4])),
        ("d", trace([0.4, -0.4], [0.4, 5.])),
    ]);
    let verify = |traces: &BTreeMap<&str, Trace>, full: &[ManeuverPath], mut work| {
        let shared = HashSet::new();
        let context = Context {
            local: &paths,
            full,
            traces,
            shared: &shared,
        };
        Contacts::default().check(["a", "c"], &context, &mut work)
    };
    let (check, witness) = verify(&traces, &paths, 100_000).unwrap();
    assert!(check.meetings.is_empty());
    let witness = witness.unwrap();
    assert_eq!(witness.edges, ["b", "d"]);
    assert_eq!(witness.meeting.kind, MeetingKind::Crossing);
    assert_eq!(verify(&traces, &paths, 1).unwrap_err(), Rejection::Budget);
    let mut missing = paths.to_vec();
    missing.push(path("other", &["b"]));
    assert!(verify(&traces, &missing, 100_000).is_err());
    traces.get_mut("b").unwrap().width_m = 1.1;
    assert!(verify(&traces, &paths, 100_000).is_err());
    traces.get_mut("b").unwrap().width_m = 1.;
    // 交点跨过原接缝，虽仍是同一对机动，原来没有交点的一对边多了交点。
    for id in ["c", "d"] {
        for p in &mut traces.get_mut(id).unwrap().published {
            p[0] = -0.4;
        }
    }
    assert_eq!(
        verify(&traces, &paths, 100_000).unwrap_err(),
        Rejection::ChangedMeetings
    );
}

#[test]
fn internal_correspondence_obeys_all_projections_and_the_absolute_bound() {
    let mut lane = trace([0., 0.], [10., 0.]);
    let area = |old, new| SingleContact {
        source: [old; 2],
        published: [new; 2],
        radial: false,
        unchanged: false,
        ends: [[false; 2]; 2],
        meeting: None,
        clearance: [0.; 2],
    };
    let bounds = || {
        let mut limits = correspondence::Limits::default();
        limits.add(&area([0.2, 0.8], [0.18, 0.82]), 0);
        limits
    };
    let map = bounds().fit(&lane).unwrap();
    assert_eq!(map.knots, [[0., 0.], [0.2, 0.18], [0.8, 0.82], [1., 1.]]);
    let mut incompatible = bounds();
    incompatible.add(&area([0.1, 0.19], [0.1, 0.18]), 0);
    assert_eq!(incompatible.fit(&lane).unwrap_err(), Rejection::NewOverlap);
    let mut exact = correspondence::Limits::default();
    let mut fixed = area([0.1, 0.18], [0.1, 0.18_f64.next_up()]);
    fixed.unchanged = true;
    exact.add(&fixed, 0);
    assert!(!exact.needs_map());
    exact.add(&area([0.2, 0.8], [0.18, 0.82]), 0);
    assert!(exact.needs_map());
    assert_eq!(exact.fit(&lane).unwrap_err(), Rejection::NewOverlap);
    let mut distant = bounds();
    distant.add(&area([0.3, 0.7], [0.18, 0.82]), 0);
    assert!(distant.fit(&lane).is_err());
    lane.external_length_m = Some(10.);
    assert_eq!(bounds().fit(&lane).unwrap_err(), Rejection::NewOverlap);
}

#[test]
fn fixed_lane_mapping_includes_contacts_with_other_fixed_lanes() {
    let mut contacts = Contacts::default();
    // 原接触在 3.3–5.35 m，读回延至 5.8 m。该对应独立拟合可行。
    contacts.projections.entry("b".into()).or_default().add(
        &SingleContact {
            source: [[0.33, 0.535]; 2],
            published: [[0.34, 0.58]; 2],
            radial: false,
            unchanged: false,
            ends: [[false; 2]; 2],
            meeting: None,
            clearance: [0.; 2],
        },
        0,
    );
    let mut traces = BTreeMap::from([("b", trace([0., 0.], [10., 0.]))]);
    let shared = HashSet::new();
    let context = |traces| Context {
        local: &[],
        full: &[],
        traces,
        shared: &shared,
    };
    let check = |contacts: Contacts, traces| {
        contacts.finish(
            &context(traces),
            &mut BTreeMap::new(),
            &mut BTreeMap::new(),
            |_| Ok(()),
        )
    };
    // 另一接触在 5.6–7.6 m，不能与第一个接触共用一份严格递增的对应。
    traces.insert("c", trace([6.6, -2.], [6.6, 2.]));
    assert!(
        check(contacts, &traces)
            .unwrap_err()
            .to_string()
            .contains("NewOverlap")
    );
}
