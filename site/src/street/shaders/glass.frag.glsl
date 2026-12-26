// 液态玻璃：页面上每块玻璃都是一片透镜，边缘折射背后的街景，高光朝向太阳。
// PANES 由程序给出。
uniform sampler2D street;
uniform sampler2D frosted;
uniform vec2 size;
// 每个 CSS 像素对应的画面像素。
uniform float ratio;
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

// 两片会移动的小透镜：当前视角的标记与滑块。外观依次为圆角、透明度、亮度，最后一项未使用。
uniform vec4 lensBox[2];
uniform vec4 lensLook[2];
// 滑块的轨道：左端、右端、高度与透明度。
uniform vec4 track;
uniform float trackFill;
varying vec2 at;

float night;
float turned;

float box(vec2 point, vec2 half_, float radius) {
  vec2 q = abs(point) - half_ + radius;
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

vec2 slope(vec2 point, vec2 half_, float radius) {
  vec2 e = vec2(0.75, 0.0);
  float x = box(point + e.xy, half_, radius) - box(point - e.xy, half_, radius);
  float y = box(point + e.yx, half_, radius) - box(point - e.yx, half_, radius);
  return normalize(vec2(x, y) + 1e-5);
}

vec3 behind(vec2 pixel, float frost) {
  vec2 place = pixel / size;
  return mix(texture2D(street, place).rgb, texture2D(frosted, place).rgb, frost);
}

const vec2 SUN = vec2(-0.6, 0.8);

// 边缘的光：朝向太阳的亮线与对侧的反光，两者之间是一道淡淡的暗线。
vec3 rim(vec3 color, float distance_, vec2 outward, float power) {
  float facing = dot(outward, SUN);
  float line = smoothstep(-1.7 * ratio, -0.5 * ratio, distance_);
  float glow = smoothstep(-9.0 * ratio, 0.0, distance_);
  float shine = pow(max(facing, 0.0), 1.6) + 0.55 * pow(max(-facing, 0.0), 2.4);
  color *= 1.0 - (line * 0.16 + glow * 0.05) * (1.0 - shine) * mix(1.0, 0.4, night);
  return color + (line * mix(0.95, 0.62, night) + glow * mix(0.10, 0.05, night)) * shine * power;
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

vec3 lens(vec3 color, vec2 pixel, int i) {
  vec4 shape = lensBox[i];
  vec4 look = lensLook[i];
  vec2 point = pixel - shape.xy;
  if (look.y < 0.004 || abs(point.x) > shape.z * 1.8 || abs(point.y) > shape.w * 2.4) return color;

  float distance_ = box(point, shape.zw, look.x);
  float under = box(point + vec2(0.0, 3.5 * ratio), shape.zw - ratio, look.x);
  float shadow = 1.0 - smoothstep(-3.0 * ratio, 11.0 * ratio, under);
  color *= 1.0 - shadow * step(0.0, distance_) * mix(0.16, 0.3, night) * look.y;
  if (distance_ >= 1.0) return color;

  vec2 outward = slope(point, shape.zw, look.x);
  float depth = min(look.x, shape.w);
  float edge = clamp(1.0 + distance_ / depth, 0.0, 1.0);
  float bend = edge * edge * edge;
  vec2 to = -outward * bend * depth * 1.35 - point * 0.10 * (1.0 - bend);
  vec3 glass = vec3(layer(pixel + to * 1.08).r, layer(pixel + to).g, layer(pixel + to * 0.92).b);
  glass = mix(glass, mix(vec3(1.0), vec3(0.34), night), look.z * (1.0 - 0.55 * bend));
  glass = rim(glass, distance_, outward, 1.1);
  return mix(color, glass, (1.0 - smoothstep(-0.6, 0.6, distance_)) * look.y);
}

void main() {
  vec2 pixel = at * size;
  turned = wave.w > 0.0 ? smoothstep(0.32, 0.68, passed(pixel)) : 0.0;
  night = mix(nights.x, nights.y, turned);
  vec3 color = layer(pixel);
  color = lens(color, pixel, 0);
  color = lens(color, pixel, 1);
  gl_FragColor = vec4(color, 1.0);
  #include <colorspace_fragment>
}
