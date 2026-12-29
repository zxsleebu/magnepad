// Highlight: a soft rounded plate over the target the pointer is in, sliding over to the next
// one, and showing faintly while the pointer is only pulled towards a target.
//
//@ margin 8
//@ param fill 0.14 0.02 0.6 0.01 | Непрозрачность |
//@ param tone 0.5 0 1 0.05 | Тон | 0 — чёрный, 1 — белый; серый виден и на светлом, и на тёмном
//@ param pad 4 0 12 0.5 | Отступ | На сколько подложка шире цели, px
//@ param radius 8 0 24 1 | Скругление | Радиус углов, px
//@ param hint 0.35 0 1 0.05 | Подсказка тяги | Насколько видна подложка, пока курсор только тянется к цели
//@ param rect_stiffness 650 50 2000 10 | Пружина переезда | Как быстро подложка переезжает к соседней цели

float box(vec2 p, vec2 center, vec2 half_size, float r) {
    r = min(r, min(half_size.x, half_size.y));
    vec2 q = abs(p - center) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float coverage(float d) {
    return clamp(0.5 - d * niri_scale, 0.0, 1.0);
}

vec4 effect(vec2 p) {
    float show = max(clamp(mp_inside, 0.0, 1.0), hint * mp_pull);
    vec2 center = mp_rect.xy + mp_rect.zw * 0.5;
    float a = fill * show * coverage(box(p, center, mp_rect.zw * 0.5 + pad, radius));
    return vec4(vec3(tone) * a, a);
}
