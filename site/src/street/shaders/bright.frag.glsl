// 比屏幕能显示的还亮的部分，用来画夜间灯光的光晕。四个采样按亮度加权，单个亮点不会闪烁。
uniform sampler2D source;
uniform vec2 pixel;
varying vec2 at;

void main() {
  vec3 color = vec3(0.0);
  float total = 0.0;
  for (int i = 0; i < 4; i++) {
    vec2 offset = (vec2(i % 2, i / 2) - 0.5) * 2.0 * pixel;
    vec3 texel = min(texture2D(source, at + offset).rgb, 9.0);
    float peak = max(texel.r, max(texel.g, texel.b));
    float weight = 1.0 / (1.0 + peak);
    color += texel * smoothstep(0.95, 2.4, peak) * weight;
    total += weight;
  }
  gl_FragColor = vec4(color / total, 1.0);
}
