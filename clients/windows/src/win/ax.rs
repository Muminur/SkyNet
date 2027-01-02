//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only, each asked right before whether it is a password field
//! now or holds one; such a field, and anything under it, is never read.
//! Asked again right after: the text of a field that has become one is dropped.
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app.
//!
//! Acting never touches the pointer: InvokePattern, TogglePattern,
//! SelectionItemPattern, ExpandCollapsePattern, ValuePattern.SetValue (in
//! Background window messages for a classic edit, [`super::edit`]) and
//! SetFocus on the element the session picked from the table, and as the last
//! press choice LegacyIAccessible DoDefaultAction (classic Win32 controls with
//! none of those patterns). One action is chosen in `uia::plan_act`; never a
//! password field.
//!
//! Every read and action runs on a thread of its own with a deadline
//! ([`crate::bounded`]): an app that does not answer would otherwise hold
//! the session for as long as it hangs. Stop and Esc twice end the wait at
//! once.

use std::time::{Duration, Instant};

use skynet_client_core::backend::{Accessibility, AxAction};
use skynet_client_core::privacy::{AxNode, TargetBinding};
use skynet_client_core::protocol::AxElement;
use skynet_client_core::safety::{STOPPED_BY_USER, StopFlag};
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND};
#[cfg(test)]
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    TreeScope_Descendants, TreeScope_Subtree, UIA_AriaRolePropertyId, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_FrameworkIdPropertyId, UIA_HelpTextPropertyId, UIA_InvokePatternId,
    UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId,
    UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
    UIA_ValueValuePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow, IsWindow, IsWindowVisible};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::core::BSTR;

use super::input::{self, nothing_found};
use super::{edit, probe};
use crate::bounded::{Claim, Slots, Unanswered, bounded};
use crate::secure::{self, Engine};
use crate::winlist::DIALOG_CLASS;
use crate::uia::{self, Above, Look, Patterns, SearchLimits, Time, UiaAct, UiaElement, control, property};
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
    assert!(UIA_IsOffscreenPropertyId.0 == property::IS_OFFSCREEN);
    assert!(UIA_NativeWindowHandlePropertyId.0 == property::NATIVE_WINDOW_HANDLE);
    assert!(UIA_FrameworkIdPropertyId.0 == property::FRAMEWORK_ID);
};

/// Bounds of one read, so a huge app cannot stall the session. What is past
/// them is left out, and the read says so ([`Accessibility::cut`]).
const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 40;

/// How long one read of the app's elements, and one action on an element,
/// may take. An element line reads and then acts, and a read for a frame may
/// be in progress before it: all three stay inside the brain's 30 s wait.
const TREE_DEADLINE: Duration = Duration::from_secs(8);
/// (`type #N` searches its field twice, before and after it reads the text.)
const ACT_DEADLINE: Duration = Duration::from_secs(8);

/// No field is searched for a password field once a read has taken this long.
/// A search walks about what the request for the tree just did at most, so one
/// that starts in the first half of the time ends in it.
const SEARCH_UNTIL: Duration = Duration::from_secs(TREE_DEADLINE.as_secs() / 2);
/// And from here on no field is asked for its value: until then one with
/// nothing inside still is, which takes a few calls.
const STEP_UNTIL: Duration = Duration::from_secs(TREE_DEADLINE.as_secs() * 3 / 4);

/// Reads and actions that may run at once in one app, those nobody waits for
/// any more included (they end when the app answers): past it, the next in
/// that app fail at once.
static CALLS: Slots = Slots::new(3);

/// `type #N` into a field that [`uia::can_be_seen`] says no to.
const NOT_SEEN: &str = "bad_command: the field is not on the screen";

const NO_TREE: &str = "uia: the app did not answer in time, so its elements could not be read";
/// "uia: act:" is what the brain knows as an action that may have happened.
pub(super) const NOT_ACTED: &str = "uia: act: the app did not answer in time, so nothing was done";
pub(super) const MAYBE_ACTED: &str = "uia: act: the app did not answer in time; the action may or may not have taken effect";

const MAYBE_STOPPED: &str =
    "uia: act: stopped by the user before the app answered; the action may or may not have taken effect";

/// The error of an action that did not come back. Only one that can never
/// begin any more may say that nothing was done.
fn not_answered(why: Unanswered, claim: &Claim) -> &'static str {
    match (why, claim.give_up()) {
        (Unanswered::Failed, true) => NOT_ACTED,
        (Unanswered::Failed, false) => MAYBE_ACTED,
        (Unanswered::Cancelled, true) => STOPPED_BY_USER,
        (Unanswered::Cancelled, false) => MAYBE_STOPPED,
    }
}

/// The error of a read none of the app's windows answered.
fn unreadable(e: &windows::core::Error) -> String {
    let why = if e.code() == E_ACCESSDENIED { " (the app may run as administrator)" } else { "" };
    format!("uia: the app's elements could not be read{why}: {e}")
}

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
    /// The windows of the last list, and whether the last read lacks one
    /// ([`uia::listed_windows`]). Kept when a reader is left behind.
    listed: Vec<isize>,
    lacks: bool,
    /// The person's Stop (`Accessibility::watch_stop`).
    stop: StopFlag,
}

impl WinAx {
    pub fn new(background: bool) -> Result<WinAx, String> {
        Ok(WinAx {
            background,
            reader: Some(Reader::new(background)?),
            listed: Vec::new(),
            lacks: false,
            stop: StopFlag::default(),
        })
    }

    /// `call`, which asks the app `pid`, with the reader on a bounded thread.
    /// When it does not come back, or the person stops it, the reader is
    /// left to that thread.
    fn on_thread<T: Send + 'static>(
        &mut self,
        reader: Reader,
        pid: u32,
        deadline: Duration,
        call: impl FnOnce(&mut Reader) -> T + Send + 'static,
    ) -> Result<T, Unanswered> {
        let moved = InMta(reader);
        let stopped = super::stop_watch(self.stop.clone());
        let (reader, out) = bounded(&CALLS, pid, deadline, &stopped, move || {
            let _ = super::init(); // this thread's COM apartment
            let mut reader = moved.into_inner();
            let out = call(&mut reader);
            InMta((reader, out))
        })?
        .into_inner();
        self.reader = Some(reader);
        Ok(out)
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        // Before the reader is given away: it stays good for the next call.
        if super::stop_watch(self.stop.clone())() {
            return Err(STOPPED_BY_USER.into());
        }
        let reader = match self.reader.take() {
            Some(r) => r,
            None => Reader::new(self.background)?,
        };
        self.lacks = false;
        let tree = self
            .on_thread(reader, target.pid, TREE_DEADLINE, move |r| r.tree(target, region, frame))
            .unwrap_or_else(|why| Err(if why == Unanswered::Cancelled { STOPPED_BY_USER } else { NO_TREE }.into()))?;
        if let Some(r) = &mut self.reader {
            (self.listed, self.lacks) = uia::listed_windows(&self.listed, std::mem::take(&mut r.windows), &r.silent);
        }
        Ok(tree)
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if super::stop_watch(self.stop.clone())() {
            return Err(STOPPED_BY_USER.into());
        }
        let mut reader = self.reader.take().ok_or("stale_target")?;
        reader.stop = self.stop.clone();
        let (element, action) = (element.clone(), action.clone());
        let claim = Claim::default();
        let theirs = claim.clone();
        self.on_thread(reader, target.pid, ACT_DEADLINE, move |r| r.act(target, &element, &action, &theirs))
            .unwrap_or_else(|why| Err(not_answered(why, &claim).into()))
    }

    fn cut(&self) -> bool {
        self.reader.as_ref().is_some_and(|r| r.cut)
    }

    fn missed_window(&self) -> bool {
        self.lacks
    }

    fn watch_stop(&mut self, stop: StopFlag) {
        self.stop = stop;
    }
}

/// The UI Automation client and the elements of its last read.
struct Reader {
    /// Background mode (#747): focus-stealing UIA actions are refused.
    background: bool,
    /// The person's Stop, for the action in progress.
    stop: StopFlag,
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
    /// The last read left elements out: past [`MAX_NODES`] or [`MAX_DEPTH`],
    /// or in a part of the app that could not be read.
    cut: bool,
    /// The windows it read, and those that did not answer.
    windows: Vec<isize>,
    silent: Vec<isize>,
    /// [`MAX_NODES`]; a test sets its own.
    most: usize,
    limits: SearchLimits,
    /// The time now; a test sets its own.
    now: Box<dyn Fn() -> Instant + Send>,
    /// When the read in progress began, and [`uia::look`]'s `left` for it.
    began: Instant,
    left: usize,
    /// The rectangle of the window being read, when it holds a password field.
    login: Option<[i64; 4]>,
    /// Inside a text field that cannot be seen.
    hidden: bool,
    /// Gecko (Firefox) draws the window being read, by its class ([`uia::name_told`]).
    gecko: bool,
    /// Handles of the fields searched for a password field inside.
    #[cfg(test)]
    searches: Vec<usize>,
    /// Every element searched, also those beside the list of a combo box.
    #[cfg(test)]
    searched: std::cell::RefCell<Vec<IUIAutomationElement>>,
    /// Runs once, between the cached request and the first value read.
    #[cfg(test)]
    after_request: Option<Box<dyn FnOnce()>>,
    /// Runs once, right after the field with this automation id was searched.
    #[cfg(test)]
    after_search: Option<ForField>,
    /// The same, right after its value was asked for (or was not).
    #[cfg(test)]
    after_read: Option<ForField>,
    /// The calls that fail, whatever the app answers.
    #[cfg(test)]
    failing: Option<Failing>,
    /// Runs once, in `type #N`, once the field's other properties were asked.
    #[cfg(test)]
    before_value: Option<Box<dyn FnOnce()>>,
    /// Runs once, in `type #N`, right after the field's text was read.
    #[cfg(test)]
    after_value: Option<Box<dyn FnOnce()>>,
    /// Run once, in `type #N` by messages: after the password check, and
    /// right before the text goes out.
    #[cfg(test)]
    after_check: Option<Box<dyn FnOnce()>>,
    #[cfg(test)]
    before_write: Option<Box<dyn FnOnce()>>,
    /// How often an element was asked for its own IsPassword.
    #[cfg(test)]
    own_asked: std::cell::Cell<usize>,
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

#[cfg(test)]
type ForField = (&'static str, Box<dyn FnOnce()>);

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failing {
    /// The request for a window's tree.
    Windows,
    Searches,
    Steps,
    /// Only those to a further child, not the one to the first.
    NextSteps,
    ControlTypes,
    CachedReads,
    Frameworks,
}

/// What a search, or a step to another element, came to: the element, None
/// when there is none (the bindings make an error of that), or the failure.
fn found<T>(asked: windows::core::Result<T>) -> windows::core::Result<Option<T>> {
    match asked {
        Ok(one) => Ok(Some(one)),
        Err(none) if nothing_found(&none) => Ok(None),
        Err(failed) => Err(failed),
    }
}

fn is_list(control_type: i32) -> bool {
    matches!(control_type, control::LIST | control::LIST_ITEM)
}

impl Reader {
    /// The element's own IsPassword, asked of the app now; None when it cannot be.
    fn own_password(&self, e: &IUIAutomationElement) -> Option<bool> {
        #[cfg(test)]
        self.own_asked.set(self.own_asked.get() + 1);
        // SAFETY: a property read on an element of this reader's client.
        uia::live_answer(unsafe { e.CurrentIsPassword() }.map(|b| b.as_bool()))
    }

    /// The elements right under `e` in the cached tree, no more than `most`; None
    /// when they cannot be read. No call to the app.
    fn cached_children(&self, e: &IUIAutomationElement, most: usize) -> Option<Vec<IUIAutomationElement>> {
        // SAFETY: cached reads on an element of this reader's client.
        unsafe {
            let children = e.GetCachedChildren();
            #[cfg(test)]
            let children = self.or_fail(Failing::CachedReads, children);
            let Some(children) = found(children).ok()? else {
                return Some(Vec::new());
            };
            let count = children.Length().ok()?;
            (0..count).take(most).map(|i| children.GetElement(i).ok()).collect()
        }
    }

    /// Whether the cached tree shows a password field under `e`; yes when it
    /// cannot be read. No call to the app.
    fn cached_password_inside(&self, e: &IUIAutomationElement) -> bool {
        let Some(children) = self.cached_children(e, usize::MAX) else {
            return true;
        };
        // SAFETY: a cached read on an element of this reader's client.
        children
            .iter()
            .any(|c| unsafe { c.CachedIsPassword() }.map_or(true, |b| b.as_bool()) || self.cached_password_inside(c))
    }

    /// [`Reader::count_inside`] without what is inside the lists right under `e`.
    fn count_around_lists(&self, e: &IUIAutomationElement, most: usize) -> usize {
        let Some(children) = self.cached_children(e, most + 1) else {
            return most + 1;
        };
        let mut count = 0;
        for child in &children {
            count += 1;
            if count > most {
                break;
            }
            // SAFETY: a cached read on an element of this reader's client.
            if !is_list(unsafe { child.CachedControlType() }.map_or(0, |t| t.0)) {
                count += self.count_inside(child, most - count);
            }
        }
        count
    }

    /// How many elements the cached tree holds under `e`, counted to one past
    /// `most`; past it too when that cannot be read. No call to the app.
    fn count_inside(&self, e: &IUIAutomationElement, most: usize) -> usize {
        let Some(children) = self.cached_children(e, most + 1) else {
            return most + 1;
        };
        let mut count = 0;
        for child in &children {
            if count > most {
                break;
            }
            count += 1 + self.count_inside(child, most - count);
        }
        count
    }

    /// Whether the field is a password field, or holds one, asked of the app
    /// now and not taken from the tree read before (a field can turn into a
    /// password field since); None when it cannot be asked. For
    /// [`uia::password_now`], before any value is asked for, and again after.
    ///
    /// What is inside counts because a field can answer with the text of one
    /// in it: an editable combo box gives the text of its edit, masked or
    /// not, and is no password field itself. The search walks everything
    /// inside: a read of the whole tree bounds it ([`uia::look`]).
    fn live_password(&self, e: &IUIAutomationElement) -> Option<bool> {
        #[cfg(test)]
        self.searched.borrow_mut().push(e.clone());
        // SAFETY: a search (IsPassword only, it stops at the first) on an
        // element of this reader's client.
        let search = unsafe { e.FindFirstBuildCache(TreeScope_Descendants, &self.password, &self.raw) };
        #[cfg(test)]
        let search = self.or_fail(Failing::Searches, search);
        uia::field_answer(found(search), || self.own_password(e))
    }

    #[cfg(test)]
    fn run_for(hook: &mut Option<ForField>, id: &str) {
        if hook.as_ref().is_some_and(|(field, _)| *field == id)
            && let Some((_, f)) = hook.take()
        {
            f();
        }
    }

    #[cfg(test)]
    fn or_fail<T>(&self, call: Failing, asked: windows::core::Result<T>) -> windows::core::Result<T> {
        if self.failing == Some(call) {
            Err(E_FAIL.into())
        } else {
            asked
        }
    }

    /// The first element inside `e` now, also one the control view leaves out.
    fn first_inside(&self, e: &IUIAutomationElement) -> windows::core::Result<Option<IUIAutomationElement>> {
        // SAFETY: a step from an element of this reader's client.
        let step = unsafe { self.any.GetFirstChildElement(e) };
        #[cfg(test)]
        let step = self.or_fail(Failing::Steps, step);
        found(step)
    }

    /// The element after `e` under the same parent now.
    fn next_to(&self, e: &IUIAutomationElement) -> windows::core::Result<Option<IUIAutomationElement>> {
        // SAFETY: as above.
        let step = unsafe { self.any.GetNextSiblingElement(e) };
        #[cfg(test)]
        let step = self.or_fail(Failing::NextSteps, self.or_fail(Failing::Steps, step));
        found(step)
    }

    /// [`Reader::live_password`] for a combo box with a list too long to
    /// search: everything the tree that was read shows inside is looked at,
    /// and what is beside the list is searched now, but not the list, nor an
    /// entry of it. With too much beside the list as well it is not searched:
    /// `Look::Withhold`, and its own answer.
    fn password_around_lists(&self, e: &IUIAutomationElement) -> (Look, Option<bool>) {
        let checked = |answer| (Look::AroundLists, answer);
        if self.cached_password_inside(e) {
            return checked(Some(true));
        }
        if self.count_around_lists(e, self.limits.small) <= self.limits.small {
            let mut next = self.first_inside(e);
            for _ in 0..=self.limits.small {
                let child = match next {
                    Ok(Some(child)) => child,
                    Ok(None) => return checked(self.own_password(e)),
                    Err(_) => return checked(None),
                };
                // SAFETY: a property read on an element of this reader's client.
                let control_type = unsafe { child.CurrentControlType() };
                #[cfg(test)]
                let control_type = self.or_fail(Failing::ControlTypes, control_type);
                let password = match control_type {
                    Ok(t) if is_list(t.0) => self.own_password(&child),
                    Ok(_) => self.live_password(&child),
                    Err(_) => None,
                };
                if uia::password_now(false, password) {
                    return checked(password);
                }
                next = self.next_to(&child);
            }
        }
        (Look::Withhold, self.own_password(e))
    }

    /// The check of a text field that `look` stands for: what it came to
    /// (`Look::Withhold` when it shows that the value must not be asked for),
    /// and whether the field counts as a password field now.
    fn check(&self, e: &IUIAutomationElement, look: Look) -> (Look, Option<bool>) {
        match look {
            Look::Search => (look, self.live_password(e)),
            Look::AroundLists => self.password_around_lists(e),
            Look::Alone => match self.first_inside(e) {
                Ok(Some(_)) => (Look::Withhold, self.own_password(e)),
                none => (look, uia::field_answer(none, || self.own_password(e))),
            },
            Look::Withhold => (look, self.own_password(e)),
        }
    }

    /// The check that let a value be read (`look`), once more after the read.
    /// All of it: the field can have given the text of one inside it, and the
    /// tree that was read may lack that one ([`uia::look`]). When it is too
    /// late for that, the value is held back.
    fn check_again(&self, e: &IUIAutomationElement, look: Look) -> (Look, Option<bool>) {
        let until = if look == Look::Alone { STEP_UNTIL } else { SEARCH_UNTIL };
        let late = (self.now)() - self.began >= until;
        self.check(e, if late { Look::Withhold } else { look })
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
            // The dialogs in a page. (An older Windows may not know the first.)
            for id in [UIA_IsDialogPropertyId, UIA_AriaRolePropertyId] {
                let _ = cache.AddProperty(id);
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
                stop: StopFlag::default(),
                uia,
                cache,
                password,
                raw,
                any,
                store: Vec::new(),
                last: Vec::new(),
                cut: false,
                windows: Vec::new(),
                silent: Vec::new(),
                most: MAX_NODES,
                limits: uia::SEARCH_LIMITS,
                now: Box::new(Instant::now),
                began: Instant::now(),
                left: 0,
                login: None,
                hidden: false,
                gecko: false,
                #[cfg(test)]
                searches: Vec::new(),
                #[cfg(test)]
                searched: Default::default(),
                #[cfg(test)]
                after_request: None,
                #[cfg(test)]
                after_search: None,
                #[cfg(test)]
                after_read: None,
                #[cfg(test)]
                failing: None,
                #[cfg(test)]
                before_value: None,
                #[cfg(test)]
                after_value: None,
                #[cfg(test)]
                after_check: None,
                #[cfg(test)]
                before_write: None,
                #[cfg(test)]
                own_asked: Default::default(),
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
                login: self.login,
                ..Default::default()
            };
            self.store.push(e.clone());
            let h = e.CachedNativeWindowHandle().unwrap_or_default();
            if !h.0.is_null() && input::root_of(h) == h.0 as isize {
                out.window = h.0 as isize;
                // A window with an owner is a dialog when the owner waits for it
                // (a palette has one too, and an app's main window can have a hidden one).
                let waits = |o: HWND| IsWindowVisible(o).as_bool() && !IsWindowEnabled(o).as_bool();
                out.dialog = probe::class_name(h) == DIALOG_CLASS || GetWindow(h, GW_OWNER).is_ok_and(waits);
            }
            out.dialog |= e.GetCachedPropertyValue(UIA_IsDialogPropertyId).is_ok_and(|v| bool::try_from(&v).unwrap_or(false))
                || e.CachedAriaRole().is_ok_and(|r| r.to_string().to_ascii_lowercase().contains("dialog"));
            if self.login.is_some() {
                out.login = uia::nearest_window(self.login, h.0 as isize, input::root_of(h), out.rect);
            }
            let around = std::mem::replace(&mut self.login, out.login);
            let offscreen = e.CachedIsOffscreen().map_or(true, |b| b.as_bool());
            let seen = uia::can_be_seen(out.rect, offscreen, out.login);
            // Gecko draws the window around it, a window of its own (Gecko
            // inside another program), or it says so itself.
            let class = if h.0.is_null() { String::new() } else { probe::class_name(h) };
            let around_gecko = self.gecko;
            self.gecko |= secure::gecko_class(&class);
            // (Where that cannot be read it may be Gecko: a name is dropped
            // rather than told.)
            let framework = e.CachedFrameworkId();
            #[cfg(test)]
            let framework = self.or_fail(Failing::Frameworks, framework);
            let framework = framework.ok().map(|f| f.to_string());
            let engine = Engine::told(Some(&class), framework.as_deref(), Engine::default());
            let gecko = self.gecko || engine.is_none_or(|e| e.gecko);
            // What such a field holds, and a text nobody sees beside a password
            // field, may be the password: neither is told by its name.
            if self.hidden || !uia::name_told(control_type, seen, out.login.is_some(), gecko) {
                out.name.clear();
                out.help_text.clear();
            }
            let mut unseen_field = false;
            if uia::reads_value(control_type, is_password, under_password) {
                let inside = match above {
                    Above::NoField => self.count_inside(e, self.limits.small.max(self.left)),
                    Above::Searched => self.count_inside(e, self.limits.small),
                    Above::Withheld => self.count_inside(e, 0),
                };
                let time = Time::after((self.now)() - self.began, SEARCH_UNTIL, STEP_UNTIL);
                let combo_box = control_type == control::COMBO_BOX;
                // (One that is hidden between the read of the tree and this is
                // still read: its text was on the screen a moment ago.)
                unseen_field = !seen;
                let look = if seen && !self.hidden {
                    uia::look(self.limits.small, &mut self.left, above, combo_box, inside, time)
                } else {
                    Look::Withhold
                };
                #[cfg(test)]
                if look == Look::Search {
                    self.searches.push(out.handle);
                }
                let (mut look, live) = self.check(e, look);
                #[cfg(test)]
                Self::run_for(&mut self.after_search, &out.automation_id);
                let mut read = uia::checked_value(is_password, live, || {
                    if look == Look::Withhold {
                        return None;
                    }
                    #[cfg(test)]
                    self.asked.push(out.handle);
                    value_of(e)
                });
                #[cfg(test)]
                Self::run_for(&mut self.after_read, &out.automation_id);
                if look != Look::Withhold {
                    read = uia::kept_value(read, || {
                        let (now, live) = self.check_again(e, look);
                        look = now;
                        live
                    });
                    if look == Look::Withhold {
                        read.1 = None; // read, and held back after all
                    }
                }
                (out.is_password, out.value) = read;
                above = match look {
                    Look::Search | Look::AroundLists => Above::Searched,
                    Look::Alone | Look::Withhold => Above::Withheld,
                };
                out.unread = look == Look::Withhold && !out.is_password;
            }
            let hidden = self.hidden;
            self.hidden |= unseen_field;
            match found(e.GetCachedChildren()) {
                Ok(None) => {}
                Err(_) => self.cut = true,
                Ok(Some(children)) => {
                    let n = children.Length().unwrap_or_else(|_| {
                        self.cut = true;
                        0
                    });
                    for i in 0..n {
                        if depth >= MAX_DEPTH || self.store.len() >= self.most {
                            self.cut = true;
                            break;
                        }
                        let Ok(c) = children.GetElement(i) else {
                            self.cut = true;
                            continue;
                        };
                        let child = self.read(&c, under_password || out.is_password, above, depth + 1)?;
                        out.children.push(child);
                    }
                }
            }
            (self.hidden, self.login, self.gecko) = (hidden, around, around_gecko);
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
        self.cut = false;
        self.windows.clear();
        self.silent.clear();
        self.began = (self.now)();
        self.left = 0;
        #[cfg(test)]
        self.searches.clear();
        #[cfg(test)]
        self.searched.borrow_mut().clear();
        #[cfg(test)]
        self.asked.clear();
        #[cfg(test)]
        self.own_asked.set(0);
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        let windows = probe::windows();
        let mut failed = None;
        for (hwnd, _) in winlist::paint_order(&windows, target).into_iter().rev() {
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid {
                continue; // changed owner between the list and the read
            }
            // SAFETY: a window of the target, checked just above.
            let asked = unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) };
            #[cfg(test)]
            let asked = self.or_fail(Failing::Windows, asked);
            let root = match asked {
                Ok(r) => r,
                // SAFETY: a plain query.
                Err(_) if !unsafe { IsWindow(Some(probe::hwnd(root))) }.as_bool() => continue, // closed since the list
                Err(e) => {
                    failed = Some(e);
                    self.silent.push(hwnd);
                    continue;
                }
            };
            #[cfg(test)]
            if let Some(f) = self.after_request.take() {
                f();
            }
            self.left += self.count_inside(&root, MAX_NODES) * self.limits.percent / 100;
            // Before any field: the password field may come after the one that
            // has its text.
            // SAFETY: cached reads on an element of this reader's client.
            self.login = unsafe {
                let password = root.CachedIsPassword().map_or(true, |b| b.as_bool());
                let r = root.CachedBoundingRectangle().unwrap_or_default();
                (password || self.cached_password_inside(&root))
                    .then(|| [r.left, r.top, r.right - r.left, r.bottom - r.top].map(i64::from))
            };
            self.hidden = false;
            self.gecko = secure::gecko_class(&probe::class_name(probe::hwnd(hwnd)));
            let mut e = self.read(&root, false, Above::NoField, 0)?;
            e.window = uia::read_from(e.window, hwnd);
            map_rects(&mut e, region, frame);
            self.last.push(e);
            self.windows.push(hwnd);
        }
        if let Some(e) = failed {
            // Not one window read: that is no app without elements.
            if self.last.is_empty() {
                return Err(unreadable(&e));
            }
            self.cut = true;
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
        if matches!(action, AxAction::Insert(_)) {
            // SAFETY: property reads on a live element of the target.
            let (rect, offscreen) = unsafe { (live.CurrentBoundingRectangle(), live.CurrentIsOffscreen()) };
            let r = rect.unwrap_or_default();
            let rect = [r.left, r.top, r.right - r.left, r.bottom - r.top].map(i64::from);
            if !uia::can_be_seen(rect, offscreen.map_or(true, |b| b.as_bool()), e.login) {
                return Err(NOT_SEEN.into());
            }
        }
        if self.background && matches!(action, AxAction::Insert(_)) {
            // SAFETY: a property read on a live element of the target.
            let edit = unsafe { live.CurrentNativeWindowHandle() }
                .ok()
                .filter(|h| edit::is_classic(*h, target));
            e.classic_edit = edit.is_some();
            if let Some(h) = edit {
                let act = uia::plan_act(&e, action, None, true)?;
                if let UiaAct::EditText(text) = &act {
                    self.type_by_message(&live, h, target, text, claim)?;
                }
                return Ok(act.via());
            }
        }
        e.patterns = Self::patterns(&live);
        // The current text, to append to. The password check comes last, right
        // before the value: anything asked in between is time for the field to
        // turn into a password field. It is made again right after, and the
        // text of a field that became one is dropped. One that is gets no
        // further than plan_act, which refuses it before anything is written.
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
                    let text = p.and_then(|p| p.CurrentValue().ok()).map(|v| v.to_string());
                    #[cfg(test)]
                    if let Some(f) = self.after_value.take() {
                        f();
                    }
                    (e.is_password, current) = uia::kept_value((false, text), || self.live_password(&live));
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
                UiaAct::EditText(_) => return Err("bad_command: element takes no text".into()), // done above
            }
        }
        .map_err(err("act"))?;
        Ok(act.via())
    }

    /// `text` at the end of the classic edit `h`, which is `live`.
    fn type_by_message(
        &mut self,
        live: &IUIAutomationElement,
        h: HWND,
        target: TargetBinding,
        text: &str,
        claim: &Claim,
    ) -> Result<(), String> {
        let stopped = super::stop_watch(self.stop.clone());
        #[cfg(test)]
        let (mut after_check, mut before_write) = (self.after_check.take(), self.before_write.take());
        let mut password = || {
            let answer = self.live_password(live);
            #[cfg(test)]
            if let Some(f) = after_check.take() {
                f();
            }
            answer
        };
        let mut begin = || {
            #[cfg(test)]
            if let Some(f) = before_write.take() {
                f();
            }
            claim.begin()
        };
        edit::insert(h, target, text, &stopped, &mut password, &mut begin)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use skynet_client_core::privacy::{self, element_table};
    use skynet_client_core::protocol::SECURE_FIELD_ELEMENT;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Mutex, MutexGuard};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CB_ADDSTRING, CB_SETCURSEL, CBS_DROPDOWN, CBS_DROPDOWNLIST, CBS_OWNERDRAWFIXED, CBS_SIMPLE, CreateWindowExW,
        DefWindowProcW, RegisterClassW, WNDCLASSW,
        DispatchMessageW, ES_NUMBER, ES_PASSWORD, FindWindowExW, GetDlgItem, GetForegroundWindow, GetMessageW, HMENU, HWND_BOTTOM, IsWindow, MSG, PostMessageW,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetParent, SetWindowPos,
        SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_GETTEXTLENGTH, WM_SETTEXT, WS_CHILD, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{HSTRING, PCWSTR, w};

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
    /// Combo boxes with LONG choices: one with an edit, and one without.
    const LONG_COMBO_ID: i32 = 10;
    const LONG_LIST_ID: i32 = 11;
    /// An edit control for digits.
    const DIGITS_ID: i32 = 12;
    /// A text, no field.
    const LABEL_ID: i32 = 13;
    const LABEL: &str = "label-secret-31c7";
    const LONG: usize = 40;
    /// EM_SETPASSWORDCHAR (Winuser.h).
    const EM_SETPASSWORDCHAR: u32 = 0x00CC;
    /// To the test window (WM_APP): handles nothing for that many ms.
    const HANG: u32 = 0x8000;
    /// Opens a dialog beside the window, which owns it, with a text field, a
    /// password field, and one more that has the password: outside the dialog,
    /// where the window is.
    const DIALOG: u32 = 0x8001;
    const DIALOG_TEXT_ID: i32 = 21;
    const DIALOG_PASSWORD_ID: i32 = 22;
    const DIALOG_PARKED_ID: i32 = 23;
    /// Tells `window_process` that `TestWindow::open` started it.
    /// Its value: how many more plain edit controls the window has.
    const WINDOW_ENV: &str = "SKYNET_TEST_AX_WINDOW";
    /// Set: none of its fields is a password field.
    const PLAIN_ENV: &str = "SKYNET_TEST_AX_PLAIN";
    /// Set: an edit control named by a secret, as Firefox reports a text, in a
    /// window of its own inside the window. Its value: the class of that one.
    const NAMED_ENV: &str = "SKYNET_TEST_AX_NAMED";
    const NAMED_ID: i32 = 14;
    const NAME: &str = "name-secret-58e0";
    /// Set: the class of the window itself.
    const CLASS_ENV: &str = "SKYNET_TEST_AX_CLASS";

    extern "system" fn default_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: default handling for a window of the test's own process.
        unsafe { DefWindowProcW(h, msg, wp, lp) }
    }

    /// A window class of the window's process with this name.
    fn class_named(name: &str) -> HSTRING {
        let name = HSTRING::from(name);
        // SAFETY: a plain class of this process; its name is copied.
        let atom = unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(default_proc),
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            })
        };
        assert_ne!(atom, 0);
        name
    }

    /// For [`NAMED_ENV`]: the secret is the text of the label before the edit,
    /// which Windows takes for the edit's name.
    fn named_edit(top: HWND, class: &str) {
        let class = class_named(class);
        let (none, shown) = (WINDOW_EX_STYLE(0), WS_CHILD | WS_VISIBLE);
        // SAFETY: windows of this thread.
        unsafe {
            let inside = CreateWindowExW(none, &class, w!(""), shown, 220, 120, 170, 60, Some(top), None, None, None).unwrap();
            let id = Some(HMENU(NAMED_ID as isize as *mut _));
            for (class, text, y, id) in [(w!("STATIC"), NAME, 0, None), (w!("EDIT"), "", 30, id)] {
                let text = HSTRING::from(text);
                CreateWindowExW(none, class, &text, shown, 0, y, 150, 24, Some(inside), id, None, None).unwrap();
            }
        }
    }

    /// No test of its own: the test window's process, since UI Automation
    /// reads the apps SkyNet works in from another process too. The window
    /// is far off the screen and never activated. It ends with the test.
    #[test]
    #[ignore = "the process of the other tests' window"]
    fn window_process() {
        let Ok(more) = std::env::var(WINDOW_ENV) else {
            return;
        };
        let more: i32 = more.parse().unwrap();
        let masked = std::env::var_os(PLAIN_ENV).is_none();
        std::thread::spawn(|| {
            let _ = std::io::stdin().read(&mut [0u8]);
            std::process::exit(0); // the test ended
        });
        let class = std::env::var(CLASS_ENV).map_or_else(|_| HSTRING::from("STATIC"), |c| class_named(&c));
        // SAFETY: windows of this thread, of classes Windows or this process registers, and their message loop.
        unsafe {
            let top = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                &class,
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
                (PASSWORD_ID, w!("EDIT"), SECRET, if masked { ES_PASSWORD } else { 0 }),
                (TURNS_ID, w!("EDIT"), SECRET, 0),
                (BUTTON_ID, w!("BUTTON"), "Button", 0),
                (MASKED_COMBO_ID, w!("COMBOBOX"), "", CBS_DROPDOWN),
                (COMBO_ID, w!("COMBOBOX"), "", CBS_DROPDOWN),
                (OUTER_ID, w!("EDIT"), "outer", 0),
                (INNER_ID, w!("EDIT"), "inner", 0),
                (LIST_COMBO_ID, w!("COMBOBOX"), "", CBS_SIMPLE | CBS_OWNERDRAWFIXED),
                (LONG_COMBO_ID, w!("COMBOBOX"), "", CBS_SIMPLE),
                (LONG_LIST_ID, w!("COMBOBOX"), "", CBS_DROPDOWNLIST),
                (DIGITS_ID, w!("EDIT"), "", ES_NUMBER),
                (LABEL_ID, w!("STATIC"), LABEL, 0),
            ] {
                let (parent, x, y, width) = if id == INNER_ID {
                    (GetDlgItem(Some(top), OUTER_ID).unwrap(), 100, 0, 80)
                } else {
                    (top, 10 + 210 * (id / 10), 30 * (id % 10), 170)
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
            for i in 0..more {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!("more"),
                    WS_CHILD | WS_VISIBLE,
                    220,
                    40 + 5 * i,
                    100,
                    5,
                    Some(top),
                    Some(HMENU((100 + i) as isize as *mut _)),
                    None,
                    None,
                )
                .unwrap();
            }
            if let Ok(class) = std::env::var(NAMED_ENV) {
                named_edit(top, &class);
            }
            for id in [LONG_COMBO_ID, LONG_LIST_ID] {
                let h = GetDlgItem(Some(top), id).unwrap();
                for i in 0..LONG {
                    let choice = HSTRING::from(format!("choice {i}"));
                    SendMessageW(h, CB_ADDSTRING, None, Some(LPARAM(choice.as_ptr() as isize)));
                }
                send(h, CB_SETCURSEL, 3);
            }
            for (id, text) in [(MASKED_COMBO_ID, SECRET), (COMBO_ID, PLAIN), (LONG_COMBO_ID, PLAIN)] {
                let edit = edit_inside(GetDlgItem(Some(top), id).unwrap());
                SetWindowTextW(edit, &HSTRING::from(text)).unwrap();
                if id == MASKED_COMBO_ID && masked {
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
                if msg.message == HANG {
                    std::thread::sleep(Duration::from_millis(msg.wParam.0 as u64));
                }
                if msg.message == DIALOG {
                    open_dialog(top);
                }
                DispatchMessageW(&msg);
            }
        }
    }

    /// [`DIALOG`], in the window's own process.
    fn open_dialog(owner: HWND) {
        // SAFETY: windows of this thread, of classes Windows registers.
        unsafe {
            let style = WS_POPUP | WS_VISIBLE;
            let ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let at = [-29500, -29900, 200, 150];
            let dialog =
                CreateWindowExW(ex, w!("#32770"), w!("sign in"), style, at[0], at[1], at[2], at[3], Some(owner), None, None, None)
                    .unwrap();
            for (id, text, style, x, y) in [
                (DIALOG_TEXT_ID, "dialog text", 0, 10, 10),
                (DIALOG_PASSWORD_ID, SECRET, ES_PASSWORD, 10, 40),
                (DIALOG_PARKED_ID, SECRET, 0, -400, 10),
            ] {
                let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style as u32);
                let id = Some(HMENU(id as isize as *mut _));
                CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), &HSTRING::from(text), style, x, y, 150, 24, Some(dialog), id, None, None)
                    .unwrap();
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

    pub(in crate::win) struct TestWindow {
        process: Child,
        pub(in crate::win) top: isize,
        target: TargetBinding,
        /// Kept open: the process still prints to it.
        _out: BufReader<ChildStdout>,
        _turn: Option<MutexGuard<'static, ()>>,
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    /// One test with a window at a time: when threads of a process start UI
    /// Automation for the first time at once, CreateCacheRequest fails
    /// (0x80004005). Also held by the test of Esc twice, which these see.
    pub(in crate::win) fn turn() -> MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl TestWindow {
        pub(in crate::win) fn open() -> TestWindow {
            Self::start(Some(turn()), 0)
        }

        fn without_passwords() -> TestWindow {
            Self::launch(Some(turn()), 0, true, &[])
        }

        /// A window of class `top` with the edit of [`NAMED_ENV`] in one of
        /// class `inside`.
        pub(in crate::win) fn with_a_named_edit(top: &str, inside: &str, plain: bool) -> TestWindow {
            Self::launch(Some(turn()), 0, plain, &[(CLASS_ENV, top), (NAMED_ENV, inside)])
        }

        /// A second app, while this one (and its turn) is there.
        fn open_another(&self) -> TestWindow {
            Self::start(None, 0)
        }

        /// `more`: plain edit controls besides the usual controls.
        fn start(turn: Option<MutexGuard<'static, ()>>, more: usize) -> TestWindow {
            Self::launch(turn, more, false, &[])
        }

        fn launch(turn: Option<MutexGuard<'static, ()>>, more: usize, plain: bool, set: &[(&str, &str)]) -> TestWindow {
            crate::win::init().unwrap();
            let mut process = Command::new(std::env::current_exe().unwrap())
                .envs(plain.then_some((PLAIN_ENV, "1")))
                .envs(set.iter().copied())
                .args(["--ignored", "--exact", "--nocapture", "win::ax::tests::window_process"])
                .env(WINDOW_ENV, more.to_string())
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

        /// The app handles nothing for `ms` from now on.
        pub(in crate::win) fn hang(&self, ms: usize) {
            // SAFETY: a posted message without pointers to the test's own window.
            unsafe { PostMessageW(Some(probe::hwnd(self.top)), HANG, WPARAM(ms), LPARAM(0)) }.unwrap();
            std::thread::sleep(Duration::from_millis(100)); // it has begun
        }

        /// The elements as the session reads them.
        fn tree(&self, ax: &mut WinAx) -> Result<Vec<AxNode>, String> {
            ax.tree(self.target, [-30000.0, -30000.0, 400.0, 300.0], [400, 300])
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

    /// The edit control inside another control.
    fn edit_inside(h: HWND) -> HWND {
        // SAFETY: a lookup in the test's own window.
        unsafe { FindWindowExW(Some(h), None, w!("EDIT"), None) }.unwrap()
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
        let mut reader = Reader::new(false).unwrap();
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
        let mut reader = Reader::new(false).unwrap();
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
        let mut reader = Reader::new(false).unwrap();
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

    /// `type #N` for a control that got no number, since it is not in the frame.
    fn type_unlisted(window: &TestWindow, reader: &mut Reader, nodes: &[AxNode], id: i32) -> Result<&'static str, String> {
        let n = node(nodes, &id.to_string()).expect("it was read");
        let [x, y, w, h] = n.rect;
        let (role, title, label) = (n.role.clone(), n.title.clone(), n.label.clone());
        let element = AxElement { role, title, label, id: n.id.clone(), x, y, w, h, ..Default::default() };
        reader.asked.clear();
        reader.act(window.target, &element, &AxAction::Insert("x".into()), &Claim::default())
    }

    /// Moves a control where the window does not show it, its size kept.
    fn move_away(h: HWND) {
        // SAFETY: a window of the test's own process.
        unsafe { SetWindowPos(h, Some(HWND_BOTTOM), 2000, 2000, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
    }

    /// The field comes before the password field, or after it.
    #[test]
    fn beside_a_password_field_a_field_that_cannot_be_seen_is_neither_read_nor_typed_into() {
        for background in [true, false] {
            let window = TestWindow::open();
            let mut reader = Reader::new(background).unwrap();
            window.read(&mut reader);
            assert_eq!(window.stored(&reader, TURNS_ID).1.value.as_deref(), Some(SECRET), "it is read until then");
            for id in [TURNS_ID, PLAIN_ID] {
                let edit = window.control(id);
                let before = units(edit);
                move_away(edit);
                let nodes = window.read(&mut reader);
                let field = window.stored(&reader, id).1;
                assert!(!reader.asked.contains(&field.handle), "the value of {id} was requested");
                assert!(field.value.is_none() && field.unread && !field.is_password);
                assert!(!format!("{nodes:?} {:?}", reader.last).contains(SECRET));
                assert_eq!(window.stored(&reader, INNER_ID).1.value.as_deref(), Some("inner"), "the others are read");
                assert_eq!(type_unlisted(&window, &mut reader, &nodes, id), Err(NOT_SEEN.into()));
                assert!(reader.asked.is_empty(), "its value was requested");
                assert_eq!(units(edit), before, "something was typed");
            }
        }
    }

    #[test]
    fn beside_a_password_field_a_text_that_cannot_be_seen_is_not_told() {
        for told in [false, true] {
            let window = if told { TestWindow::without_passwords() } else { TestWindow::open() };
            let mut reader = Reader::new(true).unwrap();
            let name = |reader: &Reader, id| window.stored(reader, id).1.name.clone();
            window.read(&mut reader);
            assert_eq!(name(&reader, LABEL_ID), LABEL, "it is on the screen");
            move_away(window.control(LABEL_ID));
            let nodes = window.read(&mut reader);
            assert_eq!(name(&reader, LABEL_ID), if told { LABEL } else { "" });
            assert_eq!(format!("{nodes:?}").contains(LABEL), told);
        }
    }

    /// Firefox 127.0 reported a hidden text of its page as an edit control
    /// named by the text. Gecko is known by the class of the window, or of a
    /// window in it that it draws; in any other app the name of a field is
    /// its label, and stays. (By the framework an element names: `secure.rs`,
    /// since only Gecko itself reports that one.)
    #[test]
    fn in_a_gecko_window_a_hidden_field_named_by_a_secret_loses_its_name_beside_a_password_field() {
        for (top, inside, plain, told) in [
            ("MozillaWindowClass", "SkyNetTestInner", false, false),
            ("SkyNetTestTop", "MozillaWindowClass", false, false),
            ("SkyNetTestTop", "SkyNetTestInner", false, true),
            ("MozillaWindowClass", "MozillaDialogClass", true, true),
        ] {
            let window = TestWindow::with_a_named_edit(top, inside, plain);
            let mut reader = Reader::new(true).unwrap();
            let name = |reader: &Reader| window.stored(reader, NAMED_ID).1.name.clone();
            window.read(&mut reader);
            assert_eq!(name(&reader), NAME, "{top}, {inside}: it is on the screen");
            // SAFETY: a property read on a live element of the test's window.
            let edit = unsafe { window.stored(&reader, NAMED_ID).0.CurrentNativeWindowHandle() }.unwrap();
            move_away(edit);
            window.read(&mut reader);
            let (_, field) = window.stored(&reader, NAMED_ID);
            assert_eq!(field.control_type, control::EDIT);
            assert_eq!(name(&reader), if told { NAME } else { "" }, "{top}, {inside}, plain: {plain}");
            // Only Gecko's part of a window loses names by this rule.
            assert_eq!(window.stored(&reader, BUTTON_ID).1.name, "Button", "{top}, {inside}");
        }
    }

    /// It may be Gecko that did not say so.
    #[test]
    fn a_hidden_field_loses_its_name_where_the_framework_cannot_be_read() {
        let window = TestWindow::with_a_named_edit("SkyNetTestTop", "SkyNetTestInner", false);
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        // SAFETY: a property read on a live element of the test's window.
        let edit = unsafe { window.stored(&reader, NAMED_ID).0.CurrentNativeWindowHandle() }.unwrap();
        for hidden in [false, true] {
            if hidden {
                move_away(edit);
            }
            for failing in [None, Some(Failing::Frameworks)] {
                reader.failing = failing;
                window.read(&mut reader);
                let told = if hidden && failing.is_some() { "" } else { NAME };
                assert_eq!(window.stored(&reader, NAMED_ID).1.name, told, "hidden: {hidden}, {failing:?}");
                assert_eq!(window.stored(&reader, BUTTON_ID).1.name, "Button");
            }
        }
    }

    /// The button keeps its name but inside a field that is held back.
    #[test]
    fn nothing_inside_a_field_that_cannot_be_seen_is_told_or_read() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        // SAFETY: windows of the test's own process.
        unsafe { SetParent(window.control(BUTTON_ID), Some(window.control(OUTER_ID))) }.unwrap();
        window.read(&mut reader);
        assert_eq!(window.stored(&reader, BUTTON_ID).1.name, "Button");
        move_away(window.control(OUTER_ID));
        window.read(&mut reader);
        assert_eq!(window.stored(&reader, BUTTON_ID).1.name, "");
        let inner = window.stored(&reader, INNER_ID).1;
        assert!(inner.value.is_none() && inner.unread && !reader.asked.contains(&inner.handle));
        assert_eq!(window.stored(&reader, PLAIN_ID).1.value.as_deref(), Some(PLAIN), "the others are read");
    }

    /// The button of a combo box has no window of its own, as everything in a
    /// browser or a WPF window.
    #[test]
    fn an_element_without_a_window_of_its_own_is_measured_against_the_window_it_is_in() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        move_away(window.control(COMBO_ID));
        window.read(&mut reader);
        let combo = window.stored(&reader, COMBO_ID).1;
        let button = combo.children.iter().find(|c| c.automation_id == "DropDown").expect("its button");
        // SAFETY: property reads on a live element of the test's window.
        let (handle, offscreen) = unsafe {
            let live = &reader.store[button.handle];
            (live.CurrentNativeWindowHandle().unwrap(), live.CurrentIsOffscreen().unwrap().as_bool())
        };
        assert!(handle.0.is_null() && !offscreen, "the case this is about");
        assert_eq!(button.login, Some([-30000, -30000, 400, 300]));
    }

    /// Two dialogs with the same title and the same controls in the same place.
    #[test]
    fn each_dialog_is_told_from_the_next() {
        fn dialogs(n: &AxNode, out: &mut Vec<Option<u64>>) {
            if n.dialog {
                out.push(n.window);
            }
            n.children.iter().for_each(|c| dialogs(c, out));
        }
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let open = |reader: &mut Reader| {
            let mut found = Vec::new();
            window.read(reader).iter().for_each(|n| dialogs(n, &mut found));
            found.sort();
            found.dedup(); // (each is listed twice)
            found
        };
        assert_eq!(open(&mut reader), [], "the window itself is no dialog");
        let end = Instant::now() + Duration::from_secs(5);
        for n in 1..=2 {
            // SAFETY: a posted message without pointers to the test's own window.
            unsafe { PostMessageW(Some(probe::hwnd(window.top)), DIALOG, WPARAM(0), LPARAM(0)) }.unwrap();
            while open(&mut reader).len() < n {
                assert!(Instant::now() < end, "{n} dialogs are not listed");
            }
        }
        let both = open(&mut reader);
        assert!(both.len() == 2 && both.iter().all(Option::is_some), "{both:?}");
    }

    #[test]
    fn a_dialog_that_is_listed_twice_is_the_same_place_both_times() {
        let window = TestWindow::open();
        // SAFETY: a posted message without pointers to the test's own window.
        unsafe { PostMessageW(Some(probe::hwnd(window.top)), DIALOG, WPARAM(0), LPARAM(0)) }.unwrap();
        let mut reader = Reader::new(true).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        let places = loop {
            // (Wider than the window: the dialog is beside it.)
            let nodes = reader.tree(window.target, [-30000.0, -30000.0, 800.0, 300.0], [800, 300]).unwrap();
            let (table, places, _) = privacy::placed_table(&nodes, window.target, [800, 300]);
            let id = Some(DIALOG_TEXT_ID.to_string());
            let found: Vec<_> = table.iter().zip(places).filter(|(e, _)| e.id == id).map(|(_, p)| p).collect();
            if found.len() == 2 {
                break found;
            }
            assert!(Instant::now() < end, "the dialog is not listed twice");
        };
        assert_eq!(places[0], places[1]);
        assert_ne!(places[0], privacy::Place::default(), "it is a place at all");
    }

    /// UI Automation lists a dialog by itself and once more inside the window
    /// that owns it: both times its fields are measured against the dialog.
    #[test]
    fn a_field_of_a_dialog_is_measured_against_the_dialog() {
        let window = TestWindow::open();
        // SAFETY: a posted message without pointers to the test's own window.
        unsafe { PostMessageW(Some(probe::hwnd(window.top)), DIALOG, WPARAM(0), LPARAM(0)) }.unwrap();
        let mut reader = Reader::new(true).unwrap();
        fn all<'a>(e: &'a UiaElement, id: &str, out: &mut Vec<&'a UiaElement>) {
            if e.automation_id == id {
                out.push(e);
            }
            e.children.iter().for_each(|c| all(c, id, out));
        }
        let find = |reader: &Reader, id: i32| {
            let mut found = Vec::new();
            reader.last.iter().for_each(|e| all(e, &id.to_string(), &mut found));
            found.into_iter().cloned().collect::<Vec<_>>()
        };
        let end = Instant::now() + Duration::from_secs(5);
        while find(&reader, DIALOG_PARKED_ID).len() < 2 {
            assert!(Instant::now() < end, "the dialog is not listed twice");
            window.read(&mut reader);
        }
        let texts = find(&reader, DIALOG_TEXT_ID);
        // Both times, or this says nothing about the owner's copy.
        assert_eq!((texts.len(), find(&reader, DIALOG_PARKED_ID).len()), (2, 2));
        assert!(texts.iter().all(|e| e.value.as_deref() == Some("dialog text") && !e.unread), "{texts:?}");
        for e in find(&reader, DIALOG_PARKED_ID) {
            assert!(e.value.is_none() && e.unread && !reader.asked.contains(&e.handle), "{e:?}");
        }
        assert_eq!(window.stored(&reader, PLAIN_ID).1.value.as_deref(), Some(PLAIN), "the owner's own is read");
    }

    #[test]
    fn without_a_password_field_a_field_that_is_scrolled_away_keeps_its_text() {
        let window = TestWindow::without_passwords();
        let mut reader = Reader::new(true).unwrap();
        move_away(window.control(PLAIN_ID));
        let nodes = window.read(&mut reader);
        let field = window.stored(&reader, PLAIN_ID).1;
        assert_eq!((field.value.as_deref(), field.unread), (Some(PLAIN), false));
        assert_eq!(type_unlisted(&window, &mut reader, &nodes, PLAIN_ID), Ok("edit-message"));
    }

    /// (A classic control without a size is not in the tree at all; a WPF one
    /// is: tests/real_apps.)
    #[test]
    fn a_field_that_lost_its_size_since_the_read_is_not_typed_into() {
        let window = TestWindow::without_passwords();
        let mut reader = Reader::new(true).unwrap();
        let nodes = window.read(&mut reader);
        let edit = window.control(PLAIN_ID);
        let before = units(edit);
        // SAFETY: a window of the test's own process.
        unsafe { SetWindowPos(edit, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOACTIVATE) }.unwrap();
        assert_eq!(type_listed(&window, &mut reader, &nodes, PLAIN_ID, "x"), Err(NOT_SEEN.into()));
        assert_eq!(units(edit), before);
    }

    /// The check says no, then the field is masked: before its text is asked
    /// for (Windows may refuse the text of a classic edit then), or once the
    /// text is there.
    #[test]
    fn a_field_masked_between_the_check_and_the_read_gives_no_text() {
        for read_first in [false, true] {
            let window = TestWindow::open();
            let mut reader = Reader::new(true).unwrap();
            for (id, name) in [(TURNS_ID, "3"), (OUTER_ID, "7")] {
                let edit = window.control(id).0 as isize;
                let hook: Option<ForField> = Some((name, Box::new(move || mask(probe::hwnd(edit)))));
                if read_first {
                    reader.after_read = hook;
                } else {
                    reader.after_search = hook;
                }
                let nodes = window.read(&mut reader);
                assert!(reader.after_search.is_none() && reader.after_read.is_none(), "it ran");
                let stored = window.stored(&reader, id).1;
                assert!(reader.asked.contains(&stored.handle), "it was masked after the check");
                assert!(stored.is_password && stored.value.is_none(), "{id} counts as one");
                let listed = node(&nodes, name).unwrap();
                assert!(listed.secure && listed.value.is_none() && !listed.unread);
                assert!(!format!("{nodes:?} {:?}", reader.last).contains(SECRET));
                assert_eq!(window.stored(&reader, PLAIN_ID).1.value.as_deref(), Some(PLAIN), "the others are read");
            }
        }
    }

    #[test]
    fn a_password_field_that_appears_inside_an_empty_field_during_its_read_is_seen() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let (into, moved) = (window.control(PLAIN_ID).0 as isize, window.control(PASSWORD_ID).0 as isize);
        reader.after_read = Some(("1", Box::new(move || {
            // SAFETY: both are windows of the test's own process.
            unsafe { SetParent(probe::hwnd(moved), Some(probe::hwnd(into))) }.unwrap();
        })));
        window.read(&mut reader);
        assert!(reader.after_read.is_none(), "it ran");
        let field = window.stored(&reader, PLAIN_ID).1;
        assert!(reader.asked.contains(&field.handle), "it was read");
        assert!(field.is_password && field.value.is_none(), "it counts as one");
    }

    /// The same for what is inside the field: it says of itself that it is no
    /// password field all the time.
    #[test]
    fn a_combo_box_whose_edit_is_masked_between_the_check_and_the_read_gives_no_text() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        for (id, name) in [(COMBO_ID, "6"), (LONG_COMBO_ID, "10"), (OUTER_ID, "7")] {
            let edit = edit_inside(window.control(id)).0 as isize;
            reader.after_search = Some((name, Box::new(move || mask(probe::hwnd(edit)))));
            let nodes = window.read(&mut reader);
            assert!(reader.after_search.is_none(), "it ran");
            let field = window.stored(&reader, id).1;
            assert!(reader.asked.contains(&field.handle), "it was masked after the check");
            assert!(field.is_password && field.value.is_none(), "{id} counts as one");
            assert!(node(&nodes, name).unwrap().secure);
        }
    }

    /// Too late for a second search: the value goes, and the field does not look empty.
    #[test]
    fn a_combo_box_read_too_late_for_a_second_check_keeps_its_value_back() {
        let window = TestWindow::open();
        for (id, name) in [(COMBO_ID, "6"), (LONG_COMBO_ID, "10")] {
            let mut reader = Reader::new(true).unwrap();
            let ms = Arc::new(AtomicU64::new(0));
            let clock = ms.clone();
            let start = Instant::now();
            reader.now = Box::new(move || start + Duration::from_millis(clock.load(Relaxed)));
            reader.after_search = Some((name, Box::new(move || ms.store(4_000, Relaxed))));
            let nodes = window.read(&mut reader);
            assert!(reader.after_search.is_none(), "it ran");
            let combo = window.stored(&reader, id).1;
            assert!(reader.asked.contains(&combo.handle), "it was read");
            assert!(combo.value.is_none() && combo.unread && !combo.is_password);
            let listed = node(&nodes, name).unwrap();
            assert!(listed.unread && listed.value.is_none() && !listed.secure);
        }
    }

    /// `type #N`, for a control a read lists now.
    fn type_into(window: &TestWindow, reader: &mut Reader, id: i32, text: &str) -> Result<&'static str, String> {
        let nodes = window.read(reader);
        type_listed(window, reader, &nodes, id, text)
    }

    /// The same for one that the last read listed (`nodes`), whatever it is now.
    fn type_listed(
        window: &TestWindow,
        reader: &mut Reader,
        nodes: &[AxNode],
        id: i32,
        text: &str,
    ) -> Result<&'static str, String> {
        let (table, _) = element_table(nodes, window.target, [400, 300]);
        let element = table.iter().find(|e| e.id.as_deref() == Some(&*id.to_string())).expect("it was listed");
        reader.asked.clear();
        reader.act(window.target, element, &AxAction::Insert(text.into()), &Claim::default())
    }

    fn units(h: HWND) -> usize {
        // SAFETY: a message without pointers to the test's own window.
        unsafe { SendMessageW(h, WM_GETTEXTLENGTH, None, None) }.0 as usize
    }

    #[test]
    fn background_adds_text_to_a_classic_edit_by_message_without_reading_it() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        assert_eq!(type_into(&window, &mut reader, PLAIN_ID, " more \u{1F600}"), Ok("edit-message"));
        assert!(reader.asked.is_empty(), "its text was requested");
        // SAFETY: a plain query.
        assert_ne!(probe::pid_of(unsafe { GetForegroundWindow() }), window.target.pid, "it came to the front");
        window.read(&mut reader);
        let now = window.stored(&reader, PLAIN_ID).1.value.clone();
        assert_eq!(now, Some(format!("{PLAIN} more \u{1F600}")));
        // Another kind of control goes through UI Automation as before.
        assert_eq!(type_into(&window, &mut reader, COMBO_ID, "!"), Ok("ax-value"));
    }

    #[test]
    fn a_classic_edit_that_takes_no_text_gets_none() {
        const EM_SETREADONLY: u32 = 0x00CF;
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let edit = window.control(PLAIN_ID);
        let before = units(edit);
        let nodes = window.read(&mut reader);
        let refused =
            |reader: &mut Reader, text: &str| type_listed(&window, reader, &nodes, PLAIN_ID, text).unwrap_err();
        assert_eq!(refused(&mut reader, "one\ntwo"), "bad_command: element takes no text");
        send(edit, EM_SETREADONLY, 1);
        assert_eq!(refused(&mut reader, "x"), "bad_command: the field is read-only");
        send(edit, EM_SETREADONLY, 0);
        let stop = StopFlag::default();
        reader.stop = stop.clone();
        reader.after_check = Some(Box::new(move || stop.raise()));
        assert_eq!(refused(&mut reader, "x"), STOPPED_BY_USER);
        reader.stop = StopFlag::default();
        // Masked, disabled and closed after the whole check: the last look sees it.
        let turns = window.control(TURNS_ID);
        let (length, masked) = (units(turns), turns.0 as isize);
        reader.after_check = Some(Box::new(move || mask(probe::hwnd(masked))));
        let typed = type_listed(&window, &mut reader, &nodes, TURNS_ID, "x");
        assert_eq!(typed, Err(SECURE_FIELD_ELEMENT.into()));
        assert_eq!(units(turns), length, "something was typed");
        let raw = edit.0 as isize;
        let top = window.top;
        // SAFETY: the test's own window.
        reader.after_check = Some(Box::new(move || unsafe {
            let _ = EnableWindow(probe::hwnd(top), false);
        }));
        assert_eq!(refused(&mut reader, "x"), "element_disabled", "the window around it is");
        // SAFETY: as above.
        let _ = unsafe { EnableWindow(probe::hwnd(top), true) };
        assert_eq!(units(edit), before, "something was typed");
        reader.after_check = Some(Box::new(move || send(probe::hwnd(raw), WM_CLOSE, 0)));
        let gone = refused(&mut reader, "x");
        assert!([NOT_ACTED, "stale_target"].contains(&&*gone), "{gone}");
    }

    #[test]
    fn a_classic_edit_with_a_password_field_inside_gets_no_text() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let outer = window.control(OUTER_ID);
        let nodes = window.read(&mut reader);
        mask(edit_inside(outer));
        let typed = type_listed(&window, &mut reader, &nodes, OUTER_ID, "x");
        assert_eq!(typed, Err(SECURE_FIELD_ELEMENT.into()));
        assert_eq!(units(outer), 5);
    }

    #[test]
    fn a_field_for_digits_gets_no_letters() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        assert_eq!(type_into(&window, &mut reader, DIGITS_ID, "12"), Ok("edit-message"));
        let refused = type_into(&window, &mut reader, DIGITS_ID, "12 pcs");
        assert_eq!(refused, Err("bad_command: the field takes digits only".into()));
        assert_eq!(units(window.control(DIGITS_ID)), 2);
    }

    #[test]
    fn text_goes_to_the_end_of_a_field_that_grew_during_the_check() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let raw = window.control(PLAIN_ID).0 as isize;
        reader.after_check = Some(Box::new(move || {
            // SAFETY: a message whose text Windows copies to the test's own window.
            unsafe {
                let text = w!("iiiiiiiiiiiiiiiiiiiiii");
                SendMessageW(probe::hwnd(raw), WM_SETTEXT, None, Some(LPARAM(text.as_ptr() as isize)));
            }
        }));
        assert_eq!(type_into(&window, &mut reader, PLAIN_ID, "!"), Ok("edit-message"));
        assert_eq!(value_of(window.stored(&reader, PLAIN_ID).0).as_deref(), Some("iiiiiiiiiiiiiiiiiiiiii!"));
    }

    /// This edit does not scroll: as from the keyboard, only what fits goes in.
    #[test]
    fn a_field_that_does_not_scroll_says_that_it_may_be_full() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let e = type_into(&window, &mut reader, PLAIN_ID, &"W".repeat(60)).unwrap_err();
        assert!(e.starts_with("uia: act: ") && e.contains("may be full"), "{e}");
    }

    #[test]
    fn a_full_field_says_how_much_it_took() {
        const EM_LIMITTEXT: u32 = 0x00C5;
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let edit = window.control(PLAIN_ID);
        let before = units(edit);
        send(edit, EM_LIMITTEXT, before + 5);
        let e = type_into(&window, &mut reader, PLAIN_ID, "abcdefgh").unwrap_err();
        assert_eq!(e, "uia: act: the field took only 5 of 8 characters: it is full");
        assert_eq!(units(edit), before + 5);
    }

    /// The message is not answered in time: never "nothing was done", since
    /// Windows does not say whether the app still gets it, and not sent twice.
    #[test]
    fn text_sent_to_an_app_that_hangs_may_have_been_typed() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let edit = window.control(PLAIN_ID);
        let before = units(edit);
        let hang = |ms: usize| -> Option<Box<dyn FnOnce()>> {
            let top = window.top;
            Some(Box::new(move || {
                // SAFETY: a posted message without pointers to the test's own window.
                unsafe { PostMessageW(Some(probe::hwnd(top)), HANG, WPARAM(ms), LPARAM(0)) }.unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }))
        };
        reader.before_write = hang(3_000);
        assert_eq!(type_into(&window, &mut reader, PLAIN_ID, "late"), Err(MAYBE_ACTED.into()));
        let late = units(edit); // answered once the app goes on
        assert!([before, before + 4].contains(&late), "{late} after {before}: typed once at most");
        // It hangs before the text goes out: nothing is sent.
        reader.after_check = hang(3_000);
        assert_eq!(type_into(&window, &mut reader, PLAIN_ID, "never"), Err(NOT_ACTED.into()));
        assert_eq!(units(edit), late);
    }

    #[test]
    fn typing_by_element_refuses_a_field_masked_after_its_text_was_read() {
        let window = TestWindow::open();
        let mut reader = Reader::new(false).unwrap();
        let nodes = window.read(&mut reader);
        for (id, edit) in [
            (TURNS_ID, window.control(TURNS_ID)),
            (COMBO_ID, edit_inside(window.control(COMBO_ID))),
        ] {
            let handle = window.stored(&reader, id).1.handle;
            let edit = edit.0 as isize;
            reader.after_value = Some(Box::new(move || mask(probe::hwnd(edit))));
            assert_eq!(window.insert(&mut reader, &nodes, id), Err(SECURE_FIELD_ELEMENT.into()));
            assert!(reader.after_value.is_none(), "it ran");
            assert_eq!(reader.asked, [handle], "its text was read before that");
        }
    }

    #[test]
    fn the_second_check_costs_no_more_than_the_first() {
        const MORE: usize = 40;
        let window = TestWindow::open();
        let larger = TestWindow::start(None, MORE);
        let mut reader = Reader::new(true).unwrap();
        let mut cost = |window: &TestWindow| {
            window.read(&mut reader);
            (reader.asked.len(), reader.searched.borrow().len(), reader.own_asked.get())
        };
        let (few, many) = (cost(&window), cost(&larger));
        assert_eq!(many.0 - few.0, MORE, "each value is read once");
        assert_eq!(many.1 - few.1, 2 * MORE, "each field is searched before and after");
        assert_eq!(many.2 - few.2, 2 * MORE, "and asked for itself");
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
        let listed = node(&nodes, &COMBO_ID.to_string()).unwrap();
        assert!(listed.unread, "and does not look empty");
        assert!(!node(&nodes, &PLAIN_ID.to_string()).unwrap().unread);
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
    fn a_combo_box_with_a_list_that_grew_long_is_not_searched_and_still_read() {
        let window = TestWindow::open();
        let h = window.control(LIST_COMBO_ID);
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let combo = window.stored(&reader, LIST_COMBO_ID).1;
        assert!(reader.searches.contains(&combo.handle) && reader.asked.contains(&combo.handle));
        for _ in 0..40 {
            // Of no text: a list that keeps numbers only.
            send(h, CB_ADDSTRING, 0);
        }
        window.read(&mut reader);
        let combo = window.stored(&reader, LIST_COMBO_ID).1;
        assert!(!reader.searches.contains(&combo.handle), "it was searched");
        assert!(reader.asked.contains(&combo.handle) && !combo.unread);
    }

    /// With the limits SkyNet ships with.
    #[test]
    fn a_combo_box_with_a_long_list_keeps_its_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let nodes = window.read(&mut reader);
        let (live, combo) = window.stored(&reader, LONG_COMBO_ID);
        assert!(reader.count_inside(live, 100) > LONG, "the list is in the tree");
        assert!(!reader.searches.contains(&combo.handle), "it was searched");
        // The one without an edit shows its choices only while it is open.
        for (id, text) in [(LONG_COMBO_ID, PLAIN), (LONG_LIST_ID, "choice 3")] {
            assert_eq!(window.stored(&reader, id).1.value.as_deref(), Some(text));
            assert!(!node(&nodes, &id.to_string()).unwrap().unread);
        }
    }

    #[test]
    fn a_combo_box_with_a_long_list_and_a_password_field_is_not_asked_for_its_value() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let refused = |reader: &mut Reader, when| {
            let nodes = window.read(reader);
            let combo = window.stored(reader, LONG_COMBO_ID).1;
            assert!(!reader.searches.contains(&combo.handle), "it was searched");
            assert!(
                !reader.asked.contains(&combo.handle),
                "masked {when} the read: its value was requested"
            );
            assert!(combo.is_password && combo.value.is_none());
            assert!(node(&nodes, &LONG_COMBO_ID.to_string()).unwrap().secure);
        };
        let edit = edit_inside(window.control(LONG_COMBO_ID)).0 as isize;
        reader.after_request = Some(Box::new(move || mask(probe::hwnd(edit))));
        refused(&mut reader, "during");
        refused(&mut reader, "before");
    }

    /// The list itself is not searched, but the tree that was read shows what is in it.
    #[test]
    fn a_password_field_in_a_long_list_when_the_tree_was_read_is_seen() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        // SAFETY: windows of the test's own process.
        unsafe {
            let list = FindWindowExW(Some(window.control(LONG_COMBO_ID)), None, w!("COMBOLBOX"), None).unwrap();
            SetParent(window.control(PASSWORD_ID), Some(list)).unwrap();
        }
        window.read(&mut reader);
        let combo = window.stored(&reader, LONG_COMBO_ID).1;
        assert!(!reader.searches.contains(&combo.handle), "it was searched");
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
        assert!(combo.is_password);
    }

    /// The outer field is searched, before and after its value is read, while
    /// the combo box in it holds no password field; its edit turns into one
    /// before the combo box's own turn.
    #[test]
    fn a_combo_box_in_a_searched_field_is_searched_again() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let combo = window.control(COMBO_ID);
        // SAFETY: both are windows of the test's own process.
        unsafe {
            SetParent(combo, Some(window.control(OUTER_ID))).unwrap();
            // Read after the edit beside it, and still inside the window.
            SetWindowPos(combo, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
        }
        window.read(&mut reader);
        assert_eq!(
            window.stored(&reader, COMBO_ID).1.value.as_deref(),
            Some(PLAIN),
            "it is read until then"
        );
        let edit = edit_inside(combo).0 as isize;
        reader.after_search = Some(("8", Box::new(move || mask(probe::hwnd(edit)))));
        window.read(&mut reader);
        assert!(reader.after_search.is_none(), "it ran");
        let inner = window.stored(&reader, INNER_ID).1;
        assert!(inner.handle < window.stored(&reader, COMBO_ID).1.handle, "it comes before the combo box");
        let (outer, combo) = (window.stored(&reader, OUTER_ID).1, window.stored(&reader, COMBO_ID).1);
        assert!(reader.searches.contains(&outer.handle) && !outer.is_password);
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
        assert!(combo.is_password && combo.value.is_none(), "it counts as one");
    }

    /// The field's own answer is no: only the failure keeps the value back.
    #[test]
    fn a_search_that_fails_lets_no_value_through() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        reader.failing = Some(Failing::Searches);
        window.read(&mut reader);
        assert!(!reader.searches.is_empty());
        assert!(reader.asked.is_empty(), "a value was requested");
        assert!(window.stored(&reader, PLAIN_ID).1.is_password, "it counts as one");
        // A combo box with a long list: the search of its edit.
        assert!(window.stored(&reader, LONG_COMBO_ID).1.is_password);
    }

    #[test]
    fn a_step_that_fails_lets_no_value_through() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        for (limits, id) in [
            (uia::SEARCH_LIMITS, LONG_COMBO_ID),
            // In a field that is not searched, with nothing inside itself.
            (SearchLimits { small: 0, percent: 0 }, INNER_ID),
        ] {
            reader.limits = limits;
            for failing in [None, Some(Failing::Steps)] {
                reader.failing = failing;
                window.read(&mut reader);
                let field = window.stored(&reader, id).1;
                assert_eq!(
                    reader.asked.contains(&field.handle),
                    failing.is_none(),
                    "{id}, {failing:?}"
                );
                assert_eq!(field.is_password, failing.is_some());
            }
        }
    }

    /// The edit is masked during the read and comes after the list, so only
    /// the failure on the way to it can tell that something was missed.
    fn a_masked_edit_after_the_list_is_not_reached(failing: Failing) {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let (live, combo) = window.stored(&reader, LONG_COMBO_ID);
        assert!(reader.asked.contains(&combo.handle), "it is read until then");
        let first = reader.first_inside(live).unwrap().unwrap();
        // SAFETY: a property read on a live element of the test's window.
        assert!(
            is_list(unsafe { first.CurrentControlType() }.unwrap().0),
            "the edit is not the first child"
        );
        let edit = edit_inside(window.control(LONG_COMBO_ID)).0 as isize;
        reader.after_request = Some(Box::new(move || mask(probe::hwnd(edit))));
        reader.failing = Some(failing);
        window.read(&mut reader);
        let combo = window.stored(&reader, LONG_COMBO_ID).1;
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
        assert!(combo.is_password && combo.value.is_none(), "it counts as one");
    }

    #[test]
    fn a_failed_step_past_the_list_is_not_the_end_of_the_children() {
        a_masked_edit_after_the_list_is_not_reached(Failing::NextSteps);
    }

    #[test]
    fn a_child_of_unknown_type_is_not_taken_for_one_without_a_password() {
        a_masked_edit_after_the_list_is_not_reached(Failing::ControlTypes);
    }

    #[test]
    fn beside_a_long_list_the_edit_is_searched_and_the_list_is_not() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let live = window.stored(&reader, LONG_COMBO_ID).0.clone();
        reader.searched.borrow_mut().clear();
        assert_eq!(reader.password_around_lists(&live), (Look::AroundLists, Some(false)));
        // SAFETY: property reads on live elements of the test's window.
        let types = reader
            .searched
            .borrow()
            .iter()
            .map(|e| unsafe { e.CurrentControlType() }.unwrap().0)
            .collect::<Vec<_>>();
        assert_eq!(types, [control::EDIT]);
    }

    /// With the limits SkyNet ships with: another combo box, its list grown
    /// long, inside the edit.
    #[test]
    fn a_combo_box_with_too_much_beside_its_long_list_keeps_its_value_back() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let combo = window.stored(&reader, LONG_COMBO_ID).1;
        assert!(reader.asked.contains(&combo.handle), "it is read until then");
        let other = window.control(LIST_COMBO_ID);
        for _ in 0..LONG {
            send(other, CB_ADDSTRING, 0);
        }
        // SAFETY: windows of the test's own process.
        unsafe { SetParent(other, Some(edit_inside(window.control(LONG_COMBO_ID)))) }.unwrap();
        let nodes = window.read(&mut reader);
        let (live, combo) = window.stored(&reader, LONG_COMBO_ID);
        assert!(reader.count_around_lists(live, 25) > 25);
        assert!(!reader.asked.contains(&combo.handle), "its value was requested");
        let listed = node(&nodes, &LONG_COMBO_ID.to_string()).unwrap();
        assert!(listed.unread && !listed.secure, "listed, and does not look empty");
    }
    /// What cannot be counted is too much to search, not nothing.
    #[test]
    fn a_tree_that_cannot_be_counted_is_not_searched() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        reader.failing = Some(Failing::CachedReads);
        let nodes = window.read(&mut reader);
        assert!(reader.searches.is_empty(), "a field was searched");
        assert!(reader.asked.is_empty(), "a value was requested");
        assert!(node(&nodes, &PLAIN_ID.to_string()).unwrap().unread);
        // A combo box is looked through for a password field, and this one cannot be.
        assert!(node(&nodes, &COMBO_ID.to_string()).unwrap().secure);
    }

    #[test]
    fn a_field_in_a_field_is_read_with_the_outer_one_searched_or_not() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let (outer, inner) = (window.stored(&reader, OUTER_ID).1, window.stored(&reader, INNER_ID).1);
        assert!(reader.searches.contains(&outer.handle));
        assert!(reader.searches.contains(&inner.handle));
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
    fn late_in_a_read_no_field_is_searched_and_later_no_value_is_asked() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        let ms = Arc::new(AtomicU64::new(0));
        let clock = ms.clone();
        let start = Instant::now(); // stands still but for what the test adds
        reader.now = Box::new(move || start + Duration::from_millis(clock.load(Relaxed)));
        let mut read_at = |gone| {
            ms.store(0, Relaxed);
            let ms = ms.clone();
            reader.after_request = Some(Box::new(move || ms.store(gone, Relaxed)));
            let nodes = window.read(&mut reader);
            let field = |id| {
                let field = window.stored(&reader, id).1;
                assert_eq!(field.value.is_some(), reader.asked.contains(&field.handle));
                assert_eq!(node(&nodes, &id.to_string()).unwrap().unread, field.unread);
                (field.value.is_some(), field.unread)
            };
            let fields = [PLAIN_ID, INNER_ID, COMBO_ID, OUTER_ID, LONG_COMBO_ID].map(field);
            assert!(node(&nodes, &PASSWORD_ID.to_string()).unwrap().secure);
            (fields, reader.searches.len(), reader.asked.len())
        };
        const READ: (bool, bool) = (true, false);
        const UNREAD: (bool, bool) = (false, true);
        let (fields, searches, _) = read_at(3_999);
        assert_eq!(fields, [READ; 5]);
        assert!(searches > 0);
        // PLAIN, TURNS, INNER, DIGITS and the edits of three combo boxes have nothing inside.
        assert_eq!(read_at(4_000), ([READ, READ, UNREAD, UNREAD, UNREAD], 0, 7));
        assert_eq!(read_at(5_999), ([READ, READ, UNREAD, UNREAD, UNREAD], 0, 7));
        assert_eq!(read_at(6_000), ([UNREAD; 5], 0, 0));
    }

    /// Stops `ax` 200 ms from now; when it did.
    fn stop_soon(ax: &mut WinAx) -> std::thread::JoinHandle<Instant> {
        let stop = StopFlag::default();
        ax.watch_stop(stop.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.raise();
            Instant::now()
        })
    }

    /// The app is held by the test inside the call, so that it does not
    /// matter which calls Windows answers for an app that hangs (Windows
    /// Server 2022 presses a classic button of one).
    #[test]
    fn a_stop_ends_a_read_and_an_action_at_once_and_other_apps_are_read() {
        use std::sync::mpsc::{Receiver, channel};
        let window = TestWindow::open();
        let mut ax = WinAx::new(false).unwrap();
        let nodes = window.tree(&mut ax).unwrap();
        assert!(!ax.cut(), "all of it was read");
        let (table, _) = element_table(&nodes, window.target, [400, 300]);
        let field = table.iter().find(|e| e.id.as_deref() == Some("1")).expect("the field is listed");
        let held = |until: Receiver<()>| -> Option<Box<dyn FnOnce()>> {
            Some(Box::new(move || {
                let _ = until.recv();
            }))
        };

        let (_release_act, until) = channel();
        ax.reader.as_mut().unwrap().before_value = held(until);
        let raised = stop_soon(&mut ax);
        let acted = ax.act(window.target, field, &AxAction::Insert("x".into()));
        let took = raised.join().unwrap().elapsed();
        assert_eq!(acted, Err(STOPPED_BY_USER.into()), "the app was still being asked: nothing is typed");
        assert!(took < Duration::from_secs(3), "the action held on for {took:?}");
        let mut releases = Vec::new();
        for _ in 0..2 {
            let (release, until) = channel();
            releases.push(release);
            let mut reader = Reader::new(true).unwrap();
            reader.after_request = held(until);
            ax.reader = Some(reader);
            let raised = stop_soon(&mut ax);
            let read = window.tree(&mut ax);
            let took = raised.join().unwrap().elapsed();
            assert_eq!(read.unwrap_err(), STOPPED_BY_USER);
            assert!(took < Duration::from_secs(4), "the read held on for {took:?}");
        }
        // Three calls are unanswered: no more are made to this app.
        ax.watch_stop(StopFlag::default());
        let begun = Instant::now();
        assert_eq!(window.tree(&mut ax).unwrap_err(), NO_TREE);
        assert!(begun.elapsed() < Duration::from_secs(4), "{:?}", begun.elapsed());
        // Another app answers as ever.
        let other = window.open_another();
        let nodes = other.tree(&mut WinAx::new(true).unwrap()).unwrap();
        assert!(node(&nodes, &PLAIN_ID.to_string()).is_some());
    }

    /// An app that really hangs: the read ends with the stop, not after it.
    #[test]
    fn a_stop_ends_a_read_of_an_app_that_hangs() {
        let window = TestWindow::open();
        let mut ax = WinAx::new(true).unwrap();
        window.hang(60_000);
        let raised = stop_soon(&mut ax);
        let read = window.tree(&mut ax);
        let took = raised.join().unwrap().elapsed();
        assert_eq!(read.unwrap_err(), STOPPED_BY_USER);
        assert!(took < Duration::from_secs(4), "the read held on for {took:?}");
        // Stopped already: nothing is asked, and the reader is kept.
        ax.reader = Some(Reader::new(true).unwrap());
        assert_eq!(window.tree(&mut ax).unwrap_err(), STOPPED_BY_USER);
        assert!(ax.reader.is_some());
    }

    #[test]
    fn an_action_that_began_before_the_stop_may_have_taken_effect() {
        let said = |why, begun: bool| {
            let claim = Claim::default();
            assert!(!begun || claim.clone().begin());
            not_answered(why, &claim)
        };
        assert_eq!(said(Unanswered::Cancelled, false), STOPPED_BY_USER);
        assert_eq!(said(Unanswered::Failed, false), NOT_ACTED);
        // The brain knows an action that may have happened by "uia: act:".
        for why in [Unanswered::Cancelled, Unanswered::Failed] {
            let said = said(why, true);
            assert!(said.starts_with("uia: act: ") && said.contains("may or may not have taken effect"), "{said}");
        }
    }

    #[test]
    fn a_window_that_cannot_be_read_is_no_app_without_elements() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        reader.failing = Some(Failing::Windows);
        let read = reader.tree(window.target, [-30000.0, -30000.0, 400.0, 300.0], [400, 300]);
        let why = read.unwrap_err();
        assert!(why.starts_with("uia: the app's elements could not be read: "), "{why}");
        assert!(unreadable(&E_ACCESSDENIED.into()).contains("administrator"));
        // It answers again: read whole.
        reader.failing = None;
        window.read(&mut reader);
        assert!(!reader.cut);
    }

    #[test]
    fn a_read_that_leaves_elements_out_says_so() {
        let window = TestWindow::open();
        let mut reader = Reader::new(true).unwrap();
        window.read(&mut reader);
        let all = reader.store.len();
        assert!(!reader.cut);
        reader.most = all - 1;
        window.read(&mut reader);
        assert_eq!(reader.store.len(), all - 1);
        assert!(reader.cut);
        // Exactly as many as fit: nothing is left out.
        reader.most = all;
        window.read(&mut reader);
        assert_eq!(reader.store.len(), all);
        assert!(!reader.cut);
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
