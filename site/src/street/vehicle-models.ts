/** 读取车辆模型。文件由 `xtask pack-vehicles` 生成，格式见 xtask/src/vehicle_pack.rs。 */
import {
  BufferAttribute,
  BufferGeometry,
  DataTexture,
  LinearFilter,
  RGBAFormat,
  SRGBColorSpace,
  Vector3,
} from 'three';
import packed from '../assets/vehicles.bin?url';
import { download, type OnBytes } from '../demo/download';
import { pacer } from '../demo/pace';
import type { CarModel } from '../demo/simulation';
import type { Axles } from './axles';

interface PackedLevel {
  readonly vertices: number;
  readonly indices: number;
  readonly index: number;
  readonly position: readonly [number, number, number];
  readonly normal: readonly [number, number, number];
  readonly texel: readonly [number, number];
  readonly part: number;
}

interface Header {
  readonly vehicles: readonly {
    readonly name: string;
    readonly length: number;
    readonly hubs: readonly (readonly [number, number, number])[];
    readonly levels: readonly PackedLevel[];
  }[];
  readonly color: number;
  readonly surface: number;
}

/** 部件编号，与 xtask/src/vehicle_pack/glb.rs 的 `Part` 相同；模型中的数值另加八倍的车轮序号。 */
const TAIL_LAMP = 2;
const HEADLAMP = 3;
const PARTS = 8;

const TABLE_WIDTH = 256;
const TABLE_HEIGHT = 128;
/** 位置以 0.5 毫米为单位保存。 */
const UNITS_PER_METRE = 2_000;
/** 模拟与模型的车长允许相差多少，单位为米。模拟以整数毫米保存车长。 */
const LENGTH_TOLERANCE = 0.001;

/** 前灯的位置（以前保险杠为原点）与尾灯的高度，单位为米。 */
export interface LampPlaces {
  readonly front: number;
  readonly height: number;
  readonly side: number;
  readonly tailHeight: number;
}

/** 原点在前保险杠中央的地面，车头朝 +x，y 向上，z 向右。 */
export interface VehicleModel {
  readonly name: string;
  readonly length: number;
  /** 前左、前右、后左、后右。 */
  readonly hubs: readonly Vector3[];
  /** 车轴位置。 */
  readonly axles: Axles;
  /** 由精细到简略。 */
  readonly levels: readonly BufferGeometry[];
  readonly lamps: LampPlaces;
}

export interface VehicleModels {
  readonly models: readonly VehicleModel[];
  /** 全部车型的颜色表与表面表，每款车占一段。 */
  readonly color: DataTexture;
  readonly surface: DataTexture;
}

export async function loadVehicleModels(onBytes: OnBytes): Promise<VehicleModels> {
  const { body } = await download(packed, onBytes);
  if (!body) throw new Error('车辆模型是空的');
  const unpacked = body.pipeThrough(new DecompressionStream('gzip'));
  const bytes = new Uint8Array(await new Response(unpacked).arrayBuffer());
  const headerLength = new DataView(bytes.buffer).getUint32(0, true);
  const header = JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + headerLength))) as Header;
  const data = bytes.subarray(4 + headerLength);
  const count = header.vehicles.length;
  const models: VehicleModel[] = [];
  const pause = pacer();
  for (const [row, { name, length, hubs, levels }] of header.vehicles.entries()) {
    const geometries: BufferGeometry[] = [];
    for (const level of levels) {
      await pause();
      geometries.push(readLevel(data, level, row, count));
    }
    const axle = (hub: number): number => -(hubs[hub]?.[0] ?? 0);
    models.push({
      name,
      length,
      hubs: hubs.map((hub) => new Vector3(...hub)),
      axles: { front: axle(0), rear: axle(2) },
      levels: geometries,
      lamps: findLamps(geometries[0]),
    });
  }
  return {
    models,
    color: readTable(data, header.color, count, true),
    surface: readTable(data, header.surface, count, false),
  };
}

/** 核对模拟使用的车型与模型文件逐项相同，否则画出的车会与模拟中的车长短不一。 */
export function checkModels(models: readonly VehicleModel[], simulated: readonly CarModel[]): void {
  const isSame =
    models.length === simulated.length &&
    models.every(({ name, length }, index) => {
      const other = simulated[index];
      return other?.name === name && Math.abs(other.length - length) < LENGTH_TOLERANCE;
    });
  if (!isSame) throw new Error('模拟中的车型与车辆模型不一致');
}

function readLevel(data: Uint8Array, level: PackedLevel, row: number, rows: number): BufferGeometry {
  const { vertices } = level;
  const position = new Float32Array(3 * vertices);
  const normal = new Int8Array(3 * vertices);
  for (const axis of [0, 1, 2] as const) {
    const coordinates = new Int16Array(undoDifferences(data, level.position[axis], vertices).buffer);
    const directions = new Int8Array(data.buffer, data.byteOffset + level.normal[axis], vertices);
    for (let vertex = 0; vertex < vertices; vertex += 1) {
      position[3 * vertex + axis] = (coordinates[vertex] ?? 0) / UNITS_PER_METRE;
      normal[3 * vertex + axis] = directions[vertex] ?? 0;
    }
  }
  const uv = new Float32Array(2 * vertices);
  for (let vertex = 0; vertex < vertices; vertex += 1) {
    uv[2 * vertex] = (data[level.texel[0] + vertex] ?? 0) / 256;
    uv[2 * vertex + 1] = (row + (data[level.texel[1] + vertex] ?? 0) / 256) / rows;
  }
  return new BufferGeometry()
    .setAttribute('position', new BufferAttribute(position, 3))
    .setAttribute('normal', new BufferAttribute(normal, 3, true))
    .setAttribute('uv', new BufferAttribute(uv, 2))
    .setAttribute('part', new BufferAttribute(data.slice(level.part, level.part + vertices), 1))
    .setIndex(new BufferAttribute(undoDifferences(data, level.index, level.indices), 1));
}

/** 每个数值保存的是与前一个的差，正负交错编码；先存全部低字节，再存全部高字节。 */
function undoDifferences(data: Uint8Array, start: number, count: number): Uint16Array {
  const values = new Uint16Array(count);
  let value = 0;
  for (let index = 0; index < count; index += 1) {
    const folded = (data[start + index] ?? 0) | ((data[start + count + index] ?? 0) << 8);
    value = (value + ((folded >>> 1) ^ -(folded & 1))) & 0xffff;
    values[index] = value;
  }
  return values;
}

function readTable(data: Uint8Array, start: number, rows: number, isColor: boolean): DataTexture {
  const height = TABLE_HEIGHT * rows;
  const texels = data.slice(start, start + TABLE_WIDTH * height * 4);
  const texture = new DataTexture(texels, TABLE_WIDTH, height, RGBAFormat);
  if (isColor) texture.colorSpace = SRGBColorSpace;
  texture.magFilter = LinearFilter;
  texture.minFilter = LinearFilter;
  texture.needsUpdate = true;
  return texture;
}

/** 取前灯与尾灯各自顶点的平均位置。 */
function findLamps(geometry: BufferGeometry | undefined): LampPlaces {
  const middle = (kind: number): Vector3 => {
    const sum = new Vector3();
    let count = 0;
    const [position, part] = [geometry?.getAttribute('position'), geometry?.getAttribute('part')];
    for (let vertex = 0; position && part && vertex < part.count; vertex += 1) {
      if (part.getX(vertex) % PARTS !== kind) continue;
      sum.add(new Vector3(position.getX(vertex), position.getY(vertex), Math.abs(position.getZ(vertex))));
      count += 1;
    }
    return sum.divideScalar(Math.max(1, count));
  };
  const [head, tail] = [middle(HEADLAMP), middle(TAIL_LAMP)];
  return { front: head.x, height: head.y, side: head.z, tailHeight: tail.y };
}
