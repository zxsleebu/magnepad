//! Walking a window's tree for the things to stop on.
//!
//! The tree is walked level by level, usually in two batches (states and roles, then boxes
//! and children). On Chromium pages a child count can precede the child list so the browser
//! can filter long lists before sending them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use zbus::zvariant::OwnedObjectPath;

use crate::atspi::*;

const TARGET_ROLES: &[u32] = &[
    PUSH_BUTTON,
    TOGGLE_BUTTON,
    CHECK_BOX,
    RADIO_BUTTON,
    LINK,
    ENTRY,
    PASSWORD_TEXT,
    COMBO_BOX,
    SPIN_BUTTON,
    SLIDER,
    MENU_ITEM,
    CHECK_MENU_ITEM,
    RADIO_MENU_ITEM,
    MENU,
    PAGE_TAB,
    LIST_ITEM,
    TREE_ITEM,
];
/// Targets that have targets inside them; under the rest there is nothing to stop on.
const CONTAINER_ROLES: &[u32] = &[LIST_ITEM, TREE_ITEM, PAGE_TAB, MENU];
/// Drawn parts with nothing to stop on inside, so their children aren't asked for. Not text
/// (Chromium puts links under static text), images (an image map has links) or labels (GTK4
/// puts a label's links under it).
const LEAF_ROLES: &[u32] = &[ICON, SEPARATOR, SCROLL_BAR, PROGRESS_BAR];
/// Asked of every node of a level at once; boxes only in Qt.
const FIRST_ASKS: [Ask; 3] = [Ask::States, Ask::Role, Ask::Extents];
const MAX_NODES: usize = 5000;
const MAX_SCAN: Duration = Duration::from_millis(1500);
const MAX_CHILDREN: usize = 1000;
/// From this length on, use Collection even on the first walk.
const MIN_COLLECTION_CHILDREN: usize = 128;
/// Smaller is squashed rather than small: the buttons of a toolbar collapsed by userChrome.css.
const MIN_SIZE: f64 = 10.0;
/// A target this big is a container (Telegram message bubbles, whole lists), not something to
/// stop on.
const MAX_AREA_FRACTION: f64 = 0.12;
/// A row this wide (Telegram messages and chats, file lists in details view) tiles the window
/// with its neighbours, so the pointer would always be inside one: the whole list gets slower and
/// nothing pulls. Buttons inside such rows still count.
const MAX_ROW_FRACTION: f64 = 0.6;
/// A strip no thicker than this along most of the window (`MIN_STRIP_SPAN` of its height or
/// width) is a handle for resizing a pane (T3 Code's sidebar, a browser's sidebar splitter), not
/// something aimed at: it stands in the way of everything next to it, and the pointer crossing it
/// would turn into a strip as tall as the window.
const MAX_STRIP_THICKNESS: f64 = 32.0;
const MIN_STRIP_SPAN: f64 = 0.6;
/// Siblings checked for one drawn over another; more than this is a list, not layers.
const MAX_LAYER_SIBLINGS: usize = 40;
/// A box after the page's own in its body larger than this part of it is the page's own too
/// (an app rendered after a skip link), not a layer over it.
const MAX_PAGE_LAYER_FRACTION: f64 = 0.6;
/// How deep under the frame the window's body is looked for (see [`body_scale`]): Chromium's is
/// the third panel down.
const MAX_BODY_DEPTH: usize = 4;
/// The body is at least this part of the frame each way; the rest is the frame's shadows.
const MIN_BODY_FRACTION: f64 = 0.75;
/// Scales closer to 1 than this are 1: boxes are whole units, so measured ones are a little off.
const SAME_SCALE: f64 = 0.01;
/// The same for a page's scale, measured from its view's box, which it may sit a pixel inside.
const SAME_PAGE_SCALE: f64 = 0.02;
/// Two targets on a page overlapping by this part of the smaller, neither inside the other, mean
/// something there is laid over the rest (see `under_overlays`).
const MIN_OVERLAP: f64 = 0.3;
/// A sibling this much covered by its siblings is out of the page's flow, laid over them.
const MIN_OVERLAY_COVER: f64 = 0.9;
/// An empty sibling covering this much of its siblings is a backdrop.
const MIN_BACKDROP_COVER: f64 = 0.95;
/// More targets than this aren't compared pair by pair.
const MAX_OVERLAP_TARGETS: usize = 1500;
/// Generic boxes (a <div>), which a backdrop is.
const SECTION: u32 = 85;
const PANEL: u32 = 39;
/// A change checked without a scan (see [`settle`]): at most this many nodes whose children
/// changed, and this many new children among them; more is a real change, worth a scan.
const MAX_QUIET_PARENTS: usize = 4;
const MAX_NEW_CHILDREN: usize = 8;

pub struct Scan {
    pub space: &'static str,
    /// x, y, w, h in `space`.
    pub rects: Vec<[f64; 4]>,
    /// `space`'s units per unit of the window's own (outside its pages).
    pub scale: f64,
    pub visited: usize,
    pub time: Duration,
    /// Every node visited, for telling the window's events from other windows' of the same
    /// application.
    pub seen: HashSet<OwnedObjectPath>,
    /// Direct children omitted by GetMatches can still send events when they appear.
    pub filtered_parents: HashSet<OwnedObjectPath>,
    /// The nodes and what's under them, when the walk went everywhere (not Qt, not cut short).
    pub tree: Option<Tree>,
}

/// A window's nodes as the last complete walk found them, for telling apart the changes that
/// can't add, remove or move a target (an elapsed-time counter ticking).
pub struct Tree {
    pub bus: String,
    pub nodes: HashMap<OwnedObjectPath, NodeInfo>,
}

pub struct NodeInfo {
    pub parent: Option<OwnedObjectPath>,
    pub kids: Vec<OwnedObjectPath>,
    pub doc_depth: u8,
    /// Nothing under it (itself included) could change what is found: everything answered and
    /// showing, no target (whatever its size), no toolbar, no page, and nothing at the page
    /// levels whose boxes make layers.
    pub inert: bool,
    /// Its box, asked before a scan the first time its children changed; it isn't otherwise
    /// needed outside Qt.
    pub ext: Option<Ext>,
}

impl Tree {
    /// Takes over the boxes of `old`, an earlier tree of the same window, and `fresh` ones,
    /// for the nodes whose changes can still be checked. Each was asked before this tree's
    /// walk, so a box still the same later means it stayed the same through the walk.
    pub fn keep_boxes(&mut self, old: Option<&Tree>, fresh: Vec<(OwnedObjectPath, Ext)>) {
        let old = old.filter(|o| o.bus == self.bus).into_iter();
        let boxes = old
            .flat_map(|o| {
                o.nodes
                    .iter()
                    .filter_map(|(p, n)| Some((p.clone(), n.ext?)))
            })
            .chain(fresh);
        for (path, e) in boxes {
            if let Some(n) = self.nodes.get_mut(&path).filter(|n| quiet(n)) {
                n.ext = Some(e);
            }
        }
    }
}

/// Whether changes to the node's children can be checked without a scan.
fn quiet(n: &NodeInfo) -> bool {
    n.inert && !matches!(n.doc_depth, 1 | 2)
}

fn child_doc_depth(depth: u8, role: u32) -> u8 {
    match depth {
        _ if role == DOCUMENT_WEB => 1,
        0 => 0,
        d => (d + 1).min(3),
    }
}

/// (space, dx, dy, scale) so that target = (atspi + (dx, dy)) * scale.
///
/// GTK4:     frame (0,0, geometry size), coords relative to window geometry.
/// Firefox:  frame (shadow, shadow, geometry size), coords relative to the surface.
/// Qt:       frame (0,0, geometry / QT_SCALE_FACTOR), no CSD, scaled units.
/// Chromium: frame (0,0, whole surface incl. asymmetric shadows), surface coords; in units of
///           its own under a scale of its own (see `body_scale`).
fn frame_mapping(fe: Ext, ww: f64, wh: f64) -> (&'static str, f64, f64, f64) {
    let (fw, fh) = (fe.w as f64, fe.h as f64);
    if fe.w != 0 && (fw / ww - fh / wh).abs() < 0.005 {
        return ("Geometry", -fe.x as f64, -fe.y as f64, ww / fw);
    }
    ("Surface", -fe.x as f64, -fe.y as f64, 1.0)
}

/// The scale of the window's own units, from `b`, a box under a frame `fe` that didn't match the
/// window, if `b` is the window's body: the window without the shadows the frame covers, so
/// the window's size (`ww` x `wh`) in its units. Chromium with a scale of its own on a 1x output
/// (--force-device-scale-factor) gives its views' boxes in its own units, which the window is
/// that scale times larger than: Zelium at 1.25 has a frame of 786x862 and a body of 754x820
/// at (16, 10) in a window of 942x1024.
fn body_scale(fe: Ext, b: Ext, ww: f64, wh: f64) -> Option<f64> {
    let (bw, bh) = (b.w as f64, b.h as f64);
    let body = b.w > 0
        && b.h > 0
        && contains(fe, b)
        && bw >= MIN_BODY_FRACTION * fe.w as f64
        && bh >= MIN_BODY_FRACTION * fe.h as f64
        && (bw / ww - bh / wh).abs() < 0.005;
    body.then(|| ww / bw)
}

/// A web page's units per unit of the window around it, from the page's box and its parent's
/// (the window's view holding it, a box the same as the page's). Chromium gives a page's boxes
/// in pixels and its own views' in its units, so under a scale of its own a page is that much
/// larger than its view: Zelium at 1.25 has a page of 665x1005 at (287, 22) in a view of 534x806
/// at (229, 17). Anything else, or a scale this close to 1, is 1.
fn page_scale(page: Ext, parent: Ext) -> f64 {
    if page.w <= 0 || page.h <= 0 || parent.w <= 0 || parent.h <= 0 {
        return 1.0;
    }
    let sw = page.w as f64 / parent.w as f64;
    let sh = page.h as f64 / parent.h as f64;
    let s = (sw + sh) / 2.0;
    // The parent's corner scaled by `s`, give or take a few pixels: both are measured from the
    // window's corner, and the page may sit a pixel inside its view.
    let near = |p: i32, q: i32| (p as f64 - q as f64 * s).abs() <= 4.0 + 0.01 * (p as f64).abs();
    let scaled = (sw - sh).abs() <= SAME_PAGE_SCALE * s
        && (0.25..=4.0).contains(&s)
        && near(page.x, parent.x)
        && near(page.y, parent.y);
    if scaled && (s - 1.0).abs() >= SAME_PAGE_SCALE {
        s
    } else {
        1.0
    }
}

fn area(b: [f64; 4]) -> f64 {
    (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
}

/// The area two (x0, y0, x1, y1) boxes have in common.
fn common(a: [f64; 4], b: [f64; 4]) -> f64 {
    area([
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ])
}

/// The part of box `a` that `others` cover together, on a grid of 8 x 8 points.
fn covered_by(a: [f64; 4], others: &[[f64; 4]]) -> f64 {
    const N: usize = 8;
    let mut n = 0;
    for i in 0..N {
        for k in 0..N {
            let x = a[0] + (a[2] - a[0]) * (i as f64 + 0.5) / N as f64;
            let y = a[1] + (a[3] - a[1]) * (k as f64 + 0.5) / N as f64;
            if others
                .iter()
                .any(|o| o[0] <= x && x < o[2] && o[1] <= y && y < o[3])
            {
                n += 1;
            }
        }
    }
    n as f64 / (N * N) as f64
}

/// A child of a page's node, for [`laid_over`].
#[derive(Clone, Copy)]
struct Sib {
    /// x0, y0, x1, y1.
    b: [f64; 4],
    /// Something drawn, not an empty box: it has children or is a target.
    solid: bool,
    kids: bool,
    /// A generic box (a <div>).
    generic: bool,
    /// A target is in it, or it is one.
    holds: bool,
}

/// Per child of a page's node, in the page's order, the boxes drawn over it, which hide its
/// targets under them. In a page's flow boxes don't overlap, so a child with targets lying
/// almost all over its other children is out of the flow and laid over them: a drawer, a menu,
/// a floating button, a header kept at the top. A layer for popups covering the whole page isn't
/// one (Notion's): only what is in it is drawn. And a generic box with nothing in it covering
/// all the others, next to a child laid over them with children of its own, is that child's
/// backdrop: Proton Mail's sidebar, when the window is narrow, comes before the page and is drawn
/// over it, and the backdrop after it dims the rest of the page, so that a click there only
/// closes the sidebar. It hides everything but that child.
fn laid_over(sibs: &[Sib]) -> Vec<Vec<[f64; 4]>> {
    let n = sibs.len();
    let mut out = vec![vec![]; n];
    let solid: Vec<usize> = (0..n)
        .filter(|&i| sibs[i].solid && area(sibs[i].b) > 0.0)
        .collect();
    if solid.len() < 2 {
        return out;
    }
    let largest = solid.iter().map(|&i| area(sibs[i].b)).fold(0.0, f64::max);
    let over: Vec<bool> = (0..n)
        .map(|i| {
            let s = sibs[i];
            if !s.solid || !s.holds || area(s.b) > MAX_PAGE_LAYER_FRACTION * largest {
                return false;
            }
            let others: Vec<[f64; 4]> = solid
                .iter()
                .filter(|&&k| k != i)
                .map(|&k| sibs[k].b)
                .collect();
            area(s.b) > 0.0 && covered_by(s.b, &others) >= MIN_OVERLAY_COVER
        })
        .collect();
    if !over.contains(&true) {
        return out;
    }
    let all = solid
        .iter()
        .map(|&i| sibs[i].b)
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
        .unwrap_or_default();
    let backdrop = (0..n).find_map(|i| {
        let s = sibs[i];
        let covers = !s.solid && s.generic && common(s.b, all) >= MIN_BACKDROP_COVER * area(all);
        let next_to = [i.wrapping_sub(1), i + 1]
            .into_iter()
            .find(|&k| k < n && over[k] && sibs[k].kids);
        next_to.filter(|_| covers).map(|k| (s.b, k))
    });
    for (i, hides) in out.iter_mut().enumerate() {
        *hides = match backdrop {
            Some((_, k)) if k == i => vec![],
            Some((b, _)) => vec![b],
            None if over[i] => vec![],
            None => (0..n).filter(|&k| over[k]).map(|k| sibs[k].b).collect(),
        };
    }
    out
}

/// The node at `at` and its ancestors up to the frame, as (level, index).
fn lineage(levels: &[Vec<Node>], mut at: (usize, usize)) -> Vec<(usize, usize)> {
    let mut out = vec![at];
    while at.0 > 0 {
        at = (at.0 - 1, levels[at.0][at.1].up);
        out.push(at);
    }
    out
}

/// Which of `found` are on a page under something laid over them (see `laid_over`), which the
/// page's order doesn't tell. Looked for only where two targets overlap, neither inside the
/// other, among the children of the node they have in common: their boxes are asked then.
async fn under_overlays(
    bus: &Bus,
    levels: &[Vec<Node>],
    metas: &[Vec<Meta>],
    found: &[Found],
) -> Vec<bool> {
    let mut under = vec![false; found.len()];
    if found.len() > MAX_OVERLAP_TARGETS {
        return under;
    }
    let lines: Vec<Vec<(usize, usize)>> = found
        .iter()
        .map(|f| {
            if f.in_doc {
                lineage(levels, f.at)
            } else {
                vec![]
            }
        })
        .collect();
    let mut parents: Vec<(usize, usize)> = vec![];
    for a in 0..found.len() {
        for b in a + 1..found.len() {
            let (fa, fb) = (&found[a], &found[b]);
            let c = common(fa.b, fb.b);
            if !fa.in_doc || !fb.in_doc || c <= 0.0 || c < MIN_OVERLAP * area(fa.b).min(area(fb.b))
            {
                continue;
            }
            if lines[a].contains(&fb.at) || lines[b].contains(&fa.at) {
                continue;
            }
            if let Some(&p) = lines[a].iter().find(|x| lines[b].contains(x)) {
                if !parents.contains(&p) {
                    parents.push(p);
                }
            }
        }
    }
    if parents.is_empty() {
        return under;
    }
    // Each parent's children showing, all on a page.
    let families: Vec<Vec<(usize, usize)>> = parents
        .into_iter()
        .filter_map(|(l, j)| {
            let kids: Vec<(usize, usize)> = (levels.get(l + 1)?.iter().enumerate())
                .filter(|&(k, n)| n.up == j && metas[l + 1][k].shown)
                .map(|(k, _)| (l + 1, k))
                .collect();
            let ok = (2..=MAX_LAYER_SIBLINGS).contains(&kids.len())
                && kids.iter().all(|&(l, k)| levels[l][k].in_doc);
            ok.then_some(kids)
        })
        .collect();
    let missing: Vec<(usize, usize)> = families
        .iter()
        .flatten()
        .copied()
        .filter(|&(l, k)| metas[l][k].ext.is_none())
        .collect();
    let mut asked = HashMap::new();
    if !missing.is_empty() {
        let asks: Vec<_> = missing
            .iter()
            .map(|&(l, k)| (&levels[l][k].obj, Ask::Extents))
            .collect();
        for (at, a) in missing.iter().zip(bus.batch(&asks).await) {
            if let Some(e) = a.and_then(|a| a.extents()) {
                asked.insert(*at, e);
            }
        }
    }
    let holders: HashSet<(usize, usize)> = lines.iter().flatten().copied().collect();
    for kids in &families {
        let sibs: Vec<Sib> = kids
            .iter()
            .map(|&(l, k)| {
                let (n, m) = (&levels[l][k], metas[l][k]);
                let s = n.scale;
                let b = m
                    .ext
                    .or_else(|| asked.get(&(l, k)).copied())
                    .map_or([0.0; 4], |e| {
                        [
                            e.x as f64 / s,
                            e.y as f64 / s,
                            (e.x + e.w) as f64 / s,
                            (e.y + e.h) as f64 / s,
                        ]
                    });
                Sib {
                    b,
                    solid: m.kids > 0 || m.target,
                    kids: m.kids > 0,
                    generic: m.role == SECTION || m.role == PANEL,
                    holds: holders.contains(&(l, k)),
                }
            })
            .collect();
        let over = laid_over(&sibs);
        for (t, f) in found.iter().enumerate() {
            let Some(i) = kids.iter().position(|at| lines[t].contains(at)) else {
                continue;
            };
            if over[i]
                .iter()
                .any(|b| b[0] <= f.cx && f.cx < b[2] && b[1] <= f.cy && f.cy < b[3])
            {
                under[t] = true;
            }
        }
    }
    under
}

fn is_target(role: u32, st: States) -> bool {
    if role == LIST_ITEM || role == TREE_ITEM {
        // Rows in file managers and lists are selectable; a web page's <li> is not.
        return st.contains(SELECTABLE);
    }
    TARGET_ROLES.contains(&role) || st.contains(EDITABLE) && st.contains(FOCUSABLE)
}

/// Whether rect b covers at least half of rect a.
fn covers(a: Ext, b: Ext) -> bool {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    w > 0 && h > 0 && w as f64 * h as f64 >= 0.5 * a.w as f64 * a.h as f64
}

fn contains(b: Ext, a: Ext) -> bool {
    b.x <= a.x && b.y <= a.y && a.x + a.w <= b.x + b.w && a.y + a.h <= b.y + b.h
}

fn inside(r: Ext, x: f64, y: f64) -> bool {
    r.x as f64 <= x && x < (r.x + r.w) as f64 && r.y as f64 <= y && y < (r.y + r.h) as f64
}

/// Intersection of two (x0, y0, x1, y1) boxes, None if empty.
fn clip(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let c = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (c[0] < c[2] && c[1] < c[3]).then_some(c)
}

/// Per child, the later siblings drawn over most of it, or None when one hides it entirely.
/// Children go in stacking order, so a modal layer (Telegram's profile box) comes after the
/// window body it covers, and Qt keeps the body showing underneath. `kids` holds each showing
/// child's box and whether it has children.
fn overlays(kids: &[Option<(Ext, bool)>]) -> Vec<Option<Vec<Ext>>> {
    kids.iter()
        .enumerate()
        .map(|(i, a)| {
            let Some((a, _)) = *a else {
                return Some(vec![]);
            };
            if a.w == 0 || a.h == 0 {
                return Some(vec![]);
            }
            let over: Vec<Ext> = kids[i + 1..]
                .iter()
                .flatten()
                .filter(|(b, has_kids)| *has_kids && covers(a, *b))
                .map(|(b, _)| *b)
                .collect();
            (!over.iter().any(|b| contains(*b, a))).then_some(over)
        })
        .collect()
}

/// Per child of a web page's body, the later ones drawn over it. Menus, popovers, tooltips and
/// dialogs are rendered at the end of the body, after the page's own box, and drawn over it
/// (T3 Code's list of a thread's pull requests); they needn't say what they are. A later child
/// that has something in it and is smaller than the largest is such a layer: an empty one is a
/// layer waiting for a popup (Notion's), a large one the page itself.
fn page_layers(kids: &[Option<(Ext, bool)>]) -> Vec<Vec<Ext>> {
    let largest = kids
        .iter()
        .flatten()
        .map(|(b, _)| b.w as f64 * b.h as f64)
        .fold(0.0, f64::max);
    (0..kids.len())
        .map(|i| {
            kids[i + 1..]
                .iter()
                .flatten()
                .filter(|(b, has_kids)| {
                    let area = b.w as f64 * b.h as f64;
                    *has_kids && area > 0.0 && area <= MAX_PAGE_LAYER_FRACTION * largest
                })
                .map(|(b, _)| *b)
                .collect()
        })
        .collect()
}

/// Which of a Qt level's nodes to ask for their children: those the walk goes on under, and those
/// that hide a sibling if they have any (see `overlays`). Not rows scrolled out of a list, nor
/// what is in a button: whatever they have in them is dropped anyway, and in Telegram that is
/// most of the window's nodes.
fn qt_wants_children(
    level: &[Node],
    families: &[usize],
    info: &[Option<(States, u32)>],
    got: &[BoxAndKids],
) -> Vec<usize> {
    // The showing nodes with a part in their clip box; the rest are left out by the walk.
    let mut drawn: Vec<Vec<(usize, Ext)>> = vec![vec![]; families.len()];
    let mut wanted = vec![];
    for (j, n) in level.iter().enumerate() {
        let (Some((st, role)), Some(e)) = (info[j], got[j].0) else {
            continue;
        };
        let layered = (2..=MAX_LAYER_SIBLINGS).contains(&families[n.family]);
        // Siblings come in their order, so these are the ones it could be drawn over.
        let family = &mut drawn[n.family];
        let over = layered && family.iter().any(|&(pos, a)| pos < n.pos && covers(a, e));
        let part = clip(n.clip, qt_box(e)).is_some();
        if part {
            family.push((n.pos, e));
        }
        let inside = part && (!is_target(role, st) || CONTAINER_ROLES.contains(&role));
        if inside || over {
            wanted.push(j);
        }
    }
    wanted
}

/// A box as x0, y0, x1, y1; Qt has no pages, so no scales of their own.
fn qt_box(e: Ext) -> [f64; 4] {
    [
        e.x as f64,
        e.y as f64,
        (e.x + e.w) as f64,
        (e.y + e.h) as f64,
    ]
}

/// A node waiting in the walk, with what its ancestors decided for it.
struct Node {
    obj: Obj,
    /// Layers drawn over it, from the ancestors.
    over: Vec<Ext>,
    /// The box its ancestors clip it to (Qt).
    clip: [f64; 4],
    /// Inside a web page.
    in_doc: bool,
    /// 1 for a web page's body, 2 for its children, 3 below; 0 outside a page.
    doc_depth: u8,
    /// Its units per unit of the window's own: its page's scale (see `page_scale`), else 1.
    scale: f64,
    /// Its parent's children: (index into `families`, position among them).
    family: usize,
    pos: usize,
    /// Its parent's index in the walk's list of visited nodes.
    parent: usize,
    /// Its parent's index in the level before.
    up: usize,
}

/// A node's box and children, each when asked and answered.
type BoxAndKids = (Option<Ext>, Option<Vec<Option<Obj>>>);

// Browser controls are usually unchanged over a burst of page scrolls.
// Bound the lifetime even if the browser misses a notification.
const UI_TTL: Duration = Duration::from_secs(2);

struct UiNode {
    info: Option<(States, u32)>,
    got: BoxAndKids,
}

struct Page {
    doc: Obj,
    parent: Obj,
    viewport: Ext,
    container: Ext,
}

/// Only the focused Chromium frame, up to (excluding) its web documents.
/// Replay the answers through the same clipping, scaling and target selection.
pub struct UiCache {
    pub since: Instant,
    frame: Obj,
    bounds: Ext,
    size: (f64, f64),
    nodes: HashMap<Obj, UiNode>,
    pages: Vec<Page>,
}

impl UiCache {
    fn lookup(&self, n: &Node) -> Option<&UiNode> {
        if n.in_doc {
            None
        } else {
            self.nodes.get(&n.obj)
        }
    }

    fn fits(&self, frame: &Obj, bounds: Ext, size: (f64, f64), now: Instant) -> bool {
        self.frame == *frame
            && self.bounds == bounds
            && self.size == size
            && now.duration_since(self.since) < UI_TTL
    }

    // Check the boundary live. A tab switch can preserve the window title
    // and size, and sliding panels can resize the viewport inside the frame.
    async fn current(&self, bus: &Bus) -> bool {
        let mut asks: Vec<_> = self
            .pages
            .iter()
            .flat_map(|p| {
                [
                    (&p.doc, Ask::States),
                    (&p.doc, Ask::Extents),
                    (&p.parent, Ask::Extents),
                    (&p.parent, Ask::Children),
                ]
            })
            .collect();
        // Chromium can announce a new tab halfway through its animation and
        // never report the final positions of the tab and its neighbours.
        // Check the few measured boxes in the same round trip as the pages.
        let page_queries = asks.len();
        let mut boxes = vec![];
        for (obj, node) in &self.nodes {
            if let Some(ext) = node.got.0 {
                asks.push((obj, Ask::Extents));
                boxes.push(ext);
            }
        }
        let answers = bus.batch(&asks).await;
        let (pages, controls) = answers.split_at(page_queries);
        if !same_boxes(&boxes, controls) {
            return false;
        }
        let (groups, _) = pages.as_chunks::<4>();
        self.pages.iter().zip(groups).all(|(p, answers)| {
            let [Some(Answer::States(st)), Some(Answer::Extents(viewport)),
                Some(Answer::Extents(container)), Some(Answer::Children(kids))] = answers
            else { return false };
            st.contains(SHOWING) && self.same_page(p, *viewport, *container, kids)
        })
    }

    fn same_page(&self, page: &Page, viewport: Ext, container: Ext, kids: &[Option<Obj>]) -> bool {
        viewport == page.viewport
            && container == page.container
            && self
                .nodes
                .get(&page.parent)
                .and_then(|n| n.got.1.as_deref())
                == Some(kids)
    }
}

fn same_boxes(expected: &[Ext], answers: &[Option<Answer>]) -> bool {
    answers
        .iter()
        .map(|a| a.as_ref().and_then(Answer::extents))
        .eq(expected.iter().copied().map(Some))
}

/// What the walk found a node to be, for looking at its family again after the walk.
#[derive(Clone, Copy)]
struct Meta {
    shown: bool,
    role: u32,
    target: bool,
    /// Its children, if asked.
    kids: usize,
    /// Its box in its units, if asked.
    ext: Option<Ext>,
}

/// A target found, in the window's own units, placed once the walk has found their scale.
struct Found {
    /// Its node: (level, index in it).
    at: (usize, usize),
    /// x0, y0, x1, y1, clipped to the frame.
    b: [f64; 4],
    /// Its centre, unclipped.
    cx: f64,
    cy: f64,
    /// Its page's units per unit of the window's (see `page_scale`), 1 outside pages.
    page: f64,
    in_doc: bool,
    /// A list's or tree's row.
    row: bool,
}

impl Found {
    /// x0, y0, x1, y1 in the targets' space: (b + (dx, dy)) * k.
    fn place(&self, dx: f64, dy: f64, k: f64) -> [f64; 4] {
        let b = self.b;
        // A page in the targets' own units (Chromium's under a scale of its own on a 1x output):
        // its boxes go over as the page gave them, not through two measured scales that would
        // nearly cancel out.
        if self.page != 1.0 && (k / self.page - 1.0).abs() < SAME_SCALE {
            let p = self.page;
            return [
                b[0] * p + dx * k,
                b[1] * p + dy * k,
                b[2] * p + dx * k,
                b[3] * p + dy * k,
            ];
        }
        [
            (b[0] + dx) * k,
            (b[1] + dy) * k,
            (b[2] + dx) * k,
            (b[3] + dy) * k,
        ]
    }
}

/// A visited node, for the tree.
struct Visit {
    path: OwnedObjectPath,
    parent: usize,
    doc_depth: u8,
    /// Nothing about the node itself could change what is found (see `NodeInfo::inert`).
    plain: bool,
}

fn child_hint(count: usize, hidden: usize) -> ChildHint {
    if count >= MIN_COLLECTION_CHILDREN {
        ChildHint::Count
    } else if count > MAX_LAYER_SIBLINGS && hidden >= count.div_ceil(2) {
        ChildHint::Sparse
    } else {
        ChildHint::Direct
    }
}

fn use_collection(count: usize, hint: ChildHint) -> bool {
    count > MAX_LAYER_SIBLINGS
        && count <= MAX_NODES
        && (count >= MIN_COLLECTION_CHILDREN || hint == ChildHint::Sparse)
}

/// Chromium can filter long lists inside the browser. Keep the original count for
/// layer detection and never treat a partially visited parent as inert.
async fn page_children(
    bus: &Bus,
    level: &[Node],
    counts: &[(usize, usize)],
    got: &mut [BoxAndKids],
    filtered: &mut [Option<usize>],
) {
    let asks: Vec<_> = counts
        .iter()
        .map(|&(j, count)| {
            let ask = if use_collection(count, bus.child_hint(&level[j].obj)) {
                Ask::ShowingChildren
            } else {
                Ask::Children
            };
            (&level[j].obj, ask)
        })
        .collect();
    let mut retry = vec![];
    for ((&(j, count), &(_, ask)), answer) in counts.iter().zip(&asks).zip(bus.batch(&asks).await) {
        let kids = answer.and_then(Answer::into_children);
        if matches!(ask, Ask::ShowingChildren) {
            let Some(matches) = kids
                .as_ref()
                .filter(|k| valid_matches(&level[j].obj, k, count))
            else {
                crate::log!("GetMatches failed for {count} children, using GetChildren");
                retry.push(j);
                continue;
            };
            crate::log!("GetMatches: {} of {count} children showing", matches.len());
            filtered[j] = Some(count);
        }
        got[j].1 = kids;
    }
    if !retry.is_empty() {
        let asks: Vec<_> = retry
            .iter()
            .map(|&j| (&level[j].obj, Ask::Children))
            .collect();
        for (j, answer) in retry.into_iter().zip(bus.batch(&asks).await) {
            got[j].1 = answer.and_then(Answer::into_children);
        }
    }
}

fn valid_matches(parent: &Obj, kids: &[Option<Obj>], count: usize) -> bool {
    // A successful empty reply is normal when all rows are scrolled out of view.
    let mut paths = HashSet::new();
    kids.len() <= count
        && kids.iter().all(|k| {
            k.as_ref().is_some_and(|obj| {
                obj.bus == parent.bus && obj != parent && paths.insert(&obj.path)
            })
        })
}

/// Walks the window whose top level is `frame`, with its box `fe`, from `t0`.
pub async fn collect(
    bus: &Bus,
    frame: &Obj,
    fe: Ext,
    ww: f64,
    wh: f64,
    t0: Instant,
    ui: &mut Option<UiCache>,
) -> Scan {
    let (space, dx, dy, k) = frame_mapping(fe, ww, wh);
    let (bw, bh) = if space == "Geometry" {
        (ww, wh)
    } else {
        (fe.w as f64, fe.h as f64)
    };
    // A frame that isn't the window's size covers more than the window (shadows), maybe in
    // units of its own: the window's body under it says which (see `body_scale`). The largest
    // body found, with its scale.
    let look_for_body = space == "Surface";
    let mut body: Option<(f64, f64)> = None;
    // Qt clips widgets to their parents (a collapsed section is 0 px high but its rows keep
    // their size, a list keeps scrolled-off rows); web pages overflow their boxes all the time.
    // Layers drawn over their siblings are only looked for in Qt too: web pages and Chromium's
    // own views keep empty see-through boxes over everything (Notion's popup layer, the panel
    // over the window buttons).
    let toolkit = bus.toolkit(frame).await;
    let qt = toolkit.as_deref() == Some("Qt");
    let collection = toolkit.as_deref() == Some("Chromium")
        && std::env::var_os("MAGNEPAD_GET_MATCHES").is_none_or(|v| v != "0");

    let cache_ui = toolkit.as_deref() == Some("Chromium")
        && std::env::var_os("MAGNEPAD_UI_CACHE").is_none_or(|v| v != "0");
    if let Some(old) = ui {
        if cache_ui && old.fits(frame, fe, (ww, wh), t0) && old.current(bus).await {
            crate::log!("UI cache: reusing {} nodes", old.nodes.len());
        } else {
            *ui = None;
        }
    }
    let mut recording = (cache_ui && ui.is_none()).then(|| UiCache {
        since: t0,
        frame: frame.clone(),
        bounds: fe,
        size: (ww, wh),
        nodes: HashMap::new(),
        pages: vec![],
    });

    // Targets, and the browser toolbars outside pages, which may be drawn over a page (a
    // toolbar that slides out on hover).
    let mut found: Vec<Found> = vec![];
    let mut bars: Vec<Ext> = vec![];
    // Number of children of each parent in the level being walked.
    let mut families = vec![1usize];
    let mut level = vec![Node {
        obj: frame.clone(),
        over: vec![],
        clip: [-dx, -dy, bw / k - dx, bh / k - dy],
        in_doc: false,
        doc_depth: 0,
        scale: 1.0,
        family: 0,
        pos: 0,
        parent: usize::MAX,
        up: usize::MAX,
    }];
    // The levels walked, and what was found of their nodes: for a page's parent's box, and for
    // the families of overlapping targets.
    let mut levels: Vec<Vec<Node>> = vec![];
    let mut metas: Vec<Vec<Meta>> = vec![];
    let mut depth = 0;
    let mut visited = 0;
    let mut seen = HashSet::new();
    let mut filtered_parents = HashSet::new();
    let mut root = true;
    let mut visits: Vec<Visit> = vec![];
    // Whether the walk went everywhere once, and so can tell later changes apart.
    let mut whole = !qt;
    while !level.is_empty() && visited < MAX_NODES && t0.elapsed() < MAX_SCAN {
        whole &= level.len() <= MAX_NODES - visited;
        level.truncate(MAX_NODES - visited);
        visited += level.len();

        for n in &level {
            // A node met twice (two parents) is too odd to keep track of.
            whole &= seen.insert(n.obj.path.clone());
        }

        // In Qt every showing node's box is needed for clipping, and which children are depends
        // on the boxes (see `qt_wants_children`); elsewhere boxes and children depend on the role,
        // so states and roles go first.
        let cached = |n: &Node| ui.as_ref().and_then(|cache| cache.lookup(n));
        let per_node = if qt { FIRST_ASKS.len() } else { 2 };
        let asks: Vec<_> = level
            .iter()
            .filter(|n| cached(n).is_none())
            .flat_map(|n| FIRST_ASKS[..per_node].iter().map(move |&a| (&n.obj, a)))
            .collect();
        let mut answers = bus.batch(&asks).await.into_iter();
        let mut info = vec![];
        let mut got: Vec<BoxAndKids> = vec![];
        let mut hidden = vec![0; if collection { families.len() } else { 0 }];
        for n in &level {
            if let Some(saved) = cached(n) {
                info.push(saved.info);
                continue;
            }
            let st = answers.next().flatten().and_then(|a| a.states());
            let role = answers.next().flatten().and_then(|a| a.role());
            if !n.in_doc
                && (st.is_none()
                    || role.is_none()
                    || n.obj.bus != frame.bus
                    || (role == Some(DOCUMENT_WEB) && !st.is_some_and(|s| s.contains(SHOWING))))
            {
                recording = None;
            }
            // On a direct walk only a successful state reply can establish
            // that a row was hidden. Missing children and timeouts don't count.
            if collection && n.in_doc && st.is_some_and(|s| !s.contains(SHOWING)) {
                let count = families[n.family];
                hidden[n.family] += 1;
                if hidden[n.family] == count.div_ceil(2)
                    && child_hint(count, hidden[n.family]) == ChildHint::Sparse
                {
                    bus.note_children(&levels[depth - 1][n.up].obj, ChildHint::Sparse);
                }
            }
            info.push(match (st, role) {
                (Some(st), Some(role)) if root || st.contains(SHOWING) => Some((st, role)),
                _ => None,
            });
            if qt {
                let e = answers.next().flatten().and_then(|a| a.extents());
                got.push((e, None));
            }
        }
        if qt {
            let wanted = qt_wants_children(&level, &families, &info, &got);
            let asks: Vec<_> = wanted
                .iter()
                .map(|&j| (&level[j].obj, Ask::Children))
                .collect();
            for (&j, answer) in wanted.iter().zip(bus.batch(&asks).await) {
                got[j].1 = answer.and_then(Answer::into_children);
            }
        }

        let body_level = look_for_body && (1..=MAX_BODY_DEPTH).contains(&depth);
        let mut want = vec![];
        let mut filtered = vec![None; level.len()];
        // The boxes of the pages' parents, where they weren't asked before.
        let mut up_boxes: Vec<Option<Ext>> = vec![None; level.len()];
        if !qt {
            // Boxes for targets, toolbars, pages and what may be the window's body; children
            // unless a target has nothing to stop on inside or the node never has any.
            let mut asks = vec![];
            let mut ask_up = vec![];
            for (n, i) in level.iter().zip(&info) {
                let Some((st, role)) = *i else {
                    want.push((false, None));
                    ask_up.push(false);
                    continue;
                };
                let target = is_target(role, st);
                let page = role == DOCUMENT_WEB && !n.in_doc;
                let ext = target
                    || role == TOOL_BAR
                    || n.doc_depth == 2
                    || page
                    || (body_level && !n.in_doc);
                let kids = if target {
                    CONTAINER_ROLES.contains(&role)
                } else {
                    !LEAF_ROLES.contains(&role)
                };
                let asked = metas.last().and_then(|m| m.get(n.up)).and_then(|m| m.ext);
                let up = levels
                    .last()
                    .and_then(|l| l.get(n.up))
                    .filter(|_| page && asked.is_none());
                // Short lists can go straight to GetChildren next time. If one
                // grows, this scan still gets its children and updates the hint.
                let kids = kids.then(|| {
                    if collection
                        && (n.in_doc || page)
                        && bus.child_hint(&n.obj) != ChildHint::Direct
                    {
                        Ask::ChildCount
                    } else {
                        Ask::Children
                    }
                });
                if cached(n).is_none() {
                    if ext {
                        asks.push((&n.obj, Ask::Extents));
                    }
                    if let Some(ask) = kids {
                        asks.push((&n.obj, ask));
                    }
                }
                if let Some(p) = up {
                    asks.push((&p.obj, Ask::Extents));
                }
                want.push((ext, kids));
                ask_up.push(up.is_some());
            }
            let mut answers = bus.batch(&asks).await.into_iter();
            let mut counts = vec![];
            got = want
                .iter()
                .zip(&ask_up)
                .zip(&mut up_boxes)
                .enumerate()
                .map(|(j, ((&(ext, kids), &up), up_box))| {
                    if let Some(saved) = cached(&level[j]) {
                        return saved.got.clone();
                    }
                    let e = if ext {
                        answers.next().flatten().and_then(|a| a.extents())
                    } else {
                        None
                    };
                    let c = match kids {
                        Some(Ask::ChildCount) => match answers.next().flatten() {
                            Some(Answer::ChildCount(0)) => Some(vec![]),
                            Some(Answer::ChildCount(count)) => {
                                counts.push((j, count));
                                None
                            }
                            _ => {
                                counts.push((j, 0)); // Unknown: use GetChildren.
                                None
                            }
                        },
                        Some(_) => answers.next().flatten().and_then(Answer::into_children),
                        None => None,
                    };
                    if up {
                        *up_box = answers.next().flatten().and_then(|a| a.extents());
                    }
                    (e, c)
                })
                .collect();
            if !counts.is_empty() {
                page_children(bus, &level, &counts, &mut got, &mut filtered).await;
            }
        }
        if let Some(cache) = &mut recording {
            for (j, n) in level.iter().enumerate().filter(|(_, n)| !n.in_doc) {
                let (ext, kids) = &got[j];
                if matches!(info[j], Some((_, DOCUMENT_WEB))) {
                    let parent = levels.last().and_then(|l| l.get(n.up));
                    let container = up_boxes[j].or_else(|| metas.last()?.get(n.up)?.ext);
                    let (Some(parent), Some(viewport), Some(container)) = (parent, *ext, container)
                    else {
                        recording = None;
                        break;
                    };
                    cache.pages.push(Page {
                        doc: n.obj.clone(),
                        parent: parent.obj.clone(),
                        viewport,
                        container,
                    });
                } else if (want[j].0 && ext.is_none())
                    || (want[j].1.is_some() && kids.is_none())
                    || kids
                        .as_ref()
                        .is_some_and(|k| k.len() > MAX_CHILDREN || k.iter().any(Option::is_none))
                {
                    recording = None;
                    break;
                } else {
                    cache.nodes.insert(
                        n.obj.clone(),
                        UiNode {
                            info: info[j],
                            got: got[j].clone(),
                        },
                    );
                }
            }
        }
        let meta: Vec<Meta> = info
            .iter()
            .zip(&got)
            .zip(&filtered)
            .map(|((i, (e, c)), count)| Meta {
                shown: i.is_some(),
                role: i.map_or(0, |(_, role)| role),
                target: matches!(*i, Some((st, role)) if is_target(role, st)),
                kids: count.unwrap_or_else(|| c.as_ref().map_or(0, |c| c.iter().flatten().count())),
                ext: *e,
            })
            .collect();

        // Layers among siblings: needs all of a family's boxes, so done once the level is in.
        let mut layers: Vec<Option<Vec<Ext>>> = vec![Some(vec![]); level.len()];
        if qt {
            let mut kids: Vec<Vec<Option<(Ext, bool)>>> = families
                .iter()
                .map(|&n| {
                    if 1 < n && n <= MAX_LAYER_SIBLINGS {
                        vec![None; n]
                    } else {
                        vec![]
                    }
                })
                .collect();
            for (n, (i, (e, c))) in level.iter().zip(info.iter().zip(&got)) {
                if let (Some(_), Some(e), Some(slot)) = (i, e, kids[n.family].get_mut(n.pos)) {
                    *slot = Some((*e, c.as_ref().is_some_and(|c| !c.is_empty())));
                }
            }
            let per_family: Vec<_> = kids.iter().map(|k| overlays(k)).collect();
            for (j, n) in level.iter().enumerate() {
                if let Some(l) = per_family[n.family].get(n.pos) {
                    layers[j] = l.clone();
                }
            }
        } else {
            let mut kids: Vec<Vec<Option<(Ext, bool)>>> = vec![vec![]; families.len()];
            for (n, m) in level.iter().zip(&meta) {
                let family = &mut kids[n.family];
                if n.doc_depth != 2 || families[n.family] > MAX_LAYER_SIBLINGS {
                    continue;
                }
                if family.is_empty() {
                    family.resize(families[n.family], None);
                }
                if let (true, Some(e), Some(slot)) = (m.shown, m.ext, family.get_mut(n.pos)) {
                    *slot = Some((e, m.kids > 0));
                }
            }
            let per_family: Vec<_> = kids.iter().map(|k| page_layers(k)).collect();
            for (j, n) in level.iter().enumerate() {
                if let Some(l) = per_family[n.family].get(n.pos) {
                    layers[j] = Some(l.clone());
                }
            }
        }

        let first = visits.len();
        if whole {
            for (j, n) in level.iter().enumerate() {
                let plain = info[j].is_some_and(|(st, role)| {
                    let kids_ok = match (&got[j].1, want[j]) {
                        (Some(kids), _) => kids.len() <= MAX_CHILDREN,
                        // Never asked: a part with nothing inside.
                        (None, (_, None)) => true,
                        (None, (_, Some(_))) => false,
                    };
                    filtered[j].is_none()
                        && !is_target(role, st)
                        && role != TOOL_BAR
                        && role != DOCUMENT_WEB
                        && !matches!(n.doc_depth, 1 | 2)
                        && n.obj.bus == frame.bus
                        && kids_ok
                });
                visits.push(Visit {
                    path: n.obj.path.clone(),
                    parent: n.parent,
                    doc_depth: n.doc_depth,
                    plain,
                });
            }
        }

        let mut next = vec![];
        let mut next_families = vec![];
        for (j, n) in level.iter().enumerate() {
            let (Some((st, role)), Some(more)) = (info[j], layers[j].take()) else {
                continue;
            };
            let (ext, kids) = std::mem::take(&mut got[j]);
            if body_level && !n.in_doc {
                if let Some(b) = ext {
                    let area = b.w as f64 * b.h as f64;
                    let larger = body.is_none_or(|(a, _)| area > a);
                    if let Some(s) = body_scale(fe, b, ww, wh).filter(|_| larger) {
                        body = Some((area, s));
                    }
                }
            }
            let over = if more.is_empty() {
                n.over.clone()
            } else {
                [&n.over[..], &more[..]].concat()
            };
            let target = is_target(role, st);
            if role == TOOL_BAR {
                match ext {
                    Some(b) if b.w > 0 && b.h > 0 && !n.in_doc => bars.push(b),
                    None => continue,
                    _ => {}
                }
            }
            // Boxes in the node's units, and the same in the window's.
            let sc = n.scale;
            let mut clip_box = n.clip;
            let mut seen = None;
            if target || qt {
                let Some(e) = ext else { continue };
                seen = clip(
                    clip_box,
                    [
                        e.x as f64 / sc,
                        e.y as f64 / sc,
                        (e.x + e.w) as f64 / sc,
                        (e.y + e.h) as f64 / sc,
                    ],
                );
                if qt {
                    let Some(s) = seen else { continue };
                    clip_box = s;
                }
            }
            if target {
                let e = ext.unwrap();
                let (cx, cy) = (e.x as f64 + e.w as f64 / 2.0, e.y as f64 + e.h as f64 / 2.0);
                if let Some(s) = seen.filter(|_| !over.iter().any(|r| inside(*r, cx, cy))) {
                    // Mostly outside the window: an autohidden toolbar, a scrolled-off row.
                    let full = e.w as f64 * e.h as f64 / (sc * sc);
                    if (s[2] - s[0]) * (s[3] - s[1]) >= 0.5 * full {
                        found.push(Found {
                            at: (levels.len(), j),
                            b: s,
                            cx: cx / sc,
                            cy: cy / sc,
                            page: sc,
                            in_doc: n.in_doc,
                            row: role == LIST_ITEM || role == TREE_ITEM,
                        });
                    }
                }
                if !CONTAINER_ROLES.contains(&role) {
                    continue;
                }
            }
            let Some(kids) = kids else { continue };
            let in_doc = n.in_doc || role == DOCUMENT_WEB;
            let doc_depth = child_doc_depth(n.doc_depth, role);
            let scale = if role == DOCUMENT_WEB && !n.in_doc {
                let parent = metas.last().and_then(|m| m.get(n.up)).and_then(|m| m.ext);
                let up = up_boxes[j].or(parent);
                ext.zip(up).map_or(1.0, |(p, u)| page_scale(p, u))
            } else {
                sc
            };
            // Nothing on a page is drawn outside it: a row scrolled half out of it isn't half
            // in the window, under the frame's shadow.
            if let Some(p) = ext.filter(|p| role == DOCUMENT_WEB && !n.in_doc && p.w > 0 && p.h > 0)
            {
                let page = [
                    p.x as f64 / scale,
                    p.y as f64 / scale,
                    (p.x + p.w) as f64 / scale,
                    (p.y + p.h) as f64 / scale,
                ];
                clip_box = clip(clip_box, page).unwrap_or([0.0; 4]);
            }
            let family = next_families.len();
            let count = filtered[j].unwrap_or(kids.len());
            if count > kids.len() {
                filtered_parents.insert(n.obj.path.clone());
            }
            if collection && in_doc {
                // On a filtered walk the omitted rows already tell us how sparse
                // this list is, even if none of the children are showing.
                bus.note_children(&n.obj, child_hint(count, count - kids.len()));
            }
            next_families.push(count.min(MAX_CHILDREN));
            for (pos, kid) in kids.into_iter().take(MAX_CHILDREN).enumerate() {
                if let Some(obj) = kid {
                    next.push(Node {
                        obj,
                        over: over.clone(),
                        clip: clip_box,
                        in_doc,
                        doc_depth,
                        scale,
                        family,
                        pos,
                        parent: first + j,
                        up: j,
                    });
                }
            }
        }
        levels.push(std::mem::replace(&mut level, next));
        metas.push(meta);
        families = next_families;
        depth += 1;
        root = false;
    }

    // A body in units of its own makes the window's units that much smaller than the targets'.
    let k = match body {
        Some((_, b)) if (b - 1.0).abs() >= SAME_SCALE => b,
        _ => k,
    };
    let (bw, bh) = if space == "Geometry" {
        (ww, wh)
    } else {
        (fe.w as f64 * k, fe.h as f64 * k)
    };
    let max_area = MAX_AREA_FRACTION * bw * bh;
    let under = under_overlays(bus, &levels, &metas, &found).await;
    let rects = found
        .into_iter()
        .zip(under)
        .filter(|(_, under)| !under)
        .map(|(f, _)| f)
        .filter(|f| !(f.in_doc && bars.iter().any(|b| inside(*b, f.cx, f.cy))))
        .filter_map(|f| {
            let [x0, y0, x1, y1] = f.place(dx, dy, k);
            let (w, h) = (x1 - x0, y1 - y0);
            let row = f.row && w >= MAX_ROW_FRACTION * bw;
            let strip = (w <= MAX_STRIP_THICKNESS && h >= MIN_STRIP_SPAN * bh)
                || (h <= MAX_STRIP_THICKNESS && w >= MIN_STRIP_SPAN * bw);
            let keep = w >= MIN_SIZE && h >= MIN_SIZE && w * h <= max_area && !row && !strip;
            keep.then_some([x0, y0, w, h])
        })
        .collect();
    let tree = (whole && level.is_empty()).then(|| tree(&frame.bus, visits));
    if tree.is_none() {
        *ui = None;
    } else if let Some(cache) = recording.filter(|c| !c.pages.is_empty()) {
        *ui = Some(cache);
    }
    bus.scan_done();
    Scan {
        space,
        rects,
        scale: k,
        visited,
        time: t0.elapsed(),
        seen,
        filtered_parents,
        tree,
    }
}

fn tree(bus: &str, visits: Vec<Visit>) -> Tree {
    // Parents come before their children, so going backwards sees a subtree before its root.
    let mut inert: Vec<bool> = visits.iter().map(|v| v.plain).collect();
    for i in (0..visits.len()).rev() {
        let parent = visits[i].parent;
        if !inert[i] && parent != usize::MAX {
            inert[parent] = false;
        }
    }
    let mut kids: Vec<Vec<OwnedObjectPath>> = vec![vec![]; visits.len()];
    for v in &visits {
        if v.parent != usize::MAX {
            kids[v.parent].push(v.path.clone());
        }
    }
    let nodes = visits
        .iter()
        .zip(kids)
        .zip(inert)
        .map(|((v, kids), inert)| {
            let parent = (v.parent != usize::MAX).then(|| visits[v.parent].path.clone());
            let info = NodeInfo {
                parent,
                kids,
                doc_depth: v.doc_depth,
                inert,
                ext: None,
            };
            (v.path.clone(), info)
        })
        .collect();
    Tree {
        bus: bus.to_owned(),
        nodes,
    }
}

/// What [`settle`] found.
pub enum Settled {
    /// Nothing that could be found changed. The tree has the change: these nodes are new
    /// (plain leaves), and these left.
    Same {
        added: Vec<OwnedObjectPath>,
        removed: Vec<OwnedObjectPath>,
        calls: usize,
    },
    /// The window needs a scan, for this reason; the boxes asked meanwhile, for the next tree.
    Scan {
        why: &'static str,
        boxes: Vec<(OwnedObjectPath, Ext)>,
    },
}

/// Checks whether the children of `parents` changed in a way that can't change what a scan
/// finds, without one. Each parent must have had nothing to stop on under it, nor anything
/// that makes layers, and still have the same box: the box unchanged means the change didn't
/// push anything else around, and with nothing to stop on under it before and after, no
/// target can appear, vanish or move. So every child it has now must be one that had nothing
/// under it, or a new one that is a plain showing leaf. Anything else, or any question left
/// unanswered, wants a scan.
pub async fn settle(bus: &Bus, tree: &mut Tree, parents: &[OwnedObjectPath]) -> Settled {
    let scan = |why| Settled::Scan { why, boxes: vec![] };
    if parents.len() > MAX_QUIET_PARENTS {
        return scan("children of many nodes changed");
    }
    for p in parents {
        match tree.nodes.get(p) {
            None => return scan("a node the scan didn't see changed"),
            Some(n) if !quiet(n) => return scan("a node with something under it changed"),
            Some(_) => {}
        }
    }
    let objs: Vec<Obj> = parents
        .iter()
        .map(|p| Obj {
            bus: tree.bus.clone(),
            path: p.clone(),
        })
        .collect();
    let mut asks = vec![];
    for o in &objs {
        asks.push((o, Ask::Extents));
        if tree.nodes[&o.path].ext.is_some() {
            asks.push((o, Ask::Children));
        }
    }
    let mut calls = asks.len();
    let mut answers = bus.batch(&asks).await.into_iter();
    let (mut boxes, mut lists, mut why) = (vec![], vec![], None);
    for o in &objs {
        let known = tree.nodes[&o.path].ext;
        let e = answers.next().flatten().and_then(|a| a.extents());
        let kids = match known {
            Some(_) => answers.next().flatten().and_then(Answer::into_children),
            None => None,
        };
        if let Some(e) = e {
            boxes.push((o.path.clone(), e));
        }
        let problem = match (known, e, kids) {
            (_, None, _) => Some("a changed node has no box"),
            (None, _, _) => Some("a changed node's box wasn't known yet"),
            (Some(k), Some(e), _) if k != e => Some("a changed node's box changed"),
            (_, _, None) => Some("a changed node has no children"),
            (_, _, Some(kids)) if kids.len() > MAX_CHILDREN => {
                Some("a changed node has many children")
            }
            (_, _, Some(kids)) => {
                lists.push(kids.into_iter().flatten().collect::<Vec<Obj>>());
                None
            }
        };
        why = why.or(problem);
    }
    if let Some(why) = why {
        return Settled::Scan { why, boxes };
    }

    let mut new: Vec<&Obj> = vec![];
    for kid in lists.iter().flatten() {
        if kid.bus != tree.bus {
            return scan("a child is in another application");
        }
        match tree.nodes.get(&kid.path) {
            Some(n) if n.inert => {}
            Some(_) => return scan("a child has something under it"),
            None if !new.contains(&kid) => new.push(kid),
            None => {}
        }
    }
    if new.len() > MAX_NEW_CHILDREN {
        return scan("many new children");
    }
    if !new.is_empty() {
        let asks: Vec<_> = new
            .iter()
            .flat_map(|&k| [(k, Ask::States), (k, Ask::Role), (k, Ask::Children)])
            .collect();
        calls += asks.len();
        let mut answers = bus.batch(&asks).await.into_iter();
        for _ in &new {
            let st = answers.next().flatten().and_then(|a| a.states());
            let role = answers.next().flatten().and_then(|a| a.role());
            let kids = answers.next().flatten().and_then(Answer::into_children);
            let (Some(st), Some(role)) = (st, role) else {
                return scan("a new child didn't answer");
            };
            if !st.contains(SHOWING) {
                return scan("a new child isn't showing");
            }
            if is_target(role, st) || role == TOOL_BAR || role == DOCUMENT_WEB {
                return scan("a new child may be something to stop on");
            }
            let empty =
                LEAF_ROLES.contains(&role) || kids.is_some_and(|k| k.iter().all(Option::is_none));
            if !empty {
                return scan("a new child has children");
            }
        }
    }

    // The children that left take what was under them along, unless it is a child of one of
    // the parents now (moved up) or was moved under another node already.
    let now: HashSet<&OwnedObjectPath> = lists.iter().flatten().map(|k| &k.path).collect();
    let mut gone = vec![];
    for p in parents {
        let left = tree.nodes[p].kids.iter().filter(|k| !now.contains(k));
        let mut stack: Vec<(&OwnedObjectPath, &OwnedObjectPath)> = left.map(|k| (k, p)).collect();
        while let Some((path, parent)) = stack.pop() {
            let Some(n) = tree.nodes.get(path) else {
                continue;
            };
            if n.parent.as_ref() != Some(parent) || now.contains(path) {
                continue;
            }
            if parents.contains(path) {
                return scan("a changed node left");
            }
            gone.push(path.clone());
            stack.extend(n.kids.iter().map(|k| (k, path)));
        }
    }
    for path in &gone {
        tree.nodes.remove(path);
    }
    let mut added = vec![];
    for (p, kids) in parents.iter().zip(&lists) {
        let depth = tree.nodes[p].doc_depth;
        for kid in kids {
            match tree.nodes.get_mut(&kid.path) {
                Some(n) => n.parent = Some(p.clone()),
                None => {
                    let info = NodeInfo {
                        parent: Some(p.clone()),
                        kids: vec![],
                        // A page would have made it worth a scan, so the role doesn't matter.
                        doc_depth: child_doc_depth(depth, 0),
                        inert: true,
                        ext: None,
                    };
                    tree.nodes.insert(kid.path.clone(), info);
                    added.push(kid.path.clone());
                }
            }
        }
        if let Some(n) = tree.nodes.get_mut(p) {
            n.kids = kids.iter().map(|k| k.path.clone()).collect();
        }
    }
    Settled::Same {
        added,
        removed: gone,
        calls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(x: i32, y: i32, w: i32, h: i32) -> Ext {
        Ext { x, y, w, h }
    }

    #[test]
    fn qt_children_are_asked_only_where_they_count() {
        let node = |pos| Node {
            obj: Obj {
                bus: ":1.1".into(),
                path: path(pos as u32 + 1),
            },
            over: vec![],
            clip: [0.0, 0.0, 100.0, 100.0],
            in_doc: false,
            doc_depth: 0,
            scale: 1.0,
            family: 0,
            pos,
            parent: 0,
            up: 0,
        };
        let shown = |role| Some((States::default(), role));
        let ask = |nodes: &[(Option<(States, u32)>, Ext)]| {
            let level: Vec<Node> = (0..nodes.len()).map(node).collect();
            let info: Vec<_> = nodes.iter().map(|n| n.0).collect();
            let got: Vec<BoxAndKids> = nodes.iter().map(|n| (Some(n.1), None)).collect();
            qt_wants_children(&level, &[nodes.len()], &info, &got)
        };
        // A panel, a hidden one, a button, a panel scrolled out of the clip box.
        let out = ext(0, 200, 50, 20);
        assert_eq!(
            ask(&[
                (shown(PANEL), ext(0, 0, 50, 20)),
                (None, ext(0, 20, 50, 20)),
                (shown(PUSH_BUTTON), ext(0, 40, 50, 20)),
                (shown(PANEL), out),
            ]),
            [0]
        );
        // A button over an earlier sibling hides it if it has something in it.
        let b = ext(0, 0, 50, 20);
        assert_eq!(
            ask(&[(shown(PUSH_BUTTON), b), (shown(PUSH_BUTTON), b)]),
            [1]
        );
        // Not over one that is out of sight itself.
        assert!(ask(&[(shown(PANEL), out), (shown(PANEL), out)]).is_empty());
    }

    #[test]
    fn a_popup_after_the_page_in_its_body_is_a_layer_over_it() {
        // T3 Code: the app, then a thread's pull requests open over its sidebar.
        let page = ext(0, 0, 1428, 1024);
        let popup = ext(11, 437, 452, 410);
        let layers = page_layers(&[Some((page, true)), Some((popup, true))]);
        assert_eq!(layers, vec![vec![popup], vec![]]);
    }

    fn path(n: u32) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!("/org/a11y/atspi/accessible/{n}")).unwrap()
    }

    #[test]
    fn medium_lists_change_strategy_when_half_the_rows_are_hidden() {
        use ChildHint::*;
        assert_eq!(child_hint(40, 40), Direct);
        assert_eq!(child_hint(41, 20), Direct);
        assert_eq!(child_hint(41, 21), Sparse);
        assert_eq!(child_hint(100, 49), Direct);
        assert_eq!(child_hint(100, 50), Sparse);
        assert_eq!(child_hint(127, 127), Sparse);
        assert_eq!(child_hint(128, 0), Count);
        // A previous sparse hint must respect the current count, including
        // when the list shrinks enough to be needed for overlay detection.
        assert!(!use_collection(0, Sparse));
        assert!(!use_collection(40, Sparse));
        assert!(use_collection(41, Sparse));
        assert!(!use_collection(100, Count));
        assert!(use_collection(128, Count));
        assert!(!use_collection(MAX_NODES + 1, Sparse));
    }

    #[test]
    fn a_tab_can_finish_animating_without_resizing_the_page() {
        let tab = ext(266, 0, 172, 41);
        let button = ext(432, 0, 28, 41);
        let expected = [tab, button];
        let answer = |e| Some(Answer::Extents(e));
        assert!(same_boxes(&expected, &[answer(tab), answer(button)]));
        assert!(!same_boxes(
            &expected,
            &[answer(ext(266, 0, 256, 41)), answer(button)]
        ));
        assert!(!same_boxes(
            &expected,
            &[answer(tab), answer(ext(516, 0, 28, 41))]
        ));
        assert!(!same_boxes(&expected, &[answer(tab), None]));
    }

    #[test]
    fn browser_controls_require_the_same_frame_page_and_geometry_and_expire() {
        let obj = |n| Obj {
            bus: ":1.4".into(),
            path: path(n),
        };
        let now = Instant::now();
        let bounds = ext(0, 0, 800, 600);
        let size = (800., 600.);
        let page = Page {
            doc: obj(2),
            parent: obj(1),
            viewport: ext(0, 64, 800, 536),
            container: ext(0, 64, 800, 536),
        };
        let kids = vec![Some(page.doc.clone())];
        let parent = UiNode {
            info: None,
            got: (None, Some(kids.clone())),
        };
        let cache = UiCache {
            since: now,
            frame: obj(0),
            bounds,
            size,
            nodes: HashMap::from([(page.parent.clone(), parent)]),
            pages: vec![page],
        };
        assert!(cache.fits(&obj(0), bounds, size, now));
        assert!(!cache.fits(&obj(3), bounds, size, now));
        assert!(!cache.fits(&obj(0), ext(1, 0, 800, 600), size, now));
        assert!(!cache.fits(&obj(0), bounds, (801., 600.), now));
        assert!(!cache.fits(&obj(0), bounds, size, now + UI_TTL));
        let p = &cache.pages[0];
        assert!(cache.same_page(p, p.viewport, p.container, &kids));
        assert!(!cache.same_page(p, bounds, p.container, &kids));
        assert!(!cache.same_page(p, p.viewport, bounds, &kids));
        assert!(!cache.same_page(p, p.viewport, p.container, &[Some(obj(3))]));
        assert!(!cache.same_page(p, p.viewport, p.container, &[]));
    }

    #[test]
    fn only_a_plausible_collection_reply_can_replace_get_children() {
        let obj = |n| Obj {
            bus: ":1.4".into(),
            path: path(n),
        };
        let parent = obj(0);
        let valid = |kids: &[Option<Obj>]| valid_matches(&parent, kids, 2);
        assert!(valid(&[Some(obj(2))]));
        assert!(valid(&[Some(obj(2)), Some(obj(1))]));
        assert!(valid(&[]));
        assert!(!valid(&[None]));
        assert!(!valid(&[Some(obj(0))]));
        assert!(!valid(&[Some(obj(1)), Some(obj(1))]));
        assert!(!valid(&[Some(obj(1)), Some(obj(2)), Some(obj(3))]));
        assert!(!valid(&[Some(Obj {
            bus: ":1.5".into(),
            ..obj(1)
        })]));
    }

    fn visit(n: u32, parent: usize, plain: bool) -> Visit {
        Visit {
            path: path(n),
            parent,
            doc_depth: 0,
            plain,
        }
    }

    #[test]
    fn a_target_makes_its_ancestors_worth_a_scan_but_not_its_cousins() {
        // frame > (section > button), (paragraph > text)
        let visits = vec![
            visit(0, usize::MAX, true),
            visit(1, 0, true),
            visit(2, 1, false),
            visit(3, 0, true),
            visit(4, 3, true),
        ];
        let t = tree(":1.6", visits);
        let inert = |n| t.nodes[&path(n)].inert;
        assert!(!inert(0) && !inert(1) && !inert(2));
        assert!(inert(3) && inert(4));
        assert_eq!(t.nodes[&path(3)].kids, vec![path(4)]);
        assert_eq!(t.nodes[&path(4)].parent, Some(path(3)));
        assert_eq!(t.nodes[&path(0)].parent, None);
    }

    #[test]
    fn boxes_are_kept_only_for_nodes_that_can_still_be_checked() {
        let visits = vec![
            visit(0, usize::MAX, true),
            visit(1, 0, false),
            visit(3, 0, true),
            visit(4, 0, true),
        ];
        let mut old = Tree {
            bus: ":1.6".into(),
            nodes: HashMap::new(),
        };
        let b = ext(1, 2, 3, 4);
        let quiet_old = NodeInfo {
            parent: None,
            kids: vec![],
            doc_depth: 0,
            inert: true,
            ext: Some(b),
        };
        old.nodes.insert(path(3), quiet_old);
        let mut t = tree(":1.6", visits);
        let fresh = ext(5, 6, 7, 8);
        t.keep_boxes(Some(&old), vec![(path(4), fresh), (path(1), fresh)]);
        assert_eq!(t.nodes[&path(3)].ext, Some(b));
        assert_eq!(t.nodes[&path(4)].ext, Some(fresh));
        // Has a target under it: its box doesn't matter.
        assert_eq!(t.nodes[&path(1)].ext, None);
        // Another application's tree lends nothing.
        let mut u = tree(":1.7", vec![visit(3, usize::MAX, true)]);
        u.keep_boxes(Some(&old), vec![]);
        assert_eq!(u.nodes[&path(3)].ext, None);
    }

    // Zelium (Chromium) with --force-device-scale-factor=1.25 on a 1x output, as measured: a
    // window of 942x1024 whose frame has the shadows, the body under it, a page and its view.
    const ZELIUM: (f64, f64) = (942.0, 1024.0);

    #[test]
    fn a_body_in_units_of_its_own_gives_their_scale() {
        let (ww, wh) = ZELIUM;
        let frame = ext(0, 0, 786, 862);
        assert_eq!(frame_mapping(frame, ww, wh).0, "Surface");
        let k = body_scale(frame, ext(16, 10, 754, 820), ww, wh).unwrap();
        assert!((k - 1.25).abs() < 0.002, "{k}");
        // The panels the size of the frame above it, and a pane under it.
        assert_eq!(body_scale(frame, frame, ww, wh), None);
        assert_eq!(body_scale(frame, ext(228, 10, 542, 820), ww, wh), None);
    }

    #[test]
    fn a_page_in_pixels_has_the_scale_of_its_view() {
        let s = page_scale(ext(287, 22, 665, 1005), ext(229, 17, 534, 806));
        assert!((s - 1.25).abs() < 0.01, "{s}");
        // T3 Code's page is its view.
        let page = ext(0, 0, 1896, 1024);
        assert_eq!(page_scale(page, page), 1.0);
        // A page lower in a larger view, and one wider only.
        assert_eq!(page_scale(ext(0, 80, 900, 600), ext(0, 0, 900, 700)), 1.0);
        assert_eq!(page_scale(ext(0, 0, 1000, 700), ext(0, 0, 800, 700)), 1.0);
    }

    #[test]
    fn under_a_scale_of_its_own_views_are_scaled_and_pages_go_over_as_they_are() {
        let (ww, _) = ZELIUM;
        let k = ww / 754.0;
        let page = page_scale(ext(287, 22, 665, 1005), ext(229, 17, 534, 806));
        // A tab in the sidebar, as Zelium gave it: 1.25 times as large in the window.
        let tab = Found {
            at: (0, 0),
            b: [24.0, 90.0, 85.0, 136.0],
            cx: 0.0,
            cy: 0.0,
            page: 1.0,
            in_doc: false,
            row: false,
        };
        let want = [30.0, 112.5, 106.25, 170.0];
        for (a, b) in tab.place(0.0, 0.0, k).iter().zip(want) {
            assert!((a - b).abs() < 0.1, "{a} {b}");
        }
        // The page's Reply button, in the window's pixels already.
        let reply = [788.0, 463.0, 821.0, 496.0];
        let button = Found {
            b: reply.map(|v| v / page),
            page,
            in_doc: true,
            ..tab
        };
        for (a, b) in button.place(0.0, 0.0, k).iter().zip(reply) {
            assert!((a - b).abs() < 1e-9, "{a} {b}");
        }
        // A page in pixels twice the window's units (Chromium on a 2x output) is halved.
        let halved = Found {
            b: [50.0, 50.0, 60.0, 60.0],
            page: 2.0,
            in_doc: true,
            ..tab
        };
        assert_eq!(halved.place(0.0, 0.0, 1.0), [50.0, 50.0, 60.0, 60.0]);
    }

    fn sib(b: [f64; 4], kids: bool, holds: bool) -> Sib {
        Sib {
            b,
            solid: kids || holds,
            kids,
            generic: true,
            holds,
        }
    }

    // Proton Mail in Zelium, narrow, its sidebar open: the page's container holds the sidebar,
    // its backdrop, the header and the main area, in that order (pixels).
    const SIDEBAR: [f64; 4] = [287.0, 22.0, 579.0, 1027.0];
    const BACKDROP: [f64; 4] = [287.0, 22.0, 952.0, 1027.0];
    const HEADER: [f64; 4] = [287.0, 22.0, 952.0, 70.0];
    const MAIN: [f64; 4] = [287.0, 69.0, 952.0, 1027.0];

    #[test]
    fn a_drawer_before_the_page_is_laid_over_it_and_its_backdrop_hides_the_rest() {
        let sibs = [
            sib(SIDEBAR, true, true),
            sib(BACKDROP, false, false),
            sib(HEADER, true, true),
            sib(MAIN, true, true),
        ];
        let over = laid_over(&sibs);
        assert_eq!(
            over,
            vec![vec![], vec![BACKDROP], vec![BACKDROP], vec![BACKDROP]]
        );
        // Without the backdrop only what is under the sidebar is hidden.
        let over = laid_over(&[sibs[0], sibs[2], sibs[3]]);
        assert_eq!(over, vec![vec![], vec![SIDEBAR], vec![SIDEBAR]]);
    }

    #[test]
    fn a_backdrop_is_an_empty_generic_box_next_to_what_is_laid_over() {
        let image = Sib {
            generic: false,
            ..sib(BACKDROP, false, false)
        };
        let fab = sib([868.0, 898.0, 928.0, 959.0], false, true);
        for sibs in [
            // An image, not a box.
            [
                sib(SIDEBAR, true, true),
                image,
                sib(HEADER, true, true),
                sib(MAIN, true, true),
            ],
            // Next to a floating button with nothing in it.
            [
                fab,
                sib(BACKDROP, false, false),
                sib(HEADER, true, true),
                sib(MAIN, true, true),
            ],
        ] {
            assert!(laid_over(&sibs).iter().all(|o| !o.contains(&BACKDROP)));
        }
    }

    #[test]
    fn boxes_in_the_flow_and_a_layer_over_the_whole_page_hide_nothing() {
        let footer = [287.0, 1027.0, 952.0, 1100.0];
        let flow = [
            sib(HEADER, true, true),
            sib(MAIN, true, true),
            sib(footer, true, true),
        ];
        assert!(laid_over(&flow).iter().all(Vec::is_empty));
        let app = [0.0, 0.0, 1000.0, 1000.0];
        let popups = [sib(app, true, true), sib(app, true, true)];
        assert!(laid_over(&popups).iter().all(Vec::is_empty));
    }

    #[test]
    fn a_button_over_a_row_hides_only_what_is_under_it() {
        // T3 Code: a project's row and its "new thread" button at its end.
        let row = [0.0, 0.0, 300.0, 32.0];
        let plus = [270.0, 4.0, 294.0, 28.0];
        let over = laid_over(&[sib(row, false, true), sib(plus, false, true)]);
        assert_eq!(over, vec![vec![plus], vec![]]);
    }

    #[test]
    fn empty_or_page_sized_later_boxes_are_not_layers() {
        let page = ext(0, 0, 1428, 1024);
        // A layer waiting for a popup, and an app rendered after a skip link.
        let waiting = ext(0, 0, 400, 300);
        let app = ext(0, 0, 1428, 1000);
        let layers = page_layers(&[
            Some((page, true)),
            Some((waiting, false)),
            Some((app, true)),
        ]);
        assert!(layers.iter().all(|l| l.is_empty()));
    }
}
