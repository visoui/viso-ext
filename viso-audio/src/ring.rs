//! Bounded single-producer, single-consumer queues: what the realtime
//! thread trades with the others without locking or allocating. A queue of
//! values has an end for each side, so one thread at a time pushes and one
//! pops; a queue of samples moves them in runs.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

struct Ring<T> {
    slots: Box<[UnsafeCell<MaybeUninit<T>>]>,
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

impl<T> Drop for Ring<T> {
    fn drop(&mut self) {
        let tail = *self.tail.get_mut();
        let mut head = *self.head.get_mut();
        while head != tail {
            // SAFETY: the slots from `head` to `tail` hold values pushed and
            // not popped; each is dropped once, and no end is left.
            unsafe { self.slots[head & self.mask].get_mut().assume_init_drop() };
            head = head.wrapping_add(1);
        }
    }
}

/// The end values are pushed into.
pub(crate) struct Producer<T> {
    ring: Arc<Ring<T>>,
}

/// The end values are popped from.
pub(crate) struct Consumer<T> {
    ring: Arc<Ring<T>>,
}

/// A queue holding at least `capacity` values.
pub(crate) fn ring<T>(capacity: usize) -> (Producer<T>, Consumer<T>) {
    let capacity = capacity.max(1).next_power_of_two();
    let ring = Arc::new(Ring {
        slots: (0..capacity)
            .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
            .collect(),
        mask: capacity - 1,
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
    });
    (
        Producer {
            ring: Arc::clone(&ring),
        },
        Consumer { ring },
    )
}

impl<T> Producer<T> {
    /// Queues `value`, or hands it back when the queue is full.
    pub(crate) fn push(&mut self, value: T) -> Result<(), T> {
        let ring = &*self.ring;
        let tail = ring.tail.load(Ordering::Relaxed);
        let head = ring.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) > ring.mask {
            return Err(value);
        }
        // SAFETY: the slot at `tail` is past what the consumer may read and
        // free of a value, as the queue is not full; this end is the only
        // writer.
        unsafe { (*ring.slots[tail & ring.mask].get()).write(value) };
        ring.tail.store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }
}

impl<T> Consumer<T> {
    /// The oldest value queued, if any.
    pub(crate) fn pop(&mut self) -> Option<T> {
        let ring = &*self.ring;
        let head = ring.head.load(Ordering::Relaxed);
        let tail = ring.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        // SAFETY: the slot at `head` holds a value the producer published
        // with `tail`; this end is the only reader, and it moves the value
        // out once before passing it.
        let value = unsafe { (*ring.slots[head & ring.mask].get()).assume_init_read() };
        ring.head.store(head.wrapping_add(1), Ordering::Release);
        Some(value)
    }
}

/// A bounded queue of samples, pushed and popped in runs of whole frames:
/// one thread pushes, one pops.
pub(crate) struct Samples {
    samples: Box<[AtomicU32]>,
    mask: usize,
    /// The next sample to read; moved by the reader alone.
    head: AtomicUsize,
    /// The next sample to write; moved by the writer alone.
    tail: AtomicUsize,
}

impl Samples {
    /// A queue holding at least `capacity` samples.
    pub(crate) fn new(capacity: usize) -> Samples {
        let capacity = capacity.max(1).next_power_of_two();
        Samples {
            samples: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            mask: capacity - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Queues as many of `samples` as fit, in runs of `frame`; how many.
    pub(crate) fn push(&self, samples: &[f32], frame: usize) -> usize {
        let frame = frame.max(1);
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let free = self.samples.len() - tail.wrapping_sub(head);
        let n = samples.len().min(free) / frame * frame;
        for (i, &sample) in samples[..n].iter().enumerate() {
            self.samples[tail.wrapping_add(i) & self.mask]
                .store(sample.to_bits(), Ordering::Relaxed);
        }
        self.tail.store(tail.wrapping_add(n), Ordering::Release);
        n
    }

    /// Takes as many samples as are queued and fit `out`, in runs of
    /// `frame`; how many.
    pub(crate) fn pop(&self, out: &mut [f32], frame: usize) -> usize {
        let frame = frame.max(1);
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let n = tail.wrapping_sub(head).min(out.len()) / frame * frame;
        for (i, sample) in out[..n].iter_mut().enumerate() {
            *sample = f32::from_bits(
                self.samples[head.wrapping_add(i) & self.mask].load(Ordering::Relaxed),
            );
        }
        self.head.store(head.wrapping_add(n), Ordering::Release);
        n
    }

    /// The samples queued.
    pub(crate) fn queued(&self) -> usize {
        self.tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.head.load(Ordering::Acquire))
    }

    /// Where the next sample pushed goes.
    pub(crate) fn tail(&self) -> usize {
        self.tail.load(Ordering::Acquire)
    }

    /// Drops, on the reader's side, what was queued before `tail`, as the
    /// writer read it.
    pub(crate) fn skip_to(&self, tail: usize) {
        self.head.store(tail, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_move_in_whole_frames() {
        let queue = Samples::new(8);
        assert_eq!(queue.push(&[1.0, 2.0, 3.0, 4.0, 5.0], 2), 4);
        assert_eq!(queue.push(&[6.0; 6], 2), 4);
        let mut out = [0.0; 5];
        assert_eq!(queue.pop(&mut out, 2), 4);
        assert_eq!(out[..4], [1.0, 2.0, 3.0, 4.0]);
        let mark = queue.tail();
        queue.push(&[7.0, 8.0], 2);
        queue.skip_to(mark);
        assert_eq!(queue.pop(&mut out, 1), 2);
        assert_eq!(out[..2], [7.0, 8.0]);
        assert_eq!(queue.queued(), 0);
    }

    #[test]
    fn values_come_out_in_order_until_full() {
        let (mut tx, mut rx) = ring(3);
        for i in 0..4 {
            assert!(tx.push(i).is_ok());
        }
        assert_eq!(tx.push(9), Err(9));
        assert_eq!(rx.pop(), Some(0));
        assert!(tx.push(4).is_ok());
        let out: Vec<_> = std::iter::from_fn(|| rx.pop()).collect();
        assert_eq!(out, [1, 2, 3, 4]);
    }

    #[test]
    fn values_left_are_dropped_with_the_queue() {
        let value = Arc::new(());
        let (mut tx, rx) = ring(4);
        tx.push(Arc::clone(&value)).unwrap();
        tx.push(Arc::clone(&value)).unwrap();
        drop((tx, rx));
        assert_eq!(Arc::strong_count(&value), 1);
    }

    #[test]
    fn crosses_threads() {
        let (mut tx, mut rx) = ring(8);
        let sender = std::thread::spawn(move || {
            for i in 0..10_000u32 {
                let mut value = i;
                while let Err(back) = tx.push(value) {
                    value = back;
                    std::hint::spin_loop();
                }
            }
        });
        let mut next = 0;
        while next < 10_000 {
            if let Some(value) = rx.pop() {
                assert_eq!(value, next);
                next += 1;
            }
        }
        sender.join().unwrap();
    }
}
