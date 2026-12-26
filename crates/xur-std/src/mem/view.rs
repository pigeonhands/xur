//! `mem::view`: a range of memory read and written in place.

use facet::Facet;
use xur_runtime::memory::{load, store};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RunResult, RuntimeError, XurPtr};

use crate::bytes::{Error, number_methods, out_of_range};

/// The `len` bytes at `address`, which stay where they are. Nothing keeps
/// them there: that they still are is the script's claim, each time.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct BytesView {
    address: u64,
    len: usize,
}

impl std::fmt::Display for BytesView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BytesView({} byte(s) at {:#x})", self.len, self.address)
    }
}

impl BytesView {
    fn new(address: u64, len: usize) -> RunResult<Self> {
        if address == 0 {
            return Err(RuntimeError::new("cannot view memory at a null pointer"));
        }
        usize::try_from(address)
            .ok()
            .and_then(|start| start.checked_add(len))
            .map(|_| Self { address, len })
            .ok_or_else(|| {
                RuntimeError::new(format!(
                    "{len} byte(s) at {address:#x} run past the end of memory"
                ))
            })
    }

    /// Fails unless `len` bytes at `offset` are inside the view.
    fn check(&self, offset: usize, len: usize) -> RunResult<()> {
        match offset.checked_add(len) {
            Some(end) if end <= self.len => Ok(()),
            _ => Err(out_of_range(offset, len, self.len)),
        }
    }

    fn slice(&self, start: i64, end: i64) -> Result<Self, Error> {
        let start = usize::try_from(start).map_err(|_| Error::OutOfRange)?;
        let end = usize::try_from(end).map_err(|_| Error::OutOfRange)?;
        if start > end || end > self.len {
            return Err(Error::OutOfRange);
        }
        Ok(Self {
            address: self.address + start as u64,
            len: end - start,
        })
    }
}

/// The `N` bytes at `offset` in `view`.
fn read_at<const N: usize>(view: &BytesView, offset: usize) -> RunResult<[u8; N]> {
    view.check(offset, N)?;
    // SAFETY: the script vouches for the view's memory, each time it is used.
    let bytes = unsafe { load(view.address, offset, N) }?;
    bytes
        .try_into()
        .map_err(|_| out_of_range(offset, N, view.len))
}

fn write_at(view: &BytesView, offset: usize, bytes: &[u8]) -> RunResult<()> {
    view.check(offset, bytes.len())?;
    // SAFETY: as in `read_at`.
    unsafe { store(view.address, offset, bytes) }
}

pub(super) fn register(module: &mut ModuleBuilder<'_>) {
    module.named_function(
        "view",
        &["addr", "len"],
        |addr: XurPtr, len: usize| -> Raise<BytesView> { Raise(BytesView::new(addr.0, len)) },
    );
    let mut view = module.ty::<BytesView>();
    view.method("len", |view: &BytesView| -> i64 { view.len as i64 })
        .method("address", |view: &BytesView| -> XurPtr {
            XurPtr(view.address)
        })
        // The bytes as they are now, in a buffer of their own.
        .method("to_bytes", |view: &BytesView| -> Raise<Vec<u8>> {
            // SAFETY: as in `read_at`.
            Raise(unsafe { load(view.address, 0, view.len) })
        })
        // Part of the view: the same memory, not a copy.
        .named_method(
            "slice",
            &["start", "end"],
            |view: &BytesView, start: i64, end: i64| -> Result<BytesView, Error> {
                view.slice(start, end)
            },
        );
    number_methods!(view, BytesView, read_at, write_at);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_is_a_range_that_can_be() {
        assert!(BytesView::new(0, 1).is_err());
        assert!(BytesView::new(u64::MAX, 2).is_err());
        let view = BytesView::new(0x1000, 8).unwrap();
        assert!(view.check(4, 4).is_ok());
        assert!(view.check(5, 4).is_err());
        assert!(view.check(usize::MAX, 4).is_err());
        assert!(view.slice(-1, 4).is_err());
        assert!(view.slice(5, 4).is_err());
        assert!(view.slice(0, 9).is_err());
        let end = view.slice(8, 8).ok().unwrap();
        assert_eq!((end.address, end.len), (0x1008, 0));
    }
}
