//! 车辆模型、车身朝向与镜头：舞台里不需要窗口就能检查的部分。
use bevy_math::{Vec2, Vec3, Vec3Swizzles};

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

/// 路可以高于或低于零高程。飞往另一处的途中拖动，镜头仍然落在目标的高度上。
#[test]
fn panning_keeps_the_height_the_camera_is_heading_for() {
    let (low, high) = (Vec2::ZERO, Vec2::new(200.0, 100.0));
    for level in [120.0, -120.0] {
        let whole = Shot {
            focus: Vec3::new(100.0, level, 50.0),
            ..Shot::whole(low, high, 0.5)
        };
        // 近景对准坡上的一处，比全景的焦点高。
        let close = Shot {
            focus: Vec3::new(60.0, level + 8.0, 40.0),
            distance: 60.0,
            ..whole
        };
        for (from, to) in [(whole, close), (close, whole)] {
            let mut orbit = Orbit::new(from, low, high);
            orbit.fly_to(to);
            for _ in 0..5 {
                orbit.glide(1.0 / 60.0);
            }
            assert!((orbit.shown.focus.y - to.focus.y).abs() > 1.0);
            orbit.drag(Vec2::new(0.01, 0.0), Vec2::ZERO, 0.0);
            for _ in 0..240 {
                orbit.glide(1.0 / 60.0);
            }
            let moved = orbit.shown.focus - to.focus;
            assert!(moved.y.abs() < 0.01, "{moved}");
            assert!((0.1..5.0).contains(&moved.xz().length()), "{moved}");
        }
    }
}

#[test]
fn the_camera_follows_a_car_from_behind_until_it_is_moved_away() {
    let (low, high) = (Vec2::ZERO, Vec2::new(1_000.0, 800.0));
    let start = Shot::over(low, high);
    let mut orbit = Orbit::new(start, low, high);
    let gap = |orbit: &Orbit, at: Vec3| orbit.shown.focus.distance(Vec3::new(at.x, 0.0, at.z));
    // 镜头朝向与车头方向在水平面内的夹角。
    let aside = |orbit: &Orbit, ahead: Vec3| {
        let sight = *orbit.shown.transform().forward();
        Vec3::new(sight.x, 0.0, sight.z).angle_between(ahead)
    };
    let fly = |orbit: &mut Orbit, at: Vec3, ahead: Vec3, frames: usize| {
        for _ in 0..frames {
            orbit.track(at, ahead);
            orbit.glide(1.0 / 60.0);
        }
    };
    // 没有跟随时，车走车的。
    fly(&mut orbit, Vec3::X, Vec3::X, 60);
    assert_eq!(orbit.shown, start);

    // 每秒 15 米，绕半径 30 米的圈开三圈：飞到之后一直贴着车，从车后斜着看。
    let (radius, centre) = (30.0, Vec3::new(300.0, 0.5, 300.0));
    let car = |frame: usize| {
        let angle = frame as f32 * 0.25 / radius;
        let out = Vec3::new(libm::cosf(angle), 0.0, libm::sinf(angle));
        (centre + out * radius, Vec3::new(-out.z, 0.0, out.x))
    };
    let (at, ahead) = car(0);
    orbit.follow(at, ahead);
    for frame in 1..=2_300 {
        let (at, ahead) = car(frame);
        orbit.track(at, ahead);
        if frame == 1_500 {
            // 缩放不打断跟随。
            orbit.drag(Vec2::ZERO, Vec2::ZERO, 2.0);
        }
        orbit.glide(1.0 / 60.0);
        if frame > 300 {
            assert!(gap(&orbit, at) < 1.5);
            assert!(aside(&orbit, ahead) < 1.0, "{}", aside(&orbit, ahead));
        }
    }

    // 车从入口重新出发：镜头飞过去，不是一帧跳到；停下后看着车头前方。
    let entry = Vec3::new(900.0, 0.5, 100.0);
    fly(&mut orbit, entry, Vec3::Z, 1);
    assert!(gap(&orbit, entry) > 400.0);
    fly(&mut orbit, entry, Vec3::Z, 480);
    assert!(gap(&orbit, entry) < 0.5 && aside(&orbit, Vec3::Z) < 0.35);

    // 右键旋转改变观看的角度，并保持下去。
    orbit.drag(Vec2::ZERO, Vec2::new(0.25, 0.0), 0.0);
    fly(&mut orbit, entry, Vec3::Z, 480);
    assert!((0.65..1.35).contains(&aside(&orbit, Vec3::Z)));

    // 飞往别处时从近的一边转过去，不倒转跟车时绕过的圈。
    orbit.fly_to(start);
    let swing = (orbit.shown.yaw - start.yaw).abs();
    assert!(swing <= std::f32::consts::PI, "{swing}");

    // 平移之后不再跟着。
    orbit.follow(entry, Vec3::Z);
    fly(&mut orbit, entry, Vec3::Z, 480);
    orbit.drag(Vec2::new(0.2, 0.0), Vec2::ZERO, 0.0);
    fly(&mut orbit, centre, Vec3::X, 300);
    assert!(gap(&orbit, centre) > 400.0);
}
