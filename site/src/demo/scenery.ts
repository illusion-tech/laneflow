/**
 * 页面自己画的布景：楼房、树木与路面标线。它们不来自 LaneFlow，也不影响模拟。
 */
import type { Point } from './simulation';

export interface Building extends Point {
  readonly width: number;
  readonly depth: number;
  readonly height: number;
}

export interface Marking {
  readonly from: Point;
  readonly to: Point;
  /** `lane` 隔开同向车道，`centre` 隔开对向车道。 */
  readonly kind: 'lane' | 'centre';
}

/** 走廊场景的两个路口都在 z = 0，镜头默认停在右边这个。 */
export const JUNCTIONS: readonly Point[] = [
  { x: -200, z: 0 },
  { x: 200, z: 0 },
];

/** 只有路段中间的直线车道画标线；路口内的连接都比它短。 */
const MARKED_LANE_METRES = 60;

/** 固定种子的 Lehmer 发生器，每次打开页面布景都相同。 */
function sequence(seed: number): () => number {
  let state = seed;
  return () => {
    state = (state * 16_807) % 2_147_483_647;
    return state / 2_147_483_647;
  };
}

export function createBuildings(): Building[] {
  const next = sequence(7);
  const buildings: Building[] = [];
  for (const junction of JUNCTIONS) {
    for (let x = junction.x + 20; x < junction.x + 172; x += 24 + next() * 6) {
      for (let z = -22; z > -140; z -= 24 + next() * 6) {
        const depth = 14 + next() * 6;
        buildings.push({
          x,
          z: z - depth,
          width: 15 + next() * 6,
          depth,
          height: 7 + next() * (z < -60 ? 20 : 12),
        });
      }
    }
  }
  return buildings;
}

export function createTrees(): Point[] {
  const next = sequence(11);
  const trees: Point[] = [];
  for (const junction of JUNCTIONS) {
    for (let index = 0; index < 46; index += 1) {
      trees.push({ x: junction.x - 20 - next() * 165, z: -18 - next() * 120 });
    }
    for (let index = 0; index < 90; index += 1) {
      trees.push({ x: junction.x - 190 + next() * 380, z: 18 + next() * 70 });
    }
  }
  return trees.filter((tree) => JUNCTIONS.every((junction) => Math.abs(tree.x - junction.x) > 14));
}

/** 相邻车道共用的边线：两侧同向画车道线，两侧对向画中心线，最外侧不画。 */
export function createMarkings(lanes: readonly (readonly Point[])[], laneWidth: number): Marking[] {
  const edges = new Map<string, { dx: number; dz: number }>();
  const markings: Marking[] = [];
  for (const lane of lanes) {
    const [start, end] = lane;
    if (!start || !end || lane.length !== 2) continue;
    const length = Math.hypot(end.x - start.x, end.z - start.z);
    if (length < MARKED_LANE_METRES) continue;
    const dx = (end.x - start.x) / length;
    const dz = (end.z - start.z) / length;
    for (const side of [-0.5, 0.5]) {
      const shift = (point: Point): Point => ({
        x: point.x - dz * laneWidth * side,
        z: point.z + dx * laneWidth * side,
      });
      const [from, to] = [shift(start), shift(end)];
      const key = [from, to]
        .map((point) => `${point.x.toFixed(1)},${point.z.toFixed(1)}`)
        .sort()
        .join(' ');
      const other = edges.get(key);
      if (other) {
        const sameWay = other.dx * dx + other.dz * dz > 0;
        markings.push({ from, to, kind: sameWay ? 'lane' : 'centre' });
      } else {
        edges.set(key, { dx, dz });
      }
    }
  }
  return markings;
}
