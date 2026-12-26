/**
 * 车身怎样跟着车头转弯。模拟给出前保险杠中点的位置与那里车道的方向，不含车身的朝向，这里按车轮不侧滑的
 * 条件推算：后轮只沿车身的方向滚动，因此转弯时后轴走在车头轨迹的内侧。
 */

/** 前轴与后轴到前保险杠的距离，单位为米。 */
export interface Axles {
  readonly front: number;
  readonly rear: number;
}

/** 单位向量。 */
export interface Direction {
  readonly dx: number;
  readonly dz: number;
}

/**
 * 前保险杠沿直线移动 `(x, z)` 之后车身的朝向。朝向与移动方向的夹角 `a` 满足 `da/ds = -sin(a) / rear`，
 * 解为 `tan(a / 2)` 随路程按指数减小，因此结果几乎不受每帧移动多远的影响。
 */
export function follow({ dx, dz }: Direction, x: number, z: number, { rear }: Axles): Direction {
  const distance = Math.hypot(x, z);
  if (distance === 0) return { dx, dz };
  const angle = Math.atan2(dx * z - dz * x, dx * x + dz * z);
  const left = 2 * Math.atan(Math.tan(angle / 2) * Math.exp(-distance / rear));
  const turned = angle - left;
  const [c, s] = [Math.cos(turned), Math.sin(turned)];
  return { dx: c * dx - s * dz, dz: s * dx + c * dz };
}

/** 前保险杠朝 `course` 移动时前轮的偏角，单位为弧度。 */
export function steerOf({ dx, dz }: Direction, course: Direction, { front, rear }: Axles): number {
  const sideways = dx * course.dz - dz * course.dx;
  const ahead = dx * course.dx + dz * course.dz;
  return Math.atan2(sideways * (rear - front), ahead * rear);
}
