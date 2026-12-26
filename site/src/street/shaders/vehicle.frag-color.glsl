// 接在 three.js 的颜色计算处：车漆用这辆车自己的颜色，其余取自模型的颜色表。
int part = int(vPart);
if (part == PAINT) diffuseColor.rgb = vColor.rgb;
else if (part == TAIL_LAMP) diffuseColor.rgb = vec3(0.30, 0.012, 0.016);
else if (part == HEADLAMP) diffuseColor.rgb = vec3(0.75, 0.80, 0.82);
else if (part == INDICATOR) diffuseColor.rgb = vec3(0.55, 0.20, 0.03);
else if (part == SEAM) diffuseColor.rgb = mix(vColor.rgb * 0.42, vec3(0.02), 0.35);
else if (part == GLASS) diffuseColor.rgb = vec3(0.010, 0.013, 0.017);
