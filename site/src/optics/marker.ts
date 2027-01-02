/**
 * 标出一排选项中当前一项的玻璃。停下时是贴在底座上的一片，移动或被按住时浮起来，成为放大文字的透镜，
 * 移动得越快拉得越长。
 */
import { Spring } from '../street/spring';
import type { Lens } from './surface';

/** 浮起时比这一项高出这么多像素、宽出这么多倍。 */
const RISE = 12;
const SPREAD = 0.14;
/** 离目标还有这么多像素时，仍然浮着。 */
const NEAR = 5;
/** 选中一项后，等它成为当前一项的最长时间，单位为毫秒。 */
const PATIENCE = 2_500;
/** 按住之后移动这么多像素，才算拖动。 */
const SLOP = 6;

/** 贴在底座上时的不透明度，以及白天与夜晚提亮的程度。 */
const LOOK = { alpha: 1, day: 0.5, night: 0.22 } as const;

interface Options {
  readonly row: HTMLElement;
  readonly items: readonly HTMLElement[];
  readonly current: () => HTMLElement | undefined;
  /** 可以按住透镜拖到另一项，松手后选中它。 */
  readonly isDraggable: boolean;
}

export class Marker {
  readonly #options: Options;
  readonly #x = new Spring(0, 210, 21);
  readonly #width = new Spring(0, 210, 23);
  readonly #lift = new Spring(0, 250, 25);
  #pointed: HTMLElement | undefined;
  /** 刚刚选中、还没有成为当前一项的一项。 */
  #chosen: HTMLElement | undefined;
  #isHeld = false;
  /** 拖动时指针的横坐标。 */
  #dragged: number | undefined;
  #isPlaced = false;

  /** `wake` 在透镜需要移动时调用。 */
  constructor(options: Options, wake: () => void) {
    this.#options = options;
    const { row, items, isDraggable } = options;
    const point = (event: Event): void => {
      const target = event.target;
      const item = target instanceof Element ? items.find((one) => one.contains(target)) : undefined;
      if (item === this.#pointed) return;
      this.#pointed = item;
      wake();
    };
    const leave = (): void => {
      this.#pointed = undefined;
      wake();
    };
    const release = (): void => {
      this.#isHeld = false;
      this.#dragged = undefined;
      wake();
    };
    row.addEventListener('click', ({ target }) => {
      const item = target instanceof Element ? items.find((one) => one.contains(target)) : undefined;
      this.#chosen = item;
      setTimeout(() => {
        if (this.#chosen !== item) return;
        this.#chosen = undefined;
        wake();
      }, PATIENCE);
    });
    row.addEventListener('pointerover', point, { passive: true });
    row.addEventListener('pointerleave', leave);
    // 鼠标点过之后焦点留在按钮上，只有键盘移动焦点时才跟过去。
    row.addEventListener('focusin', (event) => {
      if (event.target instanceof Element && event.target.matches(':focus-visible')) point(event);
    });
    row.addEventListener('focusout', leave);
    row.addEventListener('pointercancel', leave);
    row.addEventListener('pointerdown', (event) => {
      if (event.button !== 0 || !this.#pointed) return;
      this.#isHeld = true;
      wake();
      if (!isDraggable) return;
      const { pointerId, clientX: from } = event;
      const stop = new AbortController();
      const { signal } = stop;
      let isDragging = false;
      const move = (to: PointerEvent): void => {
        if (to.pointerId !== pointerId) return;
        // 在窗口之外松开时可能收不到通知，没有按着就不再是这次拖动。
        if (!to.buttons) {
          stop.abort();
          release();
          return;
        }
        if (!isDragging && Math.abs(to.clientX - from) < SLOP) return;
        if (!isDragging) row.setPointerCapture(pointerId);
        isDragging = true;
        this.#dragged = to.clientX;
        this.#pointed = this.#nearest(to.clientX);
        wake();
      };
      const finish = (end: PointerEvent): void => {
        if (end.pointerId !== pointerId) return;
        stop.abort();
        if (end.type === 'pointerup' && isDragging) this.#nearest(end.clientX)?.click();
      };
      row.addEventListener('pointermove', move, { passive: true, signal });
      // 还没有开始拖动时，可以在这一排之外松开，这一排收不到。
      for (const type of ['pointerup', 'pointercancel'] as const) addEventListener(type, finish, { signal });
    });
    // 按住链接移开时，浏览器改为拖动链接，只在窗口上通知取消。
    for (const type of ['pointerup', 'pointercancel']) addEventListener(type, release, { passive: true });
  }

  #nearest(x: number): HTMLElement | undefined {
    const away = (item: HTMLElement): number => {
      const { left, width } = item.getBoundingClientRect();
      return Math.abs(left + width / 2 - x);
    };
    return [...this.#options.items].sort((a, b) => away(a) - away(b))[0];
  }

  /** 排版改变后直接到位，不从旧位置滑过来。 */
  settle(): void {
    this.#isPlaced = false;
  }

  /** 还没有放好的一片下次直接到位，不算移动。 */
  get isMoving(): boolean {
    if (!this.#isPlaced) return false;
    return (
      [this.#x, this.#width].some(({ value, target, velocity }) => Math.abs(target - value) > 0.05 || Math.abs(velocity) > 0.5) ||
      Math.abs(this.#lift.target - this.#lift.value) > 1e-3 ||
      Math.abs(this.#lift.velocity) > 1e-2
    );
  }

  /** 透镜此刻在窗口中的位置；没有可以标出的一项时为 `undefined`。 */
  step(seconds: number): Lens | undefined {
    const current = this.#options.current();
    if (current === this.#chosen) this.#chosen = undefined;
    const item = this.#pointed ?? this.#chosen ?? current;
    const { left = 0, top = 0, width = 0, height = 0 } = item?.getBoundingClientRect() ?? {};
    if (!width) {
      this.#isPlaced = false;
      return undefined;
    }
    this.#x.target = this.#dragged === undefined ? left + width / 2 : this.#within(this.#dragged);
    this.#width.target = width;
    if (!this.#isPlaced) {
      this.#x.jump(this.#x.target);
      this.#width.jump(width);
      this.#lift.jump(0);
      this.#isPlaced = true;
      return { x: left, y: top, width, height, lift: 0, ...LOOK };
    }
    const centre = this.#x.step(seconds);
    const isSliding = Math.abs(this.#x.target - centre) > NEAR;
    this.#lift.target = this.#isHeld ? 1 : isSliding ? 0.9 : 0;
    const lift = Math.max(0, this.#lift.step(seconds));
    const stretch = Math.min(0.3, Math.abs(this.#x.velocity) / 1_800);
    const wide = (this.#width.step(seconds) * (1 + SPREAD * lift) + 6 * lift) * (1 + stretch);
    const tall = (height + RISE * lift) * (1 - stretch * 0.4);
    return {
      x: centre - wide / 2,
      y: top + (height - tall) / 2,
      width: wide,
      height: tall,
      lift: Math.min(1, lift),
      ...LOOK,
    };
  }

  /** 拖动时透镜不离开这一排。 */
  #within(x: number): number {
    const middles = this.#options.items.map((item) => {
      const { left, width } = item.getBoundingClientRect();
      return left + width / 2;
    });
    return Math.min(Math.max(x, Math.min(...middles)), Math.max(...middles));
  }
}
