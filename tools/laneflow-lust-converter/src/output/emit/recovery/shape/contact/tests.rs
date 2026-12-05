use super::*;

#[test]
fn compilation_adds_the_contacts_of_a_mapped_fixed_turn() {
    use crate::config::SourceShapeRecovery;
    use crate::convert::topology::{
        TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
    };
    let compile = |x: &str| {
        let xml = format!(
            r#"<net>
        <location netOffset="0,0" convBoundary="-30,-30,30,30"/>
        <edge id="I" from="S" to="J"><lane id="I_0" index="0" width="1" speed="3" length="10" shape="2.8,-11.5 2.8,-1.5"/></edge>
        <edge id="O" from="J" to="N"><lane id="O_0" index="0" width="1" speed="3" length="10" shape="2.8,1.5 2.8,11.5"/></edge>
        <edge id="L" from="W" to="J"><lane id="L_0" index="0" width="1" speed="3" length="10" shape="-10,0 0,0"/></edge>
        <edge id="R" from="J" to="E"><lane id="R_0" index="0" width="1" speed="3" length="10" shape="10,0 20,0"/></edge>
        <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" width="1" speed="3" length="3.17" shape="2.8,-1.5 2.8,-1.1 3.2,-0.2 3.2,0.2 2.8,1.1 2.8,1.5"/></edge>
        <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" width="1" speed="3" length="10" shape="0,0 10,0"/></edge>
        <edge id="C" from="X" to="Y"><lane id="C_0" index="0" width="1" speed="3" length="10" shape="{x},-5 {x},5"/></edge>
        <junction id="S" type="dead_end" incLanes="" intLanes=""/>
        <junction id="N" type="dead_end" incLanes="O_0" intLanes=""/>
        <junction id="W" type="dead_end" incLanes="" intLanes=""/>
        <junction id="E" type="dead_end" incLanes="R_0" intLanes=""/>
        <junction id="X" type="dead_end" incLanes="" intLanes=""/>
        <junction id="Y" type="dead_end" incLanes="C_0" intLanes=""/>
        <junction id="J" type="priority" incLanes="I_0 L_0" intLanes=":J_0_0 :J_1_0">
          <request index="0" response="10" foes="10" cont="0"/>
          <request index="1" response="00" foes="01" cont="0"/>
        </junction>
        <connection from="I" to="O" fromLane="0" toLane="0" via=":J_0_0"/>
        <connection from=":J_0" to="O" fromLane="0" toLane="0"/>
        <connection from="L" to="R" fromLane="0" toLane="0" via=":J_1_0"/>
        <connection from=":J_1" to="R" fromLane="0" toLane="0"/>
        </net>"#
        );
        convert_network_topology_with_tll_and_profiles(
            &crate::sumo::parse_sumo_network_xml(&xml)?,
            &[],
            &[],
            &TopologyConvertOptions {
                direction_profile: GeometryDirectionProfile::Compact5Deg,
                source_shape_recovery: SourceShapeRecovery::Within50Cm,
                ..Default::default()
            },
            geom::ReportSource::unverified_unknown(),
        )
    };
    // A 的交点从固定 B 的 3.2 m 附近移至约 2.8 m。C 远离 A，
    // 但 B 的同一份站位对应仍须覆盖 C 在 7.5–9.5 m 的投影。
    let result = compile("8.5").unwrap();
    assert_eq!(result.geometry_recovery.len(), 1);
    let a = result.geometry_recovery["sumo::J_0_0"]
        .shape_readback
        .as_ref()
        .unwrap();
    let b = &a.contact_maps["sumo::J_1_0"];
    assert!(b.upper_m > 0.3 && b.upper_m <= 0.5);
    for fraction in [0.75, 0.95] {
        assert!(b.knots.iter().any(|k| (k[1] - fraction).abs() < 1e-6));
    }
    // C 的投影抵达 1.9 m，与 A 的新投影相交，无法按同一对应容纳。
    let error = compile("0.9").err().unwrap().to_string();
    assert!(
        error.contains("contact correspondence: NewOverlap"),
        "{error}"
    );
}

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
fn a_shared_radial_join_needs_no_projection_on_either_axis() {
    let paths = [path("p", &["a"])];
    let mut traces = BTreeMap::from([
        ("a", trace([0., 0.], [2., 0.])),
        ("p/entry", trace([-3., 0.], [0., 0.])),
        ("p/exit", trace([2., 0.], [4., 0.])),
    ]);
    let shared = HashSet::from(["p/entry", "p/exit"]);
    for id in &shared {
        traces.get_mut(id).unwrap().external_length_m = Some(2.);
    }
    // 改变归一化弧长，但两侧到接点的距离仍严格递增。
    traces
        .get_mut("a")
        .unwrap()
        .published
        .insert(1, [0.6, 0., 0.03]);
    let verify = |traces: &BTreeMap<&str, Trace>, full: &[ManeuverPath], port, mut work| {
        Context {
            local: &paths,
            full,
            traces,
            shared: &shared,
        }
        .projection(["a", port], &mut work)
        .map(|area| {
            for i in 0..2 {
                assert!(correspondence::radial_coverage(&area, i));
            }
        })
    };
    for port in ["p/entry", "p/exit"] {
        verify(&traces, &paths, port, 100_000).unwrap();
    }
    let port = "p/entry";
    assert_eq!(verify(&traces, &paths, port, 1), Err(Rejection::Budget));
    // 局部与全网均只有一条机动，但 a 距入口还隔着一条内边。
    let indirect = [path("p", &["b", "a"])];
    let context = Context {
        local: &indirect,
        full: &indirect,
        traces: &traces,
        shared: &shared,
    };
    assert!(context.projection(["a", port], &mut 100_000).is_err());
    // 出口直接相连也不能将共享边纳入跨接缝的首次路幅证明。
    assert!(context.survey(["a", "p/exit"], &mut 100_000).is_err());
    let mut extra = paths.to_vec();
    extra.push(path("q", &["a"]));
    assert!(verify(&traces, &extra, port, 100_000).is_err());
    // 远端恰在路幅半宽和上，覆盖不确定。进一步移入也改变了整边覆盖。
    traces.get_mut(port).unwrap().published[0][0] = -1.;
    assert_eq!(
        verify(&traces, &paths, port, 100_000),
        Err(Rejection::Unproven)
    );
    traces.get_mut(port).unwrap().published[0][0] = -0.9;
    assert!(verify(&traces, &paths, port, 100_000).is_err());
    // 两侧同向分流也有唯一接点，但缺少径向接续证明。
    let split = traces.get_mut(port).unwrap();
    split.source.reverse();
    split.published = split.source.clone();
    assert!(verify(&traces, &paths, port, 100_000).is_err());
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
        Contacts::default()
            .check(["a", "c"], &context, &mut work)
            .map_err(|err| match err {
                CheckError::Initial(reason) | CheckError::Continuation(_, reason) => reason,
            })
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
fn continuation_failure_is_attributed_to_the_changed_branch_edge_pair() {
    let mut traces = BTreeMap::from([
        ("a", trace([-5., 0.], [0., 0.])),
        ("b", trace([0., 0.], [5., 0.])),
        ("c", trace([0.005, -5.], [0.005, -0.4])),
        ("d", trace([0.005, -0.4], [0.005, 5.])),
    ]);
    let d = traces.get_mut("d").unwrap();
    d.source.splice(1..1, [[0.005, 0., -0.2], [0.005, 0., 0.2]]);
    d.published = d.source.clone();
    let shared = HashSet::new();
    let mut paths = [
        path("p", &["first-a", "a", "b"]),
        path("q", &["first-c", "c", "d"]),
    ];
    let original = Context {
        local: &paths,
        full: &paths,
        traces: &traces,
        shared: &shared,
    };
    let (_, witness) = Contacts::default()
        .check(["a", "c"], &original, &mut 100_000)
        .unwrap();
    assert_eq!(witness.unwrap().edges, ["b", "d"]);

    // 保留 D 的接点，两个内点横移 10 mm，使交点越过 A 与 B 的接缝。
    let d = traces.get_mut("d").unwrap();
    d.published[1][0] -= 0.01;
    d.published[2][0] -= 0.01;
    for shared_entry in [true, false] {
        paths[1].entry_edge_id = if shared_entry { "p/entry" } else { "q/entry" }.into();
        let context = Context {
            local: &paths,
            full: &paths,
            traces: &traces,
            shared: &shared,
        };
        let branches = branches::Branches::new(&paths, |id| id == "d");
        let mut remaining = 100_000;
        let initial = ["a", "c"];
        let rejection = Contacts::default()
            .check(initial, &context, &mut remaining)
            .unwrap_err();
        assert!(matches!(
            rejection,
            CheckError::Continuation(["a", "d"], Rejection::ChangedMeetings)
        ));
        let error = rejection.neighbor_error(initial, &context, &branches, &mut remaining);
        let Error::Validation { stage, message } = error else {
            panic!("unexpected contact error: {error}");
        };
        assert_eq!(stage == BRANCH_MEETINGS, shared_entry);
        assert!(
            message.contains("a: neighbor d: ChangedMeetings"),
            "{message}"
        );
    }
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
        pad: 0.,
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
            pad: 0.,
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
