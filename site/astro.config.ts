import { statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import starlight from '@astrojs/starlight';
import { defineConfig, passthroughImageService } from 'astro/config';
import { ownPreload } from './build/preload';
import { provenance } from './build/provenance';
import { pruneUnused } from './build/prune';
import { trimThree } from './build/three';

/** 首屏按收到的字节数显示加载进度；文件的完整大小在构建时写入脚本，见 src/demo/download.ts。 */
const sizeOf = (path: string): string => String(statSync(new URL(path, import.meta.url)).size);

const repository = fileURLToPath(new URL('..', import.meta.url));

export default defineConfig({
  site: 'https://laneflow.dev',
  trailingSlash: 'always',
  // Starlight 默认为所有页面加上预取脚本，首页不需要。
  prefetch: false,
  // 沿用 HTML 的空白规则。Astro 默认按 JSX 处理，行首的行内元素会与上一行的词粘在一起。
  compressHTML: true,
  // 图片已经是最终尺寸与格式，构建时不处理，也就不使用 sharp。
  image: { service: passthroughImageService() },
  // 脚本与样式都输出为单独的文件，页面的安全策略不必放行内联内容。
  build: { inlineStylesheets: 'never' },
  integrations: [
    starlight({
      title: 'LaneFlow',
      defaultLocale: 'root',
      locales: {
        root: { label: 'English', lang: 'en' },
        zh: { label: '简体中文', lang: 'zh-CN' },
      },
      // 全站共用 src/pages/404.astro；第一批没有可搜索的页面。
      disable404Route: true,
      pagefind: false,
      // 首页的代码没有用到 Starlight 的代码块组件。
      expressiveCode: false,
    }),
    pruneUnused(),
    provenance(),
  ],
  vite: {
    plugins: [ownPreload(), trimThree()],
    define: {
      SIMULATION_BYTES: sizeOf('../target/site/demo/laneflow_web_demo_bg.wasm'),
      VEHICLE_BYTES: sizeOf('./src/assets/vehicles.bin'),
    },
    build: { assetsInlineLimit: 0 },
    // 演示模块与品牌标记在 site/ 之外。
    server: { fs: { allow: [repository] } },
  },
});
