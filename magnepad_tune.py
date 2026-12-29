"""magnepad-tune: tune the pointer magnet live, with a playground to try it on.

Sliders change niri's magnet parameters as they move; the model's ones come with the model
(name, range, description), so they follow it, and so do the pointer effect's. The graph shows
what the magnet does on each touchpad motion (GetState); the playground's buttons are sent to niri
as targets by this app itself, with exact coordinates. "Save" writes
~/.config/magnepad/params.json, which the magnepad helper loads on start: the flags, the model's
parameters, the effect, and each effect's parameters.
"""

import collections
import json
import math
import os
import socket
import sys
import time

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gdk, GLib, Gtk  # noqa: E402

APP_ID = "org.magnepad.Tune"
CONFIG = os.path.join(GLib.get_user_config_dir(), "magnepad", "params.json")

SWITCHES = [
    ("enabled", "Магнит включён"),
    ("touchpad", "Тачпад"),
    ("mouse", "Мышь и прочие устройства"),
    ("debug", "Рисовать цели на экране"),
]
# Effects shipped in $MAGNEPAD_EFFECTS, in this order; other .frag files there follow.
EFFECTS = [
    ("morph", "Морфинг как на iPad"),
    ("lift", "Морфинг с подъёмом"),
    ("highlight", "Подложка"),
    ("goo", "Капля"),
    ("ring", "Рамка"),
]
EFFECTS_DIR = os.environ.get("MAGNEPAD_EFFECTS", "")
HISTORY_S = 6
POLL_MS = 33



class Toggle:
    """A switch for a 0/1 parameter, read and set like the sliders."""

    def __init__(self, on_change, name):
        self.switch = Gtk.Switch(valign=Gtk.Align.CENTER)
        self.switch.connect("notify::active", lambda *_: on_change(self, name))

    def get_value(self):
        return 1.0 if self.switch.get_active() else 0.0

    def set_value(self, value):
        self.switch.set_active(value >= 0.5)

class NiriError(Exception):
    pass


def effect_names():
    try:
        found = sorted(f[:-5] for f in os.listdir(EFFECTS_DIR) if f.endswith(".frag"))
    except OSError:
        found = []
    known = [name for name, _ in EFFECTS]
    return [n for n in known if n in found] + [n for n in found if n not in known]


def effect_name(path):
    """Name of an effect from its path, as the combo lists it."""
    return os.path.basename(path)[:-5] if path and path.endswith(".frag") else path


def saved_params():
    try:
        with open(CONFIG) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def niri(req):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(os.environ["NIRI_SOCKET"])
        s.sendall(json.dumps(req).encode() + b"\n")
        reply = json.loads(s.makefile().readline())
    if "Err" in reply:
        raise NiriError(reply["Err"])
    return reply["Ok"]


class Window(Adw.ApplicationWindow):
    def __init__(self, app):
        super().__init__(application=app, title="Magnepad", default_width=1180,
                         default_height=760)
        self.flags = {}
        # Model parameters: name -> value, and the specs the sliders were built from.
        self.values = {}
        self.specs = []
        self.model_groups = []
        self.scales = {}
        # The loaded effect's name, its parameters (name -> value) and specs, and the values of
        # every effect tried, saved together.
        self.effect = None
        self.effect_values = {}
        self.effect_specs = []
        self.effect_groups = []
        self.effect_scales = {}
        self.effects_saved = saved_params().get("effects", {})
        self.effect_list = effect_names()
        self.switches = {}
        self.updating = False
        self.history = collections.deque()
        self.state_error = None
        self.window_id = None
        self.sent = None
        self.last_sent_time = 0

        toolbar = Adw.ToolbarView()
        header = Adw.HeaderBar()
        save = Gtk.Button(label="Сохранить")
        save.add_css_class("suggested-action")
        save.connect("clicked", self.on_save)
        reset = Gtk.Button(label="По умолчанию")
        reset.connect("clicked", self.on_reset)
        header.pack_end(save)
        header.pack_start(reset)
        toolbar.add_top_bar(header)
        self.toast = Adw.ToastOverlay()

        paned = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL, position=560)
        paned.set_start_child(self.build_settings())
        paned.set_end_child(self.build_playground())
        self.toast.set_child(paned)
        toolbar.set_content(self.toast)
        self.set_content(toolbar)

        self.load_params()
        GLib.timeout_add(POLL_MS, self.poll)
        GLib.timeout_add(250, self.send_targets)
        GLib.timeout_add(1000, self.check_model)

    # --- settings -------------------------------------------------------------------------------

    def build_settings(self):
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        page = Adw.PreferencesPage(vexpand=True)
        self.page = page

        group = Adw.PreferencesGroup(title="Магнит")
        for name, title in SWITCHES:
            row = Adw.SwitchRow(title=title)
            row.connect("notify::active", self.on_switch, name)
            self.switches[name] = row
            group.add(row)
        page.add(group)

        group = Adw.PreferencesGroup(title="Эффект",
                                     description="Как видно, к какой цели тянет курсор")
        titles = dict(EFFECTS)
        self.effect_row = Adw.ComboRow(
            title="Эффект",
            model=Gtk.StringList.new(["Нет"] + [titles.get(n, n) for n in self.effect_list]))
        self.effect_row.connect("notify::selected", self.on_effect)
        group.add(self.effect_row)
        page.add(group)

        box.append(page)

        graph_group = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4,
                              margin_start=12, margin_end=12, margin_bottom=12)
        legend = Gtk.Label(xalign=0, use_markup=True, wrap=True)
        legend.set_markup(
            "<small><span foreground='#3584e4'>━ скорость</span>   "
            "<span foreground='#2ec27e'>┅ полная сила до</span>   "
            "<span foreground='#e01b24'>┅ отключение после</span>   "
            "<span foreground='#ff7800'>━ притяжение</span>   "
            "<span foreground='#33d17a'>█ внутри цели</span></small>")
        self.status = Gtk.Label(xalign=0)
        self.status.add_css_class("dim-label")
        self.graph = Gtk.DrawingArea(content_height=170)
        self.graph.set_draw_func(self.draw_graph)
        graph_group.append(legend)
        graph_group.append(self.graph)
        graph_group.append(self.status)
        box.append(graph_group)
        return box

    def build_sliders(self, specs, groups, on_change):
        """Adds a slider row per spec to the groups (title -> group); returns name -> slider."""
        scales = {}
        for spec in specs:
            group = groups.get(spec["group"])
            if group is None:
                group = groups[spec["group"]] = Adw.PreferencesGroup(title=spec["group"])
            row = Adw.ActionRow(title=spec["label"], subtitle=spec["help"])
            if (spec["min"], spec["max"], spec["step"]) == (0, 1, 1):
                # An on/off parameter.
                scale = Toggle(on_change, spec["name"])
                scales[spec["name"]] = scale
                row.add_suffix(scale.switch)
                row.set_activatable_widget(scale.switch)
                group.add(row)
                continue
            scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, spec["min"], spec["max"],
                                             spec["step"])
            scale.set_digits(max(0, -math.floor(math.log10(spec["step"]) + 1e-9)))
            scale.set_draw_value(True)
            scale.set_value_pos(Gtk.PositionType.LEFT)
            scale.set_size_request(230, -1)
            scale.set_valign(Gtk.Align.CENTER)
            scale.connect("value-changed", on_change, spec["name"])
            scales[spec["name"]] = scale
            row.add_suffix(scale)
            group.add(row)
        return scales

    def build_model(self, specs):
        """Sliders for the model's parameters, grouped as the model says."""
        for group in self.model_groups:
            self.page.remove(group)
        groups = {}
        if not specs:
            group = Adw.PreferencesGroup(
                title="Модель не загружена",
                description="Её загружает magnepad при запуске, или magnetctl load")
            groups[None] = group
        self.scales = self.build_sliders(specs, groups, self.on_scale)
        self.model_groups = list(groups.values())
        for group in self.model_groups:
            self.page.add(group)
        self.specs = specs

    def build_effect(self, specs):
        """Sliders for the effect's parameters, in one group."""
        for group in self.effect_groups:
            self.page.remove(group)
        groups = {"effect": Adw.PreferencesGroup(title="Настройки эффекта")} if specs else {}
        self.effect_scales = self.build_sliders(specs, groups, self.on_effect_scale)
        self.effect_groups = list(groups.values())
        for group in self.effect_groups:
            self.page.add(group)
        self.effect_specs = specs

    def load_params(self):
        try:
            params = niri({"Magnet": "GetParams"})["MagnetParams"]
        except (NiriError, OSError, KeyError) as e:
            self.show_toast(f"niri не отдаёт параметры магнита: {e}")
            return
        self.updating = True
        specs = [{k: v for k, v in m.items() if k != "value"} for m in params["model"]]
        if specs != self.specs:
            self.build_model(specs)
        self.values = {m["name"]: m["value"] for m in params["model"]}
        for name, scale in self.scales.items():
            scale.set_value(self.values[name])
        self.flags = {name: params[name] for name in self.switches}
        for name, row in self.switches.items():
            row.set_active(bool(self.flags[name]))

        self.effect = effect_name(params.get("effect_path"))
        specs = [{k: v for k, v in m.items() if k != "value"} for m in params.get("effect", [])]
        if specs != self.effect_specs:
            self.build_effect(specs)
        self.effect_values = {m["name"]: m["value"] for m in params.get("effect", [])}
        for name, scale in self.effect_scales.items():
            scale.set_value(self.effect_values[name])
        if self.effect is None:
            self.effect_row.set_selected(0)
        elif self.effect in self.effect_list:
            self.effect_row.set_selected(self.effect_list.index(self.effect) + 1)
        self.updating = False

    def check_model(self):
        """Follows a model loaded from elsewhere (magnetctl load, a magnepad restart)."""
        try:
            params = niri({"Magnet": "GetParams"})["MagnetParams"]
        except (NiriError, OSError, KeyError):
            return True
        specs = [{k: v for k, v in m.items() if k != "value"} for m in params["model"]]
        effect_specs = [{k: v for k, v in m.items() if k != "value"}
                        for m in params.get("effect", [])]
        if (specs != self.specs or effect_specs != self.effect_specs
                or effect_name(params.get("effect_path")) != self.effect):
            self.load_params()
        return True

    def set_params(self, update):
        try:
            niri({"Magnet": {"SetParams": update}})
        except (NiriError, OSError) as e:
            self.show_toast(str(e))

    def on_scale(self, scale, name):
        if not self.updating:
            self.values[name] = scale.get_value()
            self.set_params({"model": {name: self.values[name]}})

    def on_effect_scale(self, scale, name):
        if not self.updating:
            self.effect_values[name] = scale.get_value()
            self.effects_saved.setdefault(self.effect, {})[name] = self.effect_values[name]
            self.set_params({"effect": {name: self.effect_values[name]}})

    def on_effect(self, row, _pspec):
        if self.updating:
            return
        i = row.get_selected()
        name = self.effect_list[i - 1] if i > 0 else None
        path = os.path.join(EFFECTS_DIR, name + ".frag") if name else None
        try:
            niri({"Magnet": {"LoadEffect": {"path": path}}})
        except (NiriError, OSError) as e:
            self.show_toast(f"Эффект не загрузился: {e}")
            self.load_params()
            return
        # This effect's values from before, as far as it still has those parameters.
        params = niri({"Magnet": "GetParams"})["MagnetParams"]
        known = {m["name"] for m in params.get("effect", [])}
        saved = {k: v for k, v in self.effects_saved.get(name, {}).items() if k in known}
        if saved:
            self.set_params({"effect": saved})
        self.load_params()

    def on_switch(self, row, _pspec, name):
        if not self.updating:
            self.flags[name] = row.get_active()
            self.set_params({name: self.flags[name]})

    def on_save(self, _button):
        params = {k: v for k, v in self.flags.items() if k != "debug"} | self.values
        if self.effect:
            self.effects_saved[self.effect] = dict(self.effect_values)
        params |= {"effect": self.effect, "effects": self.effects_saved}
        os.makedirs(os.path.dirname(CONFIG), exist_ok=True)
        with open(CONFIG, "w") as f:
            json.dump(params, f, indent=2)
        self.show_toast(f"Сохранено в {CONFIG}")

    def on_reset(self, _button):
        # Switching effects changes the parameter list. Read Lift's own defaults
        # before resetting values, even if the previous effect shared their names.
        if self.effect != "lift" and "lift" in self.effect_list:
            path = os.path.join(EFFECTS_DIR, "lift.frag")
            try:
                niri({"Magnet": {"LoadEffect": {"path": path}}})
            except (NiriError, OSError) as e:
                self.show_toast(f"Эффект не загрузился: {e}")
                return
            self.load_params()
            if self.effect != "lift":
                return
        self.set_params({"enabled": True, "touchpad": True, "mouse": True, "debug": False,
                         "model": {s["name"]: s["default"] for s in self.specs},
                         "effect": {s["name"]: s["default"] for s in self.effect_specs}})
        self.load_params()
        if self.effect:
            self.effects_saved[self.effect] = dict(self.effect_values)

    def show_toast(self, text):
        self.toast.add_toast(Adw.Toast(title=GLib.markup_escape_text(text), timeout=4))

    # --- live state -----------------------------------------------------------------------------

    def poll(self):
        now = time.monotonic()
        try:
            st = niri({"Magnet": "GetState"})["MagnetState"]
            self.state_error = None
        except (NiriError, OSError, KeyError) as e:
            st = None
            if self.state_error is None:
                self.state_error = str(e)
        if st is not None:
            self.history.append((now, st))
        while self.history and now - self.history[0][0] > HISTORY_S:
            self.history.popleft()

        if self.state_error:
            self.status.set_text(f"Нет состояния от niri (старая сборка?): {self.state_error}")
        elif st is not None and st.get("error"):
            self.status.set_text(f"Модель отключена: {st['error']}")
        elif st is not None:
            where = (f"окно {st['window_id']}, целей {st['targets']}" if st["window_id"] is not None
                     else "под курсором нет целей")
            self.status.set_text(
                f"{st['speed']:.0f} px/с · сила {st['slow'] * 100:.0f}% · "
                f"притяжение {st['pull'] * 100:.0f}% · {'внутри цели · ' if st['inside'] else ''}"
                f"{where}")
        self.graph.queue_draw()
        return True

    def draw_graph(self, _area, cr, w, h):
        cr.set_source_rgba(0.5, 0.5, 0.5, 0.08)
        cr.rectangle(0, 0, w, h)
        cr.fill()
        if not self.history:
            return
        now = time.monotonic()
        slow_s = self.values.get("slow_speed", 800)
        fast_s = self.values.get("fast_speed", 2500)
        top = max(fast_s * 1.25, max(st["speed"] for _, st in self.history))

        def x(t):
            return w - (now - t) / HISTORY_S * w

        def y(speed):
            return h - min(speed / top, 1) * (h - 4) - 2

        # Inside a target: strip along the bottom.
        cr.set_source_rgba(0.2, 0.82, 0.48, 0.5)
        for (t0, a), (t1, _) in zip(self.history, list(self.history)[1:]):
            if a["inside"]:
                cr.rectangle(x(t0), h - 10, x(t1) - x(t0) + 1, 10)
        cr.fill()

        cr.set_line_width(1)
        cr.set_dash([4, 4])
        for speed, rgb in ((slow_s, (0.18, 0.76, 0.49)), (fast_s, (0.88, 0.11, 0.14))):
            cr.set_source_rgb(*rgb)
            cr.move_to(0, y(speed))
            cr.line_to(w, y(speed))
            cr.stroke()
        cr.set_dash([])

        cr.set_line_width(2)
        cr.set_source_rgb(0.21, 0.52, 0.89)
        for i, (t, st) in enumerate(self.history):
            (cr.line_to if i else cr.move_to)(x(t), y(st["speed"]))
        cr.stroke()

        cr.set_source_rgb(1, 0.47, 0)
        for i, (t, st) in enumerate(self.history):
            (cr.line_to if i else cr.move_to)(x(t), h - st["pull"] * (h - 4) - 2)
        cr.stroke()

    # --- playground -----------------------------------------------------------------------------

    def build_playground(self):
        self.targets = []
        outer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=24, margin_start=24,
                        margin_end=24, margin_top=18, margin_bottom=18)
        title = Gtk.Label(label="Полигон", xalign=0)
        title.add_css_class("title-2")
        hint = Gtk.Label(xalign=0, wrap=True, label=(
            "Все элементы здесь — цели магнита, их отправляет само это окно. "
            "Попробуй попадать по ним тачпадом; зажатый Mod (обычно Super) выключает магнит."))
        hint.add_css_class("dim-label")
        self.hits = Gtk.Label(xalign=0, label="Попаданий: 0")
        self.hit_count = 0
        for w in (title, hint, self.hits):
            outer.append(w)

        def row(label, widgets, spacing=56):
            # Wraps when the window is narrow (a niri column).
            box = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, column_spacing=spacing,
                              row_spacing=16, max_children_per_line=12, homogeneous=False)
            for wd in widgets:
                wd.set_halign(Gtk.Align.START)
                box.append(wd)
                box.get_last_child().set_focusable(False)
                self.targets.append(wd)
            caption = Gtk.Label(label=label, xalign=0)
            caption.add_css_class("heading")
            outer.append(caption)
            outer.append(box)

        def icon(name, size):
            b = Gtk.Button(icon_name=name, valign=Gtk.Align.CENTER, halign=Gtk.Align.START)
            b.add_css_class("flat")
            # Buttons are 34 px by default; this one is exactly `size`.
            b.add_css_class(f"magnepad-{size}")
            b.connect("clicked", self.on_hit)
            return b

        row("Мелкие иконки", [icon(n, s) for n, s in (
            ("go-previous-symbolic", 16), ("go-next-symbolic", 20), ("view-refresh-symbolic", 24),
            ("edit-copy-symbolic", 28), ("user-trash-symbolic", 32), ("open-menu-symbolic", 36))])

        def button(label, *classes):
            b = Gtk.Button(label=label, valign=Gtk.Align.CENTER)
            for c in classes:
                b.add_css_class(c)
            b.connect("clicked", self.on_hit)
            return b

        row("Кнопки", [button("OK"), button("Отмена", "flat"), button("Сохранить", "pill"),
                       button("Удалить", "destructive-action")], spacing=40)

        def link(label):
            lb = Gtk.LinkButton(label=label, uri="https://example.org")
            lb.connect("activate-link", lambda b: self.on_hit(b) or True)
            return lb

        row("Ссылки", [link("коротко"), link("ссылка подлиннее"), link("и совсем длинная ссылка")],
            spacing=24)

        entry = Gtk.Entry(placeholder_text="поле ввода", width_chars=22)
        check = Gtk.CheckButton(label="флажок")
        check.connect("toggled", self.on_hit)
        switch = Gtk.Switch(valign=Gtk.Align.CENTER)
        row("Поля", [entry, check, switch], spacing=40)

        scroller = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        scroller.set_child(outer)
        return scroller

    def on_hit(self, button):
        self.hit_count += 1
        name = button.get_label() or button.get_icon_name() or "элемент"
        self.hits.set_label(f"Попаданий: {self.hit_count} (последнее: {name})")

    def find_window_id(self):
        try:
            wins = niri("Windows")["Windows"]
        except (NiriError, OSError):
            return None
        pid = os.getpid()
        return next((w["id"] for w in wins if w["pid"] == pid), None)

    def send_targets(self):
        if self.window_id is None:
            self.window_id = self.find_window_id()
            if self.window_id is None:
                return True
        # Widget bounds are relative to the window widget; the surface also holds the CSD
        # shadow, so add the surface transform to get surface coordinates.
        tx, ty = self.get_surface_transform()
        rects = []
        for wd in self.targets:
            ok, b = wd.compute_bounds(self)
            if ok and wd.get_mapped():
                rects.append({"x": b.get_x() + tx, "y": b.get_y() + ty,
                              "w": b.get_width(), "h": b.get_height()})
        now = time.monotonic()
        # Resend now and then too: niri drops them when this window scrolls.
        if os.environ.get("MAGNEPAD_TUNE_DEBUG") and rects != self.sent:
            print(json.dumps(rects), file=sys.stderr, flush=True)
        if rects != self.sent or now - self.last_sent_time > 1:
            try:
                niri({"Magnet": {"SetTargets": {"window_id": self.window_id,
                                                "space": "Surface", "rects": rects}}})
                self.sent, self.last_sent_time = rects, now
            except (NiriError, OSError) as e:
                self.window_id = None
                print(f"SetTargets: {e}", file=sys.stderr)
        return True


CSS = "".join(
    f".magnepad-{n} {{ min-width: {n}px; min-height: {n}px; padding: 0; }}"
    for n in (16, 20, 24, 28, 32, 36))


def main():
    app = Adw.Application(application_id=APP_ID)

    def activate(app):
        css = Gtk.CssProvider()
        css.load_from_string(CSS)
        Gtk.StyleContext.add_provider_for_display(
            Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
        Window(app).present()

    app.connect("activate", activate)
    sys.exit(app.run([]))


main()
