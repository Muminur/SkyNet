//! The AT-SPI bus over zbus (Linux only): the registry's applications, the
//! pid behind each connection, and per-object Accessible, Component, Text,
//! Action and EditableText calls. The walk rules live in `atspi`.
//!
//! Never run on real Linux by its author: cross-checked from macOS; the Xvfb
//! end-to-end test exercises it against at-spi2-core and a GTK app.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use skynet_client_core::protocol::SECURE_FIELD_ELEMENT;
use skynet_client_core::safety::StopFlag;
use zbus::blocking::Connection;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};

use crate::atspi::{
    NO_ANSWER, NodeInfo, ObjRef, Source, TEXT_CUT, TextUnits, act_error, has_state, read_back, state,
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
/// Inserted text is read back this often, this long apart: an app may take a
/// moment to show it.
const READ_BACK: (u32, Duration) = (5, Duration::from_millis(50));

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

/// The default for what the object does not have; an app that does not answer
/// stays an error.
fn optional<T: Default>(r: Result<T, String>) -> Result<T, String> {
    match r {
        Err(why) if why != NO_ANSWER => Ok(T::default()),
        r => r,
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
        let session = Connection::session().map_err(e)?;
        // org.a11y.Status.IsEnabled = true: GTK4 and Qt only expose their
        // trees once an assistive technology is announced. Best effort.
        let _ = session.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.a11y.Status", "IsEnabled", Value::from(true)),
        );
        let address: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        let conn = zbus::blocking::connection::Builder::address(address.as_str())
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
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
        self.conn
            .call_method(Some(dest), path, Some(iface), method, body)
            .map_err(failed)?
            .body()
            .deserialize::<R>()
            .map_err(e)
    }

    fn prop<T>(&self, dest: &str, path: &str, iface: &str, name: &str) -> Result<T, String>
    where
        T: TryFrom<OwnedValue>,
        T::Error: std::fmt::Display,
    {
        let v: OwnedValue = self.call(dest, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name))?;
        T::try_from(v).map_err(e)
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
        Ok(NodeInfo {
            role: self.call(b, p, ACCESSIBLE, "GetRole", &())?,
            role_name: self.call(b, p, ACCESSIBLE, "GetRoleName", &())?,
            name: optional(self.prop(b, p, ACCESSIBLE, "Name"))?,
            description: optional(self.prop(b, p, ACCESSIBLE, "Description"))?,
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

    fn do_action(&mut self, o: &ObjRef, preferred: &[&str]) -> Result<(), String> {
        let actions: Vec<(String, String, String)> = self.call(&o.bus, &o.path, ACTION, "GetActions", &())?;
        if actions.is_empty() {
            return Err("bad_command: the element has no action".into());
        }
        let names: HashMap<String, i32> = actions
            .iter()
            .enumerate()
            .map(|(i, a)| (a.0.to_lowercase(), i as i32))
            .collect();
        // Only a known press-like action: the first action of an unknown
        // element could do anything (delete, expand, open a menu).
        let index = preferred
            .iter()
            .find_map(|p| names.get(*p).copied())
            .ok_or("bad_command: the element has no press action (click, press, activate, toggle, jump or open)")?;
        let ok: bool = self.call(&o.bus, &o.path, ACTION, "DoAction", &(index,)).map_err(act_error)?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the action was refused".into())
        }
    }

    fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
        let ok: bool = self.call(&o.bus, &o.path, COMPONENT, "GrabFocus", &()).map_err(act_error)?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: focus was refused".into())
        }
    }

    fn insert_text(&mut self, o: &ObjRef, text: &str) -> Result<(), String> {
        // An app that does not answer now gets nothing: a default in place of
        // its answer could put the text in the wrong place, or garbage after it.
        let caret: Option<i32> = optional(self.prop(&o.bus, &o.path, TEXT, "CaretOffset").map(Some))?;
        let before: Option<i32> = optional(self.prop(&o.bus, &o.path, TEXT, "CharacterCount").map(Some))?;
        let position = caret.filter(|c| *c >= 0).or(before).unwrap_or(0);
        let toolkit: String = optional(self.prop(&o.bus, ROOT, APPLICATION, "ToolkitName"))?;
        let units = TextUnits::of(&toolkit);
        // The field may have become a password field since the tree was read:
        // nothing goes into one, and its text is never read back.
        let now = NodeInfo {
            role: self.call(&o.bus, &o.path, ACCESSIBLE, "GetRole", &())?,
            role_name: self.call(&o.bus, &o.path, ACCESSIBLE, "GetRoleName", &())?,
            ..Default::default()
        };
        if now.secure() {
            return Err(SECURE_FIELD_ELEMENT.into());
        }
        let ok: bool = self
            .call(&o.bus, &o.path, EDITABLE, "InsertText", &(position, text, units.length(text)))
            .map_err(act_error)?;
        if !ok {
            return Err("bad_command: the field refused the text".into());
        }
        // A field that does not tell its text can not be checked.
        let Some(before) = before else { return Ok(()) };
        let wanted = units.offsets(text);
        for _ in 0..READ_BACK.0 {
            let back = self.call::<_, String>(&o.bus, &o.path, TEXT, "GetText", &(position, position + wanted));
            let count = self.prop::<i32>(&o.bus, &o.path, TEXT, "CharacterCount");
            if read_back(text, wanted, back, before, count)? {
                return Ok(());
            }
            std::thread::sleep(READ_BACK.1);
        }
        Err(TEXT_CUT.into())
    }
}
