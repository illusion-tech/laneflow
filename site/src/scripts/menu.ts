/**
 * 窗口变宽、导航回到页首时，收起已经打开的菜单。打开的弹出层不参与页首的排版，会盖住其他按钮。
 * 菜单的打开与收起由浏览器完成，不需要脚本；玻璃胀开的过程在窄屏上另外下载（optics/menu.ts）。
 */
const menu = document.getElementById('menu');
const button = document.querySelector<HTMLElement>('[popovertarget="menu"]');
// 与 site.css 中的断点相同。
const isNarrow = matchMedia('(max-width: 960px)');
/** 浏览器不支持弹出层时没有菜单；系统的高对比度模式换掉文字的颜色，与玻璃的明暗不一定相配。 */
const isUsable = 'popover' in HTMLElement.prototype && !matchMedia('(forced-colors: active)').matches;
let isLoaded = false;

async function load(): Promise<void> {
  if (!menu || !button || !isUsable || !isNarrow.matches || isLoaded) return;
  isLoaded = true;
  const { GlassMenu } = await import('../optics/menu');
  new GlassMenu(menu, button);
}

isNarrow.addEventListener('change', ({ matches }) => {
  if (matches) void load().catch(console.warn);
  else menu?.hidePopover?.();
});
addEventListener('load', () => setTimeout(() => void load().catch(console.warn), 300), { once: true });
