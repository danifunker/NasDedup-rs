//! Buttons side by side that go on to the next line when there is no room, as words do. A
//! `GtkFlowBox` lines them up in columns instead, which leaves gaps; libadwaita's `WrapBox` needs 1.7.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    /// Between children and between lines.
    #[derive(Default)]
    pub struct Wrap(pub std::cell::Cell<i32>);

    #[glib::object_subclass]
    impl ObjectSubclass for Wrap {
        const NAME: &'static str = "NasDedupWrap";
        type Type = super::Wrap;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Wrap {}

    impl LayoutManagerImpl for Wrap {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let (sizes, gap) = (sizes(widget), self.0.get());
            if orientation == gtk::Orientation::Horizontal {
                let least = sizes.iter().map(|s| s.0).max().unwrap_or(0);
                let all = sizes.iter().map(|s| s.0).sum::<i32>();
                let gaps = gap * (sizes.len() as i32 - 1).max(0);
                return (least, all + gaps, -1, -1);
            }
            let width = if for_size < 0 { i32::MAX } else { for_size };
            let height = lines(&sizes, width, gap)
                .last()
                .map_or(0, |l| l.y + l.height);
            (height, height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _: i32, _: i32) {
            let (sizes, gap) = (sizes(widget), self.0.get());
            let mut placed = sizes.iter();
            for line in lines(&sizes, width, gap) {
                let mut x = 0;
                for _ in 0..line.count {
                    let Some((w, _, child)) = placed.next() else {
                        return;
                    };
                    let w = (*w).min(width);
                    let at = gtk::Allocation::new(x, line.y, w, line.height);
                    child.size_allocate(&at, -1);
                    x += w + gap;
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct Wrap(ObjectSubclass<imp::Wrap>) @extends gtk::LayoutManager;
}

/// A box whose children wrap, with this much room between them.
pub fn wrapping(gap: i32) -> gtk::Box {
    let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let layout: Wrap = glib::Object::new();
    layout.imp().0.set(gap);
    widget.set_layout_manager(Some(layout));
    widget
}

pub fn clear(widget: &gtk::Box) {
    while let Some(child) = widget.first_child() {
        widget.remove(&child);
    }
}

struct Line {
    y: i32,
    height: i32,
    count: usize,
}

/// Each shown child's natural width and height.
fn sizes(widget: &gtk::Widget) -> Vec<(i32, i32, gtk::Widget)> {
    let mut out = Vec::new();
    let mut next = widget.first_child();
    while let Some(child) = next {
        if child.should_layout() {
            let (_, w, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
            let (_, h, _, _) = child.measure(gtk::Orientation::Vertical, w);
            out.push((w, h, child.clone()));
        }
        next = child.next_sibling();
    }
    out
}

fn lines(sizes: &[(i32, i32, gtk::Widget)], width: i32, gap: i32) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut x = 0;
    for (w, h, _) in sizes {
        match out.last_mut() {
            Some(line) if x + w <= width => {
                line.height = line.height.max(*h);
                line.count += 1;
            }
            _ => {
                let y = out.last().map_or(0, |l| l.y + l.height + gap);
                out.push(Line {
                    y,
                    height: *h,
                    count: 1,
                });
                x = 0;
            }
        }
        x += w + gap;
    }
    out
}
