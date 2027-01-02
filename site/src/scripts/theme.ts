/**
 * 页面的深浅色。没有选过时跟随系统；选过之后记在这台设备上，选回与系统相同的一种时不再记录。
 * 早于首次绘制的部分见 early.ts。
 */
import { STORED_THEME } from './stored-theme';

const system = matchMedia('(prefers-color-scheme: dark)');
/** 系统是否为深色。绘制中随时读取 `matches` 会使 Chromium 漏发 `change`，因此收到通知时记录下来。 */
let isSystemDark = system.matches;
system.addEventListener('change', ({ matches }) => (isSystemDark = matches));
const root = document.documentElement;

/** 换主题的方式：在 `apply` 前后可以加上过渡。返回假表示现在不能过渡。 */
type Transition = (toDark: boolean, button: HTMLElement, apply: () => void) => boolean;
/** 首屏的街景在画面中时由它过渡，其余时候由整页的引力波过渡。 */
const transitions: { street?: Transition; page?: Transition } = {};

export function isDark(): boolean {
  const chosen = root.dataset['theme'];
  return chosen ? chosen === 'dark' : isSystemDark;
}

/** 传入 `undefined` 时取消。两处都没有设置时直接切换。 */
export function setThemeTransition(place: keyof typeof transitions, run: Transition | undefined): void {
  if (run) transitions[place] = run;
  else delete transitions[place];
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

type Load = (toDark: boolean) => Promise<unknown> | undefined;
const loads: Load[] = [];

/** 由脚本绘制的部分在换主题之前先取来另一种外观的图片；暂时不需要时返回 `undefined`。 */
export function beforeThemeChange(load: Load): void {
  loads.push(load);
}

export function loadTheme(toDark: boolean): (Promise<unknown> | undefined)[] {
  return loads.map((load) => load(toDark));
}

/** 按钮最后一次按下时要换成的深浅，换好之后清空。换之前可能要等图片。 */
let wanted: boolean | undefined;

/** 等待期间可能又按过按钮：`toDark` 是否仍是要换成的一种。 */
export function isWanted(toDark: boolean): boolean {
  if (toDark !== wanted) return false;
  // 又按回了现在的样子，不必换。
  if (toDark === isDark()) wanted = undefined;
  return wanted !== undefined;
}

function choose(toDark: boolean): void {
  wanted = undefined;
  const theme = toDark ? 'dark' : 'light';
  const isSystem = toDark === isSystemDark;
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
    const toDark = !(wanted ?? isDark());
    wanted = toDark;
    const apply = (): void => choose(toDark);
    const { street, page } = transitions;
    if (!street?.(toDark, button, apply) && !page?.(toDark, button, apply)) apply();
  });
}
