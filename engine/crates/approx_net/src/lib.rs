//! Native multiplayer for `approximate`:
//! - MTU-safe `UdpTransport` (1100-byte fragmentation/reassembly + out-of-order `ReliableOrdered`)
//!   and deterministic `InMemoryTransport` with latency/jitter/packet-loss simulation.
//! - Authoritative `NetServer` replicating maps, spawns, despawns, and compact state chunks.
//! - High-ping-smooth `NetClient`: Cubic Hermite + Slerp `SnapshotInterpolator` for remote
//!   entities + zero-latency `LocalPredictor` with soft reconciliation & `ErrorSmoother`.

pub mod interp;
pub mod protocol;
pub mod session;
pub mod transport;

pub use interp::{
    ErrorSmoother, LocalPredictor, NetClock, PredictedFrame, PropCorrection, PropPredictor,
    ReconcileResult, SampledEntityState, SnapshotInterpolator,
};
pub use protocol::{
    Channel, NetEntityState, NetId, NetMessage, NetSpawnDesc, PeerId, QuantizedQuat,
};
pub use session::{ClientNetStats, IncomingMapReset, NetClient, NetServer, ServerConfig};
pub use transport::{
    InMemoryNetwork, InMemoryTransport, LinkConditioner, NetTransport, UdpTransport,
};

use approx_core::{ApproxWorld, Plugin, ScheduleBuilder, TYPE_NET_ID};

/// Modular plugin installing networking component registration (`NetId`) and visual
/// reconciliation smoothing (`ErrorSmoother`) into an [`ApproxWorld`].
pub struct NetPlugin {
    pub error_decay_rate: f32,
}

impl Default for NetPlugin {
    fn default() -> Self {
        Self {
            error_decay_rate: 12.0,
        }
    }
}

impl NetPlugin {
    pub const fn with_decay_rate(error_decay_rate: f32) -> Self {
        Self { error_decay_rate }
    }
}

impl Plugin for NetPlugin {
    fn name(&self) -> &'static str {
        "NetPlugin"
    }

    fn build(&self, world: &mut ApproxWorld, _schedule: &mut ScheduleBuilder) {
        world.registry.register_component::<NetId>(TYPE_NET_ID);
        world
            .resources
            .insert(ErrorSmoother::new(self.error_decay_rate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx_core::{ApproxWorld, PlayerId, PlayerInput, WorldId};
    use glam::{Quat, Vec3};

    #[test]
    fn quantized_quat_roundtrip_is_accurate() {
        let samples = [
            Quat::IDENTITY,
            Quat::from_rotation_y(1.234),
            Quat::from_euler(glam::EulerRot::YXZ, 0.7, -0.4, 2.1),
            Quat::from_axis_angle(Vec3::new(1.0, 2.0, -3.0).normalize(), 2.8),
        ];
        for q in samples {
            let encoded = QuantizedQuat::from_quat(q);
            let decoded = encoded.to_quat();
            let dot = q.normalize().dot(decoded.normalize()).abs();
            assert!(dot > 0.9999, "QuantizedQuat precision too low: dot = {dot}");
        }
    }

    #[test]
    fn udp_transport_fragments_and_reassembles_large_reliable_packets() {
        let mut srv = UdpTransport::bind_server("127.0.0.1:0").unwrap();
        let addr = srv.local_addr().unwrap();
        let mut cli = UdpTransport::bind_client(addr).unwrap();

        // 9000-byte payload (> 8 fragments at 1100-byte MTU!)
        let big_payload: Vec<u8> = (0..9000).map(|i| (i % 251) as u8).collect();
        cli.send(PeerId::SERVER, Channel::ReliableOrdered, big_payload.clone());

        let mut received = Vec::new();
        for step in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let now = step * 10;
            srv.poll(now);
            cli.poll(now);
            received.extend(srv.recv());
            if !received.is_empty() {
                break;
            }
        }
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].1, Channel::ReliableOrdered);
        assert_eq!(received[0].2, big_payload);
    }

    #[test]
    fn high_ping_200ms_and_10pct_loss_converges_smoothly() {
        // Extreme stress test: 200ms RTT (100ms one-way) + 30ms jitter + 10% packet loss!
        let net = InMemoryNetwork::new(
            LinkConditioner {
                latency_ms: 100,
                jitter_ms: 30,
                loss_rate: 0.10,
            },
            2026,
        );

        let mut server = NetServer::new(net.add_peer(PeerId::SERVER), ServerConfig::default());
        let mut client1 = NetClient::new(net.add_peer(PeerId(1)));
        let mut client2 = NetClient::new(net.add_peer(PeerId(2)));

        let mut srv_world = ApproxWorld::new(WorldId(0)).with_hz(60.0);
        let mut c1_world = ApproxWorld::new(WorldId(1)).with_hz(60.0);
        let mut c2_world = ApproxWorld::new(WorldId(2)).with_hz(60.0);

        client1.send_hello("Alice");
        client2.send_hello("Bob");

        let mut p1_pos = Vec3::new(-3.0, 0.5, 0.0);
        let mut p2_pos = Vec3::new(3.0, 0.5, 0.0);
        let mut c1_remote_p2 = p2_pos;
        let mut c2_remote_p1 = p1_pos;

        let dt = 1.0 / 60.0;
        for step in 0..360u64 {
            let now_ms = step * 16;

            // Clients poll and send inputs
            client1.poll(&mut c1_world, now_ms);
            client2.poll(&mut c2_world, now_ms);

            if client1.stats.connected {
                let inp = if step < 180 {
                    PlayerInput {
                        move_axis: [1.0, 0.0],
                        ..Default::default()
                    }
                } else {
                    PlayerInput::default()
                };
                client1.record_and_send_input(&mut c1_world, inp);
                c1_world.tick = c1_world.tick.next();
                for s in client1.sample_remote_entities(dt) {
                    if s.net_id == NetId(2) {
                        c1_remote_p2 = s.position;
                    }
                }
            }

            if client2.stats.connected {
                let inp = if step < 180 {
                    PlayerInput {
                        move_axis: [-1.0, 0.0],
                        ..Default::default()
                    }
                } else {
                    PlayerInput::default()
                };
                client2.record_and_send_input(&mut c2_world, inp);
                c2_world.tick = c2_world.tick.next();
                for s in client2.sample_remote_entities(dt) {
                    if s.net_id == NetId(1) {
                        c2_remote_p1 = s.position;
                    }
                }
            }

            // Authoritative server step
            server.poll_incoming(&mut srv_world, now_ms);
            let i1 = srv_world.input_log.get_or_latest(srv_world.tick, PlayerId(1));
            let i2 = srv_world.input_log.get_or_latest(srv_world.tick, PlayerId(2));
            let v1 = Vec3::new(i1.move_axis[0] * 5.0, 0.0, 0.0);
            let v2 = Vec3::new(i2.move_axis[0] * 5.0, 0.0, 0.0);
            p1_pos += v1 * dt;
            p2_pos += v2 * dt;
            srv_world.tick = srv_world.tick.next();

            let states = [
                NetEntityState {
                    net_id: NetId(1),
                    pos: p1_pos.to_array(),
                    rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                    linvel: v1.to_array(),
                    angvel: [0.0; 3],
                },
                NetEntityState {
                    net_id: NetId(2),
                    pos: p2_pos.to_array(),
                    rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                    linvel: v2.to_array(),
                    angvel: [0.0; 3],
                },
            ];
            server.broadcast_state_update(srv_world.tick, &states);
        }

        assert!(client1.stats.connected && client2.stats.connected);
        assert!(
            (p2_pos - c1_remote_p2).length() < 0.05,
            "Client1 remote P2 diverged under 200ms ping + 10% loss: srv={p2_pos}, c1={c1_remote_p2}"
        );
        assert!(
            (p1_pos - c2_remote_p1).length() < 0.05,
            "Client2 remote P1 diverged under 200ms ping + 10% loss: srv={p1_pos}, c2={c2_remote_p1}"
        );
    }

    #[test]
    fn udp_disconnect_cleans_peer_and_allows_clean_reconnect() {
        let mut srv = NetServer::new(
            UdpTransport::bind_server("127.0.0.1:0").unwrap(),
            ServerConfig {
                peer_timeout_ms: 5000,
                ..Default::default()
            },
        );
        let addr = srv.transport.local_addr().unwrap();
        let mut srv_world = ApproxWorld::new(WorldId(0)).with_hz(60.0);

        // Client 1 connects, then cleanly disconnects
        let mut c1 = NetClient::new(UdpTransport::bind_client(addr).unwrap());
        let mut c1_world = ApproxWorld::new(WorldId(1)).with_hz(60.0);
        c1.send_hello("PlayerA");

        for step in 0..20u64 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let now = step * 10;
            srv.poll_incoming(&mut srv_world, now);
            c1.poll(&mut c1_world, now);
            if c1.stats.connected {
                break;
            }
        }
        assert!(c1.stats.connected);
        assert_eq!(srv.client_peers().len(), 1);

        c1.send_disconnect();
        for step in 20..40u64 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let now = step * 10;
            c1.poll(&mut c1_world, now);
            srv.poll_incoming(&mut srv_world, now);
            if srv.client_peers().is_empty() {
                break;
            }
        }
        assert!(srv.client_peers().is_empty());
        assert_eq!(srv.take_disconnected_peers().len(), 1);
        assert!(srv.transport.connected_peers().is_empty());

        // New client reconnects cleanly
        let mut c2 = NetClient::new(UdpTransport::bind_client(addr).unwrap());
        let mut c2_world = ApproxWorld::new(WorldId(2)).with_hz(60.0);
        c2.send_hello("PlayerB");
        for step in 40..70u64 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let now = step * 10;
            srv.poll_incoming(&mut srv_world, now);
            c2.poll(&mut c2_world, now);
            if c2.stats.connected {
                break;
            }
        }
        assert!(c2.stats.connected);
        assert_eq!(srv.client_peers().len(), 1);
    }

    #[test]
    fn late_out_of_order_state_update_does_not_trigger_backward_hard_snap() {
        let net = InMemoryNetwork::new(LinkConditioner::default(), 7);
        let mut server = NetServer::new(net.add_peer(PeerId::SERVER), ServerConfig::default());
        let mut client = NetClient::new(net.add_peer(PeerId(1)));
        let mut srv_w = ApproxWorld::new(WorldId(0));
        let mut cli_w = ApproxWorld::new(WorldId(1));

        client.send_hello("Tester");
        server.poll_incoming(&mut srv_w, 0);
        client.poll(&mut cli_w, 0);
        assert!(client.stats.connected);

        // Client predicts ticks 10, 11, 12
        for t in 10..=12u64 {
            client.predictor.record(
                approx_core::TickId(t),
                PlayerInput::default(),
                Vec3::new(t as f32, 0.0, 0.0),
                Vec3::X,
            );
        }

        // Newer authoritative tick 12 arrives first and matches
        let st12 = NetEntityState {
            net_id: NetId(1),
            pos: [12.0, 0.0, 0.0],
            rot: QuantizedQuat::from_quat(Quat::IDENTITY),
            linvel: [1.0, 0.0, 0.0],
            angvel: [0.0; 3],
        };
        server.config.snapshot_every_n_ticks = 1;
        server.broadcast_state_update(approx_core::TickId(12), &[st12]);
        client.poll(&mut cli_w, 16);
        assert!(matches!(
            client.take_local_reconcile(),
            Some(ReconcileResult::InSync)
        ));

        // Now an old out-of-order packet for tick 10 arrives AFTER tick 12 was reconciled!
        let st10 = NetEntityState {
            net_id: NetId(1),
            pos: [10.0, 0.0, 0.0],
            rot: QuantizedQuat::from_quat(Quat::IDENTITY),
            linvel: [1.0, 0.0, 0.0],
            angvel: [0.0; 3],
        };
        server.broadcast_state_update(approx_core::TickId(10), &[st10]);
        client.poll(&mut cli_w, 32);
        assert!(
            client.take_local_reconcile().is_none(),
            "Out-of-order older server_tick must be ignored instead of triggering HardSnap!"
        );
    }

    #[test]
    fn server_interest_management_filters_distant_entities() {
        let net = InMemoryNetwork::new(LinkConditioner::default(), 11);
        let mut server = NetServer::new(
            net.add_peer(PeerId::SERVER),
            ServerConfig {
                snapshot_every_n_ticks: 1,
                interest_radius: Some(15.0),
                ..Default::default()
            },
        );
        let mut client = NetClient::new(net.add_peer(PeerId(1)));
        let mut srv_w = ApproxWorld::new(WorldId(0));
        let mut cli_w = ApproxWorld::new(WorldId(1));

        client.send_hello("Observer");
        server.poll_incoming(&mut srv_w, 0);
        client.poll(&mut cli_w, 0);
        assert!(client.stats.connected);

        let states = [
            NetEntityState {
                net_id: NetId(1),
                pos: [0.0, 0.0, 0.0],
                rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                linvel: [0.0; 3],
                angvel: [0.0; 3],
            },
            NetEntityState {
                net_id: NetId(50),
                pos: [5.0, 0.0, 0.0], // inside 15m radius
                rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                linvel: [0.0; 3],
                angvel: [0.0; 3],
            },
            NetEntityState {
                net_id: NetId(99),
                pos: [100.0, 0.0, 0.0], // outside 15m radius
                rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                linvel: [0.0; 3],
                angvel: [0.0; 3],
            },
        ];
        let mut obs = std::collections::BTreeMap::new();
        obs.insert(PeerId(1), Vec3::ZERO);
        server.broadcast_state_update_with_interest(approx_core::TickId(5), &states, &obs);
        client.poll(&mut cli_w, 16);

        let sampled = client.sample_remote_entities(1.0 / 60.0);
        assert!(sampled.iter().any(|s| s.net_id == NetId(50)));
        assert!(
            !sampled.iter().any(|s| s.net_id == NetId(99)),
            "Entity beyond interest_radius should not be sent"
        );
    }

    #[test]
    fn server_evicts_timed_out_peers() {
        let net = InMemoryNetwork::new(LinkConditioner::default(), 99);
        let mut server = NetServer::new(
            net.add_peer(PeerId::SERVER),
            ServerConfig {
                peer_timeout_ms: 500,
                ..Default::default()
            },
        );
        let mut client = NetClient::new(net.add_peer(PeerId(1)));
        let mut srv_w = ApproxWorld::new(WorldId(0));

        client.send_hello("Silent");
        server.poll_incoming(&mut srv_w, 100);
        assert_eq!(server.client_peers(), vec![PeerId(1)]);

        // Advance time past peer_timeout_ms without hearing from client
        server.poll_incoming(&mut srv_w, 700);
        assert!(server.client_peers().is_empty());
        assert_eq!(server.take_disconnected_peers(), vec![PeerId(1)]);
    }

    #[test]
    fn same_peer_crash_reconnect_resets_reliable_and_succeeds() {
        let net = InMemoryNetwork::new(LinkConditioner::default(), 42);
        let mut server = NetServer::new(net.add_peer(PeerId::SERVER), ServerConfig::default());
        let mut srv_w = ApproxWorld::new(WorldId(0));

        // Client 1 connects cleanly, then disappears WITHOUT sending Disconnect
        let mut c1 = NetClient::new(net.add_peer(PeerId(1)));
        let mut c1_w = ApproxWorld::new(WorldId(1));
        c1.send_hello("OldClient");
        server.poll_incoming(&mut srv_w, 10);
        c1.poll(&mut c1_w, 10);
        assert!(c1.stats.connected);
        let _ = server.take_joined_peers();

        // Simulate client crashing and restarting on the same peer/address before timeout
        drop(c1);
        let mut c1_restarted = NetClient::new(net.add_peer(PeerId(1)));
        let mut c1_w2 = ApproxWorld::new(WorldId(2));
        c1_restarted.send_hello("RestartedClient");
        server.poll_incoming(&mut srv_w, 20);
        c1_restarted.poll(&mut c1_w2, 20);

        assert!(
            c1_restarted.stats.connected,
            "Restarted client on same peer must receive Welcome immediately"
        );
        assert_eq!(server.take_joined_peers(), vec![PeerId(1)]);
    }

    #[test]
    fn client_target_lead_covers_full_rtt_and_recovers_from_stall() {
        // 200ms RTT (100ms one-way)
        let net = InMemoryNetwork::new(
            LinkConditioner {
                latency_ms: 100,
                jitter_ms: 0,
                loss_rate: 0.0,
            },
            77,
        );
        let mut server = NetServer::new(
            net.add_peer(PeerId::SERVER),
            ServerConfig {
                snapshot_every_n_ticks: 1,
                ..Default::default()
            },
        );
        let mut client = NetClient::new(net.add_peer(PeerId(1)));
        let mut srv_w = ApproxWorld::new(WorldId(0)).with_hz(60.0);
        let mut cli_w = ApproxWorld::new(WorldId(1)).with_hz(60.0);

        client.send_hello("HighPing");
        for step in 0..80u64 {
            let now_ms = step * 16;
            server.poll_incoming(&mut srv_w, now_ms);
            client.poll(&mut cli_w, now_ms);
            srv_w.tick = srv_w.tick.next();
            cli_w.tick = cli_w.tick.next();
            // Also verify empty states heartbeat keeps client clock alive
            server.broadcast_state_update(srv_w.tick, &[]);
        }

        assert!(client.stats.connected);
        assert!(
            client.target_lead_ticks >= 14,
            "At 200ms RTT (12 ticks), target_lead_ticks must cover full RTT + margin, got {}",
            client.target_lead_ticks
        );

        // Simulate client freeze/stall of 50 ticks: client must snap instead of drifting for seconds
        cli_w.tick = approx_core::TickId(cli_w.tick.0.saturating_sub(50));
        for step in 80..95u64 {
            let now_ms = step * 16;
            server.poll_incoming(&mut srv_w, now_ms);
            client.poll(&mut cli_w, now_ms);
            srv_w.tick = srv_w.tick.next();
            cli_w.tick = cli_w.tick.next();
            server.broadcast_state_update(srv_w.tick, &[]);
        }
        let lead_after = cli_w.tick.0 as i64 - client.stats.last_server_tick.0 as i64;
        assert!(
            (lead_after - client.target_lead_ticks).abs() <= 2,
            "Client tick should snap back after >24 tick stall: lead={lead_after}, target={}",
            client.target_lead_ticks
        );
    }

    #[test]
    fn prop_predictor_does_not_pull_locally_pushed_box_backward_by_rtt() {
        let mut pred = PropPredictor::default();
        let box_id = NetId(101);
        let dt = 1.0 / 60.0;

        // Client simulates ticks 10..=16 pushing box forward from x=0 to x=1.2
        for t in 10..=16u64 {
            let x = (t - 10) as f32 * 0.2;
            pred.record(
                approx_core::TickId(t),
                box_id,
                Vec3::new(x, 0.5, 0.0),
                Quat::IDENTITY,
                Vec3::new(12.0, 0.0, 0.0),
            );
        }

        // Delayed StateUpdate arrives for server_tick=10 (where box was at x=0.0)
        // while client is already at tick=16 (x=1.2). Must be InSync (None) -> 0 pullback!
        let auth_t10 = NetEntityState {
            net_id: box_id,
            pos: [0.0, 0.5, 0.0],
            rot: QuantizedQuat::from_quat(Quat::IDENTITY),
            linvel: [12.0, 0.0, 0.0],
            angvel: [0.0; 3],
        };
        let corr = pred.evaluate(
            approx_core::TickId(10),
            auth_t10,
            6.0,
            dt,
            Vec3::new(1.2, 0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(12.0, 0.0, 0.0),
        );
        assert!(
            corr.is_none(),
            "Locally pushed box must NOT be pulled backward by RTT when tick 10 matches history!"
        );
    }

    #[test]
    fn net_clock_advances_monotonically_between_30hz_snapshots() {
        let mut clock = NetClock::new(1.0 / 60.0);
        clock.observe_server_tick(approx_core::TickId(100));
        let mut prev = clock.render_tick;

        for step in 1..=20u64 {
            if step % 2 == 0 {
                clock.observe_server_tick(approx_core::TickId(100 + step));
            }
            clock.advance(1.0 / 60.0);
            let delta = clock.render_tick - prev;
            assert!(
                delta > 0.94 && delta < 1.06,
                "NetClock render_tick step should be smooth without sawtooth jumps: delta={delta}"
            );
            prev = clock.render_tick;
        }
    }
}
