// 接在 three.js 的 begin_vertex 之后、街景共用的部分之前。
transformed = turnWheel(transformed, true);
vPart = mod(part + 0.5, 8.0);
vBrake = motion.z;
