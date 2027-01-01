// 把整个画面弯向波前，像光线经过有质量的物体；不同颜色的光弯折的程度略有不同。
// 没有变形时一点的颜色由各处自己的 `page` 给出。
uniform float pull;
uniform float reach;

const int TAPS = 11;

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
