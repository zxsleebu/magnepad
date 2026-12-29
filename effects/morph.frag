// Morph, as on the iPad: over a window with targets the pointer is a circle that flows into the
// target it enters and back out of it, sliding over to the next one; the highlight leans towards
// the true pointer so that it's clear where in the target it is. Entering, it swells past the
// target and settles, staying the pointer's grey a moment longer before it fades to the
// highlight. A drop of the circle stays behind as a small dot where the true pointer is. The
// highlight's grey goes darker on light backgrounds and lighter on dark ones, while the circle
// keeps `tone`: in the open niri draws it as the cursor (see its effect module), which can't
// look at what's under it. The highlight's corners follow the button's own, a pill around a
// pill; pressing a button pushes the highlight in a little. The text cursor stays as it is,
// with only the highlight under it.
//
//@ draws-pointer
//@ reads-screen
//@ margin 24
//@ param size 18 10 32 1 | Размер кружка | Диаметр курсора-кружка, px
//@ param pointer_opacity 0.5 0.1 1 0.01 | Кружок: непрозрачность |
//@ param outline 0.5 0 1 0.05 | Кружок: обводка | Светлая или тёмная кайма, чтобы кружок был виден на любом фоне
//@ param fill 0.16 0.02 0.6 0.01 | Подложка: непрозрачность |
//@ param auto_tone 1 0 1 1 | Тон по фону | 1 — на светлом фоне подложка темнее фона, на тёмном светлее; 0 — всегда «Тон»
//@ param tone 0.5 0 1 0.05 | Тон | Серый кружка-курсора, а когда «Тон по фону» выключен, и подложки: 0 — чёрный, 1 — белый
//@ param pad 6 0 24 0.5 | Отступ | На сколько подложка шире цели, px
//@ param radius 8 0 24 1 | Скругление | Радиус углов подложки, px
//@ param match_shape 1 0 1 1 | Скругление по кнопке | 1 — подложка повторяет скругление самой кнопки (у плоских иконок без своего фона — «Скругление»); 0 — всегда «Скругление»
//@ param parallax 3 0 10 0.5 | Параллакс | На сколько подложка сдвигается вслед за курсором, px
//@ param swell 1.2 0 3 0.1 | Раздувание при входе | Насколько плашка раздувается, перелетая цель при входе
//@ param dot_size 3 0.5 12 0.25 | Точка: размер | Радиус точки, которая показывает настоящий курсор внутри подложки, px; видна, только когда курсор перетёк в подложку
//@ param dot_opacity 0.45 0 1 0.05 | Точка: непрозрачность | 0 — точки нет
//@ param inside_stiffness 300 50 1500 10 | Пружина морфинга | Больше — быстрее перетекает
//@ param inside_damping 0.5 0.2 1.2 0.02 | Затухание морфинга | Меньше — сильнее пружинит
//@ param rect_stiffness 650 50 2000 10 | Пружина переезда | Как быстро подложка переезжает к соседней цели
//@ param press 0.06 0 0.2 0.01 | Нажатие: сжатие | На сколько сжимается подложка или кружок при нажатии: 0.06 — на 6%, но не больше 3 px
//@ param press_dim 0.1 0 0.4 0.01 | Нажатие: затемнение | На сколько гуще становится подложка при нажатии
//@ param press_stiffness 1200 200 3000 50 | Пружина нажатия | Больше — резче отклик на нажатие
//@ param press_damping 0.55 0.2 1.2 0.02 | Затухание нажатия | Меньше — сильнее пружинит при отпускании

float box(vec2 p, vec2 center, vec2 half_size, float r) {
    r = min(r, min(half_size.x, half_size.y));
    vec2 q = abs(p - center) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float coverage(float d) {
    return clamp(0.5 - d * niri_scale, 0.0, 1.0);
}

float luma(vec3 c) {
    return dot(c, vec3(0.299, 0.587, 0.114));
}

void order(inout float a, inout float b) {
    float low = min(a, b);
    b = max(a, b);
    a = low;
}

// How light the background under a shape at c of half size h is: the median of 8 points on a
// ring just inside its edge, around the target's label rather than on it. A median, so that
// something dark under one side only (the window's edge next to a sidebar's rows, which a
// shape swelling past its target reaches) doesn't make the background look mid-grey, which
// would flip the shape's grey to the background's own and hide it.
float lightness_under(vec2 c, vec2 h) {
    vec2 o = max(h - vec2(2.0), vec2(0.0));
    float v0 = luma(screen(c + vec2(-o.x, -o.y)).rgb);
    float v1 = luma(screen(c + vec2(0.0, -o.y)).rgb);
    float v2 = luma(screen(c + vec2(o.x, -o.y)).rgb);
    float v3 = luma(screen(c + vec2(o.x, 0.0)).rgb);
    float v4 = luma(screen(c + vec2(o.x, o.y)).rgb);
    float v5 = luma(screen(c + vec2(0.0, o.y)).rgb);
    float v6 = luma(screen(c + vec2(-o.x, o.y)).rgb);
    float v7 = luma(screen(c + vec2(-o.x, 0.0)).rgb);
    // The 4th and 5th smallest, which every pixel needs: the optimal sorting network for 8
    // values, without the comparisons that only order the rest. The last ones keep just the
    // side the middle pair is on, and the pair itself needn't be in order to be added up.
    order(v0, v2); order(v1, v3); order(v4, v6); order(v5, v7);
    order(v0, v4); order(v1, v5); order(v2, v6); order(v3, v7);
    v1 = max(v0, v1); order(v2, v3); order(v4, v5); v6 = min(v6, v7);
    v4 = max(v2, v4); v3 = min(v3, v5);
    v4 = max(v1, v4); v3 = min(v3, v6);
    return (v3 + v4) * 0.5;
}

// The shape's grey: as set, or with auto_tone half way from the background to black on a light
// one and to white on a dark one, so that it shows as well on either.
float tone_for(float light) {
    float auto_t = mix(min(light + 0.5, 1.0), max(light - 0.5, 0.0), smoothstep(0.45, 0.55, light));
    return auto_tone > 0.5 ? auto_t : tone;
}

// The target's own corner radius, when it shows a shape of its own (a button's background
// differing from the window's): where the window's color turns into the button's along the
// diagonal from two opposite corners, found by halving, averaged. A rounded corner of radius r
// starts r(1 - 1/sqrt 2) from the corner along the diagonal. -1 when it has no shape.
float own_radius(vec2 tc, vec2 th, float threshold) {
    if (th.x < 4.0 || th.y < 4.0)
        return -1.0;
    vec3 inside = screen(tc + vec2(0.0, 3.0 - th.y)).rgb;
    vec3 outside = screen(tc + vec2(0.0, -3.0 - th.y)).rgb;
    if (distance(inside, outside) < threshold)
        return -1.0;
    float total = 0.0;
    for (int k = 0; k < 2; k++) {
        vec2 corner = k == 0 ? tc - th : tc + th;
        vec2 inward = k == 0 ? vec2(1.0) : vec2(-1.0);
        float lo = 0.0;
        float hi = min(min(th.x, th.y), 16.0);
        for (int i = 0; i < 5; i++) {
            float mid = (lo + hi) * 0.5;
            vec3 c = screen(corner + inward * (mid + 0.5)).rgb;
            if (distance(c, inside) < distance(c, outside))
                hi = mid;
            else
                lo = mid;
        }
        total += hi;
    }
    return min(total * 0.5 * 3.414, min(th.x, th.y));
}

// How far p is outside the drop that with_dot draws, on screen. The dot's rim is a pixel wide
// just outside it, so beyond that and half a pixel more nothing of it shows.
float off_drop(vec2 p, float mm, vec2 dc) {
    return length(p - dc) - mix(size * 0.5, dot_size, smoothstep(0.0, 1.0, mm));
}

// The true pointer as a small dot, since the target isn't always detected exactly. Not all of the
// pointer's circle flows into the highlight: a drop of it stays where the true pointer is, taking
// the circle's outline with it, and shrinks into the dot all the while the circle flows; inside
// the still grey shape it's that ring which shows the drop splitting off. As the grey fades, the
// drop turns into the dot, dark on light and light on dark, its ring now a faint rim of the
// other shade around it, so it shows on any background without standing out; on the way out it
// grows back into the circle, around `dc`. `under` is how opaque the shape already is here: where the drop and the shape overlap, the
// drop only adds what it has more of, so that the circle doesn't get darker where they coincide.
vec4 with_dot(vec4 color, vec2 p, float mm, float under, vec2 dc, float grey, float light) {
    if (mp_cursor < 0.5)
        return color;
    float s = smoothstep(0.0, 1.0, mm);
    // As the pointer's grey fades into the highlight.
    float late = mm * mm * mm;
    float r = length(p - dc);
    float dot_r = mix(size * 0.5, dot_size, s);
    vec3 ink = vec3(light > 0.5 ? 0.12 : 0.92);
    float a = coverage(r - dot_r) * mix(pointer_opacity, dot_opacity, late);
    float core = max(a - under, 0.0) / max(1.0 - under, 0.001);
    color = color * (1.0 - core) + vec4(mix(vec3(grey), ink, late) * core, core);
    // The circle's outline, just inside its edge, becomes the rim just outside the dot.
    float ring = coverage(abs(r - dot_r - mix(-0.5, 0.5, late)) - 0.5)
               * mix(outline * 0.6, dot_opacity * 0.4, late);
    vec3 ring_color = mix(vec3(grey > 0.5 ? 0.0 : 1.0), vec3(1.0) - ink, late);
    return color * (1.0 - ring) + vec4(ring_color * ring, ring);
}

vec4 effect(vec2 p) {
    float m = clamp(mp_inside, 0.0, 1.2);
    float mm = min(m, 1.0);
    bool own = mp_cursor > 0.5;
    // Overshoots past 1 on release, which makes the highlight bounce out a little.
    float pressed = clamp(mp_press, -0.3, 1.3);
    // Overshooting past the target swells the highlight, in proportion to its size, by at most
    // 12 px so that it stays within the margin.
    float grow = max(m - 1.0, 0.0) * swell;

    vec2 half_size = mp_rect.zw * 0.5 + pad;
    vec2 center = mp_rect.xy + mp_rect.zw * 0.5;
    vec2 lean = clamp((mp_pointer - center) / max(half_size, vec2(1.0)), -1.0, 1.0);
    center += lean * vec2(parallax, parallax * 0.75);

    float r0 = size * 0.5;
    vec4 t = mp_target.z > 0.0 ? mp_target : mp_rect;
    bool target = t.z > 0.0 && max(max(mp_visible, mp_inside), mp_pull) > 0.003;
    vec2 c = center;
    vec2 h = half_size;
    float alpha = fill * mm;
    if (own) {
        c = mix(mp_pointer, center, mm);
        h = mix(vec2(r0), half_size, mm);
        h += min(h * grow, vec2(12.0));
        // The pointer's grey lingers until the shape has nearly settled.
        alpha = mix(pointer_opacity, fill, mm * mm * mm);
    }
    h -= clamp(h * press, vec2(0.0), vec2(3.0)) * pressed;
    alpha = clamp(alpha + press_dim * max(pressed, 0.0) * mm, 0.0, 1.0);

    // Most of what is drawn over is far from the shape and the drop, and stays clear: tell before
    // looking at the screen. How round the corners are isn't known yet, but rounder ones only
    // make the shape smaller: it lies within the shape with the least round corners it can have
    // (the padding's or `radius`, whichever is less) and holds the pill of its size. A pixel of
    // slack keeps rounding errors out. A spring overshooting to a negative size leaves only the
    // sides to go by.
    float clear = 0.5 / niri_scale + 1.0;
    float least_r = own ? mix(r0, min(pad, radius), mm) : min(pad, radius);
    bool sized = min(h.x, h.y) >= 0.0;
    vec2 off = abs(p - c) - h;
    bool outside = (sized ? box(p, c, h, least_r) : max(off.x, off.y)) >= clear;
    bool deep = sized && box(p, c, h, max(h.x, h.y)) <= -1.0 - clear;
    if (outside && (mp_cursor < 0.5 || off_drop(p, mm, mp_pointer) >= 1.0 + clear))
        return vec4(0.0);

    // The highlight's corners: around the target's own ones, at the padding's distance. Once
    // nothing of it is shown, niri only captures the screen around the pointer, so the target
    // can't be looked at. Deep inside the shape, or outside it, it's all the same how round
    // they are.
    float shaped = match_shape > 0.5 && target && !outside && !deep
                   ? own_radius(t.xy + t.zw * 0.5, t.zw * 0.5, 0.06) : -1.0;
    float plate_r = shaped >= 0.0 ? shaped + pad : radius;
    float rr = own ? mix(r0, plate_r, mm) : plate_r;
    float d = box(p, c, h, rr);

    // The circle keeps `tone`, as niri draws it in the open; the highlight it flows into goes by
    // the background, which only matters once the flow has begun.
    float late = mm * mm * mm;
    float light = own && mm <= 0.0 ? 0.5 : lightness_under(c, h);
    float grey = own ? mix(tone, tone_for(light), late) : tone_for(light);
    float a = alpha * coverage(d);
    vec4 color = vec4(vec3(grey) * a, a);
    // The flowing shape's outline; while it's still the circle, the drop's ring is its outline.
    if (own) {
        float oa = outline * 0.6 * (1.0 - mm) * smoothstep(0.0, 0.25, mm)
                 * coverage(abs(d + 0.5) - 0.5);
        vec3 oc = vec3(grey > 0.5 ? 0.0 : 1.0);
        color = color * (1.0 - oa) + vec4(oc * oa, oa);
    }
    return with_dot(color, p, mm, a, mp_pointer, grey, light);
}
