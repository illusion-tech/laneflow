//! 绕焦点转动的镜头：拖动平移，右键旋转，滚轮缩放，移动时带缓动。
// 各示例用其中一部分。
#![allow(dead_code)]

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
/// 一帧移动超过这么远（米）算跳跃，不算行驶。
const JUMP: f32 = 20.0;
/// 跟车时从车后斜着看：沿路没有楼挡着，偏一点看得出楼的高矮（弧度）。
const LEAN: f32 = 0.3;
/// 车转弯时，镜头跟着转过去的快慢。
const SWING: f32 = 1.4;
/// 鼠标划过一个窗口高度转过的角度（弧度）。
const TURN: f32 = 4.0;
/// 俯角的范围（弧度）：不贴着地面，也不到正上方。
const LOWEST: f32 = 0.18;
const STEEPEST: f32 = 1.5;
/// 滚轮每行按这个比例缩放。
const ZOOM: f32 = 0.12;
/// 最远能拉到范围对角线长的这么多倍，四周留出空地。
const WIDEST: f32 = 1.6;
/// 飞行途中每秒加快的比例。
const HASTEN: f32 = 1.2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shot {
    /// 镜头对准的地面位置。
    pub focus: Vec3,
    /// 镜头到焦点的距离（米）。
    pub distance: f32,
    /// 镜头在焦点的哪一边：从 +Z 转向 +X 的角度（弧度）。
    pub yaw: f32,
    /// 俯角（弧度），0 是平视。
    pub elevation: f32,
}

impl Shot {
    /// 俯瞰 `low` 到 `high` 的范围；范围太大时停在还看得清车的高度。
    pub fn over(low: Vec2, high: Vec2) -> Self {
        /// 离开对角线长的这么多倍，整个范围占满画面。
        const FILLING: f32 = 0.92;
        const FARTHEST: f32 = 900.0;
        let middle = (low + high) * 0.5;
        Self {
            focus: Vec3::new(middle.x, 0.0, middle.y),
            distance: (low.distance(high) * FILLING).min(FARTHEST),
            yaw: 0.6,
            elevation: 0.88,
        }
    }

    /// 从 `yaw` 一侧看，把 `low` 到 `high` 的范围全部放进画面，适合只有一两条街的场景。
    pub fn whole(low: Vec2, high: Vec2, yaw: f32) -> Self {
        /// 窗口的宽高比，和近处放大所需的余量。
        const ASPECT: f32 = 1.6;
        const ROOM: f32 = 1.1;
        let shot = Self {
            yaw,
            elevation: 0.86,
            ..Self::over(low, high)
        };
        let size = high - low;
        let (sin, cos) = (libm::sinf(shot.yaw), libm::cosf(shot.yaw));
        let (sin, cos) = (sin.abs(), cos.abs());
        let across = size.x * cos + size.y * sin;
        let deep = (size.x * sin + size.y * cos) * libm::sinf(shot.elevation);
        let span = (across / ASPECT).max(deep) * ROOM;
        Self {
            distance: span / (2.0 * libm::tanf(FOV * 0.5)),
            ..shot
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

    /// 跟着一辆车时的远近与俯角。方向由车的朝向决定。
    pub fn behind(at: Vec3) -> Self {
        Self {
            distance: 120.0,
            elevation: 0.82,
            ..Self::near(at)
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
    is_following: bool,
    /// 被跟随的车正后方的方位角。
    back: f32,
    /// 镜头偏离正后方多少；右键旋转改的是它。
    lean: f32,
    low: Vec2,
    high: Vec2,
}

impl Orbit {
    pub fn new(shot: Shot, low: Vec2, high: Vec2) -> Self {
        Self {
            shown: shot,
            aim: shot,
            rate: HAND,
            is_following: false,
            back: 0.0,
            lean: LEAN,
            low,
            high,
        }
    }

    pub fn fly_to(&mut self, shot: Shot) {
        // 跟车转过几圈之后，也从近的一边转回去。
        self.shown.yaw = shot.yaw + turn(shot.yaw, self.shown.yaw);
        self.aim = shot;
        self.rate = FLIGHT;
        self.is_following = false;
    }

    /// 飞到一辆朝 `ahead` 行驶的车后面，之后随 `track` 跟着它走，直到拖动平移或飞往别处。
    pub fn follow(&mut self, at: Vec3, ahead: Vec3) {
        self.back = behind(ahead);
        self.lean = LEAN;
        let shot = Shot::behind(at);
        self.fly_to(Shot {
            yaw: self.back + self.lean,
            ..shot
        });
        self.is_following = true;
    }

    /// 不飞过去，直接到位。
    pub fn arrive(&mut self) {
        self.shown = self.aim;
    }

    /// 被跟随的车现在在 `at`，朝 `ahead`。它一下子到了远处时，镜头飞过去。
    pub fn track(&mut self, at: Vec3, ahead: Vec3) {
        if !self.is_following {
            return;
        }
        let at = Vec3::new(at.x, 0.0, at.z);
        if at.distance(self.aim.focus) > JUMP {
            self.rate = FLIGHT;
        }
        self.aim.focus = at;
        self.back = behind(ahead);
    }

    /// `pan`、`rotate` 是帧内累计的鼠标位移，以窗口高度为 1；不能再乘帧时间。
    pub fn drag(&mut self, pan: Vec2, rotate: Vec2, scroll_lines: f32) {
        let is_still = pan == Vec2::ZERO && rotate == Vec2::ZERO && scroll_lines == 0.0;
        if is_still || !(pan + rotate).is_finite() || !scroll_lines.is_finite() {
            return;
        }
        self.rate = HAND;
        self.is_following &= pan == Vec2::ZERO;
        let aim = &mut self.aim;
        aim.yaw -= rotate.x * TURN;
        self.lean -= rotate.x * TURN;
        aim.elevation = (aim.elevation + rotate.y * TURN).clamp(LOWEST, STEEPEST);
        let farthest = self.low.distance(self.high) * WIDEST;
        aim.distance =
            (aim.distance * libm::expf(-scroll_lines * ZOOM)).clamp(CLOSEST, farthest.max(CLOSEST));
        if pan == Vec2::ZERO {
            return;
        }
        // 拖动时焦点处的地面跟着鼠标走。
        let span = 2.0 * libm::tanf(FOV * 0.5) * aim.distance;
        let (sin, cos) = (libm::sinf(aim.yaw), libm::cosf(aim.yaw));
        let step = pan * span / Vec2::new(1.0, libm::sinf(aim.elevation));
        let to = Vec2::new(
            aim.focus.x - step.x * cos - step.y * sin,
            aim.focus.z + step.x * sin - step.y * cos,
        );
        let to = to.clamp(self.low, self.high);
        // 高度不变：路不一定在零高程上。
        aim.focus = Vec3::new(to.x, aim.focus.y, to.y);
    }

    pub fn glide(&mut self, seconds: f32) {
        if self.is_following {
            let left = turn(self.aim.yaw, self.back + self.lean);
            self.aim.yaw += left * (1.0 - libm::expf(-SWING * seconds.max(0.0)));
        }
        let share = 1.0 - libm::expf(-self.rate * seconds.max(0.0));
        self.shown = self.shown.towards(&self.aim, share);
        // 飞行途中逐渐加快跟随，尾段不拖沓。
        self.rate = (self.rate * libm::expf(seconds * HASTEN)).min(HAND);
    }
}

/// 朝 `ahead` 行驶的车，正后方的方位角。
fn behind(ahead: Vec3) -> f32 {
    libm::atan2f(-ahead.x, -ahead.z)
}

/// 从方位角 `from` 转到 `to` 的较短一边。
fn turn(from: f32, to: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (to - from + PI).rem_euclid(TAU) - PI
}
