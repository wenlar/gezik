//! org.freedesktop.portal.GlobalShortcuts (spec 9 §9.2, Wayland): a session, one shortcut
//! bound with the user's chord as `preferred_trigger` (the desktop may ask the user and may
//! bind another key: deviation 15), then its Activated signals. No portal: `Unsupported`.
//! And org.freedesktop.portal.FileChooser: one picture (`choose_picture`).

#![cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]

use std::path::{Path, PathBuf};

use crate::choose_picture::{TYPES, patterns};
use crate::linux::dbus::{Message, MsgKind, Value, answer};

pub const DESKTOP: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";
pub const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
pub const SHORTCUT_ID: &str = "show-gezik";
/// Only the portal's signals (the bus resolves the name to its owner): another app cannot
/// answer Gezik's requests or press its shortcut by broadcasting.
pub const RESPONSE_MATCH: &str = "type='signal',sender='org.freedesktop.portal.Desktop',interface='org.freedesktop.portal.Request',member='Response'";
pub const ACTIVATED_MATCH: &str = "type='signal',sender='org.freedesktop.portal.Desktop',interface='org.freedesktop.portal.GlobalShortcuts',member='Activated'";

fn entry(key: &str, value: Value) -> Value {
    Value::Entry(Box::new(Value::Str(key.into())), Box::new(Value::Variant(Box::new(value))))
}

fn portal_call(member: &str, body: Vec<Value>) -> Message {
    Message {
        destination: Some(DESKTOP.into()),
        path: Some(PATH.into()),
        interface: Some(IFACE.into()),
        member: Some(member.into()),
        body,
        ..Message::default()
    }
}

pub fn create_session(token: &str) -> Message {
    portal_call(
        "CreateSession",
        vec![Value::Array(
            "{sv}".into(),
            vec![
                entry("handle_token", Value::Str(token.into())),
                entry("session_handle_token", Value::Str(token.into())),
            ],
        )],
    )
}

pub fn bind(session: &str, trigger: &str, token: &str) -> Message {
    let shortcut = Value::Struct(vec![
        Value::Str(SHORTCUT_ID.into()),
        Value::Array(
            "{sv}".into(),
            vec![
                entry("description", Value::Str(gezik_i18n::t!("Show or hide Gezik").into_owned())),
                entry("preferred_trigger", Value::Str(trigger.into())),
            ],
        ),
    ]);
    portal_call(
        "BindShortcuts",
        vec![
            Value::Path(session.into()),
            Value::Array("(sa{sv})".into(), vec![shortcut]),
            Value::Str(String::new()),
            Value::Array("{sv}".into(), vec![entry("handle_token", Value::Str(token.into()))]),
        ],
    )
}

/// Asks for one picture: `parent` is the window (`x11:<id>`, or empty), `folder` where it starts.
pub fn open_file(parent: &str, folder: Option<&Path>, token: &str) -> Message {
    let types = TYPES.iter().map(|(mime, _)| Value::Struct(vec![Value::U32(1), Value::Str((*mime).into())])).collect();
    let filter =
        Value::Struct(vec![Value::Str(gezik_i18n::t!("Pictures").into_owned()), Value::Array("(us)".into(), types)]);
    let mut options = vec![
        entry("handle_token", Value::Str(token.into())),
        entry("filters", Value::Array("(sa(us))".into(), vec![filter])),
    ];
    if let Some(folder) = folder {
        // Bytes with a NUL at the end.
        let bytes = crate::linux::uri::path_bytes(folder).into_iter().chain([0]).map(Value::Byte).collect();
        options.push(entry("current_folder", Value::Array("y".into(), bytes)));
    }
    let title = gezik_i18n::t!("Background picture").into_owned();
    Message {
        interface: Some("org.freedesktop.portal.FileChooser".into()),
        ..portal_call(
            "OpenFile",
            vec![Value::Str(parent.into()), Value::Str(title), Value::Array("{sv}".into(), options)],
        )
    }
}

/// The file in OpenFile's results.
pub fn chosen_file(results: &[Value]) -> Option<PathBuf> {
    match result(results, "uris")? {
        Value::Array(_, uris) => match uris.first()? {
            Value::Str(uri) => crate::linux::uri::path_from_uri(uri),
            _ => None,
        },
        _ => None,
    }
}

/// zenity's or kdialog's arguments for the same question, where there is no portal.
pub fn program_args(program: &str, folder: Option<&Path>) -> Vec<std::ffi::OsString> {
    let title = gezik_i18n::t!("Background picture");
    let folder = folder.unwrap_or(Path::new("/"));
    if program == "kdialog" {
        let types = TYPES.map(|(mime, _)| mime).join(" ");
        return vec!["--title".into(), (*title).into(), "--getopenfilename".into(), folder.into(), types.into()];
    }
    // With a slash at the end it is the folder to start in, not a file to select.
    let mut start = std::ffi::OsString::from("--filename=");
    start.push(folder.join(""));
    // Its patterns mind upper and lower case.
    let ends = patterns(" ");
    let filter = format!("--file-filter={} | {ends} {}", gezik_i18n::t!("Pictures"), ends.to_uppercase());
    vec!["--file-selection".into(), format!("--title={title}").into(), start, filter.into()]
}

/// The request object a call's reply names (its Response comes later as a signal).
pub fn request_of(reply: &Message) -> Option<&str> {
    match reply.body.first() {
        Some(Value::Path(path)) => Some(path),
        _ => None,
    }
}

/// A Response signal of `request` from the portal (`owner`, its unique name): the code (0
/// done, 1 cancelled by the user, 2 other) and the results. A signal sent straight to Gezik
/// skips the match rules, so its sender is checked here.
pub fn response<'a>(m: &'a Message, request: &str, owner: &str) -> Option<(u32, &'a [Value])> {
    if m.kind != MsgKind::Signal
        || m.sender.as_deref() != Some(owner)
        || m.path.as_deref() != Some(request)
        || m.member.as_deref() != Some("Response")
    {
        return None;
    }
    match m.body.as_slice() {
        [Value::U32(code), Value::Array(_, results)] => Some((*code, results)),
        _ => None,
    }
}

fn result<'a>(results: &'a [Value], key: &str) -> Option<&'a Value> {
    results.iter().find_map(|item| match item {
        Value::Entry(k, v) if matches!(&**k, Value::Str(name) if name == key) => match &**v {
            Value::Variant(inner) => Some(&**inner),
            _ => None,
        },
        _ => None,
    })
}

pub fn session_handle(results: &[Value]) -> Option<String> {
    match result(results, "session_handle")? {
        Value::Str(handle) | Value::Path(handle) => Some(handle.clone()),
        _ => None,
    }
}

/// Whether BindShortcuts' results hold a shortcut.
pub fn bound(results: &[Value]) -> bool {
    matches!(result(results, "shortcuts"), Some(Value::Array(_, list)) if !list.is_empty())
}

/// Gezik's shortcut was pressed in `session`, said by the portal (`owner`).
pub fn activated(m: &Message, session: &str, owner: &str) -> bool {
    m.kind == MsgKind::Signal
        && m.sender.as_deref() == Some(owner)
        && m.interface.as_deref() == Some(IFACE)
        && m.member.as_deref() == Some("Activated")
        && matches!(m.body.as_slice(), [Value::Path(s), Value::Str(id), ..] if s == session && id == SHORTCUT_ID)
}

/// The bus's error when there is no GlobalShortcuts portal.
pub fn unsupported(error: &str) -> bool {
    ["ServiceUnknown", "UnknownMethod", "UnknownInterface", "UnknownObject"].iter().any(|name| error.contains(name))
}

/// Gezik serves no object on this connection: a call to it gets an error, nothing else.
pub fn refuse(m: &Message) -> Option<Message> {
    if m.kind != MsgKind::Call {
        return None;
    }
    answer(m, Some(("org.freedesktop.DBus.Error.UnknownObject", "no such object")), Vec::new())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub use serving::{Shortcut, bind_shortcut, choose_picture, hang_up};

#[cfg(all(unix, not(target_os = "macos")))]
mod serving {
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::hotkey::{HotkeyError, OnPress, OnReady};
    use crate::linux::dbus::{Bus, tell};

    /// The bound shortcut while held: dropped, the connection closes and the portal ends the
    /// session. Drop never waits for the thread, so it may run inside `on_press` too.
    pub struct Shortcut {
        stream: Arc<Mutex<Option<UnixStream>>>,
        stop: Arc<AtomicBool>,
    }

    pub fn bind_shortcut(trigger: String, on_press: OnPress, on_ready: OnReady) -> Shortcut {
        let shortcut = Shortcut { stream: Arc::default(), stop: Arc::default() };
        let (slot, stop) = (shortcut.stream.clone(), shortcut.stop.clone());
        // shortcut: if no thread can be started, on_ready is never called (as hotkey/windows.rs).
        let _ = std::thread::Builder::new().name("gezik-portal".into()).spawn(move || {
            match set_up(&trigger, &slot, &stop) {
                // Dropped meanwhile (the shutdown woke the read): nobody to tell.
                Err(why) => tell(&stop, on_ready, Err(why)),
                Ok((mut bus, session, owner)) => {
                    tell(&stop, on_ready, Ok(()));
                    while let Ok(message) = bus.read() {
                        if activated(&message, &session, &owner) {
                            on_press();
                        } else if let Some(reply) = refuse(&message)
                            && bus.send(reply).is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        shortcut
    }

    fn failed(err: std::io::Error) -> HotkeyError {
        let text = err.to_string();
        if unsupported(&text) { HotkeyError::Unsupported } else { HotkeyError::Failed(text) }
    }

    /// A connection that hears the portal's responses; `slot` keeps it for [`hang_up`].
    fn connect(slot: &Mutex<Option<UnixStream>>, stop: &AtomicBool) -> Result<Bus, HotkeyError> {
        let mut bus = Bus::session().map_err(failed)?;
        if let (Ok(clone), Ok(mut held)) = (bus.stream.try_clone(), slot.lock()) {
            *held = Some(clone);
        }
        if stop.load(SeqCst) {
            return Err(HotkeyError::Failed("turned off meanwhile".into()));
        }
        bus.add_match(RESPONSE_MATCH).map_err(failed)?;
        Ok(bus)
    }

    /// The desktop's file chooser: the picture, `None` when the user cancelled. Waits for the
    /// user; [`hang_up`] ends the wait and the dialog.
    pub fn choose_picture(
        parent: &str,
        folder: Option<&Path>,
        slot: &Mutex<Option<UnixStream>>,
        stop: &AtomicBool,
    ) -> Result<Option<PathBuf>, HotkeyError> {
        let mut bus = connect(slot, stop)?;
        bus.stream.set_read_timeout(None).map_err(failed)?;
        let token = format!("gezik{}f", std::process::id());
        match request(&mut bus, open_file(parent, folder, &token))? {
            (0, results, _) => match chosen_file(&results) {
                Some(path) => Ok(Some(path)),
                None => Err(HotkeyError::Failed("the portal named no file".into())),
            },
            (1, ..) => Ok(None),
            _ => Err(HotkeyError::Failed("the portal's file chooser failed".into())),
        }
    }

    /// Closes the connection in `slot`: the portal ends what belongs to it.
    pub fn hang_up(slot: &Mutex<Option<UnixStream>>) {
        if let Ok(mut held) = slot.lock()
            && let Some(stream) = held.take()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn set_up(
        trigger: &str,
        slot: &Mutex<Option<UnixStream>>,
        stop: &AtomicBool,
    ) -> Result<(Bus, String, String), HotkeyError> {
        let mut bus = connect(slot, stop)?;
        bus.add_match(ACTIVATED_MATCH).map_err(failed)?;
        let token = format!("gezik{}", std::process::id());
        // The desktop may ask the user now: no time limit (dropping the Shortcut ends the wait).
        bus.stream.set_read_timeout(None).map_err(failed)?;
        let (code, results, owner) = request(&mut bus, create_session(&token))?;
        let session = session_handle(&results)
            .filter(|_| code == 0)
            .ok_or(HotkeyError::Failed("the desktop did not open a shortcut session".into()))?;
        let (code, results, _) = request(&mut bus, bind(&session, trigger, &format!("{token}b")))?;
        if code != 0 || !bound(&results) {
            return Err(HotkeyError::Failed("the desktop did not bind the shortcut".into()));
        }
        Ok((bus, session, owner))
    }

    /// A portal call, its Response, and the portal's unique name: the reply's sender (the bus
    /// sets it and only routes a reply the call expects; GetNameOwner would fail before the
    /// call starts a portal that is not running yet). A Response that comes before the reply
    /// is kept (the reply names the request and the sender it must come from).
    fn request(bus: &mut Bus, call: Message) -> Result<(u32, Vec<Value>, String), HotkeyError> {
        let serial = bus.send(call).map_err(failed)?;
        let mut early: Vec<Message> = Vec::new();
        let (request, owner) = loop {
            let message = bus.read().map_err(failed)?;
            if message.reply_serial == Some(serial) {
                match message.kind {
                    MsgKind::Error => {
                        return Err(failed(std::io::Error::other(message.error_name.unwrap_or_default())));
                    }
                    _ => match (request_of(&message), message.sender.clone()) {
                        (Some(path), Some(owner)) => break (path.to_owned(), owner),
                        _ => return Err(HotkeyError::Failed("the portal's reply had no request".into())),
                    },
                }
            }
            if message.member.as_deref() == Some("Response") {
                // Bounded: only the portal's signals match, but a few are enough.
                if early.len() == 8 {
                    early.remove(0);
                }
                early.push(message);
            } else if let Some(reply) = refuse(&message) {
                bus.send(reply).map_err(failed)?;
            }
        };
        if let Some((code, results)) = early.iter().find_map(|m| response(m, &request, &owner)) {
            return Ok((code, results.to_vec(), owner));
        }
        loop {
            let message = bus.read().map_err(failed)?;
            if let Some((code, results)) = response(&message, &request, &owner) {
                return Ok((code, results.to_vec(), owner));
            }
            if let Some(reply) = refuse(&message) {
                bus.send(reply).map_err(failed)?;
            }
        }
    }

    impl Drop for Shortcut {
        // No Session.Close: the portal closes a session whose client leaves the bus, and a
        // write from here would interleave with the thread's writes and serials on the socket.
        fn drop(&mut self) {
            self.stop.store(true, SeqCst);
            hang_up(&self.stream);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::dbus::{Message, MsgKind, Value, encode};

    /// The portal's unique name on the bus.
    const PORTAL: &str = ":1.20";

    fn entry(key: &str, value: Value) -> Value {
        Value::Entry(Box::new(Value::Str(key.into())), Box::new(Value::Variant(Box::new(value))))
    }

    fn signal(path: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            kind: MsgKind::Signal,
            sender: Some(PORTAL.into()),
            path: Some(path.into()),
            member: Some(member.into()),
            body,
            ..Message::default()
        }
    }

    #[test]
    fn the_calls_encode_with_their_signatures() {
        let create = create_session("gezik42");
        assert_eq!(create.signature(), "a{sv}");
        assert_eq!(create.interface.as_deref(), Some(IFACE));
        assert!(encode(&Message { serial: 1, ..create }).is_ok());
        let bind = bind("/org/freedesktop/portal/desktop/session/1_9/gezik42", "SHIFT+LOGO+e", "gezik42b");
        assert_eq!(bind.signature(), "oa(sa{sv})sa{sv}");
        assert!(encode(&Message { serial: 2, ..bind.clone() }).is_ok());
        let Value::Array(_, shortcuts) = &bind.body[1] else { panic!() };
        let Value::Struct(parts) = &shortcuts[0] else { panic!() };
        assert_eq!(parts[0], Value::Str(SHORTCUT_ID.into()));
        assert!(format!("{:?}", parts[1]).contains("SHIFT+LOGO+e"), "the user's chord as preferred_trigger");
    }

    #[test]
    fn a_picture_is_asked_for_and_read() {
        let folder = Path::new("/home/x/My Çiçek");
        let ask = open_file("x11:1a", Some(folder), "gezik42f");
        assert_eq!((ask.signature().as_str(), ask.member.as_deref()), ("ssa{sv}", Some("OpenFile")));
        assert_eq!(ask.interface.as_deref(), Some("org.freedesktop.portal.FileChooser"));
        let sent = crate::linux::dbus::decode(&encode(&Message { serial: 3, ..ask }).unwrap()).unwrap();
        assert_eq!(sent.body[0], Value::Str("x11:1a".into()));
        let Value::Array(_, options) = &sent.body[2] else { panic!() };
        let Some(Value::Array(_, bytes)) = result(options, "current_folder") else { panic!() };
        assert_eq!(bytes.len(), "/home/x/My Çiçek".len() + 1);
        assert_eq!(bytes.last(), Some(&Value::Byte(0)));
        assert_eq!(result(options, "filters").unwrap().signature(), "a(sa(us))");
        let no_folder = open_file("", None, "t");
        let Value::Array(_, options) = &no_folder.body[2] else { panic!() };
        assert!(result(options, "current_folder").is_none());

        let uris = |uris: &[&str]| {
            let uris = uris.iter().map(|uri| Value::Str((*uri).into())).collect();
            chosen_file(&[entry("uris", Value::Array("s".into(), uris))])
        };
        let path = PathBuf::from("/home/x/a \"b\" 'c' ığ.jpg");
        assert_eq!(uris(&["file:///home/x/a%20%22b%22%20'c'%20%C4%B1%C4%9F.jpg"]), Some(path));
        assert_eq!((uris(&["https://x/y.png"]), uris(&[]), chosen_file(&[])), (None, None, None));
    }

    #[test]
    fn zenity_and_kdialog_get_the_folder_and_the_types() {
        let folder = Path::new("/home/x/My Çiçek");
        let args = |program| {
            let args = program_args(program, Some(folder)).into_iter();
            args.map(|arg| arg.into_string().unwrap().replace('\\', "/")).collect::<Vec<_>>()
        };
        let zenity = args("zenity");
        assert_eq!(zenity[2], "--filename=/home/x/My Çiçek/");
        assert!(zenity[3].ends_with("| *.png *.jpg *.jpeg *.webp *.gif *.bmp *.PNG *.JPG *.JPEG *.WEBP *.GIF *.BMP"));
        let kdialog = args("kdialog");
        assert_eq!(kdialog[2..4], ["--getopenfilename", "/home/x/My Çiçek"]);
        assert_eq!(kdialog[4], "image/png image/jpeg image/webp image/gif image/bmp");
    }

    #[test]
    fn responses_and_activations_are_read() {
        let reply = Message { body: vec![Value::Path("/r/1".into())], ..Message::default() };
        assert_eq!(request_of(&reply), Some("/r/1"));
        let session = "/org/freedesktop/portal/desktop/session/1_9/gezik42";
        let done = signal(
            "/r/1",
            "Response",
            vec![Value::U32(0), Value::Array("{sv}".into(), vec![entry("session_handle", Value::Str(session.into()))])],
        );
        let (code, results) = response(&done, "/r/1", PORTAL).unwrap();
        assert_eq!(code, 0);
        assert_eq!(session_handle(results).as_deref(), Some(session));
        assert!(response(&done, "/r/2", PORTAL).is_none(), "another request's answer");
        let bound_now = signal(
            "/r/2",
            "Response",
            vec![
                Value::U32(0),
                Value::Array(
                    "{sv}".into(),
                    vec![entry(
                        "shortcuts",
                        Value::Array(
                            "(sa{sv})".into(),
                            vec![Value::Struct(vec![
                                Value::Str(SHORTCUT_ID.into()),
                                Value::Array("{sv}".into(), vec![]),
                            ])],
                        ),
                    )],
                ),
            ],
        );
        assert!(bound(response(&bound_now, "/r/2", PORTAL).unwrap().1));
        let cancelled = signal("/r/2", "Response", vec![Value::U32(1), Value::Array("{sv}".into(), vec![])]);
        assert_eq!(response(&cancelled, "/r/2", PORTAL).map(|(c, r)| (c, bound(r))), Some((1, false)));
        let pressed = Message {
            interface: Some(IFACE.into()),
            ..signal(
                PATH,
                "Activated",
                vec![
                    Value::Path(session.into()),
                    Value::Str(SHORTCUT_ID.into()),
                    Value::U64(9),
                    Value::Array("{sv}".into(), vec![]),
                ],
            )
        };
        assert!(activated(&pressed, session, PORTAL));
        assert!(!activated(&pressed, "/other/session", PORTAL));
        let other_id = Message { body: vec![Value::Path(session.into()), Value::Str("x".into())], ..pressed.clone() };
        assert!(!activated(&other_id, session, PORTAL));
        // Sent straight to Gezik by another app: no match rule stops it, its sender does.
        let forged = |m: &Message| Message { sender: Some(":1.66".into()), ..m.clone() };
        assert!(!activated(&forged(&pressed), session, PORTAL));
        assert!(response(&forged(&done), "/r/1", PORTAL).is_none());
        assert!(response(&Message { sender: None, ..done.clone() }, "/r/1", PORTAL).is_none());
        assert!(unsupported("org.freedesktop.DBus.Error.ServiceUnknown"));
        assert!(unsupported("org.freedesktop.DBus.Error.UnknownMethod"));
        assert!(!unsupported("org.freedesktop.portal.Error.NotAllowed"));
    }

    #[test]
    fn calls_to_gezik_here_are_refused() {
        let call =
            Message { kind: MsgKind::Call, serial: 3, sender: Some(":1.7".into()), ..signal("/", "Explode", vec![]) };
        let reply = refuse(&call).unwrap();
        assert_eq!(reply.error_name.as_deref(), Some("org.freedesktop.DBus.Error.UnknownObject"));
        assert_eq!((reply.reply_serial, reply.destination.as_deref()), (Some(3), Some(":1.7")));
        assert!(refuse(&signal("/", "Activated", vec![])).is_none());
    }
}
