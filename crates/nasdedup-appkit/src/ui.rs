//! Small AppKit helpers: views that count from the top, one target for every control, frames.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSButton, NSColor, NSControl, NSControlTextEditingDelegate,
    NSImage, NSLineBreakMode, NSMenuItem, NSSearchFieldDelegate, NSTextField, NSTextFieldDelegate,
    NSView,
};
use objc2_foundation::{NSNotification, NSPoint, NSRect, NSSize, NSString};

define_class!(
    /// A container whose y grows downwards.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDFlippedView"]
    pub struct Flipped;

    unsafe impl NSObjectProtocol for Flipped {}

    impl Flipped {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

/// A rectangle in its colour.
pub type Patch = (NSRect, (u8, u8, u8));

define_class!(
    /// The bar of types, and the squares that say which colour is which.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDPatches"]
    #[ivars = RefCell<Vec<Patch>>]
    pub struct Patches;

    unsafe impl NSObjectProtocol for Patches {}

    impl Patches {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            for (at, rgb) in self.ivars().borrow().iter() {
                color(*rgb).setFill();
                NSBezierPath::fillRect(*at);
            }
        }
    }
);

impl Patches {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(RefCell::default());
        // SAFETY: NSView's designated initialiser.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub fn set(&self, patches: Vec<Patch>) {
        self.ivars().replace(patches);
        self.setNeedsDisplay(true);
    }
}

define_class!(
    /// What every control and menu item reports to: its number goes to the window.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDTarget"]
    pub struct Target;

    unsafe impl NSObjectProtocol for Target {}
    unsafe impl NSControlTextEditingDelegate for Target {}

    unsafe impl NSTextFieldDelegate for Target {}
    unsafe impl NSSearchFieldDelegate for Target {}

    impl Target {
        #[unsafe(method(act:))]
        fn act(&self, sender: Option<&AnyObject>) {
            let Some(sender) = sender else { return };
            let tag = match sender.downcast_ref::<NSControl>() {
                Some(control) => control.tag(),
                None => match sender.downcast_ref::<NSMenuItem>() {
                    Some(item) => item.tag(),
                    None => return,
                },
            };
            crate::window::pressed(tag);
        }

        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, note: &NSNotification) {
            let field = note.object().and_then(|o| o.downcast::<NSControl>().ok());
            if let Some(field) = field {
                crate::window::typed(field.tag(), field.stringValue().to_string());
            }
        }
    }
);

thread_local! {
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
}

/// The one target. It lives as long as the app.
pub fn target(mtm: MainThreadMarker) -> Retained<Target> {
    TARGET.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| {
                let this = mtm.alloc::<Target>().set_ivars(());
                // SAFETY: NSObject's plain init.
                unsafe { msg_send![super(this), init] }
            })
            .clone()
    })
}

pub fn ns(s: &str) -> Retained<NSString> {
    // A C string ends at a NUL, which a name from another system may have.
    NSString::from_str(&s.replace('\0', ""))
}

pub fn color((r, g, b): (u8, u8, u8)) -> Retained<NSColor> {
    let part = |c: u8| f64::from(c) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(r), part(g), part(b), 1.0)
}

/// One of the system's own symbols.
pub fn symbol(name: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)
}

pub fn flipped(mtm: MainThreadMarker) -> Retained<NSView> {
    let this = mtm.alloc::<Flipped>().set_ivars(());
    // SAFETY: NSView's designated initialiser.
    let v: Retained<Flipped> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
    Retained::into_super(v)
}

pub fn label(mtm: MainThreadMarker) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&ns(""), mtm);
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l.setAllowsExpansionToolTips(true);
    l
}

/// How a button is made: its kind, and its number.
pub fn hook(mtm: MainThreadMarker, control: &NSControl, tag: isize) {
    control.setTag(tag);
    // SAFETY: the target is never dropped.
    unsafe {
        control.setTarget(Some(&target(mtm)));
        control.setAction(Some(sel!(act:)));
    }
}

pub fn push(mtm: MainThreadMarker, tag: isize) -> Retained<NSButton> {
    // SAFETY: a button without a target yet.
    let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(""), None, None, mtm) };
    hook(mtm, &b, tag);
    b
}

pub fn tick(mtm: MainThreadMarker, tag: isize) -> Retained<NSButton> {
    // SAFETY: as for `push`.
    let b = unsafe { NSButton::checkboxWithTitle_target_action(&ns(""), None, None, mtm) };
    hook(mtm, &b, tag);
    b
}

pub fn radio(mtm: MainThreadMarker, tag: isize) -> Retained<NSButton> {
    // SAFETY: as for `push`.
    let b = unsafe { NSButton::radioButtonWithTitle_target_action(&ns(""), None, None, mtm) };
    hook(mtm, &b, tag);
    b
}

/// A stable name for UI automation.
pub fn set_id(view: &NSView, id: &str) {
    view.setAccessibilityIdentifier(Some(&ns(id)));
}

/// Only what changed: a blind change moves the caret while somebody types.
pub fn set_text(field: &NSTextField, text: &str) {
    if field.stringValue().to_string() != text {
        field.setStringValue(&ns(text));
    }
}

pub fn set_title(button: &NSButton, text: &str) {
    if button.title().to_string() != text {
        button.setTitle(&ns(text));
    }
}

pub fn set_state(button: &NSButton, on: bool) {
    button.setState(isize::from(on));
}

pub fn show(view: &NSView, on: bool) {
    if view.isHidden() == on {
        view.setHidden(!on);
    }
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w.max(0.0), h.max(0.0)))
}

/// Where it is to be seen. Some controls of older systems have a shadow around that, as wide as the
/// system says.
pub fn place(view: &NSView, x: f64, y: f64, w: f64, h: f64) {
    let to = view.frameForAlignmentRect(rect(x.round(), y.round(), w.round(), h.round()));
    if view.frame() != to {
        view.setFrame(to);
    }
}

/// How wide a control wants to be with what it says now.
pub fn wanted(control: &NSControl) -> f64 {
    control.intrinsicContentSize().width.ceil()
}
