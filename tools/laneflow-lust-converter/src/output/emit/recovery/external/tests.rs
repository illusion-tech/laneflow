use super::*;
use crate::convert::profiles::VehicleProfiles;
use crate::convert::routes::compiled::checked_revision;
use crate::convert::topology::{TopologyConvertOptions, convert_static_from_inputs};

#[test]
fn valid_lfca_with_changed_signal_semantics_fails_the_original_source_check() {
    const NET: &str = include_str!("../../../../../tests/fixtures/minimal/t-junction.net.xml");
    const TLL: &str = include_str!("../../../../../tests/fixtures/minimal/t-junction.tll.xml");
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let compile = |net: &str, signals: &str| {
        convert_static_from_inputs(
            net,
            signals,
            &profiles,
            ["<routes/>"; 3],
            &TopologyConvertOptions::default(),
            geom::ReportSource::unverified_unknown(),
        )
        .unwrap()
    };
    let (original, observation) = observe::capture_source(|| compile(NET, TLL));
    let limits = CompileProfile::single_network_1m_stable_entities();
    let bytes = observation.source_module.unwrap();
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(
        re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, &bytes, None).unwrap(),
    )
    .unwrap();
    let output = Compiler::new().compile(unit.build().unwrap()).unwrap();
    let check = |lfca: &[u8]| check_published_bindings(&output, &checked_revision(lfca).unwrap());
    check(&original.topology.network_lfca).unwrap();
    let color = |xml: &str| xml.replace(r#"state="Gr""#, r#"state="rr""#);
    let wrong = compile(&color(NET), &color(TLL));
    assert!(
        check(&wrong.topology.network_lfca)
            .unwrap_err()
            .to_string()
            .contains("phase states")
    );
    let swapped = NET
        .replace(r#"linkIndex="0""#, r#"linkIndex="second""#)
        .replace(r#"linkIndex="1""#, r#"linkIndex="0""#)
        .replace(r#"linkIndex="second""#, r#"linkIndex="1""#);
    let wrong = compile(&swapped, TLL);
    assert!(check(&wrong.topology.network_lfca).is_err());
}
