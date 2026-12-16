# 04. Детерминированная 3D-физика (`approx_physics`)

Модуль [`approx_physics`](../crates/approx_physics) интегрирует `rapier3d` с поддержкой побитового детерминизма (`enhanced-determinism`), полной сериализацией солвера в `WorldSnapshot` и автоматическим восстановлением `QueryPipeline` после отката.

---

## 1. Подключение

```rust
// Через App:
App::new(AppConfig::default())
    .add_plugin(PhysicsPlugin::default()) // гравитация (0, -9.81, 0)
    // или своя гравитация:
    // .add_plugin(PhysicsPlugin::with_gravity(Vec3::new(0.0, -20.0, 0.0)))

// Или в headless Simulation:
let mut sim = Simulation::builder(WorldId(1))
    .add_plugin(PhysicsPlugin::default())
    .build();
```

`PhysicsPlugin` регистрирует:
- Компоненты в `ComponentRegistry`: `RigidBody`, `Collider`, `Velocity`, `ExternalForce`.
- Ресурсы: `PhysicsWorld` (также зарегистрирован в `ComponentRegistry`!) и `Events<CollisionEvent>`.
- Систему `PhysicsStepSystem` в стадии `Stage::Physics`.

---

## 2. Компоненты физики

### `RigidBody`

| Конструктор | Назначение |
|---|---|
| `RigidBody::dynamic()` | Полноценное физическое тело под действием гравитации, сил и столкновений |
| `RigidBody::fixed()` | Статическое тело (пол, стены, платформы) |
| `RigidBody::kinematic_position_based()` | Двигается напрямую через изменение ECS `Transform` (лифты, двери) |
| `RigidBody::kinematic_velocity()` | Двигается через `Velocity` без реакции на столкновения |

Билдер-методы:
- `.with_locked_rotations()` — запрещает вращение (идеально для капсулы/шара игрока).
- `.with_ccd()` — включает Continuous Collision Detection против туннелирования быстрых снарядов.
- `.with_damping(linear, angular)` — линейное и угловое затухание.
- `.with_gravity_scale(scale)` — множитель гравитации (`0.0` для невесомости, `1.8` для аркадного прыжка).

### `Collider`

| Конструктор | Геометрия |
|---|---|
| `Collider::cuboid(hx, hy, hz)` | Прямоугольный параллелепипед (полуразмеры!) |
| `Collider::ball(radius)` | Сфера |
| `Collider::capsule_y(half_height, radius)` | Вертикальная капсула (полная высота = `2 * (half_height + radius)`) |
| `Collider::cylinder(half_height, radius)` | Вертикальный цилиндр |

Билдер-методы:
- `.with_friction(f32)` — трение (по умолчанию `0.5–0.6`).
- `.with_restitution(f32)` — упругость/отскок (`0.0..=1.0`).
- `.with_density(f32)` — плотность (влияет на массу тела).
- `.as_sensor()` — триггер-зона: не блокирует движение, но генерирует `CollisionEvent::Started`/`Stopped`.
- `.with_collision_groups(membership: u32, filter: u32)` — битовые маски слоёв столкновений (два коллайдера сталкиваются, только если `(A.membership & B.filter) != 0 && (B.membership & A.filter) != 0`).

### `Velocity` и спящие острова (Sleeping)

Добавляйте `Velocity::ZERO` к динамическим телам, скорость которых вы хотите читать или менять из ECS.

- `PhysicsStepSystem` синхронизирует `Velocity` двусторонне **с побитовой проверкой изменений**: если ваш код не менял `Velocity` в текущем тике, движок **не будит** уснувшие в Rapier тела — сотни лежащих кубов засыпают и почти не тратят CPU.
- Как только вы запишете новое значение в `vel.linear` или `vel.angular`, тело автоматически проснётся.

### `ExternalForce` — постоянные силы и одноразовые импульсы

```rust
// При спавне добавьте ExternalForce::default()
if let Ok(mut ext) = world.ecs.get::<&mut ExternalForce>(entity) {
    ext.apply_impulse(Vec3::new(0.0, 8.0, 0.0)); // применится 1 раз и очистится после шага
    ext.force = Vec3::new(5.0, 0.0, 0.0);        // постоянная сила (действует каждый тик)
}
```

### Прямое управление телом через `PhysicsWorld`

Для телепортов, сетевой реконсиляции и мгновенных импульсов:
- `phys.set_body_transform(entity, pos, rot)`
- `phys.set_body_state(entity, pos, rot, linvel, angvel)`
- `phys.apply_impulse(entity, impulse)`
- `phys.is_sleeping(entity) -> bool`

---

## 3. События столкновений (`CollisionEvent`)

События отсортированы детерминированно по `(Entity, Entity)` и доступны в стадии `Stage::PostPhysics` (и далее в том же тике):

```rust
builder.add_fn(
    Stage::PostPhysics,
    "handle_hits",
    Access::new().read_resource::<Events<CollisionEvent>>(),
    |ctx| {
        let events = ctx.res::<Events<CollisionEvent>>().unwrap();
        for ev in events.read_current() {
            match *ev {
                CollisionEvent::Started(a, b) => { /* контакт начался */ }
                CollisionEvent::Stopped(a, b) => { /* контакт закончился */ }
            }
        }
    },
);
```

---

## 4. Пространственные запросы (Raycast, Shapecast, Overlap)

Все запросы работают и в обычном тике, и **сразу после `world.rollback_to(...)`** (при десериализации `PhysicsWorld` автоматически перестраивает `QueryPipeline`).

### Простой Raycast

```rust
let phys = world.resources.get::<PhysicsWorld>().unwrap();
if let Some(hit) = phys.raycast(origin, dir, 50.0, true) {
    println!("Попали в {:?} в точке {} (нормаль {}, дистанция {})",
        hit.entity, hit.point, hit.normal, hit.toi);
}
```

### Фильтрованный Raycast (`SpatialQueryFilter`)

```rust
let filter = SpatialQueryFilter {
    exclude_entity: Some(player_entity),
    exclude_sensors: true,
    exclude_dynamic: false,
    exclude_fixed: false,
    groups: None, // или Some((MY_GROUP, MASK))
};
let hit = phys.raycast_filtered(eye_pos, look_dir, 100.0, true, filter);
```

### Сферический Shapecast (идеально для проверки земли и снарядов)

```rust
let grounded = phys.shapecast_sphere(
    player_pos,
    0.35,             // радиус сферы
    Vec3::NEG_Y,      // направление
    0.65,             // максимальная дистанция
    SpatialQueryFilter {
        exclude_entity: Some(player_entity),
        exclude_sensors: true,
        ..Default::default()
    },
).is_some();
```

### Проверка пересечений в сфере (взрывы, ауры, подбор лута)

```rust
// Возвращает детерминированно отсортированный Vec<Entity>
let affected: Vec<Entity> = phys.overlap_sphere(
    explosion_center,
    4.5,
    SpatialQueryFilter { exclude_sensors: true, ..Default::default() },
);
```

---

## 5. Отладочные Wireframe-коллайдеры и производительность

- Все 4 формы (`Cuboid`, `Ball`, `CapsuleY`, `Cylinder`) поддерживают отрисовку wireframe-линий через `PhysicsWorld::collect_debug_lines(color)`.
- В `App` их можно включать/выключать на лету из инспектора (`Colliders`) или в консоли (`colliders on|off`).
- При удалении сущности (`world.ecs.despawn(e)`) соответствующее тело и коллайдер автоматически удаляются из Rapier на следующем шаге `sync_and_step`.
- **Детерминизм vs `physics-parallel`:** по умолчанию включена фича `determinism` (`enhanced-determinism`), гарантирующая побитовое совпадение после отката. Если вы делаете оффлайн-симуляцию с тысячами активных тел без отката, соберите с `--no-default-features --features physics-parallel`.
