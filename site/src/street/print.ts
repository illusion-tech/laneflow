/**
 * 把页面上的文字与图标按浏览器排好的位置画进一张图，换主题时与街景一起变形。
 * 只处理首屏用到的元素：文字、SVG 图形，以及标签下方的细线。
 */
const probe = document.createElement('canvas').getContext('2d');
const ascents = new Map<string, number>();

/** 行框顶端到基线的距离。 */
function ascent(font: string): number {
  let value = ascents.get(font);
  if (value === undefined && probe) {
    probe.font = font;
    value = Math.round(probe.measureText('x').fontBoundingBoxAscent);
    ascents.set(font, value);
  }
  return value ?? 0;
}

export interface PrintOptions {
  /** 画面左上角在窗口中的位置。 */
  readonly origin: { readonly x: number; readonly y: number };
  readonly ratio: number;
  /** 画在图中的横向位置，单位为画面像素。 */
  readonly shift?: number;
  /** 不画的元素。 */
  readonly skip?: string;
  /** 换成另一种主题下的颜色。 */
  readonly tone?: (color: string) => string;
}

export function print(canvas: HTMLCanvasElement, root: Element, options: PrintOptions): void {
  const context = canvas.getContext('2d');
  if (!context) return;
  const { origin, ratio, shift = 0, skip, tone = (color) => color } = options;
  context.save();
  context.translate(shift, 0);
  context.scale(ratio, ratio);
  context.translate(-origin.x, -origin.y);
  const base = context.getTransform();

  /** 元素连同全部上级的不透明度；看不见的为 0。 */
  const known = new Map<Element, number>([[root, 1]]);
  const opacity = (element: Element | null): number => {
    if (!element) return 1;
    let value = known.get(element);
    if (value === undefined) {
      const style = getComputedStyle(element);
      const isHidden = style.visibility === 'hidden' || style.display === 'none' || (skip && element.matches(skip));
      value = isHidden ? 0 : opacity(element.parentElement) * Number(style.opacity);
      known.set(element, value);
    }
    return value;
  };

  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const element = node instanceof Element ? node : node.parentElement;
    const alpha = opacity(element);
    if (!element || alpha < 0.01) continue;
    context.globalAlpha = alpha;
    if (node instanceof Text) printText(context, node, element, tone);
    else if (element instanceof SVGGeometryElement) printShape(context, element, base, tone);
    else if (element.matches('[data-print="stem"]')) printStem(context, element, tone);
  }
  context.restore();
}

function printText(
  context: CanvasRenderingContext2D,
  text: Text,
  parent: Element,
  tone: (color: string) => string,
): void {
  if (!text.data.trim()) return;
  const style = getComputedStyle(parent);
  context.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
  context.fillStyle = tone(style.color);
  context.textBaseline = 'alphabetic';
  const up = ascent(context.font);
  const isTabular = style.fontVariantNumeric.includes('tabular');
  const range = document.createRange();
  // 逐字放置，字距与换行都与页面相同。
  for (let index = 0; index < text.data.length; index += 1) {
    const character = text.data.charAt(index);
    if (character.trim() === '') continue;
    range.setStart(text, index);
    range.setEnd(text, index + 1);
    const place = range.getClientRects()[0];
    if (!place?.width) continue;
    const isDigit = character >= '0' && character <= '9';
    const inset = isTabular && isDigit ? (place.width - context.measureText(character).width) / 2 : 0;
    context.fillText(character, place.left + inset, place.top + up);
  }
}

function printShape(
  context: CanvasRenderingContext2D,
  shape: SVGGeometryElement,
  base: DOMMatrix,
  tone: (color: string) => string,
): void {
  const matrix = shape.getScreenCTM();
  if (!matrix || shape.closest('mask')) return;
  const style = getComputedStyle(shape);
  const { a, b, c, d, e, f } = matrix;
  context.save();
  context.setTransform(base.multiply(new DOMMatrix([a, b, c, d, e, f])));
  if (shape.hasAttribute('mask')) cutMoon(context, shape);
  const path = outline(shape);
  if (style.fill !== 'none') {
    context.fillStyle = tone(style.fill);
    context.fill(path);
  }
  if (style.stroke !== 'none') {
    context.strokeStyle = tone(style.stroke);
    context.lineWidth = Number.parseFloat(style.strokeWidth);
    context.lineCap = style.strokeLinecap as CanvasLineCap;
    context.stroke(path);
  }
  context.restore();
}

function outline(shape: SVGGeometryElement): Path2D {
  if (!(shape instanceof SVGCircleElement)) return new Path2D(shape.getAttribute('d') ?? '');
  const path = new Path2D();
  path.arc(shape.cx.baseVal.value, shape.cy.baseVal.value, shape.r.baseVal.value, 0, 7);
  return path;
}

/** 月亮的缺口在页面上用遮罩切出，这里用剪裁得到同样的形状。白天遮罩移开，不切。 */
function cutMoon(context: CanvasRenderingContext2D, shape: SVGGeometryElement): void {
  const cut = shape.ownerSVGElement?.querySelector('mask circle');
  if (!(cut instanceof SVGCircleElement) || getComputedStyle(cut).transform !== 'none') return;
  const hole = outline(cut);
  hole.rect(-9, -9, 42, 42);
  context.clip(hole, 'evenodd');
}

/** 标签与车之间由淡到深的细线。 */
function printStem(context: CanvasRenderingContext2D, stem: Element, tone: (color: string) => string): void {
  const { left, top, width, height, bottom } = stem.getBoundingClientRect();
  const fade = context.createLinearGradient(0, top, 0, bottom);
  fade.addColorStop(0, 'transparent');
  fade.addColorStop(0.4, tone(getComputedStyle(stem).color));
  context.fillStyle = fade;
  context.fillRect(left, top, width, height);
}
