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

/** 元素进出视口时通知。 */
export function onVisibility(target: Element, change: (visible: boolean) => void): void {
  new IntersectionObserver(
    (entries) => {
      for (const entry of entries) change(entry.isIntersecting);
    },
    { threshold: 0.1 },
  ).observe(target);
}
