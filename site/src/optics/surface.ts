/** 页面上的玻璃。全部玻璃由同一个着色器绘制，再搬到各自的画布上，页面因此只多占用一份显存与一次编译。 */
import { isDark } from '../scripts/theme';
import { Pass } from './gl';
import { paint } from './paint';
import encode from './shaders/encode.glsl?raw';
import glass from './shaders/glass.glsl?raw';
import source from './shaders/pane.frag.glsl?raw';

/** 一块画布上的玻璃块数上限。 */
const PANES = 8;

/** 着色程度与磨砂程度，由 `data-glass` 的取值选择；数值与首屏的街景相同（street/panes.ts）。 */
const LOOKS = {
  bar: { day: 0.5, night: 0.62, frost: 0.95, solid: 0 },
  clear: { day: 0.3, night: 0.4, frost: 0.7, solid: 0 },
  ink: { day: 0.985, night: 0.95, frost: 0.5, solid: 1 },
  card: { day: 0.52, night: 0.62, frost: 0.95, solid: 0 },
  /** 上面有大段文字，更不透明。 */
  sheet: { day: 0.8, night: 0.84, frost: 1, solid: 0 },
} as const;
export type Look = keyof typeof LOOKS;

export function isLook(name: string): name is Look {
  return name in LOOKS;
}

/** 单位为 CSS 像素。同一块画布上的各个位置使用同一个原点。 */
export interface Box {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export interface Pane extends Box {
  readonly radius: number;
  readonly look: Look;
  /** 0 为平常的样子，1 为升起的透镜：几乎透明，并放大下面的画面。 */
  readonly lift?: number;
}

export interface Lens extends Box {
  readonly alpha: number;
  /** 白天与夜晚提亮的程度。 */
  readonly day: number;
  readonly night: number;
  /** 0 为贴在底座上的一片，1 为浮起来放大文字的透镜。 */
  readonly lift: number;
}

export interface Content extends Box {
  readonly alpha: number;
  /** 模糊的程度，每加一模糊一倍。 */
  readonly blur: number;
  readonly scale: number;
}

let shared: Pass | undefined;
let count = 0;
/** 文字先画在这里，再交给着色器。 */
const words = document.createElement('canvas');

function pass(): Pass {
  // 手机浏览器在后台可能收回显存，回来之后重新建立。
  if (shared?.isLost) shared = undefined;
  shared ??= new Pass(document.createElement('canvas'), [`#define PANES ${PANES}`, encode, glass, source], {
    alpha: true,
    premultipliedAlpha: true,
  });
  return shared;
}

export class Surface {
  readonly canvas = document.createElement('canvas');
  readonly #id = (count += 1);
  readonly #context: CanvasRenderingContext2D;
  #area: Box = { x: 0, y: 0, width: 1, height: 1 };
  #behind: Box = this.#area;
  #ratio = 1;
  /** 背后的画面放在哪里；还没有画时为 `undefined`。 */
  #seen: Pass | undefined;

  /** 浏览器不支持时抛出错误。 */
  constructor() {
    pass();
    const context = this.canvas.getContext('2d');
    if (!context) throw new Error('无法创建画布');
    this.#context = context;
    this.canvas.ariaHidden = 'true';
    // 画布默认宽 300 像素，第一次绘制之前会撑宽页面。
    this.area = this.#area;
  }

  /** 画布的位置与大小。 */
  get area(): Box {
    return this.#area;
  }

  set area(area: Box) {
    this.#area = area;
    this.#ratio = Math.min(devicePixelRatio, 2);
    this.canvas.width = Math.round(area.width * this.#ratio);
    this.canvas.height = Math.round(area.height * this.#ratio);
  }

  /** 背后的画面没有画，或者已经丢失。 */
  get isBlank(): boolean {
    return !this.#seen || this.#seen !== pass();
  }

  /** 画下 `area` 背后的页面，`skip` 为真的元素除外。原点不在窗口左上角时，由 `from` 给出它在窗口中的位置。 */
  look(
    area: Box,
    skip: (element: Element) => boolean,
    from: { readonly x: number; readonly y: number; readonly isCoarse?: boolean; readonly fade?: number; readonly root?: Element } = { x: 0, y: 0 },
  ): void {
    const sheet = document.createElement('canvas');
    const ratio = from.isCoarse ? 1 : this.#ratio;
    // 引力波盖在页面上，不是背后的内容。
    const isLeft = (element: Element): boolean => element.className === 'wave' || skip(element);
    paint(sheet, { ...area, x: area.x + from.x, y: area.y + from.y, ratio, skip: isLeft }, from.root);
    const context = from.fade ? sheet.getContext('2d') : null;
    if (context) {
      context.setTransform(1, 0, 0, 1, 0, 0);
      context.globalAlpha = from.fade ?? 0;
      context.fillStyle = getComputedStyle(document.body).backgroundColor;
      context.fillRect(0, 0, sheet.width, sheet.height);
    }
    this.#seen = pass();
    this.#seen.upload(`backdrop ${this.#id}`, sheet, { isLinear: true, isLayered: true });
    this.#behind = area;
  }

  /** 背后的画面随页面移动。 */
  shift(x: number, y: number): void {
    this.#behind = { ...this.#behind, x: this.#behind.x + x, y: this.#behind.y + y };
  }

  /** 画下 `root` 中的文字，供玻璃胀开或透镜浮起时使用。`area` 是它在窗口中的位置。 */
  read(area: Box, root: Element, skip?: (element: Element) => boolean): void {
    paint(words, { ...area, ratio: this.#ratio, isClear: true, ...(skip && { skip }) }, root);
    pass().upload(`content ${this.#id}`, words, { isLayered: true });
  }

  draw(panes: readonly Pane[], lens?: Lens, content?: Content): void {
    const { canvas } = this;
    const { canvas: source } = pass();
    const ratio = this.#ratio;
    // 只增大不缩小，各块画布轮流绘制时不必反复重新分配。
    if (source.width < canvas.width) source.width = canvas.width;
    if (source.height < canvas.height) source.height = canvas.height;
    const from = this.#area;
    const middle = (box: Box): number[] => [
      (box.x + box.width / 2 - from.x) * ratio,
      (from.y + from.height - box.y - box.height / 2) * ratio,
    ];
    const half = (box: Box): number[] => [(box.width / 2) * ratio, (box.height / 2) * ratio];
    const isNight = isDark();
    const behind = this.#behind;
    const shown = panes.slice(0, PANES);
    pass().bind('backdrop', `backdrop ${this.#id}`);
    pass().bind('content', `content ${this.#id}`);
    pass().draw(
      {
        size: [canvas.width, canvas.height],
        ratio,
        isNight: Number(isNight),
        backdropBox: [
          (behind.x - from.x) * ratio,
          (from.y + from.height - behind.y - behind.height) * ratio,
          behind.width * ratio,
          behind.height * ratio,
        ],
        paneCount: shown.length,
        paneBox: shown.flatMap((one) => [...middle(one), ...half(one)]),
        paneLook: shown.flatMap(({ radius, look }) => {
          const { day, night, frost, solid } = LOOKS[look];
          return [radius * ratio, isNight ? night : day, frost, solid];
        }),
        paneLift: shown.map(({ lift = 0 }) => lift),
        lensBox: lens ? [...middle(lens), ...half(lens)] : [0, 0, 1, 1],
        lensLook: lens ? [(lens.height / 2) * ratio, lens.alpha, isNight ? lens.night : lens.day, lens.lift] : [1, 0, 0, 0],
        contentBox: content ? [...middle(content), content.width * ratio, content.height * ratio] : [0, 0, 1, 1],
        contentLook: content ? [content.alpha, content.blur, content.scale, 0] : [0, 0, 1, 0],
      },
      [canvas.width, canvas.height],
    );
    this.#context.clearRect(0, 0, canvas.width, canvas.height);
    this.#context.drawImage(
      source,
      0,
      source.height - canvas.height,
      canvas.width,
      canvas.height,
      0,
      0,
      canvas.width,
      canvas.height,
    );
  }

  dispose(): void {
    this.#seen = undefined;
    shared?.drop(`backdrop ${this.#id}`);
    shared?.drop(`content ${this.#id}`);
  }
}
