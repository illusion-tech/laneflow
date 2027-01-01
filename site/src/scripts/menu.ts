/**
 * 窗口变宽、导航回到页首时，收起已经打开的菜单。打开的弹出层不参与页首的排版，会盖住其他按钮。
 * 菜单的打开与收起由浏览器完成，不需要脚本。
 */
const menu = document.getElementById('menu');

// 与 site.css 中的断点相同。
matchMedia('(max-width: 960px)').addEventListener('change', ({ matches }) => {
  if (!matches) menu?.hidePopover?.();
});
