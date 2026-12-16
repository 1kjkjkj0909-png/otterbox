use crate::protocol::{Channel, PeerId};
use approx_core::DeterministicRng;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};

/// Abstract packet transport supporting both native MTU-safe UDP and deterministic in-memory testing.
pub trait NetTransport: Send {
    fn local_peer(&self) -> PeerId;
    fn send(&mut self, to: PeerId, channel: Channel, payload: Vec<u8>);
    fn poll(&mut self, now_ms: u64);
    fn recv(&mut self) -> Vec<(PeerId, Channel, Vec<u8>)>;
    fn connected_peers(&self) -> Vec<PeerId>;
    /// Releases transport-level state (address mapping, retransmit queue, sequence counters)
    /// for a disconnected or timed-out peer so reconnects start cleanly.
    fn disconnect_peer(&mut self, _peer: PeerId) {}
    /// Resets reliable sequence & retransmit state for an existing peer (e.g. fast reconnect
    /// from the same `SocketAddr` before server timeout eviction).
    fn reset_peer_reliable(&mut self, _peer: PeerId) {}
}

/// Simulated network impairment for `InMemoryNetwork` (latency, jitter, packet loss).
#[derive(Debug, Clone, Copy)]
pub struct LinkConditioner {
    pub latency_ms: u64,
    pub jitter_ms: u64,
    /// Drop probability in `[0.0, 1.0]`.
    pub loss_rate: f32,
}

impl Default for LinkConditioner {
    fn default() -> Self {
        Self {
            latency_ms: 0,
            jitter_ms: 0,
            loss_rate: 0.0,
        }
    }
}

struct InFlightPacket {
    deliver_at_ms: u64,
    from: PeerId,
    to: PeerId,
    channel: Channel,
    payload: Vec<u8>,
}

struct InMemoryHubInner {
    conditioner: LinkConditioner,
    rng: DeterministicRng,
    in_flight: Vec<InFlightPacket>,
    inboxes: BTreeMap<PeerId, VecDeque<(PeerId, Channel, Vec<u8>)>>,
    last_reliable_deliver_ms: BTreeMap<(PeerId, PeerId), u64>,
    peers: Vec<PeerId>,
}

/// Deterministic in-memory virtual network for local multi-world & high-ping tests.
#[derive(Clone)]
pub struct InMemoryNetwork {
    inner: Arc<Mutex<InMemoryHubInner>>,
}

impl InMemoryNetwork {
    pub fn new(conditioner: LinkConditioner, seed: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(InMemoryHubInner {
                conditioner,
                rng: DeterministicRng::new(seed),
                in_flight: Vec::new(),
                inboxes: BTreeMap::new(),
                last_reliable_deliver_ms: BTreeMap::new(),
                peers: Vec::new(),
            })),
        }
    }

    pub fn add_peer(&self, peer_id: PeerId) -> InMemoryTransport {
        let mut guard = self.inner.lock().unwrap();
        if !guard.peers.contains(&peer_id) {
            guard.peers.push(peer_id);
            guard.peers.sort();
            guard.inboxes.entry(peer_id).or_default();
        }
        InMemoryTransport {
            peer_id,
            hub: self.clone(),
            now_ms: 0,
        }
    }
}

/// Endpoint attached to an `InMemoryNetwork`.
pub struct InMemoryTransport {
    peer_id: PeerId,
    hub: InMemoryNetwork,
    now_ms: u64,
}

impl NetTransport for InMemoryTransport {
    fn local_peer(&self) -> PeerId {
        self.peer_id
    }

    fn send(&mut self, to: PeerId, channel: Channel, payload: Vec<u8>) {
        let mut guard = self.hub.inner.lock().unwrap();
        if channel != Channel::ReliableOrdered
            && guard.conditioner.loss_rate > 0.0
            && guard.rng.next_f32() < guard.conditioner.loss_rate
        {
            return;
        }
        let jitter = if guard.conditioner.jitter_ms > 0 {
            guard.rng.next_u64() % (guard.conditioner.jitter_ms + 1)
        } else {
            0
        };
        let extra_reliable_delay = if channel == Channel::ReliableOrdered
            && guard.conditioner.loss_rate > 0.0
            && guard.rng.next_f32() < guard.conditioner.loss_rate
        {
            guard.conditioner.latency_ms.max(40)
        } else {
            0
        };
        let mut deliver_at_ms =
            self.now_ms + guard.conditioner.latency_ms + jitter + extra_reliable_delay;
        if channel == Channel::ReliableOrdered {
            // Preserve strict FIFO ordering on ReliableOrdered even with jitter
            let prev = guard
                .last_reliable_deliver_ms
                .get(&(self.peer_id, to))
                .copied()
                .unwrap_or(0);
            deliver_at_ms = deliver_at_ms.max(prev);
            guard
                .last_reliable_deliver_ms
                .insert((self.peer_id, to), deliver_at_ms);
        }
        guard.in_flight.push(InFlightPacket {
            deliver_at_ms,
            from: self.peer_id,
            to,
            channel,
            payload,
        });
    }

    fn poll(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
        let mut guard = self.hub.inner.lock().unwrap();
        let mut remaining = Vec::with_capacity(guard.in_flight.len());
        let mut ready = Vec::new();

        for pkt in guard.in_flight.drain(..) {
            if pkt.deliver_at_ms <= now_ms {
                ready.push(pkt);
            } else {
                remaining.push(pkt);
            }
        }
        guard.in_flight = remaining;

        for pkt in ready {
            if let Some(inbox) = guard.inboxes.get_mut(&pkt.to) {
                inbox.push_back((pkt.from, pkt.channel, pkt.payload));
            }
        }
    }

    fn recv(&mut self) -> Vec<(PeerId, Channel, Vec<u8>)> {
        let mut guard = self.hub.inner.lock().unwrap();
        if let Some(inbox) = guard.inboxes.get_mut(&self.peer_id) {
            inbox.drain(..).collect()
        } else {
            Vec::new()
        }
    }

    fn connected_peers(&self) -> Vec<PeerId> {
        let guard = self.hub.inner.lock().unwrap();
        guard
            .peers
            .iter()
            .copied()
            .filter(|&p| p != self.peer_id)
            .collect()
    }

    fn disconnect_peer(&mut self, peer: PeerId) {
        let mut guard = self.hub.inner.lock().unwrap();
        guard.in_flight.retain(|pkt| pkt.to != peer && pkt.from != peer);
        if let Some(inbox) = guard.inboxes.get_mut(&peer) {
            inbox.clear();
        }
        guard
            .last_reliable_deliver_ms
            .retain(|&(from, to), _| from != peer && to != peer);
    }

    fn reset_peer_reliable(&mut self, peer: PeerId) {
        let mut guard = self.hub.inner.lock().unwrap();
        guard
            .in_flight
            .retain(|pkt| !(pkt.channel == Channel::ReliableOrdered && (pkt.to == peer || pkt.from == peer)));
        guard
            .last_reliable_deliver_ms
            .retain(|&(from, to), _| from != peer && to != peer);
    }
}

// ============================================================================
// MTU-Safe Native UDP Transport (12-byte header, Fragmentation, Out-of-Order Reliable)
// ============================================================================

const UDP_MAGIC: u16 = 0xA99E;
const FLAG_ACK_ONLY: u8 = 1 << 0;
const HEADER_LEN: usize = 12;
/// Strictly below IPv6/VPN/PPPoE/Radmin MTU (1280-1400 bytes) to prevent IP fragmentation drops!
const MAX_FRAG_PAYLOAD: usize = 1100;
const RETRANSMIT_MS: u64 = 65;
const FRAG_TIMEOUT_MS: u64 = 4000;

struct PendingReliable {
    seq: u16,
    to: PeerId,
    frame: Vec<u8>,
    last_sent_ms: u64,
    retry_count: u8,
}

struct FragAssembly {
    channel: Channel,
    total: u8,
    received: u8,
    parts: Vec<Option<Vec<u8>>>,
    created_ms: u64,
}

#[inline]
fn seq_greater(a: u16, b: u16) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 32768
}

/// Lightweight, MTU-safe native UDP transport with:
/// - Automatic fragmentation & reassembly (1100-byte datagrams, safe over VPN/Internet)
/// - Out-of-order buffering & selective per-packet ACK/retransmit on `ReliableOrdered`
/// - Unreliable low-latency delivery on `UnreliableInput` & `UnreliableSnapshot`
pub struct UdpTransport {
    socket: UdpSocket,
    local_peer: PeerId,
    is_server: bool,
    next_peer_id: u32,
    next_frag_id: u16,
    addr_to_peer: HashMap<SocketAddr, PeerId>,
    peer_to_addr: BTreeMap<PeerId, SocketAddr>,
    next_reliable_seq: BTreeMap<PeerId, u16>,
    expected_reliable_seq: BTreeMap<PeerId, u16>,
    reliable_ooo_buf: BTreeMap<PeerId, BTreeMap<u16, Vec<u8>>>,
    pending_reliable: Vec<PendingReliable>,
    reassembly: HashMap<(PeerId, u16), FragAssembly>,
    recv_queue: Vec<(PeerId, Channel, Vec<u8>)>,
    now_ms: u64,
    recv_buf: Vec<u8>,
}

impl UdpTransport {
    pub fn bind_server(bind_addr: &str) -> io::Result<Self> {
        let socket = UdpSocket::bind(bind_addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            local_peer: PeerId::SERVER,
            is_server: true,
            next_peer_id: 1,
            next_frag_id: 1,
            addr_to_peer: HashMap::new(),
            peer_to_addr: BTreeMap::new(),
            next_reliable_seq: BTreeMap::new(),
            expected_reliable_seq: BTreeMap::new(),
            reliable_ooo_buf: BTreeMap::new(),
            pending_reliable: Vec::new(),
            reassembly: HashMap::new(),
            recv_queue: Vec::new(),
            now_ms: 0,
            recv_buf: vec![0u8; 65507],
        })
    }

    pub fn bind_client(server_addr: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_nonblocking(true)?;
        let mut addr_to_peer = HashMap::new();
        let mut peer_to_addr = BTreeMap::new();
        addr_to_peer.insert(server_addr, PeerId::SERVER);
        peer_to_addr.insert(PeerId::SERVER, server_addr);

        Ok(Self {
            socket,
            local_peer: PeerId(1),
            is_server: false,
            next_peer_id: 2,
            next_frag_id: 1,
            addr_to_peer,
            peer_to_addr,
            next_reliable_seq: BTreeMap::new(),
            expected_reliable_seq: BTreeMap::new(),
            reliable_ooo_buf: BTreeMap::new(),
            pending_reliable: Vec::new(),
            reassembly: HashMap::new(),
            recv_queue: Vec::new(),
            now_ms: 0,
            recv_buf: vec![0u8; 65507],
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn set_local_peer(&mut self, peer_id: PeerId) {
        self.local_peer = peer_id;
    }

    #[allow(clippy::too_many_arguments)]
    fn build_frame(
        channel: Channel,
        flags: u8,
        seq: u16,
        ack: u16,
        frag_id: u16,
        frag_idx: u8,
        frag_count: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(&UDP_MAGIC.to_le_bytes());
        out.push(channel as u8);
        out.push(flags);
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&ack.to_le_bytes());
        out.extend_from_slice(&frag_id.to_le_bytes());
        out.push(frag_idx);
        out.push(frag_count);
        out.extend_from_slice(payload);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn send_single_chunk(
        &mut self,
        to: PeerId,
        addr: SocketAddr,
        channel: Channel,
        frag_id: u16,
        frag_idx: u8,
        frag_count: u8,
        chunk: &[u8],
    ) {
        if channel == Channel::ReliableOrdered {
            let seq_entry = self.next_reliable_seq.entry(to).or_insert(1);
            let seq = *seq_entry;
            *seq_entry = seq_entry.wrapping_add(1);
            if *seq_entry == 0 {
                *seq_entry = 1;
            }
            let frame = Self::build_frame(channel, 0, seq, 0, frag_id, frag_idx, frag_count, chunk);
            let _ = self.socket.send_to(&frame, addr);
            self.pending_reliable.push(PendingReliable {
                seq,
                to,
                frame,
                last_sent_ms: self.now_ms,
                retry_count: 0,
            });
        } else {
            let frame = Self::build_frame(channel, 0, 0, 0, frag_id, frag_idx, frag_count, chunk);
            let _ = self.socket.send_to(&frame, addr);
        }
    }

    fn deliver_reassembled(
        &mut self,
        peer_id: PeerId,
        channel: Channel,
        frag_id: u16,
        frag_idx: u8,
        frag_count: u8,
        payload: Vec<u8>,
    ) {
        if frag_count <= 1 {
            self.recv_queue.push((peer_id, channel, payload));
            return;
        }
        if frag_idx >= frag_count {
            return;
        }
        let key = (peer_id, frag_id);
        let entry = self.reassembly.entry(key).or_insert_with(|| FragAssembly {
            channel,
            total: frag_count,
            received: 0,
            parts: vec![None; frag_count as usize],
            created_ms: self.now_ms,
        });
        if entry.parts[frag_idx as usize].is_none() {
            entry.parts[frag_idx as usize] = Some(payload);
            entry.received += 1;
        }
        if entry.received == entry.total {
            if let Some(done) = self.reassembly.remove(&key) {
                let mut combined = Vec::new();
                for part in done.parts.into_iter().flatten() {
                    combined.extend_from_slice(&part);
                }
                self.recv_queue.push((peer_id, done.channel, combined));
            }
        }
    }

    fn push_reliable_packet(
        &mut self,
        peer_id: PeerId,
        seq: u16,
        frag_id: u16,
        frag_idx: u8,
        frag_count: u8,
        payload: Vec<u8>,
    ) {
        // Pack fragment metadata alongside payload so out-of-order reliable chunks reassemble in exact order
        let mut tagged = Vec::with_capacity(4 + payload.len());
        tagged.extend_from_slice(&frag_id.to_le_bytes());
        tagged.push(frag_idx);
        tagged.push(frag_count);
        tagged.extend_from_slice(&payload);

        let expected = self.expected_reliable_seq.entry(peer_id).or_insert(1);
        if seq == *expected {
            let mut next_exp = expected.wrapping_add(1);
            if next_exp == 0 {
                next_exp = 1;
            }
            *expected = next_exp;

            self.deliver_reassembled(
                peer_id,
                Channel::ReliableOrdered,
                frag_id,
                frag_idx,
                frag_count,
                payload,
            );

            // Drain any buffered out-of-order reliable packets that are now contiguous!
            loop {
                let cur_exp = *self.expected_reliable_seq.get(&peer_id).unwrap();
                let popped = self
                    .reliable_ooo_buf
                    .get_mut(&peer_id)
                    .and_then(|m| m.remove(&cur_exp));
                let Some(buf) = popped else { break };
                if buf.len() >= 4 {
                    let fid = u16::from_le_bytes([buf[0], buf[1]]);
                    let fidx = buf[2];
                    let fcnt = buf[3];
                    let data = buf[4..].to_vec();
                    let mut nxt = cur_exp.wrapping_add(1);
                    if nxt == 0 {
                        nxt = 1;
                    }
                    self.expected_reliable_seq.insert(peer_id, nxt);
                    self.deliver_reassembled(
                        peer_id,
                        Channel::ReliableOrdered,
                        fid,
                        fidx,
                        fcnt,
                        data,
                    );
                }
            }
        } else if seq_greater(seq, *expected) {
            self.reliable_ooo_buf
                .entry(peer_id)
                .or_default()
                .insert(seq, tagged);
        }
    }
}

impl NetTransport for UdpTransport {
    fn local_peer(&self) -> PeerId {
        self.local_peer
    }

    fn send(&mut self, to: PeerId, channel: Channel, payload: Vec<u8>) {
        let Some(&addr) = self.peer_to_addr.get(&to) else {
            return;
        };

        if payload.len() <= MAX_FRAG_PAYLOAD {
            self.send_single_chunk(to, addr, channel, 0, 0, 1, &payload);
        } else {
            let chunks: Vec<&[u8]> = payload.chunks(MAX_FRAG_PAYLOAD).collect();
            if chunks.len() > 250 {
                log::warn!("Dropping oversized packet ({} bytes)", payload.len());
                return;
            }
            let frag_id = self.next_frag_id;
            self.next_frag_id = self.next_frag_id.wrapping_add(1).max(1);
            let total = chunks.len() as u8;
            for (i, chunk) in chunks.into_iter().enumerate() {
                self.send_single_chunk(to, addr, channel, frag_id, i as u8, total, chunk);
            }
        }
    }

    fn poll(&mut self, now_ms: u64) {
        self.now_ms = now_ms;

        // 1) Drain incoming UDP datagrams
        loop {
            match self.socket.recv_from(&mut self.recv_buf) {
                Ok((len, src_addr)) => {
                    if len < HEADER_LEN {
                        continue;
                    }
                    let magic = u16::from_le_bytes([self.recv_buf[0], self.recv_buf[1]]);
                    if magic != UDP_MAGIC {
                        continue;
                    }
                    let Some(channel) = Channel::from_u8(self.recv_buf[2]) else {
                        continue;
                    };
                    let flags = self.recv_buf[3];
                    let seq = u16::from_le_bytes([self.recv_buf[4], self.recv_buf[5]]);
                    let ack = u16::from_le_bytes([self.recv_buf[6], self.recv_buf[7]]);
                    let frag_id = u16::from_le_bytes([self.recv_buf[8], self.recv_buf[9]]);
                    let frag_idx = self.recv_buf[10];
                    let frag_count = self.recv_buf[11];
                    let payload = self.recv_buf[HEADER_LEN..len].to_vec();

                    let peer_id = if let Some(&pid) = self.addr_to_peer.get(&src_addr) {
                        pid
                    } else if self.is_server {
                        let pid = PeerId(self.next_peer_id);
                        self.next_peer_id += 1;
                        self.addr_to_peer.insert(src_addr, pid);
                        self.peer_to_addr.insert(pid, src_addr);
                        pid
                    } else {
                        continue;
                    };

                    if (flags & FLAG_ACK_ONLY) != 0 {
                        // Selective per-sequence ACK removal
                        self.pending_reliable
                            .retain(|p| !(p.to == peer_id && p.seq == ack));
                        continue;
                    }

                    if channel == Channel::ReliableOrdered {
                        // Immediately ACK this exact sequence number
                        let ack_frame = Self::build_frame(
                            Channel::ReliableOrdered,
                            FLAG_ACK_ONLY,
                            0,
                            seq,
                            0,
                            0,
                            1,
                            &[],
                        );
                        let _ = self.socket.send_to(&ack_frame, src_addr);
                        self.push_reliable_packet(
                            peer_id, seq, frag_id, frag_idx, frag_count, payload,
                        );
                    } else {
                        self.deliver_reassembled(
                            peer_id, channel, frag_id, frag_idx, frag_count, payload,
                        );
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                // On Windows, a disconnected client triggers WSAECONNRESET on the shared server socket;
                // ignore it so we keep draining datagrams from all other healthy peers.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(_) => break,
            }
        }

        // 2) Retransmit unacknowledged reliable packets with exponential backoff (65ms..520ms)
        for pending in &mut self.pending_reliable {
            let backoff_ms = RETRANSMIT_MS << pending.retry_count.min(3);
            if now_ms.saturating_sub(pending.last_sent_ms) >= backoff_ms {
                if let Some(&addr) = self.peer_to_addr.get(&pending.to) {
                    let _ = self.socket.send_to(&pending.frame, addr);
                }
                pending.last_sent_ms = now_ms;
                pending.retry_count = pending.retry_count.saturating_add(1);
            }
        }

        // 3) Evict stale incomplete unreliable fragments
        self.reassembly
            .retain(|_, asm| now_ms.saturating_sub(asm.created_ms) < FRAG_TIMEOUT_MS);
    }

    fn recv(&mut self) -> Vec<(PeerId, Channel, Vec<u8>)> {
        std::mem::take(&mut self.recv_queue)
    }

    fn connected_peers(&self) -> Vec<PeerId> {
        self.peer_to_addr.keys().copied().collect()
    }

    fn disconnect_peer(&mut self, peer: PeerId) {
        if let Some(addr) = self.peer_to_addr.remove(&peer) {
            self.addr_to_peer.remove(&addr);
        }
        self.reset_peer_reliable(peer);
    }

    fn reset_peer_reliable(&mut self, peer: PeerId) {
        self.next_reliable_seq.remove(&peer);
        self.expected_reliable_seq.remove(&peer);
        self.reliable_ooo_buf.remove(&peer);
        self.pending_reliable.retain(|p| p.to != peer);
        self.reassembly.retain(|&(pid, _), _| pid != peer);
    }
}
