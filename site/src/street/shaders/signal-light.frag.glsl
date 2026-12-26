varying vec2 vPoint;
varying vec3 vTone;

void main() {
  float power = max(0.0, 1.0 - dot(vPoint, vPoint));
  gl_FragColor = vec4(vTone * power * power * 0.9, 1.0);
}
