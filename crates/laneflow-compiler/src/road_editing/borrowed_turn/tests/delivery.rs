//! 预期身份在编辑、截断或替换之前留存。另以相同错误内容的预期值直接测试语义检查。
use super::*;
use laneflow_format::borrowed_geometry::{Error, Identity, MAX_BYTES, View};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    borrowed_network::{GeometryInput, build_published},
};

fn build(network: &[u8], record: &[u8], expected: Identity) -> bool {
    build_published(
        "published://turn",
        network,
        Identity::of(network),
        GeometryInput {
            bytes: record,
            expected,
            byte_limit: MAX_BYTES,
        },
        laneflow_format::FormatLimits::HARD,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(64 << 20, 16 << 20),
        ),
    )
    .is_ok()
}

#[test]
fn inspecting_declarations_does_not_enable_ordinary_builds() {
    let t = solve(&junction()).unwrap();
    let bytes = t.objects().artifacts[0];
    let limits = laneflow_format::FormatLimits::HARD;
    assert!(laneflow_format::check_canonical_network_input(bytes, limits).is_err());
    let inspected = laneflow_format::check_network_for_attestation(bytes, limits).unwrap();
    let options = SharedNetworkBuildOptions::new(
        SpatialBuildOption::RetainAvailable,
        SharedNetworkBuildLimits::new(64 << 20, 16 << 20),
    );
    assert!(laneflow_static_network::build_shared_network_revision(inspected, options).is_err());
}

#[test]
fn published_geometry_roundtrips_the_complete_final_proof_at_the_exact_limit() {
    let j = junction();
    let t = solve(&j).unwrap();
    let bytes = t.geometry_record(MAX_BYTES).unwrap();
    let expected = Identity::of(&bytes);
    let n = bytes.len();
    assert_eq!(t.geometry_record(n - 1), Err(Error::Budget));
    assert!(matches!(
        View::check(&bytes, expected, n - 1),
        Err(Error::Budget)
    ));
    let again = replay(&j, t.objects(), &profile(), t.counts().work).unwrap();
    assert_eq!(again.geometry_record(n).unwrap(), bytes);
    let file = View::check(&bytes, expected, n).unwrap();
    let lfca = t.objects().artifacts[0];
    assert_eq!(file.network(), Identity::of(lfca));
    assert_eq!(file.paths().count(), t.paths().len());
    for (actual, a) in file.paths().zip(t.paths()) {
        assert_eq!(actual.steering, a.steering);
        assert_eq!(
            [actual.start_mm, actual.unwind_mm, actual.exit_mm],
            [a.start_mm, a.unwind_mm, a.exit_mm]
        );
        assert_eq!(actual.end_mm, *a.stations_mm.last().unwrap());
        assert_eq!(actual.edges().len(), a.route_edges().len());
        for (i, edge) in actual.edges().enumerate() {
            assert_eq!(edge, (a.route_edges()[i], a.stations_mm[i], a.ratio_ppm[i]));
        }
    }
    assert_eq!(file.pairs().count(), t.pairs().len());
    for (p, a) in file.pairs().zip(t.pairs()) {
        assert_eq!(p.paths, a.pair);
        assert_eq!(p.coverage, a.coverage);
        assert_eq!(p.separation_um, a.separation_um);
        assert_eq!(p.following, a.following);
        assert_eq!(p.contacts, a.contacts);
    }
    assert!(build(lfca, &bytes, expected));
    eprintln!(
        "几何结果 {n} 字节，LFCA {} 字节，{} 条机动，{} 组路径对",
        lfca.len(),
        t.paths().len(),
        t.pairs().len()
    );
}

#[test]
fn matching_manifest_does_not_excuse_truncation_or_unknown_fields() {
    let t = solve(&junction()).unwrap();
    let bytes = t.geometry_record(MAX_BYTES).unwrap();
    let check = |data: &[u8]| View::check(data, Identity::of(data), MAX_BYTES).err();
    for n in 0..bytes.len() {
        assert!(check(&bytes[..n]).is_some(), "截断在第 {n} 字节");
    }
    let mut extra = bytes.clone();
    extra.push(0);
    assert_eq!(check(&extra), Some(Error::Length));
    // 头部魔数、格式、工具规则、路径数，首条借道机动的标记、半径和边数。
    for offset in [0, 4, 6, 50, 75, 76, 96] {
        let mut bad = bytes.clone();
        bad[offset] = 0xff;
        if offset == 76 {
            bad[offset..offset + 8].copy_from_slice(&(-0.0_f64).to_le_bytes());
        }
        if offset == 96 {
            bad[offset..offset + 4].fill(0xff);
        }
        assert!(check(&bad).is_some(), "字段 {offset}");
    }
    let mut at = 51;
    for p in t.paths() {
        at += 37 + 20 * usize::from(p.steering.is_some()) + 28 * p.route_edges().len();
    }
    for offset in [at, at + 1, at + 42] {
        let mut bad = bytes.clone();
        bad[offset] = 0xff;
        assert_eq!(check(&bad), Some(Error::Pair));
    }
    let first = &t.pairs()[0];
    let width = 43
        + 8 * usize::from(first.separation_um.is_some())
        + 32 * usize::from(first.contacts.is_some());
    let mut duplicate = bytes.clone();
    duplicate[at + width..at + width + 2].copy_from_slice(&bytes[at..at + 2]);
    assert_eq!(check(&duplicate), Some(Error::Pair));
    let mut missing = bytes;
    missing.drain(at..at + width);
    assert_eq!(check(&missing), Some(Error::Pair));
}

#[test]
fn matching_geometry_does_not_allow_mixing_sources_or_skipping_static_replay() {
    let mut j = junction();
    let a = solve(&j).unwrap();
    j.pavement.max[1] -= 1;
    let b = solve(&j).unwrap();
    let left = a.geometry_record(MAX_BYTES).unwrap();
    let right = b.geometry_record(MAX_BYTES).unwrap();
    let id = Identity::of(&left);
    let net = a.objects().artifacts[0];
    let file = View::check(&left, id, MAX_BYTES).unwrap();
    let network_id = Identity::of(net);
    let limits = laneflow_format::FormatLimits::HARD;
    let mut changed = net.to_vec();
    changed[net.len() - 1] ^= 1;
    for (data, expected) in [
        (net, Identity::of(b.objects().artifacts[0])),
        (&changed[..], network_id),
        (&net[1..], network_id),
    ] {
        assert!(matches!(
            file.inspect_network(data, expected, limits),
            Err(Error::Identity)
        ));
    }
    assert_eq!(a.paths(), b.paths());
    assert_eq!(a.pairs(), b.pairs());
    assert_ne!(left, right);
    assert!(!build(net, &right, id));
    assert!(!build(net, &right, Identity::of(&right)));
    assert!(!build(b.objects().artifacts[0], &left, id));
    // 故意把错误文件也列入清单，确保核对到真实稳定边、站位和转向条件。
    for offset in [76, 100, 116] {
        let mut bad = left.clone();
        bad[offset] ^= 1;
        let changed = Identity::of(&bad);
        assert!(View::check(&bad, changed, MAX_BYTES).is_ok());
        assert!(!build(net, &bad, changed), "错误字段 {offset}");
    }
}
