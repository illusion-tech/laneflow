//! 绕焦点转动的镜头：拖动平移，右键旋转，滚轮缩放，移动时带缓动。
use bevy_ecs::component::Component;
use bevy_math::{Vec2, Vec3};
use bevy_transform::components::Transform;

/// 垂直视角（弧度）。视角窄，画面接近沙盘。
pub(crate) const FOV: f32 = 0.42;
/// 比这更近的东西不画（米）。
pub(crate) const NEAR: f32 = 1.0;
const CLOSEST: f32 = 40.0;
/// 手动操作时镜头跟得紧，飞往另一处时慢慢加速、慢慢停下。
const HAND: f32 = 16.0;
const FLIGHT: f32 = 2.6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shot {
    pub focus: Vec3,
    pub distance: f32,
    pub yaw: f32,
    pub elevation: f32,
}

impl Shot {
    /// 俯瞰 `low` 到 `high` 的范围；范围太大时停在还看得清车的高度。
    pub fn over(low: Vec2, high: Vec2) -> Self {
        let middle = (low + high) * 0.5;
        Self {
            focus: Vec3::new(middle.x, 0.0, middle.y),
            distance: (low.distance(high) * 0.92).min(900.0),
            yaw: 0.6,
            elevation: 0.88,
        }
    }

    /// 近看 `at` 处的路口。
    pub fn near(at: Vec3) -> Self {
        Self {
            focus: Vec3::new(at.x, 0.0, at.z),
            distance: 205.0,
            yaw: 0.5,
            elevation: 0.72,
        }
    }

    pub fn transform(&self) -> Transform {
        let planar = self.distance * libm::cosf(self.elevation);
        let away = Vec3::new(
            planar * libm::sinf(self.yaw),
            self.distance * libm::sinf(self.elevation),
            planar * libm::cosf(self.yaw),
        );
        Transform::from_translation(self.focus + away).looking_at(self.focus, Vec3::Y)
    }

    /// 距离按比例插值，远近移动时画面的缩放才均匀。
    fn towards(&self, other: &Self, share: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * share;
        Self {
            focus: self.focus.lerp(other.focus, share),
            distance: self.distance * libm::powf(other.distance / self.distance, share),
            yaw: mix(self.yaw, other.yaw),
            elevation: mix(self.elevation, other.elevation),
        }
    }
}

#[derive(Component, Clone, Debug)]
pub(crate) struct Orbit {
    /// 当前画面。
    pub shown: Shot,
    aim: Shot,
    rate: f32,
    low: Vec2,
    high: Vec2,
}

impl Orbit {
    pub fn new(shot: Shot, low: Vec2, high: Vec2) -> Self {
        Self {
            shown: shot,
            aim: shot,
            rate: HAND,
            low,
            high,
        }
    }

    pub fn fly_to(&mut self, shot: Shot) {
        self.aim = shot;
        self.rate = FLIGHT;
    }

    /// `pan`、`rotate` 是帧内累计的鼠标位移，以窗口高度为 1；不能再乘帧时间。
    pub fn drag(&mut self, pan: Vec2, rotate: Vec2, scroll_lines: f32) {
        let is_still = pan == Vec2::ZERO && rotate == Vec2::ZERO && scroll_lines == 0.0;
        if is_still || !(pan + rotate).is_finite() || !scroll_lines.is_finite() {
            return;
        }
        self.rate = HAND;
        let aim = &mut self.aim;
        aim.yaw -= rotate.x * 4.0;
        aim.elevation = (aim.elevation + rotate.y * 4.0).clamp(0.18, 1.5);
        let farthest = self.low.distance(self.high) * 1.6;
        aim.distance =
            (aim.distance * libm::expf(-scroll_lines * 0.12)).clamp(CLOSEST, farthest.max(CLOSEST));
        // 拖动时焦点处的地面跟着鼠标走。
        let span = 2.0 * libm::tanf(FOV * 0.5) * aim.distance;
        let (sin, cos) = (libm::sinf(aim.yaw), libm::cosf(aim.yaw));
        let step = pan * span / Vec2::new(1.0, libm::sinf(aim.elevation));
        let to = Vec2::new(
            aim.focus.x - step.x * cos - step.y * sin,
            aim.focus.z + step.x * sin - step.y * cos,
        );
        let to = to.clamp(self.low, self.high);
        aim.focus = Vec3::new(to.x, 0.0, to.y);
    }

    pub fn glide(&mut self, seconds: f32) {
        let share = 1.0 - libm::expf(-self.rate * seconds.max(0.0));
        self.shown = self.shown.towards(&self.aim, share);
        // 飞行途中逐渐加快跟随，尾段不拖沓。
        self.rate = (self.rate * libm::expf(seconds * 1.2)).min(HAND);
    }
}
