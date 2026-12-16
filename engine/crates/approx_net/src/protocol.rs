use approx_core::{Handle, MaterialAsset, MeshAsset, PlayerInput, TickId};
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Network peer identifier (`PeerId::SERVER` is `0`, clients start at `1`).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct PeerId(pub u32);

impl PeerId {
    pub const SERVER: Self = Self(0);
}

/// Stable replicated entity identifier shared across server and all clients.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct NetId(pub u32);

/// Logical transport delivery channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Channel {
    UnreliableInput = 0,
    UnreliableSnapshot = 1,
    ReliableOrdered = 2,
}

impl Channel {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::UnreliableInput),
            1 => Some(Self::UnreliableSnapshot),
            2 => Some(Self::ReliableOrdered),
            _ => None,
        }
    }
}

/// Smallest-three quantized unit quaternion (6 bytes instead of 16 bytes on the wire).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantizedQuat {
    pub largest: u8,
    pub comps: [i16; 3],
}

impl QuantizedQuat {
    const MAX_VAL: f32 = std::f32::consts::FRAC_1_SQRT_2;

    pub fn from_quat(q: Quat) -> Self {
        let q = q.normalize();
        let arr = [q.x, q.y, q.z, q.w];
        let mut largest = 0usize;
        let mut max_abs = arr[0].abs();
        for (i, &v) in arr.iter().enumerate().skip(1) {
            if v.abs() > max_abs {
                max_abs = v.abs();
                largest = i;
            }
        }
        let sign = if arr[largest] < 0.0 { -1.0 } else { 1.0 };
        let mut comps = [0i16; 3];
        let mut out_idx = 0;
        for (i, &v) in arr.iter().enumerate() {
            if i == largest {
                continue;
            }
            let norm = ((v * sign) / Self::MAX_VAL).clamp(-1.0, 1.0);
            comps[out_idx] = (norm * 32767.0).round() as i16;
            out_idx += 1;
        }
        Self {
            largest: largest as u8,
            comps,
        }
    }

    pub fn to_quat(self) -> Quat {
        let c = [
            (self.comps[0] as f32 / 32767.0) * Self::MAX_VAL,
            (self.comps[1] as f32 / 32767.0) * Self::MAX_VAL,
            (self.comps[2] as f32 / 32767.0) * Self::MAX_VAL,
        ];
        let sum_sq = c[0] * c[0] + c[1] * c[1] + c[2] * c[2];
        let missing = (1.0 - sum_sq).max(0.0).sqrt();

        let mut arr = [0.0f32; 4];
        let mut in_idx = 0;
        for (i, slot) in arr.iter_mut().enumerate() {
            if i == self.largest as usize {
                *slot = missing;
            } else {
                *slot = c[in_idx];
                in_idx += 1;
            }
        }
        Quat::from_xyzw(arr[0], arr[1], arr[2], arr[3]).normalize()
    }
}

/// Compact kinematic/dynamic state of a single replicated entity (~38 bytes on wire).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NetEntityState {
    pub net_id: NetId,
    pub pos: [f32; 3],
    pub rot: QuantizedQuat,
    pub linvel: [f32; 3],
    pub angvel: [f32; 3],
}

impl NetEntityState {
    #[inline]
    pub fn position(&self) -> Vec3 {
        Vec3::from_array(self.pos)
    }

    #[inline]
    pub fn rotation(&self) -> Quat {
        self.rot.to_quat()
    }

    #[inline]
    pub fn linear_velocity(&self) -> Vec3 {
        Vec3::from_array(self.linvel)
    }

    #[inline]
    pub fn angular_velocity(&self) -> Vec3 {
        Vec3::from_array(self.angvel)
    }
}

/// Reliable entity spawn descriptor allowing clients to instantiate exact replicas without
/// sending giant serialized physics solver blobs over UDP.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NetSpawnDesc {
    pub net_id: NetId,
    pub owner: PeerId,
    /// Game-defined archetype ID (e.g. player, crate, ball, pin, domino, static platform).
    pub archetype: u16,
    pub mesh: Handle<MeshAsset>,
    pub material: Handle<MaterialAsset>,
    /// Visual scale / half-extents hint for client collider reconstruction.
    pub half_extents: [f32; 3],
    pub pos: [f32; 3],
    pub rot: QuantizedQuat,
    pub linvel: [f32; 3],
    pub is_dynamic: bool,
}

/// Wire protocol messages serialized via compact `postcard`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NetMessage {
    Hello {
        client_name: String,
        session_nonce: u64,
    },
    Welcome {
        peer_id: PeerId,
        server_tick: TickId,
        fixed_dt: f32,
        map_name: String,
    },
    /// Authoritative full map spawn list sent reliably on join or `map <name>` switch.
    MapSnapshot {
        map_name: String,
        server_tick: TickId,
        spawns: Vec<NetSpawnDesc>,
    },
    EntitySpawn(NetSpawnDesc),
    EntityDespawn(NetId),
    /// Redundant trailing player inputs (last 8 ticks) to survive high packet loss.
    ClientInputs {
        ack_tick: TickId,
        inputs: Vec<(TickId, PlayerInput)>,
    },
    /// Compact authoritative entity pose/velocity update (sent in MTU-safe chunks).
    StateUpdate {
        server_tick: TickId,
        last_input_tick: TickId,
        states: Vec<NetEntityState>,
    },
    Ping {
        sent_ms: u64,
    },
    Pong {
        sent_ms: u64,
        server_tick: TickId,
    },
    Disconnect,
}

impl NetMessage {
    pub fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }
}
