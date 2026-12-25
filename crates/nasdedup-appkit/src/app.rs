//! The application itself: its delegate, the wake of the controllers, and how it ends.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use nasdedup_controller::Notify;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply,
};
use objc2_foundation::NSNotification;

use crate::{menu, ui::ns, window};

/// One tick on the main queue however many wakes come before it runs.
#[derive(Default)]
pub struct Wake {
    pending: AtomicBool,
}

impl Notify for Wake {
    fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            // Always queued: a wake may come from inside the controller.
            dispatch2::DispatchQueue::main().exec_async(window::tick);
        }
    }
}

impl Wake {
    pub fn ticked(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

thread_local! {
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    /// The controller agreed that the app ends.
    static ENDING: Cell<bool> = const { Cell::new(false) };
    /// The system is asking whether it may end, and gets its answer by returning.
    static ASKED: Cell<bool> = const { Cell::new(false) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDAppDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _note: &NSNotification) {
            window::open(self.mtm(), Arc::new(Wake::default()));
            #[allow(deprecated)] // `activate` needs macOS 14
            NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        }

        /// Cmd-Q and signing out ask the controller first, as the window's close button does.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            if !ENDING.get() && !ASKED.replace(true) {
                window::close_asked();
                ASKED.set(false);
            }
            match ENDING.get() {
                true => NSApplicationTerminateReply::TerminateNow,
                false => NSApplicationTerminateReply::TerminateCancel,
            }
        }

        /// A click on the Dock's icon brings a minimised window back.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            window::bring_back();
            true
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn secure_restore(&self, _app: &NSApplication) -> bool {
            true
        }
    }
);

/// The controller has nothing open any more.
pub fn quit(mtm: MainThreadMarker) {
    ENDING.set(true);
    if !ASKED.get() {
        NSApplication::sharedApplication(mtm).terminate(None);
    }
}

fn adopt_theme(app: &NSApplication) {
    let name = match std::env::var("NASDEDUP_THEME").as_deref() {
        Ok("dark") => "NSAppearanceNameDarkAqua",
        Ok("light") => "NSAppearanceNameAqua",
        _ => return,
    };
    app.setAppearance(NSAppearance::appearanceNamed(&ns(name)).as_deref());
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    adopt_theme(&app);
    let delegate: Retained<Delegate> = {
        let this = mtm.alloc::<Delegate>().set_ivars(());
        // SAFETY: NSObject's plain init.
        unsafe { msg_send![super(this), init] }
    };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|d| d.replace(Some(delegate)));
    menu::build(mtm);
    app.run();
}
