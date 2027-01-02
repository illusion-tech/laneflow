/** 玻璃背后正在变化的内容：播放中的录屏，以及由脚本推动的画面（标有 `data-moving`）。 */

/** 背后的内容正在变化时，绘制一处玻璃最多占用这么大比例的时间。设备画得慢时，玻璃里的画面更新得慢一些。 */
export const LIVE_SHARE = 0.15;

/** 玻璃之外这么多像素以内的内容，也会被磨砂与边缘的折射带进来。 */
const EDGE = 44;

/** `element` 是否在 `glass` 后面，上下各多看 `reach` 像素。 */
export function isBehind(element: Element, glass: Element, reach = 0): boolean {
  const [a, b] = [element.getBoundingClientRect(), glass.getBoundingClientRect()];
  if (!a.width || !b.width) return false;
  const isInRow = a.bottom > b.top - reach - EDGE && a.top < b.bottom + reach + EDGE;
  return isInRow && a.right > b.left - EDGE && a.left < b.right + EDGE;
}

/** `root` 中有没有内容正在某一块玻璃后面变化。 */
export function isLiveBehind(glasses: readonly Element[], root: ParentNode = document): boolean {
  const moving = [...root.querySelectorAll('video, [data-moving]')].filter(
    (element) => !(element instanceof HTMLVideoElement) || (!element.paused && !element.ended),
  );
  return moving.some((element) => glasses.some((glass) => isBehind(element, glass)));
}
