/** 去掉注释与空行。注释含有中文，部分驱动不接受。 */
export function glsl(...sources: readonly string[]): string {
  return sources
    .join('\n')
    .replace(/\/\/.*$/gm, '')
    .replace(/^\s*\n/gm, '');
}
