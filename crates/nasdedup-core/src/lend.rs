//! Lending a reader or writer to a library that insists on owning one.
//!
//! Some parsers take a `'static` reader and keep it, while a handler only has a
//! borrowed one. [`reader`] and [`writer`] give such a library a handle that is
//! good for as long as the call lasts. After that, and on any thread but the one
//! it was lent on, the handle only gives errors, so a library that keeps it does
//! no harm.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, ThreadId};

use crate::handler::ReadSeek;

/// What was lent, until it is taken back.
struct Slot<T: ?Sized> {
    thing: Mutex<Option<*mut T>>,
    home: ThreadId,
}

// SAFETY: the pointer is followed only on the thread it was lent on, which `with` checks, and
// only under the lock; elsewhere it is at most forgotten.
unsafe impl<T: ?Sized> Send for Slot<T> {}
unsafe impl<T: ?Sized> Sync for Slot<T> {}

impl<T: ?Sized> Slot<T> {
    fn with<R>(&self, act: impl FnOnce(&mut T) -> io::Result<R>) -> io::Result<R> {
        if thread::current().id() != self.home {
            return Err(io::Error::other("used on another thread"));
        }
        // Held while it is used: what is lent cannot be reached twice at once.
        let thing = self.thing.lock().unwrap_or_else(PoisonError::into_inner);
        match *thing {
            // SAFETY: it is there, so `lend` has not returned and its exclusive borrow lasts;
            // the lock makes this the only use of it.
            Some(thing) => act(unsafe { &mut *thing }),
            None => Err(io::Error::other("used after it was given back")),
        }
    }
}

/// Takes it back however the call ends, a panic included.
struct TakeBack<'a, T: ?Sized>(&'a Slot<T>);

impl<T: ?Sized> Drop for TakeBack<'_, T> {
    fn drop(&mut self) {
        let mut thing = self.0.thing.lock().unwrap_or_else(PoisonError::into_inner);
        *thing = None;
    }
}

fn lend<T: ?Sized, R>(thing: *mut T, act: impl FnOnce(Arc<Slot<T>>) -> R) -> R {
    let slot = Arc::new(Slot {
        thing: Mutex::new(Some(thing)),
        home: thread::current().id(),
    });
    let _back = TakeBack(&slot);
    act(slot.clone())
}

pub struct LentReader(Arc<Slot<dyn ReadSeek>>);
pub struct LentWriter(Arc<Slot<dyn Write>>);

/// Lend `src` for the length of `act`.
pub fn reader<R>(src: &mut dyn ReadSeek, act: impl FnOnce(LentReader) -> R) -> R {
    // SAFETY: only the lifetime is changed, and `lend` ends every use before it returns.
    let src = unsafe { std::mem::transmute::<*mut (dyn ReadSeek + '_), *mut dyn ReadSeek>(src) };
    lend(src, |slot| act(LentReader(slot)))
}

/// Lend `out` for the length of `act`.
pub fn writer<R>(out: &mut dyn Write, act: impl FnOnce(LentWriter) -> R) -> R {
    // SAFETY: as in `reader`.
    let out = unsafe { std::mem::transmute::<*mut (dyn Write + '_), *mut dyn Write>(out) };
    lend(out, |slot| act(LentWriter(slot)))
}

impl Read for LentReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.with(|src| src.read(buf))
    }
}

impl Seek for LentReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.with(|src| src.seek(to))
    }
}

impl Clone for LentWriter {
    fn clone(&self) -> Self {
        LentWriter(self.0.clone())
    }
}

impl Write for LentWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.with(|out| out.write(data))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.with(|out| out.flush())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_lent_is_of_no_use_later_or_elsewhere() {
        let mut bytes = io::Cursor::new(vec![1, 2, 3]);
        let mut kept = reader(&mut bytes, |mut lent| {
            assert_eq!(lent.read(&mut [0; 2]).unwrap(), 2);
            lent = thread::spawn(move || {
                assert!(lent.read(&mut [0; 1]).is_err());
                lent
            })
            .join()
            .unwrap();
            lent
        });
        assert!(kept.read(&mut [0; 1]).is_err());
        assert_eq!(bytes.position(), 2);

        let mut out = Vec::new();
        let mut kept = None;
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            writer(&mut out, |mut lent| {
                lent.write_all(b"some").unwrap();
                kept = Some(lent);
                panic!("on purpose");
            })
        }));
        assert!(panicked.is_err());
        assert!(kept.unwrap().write(b"more").is_err());
        assert_eq!(out, b"some");
    }
}
