// Goo: a liquid bridge from the pointer to the target it's pulled to, thicker as the pull grows,
// spreading over the target once inside. Shows where the magnet pulls before getting there.
//
//@ around-pointer
//@ margin 40
//@ param fill 0.16 0.02 0.6 0.01 | Непрозрачность |
//@ param tone 0.5 0 1 0.05 | Тон | 0 — чёрный, 1 — белый; серый виден и на светлом, и на тёмном
//@ param drop 7 2 16 0.5 | Капля у курсора | Радиус капли под курсором, px
//@ param reach 44 8 80 1 | Дотягивание | Как далеко тянется мостик при полной тяге, px
//@ param pad 4 0 12 0.5 | Отступ | На сколько капля шире цели, px
//@ param radius 8 0 24 1 | Скругление | Радиус углов, px
//@ param rect_stiffness 650 50 2000 10 | Пружина переезда | Как быстро капля переезжает к соседней цели

float box(vec2 p, vec2 center, vec2 half_size, float r) {
    r = min(r, min(half_size.x, half_size.y));
    vec2 q = abs(p - center) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float coverage(float d) {
    return clamp(0.5 - d * niri_scale, 0.0, 1.0);
}

vec4 effect(vec2 p) {
    float s = clamp(max(mp_inside, mp_pull), 0.0, 1.0);
    if (s < 0.003)
        return vec4(0.0);
    vec2 center = mp_rect.xy + mp_rect.zw * 0.5;
    float target = box(p, center, mp_rect.zw * 0.5 + pad, radius);
    float blob = length(p - mp_pointer) - drop;
    // Smooth union: the closer and the stronger, the wider the bridge.
    float k = 8.0 + reach * s;
    float h = max(k - abs(target - blob), 0.0) / k;
    float d = min(target, blob) - h * h * k * 0.25;
    float a = fill * mix(0.55, 1.0, s) * min(s * 4.0, 1.0) * coverage(d);
    return vec4(vec3(tone) * a, a);
}
