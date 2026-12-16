use crate::commands::CommandBuffer;
use crate::input::InputLog;
use crate::time::TickId;
use crate::world::ApproxWorld;
use hecs::{Query, QueryBorrow};
use std::any::TypeId;
use std::collections::HashSet;

/// Fixed ordered stages executed inside each simulation tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Stage {
    Input = 0,
    Gameplay = 1,
    Physics = 2,
    PostPhysics = 3,
    Transform = 4,
    Extract = 5,
}

impl Stage {
    pub const ALL: [Stage; 6] = [
        Stage::Input,
        Stage::Gameplay,
        Stage::Physics,
        Stage::PostPhysics,
        Stage::Transform,
        Stage::Extract,
    ];
}

/// Stable identifier assigned to each registered system inside a `Schedule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SystemId(pub usize);

/// Declares component & resource reads/writes for a system so the DAG scheduler
/// can parallelize non-conflicting systems safely.
#[derive(Debug, Clone, Default)]
pub struct Access {
    pub comp_reads: HashSet<TypeId>,
    pub comp_writes: HashSet<TypeId>,
    pub res_reads: HashSet<TypeId>,
    pub res_writes: HashSet<TypeId>,
    /// If true, system receives `&mut ApproxWorld` and runs alone in its wave.
    pub exclusive: bool,
}

impl Access {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn exclusive() -> Self {
        Self {
            exclusive: true,
            ..Self::default()
        }
    }

    pub fn read_component<T: 'static>(mut self) -> Self {
        self.comp_reads.insert(TypeId::of::<T>());
        self
    }

    pub fn write_component<T: 'static>(mut self) -> Self {
        self.comp_writes.insert(TypeId::of::<T>());
        self
    }

    pub fn read_resource<T: 'static>(mut self) -> Self {
        self.res_reads.insert(TypeId::of::<T>());
        self
    }

    pub fn write_resource<T: 'static>(mut self) -> Self {
        self.res_writes.insert(TypeId::of::<T>());
        self
    }

    /// Returns `true` if two systems cannot run concurrently in the same wave.
    pub fn conflicts_with(&self, other: &Self) -> bool {
        if self.exclusive || other.exclusive {
            return true;
        }
        if sets_intersect(&self.comp_writes, &other.comp_writes)
            || sets_intersect(&self.comp_writes, &other.comp_reads)
            || sets_intersect(&self.comp_reads, &other.comp_writes)
        {
            return true;
        }
        if sets_intersect(&self.res_writes, &other.res_writes)
            || sets_intersect(&self.res_writes, &other.res_reads)
            || sets_intersect(&self.res_reads, &other.res_writes)
        {
            return true;
        }
        false
    }
}

fn sets_intersect(a: &HashSet<TypeId>, b: &HashSet<TypeId>) -> bool {
    if a.len() <= b.len() {
        a.iter().any(|t| b.contains(t))
    } else {
        b.iter().any(|t| a.contains(t))
    }
}

/// Scoped execution context provided to parallel systems inside a verified scheduler wave.
pub struct SystemContext<'w> {
    world: &'w ApproxWorld,
    access: &'w Access,
    pub commands: &'w mut CommandBuffer,
}

impl<'w> SystemContext<'w> {
    #[inline]
    pub fn tick(&self) -> TickId {
        self.world.tick
    }

    #[inline]
    pub fn fixed_dt(&self) -> f32 {
        self.world.timestep.fixed_dt
    }

    #[inline]
    pub fn input_log(&self) -> &'w InputLog {
        &self.world.input_log
    }

    /// Queries the underlying `hecs::World` safely (hecs uses atomic per-column borrow tracking).
    #[inline]
    pub fn query<Q: Query>(&self) -> QueryBorrow<'w, Q> {
        self.world.ecs.query::<Q>()
    }

    /// Direct immutable access to `hecs::World` (e.g., `get::<&T>(entity)`).
    #[inline]
    pub fn ecs(&self) -> &'w hecs::World {
        &self.world.ecs
    }

    /// Reads a resource declared in `Access::read_resource::<T>()` (or `write_resource::<T>()`).
    pub fn res<T: Send + Sync + 'static>(&self) -> Option<&'w T> {
        let tid = TypeId::of::<T>();
        debug_assert!(
            self.access.res_reads.contains(&tid) || self.access.res_writes.contains(&tid),
            "System tried to read undeclared resource {}",
            std::any::type_name::<T>()
        );
        // SAFETY: Scheduler guarantees no concurrent mutable borrow of `T` in this wave.
        unsafe { self.world.resources.get_ref_unchecked::<T>() }
    }

    /// Mutably borrows a resource declared in `Access::write_resource::<T>()`.
    pub fn res_mut<T: Send + Sync + 'static>(&mut self) -> Option<&'w mut T> {
        let tid = TypeId::of::<T>();
        debug_assert!(
            self.access.res_writes.contains(&tid),
            "System tried to mutably borrow undeclared resource {}",
            std::any::type_name::<T>()
        );
        // SAFETY: Scheduler guarantees exclusive access to resource `T` within this wave.
        unsafe { self.world.resources.get_mut_unchecked::<T>() }
    }
}

/// Parallel ECS system scheduled according to its declared `Access`.
pub trait System: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn access(&self) -> Access;
    fn run(&mut self, ctx: &mut SystemContext<'_>);
}

/// Exclusive system that receives `&mut ApproxWorld` directly (runs alone in its wave).
pub trait ExclusiveSystem: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn run_exclusive(&mut self, world: &mut ApproxWorld);
}

/// Closure-backed parallel system helper.
pub struct FnSystem<F> {
    name: &'static str,
    access: Access,
    func: F,
}

impl<F> FnSystem<F>
where
    F: FnMut(&mut SystemContext<'_>) + Send + Sync + 'static,
{
    pub fn new(name: &'static str, access: Access, func: F) -> Self {
        Self { name, access, func }
    }
}

impl<F> System for FnSystem<F>
where
    F: FnMut(&mut SystemContext<'_>) + Send + Sync + 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn access(&self) -> Access {
        self.access.clone()
    }

    fn run(&mut self, ctx: &mut SystemContext<'_>) {
        (self.func)(ctx);
    }
}

/// Closure-backed exclusive system helper.
pub struct FnExclusiveSystem<F> {
    name: &'static str,
    func: F,
}

impl<F> FnExclusiveSystem<F>
where
    F: FnMut(&mut ApproxWorld) + Send + Sync + 'static,
{
    pub fn new(name: &'static str, func: F) -> Self {
        Self { name, func }
    }
}

impl<F> ExclusiveSystem for FnExclusiveSystem<F>
where
    F: FnMut(&mut ApproxWorld) + Send + Sync + 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn run_exclusive(&mut self, world: &mut ApproxWorld) {
        (self.func)(world);
    }
}

enum SystemKind {
    Parallel {
        system: Box<dyn System>,
        access: Box<Access>,
        commands: CommandBuffer,
    },
    Exclusive {
        system: Box<dyn ExclusiveSystem>,
    },
}

struct RegisteredSystem {
    _id: SystemId,
    name: &'static str,
    stage: Stage,
    kind: SystemKind,
    explicit_after: Vec<SystemId>,
}

impl RegisteredSystem {
    fn access(&self) -> Access {
        match &self.kind {
            SystemKind::Parallel { access, .. } => (**access).clone(),
            SystemKind::Exclusive { .. } => Access::exclusive(),
        }
    }
}

/// Builder for constructing a compiled multithreaded DAG `Schedule`.
#[derive(Default)]
pub struct ScheduleBuilder {
    systems: Vec<RegisteredSystem>,
}

impl ScheduleBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_system<S: System>(&mut self, stage: Stage, system: S) -> SystemId {
        let id = SystemId(self.systems.len());
        let name = system.name();
        let access = system.access();
        self.systems.push(RegisteredSystem {
            _id: id,
            name,
            stage,
            kind: SystemKind::Parallel {
                system: Box::new(system),
                access: Box::new(access),
                commands: CommandBuffer::new(),
            },
            explicit_after: Vec::new(),
        });
        id
    }

    pub fn add_fn<F>(&mut self, stage: Stage, name: &'static str, access: Access, func: F) -> SystemId
    where
        F: FnMut(&mut SystemContext<'_>) + Send + Sync + 'static,
    {
        self.add_system(stage, FnSystem::new(name, access, func))
    }

    pub fn add_exclusive<S: ExclusiveSystem>(&mut self, stage: Stage, system: S) -> SystemId {
        let id = SystemId(self.systems.len());
        let name = system.name();
        self.systems.push(RegisteredSystem {
            _id: id,
            name,
            stage,
            kind: SystemKind::Exclusive {
                system: Box::new(system),
            },
            explicit_after: Vec::new(),
        });
        id
    }

    pub fn add_exclusive_fn<F>(&mut self, stage: Stage, name: &'static str, func: F) -> SystemId
    where
        F: FnMut(&mut ApproxWorld) + Send + Sync + 'static,
    {
        self.add_exclusive(stage, FnExclusiveSystem::new(name, func))
    }

    /// Adds an explicit ordering edge: `before` must execute before `after` (same stage).
    pub fn order(&mut self, before: SystemId, after: SystemId) -> &mut Self {
        assert_ne!(before, after, "System cannot depend on itself");
        assert_eq!(
            self.systems[before.0].stage, self.systems[after.0].stage,
            "Explicit ordering is only valid between systems in the same stage"
        );
        self.systems[after.0].explicit_after.push(before);
        self
    }

    /// Compiles conflict graphs per stage into parallel execution waves.
    ///
    /// Panics if explicit dependencies form a cycle.
    pub fn build(self) -> Schedule {
        let mut stage_waves: [Vec<Vec<usize>>; 6] = Default::default();

        for stage in Stage::ALL {
            let indices: Vec<usize> = self
                .systems
                .iter()
                .enumerate()
                .filter(|(_, s)| s.stage == stage)
                .map(|(i, _)| i)
                .collect();

            if indices.is_empty() {
                continue;
            }

            let waves = build_stage_waves(&self.systems, &indices);
            stage_waves[stage as usize] = waves;
        }

        Schedule {
            systems: self.systems,
            stage_waves,
        }
    }
}

/// Partitions a stage's systems into deterministic parallel waves respecting both
/// explicit `before/after` edges and automatic `Access` conflict edges.
fn build_stage_waves(systems: &[RegisteredSystem], stage_indices: &[usize]) -> Vec<Vec<usize>> {
    let n = stage_indices.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];

    // Map global SystemId -> local index in `stage_indices`.
    let local_of = |sys_id: SystemId| -> usize {
        stage_indices
            .iter()
            .position(|&g| g == sys_id.0)
            .expect("dependency must be in same stage")
    };

    // 1) Explicit ordering edges.
    for (dst_local, &dst_global) in stage_indices.iter().enumerate() {
        for &src_id in &systems[dst_global].explicit_after {
            let src_local = local_of(src_id);
            if !adj[src_local].contains(&dst_local) {
                adj[src_local].push(dst_local);
                in_degree[dst_local] += 1;
            }
        }
    }

    // Verify no cycles in explicit edges before adding conflict edges.
    let mut explicit_topo = Vec::with_capacity(n);
    {
        let mut deg = in_degree.clone();
        let mut ready: Vec<usize> = (0..n).filter(|&i| deg[i] == 0).collect();
        while !ready.is_empty() {
            ready.sort_unstable();
            let u = ready.remove(0);
            explicit_topo.push(u);
            for &v in &adj[u] {
                deg[v] -= 1;
                if deg[v] == 0 {
                    ready.push(v);
                }
            }
        }
        assert_eq!(
            explicit_topo.len(),
            n,
            "Cycle detected in explicit system ordering!"
        );
    }

    // 2) Greedy level assignment respecting both explicit edges and resource/component conflicts.
    // Processes systems in deterministic topological order so results never vary between runs.
    let mut waves: Vec<Vec<usize>> = Vec::new();
    let mut assigned_wave: Vec<usize> = vec![0; n];

    for &local in &explicit_topo {
        let global = stage_indices[local];
        let access = systems[global].access();

        // Must be placed strictly after every explicit predecessor.
        let mut min_wave = 0usize;
        for &pred_id in &systems[global].explicit_after {
            let pred_local = local_of(pred_id);
            min_wave = min_wave.max(assigned_wave[pred_local] + 1);
        }

        // Find the earliest wave >= min_wave with no conflicts against existing members.
        let mut chosen = None;
        for (w_idx, wave) in waves.iter().enumerate().skip(min_wave) {
            let conflicts = wave
                .iter()
                .any(|&other_global| access.conflicts_with(&systems[other_global].access()));
            if !conflicts {
                chosen = Some(w_idx);
                break;
            }
        }

        let target_wave = match chosen {
            Some(idx) => idx,
            None => {
                waves.push(Vec::new());
                waves.len() - 1
            }
        };

        waves[target_wave].push(global);
        assigned_wave[local] = target_wave;
    }

    // Keep each wave sorted by SystemId for 100% deterministic CommandBuffer flushing.
    for wave in &mut waves {
        wave.sort_unstable();
    }

    waves
}

/// Compiled multithreaded simulation schedule.
pub struct Schedule {
    systems: Vec<RegisteredSystem>,
    stage_waves: [Vec<Vec<usize>>; 6],
}

impl Schedule {
    /// Returns compiled parallel waves per stage (useful for diagnostics & tests).
    pub fn stage_waves(&self, stage: Stage) -> &[Vec<usize>] {
        &self.stage_waves[stage as usize]
    }

    /// Returns human-readable system name for a given index.
    pub fn system_name(&self, idx: usize) -> &'static str {
        self.systems[idx].name
    }

    /// Formats the compiled DAG stage waves for diagnostics & parallelism inspection.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        for stage in Stage::ALL {
            let waves = &self.stage_waves[stage as usize];
            if waves.is_empty() {
                continue;
            }
            out.push_str(&format!("{stage:?}:\n"));
            for (wi, wave) in waves.iter().enumerate() {
                let names: Vec<&str> = wave.iter().map(|&idx| self.systems[idx].name).collect();
                let mode = if wave.len() > 1 { "parallel" } else { "serial" };
                out.push_str(&format!("  wave {wi} ({mode}): [{}]\n", names.join(", ")));
            }
        }
        out
    }

    /// Executes a single full fixed tick (all stages, optionally skipping `Extract` during rollback).
    pub fn run_tick(&mut self, world: &mut ApproxWorld, run_extract: bool) {
        for stage in Stage::ALL {
            if stage == Stage::Extract && !run_extract {
                continue;
            }
            self.run_stage(stage, world);
        }
        world.tick = world.tick.next();
    }

    /// Executes all waves of a single stage.
    pub fn run_stage(&mut self, stage: Stage, world: &mut ApproxWorld) {
        let wave_count = self.stage_waves[stage as usize].len();
        for w_idx in 0..wave_count {
            let wave = &self.stage_waves[stage as usize][w_idx];
            if wave.is_empty() {
                continue;
            }

            // Single system fast path (also handles exclusive systems without rayon overhead).
            if wave.len() == 1 {
                let sys_idx = wave[0];
                match &mut self.systems[sys_idx].kind {
                    SystemKind::Exclusive { system } => {
                        system.run_exclusive(world);
                    }
                    SystemKind::Parallel {
                        system,
                        access,
                        commands,
                    } => {
                        {
                            let mut ctx = SystemContext {
                                world,
                                access,
                                commands,
                            };
                            system.run(&mut ctx);
                        }
                        if !commands.is_empty() {
                            commands.apply(&mut world.ecs);
                        }
                    }
                }
                continue;
            }

            // Multi-system parallel wave via `rayon::scope`.
            // All systems in a multi-system wave are guaranteed non-exclusive & non-conflicting.
            let sys_ptrs: Vec<*mut RegisteredSystem> = {
                let base = self.systems.as_mut_ptr();
                wave.iter()
                    .map(|&idx| {
                        // SAFETY: Indices in `wave` are unique and in-bounds.
                        unsafe { base.add(idx) }
                    })
                    .collect()
            };

            let world_ref: &ApproxWorld = &*world;

            // Wrap raw pointers in a Send newtype since indices are disjoint.
            #[derive(Clone, Copy)]
            struct SendPtr(*mut RegisteredSystem);
            impl SendPtr {
                #[inline]
                fn as_ptr(self) -> *mut RegisteredSystem {
                    self.0
                }
            }
            // SAFETY: Each task operates on a distinct index of `self.systems`, and
            // `Schedule::build` verified that resource/component accesses do not conflict.
            unsafe impl Send for SendPtr {}

            let send_ptrs: Vec<SendPtr> = sys_ptrs.into_iter().map(SendPtr).collect();

            rayon::scope(|scope| {
                for ptr in send_ptrs {
                    scope.spawn(move |_| {
                        // SAFETY: Disjoint mutable access into `self.systems`.
                        let reg = unsafe { &mut *ptr.as_ptr() };
                        match &mut reg.kind {
                            SystemKind::Parallel {
                                system,
                                access,
                                commands,
                            } => {
                                let mut ctx = SystemContext {
                                    world: world_ref,
                                    access,
                                    commands,
                                };
                                system.run(&mut ctx);
                            }
                            SystemKind::Exclusive { .. } => {
                                unreachable!("Exclusive system cannot share a parallel wave");
                            }
                        }
                    });
                }
            });

            // Flush CommandBuffers strictly in sorted SystemId order for determinism!
            for &sys_idx in wave {
                if let SystemKind::Parallel { commands, .. } = &mut self.systems[sys_idx].kind {
                    if !commands.is_empty() {
                        commands.apply(&mut world.ecs);
                    }
                }
            }
        }
    }
}
