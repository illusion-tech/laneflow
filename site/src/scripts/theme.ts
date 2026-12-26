/**
 * 页面的深浅色。没有选过时跟随系统；选过之后记在这台设备上，选回与系统相同的一种时不再记录。
 * 早于首次绘制的部分见 early.ts。
 */
import { STORED_THEME } from './stored-theme';

const system = matchMedia('(prefers-color-scheme: dark)');
const root = document.documentElement;

/** 换主题的方式：在 `apply` 前后可以加上过渡。返回假表示现在不能过渡。 */
type Transition = (toDark: boolean, button: HTMLElement, apply: () => void) => boolean;
let transition: Transition | undefined;

export function isDark(): boolean {
  const chosen = root.dataset['theme'];
  return chosen ? chosen === 'dark' : system.matches;
}

/** 首屏就绪后，由它负责换主题时的过渡；传入 `undefined` 恢复为直接切换。 */
export function setThemeTransition(run: Transition | undefined): void {
  transition = run;
}

/** 系统设置或访客的选择改变了页面的深浅色时通知。 */
export function onThemeChange(notify: () => void): void {
  let shown = isDark();
  const update = (): void => {
    if (isDark() === shown) return;
    shown = isDark();
    notify();
  };
  system.addEventListener('change', update);
  new MutationObserver(update).observe(root, { attributeFilter: ['data-theme'] });
}

function choose(toDark: boolean): void {
  const theme = toDark ? 'dark' : 'light';
  const isSystem = toDark === system.matches;
  if (isSystem) delete root.dataset['theme'];
  else root.dataset['theme'] = theme;
  try {
    if (isSystem) localStorage.removeItem(STORED_THEME);
    else localStorage.setItem(STORED_THEME, theme);
  } catch {
    // 隐私窗口可能不允许存储，选择只在本页有效。
  }
}

export function connectThemeButton(button: HTMLElement): void {
  button.addEventListener('click', () => {
    const toDark = !isDark();
    const apply = (): void => choose(toDark);
    if (!transition?.(toDark, button, apply)) apply();
  });
}
