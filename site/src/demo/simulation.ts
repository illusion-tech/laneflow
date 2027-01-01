/** 把演示模块的数值数组整理成页面使用的对象。接口见 tools/laneflow-web-demo/README.md。 */
import initialise, { CorridorDemo } from '../../../target/site/demo/laneflow_web_demo.js';
import wasm from '../../../target/site/demo/laneflow_web_demo_bg.wasm?url';
import { download, type OnBytes } from './download';

export interface Point {
  readonly x: number;
  readonly z: number;
}

export interface StopLine extends Point {
  readonly dx: number;
  readonly dz: number;
}

export interface Car extends Point {
  readonly id: number;
  /** 车型，是 `Scene.models` 的下标。 */
  readonly model: number;
  /** 朝向的单位向量。 */
  readonly dx: number;
  readonly dz: number;
  /** 米每秒。 */
  readonly speed: number;
}

/** 模拟中的一款车。 */
export interface CarModel {
  readonly name: string;
  /** 米。 */
  readonly length: number;
}

export interface Scene {
  readonly lanes: readonly (readonly Point[])[];
  readonly stopLines: readonly StopLine[];
  readonly laneWidth: number;
  readonly models: readonly CarModel[];
}

export interface Frame {
  readonly tick: number;
  readonly cars: readonly Car[];
  /** 每条停止线的灯色，顺序与 `stopLines` 相同。 */
  readonly signals: readonly number[];
}

/** 一拍的输出，数组与模块返回的相同，供大量保存。 */
export interface RawFrame {
  readonly ids: Uint32Array;
  readonly models: Uint8Array;
  /** 每辆车依次为前保险杠的位置 `x, z`、朝向 `x, z` 与速度。 */
  readonly states: Float32Array;
  readonly signals: Uint8Array;
}

/** `RawFrame.states` 中每辆车的数值个数。 */
export const STATE_STRIDE = 5;
export const RED = 0;
export const YELLOW = 1;

/** 接口文件随页面脚本载入，体积大的 `.wasm` 到这里才下载。首屏与核对共用一次。 */
let loading: ReturnType<typeof initialise> | undefined;
/** 这次下载收到的字节数，以及等待它的各处。 */
let received = 0;
const waiting = new Set<OnBytes>();

function report(count: number): void {
  received = count;
  for (const onBytes of waiting) onBytes(received);
}

export class Simulation {
  readonly scene: Scene;
  readonly tickMs: number;
  readonly #demo: CorridorDemo;

  /** 模块只下载一次。另一处已经开始下载时，`onBytes` 先报告此前收到的部分，再报告其后的进展。 */
  static async download(onBytes: OnBytes = () => undefined): Promise<void> {
    if (!loading) {
      received = 0;
      loading = initialise({ module_or_path: download(wasm, report) });
    }
    const current = loading;
    onBytes(received);
    waiting.add(onBytes);
    try {
      await current;
    } catch (error) {
      // 不自动重试；访客再次点击核对时重新下载。
      if (loading === current) loading = undefined;
      throw error;
    } finally {
      waiting.delete(onBytes);
    }
  }

  static async create(vehicles: number, seed: number): Promise<Simulation> {
    await Simulation.download();
    return new Simulation(new CorridorDemo(vehicles, seed));
  }

  private constructor(demo: CorridorDemo) {
    this.#demo = demo;
    this.tickMs = demo.tickMs;
    const lengths = demo.modelLengths();
    this.scene = {
      lanes: readLanes(demo.lanePoints(), demo.laneStarts()),
      stopLines: rows(demo.stopLines(), 4).map(([x = 0, z = 0, dx = 0, dz = 0]) => ({ x, z, dx, dz })),
      laneWidth: demo.laneWidth,
      models: demo.modelNames().map((name, index) => ({ name, length: lengths[index] ?? 0 })),
    };
  }

  advance(ticks: number): void {
    this.#demo.advance(ticks);
  }

  frame(): Frame {
    const ids = this.#demo.vehicleIds();
    const models = this.#demo.vehicleModels();
    const cars = rows(this.#demo.vehicleStates(), 5).map(
      ([x = 0, z = 0, dx = 0, dz = 0, speed = 0], index) => ({
        id: ids[index] ?? 0,
        model: models[index] ?? 0,
        x,
        z,
        dx,
        dz,
        speed,
      }),
    );
    return { tick: this.#demo.tick, cars, signals: [...this.#demo.signals()] };
  }

  raw(): RawFrame {
    return {
      ids: this.#demo.vehicleIds(),
      models: this.#demo.vehicleModels(),
      states: this.#demo.vehicleStates(),
      signals: this.#demo.signals(),
    };
  }

  get tick(): number {
    return this.#demo.tick;
  }

  /** 移走一辆车，从下一拍起生效。 */
  remove(id: number): void {
    this.#demo.removeVehicle(id);
  }

  digest(): string {
    return this.#demo.trajectoryDigest();
  }

  /** 模块在推进中途崩溃后，实例无法释放，释放时会再次抛错；只记录，不影响页面显示失败。 */
  dispose(): void {
    try {
      this.#demo.free();
    } catch (error) {
      console.error(error);
    }
  }
}

function rows(values: Float32Array, width: number): number[][] {
  return Array.from({ length: values.length / width }, (_, row) => [
    ...values.subarray(row * width, (row + 1) * width),
  ]);
}

/** `starts` 是每条折线的起点下标，末尾另有总点数。 */
function readLanes(values: Float32Array, starts: Uint32Array): Point[][] {
  const points = rows(values, 2).map(([x = 0, z = 0]) => ({ x, z }));
  return [...starts].slice(0, -1).map((start, lane) => points.slice(start, starts[lane + 1]));
}
