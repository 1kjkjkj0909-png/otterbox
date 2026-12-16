use hecs::{Component, DynamicBundle, Entity, World};

type DeferredOp = Box<dyn FnOnce(&mut World) + Send>;

/// Per-system deferred structural mutation buffer.
///
/// Systems executed in parallel each record into their own `CommandBuffer`.
/// After a scheduler wave finishes, buffers are flushed in strict `SystemId` order
/// to keep entity allocation and mutations 100% deterministic.
#[derive(Default)]
pub struct CommandBuffer {
    ops: Vec<DeferredOp>,
}

impl CommandBuffer {
    pub fn new() -> Self {
        Self { ops: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn spawn<B: DynamicBundle + Send + 'static>(&mut self, bundle: B) {
        self.ops.push(Box::new(move |world| {
            world.spawn(bundle);
        }));
    }

    pub fn despawn(&mut self, entity: Entity) {
        self.ops.push(Box::new(move |world| {
            let _ = world.despawn(entity);
        }));
    }

    pub fn insert_one<T: Component>(&mut self, entity: Entity, component: T) {
        self.ops.push(Box::new(move |world| {
            let _ = world.insert_one(entity, component);
        }));
    }

    pub fn insert<B: DynamicBundle + Send + 'static>(&mut self, entity: Entity, bundle: B) {
        self.ops.push(Box::new(move |world| {
            let _ = world.insert(entity, bundle);
        }));
    }

    pub fn remove_one<T: Component>(&mut self, entity: Entity) {
        self.ops.push(Box::new(move |world| {
            let _ = world.remove_one::<T>(entity);
        }));
    }

    pub fn push<F>(&mut self, op: F)
    where
        F: FnOnce(&mut World) + Send + 'static,
    {
        self.ops.push(Box::new(op));
    }

    pub fn apply(&mut self, world: &mut World) {
        for op in self.ops.drain(..) {
            op(world);
        }
    }
}
