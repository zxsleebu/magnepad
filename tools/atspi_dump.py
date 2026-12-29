"""Stage 0 probe: dump the interactive AT-SPI elements of one niri window.

    nix develop -c python3 tools/atspi_dump.py [WINDOW_ID] [--overlay OUT.png] [--all-roles]

Without WINDOW_ID the focused window is used. Prints each target with its
extents in window coordinates (and screen coordinates, which on Wayland are
usually meaningless). --overlay takes a niri screenshot of the window and
draws the rectangles on it, to check by eye that they line up.
"""

import argparse
import json
import subprocess
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

R = Atspi.Role
TARGET_ROLES = {
    R.PUSH_BUTTON, R.TOGGLE_BUTTON, R.CHECK_BOX, R.RADIO_BUTTON, R.LINK,
    R.ENTRY, R.PASSWORD_TEXT, R.COMBO_BOX, R.SPIN_BUTTON, R.SLIDER,
    R.MENU_ITEM, R.CHECK_MENU_ITEM, R.RADIO_MENU_ITEM, R.MENU, R.PAGE_TAB,
    R.LIST_ITEM, R.TREE_ITEM, R.TABLE_CELL,
}
S = Atspi.StateType
W = Atspi.CoordType.WINDOW
SCR = Atspi.CoordType.SCREEN


def niri(*args):
    return json.loads(subprocess.check_output(["niri", "msg", "-j", *args]))


def find_frame(win):
    desktop = Atspi.get_desktop(0)
    apps = [desktop.get_child_at_index(i) for i in range(desktop.get_child_count())]
    apps = [a for a in apps if a is not None]
    by_pid = [a for a in apps if a.get_process_id() == win["pid"]]
    print(f"# AT-SPI apps: {len(apps)}; with pid {win['pid']}: "
          f"{[a.get_name() for a in by_pid]}")
    frames = []
    for app in by_pid:
        for i in range(app.get_child_count()):
            c = app.get_child_at_index(i)
            # Telegram Desktop's (Qt) top level is a "filler", not a frame.
            if c is not None:
                frames.append(c)
    for f in frames:
        st = f.get_state_set()
        print(f"#   frame role={f.get_role_name()} name={f.get_name()!r} "
              f"active={st.contains(S.ACTIVE)} showing={st.contains(S.SHOWING)}")
    title = win.get("title") or ""
    for pick in (
        lambda f: f.get_name() == title,
        lambda f: f.get_state_set().contains(S.ACTIVE),
        lambda f: bool(f.get_name()) and f.get_name() in title,
        lambda f: f.get_state_set().contains(S.SHOWING),
    ):
        for f in frames:
            if pick(f):
                return f
    return frames[0] if frames else None


def frame_mapping(fe, ww, wh):
    """("geometry" | "surface", dx, dy, scale): rect -> (rect + (dx, dy)) * scale.

    Seen so far:
      GTK4:     frame (0,0, geometry size), coords relative to window geometry.
      Firefox:  frame (shadow, shadow, geometry size), coords relative to the surface.
      Qt:       frame (0,0, geometry / QT_SCALE_FACTOR), no CSD, scaled units.
      Chromium: frame (0,0, whole surface incl. asymmetric shadows), surface coords.
    """
    if fe.width and abs(fe.width / ww - fe.height / wh) < 0.005:
        return "geometry", -fe.x, -fe.y, ww / fe.width
    return "surface", -fe.x, -fe.y, 1.0


def walk(root, all_roles, limit=20000):
    out, stack, visited = [], [(root, 0)], 0
    while stack and visited < limit:
        node, depth = stack.pop()
        visited += 1
        try:
            st = node.get_state_set()
            role = node.get_role()
        except Exception:
            continue
        if node is not root and not st.contains(S.SHOWING):
            continue
        if all_roles or role in TARGET_ROLES:
            try:
                e = node.get_extents(W)
                es = node.get_extents(SCR)
            except Exception:
                e = es = None
            if e is not None:
                out.append((node, role, depth, e, es))
        try:
            n = node.get_child_count()
        except Exception:
            n = 0
        for i in reversed(range(min(n, 2000))):
            try:
                c = node.get_child_at_index(i)
            except Exception:
                c = None
            if c is not None:
                stack.append((c, depth + 1))
    return out, visited


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("window_id", nargs="?", type=int)
    ap.add_argument("--overlay")
    ap.add_argument("--all-roles", action="store_true")
    a = ap.parse_args()

    wins = niri("windows")
    win = next((w for w in wins if w["id"] == a.window_id), None) if a.window_id \
        else next((w for w in wins if w["is_focused"]), None)
    if win is None:
        sys.exit("window not found")
    print(f"# niri window {win['id']} pid={win['pid']} app_id={win['app_id']} "
          f"title={win['title']!r} layout={win['layout']}")

    t0 = time.monotonic()
    frame = find_frame(win)
    if frame is None:
        sys.exit("no AT-SPI frame for this pid")
    fe, fs = frame.get_extents(W), frame.get_extents(SCR)
    print(f"# frame {frame.get_name()!r} window-extents=({fe.x},{fe.y},{fe.width},{fe.height}) "
          f"screen-extents=({fs.x},{fs.y},{fs.width},{fs.height})")
    items, visited = walk(frame, a.all_roles)
    dt = time.monotonic() - t0
    print(f"# visited {visited} nodes, {len(items)} targets in {dt * 1000:.0f} ms")
    for node, role, depth, e, es in items:
        name = (node.get_name() or "").replace("\n", " ")[:40]
        print(f"{Atspi.role_get_name(role):16} win=({e.x:5},{e.y:5},{e.width:4},{e.height:4}) "
              f"scr=({es.x:5},{es.y:5}) d={depth:2} {name!r}")

    if a.overlay:
        from PIL import Image, ImageDraw

        shot = a.overlay + ".raw.png"
        subprocess.check_call(["niri", "msg", "action", "screenshot-window", "--id",
                               str(win["id"]), "--write-to-disk", "true", "--path", shot])
        for _ in range(50):
            try:
                img = Image.open(shot).convert("RGB")
                break
            except (FileNotFoundError, OSError):
                time.sleep(0.1)
        else:
            sys.exit("screenshot did not appear")
        ww, wh = win["layout"]["window_size"]
        # The screenshot starts at the surface, which includes CSD shadows; assume
        # them symmetric to draw geometry-relative rects.
        space, dx, dy, k = frame_mapping(fe, ww, wh)
        ox, oy = ((img.size[0] - ww) // 2, (img.size[1] - wh) // 2) if space == "geometry" else (0, 0)
        print(f"# screenshot {img.size}, window_size={(ww, wh)}: {space} dx={dx} dy={dy} scale={k:.3f}")
        d = ImageDraw.Draw(img)
        for _, role, _, e, _ in items:
            if e.width <= 0 or e.height <= 0:
                continue
            color = (255, 0, 0) if role in (R.LINK,) else (0, 200, 0) \
                if role in (R.ENTRY, R.PASSWORD_TEXT) else (255, 0, 255)
            x0, y0 = ox + (e.x + dx) * k, oy + (e.y + dy) * k
            d.rectangle([x0, y0, x0 + e.width * k - 1, y0 + e.height * k - 1], outline=color, width=2)
        img.save(a.overlay)
        print(f"# overlay written to {a.overlay}")


main()
