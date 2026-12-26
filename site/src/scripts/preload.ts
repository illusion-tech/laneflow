/**
 * 装载一个动态导入的模块，同时提前下载它静态导入的脚本，不必等它下载完才发现。由构建工具在每个
 * `import()` 处调用，名称与参数是 Vite 的约定，见 site/build/preload.ts。动态导入的模块都没有样式，
 * 因此只处理脚本。
 */
export function __vitePreload<T>(load: () => Promise<T>, files: readonly string[] = []): Promise<T> {
  for (const file of files.filter((name) => name.endsWith('.js'))) {
    const link = document.createElement('link');
    link.rel = 'modulepreload';
    link.href = `/${file}`;
    document.head.append(link);
  }
  return load();
}
