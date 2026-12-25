/**
 * 删除没有任何页面用到的构建输出。Starlight 在没有文档页时也会输出它的脚本与样式，访客用不到，
 * 却会扩大随网站分发的第三方内容。
 */
import { readdir, readFile, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { AstroIntegration } from 'astro';

/** Astro 把打包结果都放在这个目录，文件名带内容哈希，因此可以按文件名查找引用。 */
const BUNDLED = '_astro';

export function pruneUnused(): AstroIntegration {
  return {
    name: 'laneflow:prune-unused',
    hooks: {
      'astro:build:done': async ({ dir, logger }) => {
        const root = fileURLToPath(dir);
        const unused = new Set(await readdir(join(root, BUNDLED)));
        const entries = await readdir(root, { recursive: true, withFileTypes: true });
        const waiting = entries
          .filter((entry) => entry.isFile() && entry.name.endsWith('.html'))
          .map((entry) => join(entry.parentPath, entry.name));
        for (let path = waiting.pop(); path !== undefined; path = waiting.pop()) {
          const content = await readFile(path, 'latin1');
          for (const name of unused) {
            if (!content.includes(name)) continue;
            unused.delete(name);
            waiting.push(join(root, BUNDLED, name));
          }
        }
        for (const name of unused) await rm(join(root, BUNDLED, name));
        logger.info(`删除 ${unused.size} 个没有页面用到的文件`);
      },
    },
  };
}
