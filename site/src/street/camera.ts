/** 滚动位置与镜头：从沙盘俯视，落到街口，再升到路网图上方。 */
import { PerspectiveCamera, Vector3 } from 'three';
import type { CityShape } from './city';
import type { CarView } from './traffic';

const RADIANS = Math.PI / 180;

/** 旅程按滚动量划分：停在沙盘、下降、停在街口、上升、停在路网图。 */
const HOLD = { model: 0.06, street: [0.42, 0.57], plan: 0.94 } as const;
/** 三个视角在旅程中的位置。 */
export const VIEW_SPOTS = [0, (HOLD.street[0] + HOLD.street[1]) / 2, 1] as const;

export function clamp(value: number, low = 0, high = 1): number {
  return Math.min(high, Math.max(low, value));
}

export function mix(from: number, to: number, share: number): number {
  return from + (to - from) * share;
}

export function smooth(from: number, to: number, value: number): number {
  const share = clamp((value - from) / (to - from));
  return share * share * (3 - 2 * share);
}

/** 滚动量（0 到 1）对应的阶段：0 沙盘、1 街口、2 路网图。 */
export function stageAt(scrolled: number): number {
  const [arrive, leave] = HOLD.street;
  if (scrolled < arrive) return smooth(HOLD.model, arrive, scrolled);
  return 1 + smooth(leave, HOLD.plan, scrolled);
}

/** 镜头的一个机位。角度的单位为度。 */
export interface Pose {
  /** 注视的地点。 */
  readonly x: number;
  readonly y: number;
  readonly z: number;
  /** 从正南起算的方位角与俯角。 */
  readonly azimuth: number;
  readonly elevation: number;
  /** 注视点处窗口的高度，单位为米。 */
  readonly height: number;
  readonly fov: number;
  /** 注视点在画面上的位置，单位为 CSS 像素。 */
  readonly screenX: number;
  readonly screenY: number;
}

export type Poses = readonly [Pose, Pose, Pose];

/** 访客的动作带来的偏转，单位为弧度。 */
export interface Sway {
  readonly azimuth: number;
  readonly elevation: number;
  /** 拖动沙盘转过的角度。 */
  readonly spin: number;
}

export interface Projected {
  readonly x: number;
  readonly y: number;
  readonly isAhead: boolean;
}

export class JourneyCamera {
  readonly camera = new PerspectiveCamera(20, 1, 1, 1_000);
  readonly #point = new Vector3();
  #width = 1;
  /** 机位按窗口的高度安排；画面可以更高，多出的部分向下延伸。单位为 CSS 像素。 */
  #shown = 1;
  #height = 1;

  resize(width: number, shown: number, height: number): void {
    this.#width = width;
    this.#shown = shown;
    this.#height = height;
  }

  /** 移到旅程的 `stage` 处，返回街景此刻的样子。 */
  move(poses: Poses, stage: number, sway: Sway): CityShape {
    const isClimbing = stage >= 1;
    const share = isClimbing ? stage - 1 : stage;
    const [from, to] = isClimbing ? [poses[1], poses[2]] : [poses[0], poses[1]];
    const between = (key: keyof Pose): number => mix(from[key], to[key], share);

    // 越靠近路网图，访客的动作影响越小。
    const calm = isClimbing ? 1 - share * 0.999 : mix(1, 0.75, share);
    // 上升时先抬高再低头，街道在画面中停留得更久。
    const look = isClimbing ? smooth(0, 1, share) * 0.4 + share * 0.6 : share;
    const elevation = mix(from.elevation, to.elevation, look) * RADIANS + sway.elevation * calm;
    const spin = sway.spin * Math.max(0, 1 - stage * 1.6);
    const azimuth = between('azimuth') * RADIANS + (sway.azimuth + spin) * calm;

    const fov = between('fov') * RADIANS;
    const height = Math.exp(mix(Math.log(from.height), Math.log(to.height), share));
    const distance = height / 2 / Math.tan(fov / 2);
    const [sinA, cosA] = [Math.sin(azimuth), Math.cos(azimuth)];
    const [sinE, cosE] = [Math.sin(elevation), Math.cos(elevation)];
    const { camera } = this;
    const target = this.#point.set(between('x'), between('y'), between('z'));
    camera.position.set(sinA * cosE, sinE, cosA * cosE).multiplyScalar(distance).add(target);
    camera.up.set(-sinA * sinE, cosE, -cosA * sinE);
    camera.lookAt(target);
    camera.fov = fov / RADIANS;
    camera.aspect = this.#width / this.#shown;
    camera.near = Math.max(1, distance - 260);
    camera.far = distance + 420;
    const [w, shown] = [this.#width, this.#shown];
    camera.setViewOffset(w, shown, w / 2 - between('screenX'), shown / 2 - between('screenY'), w, this.#height);
    camera.updateProjectionMatrix();
    camera.updateMatrixWorld();

    // 落到街口时，远处的街区隐入雾中。
    const fog = smooth(0.35, 0.95, stage) * (1 - smooth(1.05, 1.5, stage));
    return {
      open: smooth(0.12, 0.86, stage),
      sink: smooth(1.14, 1.86, stage),
      flat: smooth(1.5, 1.94, stage),
      near: distance + mix(900, 3, fog),
      far: distance + mix(1_400, 116, fog),
    };
  }

  /** 车顶上方一点在画面中的位置，单位为 CSS 像素。 */
  project({ x, z, dx, dz }: CarView): Projected {
    const point = this.#point.set(x - dx * 2.25, 1.6, z - dz * 2.25).project(this.camera);
    return {
      x: ((point.x + 1) / 2) * this.#width,
      y: ((1 - point.y) / 2) * this.#height,
      isAhead: point.z < 1,
    };
  }

  /** 一米长的物体在车辆所在处占多少 CSS 像素。 */
  pixelsPerMetre({ x, z }: CarView): number {
    const distance = this.#point.set(x, 0.7, z).distanceTo(this.camera.position);
    return this.#shown / (2 * distance * Math.tan((this.camera.fov * RADIANS) / 2));
  }
}
