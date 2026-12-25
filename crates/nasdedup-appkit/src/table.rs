//! A list as a view-based `NSTableView`. It keeps no rows: the window is asked for a cell when the
//! table draws it, so a list of a million files costs no more than the rows on the screen.

use std::cell::Cell;

use nasdedup_controller::table::{Sort, Table as Report};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBorderType, NSButton, NSColor, NSControlTextEditingDelegate, NSEvent, NSImage, NSImageView,
    NSLayoutConstraint, NSLineBreakMode, NSMenu, NSScrollView, NSTableCellView, NSTableColumn,
    NSTableColumnResizingOptions, NSTableView, NSTableViewColumnAutoresizingStyle,
    NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle, NSTextAlignment, NSTextField,
    NSUserInterfaceItemIdentification, NSView,
};
use objc2_foundation::{NSArray, NSIndexSet, NSNotification, NSRect, NSString};

use crate::ui::{self, ns};
use crate::window;

/// The column of tick boxes; the others are numbered.
const TICKS: &str = "tick";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Pages,
    Rows,
    Copies,
}

/// A symbol of the system, and its colour when it is not that of the text.
type Symbol = (&'static str, Option<(u8, u8, u8)>);

/// What a cell shows.
#[derive(Default)]
pub struct CellText {
    pub text: String,
    /// Before the text.
    pub symbol: Option<Symbol>,
}

pub struct Ivars {
    which: Which,
    count: Cell<usize>,
    /// The window changes the selection itself, which is no news to it.
    quiet: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDTableSource"]
    #[ivars = Ivars]
    pub struct Source;

    unsafe impl NSObjectProtocol for Source {}
    unsafe impl NSControlTextEditingDelegate for Source {}

    unsafe impl NSTableViewDataSource for Source {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn count(&self, _table: &NSTableView) -> isize {
            self.ivars().count.get() as isize
        }
    }

    unsafe impl NSTableViewDelegate for Source {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn cell(
            &self,
            table: &NSTableView,
            column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            let (column, row) = column.zip(usize::try_from(row).ok()).unzip();
            self.cell_view(table, column, row)
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selected(&self, note: &NSNotification) {
            let table = note.object().and_then(|o| o.downcast::<NSTableView>().ok());
            if let Some(table) = table.filter(|_| !self.ivars().quiet.get()) {
                let row = usize::try_from(table.selectedRow()).ok();
                window::selected(self.ivars().which, row);
            }
        }

        #[unsafe(method(tableView:didClickTableColumn:))]
        fn title_clicked(&self, _table: &NSTableView, column: &NSTableColumn) {
            let at = column.identifier().to_string().parse();
            if let (Which::Rows, Ok(at)) = (self.ivars().which, at) {
                window::sort(at);
            }
        }
    }

    impl Source {
        #[unsafe(method(opened:))]
        fn opened(&self, table: &NSTableView) {
            // A double click on a title is none on a row.
            if table.clickedRow() >= 0 {
                window::activated(self.ivars().which);
            }
        }

        #[unsafe(method(ticked:))]
        fn ticked(&self, box_: &NSButton) {
            if let Ok(row) = usize::try_from(box_.tag()) {
                window::picked(row);
            }
        }
    }
);

impl Source {
    fn cell_view(
        &self,
        table: &NSTableView,
        column: Option<&NSTableColumn>,
        row: Option<usize>,
    ) -> Option<Retained<NSView>> {
        let (column, row) = (column?, row?);
        let mtm = self.mtm();
        let name = column.identifier();
        // SAFETY: a cell of ours that is off the screen now, or none.
        let unused = |name: &NSString| unsafe { table.makeViewWithIdentifier_owner(name, None) };
        if name.to_string() == TICKS {
            let old = unused(&name);
            let old = old.and_then(|v| v.downcast::<NSButton>().ok());
            let b = old.unwrap_or_else(|| {
                let b = ui::tick(mtm, 0);
                b.setIdentifier(Some(&name));
                // SAFETY: the source lives as long as the table.
                unsafe {
                    b.setTarget(Some(self));
                    b.setAction(Some(sel!(ticked:)));
                }
                b
            });
            b.setTag(row as isize);
            ui::set_state(&b, window::is_picked(row));
            return Some(Retained::into_super(Retained::into_super(b)));
        }
        let at: usize = name.to_string().parse().ok()?;
        let cell = window::cell(self.ivars().which, row, at);
        let (symbol, alignment) = (cell.symbol.is_some(), column.headerCell().alignment());
        // Other lists have cells of another make in a column of this number.
        let make = ns(&format!("{symbol} {}", alignment.0));
        let old = unused(&make).and_then(|v| v.downcast::<NSTableCellView>().ok());
        let view = old.unwrap_or_else(|| {
            let v = new_cell(mtm, symbol, alignment);
            v.setIdentifier(Some(&make));
            v
        });
        // SAFETY: plain queries of our own cell's outlets.
        let (text, image) = unsafe { (view.textField(), view.imageView()) };
        if let Some(text) = text {
            text.setStringValue(&ns(&cell.text));
        }
        if let (Some(image), Some((name, color))) = (image, cell.symbol) {
            image.setImage(ui::symbol(name).as_deref());
            image.setContentTintColor(color.map(ui::color).as_deref());
        }
        Some(Retained::into_super(view))
    }
}

/// A line of text in the middle of its row, with room for a symbol before it.
fn new_cell(
    mtm: MainThreadMarker,
    symbol: bool,
    alignment: NSTextAlignment,
) -> Retained<NSTableCellView> {
    let view = NSTableCellView::new(mtm);
    let text: Retained<NSTextField> = ui::label(mtm);
    text.setAlignment(alignment);
    text.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    text.setTranslatesAutoresizingMaskIntoConstraints(false);
    view.addSubview(&text);
    let mut rules = vec![
        text.centerYAnchor()
            .constraintEqualToAnchor(&view.centerYAnchor()),
        text.trailingAnchor()
            .constraintEqualToAnchor_constant(&view.trailingAnchor(), -2.0),
    ];
    if symbol {
        let image = NSImageView::new(mtm);
        image.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.addSubview(&image);
        let (iy, vy) = (image.centerYAnchor(), view.centerYAnchor());
        rules.push(iy.constraintEqualToAnchor(&vy));
        let (il, vl) = (image.leadingAnchor(), view.leadingAnchor());
        rules.push(il.constraintEqualToAnchor_constant(&vl, 2.0));
        rules.push(image.widthAnchor().constraintEqualToConstant(18.0));
        let (tl, it) = (text.leadingAnchor(), image.trailingAnchor());
        rules.push(tl.constraintEqualToAnchor_constant(&it, 6.0));
        // SAFETY: the image is a subview, so it lives as long as the outlet.
        unsafe { view.setImageView(Some(&image)) };
    } else {
        let (tl, vl) = (text.leadingAnchor(), view.leadingAnchor());
        rules.push(tl.constraintEqualToAnchor_constant(&vl, 2.0));
    }
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&rules));
    // SAFETY: as for the image. It turns white on the selection by this.
    unsafe { view.setTextField(Some(&text)) };
    view
}

define_class!(
    /// A table that opens a row on Return, ticks it on Space, and has a menu.
    #[unsafe(super(NSTableView))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDTableView"]
    #[ivars = Which]
    pub struct ListView;

    unsafe impl NSObjectProtocol for ListView {}

    impl ListView {
        #[unsafe(method(keyDown:))]
        fn key(&self, event: &NSEvent) {
            let which = *self.ivars();
            let row = usize::try_from(self.selectedRow()).ok();
            match (event.keyCode(), which, row) {
                // Return, and that of the number block.
                (36 | 76, Which::Rows | Which::Copies, Some(_)) => window::activated(which),
                (49, Which::Rows, Some(row)) if window::can_pick() => window::picked(row),
                // SAFETY: every other key is the table's own.
                _ => unsafe { msg_send![super(self), keyDown: event] },
            }
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let row = self.rowAtPoint(at);
            if row >= 0 {
                let set = NSIndexSet::indexSetWithIndex(row as usize);
                self.selectRowIndexes_byExtendingSelection(&set, false);
                window::context(*self.ivars());
            }
            // The controller says what is in it, and it is shown from there.
            None
        }
    }
);

pub struct Table {
    pub scroll: Retained<NSScrollView>,
    pub view: Retained<ListView>,
    source: Retained<Source>,
}

impl Table {
    pub fn new(mtm: MainThreadMarker, which: Which, id: &str) -> Table {
        let this = mtm.alloc::<ListView>().set_ivars(which);
        // SAFETY: NSTableView's designated initialiser.
        let view: Retained<ListView> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        ui::set_id(&view, id);
        view.setAllowsMultipleSelection(false);
        view.setAllowsColumnReordering(which == Which::Rows);
        let pages = which == Which::Pages;
        view.setStyle(match pages {
            true => NSTableViewStyle::SourceList,
            false => NSTableViewStyle::FullWidth,
        });
        view.setUsesAlternatingRowBackgroundColors(!pages);
        view.setRowHeight(if pages { 28.0 } else { 24.0 });
        let source: Retained<Source> = {
            let ivars = Ivars {
                which,
                count: Cell::new(0),
                quiet: Cell::new(false),
            };
            let this = mtm.alloc::<Source>().set_ivars(ivars);
            // SAFETY: NSObject's plain init.
            unsafe { msg_send![super(this), init] }
        };
        // SAFETY: the table does not keep them; `Table` does, as long as itself.
        unsafe {
            view.setDataSource(Some(ProtocolObject::from_ref(&*source)));
            view.setDelegate(Some(ProtocolObject::from_ref(&*source)));
            if !pages {
                view.setTarget(Some(&source));
                view.setDoubleAction(Some(sel!(opened:)));
            }
        }
        if pages {
            view.setHeaderView(None);
            view.setBackgroundColor(&NSColor::clearColor());
            let column = NSTableColumn::initWithIdentifier(mtm.alloc(), &ns("0"));
            column.setResizingMask(NSTableColumnResizingOptions::AutoresizingMask);
            view.addTableColumn(&column);
            view.setColumnAutoresizingStyle(
                NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle,
            );
        } else {
            view.setColumnAutoresizingStyle(
                NSTableViewColumnAutoresizingStyle::NoColumnAutoresizing,
            );
        }
        let scroll = NSScrollView::initWithFrame(mtm.alloc(), NSRect::ZERO);
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(!pages);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(!pages);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDocumentView(Some(&view));
        Table {
            scroll,
            view,
            source,
        }
    }

    pub fn set_columns(&self, mtm: MainThreadMarker, report: &Report) {
        for old in self.columns() {
            self.view.removeTableColumn(&old);
        }
        for (i, c) in report.columns.iter().enumerate() {
            let column = NSTableColumn::initWithIdentifier(mtm.alloc(), &ns(&i.to_string()));
            column.setTitle(&ns(c.title));
            column.setWidth(f64::from(c.width) * 6.0 + 18.0);
            column.setMinWidth(40.0);
            if c.right {
                column.headerCell().setAlignment(NSTextAlignment::Right);
            }
            self.view.addTableColumn(&column);
        }
    }

    /// A list of our own: the table's changes under whoever walks it.
    fn columns(&self) -> Vec<Retained<NSTableColumn>> {
        self.view.tableColumns().to_vec()
    }

    /// Have boxes to tick before the first column, or none.
    pub fn set_ticks(&self, mtm: MainThreadMarker, on: bool) {
        let old = self.view.tableColumnWithIdentifier(&ns(TICKS));
        match (old, on) {
            (None, true) => {
                let column = NSTableColumn::initWithIdentifier(mtm.alloc(), &ns(TICKS));
                column.setTitle(&ns(""));
                column.setWidth(22.0);
                column.setResizingMask(NSTableColumnResizingOptions::NoResizing);
                self.view.addTableColumn(&column);
                self.view
                    .moveColumn_toColumn(self.view.numberOfColumns() - 1, 0);
            }
            (Some(column), false) => self.view.removeTableColumn(&column),
            _ => {}
        }
    }

    pub fn set_sort(&self, sort: Option<Sort>) {
        for column in self.columns() {
            let at = column.identifier().to_string().parse::<usize>().ok();
            let sorted = sort.filter(|s| Some(s.column) == at);
            let image = sorted.and_then(|s| {
                let name = match s.descending {
                    true => "NSDescendingSortIndicator",
                    false => "NSAscendingSortIndicator",
                };
                NSImage::imageNamed(&ns(name))
            });
            self.view
                .setIndicatorImage_inTableColumn(image.as_deref(), &column);
        }
    }

    /// Ask for every row again; `top` begins at the first one, as another list does.
    pub fn reload(&self, count: usize, top: bool) {
        self.source.ivars().count.set(count);
        self.quietly(|| self.view.reloadData());
        if top && count > 0 {
            self.view.scrollRowToVisible(0);
        }
    }

    pub fn select(&self, row: Option<usize>) {
        if usize::try_from(self.view.selectedRow()).ok() == row {
            return;
        }
        let set = match row {
            Some(row) => NSIndexSet::indexSetWithIndex(row),
            None => NSIndexSet::new(),
        };
        self.quietly(|| {
            self.view.selectRowIndexes_byExtendingSelection(&set, false);
        });
        if let Some(row) = row {
            self.view.scrollRowToVisible(row as isize);
        }
    }

    /// Let the last column of text take what is left of the width.
    pub fn fill(&self, report: &Report, width: f64) {
        let Some(wide) = report.columns.iter().rposition(|c| !c.right) else {
            return;
        };
        let name = wide.to_string();
        let gap = self.view.intercellSpacing().width;
        let mut others = 24.0;
        let mut last = None;
        for column in self.columns() {
            others += gap;
            match column.identifier().to_string() == name {
                true => last = Some(column),
                false => others += column.width(),
            }
        }
        let least = f64::from(report.columns[wide].width) * 6.0 + 18.0;
        if let Some(column) = last {
            column.setWidth((width - others).max(least.min(160.0)));
        }
    }

    fn quietly(&self, change: impl FnOnce()) {
        let was = self.source.ivars().quiet.replace(true);
        change();
        self.source.ivars().quiet.set(was);
    }
}
