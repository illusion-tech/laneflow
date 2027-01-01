// 液态玻璃：页面上每块玻璃都是一片透镜，边缘折射背后的街景，高光朝向太阳。
// PANES 由程序给出。
uniform sampler2D street;
uniform sampler2D frosted;
uniform vec2 size;
// 换主题前后是否为夜晚。
uniform vec2 nights;

uniform int paneCount;
// 中心与半宽、半高。
uniform vec4 paneBox[PANES];
// 圆角、透明度、着色程度与磨砂程度。
uniform vec4 paneLook[PANES];
uniform vec3 paneTint[PANES];
uniform vec3 paneNextTint[PANES];
uniform float paneNextAmount[PANES];

// 三片会移动的透镜：当前视角的标记、滑块与导航的当前页。外观依次为圆角、透明度、亮度与浮起的程度。
uniform vec4 lensBox[3];
uniform vec4 lensLook[3];
// 透镜浮起来时，它所在那一排的文字画在这里，位置单位为画面像素；宽度为 0 时由浏览器显示。
uniform sampler2D words;
uniform vec4 wordsBox;
// 滑块的轨道：左端、右端、高度与透明度。
uniform vec4 track;
uniform float trackFill;
varying vec2 at;

float turned;

vec3 behind(vec2 pixel, float frost) {
  vec2 place = pixel / size;
  return mix(texture2D(street, place).rgb, texture2D(frosted, place).rgb, frost);
}

vec3 pane(vec3 color, vec2 pixel, int i) {
  vec4 shape = paneBox[i];
  vec4 look = paneLook[i];
  vec2 point = pixel - shape.xy;
  float margin = 42.0 * ratio;
  if (look.y < 0.004 || abs(point.x) > shape.z + margin || abs(point.y) > shape.w + margin) return color;

  float distance_ = box(point, shape.zw, look.x);
  float under = box(point + vec2(0.0, 10.0 * ratio), shape.zw - 2.0 * ratio, look.x);
  float shadow = pow(1.0 - smoothstep(-6.0 * ratio, 34.0 * ratio, under), 2.0);
  color *= 1.0 - shadow * step(0.0, distance_) * mix(0.17, 0.45, night) * look.y;
  if (distance_ >= 1.0) return color;

  vec2 outward = slope(point, shape.zw, look.x);
  float depth = min(min(look.x, shape.w), 26.0 * ratio);
  float edge = clamp(1.0 + distance_ / depth, 0.0, 1.0);
  float bend = edge * edge * edge;
  vec2 to = -outward * bend * depth * 1.5;
  float frost = look.w * (1.0 - 0.55 * bend);
  vec3 glass = vec3(behind(pixel + to * 1.06, frost).r, behind(pixel + to, frost).g, behind(pixel + to * 0.94, frost).b);
  float amount = mix(look.z, paneNextAmount[i], turned);
  float solid = step(0.9, amount);
  vec3 tint = mix(paneTint[i], paneNextTint[i], turned);
  glass = mix(glass, tint, amount * (1.0 - mix(0.5, 0.05, solid) * bend));
  glass *= 1.0 + mix(0.03, 0.10, night) * (point.y / shape.w);
  glass = rim(glass, distance_, outward, mix(1.0, 0.5, solid));
  return mix(color, glass, (1.0 - smoothstep(-0.6, 0.6, distance_)) * look.y);
}

// 街景、各块玻璃与滑块轨道，不含会移动的小透镜。
vec3 layer(vec2 pixel) {
  vec3 color = behind(pixel, 0.0);
  for (int i = 0; i < PANES; i++) {
    if (i >= paneCount) break;
    color = pane(color, pixel, i);
  }
  if (track.w > 0.0) {
    float width = 2.0 * ratio;
    vec2 centre = vec2((track.x + track.y) * 0.5, track.z);
    float distance_ = box(pixel - centre, vec2((track.y - track.x) * 0.5, width), width);
    vec3 idle = mix(color * 0.78, color + 0.14, night);
    vec3 line = mix(idle, mix(vec3(0.004), vec3(0.88), night), step(pixel.x, trackFill));
    color = mix(color, line, (1.0 - smoothstep(-0.6, 0.6, distance_)) * track.w);
  }
  return color;
}

vec3 under(vec2 pixel) {
  return layer(pixel);
}

vec4 wordsAt(vec2 pixel) {
  vec2 place = (pixel - wordsBox.xy) / max(wordsBox.zw, 1.0);
  if (wordsBox.z < 1.0 || any(lessThan(place, vec2(0.0))) || any(greaterThan(place, vec2(1.0)))) return vec4(0.0);
  return texture2D(words, place);
}

void main() {
  vec2 pixel = at * size;
  turned = wave.w > 0.0 ? smoothstep(0.32, 0.68, passed(pixel)) : 0.0;
  night = mix(nights.x, nights.y, turned);
  vec4 color = vec4(layer(pixel), 1.0);
  vec4 text = wordsAt(pixel);
  float shade = 0.0;
  for (int i = 0; i < 3; i++) color = lens(color, pixel, lensBox[i], lensLook[i], shade, text);
  if (text.a > 0.0) color.rgb = decoded(encoded(max(color.rgb, 0.0)) * (1.0 - text.a) + text.rgb);
  gl_FragColor = color;
  #include <colorspace_fragment>
}
