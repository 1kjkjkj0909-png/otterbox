use crate::resources::Resources;
use crate::time::{DeterministicRng, TickId};
use hecs::{Component, Entity, World};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stable numeric identifier for a serializable component or resource type.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct NetTypeId(pub u16);

// Reserved core component type IDs (1..=63).
pub const TYPE_TRANSFORM: NetTypeId = NetTypeId(1);
pub const TYPE_PREV_TRANSFORM: NetTypeId = NetTypeId(2);
pub const TYPE_GLOBAL_TRANSFORM: NetTypeId = NetTypeId(3);
pub const TYPE_CAMERA: NetTypeId = NetTypeId(4);
pub const TYPE_LIGHT: NetTypeId = NetTypeId(5);
pub const TYPE_MESH_HANDLE: NetTypeId = NetTypeId(6);
pub const TYPE_MATERIAL_HANDLE: NetTypeId = NetTypeId(7);
pub const TYPE_NAME: NetTypeId = NetTypeId(8);
pub const TYPE_PARENT: NetTypeId = NetTypeId(9);
pub const TYPE_PREV_GLOBAL_TRANSFORM: NetTypeId = NetTypeId(10);

// Reserved physics & networking component/resource IDs (64..=127).
pub const TYPE_RIGID_BODY: NetTypeId = NetTypeId(64);
pub const TYPE_COLLIDER: NetTypeId = NetTypeId(65);
pub const TYPE_VELOCITY: NetTypeId = NetTypeId(66);
pub const TYPE_EXTERNAL_FORCE: NetTypeId = NetTypeId(67);
pub const TYPE_PHYSICS_MATERIAL: NetTypeId = NetTypeId(68);
pub const TYPE_NET_ID: NetTypeId = NetTypeId(80);
pub const TYPE_PHYSICS_WORLD_RES: NetTypeId = NetTypeId(100);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentBlob {
    pub type_id: NetTypeId,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitySnapshot {
    pub entity_bits: u64,
    pub components: Vec<ComponentBlob>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub type_id: NetTypeId,
    pub bytes: Vec<u8>,
}

/// Complete deterministic snapshot of an `ApproxWorld` at a given `TickId`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub tick: TickId,
    pub rng_state: u64,
    pub entities: Vec<EntitySnapshot>,
    pub resources: Vec<ResourceSnapshot>,
}

impl WorldSnapshot {
    /// Serializes snapshot into compact `postcard` bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }

    /// Serializes snapshot directly into a reusable buffer (reuses capacity without extra heap allocations).
    pub fn write_bytes(&self, out: &mut Vec<u8>) -> Result<(), postcard::Error> {
        out.clear();
        let bytes = postcard::to_extend(self, std::mem::take(out))?;
        *out = bytes;
        Ok(())
    }

    /// Deserializes a snapshot from `postcard` bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }

    /// Deterministic 64-bit FNV-1a hash of the serialized world state.
    pub fn state_hash(&self) -> u64 {
        let bytes = self.to_bytes().expect("WorldSnapshot must serialize");
        fnv1a_64(&bytes)
    }
}

/// Fast deterministic 64-bit FNV-1a hash.
#[inline]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

type SerializeCompFn = fn(&World, Entity) -> Option<Vec<u8>>;
type DeserializeCompFn = fn(&mut World, Entity, &[u8]) -> Result<(), String>;

struct ComponentHandler {
    serialize: SerializeCompFn,
    deserialize: DeserializeCompFn,
}

type SerializeResFn = fn(&Resources) -> Option<Vec<u8>>;
type DeserializeResFn = fn(&mut Resources, &[u8]) -> Result<(), String>;

struct ResourceHandler {
    serialize: SerializeResFn,
    deserialize: DeserializeResFn,
}

/// Registry of serializable ECS components and resources for deterministic snapshots & rollback.
#[derive(Default)]
pub struct ComponentRegistry {
    components: BTreeMap<NetTypeId, ComponentHandler>,
    resources: BTreeMap<NetTypeId, ResourceHandler>,
}

impl ComponentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a component type under a stable `NetTypeId`.
    pub fn register_component<T>(&mut self, id: NetTypeId)
    where
        T: Component + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        fn ser<T: Component + Serialize>(world: &World, entity: Entity) -> Option<Vec<u8>> {
            let comp = world.get::<&T>(entity).ok()?;
            postcard::to_stdvec(&*comp).ok()
        }

        fn de<T: Component + DeserializeOwned>(
            world: &mut World,
            entity: Entity,
            bytes: &[u8],
        ) -> Result<(), String> {
            let value: T = postcard::from_bytes(bytes).map_err(|e| e.to_string())?;
            world
                .insert_one(entity, value)
                .map_err(|e| format!("insert_one failed: {e:?}"))
        }

        self.components.insert(
            id,
            ComponentHandler {
                serialize: ser::<T>,
                deserialize: de::<T>,
            },
        );
    }

    /// Registers a world resource type under a stable `NetTypeId` (e.g. `PhysicsWorld`).
    pub fn register_resource<T>(&mut self, id: NetTypeId)
    where
        T: Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        fn ser<T: Serialize + Send + Sync + 'static>(res: &Resources) -> Option<Vec<u8>> {
            let value = res.get::<T>()?;
            postcard::to_stdvec(value).ok()
        }

        fn de<T: DeserializeOwned + Send + Sync + 'static>(
            res: &mut Resources,
            bytes: &[u8],
        ) -> Result<(), String> {
            let value: T = postcard::from_bytes(bytes).map_err(|e| e.to_string())?;
            res.insert(value);
            Ok(())
        }

        self.resources.insert(
            id,
            ResourceHandler {
                serialize: ser::<T>,
                deserialize: de::<T>,
            },
        );
    }

    /// Captures a deterministic snapshot of ECS entities and registered resources.
    pub fn capture(
        &self,
        tick: TickId,
        rng: &DeterministicRng,
        world: &World,
        resources: &Resources,
    ) -> WorldSnapshot {
        let mut entity_ids: Vec<Entity> = world.iter().map(|e| e.entity()).collect();
        entity_ids.sort_by_key(|e| e.to_bits().get());

        let mut entities = Vec::with_capacity(entity_ids.len());
        for entity in entity_ids {
            let mut components = Vec::new();
            for (&type_id, handler) in &self.components {
                if let Some(bytes) = (handler.serialize)(world, entity) {
                    components.push(ComponentBlob { type_id, bytes });
                }
            }
            entities.push(EntitySnapshot {
                entity_bits: entity.to_bits().get(),
                components,
            });
        }

        let mut res_snaps = Vec::with_capacity(self.resources.len());
        for (&type_id, handler) in &self.resources {
            if let Some(bytes) = (handler.serialize)(resources) {
                res_snaps.push(ResourceSnapshot { type_id, bytes });
            }
        }

        WorldSnapshot {
            tick,
            rng_state: rng.state(),
            entities,
            resources: res_snaps,
        }
    }

    /// Restores ECS entities and registered resources from a `WorldSnapshot`.
    pub fn restore(
        &self,
        snapshot: &WorldSnapshot,
        rng: &mut DeterministicRng,
        world: &mut World,
        resources: &mut Resources,
    ) -> Result<(), String> {
        world.clear();
        rng.set_state(snapshot.rng_state);

        for ent_snap in &snapshot.entities {
            let entity = Entity::from_bits(ent_snap.entity_bits)
                .ok_or_else(|| format!("invalid entity bits: {}", ent_snap.entity_bits))?;
            world.spawn_at(entity, ());
            for blob in &ent_snap.components {
                if let Some(handler) = self.components.get(&blob.type_id) {
                    (handler.deserialize)(world, entity, &blob.bytes)?;
                }
            }
        }

        for res_snap in &snapshot.resources {
            if let Some(handler) = self.resources.get(&res_snap.type_id) {
                (handler.deserialize)(resources, &res_snap.bytes)?;
            }
        }

        Ok(())
    }
}

struct RingSlot {
    tick: Option<TickId>,
    bytes: Vec<u8>,
    hash: u64,
}

/// Fixed-capacity ring buffer of serialized `WorldSnapshot`s for fast rollback.
pub struct SnapshotRing {
    slots: Vec<RingSlot>,
    capacity: usize,
}

impl SnapshotRing {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(RingSlot {
                tick: None,
                bytes: Vec::new(),
                hash: 0,
            });
        }
        Self {
            slots,
            capacity: cap,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn store(&mut self, snapshot: &WorldSnapshot) -> Result<u64, postcard::Error> {
        let idx = (snapshot.tick.0 as usize) % self.capacity;
        let slot = &mut self.slots[idx];
        snapshot.write_bytes(&mut slot.bytes)?;
        slot.hash = fnv1a_64(&slot.bytes);
        slot.tick = Some(snapshot.tick);
        Ok(slot.hash)
    }

    pub fn get_bytes(&self, tick: TickId) -> Option<&[u8]> {
        let idx = (tick.0 as usize) % self.capacity;
        let slot = &self.slots[idx];
        if slot.tick == Some(tick) {
            Some(&slot.bytes)
        } else {
            None
        }
    }

    pub fn get_hash(&self, tick: TickId) -> Option<u64> {
        let idx = (tick.0 as usize) % self.capacity;
        let slot = &self.slots[idx];
        if slot.tick == Some(tick) {
            Some(slot.hash)
        } else {
            None
        }
    }

    pub fn load(&self, tick: TickId) -> Option<WorldSnapshot> {
        let bytes = self.get_bytes(tick)?;
        WorldSnapshot::from_bytes(bytes).ok()
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.tick = None;
            slot.bytes.clear();
            slot.hash = 0;
        }
    }
}
