# Архитектура и план реализации движка `approximate`

Компактный, быстрый и модульный 3D-движок на **Rust** (проверено окружение: `rustc 1.99.1`, `cargo 1.99.1`). Объединяет ключевые идеи [`shallot`](https://github.com/dylanebert/shallot) (headless-ядро, независимые миры, детерминизм, снапшоты, плагины), **нативный мультиплеер** (авторитетный сервер + предсказание/откат) и перспективно-стабильный 3D пиксель-арт рендерер по [`texel-splatting`](https://github.com/dylanebert/texel-splatting).

Оценочный объём кода: **~4 000–6 000 строк Rust + ~500–800 строк WGSL**.

---

## 1. Общая архитектура

Ядро симуляции полностью отделено от GPU, окон и сети: один и тот же `ApproxWorld` работает как на клиенте, так и на headless-сервере, и в многомировых автотестах.

```mermaid
flowchart LR
    subgraph App["approx_app (Окно, ввод, цикл)"]
        Winit["winit + InputState"]
        DebugUI["egui инспектор (опц.)"]
    end

    subgraph Net["approx_net (Нативный мультиплеер)"]
        Transport["NetTransport (UDP / InMemory)"]
        Sync["Prediction + Rollback + DeltaSync"]
        Transport <--> Sync
    end

    subgraph Core["approx_core + approx_physics (Headless, мультимиры)"]
        InputLog["InputLog по (TickId, PlayerId)"]
        World["ApproxWorld (hecs + Resources)"]
        Sched["Свой DAG-планировщик (rayon)"]
        Phys["PhysicsWorld (rapier3d deterministic)"]
        Ring["SnapshotRing (64 тика, postcard)"]
        InputLog --> Sched
        Sched <--> World
        Sched <--> Phys
        World <--> Ring
        Phys <--> Ring
    end

    subgraph Bridge["Zero-alloc граница Core ↔ Render"]
        TB["TripleBuffer RenderSnapshot"]
    end

    subgraph Render["approx_render (wgpu / WGSL + glTF)"]
        RG["RenderGraph + RenderConfig"]
        P1["1. CubemapCapturePass"]
        P2["2. Compute Compact + TexelSplatPass"]
        P3["3. Lighting & StylizePass"]
        P4["4. OverlayPass"]
        RG --> P1 --> P2 --> P3 --> P4
    end

    Winit -->|ввод с TickId| InputLog
    Sync <-->|инпуты / дельта-снапшоты| InputLog
    Sync <-->|откат / переигровка| Ring
    Sched -->|ExtractStage| TB
    TB -->|prev/curr + alpha + error smooth| RG
    DebugUI -.->|живой RenderConfig| RG
    P4 --> Winit
```

---

## 2. Оптимизированная структура Cargo Workspace

Количество крейтов сокращено до **6** (убраны лишние прослойки `approx_assets` и `approx_plugins`: типизированные `Handle<T>` живут в `approx_core` без GPU-зависимостей, загрузка glTF/текстур — в `approx_render::assets`, базовые плагины — рядом со своими слоями).

```text
approximate/
├── Cargo.toml                         # Workspace manifest
├── ARCHITECTURE_PLAN.md               # Этот план
├── crates/
│   ├── approx_core/                   # Независимые миры, DAG-планировщик, FixedTick, InputLog, SnapshotRing, Handle<T>
│   ├── approx_physics/                # Детерминированный rapier3d, компоненты, SpatialQuery, CollisionEvent
│   ├── approx_net/                    # Нативный мультиплеер: UDP + InMemory транспорт, сервер/клиент, rollback, delta-sync
│   ├── approx_render/                 # Независимый wgpu-рендерер, RenderGraph, Texel Splatting, Forward, glTF, WGSL hot-reload
│   ├── approx_app/                    # winit, ввод, TripleBuffer-цикл, камеры, опц. egui инспектор
│   └── approximate/                   # Фасадный крейт (единые реэкспорты + prelude)
└── examples/
    ├── 01_headless_determinism.rs     # 1000 тиков физики, откат на 500-й тик, 2 независимых мира без GPU
    ├── 02_multiplayer_headless.rs     # Сервер + 2 клиента в одном процессе (80ms пинг, 5% потерь) -> проверка сходимости
    ├── 03_texel_splatting.rs          # Демо с .glb моделями, физикой и настройкой 3D пиксель-арта
    └── 04_multiplayer_demo.rs         # Полноценный клиент + выделенный/встроенный сервер по UDP с физикой и рендером
```

> В корне проекта уже есть готовые модели `machine_gun.glb`, `sniper_rifle.glb`, `steam_turbine.glb` — используем их для проверки glTF-загрузчика и демо Texel Splatting.

### Минимальный набор зависимостей
| Крейт | Зависимости | Зачем |
|---|---|---|
| `approx_core` | `hecs`, `rayon`, `glam`, `serde`, `postcard` | Быстрый архетипный ECS, пул потоков, SIMD-математика, компактная varint-сериализация |
| `approx_physics` | `rapier3d` (`enhanced-determinism`, `serde-serialize`) | Побитово детерминированная 3D-физика и сериализация состояния солвера |
| `approx_net` | `renet` (или тонкий UDP поверх `std::net::UdpSocket`), `postcard`, `approx_core` | Надёжные/ненадёжные UDP-каналы, авторитетный сервер, предсказание и откат |
| `approx_render` | `wgpu`, `bytemuck`, `glam`, `gltf`, `image`, `notify` (опц.) | Vulkan/DX12/Metal, WGSL, загрузка `.glb`/текстур, hot-reload шейдеров |
| `approx_app` | `winit`, `pollster`, `egui` + `egui-wgpu` + `egui-winit` (feature `debug-ui`) | Окно, ввод, цикл потоков, опциональный дебаг-инспектор |

---

## 3. Детальный дизайн подсистем

### 3.1. Независимые миры, ECS и свой многопоточный планировщик (`approx_core`)
* **Полная изоляция миров:** каждый `ApproxWorld` автономен — содержит `hecs::World`, `Resources`, `Events`, `TickId(u64)`, детерминированный PRNG (`SplitMix64` / `ChaCha8`), `InputLog` и `SnapshotRing`. Глобальных переменных нет; несколько миров могут шагать параллельно через `rayon`.
* **Типизированные хэндлы без GPU-зависимостей:** `Handle<T>` — лёгкий 64-битный `Copy` ID (`index + generation`). Компоненты `MeshHandle`, `MaterialHandle` спокойно работают в headless-сервере.
* **Свой многопоточный DAG-планировщик (`approx_core::schedule`):**
  * Фиксированные стадии тика: `Input` → `Gameplay` → `Physics` → `PostPhysics` → `Transform` → `Extract`.
  * Каждая система декларирует `Access` (`Read`/`Write` по `TypeId` компонентов и ресурсов, опционально `exclusive`, `before`/`after`).
  * `Schedule::build()` один раз строит DAG по конфликтам доступа и раскладывает системы на волны (`Vec<Vec<SystemId>>`); каждая волна исполняется параллельно через `rayon::scope`. (При росте числа систем исполнитель меняется на work-stealing DAG с `AtomicUsize` без изменения API систем.)
  * Единственный изолированный блок `unsafe` — `UnsafeWorldCell<'w>`, корректность которого гарантируется проверкой конфликтов на `build()` и покрыта тестами.
  * **Детерминированный `CommandBuffer`:** каждая система пишет `spawn`/`despawn`/`insert`/`remove` в свой локальный буфер, а применяются буферы **строго в порядке `SystemId`** в конце волны — порядок выдачи `Entity` ID всегда одинаков.
* **Снапшоты и кольцевой буфер (`SnapshotRing`):**
  * `ComponentRegistry` регистрирует сериализуемые компоненты и присваивает им стабильные `NetTypeId(u16)`.
  * Кольцевой буфер на `N` тиков (по умолчанию 64 тика ≈ 1 с) переиспользует выделенные буферы байт (`postcard`) без лишних аллокаций на каждый тик.

### 3.2. Детерминированная физика (`approx_physics`)
* `PhysicsWorld` хранится как ресурс внутри `ApproxWorld` (у каждого мира своя физика) и сериализуется вместе с ним в `WorldSnapshot`.
* **Важный компромисс `rapier3d`:** строгий побитовый детерминизм (`enhanced-determinism`) несовместим с внутренним многопоточным солвером Rapier (`parallel`). Поэтому:
  * **По умолчанию:** `enhanced-determinism` + `serde-serialize` — побитовая воспроизводимость на клиенте и сервере (критично для rollback-мультиплеера). Многопоточность работает в планировщике тика (`Gameplay`/`Transform`/`Extract`), между независимыми мирами и в отдельном рендер-потоке.
  * **Опциональный feature `physics-parallel`:** для оффлайн-сцен на тысячи активных тел без требования побитового отката.
* **API:** компоненты `RigidBody`, `Collider`, `Velocity`, `ExternalForce`, `PhysicsMaterial`, `CollisionLayers`, `Sensor`; ресурс `SpatialQuery` (`raycast`, `shapecast`); детерминированный поток `CollisionEvent`.

### 3.3. Нативный мультиплеер (`approx_net`)
Мультиплеер строится напрямую поверх детерминированного ядра, `TickId`, `InputLog` и `SnapshotRing` — без дублирования игровой логики.

* **Абстракция транспорта (`NetTransport`):**
  * `UdpTransport` — нативный UDP (3 канала: `UnreliableInput` с избыточной отправкой последних 3–5 тиков против потерь, `UnreliableSnapshot` для состояния мира, `ReliableOrdered` для подключения, спавна уровня и RPC-событий).
  * `InMemoryTransport` — локальный транспорт с настраиваемой симуляцией **пинга, джиттера и потери пакетов** (позволяет запускать сервер и клиентов в одном процессе и писать детерминированные интеграционные тесты сетевого кода).
* **Сетевая модель — Авторитетный сервер + Предсказание и Откат (Prediction + Reconciliation):**
  1. **Сервер (headless `ApproxWorld`):** получает вводы клиентов с привязкой к `TickId`, валидирует их, шагает авторитетную симуляцию и рассылает компактные **дельта-снапшоты** (с базой от последнего подтверждённого клиентом тика `last_acked_tick`).
  2. **Клиент (`ApproxWorld`):** не ждёт ответа сервера — сразу предсказывает локальные тики по своему вводу и сохраняет состояния в `SnapshotRing`.
  3. **Откат и переигровка (Reconciliation):** при получении авторитетного снапшота на тик `T` клиент сравнивает хэш/компоненты со своим снимком тика `T`. При расхождении:
     * восстанавливает подтверждённый `WorldSnapshot` тика `T`;
     * мгновенно переигрывает тики `T+1 .. current_tick` по сохранённому `InputLog` (без `ExtractStage` на промежуточных тиках);
     * передаёт вектор визуальной поправки в рендерер (**Error Smoothing** — плавное затухание расхождения за ~50–100 мс, чтобы не было телепортов камеры/моделей).
* **Оптимизации трафика и времени:**
  * **Компактная сериализация:** `postcard` + квантование `Quat` (smallest-three — 6 байт вместо 16) и опциональное квантование координат/скоростей.
  * **Дельта-кодирование + Dirty tracking:** передаются только сущности с `NetId` и только изменившиеся компоненты; для далёких/статичных объектов — **Interest Management** (фильтр по радиусу/приоритету).
  * **Синхронизация часов (Time Dilation):** клиент мягко ускоряет/замедляет свой тик на ±1–3%, удерживая буфер ввода на сервере ровно в 1–2 тика.
  * **Listen-server (хост + игра в одном процессе):** благодаря независимым мирам клиент может поднять локальный серверный `ApproxWorld` в фоновом потоке и подключиться к нему через `InMemoryTransport`, а остальные игроки — через `UdpTransport`.

### 3.4. Zero-alloc граница Core ↔ Render (`RenderSnapshot`)
* `TripleBuffer<RenderSnapshot>` содержит 3 предвыделенных `RenderSnapshot`: на каждом `ExtractStage` буфер очищается (`clear()`) и заполняется без новых аллокаций в куче.
* Внутри `RenderSnapshot`: `tick`, `camera` (`prev`/`curr`), `instances` (`mesh`, `material`, `prev_model`, `curr_model`, `visual_error_offset`), `lights`, `debug_lines`.
* Рендер интерполирует `prev → curr` по `alpha = accumulator / fixed_dt` и накладывает экспоненциально затухающее сглаживание сетевых поправок.

### 3.5. Гибкий рендерер и оптимизированный Texel Splatting (`approx_render`)
* **Бэкенд:** `wgpu` (Vulkan / DX12 / Metal) + **WGSL**.
* **Модульный `RenderGraph`:**
  * Реестр текстур/таргетов (`RenderTargets` с авторесайзом) + трейт `RenderPassNode { fn prepare(...); fn execute(...); }`.
  * Пользователь может включать/выключать проходы, менять порядок и добавлять свои кастомные проходы.
* **Режим `TexelSplatting` (перспективно-стабильный 3D пиксель-арт):**
  1. **`CubemapCapturePass`:**
     * Привязка точки захвата к мировой сетке `floor(pos / grid_snap) * grid_snap` → **translation invariance** (нет дрожания при движении).
     * Отсечение граней cubemap по frustum камеры (рендерим только 1–4 видимые грани вместо 6) + frustum culling объектов + GPU instancing.
     * Выход (6-слойный `2DArray`): `Albedo` (`Rgba8UnormSrgb`), `NormalMat` (`Rgba16Float`), `Depth` (`Depth32Float`).
  2. **`TexelSplatPass` (оптимизирован через Compute Compaction + Indirect Draw):**
     * Compute-шейдер проходит по видимым граням cubemap, отбрасывает пустой фон (`depth == 1.0`), восстанавливает мировую позицию и тангенциальный размер текселя и записывает только **непустые** splats в компактный storage buffer, инкрементируя `DrawIndirectArgs.instance_count`.
     * Один `draw_indirect` растеризует мировые квады (splats) с реальной интерполированной камеры с аппаратным depth-тестом → **rotation invariance** (нет мерцания при вращении камеры) и отсутствие траты вершинного шейдера на пустое небо.
  3. **`LightingAndStylizePass`:**
     * Режимы освещения: `Flat`, `Cel` (ступеньки `shading_bands`), `QuantizedPBR` + опциональный `ShadowMapPass`.
     * Постпроцесс: контуры по depth/normal, квантование по палитре (LUT), Bayer-дизеринг (4×4 / 8×8).
  4. **`OverlayPass`:**
     * Чёткая (не пикселизированная) мировая сетка (опц.), debug-линии коллайдеров/сетевых состояний и `egui`-инспектор.
* **Режим `StandardForward`:** мгновенное переключение через `RenderConfig` для A/B-сравнения и отладки ассетов.
* **Живой `RenderConfig` + Hot-reload WGSL:** все параметры (разрешение cubemap, шаг сетки, `splat_scale`, освещение, контуры, палитра, дизеринг) меняются в рантайме; изменения `.wgsl`-файлов перекомпилируются на лету без перезапуска.

---

## 4. Оптимизированная дорожная карта (5 фаз)

Каждая фаза самодостаточна и закрывается конкретной автоматической или визуальной проверкой.

### Фаза 1. Каркас Workspace + `approx_core`
* Развернуть Cargo workspace с 6 крейтами.
* Реализовать `ApproxWorld`, `Handle<T>`, `Resources`, `Events`, `Transform` / `PrevTransform` / `GlobalTransform`, `FixedTimestep`, `InputLog`, `Plugin`.
* Реализовать свой многопоточный планировщик (`Access`, `UnsafeWorldCell`, `ScheduleBuilder`, wave-исполнение на `rayon`, детерминированный `CommandBuffer`).
* Реализовать `ComponentRegistry` + `SnapshotRing` (`postcard`).
* **Критерий готовности:** `cargo test -p approx_core` — тесты конфликтов DAG, параллельного запуска систем, детерминизма `CommandBuffer`, одновременной работы 2 независимых миров и отката снапшота.

### Фаза 2. Детерминированная физика (`approx_physics`)
* Интегрировать `rapier3d` (`enhanced-determinism`, `serde-serialize`) как ресурс `ApproxWorld`.
* Реализовать синхронизацию `ECS ↔ Rapier`, компоненты, `SpatialQuery`, `CollisionEvent` и включение `PhysicsWorld` в `WorldSnapshot`.
* **Критерий готовности:** `examples/01_headless_determinism.rs` — 1000 тиков падающей башни кубов без окна, откат к тику 500, повторный прогон до 1000 → **100% побитовое совпадение хэша состояния** (плюс параллельный прогон двух независимых миров).

### Фаза 3. Нативный мультиплеер (`approx_net`)
* Реализовать `NetTransport` (`InMemoryTransport` с симуляцией пинга/джиттера/потерь + `UdpTransport`).
* Реализовать `NetId`, дельта-сериализацию (`postcard` + квантование `Quat`), авторитетный серверный цикл, клиентское предсказание, rollback + re-simulate через `SnapshotRing` и time dilation.
* **Критерий готовности:** `examples/02_multiplayer_headless.rs` — 1 сервер + 2 клиента в одном процессе (80 мс пинг, 5% потерь пакетов, физические столкновения игроков) → автоматическая проверка сходимости всех сущностей без рассинхрона.

### Фаза 4. Независимый `wgpu`-рендерер, glTF и Texel Splatting (`approx_render`, `approx_app`)
* Реализовать `TripleBuffer<RenderSnapshot>` с интерполяцией и сглаживанием сетевых ошибок.
* Реализовать загрузчик `glTF / GLB`, окно `winit`, ввод, камеру и `egui`-инспектор.
* Реализовать `RenderGraph`, `StandardForward` и ядро **Texel Splatting** (`CubemapCapturePass` с frustum-отсечением граней + Compute Compaction + `TexelSplatPass` через `draw_indirect`).
* **Критерий готовности:** `examples/03_texel_splatting.rs` — окно с загруженными `machine_gun.glb`, `sniper_rifle.glb`, `steam_turbine.glb` и физикой; переключение `StandardForward ↔ TexelSplatting` на лету; стабильные пиксели без мерцания при движении и вращении камеры.

### Фаза 5. Стилизация, hot-reload, вынос рендера в поток и сетевое демо
* Реализовать `LightingAndStylizePass` (`Flat`/`Cel`/`QuantizedPBR`, тени, контуры по depth/normal, палитры, Bayer-дизеринг), бесконечную сетку и публичный API `RenderPassNode`.
* Подключить WGSL hot-reload и перевести связку `Core ↔ Render` на многопоточный конвейер (`TripleBuffer` между потоком симуляции и потоком рендера) + профилировочные метрики в `egui`.
* Собрать `examples/04_multiplayer_demo.rs` — запуск выделенного или встроенного сервера и подключение 2 окон-клиентов по UDP с физикой, предсказанием, error smoothing и 3D пиксель-арт рендером.
* **Критерий готовности:** `cargo test --workspace`, `cargo clippy --workspace`, все 4 примера стабильно работают.

---

## 5. Что осталось подтвердить перед стартом Фазы 1

1. **UDP-транспорт в `approx_net`:** берём готовый легковесный крейт `renet` (надёжные/ненадёжные каналы + фрагментация из коробки) или пишем свой минимальный UDP-фрейминг поверх `std::net::UdpSocket` (~300 строк, ноль сетевых зависимостей)?
2. **Целевая платформа на первой итерации:** нативный десктоп (Windows/Linux через `wgpu`), а WASM/WebTransport при необходимости добавляется позже как ещё одна реализация `NetTransport`?
