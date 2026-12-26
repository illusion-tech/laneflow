#include <lights_physical_fragment>
material.clearcoat *= part == PAINT || part == GLASS ? 1.0 : part == SEAM ? 0.0 : 0.35;
