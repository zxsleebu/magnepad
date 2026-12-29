// Ring: a thin glowing outline around the target, sliding over to the next one. Covers nothing
// inside the target.
//
//@ margin 48
//@ param width 1.5 0.5 4 0.25 | Толщина | px
//@ param glow 8 0 20 1 | Свечение | Насколько далеко расходится свечение, px
//@ param glow_strength 0.5 0 1 0.05 | Сила свечения |
//@ param red 0.35 0 1 0.05 | Красный |
//@ param green 0.55 0 1 0.05 | Зелёный |
//@ param blue 1 0 1 0.05 | Синий |
//@ param pad 3 0 12 0.5 | Отступ | На сколько рамка шире цели, px
//@ param radius 8 0 24 1 | Скругление | Радиус углов, px
//@ param hint 0.35 0 1 0.05 | Подсказка тяги | Насколько видна рамка, пока курсор только тянется к цели
//@ param rect_stiffness 650 50 2000 10 | Пружина переезда | Как быстро рамка переезжает к соседней цели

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
    float d = box(p, center, mp_rect.zw * 0.5 + pad, radius);
    float line = coverage(abs(d) - width * 0.5);
    // Fades out well before the drawn area ends (the margin), so that its edge doesn't show.
    float reach = min(glow * 2.4, 46.0);
    float halo = d > 0.0 ? glow_strength * 0.6 * exp(-d / max(glow, 0.5)) : 0.0;
    halo *= 1.0 - smoothstep(reach * 0.6, reach, d);
    float a = (line + halo * (1.0 - line)) * show;
    return vec4(vec3(red, green, blue) * a, a);
}
