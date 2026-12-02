//! Bank files opened from the Finder on macOS: a double-click, "Open With", or a file dropped on
//! the Dock icon. macOS passes no command line for these. It starts Ledgerly if it isn't running,
//! then sends the files to the running one as an open-documents Apple Event, which AppKit hands
//! to the app delegate's `application:openURLs:`. winit 0.30's delegate has no such method and
//! winit doesn't report the event, so the method is added to the delegate's class here.
//!
//! It must be in place before AppKit dispatches the event: when Ledgerly is launched by a
//! double-click, that happens as the event loop starts, before `applicationDidFinishLaunching:`.
//! Slint creates winit's event loop, and the delegate with it, when the backend is selected, so
//! `listen` runs between that and running the loop.

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSURL};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::PathBuf;

thread_local! {
    // The window the files go to. AppKit calls the delegate on the main thread, as `listen` is.
    static WINDOW: RefCell<Option<slint::Weak<crate::AppWindow>>> = const { RefCell::new(None) };
}

/// Sends bank files opened from the Finder to `app`'s import dialog, from now on. Call it on the
/// main thread, after the backend is selected and before the event loop runs.
pub fn listen(app: &crate::AppWindow) {
    WINDOW.with(|w| *w.borrow_mut() = Some(app.as_weak()));
    if let Err(e) = add_open_urls() {
        let text = format!("Opening bank files from the Finder will not work: {e}");
        crate::applog::error(&text);
        eprintln!("{text}");
    }
}

fn add_open_urls() -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let ns_app = NSApplication::sharedApplication(mtm);
    let delegate = ns_app.delegate().ok_or("the app has no delegate yet")?;
    let object: &AnyObject = (*delegate).as_ref();
    let class: &AnyClass = object.class();
    let selector = sel!(application:openURLs:);
    if class.instance_method(selector).is_some() {
        // A later winit handles it itself; this module can then go.
        return Err(format!("{} already has application:openURLs:", class.name().to_string_lossy()));
    }
    type OpenUrls = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSArray<NSURL>);
    // SAFETY: an Objective-C method is called as a C function with the receiver and selector
    // first; the type string ("v@:@@": returns void, takes self, _cmd and two objects) matches
    // `open_urls`, which takes the NSApplication and an NSArray of NSURL.
    let added = unsafe {
        let imp: Imp = std::mem::transmute::<OpenUrls, Imp>(open_urls);
        objc2::ffi::class_addMethod((class as *const AnyClass).cast_mut(), selector, imp, c"v@:@@".as_ptr())
    };
    if !added.as_bool() {
        return Err(format!("could not add application:openURLs: to {}", class.name().to_string_lossy()));
    }
    // NSApplication may note which methods its delegate has when the delegate is set; set it
    // again so the new one counts. winit keeps the delegate alive, and `delegate` does meanwhile.
    ns_app.setDelegate(None);
    ns_app.setDelegate(Some(&delegate));
    Ok(())
}

/// `-[delegate application:openURLs:]`.
unsafe extern "C-unwind" fn open_urls(_this: &AnyObject, _cmd: Sel, _app: &AnyObject, urls: &NSArray<NSURL>) {
    // Nothing may unwind into AppKit.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let paths: Vec<PathBuf> = urls.to_vec().iter().filter_map(|u| u.to_file_path()).collect();
        open(paths);
    }));
}

fn open(paths: Vec<PathBuf>) {
    let files: Vec<PathBuf> = paths.into_iter().filter(|p| crate::is_bank_file(&p.to_string_lossy())).collect();
    crate::applog::info(&format!("Opened from the Finder: {} bank file(s)", files.len()));
    if files.is_empty() {
        return;
    }
    WINDOW.with(|w| {
        if let Some(weak) = w.borrow().as_ref() {
            crate::single::deliver(weak, &files);
        }
    });
}
