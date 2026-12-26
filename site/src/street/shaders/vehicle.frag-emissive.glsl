#include <emissivemap_fragment>
if (part == TAIL_LAMP) {
  totalEmissiveRadiance += vec3(1.0, 0.035, 0.02) * mix(0.12 + 0.9 * headlights, 2.6 + 3.4 * headlights, vBrake);
} else if (part == HEADLAMP) {
  totalEmissiveRadiance += vec3(1.0, 0.97, 0.9) * mix(0.12, 5.0, headlights);
}
