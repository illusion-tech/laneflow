/**
 * 代码的语法高亮。页面的安全策略不允许内联样式，因此主题里的颜色只是代号，换成类名后再输出。
 */
import type { Code } from 'astro:components';
import type { ComponentProps } from 'astro/types';

type CodeProps = ComponentProps<typeof Code>;

/** 每一类词与它在语法文件中的名称。 */
const SCOPES: Readonly<Record<string, readonly string[]>> = {
  comment: ['comment', 'punctuation.definition.comment'],
  keyword: ['keyword', 'storage', 'entity.name.section', 'support.type.property-name'],
  function: ['entity.name.function', 'support.function', 'entity.name.command'],
  type: ['entity.name.type', 'storage.type.numeric', 'entity.name.namespace', 'entity.name.class', 'support.class'],
  string: ['string', 'punctuation.definition.string'],
  constant: ['constant', 'variable.parameter.option'],
  plain: ['keyword.operator', 'punctuation', 'string.unquoted.argument.shell'],
};
const PLAIN = '#000000';
const names = Object.keys(SCOPES);
const codeOf = (index: number): string => `#${String(index + 1).padStart(6, '0')}`;

export const tokens: CodeProps['theme'] = {
  name: 'laneflow',
  type: 'light',
  settings: [
    { settings: { foreground: PLAIN, background: '#ffffff' } },
    ...names.map((name, index) => ({
      scope: [...(SCOPES[name] ?? [])],
      settings: { foreground: name === 'plain' ? PLAIN : codeOf(index) },
    })),
  ],
};

type Transformer = NonNullable<CodeProps['transformers']>[number];

/** 把代号换成类名，去掉全部内联样式；没有类名的词与每一行的外层标记也一并去掉。 */
export const toClasses: Transformer = {
  name: 'laneflow-classes',
  pre(node) {
    const { style: _style, dataLanguage: _language, ...rest } = node.properties;
    node.properties = { ...rest, class: 'code' };
  },
  span(node) {
    const color = String(node.properties['style']);
    const name = names.find((_, index) => color.includes(codeOf(index)));
    node.properties = name ? { class: name } : {};
  },
  code(node) {
    const inside = (item: (typeof node.children)[number]) => (item.type === 'element' ? item.children : [item]);
    node.children = node.children
      .flatMap(inside)
      .flatMap((item) => (item.type === 'element' && item.properties['class'] ? [item] : inside(item)));
    node.children = joined(node.children).flatMap((item) => (item.type === 'text' ? words(item.value) : [item]));
  },
};

type Item = Parameters<NonNullable<Transformer['code']>>[0]['children'][number];

/** 相邻的文字合在一起，`laneflow-bevy` 在语法中是好几段。 */
function joined(items: readonly Item[]): Item[] {
  const result: Item[] = [];
  for (const item of items) {
    const last = result.at(-1);
    if (item.type === 'text' && last?.type === 'text') result[result.length - 1] = { type: 'text', value: last.value + item.value };
    else result.push(item);
  }
  return result;
}

/** 带连字符的词单独标出，样式不让它在连字符处折行。 */
function words(text: string): Item[] {
  return text
    .split(/([\w./]+(?:-[\w./]+)+)/)
    .map((part, index): Item =>
      index % 2
        ? { type: 'element', tagName: 'span', properties: { class: 'word' }, children: [{ type: 'text', value: part }] }
        : { type: 'text', value: part },
    )
    .filter((item) => item.type !== 'text' || item.value);
}
