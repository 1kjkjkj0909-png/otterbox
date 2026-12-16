use crate::handle::{MaterialHandle, MeshHandle};
use crate::input::InputLog;
use crate::math::{
    Camera, GlobalTransform, Light, Name, Parent, PrevGlobalTransform, PrevTransform, Transform,
};
use crate::resources::Resources;
use crate::schedule::{ExclusiveSystem, Schedule, ScheduleBuilder, Stage};
use crate::snapshot::{
    ComponentRegistry, SnapshotRing, WorldSnapshot, TYPE_CAMERA, TYPE_GLOBAL_TRANSFORM, TYPE_LIGHT,
    TYPE_MATERIAL_HANDLE, TYPE_MESH_HANDLE, TYPE_NAME, TYPE_PARENT, TYPE_PREV_GLOBAL_TRANSFORM,
    TYPE_PREV_TRANSFORM, TYPE_TRANSFORM,
};
use crate::time::{DeterministicRng, FixedTimestep, TickId};
use glam::Mat4;
use hecs::Entity;
use rayon::prelude::*;
use std::collections::HashMap;

/// Identifier for distinguishing independent worlds in a multi-world process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldId(pub u64);

/// Completely self-contained simulation world (headless-capable, zero GPU/window state).
///
/// Multiple `ApproxWorld`s can coexist and step in parallel inside a single process.
pub struct ApproxWorld {
    pub id: WorldId,
    pub ecs: hecs::World,
    pub resources: Resources,
    pub tick: TickId,
    pub timestep: FixedTimestep,
    pub rng: DeterministicRng,
    pub input_log: InputLog,
    pub snapshots: SnapshotRing,
    pub registry: ComponentRegistry,
}

impl ApproxWorld {
    pub fn new(id: WorldId) -> Self {
        let mut registry = ComponentRegistry::new();
        register_core_components(&mut registry);

        Self {
            id,
            ecs: hecs::World::new(),
            resources: Resources::new(),
            tick: TickId(0),
            timestep: FixedTimestep::default(),
            rng: DeterministicRng::default(),
            input_log: InputLog::new(256),
            snapshots: SnapshotRing::new(64),
            registry,
        }
    }

    pub fn with_seed(mut self, seed: u64) -> Self {
        self.rng = DeterministicRng::new(seed);
        self
    }

    pub fn with_hz(mut self, hz: f32) -> Self {
        self.timestep = FixedTimestep::from_hz(hz);
        self
    }

    pub fn with_snapshot_capacity(mut self, capacity: usize) -> Self {
        self.snapshots = SnapshotRing::new(capacity);
        self
    }

    /// Captures a complete deterministic snapshot of the current tick.
    pub fn take_snapshot(&self) -> WorldSnapshot {
        self.registry
            .capture(self.tick, &self.rng, &self.ecs, &self.resources)
    }

    /// Captures and stores the current tick snapshot in the ring buffer, returning its FNV-1a hash.
    pub fn record_snapshot(&mut self) -> Result<u64, postcard::Error> {
        let snap = self.take_snapshot();
        self.snapshots.store(&snap)
    }

    /// Restores the entire world state (ECS, RNG, registered resources, tick) from a snapshot.
    pub fn restore_snapshot(&mut self, snapshot: &WorldSnapshot) -> Result<(), String> {
        self.registry
            .restore(snapshot, &mut self.rng, &mut self.ecs, &mut self.resources)?;
        self.tick = snapshot.tick;
        Ok(())
    }

    /// Rolls back to a previously recorded tick stored in `SnapshotRing`.
    pub fn rollback_to(&mut self, tick: TickId) -> Result<(), String> {
        let snap = self
            .snapshots
            .load(tick)
            .ok_or_else(|| format!("Snapshot for tick {} not found in ring buffer", tick.0))?;
        self.restore_snapshot(&snap)
    }

    /// Deterministic 64-bit hash of the current world state.
    pub fn state_hash(&self) -> u64 {
        self.take_snapshot().state_hash()
    }
}

/// Registers built-in core components for snapshots & rollback.
pub fn register_core_components(registry: &mut ComponentRegistry) {
    registry.register_component::<Transform>(TYPE_TRANSFORM);
    registry.register_component::<PrevTransform>(TYPE_PREV_TRANSFORM);
    registry.register_component::<GlobalTransform>(TYPE_GLOBAL_TRANSFORM);
    registry.register_component::<PrevGlobalTransform>(TYPE_PREV_GLOBAL_TRANSFORM);
    registry.register_component::<Parent>(TYPE_PARENT);
    registry.register_component::<Camera>(TYPE_CAMERA);
    registry.register_component::<Light>(TYPE_LIGHT);
    registry.register_component::<MeshHandle>(TYPE_MESH_HANDLE);
    registry.register_component::<MaterialHandle>(TYPE_MATERIAL_HANDLE);
    registry.register_component::<Name>(TYPE_NAME);
}

/// Modular engine plugin interface (inspired by `shallot` and Bevy).
///
/// Plugins are the building blocks of `approximate`: attach them to either
/// a headless [`SimulationBuilder`] (for servers/tests) or [`approx_app::App`] (for windowed games).
pub trait Plugin: Send + 'static {
    fn name(&self) -> &'static str;
    fn build(&self, world: &mut ApproxWorld, schedule: &mut ScheduleBuilder);
}

/// Fluent builder for constructing a headless modular [`Simulation`] (`ApproxWorld` + compiled [`Schedule`]).
pub struct SimulationBuilder {
    pub world: ApproxWorld,
    pub schedule: ScheduleBuilder,
    plugins_added: Vec<&'static str>,
}

impl SimulationBuilder {
    /// Creates a new builder with [`CorePlugin`] already installed.
    pub fn new(id: WorldId) -> Self {
        let mut world = ApproxWorld::new(id);
        let mut schedule = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut schedule);
        Self {
            world,
            schedule,
            plugins_added: vec![CorePlugin.name()],
        }
    }

    pub fn with_seed(mut self, seed: u64) -> Self {
        self.world = self.world.with_seed(seed);
        self
    }

    pub fn with_hz(mut self, hz: f32) -> Self {
        self.world = self.world.with_hz(hz);
        self
    }

    pub fn with_snapshot_capacity(mut self, capacity: usize) -> Self {
        self.world = self.world.with_snapshot_capacity(capacity);
        self
    }

    /// Installs a modular [`Plugin`] into this world & schedule.
    pub fn add_plugin<P: Plugin>(mut self, plugin: P) -> Self {
        let pname = plugin.name();
        plugin.build(&mut self.world, &mut self.schedule);
        self.plugins_added.push(pname);
        self
    }

    /// Inserts a world resource directly.
    pub fn insert_resource<T: Send + Sync + 'static>(mut self, resource: T) -> Self {
        self.world.resources.insert(resource);
        self
    }

    /// Compiles the DAG schedule and returns a ready-to-step headless [`Simulation`].
    pub fn build(self) -> Simulation {
        Simulation {
            world: self.world,
            schedule: self.schedule.build(),
            plugins: self.plugins_added,
        }
    }
}

/// Self-contained headless simulation combining an [`ApproxWorld`] and its compiled [`Schedule`].
pub struct Simulation {
    pub world: ApproxWorld,
    pub schedule: Schedule,
    pub plugins: Vec<&'static str>,
}

impl Simulation {
    pub fn builder(id: WorldId) -> SimulationBuilder {
        SimulationBuilder::new(id)
    }

    /// Advances the simulation by one fixed tick.
    pub fn step(&mut self, run_extract: bool) {
        self.schedule.run_tick(&mut self.world, run_extract);
    }

    /// Advances the simulation by `n` fixed ticks.
    pub fn step_n(&mut self, ticks: u64, run_extract: bool) {
        for _ in 0..ticks {
            self.schedule.run_tick(&mut self.world, run_extract);
        }
    }
}

/// Marker resource set by `approx_app` when `SavePrevTransformsSystem::save_all` was already
/// invoked before a per-tick camera/input hook so `Stage::Input` does not overwrite `PrevTransform`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PrevTransformsSavedThisTick(pub bool);

/// Saves `PrevTransform` at the start of every tick (Input stage) for smooth interpolation.
pub struct SavePrevTransformsSystem;

impl SavePrevTransformsSystem {
    /// Captures current `Transform` into `PrevTransform` and `GlobalTransform` into
    /// `PrevGlobalTransform` for all entities.
    pub fn save_all(world: &mut ApproxWorld) {
        let mut missing_prev = Vec::new();
        for (entity, transform) in world.ecs.query::<&Transform>().iter() {
            if let Ok(mut prev) = world.ecs.get::<&mut PrevTransform>(entity) {
                prev.0 = *transform;
            } else {
                missing_prev.push((entity, *transform));
            }
        }
        for (entity, transform) in missing_prev {
            let _ = world.ecs.insert_one(entity, PrevTransform(transform));
        }

        let mut missing_prev_global = Vec::new();
        for (entity, gt) in world.ecs.query::<&GlobalTransform>().iter() {
            if let Ok(mut pg) = world.ecs.get::<&mut PrevGlobalTransform>(entity) {
                pg.0 = gt.0;
            } else {
                missing_prev_global.push((entity, gt.0));
            }
        }
        for (entity, mat) in missing_prev_global {
            let _ = world.ecs.insert_one(entity, PrevGlobalTransform(mat));
        }
    }
}

impl ExclusiveSystem for SavePrevTransformsSystem {
    fn name(&self) -> &'static str {
        "core::save_prev_transforms"
    }

    fn run_exclusive(&mut self, world: &mut ApproxWorld) {
        if let Some(flag) = world.resources.get_mut::<PrevTransformsSavedThisTick>() {
            if flag.0 {
                flag.0 = false;
                return;
            }
        }
        Self::save_all(world);
    }
}

/// Propagates `Transform` + optional `Parent` hierarchy into `GlobalTransform`.
pub struct PropagateTransformsSystem;

impl ExclusiveSystem for PropagateTransformsSystem {
    fn name(&self) -> &'static str {
        "core::propagate_transforms"
    }

    fn run_exclusive(&mut self, world: &mut ApproxWorld) {
        let mut local_mats: HashMap<Entity, Mat4> = HashMap::new();
        let mut parents: HashMap<Entity, Entity> = HashMap::new();
        let mut entities: Vec<Entity> = Vec::new();

        for (entity, transform) in world.ecs.query::<&Transform>().iter() {
            local_mats.insert(entity, transform.to_matrix());
            entities.push(entity);
        }
        for (entity, parent) in world.ecs.query::<&Parent>().iter() {
            parents.insert(entity, parent.0);
        }

        // Resolve world matrices with memoization (handles arbitrary depth safely).
        let mut globals: HashMap<Entity, Mat4> = HashMap::with_capacity(entities.len());
        fn resolve(
            e: Entity,
            local_mats: &HashMap<Entity, Mat4>,
            parents: &HashMap<Entity, Entity>,
            globals: &mut HashMap<Entity, Mat4>,
            depth: u32,
        ) -> Mat4 {
            if let Some(&m) = globals.get(&e) {
                return m;
            }
            let local = local_mats.get(&e).copied().unwrap_or(Mat4::IDENTITY);
            let world_mat = if depth < 64 {
                if let Some(&p) = parents.get(&e) {
                    resolve(p, local_mats, parents, globals, depth + 1) * local
                } else {
                    local
                }
            } else {
                local
            };
            globals.insert(e, world_mat);
            world_mat
        }

        for &entity in &entities {
            resolve(entity, &local_mats, &parents, &mut globals, 0);
        }

        let mut missing_global = Vec::new();
        for (&entity, &mat) in &globals {
            if let Ok(mut gt) = world.ecs.get::<&mut GlobalTransform>(entity) {
                gt.0 = mat;
            } else {
                missing_global.push((entity, GlobalTransform(mat)));
            }
        }
        for (entity, gt) in missing_global {
            let _ = world.ecs.insert_one(entity, gt);
        }
    }
}

/// Core plugin registering transform snapshot & hierarchy propagation systems.
pub struct CorePlugin;

impl Plugin for CorePlugin {
    fn name(&self) -> &'static str {
        "CorePlugin"
    }

    fn build(&self, _world: &mut ApproxWorld, schedule: &mut ScheduleBuilder) {
        schedule.add_exclusive(Stage::Input, SavePrevTransformsSystem);
        schedule.add_exclusive(Stage::Transform, PropagateTransformsSystem);
    }
}

/// Steps multiple independent `(ApproxWorld, Schedule)` pairs in parallel across CPU cores.
pub fn step_worlds_parallel(worlds: &mut [(&mut ApproxWorld, &mut Schedule)], run_extract: bool) {
    worlds.par_iter_mut().for_each(|(world, schedule)| {
        schedule.run_tick(world, run_extract);
    });
}
