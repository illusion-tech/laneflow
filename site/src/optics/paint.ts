/**
 * 把页面此刻的样子画进一张图，供引力波与玻璃取样。浏览器不允许网页读取屏幕上的像素，因此按排好的位置重画：
 * 底色、渐变、边框、影子、文字、图形、图片与录屏的当前一帧。只支持本站的样式用到的写法；样式中新增写法时，
 * 用 site/README.md 中的办法与截图比较。
 */
import { fill, paintBackgrounds, parseShadows, splitTop } from './css';

export interface View {
  /** 画面左上角在窗口中的位置与画面的大小，单位为 CSS 像素。 */
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  /** 每个 CSS 像素对应的画面像素。 */
  readonly ratio: number;
  /** 只画 `root` 里面的内容，其余透明；平时先铺上页面的底色。 */
  readonly isClear?: boolean;
  /** 不画的元素，连同其中的内容。 */
  readonly skip?: (element: Element) => boolean;
}

interface Box {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

interface Clip {
  readonly box: Box;
  readonly corners: readonly number[];
}

/** 由上级传给下级的状态。 */
interface Inherited {
  readonly scale: number;
  readonly alpha: number;
  readonly clips: readonly Clip[];
}

/** 一个层叠单位：自己的内容，以及其中单独排序的部分。 */
interface Layer {
  readonly z: number;
  readonly steps: (() => void)[];
  readonly layers: Layer[];
  /** 渐隐的遮罩与它的范围。 */
  readonly mask?: { readonly image: string; readonly box: Box };
}

/** 影子与伸出的部分最多超出元素这么远；更远的元素不画。 */
const REACH = 90;
/** 画影子时，把投下影子的形状移到画面之外。 */
const AWAY = 20_000;
const CORNERS = ['TopLeft', 'TopRight', 'BottomRight', 'BottomLeft'] as const;
const SIDES = ['Top', 'Right', 'Bottom', 'Left'] as const;

/** 画之前要先重画一遍的街景：WebGL 的画布在显示之后不再保留画面。 */
const scenes = new Set<() => void>();
/** 折射背后页面的玻璃，页面改变之后要重画。 */
const glasses = new Set<(hasChanged: boolean) => void>();

export function onPaint(redraw: () => void): void {
  scenes.add(redraw);
}

export function onPaintGlass(redraw: (hasChanged: boolean) => void): void {
  glasses.add(redraw);
}

/** 画整个页面之前调用。`hasChanged` 为页面刚刚换了主题或语言，全部玻璃都要重画。 */
export function paintGlass(hasChanged: boolean): void {
  for (const redraw of glasses) redraw(hasChanged);
}

/** `root` 中的内容，默认是整个页面。 */
export function paint(canvas: HTMLCanvasElement, view: View, root: Element = document.body): void {
  if (!view.isClear) for (const redraw of scenes) redraw();
  const [width, height] = [Math.round(view.width * view.ratio), Math.round(view.height * view.ratio)];
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext('2d');
  if (context) new Painter(context, view).run(root);
}

class Painter {
  readonly #view: View;
  readonly #ascents = new Map<string, number>();
  #context: CanvasRenderingContext2D;

  constructor(context: CanvasRenderingContext2D, view: View) {
    this.#context = context;
    this.#view = view;
    this.#aim(context, view);
  }

  run(root: Element): void {
    const { x, y, width, height } = this.#view;
    if (!this.#view.isClear) {
      this.#context.fillStyle = getComputedStyle(document.body).backgroundColor;
      this.#context.fillRect(x, y, width, height);
    }
    const layer: Layer = { z: 0, steps: [], layers: [] };
    this.#children(root, { scale: 1, alpha: 1, clips: [] }, layer.steps, layer.layers);
    this.#draw(layer);
  }

  #aim(context: CanvasRenderingContext2D, { x, y }: { readonly x: number; readonly y: number }): void {
    const { ratio } = this.#view;
    context.setTransform(ratio, 0, 0, ratio, -x * ratio, -y * ratio);
  }

  // —— 收集：按层叠次序排好要画的内容 ——

  #visit(element: Element, from: Inherited, steps: (() => void)[], layers: Layer[]): void {
    if (this.#view.skip?.(element)) return;
    const style = getComputedStyle(element);
    if (style.display === 'none') return;
    const box = element.getBoundingClientRect();
    if (box.width && box.height && !this.#isNear(box)) return;
    const alpha = from.alpha * Number(style.opacity);
    if (alpha < 0.01) return;
    const scale = from.scale * scaleOf(style);
    const corners = cornersOf(style, scale);
    const inset = style.clipPath.startsWith('inset(') ? insetOf(style.clipPath, box) : undefined;
    const clips = inset ? [...from.clips, { box: inset, corners: [0, 0, 0, 0] }] : from.clips;
    const own = this.#layerFor(style, box, steps, layers);

    if (style.visibility === 'visible') {
      // 折行的行内元素，每一行各有一块底色。
      const parts = style.display === 'inline' ? [...element.getClientRects()] : [box];
      for (const part of parts) {
        own.steps.push(this.#clipped(clips, alpha, () => this.#drawBox(part, style, corners, scale, element)));
      }
    }
    if (style.display === 'list-item' && style.listStyleType === 'disc') {
      own.steps.push(this.#clipped(clips, alpha, () => this.#drawBullet(element, style, scale)));
    }
    if (element.localName === 'svg') {
      const inside = style.overflowX === 'visible' ? clips : [...clips, { box, corners: [0, 0, 0, 0] }];
      this.#collectDrawing(element, { scale, alpha, clips: inside }, own.steps);
      return;
    }
    const isClipping = style.overflowX !== 'visible' || style.overflowY !== 'visible';
    const inner = isClipping ? [...clips, { box: withinBorders(box, style, scale), corners }] : clips;
    const inherited: Inherited = { scale, alpha, clips: inner };
    this.#visitPseudo(element, '::before', inherited, own.steps, own.layers);
    this.#children(element, inherited, own.steps, own.layers);
    this.#visitPseudo(element, '::after', inherited, own.steps, own.layers);
  }

  #children(parent: Element, from: Inherited, steps: (() => void)[], layers: Layer[]): void {
    for (const node of parent.childNodes) {
      if (isElement(node)) this.#visit(node, from, steps, layers);
      else if (isText(node) && node.data.trim()) {
        const style = getComputedStyle(parent);
        if (style.visibility !== 'visible') continue;
        steps.push(this.#clipped(from.clips, from.alpha, () => this.#drawText(node, style, from.scale)));
      }
    }
  }

  /** 伪元素没有位置可读，绝对定位的由样式的取值算出，其他的不画。 */
  #visitPseudo(
    parent: Element,
    name: '::before' | '::after',
    from: Inherited,
    steps: (() => void)[],
    layers: Layer[],
  ): void {
    const style = getComputedStyle(parent, name);
    if (style.content === 'none' || style.content === 'normal' || style.display === 'none') return;
    if (style.position !== 'absolute' || style.visibility !== 'visible') return;
    const alpha = from.alpha * Number(style.opacity);
    if (alpha < 0.01) return;
    const holder = containingBlock(parent);
    const around = withinBorders(holder.getBoundingClientRect(), getComputedStyle(holder), from.scale);
    const size = (value: string): number => (Number.parseFloat(value) || 0) * from.scale;
    const box = new DOMRect(
      around.x + size(style.left) + size(style.marginLeft),
      around.y + size(style.top) + size(style.marginTop),
      size(style.width),
      size(style.height),
    );
    if (!this.#isNear(box)) return;
    const own = this.#layerFor(style, box, steps, layers);
    const corners = cornersOf(style, from.scale);
    own.steps.push(
      this.#clipped(from.clips, alpha, () => {
        const context = this.#context;
        if (style.transform !== 'none' || style.rotate !== 'none') {
          const [x = 0, y = 0] = style.transformOrigin.split(' ').map(Number.parseFloat);
          context.translate(box.x + x, box.y + y);
          if (style.rotate !== 'none') context.rotate((Number.parseFloat(style.rotate) * Math.PI) / 180);
          const { a, b, c, d, e, f } = new DOMMatrix(style.transform);
          context.transform(a, b, c, d, e, f);
          context.translate(-box.x - x, -box.y - y);
        }
        if (isRim(style)) this.#drawRim(box, style, corners);
        else this.#drawBox(box, style, corners, from.scale);
      }),
    );
  }

  /** 单独排序的元素得到自己的一层；其余的与上级画在一起。 */
  #layerFor(
    style: CSSStyleDeclaration,
    box: Box,
    steps: (() => void)[],
    layers: Layer[],
  ): { steps: (() => void)[]; layers: Layer[] } {
    const isMasked = style.maskImage !== 'none' && style.maskImage !== '' && !isRim(style);
    const isOrdered = style.zIndex !== 'auto';
    const isContext =
      isMasked ||
      isOrdered ||
      style.isolation === 'isolate' ||
      Number(style.opacity) < 1 ||
      [style.transform, style.translate, style.scale, style.rotate].some((value) => value !== 'none') ||
      style.position === 'fixed' ||
      style.position === 'sticky';
    if (!isContext && style.position === 'static') return { steps, layers };
    const layer: Layer = {
      z: isOrdered ? Number(style.zIndex) : 0,
      steps: [],
      layers: [],
      ...(isMasked ? { mask: { image: style.maskImage, box } } : {}),
    };
    layers.push(layer);
    return { steps: layer.steps, layers: isContext ? layer.layers : layers };
  }

  #clipped(clips: readonly Clip[], alpha: number, draw: () => void): () => void {
    return () => {
      const context = this.#context;
      context.save();
      for (const { box, corners } of clips) {
        context.beginPath();
        context.roundRect(box.x, box.y, Math.max(0, box.width), Math.max(0, box.height), [...corners]);
        context.clip();
      }
      context.globalAlpha = alpha;
      draw();
      context.restore();
    };
  }

  #isNear(box: Box): boolean {
    const { x, y, width, height } = this.#view;
    return (
      box.x < x + width + REACH &&
      box.x + box.width > x - REACH &&
      box.y < y + height + REACH &&
      box.y + box.height > y - REACH
    );
  }

  // —— 绘制 ——

  #draw(layer: Layer): void {
    if (layer.mask) {
      this.#drawMasked(layer, layer.mask);
      return;
    }
    // 排序是稳定的，次序相同的按文档中的先后。
    const layers = [...layer.layers].sort((a, b) => a.z - b.z);
    for (const item of layers) if (item.z < 0) this.#draw(item);
    for (const step of layer.steps) step();
    for (const item of layers) if (item.z >= 0) this.#draw(item);
  }

  /** 先画在一张单独的图上，按遮罩渐隐之后再放回来。 */
  #drawMasked({ mask: _, ...layer }: Layer, { image, box }: NonNullable<Layer['mask']>): void {
    const { ratio } = this.#view;
    const main = this.#context;
    const canvas = document.createElement('canvas');
    const at = { x: Math.floor(box.x), y: Math.max(Math.floor(box.y), Math.floor(this.#view.y)) };
    const bottom = Math.min(box.y + box.height, this.#view.y + this.#view.height);
    canvas.width = Math.ceil((box.x + box.width - at.x) * ratio);
    canvas.height = Math.ceil((bottom - at.y) * ratio);
    const context = canvas.getContext('2d');
    if (!context || !canvas.width || canvas.height <= 0) return;
    this.#aim(context, at);
    this.#context = context;
    this.#under = main;
    this.#draw(layer);
    this.#under = undefined;
    this.#context = main;
    context.globalCompositeOperation = 'destination-in';
    for (const part of splitTop(image)) fill(context, part, box);
    main.drawImage(canvas, at.x, at.y, canvas.width / ratio, canvas.height / ratio);
  }

  /** 正在画带遮罩的部分时，已经画好的页面。 */
  #under: CanvasRenderingContext2D | undefined;

  /** 浏览器把方块的边缘对齐到画面像素，这里也一样，细线才同样清晰。 */
  #snapped({ x, y, width, height }: Box): Box {
    const { x: left, y: top, ratio } = this.#view;
    const across = (value: number): number => Math.round((value - left) * ratio) / ratio + left;
    const down = (value: number): number => Math.round((value - top) * ratio) / ratio + top;
    return { x: across(x), y: down(y), width: across(x + width) - across(x), height: down(y + height) - down(y) };
  }

  #drawBox(
    place: Box,
    style: CSSStyleDeclaration,
    corners: readonly number[],
    scale: number,
    element?: Element,
  ): void {
    const context = this.#context;
    const box = this.#snapped(place);
    const shadows = style.boxShadow === 'none' ? [] : parseShadows(style.boxShadow, scale);
    const outline = (by = 0, { x, y } = { x: 0, y: 0 }): Path2D => {
      const path = new Path2D();
      const radii = corners.map((radius) => (radius > 0 ? Math.max(0, radius + by) : 0));
      const [width, height] = [Math.max(0, box.width + 2 * by), Math.max(0, box.height + 2 * by)];
      path.roundRect(box.x - by + x, box.y - by + y, width, height, radii);
      return path;
    };
    for (const shadow of [...shadows].reverse()) {
      if (shadow.isInset) continue;
      context.save();
      const outside = outline();
      outside.rect(box.x - AWAY, box.y - AWAY, 2 * AWAY + box.width, 2 * AWAY + box.height);
      context.clip(outside, 'evenodd');
      this.#cast(shadow, (at) => context.fill(outline(shadow.spread, at)));
      context.restore();
    }
    const blurred = /blur\(([\d.]+)px\)/.exec(style.backdropFilter);
    if (blurred) this.#drawBehind(box, outline(), Number(blurred[1]) * scale);
    paintBackgrounds(context, style, box, outline(), scale);
    for (const shadow of [...shadows].reverse()) {
      if (!shadow.isInset) continue;
      context.save();
      context.clip(outline());
      this.#cast(shadow, (at) => {
        const frame = outline(-shadow.spread, at);
        frame.rect(box.x - 400 + at.x, box.y - 400 + at.y, box.width + 800, box.height + 800);
        context.fill(frame, 'evenodd');
      });
      context.restore();
    }
    if (element) this.#drawReplaced(element, style, box, corners, scale);
    this.#drawBorders(box, style, corners, scale);
    if (element?.matches(':focus-visible') && style.outlineStyle !== 'none') {
      const width = Number.parseFloat(style.outlineWidth) * scale;
      context.strokeStyle = style.outlineColor;
      context.lineWidth = width;
      context.stroke(outline(Number.parseFloat(style.outlineOffset) * scale + width / 2));
    }
  }

  /** 画影子。有模糊时形状画在画面之外，只有影子落进来。 */
  #cast(
    { color, x, y, blur }: ReturnType<typeof parseShadows>[number],
    draw: (at: { x: number; y: number }) => void,
  ): void {
    const context = this.#context;
    const { ratio } = this.#view;
    context.fillStyle = color;
    if (blur < 0.1) {
      draw({ x, y });
      return;
    }
    context.shadowColor = color;
    context.fillStyle = '#000';
    context.shadowBlur = blur * ratio;
    context.shadowOffsetX = (x + AWAY) * ratio;
    context.shadowOffsetY = y * ratio;
    draw({ x: -AWAY, y: 0 });
  }

  /** 磨砂：把已经画好的部分缩小再放大，代替高斯模糊。Safari 的画布不支持 `filter`。 */
  #drawBehind(box: Box, shape: Path2D, blur: number): void {
    const context = this.#context;
    const source = (this.#under ?? context).canvas;
    const { x, y, ratio } = this.#view;
    const pad = blur * 2;
    const [left, top] = [Math.max(x, box.x - pad), Math.max(y, box.y - pad)];
    const right = Math.min(x + this.#view.width, box.x + box.width + pad);
    const bottom = Math.min(y + this.#view.height, box.y + box.height + pad);
    if (right <= left || bottom <= top) return;
    const small = soften(source, {
      x: (left - x) * ratio,
      y: (top - y) * ratio,
      width: (right - left) * ratio,
      height: (bottom - top) * ratio,
    }, blur * ratio);
    if (!small) return;
    context.save();
    context.clip(shape);
    context.imageSmoothingQuality = 'high';
    context.drawImage(small, left, top, right - left, bottom - top);
    context.restore();
  }

  #drawBorders(box: Box, style: CSSStyleDeclaration, corners: readonly number[], scale: number): void {
    const context = this.#context;
    const sides = SIDES.map((side) => ({
      width: style[`border${side}Style`] === 'none' ? 0 : Number.parseFloat(style[`border${side}Width`]) * scale,
      color: style[`border${side}Color`],
      kind: style[`border${side}Style`],
    }));
    const [top, right, bottom, left] = sides;
    if (!top || !right || !bottom || !left) return;
    const isEven = sides.every(({ width, color }) => width === top.width && color === top.color);
    if (isEven) {
      if (!top.width) return;
      const inset = top.width / 2;
      context.strokeStyle = top.color;
      context.lineWidth = top.width;
      if (top.kind === 'dashed') context.setLineDash([top.width * 2, top.width * 2]);
      context.beginPath();
      const radii = corners.map((radius) => Math.max(0, radius - inset));
      context.roundRect(box.x + inset, box.y + inset, box.width - top.width, box.height - top.width, radii);
      context.stroke();
      context.setLineDash([]);
      return;
    }
    const line = ({ width, color, kind }: typeof top, x: number, y: number, w: number, h: number): void => {
      if (!width) return;
      context.fillStyle = color;
      if (kind !== 'dashed') {
        context.fillRect(x, y, w, h);
        return;
      }
      const dash = Math.max(3 * width, 3);
      for (let at = 0; at < w; at += 2 * dash) context.fillRect(x + at, y, Math.min(dash, w - at), h);
    };
    line(top, box.x, box.y, box.width, top.width);
    line(bottom, box.x, box.y + box.height - bottom.width, box.width, bottom.width);
    line(left, box.x, box.y, left.width, box.height);
    line(right, box.x + box.width - right.width, box.y, right.width, box.height);
  }

  /** 玻璃的亮边：沿边缘的一圈渐变。 */
  #drawRim(box: Box, style: CSSStyleDeclaration, corners: readonly number[]): void {
    const context = this.#context;
    const width = Number.parseFloat(style.paddingTop);
    const ring = new Path2D();
    ring.roundRect(box.x, box.y, box.width, box.height, [...corners]);
    const inner = corners.map((radius) => Math.max(0, radius - width));
    ring.roundRect(box.x + width, box.y + width, box.width - 2 * width, box.height - 2 * width, inner);
    context.clip(ring, 'evenodd');
    fill(context, style.backgroundImage, box);
  }

  #drawReplaced(
    element: Element,
    style: CSSStyleDeclaration,
    box: Box,
    corners: readonly number[],
    scale: number,
  ): void {
    const source = sourceOf(element);
    if (!source) return;
    const inside = withinBorders(box, style, scale);
    const pad = (side: (typeof SIDES)[number]): number => Number.parseFloat(style[`padding${side}`]) * scale;
    const area = {
      x: inside.x + pad('Left'),
      y: inside.y + pad('Top'),
      width: inside.width - pad('Left') - pad('Right'),
      height: inside.height - pad('Top') - pad('Bottom'),
    };
    const grow = { cover: Math.max, contain: Math.min }[style.objectFit];
    const fit = grow?.(area.width / source.width, area.height / source.height);
    const [width, height] = fit ? [source.width * fit, source.height * fit] : [area.width, area.height];
    const [px = 50, py = 50] = style.objectPosition.split(' ').map(Number.parseFloat);
    const context = this.#context;
    context.save();
    context.beginPath();
    context.roundRect(box.x, box.y, box.width, box.height, [...corners]);
    context.clip();
    context.beginPath();
    context.rect(area.x, area.y, area.width, area.height);
    context.clip();
    context.imageSmoothingQuality = 'high';
    const [x, y] = [area.x + ((area.width - width) * px) / 100, area.y + ((area.height - height) * py) / 100];
    context.drawImage(source.image, x, y, width, height);
    context.restore();
  }

  /** 行框顶端到基线的距离。 */
  #ascent(context: CanvasRenderingContext2D): number {
    let value = this.#ascents.get(context.font);
    if (value === undefined) {
      value = Math.round(context.measureText('x').fontBoundingBoxAscent);
      this.#ascents.set(context.font, value);
    }
    return value;
  }

  #drawText(text: Text, style: CSSStyleDeclaration, scale: number): void {
    const range = text.ownerDocument.createRange();
    range.selectNodeContents(text);
    if (![...range.getClientRects()].some((line) => this.#isNear(line))) return;
    const context = this.#context;
    const size = Number.parseFloat(style.fontSize) * scale;
    context.font = `${style.fontStyle} ${style.fontWeight} ${size}px ${style.fontFamily}`;
    context.fillStyle = style.color;
    context.textBaseline = 'alphabetic';
    const up = this.#ascent(context);
    const isTabular = style.fontVariantNumeric.includes('tabular');
    const isUpper = style.textTransform === 'uppercase';
    const lines = lineUnder(text, style, scale);
    let underline: { left: number; right: number; y: number } | undefined;
    const finish = (): void => {
      if (underline && lines) {
        const { left, right, y } = underline;
        const line = this.#snapped({ x: left, y, width: right - left, height: 0 });
        context.fillRect(line.x, line.y, line.width, Math.max(1, Math.round(lines.width * this.#view.ratio)) / this.#view.ratio);
      }
      underline = undefined;
    };
    // 逐字放置，字距与换行都与页面相同。
    for (let index = 0; index < text.data.length; ) {
      const character = String.fromCodePoint(text.data.codePointAt(index) ?? 32);
      const next = index + character.length;
      range.setStart(text, index);
      range.setEnd(text, next);
      index = next;
      const place = range.getClientRects()[0];
      if (!place?.width || !this.#isNear(place)) continue;
      if (lines) {
        const y = place.top + up + lines.offset;
        if (underline?.y !== y) finish();
        underline ??= { left: place.left, right: place.right, y };
        underline.right = place.right;
      }
      if (!character.trim()) continue;
      // 基线同样对齐到画面像素。
      const { ratio, y: start } = this.#view;
      const baseline = Math.round((place.top + up - start) * ratio) / ratio + start;
      const isDigit = character >= '0' && character <= '9';
      const inset = isTabular && isDigit ? (place.width - context.measureText(character).width) / 2 : 0;
      context.fillText(isUpper ? character.toUpperCase() : character, place.left + inset, baseline);
    }
    finish();
  }

  /** 列表的圆点，位置与 Chromium 一致，其他浏览器相差不到一个像素。 */
  #drawBullet(item: Element, style: CSSStyleDeclaration, scale: number): void {
    const range = item.ownerDocument.createRange();
    range.selectNodeContents(item);
    const line = range.getClientRects()[0];
    if (!line) return;
    const size = Number.parseFloat(style.fontSize) * scale;
    const context = this.#context;
    context.fillStyle = style.color;
    context.beginPath();
    context.arc(item.getBoundingClientRect().left - size * 0.76, line.top + line.height * 0.53, size * 0.155, 0, 7);
    context.fill();
  }

  // —— SVG 图形 ——

  #collectDrawing(parent: Element, from: Inherited, steps: (() => void)[]): void {
    for (const child of parent.children) {
      if (child.localName === 'mask' || child.localName === 'defs') continue;
      const style = getComputedStyle(child);
      const alpha = from.alpha * Number(style.opacity);
      if (style.display === 'none' || alpha < 0.01) continue;
      if (isShape(child)) {
        steps.push(this.#clipped(from.clips, alpha, () => this.#drawShape(child, style)));
      } else if (child.localName === 'text' || child.localName === 'tspan') {
        for (const text of child.childNodes) {
          if (!isText(text)) continue;
          steps.push(this.#clipped(from.clips, alpha, () => this.#drawText(text, style, from.scale)));
        }
      }
      this.#collectDrawing(child, { ...from, alpha }, steps);
    }
  }

  #drawShape(shape: SVGGeometryElement, style: CSSStyleDeclaration): void {
    const matrix = shape.getScreenCTM();
    if (!matrix) return;
    const context = this.#context;
    const { a, b, c, d, e, f } = matrix;
    context.transform(a, b, c, d, e, f);
    if (shape.hasAttribute('mask')) cutMoon(context, shape);
    const path = outlineOf(shape);
    const alpha = context.globalAlpha;
    if (style.fill !== 'none') {
      context.globalAlpha = alpha * Number(style.fillOpacity);
      context.fillStyle = style.fill;
      context.fill(path, style.fillRule as CanvasFillRule);
    }
    if (style.stroke !== 'none') {
      context.globalAlpha = alpha * Number(style.strokeOpacity);
      context.strokeStyle = style.stroke;
      context.lineWidth = Number.parseFloat(style.strokeWidth);
      context.lineCap = style.strokeLinecap as CanvasLineCap;
      context.lineJoin = style.strokeLinejoin as CanvasLineJoin;
      if (style.strokeDasharray !== 'none') {
        context.setLineDash(style.strokeDasharray.split(/[ ,]+/).map(Number.parseFloat));
        context.lineDashOffset = Number.parseFloat(style.strokeDashoffset);
      }
      context.stroke(path);
    }
  }
}

function isElement(node: Node): node is Element {
  return node.nodeType === Node.ELEMENT_NODE;
}

function isText(node: Node): node is Text {
  return node.nodeType === Node.TEXT_NODE;
}

/** 另一个文档中的元素不是这里的类的实例，因此按名称判断。 */
function isShape(element: Element): element is SVGGeometryElement {
  return 'getTotalLength' in element;
}

/** 文字所在的链接有下划线时，线的粗细与到基线的距离。 */
function lineUnder(text: Text, style: CSSStyleDeclaration, scale: number): { width: number; offset: number } | undefined {
  const link = text.parentElement?.closest('a');
  if (!link) return undefined;
  const own = getComputedStyle(link);
  if (!own.textDecorationLine.includes('underline')) return undefined;
  const size = Number.parseFloat(style.fontSize) * scale;
  const offset = Number.parseFloat(own.textUnderlineOffset);
  return { width: Math.max(1, size / 18), offset: Number.isNaN(offset) ? size * 0.12 : offset * scale };
}

/** 位移不影响大小；本站的变换只有位移与等比缩放。 */
function scaleOf({ transform, scale }: CSSStyleDeclaration): number {
  const own = scale === 'none' ? 1 : Number.parseFloat(scale);
  if (transform === 'none') return own;
  const { a, b } = new DOMMatrix(transform);
  return own * Math.hypot(a, b);
}

function cornersOf(style: CSSStyleDeclaration, scale: number): number[] {
  return CORNERS.map((corner) => Number.parseFloat(style[`border${corner}Radius`]) * scale);
}

function withinBorders(box: Box, style: CSSStyleDeclaration, scale: number): Box {
  const [top = 0, right = 0, bottom = 0, left = 0] = SIDES.map(
    (side) => (Number.parseFloat(style[`border${side}Width`]) || 0) * scale,
  );
  return {
    x: box.x + left,
    y: box.y + top,
    width: box.width - left - right,
    height: box.height - top - bottom,
  };
}

function insetOf(value: string, box: Box): Box {
  const parts = splitTop(value.slice(6, -1), ' ');
  const [top = '0', right = top, bottom = top, left = right] = parts;
  const size = (part: string, whole: number): number =>
    part.endsWith('%') ? (Number.parseFloat(part) / 100) * whole : calc(part, whole);
  const [t, r, b, l] = [size(top, box.height), size(right, box.width), size(bottom, box.height), size(left, box.width)];
  return { x: box.x + l, y: box.y + t, width: box.width - l - r, height: box.height - t - b };
}

/** `calc(100% - 12px)` 一类的取值。 */
function calc(value: string, whole: number): number {
  let sum = 0;
  for (const [, sign, amount, unit] of value.matchAll(/([+-]?)\s*([\d.]+)(px|%)/g)) {
    sum += (sign === '-' ? -1 : 1) * Number(amount) * (unit === '%' ? whole / 100 : 1);
  }
  return sum;
}

function containingBlock(element: Element): Element {
  let holder = element;
  while (holder.parentElement) {
    const { position, transform } = getComputedStyle(holder);
    if (position !== 'static' || transform !== 'none') return holder;
    holder = holder.parentElement;
  }
  return holder;
}

/** 玻璃亮边的遮罩只留下边缘一圈，不是渐隐。 */
function isRim(style: CSSStyleDeclaration): boolean {
  return style.maskComposite.includes('exclude');
}

interface Source {
  readonly image: CanvasImageSource;
  readonly width: number;
  readonly height: number;
}

function sourceOf(element: Element): Source | undefined {
  if (element.localName === 'img') {
    const image = element as HTMLImageElement;
    if (!image.complete || !image.naturalWidth) return undefined;
    return { image, width: image.naturalWidth, height: image.naturalHeight };
  }
  if (element.localName === 'video') {
    const video = element as HTMLVideoElement;
    if (video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return undefined;
    return { image: video, width: video.videoWidth, height: video.videoHeight };
  }
  if (element.localName === 'canvas') {
    const canvas = element as HTMLCanvasElement;
    return canvas.width && canvas.height ? { image: canvas, width: canvas.width, height: canvas.height } : undefined;
  }
  return undefined;
}

function outlineOf(shape: SVGGeometryElement): Path2D {
  const path = new Path2D();
  if (shape.localName === 'circle') {
    const { cx, cy, r } = shape as SVGCircleElement;
    path.arc(cx.baseVal.value, cy.baseVal.value, r.baseVal.value, 0, 7);
  } else if (shape.localName === 'rect') {
    const { x, y, width, height, rx, ry } = shape as SVGRectElement;
    const radius = Math.max(rx.baseVal.value, ry.baseVal.value);
    path.roundRect(x.baseVal.value, y.baseVal.value, width.baseVal.value, height.baseVal.value, radius);
  } else return new Path2D(shape.getAttribute('d') ?? '');
  return path;
}

/** 月亮的缺口在页面上用遮罩切出，这里用剪裁得到同样的形状。白天遮罩移开，不切。 */
function cutMoon(context: CanvasRenderingContext2D, shape: SVGGeometryElement): void {
  const cut = shape.ownerSVGElement?.querySelector<SVGCircleElement>('mask circle');
  if (!cut || getComputedStyle(cut).transform !== 'none') return;
  const hole = outlineOf(cut);
  hole.rect(-9, -9, 42, 42);
  context.clip(hole, 'evenodd');
}

/** 分两次缩小，返回模糊后的小图。 */
function soften(source: HTMLCanvasElement, from: Box, blur: number): HTMLCanvasElement | undefined {
  const shrink = (image: HTMLCanvasElement, area: Box, share: number): HTMLCanvasElement | undefined => {
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(area.width / share));
    canvas.height = Math.max(1, Math.round(area.height / share));
    const context = canvas.getContext('2d');
    if (!context) return undefined;
    context.imageSmoothingQuality = 'high';
    context.drawImage(image, area.x, area.y, area.width, area.height, 0, 0, canvas.width, canvas.height);
    return canvas;
  };
  const near = shrink(source, from, Math.max(1, blur / 4));
  if (!near) return undefined;
  const far = shrink(near, { x: 0, y: 0, width: near.width, height: near.height }, 4);
  return far && shrink(far, { x: 0, y: 0, width: far.width, height: far.height }, 0.5);
}
