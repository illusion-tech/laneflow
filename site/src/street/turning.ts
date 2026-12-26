/** 换主题的波浪：从按钮扩散开来，经过之处街景、玻璃与文字都被它的引力弯折。 */
import { CanvasTexture, LinearFilter } from 'three';
import { clamp, mix, smooth } from './camera';
import { print, type PrintOptions } from './print';
import type { Screen } from './screen';
import type { Stage } from './stage';

/** 整个过程的时长，单位为秒；期间滚动页面会加快结束。 */
const DURATION = 1.9;
const HURRIED = 5;
/** 文字用到的颜色，用来由新主题的颜色找回旧主题的颜色。 */
const TONES = ['--ink', '--soft', '--accent'] as const;
/** 页面在此期间由画面代替，见 styles/home.css。 */
const TURNING = 'data-turning';

type Tones = ReadonlyMap<string, string>;

export interface TurnOptions {
  /** 波浪的圆心，单位为 CSS 像素，相对画面左上角。 */
  readonly x: number;
  readonly y: number;
  readonly toDark: boolean;
  /** 旅程的阶段；期间离开这里较远时加快结束。 */
  readonly stage: number;
  /** 换掉页面的主题。 */
  readonly apply: () => void;
}

export interface LiveLabel {
  /** 数字仍在变化的那张标签，换主题期间也要更新。 */
  readonly element: HTMLElement;
  readonly alpha: number;
}

export class ThemeTurn {
  readonly toDark: boolean;
  readonly #stage: Stage;
  readonly #screen: Screen;
  readonly #before = sheet();
  readonly #after = sheet();
  readonly #label = sheet();
  readonly #tones: Tones;
  readonly #ratio: number;
  readonly #x: number;
  readonly #y: number;
  readonly #startedAt: number;
  /** 圆心到最远一角的距离，与波浪的宽度。 */
  readonly #farthest: number;
  readonly #band: number;
  #progress = 0;
  #labelText = '';

  constructor(stage: Stage, screen: Screen, { x, y, toDark, stage: startedAt, apply }: TurnOptions) {
    this.#stage = stage;
    this.#screen = screen;
    this.#x = x;
    this.#y = y;
    this.toDark = toDark;
    this.#startedAt = startedAt;
    const { width, height } = screen;
    this.#ratio = Math.max(screen.ratio, Math.min(devicePixelRatio, 2));
    this.#farthest = Math.hypot(Math.max(x, width - x), Math.max(y, height - y));
    this.#band = Math.max(260, height * 0.62);

    // 先按旧主题把文字画一遍，换主题，再按新主题画一遍；此后页面上的文字由画面代替。
    document.documentElement.setAttribute(TURNING, '');
    const old = readTones(stage.stage);
    this.#printPage(this.#before);
    apply();
    this.#tones = new Map(readTones(stage.stage).map((color, index) => [color, old[index] ?? color]));
    this.#printPage(this.#after);
    const { wordsBefore, wordsAfter, label } = screen.bend.uniforms;
    wordsBefore.value = this.#before;
    wordsAfter.value = this.#after;
    label.value = this.#label;
    screen.merge.uniforms.dusk.value = Number(toDark);
    screen.glass.uniforms.nights.value.set(Number(!toDark), Number(toDark));
  }

  /** 前进一帧，返回是否已经结束。 */
  advance(seconds: number, stage: number, label: LiveLabel): boolean {
    const isMoving = Math.abs(stage - this.#startedAt) > 0.004;
    this.#progress += (seconds / DURATION) * (isMoving ? HURRIED : 1);
    const share = this.#progress;
    if (share >= 1) return true;

    const { ratio, width, height, wave, beat, bend } = this.#screen;
    const eased = share < 0.5 ? 2 * share * share : 1 - 2 * (1 - share) ** 2;
    const radius = mix(share, eased, 0.6) * (this.#farthest + this.#band * 1.2);
    wave.value.set(this.#x * ratio, (height - this.#y) * ratio, radius * ratio, this.#band * ratio);
    beat.value = share * 5;
    // 引力开始时迅速聚起，波浪经过期间保持，过后回弹几次再消失。
    const settling = clamp((share - 0.72) / 0.28);
    const strongest = Math.min(116, 0.075 * Math.hypot(width, height));
    const swing = (1 - settling) ** 2 * Math.cos(settling * 4.4);
    bend.uniforms.pull.value = strongest * smooth(0, 0.2, share) * swing * ratio;
    bend.uniforms.reach.value = Math.max(120, height * 0.2) * ratio;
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
    this.#screen.glass.uniforms.nights.value.setScalar(Number(this.toDark));
    this.#screen.releaseTurning();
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
      skip: '[data-part="tag"], [data-part="readout"], [data-part="next"]',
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
    print(image, element, { ...options, tone: (color) => this.#tones.get(color) ?? color });
    print(image, element, { ...options, shift: width });
    this.#label.needsUpdate = true;
  }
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
