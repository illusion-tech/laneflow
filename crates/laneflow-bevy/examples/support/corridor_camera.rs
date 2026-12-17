use bevy_ecs::component::Component;
use bevy_math::{Vec2, Vec3};
use bevy_transform::components::Transform;

#[derive(Component, Clone, Debug)]
pub(super) struct Orbit {
    pub focus: Vec3,
    pub distance: f32,
    pub yaw: f32,
    pub elevation: f32,
    extent: f32,
}

impl Orbit {
    pub fn new(min: Vec3, max: Vec3) -> Self {
        let extent = (max - min).max_element().max(10.0);
        Self {
            focus: (min + max) * 0.5,
            distance: extent * 0.9,
            yaw: 0.0,
            elevation: 1.03,
            extent,
        }
    }

    // 鼠标量已经是帧内累计位移，不能再乘 delta_time。
    pub fn apply(&mut self, pan: Vec2, rotate: Vec2, scroll_lines: f32) {
        if !pan.is_finite() || !rotate.is_finite() || !scroll_lines.is_finite() {
            return;
        }
        self.yaw = (self.yaw - rotate.x * 0.004).rem_euclid(std::f32::consts::TAU);
        self.elevation = (self.elevation + rotate.y * 0.004).clamp(0.18, 1.48);
        self.distance =
            (self.distance * libm::expf(-scroll_lines * 0.12)).clamp(12.0, self.extent * 4.0);
        let right = Vec3::new(libm::cosf(self.yaw), 0.0, -libm::sinf(self.yaw));
        let forward = Vec3::new(-libm::sinf(self.yaw), 0.0, -libm::cosf(self.yaw));
        self.focus += (-pan.x * right + pan.y * forward) * (self.distance * 0.0012);
        self.focus = self.focus.clamp(
            Vec3::splat(-self.extent * 4.0),
            Vec3::splat(self.extent * 4.0),
        );
        self.focus.y = 0.0;
    }

    pub fn transform(&self) -> Transform {
        let planar = self.distance * libm::cosf(self.elevation);
        Transform::from_translation(
            self.focus
                + Vec3::new(
                    planar * libm::sinf(self.yaw),
                    self.distance * libm::sinf(self.elevation),
                    planar * libm::cosf(self.yaw),
                ),
        )
        .looking_at(self.focus, Vec3::Y)
    }
}
