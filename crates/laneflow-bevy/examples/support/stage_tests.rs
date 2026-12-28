//! 车辆模型、车身朝向与镜头：舞台里不需要窗口就能检查的部分。
use bevy_math::{Vec2, Vec3};

use super::{
    orbit::{Orbit, Shot},
    vehicle_body::VehicleBody,
    vehicle_models::{Detail, Models},
};

const LENGTH: f32 = 4.5;

#[test]
fn vehicle_models_face_forward_with_the_origin_at_the_front_bumper() {
    let models = Models::read().unwrap();
    let paint = [0.2, 0.4, 0.6];
    for index in 0..Models::COUNT {
        for detail in [Detail::Near, Detail::Far] {
            let model = models.model(index, detail, LENGTH, paint).unwrap();
            let all = || model.body.positions.iter().chain(&model.lamps.positions);
            let low = all().copied().fold(Vec3::MAX, Vec3::min);
            let high = all().copied().fold(Vec3::MIN, Vec3::max);
            assert!(low.z.abs() < 0.05 && (high.z - LENGTH).abs() < 0.05);
            assert!(low.y.abs() < 0.05 && (1.0..2.0).contains(&high.y));
            assert!((high.x + low.x).abs() < 0.1 && high.x - low.x < 2.3);
            assert!(model.body.colors.contains(&paint));
            for shape in [&model.body, &model.lamps] {
                assert_eq!(shape.positions.len(), shape.normals.len());
                assert_eq!(shape.positions.len(), shape.colors.len());
                assert!(!shape.indices.is_empty() && shape.indices.len().is_multiple_of(3));
                let count = shape.positions.len() as u32;
                assert!(shape.indices.iter().all(|index| *index < count));
            }
            // 车头灯在前，尾灯在后。
            let is_near = |z: f32, front: bool| if front { z < 1.2 } else { z > LENGTH - 1.2 };
            for (at, color) in model.lamps.positions.iter().zip(&model.lamps.colors) {
                assert!(is_near(at.z, color[2] > 0.5), "{at} {color:?}");
            }
        }
    }
}

#[test]
fn the_body_turns_about_its_rear_axle() {
    let mut body = VehicleBody::new(LENGTH);
    assert_eq!(body.follow(Vec3::ZERO, Vec3::X), Vec3::X);
    // 沿半径 9 米的圆弧左转 90 度，再直行。
    let radius = 9.0;
    let steps = 200;
    let mut last = Vec3::X;
    let mut widest: f32 = 0.0;
    for step in 1..=steps {
        let angle = std::f32::consts::FRAC_PI_2 * step as f32 / steps as f32;
        let (sin, cos) = (libm::sinf(angle), libm::cosf(angle));
        let front = Vec3::new(radius * sin, 0.0, radius * (cos - 1.0));
        let ahead = Vec3::new(cos, 0.0, -sin);
        let heading = body.follow(front, ahead);
        assert!((heading.length() - 1.0).abs() < 1.0e-4);
        // 车身比车道方向转得晚，但一直朝同一边转。
        assert!(heading.cross(ahead).y >= -1.0e-4);
        assert!(last.cross(heading).y >= -1.0e-5);
        widest = widest.max(heading.angle_between(ahead));
        last = heading;
    }
    assert!((0.2..0.5).contains(&widest), "{widest}");
    let corner = Vec3::new(radius, 0.0, -radius);
    for step in 1..=200 {
        last = body.follow(corner + Vec3::NEG_Z * step as f32 * 0.1, Vec3::NEG_Z);
    }
    assert!(last.angle_between(Vec3::NEG_Z) < 0.01);
    // 隐藏一段时间后在别处出现：直接对准车道。
    assert_eq!(body.follow(Vec3::X * 500.0, Vec3::Z), Vec3::Z);
}

#[test]
fn the_camera_stays_in_range_and_settles_on_its_target() {
    let (low, high) = (Vec2::ZERO, Vec2::new(1_000.0, 800.0));
    let start = Shot::over(low, high);
    let mut orbit = Orbit::new(start, low, high);
    orbit.drag(Vec2::ZERO, Vec2::ZERO, 0.0);
    orbit.glide(0.0);
    assert_eq!(orbit.shown, start);
    let near = Shot::near(Vec3::new(300.0, 2.0, 200.0));
    orbit.fly_to(near);
    for _ in 0..240 {
        orbit.glide(1.0 / 60.0);
    }
    assert!(orbit.shown.focus.distance(near.focus) < 0.5);
    assert!((orbit.shown.distance - near.distance).abs() < 0.5);
    for (pan, scroll) in [(Vec2::splat(50.0), 500.0), (Vec2::splat(-50.0), -500.0)] {
        orbit.drag(pan, pan, scroll);
        for _ in 0..600 {
            orbit.glide(1.0 / 60.0);
        }
        let shot = orbit.shown;
        assert!(shot.focus.x >= 0.0 && shot.focus.x <= 1_000.0);
        assert!(shot.focus.z >= 0.0 && shot.focus.z <= 800.0);
        assert!((39.0..2_100.0).contains(&shot.distance));
        assert!(shot.transform().is_finite() && shot.transform().translation.y > 0.0);
    }
    orbit.drag(Vec2::NAN, Vec2::ZERO, 1.0);
    orbit.glide(1.0);
    assert!(orbit.shown.transform().is_finite());
}
