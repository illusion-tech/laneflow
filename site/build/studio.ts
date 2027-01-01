/**
 * 只在 `npm run dev` 中有的工具，不随网站发布：把首页的街景拍成插图的页面，以及核对页面重画的按键。用法见 README.md。
 */
import type { AstroIntegration } from 'astro';

export function studio(): AstroIntegration {
  return {
    name: 'laneflow:studio',
    hooks: {
      'astro:config:setup': ({ command, injectRoute, injectScript }) => {
        if (command !== 'dev') return;
        injectRoute({ pattern: '/studio', entrypoint: './src/studio/Studio.astro' });
        injectScript('page', "import '/src/studio/painted.ts';");
      },
    },
  };
}
