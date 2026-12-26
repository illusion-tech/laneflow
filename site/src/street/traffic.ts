/** 画面上的车流：按固定步长推进模拟，并在最近两步之间插值，得到每一帧的车辆位姿与信号灯。 */
import type { Car, Frame, Simulation, StopLine } from '../demo/simulation';
import { hash } from './hash';
import { JUNCTION_X } from './layout';

/** 每帧最多推进的步数。设备跟不上时放慢，不堆积。 */
const MAX_TICKS_PER_FRAME = 12;
/** 减速度超过这个数值（米每二次方秒）或几乎停住时亮刹车灯。 */
const BRAKING = 0.7;
const STANDING = 0.3;
/** 每款车型的累计占比，顺序与模型文件相同：轿车、溜背轿车、旅行车、面包车、厢式货车。 */
const MODEL_SHARES = [0.33, 0.58, 0.89, 0.95, 1] as const;
/** 用来由转弯快慢推算前轮偏角的轴距，单位为米。 */
const WHEELBASE = 2.95;
const MAX_STEER = 0.6;

/** 一辆车在画面中的样子。位置以路口为原点。 */
export interface CarView {
  readonly id: number;
  /** 车型的序号。 */
  readonly model: number;
  /** 0 到 1，用来选颜色。 */
  readonly tint: number;
  x: number;
  z: number;
  dx: number;
  dz: number;
  /** 米每秒。 */
  speed: number;
  /** 刹车灯的亮度，0 到 1。 */
  brake: number;
  /** 车轮滚过的距离，单位为米。 */
  rolled: number;
  /** 前轮的偏角，单位为弧度。 */
  steer: number;
}

export interface NearSignal {
  readonly stop: StopLine;
  readonly light: number;
}

export class Traffic {
  readonly cars = new Map<number, CarView>();
  readonly #simulation: Simulation;
  /** 首页展示的路口附近的停止线，以及它们在模拟中的序号。 */
  readonly #stops: readonly { readonly index: number; readonly stop: StopLine }[];
  #before: ReadonlyMap<number, Car>;
  #now: Frame;
  #pending = 0;

  constructor(simulation: Simulation) {
    this.#simulation = simulation;
    this.#stops = simulation.scene.stopLines
      .map((stop, index) => ({ index, stop: { ...stop, x: stop.x - JUNCTION_X } }))
      .filter(({ stop }) => Math.abs(stop.x) < 40);
    this.#now = simulation.frame();
    this.#before = byId(this.#now);
    this.#blend(0, 0);
  }

  get tick(): number {
    return this.#now.tick;
  }

  get signals(): readonly NearSignal[] {
    return this.#stops.map(({ index, stop }) => ({ stop, light: this.#now.signals[index] ?? 0 }));
  }

  /** `seconds` 是上一帧以来经过的时间；`rate` 是播放速度，暂停为 0。 */
  step(seconds: number, rate: number): void {
    const { tickMs } = this.#simulation;
    this.#pending = Math.min(this.#pending + (seconds * 1_000 * rate) / tickMs, MAX_TICKS_PER_FRAME);
    const ticks = Math.floor(this.#pending);
    this.#pending -= ticks;
    if (ticks > 0) {
      if (ticks > 1) {
        this.#simulation.advance(ticks - 1);
        this.#now = this.#simulation.frame();
      }
      this.#before = byId(this.#now);
      this.#simulation.advance(1);
      this.#now = this.#simulation.frame();
    }
    this.#blend(seconds, rate);
  }

  dispose(): void {
    this.#simulation.dispose();
  }

  #blend(seconds: number, rate: number): void {
    const step = this.#simulation.tickMs / 1_000;
    const share = this.#pending;
    const present = new Set<number>();
    for (const now of this.#now.cars) {
      present.add(now.id);
      // 刚出现的车没有上一步的位姿，不插值。
      const before = this.#before.get(now.id) ?? now;
      const view = this.#view(now.id);
      const mix = (from: number, to: number): number => from + (to - from) * share;
      const [dx, dz] = [mix(before.dx, now.dx), mix(before.dz, now.dz)];
      const length = Math.hypot(dx, dz) || 1;
      view.x = mix(before.x, now.x) - JUNCTION_X;
      view.z = mix(before.z, now.z);
      view.dx = dx / length;
      view.dz = dz / length;
      view.speed = now.speed;

      const braking = now.speed < STANDING || (before.speed - now.speed) / step > BRAKING;
      view.brake += (Number(braking) - view.brake) * Math.min(1, seconds * 14);
      view.rolled += now.speed * seconds * rate;
      if (now.speed > 0.4) {
        const turning = (before.dx * now.dz - before.dz * now.dx) / step;
        const steer = Math.atan((WHEELBASE * turning) / now.speed);
        const wanted = Math.max(-MAX_STEER, Math.min(MAX_STEER, steer));
        view.steer += (wanted - view.steer) * Math.min(1, seconds * 8);
      }
    }
    for (const id of this.cars.keys()) if (!present.has(id)) this.cars.delete(id);
  }

  #view(id: number): CarView {
    let view = this.cars.get(id);
    if (!view) {
      const share = hash(id, 3);
      const model = MODEL_SHARES.findIndex((limit) => share < limit);
      view = { id, model, tint: hash(id, 1), x: 0, z: 0, dx: 1, dz: 0, speed: 0, brake: 0, rolled: 0, steer: 0 };
      this.cars.set(id, view);
    }
    return view;
  }
}

function byId(frame: Frame): Map<number, Car> {
  return new Map(frame.cars.map((car) => [car.id, car]));
}
