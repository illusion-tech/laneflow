/** 俯视的路口。底图是图片，这里把车辆、灯色与标注画在上面的画布上，坐标以路口中心为原点，单位为米。 */
import darkCars from '../assets/board/cars-dark.webp';
import lightCars from '../assets/board/cars-light.webp';
import { beforeThemeChange, isDark, onThemeChange } from '../scripts/theme';
import { hash } from '../street/hash';

/** 底图画出的范围（米），与拍摄时相同。 */
const GROUND = { west: -78, north: -46, width: 156 };
/** 车辆图片中每辆车所占的格子（米）；车头朝右，前保险杠距左边 `front` 米。 */
const CELL = { width: 7, height: 3, front: 6.2 };
const TINTS = 5;
/** 两种主题下，白色与银灰色所在的列。 */
const PLAIN = { light: [1, 4], dark: [0, 4] } as const;
const BODY_WIDTH = 1.9;
/** 阳光把影子投向东南。 */
const SHADOW = { x: 0.62, z: 0.5, blur: 0.9 };
const SIGNALS = {
  light: ['#e5392f', '#f2a80d', '#1fae62'],
  dark: ['#ff5b4d', '#ffc23d', '#36d07c'],
} as const;

export interface Spot {
  readonly x: number;
  readonly z: number;
}

/** 画在路口上的一辆车。 */
export interface BoardCar extends Spot {
  readonly id: number;
  readonly model: number;
  /** 车身的朝向。 */
  readonly dx: number;
  readonly dz: number;
}

export interface Stop extends Spot {
  readonly dx: number;
  readonly dz: number;
}

export interface Look {
  readonly alpha?: number;
  /** 放大的倍数。 */
  readonly size?: number;
}

export class Board {
  readonly root: HTMLElement;
  readonly canvas: HTMLCanvasElement;
  readonly context: CanvasRenderingContext2D;
  /** 各款车的车身长度（米）。 */
  lengths: readonly number[] = [];
  /** 只用白色与银灰色的车，把颜色留给标注。 */
  isPlain = false;
  /** 每米的 CSS 像素数。 */
  metre = 1;
  #origin: Spot = { x: 0, z: 0 };
  #size: Spot = { x: 0, z: 0 };
  #colours = new Map<string, string>();
  readonly #ground: HTMLElement;
  readonly #cars: Partial<Record<'light' | 'dark', HTMLImageElement>> = {};
  readonly #redraw: () => void;
  readonly #shadow = softShape();

  /** 大小、主题或图片改变之后调用 `redraw`。 */
  constructor(root: HTMLElement, redraw: () => void) {
    const [canvas, ground] = [root.querySelector('canvas'), root.querySelector<HTMLElement>('.ground')];
    const context = canvas?.getContext('2d');
    if (!canvas || !context || !ground) throw new Error('浏览器没有提供二维画布');
    this.root = root;
    this.canvas = canvas;
    this.context = context;
    this.#ground = ground;
    this.#redraw = redraw;
    new ResizeObserver(() => {
      this.#measure();
      redraw();
    }).observe(root);
    onThemeChange(() => {
      this.#colours.clear();
      redraw();
    });
    beforeThemeChange((toDark) => {
      const { top, bottom } = root.getBoundingClientRect();
      if (bottom < -200 || top > innerHeight + 200) return undefined;
      return this.#load(toDark ? 'dark' : 'light').decode().catch(() => undefined);
    });
    this.#measure();
  }

  /** 画面显示的范围（米）。 */
  get area(): { readonly west: number; readonly east: number; readonly north: number; readonly south: number } {
    const { x, z } = this.#origin;
    return {
      west: -x / this.metre,
      north: -z / this.metre,
      east: (this.#size.x - x) / this.metre,
      south: (this.#size.z - z) / this.metre,
    };
  }

  isInView({ x, z }: Spot, margin = 0): boolean {
    const { west, east, north, south } = this.area;
    return x > west - margin && x < east + margin && z > north - margin && z < south + margin;
  }

  /** 窗口中的一点在路口上的位置。 */
  spotAt({ clientX, clientY }: { readonly clientX: number; readonly clientY: number }): Spot {
    const { left, top } = this.root.getBoundingClientRect();
    return { x: (clientX - left - this.#origin.x) / this.metre, z: (clientY - top - this.#origin.z) / this.metre };
  }

  /** 路口上的一点在画面中的位置（CSS 像素）。 */
  pixelOf({ x, z }: Spot): { readonly left: number; readonly top: number } {
    return { left: this.#origin.x + x * this.metre, top: this.#origin.z + z * this.metre };
  }

  /** 当前主题下的颜色。画布不认识 CSS 变量，借画布的 `color` 取得。 */
  colour(name: string): string {
    let found = this.#colours.get(name);
    if (!found) {
      this.canvas.style.color = `var(${name})`;
      found = getComputedStyle(this.canvas).color;
      this.#colours.set(name, found);
    }
    return found;
  }

  /** 清空画布，此后以米为单位绘制。 */
  clear(): CanvasRenderingContext2D {
    const { context, canvas } = this;
    const ratio = canvas.width / (this.#size.x || 1);
    context.setTransform(1, 0, 0, 1, 0, 0);
    context.globalAlpha = 1;
    context.clearRect(0, 0, canvas.width, canvas.height);
    const scale = this.metre * ratio;
    context.setTransform(scale, 0, 0, scale, this.#origin.x * ratio, this.#origin.z * ratio);
    context.lineCap = 'round';
    context.lineJoin = 'round';
    return context;
  }

  signals(stops: readonly Stop[], lights: ArrayLike<number>): void {
    const { context } = this;
    const colours = SIGNALS[this.#theme];
    stops.forEach(({ x, z, dx, dz }, index) => {
      if (!this.isInView({ x, z }, 2)) return;
      context.fillStyle = colours[lights[index] ?? 0] ?? colours[0];
      const [width, height] = dx ? [0.56, 2.9] : [2.9, 0.56];
      context.beginPath();
      context.roundRect(x - dx * 0.3 - width / 2, z - dz * 0.3 - height / 2, width, height, 0.28);
      context.fill();
    });
  }

  car(car: BoardCar, { alpha = 1, size = 1 }: Look = {}): void {
    if (alpha <= 0 || !this.isInView(car, 7)) return;
    const { context } = this;
    const isNight = this.#theme === 'dark';
    const length = this.#lengthOf(car);
    const middle = this.middleOf(car);
    const turn = Math.atan2(car.dz, car.dx);
    context.save();
    context.globalAlpha = alpha * (isNight ? 0.75 : 0.5);
    context.save();
    context.translate(middle.x + SHADOW.x * size ** 6, middle.z + SHADOW.z * size ** 6);
    context.rotate(turn);
    const [width, height] = [length + SHADOW.blur * 2, BODY_WIDTH + SHADOW.blur * 2];
    context.drawImage(this.#shadow, -width / 2, -height / 2, width, height);
    context.restore();
    context.translate(middle.x, middle.z);
    context.rotate(turn);
    context.scale(size, size);
    if (isNight) this.#headlights(length);
    context.globalAlpha = alpha;
    const image = this.#picture;
    if (image) {
      const cell = { width: image.naturalWidth / TINTS, height: (image.naturalWidth / TINTS / CELL.width) * CELL.height };
      const share = hash(car.id, 1);
      const column = this.isPlain ? (PLAIN[this.#theme][Math.floor(share * 2)] ?? 0) : Math.floor(share * TINTS);
      const left = length / 2 - CELL.front;
      context.drawImage(
        image,
        column * cell.width,
        car.model * cell.height,
        cell.width,
        cell.height,
        left,
        -CELL.height / 2,
        CELL.width,
        CELL.height,
      );
    }
    context.restore();
  }

  /** 车身外面的一圈轮廓。 */
  outline(car: BoardCar, colour: string, { alpha = 1, width = 0.24, gap = 0.5, fill = 0 } = {}): void {
    if (alpha <= 0 || !this.isInView(car, 7)) return;
    const { context } = this;
    const { x, z } = this.middleOf(car);
    const [length, breadth] = [this.#lengthOf(car) + gap * 2, BODY_WIDTH + gap * 2];
    context.save();
    context.translate(x, z);
    context.rotate(Math.atan2(car.dz, car.dx));
    context.beginPath();
    context.roundRect(-length / 2, -breadth / 2, length, breadth, 0.95);
    if (fill > 0) {
      context.globalAlpha = alpha * fill;
      context.fillStyle = colour;
      context.fill();
    }
    context.globalAlpha = alpha;
    context.strokeStyle = colour;
    context.lineWidth = Math.max(width, 1.3 / this.metre);
    context.stroke();
    context.restore();
  }

  middleOf(car: BoardCar): Spot {
    const half = this.#lengthOf(car) / 2;
    return { x: car.x - car.dx * half, z: car.z - car.dz * half };
  }

  #lengthOf({ model }: BoardCar): number {
    return this.lengths[model] ?? 5;
  }

  #headlights(length: number): void {
    const { context } = this;
    const beam = context.createRadialGradient(length / 2 - 0.4, 0, 0.3, length / 2 + 2.4, 0, 6.4);
    beam.addColorStop(0, '#fff3d6b0');
    beam.addColorStop(0.4, '#ffe9bd45');
    beam.addColorStop(1, '#ffe2a800');
    context.fillStyle = beam;
    context.beginPath();
    context.moveTo(length / 2 - 0.5, -0.8);
    context.lineTo(length / 2 + 9, -3.4);
    context.lineTo(length / 2 + 9, 3.4);
    context.lineTo(length / 2 - 0.5, 0.8);
    context.fill();
  }

  /** 车辆的图片。当前主题的一张在第一次画车时才下载，下载完后重画，其间沿用另一张。 */
  get #picture(): HTMLImageElement | undefined {
    const image = this.#load(this.#theme);
    const { light, dark } = this.#cars;
    return [image, light, dark].find((known) => known?.complete && known.naturalWidth);
  }

  #load(theme: 'light' | 'dark'): HTMLImageElement {
    const known = this.#cars[theme];
    if (known) return known;
    const image = new Image();
    image.decoding = 'async';
    image.addEventListener(
      'load',
      () => {
        this.#redraw();
        // 让画面上的玻璃也跟着重画（optics/css.ts 中的 `onPicture`）。
        this.canvas.dispatchEvent(new Event('load'));
      },
      { once: true },
    );
    image.src = (theme === 'dark' ? darkCars : lightCars).src;
    this.#cars[theme] = image;
    return image;
  }

  get #theme(): 'light' | 'dark' {
    return isDark() ? 'dark' : 'light';
  }

  #measure(): void {
    const { clientWidth: width, clientHeight: height } = this.root;
    const ratio = Math.min(devicePixelRatio || 1, 2.5);
    this.#size = { x: width, z: height };
    this.metre = (this.#ground.offsetWidth || 1) / GROUND.width;
    this.#origin = {
      x: this.#ground.offsetLeft - GROUND.west * this.metre,
      z: this.#ground.offsetTop - GROUND.north * this.metre,
    };
    this.canvas.width = Math.round(width * ratio);
    this.canvas.height = Math.round(height * ratio);
  }
}

/** 边缘柔和的车身影子。影子的模糊在较旧的浏览器上也能用，图形本身画在画布之外。 */
function softShape(): HTMLCanvasElement {
  const scale = 20;
  const [length, breadth, blur] = [5 * scale, BODY_WIDTH * scale, SHADOW.blur * scale];
  const canvas = document.createElement('canvas');
  canvas.width = length + blur * 2;
  canvas.height = breadth + blur * 2;
  const context = canvas.getContext('2d');
  if (!context) return canvas;
  context.shadowColor = '#0b1220';
  context.shadowBlur = blur;
  context.shadowOffsetX = canvas.width * 2;
  context.beginPath();
  context.roundRect(blur - canvas.width * 2, blur, length, breadth, 14);
  context.fill();
  return canvas;
}
