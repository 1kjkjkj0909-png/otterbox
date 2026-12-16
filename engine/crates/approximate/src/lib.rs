//! `approximate` — compact, deterministic, multithreaded 3D game engine with native multiplayer
//! and perspective-stable 3D pixel art (`Texel Splatting`).

#[cfg(feature = "dynamic_linking")]
#[allow(unused_imports)]
use approx_dylib as _;

pub use approx_app as app;
pub use approx_core as core;
pub use approx_net as net;
pub use approx_physics as physics;
pub use approx_render as render;

pub use env_logger;
pub use glam;
pub use hecs;
pub use log;
pub use serde;

pub mod prelude {
    pub use approx_app::{
        App, AppConfig, EngineTelemetry, FlyCameraController, KeyCode, LiveInput, NetTelemetry,
        SetupContext,
    };
    pub use approx_core::{
        Access, ApproxWorld, Camera, CommandBuffer, CorePlugin, DeterministicRng, Events,
        ExclusiveSystem, FixedTimestep, GlobalTransform, Handle, InputLog, Light, LightKind,
        MaterialAsset, MaterialHandle, MeshAsset, MeshHandle, Name, NetTypeId, Parent, PlayerId,
        PlayerInput, Plugin, PrevGlobalTransform, PrevTransform, RenderSnapshot, Schedule,
        ScheduleBuilder, Simulation, SimulationBuilder, Stage, System, SystemContext, TickId,
        Transform, WorldId, WorldSnapshot,
    };
    pub use approx_net::{
        Channel, ClientNetStats, ErrorSmoother, InMemoryNetwork, IncomingMapReset,
        LinkConditioner, LocalPredictor, NetClient, NetClock, NetEntityState, NetId, NetPlugin,
        NetServer, NetSpawnDesc, NetTransport, PeerId, PropCorrection, PropPredictor,
        QuantizedQuat, ReconcileResult, SampledEntityState, ServerConfig, SnapshotInterpolator,
        UdpTransport,
    };
    pub use approx_physics::{
        Collider, ColliderShape, CollisionEvent, ExternalForce, PhysicsPlugin, PhysicsWorld,
        RaycastHit, RigidBody, RigidBodyType, SpatialQueryFilter, Velocity,
    };
    pub use approx_render::{
        load_gltf_merged, ApproxRenderer, CpuMesh, LightingMode, MaterialData, PalettePreset,
        RenderConfig, RenderMode, RenderPassContext, RenderPassNode, RenderStats, SkyConfig,
        SkyPreset,
    };
    pub use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
    pub use hecs::Entity;
}
