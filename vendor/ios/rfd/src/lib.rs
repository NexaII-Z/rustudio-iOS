//! iOS implementation of the parts of rfd 0.15 rustudio calls. Pickers are the
//! system's UIDocumentPickerViewController (the Files menu); the chosen file is
//! copied into the app's temp folder (asCopy), so no security scope is needed.
//! Folder picking and Save As fall back to the app's Documents folder.
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;

use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{msg_send, sel};

#[link(name = "UIKit", kind = "framework")]
#[link(name = "UniformTypeIdentifiers", kind = "framework")]
extern "C" {}

extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: *const c_void, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
}

#[derive(Clone, Debug)]
pub struct FileHandle(PathBuf);

impl FileHandle {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

static REPLY: Mutex<Option<Sender<Vec<PathBuf>>>> = Mutex::new(None);

fn finish(paths: Vec<PathBuf>) {
    if let Some(tx) = REPLY.lock().unwrap().take() {
        let _ = tx.send(paths);
    }
}

unsafe fn nsstring(s: &str) -> *mut AnyObject {
    let cls = AnyClass::get(c"NSString").unwrap();
    let bytes = s.as_ptr();
    let o: *mut AnyObject = msg_send![cls, alloc];
    msg_send![o, initWithBytes: bytes as *const c_void, length: s.len(), encoding: 4usize]
}

unsafe fn url_path(url: *mut AnyObject) -> Option<PathBuf> {
    if url.is_null() {
        return None;
    }
    let ns: *mut AnyObject = msg_send![url, path];
    if ns.is_null() {
        return None;
    }
    let c: *const std::os::raw::c_char = msg_send![ns, UTF8String];
    Some(PathBuf::from(std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned()))
}

extern "C" fn did_pick(_this: *mut AnyObject, _sel: Sel, _picker: *mut AnyObject, urls: *mut AnyObject) {
    unsafe {
        let n: usize = msg_send![urls, count];
        let mut out = Vec::new();
        for i in 0..n {
            let u: *mut AnyObject = msg_send![urls, objectAtIndex: i];
            if let Some(p) = url_path(u) {
                out.push(p);
            }
        }
        finish(out);
    }
}

extern "C" fn cancelled(_this: *mut AnyObject, _sel: Sel, _picker: *mut AnyObject) {
    finish(Vec::new());
}

unsafe fn delegate() -> *mut AnyObject {
    let cls = match AnyClass::get(c"RsDocPickerDelegate") {
        Some(c) => c,
        None => {
            let sup = AnyClass::get(c"NSObject").unwrap();
            let mut b = ClassBuilder::new(c"RsDocPickerDelegate", sup).unwrap();
            b.add_method(
                sel!(documentPicker:didPickDocumentsAtURLs:),
                did_pick as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            b.add_method(sel!(documentPickerWasCancelled:), cancelled as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.register()
        }
    };
    let o: *mut AnyObject = msg_send![cls, new];
    o
}

unsafe fn top_controller() -> *mut AnyObject {
    let app: *mut AnyObject = msg_send![AnyClass::get(c"UIApplication").unwrap(), sharedApplication];
    let mut win: *mut AnyObject = msg_send![app, keyWindow];
    if win.is_null() {
        let wins: *mut AnyObject = msg_send![app, windows];
        win = msg_send![wins, firstObject];
    }
    if win.is_null() {
        return std::ptr::null_mut();
    }
    let mut vc: *mut AnyObject = msg_send![win, rootViewController];
    while !vc.is_null() {
        let next: *mut AnyObject = msg_send![vc, presentedViewController];
        if next.is_null() {
            break;
        }
        vc = next;
    }
    vc
}

struct Job {
    exts: Vec<String>,
    folder: bool,
    multi: bool,
}

extern "C" fn present(ctx: *mut c_void) {
    let job = unsafe { Box::from_raw(ctx as *mut Job) };
    unsafe {
        let ut = AnyClass::get(c"UTType").unwrap();
        let arr_cls = AnyClass::get(c"NSMutableArray").unwrap();
        let types: *mut AnyObject = msg_send![arr_cls, array];
        if job.folder {
            let t: *mut AnyObject = msg_send![ut, typeWithIdentifier: nsstring("public.folder")];
            let _: () = msg_send![types, addObject: t];
        } else {
            for e in &job.exts {
                let t: *mut AnyObject = msg_send![ut, typeWithFilenameExtension: nsstring(e)];
                if !t.is_null() {
                    let _: () = msg_send![types, addObject: t];
                }
            }
            let n: usize = msg_send![types, count];
            if n == 0 {
                let t: *mut AnyObject = msg_send![ut, typeWithIdentifier: nsstring("public.item")];
                let _: () = msg_send![types, addObject: t];
            }
        }
        let vc = top_controller();
        if vc.is_null() {
            finish(Vec::new());
            return;
        }
        let picker: *mut AnyObject = msg_send![AnyClass::get(c"UIDocumentPickerViewController").unwrap(), alloc];
        let as_copy = !job.folder;
        let picker: *mut AnyObject = msg_send![picker, initForOpeningContentTypes: types, asCopy: as_copy];
        let _: () = msg_send![picker, setAllowsMultipleSelection: job.multi];
        let d = delegate();
        let _: () = msg_send![picker, setDelegate: d];
        // The picker keeps its delegate weakly: leak ours for the app's life.
        let _: () = msg_send![vc, presentViewController: picker, animated: true, completion: std::ptr::null::<c_void>()];
    }
}

fn run(job: Job) -> Vec<PathBuf> {
    let (tx, rx) = channel();
    *REPLY.lock().unwrap() = Some(tx);
    let ctx = Box::into_raw(Box::new(job)) as *mut c_void;
    unsafe { dispatch_async_f(&_dispatch_main_q as *const u8 as *const c_void, ctx, present) };
    rx.recv().unwrap_or_default()
}

fn documents() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join("Documents")
}

#[derive(Default)]
pub struct AsyncFileDialog {
    exts: Vec<String>,
    file_name: Option<String>,
}

impl AsyncFileDialog {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_title(self, _title: impl Into<String>) -> Self {
        self
    }
    pub fn add_filter(mut self, _name: impl Into<String>, extensions: &[impl ToString]) -> Self {
        self.exts.extend(extensions.iter().map(|e| e.to_string()));
        self
    }
    pub fn set_file_name(mut self, name: impl Into<String>) -> Self {
        self.file_name = Some(name.into());
        self
    }
    pub fn set_directory<P: AsRef<Path>>(self, _path: P) -> Self {
        self
    }
    pub async fn pick_file(self) -> Option<FileHandle> {
        run(Job { exts: self.exts, folder: false, multi: false }).into_iter().next().map(FileHandle)
    }
    pub async fn pick_files(self) -> Option<Vec<FileHandle>> {
        let v: Vec<FileHandle> = run(Job { exts: self.exts, folder: false, multi: true }).into_iter().map(FileHandle).collect();
        (!v.is_empty()).then_some(v)
    }
    pub async fn pick_folder(self) -> Option<FileHandle> {
        run(Job { exts: Vec::new(), folder: true, multi: false }).into_iter().next().map(FileHandle)
    }
    pub async fn save_file(self) -> Option<FileHandle> {
        let name = self.file_name.unwrap_or_else(|| "Untitled.rbxl".into());
        Some(FileHandle(documents().join(name)))
    }
}
