// 玻璃的外形与边缘的光。首屏的街景与其他页面的玻璃使用同一份。
// 每个 CSS 像素对应的画面像素。
uniform float ratio;
// 这一点是否为夜晚，由各处的 `main` 先行给出。
float night;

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

// 由各个着色器给出：透镜下面的玻璃，与这一点的文字（预乘不透明度，取值与屏幕相同）。
vec3 under(vec2 pixel);
vec4 wordsAt(vec2 pixel);

// 会移动的透镜。`look` 依次为圆角、不透明度、提亮的程度与浮起的程度。`color` 为它所在的颜色与覆盖的程度，
// 返回画上透镜之后的。`shade` 收下它落在底座之外的影子，`words` 收下要在它之外另画的文字。
vec4 lens(vec4 color, vec2 pixel, vec4 shape, vec4 look, inout float shade, inout vec4 words) {
  vec2 point = pixel - shape.xy;
  if (look.y < 0.004 || any(greaterThan(abs(point), shape.zw + 30.0 * ratio))) return color;
  float lift = look.w;
  float distance_ = box(point, shape.zw, look.x);
  // 贴在底座上时不超出底座，浮起来之后才可以。
  float inside = mix(color.a, 1.0, smoothstep(0.0, 0.2, lift)) * look.y;
  float below = box(point + vec2(0.0, mix(3.5, 7.0, lift) * ratio), shape.zw - ratio, look.x);
  float dark = pow(1.0 - smoothstep(-3.0 * ratio, mix(11.0, 20.0, lift) * ratio, below), 1.5);
  dark *= step(0.0, distance_) * mix(0.11, 0.26, night) * inside;
  color.rgb *= 1.0 - dark;
  shade = max(shade, dark);
  if (distance_ >= 1.0) return color;

  vec2 outward = slope(point, shape.zw, look.x);
  // 浮起来之后，中间留出更大的一片看清文字。
  float depth = min(look.x, shape.w) * mix(1.0, 0.7, lift);
  float edge = clamp(1.0 + distance_ / depth, 0.0, 1.0);
  float bend = edge * edge * edge;
  vec2 to = -outward * bend * depth * 1.1 - point * 0.2 * lift * (1.0 - bend);
  vec3 glass = vec3(under(pixel + to * 1.035).r, under(pixel + to).g, under(pixel + to * 0.965).b);
  glass = mix(glass, mix(vec3(1.0), vec3(0.34), night), look.z * (1.0 - 0.55 * bend) * (1.0 - 0.9 * lift));
  // 文字与当前一项同色。停下时不折射，与浏览器显示的重合。按屏幕的取值混合，笔画与浏览器画的一样粗细。
  vec2 away = to * smoothstep(0.0, 0.7, lift);
  vec3 word = vec3(wordsAt(pixel + away * 1.035).a, wordsAt(pixel + away).a, wordsAt(pixel + away * 0.965).a);
  word *= 1.0 - 0.75 * smoothstep(0.25, 0.9, bend);
  glass = decoded(mix(encoded(max(glass, 0.0)), vec3(mix(0.05, 0.95, night)), word));
  glass = mix(glass, rim(glass, distance_, outward, mix(0.8, 1.0, night)), mix(0.5, 1.0, lift));
  float cover = (1.0 - smoothstep(-0.6, 0.6, distance_)) * inside;
  words *= 1.0 - cover * smoothstep(0.0, 0.05, lift);
  return mix(color, vec4(glass, 1.0), cover);
}
