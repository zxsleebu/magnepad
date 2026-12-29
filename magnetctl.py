"""magnetctl: talk to the pointer magnet in patched niri over its IPC socket.

    magnetctl params                show the current parameters (the model's and the effect's
                                    ones are listed with their range)
    magnetctl params [NAME=VALUE ...] [--on | --off] [--mouse | --no-mouse]
                     [--touchpad | --no-touchpad] [--debug | --no-debug]
                                    change only the given ones, e.g. factor=0.4 pull_gain=3
    magnetctl load PATH             load the motion model from a library, e.g. after
                                    cargo build --release in model/:
                                    magnetctl load model/target/release/libmagnepad_model.so
    magnetctl effect NAME|PATH|none load the pointer effect: a shader in $MAGNEPAD_EFFECTS
                                    (morph, lift, highlight, goo, ring) or a path to one
    magnetctl debug                 toggle drawing targets and the pull over the screen
    magnetctl state                 what the magnet did on the last touchpad motion
    magnetctl rect WINDOW_ID X Y W H [--space surface|geometry]
    magnetctl test [WINDOW_ID]     one 300x200 target in the middle of the window
    magnetctl clear
"""

import argparse
import json
import os
import socket
import sys


def request(req):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(os.environ["NIRI_SOCKET"])
        s.sendall(json.dumps(req).encode() + b"\n")
        reply = json.loads(s.makefile().readline())
    if "Err" in reply:
        sys.exit(f"niri: {reply['Err']}")
    return reply["Ok"]


def set_targets(window_id, space, rects):
    return request({"Magnet": {"SetTargets": {
        "window_id": window_id, "space": space.capitalize(),
        "rects": [dict(zip("xywh", r)) for r in rects],
    }}})


def main():
    ap = argparse.ArgumentParser(prog="magnetctl")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("params")
    p.add_argument("values", nargs="*", metavar="NAME=VALUE")
    for name, flag in (("on", "enabled"), ("mouse", "mouse"), ("touchpad", "touchpad"),
                       ("debug", "debug")):
        p.add_argument(f"--{name}", dest=flag, action="store_true", default=None)
        p.add_argument("--off" if name == "on" else f"--no-{name}", dest=flag,
                       action="store_false")
    r = sub.add_parser("rect")
    r.add_argument("window_id", type=int)
    r.add_argument("xywh", type=float, nargs=4)
    r.add_argument("--space", choices=["surface", "geometry"], default="geometry")
    t = sub.add_parser("test")
    t.add_argument("window_id", type=int, nargs="?")
    sub.add_parser("clear")
    lo = sub.add_parser("load")
    lo.add_argument("path")
    ef = sub.add_parser("effect")
    ef.add_argument("name")
    sub.add_parser("debug")
    sub.add_parser("state")
    a = ap.parse_args()

    if a.cmd == "params":
        update = {k: v for k in ("enabled", "touchpad", "mouse", "debug")
                  if (v := getattr(a, k)) is not None}
        params = request({"Magnet": "GetParams"})["MagnetParams"]
        # Effect parameters by their names; the rest (and a name both share) go to the model.
        effect_names = ({m["name"] for m in params.get("effect", [])}
                        - {m["name"] for m in params["model"]})
        model, effect = {}, {}
        for item in a.values:
            name, eq, value = item.partition("=")
            if not eq:
                sys.exit(f"expected NAME=VALUE, got {item!r}")
            (effect if name in effect_names else model)[name] = float(value)
        if update or model or effect:
            request({"Magnet": {"SetParams": {**update, "model": model, "effect": effect}}})
            params = request({"Magnet": "GetParams"})["MagnetParams"]
        for k in ("enabled", "touchpad", "mouse", "debug", "model_path", "effect_path"):
            print(f"{k:16} {params.get(k)}")
        for m in params["model"] + params.get("effect", []):
            print(f"{m['name']:16} {m['value']:<8g} [{m['min']:g}, {m['max']:g}]  {m['label']}")
    elif a.cmd == "load":
        print(request({"Magnet": {"LoadModel": {"path": os.path.abspath(a.path)}}}))
    elif a.cmd == "effect":
        if a.name == "none":
            path = None
        elif "/" in a.name:
            path = os.path.abspath(a.name)
        else:
            path = os.path.join(os.environ.get("MAGNEPAD_EFFECTS", "effects"), a.name + ".frag")
        print(request({"Magnet": {"LoadEffect": {"path": path}}}))
    elif a.cmd == "rect":
        print(set_targets(a.window_id, a.space, [a.xywh]))
    elif a.cmd == "test":
        wins = request("Windows")["Windows"]
        win = next(w for w in wins if (w["id"] == a.window_id if a.window_id else w["is_focused"]))
        ww, wh = win["layout"]["window_size"]
        print(f"window {win['id']} ({win['app_id']}): target ({ww / 2 - 150}, {wh / 2 - 100}, 300, 200)")
        print(set_targets(win["id"], "geometry", [(ww / 2 - 150, wh / 2 - 100, 300, 200)]))
    elif a.cmd == "debug":
        debug = not request({"Magnet": "GetParams"})["MagnetParams"]["debug"]
        request({"Magnet": {"SetParams": {"debug": debug}}})
        print("debug", "on" if debug else "off")
    elif a.cmd == "state":
        for k, v in request({"Magnet": "GetState"})["MagnetState"].items():
            print(f"{k:10} {v}")
    elif a.cmd == "clear":
        print(request({"Magnet": "ClearTargets"}))


main()
