//! iOS: the soft keyboard and the clipboard for the text field that has the
//! focus (the script editor, Properties values, filters, a Roblox TextBox).
//!
//! Keyboard. winit's view is a bare `UIKeyInput` responder, so iOS shows its
//! plain key grid: no suggestion bar, no autocorrect, no dictation or emoji
//! key beside the space bar, no marked text. Other apps show the full
//! keyboard because their first responder is a `UITextInput` (a text field or
//! text view). [`NativeKeyboard`] puts one off-screen, makes it the first
//! responder while a text field has the focus, and turns what it types into
//! egui events: each frame its text is compared with what was seen before, the
//! removed tail becomes Backspace presses and the added text `Event::Text`
//! (a new line, Enter). The view's text is a small buffer that starts with a
//! zero-width space (so a Backspace on an empty buffer still shows) and is reset at a
//! word boundary; the editor's own text stays the truth. A hardware keyboard
//! types into the same view.
//!
//! Clipboard. egui-winit has no system clipboard here, so a small floating bar
//! sits at the top of the screen (the keyboard covers the bottom) while a text
//! field has the focus. Its buttons are the events the keyboard shortcuts
//! would be, fed to egui on the next frame through `App::raw_input_hook`:
//! `Event::Cut` / `Copy` / `Paste(text)`, Ctrl+A, Ctrl+Z, Ctrl+Shift+Z.
//! Paste takes `UIPasteboard`'s text at the moment of the tap, and every text
//! egui copies is put on `UIPasteboard` after the frame (copying the same text
//! again, after something else was copied elsewhere, works). A tap on the bar
//! takes the field's focus on the press, so the bar and the keyboard are held
//! for a moment while the finger is on the bar and the field gets its focus
//! back.

use std::time::{Duration, Instant};

use egui::{Align2, Event, Id, Key, Modifiers, Order};
use objc2::encode::{Encode, Encoding};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::NSString;

/// Suggestions, autocorrect and the prediction bar above the keys. Off makes
/// the keyboard bare again (autocorrection off hides the bar).
const AUTOCORRECT: bool = true;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}
// SAFETY: the layout and encodings are CoreGraphics' own on 64-bit iOS (CGFloat is f64).
unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}
unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}
unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}

/// The system pasteboard's text now (None: empty, or not text).
fn pasteboard_get() -> Option<String> {
    // SAFETY: UIPasteboard.generalPasteboard / -hasStrings / -string take no
    // arguments and return a BOOL or objects (or nil); UIKit is linked into
    // every iOS app.
    unsafe {
        let pb: Option<Retained<AnyObject>> = msg_send![class!(UIPasteboard), generalPasteboard];
        let pb = pb?;
        // (asking first keeps iOS's "Allow Paste" prompt away when there is nothing to paste)
        let has: Bool = msg_send![&*pb, hasStrings];
        if !has.as_bool() {
            return None;
        }
        let s: Option<Retained<NSString>> = msg_send![&*pb, string];
        s.map(|s| s.to_string())
    }
}

/// Puts `text` on the system pasteboard.
fn pasteboard_set(text: &str) {
    // SAFETY: -setString: takes one NSString.
    unsafe {
        let pb: Option<Retained<AnyObject>> = msg_send![class!(UIPasteboard), generalPasteboard];
        if let Some(pb) = pb {
            let ns = NSString::from_str(text);
            let _: () = msg_send![&*pb, setString: &*ns];
        }
    }
}

/// Hides the status bar (the clock, date and battery), which sits over the
/// editor's menu bar (File, Edit, View ...) and takes its taps. Info.plist
/// asks for it too (UIStatusBarHidden); this is the same request made to the
/// running app, once.
fn hide_status_bar() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: -setStatusBarHidden: takes one BOOL; sharedApplication is
        // the app's single UIApplication.
        unsafe {
            let app: Option<Retained<AnyObject>> = msg_send![class!(UIApplication), sharedApplication];
            if let Some(app) = app {
                let _: () = msg_send![&*app, setStatusBarHidden: Bool::YES];
            }
        }
    });
}

/// The app's window.
fn key_window() -> Option<Retained<AnyObject>> {
    // SAFETY: -keyWindow / -windows / -firstObject take no arguments and
    // return objects (or nil).
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(UIApplication), sharedApplication];
        let key: Option<Retained<AnyObject>> = msg_send![&*app, keyWindow];
        if key.is_some() {
            return key;
        }
        let windows: Option<Retained<AnyObject>> = msg_send![&*app, windows];
        let windows = windows?;
        msg_send![&*windows, firstObject]
    }
}

/// The buffer's first character: a Backspace on an otherwise empty buffer
/// deletes this one, which is how the press is seen.
const BASE: char = '\u{200B}';
/// A buffer longer than this many characters is reset at the next word break.
const MAX_BUFFER: usize = 200;

/// An off-screen `UITextView` that holds the keyboard.
struct NativeKeyboard {
    view: Option<Retained<AnyObject>>,
    /// The buffer's text as last seen (what the events already cover).
    seen: Vec<char>,
    /// Frames left in which the view is asked for the keyboard again if
    /// something else (winit's own view) took it.
    regrab: u8,
    /// The keyboard was wanted last frame.
    wanted: bool,
}

impl Default for NativeKeyboard {
    fn default() -> Self {
        NativeKeyboard { view: None, seen: vec![BASE], regrab: 0, wanted: false }
    }
}

impl NativeKeyboard {
    fn make_view() -> Option<Retained<AnyObject>> {
        let window = key_window()?;
        // SAFETY: a UITextView made with -initWithFrame:, set up with the
        // UITextInputTraits setters (each takes one NSInteger) and added to the
        // window; the frame is off-screen, so no touch reaches it.
        unsafe {
            let alloc: Allocated<AnyObject> = msg_send![class!(UITextView), alloc];
            let frame = CGRect { origin: CGPoint { x: -200.0, y: -200.0 }, size: CGSize { width: 10.0, height: 10.0 } };
            let tv: Retained<AnyObject> = msg_send![alloc, initWithFrame: frame];
            let _: () = msg_send![&*tv, setAlpha: 0.02f64];
            // No capital after a full stop, no curly quotes or long dashes: it is code.
            let _: () = msg_send![&*tv, setAutocapitalizationType: 0isize];
            let _: () = msg_send![&*tv, setSmartQuotesType: 1isize];
            let _: () = msg_send![&*tv, setSmartDashesType: 1isize];
            let _: () = msg_send![&*tv, setSmartInsertDeleteType: 1isize];
            // 0 default (suggestion bar, autocorrect), 1 no.
            let correct: isize = if AUTOCORRECT { 0 } else { 1 };
            let _: () = msg_send![&*tv, setAutocorrectionType: correct];
            let _: () = msg_send![&*tv, setSpellCheckingType: correct];
            let _: () = msg_send![&*tv, setKeyboardType: 0isize];
            let _: () = msg_send![&*window, addSubview: &*tv];
            Some(tv)
        }
    }

    fn set_text(view: &AnyObject, text: &str) {
        let ns = NSString::from_str(text);
        // SAFETY: -setText: takes one NSString.
        unsafe {
            let _: () = msg_send![view, setText: &*ns];
        }
    }

    fn text(view: &AnyObject) -> String {
        // SAFETY: -text returns an NSString.
        unsafe {
            let s: Option<Retained<NSString>> = msg_send![view, text];
            s.map(|s| s.to_string()).unwrap_or_default()
        }
    }

    fn is_first(view: &AnyObject) -> bool {
        // SAFETY: -isFirstResponder returns a BOOL.
        unsafe {
            let b: Bool = msg_send![view, isFirstResponder];
            b.as_bool()
        }
    }

    fn composing(view: &AnyObject) -> bool {
        // SAFETY: -markedTextRange returns an object or nil.
        unsafe {
            let r: Option<Retained<AnyObject>> = msg_send![view, markedTextRange];
            r.is_some()
        }
    }

    fn reset(&mut self) {
        if let Some(v) = &self.view {
            Self::set_text(v, &BASE.to_string());
        }
        self.seen = vec![BASE];
    }

    /// Once a frame: the keyboard up or down, and what it typed as events.
    fn frame(&mut self, want: bool, pressed: bool, queued: &mut Vec<Event>) {
        if !want {
            if self.wanted {
                if let Some(v) = &self.view {
                    // SAFETY: -resignFirstResponder returns a BOOL.
                    unsafe {
                        let _: Bool = msg_send![&**v, resignFirstResponder];
                    }
                }
                self.reset();
            }
            self.wanted = false;
            self.regrab = 0;
            return;
        }
        if self.view.is_none() {
            self.view = Self::make_view();
            self.reset();
        }
        let Some(view) = self.view.clone() else { return };
        if !self.wanted {
            self.wanted = true;
            self.regrab = 6;
            self.reset();
        }
        if !Self::is_first(&view) {
            // winit's view takes the keyboard back on the frame a field is
            // focused; a tap on the field asks for it again (after it was
            // dismissed).
            if self.regrab > 0 || pressed {
                self.regrab = self.regrab.saturating_sub(1);
                // SAFETY: -becomeFirstResponder returns a BOOL.
                unsafe {
                    let _: Bool = msg_send![&*view, becomeFirstResponder];
                }
            }
            return;
        }
        self.regrab = 0;
        self.pump(&view, queued);
    }

    /// What the keyboard typed since the last frame, as events.
    fn pump(&mut self, view: &AnyObject, queued: &mut Vec<Event>) {
        let cur: Vec<char> = Self::text(view).chars().collect();
        if cur != self.seen {
            // The caret is at the end of the buffer, so the change is a tail:
            // what follows the common start is removed, then the new text typed.
            let mut p = 0;
            while p < self.seen.len() && p < cur.len() && self.seen[p] == cur[p] {
                p += 1;
            }
            let removed = (self.seen.len() - p).min(256);
            let added: String = cur[p..].iter().collect();
            let key = |k: Key, pressed: bool| Event::Key { key: k, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            for _ in 0..removed {
                queued.push(key(Key::Backspace, true));
                queued.push(key(Key::Backspace, false));
            }
            let mut run = String::new();
            for c in added.chars() {
                if c == '\n' || c == '\r' {
                    if !run.is_empty() {
                        queued.push(Event::Text(std::mem::take(&mut run)));
                    }
                    queued.push(key(Key::Enter, true));
                    queued.push(key(Key::Enter, false));
                } else if c != BASE {
                    run.push(c);
                }
            }
            if !run.is_empty() {
                queued.push(Event::Text(run));
            }
            self.seen = cur;
        }
        // A fresh buffer at a word break (never while a word is being composed).
        let boundary = self.seen.last().is_none_or(|c| c.is_whitespace() || *c == BASE) && self.seen.len() > 1;
        if !Self::composing(view) && (self.seen.is_empty() || boundary || self.seen.len() > MAX_BUFFER) {
            self.reset();
        }
    }
}

#[derive(Default)]
pub struct TextBar {
    /// Events for the next frame.
    queued: Vec<Event>,
    /// The last text put on the pasteboard (what Paste falls back to).
    last_copy: Option<String>,
    keyboard: NativeKeyboard,
    /// Where the bar was drawn last frame.
    bar_rect: Option<egui::Rect>,
    /// The field that had the focus, for the moment a tap on the bar takes it.
    last_field: Option<Id>,
    /// The bar is held (and the keyboard) until then.
    hold_until: Option<Instant>,
}

impl TextBar {
    /// In `App::raw_input_hook`: what the keyboard typed and the entry chosen
    /// last frame.
    pub fn before_frame(&mut self, raw: &mut egui::RawInput) {
        raw.events.append(&mut self.queued);
    }

    /// At the end of the frame: text egui copied goes to the pasteboard, the
    /// keyboard follows what there is to type into (`textbox`: a Roblox
    /// TextBox has the keyboard), and the bar is drawn while a text field has
    /// the focus.
    pub fn end_frame(&mut self, ctx: &egui::Context, textbox: bool) {
        hide_status_bar();
        let copied: Option<String> = ctx.output(|o| {
            o.commands.iter().rev().find_map(|c| match c {
                egui::OutputCommand::CopyText(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            })
        });
        if let Some(text) = copied {
            pasteboard_set(&text);
            self.last_copy = Some(text);
        }

        let now = Instant::now();
        let focused = ctx.memory(|m| m.focused()).filter(|_| ctx.egui_wants_keyboard_input());
        // A press on the bar takes the field's focus away; hold on to it.
        let (pressed, down, press_pos) = ctx.input(|i| (i.pointer.any_pressed(), i.pointer.any_down(), i.pointer.interact_pos()));
        let on_bar = self.bar_rect.zip(press_pos).is_some_and(|(r, p)| r.contains(p));
        if (pressed && on_bar) || (down && self.hold_until.is_some()) {
            self.hold_until = Some(now + Duration::from_millis(400));
        }
        let holding = self.hold_until.is_some_and(|t| now < t);
        if !holding {
            self.hold_until = None;
        }
        let field = match focused {
            Some(f) => {
                self.last_field = Some(f);
                Some(f)
            }
            None if holding => self.last_field,
            None => {
                self.last_field = None;
                None
            }
        };

        let want = field.is_some() || textbox;
        self.keyboard.frame(want, pressed, &mut self.queued);
        if want {
            // The keyboard's view is read each frame.
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            self.bar_rect = None;
        }
        let Some(field) = field else { return };
        let selection = egui::TextEdit::load_state(ctx, field)
            .and_then(|s| s.cursor.char_range())
            .is_some_and(|r| !r.is_empty());

        let mut chosen: Option<Event> = None;
        let fallback = self.last_copy.clone();
        let key = |k: Key, shift: bool| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers { shift, ..Modifiers::COMMAND },
        };
        let top = ctx.content_rect().top();
        let shown = egui::Area::new(Id::new("rustudio ios text bar"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_TOP, egui::vec2(0.0, top + 6.0))
            .interactable(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(rustudio_engine::theme::MENU_BAR)
                    .stroke(egui::Stroke::new(1.0, rustudio_engine::theme::DIVIDER))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.spacing_mut().button_padding = egui::vec2(10.0, 6.0);
                            let b = |ui: &mut egui::Ui, label: &str, enabled: bool| ui.add_enabled(enabled, egui::Button::new(label)).clicked();
                            if b(ui, "Undo", true) {
                                chosen = Some(key(Key::Z, false));
                            }
                            if b(ui, "Redo", true) {
                                chosen = Some(key(Key::Z, true));
                            }
                            if b(ui, "Select all", true) {
                                chosen = Some(key(Key::A, false));
                            }
                            if b(ui, "Cut", selection) {
                                chosen = Some(Event::Cut);
                            }
                            if b(ui, "Copy", selection) {
                                chosen = Some(Event::Copy);
                            }
                            if b(ui, "Paste", true) {
                                // (what is on the pasteboard at this moment)
                                let text = pasteboard_get().or(fallback.clone()).unwrap_or_default();
                                if !text.is_empty() {
                                    chosen = Some(Event::Paste(text.replace("\r\n", "\n").replace('\r', "\n")));
                                }
                            }
                        });
                    });
            });
        self.bar_rect = Some(shown.response.rect);

        let Some(event) = chosen else { return };
        // A key press comes with its release, or egui holds the key.
        if let Event::Key { key, modifiers, .. } = &event {
            let up = Event::Key { key: *key, physical_key: None, pressed: false, repeat: false, modifiers: *modifiers };
            self.queued.push(event.clone());
            self.queued.push(up);
        } else {
            self.queued.push(event);
        }
        // The field keeps the focus whatever this tap did.
        if !ctx.memory(|m| m.has_focus(field)) {
            ctx.memory_mut(|m| m.request_focus(field));
        }
        ctx.request_repaint();
    }
}
