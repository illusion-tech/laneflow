/** 让标有 `data-glass` 的元素折射背后的页面。没有下载到，或浏览器不支持时，它们仍是样式绘制的磨砂玻璃。 */
import { hasSystemColors, isPopoverOpen, onSystemColors, onVisibility, prefersStill } from '../demo/page';
import { onThemeChange } from '../scripts/theme';
import { Spring } from '../street/spring';
import { onPicture } from './css';
import { isBehind, isLiveBehind, LIVE_SHARE } from './live';
import { Marker } from './marker';
import { onPaintGlass } from './paint';
import { type Box, isLook, type Pane, Surface } from './surface';

/** 画布在玻璃之外多出的部分，容纳影子与胀大。 */
const MARGIN = 44;
/** 按住按钮时胀大到这么多倍，松手后回弹。 */
const SWOLLEN = 1.07;
const HOVERED = 1.03;
/** 按住把手时更大，并且变得透明，看得清它下面的画面。 */
const LIFTED = 1.34;
/** 停止滚动这么久之后，重画页首背后的页面，单位为毫秒。 */
const REST = 140;
/** 重画背后的页面用时低于这么多毫秒时，滚动中也重画。 */
const CHEAP = 7;

/** 页面在页首下面逐渐淡出（styles/site.css 中的 `.rail::before`），玻璃里看到的也淡到这个程度，文字不会变成污块。 */
const FADE = 0.62;

interface Options {
  /** 画布放在这个元素中，位于它的内容下面。 */
  readonly host: HTMLElement;
  /** 由同一块画布绘制的玻璃。 */
  readonly elements: readonly HTMLElement[];
  /** 背后只有这个元素中的内容，它改变时重画；省略时背后是整个页面。 */
  readonly backdrop?: HTMLElement;
  /** 页面在玻璃下面滚动时，上下各多画这么多像素，滚动中不必每帧重画。 */
  readonly reach?: number;
  /** 这一排选项上的透镜。 */
  readonly marker?: {
    readonly row: HTMLElement;
    readonly items: readonly HTMLElement[];
    readonly current: () => HTMLElement | undefined;
    readonly isDraggable: boolean;
  };
  /** 按住这个元素时，玻璃升起成为透镜。 */
  readonly handle?: HTMLElement;
  /** 现在是否由这里绘制；省略时始终是。 */
  readonly isShown?: () => boolean;
}

export class Glass {
  readonly #options: Options;
  readonly #surface = new Surface();
  readonly #press = new Map<HTMLElement, Spring>();
  readonly #marker: Marker | undefined;
  #isVisible = false;
  /** 背后的页面已经改变，要重画。 */
  #isStale = true;
  #wasLive = false;
  /** 上一次画出来的玻璃。 */
  #shown: readonly HTMLElement[] = [];
  #isLifted = false;
  #hasFailed = false;
  #scrolled = scrollY;
  /** 画好之后滚动过的像素，与上一次重画的用时。 */
  #drift = 0;
  #cost = Number.POSITIVE_INFINITY;
  #rest = 0;
  #isScrolling = false;
  /** 上一次只画了玻璃附近，没有画为滚动准备的部分。 */
  #isNarrow = false;
  #pause = 0;
  #frame = 0;
  #last = 0;

  constructor(options: Options) {
    this.#options = options;
    const { host, elements, backdrop, reach, marker, handle } = options;
    if (marker) this.#marker = new Marker(marker, () => this.#wake());
    this.#surface.canvas.className = 'glass';
    this.#surface.canvas.hidden = true;
    // 放在末尾，原有的内容次序不变，才能逐一换语言（scripts/language.ts）。
    host.append(this.#surface.canvas);
    this.#surface.canvas.addEventListener('contextrestored', () => this.refresh());
    for (const element of elements) {
      const press = handle ? new Spring(1, 300, 17) : new Spring(1, 380, 15);
      this.#press.set(element, press);
      const held = handle ?? (element.matches('a, button') ? element : undefined);
      const swell = (size: number): void => {
        press.target = size;
        this.#wake();
      };
      held?.addEventListener('pointerdown', () => swell(handle ? LIFTED : SWOLLEN));
      if (!handle) held?.addEventListener('pointerenter', ({ pointerType }) => pointerType === 'mouse' && swell(HOVERED));
      held?.addEventListener('pointerup', ({ pointerType }) => swell(handle || pointerType !== 'mouse' ? 1 : HOVERED));
      for (const type of ['pointerleave', 'pointercancel'] as const) held?.addEventListener(type, () => swell(1));
    }
    onVisibility(host, (isVisible) => {
      this.#isVisible = isVisible;
      // 离开窗口后归还显存，回来时重画。
      if (isVisible) this.refresh();
      else this.#surface.dispose();
    });
    const sizes = new ResizeObserver(() => {
      this.#marker?.settle();
      this.refresh();
    });
    for (const element of [host, ...elements, ...(reach ? [document.body] : [])]) sizes.observe(element);
    onThemeChange(() => this.refresh());
    onSystemColors(() => this.refresh());
    onPicture((element) => {
      if (!element || this.#isBehind(element)) this.refresh();
    });
    onPaintGlass((hasChanged) => {
      if (!this.#isVisible || this.#hasFailed || (!hasChanged && !this.#isStale)) return;
      this.#isStale = true;
      this.#marker?.settle();
      this.#draw(0);
    });
    if (reach) {
      addEventListener('scroll', this.#scroll, { passive: true });
      // 首页的页首落下之后，位置才是准的。
      host.addEventListener('animationend', () => this.refresh());
    }
    if (backdrop) {
      for (const type of ['transitionrun', 'transitionend'] as const) {
        backdrop.addEventListener(type, () => this.refresh(), { capture: true, passive: true });
      }
      new MutationObserver(() => this.refresh()).observe(backdrop, { attributeFilter: ['style', 'data-state', 'data-moving'] });
    } else {
      new MutationObserver(() => this.#wake()).observe(document.body, { attributeFilter: ['data-moving'], subtree: true });
    }
    // 菜单抛出按钮的玻璃时，这里不再画它；选中的一项改变时，透镜移过去。
    const changes = new MutationObserver(() => this.#wake());
    for (const element of elements) {
      changes.observe(element, { attributeFilter: ['data-thrown', 'data-glass', 'data-shown', 'aria-pressed', 'aria-current', 'hidden'], subtree: true });
    }
  }

  /** 背后的页面改变后调用。 */
  refresh(): void {
    this.#isStale = true;
    this.#wake();
  }

  /** 是否在玻璃后面，包括为滚动多画的部分。 */
  #isBehind(element: Element): boolean {
    const { host, backdrop, reach = 0 } = this.#options;
    return backdrop ? backdrop.contains(element) : isBehind(element, host, reach);
  }

  /** 现在由这里绘制，而不是由街景或样式。 */
  get #isOwn(): boolean {
    return !hasSystemColors() && (this.#options.isShown?.() ?? true);
  }

  /** 这一排由这里绘制时才有透镜。窄屏上打开的菜单不是，它的文字仍由浏览器显示。 */
  get #hasLens(): boolean {
    const row = this.#options.marker?.row;
    return row !== undefined && this.#shown.includes(row);
  }

  /** 背后的画面由脚本推动，或者有过渡。一直循环的动画只是提示，磨砂之后看不出来，不为它重画。 */
  get #isShifting(): boolean {
    const { backdrop } = this.#options;
    if (!backdrop) return false;
    if (backdrop.hasAttribute('data-moving')) return true;
    return backdrop
      .getAnimations({ subtree: true })
      .some(({ playState, effect }) => playState === 'running' && effect?.getTiming().iterations !== Infinity);
  }

  /** 背后有正在播放的录屏；背后是整个页面时，还包括由脚本推动的画面。 */
  get #isPlaying(): boolean {
    const { elements, backdrop } = this.#options;
    return isLiveBehind(elements.filter(isDrawn), backdrop);
  }

  readonly #scroll = (): void => {
    const moved = this.#scrolled - scrollY;
    this.#surface.shift(0, moved);
    this.#scrolled = scrollY;
    this.#drift += moved;
    const { reach = 0 } = this.#options;
    if (this.#isNarrow || (Math.abs(this.#drift) > reach / 2 && this.#cost < CHEAP)) this.#isStale = true;
    this.#isScrolling = true;
    this.#wake();
    clearTimeout(this.#rest);
    this.#rest = window.setTimeout(() => {
      this.#isScrolling = false;
      this.refresh();
    }, REST);
  };

  #wake(): void {
    if (this.#frame || !this.#isVisible || this.#hasFailed || (!this.#isOwn && !this.#shown.length)) return;
    this.#last = performance.now();
    this.#frame = requestAnimationFrame(this.#step);
  }

  readonly #step = (now: number): void => {
    this.#frame = 0;
    clearTimeout(this.#pause);
    const seconds = Math.max(0, now - this.#last) / 1_000;
    this.#last = now;
    const isShifting = this.#isShifting;
    const isLive = isShifting || this.#isPlaying;
    const start = performance.now();
    // 停下之后再画一次，留下的是最后的画面。滚动中不为背后的变化重画，以免拖慢滚动。
    if ((isLive || this.#wasLive) && !this.#isScrolling) this.#isStale = true;
    this.#wasLive = isLive;
    this.#draw(seconds);
    // 换由这里绘制，或者隐去的玻璃重新出现时，都会收到通知，不必一直等着。
    if (this.#hasFailed || !this.#isVisible || !this.#isOwn) return;
    const isMoving =
      isShifting ||
      (this.#hasLens && this.#marker?.isMoving) ||
      [...this.#press.values()].some(({ value, target, velocity }) => Math.abs(target - value) > 1e-3 || Math.abs(velocity) > 1e-2);
    if (!isMoving && !(isLive && this.#shown.length)) return;
    const pause = isMoving ? 0 : (performance.now() - start) / LIVE_SHARE;
    // 不到两帧时每帧都画，不必计时。
    if (pause < 20) this.#frame = requestAnimationFrame(this.#step);
    else this.#pause = window.setTimeout(() => this.#wake(), pause);
  };

  #draw(seconds: number): void {
    try {
      this.#render(seconds);
    } catch (error) {
      console.error(error);
      this.#giveUp();
    }
  }

  /** 无法绘制时，交还给样式绘制的磨砂玻璃。 */
  #giveUp(): void {
    const { elements, marker } = this.#options;
    this.#hasFailed = true;
    this.#surface.canvas.remove();
    for (const element of elements) element.removeAttribute('data-drawn');
    marker?.row.removeAttribute('data-lifted');
  }

  #render(seconds: number): void {
    const { host, elements, handle, marker } = this.#options;
    const shown = this.#isOwn ? elements.filter(isDrawn) : [];
    this.#shown = shown;
    // 画布就在监听着 `hidden` 的元素里，写入相同的值也会收到通知，从而每一帧都再来一次。
    if (this.#surface.canvas.hidden === shown.length > 0) this.#surface.canvas.hidden = !shown.length;
    for (const element of elements) {
      const isHere = shown.includes(element);
      element.toggleAttribute('data-drawn', isHere);
      // 隐去的直接到位，否则停在半途，页面静止时仍要一直重画。
      const press = this.#press.get(element);
      if (!isHere) press?.jump(press.target);
    }
    if (!shown.length) {
      if (this.#isLifted) marker?.row.removeAttribute('data-lifted');
      this.#isLifted = false;
      return;
    }
    const origin = host.getBoundingClientRect();
    // 所在的元素正在缩放时，画布随它缩放，里面的位置要换算回来。
    const scale = host.offsetWidth ? origin.width / host.offsetWidth : 1;
    const panes = shown.map((element): Pane => {
      const spring = this.#press.get(element);
      if (prefersStill.matches) spring?.jump(spring.target);
      const press = spring?.step(seconds) ?? 1;
      const box = element.getBoundingClientRect();
      const [width, height] = [box.width / scale, box.height / scale];
      const corner = Number.parseFloat(getComputedStyle(element).borderTopLeftRadius) || 99;
      const name = element.dataset['glass'] ?? '';
      return {
        x: (box.x - origin.x) / scale - (width * (press - 1)) / 2,
        y: (box.y - origin.y) / scale - (height * (press - 1)) / 2,
        width: width * press,
        height: height * press,
        radius: Math.min(corner, height / 2) * press,
        look: isLook(name) ? name : 'bar',
        // 始终透明的透镜不必按住。
        lift: name === 'clear' ? 1 : handle ? Math.min(1, Math.max(0, (press - 1) / (LIFTED - 1))) : 0,
      };
    });
    this.#place(around(panes), origin);
    if (this.#isStale || this.#surface.isBlank) this.#look(origin);
    if (prefersStill.matches) this.#marker?.settle();
    const lens = this.#hasLens ? this.#marker?.step(seconds) : undefined;
    const isLifted = Boolean(lens && lens.lift > 0.004);
    if (isLifted !== this.#isLifted) marker?.row.toggleAttribute('data-lifted', isLifted);
    this.#isLifted = isLifted;
    if (!lens || !marker || !isLifted) {
      this.#surface.draw(panes, lens && moved(lens, origin));
      return;
    }
    // 透镜浮起来时，这一排的文字画在玻璃里，由透镜放大。
    const { x, y, width, height } = marker.row.getBoundingClientRect();
    const row = { x, y, width, height };
    this.#surface.read(row, marker.row, (element) => element === this.#surface.canvas);
    this.#surface.draw(panes, moved(lens, origin), { ...moved(row, origin), alpha: 1, blur: 0, scale: 1 });
  }

  /** 玻璃移动之后，画布跟着移动。按住时胀大的部分仍在余量之内，画布不随它变化。 */
  #place(panes: Box, origin: Box): void {
    const clip = { left: -origin.x, right: document.documentElement.clientWidth - origin.x };
    const room = grown(panes, MARGIN / 2, clip);
    const now = this.#surface.area;
    if (!this.#isStale && isInside(room, now)) return;
    const area = grown(panes, MARGIN, clip);
    if (area.x === now.x && area.y === now.y && area.width === now.width && area.height === now.height) return;
    this.#surface.area = area;
    const { style } = this.#surface.canvas;
    style.left = `${area.x}px`;
    style.top = `${area.y}px`;
    style.width = `${area.width}px`;
    style.height = `${area.height}px`;
    this.#isStale = true;
  }

  #look(origin: Box): void {
    const { host, backdrop, reach = 0 } = this.#options;
    const { x, y, width, height } = this.#surface.area;
    const start = performance.now();
    this.#isStale = false;
    // 背后正在变化时要反复重画，只画玻璃附近，开始滚动时再画其余部分。
    this.#isNarrow = reach > 0 && this.#wasLive && !this.#isScrolling;
    const more = this.#isNarrow ? 0 : reach;
    this.#scrolled = scrollY;
    this.#drift = 0;
    this.#surface.look({ x, y: y - more, width, height: height + more * 2 }, (element) => element === host, {
      x: origin.x,
      y: origin.y,
      // 磨砂之后看不出分辨率，大片的背景画得粗一些。
      isCoarse: reach > 0,
      fade: reach > 0 ? FADE : 0,
      ...(backdrop && { root: backdrop }),
    });
    this.#cost = performance.now() - start;
  }
}

/** 打开的菜单与抛出去的按钮由 menu.ts 绘制。 */
function isDrawn(element: HTMLElement): boolean {
  if (!element.offsetWidth || getComputedStyle(element).opacity === '0') return false;
  return !element.hasAttribute('data-thrown') && !isPopoverOpen(element);
}

function moved<T extends Box>(box: T, { x, y }: Box): T {
  return { ...box, x: box.x - x, y: box.y - y };
}

function around(boxes: readonly Box[]): Box {
  const x = Math.min(...boxes.map((box) => box.x));
  const y = Math.min(...boxes.map((box) => box.y));
  const right = Math.max(...boxes.map((box) => box.x + box.width));
  const bottom = Math.max(...boxes.map((box) => box.y + box.height));
  return { x, y, width: right - x, height: bottom - y };
}

/** 四周各加大一些，左右不超出窗口，以免页面可以横向滚动。 */
function grown({ x, y, width, height }: Box, by: number, clip: { readonly left: number; readonly right: number }): Box {
  const left = Math.max(Math.floor(x - by), Math.ceil(clip.left));
  const right = Math.min(Math.ceil(x + width + by), Math.floor(clip.right));
  const top = Math.floor(y - by);
  return { x: left, y: top, width: Math.max(1, right - left), height: Math.ceil(y + height + by) - top };
}

function isInside(box: Box, area: Box): boolean {
  return (
    box.x >= area.x &&
    box.y >= area.y &&
    box.x + box.width <= area.x + area.width &&
    box.y + box.height <= area.y + area.height
  );
}

