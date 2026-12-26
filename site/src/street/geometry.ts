/** 布景用到的几何体：在地面上画出轮廓，再向上拉伸。长度单位为米，坐标为 `x`（东）与 `z`（南）。 */
import {
  BoxGeometry,
  BufferAttribute,
  BufferGeometry,
  CanvasTexture,
  Float32BufferAttribute,
  SRGBColorSpace,
} from 'three';
import { mergeGeometries } from 'three/addons/utils/BufferGeometryUtils.js';

/** 地面上的一点：`x` 与 `z`。 */
export type Point = readonly [number, number];

/** 西北、东北、东南、西南四角的圆角半径。 */
export type Corners = readonly [number, number, number, number];

export interface Area {
  readonly west: number;
  readonly east: number;
  readonly north: number;
  readonly south: number;
}

/**
 * 圆角矩形的轮廓，从西北角开始，从上往下看为顺时针。每个圆角分为 `curve` 段；`inset` 是整个轮廓
 * 向内收的距离，点的个数不随它改变。
 */
export function rounded(
  { west, east, north, south }: Area,
  radius: number | Corners,
  curve = 8,
  inset = 0,
): Point[] {
  const radii = typeof radius === 'number' ? [radius, radius, radius, radius] : radius;
  const corners = [
    [west, north, 1, 1],
    [east, north, -1, 1],
    [east, south, -1, -1],
    [west, south, 1, -1],
  ] as const;
  return corners.flatMap(([x, z, inwardX, inwardZ], corner) => {
    const full = radii[corner] ?? 0;
    const centreX = x + inwardX * Math.max(full, inset);
    const centreZ = z + inwardZ * Math.max(full, inset);
    const steps = full > 0 ? curve : 0;
    return Array.from({ length: steps + 1 }, (_, step): Point => {
      const angle = (Math.PI / 2) * (2 + corner + step / Math.max(1, steps));
      const r = Math.max(0, full - inset);
      return [centreX + r * Math.cos(angle), centreZ + r * Math.sin(angle)];
    });
  });
}

export function around(x: number, z: number, width: number, depth: number): Area {
  return { west: x - width / 2, east: x + width / 2, north: z - depth / 2, south: z + depth / 2 };
}

/** 从地面以上 `base` 处拉伸出 `height` 高的圆角矩形，上下边缘带 `bevel` 宽的倒角。 */
export function solid(
  area: Area,
  radius: number | Corners,
  { base, height, bevel = 0, curve = 8 }: { base: number; height: number; bevel?: number; curve?: number },
): BufferGeometry {
  const top = base + height;
  // 倒角由两段组成，中间一圈在 45° 处。
  const half = bevel * (1 - Math.SQRT1_2);
  const levels: Point[] = bevel
    ? [[bevel, base], [half, base + half], [0, base + bevel], [0, top - bevel], [half, top - half], [bevel, top]]
    : [[0, base], [0, top]];
  const rings = levels.map(([inset, y]) => ({ y, points: rounded(area, radius, curve, inset) }));
  const positions: number[] = [];
  rings.slice(1).forEach((upper, index) => {
    const lower = rings[index] ?? upper;
    upper.points.forEach(([ax, az], corner) => {
      const [bx, bz] = wrapped(upper.points, corner + 1);
      const [cx, cz] = wrapped(lower.points, corner);
      const [dx, dz] = wrapped(lower.points, corner + 1);
      positions.push(ax, upper.y, az, bx, upper.y, bz, cx, lower.y, cz);
      positions.push(bx, upper.y, bz, dx, lower.y, dz, cx, lower.y, cz);
    });
  });
  const first = rings[0];
  const last = rings.at(-1);
  if (first) positions.push(...fan(first.points, first.y, false));
  if (last) positions.push(...fan(last.points, last.y, true));
  return faceted(positions);
}

/** 平铺在 `height` 高处的凸多边形，顶点从上往下看为顺时针。 */
export function flat(points: readonly Point[], height: number): BufferGeometry {
  return faceted(fan(points, height, true));
}

/** 底面中心位于给定点的长方体。 */
export function box(x: number, base: number, z: number, width: number, height: number, depth: number): BufferGeometry {
  return new BoxGeometry(width, height, depth).translate(x, base + height / 2, z);
}

/** 合并后只绘制一次。各部分的属性须一致，这里的布景都不使用纹理坐标。 */
export function merged(parts: readonly BufferGeometry[]): BufferGeometry {
  return mergeGeometries(
    parts.map((part) => {
      const plain = part.index ? part.toNonIndexed() : part;
      return plain.deleteAttribute('uv');
    }),
  );
}

/** 给全部顶点写上同一组数值。 */
export function tagged(geometry: BufferGeometry, name: string, values: readonly number[]): BufferGeometry {
  const plain = geometry.index ? geometry.toNonIndexed() : geometry;
  const count = plain.getAttribute('position').count;
  const data = new Float32Array(count * values.length);
  for (let vertex = 0; vertex < count; vertex += 1) data.set(values, vertex * values.length);
  return plain.setAttribute(name, new BufferAttribute(data, values.length));
}

/** 记下布景的锚点，它从这一点升起。 */
export function anchored(geometry: BufferGeometry, x: number, z: number): BufferGeometry {
  return tagged(geometry, 'anchor', [x, z]);
}

/** 用二维画布画一张纹理。 */
export function drawn(
  draw: (context: CanvasRenderingContext2D, width: number, height: number) => void,
  width = 128,
  height = 128,
): CanvasTexture {
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext('2d');
  if (!context) throw new Error('浏览器没有提供二维画布');
  draw(context, width, height);
  const texture = new CanvasTexture(canvas);
  texture.colorSpace = SRGBColorSpace;
  return texture;
}

/** 凸多边形的每个三角形都从第一个顶点出发，正面朝上或朝下。 */
function fan(points: readonly Point[], y: number, facesUp: boolean): number[] {
  const [ax, az] = wrapped(points, 0);
  return points.slice(2).flatMap((_, index) => {
    const [bx, bz] = wrapped(points, index + (facesUp ? 2 : 1));
    const [cx, cz] = wrapped(points, index + (facesUp ? 1 : 2));
    return [ax, y, az, bx, y, bz, cx, y, cz];
  });
}

/** 轮廓首尾相接。 */
function wrapped(points: readonly Point[], index: number): Point {
  return points[index % points.length] ?? [0, 0];
}

/** 每个面各有自己的法线。 */
function faceted(positions: readonly number[]): BufferGeometry {
  const geometry = new BufferGeometry();
  geometry.setAttribute('position', new Float32BufferAttribute(positions, 3));
  geometry.computeVertexNormals();
  return geometry;
}
