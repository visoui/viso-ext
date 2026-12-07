//! A bounded single-producer, single-consumer queue of plain values: what
//! the audio device's realtime thread trades with the call's other
//! threads, neither side locking or allocating.

use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Ring<T> {
    slots: Box<[UnsafeCell<T>]>,
    mask: usize,
    /// The next slot to read; written by the consumer alone.
    head: AtomicUsize,
    /// The next slot to write; written by the producer alone.
    tail: AtomicUsize,
}

// SAFETY: a slot is written by the producer before `tail` passes it and
// read by the consumer before `head` passes it, so no slot is touched by
// both at once; values cross threads, hence `T: Send`.
unsafe impl<T: Send> Send for Ring<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Ring<T> {}

/// The end values are pushed into.
pub(crate) struct Producer<T> {
    ring: Arc<Ring<T>>,
}

/// The end values are taken from.
pub(crate) struct Consumer<T> {
    ring: Arc<Ring<T>>,
}

/// A queue holding at least `capacity` values, its slots starting as
/// `fill`.
pub(crate) fn ring<T: Copy + Send>(capacity: usize, fill: T) -> (Producer<T>, Consumer<T>) {
    let capacity = capacity.max(1).next_power_of_two();
    let ring = Arc::new(Ring {
        slots: (0..capacity).map(|_| UnsafeCell::new(fill)).collect(),
        mask: capacity - 1,
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
    });
    (Producer { ring: ring.clone() }, Consumer { ring })
}

impl<T: Copy> Producer<T> {
    /// Pushes `value`, or answers `false` where the queue is full.
    #[cfg(test)]
    fn push(&mut self, value: &T) -> bool {
        self.push_with(|slot| *slot = *value)
    }

    /// Pushes a value written in place by `write`, or answers `false`
    /// where the queue is full: a large value is not copied twice.
    pub(crate) fn push_with(&mut self, write: impl FnOnce(&mut T)) -> bool {
        let ring = &*self.ring;
        let tail = ring.tail.load(Ordering::Relaxed);
        let head = ring.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) > ring.mask {
            return false;
        }
        // SAFETY: the slot at `tail` is past what the consumer may read
        // until `tail` is published below, and only this end writes.
        write(unsafe { &mut *ring.slots[tail & ring.mask].get() });
        ring.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Pushes as many of `values` as there is room for, answering how
    /// many.
    pub(crate) fn push_slice(&mut self, values: &[T]) -> usize {
        let ring = &*self.ring;
        let tail = ring.tail.load(Ordering::Relaxed);
        let head = ring.head.load(Ordering::Acquire);
        let room = ring.mask + 1 - tail.wrapping_sub(head);
        let n = room.min(values.len());
        for (i, value) in values[..n].iter().enumerate() {
            // SAFETY: as in `push_with`, for each of the `n` free slots.
            unsafe { *ring.slots[tail.wrapping_add(i) & ring.mask].get() = *value };
        }
        ring.tail.store(tail.wrapping_add(n), Ordering::Release);
        n
    }
}

impl<T: Copy> Consumer<T> {
    /// Takes the oldest value through `read`, or answers `false` where
    /// there is none.
    pub(crate) fn pop_with(&mut self, read: impl FnOnce(&T)) -> bool {
        let ring = &*self.ring;
        let head = ring.head.load(Ordering::Relaxed);
        let tail = ring.tail.load(Ordering::Acquire);
        if head == tail {
            return false;
        }
        // SAFETY: the slot at `head` was published by the producer and is
        // not written again until `head` passes it below.
        read(unsafe { &*ring.slots[head & ring.mask].get() });
        ring.head.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    /// Takes as many values as `out` holds and there are, answering how
    /// many.
    pub(crate) fn pop_slice(&mut self, out: &mut [T]) -> usize {
        let ring = &*self.ring;
        let head = ring.head.load(Ordering::Relaxed);
        let tail = ring.tail.load(Ordering::Acquire);
        let n = tail.wrapping_sub(head).min(out.len());
        for (i, value) in out[..n].iter_mut().enumerate() {
            // SAFETY: as in `pop_with`, for each of the `n` published slots.
            *value = unsafe { *ring.slots[head.wrapping_add(i) & ring.mask].get() };
        }
        ring.head.store(head.wrapping_add(n), Ordering::Release);
        n
    }

    /// The values waiting.
    #[cfg(test)]
    fn len(&self) -> usize {
        let ring = &*self.ring;
        ring.tail
            .load(Ordering::Acquire)
            .wrapping_sub(ring.head.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::ring;

    #[test]
    fn values_come_out_in_order_across_threads() {
        let (mut tx, mut rx) = ring(64, 0u64);
        let sender = std::thread::spawn(move || {
            let mut n = 0;
            while n < 100_000 {
                if tx.push(&n) {
                    n += 1;
                }
            }
        });
        let mut want = 0;
        while want < 100_000 {
            let mut got = None;
            if rx.pop_with(|v| got = Some(*v)) {
                assert_eq!(got, Some(want));
                want += 1;
            }
        }
        sender.join().unwrap();
    }

    #[test]
    fn slices_fill_and_drain_as_far_as_there_is_room() {
        let (mut tx, mut rx) = ring(8, 0.0f32);
        assert_eq!(tx.push_slice(&[1.0; 12]), 8);
        assert!(!tx.push(&2.0));
        let mut out = [0.0; 5];
        assert_eq!(rx.pop_slice(&mut out), 5);
        assert_eq!(rx.len(), 3);
        assert_eq!(tx.push_slice(&[3.0; 4]), 4);
        let mut out = [0.0; 16];
        assert_eq!(rx.pop_slice(&mut out), 7);
        assert_eq!(&out[..7], &[1.0, 1.0, 1.0, 3.0, 3.0, 3.0, 3.0]);
    }
}
