/** 页面上的玻璃：页首始终有，其余的快要滚动到时才准备。没有下载到时，仍由样式绘制。 */
import { hasSystemColors, onSystemColors } from '../demo/page';

const { dataset } = document.documentElement;
let isLoaded = false;

/** 首页的街景运行时，画面停留在窗口中的那一段由街景绘制页首的玻璃。 */
function isRailOwn(): boolean {
  return !['open', 'live'].includes(dataset['street'] ?? '') || dataset['rail'] !== undefined;
}

async function loadGlass(): Promise<void> {
  if (isLoaded || hasSystemColors()) return;
  isLoaded = true;
  const { Glass } = await import('../optics/glass');
  const all = (root: ParentNode, selector: string): HTMLElement[] => [...root.querySelectorAll<HTMLElement>(selector)];

  const rail = document.querySelector<HTMLElement>('.rail');
  const nav = document.getElementById('menu');
  if (rail) {
    const glass = new Glass({
      host: rail,
      elements: all(rail, '[data-glass]'),
      reach: 420,
      isShown: isRailOwn,
      ...(nav && {
        marker: {
          row: nav,
          items: all(nav, 'a'),
          current: () => nav.querySelector<HTMLElement>('[aria-current]') ?? undefined,
          isDraggable: false,
        },
      }),
    });
    new MutationObserver(() => glass.refresh()).observe(document.documentElement, {
      attributeFilter: ['data-rail', 'data-street'],
    });
  }

  for (const element of all(document, 'main [data-glass]')) {
    // 首屏的玻璃由街景绘制。
    if (element.closest('.journey')) continue;
    const backdrop = element.closest<HTMLElement>('[data-backdrop]');
    const handle = element.matches('.grip') ? element.parentElement : null;
    const buttons = all(element, 'button');
    new Glass({
      host: element,
      elements: [element],
      ...(backdrop && { backdrop }),
      ...(handle && { handle }),
      ...(buttons.length > 1 && {
        marker: {
          row: element,
          items: buttons,
          current: () => buttons.find((one) => one.ariaPressed === 'true'),
          isDraggable: true,
        },
      }),
    });
  }
}

addEventListener('load', () => setTimeout(() => void loadGlass().catch(console.warn), 250), { once: true });
onSystemColors(() => void loadGlass().catch(console.warn));
