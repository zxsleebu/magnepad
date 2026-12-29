// Morph with lift, as on the iPad: the pointer is a circle that flows into a highlight going
// under the target's icon or label, which grows a little and leans towards the true pointer.
// The target is redrawn from the screen: pixels that differ from its background are its icon or
// label and stay on top of the pointer's shape at every stage, circle or plate, as the iPad's
// pointer goes behind icons. The background is every color several samples along the target's
// edge agree on, inside and just outside it, so a stray icon, border or popup at a corner isn't
// taken for it, while the app's own hover background goes under the plate and so does the
// window's in the target's square corners around a rounded button. On a plain
// background that reads as a plate under the icon; on a picture it's a tint over the picture.
// A small dot shows where the true pointer is inside the plate. A lifted target casts a soft
// shadow and catches a little light on the side of the pointer; the plate's grey goes darker on
// light backgrounds and lighter on dark ones, while the circle keeps `tone`: in the open niri
// draws it as the cursor (see its effect module), which can't look at what's under it. The
// plate's corners follow the button's own, a pill around a pill. Pressing a button pushes the
// plate in a little.
//
//@ draws-pointer
//@ reads-screen
//@ margin 24
//@ param size 18 10 32 1 | Размер кружка | Диаметр курсора-кружка, px
//@ param pointer_opacity 0.5 0.1 1 0.01 | Кружок: непрозрачность |
//@ param outline 0.94 0 1 0.05 | Кружок: обводка | Светлая или тёмная кайма, чтобы кружок был виден на любом фоне
//@ param fill 0.16 0.02 0.6 0.01 | Подложка: непрозрачность |
//@ param auto_tone 1 0 1 1 | Тон по фону | 1 — на светлом фоне подложка темнее фона, на тёмном светлее; 0 — всегда «Тон»
//@ param tone 0.5 0 1 0.05 | Тон | Серый кружка-курсора, а когда «Тон по фону» выключен, и подложки: 0 — чёрный, 1 — белый
//@ param pad 4 0 24 0.5 | Отступ | На сколько подложка шире цели, px
//@ param radius 10 0 24 1 | Скругление | Радиус углов подложки, px
//@ param match_shape 1 0 1 1 | Скругление по кнопке | 1 — подложка повторяет скругление самой кнопки (у плоских иконок без своего фона — «Скругление»); 0 — всегда «Скругление»
//@ param parallax 5 0 10 0.5 | Параллакс подложки | На сколько подложка сдвигается вслед за курсором, px
//@ param lift 0.06 0 0.2 0.01 | Подъём | На сколько увеличивается иконка: 0.06 — на 6%, но не дальше отступа подложки
//@ param lean 2.5 0 10 0.5 | Наклон иконки | На сколько иконка сдвигается вслед за курсором, px
//@ param lift_full 80 20 300 5 | Подъём целиком до | Цели с длинной стороной до стольких px поднимаются полностью
//@ param lift_none 200 40 600 10 | Подъём без увеличения от | Цели длиннее стольких px не увеличиваются и не наклоняются: только подложка под ними, текст остаётся чётким
//@ param shine 0.1 0 0.4 0.01 | Блик | Насколько светлеет поднятая цель со стороны курсора
//@ param shadow 0.14 0 0.5 0.01 | Тень | Мягкая тень под поднятой целью
//@ param contrast 0.08 0.01 0.4 0.01 | Чувствительность к иконке | Насколько пиксель должен отличаться от фона, чтобы считаться иконкой
//@ param dot_size 4 0.5 12 0.25 | Точка: размер | Радиус точки, которая показывает настоящий курсор внутри подложки, px; видна, только когда курсор перетёк в подложку
//@ param dot_opacity 0.5 0 1 0.05 | Точка: непрозрачность | 0 — точки нет
//@ param swell 1.2 0 3 0.1 | Раздувание при входе | Насколько плашка раздувается, перелетая цель при входе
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

// The shape's grey. The circle keeps `tone`, as niri draws it in the open; the plate it flows
// into goes by the background under it, which only matters once the flow has begun.
float grey_of(bool own, float mm, vec2 c, vec2 h) {
    if (!own)
        return tone_for(lightness_under(c, h));
    if (mm <= 0.0)
        return tone;
    return mix(tone, tone_for(lightness_under(c, h)), mm * mm * mm);
}

// How far p is outside the drop that with_dot draws, on screen: half a pixel out, nothing of it
// or its outline shows.
float off_drop(vec2 p, float mm, vec2 dc) {
    return length(p - dc) - mix(size * 0.5, dot_size, smoothstep(0.0, 1.0, mm));
}

// The true pointer as a small dot, since the target isn't always detected exactly. Not all of the
// pointer's circle flows into the plate: a drop of it stays where the true pointer is, taking the
// circle's outline with it, and shrinks into the dot all the while the circle flows; inside the
// still grey shape it's that ring which shows the drop splitting off. As the grey fades, the drop
// turns into the dot, dark on light, light on dark, faint either way, and on the way out grows
// back into the circle, around `dc`. `under` is how much the shape already tints this pixel: where the drop and the shape overlap, the drop
// only adds what it has more of, so that the circle doesn't get darker where they coincide. Like
// the circle, the drop goes behind the target's icon (`ink_here`); the dot it ends as is on top.
vec4 with_dot(vec4 color, vec2 p, float mm, float under, float ink_here, vec2 dc, float grey) {
    if (mp_cursor < 0.5)
        return color;
    // Away from the drop nothing below changes the color, so the screen needn't be looked at.
    if (off_drop(p, mm, dc) >= 0.5 / niri_scale + 1.0)
        return color;
    float s = smoothstep(0.0, 1.0, mm);
    // As the pointer's grey fades into the plate.
    float late = mm * mm * mm;
    float r = length(p - dc);
    float dot_r = mix(size * 0.5, dot_size, s);
    float behind = 1.0 - ink_here * (1.0 - late);
    float light = luma(screen(mp_pointer).rgb);
    vec3 ink = mix(vec3(grey), vec3(light > 0.5 ? 0.12 : 0.92), late);
    float a = coverage(r - dot_r) * mix(pointer_opacity, dot_opacity, late);
    float core = max(a - under, 0.0) / max(1.0 - under, 0.001) * behind;
    color = color * (1.0 - core) + vec4(ink * core, core);
    float oa = outline * 0.6 * (1.0 - late) * coverage(abs(r - dot_r + 0.5) - 0.5) * behind;
    vec3 oc = vec3(grey > 0.5 ? 0.0 : 1.0);
    return color * (1.0 - oa) + vec4(oc * oa, oa);
}

// How far a pixel of the target is from its background, which may be more than one color: of
// 16 samples along its edge, 3 px inside and 3 px outside, every color that several of them
// agree on is background, such as the button's own color inside its rounded shape and the
// window's around it, which shows in the target's square corners. A color only inside samples
// agree on needs more of them, so that an icon or label close to the edge isn't taken for it;
// when nothing along the edge agrees (a busy picture), the color most samples agree on is.
// Only distances below `contrast` matter, so only the samples that close to the pixel are
// checked for agreement, the nearest first being enough once it's plainly background.
float background_distance(vec3 pixel, vec2 center, vec2 half_size) {
    vec2 inner = max(half_size - vec2(3.0), vec2(0.0));
    vec2 outer = half_size + vec2(3.0);
    vec2 dirs[8];
    dirs[0] = vec2(-1.0, -1.0); dirs[1] = vec2(0.0, -1.0); dirs[2] = vec2(1.0, -1.0);
    dirs[3] = vec2(1.0, 0.0); dirs[4] = vec2(1.0, 1.0); dirs[5] = vec2(0.0, 1.0);
    dirs[6] = vec2(-1.0, 1.0); dirs[7] = vec2(-1.0, 0.0);
    vec3 samples[16];
    for (int i = 0; i < 8; i++) {
        samples[i] = screen(center + dirs[i] * inner).rgb;
        samples[i + 8] = screen(center + dirs[i] * outer).rgb;
    }
    float agree = contrast * 0.5;
    float found = 1.0;
    for (int i = 0; i < 16; i++) {
        float d = distance(pixel, samples[i]);
        if (d >= contrast || d >= found)
            continue;
        float votes = 0.0;
        bool outside = false;
        for (int j = 0; j < 16; j++) {
            float close = step(distance(samples[i], samples[j]), agree);
            votes += close;
            outside = outside || (j >= 8 && close > 0.0);
        }
        if (votes >= (outside ? 3.0 : 4.0)) {
            found = d;
            if (d <= agree)
                break;
        }
    }
    if (found < 1.0)
        return found;
    // Not near any background color: the icon or label, unless there's no background color at
    // all. Usually an outside sample tells at once.
    for (int i = 15; i >= 0; i--) {
        float votes = 0.0;
        bool outside = false;
        for (int j = 0; j < 16; j++) {
            float close = step(distance(samples[i], samples[j]), agree);
            votes += close;
            outside = outside || (j >= 8 && close > 0.0);
        }
        if (votes >= (outside ? 3.0 : 4.0))
            return 1.0;
    }
    float best = -1.0;
    float best_distance = 1.0;
    for (int i = 0; i < 16; i++) {
        float votes = 0.0;
        for (int j = 0; j < 16; j++)
            votes += step(distance(samples[i], samples[j]), agree);
        if (votes > best) {
            best = votes;
            best_distance = distance(pixel, samples[i]);
        }
    }
    return best_distance;
}

vec4 effect(vec2 p) {
    float m = clamp(mp_inside, 0.0, 1.2);
    float mm = min(m, 1.0);
    bool own = mp_cursor > 0.5;
    // Overshoots past 1 on release, which makes the plate bounce out a little.
    float pressed = clamp(mp_press, -0.3, 1.3);

    vec2 half_size = mp_rect.zw * 0.5 + pad;
    vec2 center = mp_rect.xy + mp_rect.zw * 0.5;
    vec2 toward = clamp((mp_pointer - center) / max(half_size, vec2(1.0)), -1.0, 1.0);
    vec2 plate_center = center + toward * vec2(parallax, parallax * 0.75);

    // Leaving a target, niri forgets it at once while the shape still shrinks over it: keep
    // the icon on top using the rect the animation is still tied to. Once nothing of it is
    // shown, niri only captures the screen around the pointer, so the target's edge can't be
    // sampled and is left alone.
    vec4 t = mp_target.z > 0.0 ? mp_target : mp_rect;
    bool target = t.z > 0.0 && max(max(mp_visible, mp_inside), mp_pull) > 0.003;
    vec2 target_center = t.xy + t.zw * 0.5;
    vec2 target_half = t.zw * 0.5;
    float half_long = max(max(target_half.x, target_half.y), 1.0);
    // Only small targets rise fully (icons, toolbar buttons); from lift_full to lift_none it
    // fades, and wider ones (cards, rows, text fields) don't rise at all, as the iPad only
    // highlights large elements, and redrawing text grown blurs it. Under the text cursor
    // nothing rises. Pressing pushes it back down a little.
    float small = 1.0 - smoothstep(lift_full, max(lift_none, lift_full + 1.0), half_long * 2.0);
    float rise = target && own ? smoothstep(0.3, 1.0, mm) * small : 0.0;
    rise *= 1.0 - 0.6 * max(pressed, 0.0);

    // The shape: the pointer's circle flowing into the plate, swelling past it on the way in,
    // pushed in by a press.
    float r0 = size * 0.5;
    vec2 c = own ? mix(mp_pointer, plate_center, mm) : plate_center;
    vec2 h = own ? mix(vec2(r0), half_size, mm) : half_size;
    h += min(h * max(m - 1.0, 0.0) * swell, vec2(12.0));
    h -= clamp(h * press, vec2(0.0), vec2(3.0)) * pressed;

    // Most of what is drawn over is far from the shape, its shadow and the drop, and stays clear:
    // tell before looking at the screen. How round the corners are isn't known yet, but rounder
    // ones only make the shape smaller: it lies within the shape with the least round corners it
    // can have (the padding's or `radius`, whichever is less) and holds the pill of its size. A
    // pixel of slack keeps rounding errors out. A spring overshooting to a negative size leaves
    // only the sides to go by. The shadow fades out 8 px from its box.
    float clear = 0.5 / niri_scale + 1.0;
    float least_r = own ? mix(r0, min(pad, radius), mm) : min(pad, radius);
    bool sized = min(h.x, h.y) >= 0.0;
    vec2 off = abs(p - c) - h;
    bool outside = (sized ? box(p, c, h, least_r) : max(off.x, off.y)) >= clear;
    bool deep = sized && box(p, c, h, max(h.x, h.y)) <= -1.0 - clear;
    vec2 shade_off = abs(p - c - vec2(0.0, 2.0)) - h;
    float shade_d = sized ? box(p, c + vec2(0.0, 2.0), h, least_r) : max(shade_off.x, shade_off.y);
    bool unshaded = shadow == 0.0 || rise == 0.0 || shade_d >= 8.0 + 1.0;
    bool dotless = mp_cursor < 0.5 || off_drop(p, mm, mp_pointer) >= clear;
    if (outside && unshaded && dotless)
        return vec4(0.0);

    // The plate's corners: around the button's own ones, at the padding's distance. Deep inside
    // the shape, or outside it and its shadow, it's all the same how round they are.
    float shaped = match_shape > 0.5 && target && !deep && !(outside && unshaded)
                   ? own_radius(target_center, target_half, contrast) : -1.0;
    float plate_r = shaped >= 0.0 ? shaped + pad : radius;
    float rr = own ? mix(r0, plate_r, mm) : plate_r;
    float d = box(p, c, h, rr);
    float cov = coverage(d);

    // A soft shadow under a lifted target, a little below it.
    float sd = box(p, c + vec2(0.0, 2.0), h, rr);
    float sa = shadow * rise * (1.0 - smoothstep(-2.0, 8.0, sd));
    vec4 shade = vec4(0.0, 0.0, 0.0, sa);
    if (cov <= 0.0) {
        if (dotless)
            return shade;
        return with_dot(shade, p, mm, 0.0, 0.0, mp_pointer, grey_of(own, mm, c, h));
    }

    float grey = grey_of(own, mm, c, h);

    // The pointer's grey lingers until the shape has nearly settled; under the text cursor the
    // plate just fades in. A press makes it denser.
    float tint = own ? mix(pointer_opacity, fill, mm * mm * mm) : fill * mm;
    tint = clamp(tint + press_dim * max(pressed, 0.0) * mm, 0.0, 1.0);

    // Where the pixel comes from: the target grown around its center and leaning towards the
    // pointer, once the circle has become the plate. Growing and leaning stay within the
    // plate's padding, and leaning moves by whole pixels so that it doesn't blur.
    vec2 from = p;
    float ink = 0.0;
    if (target) {
        float room = max(pad - 1.0, 0.0);
        float grow_px = min(lift * half_long, room * 0.5);
        float lean_px = min(lean, room - grow_px);
        vec2 lean_toward = clamp((mp_pointer - target_center) / max(target_half, vec2(1.0)),
                                 -1.0, 1.0);
        vec2 shift = floor(lean_toward * lean_px * rise * niri_scale + 0.5) / niri_scale;
        from = target_center + (p - target_center - shift) / (1.0 + rise * grow_px / half_long);
    }
    vec3 pixel = screen(from).rgb;
    if (target && box(from, target_center, target_half, 0.0) <= 0.5) {
        // The target's icon and label stay on top of the shape.
        ink = smoothstep(contrast * 0.5, contrast,
                         background_distance(pixel, target_center, target_half));
    }
    vec3 color = mix(mix(pixel, vec3(grey), tint), pixel, ink);

    // Light catching the lifted target on the side of the pointer.
    vec2 spot = c + clamp((mp_pointer - c) / max(h, vec2(1.0)), -1.0, 1.0) * h * 0.6;
    float glow = 1.0 - smoothstep(0.0, max(h.x, h.y) * 1.4, length(p - spot));
    color = mix(color, vec3(1.0), shine * rise * glow);

    vec4 result = vec4(color * cov, cov) + shade * (1.0 - cov);

    // The flowing shape's outline; while it's still the circle, the drop's ring is its outline.
    if (own) {
        float oa = outline * 0.6 * (1.0 - mm) * smoothstep(0.0, 0.25, mm)
                 * coverage(abs(d + 0.5) - 0.5) * (1.0 - ink);
        vec3 oc = vec3(grey > 0.5 ? 0.0 : 1.0);
        result = result * (1.0 - oa) + vec4(oc * oa, oa);
    }
    return with_dot(result, p, mm, tint * cov, ink, mp_pointer, grey);
}
