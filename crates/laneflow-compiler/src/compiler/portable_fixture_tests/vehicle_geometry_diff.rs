use crate::RigidTwoAxleGeometryInput;

fn input() -> RigidTwoAxleGeometryInput {
    RigidTwoAxleGeometryInput {
        wheelbase_m: 2.6,
        track_width_m: 1.601,
        reference_height_m: 0.55,
        rear_overhang_m: 0.,
        width_m: 1.901,
        bottom_height_m: -0.3,
        top_height_m: 1.5,
        max_steering_angle_rad: 0.6,
        max_steering_rate_rad_s: 0.6,
    }
}

#[test]
fn geometry_admission_preserves_signed_height_quantization_and_never_raises_limits() {
    for source in [
        0.,
        -0.,
        f64::from_bits(1),
        f64::from(0.5_f32).next_down(),
        0.5,
        0.5_f64.next_up(),
        0.6,
        std::f64::consts::FRAC_PI_2.next_down(),
    ] {
        let geometry = RigidTwoAxleGeometryInput {
            max_steering_angle_rad: source,
            max_steering_rate_rad_s: source,
            ..input()
        }
        .canonical(4_500)
        .unwrap();
        for rounded in [
            geometry.max_steering_angle_rad,
            geometry.max_steering_rate_rad_s,
        ] {
            assert!(!rounded.is_sign_negative());
            assert!(f64::from(rounded) <= source && source < f64::from(rounded.next_up()));
        }
        assert_eq!(geometry.track_width_mm, 1601);
        assert_eq!(geometry.bottom_height_mm, -300);
        assert_eq!(geometry.rear_overhang_mm, 0);
    }
    assert_eq!(
        RigidTwoAxleGeometryInput {
            max_steering_rate_rad_s: f64::MAX,
            ..input()
        }
        .canonical(4_500)
        .unwrap()
        .max_steering_rate_rad_s,
        f32::MAX
    );
    for (source, field) in [
        (
            RigidTwoAxleGeometryInput {
                wheelbase_m: 4.501,
                ..input()
            },
            0,
        ),
        (
            RigidTwoAxleGeometryInput {
                width_m: 1.600,
                ..input()
            },
            4,
        ),
        (
            RigidTwoAxleGeometryInput {
                top_height_m: -0.3,
                ..input()
            },
            6,
        ),
        (
            RigidTwoAxleGeometryInput {
                max_steering_angle_rad: std::f64::consts::FRAC_PI_2,
                ..input()
            },
            7,
        ),
        (
            RigidTwoAxleGeometryInput {
                max_steering_rate_rad_s: -f64::from_bits(1),
                ..input()
            },
            8,
        ),
        (
            RigidTwoAxleGeometryInput {
                max_steering_rate_rad_s: f64::INFINITY,
                ..input()
            },
            8,
        ),
    ] {
        assert_eq!(source.canonical(4_500).unwrap_err().field_index(), field);
    }
}
