/** 挡在一辆车前灯前面的其他车。 */
import { clamp, smooth } from './camera';
import type { CarView } from './traffic';

/** 与着色器 car-light.vert.glsl 中的个数一致。 */
export const MAX_BLOCKERS = 4;
/** 灯光照不到更远处，也很少照到侧面这么大的角度；接近这两个界限的车逐渐不再挡光。 */
const FARTHEST = { full: 28, none: 38 } as const;
const WIDEST = { full: 0.6, none: 0.95 } as const;

/** 坐标以发光的车的前保险杠为原点，向前与向右，单位为米。 */
export interface Blocker {
  /** 车身的中心。 */
  readonly ahead: number;
  readonly right: number;
  /** 从中心指向车头的向量，长度是车长的一半。 */
  readonly towardsX: number;
  readonly towardsY: number;
  /** 0 到 1。 */
  readonly share: number;
}

/** 最近的几辆。车辆进出这个名单时 `share` 已经降到 0，灯光不会跳变。 */
export function blockersOf(
  car: CarView,
  all: readonly CarView[],
  lengthOf: (other: CarView) => number,
): readonly Blocker[] {
  const found: (Blocker & { readonly near: number })[] = [];
  for (const other of all) {
    if (other === car) continue;
    const half = lengthOf(other) / 2;
    const x = other.x - other.dx * half - car.x;
    const z = other.z - other.dz * half - car.z;
    const ahead = x * car.dx + z * car.dz;
    if (ahead < -half || ahead > FARTHEST.none + half) continue;
    const right = z * car.dx - x * car.dz;
    const towardsX = half * (other.dx * car.dx + other.dz * car.dz);
    const towardsY = half * (other.dz * car.dx - other.dx * car.dz);
    const near = ahead - Math.abs(towardsX);
    // 车身最靠近正前方的一侧所在的方向。
    const slope = Math.max(0, Math.abs(right) - Math.abs(towardsY)) / Math.max(ahead + Math.abs(towardsX), 0.5);
    const share = smooth(FARTHEST.none, FARTHEST.full, near) * smooth(WIDEST.none, WIDEST.full, slope);
    if (share > 0) found.push({ ahead, right, towardsX, towardsY, share, near });
  }
  found.sort((a, b) => a.near - b.near);
  const next = found[MAX_BLOCKERS];
  return found.slice(0, MAX_BLOCKERS).map((blocker) => ({
    ...blocker,
    share: blocker.share * (next ? clamp((next.near - blocker.near) / 2) : 1),
  }));
}
