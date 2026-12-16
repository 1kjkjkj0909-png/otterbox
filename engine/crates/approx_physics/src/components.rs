use glam::Vec3;
use hecs::Entity;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RigidBodyType {
    Dynamic,
    Fixed,
    KinematicPositionBased,
    KinematicVelocityBased,
}

/// Rigid body descriptor component synced into `PhysicsWorld`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RigidBody {
    pub body_type: RigidBodyType,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub gravity_scale: f32,
    pub lock_rotations: bool,
    pub ccd: bool,
}

impl Default for RigidBody {
    fn default() -> Self {
        Self::dynamic()
    }
}

impl RigidBody {
    pub const fn dynamic() -> Self {
        Self {
            body_type: RigidBodyType::Dynamic,
            linear_damping: 0.05,
            angular_damping: 0.05,
            gravity_scale: 1.0,
            lock_rotations: false,
            ccd: false,
        }
    }

    pub const fn fixed() -> Self {
        Self {
            body_type: RigidBodyType::Fixed,
            linear_damping: 0.0,
            angular_damping: 0.0,
            gravity_scale: 0.0,
            lock_rotations: false,
            ccd: false,
        }
    }

    pub const fn kinematic_position_based() -> Self {
        Self {
            body_type: RigidBodyType::KinematicPositionBased,
            linear_damping: 0.0,
            angular_damping: 0.0,
            gravity_scale: 0.0,
            lock_rotations: false,
            ccd: false,
        }
    }

    pub const fn kinematic_velocity() -> Self {
        Self {
            body_type: RigidBodyType::KinematicVelocityBased,
            linear_damping: 0.0,
            angular_damping: 0.0,
            gravity_scale: 0.0,
            lock_rotations: true,
            ccd: false,
        }
    }

    pub const fn with_locked_rotations(mut self) -> Self {
        self.lock_rotations = true;
        self
    }

    pub const fn with_ccd(mut self) -> Self {
        self.ccd = true;
        self
    }

    pub const fn with_damping(mut self, linear: f32, angular: f32) -> Self {
        self.linear_damping = linear;
        self.angular_damping = angular;
        self
    }

    pub const fn with_gravity_scale(mut self, scale: f32) -> Self {
        self.gravity_scale = scale;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ColliderShape {
    Cuboid { half_extents: Vec3 },
    Ball { radius: f32 },
    CapsuleY { half_height: f32, radius: f32 },
    Cylinder { half_height: f32, radius: f32 },
}

/// Collider descriptor component synced into `PhysicsWorld`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Collider {
    pub shape: ColliderShape,
    pub friction: f32,
    pub restitution: f32,
    pub density: f32,
    pub is_sensor: bool,
    pub membership_groups: u32,
    pub filter_groups: u32,
}

impl Collider {
    pub fn cuboid(hx: f32, hy: f32, hz: f32) -> Self {
        Self {
            shape: ColliderShape::Cuboid {
                half_extents: Vec3::new(hx, hy, hz),
            },
            friction: 0.6,
            restitution: 0.15,
            density: 1.0,
            is_sensor: false,
            membership_groups: u32::MAX,
            filter_groups: u32::MAX,
        }
    }

    pub fn ball(radius: f32) -> Self {
        Self {
            shape: ColliderShape::Ball { radius },
            friction: 0.5,
            restitution: 0.4,
            density: 1.0,
            is_sensor: false,
            membership_groups: u32::MAX,
            filter_groups: u32::MAX,
        }
    }

    pub fn capsule_y(half_height: f32, radius: f32) -> Self {
        Self {
            shape: ColliderShape::CapsuleY {
                half_height,
                radius,
            },
            friction: 0.5,
            restitution: 0.0,
            density: 1.0,
            is_sensor: false,
            membership_groups: u32::MAX,
            filter_groups: u32::MAX,
        }
    }

    pub fn cylinder(half_height: f32, radius: f32) -> Self {
        Self {
            shape: ColliderShape::Cylinder {
                half_height,
                radius,
            },
            friction: 0.5,
            restitution: 0.1,
            density: 1.0,
            is_sensor: false,
            membership_groups: u32::MAX,
            filter_groups: u32::MAX,
        }
    }

    pub const fn with_restitution(mut self, restitution: f32) -> Self {
        self.restitution = restitution;
        self
    }

    pub const fn with_friction(mut self, friction: f32) -> Self {
        self.friction = friction;
        self
    }

    pub const fn with_density(mut self, density: f32) -> Self {
        self.density = density;
        self
    }

    pub const fn with_collision_groups(mut self, membership: u32, filter: u32) -> Self {
        self.membership_groups = membership;
        self.filter_groups = filter;
        self
    }

    pub const fn as_sensor(mut self) -> Self {
        self.is_sensor = true;
        self
    }
}

/// Linear & angular velocity component synced bidirectionally with `PhysicsWorld`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Velocity {
    pub linear: Vec3,
    pub angular: Vec3,
}

impl Velocity {
    pub const ZERO: Self = Self {
        linear: Vec3::ZERO,
        angular: Vec3::ZERO,
    };

    pub const fn linear(linear: Vec3) -> Self {
        Self {
            linear,
            angular: Vec3::ZERO,
        }
    }
}

/// External forces and one-tick impulses applied before each physics step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternalForce {
    pub force: Vec3,
    pub torque: Vec3,
    pub impulse: Vec3,
    pub torque_impulse: Vec3,
}

impl ExternalForce {
    pub fn apply_impulse(&mut self, impulse: Vec3) {
        self.impulse += impulse;
    }

    pub fn clear_impulses(&mut self) {
        self.impulse = Vec3::ZERO;
        self.torque_impulse = Vec3::ZERO;
    }
}

/// Deterministic collision event emitted after each physics step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionEvent {
    Started(Entity, Entity),
    Stopped(Entity, Entity),
}

/// Result of a spatial raycast or sphere shapecast query.
#[derive(Debug, Clone, Copy)]
pub struct RaycastHit {
    pub entity: Entity,
    pub point: Vec3,
    pub normal: Vec3,
    pub toi: f32,
}

/// Optional filtering rules for spatial queries (`raycast_filtered`, `shapecast_sphere`, `overlap_sphere`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SpatialQueryFilter {
    pub exclude_entity: Option<Entity>,
    pub exclude_sensors: bool,
    pub exclude_dynamic: bool,
    pub exclude_fixed: bool,
    /// Optional `(membership, filter)` collision group bitmasks.
    pub groups: Option<(u32, u32)>,
}
