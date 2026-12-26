// 车辆：车轮按行驶的距离滚动、按转向角偏转。
attribute float part;
// 滚动角、转向角与刹车灯的亮度。
attribute vec3 motion;
uniform vec3 wheelHubs[4];
varying float vPart;
varying float vBrake;

vec3 turnWheel(vec3 value, bool isPoint) {
  int wheel = int(part + 0.5) / 8;
  if (wheel == 0) return value;
  vec3 hub = isPoint ? wheelHubs[wheel - 1] : vec3(0.0);
  value -= hub;
  float c = cos(motion.x);
  float s = -sin(motion.x);
  value.xy = vec2(c * value.x - s * value.y, s * value.x + c * value.y);
  if (wheel < 3) {
    c = cos(motion.y);
    s = sin(motion.y);
    value.xz = vec2(c * value.x - s * value.z, s * value.x + c * value.z);
  }
  return value + hub;
}
