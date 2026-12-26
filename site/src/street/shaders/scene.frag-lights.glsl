// 接在 three.js 的 lights_fragment_end 之后，只在 LIT 的材质中使用：路灯、车灯，以及楼里的灯。
if (cityNight > 0.5) {
  vec3 worldNormal = inverseTransformDirection(normal, viewMatrix);

  if (cityLamps > 0.01) {
    IncidentLight lamp;
    lamp.visible = true;
    #define LAMP(X, Z, POWER) { \
      vec3 towards; \
      float light = lampLight(vec3(X, LAMP_HEIGHT, Z), vPlace, towards); \
      if (light > 0.0) light *= standing(vec2(X, Z)); \
      if (light > 0.0) { \
        lamp.color = LAMP_COLOR * light * POWER * cityLamps; \
        lamp.direction = normalize((viewMatrix * vec4(towards, 0.0)).xyz); \
        RE_Direct(lamp, geometryPosition, geometryNormal, geometryViewDir, geometryClearcoatNormal, material, reflectedLight); \
      } \
    }
    // 只算离这一点最近的几盏，排列见 layout.ts。
    float firstMain = floor((vPlace.x - LAMP_MAIN_START) / LAMP_STEP);
    float firstSide = floor((abs(vPlace.z) - LAMP_SIDE_START) / LAMP_STEP);
    float half_ = vPlace.z < 0.0 ? -1.0 : 1.0;
    for (int i = 0; i < 2; i++) {
      float x = LAMP_MAIN_START + LAMP_STEP * (firstMain + float(i));
      if (abs(x) > LAMP_MAIN_GAP && x > LAMP_MAIN_START - 1.0 && x < LAMP_MAIN_END) {
        LAMP(x, LAMP_MAIN_OFFSET, 330.0)
        LAMP(x, -LAMP_MAIN_OFFSET, 330.0)
      }
      float n = firstSide + float(i);
      if (n > -0.5 && n < LAMP_SIDE_COUNT - 0.5) {
        LAMP((mod(n, 2.0) < 0.5 ? 1.0 : -1.0) * half_ * LAMP_SIDE_OFFSET, half_ * (LAMP_SIDE_START + LAMP_STEP * n), 330.0)
      }
    }
    for (int i = 0; i < 4; i++) {
      LAMP(LAMP_MAST_X * (i < 2 ? -1.0 : 1.0), LAMP_MAST_Z * (i == 0 || i == 2 ? -1.0 : 1.0), 215.0)
    }
    #undef LAMP
  }

  // 近光灯照得低：竖直的面比路面受光多，截光线以上没有光。
  float upright = 1.0 - abs(worldNormal.y);
  float onRoad = smoothstep(0.7, 0.3, vPlace.y);
  float onWall = 1.5 * smoothstep(1.6, 0.5, vPlace.y);
  vec3 beam = carLight(vPlace.xz + worldNormal.xz * 0.8) * mix(onRoad, onWall, upright) * step(-0.35, worldNormal.y);
  beam /= 1.0 + 0.45 * upright * max(beam.r, beam.b);
  reflectedLight.directDiffuse += beam * diffuseColor.rgb * (1.0 - metalnessFactor);
  reflectedLight.directSpecular += beam * 0.05 * upright;

  #if defined(BUILDING) && defined(ROOMS)
  // 玻璃后面是一格格房间：把视线射进与窗同宽的盒子，看它落在顶灯、地面、后墙、柜子还是百叶窗上。
  if (abs(worldNormal.y) < 0.5) {
    Building b = building();
    // 45° 的面归入其中一侧，不随误差摇摆。
    float side = abs(worldNormal.x) > abs(worldNormal.z) * 1.01 ? 1.0 : 0.0;
    float face = side * 2.0 + (side < 0.5 ? step(0.0, worldNormal.z) : step(0.0, worldNormal.x));
    vec3 view = normalize(vPlace - cameraPosition);
    vec2 cell;
    vec2 place;
    float width = bay(b, vWall, side, cell, place);
    float depth = cell.y < 0.5 ? 7.0 : 4.6;
    vec3 ray = vec3(side < 0.5 ? view.x : view.z, view.y, abs(side < 0.5 ? view.z : view.x) + 1e-3);
    vec3 from = vec3(clamp(place.x, 0.0, width), clamp(place.y, 0.0, 2.8), 0.0);
    vec2 turn;
    bool isCorner = isCornerRoom(b, vWall.xz, turn);
    if (isCorner) {
      // 从转角的两面玻璃向里量，绕过圆角时连续。
      face = cornerFace(turn);
      cell.x = 0.0;
      width = depth;
      ray.xz = -view.xz * turn;
      from.xz = max(b.halfSize - 0.9 - abs(vWall.xz - vCentre), 0.0);
    }
    vec3 far = vec3(width, 2.8, depth);
    ray += vec3(lessThan(abs(ray), vec3(1e-4))) * 1e-4;
    vec3 reach = (mix(vec3(0.0), far, step(0.0, ray)) - from) / ray;
    float nearest = min(reach.x, min(reach.y, reach.z));
    vec3 hit = from + ray * nearest;
    float detail = smoothstep(150.0, 50.0, length(vPlace - cameraPosition));
    float odd = dice(vec2(cell.x * 5.1 + face, cell.y * 3.3 + b.seed * 2.0));

    float glow;
    if (nearest == reach.y && ray.y > 0.0) {
      float across = smoothstep(0.16, 0.12, abs(fract(hit.x / width * 2.0) - 0.5));
      float along = smoothstep(0.30, 0.26, abs(fract(hit.z / 2.3) - 0.5));
      glow = 0.62 + detail * 2.4 * across * along;
    } else if (nearest == reach.y) {
      glow = 0.16 + 0.10 * hit.z / far.z;
    } else if (isCorner) {
      glow = 0.62 - 0.24 * smoothstep(2.8, 0.4, hit.y);
    } else if (nearest == reach.z) {
      float unit = floor(hit.x / width * 3.0);
      float height = 1.0 + 1.1 * step(0.5, dice(vec2(unit, odd * 90.0)));
      float shelf = step(hit.y, height) * step(0.35, dice(vec2(unit + 7.0, odd * 50.0)));
      glow = (0.62 - 0.24 * smoothstep(2.8, 0.4, hit.y)) * (1.0 - 0.55 * shelf);
    } else {
      glow = 0.5 - 0.16 * smoothstep(0.0, 5.0, hit.z);
    }
    float blind = cell.y < 0.5 ? 0.0 : step(0.62, odd) * (0.4 + 2.2 * fract(odd * 7.3));
    if (place.y > 2.8 - blind) glow = 0.40 + 0.05 * detail * sin(place.y * 62.8);

    float facing = clamp(-dot(view, worldNormal), 0.0, 1.0);
    float through = 1.0 - pow(1.0 - facing, 4.0);
    vec3 sky = vec3(0.006, 0.008, 0.012) * (1.0 + 2.0 * smoothstep(-0.1, 0.5, reflect(view, worldNormal).y));
    totalEmissiveRadiance += (roomLight(b, face, cell.x, cell.y) * glow * 1.15 + sky) * through * cityLamps;
  }
  #elif defined(BUILDING)
  // 窗框受到旁边窗户的光；有的楼从下向上打亮外墙，有的在屋檐下有一道灯带。
  {
    Building b = building();
    vec2 outside = abs(vWall.xz - vCentre) - b.halfSize;
    float side = outside.x > outside.y ? 1.0 : 0.0;
    float face = side * 2.0 + (side < 0.5 ? step(vCentre.y, vWall.z) : step(vCentre.x, vWall.x));
    float roof = PLINTH + b.storeys * STOREY;
    float radius = b.style == SLAB ? b.inset - 1.0 : 0.0;
    float recess = clamp(-edgeOf(vWall.xz, vec4(vCentre, b.halfSize), radius) / 0.9, 0.0, 1.0);
    if (vWall.y < roof + 0.2) {
      vec2 cell;
      vec2 place;
      bay(b, vWall - vec3(0.0, worldNormal.y * 0.5, 0.0), side, cell, place);
      vec2 turn;
      if (isCornerRoom(b, vWall.xz, turn)) {
        face = cornerFace(turn);
        cell.x = 0.0;
      }
      vec3 light = roomLight(b, face, cell.x, cell.y);
      float edge = max(abs(side < 0.5 ? worldNormal.x : worldNormal.z), abs(worldNormal.y));
      totalEmissiveRadiance += diffuseColor.rgb * light * (edge * (0.15 + 0.85 * recess) * 0.55 + 0.03) * cityLamps;
      if (b.style == FIN) {
        float wash = exp(-max(vWall.y - 0.4, 0.0) / 7.5) * smoothstep(0.2, 1.4, vWall.y);
        totalEmissiveRadiance += diffuseColor.rgb * vec3(1.0, 0.74, 0.46) * 1.5 * wash *
          (1.0 - abs(worldNormal.y)) * (1.0 - 0.6 * recess) * cityLamps;
      }
    }
    if (b.style != GRID && b.style != FIN && b.storeys > 3.5) {
      float width = 0.05 + max(0.06, fwidth(vWall.y) * 1.2);
      float line = 1.0 - smoothstep(0.05, width, abs(vWall.y - roof + 0.42));
      totalEmissiveRadiance += vec3(1.0, 0.78, 0.52) * line * (1.0 - abs(worldNormal.y)) * step(recess, 0.3) * 1.6 * cityLamps;
    }
  }
  #endif
}
