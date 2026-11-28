//! iOS: Undo / Redo / Select all / Cut / Copy / Paste for the text field that
//! has the soft keyboard (the script editor, Properties values, filters).
//! The iPhone keyboard offers no shortcut bar to an egui text field, and
//! egui-winit has no system clipboard here, so a script copied in another app
//! could not be pasted at all.
//!
//! A small floating bar sits at the top of the screen (the keyboard covers
//! the bottom, and winit does not tell egui how tall it is) while a text
//! field has the focus. Its buttons are the events the keyboard shortcuts
//! would be, fed to egui on the next frame through `App::raw_input_hook`:
//! `Event::Cut` / `Copy` / `Paste(text)`, Ctrl+A, Ctrl+Z, Ctrl+Shift+Z.
//! Paste takes `UIPasteboard`'s text at the moment of the tap, and what egui
//! copies is put on `UIPasteboard` after each frame.

use egui::{Align2, Event, Id, Key, Modifiers, Order};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::NSString;

/// The system pasteboard's text now (None: empty, or not text).
fn pasteboard_get() -> Option<String> {
    // SAFETY: UIPasteboard.generalPasteboard / -string take no arguments and
    // return objects (or nil); UIKit is linked into every iOS app.
    unsafe {
        let pb: Option<Retained<AnyObject>> = msg_send![class!(UIPasteboard), generalPasteboard];
        let pb = pb?;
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

#[derive(Default)]
pub struct TextBar {
    /// Events for the next frame.
    queued: Vec<Event>,
    /// The last text this bar put on the pasteboard (not copied twice).
    last_copy: Option<String>,
}

impl TextBar {
    /// In `App::raw_input_hook`: the entry chosen last frame.
    pub fn before_frame(&mut self, raw: &mut egui::RawInput) {
        raw.events.append(&mut self.queued);
    }

    /// At the end of the frame: text egui copied goes to the pasteboard, and
    /// the bar is drawn while a text field has the focus.
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        hide_status_bar();
        let copied: Option<String> = ctx.output(|o| {
            o.commands.iter().rev().find_map(|c| match c {
                egui::OutputCommand::CopyText(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            })
        });
        if let Some(text) = copied {
            if self.last_copy.as_deref() != Some(text.as_str()) {
                pasteboard_set(&text);
                self.last_copy = Some(text);
            }
        }

        let Some(field) = ctx.memory(|m| m.focused()).filter(|_| ctx.egui_wants_keyboard_input()) else {
            return;
        };
        let selection = egui::TextEdit::load_state(ctx, field)
            .and_then(|s| s.cursor.char_range())
            .is_some_and(|r| !r.is_empty());

        let mut chosen: Option<Event> = None;
        let key = |k: Key, shift: bool| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers { shift, ..Modifiers::COMMAND },
        };
        let top = ctx.content_rect().top();
        egui::Area::new(Id::new("rustudio ios text bar"))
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
                                chosen = Some(Event::Paste(pasteboard_get().or_else(|| self.last_copy.clone()).unwrap_or_default()));
                            }
                        });
                    });
            });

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
