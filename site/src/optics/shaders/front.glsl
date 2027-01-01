// 深浅色之间的波前。wave：圆心、半径与宽度，单位为像素；边缘随 beat 轻微起伏。
uniform vec4 wave;
uniform float beat;

float frontRadius(vec2 offset) {
  float distance_ = length(offset);
  if (distance_ < 1.0) return wave.z;
  float angle = atan(offset.y, offset.x);
  float swell = 0.10 * sin(angle * 2.0 + beat) + 0.035 * sin(angle * 5.0 - beat * 1.6);
  return wave.z + wave.w * smoothstep(0.0, wave.w, distance_) * swell;
}

// 波前经过一点的进度：小于 0 是还没有到，大于 1 是已经离开。
float passed(vec2 pixel) {
  vec2 offset = pixel - wave.xy;
  return (frontRadius(offset) - length(offset)) / wave.w;
}
