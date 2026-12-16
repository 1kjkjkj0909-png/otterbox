use crate::components::{
    Collider, ColliderShape, CollisionEvent, ExternalForce, RaycastHit, RigidBody, RigidBodyType,
    SpatialQueryFilter, Velocity,
};
use approx_core::{Events, Transform};
use glam::{Quat, Vec3};
use hecs::{Entity, World};
use rapier3d::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[inline]
fn to_na_vec(v: Vec3) -> Vector<Real> {
    vector![v.x, v.y, v.z]
}

#[inline]
fn to_na_point(v: Vec3) -> Point<Real> {
    point![v.x, v.y, v.z]
}

#[inline]
fn to_glam_vec(v: &Vector<Real>) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

#[inline]
fn to_na_iso(t: &Transform) -> Isometry<Real> {
    let q = t.rotation.normalize();
    let quat = nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
        q.w, q.x, q.y, q.z,
    ));
    Isometry::from_parts(Translation::new(t.position.x, t.position.y, t.position.z), quat)
}

#[inline]
fn to_glam_quat(q: &nalgebra::UnitQuaternion<Real>) -> Quat {
    let raw = q.quaternion();
    Quat::from_xyzw(raw.i, raw.j, raw.k, raw.w).normalize()
}

#[inline]
fn vec3_bit_eq(a: Vec3, b: Vec3) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.z.to_bits() == b.z.to_bits()
}

/// Serializable surrogate for [`PhysicsWorld`] that automatically rebuilds `query_pipeline`
/// right after deserialization so spatial queries immediately work after snapshot rollback.
#[derive(Deserialize)]
struct PhysicsWorldSerde {
    gravity: [f32; 3],
    integration_parameters: IntegrationParameters,
    island_manager: IslandManager,
    broad_phase: DefaultBroadPhase,
    narrow_phase: NarrowPhase,
    rigid_body_set: RigidBodySet,
    collider_set: ColliderSet,
    impulse_joint_set: ImpulseJointSet,
    multibody_joint_set: MultibodyJointSet,
    ccd_solver: CCDSolver,
    entity_to_body: BTreeMap<u64, RigidBodyHandle>,
    entity_to_collider: BTreeMap<u64, ColliderHandle>,
    collider_to_entity: BTreeMap<(u32, u32), u64>,
}

impl From<PhysicsWorldSerde> for PhysicsWorld {
    fn from(raw: PhysicsWorldSerde) -> Self {
        let mut query_pipeline = QueryPipeline::new();
        query_pipeline.update(&raw.collider_set);
        Self {
            gravity: raw.gravity,
            integration_parameters: raw.integration_parameters,
            physics_pipeline: PhysicsPipeline::new(),
            island_manager: raw.island_manager,
            broad_phase: raw.broad_phase,
            narrow_phase: raw.narrow_phase,
            rigid_body_set: raw.rigid_body_set,
            collider_set: raw.collider_set,
            impulse_joint_set: raw.impulse_joint_set,
            multibody_joint_set: raw.multibody_joint_set,
            ccd_solver: raw.ccd_solver,
            query_pipeline,
            entity_to_body: raw.entity_to_body,
            entity_to_collider: raw.entity_to_collider,
            collider_to_entity: raw.collider_to_entity,
        }
    }
}

/// Self-contained deterministic 3D physics state stored as an ECS resource inside an `ApproxWorld`.
///
/// Fully serializable via `serde`/`postcard` so `WorldSnapshot` captures & restores exact
/// Rapier solver islands, warmstart impulses, and entity-to-handle mappings.
#[derive(Serialize, Deserialize)]
#[serde(from = "PhysicsWorldSerde")]
pub struct PhysicsWorld {
    pub gravity: [f32; 3],
    pub integration_parameters: IntegrationParameters,
    #[serde(skip)]
    physics_pipeline: PhysicsPipeline,
    pub island_manager: IslandManager,
    pub broad_phase: DefaultBroadPhase,
    pub narrow_phase: NarrowPhase,
    pub rigid_body_set: RigidBodySet,
    pub collider_set: ColliderSet,
    pub impulse_joint_set: ImpulseJointSet,
    pub multibody_joint_set: MultibodyJointSet,
    pub ccd_solver: CCDSolver,
    #[serde(skip)]
    query_pipeline: QueryPipeline,
    /// Deterministic Entity-bits -> RigidBodyHandle map.
    entity_to_body: BTreeMap<u64, RigidBodyHandle>,
    /// Deterministic Entity-bits -> ColliderHandle map.
    entity_to_collider: BTreeMap<u64, ColliderHandle>,
    /// Deterministic ColliderHandle raw-parts -> Entity-bits lookup.
    collider_to_entity: BTreeMap<(u32, u32), u64>,
}

impl Default for PhysicsWorld {
    fn default() -> Self {
        Self::new(Vec3::new(0.0, -9.81, 0.0))
    }
}

impl PhysicsWorld {
    pub fn new(gravity: Vec3) -> Self {
        Self {
            gravity: gravity.to_array(),
            integration_parameters: IntegrationParameters::default(),
            physics_pipeline: PhysicsPipeline::new(),
            island_manager: IslandManager::new(),
            broad_phase: DefaultBroadPhase::new(),
            narrow_phase: NarrowPhase::new(),
            rigid_body_set: RigidBodySet::new(),
            collider_set: ColliderSet::new(),
            impulse_joint_set: ImpulseJointSet::new(),
            multibody_joint_set: MultibodyJointSet::new(),
            ccd_solver: CCDSolver::new(),
            query_pipeline: QueryPipeline::new(),
            entity_to_body: BTreeMap::new(),
            entity_to_collider: BTreeMap::new(),
            collider_to_entity: BTreeMap::new(),
        }
    }

    pub fn body_handle(&self, entity: Entity) -> Option<RigidBodyHandle> {
        self.entity_to_body.get(&entity.to_bits().get()).copied()
    }

    pub fn collider_handle(&self, entity: Entity) -> Option<ColliderHandle> {
        self.entity_to_collider
            .get(&entity.to_bits().get())
            .copied()
    }

    /// Returns `true` if the entity's rigid body is currently asleep in Rapier's island manager.
    pub fn is_sleeping(&self, entity: Entity) -> bool {
        self.body_handle(entity)
            .and_then(|h| self.rigid_body_set.get(h))
            .map(|b| b.is_sleeping())
            .unwrap_or(false)
    }

    /// Directly synchronizes a rigid body's pose inside Rapier (useful for teleports).
    pub fn set_body_transform(&mut self, entity: Entity, pos: Vec3, rot: Quat) {
        if let Some(handle) = self.body_handle(entity) {
            if let Some(body) = self.rigid_body_set.get_mut(handle) {
                let tf = Transform {
                    position: pos,
                    rotation: rot.normalize(),
                    scale: Vec3::ONE,
                };
                body.set_position(to_na_iso(&tf), true);
            }
        }
    }

    /// Directly applies a one-shot linear impulse to a rigid body inside Rapier.
    pub fn apply_impulse(&mut self, entity: Entity, impulse: Vec3) {
        if let Some(handle) = self.body_handle(entity) {
            if let Some(body) = self.rigid_body_set.get_mut(handle) {
                body.apply_impulse(to_na_vec(impulse), true);
            }
        }
    }

    /// Directly synchronizes a rigid body's pose and velocity inside Rapier (used by network
    /// reconciliation & remote snapshot interpolation so Rapier never overwrites synced state).
    pub fn set_body_state(
        &mut self,
        entity: Entity,
        pos: Vec3,
        rot: Quat,
        linvel: Vec3,
        angvel: Vec3,
    ) {
        if let Some(handle) = self.body_handle(entity) {
            if let Some(body) = self.rigid_body_set.get_mut(handle) {
                let tf = Transform {
                    position: pos,
                    rotation: rot.normalize(),
                    scale: Vec3::ONE,
                };
                body.set_position(to_na_iso(&tf), true);
                body.set_linvel(to_na_vec(linvel), true);
                body.set_angvel(to_na_vec(angvel), true);
            }
        }
    }

    /// Synchronizes ECS entities into Rapier, steps deterministically by `dt`, writes back
    /// `Transform` & `Velocity`, and returns deterministic sorted `CollisionEvent`s.
    pub fn sync_and_step(&mut self, ecs: &mut World, dt: f32) -> Vec<CollisionEvent> {
        self.integration_parameters.dt = dt;

        // 1) Collect current ECS physics entities in strictly sorted Entity-bits order for determinism.
        let mut live_bodies: BTreeSet<u64> = BTreeSet::new();
        let mut body_entities: Vec<(u64, Entity, RigidBody, Transform)> = Vec::new();
        for (entity, (rb, tf)) in ecs.query::<(&RigidBody, &Transform)>().iter() {
            let bits = entity.to_bits().get();
            live_bodies.insert(bits);
            body_entities.push((bits, entity, *rb, *tf));
        }
        body_entities.sort_by_key(|&(bits, _, _, _)| bits);

        let mut live_colliders: BTreeSet<u64> = BTreeSet::new();
        let mut collider_entities: Vec<(u64, Entity, Collider, Transform)> = Vec::new();
        for (entity, (col, tf)) in ecs.query::<(&Collider, &Transform)>().iter() {
            let bits = entity.to_bits().get();
            live_colliders.insert(bits);
            collider_entities.push((bits, entity, *col, *tf));
        }
        collider_entities.sort_by_key(|&(bits, _, _, _)| bits);

        // 2) Remove Rapier bodies/colliders whose ECS entities were despawned.
        let stale_bodies: Vec<u64> = self
            .entity_to_body
            .keys()
            .copied()
            .filter(|b| !live_bodies.contains(b))
            .collect();
        for bits in stale_bodies {
            if let Some(handle) = self.entity_to_body.remove(&bits) {
                self.rigid_body_set.remove(
                    handle,
                    &mut self.island_manager,
                    &mut self.collider_set,
                    &mut self.impulse_joint_set,
                    &mut self.multibody_joint_set,
                    true,
                );
            }
            if let Some(ch) = self.entity_to_collider.remove(&bits) {
                self.collider_to_entity.remove(&ch.into_raw_parts());
            }
        }

        let stale_colliders: Vec<u64> = self
            .entity_to_collider
            .keys()
            .copied()
            .filter(|b| !live_colliders.contains(b))
            .collect();
        for bits in stale_colliders {
            if let Some(ch) = self.entity_to_collider.remove(&bits) {
                self.collider_to_entity.remove(&ch.into_raw_parts());
                self.collider_set.remove(
                    ch,
                    &mut self.island_manager,
                    &mut self.rigid_body_set,
                    true,
                );
            }
        }

        // 3) Create missing rigid bodies in sorted Entity order, and sync velocities/forces.
        for &(bits, entity, rb_desc, tf) in &body_entities {
            let handle = *self.entity_to_body.entry(bits).or_insert_with(|| {
                let mut builder = match rb_desc.body_type {
                    RigidBodyType::Dynamic => RigidBodyBuilder::dynamic(),
                    RigidBodyType::Fixed => RigidBodyBuilder::fixed(),
                    RigidBodyType::KinematicPositionBased => {
                        RigidBodyBuilder::kinematic_position_based()
                    }
                    RigidBodyType::KinematicVelocityBased => {
                        RigidBodyBuilder::kinematic_velocity_based()
                    }
                }
                .position(to_na_iso(&tf))
                .linear_damping(rb_desc.linear_damping)
                .angular_damping(rb_desc.angular_damping)
                .gravity_scale(rb_desc.gravity_scale)
                .ccd_enabled(rb_desc.ccd)
                .user_data(bits as u128);

                if rb_desc.lock_rotations {
                    builder = builder.lock_rotations();
                }

                self.rigid_body_set.insert(builder.build())
            });

            if let Some(body) = self.rigid_body_set.get_mut(handle) {
                if rb_desc.body_type == RigidBodyType::KinematicPositionBased {
                    body.set_next_kinematic_position(to_na_iso(&tf));
                }

                // Only overwrite Rapier velocity (and wake up sleeping islands) when ECS `Velocity`
                // was actually changed by gameplay/network code since the last physics writeback.
                if let Ok(vel) = ecs.get::<&Velocity>(entity) {
                    let cur_lin = to_glam_vec(body.linvel());
                    let cur_ang = to_glam_vec(body.angvel());
                    if !vec3_bit_eq(vel.linear, cur_lin) {
                        body.set_linvel(to_na_vec(vel.linear), true);
                    }
                    if !vec3_bit_eq(vel.angular, cur_ang) {
                        body.set_angvel(to_na_vec(vel.angular), true);
                    }
                }

                if let Ok(mut ext) = ecs.get::<&mut ExternalForce>(entity) {
                    body.reset_forces(false);
                    body.reset_torques(false);
                    if ext.force.length_squared() > 0.0 {
                        body.add_force(to_na_vec(ext.force), true);
                    }
                    if ext.torque.length_squared() > 0.0 {
                        body.add_torque(to_na_vec(ext.torque), true);
                    }
                    if ext.impulse.length_squared() > 0.0 {
                        body.apply_impulse(to_na_vec(ext.impulse), true);
                    }
                    if ext.torque_impulse.length_squared() > 0.0 {
                        body.apply_torque_impulse(to_na_vec(ext.torque_impulse), true);
                    }
                    ext.clear_impulses();
                }
            }
        }

        // 4) Create missing colliders in sorted Entity order.
        for &(bits, _entity, col_desc, tf) in &collider_entities {
            if self.entity_to_collider.contains_key(&bits) {
                continue;
            }
            let shape = match col_desc.shape {
                ColliderShape::Cuboid { half_extents } => {
                    SharedShape::cuboid(half_extents.x, half_extents.y, half_extents.z)
                }
                ColliderShape::Ball { radius } => SharedShape::ball(radius),
                ColliderShape::CapsuleY {
                    half_height,
                    radius,
                } => SharedShape::capsule_y(half_height, radius),
                ColliderShape::Cylinder {
                    half_height,
                    radius,
                } => SharedShape::cylinder(half_height, radius),
            };

            let groups = InteractionGroups::new(
                Group::from_bits_truncate(col_desc.membership_groups),
                Group::from_bits_truncate(col_desc.filter_groups),
            );

            let mut builder = ColliderBuilder::new(shape)
                .friction(col_desc.friction)
                .restitution(col_desc.restitution)
                .density(col_desc.density)
                .sensor(col_desc.is_sensor)
                .collision_groups(groups)
                .active_events(ActiveEvents::COLLISION_EVENTS)
                .user_data(bits as u128);

            let col_handle = if let Some(&body_handle) = self.entity_to_body.get(&bits) {
                self.collider_set.insert_with_parent(
                    builder.build(),
                    body_handle,
                    &mut self.rigid_body_set,
                )
            } else {
                builder = builder.position(to_na_iso(&tf));
                self.collider_set.insert(builder.build())
            };

            self.entity_to_collider.insert(bits, col_handle);
            self.collider_to_entity
                .insert(col_handle.into_raw_parts(), bits);
        }

        // 5) Step Rapier deterministically and collect collision events.
        let (collision_send, collision_recv) = rapier3d::crossbeam::channel::unbounded();
        let (force_send, _force_recv) = rapier3d::crossbeam::channel::unbounded();
        let event_handler = ChannelEventCollector::new(collision_send, force_send);

        let gravity = vector![self.gravity[0], self.gravity[1], self.gravity[2]];
        self.physics_pipeline.step(
            &gravity,
            &self.integration_parameters,
            &mut self.island_manager,
            &mut self.broad_phase,
            &mut self.narrow_phase,
            &mut self.rigid_body_set,
            &mut self.collider_set,
            &mut self.impulse_joint_set,
            &mut self.multibody_joint_set,
            &mut self.ccd_solver,
            Some(&mut self.query_pipeline),
            &(),
            &event_handler,
        );

        // 6) Write back updated Transforms & Velocities into ECS in deterministic order.
        for &(bits, entity, rb_desc, _) in &body_entities {
            if rb_desc.body_type == RigidBodyType::Fixed {
                continue;
            }
            if let Some(&handle) = self.entity_to_body.get(&bits) {
                if let Some(body) = self.rigid_body_set.get(handle) {
                    if let Ok(mut tf) = ecs.get::<&mut Transform>(entity) {
                        let iso = body.position();
                        tf.position = Vec3::new(
                            iso.translation.x,
                            iso.translation.y,
                            iso.translation.z,
                        );
                        tf.rotation = to_glam_quat(&iso.rotation);
                    }
                    if let Ok(mut vel) = ecs.get::<&mut Velocity>(entity) {
                        vel.linear = to_glam_vec(body.linvel());
                        vel.angular = to_glam_vec(body.angvel());
                    }
                }
            }
        }

        // 7) Drain and sort collision events deterministically.
        let mut raw_events: Vec<(u64, u64, bool)> = Vec::new();
        while let Ok(ev) = collision_recv.try_recv() {
            match ev {
                rapier3d::prelude::CollisionEvent::Started(c1, c2, _) => {
                    if let (Some(&e1), Some(&e2)) = (
                        self.collider_to_entity.get(&c1.into_raw_parts()),
                        self.collider_to_entity.get(&c2.into_raw_parts()),
                    ) {
                        let (a, b) = if e1 <= e2 { (e1, e2) } else { (e2, e1) };
                        raw_events.push((a, b, true));
                    }
                }
                rapier3d::prelude::CollisionEvent::Stopped(c1, c2, _) => {
                    if let (Some(&e1), Some(&e2)) = (
                        self.collider_to_entity.get(&c1.into_raw_parts()),
                        self.collider_to_entity.get(&c2.into_raw_parts()),
                    ) {
                        let (a, b) = if e1 <= e2 { (e1, e2) } else { (e2, e1) };
                        raw_events.push((a, b, false));
                    }
                }
            }
        }
        raw_events.sort_unstable();

        raw_events
            .into_iter()
            .filter_map(|(a, b, started)| {
                let ea = Entity::from_bits(a)?;
                let eb = Entity::from_bits(b)?;
                Some(if started {
                    CollisionEvent::Started(ea, eb)
                } else {
                    CollisionEvent::Stopped(ea, eb)
                })
            })
            .collect()
    }

    /// Refreshes the spatial query acceleration structure (also automatically updated on `sync_and_step`).
    pub fn update_query_pipeline(&mut self) {
        self.query_pipeline.update(&self.collider_set);
    }

    fn build_query_filter(&self, filter: SpatialQueryFilter) -> QueryFilter<'_> {
        let mut flags = QueryFilterFlags::empty();
        if filter.exclude_sensors {
            flags |= QueryFilterFlags::EXCLUDE_SENSORS;
        }
        if filter.exclude_dynamic {
            flags |= QueryFilterFlags::EXCLUDE_DYNAMIC;
        }
        if filter.exclude_fixed {
            flags |= QueryFilterFlags::EXCLUDE_FIXED;
        }
        let mut qf = QueryFilter::from(flags);
        if let Some(ex) = filter.exclude_entity {
            if let Some(bh) = self.body_handle(ex) {
                qf = qf.exclude_rigid_body(bh);
            } else if let Some(ch) = self.collider_handle(ex) {
                qf = qf.exclude_collider(ch);
            }
        }
        if let Some((membership, mask)) = filter.groups {
            qf = qf.groups(InteractionGroups::new(
                Group::from_bits_truncate(membership),
                Group::from_bits_truncate(mask),
            ));
        }
        qf
    }

    /// Casts a ray into the physics world and returns the closest hit.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_toi: f32,
        solid: bool,
    ) -> Option<RaycastHit> {
        self.raycast_filtered(
            origin,
            direction,
            max_toi,
            solid,
            SpatialQueryFilter::default(),
        )
    }

    /// Casts a filtered ray (can exclude self entity, sensors, body types, or collision groups).
    pub fn raycast_filtered(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_toi: f32,
        solid: bool,
        filter: SpatialQueryFilter,
    ) -> Option<RaycastHit> {
        let dir = direction.normalize_or_zero();
        if dir.length_squared() < 1e-6 {
            return None;
        }
        let ray = Ray::new(to_na_point(origin), to_na_vec(dir));
        let qf = self.build_query_filter(filter);
        let (handle, intersection) = self.query_pipeline.cast_ray_and_get_normal(
            &self.rigid_body_set,
            &self.collider_set,
            &ray,
            max_toi,
            solid,
            qf,
        )?;

        let bits = self
            .collider_to_entity
            .get(&handle.into_raw_parts())
            .copied()?;
        let entity = Entity::from_bits(bits)?;
        let point = origin + dir * intersection.time_of_impact;
        let normal = to_glam_vec(&intersection.normal);

        Some(RaycastHit {
            entity,
            point,
            normal,
            toi: intersection.time_of_impact,
        })
    }

    /// Sweeps a sphere along `direction` up to `max_toi` (ideal for ground checks & projectiles).
    pub fn shapecast_sphere(
        &self,
        origin: Vec3,
        radius: f32,
        direction: Vec3,
        max_toi: f32,
        filter: SpatialQueryFilter,
    ) -> Option<RaycastHit> {
        let dir = direction.normalize_or_zero();
        if dir.length_squared() < 1e-6 || radius <= 0.0 {
            return None;
        }
        let shape = Ball::new(radius);
        let shape_pos = Isometry::translation(origin.x, origin.y, origin.z);
        let shape_vel = to_na_vec(dir);
        let qf = self.build_query_filter(filter);
        let options = rapier3d::parry::query::ShapeCastOptions {
            max_time_of_impact: max_toi,
            target_distance: 0.0,
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: true,
        };
        let (handle, hit) = self.query_pipeline.cast_shape(
            &self.rigid_body_set,
            &self.collider_set,
            &shape_pos,
            &shape_vel,
            &shape,
            options,
            qf,
        )?;

        let bits = self
            .collider_to_entity
            .get(&handle.into_raw_parts())
            .copied()?;
        let entity = Entity::from_bits(bits)?;
        let point = Vec3::new(hit.witness1.x, hit.witness1.y, hit.witness1.z);
        let normal = to_glam_vec(&hit.normal1.into_inner());
        Some(RaycastHit {
            entity,
            point,
            normal,
            toi: hit.time_of_impact,
        })
    }

    /// Returns all entities whose colliders intersect a sphere at `center` (deterministically sorted).
    pub fn overlap_sphere(
        &self,
        center: Vec3,
        radius: f32,
        filter: SpatialQueryFilter,
    ) -> Vec<Entity> {
        if radius <= 0.0 {
            return Vec::new();
        }
        let shape = Ball::new(radius);
        let shape_pos = Isometry::translation(center.x, center.y, center.z);
        let qf = self.build_query_filter(filter);
        let mut hits: Vec<u64> = Vec::new();
        self.query_pipeline.intersections_with_shape(
            &self.rigid_body_set,
            &self.collider_set,
            &shape_pos,
            &shape,
            qf,
            |handle| {
                if let Some(&bits) = self.collider_to_entity.get(&handle.into_raw_parts()) {
                    hits.push(bits);
                }
                true
            },
        );
        hits.sort_unstable();
        hits.dedup();
        hits.into_iter().filter_map(Entity::from_bits).collect()
    }

    /// Collects debug wireframe segments for all active colliders (cuboids, spheres, capsules).
    pub fn collect_debug_lines(&self, color: [f32; 4]) -> Vec<approx_core::DebugLine> {
        let mut lines = Vec::new();
        for (_, collider) in self.collider_set.iter() {
            let iso = collider.position();
            let pos = Vec3::new(iso.translation.x, iso.translation.y, iso.translation.z);
            let rot = to_glam_quat(&iso.rotation);

            if let Some(cuboid) = collider.shape().as_cuboid() {
                let h = Vec3::new(
                    cuboid.half_extents.x,
                    cuboid.half_extents.y,
                    cuboid.half_extents.z,
                );
                let corners = [
                    Vec3::new(-h.x, -h.y, -h.z),
                    Vec3::new(h.x, -h.y, -h.z),
                    Vec3::new(h.x, h.y, -h.z),
                    Vec3::new(-h.x, h.y, -h.z),
                    Vec3::new(-h.x, -h.y, h.z),
                    Vec3::new(h.x, -h.y, h.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(-h.x, h.y, h.z),
                ]
                .map(|c| pos + rot * c);

                let edges = [
                    (0, 1), (1, 2), (2, 3), (3, 0),
                    (4, 5), (5, 6), (6, 7), (7, 4),
                    (0, 4), (1, 5), (2, 6), (3, 7),
                ];
                for (a, b) in edges {
                    lines.push(approx_core::DebugLine {
                        start: corners[a],
                        end: corners[b],
                        color,
                    });
                }
            } else if let Some(ball) = collider.shape().as_ball() {
                let r = ball.radius;
                let segs = 12;
                for i in 0..segs {
                    let a0 = (i as f32 / segs as f32) * std::f32::consts::TAU;
                    let a1 = ((i + 1) as f32 / segs as f32) * std::f32::consts::TAU;
                    for &(p0, p1) in &[
                        (Vec3::new(a0.cos() * r, a0.sin() * r, 0.0), Vec3::new(a1.cos() * r, a1.sin() * r, 0.0)),
                        (Vec3::new(a0.cos() * r, 0.0, a0.sin() * r), Vec3::new(a1.cos() * r, 0.0, a1.sin() * r)),
                        (Vec3::new(0.0, a0.cos() * r, a0.sin() * r), Vec3::new(0.0, a1.cos() * r, a1.sin() * r)),
                    ] {
                        lines.push(approx_core::DebugLine {
                            start: pos + rot * p0,
                            end: pos + rot * p1,
                            color,
                        });
                    }
                }
            } else if let Some(cap) = collider.shape().as_capsule() {
                let r = cap.radius;
                let hh = cap.half_height();
                let segs = 12;
                for i in 0..segs {
                    let a0 = (i as f32 / segs as f32) * std::f32::consts::TAU;
                    let a1 = ((i + 1) as f32 / segs as f32) * std::f32::consts::TAU;
                    // Top & bottom rings
                    for y in [-hh, hh] {
                        let p0 = Vec3::new(a0.cos() * r, y, a0.sin() * r);
                        let p1 = Vec3::new(a1.cos() * r, y, a1.sin() * r);
                        lines.push(approx_core::DebugLine {
                            start: pos + rot * p0,
                            end: pos + rot * p1,
                            color,
                        });
                    }
                    // Top & bottom hemisphere arcs (XY & ZY planes)
                    if i < segs / 2 {
                        let b0 = (i as f32 / (segs / 2) as f32) * std::f32::consts::PI;
                        let b1 = ((i + 1) as f32 / (segs / 2) as f32) * std::f32::consts::PI;
                        for (sign, y) in [(1.0f32, hh), (-1.0f32, -hh)] {
                            for &(p0, p1) in &[
                                (
                                    Vec3::new(b0.cos() * r, y + sign * b0.sin() * r, 0.0),
                                    Vec3::new(b1.cos() * r, y + sign * b1.sin() * r, 0.0),
                                ),
                                (
                                    Vec3::new(0.0, y + sign * b0.sin() * r, b0.cos() * r),
                                    Vec3::new(0.0, y + sign * b1.sin() * r, b1.cos() * r),
                                ),
                            ] {
                                lines.push(approx_core::DebugLine {
                                    start: pos + rot * p0,
                                    end: pos + rot * p1,
                                    color,
                                });
                            }
                        }
                    }
                }
                for (x, z) in [(r, 0.0), (-r, 0.0), (0.0, r), (0.0, -r)] {
                    lines.push(approx_core::DebugLine {
                        start: pos + rot * Vec3::new(x, -hh, z),
                        end: pos + rot * Vec3::new(x, hh, z),
                        color,
                    });
                }
            } else if let Some(cyl) = collider.shape().as_cylinder() {
                let r = cyl.radius;
                let hh = cyl.half_height;
                let segs = 12;
                for i in 0..segs {
                    let a0 = (i as f32 / segs as f32) * std::f32::consts::TAU;
                    let a1 = ((i + 1) as f32 / segs as f32) * std::f32::consts::TAU;
                    for y in [-hh, hh] {
                        lines.push(approx_core::DebugLine {
                            start: pos + rot * Vec3::new(a0.cos() * r, y, a0.sin() * r),
                            end: pos + rot * Vec3::new(a1.cos() * r, y, a1.sin() * r),
                            color,
                        });
                    }
                }
                for (x, z) in [(r, 0.0), (-r, 0.0), (0.0, r), (0.0, -r)] {
                    lines.push(approx_core::DebugLine {
                        start: pos + rot * Vec3::new(x, -hh, z),
                        end: pos + rot * Vec3::new(x, hh, z),
                        color,
                    });
                }
            }
        }
        lines
    }
}

/// Exclusive physics step system registered in `Stage::Physics`.
pub struct PhysicsStepSystem;

impl approx_core::ExclusiveSystem for PhysicsStepSystem {
    fn name(&self) -> &'static str {
        "physics::sync_and_step"
    }

    fn run_exclusive(&mut self, world: &mut approx_core::ApproxWorld) {
        let dt = world.timestep.fixed_dt;
        let Some(mut phys) = world.resources.remove::<PhysicsWorld>() else {
            return;
        };

        let events = phys.sync_and_step(&mut world.ecs, dt);
        world.resources.insert(phys);

        if let Some(ev_queue) = world.resources.get_mut::<Events<CollisionEvent>>() {
            ev_queue.swap_buffers();
            ev_queue.extend(events);
        }
    }
}
