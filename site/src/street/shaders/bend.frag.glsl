// 换主题或语言时的首屏：街景与玻璃在下，文字在上，一起弯向波前。
uniform sampler2D street;
// 换主题前后的页面文字。
uniform sampler2D wordsBefore;
uniform sampler2D wordsAfter;
// 数字仍在变化的那张标签：左半是换之前，右半是换之后。
uniform sampler2D label;
uniform vec4 labelBox;
uniform float labelAlpha;
uniform vec2 size;
varying vec2 at;

// 没有变形时这一点的颜色。
vec3 page(vec2 pixel) {
  vec2 place = pixel / size;
  float turned = smoothstep(0.32, 0.68, passed(pixel));
  vec4 words = mix(texture2D(wordsBefore, place), texture2D(wordsAfter, place), turned);
  vec2 inside = (pixel - labelBox.xy) / labelBox.zw;
  if (inside.x > 0.0 && inside.x < 1.0 && inside.y > 0.0 && inside.y < 1.0) {
    vec4 old = texture2D(label, vec2(inside.x * 0.5, inside.y));
    vec4 fresh = texture2D(label, vec2(inside.x * 0.5 + 0.5, inside.y));
    vec4 text = mix(old, fresh, turned) * labelAlpha;
    words = text + words * (1.0 - text.a);
  }
  vec3 color = encoded(clamp(texture2D(street, place).rgb, 0.0, 1.0));
  return color * (1.0 - words.a) + words.rgb;
}
