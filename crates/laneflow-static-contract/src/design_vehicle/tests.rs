use super::*;

const ROAD: DesignVehicle = DesignVehicle {
    width_mm: 2100,
    front_mm: 4600,
    rear_mm: 1500,
    length_mm: 5400,
};
const MIN: VehicleMinimums = VehicleMinimums {
    front_mm: 1800,
    rear_mm: 350,
};

#[test]
fn upper_and_lower_round_in_opposite_directions_before_forming_length() {
    let v = DesignVehicle::from_metres(2.1007, 4.6007, 1.5007, None).unwrap();
    assert_eq!(
        v,
        DesignVehicle {
            length_mm: 6100,
            ..ROAD
        }
    );
    assert_eq!(
        DesignVehicle::from_metres(2.1007, 4.6007, 1.5007, Some(5.4007)),
        Ok(ROAD)
    );
    assert_eq!(VehicleMinimums::from_metres(1.7991, 0.3491), Ok(MIN));
    assert_eq!(VehicleMinimums::from_metres(1.8, 0.35), Ok(MIN));
    assert_eq!(
        VehicleMinimums::from_metres(0.0001, 0.0),
        Ok(VehicleMinimums {
            front_mm: 1,
            rear_mm: 0
        })
    );
    assert_eq!(
        DesignVehicle::from_metres(2.0, 4.6007, 1.5007, Some(6.101)),
        Err(DimensionField::Length)
    );
}

#[test]
fn invalid_numbers_and_sums_do_not_wrap_or_saturate() {
    for bad in [
        -0.0001,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        4_294_967.296,
    ] {
        assert_eq!(
            DesignVehicle::from_metres(bad, 1., 1., None),
            Err(DimensionField::Width)
        );
        assert_eq!(
            VehicleMinimums::from_metres(1., bad),
            Err(DimensionField::Rear)
        );
    }
    assert_eq!(
        VehicleMinimums::from_metres(4_294_967.295_5, 0.),
        Err(DimensionField::Front)
    );
    assert_eq!(
        DesignVehicle::from_metres(1., 3_000_000., 2_000_000., None),
        Err(DimensionField::Length)
    );
    let wide = DesignVehicle::from_metres(1., 3_000_000., 2_000_000., Some(3_500_000.)).unwrap();
    assert_eq!(wide.intersection(wide), wide);
    let error = wide
        .validate(VehicleMinimums {
            front_mm: 3_000_000_000,
            rear_mm: 2_000_000_000,
        })
        .unwrap_err();
    assert_eq!(error.bound_mm, 5_000_000_000);
    assert_eq!(error.field, DimensionField::Length);
    assert!(VehicleDimensions::new(1, 1000, 1000).is_err());
    assert!(VehicleDimensions::new(1, u32::MAX, u32::MAX).is_err());
    assert!(
        ROAD.validate(VehicleMinimums { front_mm: 0, ..MIN })
            .is_err()
    );
    assert!(
        ROAD.validate(VehicleMinimums {
            rear_mm: 1501,
            ..MIN
        })
        .is_err()
    );
}

#[test]
fn admission_is_inclusive_and_reports_first_failed_component() {
    use DimensionField::*;
    use DimensionLimit::*;
    for (width, length, rear) in [(2100, 5400, 800), (2100, 5400, 1500), (2100, 2150, 350)] {
        ROAD.admit(MIN, VehicleDimensions::new(width, length, rear).unwrap())
            .unwrap();
    }
    for (width, length, rear, field, limit, actual_mm, bound_mm) in [
        (2101, 6102, 1501, Width, Maximum, 2101, 2100),
        (2100, 6102, 1501, Front, Maximum, 4601, 4600),
        (2100, 2149, 350, Front, Minimum, 1799, 1800),
        (2100, 5401, 1501, Rear, Maximum, 1501, 1500),
        (2100, 2149, 349, Rear, Minimum, 349, 350),
        (2100, 5401, 801, Length, Maximum, 5401, 5400),
    ] {
        let err = ROAD
            .admit(MIN, VehicleDimensions::new(width, length, rear).unwrap())
            .unwrap_err();
        assert_eq!(
            err,
            DimensionError {
                field,
                limit,
                actual_mm,
                bound_mm
            }
        );
    }
}

#[test]
fn opposing_longitudinal_extremes_recap_length_and_keep_path_limits() {
    let other = DesignVehicle {
        front_mm: 4000,
        rear_mm: 2500,
        length_mm: 6400,
        ..ROAD
    };
    let first = DesignVehicle {
        rear_mm: 1000,
        ..ROAD
    };
    let cap = first.intersection(other);
    assert_eq!(cap.length_mm, 5000);
    let tight = DesignVehicle {
        width_mm: 2099,
        length_mm: 4900,
        ..cap
    };
    cap.check_tightening(MIN, tight).unwrap();
    assert_eq!(tight.union(cap), cap);
    assert!(tight.check_tightening(MIN, cap).is_err());
    let actual = VehicleDimensions::new(2100, 4900, 900).unwrap();
    assert!(cap.admit(MIN, actual).is_ok());
    assert_eq!(
        tight.admit(MIN, actual).unwrap_err().field,
        DimensionField::Width
    );
    assert_eq!(first.union(other).length_mm, 6400);
}

#[test]
fn protection_range_checks_both_ends_independent_of_length_cap() {
    for origin in [PassageOrigin::Author, PassageOrigin::Tool] {
        let all = ROAD.coverage(MIN, origin);
        all.covers(MIN, ROAD).unwrap();
        for short in [
            PassageCoverage {
                width_mm: 2099,
                ..all
            },
            PassageCoverage {
                front_mm: [1801, 4600],
                ..all
            },
            PassageCoverage {
                front_mm: [1800, 4599],
                ..all
            },
            PassageCoverage {
                rear_mm: [351, 1500],
                ..all
            },
            PassageCoverage {
                rear_mm: [350, 1499],
                ..all
            },
        ] {
            assert!(short.covers(MIN, ROAD).is_err());
        }
    }
}
