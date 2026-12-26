uniform float cityLamps;
varying vec4 vTone;

void main() {
  gl_FragColor = vec4(vTone.rgb * pow(vTone.a, 2.2) * 1.5 * cityLamps, 1.0);
}
