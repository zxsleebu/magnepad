//! magnepad: finds buttons, links and fields in the focused window through AT-SPI and sends them
//! to the pointer magnet in the patched niri, which makes the touchpad pointer sticky over them.
//!
//! Rescans when niri says the focus or the window's size changed, or when niri dropped the
//! targets (the window scrolled under the pointer), and when the focused application sends an
//! accessibility event (children, bounds or states changed, a page loaded). The first change
//! after a quiet moment is scanned almost at once, so that the magnet follows content changing
//! under a still pointer; a burst of them then waits for a short pause, but never too long.
//! A burst that only changed the children of nodes with nothing to stop on under them, without
//! moving them, is checked with a few questions instead of a scan (see [`scan::settle`]).

mod atspi;
mod niri;
mod scan;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zbus::zvariant::OwnedObjectPath;

const USAGE: &str =
    "usage: magnepad [--model PATH] [--effect NAME] [--params JSON] [-v] [--dry-run]
                [--scan]

  --model PATH   motion model library to load into niri (default $MAGNEPAD_MODEL)
  --effect NAME  pointer effect to load into niri: a shader in $MAGNEPAD_EFFECTS (morph,
                 lift, highlight, goo, ring), a path to one, or none (default: params.json's effect,
                 else lift)
  --params JSON  magnet parameters, e.g. '{\"factor\": 0.5, \"pull\": 0.4}'; missing ones keep
                 the model's defaults (see magnetctl params); ~/.config/magnepad/params.json
                 (saved by magnepad-tune) overrides them
  -v, --verbose  log scans
  --dry-run      log Magnet requests, don't send
  --scan         scan every window once, print what was found and how long it took, and exit

Set MAGNEPAD_GET_MATCHES=0 to compare Chromium scans with the unfiltered walk.
Set MAGNEPAD_UI_CACHE=0 to query browser controls on every scan.";

/// Effect loaded when neither --effect nor params.json name one.
const DEFAULT_EFFECT: &str = "lift";
/// Keys of params.json that aren't magnet parameters: the effect's name, and the parameters of
/// each effect by name.
const EFFECT_KEYS: [&str; 2] = ["effect", "effects"];

/// Apps that send their own exact targets (the tuning playground).
const OWN_TARGETS: &[&str] = &["org.magnepad.Tune"];
/// After a quiet moment, how soon a change is scanned: enough for the rest of its burst of events.
const LEAD: Duration = Duration::from_millis(25);
/// Within a burst, the pause to wait for, and the longest wait since its first event.
const DEBOUNCE: Duration = Duration::from_millis(100);
const MAX_DELAY: Duration = Duration::from_millis(300);
/// Above this many unknown event sources, rescan instead of querying more parents.
const MAX_PARENT_CHECKS: usize = 128;
/// However quiet the changes look, a changing window is scanned in full at least this often:
/// not every change is told (see `Magnepad::scan`), and scanning at every change caught those
/// at the next one.
const FULL_SCAN_EVERY: Duration = Duration::from_secs(3);
const FLAGS: &[&str] = &["enabled", "touchpad", "mouse", "debug"];

static VERBOSE: AtomicBool = AtomicBool::new(false);
static DRY_RUN: AtomicBool = AtomicBool::new(false);
/// $MAGNEPAD_CHECK_SKIPS=1: scan anyway after deciding a scan isn't needed, and say whether it
/// found the same (for testing the decision; the scan's result is what counts).
static CHECK_SKIPS: AtomicBool = AtomicBool::new(false);

macro_rules! log {
    ($($a:tt)*) => {
        if $crate::VERBOSE.load(std::sync::atomic::Ordering::Relaxed) {
            eprintln!($($a)*);
        }
    };
}
pub(crate) use log;

pub enum Msg {
    Niri(Value),
    NiriClosed,
    /// An accessibility event from the application with this bus name, about the node at this
    /// path; `object` for a node's own changes (not a window's or a page's). `member` is the
    /// event's name (ChildrenChanged, StateChanged, Activate...), `change` what ChildrenChanged
    /// changed.
    Atspi {
        sender: String,
        path: OwnedObjectPath,
        object: bool,
        member: String,
        change: Option<atspi::ChildChange>,
    },
    /// A node's role changed; nothing to rescan for, but its remembered role is wrong now.
    RoleChanged {
        sender: String,
        path: OwnedObjectPath,
    },
}

/// A Magnet request to niri (only logged in a dry run).
pub fn magnet(req: Value) -> Result<Value, String> {
    if DRY_RUN.load(Ordering::Relaxed) {
        let s = req.to_string();
        log!("dry run: {}", &s[..s.len().min(200)]);
        return Ok(Value::Null);
    }
    niri::request(&json!({ "Magnet": req }))
}

/// Sends flat {name: value} parameters, as in params.json: the switches, and the numbers the
/// loaded model has, clamped to its ranges. The rest are left out with a warning, so that a
/// file from an older model doesn't stop the newer one.
/// Clamps the values whose names `specs` (a GetParams list) has; returns the rest's names.
fn clamped<'a>(
    specs: &Value,
    values: impl IntoIterator<Item = (&'a String, &'a Value)>,
) -> (serde_json::Map<String, Value>, Vec<&'a str>) {
    let specs: HashMap<&str, &Value> = specs
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m["name"].as_str()?, m)))
        .collect();
    let mut known = serde_json::Map::new();
    let mut unknown = vec![];
    for (k, v) in values {
        if let (Some(spec), Some(x)) = (specs.get(k.as_str()), v.as_f64()) {
            let (lo, hi) = (
                spec["min"].as_f64().unwrap_or(x),
                spec["max"].as_f64().unwrap_or(x),
            );
            known.insert(k.clone(), x.max(lo).min(hi).into());
        } else {
            unknown.push(k.as_str());
        }
    }
    (known, unknown)
}

/// Sends the flags and model parameters in `params`, and the parameters of `effect` from its
/// "effects" entry.
fn set_params(params: &serde_json::Map<String, Value>, effect: Option<&str>) -> Result<(), String> {
    if DRY_RUN.load(Ordering::Relaxed) {
        log!("dry run: params {}", Value::Object(params.clone()));
        return Ok(());
    }
    let reply = niri::request(&json!({"Magnet": "GetParams"}))?;
    let mut flags = serde_json::Map::new();
    let mut model_values = vec![];
    for (k, v) in params {
        if EFFECT_KEYS.contains(&k.as_str()) {
            continue;
        }
        if FLAGS.contains(&k.as_str()) {
            let on = v
                .as_bool()
                .unwrap_or_else(|| v.as_f64().is_some_and(|x| x != 0.0));
            flags.insert(k.clone(), on.into());
        } else {
            model_values.push((k, v));
        }
    }
    let (model, mut skipped) = clamped(&reply["MagnetParams"]["model"], model_values);
    if !skipped.is_empty() {
        skipped.sort();
        eprintln!(
            "the model has no parameters {}; ignoring them",
            skipped.join(", ")
        );
    }
    let saved = effect.and_then(|e| params.get("effects")?.get(e)?.as_object());
    let (effect_params, mut skipped) = clamped(
        &reply["MagnetParams"]["effect"],
        saved.into_iter().flatten(),
    );
    if !skipped.is_empty() {
        skipped.sort();
        eprintln!(
            "the effect has no parameters {}; ignoring them",
            skipped.join(", ")
        );
    }
    flags.insert("model".into(), model.into());
    flags.insert("effect".into(), effect_params.into());
    niri::request(&json!({"Magnet": {"SetParams": flags}}))?;
    Ok(())
}

/// Path of the effect called `name`: a shader in $MAGNEPAD_EFFECTS, or a path.
fn effect_path(name: &str) -> Result<String, String> {
    if name.contains('/') {
        return Ok(name.to_owned());
    }
    let dir = std::env::var("MAGNEPAD_EFFECTS")
        .map_err(|_| format!("effect {name}: $MAGNEPAD_EFFECTS isn't set; give a path"))?;
    Ok(format!("{dir}/{name}.frag"))
}

fn config_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(Into::into)
        .unwrap_or_else(|| {
            std::path::Path::new(&std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("magnepad").join("params.json")
}

/// Event sources in the focused window when several windows share a bus name.
struct WindowNodes {
    bus: String,
    seen: HashSet<OwnedObjectPath>,
    filtered_parents: HashSet<OwnedObjectPath>,
    /// Unknown sources to check together at the next scan deadline.
    pending: HashSet<OwnedObjectPath>,
}

impl WindowNodes {
    /// GetMatches only skips direct children. A previously hidden row sending
    /// Showing or BoundsChanged belongs here if its parent was filtered here.
    /// If a source disappeared or the browser didn't answer, rescan to be safe.
    async fn changed(&mut self, bus: &atspi::Bus) -> bool {
        let sources: Vec<_> = self
            .pending
            .drain()
            .map(|path| atspi::Obj {
                bus: self.bus.clone(),
                path,
            })
            .collect();
        let asks: Vec<_> = sources.iter().map(|o| (o, atspi::Ask::Parent)).collect();
        bus.batch(&asks)
            .await
            .into_iter()
            .any(|answer| self.matches_parent(answer))
    }

    fn matches_parent(&self, answer: Option<atspi::Answer>) -> bool {
        match answer {
            Some(atspi::Answer::Parent(p)) => {
                p.path.as_str() == atspi::NULL
                    || (p.bus == self.bus && self.filtered_parents.contains(&p.path))
            }
            _ => true,
        }
    }
}

/// What a scan of a window depends on, or that hints at new content, that isn't the same in
/// its new state. niri sends the whole window again for any change, also for one that has nothing
/// to do with what is in it (when it was last focused, its workspace, its place there).
fn changed_fields(old: Option<&Value>, new: &Value) -> Vec<&'static str> {
    let same = |k: &str, old: &Value| match k {
        // Targets are relative to the window: moving it changes nothing.
        "size" => old["layout"]["window_size"] == new["layout"]["window_size"],
        k => old[k] == new[k],
    };
    ["title", "app_id", "pid", "size"]
        .into_iter()
        .filter(|&k| old.is_none_or(|old| !same(k, old)))
        .collect()
}

struct Magnepad {
    bus: atspi::Bus,
    windows: HashMap<u64, Value>,
    focused: Option<u64>,
    /// When the pending scan runs, and when the first trigger since the last scan came.
    due: Option<(Instant, Instant)>,
    /// When the last scan ran.
    last_scan: Option<Instant>,
    sent_for: Option<u64>,
    /// What was last sent for `sent_for`, so the same isn't sent again.
    sent: (&'static str, Vec<[f64; 4]>),
    nodes: Option<WindowNodes>,
    /// The focused window's top level node and how many its application has, as last found:
    /// (window id, node, count). Kept while it has a box and nothing that picked it changed.
    frame: Option<(u64, atspi::Obj, usize)>,
    /// Browser controls from a recent complete walk of the focused frame.
    ui: Option<scan::UiCache>,
    /// The focused window's nodes from its last complete scan: (window id, its size, tree).
    tree: Option<(u64, (f64, f64), scan::Tree)>,
    /// The nodes whose children changed since the last scan, while nothing else did.
    burst: Option<Vec<OwnedObjectPath>>,
    /// The last scan found what was sent before it.
    settled: bool,
    /// When the focused window was last scanned in full.
    full_scan: Option<Instant>,
}

impl Magnepad {
    fn on_niri_event(&mut self, ev: Value) {
        // The first line is the {"Ok": "Handled"} reply.
        let Some((kind, data)) = ev.as_object().and_then(|m| m.iter().next()) else {
            return;
        };
        match kind.as_str() {
            "WindowsChanged" => {
                let wins = data["windows"].as_array().cloned().unwrap_or_default();
                let focused = wins
                    .iter()
                    .find(|w| w["is_focused"] == true)
                    .and_then(|w| w["id"].as_u64());
                self.windows = wins
                    .into_iter()
                    .filter_map(|w| Some((w["id"].as_u64()?, w)))
                    .collect();
                // Titles may have changed.
                self.frame = None;
                self.set_focus(focused);
            }
            "WindowOpenedOrChanged" => {
                let w = data["window"].clone();
                let Some(id) = w["id"].as_u64() else { return };
                let focused = w["is_focused"] == true;
                // The top level was picked by the title.
                let changed = changed_fields(self.windows.get(&id), &w);
                if changed.contains(&"title") && self.frame.as_ref().is_some_and(|f| f.0 == id) {
                    self.frame = None;
                }
                self.windows.insert(id, w);
                if focused {
                    self.set_focus(Some(id));
                }
                // Becoming focused has its own scan (see `set_focus`).
                if self.focused == Some(id) && !changed.is_empty() {
                    self.ui = None;
                    self.trigger(&format!("window changed: {}", changed.join(", ")), None);
                }
            }
            "WindowClosed" => {
                if let Some(id) = data["id"].as_u64() {
                    self.windows.remove(&id);
                    if self.frame.as_ref().is_some_and(|f| f.0 == id) {
                        self.frame = None;
                    }
                    if self.tree.as_ref().is_some_and(|t| t.0 == id) {
                        self.tree = None;
                    }
                }
            }
            "WindowFocusChanged" => self.set_focus(data["id"].as_u64()),
            "MagnetTargetsStale" => {
                // niri dropped them: the window scrolled under the pointer.
                if data["window_id"].as_u64() == self.focused {
                    self.sent_for = None;
                    self.trigger("scroll", None);
                }
            }
            "WindowLayoutsChanged" => {
                for change in data["changes"].as_array().into_iter().flatten() {
                    let (Some(id), layout) = (change[0].as_u64(), &change[1]) else {
                        continue;
                    };
                    if let Some(w) = self.windows.get_mut(&id) {
                        let resized = w["layout"]["window_size"] != layout["window_size"];
                        w["layout"] = layout.clone();
                        if self.focused == Some(id) && resized {
                            self.ui = None;
                            self.trigger("layout", None);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn set_focus(&mut self, id: Option<u64>) {
        if id == self.focused {
            return;
        }
        self.focused = id;
        self.ui = None;
        self.frame = None;
        self.nodes = None;
        self.tree = None;
        // Only the window we sent for: others (magnepad-tune) send their own.
        if let Some(old) = self.sent_for.take() {
            let _ = niri::set_targets(old, "Geometry", &[]);
        }
        self.trigger("focus", None);
    }

    fn on_atspi_event(
        &mut self,
        sender: &str,
        path: &OwnedObjectPath,
        object: bool,
        member: &str,
        change: Option<atspi::ChildChange>,
    ) {
        let Some(id) = self.focused else { return };
        let Some(pid) = self.windows.get(&id).and_then(|w| w["pid"].as_u64()) else {
            return;
        };
        if self.bus.block_on(self.bus.pid(sender)).map(u64::from) != Some(pid) {
            return;
        }
        // Another of its windows became active, or it got or lost a top level: the window's
        // top level may be another one now.
        let tops_changed = member == "ChildrenChanged" && path.as_str() == atspi::ROOT;
        if (member == "Activate" || tops_changed)
            && self.frame.as_ref().is_some_and(|f| f.1.bus == sender)
        {
            self.frame = None;
        }
        // Ignore background windows. Top-level changes themselves must refresh
        // the window count even though the application root isn't in the walk.
        if let Some(nodes) = &mut self.nodes {
            if object && !tops_changed && nodes.bus == sender && !nodes.seen.contains(path) {
                if nodes.filtered_parents.is_empty() || self.burst.is_none() {
                    return;
                }
                // Bound the work even if the browser floods us with new paths.
                if nodes.pending.len() < MAX_PARENT_CHECKS || nodes.pending.contains(path) {
                    nodes.pending.insert(path.clone());
                    if self.due.is_none() {
                        self.schedule("check filtered children");
                    }
                    return;
                }
                self.ui = None;
                self.trigger("many unknown nodes", None);
                return;
            }
        }
        // Keep browser controls only for changes known to be inside a page.
        // Unknown rows confirmed by WindowNodes above are page children too.
        if self.ui.is_some()
            && !(object
                && self.tree.as_ref().is_some_and(|(_, _, tree)| {
                    tree.bus == sender
                        && tree.nodes.get(path).is_some_and(|node| node.doc_depth > 0)
                }))
        {
            self.ui = None;
        }
        let quiet = member == "ChildrenChanged"
            && (self.tree.as_ref()).is_some_and(|(w, _, t)| *w == id && t.bus == sender);
        let why = match &change {
            Some(c) => format!(
                "{member} {} {} under {}",
                if c.added { "add" } else { "remove" },
                c.child.as_ref().map_or("?", |c| c.path.as_str()),
                path.as_str()
            ),
            None => member.to_owned(),
        };
        self.trigger(&why, quiet.then(|| path.clone()));
    }

    /// Schedules a scan; `children_of` is the node whose children changed, for an event that
    /// only says that.
    fn trigger(&mut self, why: &str, children_of: Option<OwnedObjectPath>) {
        match (children_of, &mut self.burst) {
            (Some(p), Some(parents)) => {
                if !parents.contains(&p) {
                    parents.push(p);
                }
            }
            _ => self.burst = None,
        }
        self.schedule(why);
    }

    fn schedule(&mut self, why: &str) {
        let now = Instant::now();
        let due = match self.due {
            // The first change after a quiet moment: scan right away.
            None if self.last_scan.is_none_or(|t| now - t >= DEBOUNCE) => (now + LEAD, now),
            None => (now + DEBOUNCE, now),
            // A quick scan is coming anyway.
            Some((at, first)) if at <= first + LEAD => return,
            // Wait for a pause in the burst, but not past MAX_DELAY since it began.
            Some((_, first)) => ((now + DEBOUNCE).min(first + MAX_DELAY), first),
        };
        log!("trigger: {why}");
        self.due = Some(due);
    }

    fn scan(&mut self) {
        self.due = None;
        // An unconditional scan already covers pending events. Otherwise a
        // change in a filtered list must also rule out a quiet-tree shortcut.
        if let (Some(parents), Some(nodes)) = (&self.burst, &mut self.nodes) {
            if !nodes.pending.is_empty() {
                if self.bus.block_on(nodes.changed(&self.bus)) {
                    self.burst = None;
                } else if parents.is_empty() {
                    return;
                }
            }
        }
        self.last_scan = Some(Instant::now());
        let burst = self.burst.replace(vec![]);
        let Some((id, win)) = self
            .focused
            .and_then(|id| Some((id, self.windows.get(&id)?)))
        else {
            return;
        };
        if OWN_TARGETS.contains(&win["app_id"].as_str().unwrap_or("")) {
            return;
        }
        let app_id = win["app_id"].as_str().unwrap_or("").to_owned();
        let size = &win["layout"]["window_size"];
        let size = size[0].as_f64().zip(size[1].as_f64());

        // Only children changed under nodes with nothing to stop on: maybe no scan is needed.
        // Not right after the targets changed, though: not every change is told (atk-bridge
        // says nothing of the children of a node that manages its descendants), and a page
        // that just changed often goes on changing for a moment (T3 Code's timeline dropped
        // rows after a scroll without a word), which the next scan would have caught.
        let mut boxes = vec![];
        let mut checking = false;
        if let (Some(parents), Some((window, tree_size, tree))) = (burst, &mut self.tree) {
            let same_window = *window == id && size == Some(*tree_size);
            let old_scan = self
                .full_scan
                .is_none_or(|t| t.elapsed() >= FULL_SCAN_EVERY);
            if !parents.is_empty() && same_window && self.sent_for == Some(id) && !self.settled {
                log!("window {id} ({app_id}): scanning: the targets just changed");
            } else if !parents.is_empty() && same_window && self.sent_for == Some(id) && old_scan {
                log!("window {id} ({app_id}): scanning: the last full scan is old");
            } else if !parents.is_empty() && same_window && self.sent_for == Some(id) {
                match self.bus.block_on(scan::settle(&self.bus, tree, &parents)) {
                    scan::Settled::Same {
                        added,
                        removed,
                        calls,
                    } => {
                        log!(
                            "window {id} ({app_id}): no scan, children of {} nodes changed \
                             with nothing to stop on ({} new, {} gone, {calls} calls)",
                            parents.len(),
                            added.len(),
                            removed.len()
                        );
                        if let Some(nodes) = &mut self.nodes {
                            for p in &removed {
                                nodes.seen.remove(p);
                            }
                            nodes.seen.extend(added);
                        }
                        if !CHECK_SKIPS.load(Ordering::Relaxed) {
                            return;
                        }
                        checking = true;
                    }
                    scan::Settled::Scan { why, boxes: b } => {
                        log!("window {id} ({app_id}): scanning: {why}");
                        boxes = b;
                    }
                }
            }
        }

        let cached = (self.frame.as_ref())
            .filter(|f| f.0 == id)
            .map(|f| (f.1.clone(), f.2));
        if checking {
            self.ui = None;
        }
        match self
            .bus
            .block_on(scan_window(&self.bus, win, cached, &mut self.ui))
        {
            Err(why) => {
                log!("window {id} ({app_id}): {why}");
                self.nodes = None;
                self.ui = None;
                self.frame = None;
                self.tree = None;
                self.settled = false;
                if self.sent_for == Some(id) {
                    let _ = niri::set_targets(id, "Geometry", &[]);
                    self.sent_for = None;
                }
            }
            Ok((s, frame, tops)) => {
                self.full_scan = self.ui.as_ref().map(|ui| ui.since).or(self.last_scan);
                let fresh = self.sent_for != Some(id) || self.sent != (s.space, s.rects.clone());
                if checking {
                    let old = self.tree.as_ref().map(|t| &t.2);
                    match (
                        fresh,
                        s.tree.as_ref().zip(old).map(|(a, b)| same_tree(a, b)),
                    ) {
                        (false, Some(Ok(()))) => eprintln!("skip check: window {id}: same"),
                        (fresh, tree) => eprintln!(
                            "skip check: window {id}: DIFFERENT: targets {}, nodes {}",
                            if fresh { "differ" } else { "same" },
                            match tree {
                                Some(Ok(())) => "same".to_owned(),
                                Some(Err(e)) => e,
                                None => "not compared (no tree)".to_owned(),
                            }
                        ),
                    }
                }
                log!(
                    "window {id} ({app_id}): {} targets{}, {} nodes, {} ms, {}",
                    s.rects.len(),
                    if fresh { "" } else { " (unchanged)" },
                    s.visited,
                    s.time.as_millis(),
                    s.space
                );
                self.nodes = (tops > 1).then(|| WindowNodes {
                    bus: frame.bus.clone(),
                    seen: s.seen,
                    filtered_parents: s.filtered_parents,
                    pending: HashSet::new(),
                });
                let old = self.tree.take().filter(|t| t.0 == id).map(|t| t.2);
                self.tree = s.tree.zip(size).map(|(mut tree, size)| {
                    tree.keep_boxes(old.as_ref(), boxes);
                    (id, size, tree)
                });
                self.frame = Some((id, frame, tops));
                self.settled = !fresh;
                if fresh {
                    if let Err(e) = niri::set_targets(id, s.space, &s.rects) {
                        eprintln!("can't send targets: {e}");
                    }
                    self.sent_for = Some(id);
                    self.sent = (s.space, s.rects);
                }
            }
        }
    }

    fn run(&mut self, rx: mpsc::Receiver<Msg>) {
        loop {
            let msg = match self.due {
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                Some((at, _)) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
            };
            match msg {
                Ok(Msg::Niri(ev)) => self.on_niri_event(ev),
                Ok(Msg::Atspi {
                    sender,
                    path,
                    object,
                    member,
                    change,
                }) => self.on_atspi_event(&sender, &path, object, &member, change),
                Ok(Msg::RoleChanged { sender, path }) => {
                    self.bus.forget_role(&sender, &path);
                    if self.frame.as_ref().is_some_and(|f| f.1.bus == sender) {
                        self.ui = None;
                    }
                }
                Ok(Msg::NiriClosed) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => self.scan(),
            }
        }
    }
}

/// Whether two trees of a window hold the same nodes, each under the same parent and equally
/// plain (for $MAGNEPAD_CHECK_SKIPS); else what differs.
fn same_tree(a: &scan::Tree, b: &scan::Tree) -> Result<(), String> {
    fn only<'a>(x: &'a scan::Tree, y: &scan::Tree) -> Vec<&'a str> {
        let mut v: Vec<&str> = (x.nodes.keys())
            .filter(|p| !y.nodes.contains_key(*p))
            .map(|p| p.as_str())
            .collect();
        v.sort();
        v.truncate(5);
        v
    }
    let (in_a, in_b) = (only(a, b), only(b, a));
    if !in_a.is_empty() || !in_b.is_empty() {
        return Err(format!(
            "only in the scan {in_a:?}, only in the kept tree {in_b:?}"
        ));
    }
    for (p, n) in &a.nodes {
        let m = &b.nodes[p];
        if n.parent != m.parent || n.inert != m.inert || n.doc_depth != m.doc_depth {
            return Err(format!(
                "{}: parent {:?}/{:?}, plain {}/{}",
                p.as_str(),
                n.parent.as_ref().map(|p| p.as_str()),
                m.parent.as_ref().map(|p| p.as_str()),
                n.inert,
                m.inert
            ));
        }
    }
    Ok(())
}

/// The scan, the window's top level node and how many top levels its application has.
/// `cached` is the top level found the last time, used again while it has a box: what made it
/// the window's (its name, being active, the application's top levels) changing drops it.
async fn scan_window(
    bus: &atspi::Bus,
    win: &Value,
    cached: Option<(atspi::Obj, usize)>,
    ui: &mut Option<scan::UiCache>,
) -> Result<(scan::Scan, atspi::Obj, usize), &'static str> {
    let size = &win["layout"]["window_size"];
    let (ww, wh) = (
        size[0].as_f64().ok_or("no size")?,
        size[1].as_f64().ok_or("no size")?,
    );
    let pid = win["pid"].as_u64().ok_or("no pid")? as u32;
    if let Some((frame, tops)) = cached {
        let t0 = Instant::now();
        let fe = bus.one(&frame, atspi::Ask::Extents).await;
        if let Some(fe) = fe.and_then(|a| a.extents()).filter(|e| e.w > 0 && e.h > 0) {
            let scan = scan::collect(bus, &frame, fe, ww, wh, t0, ui).await;
            return Ok((scan, frame, tops));
        }
    }
    *ui = None;
    let (frame, tops) = bus
        .find_frame(pid, win["title"].as_str().unwrap_or(""))
        .await
        .ok_or("no AT-SPI frame")?;
    let t0 = Instant::now();
    let fe = bus.one(&frame, atspi::Ask::Extents).await;
    let fe = fe.and_then(|a| a.extents()).ok_or("scan failed")?;
    let scan = scan::collect(bus, &frame, fe, ww, wh, t0, ui).await;
    Ok((scan, frame, tops))
}

/// --scan: every window once.
fn scan_all(bus: &atspi::Bus) -> Result<(), String> {
    let wins = niri::request(&json!("Windows"))?;
    for win in wins["Windows"].as_array().into_iter().flatten() {
        let app_id = win["app_id"].as_str().unwrap_or("");
        match bus.block_on(scan_window(bus, win, None, &mut None)) {
            Err(why) => println!("{app_id}: {why}"),
            Ok((s, _, tops)) => {
                println!(
                    "{app_id}: {} targets, {} nodes, {:.1} ms, {} x{:.3}, {tops} top levels",
                    s.rects.len(),
                    s.visited,
                    s.time.as_secs_f64() * 1000.0,
                    s.space,
                    s.scale
                );
                log!("  {}", json!(s.rects));
            }
        }
    }
    Ok(())
}

fn main() {
    let mut model = std::env::var("MAGNEPAD_MODEL")
        .ok()
        .filter(|m| !m.is_empty());
    let mut effect = None;
    let mut params = serde_json::Map::new();
    let mut scan_once = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model" => model = args.next(),
            "--effect" => {
                effect = Some(args.next().unwrap_or_else(|| fail("--effect needs a name")))
            }
            "--params" => match args.next().as_deref().map(serde_json::from_str::<Value>) {
                Some(Ok(Value::Object(m))) => params = m,
                _ => fail("--params needs a JSON object"),
            },
            "-v" | "--verbose" => VERBOSE.store(true, Ordering::Relaxed),
            "--dry-run" => {
                DRY_RUN.store(true, Ordering::Relaxed);
                VERBOSE.store(true, Ordering::Relaxed);
            }
            "--scan" => scan_once = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            _ => fail(&format!("unknown argument {arg}")),
        }
    }

    if std::env::var("MAGNEPAD_CHECK_SKIPS").is_ok_and(|v| v == "1") {
        CHECK_SKIPS.store(true, Ordering::Relaxed);
    }
    let addr = atspi::address().unwrap_or_else(|e| fail(&format!("no accessibility bus: {e}")));
    let bus = atspi::Bus::new(&addr).unwrap_or_else(|e| fail(&format!("accessibility bus: {e}")));
    if let Err(e) = atspi::enable_accessibility() {
        eprintln!("can't turn accessibility on: {e}");
    }
    if scan_once {
        if let Err(e) = scan_all(&bus) {
            fail(&e);
        }
        return;
    }

    let config = config_path();
    match std::fs::read_to_string(&config) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => {
                params.extend(m);
                log!("params from {}", config.display());
            }
            _ => eprintln!("ignoring {}: not a JSON object", config.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("ignoring {}: {e}", config.display()),
    }
    if let Some(path) = model.filter(|_| !DRY_RUN.load(Ordering::Relaxed)) {
        match magnet(json!({"LoadModel": {"path": path}})) {
            Ok(_) => log!("model from {path}"),
            // Keep going: targets still show with debug on, and magnetctl load can fix it.
            Err(e) => eprintln!("can't load the model: {e}"),
        }
    }
    let effect = effect
        .or_else(|| match params.get("effect") {
            Some(Value::String(e)) => Some(e.clone()),
            Some(Value::Null) => Some(String::from("none")),
            _ => None,
        })
        .unwrap_or_else(|| String::from(DEFAULT_EFFECT));
    let effect = (effect != "none" && !effect.is_empty()).then_some(effect);
    if !DRY_RUN.load(Ordering::Relaxed) {
        let path = effect.as_deref().map(effect_path).transpose();
        match path.and_then(|path| magnet(json!({"LoadEffect": {"path": path}})).map(|_| path)) {
            Ok(Some(path)) => log!("effect from {path}"),
            Ok(None) => log!("no effect"),
            Err(e) => eprintln!("can't load the effect: {e}"),
        }
    }
    if let Err(e) = set_params(&params, effect.as_deref()) {
        eprintln!("can't set the parameters: {e}");
    }

    let (tx, rx) = mpsc::channel();
    let events_tx = tx.clone();
    std::thread::spawn(move || {
        if let Err(e) = atspi::listen(&addr, events_tx) {
            eprintln!("accessibility events: {e}");
        }
    });
    std::thread::spawn(move || niri::events(tx));
    let mut m = Magnepad {
        bus,
        windows: HashMap::new(),
        focused: None,
        due: None,
        last_scan: None,
        sent_for: None,
        sent: ("Geometry", vec![]),
        nodes: None,
        frame: None,
        ui: None,
        tree: None,
        burst: Some(vec![]),
        settled: false,
        full_scan: None,
    };
    m.run(rx);
    let _ = magnet(json!("ClearTargets"));
    // Only reached when niri went away; let systemd restart us.
    std::process::exit(1);
}

fn fail(msg: &str) -> ! {
    eprintln!("magnepad: {msg}\n\n{USAGE}");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_window_change_that_matters_is_told() {
        let old = json!({"id": 1, "title": "a", "pid": 2, "app_id": "x", "is_urgent": false,
            "focus_timestamp": {"secs": 1}, "layout": {"window_size": [10, 20]}});
        let mut new = old.clone();
        new["focus_timestamp"]["secs"] = json!(2);
        new["is_urgent"] = json!(true);
        new["layout"]["pos_in_scrolling_layout"] = json!([2, 1]);
        assert!(changed_fields(Some(&old), &new).is_empty());
        new["title"] = json!("(1) a");
        assert_eq!(changed_fields(Some(&old), &new), ["title"]);
        new["layout"]["window_size"] = json!([10, 30]);
        assert_eq!(changed_fields(Some(&old), &new), ["title", "size"]);
        assert_eq!(changed_fields(None, &new).len(), 4);
    }

    #[test]
    fn a_hidden_row_only_triggers_its_own_window() {
        let path = |s: &str| OwnedObjectPath::try_from(s.to_owned()).unwrap();
        let nodes = WindowNodes {
            bus: ":1.4".into(),
            seen: HashSet::from([path("/list"), path("/toolbar")]),
            filtered_parents: HashSet::from([path("/list")]),
            pending: HashSet::new(),
        };
        let parent = |bus: &str, p: &str| {
            Some(atspi::Answer::Parent(atspi::Obj {
                bus: bus.to_owned(),
                path: path(p),
            }))
        };
        assert!(nodes.matches_parent(parent(":1.4", "/list")));
        assert!(!nodes.matches_parent(parent(":1.4", "/other_window/list")));
        assert!(!nodes.matches_parent(parent(":1.4", "/toolbar")));
        assert!(!nodes.matches_parent(parent(":1.5", "/list")));
        // The node vanished or the call failed. Don't drop a possible change.
        assert!(nodes.matches_parent(parent(":1.4", atspi::NULL)));
        assert!(nodes.matches_parent(None));
    }
}
