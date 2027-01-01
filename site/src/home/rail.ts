/** 首屏的页首随画面离开。滚过之后，它改为停在窗口顶部，由浏览器绘制玻璃。 */
import { element } from '../demo/page';

const journey = element(document, '.journey', HTMLElement);
const { dataset } = document.documentElement;

/** 画面开始离开之后再滚动这么多像素，原来的页首已经看不见。 */
const CLEARANCE = 140;
/** 收起页首的时长，与样式中的相同，单位为毫秒。 */
const LEAVING = 220;
let leaving = 0;

function update(): void {
  const isPast = journey.getBoundingClientRect().bottom < innerHeight - CLEARANCE;
  if (isPast && dataset['rail'] !== 'fixed') {
    clearTimeout(leaving);
    dataset['rail'] = 'fixed';
  } else if (!isPast && dataset['rail'] === 'fixed') {
    dataset['rail'] = 'leaving';
    leaving = window.setTimeout(() => delete dataset['rail'], LEAVING);
  }
}

addEventListener('scroll', update, { passive: true });
addEventListener('resize', update);
update();
