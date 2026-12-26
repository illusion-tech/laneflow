varying vec2 vPoint;
varying float vPower;

void main() {
  float square = dot(vPoint, vPoint);
  float fade = max(0.0, 1.0 - square);
  float light = exp(-square * 70.0) * 3.0 + exp(-square * 12.0) * 0.42 + 0.10 * fade;
  gl_FragColor = vec4(vec3(1.0, 0.70, 0.40) * vPower * light * fade, 0.0);
}
