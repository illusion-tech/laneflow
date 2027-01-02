/** 把页面上标有 `data-glass` 的元素逐帧交给玻璃着色器，并计算会移动的透镜。 */
import { CanvasTexture, Color, LinearFilter, Vector4 } from 'three';
import { isPopoverOpen } from '../demo/page';
import { Marker } from '../optics/marker';
import { clamp, mix } from './camera';
import { print } from './print';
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

/** 一排选项，与标出其中当前一项的透镜。 */
interface Mark {
  readonly row: HTMLElement;
  readonly marker: Marker;
  /** 是 `lensBox` 中的第几片。 */
  readonly place: 0 | 2;
  readonly isShown: () => boolean;
}

interface Pane {
  readonly element: HTMLElement;
  readonly look: Look;
  readonly isInk: boolean;
  /** 所属的文字段落；不属于任何一段时为 `undefined`。 */
  readonly copy: number | undefined;
  readonly isTag: boolean;
  /** 按下时略微胀大，松手后回弹。 */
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
  readonly #markers: readonly Mark[];
  readonly #words = new CanvasTexture(document.createElement('canvas'));
  /** 当前视角的按钮。 */
  #current: HTMLElement | undefined;
  /** 透镜浮起来的一排。 */
  #lifted: HTMLElement | undefined;
  #isNight = false;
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
        press: new Spring(1, 380, 15),
      };
    });
    for (const { element, press } of this.#panes) {
      if (!element.matches('a, button')) continue;
      element.addEventListener('pointerdown', () => (press.target = 1.07));
      for (const end of ['pointerup', 'pointerleave', 'pointercancel']) {
        element.addEventListener(end, () => (press.target = 1));
      }
    }
    Object.assign(this.#words, { premultiplyAlpha: true, generateMipmaps: false, minFilter: LinearFilter });
    this.#markers = this.#mark();
    stage.vehicles.addEventListener('pointerdown', () => (this.#isHeld = true));
    for (const end of ['pointerup', 'pointercancel', 'blur']) {
      stage.vehicles.addEventListener(end, () => (this.#isHeld = false));
    }
  }

  #mark(): Mark[] {
    const { header, views } = this.#stage;
    const marks: Mark[] = [];
    const row = views[0]?.parentElement;
    if (row) {
      const marker = new Marker({ row, items: views, current: () => this.#current, isDraggable: true }, () => undefined);
      marks.push({ row, marker, place: 0, isShown: () => true });
    }
    const nav = header.querySelector<HTMLElement>('nav');
    if (nav) {
      const items = [...nav.querySelectorAll<HTMLElement>('a')];
      const current = (): HTMLElement | undefined => items.find((item) => item.ariaCurrent === 'page');
      const marker = new Marker({ row: nav, items, current, isDraggable: false }, () => undefined);
      // 首屏离开后，页首由 optics/glass.ts 绘制；窄屏上导航是弹出的菜单。
      const isShown = (): boolean =>
        document.documentElement.dataset['rail'] === undefined && nav.offsetWidth > 0 && !isPopoverOpen(nav);
      marks.push({ row: nav, marker, place: 2, isShown });
    }
    return marks;
  }

  /** 不再绘制，透镜里的文字交还给浏览器显示。 */
  dispose(): void {
    this.#lifted?.removeAttribute('data-lifted');
    this.#lifted = undefined;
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
    this.#isNight = state.isNight;
    this.#updateMarkers(seconds, state, origin);
    this.#updateThumb(seconds, state, origin);
    this.#isPlaced = true;
    const springs = [this.#thumb, this.#track].flatMap((part) => Object.values(part));
    const values = [...springs, ...this.#panes.map(({ press }) => press)].map(({ value }) => value.toFixed(3));
    const before = this.#drawn;
    this.#drawn = values.join(' ');
    return this.#drawn !== before || this.#lifted !== undefined || this.#markers.some(({ marker }) => marker.isMoving);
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
      if (isPopoverOpen(element)) continue;
      // 按钮的玻璃抛出去，成为菜单（optics/menu.ts）。
      if (element.hasAttribute('data-thrown')) continue;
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

  /** 标出当前视角与当前页的两片透镜。浮起来的一片放大文字，这一排的文字因此改由玻璃绘制。 */
  #updateMarkers(seconds: number, { view }: PaneState, origin: DOMRect): void {
    const { wordsBox } = this.#screen.layout;
    this.#current = this.#stage.views[view];
    // 波浪经过时，文字另由它绘制。
    const isTurning = this.#screen.wave.value.w > 0;
    let lifted: HTMLElement | undefined;
    for (const { row, marker, place, isShown } of this.#markers) {
      const box = this.#screen.layout.lensBox.value[place];
      const look = this.#screen.layout.lensLook.value[place];
      // 隐去的一排不再移动，重新出现时直接到位。
      const isHere = isShown();
      if (!isHere || !this.#isPlaced) marker.settle();
      const lens = isHere ? marker.step(seconds) : undefined;
      look.setScalar(0);
      if (!lens) continue;
      this.#screen.box(box, lens.x - origin.left, lens.y - origin.top, lens.width, lens.height);
      const { ratio } = this.#screen;
      look.set((lens.height / 2) * ratio, lens.alpha, this.#isNight ? lens.night : lens.day, lens.lift);
      if (lens.lift > 0.004 && !isTurning) lifted ??= row;
    }
    if (lifted !== this.#lifted) {
      this.#lifted?.removeAttribute('data-lifted');
      lifted?.setAttribute('data-lifted', '');
      this.#lifted = lifted;
    }
    wordsBox.value.setScalar(0);
    if (!lifted) return;
    const { left, top, width, height } = lifted.getBoundingClientRect();
    this.#screen.box(wordsBox.value, left - origin.left, top - origin.top, width, height);
    const { x, y, z, w } = wordsBox.value;
    wordsBox.value.set(x - z, y - w, z * 2, w * 2);
    this.#readWords(lifted, { x: left, y: top, width, height });
  }

  #readWords(row: HTMLElement, box: { readonly x: number; readonly y: number; readonly width: number; readonly height: number }): void {
    const { ratio } = this.#screen;
    const { image } = this.#words;
    const [width, height] = [Math.round(box.width * ratio), Math.round(box.height * ratio)];
    if (image.width === width && image.height === height) image.getContext('2d')?.clearRect(0, 0, width, height);
    else {
      image.width = width;
      image.height = height;
      this.#words.dispose();
    }
    print(image, row, { origin: box, ratio });
    this.#words.needsUpdate = true;
    this.#screen.glass.uniforms.words.value = this.#words;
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
    const lift = clamp((scale - 1) / (THUMB.grown - 1));
    lensLook.value[1].set((THUMB.height / 2) * scale * ratio, clamp(scale * 3), solid, lift);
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
