/**
 * 引力波：整页换成另一幅画面时，从按钮扩散开来，经过之处页面被弯向波前。首屏的街景在画面中时，由街景自己的
 * 波浪代替（street/turning.ts），车流在波浪中继续行驶。
 */
import { isWanted, loadTheme } from '../scripts/theme';
import { loadBackdrops } from './css';
import { DURATION, frontAt, HURRIED, type Span } from './front';
import { Pass } from './gl';
import { paint, paintGlass, type View } from './paint';
import encode from './shaders/encode.glsl?raw';
import front from './shaders/front.glsl?raw';
import glow from './shaders/glow.glsl?raw';
import pull from './shaders/pull.glsl?raw';
import turn from './shaders/turn.frag.glsl?raw';

/** 期间关闭样式中的过渡，画下来的才是换好之后的样子，见 styles/site.css。 */
const WAVING = 'data-waving';
/** 等待图片的时长上限，单位为毫秒。没有及时取来的不画，波浪离开后由浏览器显示。 */
const IMAGE_WAIT = 1_200;

/** 一帧最多让波浪前进这么多秒。 */
const LONGEST_FRAME = 0.2;

let current: Wave | undefined;

/** 正在进行的波浪立即结束。 */
export function finishWave(): void {
  current?.finish();
}

export class Wave {
  readonly #pass: Pass;
  readonly #canvas = document.createElement('canvas');
  readonly #span: Span;
  readonly #view: View;
  #startedAt = { x: scrollX, y: scrollY };
  /** 换主题时，是否换成深色；换语言时没有。 */
  #toDark: boolean | undefined;
  /** 波浪的进度；还没有出发时为 `undefined`。 */
  #share: number | undefined;
  #last = performance.now();
  #frame = 0;
  #ended: (() => void) | undefined;

  /** 画下现在的页面并盖在上面。浏览器不支持时抛出错误，页面保持原样。 */
  constructor(x: number, y: number) {
    finishWave();
    const { clientWidth: width } = document.documentElement;
    const height = innerHeight;
    const ratio = Math.min(devicePixelRatio, 2);
    this.#span = { x, y, width, height };
    this.#view = { x: 0, y: 0, width, height, ratio, skip: (element) => element === this.#canvas };
    this.#canvas.className = 'wave';
    this.#canvas.width = Math.round(width * ratio);
    this.#canvas.height = Math.round(height * ratio);
    this.#pass = new Pass(this.#canvas, [front, glow, encode, turn, pull], { alpha: false });
    const before = document.createElement('canvas');
    document.documentElement.setAttribute(WAVING, '');
    try {
      paintGlass(false);
      paint(before, this.#view);
      this.#pass.upload('before', before, { isLinear: true });
      this.#pass.upload('after', before, { isLinear: true });
      this.#draw();
    } catch (error) {
      document.documentElement.removeAttribute(WAVING);
      this.#pass.dispose();
      throw error;
    }
    before.width = 0;
    document.body.append(this.#canvas);
    addEventListener('resize', this.finish);
    addEventListener('pagehide', this.finish);
    this.#frame = requestAnimationFrame(this.#step);
    current = this;
  }

  /** 页面换好之后波浪出发，后面露出新的样子。返回的承诺在波浪离开窗口后完成。 */
  release(toDark?: boolean): Promise<void> {
    // 等待底图期间已经被另一次波浪接替。
    if (current !== this) return Promise.resolve();
    const after = document.createElement('canvas');
    paintGlass(true);
    paint(after, this.#view);
    this.#pass.upload('after', after, { isLinear: true });
    after.width = 0;
    this.#toDark = toDark;
    this.#startedAt = { x: scrollX, y: scrollY };
    this.#share = 0;
    this.#last = performance.now();
    return new Promise((resolve) => (this.#ended = resolve));
  }

  readonly finish = (): void => {
    if (current !== this) return;
    current = undefined;
    cancelAnimationFrame(this.#frame);
    removeEventListener('resize', this.finish);
    removeEventListener('pagehide', this.finish);
    this.#canvas.remove();
    this.#pass.dispose();
    document.documentElement.removeAttribute(WAVING);
    this.#ended?.();
  };

  readonly #step = (now: number): void => {
    // 画页面与偶尔停顿的时间不全部计入，否则波浪会跳过一段；一直画得慢时仍按时结束。
    const seconds = Math.min(LONGEST_FRAME, (now - this.#last) / 1_000);
    this.#last = now;
    if (this.#share !== undefined) {
      const hasMoved = Math.hypot(scrollX - this.#startedAt.x, scrollY - this.#startedAt.y) > 2;
      this.#share += (Math.max(0, seconds) / DURATION) * (hasMoved ? HURRIED : 1);
    }
    try {
      this.#draw();
    } catch (error) {
      console.error(error);
      this.finish();
      return;
    }
    if (this.#share !== undefined && this.#share >= 1) this.finish();
    else this.#frame = requestAnimationFrame(this.#step);
  };

  #draw(): void {
    const { ratio, height } = this.#view;
    const { x, y } = this.#span;
    const now = frontAt(this.#share ?? 0, this.#span);
    // 出发之前，波前还在圆心之内，画面上只有旧的页面。
    const radius = this.#share === undefined ? -2 * now.band : now.radius;
    this.#pass.draw({
      size: [this.#canvas.width, this.#canvas.height],
      wave: [x * ratio, (height - y) * ratio, radius * ratio, now.band * ratio],
      beat: now.beat,
      pull: now.pull * ratio,
      reach: now.reach * ratio,
      dusk: Number(this.#toDark ?? true),
      isClear: Number(this.#toDark === undefined),
    });
  }
}

/** 就地换主题或语言，从按钮处扩散开来。`change` 改动页面；换语言时没有 `toDark`。 */
export async function waveChange(button: HTMLElement, change: () => void, toDark?: boolean): Promise<void> {
  let wave: Wave | undefined;
  try {
    await inTime([toDark === undefined ? undefined : prepareImages(toDark), loadBackdrops(document.body)]);
    if (toDark !== undefined && !isWanted(toDark)) return;
    const { left, top, width, height } = button.getBoundingClientRect();
    wave = new Wave(left + width / 2, top + height / 2);
  } catch (error) {
    console.warn(error);
  }
  change();
  if (!wave) return;
  // 由脚本绘制或写入的部分在此之后才收到通知。
  await Promise.resolve();
  await inTime([loadBackdrops(document.body)]);
  try {
    await wave.release(toDark);
  } catch (error) {
    console.error(error);
    wave.finish();
  }
}

/** 另一种外观的图片平时不下载，先取来窗口附近的，波浪后面才不会缺一块。 */
export async function prepareImages(toDark: boolean): Promise<void> {
  const loading = [...document.querySelectorAll<HTMLImageElement>(toDark ? 'img.on-dark' : 'img.on-light')].map((image) => {
    const box = image.parentElement?.getBoundingClientRect();
    if (!box || box.bottom < -200 || box.top > innerHeight + 200) return undefined;
    image.loading = 'eager';
    return image.decode().catch(() => undefined);
  });
  await inTime([...loading, ...loadTheme(toDark)]);
}

async function inTime(loading: readonly (Promise<unknown> | undefined)[]): Promise<void> {
  await Promise.race([Promise.allSettled(loading), new Promise((resolve) => setTimeout(resolve, IMAGE_WAIT))]);
}
