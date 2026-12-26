// 同一条街的深浅两幅画面，以波前为界，交界处是一段晚霞。
uniform sampler2D before;
uniform sampler2D after;
uniform vec2 size;
// 入夜为 1，天亮为 0。
uniform float dusk;
varying vec2 at;

// 从白天一侧到夜晚一侧的颜色。
vec3 sunset(float share) {
  vec3 color = mix(vec3(1.0, 0.80, 0.50), vec3(1.0, 0.36, 0.10), smoothstep(0.0, 0.26, share));
  color = mix(color, vec3(0.86, 0.10, 0.30), smoothstep(0.20, 0.48, share));
  color = mix(color, vec3(0.24, 0.10, 0.72), smoothstep(0.42, 0.70, share));
  return mix(color, vec3(0.03, 0.10, 0.38), smoothstep(0.66, 1.0, share));
}

void main() {
  float share = passed(at * size);
  vec3 color;
  if (share <= 0.3) color = texture2D(before, at).rgb;
  else if (share >= 0.7) color = texture2D(after, at).rgb;
  else color = mix(texture2D(before, at).rgb, texture2D(after, at).rgb, smoothstep(0.32, 0.68, share));

  if (share > 0.0 && share < 1.0) {
    vec3 glow = sunset(mix(1.0 - share, share, dusk));
    float light = dot(color, vec3(0.3, 0.6, 0.1));
    float strength = pow(sin(3.14159 * share), 1.35);
    color = mix(color, glow * (0.30 + 0.85 * light) + glow * glow * 0.22, strength * 0.86);
  }
  gl_FragColor = vec4(color, 1.0);
}
