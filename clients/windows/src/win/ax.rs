//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only, each asked right before whether it is a password field
//! now or holds one; such a field, and anything under it, is never read.
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app.
//!
//! Acting never touches the pointer: InvokePattern, TogglePattern,
//! SelectionItemPattern, ExpandCollapsePattern, ValuePattern.SetValue and
//! SetFocus on the element the session picked from the table, and as the last
//! press choice LegacyIAccessible DoDefaultAction (classic Win32 controls with
//! none of those patterns). One action is chosen in `uia::plan_act`; never a
//! password field.
//!
//! Every read and action runs on a thread of its own with a deadline
//! ([`crate::bounded`]): an app that does not answer would otherwise hold
//! the session, Stop and Esc twice with it, for as long as it hangs.

use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Accessibility, AxAction};
use skynet_client_core::privacy::{AxNode, TargetBinding};
use skynet_client_core::protocol::AxElement;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    TreeScope_Descendants, TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_HelpTextPropertyId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId,
    UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
    UIA_ValueValuePropertyId,
};
use windows::core::BSTR;

use super::input::nothing_found;
use super::probe;
use crate::bounded::{Claim, bounded};
use crate::uia::{self, Above, Look, Patterns, SearchLimits, UiaAct, UiaElement, property};
use crate::winlist;

// The pure module's ids are the SDK's: checked when this compiles for Windows.
const _: () = {
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ProcessIdPropertyId.0 == property::PROCESS_ID);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
};

/// Bounds of one read, so a huge app cannot stall the session.
const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 40;

/// How long one read of the app's elements, and one action on an element,
/// may take. An element line reads and then acts, and a read for a frame may
/// be in progress before it: all three stay inside the brain's 30 s wait.
const TREE_DEADLINE: Duration = Duration::from_secs(8);
const ACT_DEADLINE: Duration = Duration::from_secs(5);

/// No field is searched for a password field, or asked for its value, once a
/// read has taken this long. A search walks about what the request for the
/// tree just did at most, so one that starts in the first half of the time
/// ends in it.
const SEARCH_UNTIL: Duration = Duration::from_secs(TREE_DEADLINE.as_secs() / 2);

/// Reads and actions that may run at once, those past their deadline
/// included (they end when the app answers): past it, the next fail at once.
const MAX_CALLS: usize = 3;
static CALLS: AtomicUsize = AtomicUsize::new(0);

const NO_TREE: &str = "uia: the app did not answer in time, so its elements could not be read";
/// "uia: act:" is what the brain knows as an action that may have happened.
const NOT_ACTED: &str = "uia: act: the app did not answer in time, so nothing was done";
const MAYBE_ACTED: &str = "uia: act: the app did not answer in time; the action may or may not have taken effect";

/// UI Automation's client objects, handed from one thread to another.
struct InMta<T>(T);

// SAFETY: they are free-threaded and every thread that touches them (the
// session's and the bounded ones) is in the one multithreaded apartment
// (`win::init`), where an interface pointer is good on any thread. Only one
// thread has them at a time.
unsafe impl<T> Send for InMta<T> {}

impl<T> InMta<T> {
    /// Takes all of it, so a closure moves the wrapper and not what is in it.
    fn into_inner(self) -> T {
        self.0
    }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
}

pub struct WinAx {
    background: bool,
    /// None once a call did not come back: its thread still has it. The next
    /// read makes a new one; until then every element is stale.
    reader: Option<Reader>,
}

impl WinAx {
    pub fn new(background: bool) -> Result<WinAx, String> {
        Ok(WinAx {
            background,
            reader: Some(Reader::new(background)?),
        })
    }

    /// `call` with the reader on a bounded thread; None when it did not come back.
    fn on_thread<T: Send + 'static>(
        &mut self,
        reader: Reader,
        deadline: Duration,
        call: impl FnOnce(&mut Reader) -> T + Send + 'static,
    ) -> Option<T> {
        let moved = InMta(reader);
        let (reader, out) = bounded(&CALLS, MAX_CALLS, deadline, move || {
            let _ = super::init(); // this thread's COM apartment
            let mut reader = moved.into_inner();
            let out = call(&mut reader);
            InMta((reader, out))
        })?
        .into_inner();
        self.reader = Some(reader);
        Some(out)
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        let reader = match self.reader.take() {
            Some(r) => r,
            None => Reader::new(self.background)?,
        };
        self.on_thread(reader, TREE_DEADLINE, move |r| r.tree(target, region, frame))
            .unwrap_or_else(|| Err(NO_TREE.into()))
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let reader = self.reader.take().ok_or("stale_target")?;
        let (element, action) = (element.clone(), action.clone());
        let claim = Claim::default();
        let theirs = claim.clone();
        self.on_thread(reader, ACT_DEADLINE, move |r| r.act(target, &element, &action, &theirs))
            .unwrap_or_else(|| Err(if claim.give_up() { NOT_ACTED } else { MAYBE_ACTED }.into()))
    }
}

/// The UI Automation client and the elements of its last read.
struct Reader {
    /// Background mode (#747): focus-stealing UIA actions are refused.
    background: bool,
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// IsPassword is set.
    password: IUIAutomationCondition,
    /// A search with it sees every element, also those the control view leaves out.
    raw: IUIAutomationCacheRequest,
    /// Steps through every element, as `raw` searches them.
    any: IUIAutomationTreeWalker,
    /// Live elements of the last read, indexed by `UiaElement::handle`.
    store: Vec<IUIAutomationElement>,
    last: Vec<UiaElement>,
    limits: SearchLimits,
    search_until: Duration,
    /// When the read in progress began, and [`uia::look`]'s `left` for it.
    began: Instant,
    left: usize,
    /// Handles of the fields searched for a password field inside.
    #[cfg(test)]
    searches: Vec<usize>,
    /// Runs once, between the cached request and the first value read.
    #[cfg(test)]
    after_request: Option<Box<dyn FnOnce()>>,
    /// Runs once, in `type #N`, once the field's other properties were asked.
    #[cfg(test)]
    before_value: Option<Box<dyn FnOnce()>>,
    /// Handles of the elements whose value was requested.
    #[cfg(test)]
    asked: Vec<usize>,
}

/// The value of a live element (ValuePattern.Value) in one call; None when
/// it has no value pattern. Only through [`uia::checked_value`].
fn value_of(e: &IUIAutomationElement) -> Option<String> {
    // SAFETY: a property read on an element of this reader's client. `true`:
    // no value pattern is answered as such, not as an empty text.
    let v = unsafe { e.GetCurrentPropertyValueEx(UIA_ValueValuePropertyId, true) }.ok()?;
    if v.vt() != VT_BSTR {
        return None;
    }
    BSTR::try_from(&v).ok().map(|v| v.to_string())
}

/// The element's own IsPassword, asked of the app now; None when it cannot be.
fn own_password(e: &IUIAutomationElement) -> Option<bool> {
    // SAFETY: a property read on an element of this reader's client.
    uia::live_answer(unsafe { e.CurrentIsPassword() }.map(|b| b.as_bool()))
}

/// How many elements the cached tree holds under `e`, counted to one past
/// `most`; past it too when that cannot be read. No call to the app.
fn count_inside(e: &IUIAutomationElement, most: usize) -> usize {
    // SAFETY: cached reads on an element of this reader's client.
    let children = match unsafe { e.GetCachedChildren() } {
        Ok(children) => children,
        Err(none) if nothing_found(&none) => return 0,
        Err(_) => return most + 1,
    };
    let mut count = 0;
    // SAFETY: as above.
    for i in 0..unsafe { children.Length() }.unwrap_or(0) {
        if count > most {
            break;
        }
        count += match unsafe { children.GetElement(i) } {
            Ok(child) => 1 + count_inside(&child, most - count),
            Err(_) => return most + 1,
        };
    }
    count
}

impl Reader {
    /// Whether the field is a password field, or holds one, asked of the app
    /// now and not taken from the tree read before (a field can turn into a
    /// password field since); None when it cannot be asked. For
    /// [`uia::password_now`], before any value is asked for.
    ///
    /// What is inside counts because a field can answer with the text of one
    /// in it: an editable combo box gives the text of its edit, masked or
    /// not, and is no password field itself. The search walks everything
    /// inside: a read of the whole tree bounds it ([`uia::look`]).
    fn live_password(&self, e: &IUIAutomationElement) -> Option<bool> {
        // SAFETY: a search (IsPassword only, it stops at the first) on an
        // element of this reader's client.
        let search = unsafe { e.FindFirstBuildCache(TreeScope_Descendants, &self.password, &self.raw) };
        uia::field_answer(search.map(|_| ()).map_err(|e| e.code().0), || own_password(e))
    }
    fn new(background: bool) -> Result<Reader, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            cache.SetTreeScope(TreeScope_Subtree).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            let password = uia
                .CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))
                .map_err(err("password condition"))?;
            let raw = uia.CreateCacheRequest().map_err(err("cache request"))?;
            raw.SetTreeFilter(&uia.RawViewCondition().map_err(err("raw view"))?)
                .map_err(err("tree filter"))?;
            let any = uia.RawViewWalker().map_err(err("raw view"))?;
            Ok(Reader {
                background,
                uia,
                cache,
                password,
                raw,
                any,
                store: Vec::new(),
                last: Vec::new(),
                limits: uia::SEARCH_LIMITS,
                search_until: SEARCH_UNTIL,
                began: Instant::now(),
                left: 0,
                #[cfg(test)]
                searches: Vec::new(),
                #[cfg(test)]
                after_request: None,
                #[cfg(test)]
                before_value: None,
                #[cfg(test)]
                asked: Vec::new(),
            })
        }
    }

    /// One cached element to the pure struct; its value read only when allowed.
    /// `above`: what was done with the text field around it.
    fn read(
        &mut self,
        e: &IUIAutomationElement,
        under_password: bool,
        mut above: Above,
        depth: usize,
    ) -> Result<UiaElement, String> {
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed as a control
            let is_password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            let mut out = UiaElement {
                handle: self.store.len(),
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password,
                process_id: e.CachedProcessId().unwrap_or(0) as u32,
                // Screen rect for now; mapped to frame pixels by `tree`.
                rect: [
                    r.left as i64,
                    r.top as i64,
                    (r.right - r.left) as i64,
                    (r.bottom - r.top) as i64,
                ],
                ..Default::default()
            };
            self.store.push(e.clone());
            if uia::reads_value(control_type, is_password, under_password) {
                let inside = match above {
                    Above::Searched => 0, // not looked at
                    Above::Withheld => count_inside(e, 0),
                    Above::NoField => count_inside(e, self.limits.small.max(self.left)),
                };
                let late = self.began.elapsed() >= self.search_until;
                let mut look = uia::look(self.limits.small, &mut self.left, above, inside, late);
                let live = match look {
                    Look::Search => {
                        #[cfg(test)]
                        self.searches.push(out.handle);
                        self.live_password(e)
                    }
                    Look::Searched | Look::Withhold => own_password(e),
                    Look::Alone => match self.any.GetFirstChildElement(e) {
                        Ok(_) => {
                            look = Look::Withhold;
                            own_password(e)
                        }
                        Err(none) if nothing_found(&none) => own_password(e),
                        Err(_) => None,
                    },
                };
                above = match look {
                    Look::Search | Look::Searched => Above::Searched,
                    Look::Alone | Look::Withhold => Above::Withheld,
                };
                (out.is_password, out.value) = uia::checked_value(is_password, live, || {
                    if look == Look::Withhold {
                        return None;
                    }
                    #[cfg(test)]
                    self.asked.push(out.handle);
                    value_of(e)
                });
            }
            if depth < MAX_DEPTH
                && self.store.len() < MAX_NODES
                && let Ok(children) = e.GetCachedChildren()
            {
                let n = children.Length().unwrap_or(0);
                for i in 0..n {
                    if self.store.len() >= MAX_NODES {
                        break;
                    }
                    if let Ok(c) = children.GetElement(i) {
                        let child = self.read(&c, under_password || out.is_password, above, depth + 1)?;
                        out.children.push(child);
                    }
                }
            }
            Ok(out)
        }
    }

    fn patterns(e: &IUIAutomationElement) -> Patterns {
        // SAFETY: pattern queries on a live element; failures mean "not supported".
        unsafe {
            Patterns {
                invoke: e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                selection_item: e
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok(),
                expand_collapse: e
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok(),
                value: e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

impl Reader {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.store.clear();
        self.last.clear();
        self.began = Instant::now();
        self.left = 0;
        #[cfg(test)]
        self.searches.clear();
        #[cfg(test)]
        self.asked.clear();
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        let windows = probe::windows();
        for (hwnd, _) in winlist::paint_order(&windows, target).into_iter().rev() {
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid {
                continue; // changed owner between the list and the read
            }
            // SAFETY: a window of the target, checked just above.
            let root = match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) } {
                Ok(r) => r,
                Err(_) => continue, // closed between the list and the read
            };
            #[cfg(test)]
            if let Some(f) = self.after_request.take() {
                f();
            }
            self.left += count_inside(&root, MAX_NODES) * self.limits.percent / 100;
            let mut e = self.read(&root, false, Above::NoField, 0)?;
            map_rects(&mut e, region, frame);
            self.last.push(e);
        }
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    /// `claim`: taken right before the action itself, so one that was given
    /// up on while the app was still being asked is never done late.
    fn act(
        &mut self,
        target: TargetBinding,
        element: &AxElement,
        action: &AxAction,
        claim: &Claim,
    ) -> Result<&'static str, String> {
        let start = probe::memo_start_time();
        let found = uia::locate(&self.last, element, &start, target)
            .ok_or("stale_target")?
            .clone();
        let live = self.store.get(found.handle).ok_or("stale_target")?.clone();
        let mut e = found;
        e.patterns = Self::patterns(&live);
        // The current text, to append to. The password check comes last, right
        // before the value: anything asked in between is time for the field to
        // turn into a password field. One that is gets no further than
        // plan_act, which refuses it before anything is written.
        let mut current = None;
        if matches!(action, AxAction::Insert(_)) {
            // SAFETY: ValuePattern on a live element of the target; its value
            // only when it is no password field.
            unsafe {
                let p = live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok();
                let read_only = p
                    .as_ref()
                    .is_some_and(|p| p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true));
                #[cfg(test)]
                if let Some(f) = self.before_value.take() {
                    f();
                }
                e.is_password = uia::password_now(e.is_password, self.live_password(&live));
                if !e.is_password {
                    if read_only {
                        return Err("bad_command: the field is read-only".into());
                    }
                    #[cfg(test)]
                    self.asked.push(e.handle);
                    current = p.and_then(|p| p.CurrentValue().ok()).map(|v| v.to_string());
                }
            }
        }
        let act = uia::plan_act(&e, action, current.as_deref(), self.background)?;
        if !claim.begin() {
            return Err(NOT_ACTED.into());
        }
        // SAFETY: pattern calls on a live element of the bound target.
        unsafe {
            match &act {
                UiaAct::Invoke => live
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p| p.Invoke()),
                UiaAct::Toggle => live
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .and_then(|p| p.Toggle()),
                UiaAct::Select => live
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .and_then(|p| p.Select()),
                UiaAct::Expand => live
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .and_then(|p| p.Expand()),
                UiaAct::DefaultAction => live
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.DoDefaultAction()),
                UiaAct::Focus => live.SetFocus(),
                UiaAct::SetValue(v) => live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.SetValue(&BSTR::from(v.as_str()))),
            }
        }
        .map_err(err("act"))?;
        Ok(act.via())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skynet_client_core::privacy::element_table;
    use skynet_client_core::protocol::SECURE_FIELD_ELEMENT;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::{Mutex, MutexGuard};
    use windows::Win32::Foundation::{HWND, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CBS_DROPDOWN, CBS_OWNERDRAWFIXED, CBS_SIMPLE, CreateWindowExW, DispatchMessageW, ES_PASSWORD, GW_CHILD,
        GetDlgItem, GetMessageW, GetWindow, HMENU, HWND_BOTTOM, IsWindow, MSG, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetParent, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
        WINDOW_STYLE, WM_CLOSE, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{HSTRING, w};

    const SECRET: &str = "value-read-secret-9d2b";
    const PLAIN: &str = "ordinary text \u{e9}\u{4e2d}";
    /// Edit controls: an ordinary one, one that is a password field from the
    /// start, and one (holding the secret too) that is not one yet.
    const PLAIN_ID: i32 = 1;
    const PASSWORD_ID: i32 = 2;
    const TURNS_ID: i32 = 3;
    const BUTTON_ID: i32 = 4;
    /// Editable combo boxes: one whose inner edit is masked and holds the
    /// secret, and an ordinary one.
    const MASKED_COMBO_ID: i32 = 5;
    const COMBO_ID: i32 = 6;
    /// An edit control with another one in it, neither masked.
    const OUTER_ID: i32 = 7;
    const INNER_ID: i32 = 8;
    /// A combo box with its list always open, empty at first.
    const LIST_COMBO_ID: i32 = 9;
    /// EM_SETPASSWORDCHAR (Winuser.h).
    const EM_SETPASSWORDCHAR: u32 = 0x00CC;
    /// Tells `window_process` that `TestWindow::open` started it.
    const WINDOW_ENV: &str = "SKYNET_TEST_AX_WINDOW";

    /// No test of its own: the test window's process, since UI Automation
    /// reads the apps SkyNet works in from another process too. The window
    /// is far off the screen and never activated. It ends with the test.
    #[test]
    #[ignore = "the process of the other tests' window"]
    fn window_process() {
        if std::env::var_os(WINDOW_ENV).is_none() {
            return;
        }
        std::thread::spawn(|| {
            let _ = std::io::stdin().read(&mut [0u8]);
            std::process::exit(0); // the test ended
        });
        // SAFETY: windows of this thread, of classes Windows registers, and their message loop.
        unsafe {
            let top = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("fields"),
                WS_POPUP,
                -30000,
                -30000,
                400,
                300,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            for (id, class, text, style) in [
                (PLAIN_ID, w!("EDIT"), PLAIN, 0),
                (PASSWORD_ID, w!("EDIT"), SECRET, ES_PASSWORD),
                (TURNS_ID, w!("EDIT"), SECRET, 0),
                (BUTTON_ID, w!("BUTTON"), "Button", 0),
                (MASKED_COMBO_ID, w!("COMBOBOX"), "", CBS_DROPDOWN),
                (COMBO_ID, w!("COMBOBOX"), "", CBS_DROPDOWN),
                (OUTER_ID, w!("EDIT"), "outer", 0),
                (INNER_ID, w!("EDIT"), "inner", 0),
                (LIST_COMBO_ID, w!("COMBOBOX"), "", CBS_SIMPLE | CBS_OWNERDRAWFIXED),
            ] {
                let (parent, x, y, width) = if id == INNER_ID {
                    (GetDlgItem(Some(top), OUTER_ID).unwrap(), 100, 0, 80)
                } else {
                    (top, 10, 30 * id, 200)
                };
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    &HSTRING::from(text),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style as u32),
                    x,
                    y,
                    width,
                    24,
                    Some(parent),
                    Some(HMENU(id as isize as *mut _)),
                    None,
                    None,
                )
                .unwrap();
            }
            for (id, text) in [(MASKED_COMBO_ID, SECRET), (COMBO_ID, PLAIN)] {
                let edit = edit_inside(GetDlgItem(Some(top), id).unwrap());
                SetWindowTextW(edit, &HSTRING::from(text)).unwrap();
                if id == MASKED_COMBO_ID {
                    mask(edit);
                }
            }
            let _ = ShowWindow(top, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                top,
                Some(HWND_BOTTOM),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            println!("\nready={}", top.0 as isize);
            std::io::stdout().flush().unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
    }

    /// A control in what the read gave out.
    fn node<'a>(nodes: &'a [AxNode], id: &str) -> Option<&'a AxNode> {
        nodes.iter().find_map(|n| {
            if n.id.as_deref() == Some(id) {
                Some(n)
            } else {
                node(&n.children, id)
            }
        })
    }

    struct TestWindow {
        process: Child,
        top: isize,
        target: TargetBinding,
        /// Kept open: the process still prints to it.
        _out: BufReader<ChildStdout>,
        _turn: MutexGuard<'static, ()>,
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    impl TestWindow {
        /// One at a time: when threads of a process start UI Automation for
        /// the first time at once, CreateCacheRequest fails (0x80004005).
        fn open() -> TestWindow {
            static TURN: Mutex<()> = Mutex::new(());
            let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
            crate::win::init().unwrap();
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture", "win::ax::tests::window_process"])
                .env(WINDOW_ENV, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut out = BufReader::new(process.stdout.take().unwrap());
            let top = out
                .by_ref()
                .lines()
                .map_while(Result::ok)
                .find_map(|l| l.strip_prefix("ready=").and_then(|h| h.parse().ok()))
                .expect("the window opened");
            let pid = process.id();
            let target = TargetBinding {
                pid,
                start_time: probe::start_time(pid).unwrap(),
            };
            TestWindow {
                process,
                top,
                target,
                _out: out,
                _turn: turn,
            }
        }

        fn control(&self, id: i32) -> HWND {
            // SAFETY: a lookup in the test's own window.
            unsafe { GetDlgItem(Some(probe::hwnd(self.top)), id) }.unwrap()
        }

        fn read(&self, reader: &mut Reader) -> Vec<AxNode> {
            reader
                .tree(self.target, [-30000.0, -30000.0, 400.0, 300.0], [400, 300])
                .unwrap()
        }

        /// `type #N` for a control the last read listed (`nodes`), given up on
        /// before it writes: only what is asked and refused before that counts.
        fn insert(&self, reader: &mut Reader, nodes: &[AxNode], id: i32) -> Result<&'static str, String> {
            let (table, _) = element_table(nodes, self.target, [400, 300]);
            let element = table
                .iter()
                .find(|e| e.id.as_deref() == Some(&*id.to_string()))
                .expect("it was listed");
            let claim = Claim::default();
            claim.give_up();
            reader.asked.clear();
            reader.act(self.target, element, &AxAction::Insert("x".into()), &claim)
        }

        /// The live element of a control, and it as the last read stored it.
        fn stored<'a>(&self, reader: &'a Reader, id: i32) -> (&'a IUIAutomationElement, &'a UiaElement) {
            fn walk<'a>(e: &'a UiaElement, id: &str) -> Option<&'a UiaElement> {
                if e.automation_id == id {
                    Some(e)
                } else {
                    e.children.iter().find_map(|c| walk(c, id))
                }
            }
            let e = reader
                .last
                .iter()
                .find_map(|e| walk(e, &id.to_string()))
                .expect("the control was read");
            (&reader.store[e.handle], e)
        }
    }

    /// The control inside another one (an editable combo box has one: its edit).
    fn edit_inside(h: HWND) -> HWND {
        // SAFETY: a lookup in the test's own window.
        unsafe { GetWindow(h, GW_CHILD) }.unwrap()
    }

    /// Makes an edit control a password field.
    fn mask(edit: HWND) {
        send(edit, EM_SETPASSWORDCHAR, '*' as usize);
    }

    fn send(h: HWND, message: u32, wparam: usize) {
        // SAFETY: a message without pointers to the test's own window; it answers before this returns.
        unsafe { SendMessageW(h, message, Some(WPARAM(wparam)), None) };
    }

    #[test]
    fn an_ordinary_field_keeps_its_value_and_a_password_field_is_never_asked() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        assert_eq!(window.stored(&reader, PLAIN_ID).1.value.as_deref(), Some(PLAIN));
        let password = window.stored(&reader, PASSWORD_ID).1;
        assert!(password.is_password);
        assert_eq!(password.value, None);
        assert!(!reader.asked.contains(&password.handle));
        // Not a password field here: this is the value the next test must not see.
        assert_eq!(window.stored(&reader, TURNS_ID).1.value.as_deref(), Some(SECRET));
    }

    /// Between the cached request and its value read the field becomes a
    /// password field (a show/hide toggle).
    #[test]
    fn a_field_that_turns_into_a_password_field_during_the_read_is_not_asked_for_its_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let field = window.control(TURNS_ID).0 as isize;
        reader.after_request = Some(Box::new(move || {
            send(probe::hwnd(field), EM_SETPASSWORDCHAR, '*' as usize)
        }));
        let nodes = window.read(&mut reader);
        assert!(reader.after_request.is_none(), "it ran");
        let (live, stored) = window.stored(&reader, TURNS_ID);
        // SAFETY: a property read on a live element of the test's window.
        assert!(unsafe { live.CurrentIsPassword() }.unwrap().as_bool(), "it is one now");
        assert!(!reader.asked.contains(&stored.handle), "its value was requested");
        assert_eq!(stored.value, None);
        assert!(stored.is_password, "it counts as one from here on");
        let out = format!("{nodes:?} {:?}", reader.last);
        assert!(!out.contains(SECRET), "the secret is in the output");
        assert_eq!(
            window.stored(&reader, PLAIN_ID).1.value.as_deref(),
            Some(PLAIN),
            "the others are read"
        );
    }

    #[test]
    fn a_field_that_is_gone_before_its_value_is_read_gives_no_text() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let field = window.control(TURNS_ID).0 as isize;
        reader.after_request = Some(Box::new(move || send(probe::hwnd(field), WM_CLOSE, 0)));
        let nodes = window.read(&mut reader);
        // SAFETY: a plain query.
        assert!(!unsafe { IsWindow(Some(probe::hwnd(field))) }.as_bool(), "it is gone");
        let (live, stored) = window.stored(&reader, TURNS_ID);
        // The raw call, not the check under test. (What a call that fails
        // means is tested on any system in `uia`.)
        // SAFETY: a property read on an element of the test's window.
        match unsafe { live.CurrentIsPassword() }.map(|b| b.as_bool()).ok() {
            // Windows 11: an error.
            None => {
                assert!(!reader.asked.contains(&stored.handle), "its value was requested");
                assert_eq!(stored.value, None);
                assert!(stored.is_password, "unreadable: counts as one");
            }
            // Windows Server 2022: "no", and an empty text, for a control that is gone.
            Some(answer) => {
                assert!(!answer);
                assert!(
                    stored.value.as_deref().unwrap_or_default().is_empty(),
                    "text of a field that is gone"
                );
            }
        }
        assert!(!format!("{nodes:?} {:?}", reader.last).contains(SECRET));
        assert_eq!(
            window.stored(&reader, PLAIN_ID).1.value.as_deref(),
            Some(PLAIN),
            "the others are read"
        );
    }

    /// An editable combo box answers with the text of the edit inside it,
    /// masked or not, and says of itself that it is no password field.
    #[test]
    fn a_combo_box_with_a_password_field_inside_is_not_asked_for_its_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let nodes = window.read(&mut reader);
        let (live, combo) = window.stored(&reader, MASKED_COMBO_ID);
        // SAFETY: a property read on a live element of the test's window.
        assert!(
            !unsafe { live.CurrentIsPassword() }.unwrap().as_bool(),
            "only the edit inside is one"
        );
        // (Other fields of this window hold the same text and may show it.)
        let listed = node(&nodes, &MASKED_COMBO_ID.to_string()).expect("it is in the output");
        let out = format!("{listed:?} {combo:?}");
        assert!(!out.contains(SECRET), "the secret is in the output");
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
        assert!(combo.is_password && listed.secure, "it counts as one");
        assert_eq!(
            window.stored(&reader, COMBO_ID).1.value.as_deref(),
            Some(PLAIN),
            "an ordinary one is read"
        );
    }

    #[test]
    fn a_field_is_not_asked_for_its_value_once_a_field_inside_it_turns_into_a_password_field() {
        let window = TestWindow::open();
        for (id, text) in [(COMBO_ID, PLAIN), (OUTER_ID, "outer")] {
            let mut reader = Reader::new(true).unwrap();
            window.read(&mut reader);
            assert_eq!(
                window.stored(&reader, id).1.value.as_deref(),
                Some(text),
                "it is read until then"
            );
            let inside = edit_inside(window.control(id)).0 as isize;
            reader.after_request = Some(Box::new(move || mask(probe::hwnd(inside))));
            window.read(&mut reader);
            let field = window.stored(&reader, id).1;
            assert!(!reader.asked.contains(&field.handle), "the value of {id} was requested");
            assert!(field.is_password && field.value.is_none(), "{id} counts as one");
        }
    }

    #[test]
    fn typing_by_element_asks_no_value_of_a_field_with_a_password_field_inside() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let nodes = window.read(&mut reader);
        for id in [COMBO_ID, OUTER_ID] {
            let handle = window.stored(&reader, id).1.handle;
            assert_eq!(
                window.insert(&mut reader, &nodes, id),
                Err(NOT_ACTED.into()),
                "{id} takes text until then"
            );
            assert_eq!(reader.asked, [handle]);
            mask(edit_inside(window.control(id)));
            assert_eq!(window.insert(&mut reader, &nodes, id), Err(SECURE_FIELD_ELEMENT.into()));
            assert!(reader.asked.is_empty(), "the value of {id} was requested");
        }
    }

    #[test]
    fn typing_by_element_asks_no_value_of_a_field_that_turned_into_a_password_field() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let nodes = window.read(&mut reader);
        mask(window.control(TURNS_ID));
        assert_eq!(
            window.insert(&mut reader, &nodes, TURNS_ID),
            Err(SECURE_FIELD_ELEMENT.into())
        );
        assert!(reader.asked.is_empty(), "its value was requested");
    }

    /// The tree says neither is a password field; the live check of the outer
    /// one says it is, and that goes for what is under it.
    #[test]
    fn nothing_under_a_field_that_turns_into_a_password_field_during_the_read_is_asked() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        assert_eq!(
            window.stored(&reader, INNER_ID).1.value.as_deref(),
            Some("inner"),
            "it is read until then"
        );
        let outer = window.control(OUTER_ID).0 as isize;
        reader.after_request = Some(Box::new(move || mask(probe::hwnd(outer))));
        window.read(&mut reader);
        assert!(window.stored(&reader, OUTER_ID).1.is_password);
        let inner = window.stored(&reader, INNER_ID).1;
        assert!(
            !reader.asked.contains(&inner.handle),
            "the value of the one inside was requested"
        );
        assert_eq!(inner.value, None);
    }

    #[test]
    fn typing_by_element_makes_the_password_check_last_before_the_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let nodes = window.read(&mut reader);
        let field = window.control(TURNS_ID).0 as isize;
        reader.before_value = Some(Box::new(move || mask(probe::hwnd(field))));
        assert_eq!(
            window.insert(&mut reader, &nodes, TURNS_ID),
            Err(SECURE_FIELD_ELEMENT.into())
        );
        assert!(reader.before_value.is_none(), "it ran");
        assert!(reader.asked.is_empty(), "its value was requested");
    }

    /// A field over the limit is listed without its text. One plain field
    /// after it keeps its own, and `type #N`, which searches this one field
    /// whatever it holds, still works.
    #[test]
    fn a_field_with_too_much_inside_is_listed_without_a_search_or_its_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        // The combo box holds two: its edit and its button.
        reader.limits = SearchLimits { small: 1, percent: 0 };
        let nodes = window.read(&mut reader);
        let combo = window.stored(&reader, COMBO_ID).1;
        assert!(!reader.searches.contains(&combo.handle), "it was searched");
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
        assert_eq!(combo.value, None);
        assert!(!combo.is_password, "it is still listed");
        assert_eq!(window.stored(&reader, PLAIN_ID).1.value.as_deref(), Some(PLAIN));
        let handle = combo.handle;
        assert_eq!(
            window.insert(&mut reader, &nodes, COMBO_ID),
            Err(NOT_ACTED.into()),
            "it takes text"
        );
        assert_eq!(reader.asked, [handle]);
        mask(edit_inside(window.control(COMBO_ID)));
        assert_eq!(
            window.insert(&mut reader, &nodes, COMBO_ID),
            Err(SECURE_FIELD_ELEMENT.into())
        );
        assert!(reader.asked.is_empty(), "its value was requested");
    }

    /// With the limits SkyNet ships with: 40 choices in a small window.
    #[test]
    fn a_long_list_in_a_combo_box_is_past_the_limit() {
        let window = TestWindow::open();
        let h = window.control(LIST_COMBO_ID);
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let combo = window.stored(&reader, LIST_COMBO_ID).1;
        assert!(reader.searches.contains(&combo.handle) && reader.asked.contains(&combo.handle));
        for _ in 0..40 {
            // CB_ADDSTRING of no text: a list that keeps numbers only.
            send(h, 0x0143, 0);
        }
        window.read(&mut reader);
        let combo = window.stored(&reader, LIST_COMBO_ID).1;
        assert!(!reader.searches.contains(&combo.handle), "it was searched");
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
    }

    #[test]
    fn a_field_inside_a_searched_field_is_not_searched_again() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let (outer, inner) = (window.stored(&reader, OUTER_ID).1, window.stored(&reader, INNER_ID).1);
        assert!(reader.searches.contains(&outer.handle));
        assert!(
            !reader.searches.contains(&inner.handle),
            "what is inside was searched twice"
        );
        assert_eq!(outer.value.as_deref(), Some("outer"));
        assert_eq!(inner.value.as_deref(), Some("inner"), "both keep their text");
        // The outer one not searched: the inner one neither. It has nothing
        // inside, which one step shows, so it keeps its text all the same.
        reader.limits = SearchLimits { small: 0, percent: 0 };
        window.read(&mut reader);
        let (outer, inner) = (window.stored(&reader, OUTER_ID).1, window.stored(&reader, INNER_ID).1);
        for field in [outer, inner] {
            assert!(
                !reader.searches.contains(&field.handle),
                "one inside a withheld field was searched"
            );
        }
        assert_eq!(outer.value, None);
        assert_eq!(inner.value.as_deref(), Some("inner"));
        // Another control in the inner one since the tree was requested.
        let (into, moved) = (
            window.control(OUTER_ID).0 as isize,
            window.control(BUTTON_ID).0 as isize,
        );
        reader.after_request = Some(Box::new(move || {
            let inner = edit_inside(probe::hwnd(into));
            // SAFETY: both are windows of the test's own process.
            unsafe { SetParent(probe::hwnd(moved), Some(inner)) }.unwrap();
        }));
        window.read(&mut reader);
        let inner = window.stored(&reader, INNER_ID).1;
        assert!(
            !reader.asked.contains(&inner.handle),
            "asked with something inside that was not searched"
        );
    }

    #[test]
    fn once_its_time_is_up_a_read_searches_no_field_and_asks_no_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        reader.search_until = Duration::ZERO;
        let nodes = window.read(&mut reader);
        assert!(reader.searches.is_empty(), "a field was searched");
        assert!(reader.asked.is_empty(), "a value was requested");
        assert!(
            node(&nodes, &PLAIN_ID.to_string()).is_some_and(|n| !n.secure),
            "still listed"
        );
        assert!(node(&nodes, &PASSWORD_ID.to_string()).is_some_and(|n| n.secure));
    }

    #[test]
    fn an_element_without_a_value_pattern_has_no_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let (button, _) = window.stored(&reader, BUTTON_ID);
        // SAFETY: a pattern query on a live element of the test's window.
        let pattern = unsafe { button.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) };
        assert!(pattern.is_err(), "a button has no value pattern");
        assert_eq!(value_of(button), None);
        // The same call on a field, so that None above is the button's answer.
        assert_eq!(value_of(window.stored(&reader, PLAIN_ID).0).as_deref(), Some(PLAIN));
    }
}
