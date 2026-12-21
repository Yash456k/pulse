//! Native editable-input detection and race-safe auto-paste routing for Pulse voice.
//!
//! Privacy and safety invariants:
//! - Never reads text content from any control (never touches `Value.Value`,
//!   `TextRange.GetText`, `LegacyIAccessible.Value`, `Name`, `HelpText`, or `WM_GETTEXT`).
//! - Only inspects structural/state metadata: control type, password/protected flags,
//!   enabled/focus/read-only state, ARIA role/boolean flags, window class category, and
//!   owning process/root window.
//! - Conservative fallback: any uncertainty, password indicator, read-only indicator,
//!   unrelated window, UIA failure/timeout, or foreground/focus/clipboard race rejects
//!   pasting so `voice_deliver` returns `"copied"` and the frontend can show its picker.

use std::time::{Duration, Instant};

use super::{paste_allowed, WinInfo};

// UIA ControlTypeId values (UIAutomationClient.h), kept platform-independent for tests.
#[cfg(test)]
pub const UIA_CONTROL_BUTTON: i32 = 50000;
pub const UIA_CONTROL_COMBOBOX: i32 = 50003;
pub const UIA_CONTROL_EDIT: i32 = 50004;
#[cfg(test)]
pub const UIA_CONTROL_HYPERLINK: i32 = 50005;
#[cfg(test)]
pub const UIA_CONTROL_LISTITEM: i32 = 50007;
pub const UIA_CONTROL_TEXT: i32 = 50020;
pub const UIA_CONTROL_CUSTOM: i32 = 50025;
pub const UIA_CONTROL_GROUP: i32 = 50026;
pub const UIA_CONTROL_DOCUMENT: i32 = 50030;
pub const UIA_CONTROL_PANE: i32 = 50033;

// MSAA / LegacyIAccessible state bitmasks (oleacc.h).
pub const STATE_UNAVAILABLE: u32 = 0x0000_0001;
pub const STATE_READONLY: u32 = 0x0000_0040;
pub const STATE_PROTECTED: u32 = 0x2000_0000;

/// Max retries when a freshly touched Chromium/Electron webview is still materializing
/// its accessibility tree after the first `WM_GETOBJECT`.
const CHROMIUM_WARMUP_RETRIES: usize = 2;
const CHROMIUM_WARMUP_DELAY: Duration = Duration::from_millis(50);
const MODIFIER_POLL: Duration = Duration::from_millis(20);
/// Max immediate control-view ancestors inspected for enclosing `contenteditable` roots.
const EDITABLE_ANCESTOR_LIMIT: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Edit,
    Document,
    ComboBox,
    Text,
    Group,
    Custom,
    Pane,
    NonEditable,
    Other(i32),
}

impl ControlKind {
    pub fn from_uia_id(id: i32) -> Self {
        match id {
            UIA_CONTROL_EDIT => Self::Edit,
            UIA_CONTROL_DOCUMENT => Self::Document,
            UIA_CONTROL_COMBOBOX => Self::ComboBox,
            UIA_CONTROL_TEXT => Self::Text,
            UIA_CONTROL_GROUP => Self::Group,
            UIA_CONTROL_CUSTOM => Self::Custom,
            UIA_CONTROL_PANE => Self::Pane,
            // Remaining standard UIA control types (Button through AppBar).
            50000..=50040 => Self::NonEditable,
            other => Self::Other(other),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AriaRoleKind {
    Textbox,
    Searchbox,
    Combobox,
    Password,
    NonEditable,
    #[default]
    Other,
}

pub fn classify_aria_role(raw: &str) -> AriaRoleKind {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return AriaRoleKind::Other;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("password") {
        return AriaRoleKind::Password;
    }
    // ARIA role lists can occasionally contain fallback tokens separated by whitespace.
    for token in lower.split_ascii_whitespace() {
        match token {
            "textbox" => return AriaRoleKind::Textbox,
            "searchbox" => return AriaRoleKind::Searchbox,
            "combobox" => return AriaRoleKind::Combobox,
            "button" | "link" | "checkbox" | "radio" | "switch" | "menuitem"
            | "menuitemcheckbox" | "menuitemradio" | "tab" | "tabpanel" | "option" | "listbox"
            | "treeitem" | "slider" | "progressbar" | "scrollbar" | "img" | "menu" | "menubar"
            | "toolbar" | "tooltip" | "dialog" | "alertdialog" => return AriaRoleKind::NonEditable,
            _ => {}
        }
    }
    AriaRoleKind::Other
}

/// Strictly boolean ARIA flags parsed from `UIA_AriaPropertiesPropertyId`.
/// Raw property strings (which might include placeholder/valuetext) are never retained.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AriaFlags {
    pub readonly: Option<bool>,
    pub disabled: Option<bool>,
    pub multiline: Option<bool>,
}

pub fn parse_aria_properties(raw: &str) -> AriaFlags {
    let mut flags = AriaFlags::default();
    for entry in raw.split(';') {
        let Some((k, v)) = entry.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        let parsed = if val.eq_ignore_ascii_case("true") {
            Some(true)
        } else if val.eq_ignore_ascii_case("false") {
            Some(false)
        } else {
            None
        };
        let Some(b) = parsed else { continue };
        if key.eq_ignore_ascii_case("readonly") || key.eq_ignore_ascii_case("aria-readonly") {
            flags.readonly = Some(b);
        } else if key.eq_ignore_ascii_case("disabled") || key.eq_ignore_ascii_case("aria-disabled")
        {
            flags.disabled = Some(b);
        } else if key.eq_ignore_ascii_case("multiline")
            || key.eq_ignore_ascii_case("aria-multiline")
        {
            flags.multiline = Some(b);
        }
    }
    flags
}

pub fn class_looks_password(class_name: &str) -> bool {
    class_name.to_ascii_lowercase().contains("password")
}

pub fn class_is_win32_edit(class_name: &str) -> bool {
    let c = class_name.trim();
    c.eq_ignore_ascii_case("Edit")
        || c.eq_ignore_ascii_case("Scintilla")
        || c.len() >= 8 && c[..8].eq_ignore_ascii_case("RichEdit")
}

pub fn is_chromium_host_hint(class_name: &str, framework_id: &str) -> bool {
    class_name.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND")
        || class_name.eq_ignore_ascii_case("Intermediate D3D Window")
        || framework_id.eq_ignore_ascii_case("Chrome")
        || framework_id.eq_ignore_ascii_case("Edge")
        || framework_id.eq_ignore_ascii_case("Electron")
}

/// Non-blocking Win32 focus metadata from `GetGUIThreadInfo`, `GetAncestor`,
/// `GetWindowLongW`, `GetClassNameW`, and `IsWindowEnabled`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win32FocusMeta {
    pub in_menu_or_move_size: bool,
    pub focus_hwnd: isize,
    pub focus_root_hwnd: Option<isize>,
    pub is_win32_edit_class: bool,
    pub win32_enabled: Option<bool>,
    pub win32_password_style: bool,
    pub win32_readonly_style: bool,
}

impl Win32FocusMeta {
    pub fn win32_edit_confirmed(&self) -> bool {
        self.focus_hwnd != 0
            && self.is_win32_edit_class
            && self.win32_enabled == Some(true)
            && !self.win32_password_style
            && !self.win32_readonly_style
    }
}

/// Structural/state metadata for one UIA element. Contains zero text content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementNode {
    pub control: ControlKind,
    pub pid: Option<u32>,
    pub is_password: Option<bool>,
    pub is_enabled: Option<bool>,
    pub has_keyboard_focus: Option<bool>,
    pub is_keyboard_focusable: Option<bool>,
    pub is_value_pattern: bool,
    pub value_is_read_only: Option<bool>,
    pub is_text_pattern: bool,
    pub is_text_edit_pattern: bool,
    pub caret_active: Option<bool>,
    pub caret_is_read_only: Option<bool>,
    pub legacy_state: Option<u32>,
    pub aria_role: AriaRoleKind,
    pub aria: AriaFlags,
    pub class_looks_password: bool,
    pub chromium_host_hint: bool,
}

impl Default for ElementNode {
    fn default() -> Self {
        Self {
            control: ControlKind::Other(0),
            pid: None,
            is_password: None,
            is_enabled: None,
            has_keyboard_focus: None,
            is_keyboard_focusable: None,
            is_value_pattern: false,
            value_is_read_only: None,
            is_text_pattern: false,
            is_text_edit_pattern: false,
            caret_active: None,
            caret_is_read_only: None,
            legacy_state: None,
            aria_role: AriaRoleKind::Other,
            aria: AriaFlags::default(),
            class_looks_password: false,
            chromium_host_hint: false,
        }
    }
}

impl ElementNode {
    fn has_password_signal(&self) -> bool {
        self.is_password == Some(true)
            || self.legacy_state.is_some_and(|s| s & STATE_PROTECTED != 0)
            || self.class_looks_password
            || self.aria_role == AriaRoleKind::Password
    }

    fn is_explicitly_disabled(&self) -> bool {
        self.is_enabled == Some(false)
            || self.aria.disabled == Some(true)
            || self
                .legacy_state
                .is_some_and(|s| s & STATE_UNAVAILABLE != 0)
    }

    fn is_explicitly_readonly(&self) -> bool {
        self.value_is_read_only == Some(true)
            || self.caret_is_read_only == Some(true)
            || self.aria.readonly == Some(true)
            || self.legacy_state.is_some_and(|s| s & STATE_READONLY != 0)
    }

    fn has_active_writable_caret(&self) -> bool {
        self.caret_active == Some(true) && self.caret_is_read_only == Some(false)
    }

    fn is_editable_ancestor_root(&self) -> bool {
        if self.has_password_signal()
            || self.is_explicitly_disabled()
            || self.is_explicitly_readonly()
        {
            return false;
        }
        match self.control {
            ControlKind::Edit => {
                self.is_text_edit_pattern
                    || self.value_is_read_only == Some(false)
                    || self.has_active_writable_caret()
            }
            ControlKind::Document => {
                self.is_text_edit_pattern
                    || self.has_active_writable_caret()
                    || (self.value_is_read_only == Some(false)
                        && matches!(
                            self.aria_role,
                            AriaRoleKind::Textbox | AriaRoleKind::Searchbox
                        ))
            }
            ControlKind::Group | ControlKind::Custom => {
                self.is_text_edit_pattern
                    || (matches!(
                        self.aria_role,
                        AriaRoleKind::Textbox | AriaRoleKind::Searchbox
                    ) && (self.value_is_read_only == Some(false)
                        || self.has_active_writable_caret()))
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FocusSnapshot {
    pub focused: ElementNode,
    /// Immediate control-view ancestors (closest parent first, up to 6).
    pub ancestors: Vec<ElementNode>,
    /// Root top-level window HWND resolved from the focused element or its ancestors.
    pub uia_root_hwnd: Option<isize>,
    pub win32: Win32FocusMeta,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    NoTarget,
    TargetNotForeground,
    OwnProcess,
    MenuOrMoveSize,
    WrongWindow,
    Password,
    Disabled,
    NotFocused,
    ReadOnly,
    NotTextInput,
    Uncertain,
    ModifiersHeld,
    ForegroundChanged,
    FocusChanged,
    ClipboardChanged,
    ProbeFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditableVerdict {
    Editable,
    Reject(RejectReason),
}

impl EditableVerdict {
    pub fn is_editable(self) -> bool {
        matches!(self, Self::Editable)
    }
}

/// Checks whether the UIA focused element belongs to `target` and never Pulse (`own_pid`).
pub fn target_matches_focus(
    target: WinInfo,
    own_pid: u32,
    elem_pid: Option<u32>,
    uia_root_hwnd: Option<isize>,
    gui_focus_root: Option<isize>,
) -> Result<(), RejectReason> {
    if target.hwnd == 0 || target.pid == 0 || target.pid == own_pid {
        return Err(RejectReason::TargetNotForeground);
    }
    let Some(pid) = elem_pid.filter(|&p| p != 0) else {
        return Err(RejectReason::Uncertain);
    };
    if pid == own_pid {
        return Err(RejectReason::OwnProcess);
    }
    if let Some(gui_root) = gui_focus_root {
        if gui_root != target.hwnd {
            return Err(RejectReason::WrongWindow);
        }
    }
    if let Some(uia_root) = uia_root_hwnd {
        if uia_root != target.hwnd {
            return Err(RejectReason::WrongWindow);
        }
        return Ok(());
    }
    // Virtual UIA element whose native window handle was not reached within the hop cap:
    // require both matching PID and Win32 focus inside `target.hwnd`.
    if pid == target.pid && gui_focus_root == Some(target.hwnd) {
        Ok(())
    } else {
        Err(RejectReason::WrongWindow)
    }
}

/// Pure, conservative classification of a captured focus snapshot.
pub fn classify_focus(target: WinInfo, own_pid: u32, snap: &FocusSnapshot) -> EditableVerdict {
    if snap.win32.in_menu_or_move_size {
        return EditableVerdict::Reject(RejectReason::MenuOrMoveSize);
    }

    if let Err(reason) = target_matches_focus(
        target,
        own_pid,
        snap.focused.pid,
        snap.uia_root_hwnd,
        snap.win32.focus_root_hwnd,
    ) {
        return EditableVerdict::Reject(reason);
    }

    let f = &snap.focused;

    // 1. Password protection (highest priority, checks focused node, ancestors, and Win32 style).
    if f.has_password_signal()
        || snap.win32.win32_password_style
        || snap.ancestors.iter().any(ElementNode::has_password_signal)
    {
        return EditableVerdict::Reject(RejectReason::Password);
    }
    // Conservative: if UIA could not even report IsPassword on the focused element, refuse.
    if f.is_password != Some(false) {
        return EditableVerdict::Reject(RejectReason::Uncertain);
    }

    // 2. Disabled checks (focused node, ancestors, Win32 window state).
    if f.is_explicitly_disabled()
        || snap.win32.win32_enabled == Some(false)
        || snap
            .ancestors
            .iter()
            .any(ElementNode::is_explicitly_disabled)
    {
        return EditableVerdict::Reject(RejectReason::Disabled);
    }
    if f.is_enabled != Some(true) {
        return EditableVerdict::Reject(RejectReason::Uncertain);
    }

    // 3. Keyboard focus check.
    if f.has_keyboard_focus == Some(false) {
        return EditableVerdict::Reject(RejectReason::NotFocused);
    }

    // 4. Explicit non-editable ARIA role override (e.g. role="button" on a contenteditable child).
    if f.aria_role == AriaRoleKind::NonEditable {
        return EditableVerdict::Reject(RejectReason::NotTextInput);
    }

    // 5. Read-only checks.
    if f.is_explicitly_readonly() || snap.win32.win32_readonly_style {
        return EditableVerdict::Reject(RejectReason::ReadOnly);
    }

    let win32_edit = snap.win32.win32_edit_confirmed();

    // 6. Control-type specific positive editability rules.
    match f.control {
        ControlKind::Edit => {
            if f.value_is_read_only == Some(false)
                || f.is_text_edit_pattern
                || f.has_active_writable_caret()
                || win32_edit
            {
                return EditableVerdict::Editable;
            }
            // Legacy/custom Edit controls without ValuePattern that explicitly report
            // enabled + focused + non-readonly MSAA state.
            if !f.is_value_pattern
                && f.has_keyboard_focus == Some(true)
                && f.legacy_state.is_some_and(|s| s & STATE_READONLY == 0)
            {
                return EditableVerdict::Editable;
            }
            EditableVerdict::Reject(RejectReason::Uncertain)
        }
        ControlKind::Document => {
            // Regular web pages and PDFs expose Document + TextPattern; require explicit
            // editability so we never paste into read-only documents.
            if f.is_text_edit_pattern
                || f.has_active_writable_caret()
                || (f.value_is_read_only == Some(false)
                    && matches!(f.aria_role, AriaRoleKind::Textbox | AriaRoleKind::Searchbox))
                || win32_edit
            {
                EditableVerdict::Editable
            } else {
                EditableVerdict::Reject(RejectReason::NotTextInput)
            }
        }
        ControlKind::ComboBox => {
            // Distinguish editable search/address ComboBoxes from read-only <select> dropdowns.
            if f.is_text_edit_pattern
                || f.has_active_writable_caret()
                || (f.is_text_pattern && f.value_is_read_only == Some(false))
            {
                EditableVerdict::Editable
            } else {
                EditableVerdict::Reject(RejectReason::NotTextInput)
            }
        }
        ControlKind::Group | ControlKind::Custom | ControlKind::Text => {
            // Electron/Chromium `contenteditable` editors (e.g. Lexical, ProseMirror, TipTap,
            // T3 Desktop) can expose the root or an active child node as Group/Custom/Text.
            if f.is_text_edit_pattern {
                return EditableVerdict::Editable;
            }
            if matches!(f.aria_role, AriaRoleKind::Textbox | AriaRoleKind::Searchbox)
                && (f.value_is_read_only == Some(false) || f.has_active_writable_caret())
            {
                return EditableVerdict::Editable;
            }
            // Check immediate control-view ancestors for an enclosing editable root while
            // ensuring no intervening ancestor is read-only.
            for ancestor in snap.ancestors.iter().take(EDITABLE_ANCESTOR_LIMIT) {
                if ancestor.is_explicitly_readonly() {
                    return EditableVerdict::Reject(RejectReason::ReadOnly);
                }
                if ancestor.is_editable_ancestor_root() {
                    return EditableVerdict::Editable;
                }
            }
            EditableVerdict::Reject(RejectReason::NotTextInput)
        }
        ControlKind::Pane | ControlKind::NonEditable | ControlKind::Other(_) => {
            EditableVerdict::Reject(RejectReason::NotTextInput)
        }
    }
}

/// True only when a freshly focused Chromium/Electron surface looks like its accessibility
/// tree has not materialized yet after the first UIA query (never retries security rejects).
pub fn should_retry_chromium_warmup(verdict: EditableVerdict, snap: &FocusSnapshot) -> bool {
    if !matches!(
        verdict,
        EditableVerdict::Reject(RejectReason::NotTextInput | RejectReason::Uncertain)
    ) {
        return false;
    }
    let f = &snap.focused;
    f.chromium_host_hint
        && matches!(
            f.control,
            ControlKind::Pane | ControlKind::Document | ControlKind::Custom
        )
        && !f.is_text_edit_pattern
        && !f.is_value_pattern
        && !f.has_password_signal()
        && !f.is_explicitly_readonly()
        && !f.is_explicitly_disabled()
}

pub fn clipboard_seq_matches(expected: Option<u32>, current: Option<u32>) -> bool {
    match (expected, current) {
        (Some(e), Some(c)) if e != 0 && c != 0 => e == c,
        // Without a sequence number we cannot verify the clipboard still contains our text.
        _ => false,
    }
}

/// Abstraction over Win32/UIA side effects so the full auto-paste pipeline and every
/// race condition can be verified deterministically with synthetic tests.
pub trait AutoPasteEnv {
    fn own_pid(&self) -> u32;
    fn foreground(&self) -> Option<WinInfo>;
    fn is_window(&self, hwnd: isize) -> bool;
    fn keys_held(&self) -> bool;
    fn clipboard_seq(&self) -> Option<u32>;
    fn win32_focus(&self, fg_hwnd: isize) -> Win32FocusMeta;
    fn probe_uia(&self, target: WinInfo, win32: &Win32FocusMeta) -> Option<FocusSnapshot>;
    fn send_ctrl_v(&self) -> bool;
    fn sleep(&self, d: Duration);
}

/// Full race-safe automatic paste pipeline:
/// 1. Verify remembered external target is still foreground and clipboard is unchanged.
/// 2. Wait for held modifier keys to be released (bailing early on foreground/clipboard race).
/// 3. Capture Win32 focus state and run bounded UIA focus/editability detection (with brief
///    Chromium/Electron accessibility warmup retry when applicable).
/// 4. Immediately before `SendInput`, re-verify foreground window, Win32 focused HWND,
///    menu/password/readonly state, clipboard sequence, and modifier keys.
/// 5. Only then send Ctrl+V. Any failure or race returns `Reject(...)` -> `"copied"`.
pub fn execute_auto_paste<E: AutoPasteEnv>(
    env: &E,
    target: Option<WinInfo>,
    expected_clip_seq: Option<u32>,
    modifier_wait: Duration,
) -> EditableVerdict {
    let Some(t) = target else {
        return EditableVerdict::Reject(RejectReason::NoTarget);
    };
    let own = env.own_pid();

    if !paste_allowed(Some(t), env.foreground(), own, env.is_window(t.hwnd)) {
        return EditableVerdict::Reject(RejectReason::TargetNotForeground);
    }
    if !clipboard_seq_matches(expected_clip_seq, env.clipboard_seq()) {
        return EditableVerdict::Reject(RejectReason::ClipboardChanged);
    }

    // Wait for shortcut/modifier keys to be released before querying focus and pasting.
    let deadline = Instant::now() + modifier_wait;
    while env.keys_held() {
        if Instant::now() >= deadline {
            return EditableVerdict::Reject(RejectReason::ModifiersHeld);
        }
        if !paste_allowed(Some(t), env.foreground(), own, env.is_window(t.hwnd)) {
            return EditableVerdict::Reject(RejectReason::ForegroundChanged);
        }
        if !clipboard_seq_matches(expected_clip_seq, env.clipboard_seq()) {
            return EditableVerdict::Reject(RejectReason::ClipboardChanged);
        }
        env.sleep(MODIFIER_POLL);
    }

    if !paste_allowed(Some(t), env.foreground(), own, env.is_window(t.hwnd)) {
        return EditableVerdict::Reject(RejectReason::ForegroundChanged);
    }
    if !clipboard_seq_matches(expected_clip_seq, env.clipboard_seq()) {
        return EditableVerdict::Reject(RejectReason::ClipboardChanged);
    }

    let win32_before = env.win32_focus(t.hwnd);
    if win32_before.in_menu_or_move_size {
        return EditableVerdict::Reject(RejectReason::MenuOrMoveSize);
    }
    if win32_before.focus_root_hwnd.is_some_and(|r| r != t.hwnd) {
        return EditableVerdict::Reject(RejectReason::WrongWindow);
    }
    if win32_before.win32_password_style {
        return EditableVerdict::Reject(RejectReason::Password);
    }
    if win32_before.win32_readonly_style {
        return EditableVerdict::Reject(RejectReason::ReadOnly);
    }
    if win32_before.win32_enabled == Some(false) {
        return EditableVerdict::Reject(RejectReason::Disabled);
    }

    // Probe UIA (with bounded warmup retry for freshly touched Chromium/Electron webviews).
    let mut attempt = 0;
    loop {
        let Some(snap) = env.probe_uia(t, &win32_before) else {
            return EditableVerdict::Reject(RejectReason::ProbeFailed);
        };
        let verdict = classify_focus(t, own, &snap);
        if verdict.is_editable() {
            break;
        }
        if attempt < CHROMIUM_WARMUP_RETRIES && should_retry_chromium_warmup(verdict, &snap) {
            attempt += 1;
            env.sleep(CHROMIUM_WARMUP_DELAY);
            if !paste_allowed(Some(t), env.foreground(), own, env.is_window(t.hwnd)) {
                return EditableVerdict::Reject(RejectReason::ForegroundChanged);
            }
            if !clipboard_seq_matches(expected_clip_seq, env.clipboard_seq()) {
                return EditableVerdict::Reject(RejectReason::ClipboardChanged);
            }
            let win32_mid = env.win32_focus(t.hwnd);
            if win32_mid.in_menu_or_move_size {
                return EditableVerdict::Reject(RejectReason::MenuOrMoveSize);
            }
            if win32_mid.focus_hwnd != win32_before.focus_hwnd {
                return EditableVerdict::Reject(RejectReason::FocusChanged);
            }
            continue;
        }
        return verdict;
    }

    // Final pre-paste race gate right before SendInput.
    if !paste_allowed(Some(t), env.foreground(), own, env.is_window(t.hwnd)) {
        return EditableVerdict::Reject(RejectReason::ForegroundChanged);
    }
    if !clipboard_seq_matches(expected_clip_seq, env.clipboard_seq()) {
        return EditableVerdict::Reject(RejectReason::ClipboardChanged);
    }
    if env.keys_held() {
        return EditableVerdict::Reject(RejectReason::ModifiersHeld);
    }
    let win32_after = env.win32_focus(t.hwnd);
    if win32_after.in_menu_or_move_size {
        return EditableVerdict::Reject(RejectReason::MenuOrMoveSize);
    }
    if win32_after.focus_hwnd != win32_before.focus_hwnd {
        return EditableVerdict::Reject(RejectReason::FocusChanged);
    }
    if win32_after.win32_password_style {
        return EditableVerdict::Reject(RejectReason::Password);
    }
    if win32_after.win32_readonly_style {
        return EditableVerdict::Reject(RejectReason::ReadOnly);
    }
    if win32_after.win32_enabled == Some(false) {
        return EditableVerdict::Reject(RejectReason::Disabled);
    }

    if env.send_ctrl_v() {
        EditableVerdict::Editable
    } else {
        EditableVerdict::Reject(RejectReason::ProbeFailed)
    }
}

// ---------------------------------------------------------------------------------------
// Windows UI Automation + Win32 focus inspection
// ---------------------------------------------------------------------------------------

#[cfg(windows)]
pub mod win_uia {
    use std::ffi::c_void;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_BOOL, VT_I4, VT_UI4};
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
        IUIAutomationTextPattern2, IUIAutomationTreeWalker, UIA_IsReadOnlyAttributeId,
        UIA_IsTextEditPatternAvailablePropertyId, UIA_IsTextPattern2AvailablePropertyId,
        UIA_IsTextPatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
        UIA_LegacyIAccessibleStatePropertyId, UIA_TextPattern2Id, UIA_ValueIsReadOnlyPropertyId,
        UIA_PROPERTY_ID,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClassNameW, GetDesktopWindow, GetGUIThreadInfo, GetWindowLongW,
        ES_PASSWORD, ES_READONLY, GA_ROOT, GUITHREADINFO, GUI_INMENUMODE, GUI_INMOVESIZE,
        GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GWL_STYLE,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    use super::{
        class_is_win32_edit, class_looks_password, classify_aria_role, is_chromium_host_hint,
        parse_aria_properties, ControlKind, ElementNode, FocusSnapshot, Win32FocusMeta,
    };

    const UIA_COM_TIMEOUT_MS: u32 = 200;
    const UIA_WALL_TIMEOUT: Duration = Duration::from_millis(350);
    const MAX_SECURITY_ANCESTORS: usize = 6;
    const MAX_HWND_WALK_HOPS: usize = 48;

    struct ComGuard(bool);

    impl ComGuard {
        fn init_mta() -> Option<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Some(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Some(Self(false))
            } else {
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn root_hwnd(hwnd: HWND) -> Option<isize> {
        if hwnd.0.is_null() {
            return None;
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        let val = if root.0.is_null() {
            hwnd.0 as isize
        } else {
            root.0 as isize
        };
        (val != 0).then_some(val)
    }

    fn window_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len > 0 {
            String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
        } else {
            String::new()
        }
    }

    /// Non-blocking Win32 focus metadata for the thread owning `fg_hwnd`.
    pub fn query_win32_focus(fg_hwnd: isize) -> Win32FocusMeta {
        if fg_hwnd == 0 {
            return Win32FocusMeta::default();
        }
        let mut pid = 0u32;
        let tid = unsafe { GetWindowThreadProcessId(fg_hwnd as *mut c_void, &mut pid) };
        if tid == 0 {
            return Win32FocusMeta::default();
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(tid, &mut info) }.is_err() {
            return Win32FocusMeta::default();
        }
        let blocking_flags =
            GUI_INMENUMODE.0 | GUI_INMOVESIZE.0 | GUI_POPUPMENUMODE.0 | GUI_SYSTEMMENUMODE.0;
        let in_menu_or_move_size = (info.flags.0 & blocking_flags) != 0;
        let focus_hwnd = info.hwndFocus.0 as isize;
        let focus_root_hwnd = root_hwnd(info.hwndFocus);

        let mut meta = Win32FocusMeta {
            in_menu_or_move_size,
            focus_hwnd,
            focus_root_hwnd,
            ..Default::default()
        };

        if focus_hwnd != 0 {
            let cls = window_class(info.hwndFocus);
            let is_edit = class_is_win32_edit(&cls);
            let style = unsafe { GetWindowLongW(info.hwndFocus, GWL_STYLE) };
            let enabled = unsafe { IsWindowEnabled(focus_hwnd as *mut c_void) != 0 };
            meta.is_win32_edit_class = is_edit;
            meta.win32_enabled = Some(enabled);
            meta.win32_password_style = is_edit && (style & ES_PASSWORD != 0);
            meta.win32_readonly_style = is_edit && (style & ES_READONLY != 0);
        }

        meta
    }

    /// Extracts a bool from a `VARIANT` and always clears it to avoid COM/BSTR leaks.
    fn variant_into_bool(mut var: VARIANT) -> Option<bool> {
        let out = unsafe {
            let inner = &*var.Anonymous.Anonymous;
            if inner.vt == VT_BOOL {
                Some(inner.Anonymous.boolVal.0 != 0)
            } else {
                None
            }
        };
        unsafe {
            let _ = VariantClear(&mut var);
        }
        out
    }

    /// Extracts a u32 bitmask from a `VARIANT` and always clears it.
    fn variant_into_u32(mut var: VARIANT) -> Option<u32> {
        let out = unsafe {
            let inner = &*var.Anonymous.Anonymous;
            if inner.vt == VT_I4 {
                Some(inner.Anonymous.lVal as u32)
            } else if inner.vt == VT_UI4 {
                Some(inner.Anonymous.ulVal)
            } else {
                None
            }
        };
        unsafe {
            let _ = VariantClear(&mut var);
        }
        out
    }

    fn prop_bool(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<bool> {
        let var = unsafe { el.GetCurrentPropertyValue(id) }.ok()?;
        variant_into_bool(var)
    }

    fn prop_u32(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<u32> {
        let var = unsafe { el.GetCurrentPropertyValue(id) }.ok()?;
        variant_into_u32(var)
    }

    /// Reads ONLY caret active + `UIA_IsReadOnlyAttributeId` via `TextPattern2`.
    /// Never calls `GetText` or reads any document content.
    fn probe_caret_readonly(el: &IUIAutomationElement) -> (Option<bool>, Option<bool>) {
        if prop_bool(el, UIA_IsTextPattern2AvailablePropertyId) != Some(true) {
            return (None, None);
        }
        let Ok(tp2) =
            (unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) })
        else {
            return (None, None);
        };
        let mut is_active = windows::core::BOOL(0);
        let Ok(range) = (unsafe { tp2.GetCaretRange(&mut is_active) }) else {
            return (None, None);
        };
        let active = is_active.as_bool();
        let ro = unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }
            .ok()
            .and_then(variant_into_bool);
        (Some(active), ro)
    }

    fn read_node(el: &IUIAutomationElement, include_caret: bool) -> ElementNode {
        let control = unsafe { el.CurrentControlType() }
            .map(|c| ControlKind::from_uia_id(c.0))
            .unwrap_or(ControlKind::Other(0));
        let pid = unsafe { el.CurrentProcessId() }
            .ok()
            .and_then(|p| u32::try_from(p).ok())
            .filter(|&p| p != 0);
        let is_password = unsafe { el.CurrentIsPassword() }.ok().map(|b| b.as_bool());
        let is_enabled = unsafe { el.CurrentIsEnabled() }.ok().map(|b| b.as_bool());
        let has_keyboard_focus = unsafe { el.CurrentHasKeyboardFocus() }
            .ok()
            .map(|b| b.as_bool());
        let is_keyboard_focusable = unsafe { el.CurrentIsKeyboardFocusable() }
            .ok()
            .map(|b| b.as_bool());

        let is_value_pattern =
            prop_bool(el, UIA_IsValuePatternAvailablePropertyId).unwrap_or(false);
        let value_is_read_only = if is_value_pattern {
            prop_bool(el, UIA_ValueIsReadOnlyPropertyId)
        } else {
            None
        };
        let is_text_pattern = prop_bool(el, UIA_IsTextPatternAvailablePropertyId).unwrap_or(false);
        let is_text_edit_pattern =
            prop_bool(el, UIA_IsTextEditPatternAvailablePropertyId).unwrap_or(false);
        let legacy_state = prop_u32(el, UIA_LegacyIAccessibleStatePropertyId);

        let (caret_active, caret_is_read_only) = if include_caret {
            probe_caret_readonly(el)
        } else {
            (None, None)
        };

        // Classify BSTR metadata inline and drop immediately; never store raw strings.
        let aria_role = unsafe { el.CurrentAriaRole() }
            .ok()
            .map(|b| classify_aria_role(&b.to_string()))
            .unwrap_or_default();
        let aria = unsafe { el.CurrentAriaProperties() }
            .ok()
            .map(|b| parse_aria_properties(&b.to_string()))
            .unwrap_or_default();
        let cls = unsafe { el.CurrentClassName() }
            .ok()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let fw = unsafe { el.CurrentFrameworkId() }
            .ok()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let looks_password = class_looks_password(&cls);
        let chromium_hint = is_chromium_host_hint(&cls, &fw);

        ElementNode {
            control,
            pid,
            is_password,
            is_enabled,
            has_keyboard_focus,
            is_keyboard_focusable,
            is_value_pattern,
            value_is_read_only,
            is_text_pattern,
            is_text_edit_pattern,
            caret_active,
            caret_is_read_only,
            legacy_state,
            aria_role,
            aria,
            class_looks_password: looks_password,
            chromium_host_hint: chromium_hint,
        }
    }

    fn create_automation() -> Option<IUIAutomation> {
        if let Ok(uia2) = unsafe {
            CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        } {
            let _ = unsafe { uia2.SetAutoSetFocus(false) };
            let _ = unsafe { uia2.SetConnectionTimeout(UIA_COM_TIMEOUT_MS) };
            let _ = unsafe { uia2.SetTransactionTimeout(UIA_COM_TIMEOUT_MS) };
            let uia: IUIAutomation = uia2.into();
            return Some(uia);
        }
        unsafe { CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .ok()
    }

    fn probe_uia_sync(win32: Win32FocusMeta, deadline: Instant) -> Option<FocusSnapshot> {
        let _com = ComGuard::init_mta()?;
        let uia = create_automation()?;
        let focused_el = unsafe { uia.GetFocusedElement() }.ok()?;
        let focused = read_node(&focused_el, true);

        let desktop = unsafe { GetDesktopWindow() };
        let mut uia_root_hwnd = unsafe { focused_el.CurrentNativeWindowHandle() }
            .ok()
            .filter(|h| !h.0.is_null() && *h != desktop)
            .and_then(root_hwnd);

        let mut ancestors = Vec::with_capacity(MAX_SECURITY_ANCESTORS);
        if let Ok(walker) = unsafe { uia.ControlViewWalker() } {
            walk_ancestors(
                &walker,
                focused_el.clone(),
                desktop,
                deadline,
                &mut ancestors,
                &mut uia_root_hwnd,
            );
        }
        // Two editors in one Electron window can share a Win32 focus handle.
        // Recheck the UIA identity after collecting the slower metadata.
        let current = unsafe { uia.GetFocusedElement() }.ok()?;
        if !unsafe { uia.CompareElements(&focused_el, &current) }
            .ok()?
            .as_bool()
        {
            return None;
        }

        Some(FocusSnapshot {
            focused,
            ancestors,
            uia_root_hwnd,
            win32,
        })
    }

    fn walk_ancestors(
        walker: &IUIAutomationTreeWalker,
        start: IUIAutomationElement,
        desktop: HWND,
        deadline: Instant,
        ancestors: &mut Vec<ElementNode>,
        uia_root_hwnd: &mut Option<isize>,
    ) {
        let mut current = start;
        for hop in 0..MAX_HWND_WALK_HOPS {
            if Instant::now() >= deadline {
                break;
            }
            if hop >= MAX_SECURITY_ANCESTORS && uia_root_hwnd.is_some() {
                break;
            }
            let Ok(parent) = (unsafe { walker.GetParentElement(&current) }) else {
                break;
            };
            let native = unsafe { parent.CurrentNativeWindowHandle() }.ok();
            if native == Some(desktop) {
                break;
            }
            if uia_root_hwnd.is_none() {
                if let Some(h) = native.filter(|h| !h.0.is_null()) {
                    *uia_root_hwnd = root_hwnd(h);
                }
            }
            if hop < MAX_SECURITY_ANCESTORS {
                ancestors.push(read_node(&parent, false));
            }
            current = parent;
        }
    }

    /// Runs the UIA focus probe on a dedicated MTA thread with a strict wall-clock cap
    /// so an unresponsive external COM provider can never freeze Pulse.
    pub fn probe_uia_bounded(win32: Win32FocusMeta) -> Option<FocusSnapshot> {
        let (tx, rx) = mpsc::channel();
        let deadline = Instant::now() + UIA_WALL_TIMEOUT;
        let spawned = std::thread::Builder::new()
            .name("pulse-voice-uia".into())
            .spawn(move || {
                let snap = probe_uia_sync(win32, deadline);
                let _ = tx.send(snap);
            });
        if spawned.is_err() {
            return None;
        }
        rx.recv_timeout(UIA_WALL_TIMEOUT).ok().flatten()
    }
}

// ---------------------------------------------------------------------------------------
// Synthetic unit tests (zero GUI, mic, clipboard, or SendInput interaction)
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    const OWN_PID: u32 = 100;
    const TARGET: WinInfo = WinInfo {
        hwnd: 0x1000,
        pid: 200,
    };
    const OTHER_APP: WinInfo = WinInfo {
        hwnd: 0x2000,
        pid: 300,
    };
    const SECOND_WIN_SAME_PID: WinInfo = WinInfo {
        hwnd: 0x1001,
        pid: 200,
    };

    fn base_win32(root: isize, focus: isize) -> Win32FocusMeta {
        Win32FocusMeta {
            in_menu_or_move_size: false,
            focus_hwnd: focus,
            focus_root_hwnd: Some(root),
            is_win32_edit_class: false,
            win32_enabled: Some(true),
            win32_password_style: false,
            win32_readonly_style: false,
        }
    }

    fn base_node(control: ControlKind) -> ElementNode {
        ElementNode {
            control,
            pid: Some(TARGET.pid),
            is_password: Some(false),
            is_enabled: Some(true),
            has_keyboard_focus: Some(true),
            is_keyboard_focusable: Some(true),
            ..Default::default()
        }
    }

    fn electron_contenteditable_snapshot() -> FocusSnapshot {
        let mut focused = base_node(ControlKind::Edit);
        focused.is_value_pattern = true;
        focused.value_is_read_only = Some(false);
        focused.is_text_pattern = true;
        focused.is_text_edit_pattern = true;
        focused.caret_active = Some(true);
        focused.caret_is_read_only = Some(false);
        focused.aria_role = AriaRoleKind::Textbox;
        focused.aria = AriaFlags {
            readonly: Some(false),
            disabled: Some(false),
            multiline: Some(true),
        };
        focused.chromium_host_hint = true;
        FocusSnapshot {
            focused,
            ancestors: vec![base_node(ControlKind::Document)],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        }
    }

    #[test]
    fn parses_aria_properties_without_retaining_values() {
        let f = parse_aria_properties(
            "multiline=true;readonly=false;placeholder=secret text;disabled=false",
        );
        assert_eq!(
            f,
            AriaFlags {
                readonly: Some(false),
                disabled: Some(false),
                multiline: Some(true)
            }
        );

        let ro = parse_aria_properties("aria-readonly=TRUE; aria-disabled = False ; invalid");
        assert_eq!(
            ro,
            AriaFlags {
                readonly: Some(true),
                disabled: Some(false),
                multiline: None
            }
        );

        assert_eq!(classify_aria_role("textbox"), AriaRoleKind::Textbox);
        assert_eq!(classify_aria_role("searchbox"), AriaRoleKind::Searchbox);
        assert_eq!(classify_aria_role("combobox"), AriaRoleKind::Combobox);
        assert_eq!(classify_aria_role("button"), AriaRoleKind::NonEditable);
        assert_eq!(classify_aria_role("password"), AriaRoleKind::Password);
        assert!(class_looks_password("PasswordBox"));
        assert!(!class_looks_password("RichEditD2DPT"));
        assert!(class_is_win32_edit("Edit"));
        assert!(class_is_win32_edit("RichEditD2DPT"));
        assert!(class_is_win32_edit("RICHEDIT50W"));
        assert!(!class_is_win32_edit("Chrome_RenderWidgetHostHWND"));
        assert!(is_chromium_host_hint("Chrome_RenderWidgetHostHWND", ""));
        assert!(is_chromium_host_hint("Intermediate D3D Window", ""));
        assert!(is_chromium_host_hint("", "Chrome"));
        assert!(is_chromium_host_hint("", "Electron"));
        assert!(!is_chromium_host_hint("Edit", "Win32"));
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_EDIT),
            ControlKind::Edit
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_DOCUMENT),
            ControlKind::Document
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_COMBOBOX),
            ControlKind::ComboBox
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_TEXT),
            ControlKind::Text
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_GROUP),
            ControlKind::Group
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_CUSTOM),
            ControlKind::Custom
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_PANE),
            ControlKind::Pane
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_BUTTON),
            ControlKind::NonEditable
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_HYPERLINK),
            ControlKind::NonEditable
        );
        assert_eq!(
            ControlKind::from_uia_id(UIA_CONTROL_LISTITEM),
            ControlKind::NonEditable
        );
        assert_eq!(ControlKind::from_uia_id(99999), ControlKind::Other(99999));
    }

    #[test]
    fn accepts_t3_desktop_electron_contenteditable_variants() {
        // 1. Standard T3 Desktop / Lexical / TipTap composer (Edit + textbox + TextEditPattern).
        let snap = electron_contenteditable_snapshot();
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &snap),
            EditableVerdict::Editable
        );

        // 2. Bare <div contenteditable="true"> exposed as Group/Custom with TextEditPattern.
        let mut bare = FocusSnapshot {
            focused: ElementNode {
                is_text_edit_pattern: true,
                is_text_pattern: true,
                chromium_host_hint: true,
                ..base_node(ControlKind::Group)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &bare),
            EditableVerdict::Editable
        );

        // 3. Focused child Text/Group node inside a contenteditable Edit ancestor.
        bare.focused.control = ControlKind::Text;
        bare.focused.is_text_edit_pattern = false;
        bare.ancestors = vec![ElementNode {
            is_text_edit_pattern: true,
            value_is_read_only: Some(false),
            ..base_node(ControlKind::Edit)
        }];
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &bare),
            EditableVerdict::Editable
        );

        // 4. Deep React DOM (>48 hops) where uia_root_hwnd is None, same PID + Win32 focus root matches.
        let mut deep = electron_contenteditable_snapshot();
        deep.uia_root_hwnd = None;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &deep),
            EditableVerdict::Editable
        );

        // 5. Editable Document (designMode="on" / Word / Windows 11 Notepad RichEditD2DPT).
        let doc = FocusSnapshot {
            focused: ElementNode {
                is_text_pattern: true,
                is_text_edit_pattern: true,
                caret_active: Some(true),
                caret_is_read_only: Some(false),
                ..base_node(ControlKind::Document)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &doc),
            EditableVerdict::Editable
        );
    }

    #[test]
    fn accepts_win32_edit_and_uwp_hosted_edit() {
        // Classic Win32 Edit (Notepad / Run dialog).
        let mut w32 = base_win32(TARGET.hwnd, 0x10B0);
        w32.is_win32_edit_class = true;
        let snap = FocusSnapshot {
            focused: ElementNode {
                is_value_pattern: true,
                value_is_read_only: Some(false),
                ..base_node(ControlKind::Edit)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: w32,
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &snap),
            EditableVerdict::Editable
        );

        // UWP ApplicationFrameHost: target PID is host (200), focused child UIA PID is hosted app (450),
        // but uia_root_hwnd matches TARGET.hwnd and PID != OWN_PID.
        let mut uwp = snap.clone();
        uwp.focused.pid = Some(450);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &uwp),
            EditableVerdict::Editable
        );
    }

    #[test]
    fn rejects_all_password_variants() {
        // UIA IsPassword = true
        let mut s = electron_contenteditable_snapshot();
        s.focused.is_password = Some(true);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Password)
        );

        // UIA IsPassword unknown (query failed) -> conservative reject
        let mut s = electron_contenteditable_snapshot();
        s.focused.is_password = None;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Uncertain)
        );

        // LegacyIAccessible STATE_SYSTEM_PROTECTED
        let mut s = electron_contenteditable_snapshot();
        s.focused.legacy_state = Some(STATE_PROTECTED);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Password)
        );

        // Password class name (WPF/WinUI PasswordBox)
        let mut s = electron_contenteditable_snapshot();
        s.focused.class_looks_password = true;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Password)
        );

        // Ancestor has IsPassword = true (inner edit inside PasswordBox wrapper)
        let mut s = electron_contenteditable_snapshot();
        let mut parent = base_node(ControlKind::Custom);
        parent.is_password = Some(true);
        s.ancestors = vec![parent];
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Password)
        );

        // Win32 ES_PASSWORD style
        let mut s = electron_contenteditable_snapshot();
        s.win32.win32_password_style = true;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Password)
        );
    }

    #[test]
    fn rejects_readonly_disabled_unfocused_and_non_editable_controls() {
        // Read-only ValuePattern
        let mut s = electron_contenteditable_snapshot();
        s.focused.value_is_read_only = Some(true);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::ReadOnly)
        );

        // Read-only caret attribute
        let mut s = electron_contenteditable_snapshot();
        s.focused.caret_is_read_only = Some(true);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::ReadOnly)
        );

        // aria-readonly=true
        let mut s = electron_contenteditable_snapshot();
        s.focused.aria.readonly = Some(true);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::ReadOnly)
        );

        // Legacy STATE_READONLY
        let mut s = electron_contenteditable_snapshot();
        s.focused.legacy_state = Some(STATE_READONLY);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::ReadOnly)
        );

        // Disabled element or ancestor
        let mut s = electron_contenteditable_snapshot();
        s.focused.is_enabled = Some(false);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::Disabled)
        );

        // Not keyboard-focused
        let mut s = electron_contenteditable_snapshot();
        s.focused.has_keyboard_focus = Some(false);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::NotFocused)
        );

        // Plain read-only web page Document (has TextPattern, no TextEditPattern, no writable caret)
        let web_page = FocusSnapshot {
            focused: ElementNode {
                is_text_pattern: true,
                is_text_edit_pattern: false,
                ..base_node(ControlKind::Document)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &web_page),
            EditableVerdict::Reject(RejectReason::NotTextInput)
        );

        // Button inside a contenteditable container must still be rejected!
        let mut btn = electron_contenteditable_snapshot();
        btn.focused.control = ControlKind::NonEditable;
        btn.ancestors = vec![electron_contenteditable_snapshot().focused];
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &btn),
            EditableVerdict::Reject(RejectReason::NotTextInput)
        );

        // Non-editable <select> ComboBox
        let select = FocusSnapshot {
            focused: ElementNode {
                is_value_pattern: true,
                value_is_read_only: Some(true),
                ..base_node(ControlKind::ComboBox)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &select),
            EditableVerdict::Reject(RejectReason::ReadOnly)
        );

        // Edit where ValuePattern exists but reading ValueIsReadOnly failed -> conservative Uncertain
        let uncertain_edit = FocusSnapshot {
            focused: ElementNode {
                is_value_pattern: true,
                value_is_read_only: None,
                is_text_edit_pattern: false,
                ..base_node(ControlKind::Edit)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &uncertain_edit),
            EditableVerdict::Reject(RejectReason::Uncertain)
        );
    }

    #[test]
    fn rejects_pulse_self_unrelated_apps_and_second_window() {
        // Focused element belongs to Pulse itself
        let mut s = electron_contenteditable_snapshot();
        s.focused.pid = Some(OWN_PID);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::OwnProcess)
        );

        // Focused element belongs to a second top-level window of the SAME browser/Electron PID
        let mut s = electron_contenteditable_snapshot();
        s.uia_root_hwnd = Some(SECOND_WIN_SAME_PID.hwnd);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::WrongWindow)
        );

        // Unrelated app PID and HWND
        let mut s = electron_contenteditable_snapshot();
        s.focused.pid = Some(OTHER_APP.pid);
        s.uia_root_hwnd = Some(OTHER_APP.hwnd);
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::WrongWindow)
        );

        // Virtual UIA element (uia_root_hwnd None) with different PID -> reject!
        let mut s = electron_contenteditable_snapshot();
        s.focused.pid = Some(OTHER_APP.pid);
        s.uia_root_hwnd = None;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::WrongWindow)
        );

        // Menu / move-size mode active
        let mut s = electron_contenteditable_snapshot();
        s.win32.in_menu_or_move_size = true;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &s),
            EditableVerdict::Reject(RejectReason::MenuOrMoveSize)
        );
    }

    struct FakeEnv {
        foregrounds: RefCell<VecDeque<Option<WinInfo>>>,
        keys: RefCell<VecDeque<bool>>,
        clip_seqs: RefCell<VecDeque<Option<u32>>>,
        win32s: RefCell<VecDeque<Win32FocusMeta>>,
        probes: RefCell<VecDeque<Option<FocusSnapshot>>>,
        target_alive: Cell<bool>,
        send_ok: Cell<bool>,
        pasted: Cell<usize>,
        probe_calls: Cell<usize>,
    }

    impl FakeEnv {
        fn happy() -> Self {
            Self {
                foregrounds: RefCell::new(VecDeque::from([Some(TARGET)])),
                keys: RefCell::new(VecDeque::from([false])),
                clip_seqs: RefCell::new(VecDeque::from([Some(42)])),
                win32s: RefCell::new(VecDeque::from([base_win32(TARGET.hwnd, 0x10A0)])),
                probes: RefCell::new(VecDeque::from([Some(electron_contenteditable_snapshot())])),
                target_alive: Cell::new(true),
                send_ok: Cell::new(true),
                pasted: Cell::new(0),
                probe_calls: Cell::new(0),
            }
        }

        fn next_or_last<T: Clone>(q: &RefCell<VecDeque<T>>) -> T {
            let mut b = q.borrow_mut();
            if b.len() > 1 {
                b.pop_front().unwrap()
            } else {
                b.front().unwrap().clone()
            }
        }
    }

    impl AutoPasteEnv for FakeEnv {
        fn own_pid(&self) -> u32 {
            OWN_PID
        }
        fn foreground(&self) -> Option<WinInfo> {
            Self::next_or_last(&self.foregrounds)
        }
        fn is_window(&self, _hwnd: isize) -> bool {
            self.target_alive.get()
        }
        fn keys_held(&self) -> bool {
            Self::next_or_last(&self.keys)
        }
        fn clipboard_seq(&self) -> Option<u32> {
            Self::next_or_last(&self.clip_seqs)
        }
        fn win32_focus(&self, _fg_hwnd: isize) -> Win32FocusMeta {
            Self::next_or_last(&self.win32s)
        }
        fn probe_uia(&self, _target: WinInfo, _win32: &Win32FocusMeta) -> Option<FocusSnapshot> {
            self.probe_calls.set(self.probe_calls.get() + 1);
            Self::next_or_last(&self.probes)
        }
        fn send_ctrl_v(&self) -> bool {
            self.pasted.set(self.pasted.get() + 1);
            self.send_ok.get()
        }
        fn sleep(&self, _d: Duration) {}
    }

    #[test]
    fn unavailable_clipboard_sequence_never_injects_keys() {
        let env = FakeEnv::happy();
        let result = execute_auto_paste(&env, Some(TARGET), None, Duration::from_millis(200));
        assert_eq!(
            result,
            EditableVerdict::Reject(RejectReason::ClipboardChanged)
        );
        assert_eq!(env.pasted.get(), 0);
    }

    #[test]
    fn auto_paste_succeeds_for_editable_electron_input() {
        let env = FakeEnv::happy();
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Editable);
        assert_eq!(env.pasted.get(), 1);
        assert_eq!(env.probe_calls.get(), 1);
    }

    #[test]
    fn auto_paste_retries_chromium_accessibility_warmup_then_pastes() {
        let env = FakeEnv::happy();
        let cold_pane = FocusSnapshot {
            focused: ElementNode {
                chromium_host_hint: true,
                ..base_node(ControlKind::Pane)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        *env.probes.borrow_mut() =
            VecDeque::from([Some(cold_pane), Some(electron_contenteditable_snapshot())]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Editable);
        assert_eq!(env.probe_calls.get(), 2);
        assert_eq!(env.pasted.get(), 1);
    }

    #[test]
    fn auto_paste_does_not_retry_password_or_readonly_in_chromium() {
        let env = FakeEnv::happy();
        let mut pw = electron_contenteditable_snapshot();
        pw.focused.is_password = Some(true);
        *env.probes.borrow_mut() =
            VecDeque::from([Some(pw), Some(electron_contenteditable_snapshot())]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::Password));
        assert_eq!(env.probe_calls.get(), 1);
        assert_eq!(env.pasted.get(), 0);
    }

    #[test]
    fn auto_paste_aborts_on_foreground_change_during_uia_detection() {
        let env = FakeEnv::happy();
        // Foreground is TARGET before modifier wait and before UIA, then switches to OTHER_APP
        // right before SendInput.
        *env.foregrounds.borrow_mut() =
            VecDeque::from([Some(TARGET), Some(TARGET), Some(OTHER_APP)]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::ForegroundChanged));
        assert_eq!(env.pasted.get(), 0);
    }

    #[test]
    fn auto_paste_aborts_on_focus_hwnd_change_during_uia_detection() {
        let env = FakeEnv::happy();
        *env.win32s.borrow_mut() = VecDeque::from([
            base_win32(TARGET.hwnd, 0x10A0),
            base_win32(TARGET.hwnd, 0x10FF),
        ]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::FocusChanged));
        assert_eq!(env.pasted.get(), 0);
    }

    #[test]
    fn auto_paste_aborts_on_clipboard_change_during_modifier_wait_or_uia() {
        // Clipboard mutated during UIA detection (before SendInput).
        let env = FakeEnv::happy();
        *env.clip_seqs.borrow_mut() = VecDeque::from([Some(42), Some(42), Some(43)]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::ClipboardChanged));
        assert_eq!(env.pasted.get(), 0);

        // Clipboard mutated while waiting for held modifiers to release.
        let env = FakeEnv::happy();
        *env.keys.borrow_mut() = VecDeque::from([true, false]);
        *env.clip_seqs.borrow_mut() = VecDeque::from([Some(42), Some(43)]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::ClipboardChanged));
        assert_eq!(env.probe_calls.get(), 0);
        assert_eq!(env.pasted.get(), 0);
    }

    #[test]
    fn auto_paste_aborts_if_modifiers_re_pressed_or_uia_probe_fails() {
        // Modifiers pressed again while UIA ran.
        let env = FakeEnv::happy();
        *env.keys.borrow_mut() = VecDeque::from([false, true]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::ModifiersHeld));
        assert_eq!(env.pasted.get(), 0);

        // UIA timed out / failed.
        let env = FakeEnv::happy();
        *env.probes.borrow_mut() = VecDeque::from([None]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::ProbeFailed));
        assert_eq!(env.pasted.get(), 0);

        // No remembered target.
        let env = FakeEnv::happy();
        let v = execute_auto_paste(&env, None, Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::NoTarget));
        assert_eq!(env.probe_calls.get(), 0);
        assert_eq!(env.pasted.get(), 0);

        // Foreground switches while waiting for modifiers -> bails before UIA probe.
        let env = FakeEnv::happy();
        *env.keys.borrow_mut() = VecDeque::from([true, false]);
        *env.foregrounds.borrow_mut() = VecDeque::from([Some(TARGET), Some(OTHER_APP)]);
        let v = execute_auto_paste(&env, Some(TARGET), Some(42), Duration::from_millis(200));
        assert_eq!(v, EditableVerdict::Reject(RejectReason::ForegroundChanged));
        assert_eq!(env.probe_calls.get(), 0);
        assert_eq!(env.pasted.get(), 0);
    }

    #[test]
    fn distinguishes_editable_combobox_and_readonly_contenteditable_ancestors() {
        // Editable combobox (e.g. search/omnibox with TextPattern + writable ValuePattern).
        let editable_combo = FocusSnapshot {
            focused: ElementNode {
                is_value_pattern: true,
                value_is_read_only: Some(false),
                is_text_pattern: true,
                aria_role: AriaRoleKind::Combobox,
                ..base_node(ControlKind::ComboBox)
            },
            ancestors: vec![],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &editable_combo),
            EditableVerdict::Editable
        );

        // Non-editable ComboBox (no TextPattern / TextEditPattern / caret, even if ValueIsReadOnly=false).
        let mut plain_dropdown = editable_combo;
        plain_dropdown.focused.is_text_pattern = false;
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &plain_dropdown),
            EditableVerdict::Reject(RejectReason::NotTextInput)
        );

        // Child Text inside a read-only ancestor must be rejected, even if an outer ancestor is Edit.
        let ro_parent = ElementNode {
            aria: AriaFlags {
                readonly: Some(true),
                ..Default::default()
            },
            ..base_node(ControlKind::Group)
        };
        let outer_edit = ElementNode {
            is_text_edit_pattern: true,
            value_is_read_only: Some(false),
            ..base_node(ControlKind::Edit)
        };
        let child_in_ro = FocusSnapshot {
            focused: base_node(ControlKind::Text),
            ancestors: vec![ro_parent, outer_edit],
            uia_root_hwnd: Some(TARGET.hwnd),
            win32: base_win32(TARGET.hwnd, 0x10A0),
        };
        assert_eq!(
            classify_focus(TARGET, OWN_PID, &child_in_ro),
            EditableVerdict::Reject(RejectReason::ReadOnly)
        );
    }
}
