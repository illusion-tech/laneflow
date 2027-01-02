/** 页面元素与浏览器状态的小工具。 */

/** 取得模板里约定的元素；缺少时是模板与脚本不一致。 */
export function element<T extends Element>(
  root: ParentNode,
  selector: string,
  type: abstract new () => T,
): T {
  const found = root.querySelector(selector);
  if (!(found instanceof type)) throw new Error(`页面缺少 ${selector}`);
  return found;
}

export function nextFrame(): Promise<number> {
  return new Promise((resolve) => requestAnimationFrame(resolve));
}

export const prefersStill = matchMedia('(prefers-reduced-motion: reduce)');

const systemColors = matchMedia('(forced-colors: active)');
/** 绘制中随时读取 `matches` 会使 Chromium 漏发 `change`，因此收到通知时记录下来。 */
let isSystemColored = systemColors.matches;
systemColors.addEventListener('change', ({ matches }) => (isSystemColored = matches));

/** 系统的高对比度模式是否开启。它换掉文字的颜色，与玻璃的明暗不一定相配，因此不画玻璃。 */
export function hasSystemColors(): boolean {
  return isSystemColored;
}

export function onSystemColors(notify: () => void): void {
  systemColors.addEventListener('change', notify);
}

/** 弹出层是否打开着。不支持弹出层的浏览器不认识 `:popover-open`，用它查询会报错。 */
export function isPopoverOpen(target: HTMLElement): boolean {
  return Boolean(target.popover) && target.matches(':popover-open');
}

/** 在一组按钮中只按下一个，返回它的数值。 */
export function onChoice(group: HTMLElement, choose: (value: number) => void): void {
  group.addEventListener('click', (event) => {
    const button = event.target instanceof Element ? event.target.closest('button') : null;
    if (!button) return;
    press(group, Number(button.dataset['value']));
    choose(Number(button.dataset['value']));
  });
}

export function press(group: HTMLElement, value: number): void {
  for (const button of group.querySelectorAll('button')) {
    button.setAttribute('aria-pressed', String(Number(button.dataset['value']) === value));
  }
}

export function pressed(group: HTMLElement): number {
  return Number(element(group, '[aria-pressed="true"]', HTMLButtonElement).dataset['value']);
}

/** 访客能否看到元素：元素在视口内，且标签页没有隐藏。改变时通知，第一次在开始观察后。 */
export function onVisibility(target: Element, change: (visible: boolean) => void): void {
  let inViewport = false;
  let visible: boolean | undefined;
  const update = (): void => {
    const now = inViewport && !document.hidden;
    if (now === visible) return;
    visible = now;
    change(now);
  };
  new IntersectionObserver(
    (entries) => {
      inViewport = entries.at(-1)?.isIntersecting ?? inViewport;
      update();
    },
    { threshold: 0.1 },
  ).observe(target);
  document.addEventListener('visibilitychange', update);
}
