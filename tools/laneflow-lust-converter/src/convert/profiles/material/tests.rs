use super::*;
use crate::convert::profiles::select_passenger_vtypes;
use crate::sumo::parse_vtypes_xml;

fn source_rows() -> Vec<SumoVType> {
    let xml = include_str!("../../../../tests/fixtures/minimal/vtypes.add.xml");
    let mut source = select_passenger_vtypes(&parse_vtypes_xml(xml).unwrap()).unwrap();
    for vehicle in &mut source {
        vehicle.geometry_parameters.clear();
    }
    source
}

#[test]
fn binds_by_exact_id_and_preserves_individual_dynamics() {
    let mut source = source_rows();
    source.reverse();
    let mut material = ROWS.to_vec();
    material.rotate_left(2);
    let rows = bind_rows(&source, &material).unwrap();
    assert_eq!(rows.len(), 6);
    let (a, b) = (&rows[1], &rows[2]);
    assert_eq!((&*a.id, &*b.id), ("sumo:passenger2a", "sumo:passenger2b"));
    assert_eq!(a.geometry, b.geometry);
    assert_eq!((a.length, b.length), (4.5, 4.5));
    assert_eq!((a.max_acceleration, b.max_acceleration), (3.0, 2.8));
    assert_eq!((a.min_gap, b.min_gap), (1.5, 1.0));
}

fn rejected(source: &[SumoVType], material: &[Row], id: &str, rule: &str) {
    let error = bind_rows(source, material).unwrap_err().to_string();
    assert!(error.contains(id) && error.contains(rule), "{error}");
}

#[test]
fn material_and_source_identity_fail_closed() {
    let mut src = source_rows();
    rejected(&src[1..], ROWS, "passenger1", "missing passenger vType");
    let mut duplicate = src.clone();
    duplicate.push(src[2].clone());
    rejected(&duplicate, ROWS, "passenger2b", "duplicate passenger vType");
    rejected(&src, &ROWS[1..], "passenger1", "missing geometry material");
    let mut rows = ROWS.to_vec();
    rows.push(ROWS[2]);
    rejected(&src, &rows, "passenger2b", "duplicate geometry material");
    rows.last_mut().unwrap().id = "passenger6";
    rejected(&src, &rows, "passenger6", "unexpected geometry material");

    // 此差异会在 binary64 和毫米量化时消失，来源绑定仍须拒绝。
    src[1].length = "4.500000000000000001".parse().unwrap();
    rejected(&src, ROWS, "passenger2a", "source length");
    let mut src = source_rows();
    src[1]
        .geometry_parameters
        .insert("width_m".into(), "2".into());
    rejected(
        &src,
        ROWS,
        "passenger2a",
        "conflicting explicit laneflow.geometry.width_m",
    );
    src[1].v_class = "bus".into();
    rejected(&src, ROWS, "passenger2a", "class");
}

#[test]
fn rejects_nonphysical_values_after_wire_quantization() {
    let src = source_rows();
    let check = |update: fn(&mut RigidTwoAxleGeometryInput), field| {
        let mut material = ROWS.to_vec();
        update(&mut material[1].geometry);
        rejected(&src, &material, "passenger2a", field);
    };
    check(|g| g.rear_overhang_m = 0.000_4, "rear overhang");
    check(|g| g.wheelbase_m = 3.601_9, "front overhang");
    check(|g| g.bottom_height_m = -0.319_9, "ground clearance");
    check(|g| g.width_m = 1., "width");
    check(|g| g.wheelbase_m = f64::NAN, "wheelbase");
    check(
        |g| g.max_steering_angle_rad = f64::MIN_POSITIVE,
        "max steering angle",
    );
    check(|g| g.max_steering_rate_rad_s = 0., "max steering rate");
}
