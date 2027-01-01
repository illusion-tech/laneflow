// 页面上的玻璃：折射背后的页面。画布在玻璃与它的影子之外是透明的，露出页面本身。
// PANES 由程序给出。
uniform sampler2D backdrop;
// 玻璃上的文字，平时由浏览器显示，只有胀开与收起时才画在这里。
uniform sampler2D content;
uniform vec2 size;
// 背后的画面相对画布的位置与大小，单位为画面像素。
uniform vec4 backdropBox;
uniform float isNight;

uniform float paneCount;
// 中心与半宽、半高。
uniform vec4 paneBox[PANES];
// 圆角、着色程度、磨砂程度，以及是否为深色的实心按钮。
uniform vec4 paneLook[PANES];
// 升起的程度：越高越透明，并放大下面的画面。
uniform float paneLift[PANES];
// 标出当前一项的透镜，外观依次为圆角、不透明度、亮度与浮起的程度。
uniform vec4 lensBox;
uniform vec4 lensLook;
// 文字的中心与大小，以及它的不透明度、模糊程度与放大的倍数。
uniform vec4 contentBox;
uniform vec4 contentLook;
varying vec2 at;

vec3 behind(vec2 pixel, float frost) {
  vec2 place = (pixel - backdropBox.xy) / backdropBox.zw;
  // 快速滚动超出画好的范围时，折回来取。
  place.y = 1.0 - abs(mod(place.y, 2.0) - 1.0);
  if (frost < 0.01) return texture2D(backdrop, place).rgb;
  // 缩小的画面之间再取几处平均，看不出方格。
  float texel = float(textureSize(backdrop, 0).x) / backdropBox.z;
  float level = log2(1.0 + 9.0 * ratio * frost * texel);
  vec2 away = vec2(3.6 * ratio * frost) / backdropBox.zw;
  vec3 sum = textureLod(backdrop, place, level).rgb * 2.0;
  for (int i = 0; i < 6; i++) {
    float angle = float(i) * 1.0472 + 0.4;
    sum += textureLod(backdrop, place + vec2(cos(angle), sin(angle)) * away, level).rgb;
  }
  return sum / 8.0;
}

// 依次是颜色与覆盖的程度。
vec4 pane(vec2 pixel, int i) {
  vec4 shape = paneBox[i];
  vec4 look = paneLook[i];
  vec2 point = pixel - shape.xy;
  float distance_ = box(point, shape.zw, look.x);
  if (distance_ >= 1.0) return vec4(0.0);
  vec2 outward = slope(point, shape.zw, look.x);
  float depth = min(min(look.x, min(shape.z, shape.w)), 26.0 * ratio);
  float edge = clamp(1.0 + distance_ / depth, 0.0, 1.0);
  float bend = edge * edge * edge;
  float lift = paneLift[i];
  vec2 to = -outward * bend * depth * mix(1.5, 1.9, lift) - point * 0.16 * lift * (1.0 - bend);
  float frost = look.z * (1.0 - 0.85 * bend) * (1.0 - lift);
  vec3 glass = vec3(behind(pixel + to * 1.06, frost).r, behind(pixel + to, frost).g, behind(pixel + to * 0.94, frost).b);
  float solid = look.w;
  vec3 paper = mix(vec3(0.965, 0.965, 0.973), vec3(0.022, 0.025, 0.031), night);
  vec3 ink = vec3(mix(0.006, 0.9, night));
  glass = mix(glass, mix(paper, ink, solid), look.y * (1.0 - mix(0.5, 0.05, solid) * bend) * (1.0 - 0.9 * lift));
  glass *= 1.0 + mix(0.03, 0.10, night) * (point.y / shape.w);
  glass = rim(glass, distance_, outward, mix(1.0, 0.5, solid));
  return vec4(glass, 1.0 - smoothstep(-0.6, 0.6, distance_));
}

vec4 panes(vec2 pixel) {
  vec4 color = vec4(0.0);
  for (int i = 0; i < PANES; i++) {
    if (float(i) >= paneCount) break;
    vec4 one = pane(pixel, i);
    color = mix(color, vec4(one.rgb, 1.0), one.a);
  }
  return color;
}

vec4 wordsAt(vec2 pixel) {
  vec2 place = (pixel - contentBox.xy) / contentBox.zw / contentLook.z + 0.5;
  if (contentLook.x < 0.004 || any(lessThan(place, vec2(0.0))) || any(greaterThan(place, vec2(1.0)))) return vec4(0.0);
  return textureLod(content, place, contentLook.y) * contentLook.x;
}

vec3 under(vec2 pixel) {
  vec4 color = panes(pixel);
  return mix(behind(pixel, 0.0), color.rgb / max(color.a, 0.001), color.a);
}

void main() {
  vec2 pixel = at * size;
  night = isNight;
  float shadow = 0.0;
  for (int i = 0; i < PANES; i++) {
    if (float(i) >= paneCount) break;
    float under = box(pixel - paneBox[i].xy + vec2(0.0, 10.0 * ratio), paneBox[i].zw - 2.0 * ratio, paneLook[i].x);
    float one = pow(1.0 - smoothstep(-6.0 * ratio, 34.0 * ratio, under), 2.0) * mix(0.13, 0.40, night);
    shadow = max(shadow, one);
  }
  vec4 color = panes(pixel);
  vec4 words = wordsAt(pixel);
  color = lens(color, pixel, lensBox, lensLook, shadow, words);
  vec3 shown = encoded(clamp(color.rgb, 0.0, 1.0));
  shown = shown * (1.0 - words.a) + words.rgb;
  gl_FragColor = vec4(shown * color.a, color.a + shadow * (1.0 - color.a));
}
