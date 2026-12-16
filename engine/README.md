# `approximate`

Компактный, быстрый, детерминированный и **супермодульный 3D-движок на Rust**, спроектированный как **конструктор для игр**.

Объединяет архитектурные идеи [`shallot`](https://github.com/dylanebert/shallot) (headless-ядро, независимые миры, побитовый детерминизм, снапшоты, плагины), **нативный мультиплеер** (MTU-безопасный UDP + предсказание/интерполяция для высоких пингов) и перспективно-стабильный 3D пиксель-арт рендерер по [`texel-splatting`](https://github.com/dylanebert/texel-splatting) на базе `wgpu` / WGSL.

---

## Ключевые возможности

- **Конструктор из плагинов (`Plugin` + `App` / `Simulation`):** каждая подсистема — отдельный крейт и плагин (`CorePlugin`, `PhysicsPlugin`, `NetPlugin`, пользовательские плагины). Включайте ровно то, что нужно вашей игре или headless-серверу.
- **Свой многопоточный DAG-планировщик (`approx_core`):** стадии тика (`Input → Gameplay → Physics → PostPhysics → Transform → Extract`), автоматическое построение графа конфликтов `Access` (Read/Write по компонентам и ресурсам), параллельное исполнение волн на `rayon` и **детерминированный `CommandBuffer`**.
- **Независимые миры и Rollback:** любой `ApproxWorld` полностью автономен (без глобального состояния). Можно запускать десятки миров параллельно через `step_worlds_parallel`, сохранять полные снапшоты в `SnapshotRing` (`postcard`) и откатывать мир + физику бит-в-бит.
- **Детерминированная 3D-физика (`approx_physics`):** `rapier3d` (`enhanced-determinism` + `serde-serialize`), спящие острова, сенсоры, группы коллизий, `CollisionEvent`, пространственные запросы (`raycast`, `raycast_filtered`, `shapecast_sphere`, `overlap_sphere`), автоматическое восстановление `QueryPipeline` после отката и отладочные wireframe-коллайдеры.
- **Нативный мультиплеер (`approx_net`):**
  - `UdpTransport` с 1100-байтной фрагментацией/сборкой (проходит через VPN/Radmin/IPv6 без потерь), out-of-order `ReliableOrdered`, очисткой отключённых пиров и `InMemoryNetwork` с симуляцией пинга/джиттера/потерь для автотестов.
  - Авторитетный `NetServer` + опциональный spatial **Interest Management** (`interest_radius`).
  - Плавный `NetClient`: адаптивный `NetClock` + Cubic Hermite / Slerp `SnapshotInterpolator` для удалённых сущностей + `LocalPredictor` / `ErrorSmoother` / Time Dilation для локального игрока.
- **Независимый рендерер 3D пиксель-арта (`approx_render`):**
  - Lock-free `TripleBuffer<RenderSnapshot>` с нулевыми аллокациями между потоком симуляции и потоком рендера.
  - Два живых режима: `TexelSplatting` (кубмапа → освещение/тени/контуры в пространстве кубмапы → compute compaction → `draw_indirect`) и `StandardForward`.
  - 2048×2048 3×3 PCF тени от солнца, процедурный небосвод + 3-зонное небесное освещение (`SkyConfig`), до 16 динамических `PointLight`, OKLab-постеризация, HDR soft bloom + ACES tonemap, палитры (`PICO-8`, `GameBoy`, `Sweetie16`, `Endesga16`), загрузчик `.glb`/`.gltf`, процедурные меши (`cuboid`, `sphere`, `capsule_y`, `cylinder`, `plane`), кастомные GPU-проходы (`RenderPassNode`) и WGSL hot-reload.
- **Внешняя подключаемая консоль (`approx_console`):** не вшита в ядро движка — подключается в любую игру через `App::on_overlay`, поддерживает темы (янтарный CRT по умолчанию), иерархическое автодополнение аргументов (`Tab`/`↑`/`↓`), живое управление рендером/небом и FPS HUD.
- **Сверхбыстрая пересборка:** `rust-lld` + динамическая линковка ядра в `approx_dylib.dll` (`cargo otterbox`, `cargo dev-run`).

---

## Структура Workspace (модули конструктора)

| Крейт | Назначение | Зависит от GPU/окна? |
|---|---|---|
| [`crates/approx_core`](crates/approx_core) | `ApproxWorld`, `hecs` ECS, DAG-планировщик, `Plugin`, `Simulation`, `Handle<T>`, `InputLog`, `SnapshotRing`, `TripleBuffer` | Нет (headless) |
| [`crates/approx_physics`](crates/approx_physics) | `PhysicsPlugin`, `PhysicsWorld` (детерминированный `rapier3d`), компоненты, `CollisionEvent`, raycast/shapecast/overlap | Нет (headless) |
| [`crates/approx_net`](crates/approx_net) | `NetPlugin`, `UdpTransport`, `InMemoryNetwork`, `NetServer`, `NetClient`, `SnapshotInterpolator`, `LocalPredictor`, `ErrorSmoother` | Нет (headless) |
| [`crates/approx_render`](crates/approx_render) | `ApproxRenderer`, `TexelSplatting`, `StandardForward`, `RenderConfig`, `SkyConfig`, `CpuMesh`, glTF, `RenderPassNode`, WGSL hot-reload | Да (`wgpu`) |
| [`crates/approx_app`](crates/approx_app) | `App` (конструктор приложения), окно `winit`, ввод `LiveInput`, многопоточный цикл симуляции, `egui`-инспектор, `App::on_overlay` | Да (`winit` + `wgpu`) |
| [`crates/approximate`](crates/approximate) | Фасадный крейт: единый `approximate::prelude::*` и фичи (`dynamic_linking`, `debug-ui`, `hot-reload`, `physics-parallel`) | Через фичи |
| [`crates/approx_dylib`](crates/approx_dylib) | Общая библиотека (`.dll`/`.so`/`.dylib`) для мгновенной инкрементальной линковки в dev-режиме | Да |
| [`crates/approx_console`](crates/approx_console) | **Внешний** переиспользуемый модуль консоли разработчика + FPS HUD | Только `egui` |

> Игра **otterbox** (песочница с 8 физическими картами, мультиплеером по UDP и `approx_console`) вынесена в отдельный крейт в соседней папке [`../otterbox`](../otterbox) и подключает движок как внешнюю path-зависимость. Локальные тестовые игры внутри `engine/games/` в репозиторий не попадают (см. `.gitignore` в корне).

---

## Быстрый старт

```powershell
# 1. Запустить игру otterbox (из папки ../otterbox) с быстрой динамической линковкой
#    Внутри нажмите ~ (или F1), затем введите `test` или `host 7777`
#    (команду выполнять из папки engine/)
cargo otterbox

# 2. Прогнать все 25 автотестов (ядро, физика, сеть, рендер на GPU, консоль)
cargo test --workspace

# 3. Запустить встроенные примеры
cargo run --example 01_headless_determinism        # 1000 тиков физики + откат на 500-м тике (без GPU)
cargo run --example 02_multiplayer_headless        # Сервер + 2 клиента (200ms пинг, 10% потерь)
cargo dev-run --example 03_texel_splatting         # Демо 3D пиксель-арта + .glb модели + физика
cargo dev-run --example 04_multiplayer_demo        # Listen-server + UDP клиент (или --server / --client)
```

---

## Полная документация

1. [01. Быстрый старт, создание игры и сборка `.exe`](docs/01_getting_started.md)
2. [02. Архитектура конструктора и система плагинов](docs/02_architecture_and_plugins.md)
3. [03. ECS, многопоточный DAG-планировщик, миры и Rollback](docs/03_ecs_and_scheduler.md)
4. [04. Детерминированная 3D-физика (`approx_physics`)](docs/04_physics.md)
5. [05. Нативный мультиплеер (`approx_net`)](docs/05_multiplayer.md)
6. [06. Рендерер Texel Splatting, свет, небо, ассеты и `RenderPassNode`](docs/06_renderer_and_assets.md)
7. [07. Внешняя консоль (`approx_console`) и пользовательский UI](docs/07_console_and_ui.md)
8. [08. Книга рецептов (Cookbook): готовые паттерны для игр](docs/08_cookbook.md)
