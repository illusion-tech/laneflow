varying vec2 vPoint;
varying vec4 vReach;

// 一盏近光灯：靠右一侧照得更远，光束被前车挡住的部分变暗。
float headlight(float side) {
  vec2 point = vPoint - vec2(-0.25, side * 0.66);
  if (point.x < 0.15) return 0.0;
  float slope = point.y / point.x;
  float range = mix(26.0, 38.0, smoothstep(-0.03, 0.10, slope));
  float beam = 0.42 * exp(-slope * slope * 6.0) + 1.1 * exp(-(slope - 0.015) * (slope - 0.015) * 90.0);
  beam *= smoothstep(0.2, 4.2, point.x) * pow(clamp(1.0 - point.x / range, 0.0, 1.0), 1.5);
  float gap = vReach.x + 0.25;
  if (point.x > gap) {
    float hit = side * 0.66 + slope * gap;
    float blocked = 1.0 - smoothstep(0.80, 1.15, abs(hit - vReach.y));
    beam *= 1.0 - blocked * smoothstep(0.0, 0.8, point.x - gap);
  }
  return beam;
}

void main() {
  vec3 color = vec3(1.0, 0.95, 0.86) * (headlight(-1.0) + headlight(1.0)) * 1.1;
  vec2 rear = vPoint + vec2(vReach.z + 0.5, 0.0);
  float behind = step(vPoint.x, 0.3 - vReach.z);
  float spread = exp(-(rear.x * rear.x * 0.32 + rear.y * rear.y * 0.42));
  color += vec3(1.0, 0.035, 0.015) * behind * spread * mix(0.14, 1.5, vReach.w);
  gl_FragColor = vec4(color, 1.0);
}
