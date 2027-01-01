/** 换主题或语言的波浪：从按钮扩散开来，经过之处街景、玻璃与文字都被它的引力弯折。 */
import { CanvasTexture, LinearFilter } from 'three';
import { DURATION, frontAt, HURRIED, type Span } from '../optics/front';
import { LIVE_LABELS } from './stage';
import { print, type PrintOptions } from './print';
import type { Screen } from './screen';
import type { Stage } from './stage';

/** 文字用到的颜色，用来由新主题的颜色找回旧主题的颜色。 */
const TONES = ['--ink', '--soft', '--accent'] as const;
/** 页面在此期间由画面代替，见 styles/home.css。 */
const TURNING = 'data-turning';

type Tones = ReadonlyMap<string, string>;

export interface TurnOptions {
  /** 波浪的圆心，单位为 CSS 像素，相对画面左上角。 */
  readonly x: number;
  readonly y: number;
  /** 换主题时，是否换成深色；换语言时没有。 */
  readonly toDark?: boolean;
  /** 旅程的阶段；期间离开这里较远时加快结束。 */
  readonly stage: number;
  /** 换掉页面的主题或语言。 */
  readonly apply: () => void;
}

export interface LiveLabel {
  /** 数字仍在变化的那张标签，换主题期间也要更新。 */
  readonly element: HTMLElement;
  readonly alpha: number;
}

export class PageTurn {
  /** 换语言时为 `undefined`。 */
  readonly toDark: boolean | undefined;
  readonly #stage: Stage;
  readonly #screen: Screen;
  readonly #before = sheet();
  readonly #after = sheet();
  readonly #label = sheet();
  readonly #tones: Tones;
  /** 换语言时，两张标签在换之前的样子，留在页面上原来的位置，看不见。 */
  readonly #replicas: ReadonlyMap<Element, HTMLElement>;
  readonly #ratio: number;
  readonly #span: Span;
  readonly #startedAt: number;
  #progress = 0;
  #labelText = '';

  constructor(stage: Stage, screen: Screen, { x, y, toDark, stage: startedAt, apply }: TurnOptions) {
    this.#stage = stage;
    this.#screen = screen;
    this.#span = { x, y, width: screen.width, height: screen.height };
    this.toDark = toDark;
    this.#startedAt = startedAt;
    this.#ratio = Math.max(screen.ratio, Math.min(devicePixelRatio, 2));

    // 先把文字画一遍，换主题或语言，再画一遍；此后页面上的文字由画面代替。
    document.documentElement.setAttribute(TURNING, '');
    const old = readTones(stage.stage);
    this.#printPage(this.#before);
    this.#replicas = new Map(toDark === undefined ? replicate(stage.interface) : []);
    apply();
    this.#tones = new Map(readTones(stage.stage).map((color, index) => [color, old[index] ?? color]));
    this.#printPage(this.#after);
    const { wordsBefore, wordsAfter, label } = screen.bend.uniforms;
    wordsBefore.value = this.#before;
    wordsAfter.value = this.#after;
    label.value = this.#label;
    const { nights } = screen.glass.uniforms;
    if (toDark !== undefined) nights.value.set(Number(!toDark), Number(toDark));
    screen.merge.uniforms.isClear.value = Number(toDark === undefined);
    screen.merge.uniforms.dusk.value = nights.value.y;
  }

  /** 已经过去的时间在整个过程中的比例。 */
  get progress(): number {
    return this.#progress;
  }

  /** 前进一帧，返回是否已经结束。 */
  advance(seconds: number, stage: number, label: LiveLabel): boolean {
    const isMoving = Math.abs(stage - this.#startedAt) > 0.004;
    this.#progress += (seconds / DURATION) * (isMoving ? HURRIED : 1);
    const share = this.#progress;
    if (share >= 1) return true;

    const { ratio, height, wave, beat, bend } = this.#screen;
    const front = frontAt(share, this.#span);
    wave.value.set(this.#span.x, height - this.#span.y, front.radius, front.band).multiplyScalar(ratio);
    beat.value = front.beat;
    bend.uniforms.pull.value = front.pull * ratio;
    bend.uniforms.reach.value = front.reach * ratio;
    this.#printLabel(label);
    return false;
  }

  finish(): void {
    for (const texture of [this.#before, this.#after, this.#label]) {
      texture.dispose();
      // 立刻归还画布的内存，不等回收。
      texture.image.width = 0;
    }
    this.#screen.wave.value.w = 0;
    if (this.toDark !== undefined) this.#screen.glass.uniforms.nights.value.setScalar(Number(this.toDark));
    this.#screen.releaseTurning();
    for (const replica of this.#replicas.values()) replica.remove();
    document.documentElement.removeAttribute(TURNING);
  }

  #printPage(texture: CanvasTexture<HTMLCanvasElement>): void {
    const { image } = texture;
    image.width = Math.round(this.#screen.width * this.#ratio);
    image.height = Math.round(this.#screen.height * this.#ratio);
    const { left, top } = this.#stage.stage.getBoundingClientRect();
    const options: PrintOptions = {
      origin: { x: left, y: top },
      ratio: this.#ratio,
      // 前两处的数字还在变化，由 #printLabel 另外绘制；最后一个按钮平时看不见。
      skip: `${LIVE_LABELS}, [data-part="next"]`,
    };
    print(image, this.#stage.header, options);
    print(image, this.#stage.interface, options);
    texture.needsUpdate = true;
  }

  #printLabel({ element, alpha }: LiveLabel): void {
    const { bend, ratio, height: screenHeight } = this.#screen;
    const frame = element.getBoundingClientRect();
    const origin = this.#stage.stage.getBoundingClientRect();
    // 标签的原点在车顶，文字在它的上方，靠近画面边缘时向两侧移。
    const isTag = element === this.#stage.tag.root;
    const box = isTag
      ? { x: frame.left - 130, y: frame.top - 140, width: 330, height: 148 }
      : { x: frame.left - 8, y: frame.top - 8, width: frame.width + 16, height: frame.height + 16 };
    bend.uniforms.labelBox.value.set(
      (box.x - origin.left) * ratio,
      (screenHeight - (box.y - origin.top) - box.height) * ratio,
      box.width * ratio,
      box.height * ratio,
    );
    bend.uniforms.labelAlpha.value = alpha;
    const shift = Number.parseFloat(this.#stage.tag.card.style.left);
    const text = `${isTag} ${Math.round(shift)} ${element.textContent}`;
    if (text === this.#labelText) return;
    this.#labelText = text;

    const { image } = this.#label;
    const width = Math.ceil(box.width * this.#ratio);
    const height = Math.ceil(box.height * this.#ratio);
    if (image.width === 2 * width && image.height === height) {
      image.getContext('2d')?.clearRect(0, 0, image.width, image.height);
    } else {
      image.width = 2 * width;
      image.height = height;
      this.#label.dispose();
    }
    const options: PrintOptions = { origin: box, ratio: this.#ratio };
    const replica = this.#replicas.get(element);
    if (replica) follow(replica, element);
    print(image, replica ?? element, { ...options, tone: (color) => this.#tones.get(color) ?? color });
    print(image, element, { ...options, shift: width });
    this.#label.needsUpdate = true;
  }
}

/** 为每张标签留一份复制品。放在末尾，页面原有的元素次序不变，才能逐一换语言。 */
function replicate(parent: HTMLElement): [HTMLElement, HTMLElement][] {
  return [...parent.querySelectorAll<HTMLElement>(LIVE_LABELS)].map((label) => {
    const replica = label.cloneNode(true) as HTMLElement;
    label.parentElement?.append(replica);
    return [label, replica];
  });
}

/** 让复制品上的数字与位置跟随原来的标签。 */
function follow(replica: HTMLElement, label: HTMLElement): void {
  replica.style.transform = label.style.transform;
  const parts = replica.querySelectorAll<HTMLElement>('[data-part]');
  label.querySelectorAll<HTMLElement>('[data-part]').forEach((part, index) => {
    const copy = parts[index];
    if (!copy) return;
    copy.style.left = part.style.left;
    if (!part.childElementCount) copy.textContent = part.textContent;
  });
}

function sheet(): CanvasTexture<HTMLCanvasElement> {
  const texture = new CanvasTexture(document.createElement('canvas'));
  texture.generateMipmaps = false;
  texture.minFilter = LinearFilter;
  texture.premultiplyAlpha = true;
  return texture;
}

/** 当前主题下各种文字颜色的实际取值。 */
function readTones(parent: HTMLElement): string[] {
  const sample = document.createElement('i');
  parent.append(sample);
  const colors = TONES.map((name) => {
    sample.style.color = `var(${name})`;
    return getComputedStyle(sample).color;
  });
  sample.remove();
  return colors;
}
