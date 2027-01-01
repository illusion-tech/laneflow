/** 楼房：外墙的框架、玻璃后面的主体与楼脚的接触阴影。 */
import { BoxGeometry, BufferGeometry, Float32BufferAttribute } from 'three';
import { mergeGeometries } from 'three/addons/utils/BufferGeometryUtils.js';
import type { Pause } from '../demo/pace';
import { anchored, type Area, around, box, type Point, rounded, solid, tagged } from './geometry';
import { type Building, BUILDINGS, KERB, type Style } from './layout';

const STOREY = 3.3;
/** 楼脚的高度：人行道加上地块。着色器中为 PLINTH。 */
const BASE = KERB + 0.1;
/** 玻璃退到外墙后面的距离。 */
const RECESS = 0.9;
/** 与着色器 scene.frag-head.glsl 中的 GRID、FIN 一致。 */
const STYLE_CODES: Readonly<Record<Style, number>> = { grid: 0, slab: 1, fin: 2 };
/** 圆角分成这么多段。段数为偶数时没有朝向正 45° 的面，着色器才能确定一个面属于哪一侧。 */
const CURVE = 6;
/** 楼脚阴影最深处的不透明度。 */
export const CONTACT = 0.34;

export interface Blocks {
  readonly facade: BufferGeometry;
  readonly core: BufferGeometry;
  readonly contact: BufferGeometry;
}

export async function buildings(pause: Pause): Promise<Blocks> {
  const parts: { facade: BufferGeometry[]; core: BufferGeometry; contact: BufferGeometry }[] = [];
  for (const [index, building] of BUILDINGS.entries()) {
    await pause();
    const { x, z, width, depth } = building;
    // 着色器按这一组数值计算窗户与房间，见 scene.frag-head.glsl 的 building()。
    const inset = building.style === 'slab' ? cornerOf(building) + 1 : 0.7;
    const code = STYLE_CODES[building.style] * 4_096 + building.storeys * 64 + index + 1;
    const finish = (geometry: BufferGeometry): BufferGeometry =>
      tagged(anchored(geometry.deleteAttribute('uv'), x, z), 'block', [width / 2, depth / 2, inset, code]);
    parts.push({
      facade: facade(building).map(finish),
      core: finish(core(building)),
      contact: anchored(contact(building), x, z),
    });
  }
  await pause();
  return {
    facade: mergeGeometries(parts.flatMap((part) => part.facade)),
    core: mergeGeometries(parts.map((part) => part.core)),
    contact: mergeGeometries(parts.map((part) => part.contact)),
  };
}

function cornerOf({ corner = 0.8 }: Building): number {
  return corner;
}

function core(building: Building): BufferGeometry {
  const { area, corner } = glass(building);
  return solid(area, corner, { base: BASE, height: building.storeys * STOREY, curve: CURVE });
}

function glass(building: Building): { area: Area; corner: number } {
  const { x, z, width, depth } = building;
  return {
    area: around(x, z, width - 2 * RECESS, depth - 2 * RECESS),
    corner: Math.max(0.2, cornerOf(building) - 0.4),
  };
}

/** 圆角玻璃上的细窗框，间距与直墙上的接近。 */
function cornerFrames(building: Building): BufferGeometry[] {
  const { area, corner } = glass(building);
  if (corner < 1) return [];
  return rounded(area, corner, CURVE).flatMap(([x, z], index) => {
    const step = index % (CURVE + 1);
    if (step % 2) return [];
    const angle = (Math.PI / 2) * (Math.floor(index / (CURVE + 1)) + step / CURVE);
    const height = building.storeys * STOREY;
    return [new BoxGeometry(0.16, height, 0.1).rotateY(-angle).translate(x, BASE + height / 2, z)];
  });
}

/** 每层的楼板、立柱或窗框，以及屋顶的设备间。 */
function facade(building: Building): BufferGeometry[] {
  const { x, z, width, depth, storeys, style } = building;
  const corner = cornerOf(building);
  const height = storeys * STOREY;
  const outline = around(x, z, width, depth);
  const parts: BufferGeometry[] = [];
  const slab = (base: number, thickness: number): void => {
    parts.push(solid(outline, corner, { base, height: thickness, bevel: 0.05, curve: CURVE }));
  };
  if (style === 'fin') {
    slab(BASE, 0.5);
    slab(BASE + STOREY * 1.05, 0.5);
    slab(BASE + height - 0.5, 1.1);
  } else {
    for (let floor = 0; floor <= storeys; floor += 1) {
      slab(BASE + floor * STOREY - (floor ? 0.5 : 0), floor === storeys ? 0.9 : 0.5);
    }
  }
  if (style === 'slab') {
    // 玻璃表面的细窗框。
    for (const side of [-1, 1]) {
      for (let at = -width / 2 + corner + 1; at <= width / 2 - corner - 0.9; at += 1.6) {
        parts.push(box(x + at, BASE, z + side * (depth / 2 - RECESS), 0.1, height, 0.16));
      }
      for (let at = -depth / 2 + corner + 1; at <= depth / 2 - corner - 0.9; at += 1.6) {
        parts.push(box(x + side * (width / 2 - RECESS), BASE, z + at, 0.16, height, 0.1));
      }
    }
    parts.push(...cornerFrames(building));
  } else {
    const [pitch, thickness] = style === 'fin' ? [1.25, 0.22] : [3.2, 0.5];
    const reach = 0.85;
    for (const at of evenly(width, pitch)) {
      parts.push(box(x + at, BASE, outline.north + reach / 2, thickness, height, reach));
      parts.push(box(x + at, BASE, outline.south - reach / 2, thickness, height, reach));
    }
    for (const at of evenly(depth, pitch)) {
      parts.push(box(outline.west + reach / 2, BASE, z + at, reach, height, thickness));
      parts.push(box(outline.east - reach / 2, BASE, z + at, reach, height, thickness));
    }
  }
  const roof = BASE + height + 0.3;
  parts.push(box(x - width * 0.16, roof, z - depth * 0.1, width * 0.34, 1.7, depth * 0.4));
  parts.push(box(x + width * 0.24, roof, z + depth * 0.14, width * 0.16, 1, depth * 0.22));
  return parts;
}

/** 立柱在一面墙上均匀排列，相对墙的中点。 */
function evenly(length: number, pitch: number): number[] {
  const span = length - 1.4;
  const count = Math.round(span / pitch);
  return Array.from({ length: count + 1 }, (_, index) => -span / 2 + (index * span) / count);
}

/** 围绕楼脚的一圈，向外渐淡。 */
function contact({ x, z, width, depth }: Building): BufferGeometry {
  const spread = 3.2;
  const inner = rounded(around(x, z, width, depth), 0.4, 4);
  const outer = rounded(around(x, z, width + 2 * spread, depth + 2 * spread), spread, 4);
  const positions: number[] = [];
  const colors: number[] = [];
  const put = (points: readonly Point[], index: number, alpha: number): void => {
    const [px, pz] = points[index % points.length] ?? [x, z];
    positions.push(px, BASE + 0.03, pz);
    colors.push(0, 0, 0, alpha);
  };
  for (let index = 0; index < inner.length; index += 1) {
    put(inner, index, CONTACT);
    put(inner, index + 1, CONTACT);
    put(outer, index, 0);
    put(inner, index + 1, CONTACT);
    put(outer, index + 1, 0);
    put(outer, index, 0);
  }
  return new BufferGeometry()
    .setAttribute('position', new Float32BufferAttribute(positions, 3))
    .setAttribute('color', new Float32BufferAttribute(colors, 4));
}
