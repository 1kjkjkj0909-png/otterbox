# 03. ECS, многопоточный DAG-планировщик, миры и Rollback

Модуль [`approx_core`](../crates/approx_core) — полностью автономное headless-ядро симуляции.

---

## 1. `ApproxWorld` — независимый мир

Каждый `ApproxWorld` хранит всё своё состояние внутри себя:

| Поле | Тип | Назначение |
|---|---|---|
| `id` | `WorldId(u64)` | Идентификатор мира в многомировом процессе |
| `ecs` | `hecs::World` | Архетипное хранилище сущностей и компонентов |
| `resources` | `Resources` | Типизированные синглтон-ресурсы мира с поддержкой параллельных borrow |
| `tick` | `TickId(u64)` | Монотонный номер текущего тика |
| `timestep` | `FixedTimestep` | Фиксированный шаг (`fixed_dt`), аккумулятор и `time_scale` (для сети) |
| `rng` | `DeterministicRng` | Кроссплатформенный PRNG `SplitMix64`, сериализуемый в снапшот |
| `input_log` | `InputLog` | Детерминированный `BTreeMap<(TickId, PlayerId), PlayerInput>` |
| `snapshots` | `SnapshotRing` | Кольцевой буфер сериализованных `WorldSnapshot` (`postcard`) |
| `registry` | `ComponentRegistry` | Реестр сериализуемых компонентов и ресурсов (`NetTypeId`) |

### Параллельный запуск нескольких миров

Поскольку глобального состояния нет, вы можете создать сколько угодно миров (например, сервер + тестовые клиенты или десятки параллельных ИИ-симуляций) и шагать их на всех ядрах CPU:

```rust
use approximate::core::step_worlds_parallel;
use approximate::prelude::*;

let mut sim_a = Simulation::builder(WorldId(1)).add_plugin(PhysicsPlugin::default()).build();
let mut sim_b = Simulation::builder(WorldId(2)).add_plugin(PhysicsPlugin::default()).build();

step_worlds_parallel(
    &mut [
        (&mut sim_a.world, &mut sim_a.schedule),
        (&mut sim_b.world, &mut sim_b.schedule),
    ],
    false, // run_extract
);
```

---

## 2. Базовые компоненты ядра

- `Transform { position: Vec3, rotation: Quat, scale: Vec3 }` — локальный TRS-трансформ. Есть удобные конструкторы: `Transform::from_xyz(x, y, z)`, `.with_rotation(q)`, `.with_scale(s)`, `.looking_at(target, Vec3::Y)`.
- `PrevTransform(Transform)` — снимок локального трансформа с предыдущего тика (автоматически обновляется `CorePlugin`).
- `GlobalTransform(Mat4)` / `PrevGlobalTransform(Mat4)` — мировые матрицы с учётом иерархии `Parent(Entity)`.
- `Parent(Entity)` — ссылка на родительскую сущность (сериализуется в снапшотах!).
- `Camera { fov_y_rad, near, far, active }` — активная перспективная камера.
- `Light { kind: LightKind, color: Vec3, intensity: f32 }` — направленный (`Directional`) или точечный (`Point { range }`) источник света.
- `MeshHandle(Handle<MeshAsset>)` и `MaterialHandle(Handle<MaterialAsset>)` — лёгкие 64-битные хэндлы ассетов без зависимости от `wgpu`.
- `Name(String)` — человекочитаемое имя сущности.

---

## 3. Свой многопоточный DAG-планировщик

### Стадии тика (`Stage`)

Каждый тик строго проходит 6 упорядоченных стадий:

1. `Stage::Input` — сохранение `PrevTransform`/`PrevGlobalTransform`, чтение `InputLog`.
2. `Stage::Gameplay` — логика игры, контроллеры, ИИ, таймеры (максимальный параллелизм!).
3. `Stage::Physics` — детерминированный шаг `PhysicsStepSystem`.
4. `Stage::PostPhysics` — реакция на `Events<CollisionEvent>`, триггеры, урон.
5. `Stage::Transform` — вычисление иерархии `Parent → GlobalTransform`.
6. `Stage::Extract` — упаковка `RenderSnapshot` в `TripleBuffer` (пропускается при `run_extract = false`, например на сервере или при переигровке отката).

### Декларация доступа (`Access`) и параллельные волны

Системы, чьи `Access` не конфликтуют (нет одновременного Write+Read или Write+Write одного типа компонента/ресурса), планировщик автоматически объединяет в одну **параллельную волну** и запускает через `rayon::scope`:

```rust
builder.add_fn(
    Stage::Gameplay,
    "regen_mana",
    Access::new()
        .write_component::<Mana>()
        .read_resource::<GameRules>(),
    |ctx| {
        let rate = ctx.res::<GameRules>().unwrap().mana_regen;
        let dt = ctx.fixed_dt();
        for (_, mana) in ctx.query::<&mut Mana>().iter() {
            mana.value = (mana.value + rate * dt).min(mana.max);
        }
    },
);
```

- **Чтение/запись ресурсов в параллельной системе:** используйте `ctx.res::<T>()` и `ctx.res_mut::<T>()` — в debug-сборке `debug_assert!` поймает незадекларированный в `Access` ресурс!
- **Отложенные структурные изменения (`ctx.commands`):** в параллельных системах создавайте/удаляйте сущности через `ctx.commands.spawn(...)`, `.despawn(e)`, `.insert_one(e, comp)`, `.remove_one::<C>(e)`. После завершения волны буферы применяются **строго в порядке `SystemId`**, поэтому порядок выделения `Entity` ID всегда на 100% детерминирован.
- **Явное упорядочивание:** `builder.order(sys_a, sys_b)` гарантирует, что `sys_a` выполнится раньше `sys_b` внутри той же стадии. При наличии цикла `ScheduleBuilder::build()` немедленно паникует с `"Cycle detected"`.
- **Эксклюзивные системы (`ExclusiveSystem`):** получают прямой `&mut ApproxWorld` и всегда выполняются в отдельной одиночной волне (удобно для систем, работающих сразу со всем миром, как `PhysicsStepSystem`).
- **Диагностика волн:** вызовите `println!("{}", schedule.describe())`, чтобы увидеть, какие системы реально идут параллельно.

---

## 4. События (`Events<T>`) и детерминированный ввод (`InputLog`)

### `Events<T>` — двойной буфер событий

```rust
// Отправка событий:
world.resources.get_mut::<Events<MyEvent>>().unwrap().send(MyEvent { ... });

// Чтение событий текущего тика:
for ev in world.resources.get::<Events<MyEvent>>().unwrap().read_current() { ... }

// В начале тика (или в системе-продюсере) переключаем буфер:
events.swap_buffers();
```

### `InputLog` — ввод с привязкой к `(TickId, PlayerId)`

- `input_log.record(tick, PlayerId(1), input)` — автоматически санитизирует вход (`NaN`/`Inf` → `0.0`, `move_axis` в `[-1, 1]`, `pitch` в `[-1.55, 1.55]`) и очищает историю старше `max_history_ticks`.
- `input_log.get(tick, player)` — точный ввод для тика.
- `input_log.get_or_latest(tick, player)` — точный ввод или последний известный (удобно для толерантности к потере UDP-пакетов).
- `input_log.recent_for_player(player, tick, 8)` — последние 8 тиков для избыточной отправки по UDP.

---

## 5. Снапшоты (`WorldSnapshot`), `ComponentRegistry` и Rollback

Все встроенные компоненты ядра (ID `1..=63`), физики (`64..=79`, `100`) и сети (`80`) регистрируются автоматически.

Для **своих** игровых компонентов и ресурсов используйте `NetTypeId(200..)` (реализуйте `serde::Serialize + Deserialize`):

```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Health {
    pub hp: f32,
}

pub const TYPE_HEALTH: NetTypeId = NetTypeId(200);

// В вашем Plugin::build:
world.registry.register_component::<Health>(TYPE_HEALTH);
// Для сериализуемых ресурсов:
// world.registry.register_resource::<MatchScore>(NetTypeId(201));
```

### Запись, хэш и откат

```rust
// Сохранить снимок текущего тика в SnapshotRing (переиспользует буфер байт без лишних аллокаций):
let hash: u64 = world.record_snapshot().unwrap();

// Сравнить состояние двух миров:
assert_eq!(world_a.state_hash(), world_b.state_hash());

// Откатить мир (ECS + Parent + RNG + PhysicsWorld + все зарегистрированные ресурсы) к тику 500:
world.rollback_to(TickId(500)).unwrap();

// Мгновенно переиграть тики 500..current без ExtractStage:
for _ in 500..current_tick {
    schedule.run_tick(&mut world, false);
}
```
