/** 样式取值的解析与绘制：颜色、渐变与影子。只处理浏览器算出的最终写法。 */

interface Box {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export interface Shadow {
  readonly color: string;
  readonly x: number;
  readonly y: number;
  readonly blur: number;
  readonly spread: number;
  readonly isInset: boolean;
}

/** 按分隔符拆开，不拆括号里的内容。 */
export function splitTop(text: string, separator = ','): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let index = 0; index < text.length; index += 1) {
    const character = text[index];
    if (character === '(') depth += 1;
    else if (character === ')') depth -= 1;
    else if (character === separator && !depth) {
      parts.push(text.slice(start, index));
      start = index + 1;
    }
  }
  parts.push(text.slice(start));
  return parts.map((part) => part.trim()).filter(Boolean);
}

export function parseShadows(value: string, scale: number): Shadow[] {
  return splitTop(value).map((part) => {
    const words = splitTop(part, ' ');
    const sizes = words.filter((word) => /^-?[\d.]+px$/.test(word)).map((word) => Number.parseFloat(word) * scale);
    const [x = 0, y = 0, blur = 0, spread = 0] = sizes;
    const color = words.find((word) => word.includes('(')) ?? '#000';
    return { color, x, y, blur, spread, isInset: words.includes('inset') };
  });
}

/** 样式中用作底图的图片。画布不能直接使用样式里的图片，要用到时先取来。 */
const pictures = new Map<string, HTMLImageElement>();
const viewers = new Set<() => void>();

/**
 * 还没有到的图片与录屏先空着，到了之后调用 `redraw`；录屏开始播放、跳到别处时也调用。`element` 是显示它的元素；
 * 样式中的底图可能用在多处，没有 `element`。
 */
export function onPicture(redraw: (element?: Element) => void): void {
  viewers.add(() => redraw());
  for (const type of ['load', 'loadeddata', 'play', 'seeked'] as const) {
    const arrive = ({ target }: Event): void => {
      if (target instanceof Element) redraw(target);
    };
    document.addEventListener(type, arrive, { capture: true, passive: true });
  }
}

/** 正在取的不重复取，没有取到的重新取。 */
async function fetchPicture(address: string): Promise<void> {
  const known = pictures.get(address);
  if (known && (!known.complete || known.naturalWidth)) {
    await known.decode().catch(() => undefined);
    return;
  }
  const picture = new Image();
  picture.src = address;
  pictures.set(address, picture);
  await picture.decode().catch(() => undefined);
  // 等它的一方可能已经不再等了，例如引力波。
  if (picture.naturalWidth) for (const redraw of viewers) redraw();
}

function addressOf(image: string): string | undefined {
  return /^url\("(.*)"\)$/.exec(image)?.[1];
}

/** 取来 `root` 中标有 `data-backdrop` 的元素的底图。 */
export async function loadBackdrops(root: Element): Promise<void> {
  const styles = [...root.querySelectorAll('[data-backdrop]')].flatMap((element) => [
    getComputedStyle(element),
    getComputedStyle(element, '::before'),
  ]);
  const loading = styles.map(({ display, backgroundImage }) => {
    const address = addressOf(backgroundImage);
    return display === 'none' || !address ? undefined : fetchPicture(address);
  });
  await Promise.all(loading);
}

/** 依次画出各层底色与底图。底图的大小可以是长度、百分比或 `cover`，不支持 `contain`。 */
export function paintBackgrounds(
  context: CanvasRenderingContext2D,
  style: CSSStyleDeclaration,
  box: Box,
  shape: Path2D,
  scale: number,
): void {
  const color = style.backgroundColor;
  if (alphaOf(color) > 0) {
    context.fillStyle = color;
    context.fill(shape);
  }
  if (style.backgroundImage === 'none') return;
  const images = splitTop(style.backgroundImage);
  const sizes = splitTop(style.backgroundSize);
  const places = splitTop(style.backgroundPosition);
  const repeats = splitTop(style.backgroundRepeat);
  const pick = (list: readonly string[], index: number): string => list[index % list.length] ?? '';
  context.save();
  context.clip(shape);
  for (let index = images.length - 1; index >= 0; index -= 1) {
    const image = images[index] ?? '';
    const { width, height } = sizeOf(pick(sizes, index), image, box, scale);
    const [px = '0%', py = '0%'] = pick(places, index).split(/ (?![^(]*\))/);
    const tile = {
      x: box.x + length(px, box.width - width, scale),
      y: box.y + length(py, box.height - height, scale),
      width,
      height,
    };
    if (width <= 0 || height <= 0) continue;
    context.save();
    context.beginPath();
    context.rect(tile.x, tile.y, width, pick(repeats, index) === 'no-repeat' ? height : box.height);
    context.clip();
    fill(context, image, tile, scale);
    context.restore();
  }
  context.restore();
}

/** 一层底图的大小。`cover` 按图片原来的比例铺满；渐变没有自己的比例，与元素一样大。 */
function sizeOf(size: string, image: string, box: Box, scale: number): { readonly width: number; readonly height: number } {
  if (size === 'cover') {
    const { naturalWidth = 0, naturalHeight = 0 } = pictures.get(addressOf(image) ?? '') ?? {};
    if (!naturalWidth || !naturalHeight) return box;
    const share = Math.max(box.width / naturalWidth, box.height / naturalHeight);
    return { width: naturalWidth * share, height: naturalHeight * share };
  }
  const [width = 'auto', height = 'auto'] = size.split(/ (?![^(]*\))/);
  return {
    width: width === 'auto' ? box.width : length(width, box.width, scale),
    height: height === 'auto' ? box.height : length(height, box.height, scale),
  };
}

/** 用一种渐变或图片填满 `box`。 */
export function fill(context: CanvasRenderingContext2D, image: string, box: Box, scale = 1): void {
  const address = addressOf(image);
  if (address) {
    const picture = pictures.get(address);
    if (picture?.naturalWidth) context.drawImage(picture, box.x, box.y, box.width, box.height);
    else if (!picture) void fetchPicture(address);
    return;
  }
  const match = /^(repeating-)?(linear|radial)-gradient\((.*)\)$/.exec(image);
  if (!match) return;
  const [, repeating, kind, inside = ''] = match;
  const parts = splitTop(inside);
  const isShaped = !/^(rgb|color|#|transparent)/.test(parts[0] ?? '');
  const shape = isShaped ? (parts.shift() ?? '') : '';
  context.save();
  if (kind === 'linear') {
    const { from, to, span } = lineOf(shape, box);
    const stops = stopsOf(parts, span, scale);
    const gradient = context.createLinearGradient(from.x, from.y, to.x, to.y);
    addStops(gradient, repeating ? repeated(stops) : stops);
    context.fillStyle = gradient;
  } else {
    const at = /at ([\d.]+)% ([\d.]+)%/.exec(shape);
    const radii = /([\d.]+)% ([\d.]+)%/.exec(shape.split('at')[0] ?? '');
    const [rx, ry] = [((Number(radii?.[1]) || 50) / 100) * box.width, ((Number(radii?.[2]) || 50) / 100) * box.height];
    context.beginPath();
    context.rect(box.x, box.y, box.width, box.height);
    context.clip();
    context.translate(
      box.x + ((Number(at?.[1]) || 50) / 100) * box.width,
      box.y + ((Number(at?.[2]) || 50) / 100) * box.height,
    );
    context.scale(1, ry / rx);
    const gradient = context.createRadialGradient(0, 0, 0, 0, 0, rx);
    addStops(gradient, stopsOf(parts, rx, scale));
    context.fillStyle = gradient;
    context.fillRect(-9_999, -9_999, 19_998, 19_998);
    context.restore();
    return;
  }
  context.fillRect(box.x, box.y, box.width, box.height);
  context.restore();
}

interface Stop {
  readonly at: number;
  readonly color: string;
}

/** 渐变线的两端与长度。 */
function lineOf(shape: string, { x, y, width, height }: Box) {
  const named = { 'to top': 0, 'to right': 90, 'to bottom': 180, 'to left': 270 }[shape];
  const degrees = named ?? (shape.endsWith('deg') ? Number.parseFloat(shape) : 180);
  const angle = (degrees * Math.PI) / 180;
  const [dx, dy] = [Math.sin(angle), -Math.cos(angle)];
  const span = Math.abs(width * dx) + Math.abs(height * dy);
  const [cx, cy] = [x + width / 2, y + height / 2];
  return {
    from: { x: cx - (dx * span) / 2, y: cy - (dy * span) / 2 },
    to: { x: cx + (dx * span) / 2, y: cy + (dy * span) / 2 },
    span,
  };
}

function stopsOf(parts: readonly string[], span: number, scale: number): Stop[] {
  const stops: { at: number | undefined; color: string }[] = [];
  for (const part of parts) {
    const words = part.split(/ (?![^(]*\))/);
    const color = words[0] ?? '';
    const places = words.slice(1).map((word) => length(word, span, scale) / span);
    for (const at of places.length ? places : [undefined]) stops.push({ at, color });
  }
  const last = stops.length - 1;
  stops.forEach((stop, index) => {
    if (stop.at !== undefined) return;
    if (index === 0) stop.at = 0;
    else if (index === last) stop.at = Math.max(1, stops[index - 1]?.at ?? 0);
    else {
      const next = stops.findIndex(({ at }, other) => other > index && at !== undefined);
      const before = stops[index - 1]?.at ?? 0;
      const after = next < 0 ? 1 : (stops[next]?.at ?? 1);
      stop.at = before + (after - before) / ((next < 0 ? last : next) - index + 1);
    }
  });
  let highest = -Infinity;
  return stops.map(({ at = 0, color }) => {
    highest = Math.max(highest, at);
    return { at: highest, color };
  });
}

function repeated(stops: readonly Stop[]): Stop[] {
  const [first, last] = [stops[0]?.at ?? 0, stops.at(-1)?.at ?? 1];
  const period = last - first;
  if (!(period > 1e-4)) return [...stops];
  const all: Stop[] = [];
  for (let start = first; start < 1 && all.length < 2_000; start += period) {
    all.push(...stops.map(({ at, color }) => ({ at: start + at - first, color })));
  }
  return all;
}

/** 画布按未乘透明度的颜色插值，因此完全透明的一端改用相邻的颜色，否则中间会发灰。 */
function addStops(gradient: CanvasGradient, stops: readonly Stop[]): void {
  const add = (at: number, color: string): void => {
    if (at >= 0 && at <= 1) gradient.addColorStop(at, color);
  };
  const ends = cut(stops);
  ends.forEach(({ at, color }, index) => {
    if (alphaOf(color) > 0) {
      add(at, color);
      return;
    }
    for (const near of [ends[index - 1], ends[index + 1]]) {
      if (near && alphaOf(near.color) > 0) add(at, clear(near.color));
      else if (near) add(at, 'transparent');
    }
  });
}

/** 去掉 0 到 1 之外的部分，并在两端补上颜色。 */
function cut(stops: readonly Stop[]): Stop[] {
  const first = stops.findLast(({ at }) => at <= 0) ?? stops[0];
  const last = stops.find(({ at }) => at >= 1) ?? stops.at(-1);
  const inside = stops.filter(({ at }) => at > 0 && at < 1);
  const ends: Stop[] = [];
  if (first) ends.push({ at: 0, color: first.color });
  ends.push(...inside);
  if (last) ends.push({ at: 1, color: last.color });
  return ends;
}

/** `50%`、`12px` 与 `calc(100% - 12px)`。 */
function length(value: string, whole: number, scale: number): number {
  let sum = 0;
  for (const [, sign, amount, unit] of value.matchAll(/(?:^|([+-]) |\()?(-?[\d.]+(?:e-?\d+)?)(px|%)/g)) {
    sum += (sign === '-' ? -1 : 1) * Number(amount) * (unit === '%' ? whole / 100 : scale);
  }
  return sum;
}

/** 颜色的各个数值，写法为 `rgb(1, 2, 3)`、`rgba(1, 2, 3, 0.4)` 或 `color(srgb 0.1 0.2 0.3 / 0.4)`。 */
function numbersOf(color: string): number[] {
  return (color.replace('color(srgb', '').match(/-?[\d.]+(?:e-?\d+)?/g) ?? []).map(Number);
}

export function alphaOf(color: string): number {
  if (color === 'transparent') return 0;
  return numbersOf(color)[3] ?? 1;
}

/** 同一种颜色，完全透明。 */
function clear(color: string): string {
  const [r = 0, g = 0, b = 0] = numbersOf(color);
  return color.startsWith('color(') ? `color(srgb ${r} ${g} ${b} / 0)` : `rgba(${r}, ${g}, ${b}, 0)`;
}
