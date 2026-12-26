varying vec2 vPoint;
varying vec3 vTone;

void main() {
  float square = dot(vPoint, vPoint);
  float fade = max(0.0, 1.0 - square);
  float light = exp(-square * 60.0) * 1.6 + exp(-square * 9.0) * 0.22 + 0.06 * fade;
  gl_FragColor = vec4(vTone * light * fade, 0.0);
}
