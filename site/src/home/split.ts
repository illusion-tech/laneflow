/** 拖动分隔线，比较 LaneFlow 的输出与引擎画出的画面。 */
import { FrameClock } from '../demo/clock';
import { Glide } from '../demo/glide';
import { element } from '../demo/page';

const split = element(document, '[data-part="split"]', HTMLElement);
const frame = element(split, '.frame', HTMLElement);
const slider = element(split, 'input', HTMLInputElement);
const glide = new Glide();
const clock = new FrameClock((elapsed) => {
  show(glide.step(elapsed / 1_000));
  clock.run(glide.isMoving);
});

function show(share: number): void {
  split.style.setProperty('--split', `${share}%`);
}

/** 从分隔线此刻的位置移过去。初次出现的过渡还没有结束时，从过渡到的位置开始。 */
function start(share: number): void {
  const from = Number.parseFloat(getComputedStyle(split).getPropertyValue('--split'));
  split.dataset['held'] = '';
  show(from);
  glide.start(from, share);
  clock.run(true);
}

function shareAt({ clientX }: PointerEvent): number {
  const { left, width } = frame.getBoundingClientRect();
  const share = Math.min(100, Math.max(0, ((clientX - left) / width) * 100));
  slider.value = String(share);
  return share;
}

/** 按下之后还没有移动过分隔线。触摸屏上按下可能是要滚动页面，等手指横向移动或抬起时再移动。 */
let isFresh = false;
slider.hidden = false;
slider.addEventListener('input', () => start(slider.valueAsNumber));
frame.addEventListener('pointerdown', (event) => {
  if (event.button !== 0) return;
  frame.setPointerCapture(event.pointerId);
  isFresh = event.pointerType !== 'mouse';
  if (!isFresh) start(shareAt(event));
});
frame.addEventListener('pointermove', (event) => {
  if (!frame.hasPointerCapture(event.pointerId)) return;
  const share = shareAt(event);
  if (isFresh) start(share);
  isFresh = false;
  glide.target = share;
  if (!glide.isMoving) show(share);
});
frame.addEventListener('pointerup', (event) => {
  if (isFresh) start(shareAt(event));
  isFresh = false;
});

// 第一次出现时，分隔线从右侧滑到中间：先看到完整的输出，再露出画面。
split.dataset['waiting'] = '';
new IntersectionObserver(
  ([entry], observer) => {
    if (!entry?.isIntersecting) return;
    delete split.dataset['waiting'];
    observer.disconnect();
  },
  { threshold: 0.45 },
).observe(frame);
