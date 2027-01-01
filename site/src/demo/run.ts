/** 一次可以重放的运行：固定的种子、按步记录的操作，以及每隔几步保存的车辆状态。 */
import type { BoardCar } from '../board/board';
import { JUNCTION_X } from '../street/layout';
import { type RawFrame, Simulation, STATE_STRIDE } from './simulation';

/** 每隔这么多步保存一次，两次保存之间的位置由页面插值。 */
export const STRIDE = 4;
/** 后轮跟随车头的位置，距车头这么多米（近似值）。 */
const TRAIL = 3.9;

/** 访客的一次操作：在推进到 `tick` 步之后移走一辆车。 */
export interface Removal {
  readonly tick: number;
  readonly id: number;
}

export interface Sample extends RawFrame {
  /** 车身的朝向，由车头走过的路线推算。 */
  readonly body: Float32Array;
  readonly rows: ReadonlyMap<number, number>;
}

export class Run {
  readonly simulation: Simulation;
  readonly samples: Sample[] = [];
  readonly removals: Removal[];
  /** 操作中已经执行的个数。 */
  #applied = 0;
  #last: Sample | undefined;

  static async create(vehicles: number, seed: number, removals: readonly Removal[]): Promise<Run> {
    return new Run(await Simulation.create(vehicles, seed), removals);
  }

  private constructor(simulation: Simulation, removals: readonly Removal[]) {
    this.simulation = simulation;
    this.removals = [...removals];
    this.#save();
  }

  /** 最后一次保存的序号。 */
  get reached(): number {
    return this.simulation.tick / STRIDE;
  }

  /** 推进到下一次保存；`isKept` 为假时不保存，只用于核对很长的过程。 */
  advance(isKept = true): void {
    this.#apply();
    this.simulation.advance(STRIDE);
    if (isKept) this.#save();
  }

  /** 执行到这一步为止记录的操作。 */
  #apply(): void {
    const { simulation, removals } = this;
    for (let next = removals[this.#applied]; next && next.tick <= simulation.tick; next = removals[this.#applied]) {
      simulation.remove(next.id);
      this.#applied += 1;
    }
  }

  /**
   * 访客移走一辆车，在这一步之后记录的操作不再执行。已经移走的车到下一步才从状态中消失，其间再次移走它时不做
   * 任何事，返回 `false`。
   */
  remove(id: number): boolean {
    const { simulation, removals } = this;
    this.#apply();
    if (removals.slice(0, this.#applied).some((removal) => removal.id === id)) return false;
    removals.length = this.#applied;
    simulation.remove(id);
    removals.push({ tick: simulation.tick, id });
    this.#applied += 1;
    return true;
  }

  dispose(): void {
    this.simulation.dispose();
  }

  #save(): void {
    const frame = this.simulation.raw();
    const rows = new Map<number, number>();
    frame.ids.forEach((id, row) => rows.set(id, row));
    const sample = { ...frame, rows, body: trail(frame, this.#last) };
    this.#last = sample;
    this.samples.push(sample);
  }
}

/** 车头沿车道行驶，车身被它拖着转向。 */
function trail({ ids, states }: RawFrame, last: Sample | undefined): Float32Array {
  const body = new Float32Array(ids.length * 2);
  ids.forEach((id, row) => {
    const at = row * STATE_STRIDE;
    const [x = 0, z = 0, dx = 1, dz = 0] = states.subarray(at, at + 4);
    const before = last?.rows.get(id);
    let [bx, bz] = [dx, dz];
    if (last && before !== undefined) {
      const from = before * STATE_STRIDE;
      const rear = {
        x: (last.states[from] ?? x) - (last.body[before * 2] ?? dx) * TRAIL,
        z: (last.states[from + 1] ?? z) - (last.body[before * 2 + 1] ?? dz) * TRAIL,
      };
      const length = Math.hypot(x - rear.x, z - rear.z) || 1;
      [bx, bz] = [(x - rear.x) / length, (z - rear.z) / length];
    }
    body.set([bx, bz], row * 2);
  });
  return body;
}

export interface Comparison {
  /** 状态与另一次运行不同的车辆。 */
  readonly moved: ReadonlySet<number>;
  /** 访客移走的车辆数。 */
  readonly removed: number;
  readonly count: number;
}

/** 两次运行推进到同一步时，逐车比较全部数值，须完全相等。 */
export function compare(now: Sample, last: Sample, removed: ReadonlySet<number>): Comparison {
  const moved = new Set<number>();
  let gone = 0;
  for (const [id, row] of last.rows) {
    const mine = now.rows.get(id);
    if (mine === undefined) {
      if (removed.has(id)) gone += 1;
      else moved.add(id);
      continue;
    }
    for (let value = 0; value < STATE_STRIDE; value += 1) {
      if (now.states[mine * STATE_STRIDE + value] !== last.states[row * STATE_STRIDE + value]) moved.add(id);
    }
  }
  for (const id of now.rows.keys()) if (!last.rows.has(id)) moved.add(id);
  return { moved, removed: gone, count: now.ids.length };
}

/** `at` 是保存的序号，可以带小数。 */
export function carsAt(run: Run, at: number): Map<number, BoardCar> {
  const cars = new Map<number, BoardCar>();
  const from = run.samples[Math.floor(at)];
  const to = run.samples[Math.min(Math.ceil(at), run.samples.length - 1)];
  if (!from || !to) return cars;
  const share = at - Math.floor(at);
  for (const [id, row] of from.rows) {
    const next = to.rows.get(id);
    if (next === undefined) {
      // 就要被移走的车留在原处，直到动画接手。
      cars.set(id, carOf(from, from, id, row, row, 0));
      continue;
    }
    cars.set(id, carOf(from, to, id, row, next, share));
  }
  return cars;
}

/** 此刻能否移走一辆车。操作记录在下一次保存，到那时已经离开或已有移走记录的车还画在画面上，但不能再移走。 */
export function isRemovable(run: Run, at: number, id: number): boolean {
  const next = Math.ceil(at);
  const isPresent = run.samples[next]?.rows.has(id) ?? false;
  return isPresent && !run.removals.some((removal) => removal.id === id && removal.tick <= next * STRIDE);
}

function carOf(from: Sample, to: Sample, id: number, row: number, next: number, share: number): BoardCar {
  const mixed = (a: ArrayLike<number>, b: ArrayLike<number>, i: number, j: number): number =>
    (a[i] ?? 0) + ((b[j] ?? 0) - (a[i] ?? 0)) * share;
  const [dx, dz] = [0, 1].map((axis) => mixed(from.body, to.body, row * 2 + axis, next * 2 + axis)) as [number, number];
  const length = Math.hypot(dx, dz) || 1;
  return {
    id,
    model: from.models[row] ?? 0,
    x: mixed(from.states, to.states, row * STATE_STRIDE, next * STATE_STRIDE) - JUNCTION_X,
    z: mixed(from.states, to.states, row * STATE_STRIDE + 1, next * STATE_STRIDE + 1),
    dx: dx / length,
    dz: dz / length,
  };
}
