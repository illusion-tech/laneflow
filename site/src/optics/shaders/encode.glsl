// 由线性的亮度换算成屏幕使用的取值。
vec3 encoded(vec3 color) {
  vec3 curve = 1.055 * pow(max(color, 1e-6), vec3(0.41666)) - 0.055;
  return mix(color * 12.92, curve, step(0.0031308, color));
}

// 反过来，由屏幕的取值换算成线性的亮度。
vec3 decoded(vec3 color) {
  return mix(color / 12.92, pow(max((color + 0.055) / 1.055, 0.0), vec3(2.4)), step(0.04045, color));
}
