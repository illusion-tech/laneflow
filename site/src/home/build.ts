/** 滚动到哪一段文字，就显示哪一个阶段的画面。 */
import { element } from '../demo/page';

const root = element(document, '[data-part="build"]', HTMLElement);
const steps = [...root.querySelectorAll('li')];
const phases = [...root.querySelectorAll('.phase')];

/** 之前的各阶段都留在下面，新的阶段在上面淡入，画面不会闪烁。 */
function show(current: number): void {
  steps.forEach((step, index) => step.toggleAttribute('data-shown', index === current));
  phases.forEach((phase, index) => {
    phase.toggleAttribute('data-shown', index <= current);
    phase.toggleAttribute('data-current', index === current);
  });
  root.style.setProperty('--done', String(current / (steps.length - 1)));
}

/** 文字的上边越过窗口中的这条线，就轮到这一段。窄屏上画面在文字上方，线的位置更低。 */
const isNarrow = matchMedia('(max-width: 1000px)');
let shown = -1;

function update(): void {
  const line = innerHeight * (isNarrow.matches ? 0.82 : 0.62);
  const current = Math.max(0, steps.filter((step) => step.getBoundingClientRect().top < line).length - 1);
  if (current !== shown) show((shown = current));
}

root.dataset['live'] = '';
addEventListener('scroll', update, { passive: true });
addEventListener('resize', update);
update();
