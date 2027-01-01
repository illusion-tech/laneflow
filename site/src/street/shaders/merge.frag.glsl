// 波浪经过之前与之后的两幅画面，以波前为界。
uniform sampler2D before;
uniform sampler2D after;
uniform vec2 size;
varying vec2 at;

void main() {
  float share = passed(at * size);
  vec3 color;
  if (share <= 0.3) color = texture2D(before, at).rgb;
  else if (share >= 0.7) color = texture2D(after, at).rgb;
  else color = mix(texture2D(before, at).rgb, texture2D(after, at).rgb, smoothstep(0.32, 0.68, share));
  gl_FragColor = vec4(lit(color, share), 1.0);
}
