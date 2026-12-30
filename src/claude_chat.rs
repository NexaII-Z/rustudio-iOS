//! iOS: Claude's chat inside rustudio. A full-screen web view of claude.ai
//! under a small bar (Back to RuStudio, back, reload, New chat, My chats), so
//! the person can read and write chats, open old ones and use everything the
//! website has without leaving the editor. It is the real site (same account,
//! same chat list, the RuStudio connector can be switched on in a chat's tools
//! menu), kept alive and hidden when closed, so a half-written message and
//! the login stay.
//!
//! Opened from the MCP window (`request`). Sign in with an email code: Google
//! and Apple sign-in refuse to run inside a web view that isn't Safari.

use std::sync::atomic::{AtomicU8, Ordering};

use egui::{Align2, Color32, Id, Order, RichText};
use objc2::encode::{Encode, Encoding};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::NSString;

// The web view class lives in WebKit; the app must link it.
#[link(name = "WebKit", kind = "framework")]
extern "C" {}

pub const NEW_CHAT: &str = "https://claude.ai/new";
pub const MY_CHATS: &str = "https://claude.ai/recents";

/// 0 nothing, 1 open as it was, 2 open a new chat, 3 open the chat list.
static REQUEST: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy)]
pub enum Open {
    AsItWas,
    NewChat,
    MyChats,
}

/// Asks the app to show Claude (from any window, any frame).
pub fn request(what: Open) {
    REQUEST.store(
        match what {
            Open::AsItWas => 1,
            Open::NewChat => 2,
            Open::MyChats => 3,
        },
        Ordering::Release,
    );
}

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
// SAFETY: CoreGraphics' own layout on 64-bit iOS (CGFloat is f64).
unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}
unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}
unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}

const SAFARI_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

fn key_window() -> Option<Retained<AnyObject>> {
    // SAFETY: -keyWindow / -windows / -firstObject take no arguments and return objects (or nil).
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

fn screen_scale() -> f64 {
    // SAFETY: +mainScreen and -scale take no arguments.
    unsafe {
        let screen: Retained<AnyObject> = msg_send![class!(UIScreen), mainScreen];
        msg_send![&*screen, scale]
    }
}

fn load(web: &AnyObject, url: &str) {
    let ns = NSString::from_str(url);
    // SAFETY: +URLWithString: / +requestWithURL: / -loadRequest: each take one object.
    unsafe {
        let nsurl: Option<Retained<AnyObject>> = msg_send![class!(NSURL), URLWithString: &*ns];
        let Some(nsurl) = nsurl else { return };
        let request: Retained<AnyObject> = msg_send![class!(NSURLRequest), requestWithURL: &*nsurl];
        let _: Option<Retained<AnyObject>> = msg_send![web, loadRequest: &*request];
    }
}

fn make_web(frame: CGRect) -> Option<Retained<AnyObject>> {
    let window = key_window()?;
    // SAFETY: a WKWebView made with the default configuration (its website data
    // store is the persistent one, so the login stays) and added to the window.
    unsafe {
        let config: Retained<AnyObject> = msg_send![class!(WKWebViewConfiguration), new];
        let alloc: Allocated<AnyObject> = msg_send![class!(WKWebView), alloc];
        let web: Retained<AnyObject> = msg_send![alloc, initWithFrame: frame, configuration: &*config];
        let ua = NSString::from_str(SAFARI_UA);
        let _: () = msg_send![&*web, setCustomUserAgent: &*ua];
        let _: () = msg_send![&*web, setAllowsBackForwardNavigationGestures: Bool::YES];
        let _: () = msg_send![&*window, addSubview: &*web];
        Some(web)
    }
}

#[derive(Default)]
pub struct ClaudeChat {
    web: Option<Retained<AnyObject>>,
    open: bool,
}

impl ClaudeChat {
    /// Once a frame, at the end: shows or hides the web view and draws its bar.
    pub fn ui(&mut self, ctx: &egui::Context) {
        let req = REQUEST.swap(0, Ordering::AcqRel);
        if req != 0 {
            self.open = true;
        }
        if self.web.is_none() {
            if !self.open {
                return;
            }
            let rect = ctx.viewport_rect();
            let k = ctx.pixels_per_point() as f64 / screen_scale();
            let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: rect.width() as f64 * k, height: rect.height() as f64 * k } };
            let Some(w) = make_web(frame) else { return };
            load(&w, NEW_CHAT);
            self.web = Some(w);
        }
        let Some(web) = self.web.clone() else { return };

        // SAFETY: -setHidden: takes a BOOL.
        unsafe {
            let _: () = msg_send![&*web, setHidden: Bool::new(!self.open)];
        }
        if !self.open {
            return;
        }
        match req {
            2 => load(&web, NEW_CHAT),
            3 => load(&web, MY_CHATS),
            _ => {}
        }

        let screen = ctx.viewport_rect();
        let top = ctx.content_rect().top();
        let mut close = false;
        let mut action: Option<&str> = None;
        let bar = egui::Area::new(Id::new("claude chat bar"))
            .order(Order::Foreground)
            .anchor(Align2::LEFT_TOP, egui::vec2(0.0, top))
            .show(ctx, |ui| {
                egui::Frame::new().fill(Color32::from_rgb(28, 28, 32)).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
                    ui.set_width(screen.width() - 16.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().button_padding = egui::vec2(10.0, 6.0);
                        if ui.button(RichText::new("Back to RuStudio").strong()).clicked() {
                            close = true;
                        }
                        if ui.button("<").on_hover_text("Back").clicked() {
                            action = Some("back");
                        }
                        if ui.button("Reload").clicked() {
                            action = Some("reload");
                        }
                        if ui.button("New chat").clicked() {
                            action = Some("new");
                        }
                        if ui.button("My chats").clicked() {
                            action = Some("chats");
                        }
                    });
                });
            });
        let bar_bottom = bar.response.rect.bottom();

        // SAFETY: -goBack / -reload / -setFrame: on the web view.
        unsafe {
            match action {
                Some("back") => {
                    let _: Option<Retained<AnyObject>> = msg_send![&*web, goBack];
                }
                Some("reload") => {
                    let _: Option<Retained<AnyObject>> = msg_send![&*web, reload];
                }
                Some("new") => load(&web, NEW_CHAT),
                Some("chats") => load(&web, MY_CHATS),
                _ => {}
            }
            let k = ctx.pixels_per_point() as f64 / screen_scale();
            let frame = CGRect {
                origin: CGPoint { x: 0.0, y: bar_bottom as f64 * k },
                size: CGSize { width: screen.width() as f64 * k, height: (screen.height() - bar_bottom) as f64 * k },
            };
            let _: () = msg_send![&*web, setFrame: frame];
        }
        if close {
            self.open = false;
            // SAFETY: -setHidden: takes a BOOL; the keyboard goes with the view.
            unsafe {
                let _: () = msg_send![&*web, setHidden: Bool::YES];
                let _: Bool = msg_send![&*web, resignFirstResponder];
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
}
