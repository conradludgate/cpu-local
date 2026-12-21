use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

pub(crate) struct Leaf<T, const N: usize> {
    present: AtomicU64,
    pub(crate) slots: [OnceLock<T>; N],
}

impl<T, const N: usize> Leaf<T, N> {
    pub(crate) const fn new() -> Self {
        const { assert!(N <= 64) }
        Self {
            present: AtomicU64::new(0),
            slots: [const { OnceLock::new() }; N],
        }
    }

    #[inline]
    pub(crate) fn get_or_init(&self, index: usize, init: impl FnOnce() -> T) -> &T {
        self.slots[index].get_or_init(|| {
            let value = init();
            // Set before publication so even a racing caller returning from
            // get_or_init leaves the slot discoverable. OnceLock publishes
            // the value itself. A racing iterator can still see None.
            self.present.fetch_or(1 << index, Ordering::Relaxed);
            value
        })
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        let mut bits = self.present.load(Ordering::Relaxed);
        std::iter::from_fn(move || {
            while bits != 0 {
                let index = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if let Some(value) = self.slots[index].get() {
                    return Some(value);
                }
            }
            None
        })
    }
}

// High IDs are rare and potentially far apart. Each node owns a stable
// address, including when another thread appends a new ID.
pub(crate) struct Overflow<T>(OnceLock<Box<Node<T>>>);

struct Node<T> {
    cpu: u32,
    value: OnceLock<T>,
    next: Overflow<T>,
}

impl<T> Overflow<T> {
    pub(crate) const fn new() -> Self {
        Self(OnceLock::new())
    }

    #[cold]
    pub(crate) fn get_or_init(&self, cpu: u32, init: impl FnOnce() -> T) -> &T {
        let mut link = self;
        loop {
            let node = link.0.get_or_init(|| {
                Box::new(Node {
                    cpu,
                    value: OnceLock::new(),
                    next: Self::new(),
                })
            });
            if node.cpu == cpu {
                return node.value.get_or_init(init);
            }
            link = &node.next;
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::successors(self.0.get(), |node| node.next.0.get())
            .filter_map(|node| node.value.get())
    }
}

impl<T> Drop for Overflow<T> {
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(mut node) = next {
            next = node.next.0.take();
        }
    }
}
