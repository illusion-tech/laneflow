//! 已提交位姿到 Bevy Transform：前保险杠为原点，`-Z` 沿车道方向。
use bevy_math::Vec3;
use bevy_transform::components::Transform;
use laneflow_spatial::CanonicalPoseF32;

pub(super) fn transform_from_pose(pose: CanonicalPoseF32) -> Result<Transform, &'static str> {
    let position = pose.position();
    let tangent = pose.tangent();
    let up = pose.up();
    transform_from_axes(
        Vec3::new(position.x(), position.y(), position.z()),
        Vec3::new(tangent.x(), tangent.y(), tangent.z()),
        Vec3::new(up.x(), up.y(), up.z()),
    )
}

pub(super) fn transform_from_axes(
    position: Vec3,
    tangent: Vec3,
    up: Vec3,
) -> Result<Transform, &'static str> {
    if !position.is_finite()
        || !tangent.is_finite()
        || !up.is_finite()
        || tangent.length_squared() <= f32::EPSILON
        || up.length_squared() <= f32::EPSILON
        || tangent.cross(up).length_squared() <= f32::EPSILON
    {
        return Err("位姿 position/tangent/up 非有限或退化");
    }
    let transform = Transform::from_translation(position).looking_to(tangent, up);
    if !transform.rotation.is_finite() {
        return Err("转换后旋转非有限");
    }
    Ok(transform)
}
