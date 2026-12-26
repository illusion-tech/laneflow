/**
 * Vite 给每个动态 `import()` 包上一段自己的辅助代码。这里换成 src/scripts/preload.ts，随网站分发的
 * 脚本就不含 Vite 的代码，升级 Vite 时也不必重新核对它（docs/governance/dependency-security.md §9.1）。
 * Vite 改变了这个约定时，来源核对会报告它的虚拟模块。
 */
import { fileURLToPath } from 'node:url';
import type { Plugin } from 'vite';

const VITE_HELPER = '\0vite/preload-helper.js';
const OWN_HELPER = fileURLToPath(new URL('../src/scripts/preload.ts', import.meta.url));

export function ownPreload(): Plugin {
  return {
    name: 'laneflow:preload',
    enforce: 'pre',
    resolveId: (id) => (id === VITE_HELPER ? OWN_HELPER : null),
  };
}
