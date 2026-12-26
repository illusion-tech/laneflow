/**
 * 在页面首次绘制之前执行，避免先闪出另一种颜色或排版：应用访客选过的主题，并标明脚本可用，
 * 首页据此为滚动的首屏留出高度。这个文件单独打包，在页首同步载入。
 */
import { STORED_THEME } from './stored-theme';

const { dataset } = document.documentElement;
dataset['scripted'] = '';
try {
  const chosen = localStorage.getItem(STORED_THEME);
  if (chosen === 'dark' || chosen === 'light') dataset['theme'] = chosen;
} catch {
  // 不允许读取存储时跟随系统。
}

// 打开同一页的另一种语言时，页面之间的过渡不同，见 styles/transitions.css。
addEventListener('pagereveal', ({ viewTransition }) => {
  const from = globalThis.navigation?.activation?.from?.url;
  const page = (url: string): string => new URL(url).pathname.replace(/^\/zh\//, '/');
  const isTranslation = from && page(from) === page(location.href) && new URL(from).pathname !== location.pathname;
  if (isTranslation) viewTransition?.types.add('language');
});

// 首页的脚本在此之前执行，并标明首屏的状态。它或它用到的文件没有下载到时，首屏改用没有脚本时的排版。
document.addEventListener('DOMContentLoaded', () => {
  if (document.querySelector('[data-demo="hero"]')) dataset['street'] ??= 'failed';
});
