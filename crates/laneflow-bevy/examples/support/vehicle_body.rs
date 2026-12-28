//! 车身朝向。LaneFlow 给出前保险杠的位置与车道方向；车身绕后轴转，由宿主推算。
use bevy_math::Vec3;

/// 后轴到前保险杠的距离占车长的比例。
const REAR_AXLE: f32 = 0.785;
/// 一次移动超过这么远（米）就当作重新出现，直接对准车道。
const JUMP: f32 = 3.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct VehicleBody {
    rear: f32,
    front: Option<Vec3>,
    heading: Vec3,
}

impl VehicleBody {
    pub fn new(length: f32) -> Self {
        Self {
            rear: length * REAR_AXLE,
            front: None,
            heading: Vec3::NEG_Z,
        }
    }

    /// 前保险杠到了 `front`、车道方向为 `ahead` 时车身的朝向：后轮不侧滑，只跟着向前滚。
    pub fn follow(&mut self, front: Vec3, ahead: Vec3) -> Vec3 {
        self.heading = match self.front {
            Some(last) if last.distance(front) < JUMP => {
                (front - (last - self.heading * self.rear)).normalize_or(ahead)
            }
            _ => ahead,
        };
        self.front = Some(front);
        self.heading
    }
}
