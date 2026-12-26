/**
 * 删去 three.js 中没有用到、又取自他处的代码。three.js 以 MIT 许可证发布，但这些片段改写自其他项目、
 * 论文附带的代码或 Shadertoy，各有许可证或没有写明，不随网站分发
 * （docs/governance/dependency-security.md §9.1，核对记录在 xtask/data/site.toml）。
 *
 * 升级 three.js 后找不到其中一段时，构建失败，须重新核对。
 */
import type { Plugin } from 'vite';

const CORE = '/node_modules/three/build/three.core.js';
const RENDERER = '/node_modules/three/build/three.module.js';

/** 没有启用的材质特性，对应的着色器片段整段清空。片段写成 `var 名称 = "…";`。 */
const UNUSED_CHUNKS = [
  'alphahash_pars_fragment',
  'bumpmap_pars_fragment',
  'dithering_pars_fragment',
  'iridescence_fragment',
  'normalmap_pars_fragment',
  'tonemapping_pars_fragment',
  'transmission_pars_fragment',
];
const chunk = (name: string): RegExp => new RegExp(`(?<=^var ${name} = ")(?:[^"\\\\]|\\\\.)+(?=";$)`, 'm');

const UNUSED: Readonly<Record<string, readonly RegExp[]>> = {
  // 射线到线段的距离只在点选线条时使用；三角形上离某点最近的位置没有使用。
  [CORE]: [/^\tdistanceSqToSegment\([\s\S]*?^\t\}$/m, /^\tclosestPointToPoint\( p, target \) \{[\s\S]*?^\t\}$/m],
  // 面光源的计算与仍要使用的内容在同一个片段中，到下一段开头为止。
  [RENDERER]: [...UNUSED_CHUNKS.map(chunk), /vec2 LTC_Uv\(.*?(?=#if defined\( USE_SHEEN \)\\nfloat D_Charlie\()/],
};

export function trimThree(): Plugin {
  return {
    name: 'laneflow:three',
    transform(code, id) {
      const file = Object.keys(UNUSED).find((name) => id.split('?')[0]?.endsWith(name));
      if (!file) return null;
      let trimmed = code;
      for (const part of UNUSED[file] ?? []) {
        if (!part.test(trimmed)) this.error(`${file} 中没有找到 ${part}，须重新核对它的来源（见 site/build/three.ts）`);
        trimmed = trimmed.replace(part, '');
      }
      return { code: trimmed, map: null };
    },
  };
}
