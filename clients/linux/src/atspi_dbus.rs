//! The AT-SPI bus over zbus (Linux only): the registry's applications, the
//! pid behind each connection, and per-object Accessible, Component, Text,
//! Action and EditableText calls. The walk rules live in `atspi`.
//!
//! Never run on real Linux by its author: cross-checked from macOS; the Xvfb
//! end-to-end test exercises it against at-spi2-core and a GTK app.

use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use skynet_client_core::safety::StopFlag;
use zbus::{Connection, DynamicType, OwnedObjectPath, OwnedVariant, Type, Variant, block_on};

use crate::atspi::{
    NO_ANSWER, NodeInfo, ObjRef, Source, UNREADABLE, GONE, LACKS, act_error, has_state, optional, state, word,
};

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
const APPLICATION: &str = "org.a11y.atspi.Application";
/// ATSPI_COORD_TYPE_SCREEN.
const COORD_SCREEN: u32 = 0;
/// A busy application must not stall the client.
const CALL_TIMEOUT: Duration = Duration::from_millis(1500);
/// The accessibility bus, or the session bus that knows it, hangs.
const NO_BUS: &str = "at-spi: the accessibility bus did not answer in time";

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("at-spi: {err}")
}

/// [`e`], with a call that was not answered in time told apart.
fn failed(err: zbus::Error) -> String {
    match &err {
        zbus::Error::InputOutput(io) if io.kind() == std::io::ErrorKind::TimedOut => NO_ANSWER.into(),
        _ => e(err),
    }
}

/// What the error of one call to an app means. A "no" of the app: what was
/// asked for is not there ([`LACKS`]), the object is gone ([`GONE`]), or
/// something failed, in the app's words. No answer in time ([`NO_ANSWER`]). An
/// answer that zbus could not read, or a lost connection ([`UNREADABLE`]).
fn call_error(err: zbus::Error) -> String {
    use zbus::fdo;
    match &err {
        zbus::Error::InputOutput(io) if io.kind() == std::io::ErrorKind::TimedOut => NO_ANSWER.into(),
        // The errors that D-Bus itself names come as FDO, any other name as MethodError.
        zbus::Error::FDO(no) => match **no {
            fdo::Error::NoReply(_) | fdo::Error::Timeout(_) | fdo::Error::TimedOut(_) => NO_ANSWER.into(),
            fdo::Error::UnknownObject(_) | fdo::Error::ServiceUnknown(_) | fdo::Error::NameHasNoOwner(_) => GONE.into(),
            // (GLib says InvalidArgs for a property that it does not have.)
            fdo::Error::UnknownProperty(_)
            | fdo::Error::UnknownInterface(_)
            | fdo::Error::UnknownMethod(_)
            | fdo::Error::InvalidArgs(_)
            | fdo::Error::NotSupported(_) => format!("{LACKS}{err}"),
            _ => e(err),
        },
        zbus::Error::MethodError(..) => e(err),
        _ => UNREADABLE.into(),
    }
}

/// [`failed`] while connecting, when no app is asked yet.
fn no_bus(err: zbus::Error) -> String {
    let why = failed(err);
    if why == NO_ANSWER { NO_BUS.into() } else { why }
}

/// Connect to the bus at `address` (None: the session bus). zbus limits the
/// calls on a connection, not the making of one, so that runs on a helper
/// thread: a bus that takes the connection and then says nothing times out.
fn open(address: Option<String>) -> Result<Connection, String> {
    let (done, opened) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("skynet-atspi-open".into())
        .spawn(move || {
            let bus = match &address {
                Some(address) => zbus::connection::Builder::address(address.as_str()),
                None => zbus::connection::Builder::session(),
            };
            let _ = done.send(block_on(bus.method_timeout(CALL_TIMEOUT).build()));
        })
        .map_err(|err| format!("at-spi thread: {err}"))?;
    match opened.recv_timeout(CALL_TIMEOUT) {
        Ok(conn) => conn.map_err(no_bus),
        Err(_) => Err(NO_BUS.into()),
    }
}

pub struct DbusSource {
    conn: Connection,
    /// No call begins from then on, or once the stop is raised (`Source::bound`).
    until: Option<(Instant, StopFlag)>,
}

impl DbusSource {
    /// Connect to the accessibility bus (its address comes from the session
    /// bus), turning toolkit accessibility on for apps that wait for it.
    /// Called only for Private mode (an element table of the bound target);
    /// full-screen sessions never connect, so they never switch it on.
    pub fn connect() -> Result<DbusSource, String> {
        let session = open(None)?;
        // org.a11y.Status.IsEnabled = true: GTK4 and Qt only expose their
        // trees once an assistive technology is announced. Best effort.
        let _ = block_on(session.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.a11y.Status", "IsEnabled", Variant::from(true)),
        ));
        let address: String = block_on(session.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        ))
        .map_err(no_bus)?
        .body()
        .deserialize()
        .map_err(e)?;
        let conn = open(Some(address))?;
        Ok(DbusSource { conn, until: None })
    }

    fn call<B, R>(&self, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        if let Some((end, stop)) = &self.until
            && (stop.raised() || Instant::now() >= *end)
        {
            return Err(NO_ANSWER.into());
        }
        block_on(self.conn.call_method(Some(dest), path, Some(iface), method, body))
            .map_err(call_error)?
            .body()
            .deserialize::<R>()
            .map_err(|_| UNREADABLE.into())
    }

    fn prop<T>(&self, dest: &str, path: &str, iface: &str, name: &str) -> Result<T, String>
    where
        T: TryFrom<OwnedVariant>,
    {
        let v: OwnedVariant = self.call(dest, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name))?;
        T::try_from(v).map_err(|_| UNREADABLE.into())
    }

    /// Application names for `--private`, with each application's pid.
    pub fn app_names(&mut self) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        for app in self.apps().unwrap_or_default() {
            if let (Some(pid), Some(name)) = (
                self.pid(&app.bus),
                self.prop::<String>(&app.bus, &app.path, ACCESSIBLE, "Name").ok(),
            ) {
                out.push((pid, name));
            }
        }
        out
    }
}

impl Source for DbusSource {
    fn bound(&mut self, within: Option<(Duration, StopFlag)>) {
        self.until = within.map(|(within, stop)| (Instant::now() + within, stop));
    }

    fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> = self.call(REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &())?;
        Ok(kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect())
    }

    fn pid(&mut self, bus: &str) -> Option<u32> {
        self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(bus,),
        )
        .ok()
    }

    fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
        let (b, p) = (o.bus.as_str(), o.path.as_str());
        let states: Vec<u32> = self.call(b, p, ACCESSIBLE, "GetState", &())?;
        // The walk skips what is hidden (never an application's root): no
        // need to ask the rest of it.
        if p != ROOT && !has_state(&states, state::SHOWING) {
            return Ok(NodeInfo {
                states,
                ..Default::default()
            });
        }
        let interfaces: Vec<String> = self.call(b, p, ACCESSIBLE, "GetInterfaces", &())?;
        let extents = if interfaces.iter().any(|i| i == COMPONENT) {
            let extents = self.call::<_, (i32, i32, i32, i32)>(b, p, COMPONENT, "GetExtents", &(COORD_SCREEN,));
            optional(extents.map(|(x, y, w, h)| Some([x, y, w, h])))?
        } else {
            None
        };
        let (name, name_lost) = word(self.prop(b, p, ACCESSIBLE, "Name"))?;
        let (description, unread) = word(self.prop(b, p, ACCESSIBLE, "Description"))?;
        Ok(NodeInfo {
            role: self.call(b, p, ACCESSIBLE, "GetRole", &())?,
            role_name: self.call(b, p, ACCESSIBLE, "GetRoleName", &())?,
            name,
            name_lost,
            description,
            description_lost: unread.filter(|why| !why.starts_with(LACKS)),
            states,
            interfaces,
            extents,
        })
    }

    fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> = self.call(&o.bus, &o.path, ACCESSIBLE, "GetChildren", &())?;
        Ok(kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect())
    }

    fn text(&mut self, o: &ObjRef, max: i32) -> Result<String, String> {
        self.call(&o.bus, &o.path, TEXT, "GetText", &(0i32, max))
    }

    fn actions(&mut self, o: &ObjRef) -> Result<Vec<String>, String> {
        let actions: Vec<(String, String, String)> = self.call(&o.bus, &o.path, ACTION, "GetActions", &())?;
        Ok(actions.into_iter().map(|a| a.0).collect())
    }

    fn do_action(&mut self, o: &ObjRef, index: i32) -> Result<bool, String> {
        self.call(&o.bus, &o.path, ACTION, "DoAction", &(index,))
    }

    fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
        let ok: bool = self.call(&o.bus, &o.path, COMPONENT, "GrabFocus", &()).map_err(act_error)?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: focus was refused".into())
        }
    }

    fn caret(&mut self, o: &ObjRef) -> Result<i32, String> {
        self.prop(&o.bus, &o.path, TEXT, "CaretOffset")
    }

    fn text_length(&mut self, o: &ObjRef) -> Result<i32, String> {
        self.prop(&o.bus, &o.path, TEXT, "CharacterCount")
    }

    fn toolkit(&mut self, o: &ObjRef) -> Result<String, String> {
        self.prop(&o.bus, ROOT, APPLICATION, "ToolkitName")
    }

    fn role(&mut self, o: &ObjRef) -> Result<u32, String> {
        self.call(&o.bus, &o.path, ACCESSIBLE, "GetRole", &())
    }

    fn role_name(&mut self, o: &ObjRef) -> Result<String, String> {
        self.call(&o.bus, &o.path, ACCESSIBLE, "GetRoleName", &())
    }

    fn insert_text(&mut self, o: &ObjRef, at: i32, text: &str, length: i32) -> Result<bool, String> {
        self.call(&o.bus, &o.path, EDITABLE, "InsertText", &(at, text, length))
    }

    fn text_between(&mut self, o: &ObjRef, from: i32, to: i32) -> Result<String, String> {
        self.call(&o.bus, &o.path, TEXT, "GetText", &(from, to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The error a reply with this name becomes, as zbus makes it.
    fn reply(name: &str) -> zbus::Error {
        let serial = std::num::NonZeroU32::new(7).unwrap();
        zbus::Message::error_for_serial(":1.5", serial, name).build(&("why",)).unwrap().into()
    }

    #[test]
    fn a_no_a_timeout_and_an_unreadable_answer_are_told_apart() {
        let named = |name: &str| call_error(reply(&format!("org.freedesktop.DBus.Error.{name}")));
        for no in ["UnknownProperty", "UnknownInterface", "UnknownMethod", "InvalidArgs", "NotSupported"] {
            assert!(named(no).starts_with(LACKS) && named(no).contains(no), "{}", named(no));
        }
        for gone in ["UnknownObject", "ServiceUnknown", "NameHasNoOwner"] {
            assert_eq!(named(gone), GONE, "{gone}");
        }
        // It failed, which does not say that it is not there.
        for failed in [named("Failed"), named("NoMemory"), call_error(reply("org.gtk.GDBus.Oops"))] {
            assert!(failed.starts_with("at-spi: org.") && failed.ends_with(": why"), "{failed}");
        }
        for late in ["NoReply", "Timeout", "TimedOut"] {
            assert_eq!(call_error(reply(&format!("org.freedesktop.DBus.Error.{late}"))), NO_ANSWER, "{late}");
        }
        let io = |kind| zbus::Error::from(std::io::Error::from(kind));
        assert_eq!(call_error(io(std::io::ErrorKind::TimedOut)), NO_ANSWER);
        assert_eq!(call_error(io(std::io::ErrorKind::ConnectionReset)), UNREADABLE);
        for unread in [zbus::Error::InvalidField, zbus::Error::InvalidReply] {
            assert_eq!(call_error(unread), UNREADABLE);
        }
    }
}
