// 把整个页面弯向波前，像光线经过有质量的物体。画面、玻璃与文字一起变形，不同颜色的光弯折的程度略有不同。
uniform sampler2D street;
// 换主题前后的页面文字。
uniform sampler2D wordsBefore;
uniform sampler2D wordsAfter;
// 数字仍在变化的那张标签：左半是换之前，右半是换之后。
uniform sampler2D label;
uniform vec4 labelBox;
uniform float labelAlpha;
uniform vec2 size;
uniform float pull;
uniform float reach;
varying vec2 at;

const int TAPS = 11;

vec3 encoded(vec3 color) {
  vec3 curve = 1.055 * pow(max(color, 1e-6), vec3(0.41666)) - 0.055;
  return mix(color * 12.92, curve, step(0.0031308, color));
}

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

// 向外移动一点，但不越过窗口边缘：靠近边缘的部分被拉伸。
vec2 displaced(vec2 pixel, vec2 by) {
  vec2 room = mix(pixel, size - pixel, step(0.0, by)) + 1e-3;
  return pixel + sign(by) * room * (1.0 - exp(-abs(by) / room));
}

void main() {
  vec2 pixel = at * size;
  vec2 offset = pixel - wave.xy;
  float distance_ = length(offset);
  vec2 outward = offset / max(distance_, 1.0);
  float gap = (distance_ - frontRadius(offset) + wave.w * 0.5) / reach;
  float strength = pull * 2.0 * gap / (1.0 + gap * gap) * smoothstep(0.0, reach * 0.9, distance_);
  float near = exp(-gap * gap * 0.4);
  float smear = abs(pull) * 0.07 * near;
  if (abs(strength) < 0.05 && smear < 0.05) {
    gl_FragColor = vec4(page(pixel), 1.0);
    return;
  }

  // 抖动把有限的采样数变成均匀的渐变。
  float grain = fract(52.9829 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
  vec3 sum = vec3(0.0);
  vec3 total = vec3(0.0);
  for (int i = 0; i < TAPS; i++) {
    float tap = (float(i) + grain) / 5.0 - 1.0;
    vec3 weight = max(vec3(0.0), 1.0 - abs(tap * 1.5 - vec3(-1.0, 0.0, 1.0))) + 0.04;
    float moved = strength * (1.0 + tap * (0.02 + 0.10 * near)) + smear * tap;
    sum += weight * page(displaced(pixel, outward * moved));
    total += weight;
  }
  gl_FragColor = vec4(sum / total, 1.0);
}
