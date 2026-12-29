//! The pointer magnet's motion model: how relative pointer motion is reshaped around target
//! rectangles (buttons, links) so that the pointer is easy to stop on them.
//!
//! The patched niri loads this as a shared library and calls [`magnepad_model_reshape`] for every
//! touchpad motion event over a window with targets, so the model can change without rebuilding
//! niri: `cargo build --release && magnetctl load target/release/libmagnepad_model.so`.
//!
//! Only the user's own motion is reshaped, so with no input the pointer never moves:
//!
//! - Friction: over a target, motion is multiplied by `factor`.
//! - Exit: within `exit_band` of a target's edge, motion out of it is multiplied by `exit_factor`
//!   once more, per axis, so that sliding along the edge stays free.
//! - Pull: near a target the pointer is heading for, motion loses its sideways part (`pull`) and
//!   the part into the target is sped up (`pull_gain`), never past the target's center.
//!
//! Which target the pointer is heading for comes from the direction of the last few motions, not
//! from which one is nearest: a target counts when the line of motion passes within `aim_width`
//! of it, the one closest to the line wins, and the current one keeps the pull unless another is
//! better by `switch_margin`. Heading out of a target towards another one, the friction and the
//! exit resistance let go, as on the iPad, where moving along a row of buttons is free.
//!
//! All of it fades out as the pointer speeds up, between `slow_speed` and `fast_speed`, so that a
//! fast move across a page full of links goes straight through and only aiming gets help.
//!
//! A gap of at most `bridge` between two neighbours belongs to the nearer one, so that along a
//! row of buttons the pointer is always in one of them, as on the iPad, rather than dropping out
//! in between. Big targets (cards, rows, text fields) are easy to hit anyway: from `big_from` to
//! `big_to` in size their friction and pull weaken to `big_strength`.
//!
//! Inertia: after a touchpad flick niri asks the model whether the pointer glides on and how
//! ([`magnepad_model_glide`], once, when the finger lifts), then where it is by every tick
//! ([`magnepad_model_glide_at`]). Here it slows down over three times `inertia_time` and lands
//! on a target near where it would stop and ahead of it (`inertia_snap`). niri does the rest: it
//! tells the lift, stops a glide on any input, keeps it on its output and checks what the model
//! says.
//! Its interface has its own version ([`GLIDE_ABI`]), so that a niri without it loads the model.
//!
//! The model must stay cheap and bounded: it runs inside the compositor on every motion event,
//! and only loops over the rects it is given (niri caps them at 4096). What it remembers between
//! events (the direction and the current target) is reset after a pause.

use std::cell::Cell;
use std::ffi::{c_char, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Version of the interface below. niri refuses a model with another one.
pub const ABI: u32 = 1;

/// Version of the inertia interface ([`magnepad_model_glide`], [`magnepad_model_glide_at`]). A
/// niri that knows another one, or none, doesn't glide with this model but still loads it.
pub const GLIDE_ABI: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec2 {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// One motion event, in window-local logical pixels.
#[repr(C)]
pub struct Input {
    pub local: Vec2,
    pub delta: Vec2,
    /// Smoothed pointer speed, logical pixels per second.
    pub speed: f64,
    pub rects: *const Rect,
    pub n_rects: usize,
    /// Values of the parameters in the order of [`magnepad_model_params`].
    pub params: *const f64,
    pub n_params: usize,
}

/// What to do with the motion, and what to draw with debug on. Indices are -1 for none.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    pub delta: Vec2,
    /// How much the magnet applies at this speed: 1 when aiming, 0 for fast moves.
    pub strength: f64,
    /// The target the pointer is in, and its area as the model sees it.
    pub inside: i64,
    pub inside_rect: Rect,
    /// The target pulling the pointer, its area, the area it pulls from, the point it pulls to
    /// and the strength of the pull, 0 to 1.
    pub pull: i64,
    pub pull_rect: Rect,
    pub pull_area: Rect,
    pub pull_point: Vec2,
    pub pull_strength: f64,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            delta: Vec2::default(),
            strength: 0.,
            inside: -1,
            inside_rect: Rect::default(),
            pull: -1,
            pull_rect: Rect::default(),
            pull_area: Rect::default(),
            pull_point: Vec2::default(),
            pull_strength: 0.,
        }
    }
}

/// The finger lifted after a flick, in the coordinates of the targets under the pointer (or any,
/// when there are none: the glide only moves the pointer by an offset).
#[repr(C)]
pub struct GlideInput {
    pub local: Vec2,
    /// Velocity of the motion just before the lift, logical pixels per second.
    pub velocity: Vec2,
    pub rects: *const Rect,
    pub n_rects: usize,
    pub params: *const f64,
    pub n_params: usize,
}

/// A glide as the model plans it, kept by niri and handed back on every tick. `on` is 0 for
/// none; `data` means something to the model only.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GlidePlan {
    pub on: u32,
    pub data: [f64; 8],
}

/// Where a glide has got to: the offset from where it started, and whether it's over (non-zero),
/// after which niri leaves the pointer at that offset.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GlideAt {
    pub offset: Vec2,
    pub done: u32,
}

/// A tunable parameter, shown by magnepad-tune as a slider.
#[repr(C)]
pub struct ParamSpec {
    pub name: *const c_char,
    pub label: *const c_char,
    pub help: *const c_char,
    pub group: *const c_char,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub default: f64,
}

// Only ever points at the static strings below.
unsafe impl Sync for ParamSpec {}

const fn spec(
    name: &'static CStr,
    label: &'static CStr,
    help: &'static CStr,
    group: &'static CStr,
    [min, max, step, default]: [f64; 4],
) -> ParamSpec {
    ParamSpec {
        name: name.as_ptr(),
        label: label.as_ptr(),
        help: help.as_ptr(),
        group: group.as_ptr(),
        min,
        max,
        step,
        default,
    }
}

const FRICTION: &CStr = c"Трение";
const PULL: &CStr = c"Притяжение";
const AIM: &CStr = c"Прицел";
const SPEED: &CStr = c"Скорость";
const SIZE: &CStr = c"Размер цели";
const INERTIA: &CStr = c"Инерция";

/// In the order of the fields of [`Params`]. New ones go at the end.
pub static PARAMS: [ParamSpec; 20] = [
    spec(c"factor", c"Скорость над целью",
        c"Доля обычной скорости: 0.5 — над целью курсор вдвое медленнее",
        FRICTION, [0.1, 1., 0.05, 0.8]),
    spec(c"exit_factor", c"Сопротивление на краю",
        c"У края цели курсор наружу идёт ещё медленнее: 0.5 — вдвое, 1 — край не держит. \
          Не держит, если курсор идёт к соседней цели",
        FRICTION, [0.1, 1., 0.05, 0.15]),
    spec(c"exit_band", c"Ширина края",
        c"Сколько пикселей у края цели держат курсор",
        FRICTION, [0., 40., 1., 5.]),
    spec(c"margin", c"Запас вокруг цели",
        c"Трение начинается за столько пикселей до края цели",
        FRICTION, [0., 20., 1., 2.]),
    spec(c"pull", c"Гашение бокового движения",
        c"Рядом с целью движение мимо неё гасится: 0 — не гасится, 1 — курсор идёт только к цели",
        PULL, [0., 1., 0.05, 0.6]),
    spec(c"pull_gain", c"Ускорение в цель",
        c"Движение в сторону цели ускоряется: 2 — вдвое быстрее, 1 — без ускорения",
        PULL, [1., 6., 0.1, 3.]),
    spec(c"pull_radius", c"Радиус притяжения",
        c"Притяжение начинается за столько пикселей от цели, ближе — сильнее",
        PULL, [0., 120., 2., 120.]),
    spec(c"pull_inset", c"Глубина притяжения",
        c"Широкая цель тянет не к центру, а на столько пикселей внутрь от края",
        PULL, [0., 40., 1., 40.]),
    spec(c"aim_width", c"Допуск прицела",
        c"Цель тянет, только если линия движения проходит не дальше стольких пикселей от неё",
        AIM, [2., 60., 1., 14.]),
    spec(c"switch_margin", c"Упорство цели",
        c"Другая цель перехватывает притяжение, только если она ближе к линии движения \
          на столько пикселей",
        AIM, [0., 40., 1., 8.]),
    spec(c"slow_speed", c"Полная сила до",
        c"Медленнее этого (px/с) магнит действует в полную силу",
        SPEED, [0., 4000., 50., 943.]),
    spec(c"fast_speed", c"Отключение после",
        c"Быстрее этого (px/с) магнит выключается, чтобы не мешать пролетать мимо",
        SPEED, [100., 6000., 50., 2000.]),
    spec(c"bridge", c"Сплошной ряд",
        c"Промежуток между соседними целями до стольких пикселей принадлежит ближайшей из них: \
          вдоль ряда кнопок курсор не выпадает между ними. 0 — промежутки свободны",
        AIM, [0., 80., 1., 24.]),
    spec(c"big_from", c"Большие цели от",
        c"Цели крупнее этого держат и тянут слабее: по ним и так легко попасть. Размер — \
          корень из площади, px: у кнопки 160×40 он 80",
        SIZE, [20., 400., 5., 80.]),
    spec(c"big_to", c"Совсем большие от",
        c"Начиная с этого размера магнит у цели ослаблен полностью",
        SIZE, [40., 800., 10., 250.]),
    spec(c"big_strength", c"Сила у больших целей",
        c"Сколько магнита остаётся у самых больших целей: 0 — ничего, 1 — как у маленьких",
        SIZE, [0., 1., 0.05, 0.35]),
    spec(c"inertia", c"Инерция",
        c"После быстрого движения курсор ещё немного летит сам, замедляясь, и садится на цель \
          рядом с местом остановки, как на iPad. Любое касание его останавливает",
        INERTIA, [0., 1., 1., 1.]),
    spec(c"inertia_time", c"Длина полёта",
        c"Сколько курсор летит по инерции, с: пролетает скорость × столько",
        INERTIA, [0.05, 0.6, 0.01, 0.08]),
    spec(c"inertia_from", c"Полёт быстрее",
        c"Курсор летит по инерции, только если палец оторвался на скорости больше этой, px/с",
        INERTIA, [200., 4000., 50., 700.]),
    spec(c"inertia_snap", c"Посадка на цель",
        c"Курсор садится на цель, если она не дальше стольких пикселей от места остановки и \
          лежит по ходу движения. 0 — не садится",
        INERTIA, [0., 150., 2., 48.]),
];

#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub factor: f64,
    pub exit_factor: f64,
    pub exit_band: f64,
    pub margin: f64,
    pub pull: f64,
    pub pull_gain: f64,
    pub pull_radius: f64,
    pub pull_inset: f64,
    pub aim_width: f64,
    pub switch_margin: f64,
    pub slow_speed: f64,
    pub fast_speed: f64,
    pub bridge: f64,
    pub big_from: f64,
    pub big_to: f64,
    pub big_strength: f64,
    pub inertia: f64,
    pub inertia_time: f64,
    pub inertia_from: f64,
    pub inertia_snap: f64,
}

impl Params {
    /// From values in the order of [`PARAMS`]; missing or out of range ones get their default
    /// or are clamped.
    pub fn from_values(values: &[f64]) -> Self {
        let v = |i: usize| {
            let s = &PARAMS[i];
            match values.get(i) {
                Some(v) if v.is_finite() => v.clamp(s.min, s.max),
                _ => s.default,
            }
        };
        Self {
            factor: v(0),
            exit_factor: v(1),
            exit_band: v(2),
            margin: v(3),
            pull: v(4),
            pull_gain: v(5),
            pull_radius: v(6),
            pull_inset: v(7),
            aim_width: v(8),
            switch_margin: v(9),
            slow_speed: v(10),
            fast_speed: v(11),
            bridge: v(12),
            big_from: v(13),
            big_to: v(14),
            big_strength: v(15),
            inertia: v(16),
            inertia_time: v(17),
            inertia_from: v(18),
            inertia_snap: v(19),
        }
    }
}

impl Default for Params {
    fn default() -> Self {
        Self::from_values(&[])
    }
}

impl Params {
    /// How much of the magnet a target of this size gets: 1 up to `big_from`, `big_strength`
    /// from `big_to`, smoothly in between.
    fn weight(&self, r: &Rect) -> f64 {
        let size = (r.w * r.h).max(0.).sqrt();
        let t = if self.big_to > self.big_from {
            ((size - self.big_from) / (self.big_to - self.big_from)).clamp(0., 1.)
        } else {
            f64::from(size >= self.big_from)
        };
        1. - (1. - self.big_strength) * t * t * (3. - 2. * t)
    }
}

/// The target `local` is in: its index, its rect grown by the margin, and whether `local` is in
/// the gap beside it rather than in it. In a gap of at most `bridge` between two neighbours (the
/// distances to both add up to it), it's the nearer one. niri's effect does the same.
fn owner(p: &Params, rects: &[Rect], local: Vec2) -> Option<(usize, Rect, bool)> {
    let mut nearest: Option<(f64, usize, Rect)> = None;
    let mut second = f64::INFINITY;
    for (i, r) in rects.iter().enumerate() {
        let r = r.grow(p.margin);
        // Further than the bridge, it's neither the one `local` is in nor either of the two
        // around a gap it's in, whose distances add up to at most the bridge.
        if r.beyond(local, p.bridge.max(0.)) {
            continue;
        }
        if r.contains(local) {
            return Some((i, r, false));
        }
        let d = r.distance(local);
        match nearest {
            Some((n, ..)) if d >= n => second = second.min(d),
            _ => {
                second = second.min(nearest.map_or(f64::INFINITY, |(n, ..)| n));
                nearest = Some((d, i, r));
            }
        }
    }
    let (d, i, r) = nearest?;
    (d + second <= p.bridge).then_some((i, r, true))
}

impl Vec2 {
    fn len(self) -> f64 {
        self.x.hypot(self.y)
    }
    fn scale(self, k: f64) -> Self {
        Self { x: self.x * k, y: self.y * k }
    }
    fn add(self, o: Self) -> Self {
        Self { x: self.x + o.x, y: self.y + o.y }
    }
    fn sub(self, o: Self) -> Self {
        Self { x: self.x - o.x, y: self.y - o.y }
    }
    fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y
    }
    fn unit(self) -> Option<Self> {
        let len = self.len();
        (len > 1e-9).then(|| self.scale(1. / len))
    }
}

impl Rect {
    fn grow(&self, m: f64) -> Self {
        Self { x: self.x - m, y: self.y - m, w: self.w + 2. * m, h: self.h + 2. * m }
    }
    fn contains(&self, p: Vec2) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }
    /// How far `p` is outside it along each axis, 0 within its span.
    fn legs(&self, p: Vec2) -> (f64, f64) {
        let dx = (self.x - p.x).max(p.x - (self.x + self.w)).max(0.);
        let dy = (self.y - p.y).max(p.y - (self.y + self.h)).max(0.);
        (dx, dy)
    }
    /// Distance from `p`, 0 inside.
    fn distance(&self, p: Vec2) -> f64 {
        let (dx, dy) = self.legs(p);
        dx.hypot(dy)
    }
    /// Whether `p` is surely further than `limit` from it, which rules out most targets on a
    /// page without the square root: the distance is at least the longer leg, and the slack is
    /// far more than hypot's rounding, so `distance` is then above `limit` too.
    fn beyond(&self, p: Vec2, limit: f64) -> bool {
        let (dx, dy) = self.legs(p);
        dx.max(dy) > limit + 1e-9 * (1. + limit.abs())
    }
    fn center(&self) -> Vec2 {
        Vec2 { x: self.x + self.w / 2., y: self.y + self.h / 2. }
    }
    /// How far the line from `p` along unit `dir` passes beside it (0 when it goes through it),
    /// or `None` when it's behind.
    fn miss(&self, p: Vec2, dir: Vec2) -> Option<f64> {
        let to = self.center().sub(p);
        let half_along = dir.x.abs() * self.w / 2. + dir.y.abs() * self.h / 2.;
        if to.dot(dir) + half_along <= 0. {
            return None;
        }
        let normal = Vec2 {
            x: -dir.y,
            y: dir.x,
        };
        let half_across = normal.x.abs() * self.w / 2. + normal.y.abs() * self.h / 2.;
        Some((to.dot(normal).abs() - half_across).max(0.))
    }
    /// Where it pulls to from `p`: its center, or for a wide target the nearest point at most
    /// `inset` inside its edge, so that a long text field pulls into itself rather than
    /// sideways towards its middle.
    fn pull_point(&self, p: Vec2, inset: f64) -> Vec2 {
        let ix = (self.w / 2.).min(inset);
        let iy = (self.h / 2.).min(inset);
        // Where the inset is half the size, both ends are the center, but rounded they can
        // cross by a hair (x + w/2 > x + w - w/2 for fractional ones, as Qt's scaled boxes are),
        // which clamp panics on: the model would fail and niri drop it.
        let between = |v: f64, lo: f64, hi: f64| v.clamp(lo, hi.max(lo));
        Vec2 {
            x: between(p.x, self.x + ix, self.x + self.w - ix),
            y: between(p.y, self.y + iy, self.y + self.h - iy),
        }
    }
}

/// What the model remembers between motion events.
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    /// Recent motion, older events weighing less; its direction is where the pointer heads.
    heading: Vec2,
    /// The target pulling the pointer on the last event, as a rect, since indices change when
    /// the helper sends new targets.
    target: Option<Rect>,
}

/// Weight of the older motion in [`State::heading`] at each event.
const HEADING_MEMORY: f64 = 0.7;

/// A target the pointer heads for: index, rect grown by the margin, distance to it, and how far
/// the line of motion passes beside it.
struct Aim {
    i: usize,
    r: Rect,
    dist: f64,
    miss: f64,
}

impl Aim {
    fn score(&self) -> f64 {
        // Mostly how well it's aimed at, then how near it is.
        self.miss + 0.25 * self.dist
    }
}

/// The targets within `pull_radius` that the line of motion passes within `aim_width` of,
/// except `skip`.
fn aims<'a>(
    p: &'a Params,
    rects: &'a [Rect],
    local: Vec2,
    dir: Vec2,
    skip: Option<usize>,
) -> impl Iterator<Item = Aim> + 'a {
    rects
        .iter()
        .enumerate()
        .filter(move |(i, _)| Some(*i) != skip)
        .filter_map(move |(i, r)| {
            let r = r.grow(p.margin);
            if r.beyond(local, p.pull_radius) {
                return None;
            }
            let dist = r.distance(local);
            if dist >= p.pull_radius {
                return None;
            }
            let miss = r.miss(local, dir)?;
            (miss < p.aim_width).then_some(Aim { i, r, dist, miss })
        })
}

/// The magnet proper.
pub fn reshape(
    p: &Params,
    state: &mut State,
    rects: &[Rect],
    local: Vec2,
    delta: Vec2,
    speed: f64,
) -> Output {
    let mut out = Output {
        delta,
        ..Output::default()
    };

    // niri restarts the speed at 0 after a pause, and so does the memory here.
    if speed == 0. {
        *state = State::default();
    }
    state.heading = state.heading.scale(HEADING_MEMORY).add(delta);
    let dir = state.heading.unit();

    // 1 for aiming, 0 for fast moves.
    let slow = if p.fast_speed > p.slow_speed {
        ((p.fast_speed - speed) / (p.fast_speed - p.slow_speed)).clamp(0., 1.)
    } else {
        f64::from(speed < p.fast_speed)
    };
    out.strength = slow;

    if let Some((i, r, in_gap)) = owner(p, rects, local) {
        out.inside = i as i64;
        out.inside_rect = r;
        state.target = None;
        let k = slow * p.weight(&rects[i]);
        let lerp = |to: f64| 1. + (to - 1.) * k;
        // Heading for another target: let go, the more surely the better it's aimed at.
        let leaving = dir
            .and_then(|dir| {
                aims(p, rects, local, dir, Some(i))
                    .map(|a| (1. - a.miss / p.aim_width) * (1. - a.dist / p.pull_radius).sqrt())
                    .max_by(f64::total_cmp)
            })
            .unwrap_or(0.)
            * slow;
        let keep = |to: f64| lerp(to) + (1. - lerp(to)) * leaving;
        let mut d = delta.scale(keep(p.factor));
        out.delta = d;
        // In a gap there's no edge to hold at: it's the neighbour's on the other side.
        if in_gap {
            return out;
        }
        let exit = keep(p.exit_factor);
        let band_x = p.exit_band.min(r.w / 2.);
        if (d.x < 0. && local.x - r.x < band_x) || (d.x > 0. && r.x + r.w - local.x < band_x) {
            d.x *= exit;
        }
        let band_y = p.exit_band.min(r.h / 2.);
        if (d.y < 0. && local.y - r.y < band_y) || (d.y > 0. && r.y + r.h - local.y < band_y) {
            d.y *= exit;
        }
        out.delta = d;
        return out;
    }

    if (p.pull <= 0. && p.pull_gain <= 1.) || delta.len() == 0. || slow == 0. {
        return out;
    }
    let Some(dir) = dir else {
        return out;
    };
    let mut best: Option<Aim> = None;
    let mut current: Option<Aim> = None;
    for a in aims(p, rects, local, dir, None) {
        if state.target == Some(rects[a.i]) {
            current = Some(a);
            continue;
        }
        if best.as_ref().is_none_or(|b| a.score() < b.score()) {
            best = Some(a);
        }
    }
    // The current target holds unless another is clearly better aimed at.
    let aim = match (current, best) {
        (Some(c), Some(b)) if b.score() + p.switch_margin < c.score() => b,
        (Some(c), _) => c,
        (None, b) => match b {
            Some(b) => b,
            None => {
                state.target = None;
                return out;
            }
        },
    };
    state.target = Some(rects[aim.i]);
    let Aim { i, r: grown, dist, miss } = aim;
    let r = &rects[i];

    let target = r.pull_point(local, p.pull_inset);
    let to = target.sub(local);
    let to_len = to.len();
    if to_len == 0. {
        return out;
    }
    let to = to.scale(1. / to_len);
    // Split the motion into the part heading into the target and the part across.
    let along = delta.dot(to);
    if along <= 0. {
        return out;
    }
    let across = delta.sub(to.scale(along));

    // Weak at the edge of the radius, quickly strong closer in, and weaker the worse it's aimed.
    let aimed = 1. - (miss / p.aim_width).powi(2);
    let w = (1. - dist / p.pull_radius).clamp(0., 1.).sqrt() * aimed * slow * p.weight(r);
    // Jump in, but the speed-up alone never carries the pointer past the pull point.
    let boosted = (along * (1. + (p.pull_gain - 1.) * w)).min(along.max(to_len));
    out.delta = to.scale(boosted).add(across.scale(1. - p.pull * w));
    out.pull = i as i64;
    out.pull_rect = grown;
    out.pull_area = r.grow(p.margin + p.pull_radius);
    out.pull_point = target;
    out.pull_strength = w;
    out
}

thread_local! {
    /// niri calls the model from its main thread only.
    static STATE: Cell<State> = Cell::new(State::default());
}

#[no_mangle]
pub extern "C" fn magnepad_model_abi() -> u32 {
    ABI
}

/// The tunable parameters; their count goes to `n`.
///
/// # Safety
///
/// `n` must be valid for writing.
#[no_mangle]
pub unsafe extern "C" fn magnepad_model_params(n: *mut usize) -> *const ParamSpec {
    *n = PARAMS.len();
    PARAMS.as_ptr()
}

/// Reshapes one motion event. Returns 0 on success; anything else means the model failed and
/// `output` is not to be used.
///
/// # Safety
///
/// `input` must point at a valid [`Input`] whose arrays are valid for their lengths, and
/// `output` must be valid for writing.
#[no_mangle]
pub unsafe extern "C" fn magnepad_model_reshape(input: *const Input, output: *mut Output) -> i32 {
    if input.is_null() || output.is_null() {
        return 2;
    }
    let input = &*input;
    let rects = slice(input.rects, input.n_rects);
    let values = slice(input.params, input.n_params);
    // A panic must not unwind into niri.
    match catch_unwind(AssertUnwindSafe(|| {
        let mut state = STATE.get();
        let p = Params::from_values(values);
        let out = reshape(&p, &mut state, rects, input.local, input.delta, input.speed);
        STATE.set(state);
        out
    })) {
        Ok(out) => {
            output.write(out);
            0
        }
        Err(_) => 1,
    }
}

/// A glide goes at most this far, logical pixels: past any screen (niri stops it at the edge),
/// within what niri allows.
const MAX_GLIDE: f64 = 4000.;

/// Whether a flick with `velocity` from `local` glides on, and how: it covers `velocity` times
/// `inertia_time` (at most [`MAX_GLIDE`]), slowing down over three times that, unless a target lies within
/// `inertia_snap` of where it would stop and ahead of the start, which it lands on instead (at its
/// pull point).
pub fn glide_start(p: &Params, rects: &[Rect], local: Vec2, velocity: Vec2) -> GlidePlan {
    if p.inertia < 0.5 || velocity.len() < p.inertia_from {
        return GlidePlan::default();
    }
    let tau = p.inertia_time.max(0.02);
    let mut travel = velocity.scale(tau);
    if travel.len() > MAX_GLIDE {
        travel = travel.scale(MAX_GLIDE / travel.len());
    }
    if let Some(end) = landing(p, rects, local, travel) {
        travel = end.sub(local);
    }
    GlidePlan {
        on: 1,
        data: [travel.x, travel.y, tau, 0., 0., 0., 0., 0.],
    }
}

/// The target a glide from `from` by `travel` lands on: the nearest to where it would stop,
/// within `inertia_snap`, whose center is ahead of `from`; the point it lands on in it.
fn landing(p: &Params, rects: &[Rect], from: Vec2, travel: Vec2) -> Option<Vec2> {
    let dir = travel.unit()?;
    if p.inertia_snap <= 0. || travel.len() < 1. {
        return None;
    }
    let to = from.add(travel);
    let mut best: Option<(f64, Vec2)> = None;
    for r in rects {
        if r.center().sub(from).dot(dir) <= 0. || r.beyond(to, p.inertia_snap) {
            continue;
        }
        let d = r.distance(to);
        if d > p.inertia_snap || best.is_some_and(|(b, _)| d >= b) {
            continue;
        }
        best = Some((d, r.pull_point(to, p.pull_inset)));
    }
    best.map(|(_, point)| point)
}

/// Where the glide `plan` is `t` seconds after the lift: an ease-out over three times `tau` that
/// starts at the flick's velocity, as the exponential decay with time constant `tau` does, but is
/// over in time rather than crawling for seconds.
pub fn glide_at(plan: &GlidePlan, t: f64) -> GlideAt {
    let [x, y, tau, ..] = plan.data;
    let travel = Vec2 { x, y };
    if plan.on == 0 || !(tau > 0.) {
        return GlideAt { offset: Vec2::default(), done: 1 };
    }
    let s = (t / (3. * tau)).clamp(0., 1.);
    if s >= 1. {
        return GlideAt { offset: travel, done: 1 };
    }
    GlideAt { offset: travel.scale(1. - (1. - s).powi(3)), done: 0 }
}

/// Plans a glide after a lift into `plan` (with `on` 0 for none). Returns 0 on success; anything
/// else means the model failed.
///
/// # Safety
///
/// `input` must point at a valid [`GlideInput`] whose arrays are valid for their lengths, and
/// `plan` must be valid for writing.
#[no_mangle]
pub unsafe extern "C" fn magnepad_model_glide(input: *const GlideInput, plan: *mut GlidePlan) -> i32 {
    if input.is_null() || plan.is_null() {
        return 2;
    }
    let input = &*input;
    let rects = slice(input.rects, input.n_rects);
    let values = slice(input.params, input.n_params);
    match catch_unwind(AssertUnwindSafe(|| {
        glide_start(&Params::from_values(values), rects, input.local, input.velocity)
    })) {
        Ok(out) => {
            plan.write(out);
            0
        }
        Err(_) => 1,
    }
}

/// Where the glide `plan` is `t` seconds after the lift, into `at`. Returns 0 on success.
///
/// # Safety
///
/// `plan` must point at a valid [`GlidePlan`] and `at` must be valid for writing.
#[no_mangle]
pub unsafe extern "C" fn magnepad_model_glide_at(plan: *const GlidePlan, t: f64, at: *mut GlideAt) -> i32 {
    if plan.is_null() || at.is_null() {
        return 2;
    }
    let plan = &*plan;
    match catch_unwind(AssertUnwindSafe(|| glide_at(plan, t))) {
        Ok(out) => {
            at.write(out);
            0
        }
        Err(_) => 1,
    }
}

#[no_mangle]
pub extern "C" fn magnepad_model_glide_abi() -> u32 {
    GLIDE_ABI
}

unsafe fn slice<'a, T>(ptr: *const T, n: usize) -> &'a [T] {
    if ptr.is_null() || n == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    fn p(x: f64, y: f64) -> Vec2 {
        Vec2 { x, y }
    }

    /// One event after a pause, so without memory of earlier ones.
    fn one(params: &Params, rects: &[Rect], local: Vec2, delta: Vec2, speed: f64) -> Output {
        reshape(params, &mut State::default(), rects, local, delta, speed)
    }

    fn d(params: &Params, rects: &[Rect], local: Vec2, delta: Vec2, speed: f64) -> Vec2 {
        one(params, rects, local, delta, speed).delta
    }

    fn close(a: Vec2, b: Vec2) -> bool {
        (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
    }

    /// The old fixed numbers, so the arithmetic below stays readable.
    fn sticky() -> Params {
        Params { factor: 0.5, exit_factor: 0.5, exit_band: 10., margin: 4., ..Params::default() }
    }

    const AIM: f64 = 0.;
    const FAST: f64 = 1e6;

    #[test]
    fn pull_point_of_a_fractional_box_doesnt_panic() {
        // x + w/2 rounds above x + w - w/2 here.
        let (x, w) = (1339.46, 31.57);
        assert!(x + w / 2. > x + w - w / 2.);
        let r = rect(x, x, w, w);
        let at = r.pull_point(p(0., 3000.), 40.);
        assert!((at.x - (x + w / 2.)).abs() < 1e-9 && (at.y - (x + w / 2.)).abs() < 1e-9);
    }

    #[test]
    fn no_input_no_motion() {
        let params = Params::default();
        let rects = [rect(100., 100., 20., 20.)];
        for pos in [p(110., 110.), p(90., 110.), p(0., 0.)] {
            assert_eq!(d(&params, &rects, pos, p(0., 0.), AIM), p(0., 0.));
        }
    }

    #[test]
    fn friction_inside() {
        let params = sticky();
        let rects = [rect(100., 100., 40., 40.)];
        assert_eq!(d(&params, &rects, p(120., 120.), p(2., 0.), AIM), p(1., 0.));
        // Fast motion passes through.
        assert_eq!(d(&params, &rects, p(120., 120.), p(2., 0.), FAST), p(2., 0.));
    }

    #[test]
    fn exit_is_harder() {
        let params = sticky();
        let rects = [rect(100., 100., 40., 40.)];
        // Near the right edge of the grown rect, moving out and a bit down.
        assert_eq!(d(&params, &rects, p(136., 120.), p(2., 2.), AIM), p(0.5, 1.));
        // Moving back in from there: only the friction.
        assert_eq!(d(&params, &rects, p(136., 120.), p(-2., 0.), AIM), p(-1., 0.));
        // In the middle the band doesn't reach.
        assert_eq!(d(&params, &rects, p(120., 120.), p(2., 0.), AIM), p(1., 0.));
    }

    #[test]
    fn lets_go_towards_a_neighbour() {
        let params = sticky();
        let alone = [rect(100., 100., 20., 20.)];
        let row = [rect(100., 100., 20., 20.), rect(128., 100., 20., 20.)];
        // At the right edge of the first, moving right: held when nothing is there...
        assert_eq!(d(&params, &alone, p(122., 110.), p(2., 0.), AIM), p(0.5, 0.));
        // ...nearly free towards the next button.
        let out = d(&params, &row, p(122., 110.), p(2., 0.), AIM);
        assert!(out.x > 1.9, "{out:?}");
        // Back into the first one: held as before.
        assert_eq!(d(&params, &row, p(122., 110.), p(-2., 0.), AIM), p(-1., 0.));
    }

    #[test]
    fn pull_heads_into_the_target() {
        let params = Params::default();
        let rects = [rect(100., 100., 20., 20.)];
        // Left of the target and a bit above its center, moving right.
        let delta = p(3., 0.);
        let out = one(&params, &rects, p(90., 104.), delta, AIM);
        assert!(out.delta.y > 0., "bent down towards the center: {out:?}");
        assert!(out.delta.len() > 3., "sped up into the target: {out:?}");
        assert_eq!((out.pull, out.pull_point), (0, p(110., 110.)));
        // Moving away: untouched.
        assert_eq!(d(&params, &rects, p(90., 104.), p(-3., 0.), AIM), p(-3., 0.));
        // Just beyond the pull radius: untouched.
        let far = p(rects[0].x - params.margin - params.pull_radius - 1., 104.);
        assert_eq!(d(&params, &rects, far, delta, AIM), delta);
        // Fast motion: untouched.
        assert_eq!(d(&params, &rects, p(90., 104.), delta, FAST), delta);
    }

    #[test]
    fn pull_never_overshoots_the_center() {
        let params = Params::default();
        let rects = [rect(100., 100., 20., 20.)];
        // Straight at the center, 20 px away: the boost stops at it.
        assert_eq!(d(&params, &rects, p(90., 110.), p(15., 0.), AIM), p(20., 0.));
        // A step that is longer by itself is not shortened either.
        assert_eq!(d(&params, &rects, p(90., 110.), p(30., 0.), AIM), p(30., 0.));
    }

    #[test]
    fn pulls_to_the_target_ahead_not_the_nearest() {
        let params = Params::default();
        // A is nearer but below the line of motion; B is further, right on it.
        let rects = [rect(60., 64., 20., 20.), rect(80., 44., 20., 12.)];
        let out = one(&params, &rects, p(50., 50.), p(3., 0.), AIM);
        assert_eq!(out.pull, 1, "{out:?}");
        // Passing well beside a target doesn't pull at all.
        let beside = [rect(60., 80., 20., 20.)];
        assert_eq!(d(&params, &beside, p(50., 50.), p(3., 0.), AIM), p(3., 0.));
    }

    #[test]
    fn keeps_its_target_unless_another_is_clearly_better() {
        let params = Params { margin: 4., ..Params::default() };
        // A is on the line of motion, B a bit off it.
        let rects = [rect(74., 46., 10., 8.), rect(70., 30., 10., 8.)];
        assert_eq!(one(&params, &rects, p(50., 50.), p(3., 0.), AIM).pull, 0);
        // Already pulled by B, a slightly better A doesn't take over.
        let mut state = State { target: Some(rects[1]), ..State::default() };
        let out = reshape(&params, &mut state, &rects, p(50., 50.), p(3., 0.), 100.);
        assert_eq!(out.pull, 1, "{out:?}");
    }

    #[test]
    fn heading_follows_recent_motion() {
        let params = Params::default();
        // Aimed at by the last few events, though the last one alone points elsewhere.
        let rects = [rect(80., 44., 20., 12.)];
        let mut state = State::default();
        for _ in 0..4 {
            reshape(&params, &mut state, &rects, p(40., 50.), p(3., 0.), 100.);
        }
        let out = reshape(&params, &mut state, &rects, p(50., 50.), p(1., -1.), 100.);
        assert_eq!(out.pull, 0, "{out:?}");
        // A pause forgets it.
        let out = reshape(&params, &mut state, &rects, p(50., 50.), p(0., -3.), 0.);
        assert_eq!(out.pull, -1, "{out:?}");
    }

    #[test]
    fn gaps_in_a_row_belong_to_the_nearer_neighbour() {
        let params = sticky();
        // 16 px apart, 8 px beyond the margins.
        let row = [rect(100., 100., 20., 20.), rect(136., 100., 20., 20.)];
        let out = one(&params, &row, p(126., 110.), p(-2., 0.), AIM);
        assert_eq!((out.inside, out.delta), (0, p(-1., 0.)));
        let out = one(&params, &row, p(130., 110.), p(-2., 0.), AIM);
        assert_eq!(out.inside, 1, "{out:?}");
        // Well above the gap it's free.
        assert_eq!(one(&params, &row, p(128., 80.), p(-2., 0.), AIM).inside, -1);
        // A lone target has no gap beside it, and with the bridge off neither has a row.
        assert_eq!(one(&params, &row[..1], p(126., 110.), p(-2., 0.), AIM).inside, -1);
        let off = Params { bridge: 0., ..params };
        assert_eq!(one(&off, &row, p(126., 110.), p(-2., 0.), AIM).inside, -1);
    }

    #[test]
    fn big_targets_hold_less() {
        let params = sticky();
        let small = [rect(100., 100., 40., 40.)];
        let big = [rect(100., 100., 600., 300.)];
        assert_eq!(d(&params, &small, p(120., 120.), p(2., 0.), AIM), p(1., 0.));
        let out = d(&params, &big, p(300., 200.), p(2., 0.), AIM);
        let expect = 2. * (1. - 0.5 * params.big_strength);
        assert!((out.x - expect).abs() < 1e-9, "{out:?}");
        let full = Params { big_strength: 1., ..params };
        assert_eq!(d(&full, &big, p(300., 200.), p(2., 0.), AIM), p(1., 0.));
    }

    fn gliding() -> Params {
        Params { inertia: 1., inertia_time: 0.2, inertia_from: 700., inertia_snap: 48., pull_inset: 12., ..Params::default() }
    }

    fn glide_end(plan: &GlidePlan) -> Vec2 {
        let at = glide_at(plan, 10.);
        assert_eq!(at.done, 1);
        at.offset
    }

    #[test]
    fn default_profile_assists_at_a_distance_and_glides_after_a_flick() {
        let params = Params::default();
        let rects = [rect(100., 100., 20., 20.)];
        let aimed = one(&params, &rects, p(0., 110.), p(3., 0.), 943.);
        assert_eq!(aimed.pull, 0);
        assert_eq!(aimed.strength, 1.);
        assert_eq!(d(&params, &rects, p(0., 110.), p(3., 0.), 2000.), p(3., 0.));
        let plan = glide_start(&params, &[], p(0., 0.), p(1000., 0.));
        assert!(close(glide_end(&plan), p(80., 0.)));
    }

    #[test]
    fn glide_is_off_unless_turned_on_and_fast() {
        let off = Params { inertia: 0., ..gliding() };
        assert_eq!(glide_start(&off, &[], p(0., 0.), p(3000., 0.)).on, 0);
        assert_eq!(glide_start(&gliding(), &[], p(0., 0.), p(500., 0.)).on, 0);
        assert_eq!(glide_start(&gliding(), &[], p(0., 0.), p(3000., 0.)).on, 1);
    }

    #[test]
    fn glide_slows_down_and_ends() {
        let plan = glide_start(&gliding(), &[], p(0., 0.), p(1000., 0.));
        assert_eq!(glide_at(&plan, 0.).offset, p(0., 0.));
        let mut last = 0.;
        for i in 1..50 {
            let at = glide_at(&plan, f64::from(i) * 0.02);
            assert!(at.offset.x >= last && at.offset.y == 0.);
            last = at.offset.x;
        }
        // Velocity times inertia_time.
        assert!(close(glide_end(&plan), p(200., 0.)));
        // No further than MAX_GLIDE, however fast.
        let plan = glide_start(&gliding(), &[], p(0., 0.), p(0., -1e9));
        assert!(close(glide_end(&plan), p(0., -MAX_GLIDE)));
    }

    #[test]
    fn glide_lands_on_a_target_ahead() {
        // Would stop at x = 200; a button just past it, and one behind the start.
        let rects = [rect(220., -10., 30., 20.), rect(-230., -10., 30., 20.)];
        let plan = glide_start(&gliding(), &rects, p(0., 0.), p(1000., 0.));
        assert!(close(glide_end(&plan), p(232., 0.)), "{:?}", glide_end(&plan));
        // Going the other way, the one behind is ahead.
        let plan = glide_start(&gliding(), &rects, p(0., 0.), p(-1000., 0.));
        let end = glide_end(&plan);
        assert!(rects[1].contains(end), "{end:?}");
        // Too far from where it stops: no landing.
        let far = [rect(400., -10., 30., 20.)];
        let plan = glide_start(&gliding(), &far, p(0., 0.), p(1000., 0.));
        assert!(close(glide_end(&plan), p(200., 0.)));
    }

    #[test]
    fn glide_ffi_round_trip() {
        assert_eq!(magnepad_model_glide_abi(), GLIDE_ABI);
        let mut values: Vec<f64> = PARAMS.iter().map(|s| s.default).collect();
        values[16] = 1.;
        let input = GlideInput {
            local: p(0., 0.),
            velocity: p(2000., 0.),
            rects: std::ptr::null(),
            n_rects: 0,
            params: values.as_ptr(),
            n_params: values.len(),
        };
        let mut plan = GlidePlan::default();
        assert_eq!(unsafe { magnepad_model_glide(&input, &mut plan) }, 0);
        assert_eq!(plan.on, 1);
        let mut at = GlideAt::default();
        assert_eq!(unsafe { magnepad_model_glide_at(&plan, 0.05, &mut at) }, 0);
        assert!(at.offset.x > 0. && at.done == 0);
        assert_eq!(unsafe { magnepad_model_glide_at(&plan, 1e9, &mut at) }, 0);
        assert_eq!(at.done, 1);
    }

    #[test]
    fn params_are_sane() {
        let names: Vec<_> = PARAMS
            .iter()
            .map(|s| unsafe { CStr::from_ptr(s.name) }.to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["factor", "exit_factor", "exit_band", "margin", "pull", "pull_gain", "pull_radius",
             "pull_inset", "aim_width", "switch_margin", "slow_speed", "fast_speed", "bridge",
             "big_from", "big_to", "big_strength", "inertia", "inertia_time", "inertia_from",
             "inertia_snap"]
        );
        for s in &PARAMS {
            assert!(s.min <= s.default && s.default <= s.max && s.step > 0.);
        }
    }

    #[test]
    fn ffi_round_trip() {
        let rects = [rect(100., 100., 40., 40.)];
        let values: Vec<f64> = PARAMS.iter().map(|s| s.default).collect();
        let input = Input {
            local: p(120., 120.),
            delta: p(2., 0.),
            speed: AIM,
            rects: rects.as_ptr(),
            n_rects: rects.len(),
            params: values.as_ptr(),
            n_params: values.len(),
        };
        let mut out = Output::default();
        assert_eq!(unsafe { magnepad_model_reshape(&input, &mut out) }, 0);
        assert!(close(out.delta, p(2. * Params::default().factor, 0.)), "{out:?}");
        assert_eq!(out.inside, 0);
        // Garbage parameters are clamped, not trusted.
        let values = [f64::NAN, -5., 1e9];
        let input = Input { params: values.as_ptr(), n_params: values.len(), ..input };
        assert_eq!(unsafe { magnepad_model_reshape(&input, &mut out) }, 0);
        assert!(out.delta.x.is_finite());
    }
}
