#include <roughnessmap_fragment>
if (part == PAINT) roughnessFactor = 0.36;
else if (part == GLASS) roughnessFactor = 0.06;
else if (part == SEAM) roughnessFactor = 0.8;
else if (part != 0) roughnessFactor = 0.2;
