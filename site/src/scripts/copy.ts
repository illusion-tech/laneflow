/** 复制命令的按钮，复制它前面的一段代码。 */
import { copyText } from '../layouts/copy-text';
import { isChinese } from './language';

const text = () => copyText[isChinese() ? 'zh' : 'en'];

for (const button of document.querySelectorAll<HTMLButtonElement>('[data-part="copy"]')) {
  const code = button.previousElementSibling?.textContent.trim();
  if (!code) throw new Error('复制按钮前面没有代码');
  button.hidden = false;
  // 按钮中还有玻璃的画布，只改文字。
  const say = (words: string): void => {
    if (button.firstChild) button.firstChild.nodeValue = words;
  };
  button.addEventListener('click', () => {
    navigator.clipboard.writeText(code).then(
      () => say(text().copied),
      () => say(text().failed),
    );
    setTimeout(() => say(text().copy), 1_600);
  });
}
