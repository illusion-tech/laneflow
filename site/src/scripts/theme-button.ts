/** 页首的主题按钮。没有脚本时按钮不起作用，因此由样式隐藏。 */
import { connectThemeButton } from './theme';

for (const button of document.querySelectorAll<HTMLElement>('[data-part="theme"]')) connectThemeButton(button);
