use std::cell::RefCell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dictator_protocol::HotkeyKind;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
    VK_CAPITAL, VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW,
    SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP,
    WM_KEYDOWN, WM_KEYUP, WM_MOUSEMOVE, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};

pub const HOLD_THRESHOLD: Duration = Duration::from_millis(250);
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(300);
pub const ALTGR_WINDOW: Duration = Duration::from_millis(30);
pub const INJECTED_MAGIC: usize = 0xD1C7_A705;
const WM_APP_SET_HOTKEY: u32 = WM_APP + 1;
const XBUTTON1: u16 = 1;
const XBUTTON2: u16 = 2;

/// Clock-injected inputs to [`HotkeyStateMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyInput {
    TriggerDown { now: Instant, mod_held: bool },
    TriggerUp { now: Instant },
    LCtrlDown { now: Instant, extended: bool },
    LCtrlUp { now: Instant, extended: bool },
    EscapeDown { now: Instant },
    OtherKeyDown {
        now: Instant,
        vk: u32,
        scan: u32,
        extended: bool,
    },
    Tick { now: Instant },
}

/// Low-level hook return decision for a keyboard or mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    Swallow,
    PassThrough,
    InjectComboAndSwallow {
        trigger_kind: HotkeyKind,
        release_altgr_lctrl: bool,
        vk: u32,
        scan: u32,
        extended: bool,
    },
}

/// High-level dictation actions emitted by [`HotkeyStateMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    StartHold,
    ConfirmHold,
    PromoteToLocked,
    Finish,
    Cancel { silent: bool },
    ReleaseAltGrLCtrl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    PressedPending {
        pressed_at: Instant,
        saw_altgr_lctrl: bool,
    },
    Holding {
        saw_altgr_lctrl: bool,
    },
    TapWaitSecond {
        released_at: Instant,
    },
    LockedHeld {
        saw_altgr_lctrl: bool,
    },
    Locked,
    LockedStopping {
        saw_altgr_lctrl: bool,
    },
    SuppressTriggerUp {
        saw_altgr_lctrl: bool,
    },
    ComboPassthrough,
}

/// Pure, clock-injected state machine for hold, double-tap lock, Esc cancel,
/// combo passthrough, and AltGr guarding across all [`HotkeyKind`] variants.
#[derive(Debug)]
pub struct HotkeyStateMachine {
    kind: HotkeyKind,
    state: State,
    last_non_ext_lctrl_down: Option<Instant>,
}

impl Default for HotkeyStateMachine {
    fn default() -> Self {
        Self::new(HotkeyKind::RightAlt)
    }
}

impl HotkeyStateMachine {
    pub fn new(kind: HotkeyKind) -> Self {
        Self {
            kind,
            state: State::Idle,
            last_non_ext_lctrl_down: None,
        }
    }

    pub fn kind(&self) -> HotkeyKind {
        self.kind
    }

    pub fn set_kind(&mut self, kind: HotkeyKind) {
        self.kind = kind;
        self.reset();
    }

    pub fn is_locked(&self) -> bool {
        matches!(
            self.state,
            State::Locked | State::LockedHeld { .. } | State::LockedStopping { .. }
        )
    }

    /// Resets an active dictation state (e.g. if cancelled from the HUD) back to `Idle`.
    pub fn reset(&mut self) {
        self.state = State::Idle;
        self.last_non_ext_lctrl_down = None;
    }

    fn is_altgr_lctrl_recent(&self, now: Instant) -> bool {
        self.kind == HotkeyKind::RightAlt
            && self
                .last_non_ext_lctrl_down
                .is_some_and(|t| now.saturating_duration_since(t) <= ALTGR_WINDOW)
    }

    fn current_saw_altgr(&self) -> bool {
        if self.kind != HotkeyKind::RightAlt {
            return false;
        }
        match self.state {
            State::PressedPending {
                saw_altgr_lctrl, ..
            }
            | State::Holding { saw_altgr_lctrl }
            | State::LockedHeld { saw_altgr_lctrl }
            | State::LockedStopping { saw_altgr_lctrl }
            | State::SuppressTriggerUp { saw_altgr_lctrl } => saw_altgr_lctrl,
            _ => false,
        }
    }

    fn handle_altgr_repeat(
        &mut self,
        now: Instant,
        saw_altgr: &mut bool,
        actions: &mut Vec<HotkeyAction>,
    ) {
        if self.kind != HotkeyKind::RightAlt {
            return;
        }
        let altgr = *saw_altgr || self.is_altgr_lctrl_recent(now);
        self.last_non_ext_lctrl_down = None;
        if altgr {
            *saw_altgr = true;
            actions.push(HotkeyAction::ReleaseAltGrLCtrl);
        }
    }

    fn supports_combo_replay(&self) -> bool {
        matches!(self.kind, HotkeyKind::RightAlt | HotkeyKind::RightCtrl)
    }

    pub fn handle(&mut self, input: HotkeyInput) -> (HookDecision, Vec<HotkeyAction>) {
        // Track synthetic AltGr LCtrl only when RightAlt is active.
        match input {
            HotkeyInput::LCtrlDown { now, extended } => {
                if self.kind == HotkeyKind::RightAlt && !extended {
                    self.last_non_ext_lctrl_down = Some(now);
                    if self.current_saw_altgr() {
                        return (HookDecision::Swallow, Vec::new());
                    }
                }
                return (HookDecision::PassThrough, Vec::new());
            }
            HotkeyInput::LCtrlUp { extended, .. } => {
                if self.kind == HotkeyKind::RightAlt && !extended {
                    self.last_non_ext_lctrl_down = None;
                }
                return (HookDecision::PassThrough, Vec::new());
            }
            _ => {}
        }

        match self.state {
            State::Idle => match input {
                HotkeyInput::TriggerDown { now, mod_held } => {
                    if self.kind == HotkeyKind::CapsLock && mod_held {
                        self.state = State::ComboPassthrough;
                        return (HookDecision::PassThrough, Vec::new());
                    }
                    let altgr = self.is_altgr_lctrl_recent(now);
                    self.last_non_ext_lctrl_down = None;
                    self.state = State::PressedPending {
                        pressed_at: now,
                        saw_altgr_lctrl: altgr,
                    };
                    let mut actions = vec![HotkeyAction::StartHold];
                    if altgr {
                        actions.push(HotkeyAction::ReleaseAltGrLCtrl);
                    }
                    (HookDecision::Swallow, actions)
                }
                _ => (HookDecision::PassThrough, Vec::new()),
            },

            State::PressedPending {
                pressed_at,
                mut saw_altgr_lctrl,
            } => match input {
                HotkeyInput::TriggerDown { now, .. } => {
                    let mut actions = Vec::new();
                    self.handle_altgr_repeat(now, &mut saw_altgr_lctrl, &mut actions);
                    if now.saturating_duration_since(pressed_at) >= HOLD_THRESHOLD {
                        self.state = State::Holding { saw_altgr_lctrl };
                        actions.push(HotkeyAction::ConfirmHold);
                    } else {
                        self.state = State::PressedPending {
                            pressed_at,
                            saw_altgr_lctrl,
                        };
                    }
                    (HookDecision::Swallow, actions)
                }
                HotkeyInput::Tick { now } => {
                    if now.saturating_duration_since(pressed_at) >= HOLD_THRESHOLD {
                        self.state = State::Holding { saw_altgr_lctrl };
                        (HookDecision::PassThrough, vec![HotkeyAction::ConfirmHold])
                    } else {
                        (HookDecision::PassThrough, Vec::new())
                    }
                }
                HotkeyInput::TriggerUp { now } => {
                    if now.saturating_duration_since(pressed_at) >= HOLD_THRESHOLD {
                        self.state = State::Idle;
                        (HookDecision::Swallow, vec![HotkeyAction::Finish])
                    } else {
                        self.state = State::TapWaitSecond { released_at: now };
                        (HookDecision::Swallow, Vec::new())
                    }
                }
                HotkeyInput::EscapeDown { .. } => {
                    self.state = State::SuppressTriggerUp { saw_altgr_lctrl };
                    (
                        HookDecision::Swallow,
                        vec![HotkeyAction::Cancel { silent: false }],
                    )
                }
                HotkeyInput::OtherKeyDown {
                    vk, scan, extended, ..
                } => {
                    if self.supports_combo_replay() {
                        self.state = State::ComboPassthrough;
                        (
                            HookDecision::InjectComboAndSwallow {
                                trigger_kind: self.kind,
                                release_altgr_lctrl: saw_altgr_lctrl,
                                vk,
                                scan,
                                extended,
                            },
                            vec![HotkeyAction::Cancel { silent: true }],
                        )
                    } else {
                        (HookDecision::PassThrough, Vec::new())
                    }
                }
                HotkeyInput::LCtrlDown { .. } | HotkeyInput::LCtrlUp { .. } => {
                    (HookDecision::PassThrough, Vec::new())
                }
            },

            State::Holding {
                mut saw_altgr_lctrl,
            } => match input {
                HotkeyInput::TriggerDown { now, .. } => {
                    let mut actions = Vec::new();
                    self.handle_altgr_repeat(now, &mut saw_altgr_lctrl, &mut actions);
                    self.state = State::Holding { saw_altgr_lctrl };
                    (HookDecision::Swallow, actions)
                }
                HotkeyInput::TriggerUp { .. } => {
                    self.state = State::Idle;
                    (HookDecision::Swallow, vec![HotkeyAction::Finish])
                }
                HotkeyInput::EscapeDown { .. } => {
                    self.state = State::SuppressTriggerUp { saw_altgr_lctrl };
                    (
                        HookDecision::Swallow,
                        vec![HotkeyAction::Cancel { silent: false }],
                    )
                }
                HotkeyInput::OtherKeyDown {
                    vk, scan, extended, ..
                } => {
                    if self.supports_combo_replay() {
                        self.state = State::ComboPassthrough;
                        (
                            HookDecision::InjectComboAndSwallow {
                                trigger_kind: self.kind,
                                release_altgr_lctrl: saw_altgr_lctrl,
                                vk,
                                scan,
                                extended,
                            },
                            vec![HotkeyAction::Cancel { silent: true }],
                        )
                    } else {
                        (HookDecision::PassThrough, Vec::new())
                    }
                }
                HotkeyInput::Tick { .. }
                | HotkeyInput::LCtrlDown { .. }
                | HotkeyInput::LCtrlUp { .. } => (HookDecision::PassThrough, Vec::new()),
            },

            State::TapWaitSecond { released_at } => match input {
                HotkeyInput::TriggerDown { now, mod_held } => {
                    if self.kind == HotkeyKind::CapsLock && mod_held {
                        self.state = State::ComboPassthrough;
                        return (
                            HookDecision::PassThrough,
                            vec![HotkeyAction::Cancel { silent: true }],
                        );
                    }
                    let altgr = self.is_altgr_lctrl_recent(now);
                    self.last_non_ext_lctrl_down = None;
                    if now.saturating_duration_since(released_at) <= DOUBLE_TAP_WINDOW {
                        self.state = State::LockedHeld {
                            saw_altgr_lctrl: altgr,
                        };
                        let mut actions = vec![HotkeyAction::PromoteToLocked];
                        if altgr {
                            actions.push(HotkeyAction::ReleaseAltGrLCtrl);
                        }
                        (HookDecision::Swallow, actions)
                    } else {
                        // Window already elapsed before Tick fired: cancel prior tap and start new hold.
                        self.state = State::PressedPending {
                            pressed_at: now,
                            saw_altgr_lctrl: altgr,
                        };
                        let mut actions =
                            vec![HotkeyAction::Cancel { silent: true }, HotkeyAction::StartHold];
                        if altgr {
                            actions.push(HotkeyAction::ReleaseAltGrLCtrl);
                        }
                        (HookDecision::Swallow, actions)
                    }
                }
                HotkeyInput::Tick { now } => {
                    if now.saturating_duration_since(released_at) >= DOUBLE_TAP_WINDOW {
                        self.state = State::Idle;
                        (
                            HookDecision::PassThrough,
                            vec![HotkeyAction::Cancel { silent: true }],
                        )
                    } else {
                        (HookDecision::PassThrough, Vec::new())
                    }
                }
                HotkeyInput::EscapeDown { .. } => {
                    self.state = State::Idle;
                    (
                        HookDecision::Swallow,
                        vec![HotkeyAction::Cancel { silent: false }],
                    )
                }
                HotkeyInput::OtherKeyDown { .. } => {
                    self.state = State::Idle;
                    (
                        HookDecision::PassThrough,
                        vec![HotkeyAction::Cancel { silent: true }],
                    )
                }
                HotkeyInput::TriggerUp { .. }
                | HotkeyInput::LCtrlDown { .. }
                | HotkeyInput::LCtrlUp { .. } => (HookDecision::PassThrough, Vec::new()),
            },

            State::LockedHeld {
                mut saw_altgr_lctrl,
            } => match input {
                HotkeyInput::TriggerDown { now, .. } => {
                    let mut actions = Vec::new();
                    self.handle_altgr_repeat(now, &mut saw_altgr_lctrl, &mut actions);
                    self.state = State::LockedHeld { saw_altgr_lctrl };
                    (HookDecision::Swallow, actions)
                }
                HotkeyInput::TriggerUp { .. } => {
                    self.state = State::Locked;
                    (HookDecision::Swallow, Vec::new())
                }
                HotkeyInput::EscapeDown { .. } => {
                    self.state = State::SuppressTriggerUp { saw_altgr_lctrl };
                    (
                        HookDecision::Swallow,
                        vec![HotkeyAction::Cancel { silent: false }],
                    )
                }
                _ => (HookDecision::PassThrough, Vec::new()),
            },

            State::Locked => match input {
                HotkeyInput::TriggerDown { now, .. } => {
                    let altgr = self.is_altgr_lctrl_recent(now);
                    self.last_non_ext_lctrl_down = None;
                    self.state = State::LockedStopping {
                        saw_altgr_lctrl: altgr,
                    };
                    let mut actions = Vec::new();
                    if altgr {
                        actions.push(HotkeyAction::ReleaseAltGrLCtrl);
                    }
                    (HookDecision::Swallow, actions)
                }
                HotkeyInput::EscapeDown { .. } => {
                    self.state = State::Idle;
                    (
                        HookDecision::Swallow,
                        vec![HotkeyAction::Cancel { silent: false }],
                    )
                }
                _ => (HookDecision::PassThrough, Vec::new()),
            },

            State::LockedStopping {
                mut saw_altgr_lctrl,
            } => match input {
                HotkeyInput::TriggerDown { now, .. } => {
                    let mut actions = Vec::new();
                    self.handle_altgr_repeat(now, &mut saw_altgr_lctrl, &mut actions);
                    self.state = State::LockedStopping { saw_altgr_lctrl };
                    (HookDecision::Swallow, actions)
                }
                HotkeyInput::TriggerUp { .. } => {
                    self.state = State::Idle;
                    (HookDecision::Swallow, vec![HotkeyAction::Finish])
                }
                HotkeyInput::EscapeDown { .. } => {
                    self.state = State::SuppressTriggerUp { saw_altgr_lctrl };
                    (
                        HookDecision::Swallow,
                        vec![HotkeyAction::Cancel { silent: false }],
                    )
                }
                _ => (HookDecision::PassThrough, Vec::new()),
            },

            State::SuppressTriggerUp {
                mut saw_altgr_lctrl,
            } => match input {
                HotkeyInput::TriggerDown { now, .. } => {
                    let mut actions = Vec::new();
                    self.handle_altgr_repeat(now, &mut saw_altgr_lctrl, &mut actions);
                    self.state = State::SuppressTriggerUp { saw_altgr_lctrl };
                    (HookDecision::Swallow, actions)
                }
                HotkeyInput::TriggerUp { .. } => {
                    self.state = State::Idle;
                    (HookDecision::Swallow, Vec::new())
                }
                _ => (HookDecision::PassThrough, Vec::new()),
            },

            State::ComboPassthrough => match input {
                HotkeyInput::TriggerUp { .. } => {
                    self.state = State::Idle;
                    (HookDecision::PassThrough, Vec::new())
                }
                _ => (HookDecision::PassThrough, Vec::new()),
            },
        }
    }
}

fn make_key_input(vk: u16, scan: u16, extended: bool, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_MAGIC,
            },
        },
    }
}

/// Injects a tagged `VK_LCONTROL` key-up event so AltGr synthetic Ctrl never sticks.
pub fn send_release_altgr_lctrl() {
    let scan = unsafe { MapVirtualKeyW(u32::from(VK_LCONTROL.0), MAPVK_VK_TO_VSC) } as u16;
    let input = make_key_input(VK_LCONTROL.0, scan, false, true);
    unsafe {
        SendInput(&[input], size_of::<INPUT>() as i32);
    }
}

fn send_combo_passthrough(
    trigger_kind: HotkeyKind,
    release_altgr_lctrl: bool,
    vk: u32,
    scan: u32,
    extended: bool,
) {
    let mut inputs = Vec::with_capacity(3);
    match trigger_kind {
        HotkeyKind::RightAlt => {
            if release_altgr_lctrl {
                let lctrl_scan =
                    unsafe { MapVirtualKeyW(u32::from(VK_LCONTROL.0), MAPVK_VK_TO_VSC) } as u16;
                inputs.push(make_key_input(VK_LCONTROL.0, lctrl_scan, false, false));
            }
            let rmenu_scan =
                unsafe { MapVirtualKeyW(u32::from(VK_RMENU.0), MAPVK_VK_TO_VSC) } as u16;
            inputs.push(make_key_input(VK_RMENU.0, rmenu_scan, true, false));
        }
        HotkeyKind::RightCtrl => {
            let rctrl_scan =
                unsafe { MapVirtualKeyW(u32::from(VK_RCONTROL.0), MAPVK_VK_TO_VSC) } as u16;
            inputs.push(make_key_input(VK_RCONTROL.0, rctrl_scan, true, false));
        }
        HotkeyKind::CapsLock | HotkeyKind::MouseX1 | HotkeyKind::MouseX2 => return,
    }
    inputs.push(make_key_input(vk as u16, scan as u16, extended, false));
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

fn any_modifier_held() -> bool {
    unsafe {
        [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
            .iter()
            .any(|vk| (GetAsyncKeyState(i32::from(vk.0)) as u16 & 0x8000) != 0)
    }
}

struct HookContext {
    machine: HotkeyStateMachine,
    action_tx: Sender<HotkeyAction>,
    reset_requested: Arc<AtomicBool>,
}

thread_local! {
    static HOOK_CTX: RefCell<Option<HookContext>> = const { RefCell::new(None) };
}

fn dispatch_actions(tx: &Sender<HotkeyAction>, actions: Vec<HotkeyAction>) {
    for action in actions {
        match action {
            HotkeyAction::ReleaseAltGrLCtrl => {
                send_release_altgr_lctrl();
            }
            other => {
                let _ = tx.send(other);
            }
        }
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }

    let kbd = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    if kbd.dwExtraInfo == INJECTED_MAGIC {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }

    let msg = wparam.0 as u32;
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
    if !is_down && !is_up {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }

    let extended = (kbd.flags.0 & LLKHF_EXTENDED.0) != 0;
    let now = Instant::now();
    let vk = kbd.vkCode;
    let scan = kbd.scanCode;

    let decision = HOOK_CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return HookDecision::PassThrough;
        };
        if ctx.reset_requested.swap(false, Ordering::AcqRel) {
            ctx.machine.reset();
        }
        let kind = ctx.machine.kind();
        let input = match kind {
            HotkeyKind::RightAlt if vk == u32::from(VK_RMENU.0) => {
                if is_down {
                    Some(HotkeyInput::TriggerDown {
                        now,
                        mod_held: false,
                    })
                } else {
                    Some(HotkeyInput::TriggerUp { now })
                }
            }
            HotkeyKind::RightAlt if vk == u32::from(VK_LCONTROL.0) => {
                if is_down {
                    Some(HotkeyInput::LCtrlDown { now, extended })
                } else {
                    Some(HotkeyInput::LCtrlUp { now, extended })
                }
            }
            HotkeyKind::RightCtrl if vk == u32::from(VK_RCONTROL.0) => {
                if is_down {
                    Some(HotkeyInput::TriggerDown {
                        now,
                        mod_held: false,
                    })
                } else {
                    Some(HotkeyInput::TriggerUp { now })
                }
            }
            HotkeyKind::CapsLock if vk == u32::from(VK_CAPITAL.0) => {
                if is_down {
                    Some(HotkeyInput::TriggerDown {
                        now,
                        mod_held: any_modifier_held(),
                    })
                } else {
                    Some(HotkeyInput::TriggerUp { now })
                }
            }
            _ if vk == u32::from(VK_ESCAPE.0) && is_down => Some(HotkeyInput::EscapeDown { now }),
            _ if is_down => Some(HotkeyInput::OtherKeyDown {
                now,
                vk,
                scan,
                extended,
            }),
            _ => None,
        };

        let Some(input) = input else {
            return HookDecision::PassThrough;
        };

        let (decision, actions) = ctx.machine.handle(input);
        dispatch_actions(&ctx.action_tx, actions);
        decision
    });

    match decision {
        HookDecision::PassThrough => CallNextHookEx(HHOOK::default(), code, wparam, lparam),
        HookDecision::Swallow => LRESULT(1),
        HookDecision::InjectComboAndSwallow {
            trigger_kind,
            release_altgr_lctrl,
            vk,
            scan,
            extended,
        } => {
            send_combo_passthrough(trigger_kind, release_altgr_lctrl, vk, scan, extended);
            LRESULT(1)
        }
    }
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }

    let msg = wparam.0 as u32;
    // Fast-path: never touch TLS or Instant::now() on mouse movement or unrelated buttons.
    if msg == WM_MOUSEMOVE || (msg != WM_XBUTTONDOWN && msg != WM_XBUTTONUP) {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }

    let msll = &*(lparam.0 as *const MSLLHOOKSTRUCT);
    if msll.dwExtraInfo == INJECTED_MAGIC {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }

    let xbutton = ((msll.mouseData >> 16) & 0xFFFF) as u16;
    let is_down = msg == WM_XBUTTONDOWN;
    let now = Instant::now();

    let decision = HOOK_CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return HookDecision::PassThrough;
        };
        if ctx.reset_requested.swap(false, Ordering::AcqRel) {
            ctx.machine.reset();
        }
        let target_xbutton = match ctx.machine.kind() {
            HotkeyKind::MouseX1 => XBUTTON1,
            HotkeyKind::MouseX2 => XBUTTON2,
            _ => return HookDecision::PassThrough,
        };
        if xbutton != target_xbutton {
            return HookDecision::PassThrough;
        }
        let input = if is_down {
            HotkeyInput::TriggerDown {
                now,
                mod_held: false,
            }
        } else {
            HotkeyInput::TriggerUp { now }
        };
        let (decision, actions) = ctx.machine.handle(input);
        dispatch_actions(&ctx.action_tx, actions);
        decision
    });

    match decision {
        HookDecision::Swallow => LRESULT(1),
        _ => CallNextHookEx(HHOOK::default(), code, wparam, lparam),
    }
}

fn kind_to_usize(kind: HotkeyKind) -> usize {
    match kind {
        HotkeyKind::RightAlt => 0,
        HotkeyKind::RightCtrl => 1,
        HotkeyKind::CapsLock => 2,
        HotkeyKind::MouseX1 => 3,
        HotkeyKind::MouseX2 => 4,
    }
}

fn kind_from_usize(raw: usize) -> Option<HotkeyKind> {
    match raw {
        0 => Some(HotkeyKind::RightAlt),
        1 => Some(HotkeyKind::RightCtrl),
        2 => Some(HotkeyKind::CapsLock),
        3 => Some(HotkeyKind::MouseX1),
        4 => Some(HotkeyKind::MouseX2),
        _ => None,
    }
}

/// Dedicated Win32 `WH_KEYBOARD_LL` + dynamic `WH_MOUSE_LL` service running its own `GetMessageW` loop.
pub struct HotkeyService {
    thread_id: Arc<AtomicU32>,
    reset_requested: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl HotkeyService {
    pub fn start(initial_kind: HotkeyKind, action_tx: Sender<HotkeyAction>) -> Result<Self, String> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let reset_requested = Arc::new(AtomicBool::new(false));
        let thread_id_for_worker = Arc::clone(&thread_id);
        let reset_for_worker = Arc::clone(&reset_requested);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let worker = thread::Builder::new()
            .name("dictator-hotkey".to_string())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                thread_id_for_worker.store(tid, Ordering::Release);

                // Ensure this thread's Win32 message queue exists before returning from start().
                let mut init_msg = MSG::default();
                let _ = PeekMessageW(&mut init_msg, None, 0, 0, PM_NOREMOVE);

                HOOK_CTX.with(|cell| {
                    *cell.borrow_mut() = Some(HookContext {
                        machine: HotkeyStateMachine::new(initial_kind),
                        action_tx,
                        reset_requested: reset_for_worker,
                    });
                });

                let hmod = GetModuleHandleW(None)
                    .map(HINSTANCE::from)
                    .unwrap_or_default();
                let kbd_hook =
                    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hmod, 0) {
                        Ok(h) => h,
                        Err(e) => {
                            HOOK_CTX.with(|cell| {
                                *cell.borrow_mut() = None;
                            });
                            let _ = init_tx.send(Err(format!("SetWindowsHookExW failed: {e}")));
                            return;
                        }
                    };

                let mut mouse_hook: Option<HHOOK> = if initial_kind.is_mouse() {
                    match SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), hmod, 0) {
                        Ok(h) => Some(h),
                        Err(e) => {
                            let _ = UnhookWindowsHookEx(kbd_hook);
                            HOOK_CTX.with(|cell| {
                                *cell.borrow_mut() = None;
                            });
                            let _ = init_tx.send(Err(format!(
                                "SetWindowsHookExW(WH_MOUSE_LL) failed: {e}"
                            )));
                            return;
                        }
                    }
                } else {
                    None
                };

                let timer_id = SetTimer(None, 0, 30, None);
                log::info!(
                    "Installed hotkey hook for {:?} (mouse_hook={}, tid={tid})",
                    initial_kind,
                    mouse_hook.is_some()
                );
                let _ = init_tx.send(Ok(()));

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_TIMER {
                        HOOK_CTX.with(|cell| {
                            let mut borrow = cell.borrow_mut();
                            if let Some(ctx) = borrow.as_mut() {
                                if ctx.reset_requested.swap(false, Ordering::AcqRel) {
                                    ctx.machine.reset();
                                }
                                let (_decision, actions) = ctx
                                    .machine
                                    .handle(HotkeyInput::Tick { now: Instant::now() });
                                dispatch_actions(&ctx.action_tx, actions);
                            }
                        });
                        continue;
                    }
                    if msg.message == WM_APP_SET_HOTKEY {
                        if let Some(new_kind) = kind_from_usize(msg.wParam.0) {
                            HOOK_CTX.with(|cell| {
                                let mut borrow = cell.borrow_mut();
                                if let Some(ctx) = borrow.as_mut() {
                                    ctx.reset_requested.store(false, Ordering::Release);
                                    ctx.machine.set_kind(new_kind);
                                }
                            });
                            if new_kind.is_mouse() && mouse_hook.is_none() {
                                match SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), hmod, 0) {
                                    Ok(h) => {
                                        mouse_hook = Some(h);
                                        log::info!(
                                            "Dynamically installed WH_MOUSE_LL for {:?}",
                                            new_kind
                                        );
                                    }
                                    Err(e) => {
                                        log::error!("Failed to install WH_MOUSE_LL: {e}");
                                    }
                                }
                            } else if !new_kind.is_mouse() {
                                if let Some(h) = mouse_hook.take() {
                                    let _ = UnhookWindowsHookEx(h);
                                    log::info!(
                                        "Uninstalled WH_MOUSE_LL (switched to {:?})",
                                        new_kind
                                    );
                                }
                            }
                        }
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if timer_id != 0 {
                    let _ = KillTimer(None, timer_id);
                }
                if let Some(h) = mouse_hook.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
                let _ = UnhookWindowsHookEx(kbd_hook);
                HOOK_CTX.with(|cell| {
                    *cell.borrow_mut() = None;
                });
            })
            .map_err(|e| format!("Failed to spawn hotkey thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                thread_id,
                reset_requested,
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                let _ = worker.join();
                Err("Hotkey thread terminated unexpectedly during startup".to_string())
            }
        }
    }

    pub fn request_reset(&self) {
        self.reset_requested.store(true, Ordering::Release);
    }

    /// Returns the shared reset flag checked by the hook thread.
    pub fn reset_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.reset_requested)
    }

    /// Dynamically updates the active hotkey kind without restarting the hook thread.
    pub fn set_hotkey(&self, kind: HotkeyKind) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(
                    tid,
                    WM_APP_SET_HOTKEY,
                    WPARAM(kind_to_usize(kind)),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn shutdown(&mut self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HotkeyService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger_down(now: Instant) -> HotkeyInput {
        HotkeyInput::TriggerDown {
            now,
            mod_held: false,
        }
    }

    #[test]
    fn case1_hold_and_release_swallows_both_and_finishes() {
        for kind in HotkeyKind::all().iter().copied() {
            let mut sm = HotkeyStateMachine::new(kind);
            let t0 = Instant::now();

            let (d1, a1) = sm.handle(trigger_down(t0));
            assert_eq!(d1, HookDecision::Swallow, "kind={kind:?}");
            assert_eq!(a1, vec![HotkeyAction::StartHold], "kind={kind:?}");

            let (d_tick, a_tick) = sm.handle(HotkeyInput::Tick {
                now: t0 + Duration::from_millis(250),
            });
            assert_eq!(d_tick, HookDecision::PassThrough);
            assert_eq!(a_tick, vec![HotkeyAction::ConfirmHold], "kind={kind:?}");

            let (d2, a2) = sm.handle(HotkeyInput::TriggerUp {
                now: t0 + Duration::from_millis(400),
            });
            assert_eq!(d2, HookDecision::Swallow, "kind={kind:?}");
            assert_eq!(a2, vec![HotkeyAction::Finish], "kind={kind:?}");
        }
    }

    #[test]
    fn case2_double_tap_locks_and_esc_cancels_for_all_five_hotkeys() {
        for kind in HotkeyKind::all().iter().copied() {
            let mut sm = HotkeyStateMachine::new(kind);
            let t0 = Instant::now();

            // Tap 1 down/up (< 250ms)
            let (d, a) = sm.handle(trigger_down(t0));
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::StartHold]);

            let (d, a) = sm.handle(HotkeyInput::TriggerUp {
                now: t0 + Duration::from_millis(80),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert!(a.is_empty());

            // Tap 2 down/up within 300ms -> PromoteToLocked, stays Locked on release
            let t2 = t0 + Duration::from_millis(160);
            let (d, a) = sm.handle(trigger_down(t2));
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::PromoteToLocked]);
            assert!(sm.is_locked());

            let (d, a) = sm.handle(HotkeyInput::TriggerUp {
                now: t2 + Duration::from_millis(60),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert!(a.is_empty());
            assert!(sm.is_locked());

            // Tap 3 down/up -> Finish
            let t3 = t2 + Duration::from_millis(1000);
            let (d, a) = sm.handle(trigger_down(t3));
            assert_eq!(d, HookDecision::Swallow);
            assert!(a.is_empty());

            let (d, a) = sm.handle(HotkeyInput::TriggerUp {
                now: t3 + Duration::from_millis(70),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::Finish]);
            assert!(!sm.is_locked());

            // Double-tap again, then Esc while tap #2 is still held -> Cancel + swallow upcoming TriggerUp
            let t4 = t3 + Duration::from_millis(500);
            sm.handle(trigger_down(t4));
            sm.handle(HotkeyInput::TriggerUp {
                now: t4 + Duration::from_millis(50),
            });
            sm.handle(trigger_down(t4 + Duration::from_millis(120)));
            let (d, a) = sm.handle(HotkeyInput::EscapeDown {
                now: t4 + Duration::from_millis(140),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::Cancel { silent: false }]);
            let (d, a) = sm.handle(HotkeyInput::TriggerUp {
                now: t4 + Duration::from_millis(180),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert!(a.is_empty());

            // Esc while Locked (trigger already released)
            let t5 = t4 + Duration::from_millis(400);
            sm.handle(trigger_down(t5));
            sm.handle(HotkeyInput::TriggerUp {
                now: t5 + Duration::from_millis(50),
            });
            sm.handle(trigger_down(t5 + Duration::from_millis(100)));
            sm.handle(HotkeyInput::TriggerUp {
                now: t5 + Duration::from_millis(150),
            });
            let (d, a) = sm.handle(HotkeyInput::EscapeDown {
                now: t5 + Duration::from_millis(500),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::Cancel { silent: false }]);
            assert!(!sm.is_locked());
        }
    }

    #[test]
    fn case3_single_quick_tap_silently_cancels_after_window() {
        let mut sm = HotkeyStateMachine::default();
        let t0 = Instant::now();

        let (d, a) = sm.handle(trigger_down(t0));
        assert_eq!(d, HookDecision::Swallow);
        assert_eq!(a, vec![HotkeyAction::StartHold]);

        let (d, a) = sm.handle(HotkeyInput::TriggerUp {
            now: t0 + Duration::from_millis(60),
        });
        assert_eq!(d, HookDecision::Swallow);
        assert!(a.is_empty());

        let (_, a) = sm.handle(HotkeyInput::Tick {
            now: t0 + Duration::from_millis(200),
        });
        assert!(a.is_empty());

        let (_, a) = sm.handle(HotkeyInput::Tick {
            now: t0 + Duration::from_millis(360),
        });
        assert_eq!(a, vec![HotkeyAction::Cancel { silent: true }]);
    }

    #[test]
    fn case4_key_repeat_is_swallowed_without_duplicate_actions() {
        let mut sm = HotkeyStateMachine::new(HotkeyKind::CapsLock);
        let t0 = Instant::now();

        let (_, a) = sm.handle(trigger_down(t0));
        assert_eq!(a, vec![HotkeyAction::StartHold]);

        for ms in [30, 60] {
            let (d, a) = sm.handle(trigger_down(t0 + Duration::from_millis(ms)));
            assert_eq!(d, HookDecision::Swallow);
            assert!(a.is_empty());
        }

        let (d, a) = sm.handle(trigger_down(t0 + Duration::from_millis(300)));
        assert_eq!(d, HookDecision::Swallow);
        assert_eq!(a, vec![HotkeyAction::ConfirmHold]);

        let (d, a) = sm.handle(trigger_down(t0 + Duration::from_millis(330)));
        assert_eq!(d, HookDecision::Swallow);
        assert!(a.is_empty());
    }

    #[test]
    fn case5_combo_key_for_right_alt_and_right_ctrl_replays_combo() {
        for kind in [HotkeyKind::RightAlt, HotkeyKind::RightCtrl] {
            let mut sm = HotkeyStateMachine::new(kind);
            let t0 = Instant::now();

            sm.handle(trigger_down(t0));
            let (d, a) = sm.handle(HotkeyInput::OtherKeyDown {
                now: t0 + Duration::from_millis(50),
                vk: 0x43,
                scan: 0x2E,
                extended: false,
            });
            assert_eq!(
                d,
                HookDecision::InjectComboAndSwallow {
                    trigger_kind: kind,
                    release_altgr_lctrl: false,
                    vk: 0x43,
                    scan: 0x2E,
                    extended: false,
                }
            );
            assert_eq!(a, vec![HotkeyAction::Cancel { silent: true }]);

            let (d, a) = sm.handle(HotkeyInput::TriggerUp {
                now: t0 + Duration::from_millis(120),
            });
            assert_eq!(d, HookDecision::PassThrough);
            assert!(a.is_empty());
        }
    }

    #[test]
    fn case6_capslock_swallows_plain_press_and_passes_through_shift_capslock() {
        let mut sm = HotkeyStateMachine::new(HotkeyKind::CapsLock);
        let t0 = Instant::now();

        // Plain CapsLock: swallowed down & up, no Caps Lock LED toggle, OtherKeyDown does not inject VK_CAPITAL
        let (d, a) = sm.handle(HotkeyInput::TriggerDown {
            now: t0,
            mod_held: false,
        });
        assert_eq!(d, HookDecision::Swallow);
        assert_eq!(a, vec![HotkeyAction::StartHold]);

        let (d, a) = sm.handle(HotkeyInput::OtherKeyDown {
            now: t0 + Duration::from_millis(40),
            vk: 0x41,
            scan: 0x1E,
            extended: false,
        });
        assert_eq!(d, HookDecision::PassThrough);
        assert!(a.is_empty());

        let (d, a) = sm.handle(HotkeyInput::TriggerUp {
            now: t0 + Duration::from_millis(300),
        });
        assert_eq!(d, HookDecision::Swallow);
        assert_eq!(a, vec![HotkeyAction::Finish]);

        // Shift+CapsLock (mod_held = true) in Idle passes down & up through so real Caps Lock toggles!
        let t1 = t0 + Duration::from_millis(500);
        let (d, a) = sm.handle(HotkeyInput::TriggerDown {
            now: t1,
            mod_held: true,
        });
        assert_eq!(d, HookDecision::PassThrough);
        assert!(a.is_empty());

        let (d, a) = sm.handle(HotkeyInput::TriggerUp {
            now: t1 + Duration::from_millis(50),
        });
        assert_eq!(d, HookDecision::PassThrough);
        assert!(a.is_empty());
    }

    #[test]
    fn case7_mouse_hold_esc_swallows_release_so_browser_back_forward_never_fires() {
        for kind in [HotkeyKind::MouseX1, HotkeyKind::MouseX2] {
            let mut sm = HotkeyStateMachine::new(kind);
            let t0 = Instant::now();

            let (d, a) = sm.handle(trigger_down(t0));
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::StartHold]);

            // Typing while holding mouse button passes through without cancelling dictation
            let (d, a) = sm.handle(HotkeyInput::OtherKeyDown {
                now: t0 + Duration::from_millis(280),
                vk: 0x41,
                scan: 0x1E,
                extended: false,
            });
            assert_eq!(d, HookDecision::PassThrough);
            assert!(a.is_empty());

            // Pressing Escape cancels and enters SuppressTriggerUp
            let (d, a) = sm.handle(HotkeyInput::EscapeDown {
                now: t0 + Duration::from_millis(310),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert_eq!(a, vec![HotkeyAction::Cancel { silent: false }]);

            // Mouse button release must still be swallowed so browser Back/Forward does not trigger
            let (d, a) = sm.handle(HotkeyInput::TriggerUp {
                now: t0 + Duration::from_millis(380),
            });
            assert_eq!(d, HookDecision::Swallow);
            assert!(a.is_empty());
        }
    }

    #[test]
    fn case8_altgr_layout_guard_only_applies_to_right_alt() {
        let mut sm = HotkeyStateMachine::new(HotkeyKind::RightAlt);
        let t0 = Instant::now();

        let (d, a) = sm.handle(HotkeyInput::LCtrlDown {
            now: t0,
            extended: false,
        });
        assert_eq!(d, HookDecision::PassThrough);
        assert!(a.is_empty());

        let (d, a) = sm.handle(trigger_down(t0 + Duration::from_millis(5)));
        assert_eq!(d, HookDecision::Swallow);
        assert_eq!(
            a,
            vec![HotkeyAction::StartHold, HotkeyAction::ReleaseAltGrLCtrl]
        );

        let (d, a) = sm.handle(HotkeyInput::OtherKeyDown {
            now: t0 + Duration::from_millis(40),
            vk: 0x32,
            scan: 0x03,
            extended: false,
        });
        assert_eq!(
            d,
            HookDecision::InjectComboAndSwallow {
                trigger_kind: HotkeyKind::RightAlt,
                release_altgr_lctrl: true,
                vk: 0x32,
                scan: 0x03,
                extended: false,
            }
        );
        assert_eq!(a, vec![HotkeyAction::Cancel { silent: true }]);

        // Switching to RightCtrl resets state and ignores AltGr LCtrl timing
        sm.set_kind(HotkeyKind::RightCtrl);
        let t1 = t0 + Duration::from_millis(100);
        sm.handle(HotkeyInput::LCtrlDown {
            now: t1,
            extended: false,
        });
        let (d, a) = sm.handle(trigger_down(t1 + Duration::from_millis(5)));
        assert_eq!(d, HookDecision::Swallow);
        assert_eq!(a, vec![HotkeyAction::StartHold]);
    }
}
