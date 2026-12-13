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

fn rejected(source: &[SumoVType], material: &[Row], fault: ModelFault, id: &str) -> Error {
    let error = bind_rows(source, material).unwrap_err();
    assert_eq!(error.model_fault(), Some((fault, vec![id])), "{error}");
    error
}

#[test]
fn material_and_source_identity_fail_closed() {
    let mut src = source_rows();
    rejected(&src[1..], ROWS, ModelFault::VTypeMissing, "passenger1");
    let mut duplicate = src.clone();
    duplicate.push(src[2].clone());
    rejected(&duplicate, ROWS, ModelFault::VTypeDuplicate, "passenger2b");
    rejected(
        &src,
        &ROWS[1..],
        ModelFault::MaterialRowMissing,
        "passenger1",
    );
    let mut rows = ROWS.to_vec();
    rows.push(ROWS[2]);
    rejected(&src, &rows, ModelFault::MaterialRowDuplicate, "passenger2b");
    rows.last_mut().unwrap().id = "passenger6";
    rejected(&src, &rows, ModelFault::MaterialRowUnexpected, "passenger6");

    // 此差异会在 binary64 和毫米量化时消失，来源绑定仍须拒绝。
    src[1].length = "4.500000000000000001".parse().unwrap();
    rejected(&src, ROWS, ModelFault::MaterialLengthDiffers, "passenger2a");
    let mut src = source_rows();
    src[1]
        .geometry_parameters
        .insert("width_m".into(), "2".into());
    rejected(
        &src,
        ROWS,
        ModelFault::MaterialExplicitGeometry,
        "passenger2a",
    );
    src[1].v_class = "bus".into();
    rejected(&src, ROWS, ModelFault::VTypeClassBus, "passenger2a");
}

#[test]
fn rejects_nonphysical_values_after_wire_quantization() {
    let src = source_rows();
    // 同一类别下违反的是哪一条规则，由说明文字区分。
    let check = |update: fn(&mut RigidTwoAxleGeometryInput), fault, rule: &str| {
        let mut material = ROWS.to_vec();
        update(&mut material[1].geometry);
        let error = rejected(&src, &material, fault, "passenger2a");
        assert!(error.to_string().contains(rule), "{error}");
    };
    let (margin, geometry) = (
        ModelFault::MaterialPhysicalMargin,
        ModelFault::MaterialGeometryInvalid,
    );
    check(|g| g.rear_overhang_m = 0.000_4, margin, "rear overhang");
    check(|g| g.wheelbase_m = 3.601_9, margin, "front overhang");
    check(|g| g.bottom_height_m = -0.319_9, margin, "ground clearance");
    check(|g| g.width_m = 1., geometry, "width");
    check(|g| g.wheelbase_m = f64::NAN, geometry, "wheelbase");
    check(
        |g| g.max_steering_angle_rad = f64::MIN_POSITIVE,
        margin,
        "max steering angle",
    );
    check(
        |g| g.max_steering_rate_rad_s = 0.,
        margin,
        "max steering rate",
    );
}
