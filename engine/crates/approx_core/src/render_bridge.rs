use crate::handle::{Handle, MaterialAsset, MeshAsset};
use crate::math::{LightKind, Transform};
use crate::time::TickId;
use glam::{Mat4, Vec3};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Renderable mesh instance extracted from ECS.
#[derive(Debug, Clone, Copy)]
pub struct RenderInstance {
    pub mesh: Handle<MeshAsset>,
    pub material: Handle<MaterialAsset>,
    pub prev_model: Mat4,
    pub curr_model: Mat4,
    /// Visual smoothing offset applied after network rollback corrections.
    pub error_offset: Vec3,
}

/// Active camera snapshot extracted from ECS.
#[derive(Debug, Clone, Copy)]
pub struct CameraSnapshot {
    pub prev_transform: Transform,
    pub curr_transform: Transform,
    pub fov_y_rad: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for CameraSnapshot {
    fn default() -> Self {
        let t = Transform::from_xyz(0.0, 4.0, 10.0).looking_at(Vec3::ZERO, Vec3::Y);
        Self {
            prev_transform: t,
            curr_transform: t,
            fov_y_rad: 60.0_f32.to_radians(),
            near: 0.1,
            far: 500.0,
        }
    }
}

impl CameraSnapshot {
    #[inline]
    pub fn interpolated_transform(&self, alpha: f32) -> Transform {
        self.prev_transform.lerp(&self.curr_transform, alpha)
    }
}

/// Light snapshot extracted from ECS.
#[derive(Debug, Clone, Copy)]
pub struct LightSnapshot {
    pub kind: LightKind,
    pub position: Vec3,
    pub direction: Vec3,
    pub color: Vec3,
    pub intensity: f32,
}

/// Immediate-mode debug wireframe line (rendered in OverlayPass).
#[derive(Debug, Clone, Copy)]
pub struct DebugLine {
    pub start: Vec3,
    pub end: Vec3,
    pub color: [f32; 4],
}

/// Pure data boundary passed from `approx_core` to `approx_render`.
///
/// Reused across frames inside `TripleBuffer<RenderSnapshot>` to avoid per-frame allocations.
#[derive(Debug, Clone, Default)]
pub struct RenderSnapshot {
    pub tick: TickId,
    pub alpha: f32,
    /// Fixed simulation timestep (seconds) used by the render thread for live frame-accurate interpolation.
    pub fixed_dt: f32,
    /// Monotonic publication timestamp (nanoseconds from process start) for live render-thread `alpha`.
    pub published_at_ns: u64,
    pub camera: CameraSnapshot,
    pub instances: Vec<RenderInstance>,
    pub lights: Vec<LightSnapshot>,
    pub debug_lines: Vec<DebugLine>,
}

impl RenderSnapshot {
    pub fn clear(&mut self) {
        self.instances.clear();
        self.lights.clear();
        self.debug_lines.clear();
    }
}

const BACK_INDEX_MASK: usize = 0b11;
const NEW_DATA_BIT: usize = 0b100;

struct TripleBufferInner<T> {
    slots: [UnsafeCell<T>; 3],
    /// Stores `(back_idx | NEW_DATA_BIT)` atomically for lock-free single-producer / single-consumer handoff.
    shared: AtomicUsize,
}

// SAFETY: TripleBuffer enforces SPSC exclusivity: producer owns `write_idx`,
// consumer owns `read_idx`, and `shared` owns the third slot atomically.
unsafe impl<T: Send> Send for TripleBufferInner<T> {}
unsafe impl<T: Send> Sync for TripleBufferInner<T> {}

/// Lock-free single-producer, single-consumer triple buffer for zero-alloc Core -> Render handoff.
pub struct TripleBufferWriter<T> {
    inner: Arc<TripleBufferInner<T>>,
    write_idx: usize,
}

pub struct TripleBufferReader<T> {
    inner: Arc<TripleBufferInner<T>>,
    read_idx: usize,
}

/// Creates a connected `(TripleBufferWriter<T>, TripleBufferReader<T>)` pair.
pub fn triple_buffer<T: Default>() -> (TripleBufferWriter<T>, TripleBufferReader<T>) {
    let inner = Arc::new(TripleBufferInner {
        slots: [
            UnsafeCell::new(T::default()),
            UnsafeCell::new(T::default()),
            UnsafeCell::new(T::default()),
        ],
        shared: AtomicUsize::new(1), // slot 0 = writer, slot 1 = shared/back, slot 2 = reader
    });
    (
        TripleBufferWriter {
            inner: Arc::clone(&inner),
            write_idx: 0,
        },
        TripleBufferReader { inner, read_idx: 2 },
    )
}

impl<T> TripleBufferWriter<T> {
    /// Mutable access to the writer's private slot (reuse buffers via `.clear()`).
    #[inline]
    pub fn back_mut(&mut self) -> &mut T {
        // SAFETY: `write_idx` is exclusively owned by the writer until `publish()`.
        unsafe { &mut *self.inner.slots[self.write_idx].get() }
    }

    /// Atomically publishes the written slot so the reader receives it on next `read()`.
    #[inline]
    pub fn publish(&mut self) {
        let prev = self
            .inner
            .shared
            .swap(self.write_idx | NEW_DATA_BIT, Ordering::AcqRel);
        self.write_idx = prev & BACK_INDEX_MASK;
    }
}

impl<T> TripleBufferReader<T> {
    /// Checks for a newly published snapshot and returns a reference to the latest slot.
    #[inline]
    pub fn read(&mut self) -> &T {
        let current = self.inner.shared.load(Ordering::Acquire);
        if (current & NEW_DATA_BIT) != 0 {
            let prev = self.inner.shared.swap(self.read_idx, Ordering::AcqRel);
            self.read_idx = prev & BACK_INDEX_MASK;
        }
        // SAFETY: `read_idx` is exclusively owned by the reader.
        unsafe { &*self.inner.slots[self.read_idx].get() }
    }

    /// Checks for a newly published snapshot and returns a mutable reference to the reader's private slot.
    #[inline]
    pub fn read_mut(&mut self) -> &mut T {
        let current = self.inner.shared.load(Ordering::Acquire);
        if (current & NEW_DATA_BIT) != 0 {
            let prev = self.inner.shared.swap(self.read_idx, Ordering::AcqRel);
            self.read_idx = prev & BACK_INDEX_MASK;
        }
        // SAFETY: `read_idx` is exclusively owned by the reader.
        unsafe { &mut *self.inner.slots[self.read_idx].get() }
    }
}
