use std::any::{Any, TypeId};
use std::cell::UnsafeCell;
use std::collections::HashMap;

/// Type-erased resource container supporting disjoint parallel borrows via the DAG scheduler.
///
/// Safe public methods enforce Rust's standard `&self` / `&mut self` rules.
/// Parallel systems inside a verified non-conflicting scheduler wave use
/// `get_ref_unchecked` / `get_mut_unchecked` guarded by `Access` declarations.
#[derive(Default)]
pub struct Resources {
    map: HashMap<TypeId, UnsafeCell<Box<dyn Any + Send + Sync>>>,
}

// SAFETY: Safe public APIs never mutate through `&self`. Parallel disjoint mutable access
// happens exclusively via `unsafe` methods validated by `Schedule::build()`'s conflict graph.
unsafe impl Sync for Resources {}

impl Resources {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
        }
    }

    pub fn insert<T: Send + Sync + 'static>(&mut self, resource: T) -> Option<T> {
        let cell = UnsafeCell::new(Box::new(resource) as Box<dyn Any + Send + Sync>);
        self.map
            .insert(TypeId::of::<T>(), cell)
            .and_then(|old| old.into_inner().downcast::<T>().ok().map(|b| *b))
    }

    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<T> {
        self.map
            .remove(&TypeId::of::<T>())
            .and_then(|old| old.into_inner().downcast::<T>().ok().map(|b| *b))
    }

    pub fn contains<T: 'static>(&self) -> bool {
        self.map.contains_key(&TypeId::of::<T>())
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.map.get(&TypeId::of::<T>()).and_then(|cell| {
            // SAFETY: `&self` guarantees no `&mut` exists via safe API.
            let any_ref: &(dyn Any + Send + Sync) = unsafe { &**cell.get() };
            any_ref.downcast_ref::<T>()
        })
    }

    pub fn get_mut<T: Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.map
            .get_mut(&TypeId::of::<T>())
            .and_then(|cell| cell.get_mut().downcast_mut::<T>())
    }

    /// # Safety
    /// Caller must ensure no concurrent mutable borrow of `T` exists across threads
    /// and that `Resources` is not structurally mutated while the reference lives.
    pub unsafe fn get_ref_unchecked<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.map.get(&TypeId::of::<T>()).and_then(|cell| {
            let any_ref: &(dyn Any + Send + Sync) = &**cell.get();
            any_ref.downcast_ref::<T>()
        })
    }

    /// # Safety
    /// Caller must ensure no other reference (shared or mutable) to `T` exists across threads
    /// and that `Resources` is not structurally mutated while the reference lives.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get_mut_unchecked<T: Send + Sync + 'static>(&self) -> Option<&mut T> {
        self.map.get(&TypeId::of::<T>()).and_then(|cell| {
            let any_mut: &mut (dyn Any + Send + Sync) = &mut **cell.get();
            any_mut.downcast_mut::<T>()
        })
    }
}

/// Deterministic double-buffered per-tick event queue.
#[derive(Debug, Clone)]
pub struct Events<T> {
    current: Vec<T>,
    previous: Vec<T>,
}

impl<T> Default for Events<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Events<T> {
    pub fn new() -> Self {
        Self {
            current: Vec::new(),
            previous: Vec::new(),
        }
    }

    pub fn send(&mut self, event: T) {
        self.current.push(event);
    }

    pub fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.current.extend(iter);
    }

    /// Events sent during the current tick.
    pub fn read_current(&self) -> &[T] {
        &self.current
    }

    /// Events sent during the previous tick.
    pub fn read_previous(&self) -> &[T] {
        &self.previous
    }

    /// Iterates previous tick events followed by current tick events in deterministic order.
    pub fn iter_all(&self) -> impl Iterator<Item = &T> {
        self.previous.iter().chain(self.current.iter())
    }

    /// Rotates buffers at tick boundary.
    pub fn swap_buffers(&mut self) {
        self.previous.clear();
        std::mem::swap(&mut self.previous, &mut self.current);
    }

    pub fn clear(&mut self) {
        self.current.clear();
        self.previous.clear();
    }
}
