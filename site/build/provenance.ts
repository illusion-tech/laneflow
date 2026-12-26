/**
 * 记录每个输出文件由哪些源文件生成，供 `xtask check-site` 核对来源与许可证
 * （docs/governance/dependency-security.md §9.1）。这里只记录，不判断。
 */
import { existsSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, isAbsolute, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { AstroIntegration } from 'astro';
import type { Plugin } from 'vite';

const site = fileURLToPath(new URL('..', import.meta.url));
const repository = dirname(resolve(site));
const record = resolve(repository, 'target/site/provenance.json');

/**
 * 仓库内的文件写成相对仓库根的路径。构建工具的虚拟模块与没有打包进来的包没有对应文件，保留
 * 名称，分别加上 `virtual:` 与 `external:`。
 */
function describe(id: string): string {
  if (id.startsWith('\0')) return `virtual:${id.slice(1)}`;
  if (!isAbsolute(id)) return `external:${id}`;
  const [path = ''] = id.split('?');
  return relative(repository, path).split(sep).join('/');
}

export function provenance(): AstroIntegration {
  const files = new Map<string, Set<string>>();
  const pages = new Map<string, Set<string>>();
  const entrypoints = new Map<string, string>();

  const add = (target: Map<string, Set<string>>, name: string, ids: Iterable<string>): void => {
    const sources = target.get(name) ?? new Set();
    for (const id of ids) sources.add(describe(id));
    target.set(name, sources);
  };

  const plugin: Plugin = {
    name: 'laneflow:provenance',
    enforce: 'post',
    // 几个页面共用的样式会单独成为一块，Vite 在 `generateBundle` 之前把它去掉，因此在这里记录。
    renderChunk(_, chunk) {
      const styles = chunk.moduleIds.filter(isStyle);
      if (styles.length === 0) return;
      for (const name of chunk.viteMetadata?.importedCss ?? []) add(files, name, styles);
    },
    generateBundle(_, bundle) {
      const outputs = Object.values(bundle);
      const chunks = outputs.filter((output) => output.type === 'chunk');
      if (this.environment.name === 'client') {
        for (const chunk of chunks) add(files, chunk.fileName, chunk.moduleIds);
      } else {
        // 页面的内容来自入口能到达的任何模块，不区分模板与普通脚本。
        for (const entrypoint of entrypoints.values()) {
          add(pages, entrypoint, reachable(entrypoint, (id) => this.getModuleInfo(id)));
        }
      }
      for (const output of outputs) {
        if (output.type !== 'asset' || files.has(output.fileName)) continue;
        add(files, output.fileName, output.originalFileNames.map((name) => resolve(site, name)));
      }
    },
  };

  // 用 `?worker&url` 引入的脚本另行打包，主打包过程只看到它的结果。
  const workerPlugin: Plugin = {
    name: 'laneflow:provenance-worker',
    generateBundle(_, bundle) {
      for (const output of Object.values(bundle)) {
        if (output.type === 'chunk') add(files, output.fileName, output.moduleIds);
      }
    },
  };

  return {
    name: 'laneflow:provenance',
    hooks: {
      'astro:config:setup': ({ updateConfig }) => {
        updateConfig({ vite: { plugins: [plugin], worker: { plugins: () => [workerPlugin] } } });
      },
      'astro:routes:resolved': ({ routes }) => {
        entrypoints.clear();
        for (const route of routes) {
          if (route.type === 'page') entrypoints.set(route.pattern, resolve(site, route.entrypoint));
        }
      },
      'astro:build:done': async ({ assets, dir }) => {
        const root = fileURLToPath(dir);
        for (const name of files.keys()) {
          if (!existsSync(resolve(root, name))) files.delete(name);
        }
        for (const [pattern, outputs] of assets) {
          const sources = pages.get(entrypoints.get(pattern) ?? '');
          if (!sources) continue;
          for (const output of outputs) {
            files.set(relative(root, fileURLToPath(output)).split(sep).join('/'), sources);
          }
        }
        const sorted = [...files]
          .sort(([a], [b]) => (a < b ? -1 : 1))
          .map(([name, sources]) => [name, [...sources].sort()]);
        await mkdir(dirname(record), { recursive: true });
        await writeFile(record, `${JSON.stringify(Object.fromEntries(sorted), null, 2)}\n`);
      },
    },
  };
}

function isStyle(id: string): boolean {
  return /\.css($|\?)/.test(id) || /[?&]type=style(&|$)/.test(id);
}

interface Imports {
  readonly importedIds: readonly string[];
  readonly dynamicallyImportedIds: readonly string[];
}

function reachable(entrypoint: string, lookup: (id: string) => Imports | null): Set<string> {
  const seen = new Set<string>();
  const waiting = [entrypoint];
  for (let id = waiting.pop(); id !== undefined; id = waiting.pop()) {
    if (seen.has(id)) continue;
    const module = lookup(id);
    if (!module) continue;
    seen.add(id);
    waiting.push(...module.importedIds, ...module.dynamicallyImportedIds);
  }
  return seen;
}
