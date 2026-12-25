//! Two files beside each other, with a picture of each as the Finder has it: of photos, films and
//! the covers of songs. What the user presses goes back to the controller.
//!
//! A window with a loop of its own, like a dialog. The pictures come when the system made them.

use std::cell::{Cell, RefCell};
use std::path::Path;

use block2::RcBlock;
use nasdedup_controller::app::beside::{Look, Looked};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSFont, NSImage, NSImageScaling,
    NSImageView, NSLineBreakMode, NSTextField, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{NSError, NSNotification, NSSize, NSURL};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes,
    QLThumbnailGenerator, QLThumbnailRepresentation,
};

use crate::dialogs;
use crate::ui::{self, ns, place};

/// Buttons under a file, and those for both.
const OPEN: isize = 100;
const SHOW: isize = 200;
const PICK: isize = 300;
const SAME: isize = 400;
const OTHER: isize = 401;

struct Column {
    picture: Retained<NSImageView>,
    /// In place of the picture.
    note: Retained<NSTextField>,
    name: Retained<NSTextField>,
    facts: Vec<(Retained<NSTextField>, Retained<NSTextField>)>,
    shown: Retained<NSTextField>,
    buttons: Vec<Retained<NSButton>>,
}

struct Ivars {
    look: Look,
    columns: RefCell<Vec<Column>>,
    both: RefCell<Vec<Retained<NSButton>>>,
    root: Retained<NSView>,
    answer: Cell<Option<Looked>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDLook"]
    #[ivars = Ivars]
    struct Owner;

    unsafe impl NSObjectProtocol for Owner {}

    unsafe impl NSWindowDelegate for Owner {
        #[unsafe(method(windowDidResize:))]
        fn resized(&self, _note: &NSNotification) {
            self.lay_out();
        }

        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _note: &NSNotification) {
            NSApplication::sharedApplication(self.mtm()).stopModal();
        }
    }

    impl Owner {
        #[unsafe(method(pressed:))]
        fn pressed(&self, button: &NSButton) {
            let tag = button.tag();
            let i = (tag % 100) as usize;
            let file = self.ivars().look.files.get(i);
            let done = match tag {
                SAME => Looked::Same,
                OTHER => Looked::Different,
                PICK.. => Looked::Pick(i),
                _ => {
                    let Some(f) = file else { return };
                    match (tag >= SHOW, &f.open, &f.reveal) {
                        (true, _, Some(path)) => dialogs::reveal(path),
                        (false, Some(path), _) => dialogs::open_file(path),
                        _ => {}
                    }
                    return;
                }
            };
            self.ivars().answer.set(Some(done));
            if let Some(window) = button.window() {
                window.close();
            }
        }
    }
);

thread_local! {
    /// Where a picture goes that is still being made. Another number each time a window opens.
    static WAITING: RefCell<(usize, Option<Retained<Owner>>)> = const { RefCell::new((0, None)) };
}

/// Show them until the user closes the window or says something.
pub fn show(mtm: MainThreadMarker, look: &Look) -> Option<Looked> {
    let root = ui::flipped(mtm);
    let owner: Retained<Owner> = {
        let ivars = Ivars {
            look: look.clone(),
            columns: RefCell::default(),
            both: RefCell::default(),
            root: root.clone(),
            answer: Cell::new(None),
        };
        let this = mtm.alloc::<Owner>().set_ivars(ivars);
        // SAFETY: NSObject's plain init.
        unsafe { msg_send![super(this), init] }
    };
    let style =
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable;
    // SAFETY: the designated initialiser; the window is kept until this returns.
    let window = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            ui::rect(0.0, 0.0, 1000.0, 640.0),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window
    };
    window.setTitle(&ns(&look.title));
    window.setContentMinSize(NSSize::new(860.0, 460.0));
    window.setContentView(Some(&root));
    owner.build(mtm);
    window.setDelegate(Some(ProtocolObject::from_ref(&*owner)));
    owner.lay_out();
    let number = WAITING.with(|w| {
        let mut w = w.borrow_mut();
        w.0 += 1;
        w.1 = Some(owner.clone());
        w.0
    });
    let scale = window.backingScaleFactor();
    for (i, f) in look.files.iter().enumerate() {
        match &f.reveal {
            Some(path) => ask_for_picture(path, scale, number, i),
            None => arrived(number, i, None),
        }
    }
    window.center();
    dialogs::run_modal(mtm, &window);
    WAITING.with(|w| w.borrow_mut().1 = None);
    window.setDelegate(None);
    owner.ivars().answer.get()
}

/// An image the system hands over from another thread and does not touch again.
struct Handed(Option<Retained<NSImage>>);
// SAFETY: see above; it is moved to the main thread and only used there.
unsafe impl Send for Handed {}

impl Handed {
    fn take(self) -> Option<Retained<NSImage>> {
        self.0
    }
}

fn ask_for_picture(path: &Path, scale: f64, number: usize, at: usize) {
    let done = move |made: *mut QLThumbnailRepresentation, _error: *mut NSError| {
        // SAFETY: the representation is valid during the call, or null.
        let image = Handed(unsafe { made.as_ref().map(|m| m.NSImage()) });
        dispatch2::DispatchQueue::main().exec_async(move || arrived(number, at, image.take()));
    };
    let url = NSURL::fileURLWithPath(&ns(&path.to_string_lossy()));
    // SAFETY: a request of its own for a file; the block is copied by the system.
    unsafe {
        let request =
            QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
                objc2::AnyThread::alloc(),
                &url,
                NSSize::new(480.0, 480.0),
                scale,
                QLThumbnailGenerationRequestRepresentationTypes::Thumbnail,
            );
        QLThumbnailGenerator::sharedGenerator()
            .generateBestRepresentationForRequest_completionHandler(&request, &RcBlock::new(done));
    }
}

fn arrived(number: usize, at: usize, image: Option<Retained<NSImage>>) {
    let owner = WAITING.with(|w| {
        let w = w.borrow();
        w.1.clone().filter(|_| w.0 == number)
    });
    let Some(owner) = owner else { return };
    let columns = owner.ivars().columns.borrow();
    if let Some(c) = columns.get(at) {
        ui::set_text(&c.note, "No preview");
        ui::show(&c.note, image.is_none());
        c.picture.setImage(image.as_deref());
    }
}

impl Owner {
    fn build(&self, mtm: MainThreadMarker) {
        let v = self.ivars();
        let faint = NSColor::secondaryLabelColor();
        let label = |text: &str, soft: bool| {
            let l = ui::label(mtm);
            l.setStringValue(&ns(text));
            if soft {
                l.setTextColor(Some(&faint));
            }
            v.root.addSubview(&l);
            l
        };
        let button = |text: &str, tag: isize| {
            let b = ui::push(mtm, tag);
            b.setTitle(&ns(text));
            // SAFETY: this lives longer than the window its buttons are in.
            unsafe {
                b.setTarget(Some(self));
                b.setAction(Some(sel!(pressed:)));
            }
            v.root.addSubview(&b);
            b
        };
        for (i, f) in v.look.files.iter().enumerate() {
            let picture = NSImageView::new(mtm);
            picture.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            v.root.addSubview(&picture);
            let note = label("Loading...", true);
            note.setAlignment(objc2_app_kit::NSTextAlignment::Center);
            let name = label(
                &match f.best {
                    true => format!("{} (best)", f.name),
                    false => f.name.clone(),
                },
                false,
            );
            name.setFont(Some(&NSFont::boldSystemFontOfSize(15.0)));
            let facts = f.facts.iter().take(6);
            let facts = facts.map(|(what, value)| (label(what, true), label(value, false)));
            let facts = facts.collect();
            let shown = label(&f.shown, true);
            shown.setLineBreakMode(NSLineBreakMode::ByCharWrapping);
            shown.setMaximumNumberOfLines(2);
            shown.setToolTip(Some(&ns(&f.shown)));
            let mut buttons = Vec::new();
            let i = i as isize;
            if f.open.is_some() {
                buttons.push(button(f.verb, OPEN + i));
            }
            if f.reveal.is_some() {
                buttons.push(button("Show in Finder", SHOW + i));
            }
            if f.can_pick {
                buttons.push(button("Put on cleanup list", PICK + i));
            }
            v.columns.borrow_mut().push(Column {
                picture,
                note,
                name,
                facts,
                shown,
                buttons,
            });
        }
        if v.look.question {
            let both = [button("The same", SAME), button("Not the same", OTHER)];
            v.both.borrow_mut().extend(both);
        }
    }

    fn lay_out(&self) {
        let v = self.ivars();
        let size = v.root.frame().size;
        let columns = v.columns.borrow();
        let (gap, n) = (20.0, columns.len().max(1) as f64);
        let wide = (size.width - gap * (n + 1.0)) / n;
        let asked = if v.look.question { 42.0 } else { 0.0 };
        let bottom = size.height - gap - 32.0;
        let under = (bottom - asked - 236.0).max(100.0);
        for (i, c) in columns.iter().enumerate() {
            let x = gap + i as f64 * (wide + gap);
            place(&c.picture, x, gap, wide, under - gap - 12.0);
            place(&c.note, x, gap + (under - gap) / 2.0 - 10.0, wide, 20.0);
            place(&c.name, x, under, wide, 24.0);
            let mut y = under + 32.0;
            for (what, value) in &c.facts {
                place(what, x, y, 86.0, 18.0);
                place(value, x + 90.0, y, wide - 90.0, 18.0);
                y += 21.0;
            }
            place(&c.shown, x, y + 4.0, wide, 36.0);
            let mut x = x;
            for b in &c.buttons {
                let w = ui::wanted(b);
                place(b, x, bottom - asked, w, 32.0);
                x += w + 8.0;
            }
        }
        let mut x = gap;
        for b in v.both.borrow().iter() {
            let w = ui::wanted(b);
            place(b, x, bottom, w, 32.0);
            x += w + 8.0;
        }
    }
}
