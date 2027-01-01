/** 把页面上标有 `data-glass` 的元素逐帧交给玻璃着色器，并计算两片会移动的小透镜。 */
import { Color, Vector4 } from 'three';
import { clamp, mix } from './camera';
import { type GlassLayout, MAX_PANES, type Screen } from './screen';
import { Spring } from './spring';
import type { Stage } from './stage';

/** 白天与夜晚的着色程度、磨砂程度，由 `data-glass` 的取值选择。 */
const LOOKS = {
  bar: { day: 0.5, night: 0.62, frost: 0.95 },
  clear: { day: 0.3, night: 0.4, frost: 0.7 },
  ink: { day: 0.985, night: 0.95, frost: 0.5 },
  card: { day: 0.52, night: 0.62, frost: 0.95 },
} as const;
type Look = (typeof LOOKS)[keyof typeof LOOKS];

const DAY_TINT = new Color('#fbfbfc');
const NIGHT_TINT = new Color(0.022, 0.025, 0.031);
const DAY_INK = new Color().setScalar(0.006);
const NIGHT_INK = new Color().setScalar(0.9);

/** 滑块的大小，与样式中的 `::-webkit-slider-thumb` 相同；轨道比滑动条的两端各短这么多。 */
const THUMB = { width: 34, height: 24, grown: 1.42 } as const;
const TRACK_INSET = 4;

interface Pane {
  readonly element: HTMLElement;
  readonly look: Look;
  readonly isInk: boolean;
  /** 所属的文字段落；不属于任何一段时为 `undefined`。 */
  readonly copy: number | undefined;
  readonly isTag: boolean;
  /** 按下时略微缩小。 */
  readonly press: Spring;
}

export interface PaneState {
  /** 三段文字各自的不透明度。 */
  readonly copies: readonly number[];
  readonly tag: number;
  /** 当前的视角。 */
  readonly view: number;
  readonly isNight: boolean;
  /** 换主题的波浪还没有经过的地方是否为夜晚。 */
  readonly wasNight: boolean;
  /** 加载的进度，0 到 1；车流出现之后为 `undefined`。 */
  readonly progress: number | undefined;
}

/** 换语言之前的玻璃。 */
export interface FrozenGlass {
  readonly layout: GlassLayout;
  readonly tagIndex: number | undefined;
}

export class Panes {
  readonly #stage: Stage;
  readonly #screen: Screen;
  readonly #panes: readonly Pane[];
  readonly #marker = { x: new Spring(0, 210, 21), width: new Spring(0, 210, 23) };
  readonly #thumb = { x: new Spring(0, 700, 40), size: new Spring(0, 300, 17) };
  /** 加载时显示进度的横条，之后变成滑块的轨道。 */
  readonly #track = { left: new Spring(0, 170, 24), right: new Spring(0, 170, 24) };
  #isPlaced = false;
  /** 上一帧各个弹簧的位置。 */
  #drawn = '';
  /** 滑块正被按住。 */
  #isHeld = false;
  /** 标签的玻璃是第几块；没有显示时为 `undefined`。 */
  #tagIndex: number | undefined;

  constructor(stage: Stage, screen: Screen) {
    this.#stage = stage;
    this.#screen = screen;
    const elements = [stage.header, stage.interface].flatMap((root) => [
      ...root.querySelectorAll<HTMLElement>('[data-glass]'),
    ]);
    this.#panes = elements.map((element) => {
      const name = element.dataset['glass'] ?? '';
      const copy = stage.copies.findIndex((item) => item.contains(element));
      return {
        element,
        look: LOOKS[isLook(name) ? name : 'bar'],
        isInk: name === 'ink',
        copy: copy < 0 ? undefined : copy,
        isTag: stage.tag.root.contains(element),
        press: new Spring(1, 420, 20),
      };
    });
    for (const { element, press } of this.#panes) {
      if (!element.matches('a, button')) continue;
      element.addEventListener('pointerdown', () => (press.target = 0.95));
      for (const end of ['pointerup', 'pointerleave', 'pointercancel']) {
        element.addEventListener(end, () => (press.target = 1));
      }
    }
    stage.vehicles.addEventListener('pointerdown', () => (this.#isHeld = true));
    for (const end of ['pointerup', 'pointercancel', 'blur']) {
      stage.vehicles.addEventListener(end, () => (this.#isHeld = false));
    }
  }

  /** 画面大小改变后，小透镜直接到位，不从旧位置滑过来。 */
  settle(): void {
    this.#isPlaced = false;
  }

  /** 记下此刻的排版。换语言后，波浪还没有经过的地方仍按它绘制。 */
  freeze(): FrozenGlass {
    const { layout } = this.#screen;
    const copies = Object.entries(layout).map(([name, { value }]) => [name, { value: copyOf(value) }]);
    return { layout: Object.fromEntries(copies) as GlassLayout, tagIndex: this.#tagIndex };
  }

  /** 标签仍随车移动。 */
  moveTag({ layout, tagIndex }: FrozenGlass): void {
    const { paneBox, paneLook } = this.#screen.layout;
    if (tagIndex === undefined) return;
    const now = this.#tagIndex;
    if (now === undefined) layout.paneLook.value[tagIndex]?.setY(0);
    else {
      layout.paneBox.value[tagIndex]?.copy(paneBox.value[now] ?? new Vector4());
      layout.paneLook.value[tagIndex]?.copy(paneLook.value[now] ?? new Vector4());
    }
  }

  /** 返回小透镜、进度条或按下的玻璃与上一帧相比是否有变化。减少动态效果时它们直接到位，也算变化。 */
  update(seconds: number, state: PaneState): boolean {
    const origin = this.#stage.stage.getBoundingClientRect();
    this.#updatePanes(seconds, state, origin);
    this.#updateMarker(seconds, state, origin);
    this.#updateThumb(seconds, state, origin);
    this.#isPlaced = true;
    const springs = [this.#marker, this.#thumb, this.#track].flatMap((part) => Object.values(part));
    const values = [...springs, ...this.#panes.map(({ press }) => press)].map(({ value }) => value.toFixed(3));
    const before = this.#drawn;
    this.#drawn = values.join(' ');
    return this.#drawn !== before;
  }

  #updatePanes(seconds: number, state: PaneState, origin: DOMRect): void {
    const { layout, ratio } = this.#screen;
    let count = 0;
    this.#tagIndex = undefined;
    for (const { element, look, isInk, copy, isTag, press } of this.#panes) {
      const scale = press.step(seconds);
      const alpha = isTag ? state.tag : copy === undefined ? 1 : (state.copies[copy] ?? 0);
      if (alpha < 0.01 || !element.offsetWidth || count >= MAX_PANES) continue;
      // 打开的菜单盖在文字上方，由浏览器绘制。
      if (element.popover && element.matches(':popover-open')) continue;
      const box = layout.paneBox.value[count];
      const appearance = layout.paneLook.value[count];
      if (!box || !appearance) continue;
      if (isTag) this.#tagIndex = count;
      const { left, top, width, height } = element.getBoundingClientRect();
      const radius = Math.min(Number.parseFloat(getComputedStyle(element).borderTopLeftRadius) || 99, height / 2);
      this.#screen.box(box, left - origin.left, top - origin.top, width, height, scale);
      const amount = (isNight: boolean): number => (isNight ? look.night : look.day);
      appearance.set(radius * ratio * scale, alpha, amount(state.wasNight), look.frost);
      layout.paneNextAmount.value[count] = amount(state.isNight);
      layout.paneTint.value[count]?.copy(tint(isInk, state.wasNight));
      layout.paneNextTint.value[count]?.copy(tint(isInk, state.isNight));
      count += 1;
    }
    layout.paneCount.value = count;
  }

  /** 标出当前视角的水滴，移动得越快拉得越长。 */
  #updateMarker(seconds: number, { view, isNight }: PaneState, origin: DOMRect): void {
    const { lensBox, lensLook } = this.#screen.layout;
    const button = this.#stage.views[view];
    if (!button) return;
    const { left, top, width, height } = button.getBoundingClientRect();
    const { x, width: wide } = this.#marker;
    x.target = left + width / 2 - origin.left;
    wide.target = width;
    if (!this.#isPlaced) {
      x.jump(x.target);
      wide.jump(width);
    }
    const centre = x.step(seconds);
    const stretch = Math.min(0.34, Math.abs(x.velocity) / 1_500);
    const markerWidth = wide.step(seconds) * (1 + stretch);
    const markerHeight = height * (1 - stretch * 0.45);
    const markerTop = top - origin.top + (height - markerHeight) / 2;
    this.#screen.box(lensBox.value[0], centre - markerWidth / 2, markerTop, markerWidth, markerHeight);
    lensLook.value[0].set((markerHeight / 2) * this.#screen.ratio, 1, isNight ? 0.22 : 0.5, 0);
  }

  /** 滑块平时是一粒不透明的按钮，按住后放大成透明的水滴。加载时还没有滑块，轨道显示进度。 */
  #updateThumb(seconds: number, { isNight, progress }: PaneState, origin: DOMRect): void {
    const { lensBox, lensLook, track, trackFill } = this.#screen.layout;
    const { ratio, height: screenHeight } = this.#screen;
    const input = this.#stage.vehicles;
    const isLoading = progress !== undefined;
    const { left, top, width, height } = (isLoading ? this.#stage.bar : input).getBoundingClientRect();
    const [low, high] = [Number(input.min), Number(input.max)];
    const share = (Number(input.value) - low) / (high - low);
    const { x, size } = this.#thumb;
    const inset = isLoading ? 0 : TRACK_INSET;
    const ends = this.#track;
    ends.left.target = left - origin.left + inset;
    ends.right.target = left - origin.left + width - inset;
    x.target = left - origin.left + (isLoading ? progress * width : THUMB.width / 2 + share * (width - THUMB.width));
    size.target = isLoading ? 0 : this.#isHeld ? THUMB.grown : 1;
    if (!this.#isPlaced) {
      for (const spring of [x, ends.left, ends.right]) spring.jump(spring.target);
    }
    const centre = x.step(seconds);
    const scale = size.step(seconds);
    const middle = top - origin.top + height / 2;
    this.#screen.box(
      lensBox.value[1],
      centre - THUMB.width / 2,
      middle - THUMB.height / 2,
      THUMB.width,
      THUMB.height,
      scale,
    );
    const solid = mix(isNight ? 0.82 : 0.94, 0, clamp((scale - 1) / 0.36));
    lensLook.value[1].set((THUMB.height / 2) * scale * ratio, clamp(scale * 3), solid, scale);
    track.value.set(
      ends.left.step(seconds) * ratio,
      ends.right.step(seconds) * ratio,
      (screenHeight - middle) * ratio,
      1,
    );
    trackFill.value = centre * ratio;
  }
}

/** 复制着色器的一个参数：数、向量、颜色，或由它们组成的数组。 */
function copyOf(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(copyOf);
  return value instanceof Vector4 || value instanceof Color ? value.clone() : value;
}

function isLook(name: string): name is keyof typeof LOOKS {
  return name in LOOKS;
}

function tint(isInk: boolean, isNight: boolean): Color {
  if (isInk) return isNight ? NIGHT_INK : DAY_INK;
  return isNight ? NIGHT_TINT : DAY_TINT;
}
