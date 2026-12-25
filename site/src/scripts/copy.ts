/** 复制命令的按钮，复制它前面的一段代码。 */
const zh = document.documentElement.lang.startsWith('zh');
const copied = zh ? '已复制' : 'Copied';
const failed = zh ? '复制失败，请手动选中' : 'Could not copy. Select the text instead.';

for (const button of document.querySelectorAll<HTMLButtonElement>('[data-part="copy"]')) {
  const text = button.previousElementSibling?.textContent.trim();
  if (!text) throw new Error('复制按钮前面没有代码');
  const label = button.textContent;
  button.hidden = false;
  button.addEventListener('click', () => {
    navigator.clipboard.writeText(text).then(
      () => (button.textContent = copied),
      () => (button.textContent = failed),
    );
    setTimeout(() => (button.textContent = label), 1_600);
  });
}
