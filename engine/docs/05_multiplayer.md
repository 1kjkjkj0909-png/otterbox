# 05. Нативный мультиплеер (`approx_net`)

Модуль [`approx_net`](../crates/approx_net) обеспечивает плавный авторитетный мультиплеер поверх `ApproxWorld`, устойчивый к **высокому пингу (200+ мс), джиттеру (30+ мс) и потерям пакетов (10%+)**.

---

## 1. Архитектура сети

```mermaid
flowchart LR
    subgraph Client["Клиент (ApproxWorld + NetClient)"]
        Pred["LocalPredictor\n(мгновенный локальный игрок)"]
        Interp["SnapshotInterpolator\n(Cubic Hermite + Slerp\nдля удалённых тел)"]
        Smooth["ErrorSmoother\n(плавное гашение поправок)"]
        Clock["NetClock + Time Dilation\n(±3% синхронизация тика)"]
    end

    subgraph Wire["NetTransport (UdpTransport 1100B MTU / InMemoryNetwork)"]
        UIn["UnreliableInput (8 тиков избыточности)"]
        USnap["UnreliableSnapshot (чанки по 22 тела)"]
        Rel["ReliableOrdered (фрагментация + селективный ACK)"]
    end

    subgraph Server["Сервер (Headless ApproxWorld + NetServer)"]
        Auth["Авторитетная физика + InputLog"]
        IM["Interest Management (опц. радиус)"]
    end

    Pred --> UIn --> Auth
    Auth --> IM --> USnap --> Interp
    Auth --> USnap --> Pred
    Auth <--> Rel <--> Client
    Pred --> Smooth
```

### Подключение плагина

```rust
App::new(AppConfig::default())
    .add_plugin(PhysicsPlugin::default())
    .add_plugin(NetPlugin::default()) // регистрирует NetId + ErrorSmoother
```

---

## 2. Транспорт (`NetTransport`)

### `UdpTransport` — боевой UDP поверх `std::net::UdpSocket`
- **MTU-безопасная фрагментация (1100 байт):** большие сообщения (например `MapSnapshot` на сотни объектов или 9+ КБ данных) автоматически дробятся на чанки <= 1100 байт — пакеты не теряются на IP-фрагментации в VPN (Radmin, ZeroTier), PPPoE и IPv6.
- **3 логических канала (`Channel`):**
  - `Channel::UnreliableInput` — минимальная задержка; клиент шлёт последние 8 тиков ввода (`input_redundancy = 8`).
  - `Channel::UnreliableSnapshot` — чанки состояний `NetEntityState` (~38 байт на объект, с `QuantizedQuat` — 6 байт вместо 16).
  - `Channel::ReliableOrdered` — гарантированная упорядоченная доставка с буферизацией out-of-order пакетов и селективным ретрансмитом (каждые 65 мс).
- **Чистое отключение и переподключение:** `transport.disconnect_peer(peer)` (вызывается автоматически сервером при `Disconnect` и по `peer_timeout_ms`) очищает таблицу адресов, очередь ретрансмита и счётчики последовательностей.

### `InMemoryNetwork` + `LinkConditioner` — детерминированные тесты сети
Позволяет запустить сервер и N клиентов в одном процессе с симуляцией плохого интернета:

```rust
let net = InMemoryNetwork::new(
    LinkConditioner {
        latency_ms: 100, // 200ms RTT
        jitter_ms: 30,
        loss_rate: 0.10, // 10% потерь!
    },
    2026, // детерминированный seed
);
let mut server = NetServer::new(net.add_peer(PeerId::SERVER), ServerConfig::default());
let mut client = NetClient::new(net.add_peer(PeerId(1)));
```

---

## 3. Сервер (`NetServer`)

### Конфигурация `ServerConfig`

```rust
let config = ServerConfig {
    snapshot_every_n_ticks: 2,      // 30 Гц при 60 Гц симуляции
    max_entities_per_packet: 22,    // < 1100 байт на UDP-датаграмму
    peer_timeout_ms: 8000,          // автокик пропавших клиентов через 8 сек
    interest_radius: Some(60.0),    // опц.: слать только объекты в радиусе 60 м
};
```

### Типичный тик сервера (headless или фоновый listen-server)

```rust
// 1. Принимаем пакеты (Hello, ClientInputs, Ping, Disconnect, таймауты)
server.poll_incoming(&mut world, now_ms);

// 2. Обрабатываем вошедших и вышедших игроков
for peer in server.take_joined_peers() {
    let spawns = collect_world_spawns(&world);
    server.send_map_snapshot_to(peer, world.tick, spawns);
    // Спавним сущность нового игрока и рассылаем всем:
    let player_desc = spawn_player(&mut world, peer);
    server.broadcast_spawn(player_desc);
}
for peer in server.take_disconnected_peers() {
    if let Some(net_id) = despawn_player(&mut world, peer) {
        server.broadcast_despawn(net_id);
    }
}

// 3. Шагаем авторитетную симуляцию (без ExtractStage)
schedule.run_tick(&mut world, false);

// 4. Рассылаем компактные состояния (обычно или с Interest Management)
let states = collect_net_states(&world);
server.broadcast_state_update(world.tick, &states);
// Или с пространственной фильтрацией по радиусу:
// server.broadcast_state_update_with_interest(world.tick, &states, &peer_positions);
```

> **Защита от некорректных тиков:** `NetServer::poll_incoming` автоматически отбрасывает слишком старые вводы (`tick + 4 < world.tick`) и зажимает будущие вводы в пределах `world.tick + 60`, а дублирующие `Hello` не сбрасывают `last_received_input_tick`.

---

## 4. Клиент (`NetClient`): плавность на высоких пингах

1. **Удалённые игроки и физические тела (`SnapshotInterpolator`):**
   - `NetClock` непрерывно оценивает RTT и джиттер по `Ping`/`Pong` (каждые 400 мс) и адаптивно держит буфер интерполяции от 50 мс (LAN) до ~200 мс (высокий джиттер).
   - `client.sample_remote_entities(dt)` строит **кубический сплайн Эрмита (Cubic Hermite)** по позициям и скоростям `v0, v1` + **Quaternion Slerp** по вращению, а при краткой задержке пакета выполняет затухающую экстраполяцию (до 180 мс).
   - **Важно:** применяйте сэмплированные состояния **и в ECS `Transform`, и в `PhysicsWorld::set_body_state(...)`**, чтобы локальный Rapier не боролся с интерполяцией!
2. **Локальный игрок (`LocalPredictor` + `ErrorSmoother`):**
   - Игрок управляется мгновенно без задержки; каждый тик записывается через `client.predictor.record(tick, input, pos, vel)`.
   - При приходе авторитетного состояния от сервера `client.take_local_reconcile()` возвращает:
     - `ReconcileResult::InSync` — ошибка в пределах `tolerance_m` (по умолчанию `0.14 м`), ничего не трогаем.
     - `ReconcileResult::SoftReconcile { authoritative, pending_inputs }` — откатываем игрока в `authoritative`, переигрываем `pending_inputs`, а разницу `old_pos - new_pos` кладём в `ErrorSmoother` (`world.resources.get_mut::<ErrorSmoother>()`), который плавно растворит её за ~80 мс без рывка!
     - `ReconcileResult::HardSnap(auth)` — телепорт (> 5 м), мгновенно ставим в `auth`.
   - **Защита от out-of-order пакетов:** `NetClient` запоминает `last_reconciled_server_tick` и отбрасывает запоздавшие `StateUpdate`, чтобы старый пакет никогда не вызвал ложный `HardSnap` назад.
   - **Свободная нумерация `NetId`:** по умолчанию локальная сущность определяется автоматически из `NetSpawnDesc` с `desc.owner == local_peer` (или явно через `client.set_local_net_id(id)`).
3. **Time Dilation:** `NetClient` плавно подкручивает `world.timestep.time_scale` в пределах `0.97..=1.03`, чтобы ввод клиента всегда приходил на сервер ровно на `half_rtt + 2` тика раньше нужного тика.
4. **Телеметрия в инспектор / консоль:** записывайте `NetTelemetry { active, rtt_ms, rollbacks }` в `world.resources` на `on_tick`, и `approx_app` автоматически покажет пинг и реконсиляции в `EngineTelemetry`.

---

## 5. Listen-server vs Dedicated Server

- **Dedicated Server:** отдельный бинарник без `approx_render` и `approx_app` — использует `Simulation::builder` + `NetServer<UdpTransport>`.
- **Listen-server (как в `../otterbox` и `examples/04_multiplayer_demo.rs`):** в одном процессе клиента поднимается фоновый поток с отдельным headless `ApproxWorld` и `NetServer<UdpTransport>`, к которому локальный клиент подключается на `127.0.0.1:<port>`, а друзья — по внешнему/VPN IP. Благодаря полной изоляции миров два `ApproxWorld` не мешают друг другу.
