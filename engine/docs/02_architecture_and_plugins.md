# 02. Архитектура конструктора и система плагинов

`approximate` спроектирован по принципу **чистой модульности**: ни один слой не навязывает лишних зависимостей. Вы можете собрать:
- полноценную 3D-игру с рендером, физикой, сетью и консолью;
- **headless-выделенный сервер** (только `approx_core` + `approx_physics` + `approx_net`, ноль GPU/winit/egui);
- **многомировую симуляцию** для ИИ/автотестов детерминизма (только `approx_core` + `approx_physics`).

---

## 1. Граф зависимостей модулей

```mermaid
flowchart TD
    Core["approx_core\n(ECS, DAG, Миры, Snapshots, Handle<T>)"]
    Phys["approx_physics\n(rapier3d deterministic)"]
    Net["approx_net\n(UDP/InMemory, Server/Client, Hermite)"]
    Render["approx_render\n(wgpu, Texel Splatting, glTF, Sky)"]
    App["approx_app\n(winit, Input, TripleBuffer Loop, egui)"]
    Facade["approximate\n(Единый prelude + Feature Flags)"]
    Console["approx_console\n(Внешняя консоль — не в ядре!)"]
    Game["Ваша игра (например ../otterbox)"]

    Phys --> Core
    Net --> Core
    Render --> Core
    App --> Core
    App --> Phys
    App --> Net
    App --> Render
    Facade --> Core
    Facade --> Phys
    Facade --> Net
    Facade --> Render
    Facade --> App
    Console -.опц. render-commands.-> Render
    Game --> Facade
    Game -.опционально.-> Console
```

**Главные инварианты архитектуры:**
1. **`approx_core` не знает о GPU.** Компоненты `MeshHandle` и `MaterialHandle` хранят 64-битные генерационные `Handle<T>` (`index + generation`), поэтому сущности с визуальными хэндлами спокойно живут на headless-сервере и сериализуются в снапшоты.
2. **Граница `Core ↔ Render` — односторонний lock-free `TripleBuffer<RenderSnapshot>`.** Поток симуляции и поток рендера не делят мьютекс мира и не аллоцируют память каждый кадр.
3. **`approx_console` полностью отделён от ядра.** Каждая игра сама решает: подключать ли `approx_console`, менять ли её тему/команды или вообще написать собственный UI через `App::on_overlay`.

---

## 2. Трейт `Plugin` — кирпичики конструктора

Любую игровую фичу (инвентарь, оружие, ИИ, физику, сеть, погоду) оформляйте как [`Plugin`](../crates/approx_core/src/world.rs):

```rust
use approximate::prelude::*;

pub struct MyCombatPlugin {
    pub friendly_fire: bool,
}

impl Plugin for MyCombatPlugin {
    fn name(&self) -> &'static str {
        "MyCombatPlugin"
    }

    fn build(&self, world: &mut ApproxWorld, schedule: &mut ScheduleBuilder) {
        // 1. Регистрируем сериализуемые компоненты для Rollback / Snapshots
        world.registry.register_component::<Health>(NetTypeId(200));

        // 2. Вставляем ресурсы и очереди событий
        world.resources.insert(CombatConfig { friendly_fire: self.friendly_fire });
        world.resources.insert(Events::<DamageEvent>::new());

        // 3. Добавляем параллельные или эксклюзивные системы в нужные стадии
        schedule.add_fn(
            Stage::Gameplay,
            "combat::apply_damage",
            Access::new()
                .write_component::<Health>()
                .read_resource::<Events<DamageEvent>>(),
            |ctx| {
                // ...
            },
        );
    }
}
```

### Встроенные плагины движка

| Плагин | Крейт | Что устанавливает |
|---|---|---|
| `CorePlugin` | `approx_core` | `SavePrevTransformsSystem` (`Stage::Input`) и `PropagateTransformsSystem` (`Stage::Transform`). Автоматически ставится в `App` и `Simulation::builder`. |
| `PhysicsPlugin` | `approx_physics` | Регистрирует `RigidBody`, `Collider`, `Velocity`, `ExternalForce`, ресурс `PhysicsWorld`, очередь `Events<CollisionEvent>` и `PhysicsStepSystem` (`Stage::Physics`). |
| `NetPlugin` | `approx_net` | Регистрирует компонент `NetId` и ресурс `ErrorSmoother`. |

---

## 3. Два способа собрать приложение

### A. Десктопная игра с окном и рендером (`App`)

`App` предоставляет текучий (fluent) конструктор:

```rust
App::new(AppConfig::default())
    .with_render_config(RenderConfig::default())
    .add_plugin(PhysicsPlugin::with_gravity(Vec3::new(0.0, -18.0, 0.0)))
    .add_plugin(NetPlugin::default())
    .add_plugin(MyCombatPlugin { friendly_fire: false })
    .insert_resource(MyGameState::default())
    .add_system_fn(Stage::Gameplay, "my_sys", Access::new(), |ctx| { /* ... */ })
    .on_setup(|ctx| {
        // Вызывается 1 раз после инициализации GPU (загрузка мешей, спавн уровня)
    })
    .on_tick(|world, live_input, now_ms| {
        // Вызывается перед каждым фиксированным тиком (в потоке симуляции!)
    })
    .on_overlay(|egui_ctx, octx| {
        // Внешний HUD, меню или approx_console (в потоке рендера!)
    })
    .run()?;
```

**Порядок инициализации внутри `App::run()`:**
1. Создаётся окно `winit` и `wgpu` device/queue/surface + `ApproxRenderer`.
2. Создаётся `ApproxWorld`, вставляются `RenderExtractSink` и `DebugLinesBuffer`.
3. Ставятся `CorePlugin` и `ExtractRenderSystem` (`Stage::Extract`).
4. Выполняются все `.add_plugin(...)`, `.insert_resource(...)`, `.add_system*(...)` в порядке добавления.
5. Выполняется `.on_setup(|ctx| ...)` — здесь уже доступны и `ctx.renderer`/`ctx.device`, и `ctx.world`/`ctx.schedule`.
6. Компилируется DAG-расписание (`ScheduleBuilder::build()`), прогоняется первичный `Transform + Extract`.
7. Стартует поток симуляции `approx-sim` (если `threaded_simulation: true`), а главный поток крутит цикл событий и рендеринг.

### B. Headless-сервер или автотест (`Simulation::builder`)

Никаких окон, GPU и `winit` — тот же набор плагинов работает напрямую:

```rust
let mut sim = Simulation::builder(WorldId(0))
    .with_seed(1337)
    .with_hz(60.0)
    .with_snapshot_capacity(128)
    .add_plugin(PhysicsPlugin::default())
    .add_plugin(NetPlugin::default())
    .add_plugin(MyCombatPlugin { friendly_fire: false })
    .build();

// Вывести скомпилированные параллельные волны DAG:
println!("{}", sim.schedule.describe());

// Шагнуть на 1 тик без ExtractStage:
sim.step(false);
// Или на 60 тиков:
sim.step_n(60, false);
```

---

## 4. Feature-флаги крейта `approximate`

| Флаг | По умолчанию | Описание |
|---|---|---|
| `debug-ui` | Включён | Включает `egui` / `egui-wgpu` / `egui-winit`, встроенный инспектор и хук `App::on_overlay`. Отключите для максимально лёгкого билда без UI. |
| `hot-reload` | Включён | Включает `notify`-наблюдатель `ShaderHotReloader` для перекомпиляции WGSL на лету. |
| `dynamic_linking` | Выключен | Линкует ядро через `approx_dylib.dll` для мгновенной пересборки в dev-режиме. |
| `physics-parallel` | Выключен | Включает многопоточный SIMD-солвер `rapier3d` для оффлайн-сцен на тысячи тел (отключает строгий побитовый детерминизм). |

---

## 5. Многопоточность и плавность кадра

При `AppConfig { threaded_simulation: true, .. }`:
- Поток `approx-sim` шагает физику и геймплей с фиксированным шагом `fixed_dt` (например `1/60` сек).
- На Windows поток автоматически активирует 1-миллисекундный таймер ОС (`winmm::timeBeginPeriod(1)`) и гибридное ожидание `sleep + yield_now`, исключая стандартное 15.625ms подтормаживание Windows.
- Перед каждым тиком сохраняются `PrevTransform` и `PrevGlobalTransform` (для камеры, игрока, физических кубов и сетевых сущностей).
- В конце тика `ExtractRenderSystem` записывает `RenderSnapshot` (с точным `tick_origin_ns`) в `TripleBuffer`.
- Поток рендера на частоте монитора (60/120/144/240+ FPS) вычисляет живой `alpha = (now - published_at_ns) / fixed_dt` и интерполирует `prev_model → curr_model` и камеру **без единой аллокации**.
