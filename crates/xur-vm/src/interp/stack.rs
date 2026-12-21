//! The registers of every frame running on one interpreter.
//!
//! A call opens a window of registers at the top of the stack and closes it on
//! return, instead of taking a register file from a pool and filling it. The
//! stack is a list of chunks that are never reallocated, so a frame's window
//! stays where it is while its callees open windows above it; a frame (and the
//! JIT, through `*mut Frame`) reads its registers through a plain pointer.
//!
//! A free slot always holds `Value::Unit`: closing a window drops its values
//! and leaves `Unit` behind, so opening one needs no fill.

use std::ops::{Index, IndexMut};
use std::ptr::NonNull;

use xur_runtime::Value;

/// The size of a chunk, in registers. A frame larger than this gets a chunk
/// of its own size.
const CHUNK_LEN: usize = 4096;

#[derive(Default)]
pub(crate) struct RegisterStack {
    chunks: Vec<Box<[Value]>>,
    /// The chunk the top is in.
    chunk: usize,
    /// The first free slot in that chunk.
    top: usize,
}

/// One frame's registers: `len` slots of a chunk, and where the top of the
/// stack was before they were opened.
pub(super) struct Window {
    ptr: NonNull<Value>,
    len: usize,
    saved_chunk: usize,
    saved_top: usize,
}

impl RegisterStack {
    /// Opens `len` registers above the top, all `Unit`.
    pub(super) fn push(&mut self, len: usize) -> Window {
        let (saved_chunk, saved_top) = (self.chunk, self.top);
        let fits = self
            .chunks
            .get(self.chunk)
            .is_some_and(|chunk| chunk.len() - self.top >= len);
        if !fits {
            // Every slot above the top is free, so a chunk too small for this
            // frame can be replaced outright.
            let next = if self.chunks.is_empty() {
                0
            } else {
                self.chunk + 1
            };
            if self.chunks.get(next).is_none_or(|chunk| chunk.len() < len) {
                let chunk: Box<[Value]> = (0..len.max(CHUNK_LEN)).map(|_| Value::Unit).collect();
                if next < self.chunks.len() {
                    self.chunks[next] = chunk;
                } else {
                    self.chunks.push(chunk);
                }
            }
            self.chunk = next;
            self.top = 0;
        }
        let chunk = &mut self.chunks[self.chunk];
        // SAFETY: `top + len <= chunk.len()`, checked or arranged above.
        let ptr = unsafe { NonNull::new_unchecked(chunk.as_mut_ptr().add(self.top)) };
        self.top += len;
        Window {
            ptr,
            len,
            saved_chunk,
            saved_top,
        }
    }

    /// Closes `window`, the most recently opened one still open: its values
    /// are dropped now (a guard, file or lock a frame held is released as it
    /// returns), leaving `Unit`, and the top goes back to where it was.
    pub(super) fn pop(&mut self, mut window: Window) {
        for slot in window.as_mut_slice() {
            clear(slot);
        }
        self.chunk = window.saved_chunk;
        self.top = window.saved_top;
    }

    /// The registers allocated, open or free.
    pub(super) fn capacity(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.len()).sum()
    }

    /// The number of registers open, across chunks: for tests.
    #[cfg(test)]
    fn depth(&self) -> usize {
        self.chunks
            .iter()
            .take(self.chunk)
            .map(|chunk| chunk.len())
            .sum::<usize>()
            + self.top
    }
}

impl Window {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(super) fn as_mut_slice(&mut self) -> &mut [Value] {
        // SAFETY: the window's slots stay allocated (chunks never move or
        // shrink while a window over them is open) and only this window
        // reaches them.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// Register `idx`, unchecked.
    ///
    /// # Safety
    /// `idx < self.len()`.
    #[inline]
    pub(super) unsafe fn get_unchecked(&self, idx: usize) -> &Value {
        // SAFETY: the caller keeps `idx` in bounds; see `as_mut_slice`.
        unsafe { &*self.ptr.as_ptr().add(idx) }
    }

    /// Register `idx`, unchecked and mutable.
    ///
    /// # Safety
    /// `idx < self.len()`.
    #[inline]
    pub(super) unsafe fn get_unchecked_mut(&mut self, idx: usize) -> &mut Value {
        // SAFETY: as `get_unchecked`.
        unsafe { &mut *self.ptr.as_ptr().add(idx) }
    }
}

impl Index<usize> for Window {
    type Output = Value;
    fn index(&self, idx: usize) -> &Value {
        assert!(idx < self.len, "register r{idx} out of range");
        // SAFETY: checked above.
        unsafe { self.get_unchecked(idx) }
    }
}

impl IndexMut<usize> for Window {
    fn index_mut(&mut self, idx: usize) -> &mut Value {
        assert!(idx < self.len, "register r{idx} out of range");
        // SAFETY: checked above.
        unsafe { self.get_unchecked_mut(idx) }
    }
}

/// Sets `slot` to `Unit`, dropping what it held. Most registers hold a plain
/// scalar when a frame returns, which owns nothing, so those are overwritten
/// without calling `Value`'s drop glue.
#[inline]
fn clear(slot: &mut Value) {
    match slot {
        Value::Unit
        | Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Ptr(_)
        | Value::Fn(_)
        | Value::Ctor(_)
        | Value::NativeFn(_)
        | Value::Module(_) => {
            // These variants own nothing, so forgetting the old value leaks
            // nothing.
            std::mem::forget(std::mem::replace(slot, Value::Unit));
        }
        _ => *slot = Value::Unit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn all_unit(stack: &RegisterStack) -> bool {
        stack
            .chunks
            .iter()
            .all(|chunk| chunk.iter().all(|value| matches!(value, Value::Unit)))
    }

    #[test]
    fn a_push_and_pop_leaves_every_slot_unit() {
        let mut stack = RegisterStack::default();
        let mut outer = stack.push(3);
        outer[0] = Value::Str("a".into());
        let mut inner = stack.push(2);
        inner[1] = Value::Str("b".into());
        assert_eq!(stack.depth(), 5);
        stack.pop(inner);
        assert!(
            matches!(&outer[0], Value::Str(s) if &**s == "a"),
            "the caller's window is untouched"
        );
        stack.pop(outer);
        assert_eq!(stack.depth(), 0);
        assert!(all_unit(&stack));
    }

    #[test]
    fn a_push_past_a_chunk_opens_the_next() {
        let mut stack = RegisterStack::default();
        let mut first = stack.push(CHUNK_LEN - 1);
        first[0] = Value::Str("kept".into());
        let second = stack.push(2);
        assert_eq!(stack.chunks.len(), 2);
        assert!(
            matches!(&first[0], Value::Str(s) if &**s == "kept"),
            "the first chunk did not move"
        );
        stack.pop(second);
        stack.pop(first);
        // Reuse: the second chunk is kept for the next deep call.
        let again = stack.push(CHUNK_LEN);
        assert_eq!(stack.chunks.len(), 2);
        stack.pop(again);
    }

    #[test]
    fn a_frame_larger_than_a_chunk_gets_its_own() {
        let mut stack = RegisterStack::default();
        let small = stack.push(1);
        let big = stack.push(CHUNK_LEN * 2);
        assert_eq!(big.len(), CHUNK_LEN * 2);
        assert!(stack.chunks[1].len() >= CHUNK_LEN * 2);
        stack.pop(big);
        stack.pop(small);
    }

    #[test]
    fn a_pop_drops_the_values() {
        let mut stack = RegisterStack::default();
        let held = Value::Str(Arc::from("held"));
        let Value::Str(probe) = &held else {
            unreachable!()
        };
        let probe = Arc::clone(probe);
        let mut window = stack.push(1);
        window[0] = held;
        assert_eq!(Arc::strong_count(&probe), 2);
        stack.pop(window);
        assert_eq!(
            Arc::strong_count(&probe),
            1,
            "released at pop, not on reuse"
        );
    }
}
