//! The bits of AT-SPI the helper needs, spoken directly over D-Bus.
//!
//! Every question to an application (a node's role, its states, its box, its children) is one
//! round trip through the accessibility bus into the application's main loop. Asked one after
//! another, as libatspi does, a window of a few hundred nodes takes 100-150 ms, nearly all of it
//! waiting; [`Bus::batch`] sends a whole list of questions before waiting for the first answer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use futures_lite::{future, StreamExt};
use zbus::message::Type;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{Connection, MatchRule, Message, MessageStream};

pub const PUSH_BUTTON: u32 = 43;
pub const TOGGLE_BUTTON: u32 = 62;
pub const CHECK_BOX: u32 = 7;
pub const RADIO_BUTTON: u32 = 44;
pub const LINK: u32 = 88;
pub const ENTRY: u32 = 79;
pub const PASSWORD_TEXT: u32 = 40;
pub const COMBO_BOX: u32 = 11;
pub const SPIN_BUTTON: u32 = 52;
pub const SLIDER: u32 = 51;
pub const MENU_ITEM: u32 = 35;
pub const CHECK_MENU_ITEM: u32 = 8;
pub const RADIO_MENU_ITEM: u32 = 45;
pub const MENU: u32 = 33;
pub const PAGE_TAB: u32 = 37;
pub const LIST_ITEM: u32 = 32;
pub const TREE_ITEM: u32 = 91;
pub const TOOL_BAR: u32 = 63;
pub const DOCUMENT_WEB: u32 = 95;
pub const ICON: u32 = 26;
pub const SEPARATOR: u32 = 50;
pub const SCROLL_BAR: u32 = 48;
pub const PROGRESS_BAR: u32 = 42;

pub const ACTIVE: u32 = 1;
pub const EDITABLE: u32 = 7;
pub const FOCUSABLE: u32 = 11;
pub const SELECTABLE: u32 = 22;
pub const SHOWING: u32 = 25;

/// Coordinates relative to the window, as the toolkit sees it (see `frame_mapping`).
const COORD_WINDOW: u32 = 1;
/// An application that hasn't answered by then is busy; the scan goes on without it.
const CALL_TIMEOUT: Duration = Duration::from_millis(800);
const REGISTRY: &str = "org.a11y.atspi.Registry";
pub const ROOT: &str = "/org/a11y/atspi/accessible/root";
pub const NULL: &str = "/org/a11y/atspi/null";
/// A node's role is remembered while one of the last this many scans asked for it.
const ROLE_SCANS: u32 = 8;
/// And asked again after this long, in case a toolkit changes a role without saying so.
const ROLE_TTL: Duration = Duration::from_secs(10);
/// Past this many (a run of huge windows), the remembered roles are dropped.
const MAX_ROLES: usize = 50_000;
/// Toolkits whose node paths are never given to another node: atk-bridge (GTK 3, Chromium,
/// Firefox) numbers nodes with a counter that only goes up, GTK 4 names them by random UUIDs.
/// Qt counts up too since 6.5 (QTBUG-105962: Qt 5 handed a new node the id of the one just
/// gone). A node's role can only be remembered by its path in these.
const STABLE_PATHS: &[&str] = &["Chromium", "Gecko", "gtk", "GAIL", "GTK"];

/// Event types, in the registry's spelling, that make the focused window rescan, and a role
/// change, which makes the remembered role wrong (Qt matches the detail's spelling exactly;
/// atk-bridge sends role changes anyway).
const EVENTS: &[&str] = &[
    "Object:PropertyChange:AccessibleRole",
    "Window:Activate",
    "Object:StateChanged:Focused",
    "Object:StateChanged:Showing",
    "Object:StateChanged:Visible",
    "Object:ChildrenChanged",
    "Object:BoundsChanged",
    "Object:VisibleDataChanged",
    "Document:LoadComplete",
    "Document:Reload",
];
const EVENT_INTERFACES: &[&str] = &[
    "org.a11y.atspi.Event.Object",
    "org.a11y.atspi.Event.Window",
    "org.a11y.atspi.Event.Document",
];

/// A node: the application's bus name and the node's object path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Obj {
    pub bus: String,
    pub path: OwnedObjectPath,
}

/// A node's box in window coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ext {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct States(u64);

impl States {
    pub fn contains(self, state: u32) -> bool {
        self.0 >> state & 1 == 1
    }
}

/// One question to a node.
#[derive(Debug, Clone, Copy)]
pub enum Ask {
    States,
    Role,
    Extents,
    Children,
    Parent,
    ChildCount,
    ShowingChildren,
    Name,
}

/// Collection.GetMatches takes signed 32-bit words for the state and role masks.
/// MATCH_ALL with no constraints accepts every role, including generic containers.
type CollectionRule = (
    Vec<i32>,
    i32,
    HashMap<String, String>,
    i32,
    Vec<i32>,
    i32,
    Vec<String>,
    i32,
    bool,
);

fn showing_children() -> (CollectionRule, u32, i32, bool) {
    const ALL: i32 = 1;
    const CANONICAL: u32 = 1;
    let rule = (
        vec![1 << SHOWING, 0],
        ALL,
        HashMap::new(),
        ALL,
        vec![0; 4],
        ALL,
        vec![],
        ALL,
        false,
    );
    // No count limit, direct children only. Descending here would lose the hierarchy.
    (rule, CANONICAL, 0, false)
}

pub enum Answer {
    States(States),
    Role(u32),
    Extents(Ext),
    Children(Vec<Option<Obj>>),
    Parent(Obj),
    ChildCount(usize),
    Name(String),
}

impl Answer {
    pub fn states(&self) -> Option<States> {
        match self {
            Answer::States(s) => Some(*s),
            _ => None,
        }
    }
    pub fn role(&self) -> Option<u32> {
        match self {
            Answer::Role(r) => Some(*r),
            _ => None,
        }
    }
    pub fn extents(&self) -> Option<Ext> {
        match self {
            Answer::Extents(e) => Some(*e),
            _ => None,
        }
    }
    pub fn into_children(self) -> Option<Vec<Option<Obj>>> {
        match self {
            Answer::Children(c) => Some(c),
            _ => None,
        }
    }
    pub fn into_name(self) -> Option<String> {
        match self {
            Answer::Name(n) => Some(n),
            _ => None,
        }
    }
}

/// A child added to or removed from the node that sent Object:ChildrenChanged.
#[derive(Debug, Clone)]
pub struct ChildChange {
    pub added: bool,
    pub child: Option<Obj>,
}

/// Which query to try next. Neither the count nor the matching rows are cached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChildHint {
    #[default]
    Count,
    Direct,
    Sparse,
}

/// A remembered role: when it was asked, and the last scan that wanted it.
struct Role {
    role: u32,
    children: ChildHint,
    asked: Instant,
    scan: u32,
}

pub struct Bus {
    conn: Connection,
    pids: RefCell<HashMap<String, Option<u32>>>,
    /// Per application: its toolkit, and whether its node paths are never reused. Bus names
    /// are never reused either.
    toolkits: RefCell<HashMap<String, (String, bool)>>,
    roles: RefCell<HashMap<Obj, Role>>,
    /// Scans done, for forgetting the roles of nodes no scan meets any more.
    scans: Cell<u32>,
}

/// The accessibility bus's address (it is not the session bus).
pub fn address() -> zbus::Result<String> {
    if let Ok(addr) = std::env::var("AT_SPI_BUS_ADDRESS") {
        return Ok(addr);
    }
    let session = zbus::blocking::Connection::session()?;
    let reply = session.call_method(
        Some("org.a11y.Bus"),
        "/org/a11y/bus",
        Some("org.a11y.Bus"),
        "GetAddress",
        &(),
    )?;
    reply.body().deserialize()
}

/// Ask toolkits to expose their trees (Firefox and Qt watch this flag).
pub fn enable_accessibility() -> zbus::Result<()> {
    let session = zbus::blocking::Connection::session()?;
    session.call_method(
        Some("org.a11y.Bus"),
        "/org/a11y/bus",
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &(
            "org.a11y.Status",
            "IsEnabled",
            zbus::zvariant::Value::from(true),
        ),
    )?;
    Ok(())
}

impl Bus {
    pub fn new(addr: &str) -> zbus::Result<Bus> {
        // No thread of its own reading the replies: they are read by whoever waits for them
        // (see `block_on`), so each answer doesn't wake two threads. Nothing else comes in on
        // this connection; the events have theirs.
        let conn = zbus::block_on(
            zbus::connection::Builder::address(addr)?
                .internal_executor(false)
                .build(),
        )?;
        Ok(Bus {
            conn,
            pids: Default::default(),
            toolkits: Default::default(),
            roles: Default::default(),
            scans: Cell::new(0),
        })
    }

    /// Runs `f`, which asks this bus things, to the end. The connection's socket is only read
    /// in here: answers that come later wait in it and are thrown away by the next call.
    pub fn block_on<T>(&self, f: impl Future<Output = T>) -> T {
        let ex = self.conn.executor();
        zbus::block_on(future::or(f, async {
            loop {
                ex.tick().await;
            }
        }))
    }

    fn question(&self, obj: &Obj, ask: Ask) -> zbus::Result<Message> {
        let (iface, member) = match ask {
            Ask::States => ("org.a11y.atspi.Accessible", "GetState"),
            Ask::Role => ("org.a11y.atspi.Accessible", "GetRole"),
            Ask::Children => ("org.a11y.atspi.Accessible", "GetChildren"),
            Ask::ShowingChildren => ("org.a11y.atspi.Collection", "GetMatches"),
            Ask::Extents => ("org.a11y.atspi.Component", "GetExtents"),
            Ask::Name | Ask::ChildCount | Ask::Parent => ("org.freedesktop.DBus.Properties", "Get"),
        };
        let mut b = Message::method_call(obj.path.clone().into_inner(), member)?
            .destination(obj.bus.as_str())?
            .interface(iface)?;
        if let Some(me) = self.conn.unique_name() {
            b = b.sender(me)?;
        }
        match ask {
            Ask::Extents => b.build(&(COORD_WINDOW,)),
            Ask::ShowingChildren => b.build(&showing_children()),
            Ask::Parent => b.build(&("org.a11y.atspi.Accessible", "Parent")),
            Ask::ChildCount => b.build(&("org.a11y.atspi.Accessible", "ChildCount")),
            Ask::Name => b.build(&("org.a11y.atspi.Accessible", "Name")),
            _ => b.build(&()),
        }
    }

    /// Asks all the questions at once and waits for the answers; a failed or late one is None.
    /// A role already known is answered from memory.
    pub async fn batch(&self, asks: &[(&Obj, Ask)]) -> Vec<Option<Answer>> {
        if asks.is_empty() {
            return vec![];
        }
        let deadline = Instant::now() + CALL_TIMEOUT;
        let mut answers: Vec<Option<Answer>> = asks.iter().map(|_| None).collect();
        // Replies are picked out of everything the connection receives by their serial
        // numbers, so one waiting stream and one timer serve the whole batch. The stream is
        // made before the first question goes out, so that no answer slips past, and dropped
        // after the last: one that isn't read would stop the connection receiving anything
        // once its queue is full.
        let mut replies = MessageStream::from(&self.conn);
        let mut waiting = HashMap::with_capacity(asks.len());
        for (i, &(obj, ask)) in asks.iter().enumerate() {
            if let Ask::Role = ask {
                if let Some(role) = self.known_role(obj) {
                    answers[i] = Some(Answer::Role(role));
                    continue;
                }
            }
            let Ok(msg) = self.question(obj, ask) else {
                continue;
            };
            if self.conn.send(&msg).await.is_ok() {
                waiting.insert(msg.primary_header().serial_num(), i);
            }
        }
        let mut timer = async_io::Timer::at(deadline);
        while !waiting.is_empty() {
            let next = future::or(replies.next(), async {
                (&mut timer).await;
                None
            });
            let Some(Ok(msg)) = next.await else { break };
            let Some(i) = msg.header().reply_serial().and_then(|s| waiting.remove(&s)) else {
                continue;
            };
            if msg.message_type() != Type::MethodReturn {
                continue;
            }
            let (obj, ask) = asks[i];
            answers[i] = parse(&msg, ask, &obj.bus);
            if let Some(Answer::Role(role)) = answers[i] {
                self.remember_role(obj, role);
            }
        }
        answers
    }

    pub async fn one(&self, obj: &Obj, ask: Ask) -> Option<Answer> {
        self.batch(&[(obj, ask)]).await.pop().flatten()
    }

    async fn app_property(&self, bus: &str, name: &str) -> Option<String> {
        let reply = self
            .conn
            .call_method(
                Some(bus),
                ROOT,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.a11y.atspi.Application", name),
            )
            .await
            .ok()?;
        String::try_from(reply.body().deserialize::<OwnedValue>().ok()?).ok()
    }

    /// The toolkit of the node's application; asked once per application.
    pub async fn toolkit(&self, obj: &Obj) -> Option<String> {
        if let Some((name, _)) = self.toolkits.borrow().get(&obj.bus) {
            return Some(name.clone());
        }
        let name = self.app_property(&obj.bus, "ToolkitName").await?;
        let stable = if name == "Qt" {
            let version = self.app_property(&obj.bus, "Version").await;
            let mut parts = version.as_deref().unwrap_or("").split('.');
            let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
            let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
            (major, minor) >= (6, 5)
        } else {
            STABLE_PATHS.contains(&name.as_str())
        };
        self.toolkits
            .borrow_mut()
            .insert(obj.bus.clone(), (name.clone(), stable));
        Some(name)
    }

    fn stable_paths(&self, bus: &str) -> bool {
        self.toolkits.borrow().get(bus).is_some_and(|&(_, s)| s)
    }

    fn known_role(&self, obj: &Obj) -> Option<u32> {
        if !self.stable_paths(&obj.bus) {
            return None;
        }
        let mut roles = self.roles.borrow_mut();
        let r = roles.get_mut(obj)?;
        if r.asked.elapsed() >= ROLE_TTL {
            return None;
        }
        r.scan = self.scans.get();
        Some(r.role)
    }

    fn remember_role(&self, obj: &Obj, role: u32) {
        if self.stable_paths(&obj.bus) {
            let r = Role {
                role,
                children: ChildHint::Count,
                asked: Instant::now(),
                scan: self.scans.get(),
            };
            self.roles.borrow_mut().insert(obj.clone(), r);
        }
    }

    pub fn child_hint(&self, obj: &Obj) -> ChildHint {
        self.roles
            .borrow()
            .get(obj)
            .map(|r| r.children)
            .unwrap_or_default()
    }

    pub fn note_children(&self, obj: &Obj, hint: ChildHint) {
        if let Some(r) = self.roles.borrow_mut().get_mut(obj) {
            r.children = hint;
        }
    }

    /// The node said its role changed.
    pub fn forget_role(&self, bus: &str, path: &OwnedObjectPath) {
        let obj = Obj {
            bus: bus.to_owned(),
            path: path.clone(),
        };
        self.roles.borrow_mut().remove(&obj);
    }

    /// A scan is done: forget the roles the last few didn't need.
    pub fn scan_done(&self) {
        let scan = self.scans.get().wrapping_add(1);
        self.scans.set(scan);
        let mut roles = self.roles.borrow_mut();
        roles.retain(|_, r| scan.wrapping_sub(r.scan) <= ROLE_SCANS);
        if roles.len() > MAX_ROLES {
            roles.clear();
        }
    }

    /// The process behind a bus name; names are never reused, so it is asked once.
    pub async fn pid(&self, bus: &str) -> Option<u32> {
        if let Some(&pid) = self.pids.borrow().get(bus) {
            return pid;
        }
        let pid = async {
            let reply = self
                .conn
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "GetConnectionUnixProcessID",
                    &(bus,),
                )
                .await
                .ok()?;
            reply.body().deserialize::<u32>().ok()
        }
        .await;
        self.pids.borrow_mut().insert(bus.to_owned(), pid);
        pid
    }

    /// The window's top level node in the application with that process: the one named like
    /// the window, or else the active one, or else one whose name is part of the title. Also
    /// how many top levels the application has.
    pub async fn find_frame(&self, pid: u32, title: &str) -> Option<(Obj, usize)> {
        let desktop = Obj {
            bus: REGISTRY.into(),
            path: OwnedObjectPath::try_from(ROOT).ok()?,
        };
        let apps = self.one(&desktop, Ask::Children).await?.into_children()?;
        let mut tops = vec![];
        for app in apps.into_iter().flatten() {
            if self.pid(&app.bus).await != Some(pid) {
                continue;
            }
            // Any top level: Telegram's (Qt) is a "filler", not a frame.
            if let Some(kids) = self
                .one(&app, Ask::Children)
                .await
                .and_then(Answer::into_children)
            {
                tops.extend(kids.into_iter().flatten());
            }
        }
        let asks: Vec<_> = tops
            .iter()
            .flat_map(|t| [(t, Ask::Name), (t, Ask::States)])
            .collect();
        let mut answers = self.batch(&asks).await.into_iter();
        let mut info = vec![];
        while let (Some(name), Some(states)) = (answers.next(), answers.next()) {
            let name = name.and_then(Answer::into_name);
            let states = states.and_then(|s| s.states());
            let active = states.is_some_and(|s| s.contains(ACTIVE));
            let showing = states.is_some_and(|s| s.contains(SHOWING));
            info.push((name, active, showing));
        }
        // Last, the only one showing: Chromium names the window of a pinned tab
        // "<title> - Pinned - <browser>", the window's title has no "Pinned", and it isn't active
        // while another window has the focus (`magnepad --scan`).
        let alone = info.iter().filter(|i| i.2).count() == 1;
        type Pick<'a> = &'a dyn Fn(&Option<String>, bool, bool) -> bool;
        // Two windows can have the same tab title. Prefer the active one on a tie.
        let picks: [Pick; 5] = [
            &|name, active, _| active && name.as_deref() == Some(title),
            &|name, _, _| name.as_deref() == Some(title),
            &|_, active, _| active,
            &|name, _, _| {
                name.as_deref()
                    .is_some_and(|n| !n.is_empty() && title.contains(n))
            },
            &|_, _, showing| alone && showing,
        ];
        picks.iter().find_map(|pick| {
            tops.iter()
                .zip(&info)
                .find(|(_, (name, active, showing))| pick(name, *active, *showing))
                .map(|(t, _)| (t.clone(), tops.len()))
        })
    }
}

fn parse(msg: &Message, ask: Ask, bus: &str) -> Option<Answer> {
    let body = msg.body();
    Some(match ask {
        Ask::States => {
            let words: Vec<u32> = body.deserialize().ok()?;
            let bits = words
                .iter()
                .take(2)
                .enumerate()
                .fold(0u64, |b, (i, w)| b | (*w as u64) << (32 * i));
            Answer::States(States(bits))
        }
        Ask::Role => Answer::Role(body.deserialize().ok()?),
        Ask::Parent => {
            let (name, path) =
                <(String, OwnedObjectPath)>::try_from(body.deserialize::<OwnedValue>().ok()?)
                    .ok()?;
            let bus = if name.is_empty() {
                bus.to_owned()
            } else {
                name
            };
            Answer::Parent(Obj { bus, path })
        }
        Ask::Extents => {
            let (x, y, w, h): (i32, i32, i32, i32) = body.deserialize().ok()?;
            Answer::Extents(Ext { x, y, w, h })
        }
        Ask::Children | Ask::ShowingChildren => {
            let kids: Vec<(String, OwnedObjectPath)> = body.deserialize().ok()?;
            Answer::Children(
                kids.into_iter()
                    .map(|(name, path)| {
                        // An empty bus name means the same application.
                        let bus = if name.is_empty() {
                            bus.to_owned()
                        } else {
                            name
                        };
                        (path.as_str() != NULL).then_some(Obj { bus, path })
                    })
                    .collect(),
            )
        }
        Ask::ChildCount => {
            let count = i32::try_from(body.deserialize::<OwnedValue>().ok()?).ok()?;
            Answer::ChildCount(count.try_into().ok()?)
        }
        Ask::Name => Answer::Name(String::try_from(body.deserialize::<OwnedValue>().ok()?).ok()?),
    })
}

/// Registers for the events that should make the focused window rescan and sends each one to
/// `tx`, until the bus goes away; role changes too, which don't.
pub fn listen(addr: &str, tx: Sender<crate::Msg>) -> zbus::Result<()> {
    let conn = zbus::blocking::connection::Builder::address(addr)?.build()?;
    let messages = zbus::blocking::MessageIterator::from(&conn);
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
    for iface in EVENT_INTERFACES {
        dbus.add_match_rule(
            MatchRule::builder()
                .msg_type(Type::Signal)
                .interface(*iface)?
                .build(),
        )?;
    }
    // Toolkits only send the events someone registered for.
    for event in EVENTS {
        conn.call_method(
            Some(REGISTRY),
            "/org/a11y/atspi/registry",
            Some(REGISTRY),
            "RegisterEvent",
            &(*event, Vec::<&str>::new(), ""),
        )?;
    }
    for msg in messages {
        let msg = msg?;
        let header = msg.header();
        let (Some(iface), Some(member), Some(sender), Some(path)) = (
            header.interface(),
            header.member(),
            header.sender(),
            header.path(),
        ) else {
            continue;
        };
        if !EVENT_INTERFACES.contains(&iface.as_str()) {
            continue;
        }
        let (sender, path) = (sender.to_string(), OwnedObjectPath::from(path.clone()));
        let event = match member.as_str() {
            "PropertyChange" if kind(&msg).as_deref() == Some("accessible-role") => {
                crate::Msg::RoleChanged { sender, path }
            }
            m if wanted(&msg, m) => crate::Msg::Atspi {
                change: (m == "ChildrenChanged")
                    .then(|| child_change(&msg, &sender))
                    .flatten(),
                member: m.to_owned(),
                object: iface.as_str() == EVENT_INTERFACES[0],
                sender,
                path,
            },
            _ => continue,
        };
        if tx.send(event).is_err() {
            break;
        }
    }
    Ok(())
}

/// An event's kind: its body is (kind, detail1, detail2, any data, properties).
fn kind(msg: &Message) -> Option<String> {
    let body = msg.body();
    let body = body.deserialize::<zbus::zvariant::Structure>().ok()?;
    let kind = body.fields().first().and_then(|f| <&str>::try_from(f).ok());
    kind.map(str::to_owned)
}

/// ChildrenChanged's kind ("add" or "remove") and child, the any-data (bus name, path).
fn child_change(msg: &Message, sender: &str) -> Option<ChildChange> {
    let body = msg.body();
    let body = body.deserialize::<zbus::zvariant::Structure>().ok()?;
    let fields = body.fields();
    let added = <&str>::try_from(fields.first()?).ok()?.starts_with("add");
    let child = fields
        .get(3)
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| v.downcast::<(String, OwnedObjectPath)>().ok())
        .filter(|(_, path)| path.as_str() != NULL)
        .map(|(bus, path)| Obj {
            bus: if bus.is_empty() {
                sender.to_owned()
            } else {
                bus
            },
            path,
        });
    Some(ChildChange { added, child })
}

fn wanted(msg: &Message, member: &str) -> bool {
    match member {
        "Activate" | "ChildrenChanged" | "BoundsChanged" | "VisibleDataChanged"
        | "LoadComplete" | "Reload" => true,
        "StateChanged" => matches!(
            kind(msg).as_deref(),
            Some("focused" | "showing" | "visible")
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{ObjectPath, Value};

    #[test]
    fn parent_property_keeps_the_application_of_the_list() {
        let path = "/org/a11y/atspi/accessible/13";
        for (name, expected) in [("", ":1.4"), (":1.5", ":1.5")] {
            let parent = Value::from((name, ObjectPath::try_from(path).unwrap()));
            let msg = Message::signal(ROOT, "org.example.Test", "Parent")
                .unwrap()
                .build(&parent)
                .unwrap();
            let Some(Answer::Parent(obj)) = parse(&msg, Ask::Parent, ":1.4") else {
                panic!("expected a parent reference");
            };
            assert_eq!(obj.bus, expected);
            assert_eq!(obj.path.as_str(), path);
        }
    }

    #[test]
    fn collection_requests_only_showing_direct_children() {
        let args = showing_children();
        let msg = Message::method_call(ROOT, "GetMatches")
            .unwrap()
            .build(&args)
            .unwrap();
        assert_eq!(
            msg.body().signature().to_string(),
            "((aiia{ss}iaiiasib)uib)"
        );
        let (rule, order, limit, recurse) = args;
        assert_eq!(rule.0, [1 << SHOWING, 0]);
        assert_eq!(rule.4, [0; 4]);
        assert_eq!(
            (rule.1, rule.3, rule.5, rule.7, rule.8),
            (1, 1, 1, 1, false)
        );
        assert_eq!((order, limit, recurse), (1, 0, false));
    }

    #[test]
    fn unknown_child_count_is_not_an_empty_list() {
        for (count, expected) in [(-1i32, None), (0, Some(0)), (900, Some(900))] {
            let msg = Message::signal(ROOT, "org.example.Test", "Count")
                .unwrap()
                .build(&Value::from(count))
                .unwrap();
            let actual = match parse(&msg, Ask::ChildCount, ":1.1") {
                Some(Answer::ChildCount(n)) => Some(n),
                _ => None,
            };
            assert_eq!(actual, expected);
        }
    }

    fn children_changed(kind: &str, bus: &str, path: &str) -> Message {
        let child = Value::from((bus, ObjectPath::try_from(path).unwrap()));
        let props: HashMap<String, Value> = HashMap::new();
        Message::signal(
            "/org/a11y/atspi/accessible/7",
            "org.a11y.atspi.Event.Object",
            "ChildrenChanged",
        )
        .unwrap()
        .build(&(kind, 0i32, 0i32, child, props))
        .unwrap()
    }

    #[test]
    fn children_changed_says_what_and_which() {
        let msg = children_changed("add", ":1.6", "/org/a11y/atspi/accessible/9");
        let c = child_change(&msg, ":1.6").unwrap();
        assert!(c.added);
        assert_eq!(
            c.child.unwrap().path.as_str(),
            "/org/a11y/atspi/accessible/9"
        );
        // No bus name: the sender's own node.
        let msg = children_changed("remove", "", "/org/a11y/atspi/accessible/9");
        let c = child_change(&msg, ":1.6").unwrap();
        assert!(!c.added);
        assert_eq!(c.child.unwrap().bus, ":1.6");
        assert_eq!(kind(&msg).as_deref(), Some("remove"));
        let msg = children_changed("add", ":1.6", NULL);
        assert!(child_change(&msg, ":1.6").unwrap().child.is_none());
    }
}
