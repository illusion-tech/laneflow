varying vec2 vPoint;
flat varying vec2 vBody;
flat varying vec4 vBlocker[4];
flat varying vec4 vBlocking;

const float HALF_CAR = 0.9;
// 灯具与路面反光合在一起的半宽。灯越宽，影子的边缘越柔和。
const float HALF_LAMP = 1.0;
// 影子里仍有路面与墙面反射过来的光。
const float DARKEST = 0.88;

// 一辆车挡住的光。point 是这一点相对灯的位置，slope 是它的横向与纵向距离之比；blocker 也相对灯。
// 灯有宽度，因此影子贴着车身时清晰，离得越远越淡。
float blockedBy(vec4 blocker, vec2 point, float slope) {
  float half_ = length(blocker.zw);
  vec2 along = blocker.zw / half_;
  vec2 across = vec2(-along.y, along.x) * HALF_CAR;
  // 从灯看去，车身占据的方向。
  vec4 x = max(blocker.x + vec4(blocker.z, blocker.z, -blocker.z, -blocker.z) + across.x * vec4(1.0, -1.0, 1.0, -1.0), 0.3);
  vec4 y = blocker.y + vec4(blocker.w, blocker.w, -blocker.w, -blocker.w) + across.y * vec4(1.0, -1.0, 1.0, -1.0);
  vec4 edges = y / x;
  float low = min(min(edges.x, edges.y), min(edges.z, edges.w));
  float high = max(max(edges.x, edges.y), max(edges.z, edges.w));

  // 光线在这个方向上到达车身的距离。
  vec2 ray = vec2(1.0, clamp(slope, mix(low, high, 0.02), mix(high, low, 0.02)));
  vec2 turned = vec2(dot(ray, along), ray.x * -along.y + ray.y * along.x);
  vec2 from = -vec2(dot(blocker.xy, along), blocker.x * -along.y + blocker.y * along.x);
  turned += vec2(lessThan(abs(turned), vec2(1e-4))) * 1e-4;
  vec2 entry = -from / turned - vec2(half_, HALF_CAR) / abs(turned);
  float reached = max(max(entry.x, entry.y), 0.3);
  if (point.x <= reached) return 0.0;

  float soft = max(HALF_LAMP * (1.0 / reached - 1.0 / point.x), 1e-3);
  float covered = (min(high, slope + soft) - max(low, slope - soft)) / (2.0 * soft);
  return smoothstep(0.0, 1.0, covered);
}

// 一盏近光灯：靠右一侧照得更远。
float headlight(float side) {
  vec2 lamp = vec2(-0.25, side * 0.66);
  vec2 point = vPoint - lamp;
  if (point.x < 0.15) return 0.0;
  float slope = point.y / point.x;
  float range = mix(26.0, 38.0, smoothstep(-0.03, 0.10, slope));
  float beam = 0.42 * exp(-slope * slope * 6.0) + 0.95 * exp(-(slope - 0.015) * (slope - 0.015) * 60.0);
  beam *= smoothstep(0.2, 4.2, point.x) * pow(clamp(1.0 - point.x / range, 0.0, 1.0), 1.5);
  if (beam < 1e-3) return 0.0;
  for (int i = 0; i < 4; i++) {
    float share = vBlocking[i] * DARKEST;
    if (share > 0.0) beam *= 1.0 - share * blockedBy(vBlocker[i] - vec4(lamp, 0.0, 0.0), point, slope);
  }
  return beam;
}

void main() {
  vec3 color = vec3(1.0, 0.95, 0.86) * (headlight(-1.0) + headlight(1.0)) * 1.1;
  vec2 rear = vPoint + vec2(vBody.x + 0.5, 0.0);
  float behind = step(vPoint.x, 0.3 - vBody.x);
  float spread = exp(-(rear.x * rear.x * 0.32 + rear.y * rear.y * 0.42));
  color += vec3(1.0, 0.035, 0.015) * behind * spread * mix(0.14, 1.5, vBody.y);
  gl_FragColor = vec4(color, 1.0);
}
